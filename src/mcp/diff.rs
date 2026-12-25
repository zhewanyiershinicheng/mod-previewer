use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

use crate::editor::ModEditSession;
use crate::live2d::moc3_edit::inspect_all_moc3_drawables_meta;
use crate::mod_loader::LoadedMod;

use super::json_text_result;
use super::state::McpState;

pub fn tool_diff_mods(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path_a = args.get("path_a").and_then(|v| v.as_str());
    let sess_a = args.get("session_id_a").and_then(|v| v.as_str());
    let path_b = args.get("path_b").and_then(|v| v.as_str());
    let sess_b = args.get("session_id_b").and_then(|v| v.as_str());
    let compare_pixels = args
        .get("compare_pixels")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let (ref_a, ref_b) = state.load_pair_for_diff(path_a, sess_a, path_b, sess_b)?;
    let (a, sess_a_opt) = state.borrow_ref(&ref_a)?;
    let (b, sess_b_opt) = state.borrow_ref(&ref_b)?;

    let texture_diffs = diff_textures(a, b, compare_pixels);
    let live2d_diff = diff_live2d(a, b);
    let unity_diff = diff_unity(a, sess_a_opt, b, sess_b_opt);

    json_text_result(&json!({
        "side_a": {
            "display_name": a.display_name,
            "source_path": a.source_path.display().to_string(),
            "kind": a.kind.label()
        },
        "side_b": {
            "display_name": b.display_name,
            "source_path": b.source_path.display().to_string(),
            "kind": b.kind.label()
        },
        "textures": texture_diffs,
        "live2d": live2d_diff,
        "unity": unity_diff
    }))
}

fn diff_textures(a: &LoadedMod, b: &LoadedMod, compare_pixels: bool) -> Value {
    let ta = a.textures();
    let tb = b.textures();
    let max_n = ta.len().max(tb.len());
    let mut entries = Vec::new();
    let mut changed_count = 0usize;

    for i in 0..max_n {
        match (ta.get(i), tb.get(i)) {
            (Some(x), Some(y)) => {
                let size_changed = (x.width, x.height) != (y.width, y.height);
                let mut diff_pixels = 0usize;
                let mut max_delta = 0u8;
                let mut pixels_identical = !size_changed;
                if !size_changed && compare_pixels {
                    let px_total = (x.width as usize) * (x.height as usize);
                    for p in 0..px_total {
                        let o = p * 4;
                        let mut pmax = 0u8;
                        for c in 0..4 {
                            let d = x.rgba[o + c].abs_diff(y.rgba[o + c]);
                            if d > pmax {
                                pmax = d;
                            }
                        }
                        if pmax > 0 {
                            diff_pixels += 1;
                            if pmax > max_delta {
                                max_delta = pmax;
                            }
                        }
                    }
                    pixels_identical = diff_pixels == 0;
                }
                if size_changed || !pixels_identical {
                    changed_count += 1;
                    let total_px = ((x.width as usize) * (x.height as usize)).max(1);
                    entries.push(json!({
                        "index": i,
                        "name_a": x.name,
                        "name_b": y.name,
                        "size_a": [x.width, x.height],
                        "size_b": [y.width, y.height],
                        "size_changed": size_changed,
                        "changed_pixels": if size_changed { Value::Null } else { json!(diff_pixels) },
                        "changed_percent": if size_changed { Value::Null } else { json!((diff_pixels as f64 / total_px as f64) * 100.0) },
                        "max_channel_delta": if size_changed { Value::Null } else { json!(max_delta) }
                    }));
                }
            }
            (Some(x), None) => {
                changed_count += 1;
                entries.push(json!({
                    "index": i,
                    "status": "removed",
                    "name_a": x.name,
                    "size_a": [x.width, x.height]
                }));
            }
            (None, Some(y)) => {
                changed_count += 1;
                entries.push(json!({
                    "index": i,
                    "status": "added",
                    "name_b": y.name,
                    "size_b": [y.width, y.height]
                }));
            }
            (None, None) => {}
        }
    }

    json!({
        "count_a": ta.len(),
        "count_b": tb.len(),
        "changed_count": changed_count,
        "changes": entries
    })
}

fn diff_live2d(a: &LoadedMod, b: &LoadedMod) -> Value {
    let (Some(la), Some(lb)) = (&a.live2d, &b.live2d) else {
        return json!({
            "present_a": a.live2d.is_some(),
            "present_b": b.live2d.is_some()
        });
    };

    let moc_identical = la.moc3_bytes == lb.moc3_bytes;

    // Parts diff
    let pa_ids = la.runtime.part_ids();
    let pb_ids = lb.runtime.part_ids();
    let pa_set: HashSet<&str> = pa_ids.iter().map(|s| s.as_str()).collect();
    let pb_set: HashSet<&str> = pb_ids.iter().map(|s| s.as_str()).collect();
    let added_parts: Vec<&str> = pb_ids.iter().map(|s| s.as_str()).filter(|id| !pa_set.contains(id)).collect();
    let removed_parts: Vec<&str> = pa_ids.iter().map(|s| s.as_str()).filter(|id| !pb_set.contains(id)).collect();

    let mut modified_parts = Vec::new();
    for (ia, pid) in pa_ids.iter().enumerate() {
        if let Some(ib) = lb.runtime.part_index(pid) {
            let hid_a = la.part_is_hidden_in_moc(ia)
                || la.manual_part_opacities.get(&ia).is_some_and(|&v| v <= 0.001);
            let hid_b = lb.part_is_hidden_in_moc(ib)
                || lb.manual_part_opacities.get(&ib).is_some_and(|&v| v <= 0.001);
            let del_a = la.part_is_deleted(ia);
            let del_b = lb.part_is_deleted(ib);
            let par_a = la.part_parent_indices.get(ia).copied().flatten().and_then(|p| pa_ids.get(p));
            let par_b = lb.part_parent_indices.get(ib).copied().flatten().and_then(|p| pb_ids.get(p));
            let disp_a = la.part_display_names.get(pid);
            let disp_b = lb.part_display_names.get(pid);
            if hid_a != hid_b || del_a != del_b || par_a != par_b || disp_a != disp_b {
                modified_parts.push(json!({
                    "part_id": pid,
                    "hidden_a": hid_a,
                    "hidden_b": hid_b,
                    "deleted_a": del_a,
                    "deleted_b": del_b,
                    "parent_a": par_a,
                    "parent_b": par_b,
                    "display_name_a": disp_a,
                    "display_name_b": disp_b
                }));
            }
        }
    }

    // Drawables diff
    let da_set: HashSet<&str> = la.drawable_ids.iter().map(|s| s.as_str()).collect();
    let db_set: HashSet<&str> = lb.drawable_ids.iter().map(|s| s.as_str()).collect();
    let added_drawables: Vec<&str> = lb.drawable_ids.iter().map(|s| s.as_str()).filter(|id| !da_set.contains(id)).collect();
    let removed_drawables: Vec<&str> = la.drawable_ids.iter().map(|s| s.as_str()).filter(|id| !db_set.contains(id)).collect();

    let meta_a = inspect_all_moc3_drawables_meta(&la.moc3_bytes).unwrap_or_default();
    let meta_b = inspect_all_moc3_drawables_meta(&lb.moc3_bytes).unwrap_or_default();
    let db_map: HashMap<&str, usize> = lb
        .drawable_ids
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    let mut modified_drawables = Vec::new();
    for (ia, did) in la.drawable_ids.iter().enumerate() {
        if let Some(&ib) = db_map.get(did.as_str()) {
            let ma = &la.runtime.meshes()[ia];
            let mb = &lb.runtime.meshes()[ib];
            let ba = meta_a.get(ia);
            let bb = meta_b.get(ib);
            let op_changed = (ma.opacity() - mb.opacity()).abs() > 1e-3;
            let tex_changed = ma.texture_index() != mb.texture_index();
            let tri_changed = ma.indices().len() != mb.indices().len();
            let mask_changed = ma.masks() != mb.masks() || ma.is_inverted_mask() != mb.is_inverted_mask();
            let def_changed = ba.and_then(|m| m.parent_deformer_idx) != bb.and_then(|m| m.parent_deformer_idx);
            let do_changed = ba.and_then(|m| m.keyform_draw_orders.first())
                != bb.and_then(|m| m.keyform_draw_orders.first());
            let uv_changed = ma.vertices().len() == mb.vertices().len()
                && ma.vertices().iter().zip(mb.vertices().iter()).any(|(va, vb)| {
                    let ua = va.uv();
                    let ub = vb.uv();
                    (ua[0] - ub[0]).abs() > 1e-4 || (ua[1] - ub[1]).abs() > 1e-4
                });
            let pos_changed = ma.vertices().len() == mb.vertices().len()
                && ma.vertices().iter().zip(mb.vertices().iter()).any(|(va, vb)| {
                    let pa = va.position();
                    let pb = vb.position();
                    (pa[0] - pb[0]).abs() > 1e-4 || (pa[1] - pb[1]).abs() > 1e-4
                });

            if op_changed || tex_changed || tri_changed || mask_changed || def_changed || do_changed || uv_changed || pos_changed {
                let mut fields = Vec::new();
                if op_changed { fields.push("opacity"); }
                if tex_changed { fields.push("texture_index"); }
                if tri_changed { fields.push("triangles"); }
                if mask_changed { fields.push("masks"); }
                if def_changed { fields.push("parent_deformer"); }
                if do_changed { fields.push("draw_order"); }
                if uv_changed { fields.push("uvs"); }
                if pos_changed { fields.push("positions"); }
                modified_drawables.push(json!({
                    "drawable_id": did,
                    "changed_fields": fields,
                    "opacity_a": ma.opacity(),
                    "opacity_b": mb.opacity(),
                    "triangles_a": ma.indices().len() / 3,
                    "triangles_b": mb.indices().len() / 3
                }));
            }
        }
    }

    // Parameters diff
    let mut modified_params = Vec::new();
    for pa in la.runtime.parameter_infos() {
        if let Some(pb) = lb.runtime.parameter_info(pa.id()) {
            if (pa.default() - pb.default()).abs() > 1e-4
                || (pa.minimum() - pb.minimum()).abs() > 1e-4
                || (pa.maximum() - pb.maximum()).abs() > 1e-4
            {
                modified_params.push(json!({
                    "id": pa.id(),
                    "min_a": pa.minimum(), "min_b": pb.minimum(),
                    "max_a": pa.maximum(), "max_b": pb.maximum(),
                    "default_a": pa.default(), "default_b": pb.default()
                }));
            }
        }
    }

    json!({
        "moc3_identical": moc_identical,
        "moc3_bytes_a": la.moc3_bytes.len(),
        "moc3_bytes_b": lb.moc3_bytes.len(),
        "parts_added": added_parts,
        "parts_removed": removed_parts,
        "parts_modified": modified_parts,
        "drawables_added": added_drawables,
        "drawables_removed": removed_drawables,
        "drawables_modified_count": modified_drawables.len(),
        "drawables_modified": modified_drawables.into_iter().take(100).collect::<Vec<_>>(),
        "parameters_modified": modified_params
    })
}

fn diff_unity(
    a: &LoadedMod,
    sess_a: Option<&ModEditSession>,
    b: &LoadedMod,
    sess_b: Option<&ModEditSession>,
) -> Value {
    let (Some(ua), Some(ub)) = (&a.unity, &b.unity) else {
        return json!({
            "present_a": a.unity.is_some(),
            "present_b": b.unity.is_some()
        });
    };

    let map_a: HashMap<(usize, i64), &crate::unity::AssetEntry> = ua
        .assets
        .iter()
        .map(|e| ((e.sf_index, e.path_id), e))
        .collect();
    let map_b: HashMap<(usize, i64), &crate::unity::AssetEntry> = ub
        .assets
        .iter()
        .map(|e| ((e.sf_index, e.path_id), e))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();

    for (k, eb) in &map_b {
        if !map_a.contains_key(k) {
            added.push(json!({ "sf_index": eb.sf_index, "path_id": eb.path_id, "class": eb.class_name, "name": eb.name, "byte_size": eb.byte_size }));
        }
    }
    for (k, ea) in &map_a {
        match map_b.get(k) {
            None => {
                removed.push(json!({ "sf_index": ea.sf_index, "path_id": ea.path_id, "class": ea.class_name, "name": ea.name, "byte_size": ea.byte_size }));
            }
            Some(eb) => {
                let ba = sess_a
                    .and_then(|s| s.patch.raw_object_overrides.get(k).map(|v| v.as_slice()))
                    .or_else(|| ua.read_asset_raw_bytes(ea));
                let bb = sess_b
                    .and_then(|s| s.patch.raw_object_overrides.get(k).map(|v| v.as_slice()))
                    .or_else(|| ub.read_asset_raw_bytes(eb));
                if ba != bb {
                    modified.push(json!({
                        "sf_index": ea.sf_index,
                        "path_id": ea.path_id,
                        "class": ea.class_name,
                        "name": ea.name,
                        "byte_size_a": ba.map(|s| s.len()).unwrap_or(ea.byte_size),
                        "byte_size_b": bb.map(|s| s.len()).unwrap_or(eb.byte_size)
                    }));
                }
            }
        }
    }

    let mut text_changes = Vec::new();
    for ta in &ua.text_assets {
        if let Some(tb) = ub.text_assets.iter().find(|t| t.path_id == ta.path_id) {
            if ta.raw_bytes != tb.raw_bytes {
                text_changes.push(json!({
                    "path_id": ta.path_id,
                    "name": ta.name,
                    "size_a": ta.raw_bytes.len(),
                    "size_b": tb.raw_bytes.len()
                }));
            }
        }
    }

    json!({
        "total_assets_a": ua.assets.len(),
        "total_assets_b": ub.assets.len(),
        "added_count": added.len(),
        "removed_count": removed.len(),
        "modified_count": modified.len(),
        "added": added.into_iter().take(100).collect::<Vec<_>>(),
        "removed": removed.into_iter().take(100).collect::<Vec<_>>(),
        "modified": modified.into_iter().take(100).collect::<Vec<_>>(),
        "text_assets_modified": text_changes
    })
}
