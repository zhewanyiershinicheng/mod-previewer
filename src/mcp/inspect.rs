use anyhow::{anyhow, bail, Result};
use mocari::{
    moc3::Moc3DrawableBlendMode,
    render::common::{draw_order_indices, DrawableInfo},
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

use crate::editor::{
    extract_texture_regions, hit_test_uv_regions, l2d_slot_to_mod_tex_idx, mod_tex_idx_to_l2d_slot,
    uv_bounds_to_pixel_bounds, RegionGroupingMode,
};
use crate::live2d::{
    moc3_edit::{inspect_all_moc3_drawables_meta, inspect_moc3_structure},
    Live2dMotion,
};
use crate::renderer::live2d_cpu::{compute_live2d_camera_bounds, screen_pixel_to_live2d_world};
use crate::unity::{
    anim::{ClipTrackTarget, CurveData},
    HierarchyNode, UnityModPackage,
};

use super::render::{build_live2d_render_options, with_live2d_pose};
use super::state::McpState;
use super::{base64_encode, json_text_result};

pub fn tool_inspect_mod(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let (loaded, session_opt) = state.resolve_target_with_session_mut(args)?;

    let textures: Vec<Value> = loaded
        .textures()
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({
                "index": i,
                "path_id": t.path_id,
                "name": t.name,
                "width": t.width,
                "height": t.height,
                "format": t.format_name,
                "format_id": t.format_id,
                "mip_count": t.mip_count
            })
        })
        .collect();

    let meshes: Vec<Value> = loaded
        .meshes()
        .iter()
        .enumerate()
        .map(|(i, m)| {
            json!({
                "index": i,
                "path_id": m.path_id,
                "name": m.name,
                "vertices": m.positions.len(),
                "triangles": m.triangle_count(),
                "submesh_count": m.submesh_count,
                "has_normals": m.normals.len() == m.positions.len(),
                "has_uvs": m.uvs.len() == m.positions.len(),
                "bounds_min": m.bounds_min,
                "bounds_max": m.bounds_max
            })
        })
        .collect();

    let unity_info = loaded.unity.as_ref().map(|u| {
        let mut res_list: Vec<Value> = u
            .resources
            .iter()
            .map(|(k, v)| json!({ "name": k, "byte_size": v.len() }))
            .collect();
        res_list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));

        json!({
            "bundle_header": u.bundle_header.as_ref().map(|h| json!({
                "signature": h.signature,
                "format_version": h.format_version,
                "unity_version": h.unity_version,
                "unity_revision": h.unity_revision,
                "total_size": h.total_size,
                "flags": format!("0x{:X}", h.flags)
            })),
            "serialized_files": u.serialized_files.iter().enumerate().map(|(i, sf)| json!({
                "sf_index": i,
                "name": sf.name,
                "version": sf.version,
                "unity_version": sf.unity_version,
                "object_count": sf.objects.len(),
                "type_count": sf.types.len(),
                "enable_type_tree": sf.enable_type_tree,
                "byte_size": sf.raw_data.len()
            })).collect::<Vec<_>>(),
            "serialized_file_count": u.serialized_files.len(),
            "resource_stream_count": u.resources.len(),
            "resources": res_list,
            "total_assets": u.assets.len(),
            "class_counts": u.class_counts,
            "total_container_paths": u.container_paths.len(),
            "container_paths": u.container_paths.iter().take(50).map(|(p, pid)| json!({"path": p, "path_id": pid})).collect::<Vec<_>>(),
            "text_assets": u.text_assets.iter().enumerate().map(|(i, t)| {
                let is_binary = t.raw_bytes.iter().take(512).any(|&b| b == 0);
                json!({
                    "index": i,
                    "path_id": t.path_id,
                    "name": t.name,
                    "size": t.raw_bytes.len(),
                    "is_binary": is_binary
                })
            }).collect::<Vec<_>>(),
            "animation_clip_count": u.animations.len()
        })
    });

    let live2d_info = loaded.live2d.as_ref().map(|l| {
        let c = l.runtime.canvas();
        let infos: Vec<_> = l
            .runtime
            .meshes()
            .iter()
            .map(DrawableInfo::from_mesh)
            .collect();
        let plan = mocari::render::common::ClippingPlan::from_drawables(&infos);
        let moc_struct = inspect_moc3_structure(&l.moc3_bytes).ok();
        let tex_slots: Vec<Value> = l
            .textures
            .iter()
            .enumerate()
            .map(|(slot, lt)| {
                json!({
                    "slot": slot,
                    "mod_texture_index": l2d_slot_to_mod_tex_idx(loaded, slot),
                    "name": lt.name,
                    "width": lt.width,
                    "height": lt.height
                })
            })
            .collect();
        json!({
            "model_name": l.model_name,
            "canvas_width_px": c.width(),
            "canvas_height_px": c.height(),
            "pixels_per_unit": c.pixels_per_unit(),
            "model_bounds": l.model_bounds,
            "texture_slots": tex_slots,
            "drawable_count": l.runtime.meshes().len(),
            "deformer_count": moc_struct.as_ref().map(|s| s.deformer_count).unwrap_or(0),
            "clipping_context_count": plan.contexts().len(),
            "parameter_count": l.runtime.parameter_ids().len(),
            "part_count": l.runtime.part_ids().len(),
            "display_name_count": {
                "parameters": l.param_display_names.len(),
                "parts": l.part_display_names.len()
            },
            "motion_names": l.motions.iter().map(|m| json!({
                "name": m.name(),
                "duration": m.duration(),
                "tracks": m.track_count(),
                "loop": m.is_looping_default()
            })).collect::<Vec<_>>(),
            "expression_names": l.expressions.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            "has_physics": l.physics.is_some(),
            "physics_rigs": l.physics.as_ref().map(|p| p.rig_infos.iter().map(|r| json!({
                "id": r.id, "name": r.name, "inputs": r.input_count, "outputs": r.output_count, "vertices": r.vertex_count
            })).collect::<Vec<_>>()).unwrap_or_default(),
            "hit_areas": l.hit_area_names,
            "look_parameter_count": l.look_parameters.len(),
            "moc3_bytes_size": l.moc3_bytes.len(),
            "moc3_version": moc_struct.as_ref().map(|s| s.version)
        })
    });

    let mut summary = json!({
        "display_name": loaded.display_name,
        "source_path": loaded.source_path.display().to_string(),
        "kind": loaded.kind.label(),
        "textures": textures,
        "meshes": meshes,
        "unity": unity_info,
        "live2d": live2d_info,
        "warnings": loaded.load_warnings
    });
    if let Some(sess) = session_opt {
        summary["session_pending_edits"] = json!(sess.edit_count());
    }

    json_text_result(&summary)
}

pub fn tool_list_bundle_nodes(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };

    let search = args
        .get("search_container")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let offset = args
        .get("container_offset")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let limit = args
        .get("container_limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .clamp(1, 1000) as usize;

    let sfs: Vec<Value> = unity
        .serialized_files
        .iter()
        .enumerate()
        .map(|(i, sf)| {
            json!({
                "sf_index": i,
                "name": sf.name,
                "version": sf.version,
                "unity_version": sf.unity_version,
                "target_platform": sf.target_platform,
                "big_endian": sf.big_endian,
                "enable_type_tree": sf.enable_type_tree,
                "object_count": sf.objects.len(),
                "type_count": sf.types.len(),
                "byte_size": sf.raw_data.len()
            })
        })
        .collect();

    let mut resources: Vec<Value> = unity
        .resources
        .iter()
        .map(|(k, v)| json!({ "name": k, "byte_size": v.len() }))
        .collect();
    resources.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));

    let matched_containers: Vec<Value> = unity
        .container_paths
        .iter()
        .filter(|(p, _)| search.is_empty() || p.to_ascii_lowercase().contains(&search))
        .map(|(p, pid)| json!({ "path": p, "path_id": pid }))
        .collect();
    let total_matched = matched_containers.len();
    let page: Vec<Value> = matched_containers
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();

    json_text_result(&json!({
        "bundle_header": unity.bundle_header.as_ref().map(|h| json!({
            "signature": h.signature,
            "format_version": h.format_version,
            "unity_version": h.unity_version,
            "unity_revision": h.unity_revision,
            "total_size": h.total_size,
            "flags": format!("0x{:X}", h.flags)
        })),
        "serialized_files": sfs,
        "resources": resources,
        "total_container_paths": unity.container_paths.len(),
        "matched_container_paths": total_matched,
        "container_offset": offset,
        "container_paths": page
    }))
}

pub fn tool_list_mod_assets(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };

    let sf_filter = args.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
    let class_filter = args.get("class_filter").and_then(|v| v.as_str()).unwrap_or("");
    let script_filter = args
        .get("script_filter")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let sort_by = args.get("sort_by").and_then(|v| v.as_str()).unwrap_or("index");
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 500) as usize;

    let container_by_pid: HashMap<i64, &str> = unity
        .container_paths
        .iter()
        .map(|(p, pid)| (*pid, p.as_str()))
        .collect();

    let mut matched: Vec<&crate::unity::AssetEntry> = unity
        .assets
        .iter()
        .filter(|a| {
            if let Some(sfi) = sf_filter {
                if a.sf_index != sfi {
                    return false;
                }
            }
            if !class_filter.is_empty() && !a.class_name.starts_with(class_filter) {
                return false;
            }
            if !script_filter.is_empty() {
                let ok = a
                    .script_name
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&script_filter));
                if !ok {
                    return false;
                }
            }
            if !search.is_empty() {
                let nm = a.name.to_ascii_lowercase().contains(&search);
                let cm = a.class_name.to_ascii_lowercase().contains(&search);
                let pm = a.path_id.to_string().contains(&search);
                let cp = container_by_pid
                    .get(&a.path_id)
                    .is_some_and(|p| p.to_ascii_lowercase().contains(&search));
                return nm || cm || pm || cp;
            }
            true
        })
        .collect();

    match sort_by {
        "size_desc" => matched.sort_by(|a, b| b.byte_size.cmp(&a.byte_size)),
        "name" => matched.sort_by(|a, b| a.name.cmp(&b.name)),
        "path_id" => matched.sort_by_key(|a| a.path_id),
        _ => {}
    }

    let total_matched = matched.len();
    let page: Vec<Value> = matched
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|a| {
            let mut obj = json!({
                "sf_index": a.sf_index,
                "path_id": a.path_id,
                "class_id": a.class_id,
                "class": a.class_name,
                "name": a.name,
                "byte_size": a.byte_size
            });
            if let Some(ref sn) = a.script_name {
                obj["script_name"] = json!(sn);
            }
            if let Some(&cp) = container_by_pid.get(&a.path_id) {
                obj["container_path"] = json!(cp);
            }
            obj
        })
        .collect();

    json_text_result(&json!({
        "total_assets": unity.assets.len(),
        "total_matched": total_matched,
        "offset": offset,
        "returned": page.len(),
        "assets": page
    }))
}

pub fn find_unity_asset<'a>(
    unity: &'a UnityModPackage,
    path_id: i64,
    sf_index: Option<usize>,
) -> Result<&'a crate::unity::AssetEntry> {
    unity
        .assets
        .iter()
        .find(|a| a.path_id == path_id && sf_index.is_none_or(|si| a.sf_index == si))
        .ok_or_else(|| anyhow!("No asset found with PathID {} (sf_index={:?})", path_id, sf_index))
}

pub fn tool_get_asset_json(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path_id = args
        .get("path_id")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| anyhow!("Missing required integer argument 'path_id'"))?;
    let sf_index = args.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
    let field_path = args.get("field_path").and_then(|v| v.as_str()).unwrap_or("");
    let max_array_items = match args.get("max_array_items").and_then(|v| v.as_u64()) {
        Some(0) => None,
        Some(n) => Some(n as usize),
        None => Some(64),
    };
    let max_string_len = match args.get("max_string_length").and_then(|v| v.as_u64()) {
        Some(0) => None,
        Some(n) => Some(n as usize),
        None => Some(2000),
    };
    let include_typetree = args
        .get("include_typetree")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let (loaded, sess_opt) = state.resolve_target_with_session_mut(args)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };
    let entry = find_unity_asset(unity, path_id, sf_index)?;
    let sf = &unity.serialized_files[entry.sf_index];
    let obj = &sf.objects[entry.obj_index];

    let val = if let Some(ov_bytes) =
        sess_opt.and_then(|s| s.patch.raw_object_overrides.get(&(entry.sf_index, entry.path_id)))
    {
        sf.read_object_value_from_slice(obj, ov_bytes)?
    } else {
        sf.read_object_value(obj)?
    };
    let selected = if field_path.is_empty() {
        &val
    } else {
        val.get_by_path(field_path)
            .ok_or_else(|| anyhow!("field_path {:?} not found on object PathID {}", field_path, path_id))?
    };

    let data_json = selected.to_json_with_limits(max_array_items, max_string_len);
    if include_typetree || !field_path.is_empty() {
        let mut resp = json!({
            "sf_index": entry.sf_index,
            "path_id": entry.path_id,
            "class": entry.class_name,
            "name": entry.name,
            "byte_size": entry.byte_size,
            "data": data_json
        });
        if !field_path.is_empty() {
            resp["field_path"] = json!(field_path);
        }
        if include_typetree {
            resp["typetree"] = sf.typetree_to_json(obj).unwrap_or(Value::Null);
        }
        return json_text_result(&resp);
    }

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&data_json)?
    })])
}

pub fn tool_get_asset_references(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path_id = args
        .get("path_id")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| anyhow!("Missing required integer argument 'path_id'"))?;
    let sf_index = args.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
    let inc_out = args
        .get("include_outgoing")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_in = args
        .get("include_incoming")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let max_in = args
        .get("max_incoming")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .clamp(1, 1000) as usize;

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };
    let entry = find_unity_asset(unity, path_id, sf_index)?;

    let asset_map: HashMap<(usize, i64), (&str, &str)> = unity
        .assets
        .iter()
        .map(|a| ((a.sf_index, a.path_id), (a.class_name.as_str(), a.name.as_str())))
        .collect();

    let mut outgoing = Vec::new();
    if inc_out {
        let sf = &unity.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        if let Ok(val) = sf.read_object_value(obj) {
            let mut pptrs = Vec::new();
            val.collect_pptrs("", &mut pptrs);
            for (fp, fid, pid) in pptrs {
                let resolved = if fid == 0 {
                    asset_map.get(&(entry.sf_index, pid)).copied()
                } else {
                    None
                };
                outgoing.push(json!({
                    "field": fp,
                    "file_id": fid,
                    "path_id": pid,
                    "target_class": resolved.map(|r| r.0),
                    "target_name": resolved.map(|r| r.1)
                }));
            }
        }
    }

    let mut incoming = Vec::new();
    if inc_in {
        for cand in &unity.assets {
            if cand.sf_index != entry.sf_index {
                continue;
            }
            // Skip huge binary-heavy classes that don't hold object PPtrs
            if matches!(cand.class_id, 28 | 43 | 49 | 83) {
                continue;
            }
            let sf = &unity.serialized_files[cand.sf_index];
            let obj = &sf.objects[cand.obj_index];
            if let Ok(val) = sf.read_object_value(obj) {
                let mut pptrs = Vec::new();
                val.collect_pptrs("", &mut pptrs);
                for (fp, fid, pid) in pptrs {
                    if fid == 0 && pid == path_id {
                        incoming.push(json!({
                            "sf_index": cand.sf_index,
                            "path_id": cand.path_id,
                            "class": cand.class_name,
                            "name": cand.name,
                            "field": fp
                        }));
                        if incoming.len() >= max_in {
                            break;
                        }
                    }
                }
            }
            if incoming.len() >= max_in {
                break;
            }
        }
    }

    json_text_result(&json!({
        "asset": {
            "sf_index": entry.sf_index,
            "path_id": entry.path_id,
            "class": entry.class_name,
            "name": entry.name
        },
        "outgoing_count": outgoing.len(),
        "outgoing": outgoing,
        "incoming_count": incoming.len(),
        "incoming": incoming
    }))
}

pub fn tool_read_text_asset(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;

    // Support both Unity TextAssets AND Standalone Live2D physics3.json
    let (pid_opt, name, full_text, raw_bytes): (Option<i64>, String, String, Vec<u8>) =
        if let Some(ref unity) = loaded.unity {
            if unity.text_assets.is_empty() {
                bail!("No TextAssets found in this Unity bundle");
            }
            let ta = if let Some(pid) = args.get("path_id").and_then(|v| v.as_i64()) {
                unity
                    .text_assets
                    .iter()
                    .find(|t| t.path_id == pid)
                    .ok_or_else(|| anyhow!("TextAsset PathID {} not found", pid))?
            } else if let Some(nm) = args.get("name").and_then(|v| v.as_str()) {
                unity
                    .text_assets
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(nm))
                    .or_else(|| {
                        let lo = nm.to_ascii_lowercase();
                        unity
                            .text_assets
                            .iter()
                            .find(|t| t.name.to_ascii_lowercase().contains(&lo))
                    })
                    .ok_or_else(|| anyhow!("TextAsset {:?} not found", nm))?
            } else {
                let idx = args.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                unity
                    .text_assets
                    .get(idx)
                    .ok_or_else(|| anyhow!("TextAsset index {} out of range ({})", idx, unity.text_assets.len()))?
            };
            (Some(ta.path_id), ta.name.clone(), ta.text.clone(), ta.raw_bytes.clone())
        } else if let Some(ref l2d) = loaded.live2d {
            if let Some(ref pjson) = l2d.physics3_json {
                (
                    None,
                    format!("{}.physics3.json", l2d.model_name),
                    pjson.clone(),
                    pjson.as_bytes().to_vec(),
                )
            } else {
                bail!("No TextAssets or physics3.json found in this mod");
            }
        } else {
            bail!("No TextAssets found in this mod");
        };

    let output_path = args.get("output_path").and_then(|v| v.as_str());
    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(p, &raw_bytes)?;
    }

    let is_binary = raw_bytes.iter().take(1024).any(|&b| b == 0);
    if is_binary {
        let preview_bytes = &raw_bytes[..raw_bytes.len().min(65536)];
        return json_text_result(&json!({
            "path_id": pid_opt,
            "name": name,
            "byte_size": raw_bytes.len(),
            "is_binary": true,
            "saved_to": output_path,
            "base64_preview": base64_encode(preview_bytes),
            "truncated": raw_bytes.len() > preview_bytes.len()
        }));
    }

    let lines: Vec<&str> = full_text.lines().collect();
    let total_lines = lines.len();

    let (slice_text, truncated) = if let Some(sl) = args.get("start_line").and_then(|v| v.as_u64()) {
        let start = sl.saturating_sub(1) as usize;
        let count = args
            .get("line_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(200) as usize;
        let end = (start + count).min(total_lines);
        let chunk = if start < total_lines {
            lines[start..end].join("\n")
        } else {
            String::new()
        };
        (chunk, end < total_lines)
    } else {
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(200_000) as usize;
        if max_chars > 0 && full_text.chars().count() > max_chars {
            let s: String = full_text.chars().take(max_chars).collect();
            (s, true)
        } else {
            (full_text, false)
        }
    };

    json_text_result(&json!({
        "path_id": pid_opt,
        "name": name,
        "byte_size": raw_bytes.len(),
        "total_lines": total_lines,
        "is_binary": false,
        "truncated": truncated,
        "saved_to": output_path,
        "content": slice_text
    }))
}

pub fn tool_get_mod_hierarchy(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(6) as usize;
    let include_components = args
        .get("include_components")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod does not contain a Unity Transform hierarchy");
    };

    let comp_map: HashMap<i64, Vec<Value>> = if include_components {
        build_go_components_map(unity)
    } else {
        HashMap::new()
    };

    let trees: Vec<Value> = unity
        .hierarchy
        .iter()
        .filter_map(|n| hierarchy_to_json(n, &search, 0, max_depth, include_components, &comp_map))
        .collect();

    json_text_result(&Value::Array(trees))
}

fn build_go_components_map(unity: &UnityModPackage) -> HashMap<i64, Vec<Value>> {
    let mut out: HashMap<i64, Vec<Value>> = HashMap::new();
    let by_pid: HashMap<(usize, i64), &crate::unity::AssetEntry> = unity
        .assets
        .iter()
        .map(|a| ((a.sf_index, a.path_id), a))
        .collect();

    for entry in unity.assets.iter().filter(|a| a.class_id == 1) {
        let sf = &unity.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        if let Ok(val) = sf.read_object_value(obj) {
            if let Some(arr) = val.get("m_Component").and_then(|c| c.as_array()) {
                let mut comps = Vec::new();
                for pair in arr {
                    let cpid = pair
                        .get("component")
                        .and_then(|c| c.as_pptr())
                        .or_else(|| pair.get("second").and_then(|c| c.as_pptr()))
                        .map(|(_, p)| p)
                        .unwrap_or(0);
                    if let Some(cent) = by_pid.get(&(entry.sf_index, cpid)) {
                        comps.push(json!({
                            "path_id": cent.path_id,
                            "class": cent.class_name
                        }));
                    }
                }
                if !comps.is_empty() {
                    out.insert(entry.path_id, comps);
                }
            }
        }
    }
    out
}

fn hierarchy_to_json(
    node: &HierarchyNode,
    search: &str,
    depth: usize,
    max_depth: usize,
    include_components: bool,
    comp_map: &HashMap<i64, Vec<Value>>,
) -> Option<Value> {
    let self_matches = search.is_empty() || node.name.to_ascii_lowercase().contains(search);
    let children: Vec<Value> = if depth < max_depth {
        node.children
            .iter()
            .filter_map(|c| {
                hierarchy_to_json(c, search, depth + 1, max_depth, include_components, comp_map)
            })
            .collect()
    } else {
        Vec::new()
    };

    if !self_matches && children.is_empty() {
        return None;
    }

    let mut obj = serde_json::Map::new();
    obj.insert("name".into(), json!(node.name));
    obj.insert("path_id".into(), json!(node.game_object_path_id));
    if !node.relative_path.is_empty() {
        obj.insert("path".into(), json!(node.relative_path));
    }
    if include_components {
        if let Some(comps) = comp_map.get(&node.game_object_path_id) {
            obj.insert("components".into(), Value::Array(comps.clone()));
        }
    }
    if !children.is_empty() {
        obj.insert("children".into(), Value::Array(children));
    } else if !node.children.is_empty() {
        obj.insert("omitted_children_count".into(), json!(node.children.len()));
    }
    Some(Value::Object(obj))
}

pub fn tool_list_live2d_details(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let inc_params = args
        .get("include_parameters")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_parts = args
        .get("include_parts")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_drawable_ids = args
        .get("include_drawable_ids")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let inc_motions = args
        .get("include_motions")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_physics = args
        .get("include_physics")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_physics_json = args
        .get("include_physics_json")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let mut out = serde_json::Map::new();
    out.insert("model_name".into(), json!(l2d.model_name));
    out.insert("model_bounds".into(), json!(l2d.model_bounds));
    out.insert("drawable_count".into(), json!(l2d.runtime.meshes().len()));
    out.insert("hit_areas".into(), json!(l2d.hit_area_names));
    out.insert(
        "look_parameters".into(),
        json!(l2d
            .look_parameters
            .iter()
            .map(|lp| json!({
                "parameter_id": lp.parameter_id,
                "axis": match lp.axis { 0 => "X", 1 => "Y", 2 => "Z", _ => "Unknown" },
                "factor": lp.factor
            }))
            .collect::<Vec<_>>()),
    );

    if inc_params {
        let params: Vec<Value> = l2d
            .runtime
            .parameter_infos()
            .enumerate()
            .filter(|(_, p)| {
                if search.is_empty() {
                    return true;
                }
                let disp = l2d.param_display_names.get(p.id()).map(|s| s.as_str()).unwrap_or("");
                p.id().to_ascii_lowercase().contains(&search)
                    || disp.to_ascii_lowercase().contains(&search)
            })
            .map(|(idx, p)| {
                json!({
                    "index": idx,
                    "id": p.id(),
                    "display_name": l2d.param_display_names.get(p.id()),
                    "min": p.minimum(),
                    "max": p.maximum(),
                    "default": p.default(),
                    "value": p.value()
                })
            })
            .collect();
        out.insert("parameters".into(), Value::Array(params));
    }

    if inc_parts {
        let part_ids = l2d.runtime.part_ids();
        let parts: Vec<Value> = part_ids
            .iter()
            .enumerate()
            .filter(|(_, id)| {
                if search.is_empty() {
                    return true;
                }
                let disp = l2d.part_display_names.get(*id).map(|s| s.as_str()).unwrap_or("");
                id.to_ascii_lowercase().contains(&search)
                    || disp.to_ascii_lowercase().contains(&search)
            })
            .map(|(pidx, id)| {
                let parent_idx = l2d.part_parent_indices.get(pidx).copied().flatten();
                let parent_id = parent_idx.and_then(|pi| part_ids.get(pi).cloned());
                let direct_drawables = l2d.drawables_for_part(pidx, false);
                let total_drawables = l2d.drawables_for_part(pidx, true);
                let primary_tex = l2d
                    .part_primary_texture_slot(pidx)
                    .map(|s| l2d_slot_to_mod_tex_idx(loaded, s));
                let mut obj = json!({
                    "index": pidx,
                    "id": id,
                    "display_name": l2d.part_display_names.get(id),
                    "parent_part_index": parent_idx,
                    "parent_part_id": parent_id,
                    "breadcrumb": l2d.part_breadcrumb(pidx).into_iter().map(|(_, s)| s).collect::<Vec<_>>(),
                    "direct_drawable_count": direct_drawables.len(),
                    "total_drawable_count": total_drawables.len(),
                    "primary_texture_index": primary_tex,
                    "is_hidden_in_moc": l2d.part_is_hidden_in_moc(pidx),
                    "is_deleted": l2d.part_is_deleted(pidx),
                    "manual_opacity_override": l2d.manual_part_opacities.get(&pidx)
                });
                if inc_drawable_ids {
                    obj["direct_drawable_ids"] = json!(direct_drawables
                        .iter()
                        .filter_map(|&d| l2d.drawable_ids.get(d))
                        .collect::<Vec<_>>());
                }
                obj
            })
            .collect();
        out.insert("parts".into(), Value::Array(parts));
    }

    if inc_motions {
        let motions: Vec<Value> = l2d
            .motions
            .iter()
            .filter(|m| search.is_empty() || m.name().to_ascii_lowercase().contains(&search))
            .map(|m| {
                let (source, path_id) = match m {
                    Live2dMotion::Unity(c) => ("unity_animation_clip", Some(c.path_id)),
                    Live2dMotion::Cubism { .. } => ("cubism_motion3", None),
                };
                json!({
                    "name": m.name(),
                    "source": source,
                    "path_id": path_id,
                    "duration": m.duration(),
                    "tracks": m.track_count(),
                    "loop": m.is_looping_default()
                })
            })
            .collect();
        out.insert("motions".into(), Value::Array(motions));

        let expressions: Vec<Value> = l2d
            .expressions
            .iter()
            .filter(|(n, _)| search.is_empty() || n.to_ascii_lowercase().contains(&search))
            .map(|(n, exp)| {
                let params: Vec<Value> = exp
                    .parameters()
                    .iter()
                    .map(|ep| {
                        json!({
                            "id": ep.id(),
                            "value": ep.value(),
                            "blend": format!("{:?}", ep.blend())
                        })
                    })
                    .collect();
                json!({
                    "name": n,
                    "parameters": params
                })
            })
            .collect();
        out.insert("expressions".into(), Value::Array(expressions));
    }

    if inc_physics {
        let rigs: Vec<Value> = l2d
            .physics
            .as_ref()
            .map(|p| {
                let phys = p.physics3();
                p.rig_infos
                    .iter()
                    .zip(phys.settings().iter())
                    .map(|(r, setting)| {
                        let inputs: Vec<Value> = setting
                            .inputs()
                            .iter()
                            .map(|inp| {
                                json!({
                                    "target": inp.source().target(),
                                    "id": inp.source().id(),
                                    "kind": format!("{:?}", inp.kind()),
                                    "weight": inp.weight(),
                                    "reflect": inp.reflect()
                                })
                            })
                            .collect();
                        let outputs: Vec<Value> = setting
                            .outputs()
                            .iter()
                            .map(|outp| {
                                json!({
                                    "target": outp.destination().target(),
                                    "id": outp.destination().id(),
                                    "vertex_index": outp.vertex_index(),
                                    "kind": format!("{:?}", outp.kind()),
                                    "scale": outp.scale(),
                                    "weight": outp.weight(),
                                    "reflect": outp.reflect()
                                })
                            })
                            .collect();
                        json!({
                            "id": r.id,
                            "name": r.name,
                            "vertex_count": r.vertex_count,
                            "inputs": inputs,
                            "outputs": outputs
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.insert("physics_rigs".into(), Value::Array(rigs));
        if inc_physics_json {
            out.insert("physics3_json".into(), json!(l2d.physics3_json));
        }
    }

    json_text_result(&Value::Object(out))
}

pub fn tool_list_live2d_drawables(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let part_filter = args.get("part_id").and_then(|v| v.as_str());
    let inc_desc = args
        .get("include_descendants")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let tex_filter = args
        .get("texture_index")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let only_visible = args
        .get("only_visible")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let only_masked = args
        .get("only_masked")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let include_deleted = args
        .get("include_deleted")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let sort_by = args.get("sort_by").and_then(|v| v.as_str()).unwrap_or("index");
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .clamp(1, 500) as usize;

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let allowed_parts: Option<Vec<usize>> = if let Some(pid) = part_filter {
        let pidx = l2d
            .runtime
            .part_index(pid)
            .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
        Some(if inc_desc {
            l2d.part_descendant_indices(pidx)
        } else {
            vec![pidx]
        })
    } else {
        None
    };

    let moc_struct = inspect_moc3_structure(&l2d.moc3_bytes).ok();
    let bin_metas = inspect_all_moc3_drawables_meta(&l2d.moc3_bytes).unwrap_or_default();
    let meshes = l2d.runtime.meshes();
    let infos: Vec<DrawableInfo> = meshes.iter().map(DrawableInfo::from_mesh).collect();
    let order = draw_order_indices(&infos);
    let mut render_rank = vec![0usize; meshes.len()];
    for (rank, &didx) in order.iter().enumerate() {
        if didx < render_rank.len() {
            render_rank[didx] = rank;
        }
    }

    let part_ids = l2d.runtime.part_ids();
    let tex_dims: Vec<(u32, u32)> = loaded.textures().iter().map(|t| (t.width, t.height)).collect();

    struct Row {
        index: usize,
        draw_order: f32,
        opacity: f32,
        vertex_count: usize,
        val: Value,
    }

    let mut rows: Vec<Row> = Vec::new();
    for (didx, mesh) in meshes.iter().enumerate() {
        let id = l2d
            .drawable_ids
            .get(didx)
            .cloned()
            .unwrap_or_else(|| format!("ArtMesh{}", didx));
        let p_idx = l2d.drawable_parent_parts.get(didx).copied().flatten();
        if let Some(ref allow_p) = allowed_parts {
            if !p_idx.is_some_and(|p| allow_p.contains(&p)) {
                continue;
            }
        }
        let tex_slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
        let mod_tex_idx = l2d_slot_to_mod_tex_idx(loaded, tex_slot);
        if let Some(tf) = tex_filter {
            if mod_tex_idx != tf {
                continue;
            }
        }

        let is_deleted = mesh.indices().is_empty();
        if !include_deleted && is_deleted {
            continue;
        }
        let opacity = mesh.opacity();
        if only_visible && (opacity <= 0.001 || is_deleted) {
            continue;
        }
        if only_masked && mesh.masks().is_empty() {
            continue;
        }

        let p_id = p_idx.and_then(|pi| part_ids.get(pi).cloned());
        let p_name = p_idx.map(|pi| l2d.part_display_label(pi));
        let bmeta = bin_metas.get(didx);
        let p_def_idx = bmeta.and_then(|m| m.parent_deformer_idx);
        let p_def_id = p_def_idx.and_then(|di| {
            moc_struct
                .as_ref()
                .and_then(|s| s.deformers.get(di))
                .map(|d| d.id.clone())
        });

        if !search.is_empty() {
            let hit = id.to_ascii_lowercase().contains(&search)
                || p_id.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&search))
                || p_name.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&search))
                || p_def_id.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&search));
            if !hit {
                continue;
            }
        }

        let draw_order = bmeta
            .and_then(|m| m.keyform_draw_orders.first().copied())
            .unwrap_or(0.0);
        let blend_str = match mesh.blend_mode() {
            Moc3DrawableBlendMode::Normal => "normal",
            Moc3DrawableBlendMode::Additive => "additive",
            Moc3DrawableBlendMode::Multiplicative => "multiply",
        };
        let mask_ids: Vec<String> = mesh
            .masks()
            .iter()
            .filter_map(|&mi| usize::try_from(mi).ok())
            .map(|mi| {
                l2d.drawable_ids
                    .get(mi)
                    .cloned()
                    .unwrap_or_else(|| format!("ArtMesh{}", mi))
            })
            .collect();

        let (world_bounds, uv_bounds, pixel_bounds) =
            compute_mesh_bounds_summary(mesh, tex_dims.get(mod_tex_idx).copied());

        let val = json!({
            "index": didx,
            "id": id,
            "parent_part_index": p_idx,
            "parent_part_id": p_id,
            "parent_part_name": p_name,
            "parent_deformer_index": p_def_idx,
            "parent_deformer_id": p_def_id,
            "texture_slot": tex_slot,
            "mod_texture_index": mod_tex_idx,
            "draw_order": draw_order,
            "render_order_rank": render_rank[didx],
            "opacity": opacity,
            "blend_mode": blend_str,
            "is_double_sided": bmeta.map(|m| m.is_double_sided).unwrap_or(false),
            "is_inverted_mask": mesh.is_inverted_mask(),
            "is_visible": bmeta.map(|m| m.is_visible).unwrap_or(true),
            "is_enabled": bmeta.map(|m| m.is_enabled).unwrap_or(true),
            "is_deleted": is_deleted,
            "mask_indices": mesh.masks(),
            "mask_ids": mask_ids,
            "multiply_color": mesh.multiply_color(),
            "screen_color": mesh.screen_color(),
            "vertex_count": mesh.vertices().len(),
            "triangle_count": mesh.indices().len() / 3,
            "keyform_count": bmeta.map(|m| m.keyform_count).unwrap_or(0),
            "world_bounds": world_bounds,
            "uv_bounds": uv_bounds,
            "pixel_bounds": pixel_bounds
        });

        rows.push(Row {
            index: didx,
            draw_order,
            opacity,
            vertex_count: mesh.vertices().len(),
            val,
        });
    }

    match sort_by {
        "draw_order" => rows.sort_by(|a, b| {
            a.draw_order
                .partial_cmp(&b.draw_order)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.index.cmp(&b.index))
        }),
        "draw_order_desc" => rows.sort_by(|a, b| {
            b.draw_order
                .partial_cmp(&a.draw_order)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.index.cmp(&b.index))
        }),
        "opacity" => rows.sort_by(|a, b| {
            b.opacity
                .partial_cmp(&a.opacity)
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        "vertex_count" => rows.sort_by(|a, b| b.vertex_count.cmp(&a.vertex_count)),
        _ => {}
    }

    let total_matched = rows.len();
    let page: Vec<Value> = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|r| r.val)
        .collect();

    json_text_result(&json!({
        "total_drawables": meshes.len(),
        "total_matched": total_matched,
        "offset": offset,
        "returned": page.len(),
        "drawables": page
    }))
}

pub fn tool_get_live2d_drawable_details(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let inc_verts = args
        .get("include_vertices")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_uvs = args
        .get("include_uvs")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_indices = args
        .get("include_indices")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let loaded = state.resolve_target_mut(args)?;
    let tex_dims: Vec<(u32, u32)> = loaded.textures().iter().map(|t| (t.width, t.height)).collect();
    let l2d_slot_map: Vec<usize> = loaded
        .live2d
        .as_ref()
        .map(|l| (0..l.textures.len()).map(|s| l2d_slot_to_mod_tex_idx(loaded, s)).collect())
        .unwrap_or_default();

    let Some(ref mut l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let didx = if let Some(did) = args.get("drawable_id").and_then(|v| v.as_str()) {
        l2d.drawable_ids
            .iter()
            .position(|s| s == did)
            .ok_or_else(|| anyhow!("ArtMesh {:?} not found", did))?
    } else if let Some(idx) = args.get("drawable_index").and_then(|v| v.as_u64()) {
        let i = idx as usize;
        if i >= l2d.runtime.meshes().len() {
            bail!("drawable_index {} out of range", i);
        }
        i
    } else {
        bail!("Provide 'drawable_id' or 'drawable_index'");
    };

    let has_pose = args.get("motion_name").is_some()
        || args.get("expression_name").is_some()
        || args.get("parameters").is_some();

    let extract_payload = |l2d: &crate::live2d::Live2dScene| -> Result<Value> {
        let mesh = &l2d.runtime.meshes()[didx];
        let moc_struct = inspect_moc3_structure(&l2d.moc3_bytes).ok();
        let bmeta = inspect_all_moc3_drawables_meta(&l2d.moc3_bytes)
            .ok()
            .and_then(|v| v.into_iter().nth(didx));
        let p_idx = l2d.drawable_parent_parts.get(didx).copied().flatten();
        let p_id = p_idx.and_then(|pi| l2d.runtime.part_ids().get(pi).cloned());
        let tex_slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
        let mod_tex_idx = l2d_slot_map.get(tex_slot).copied().unwrap_or(tex_slot);
        let (world_bounds, uv_bounds, pixel_bounds) =
            compute_mesh_bounds_summary(mesh, tex_dims.get(mod_tex_idx).copied());

        // Build deformer ancestor chain
        let mut deformer_chain = Vec::new();
        if let Some(ref st) = moc_struct {
            let mut cur = bmeta.as_ref().and_then(|m| m.parent_deformer_idx);
            let mut guard = 0usize;
            while let Some(di) = cur {
                if let Some(dm) = st.deformers.get(di) {
                    deformer_chain.push(json!({
                        "index": dm.index,
                        "id": dm.id,
                        "type": dm.deformer_type
                    }));
                    cur = dm.parent_deformer_idx;
                } else {
                    break;
                }
                guard += 1;
                if guard > st.deformers.len().max(1) {
                    break;
                }
            }
        }

        let mut resp = json!({
            "index": didx,
            "id": l2d.drawable_ids.get(didx),
            "parent_part_index": p_idx,
            "parent_part_id": p_id,
            "parent_part_name": p_idx.map(|pi| l2d.part_display_label(pi)),
            "part_breadcrumb": p_idx.map(|pi| l2d.part_breadcrumb(pi).into_iter().map(|(_, s)| s).collect::<Vec<_>>()),
            "deformer_chain": deformer_chain,
            "texture_slot": tex_slot,
            "mod_texture_index": mod_tex_idx,
            "opacity": mesh.opacity(),
            "blend_mode": match mesh.blend_mode() {
                Moc3DrawableBlendMode::Normal => "normal",
                Moc3DrawableBlendMode::Additive => "additive",
                Moc3DrawableBlendMode::Multiplicative => "multiply",
            },
            "is_double_sided": bmeta.as_ref().map(|m| m.is_double_sided).unwrap_or(false),
            "is_inverted_mask": mesh.is_inverted_mask(),
            "is_visible": bmeta.as_ref().map(|m| m.is_visible).unwrap_or(true),
            "is_enabled": bmeta.as_ref().map(|m| m.is_enabled).unwrap_or(true),
            "mask_indices": mesh.masks(),
            "mask_ids": mesh.masks().iter().filter_map(|&mi| usize::try_from(mi).ok()).filter_map(|mi| l2d.drawable_ids.get(mi)).collect::<Vec<_>>(),
            "multiply_color": mesh.multiply_color(),
            "screen_color": mesh.screen_color(),
            "vertex_count": mesh.vertices().len(),
            "triangle_count": mesh.indices().len() / 3,
            "keyform_count": bmeta.as_ref().map(|m| m.keyform_count).unwrap_or(0),
            "keyform_opacities": bmeta.as_ref().map(|m| &m.keyform_opacities),
            "keyform_draw_orders": bmeta.as_ref().map(|m| &m.keyform_draw_orders),
            "world_bounds": world_bounds,
            "uv_bounds": uv_bounds,
            "pixel_bounds": pixel_bounds
        });

        if inc_verts {
            resp["vertices"] = json!(mesh.vertices().iter().map(|v| v.position()).collect::<Vec<_>>());
        }
        if inc_uvs {
            resp["uvs"] = json!(mesh.vertices().iter().map(|v| v.uv()).collect::<Vec<_>>());
        }
        if inc_indices {
            resp["indices"] = json!(mesh.indices());
        }
        Ok(resp)
    };

    let resp = if has_pose {
        with_live2d_pose(l2d, args, |scene, _| extract_payload(scene))?
    } else {
        extract_payload(l2d)?
    };
    json_text_result(&resp)
}

pub fn tool_inspect_live2d_moc3_structure(
    state: &mut McpState,
    args: &Value,
) -> Result<Vec<Value>> {
    let inc_deformers = args
        .get("include_deformers")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let search = args
        .get("search_deformers")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let st = inspect_moc3_structure(&l2d.moc3_bytes)?;
    let part_ids = l2d.runtime.part_ids();

    let mut resp = json!({
        "model_name": l2d.model_name,
        "version": st.version,
        "endianness": st.endianness,
        "byte_size": st.byte_size,
        "counts": {
            "parts": st.part_count,
            "deformers": st.deformer_count,
            "warp_deformers": st.warp_deformer_count,
            "rotation_deformers": st.rotation_deformer_count,
            "art_meshes": st.art_mesh_count,
            "parameters": st.parameter_count,
            "art_mesh_keyforms": st.art_mesh_keyform_count,
            "uvs": st.uv_count,
            "position_indices": st.position_index_count,
            "draw_order_groups": st.draw_order_group_count
        }
    });

    if inc_deformers {
        let defs: Vec<Value> = st
            .deformers
            .iter()
            .filter(|d| search.is_empty() || d.id.to_ascii_lowercase().contains(&search))
            .map(|d| {
                json!({
                    "index": d.index,
                    "id": d.id,
                    "type": d.deformer_type,
                    "is_visible": d.is_visible,
                    "is_enabled": d.is_enabled,
                    "parent_part_index": d.parent_part_idx,
                    "parent_part_id": d.parent_part_idx.and_then(|pi| part_ids.get(pi)),
                    "parent_deformer_index": d.parent_deformer_idx,
                    "parent_deformer_id": d.parent_deformer_idx.and_then(|di| st.deformers.get(di)).map(|p| &p.id)
                })
            })
            .collect();
        resp["deformers"] = Value::Array(defs);
    }

    json_text_result(&resp)
}

pub fn tool_inspect_live2d_motion(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let motion_name = args.get("motion_name").and_then(|v| v.as_str());
    let path_id = args.get("path_id").and_then(|v| v.as_i64());
    let search_tracks = args
        .get("search_tracks")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let inc_other = args
        .get("include_other_tracks")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let sample_count = args
        .get("sample_count")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(2, 120));
    let explicit_times: Option<Vec<f32>> = args
        .get("sample_times")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect());
    let export_path = args.get("export_motion3_path").and_then(|v| v.as_str());
    let return_m3 = args
        .get("return_motion3_json")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let loaded = state.resolve_target_mut(args)?;

    let param_disp = loaded
        .live2d
        .as_ref()
        .map(|l| l.param_display_names.clone())
        .unwrap_or_default();
    let part_disp = loaded
        .live2d
        .as_ref()
        .map(|l| l.part_display_names.clone())
        .unwrap_or_default();

    // Locate either in Live2dScene::motions or UnityModPackage::animations
    let found_motion: Option<Live2dMotion> = if let Some(pid) = path_id {
        loaded
            .unity
            .as_ref()
            .and_then(|u| u.animations.iter().find(|a| a.path_id == pid).cloned())
            .map(Live2dMotion::Unity)
    } else if let Some(mname) = motion_name {
        loaded
            .live2d
            .as_ref()
            .and_then(|l| {
                l.motions
                    .iter()
                    .find(|m| m.name().eq_ignore_ascii_case(mname))
                    .cloned()
            })
            .or_else(|| {
                loaded
                    .unity
                    .as_ref()
                    .and_then(|u| {
                        u.animations
                            .iter()
                            .find(|a| a.name.eq_ignore_ascii_case(mname))
                            .cloned()
                    })
                    .map(Live2dMotion::Unity)
            })
    } else {
        loaded
            .live2d
            .as_ref()
            .and_then(|l| l.motions.first().cloned())
            .or_else(|| {
                loaded
                    .unity
                    .as_ref()
                    .and_then(|u| u.animations.first().cloned())
                    .map(Live2dMotion::Unity)
            })
    };

    let Some(motion) = found_motion else {
        bail!("Motion/AnimationClip not found (motion_name={:?}, path_id={:?})", motion_name, path_id);
    };

    let duration = motion.duration();
    let times_to_sample: Vec<f32> = if let Some(ts) = explicit_times {
        ts
    } else if let Some(sc) = sample_count {
        (0..sc)
            .map(|i| {
                if sc <= 1 {
                    0.0
                } else {
                    (i as f32 / (sc - 1) as f32) * duration
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let (source_kind, clip_pid, sample_rate, tracks_json): (&str, Option<i64>, f32, Vec<Value>) =
        match &motion {
            Live2dMotion::Unity(clip) => {
                let mut rows = Vec::new();
                for tr in &clip.tracks {
                    let (kind, target_id, disp_name) = match &tr.target {
                        ClipTrackTarget::Parameter(id) => (
                            "Parameter",
                            id.clone(),
                            param_disp.get(id).cloned(),
                        ),
                        ClipTrackTarget::PartOpacity(id) => (
                            "PartOpacity",
                            id.clone(),
                            part_disp.get(id).cloned(),
                        ),
                        ClipTrackTarget::Other { path, attribute } => {
                            if !inc_other {
                                continue;
                            }
                            ("Other", format!("{}::{}", path, attribute), None)
                        }
                    };
                    if !search_tracks.is_empty() {
                        let hit = target_id.to_ascii_lowercase().contains(&search_tracks)
                            || disp_name
                                .as_deref()
                                .is_some_and(|s| s.to_ascii_lowercase().contains(&search_tracks));
                        if !hit {
                            continue;
                        }
                    }
                    let curve_type = match &tr.curve {
                        CurveData::Streamed(_) => "streamed",
                        CurveData::Dense { .. } => "dense",
                        CurveData::Constant(_) => "constant",
                        CurveData::FloatKeys(_) => "float_keys",
                    };
                    let eval_n = 24usize;
                    let mut min_v = f32::INFINITY;
                    let mut max_v = f32::NEG_INFINITY;
                    for s in 0..=eval_n {
                        let t = (s as f32 / eval_n as f32) * duration;
                        let v = tr.curve.evaluate(t);
                        if v.is_finite() {
                            min_v = min_v.min(v);
                            max_v = max_v.max(v);
                        }
                    }
                    let start_v = tr.curve.evaluate(0.0);
                    let end_v = tr.curve.evaluate(duration);
                    let mut row = json!({
                        "target_kind": kind,
                        "target_id": target_id,
                        "display_name": disp_name,
                        "curve_type": curve_type,
                        "start_value": start_v,
                        "end_value": end_v,
                        "min_value": if min_v.is_finite() { min_v } else { 0.0 },
                        "max_value": if max_v.is_finite() { max_v } else { 0.0 }
                    });
                    if !times_to_sample.is_empty() {
                        let samples: Vec<Value> = times_to_sample
                            .iter()
                            .map(|&t| json!([t, tr.curve.evaluate(t)]))
                            .collect();
                        row["samples"] = Value::Array(samples);
                    }
                    rows.push(row);
                }
                ("unity_animation_clip", Some(clip.path_id), clip.sample_rate, rows)
            }
            Live2dMotion::Cubism { raw_json, .. } => {
                let mut rows = Vec::new();
                let mut fps = 30.0f32;
                if let Ok(doc) = serde_json::from_str::<Value>(raw_json) {
                    if let Some(f) = doc
                        .get("Meta")
                        .and_then(|m| m.get("Fps"))
                        .and_then(|v| v.as_f64())
                    {
                        fps = f as f32;
                    }
                    if let Some(curves) = doc.get("Curves").and_then(|c| c.as_array()) {
                        for c in curves {
                            let kind = c.get("Target").and_then(|v| v.as_str()).unwrap_or("Parameter");
                            let id = c.get("Id").and_then(|v| v.as_str()).unwrap_or("");
                            let disp_name = match kind {
                                "Parameter" => param_disp.get(id).cloned(),
                                "PartOpacity" => part_disp.get(id).cloned(),
                                _ => None,
                            };
                            if !search_tracks.is_empty() {
                                let hit = id.to_ascii_lowercase().contains(&search_tracks)
                                    || disp_name
                                        .as_deref()
                                        .is_some_and(|s| s.to_ascii_lowercase().contains(&search_tracks));
                                if !hit {
                                    continue;
                                }
                            }
                            let segs = c
                                .get("Segments")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0);
                            rows.push(json!({
                                "target_kind": kind,
                                "target_id": id,
                                "display_name": disp_name,
                                "curve_type": "motion3_segments",
                                "segment_values_count": segs
                            }));
                        }
                    }
                }
                ("cubism_motion3", None, fps, rows)
            }
        };

    let motion3_text = if export_path.is_some() || return_m3 {
        Some(motion.to_motion3_json())
    } else {
        None
    };

    if let (Some(ep), Some(ref txt)) = (export_path, &motion3_text) {
        let p = Path::new(ep);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(p, txt)?;
    }

    let mut resp = json!({
        "name": motion.name(),
        "source": source_kind,
        "path_id": clip_pid,
        "duration": duration,
        "sample_rate": sample_rate,
        "loop": motion.is_looping_default(),
        "track_count": tracks_json.len(),
        "tracks": tracks_json,
        "exported_motion3_path": export_path
    });
    if return_m3 {
        resp["motion3_json"] = json!(motion3_text);
    }
    json_text_result(&resp)
}

pub fn tool_list_texture_regions(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let tex_idx = args
        .get("texture_index")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let mode = match args
        .get("grouping")
        .and_then(|v| v.as_str())
        .unwrap_or("part")
        .to_ascii_lowercase()
        .as_str()
    {
        "mesh" | "drawable" => RegionGroupingMode::ByMesh,
        _ => RegionGroupingMode::ByPart,
    };
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let (loaded, sess_opt) = state.resolve_target_with_session_mut(args)?;
    let tex = loaded
        .textures()
        .get(tex_idx)
        .ok_or_else(|| anyhow!("Texture index {} out of range", tex_idx))?;
    let tex_name = tex.name.clone();
    let (tw, th) = (tex.width, tex.height);

    let regions = extract_texture_regions(loaded, tex_idx, mode);
    let items: Vec<Value> = regions
        .iter()
        .filter(|r| {
            if search.is_empty() {
                return true;
            }
            r.label.to_ascii_lowercase().contains(&search)
                || r.sub_label.to_ascii_lowercase().contains(&search)
                || r.part_id
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&search))
        })
        .map(|r| {
            json!({
                "region_id": r.id,
                "label": r.label,
                "sub_label": r.sub_label,
                "part_id": r.part_id,
                "part_name": r.part_name,
                "part_breadcrumb": r.part_breadcrumb.iter().map(|(_, s)| s).collect::<Vec<_>>(),
                "drawable_count": r.drawable_indices.len(),
                "triangle_count": r.uv_triangles.len(),
                "pixel_bounds": r.pixel_bounds,
                "pixel_size": [
                    r.pixel_bounds[2].saturating_sub(r.pixel_bounds[0]),
                    r.pixel_bounds[3].saturating_sub(r.pixel_bounds[1])
                ],
                "uv_bounds": r.uv_bounds
            })
        })
        .collect();

    let mut resp = json!({
        "texture_index": tex_idx,
        "texture_name": tex_name,
        "texture_size": [tw, th],
        "grouping": match mode { RegionGroupingMode::ByPart => "part", RegionGroupingMode::ByMesh => "mesh" },
        "region_count": items.len(),
        "regions": items
    });

    if let Some(sess) = sess_opt {
        if let Some(sprites) = sess.loose_sprites.get(&tex_idx) {
            if !sprites.is_empty() {
                resp["loose_sprites"] = json!(sprites.iter().map(|sp| json!({
                    "id": sp.id,
                    "name": sp.name,
                    "size": [sp.width, sp.height],
                    "rect_in_atlas": sp.rect_in_atlas,
                    "uv_rect": sp.uv_rect(tw, th)
                })).collect::<Vec<_>>());
            }
        }
    }

    json_text_result(&resp)
}

pub fn tool_pick_live2d_point(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let alpha_threshold = args
        .get("alpha_threshold")
        .and_then(|v| v.as_u64())
        .unwrap_or(16)
        .min(255) as u8;
    let include_hidden = args
        .get("include_hidden")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let loaded = state.resolve_target_mut(args)?;
    let tex_slot_to_mod: Vec<usize> = loaded
        .live2d
        .as_ref()
        .map(|l| (0..l.textures.len()).map(|s| l2d_slot_to_mod_tex_idx(loaded, s)).collect())
        .unwrap_or_default();
    let Some(ref mut l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let result = with_live2d_pose(l2d, args, |scene, applied| {
        let render_opts = build_live2d_render_options(scene, args, &applied)?;
        let cam_bounds = compute_live2d_camera_bounds(scene, &render_opts);

        let world_pos = if let Some(warr) = args.get("world").and_then(|v| v.as_array()) {
            if warr.len() < 2 {
                bail!("'world' must be [wx, wy]");
            }
            [
                warr[0].as_f64().unwrap_or(0.0) as f32,
                warr[1].as_f64().unwrap_or(0.0) as f32,
            ]
        } else if let Some(parr) = args.get("pixel").and_then(|v| v.as_array()) {
            if parr.len() < 2 {
                bail!("'pixel' must be [x, y]");
            }
            screen_pixel_to_live2d_world(
                cam_bounds,
                render_opts.width,
                render_opts.height,
                parr[0].as_f64().unwrap_or(0.0) as f32,
                parr[1].as_f64().unwrap_or(0.0) as f32,
            )
        } else if let Some(narr) = args.get("normalized").and_then(|v| v.as_array()) {
            if narr.len() < 2 {
                bail!("'normalized' must be [nx, ny] in 0..1");
            }
            let px = narr[0].as_f64().unwrap_or(0.5) as f32 * render_opts.width as f32;
            let py = narr[1].as_f64().unwrap_or(0.5) as f32 * render_opts.height as f32;
            screen_pixel_to_live2d_world(cam_bounds, render_opts.width, render_opts.height, px, py)
        } else {
            bail!("Provide 'pixel' [x,y], 'normalized' [nx,ny], or 'world' [wx,wy]");
        };

        let raw_hits = scene.pick_all_drawables_at_world(world_pos, alpha_threshold, include_hidden);
        let meshes = scene.runtime.meshes();
        let part_ids = scene.runtime.part_ids();
        let hits: Vec<Value> = raw_hits
            .into_iter()
            .filter(|(didx, _, _, _)| !render_opts.hide_drawables.contains(didx))
            .map(|(didx, p_idx, uv, alpha)| {
                let mesh = &meshes[didx];
                let slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
                let mod_tex_idx = tex_slot_to_mod.get(slot).copied().unwrap_or(slot);
                let tex_px = scene.textures.get(slot).map(|t| {
                    [
                        (uv[0] * t.width as f32).round() as u32,
                        (uv[1] * t.height as f32).round() as u32,
                    ]
                });
                json!({
                    "drawable_index": didx,
                    "drawable_id": scene.drawable_ids.get(didx),
                    "part_index": p_idx,
                    "part_id": p_idx.and_then(|pi| part_ids.get(pi)),
                    "part_name": p_idx.map(|pi| scene.part_display_label(pi)),
                    "part_breadcrumb": p_idx.map(|pi| scene.part_breadcrumb(pi).into_iter().map(|(_, s)| s).collect::<Vec<_>>()),
                    "opacity": mesh.opacity(),
                    "sampled_alpha": alpha,
                    "texture_slot": slot,
                    "mod_texture_index": mod_tex_idx,
                    "uv": uv,
                    "pixel_in_texture": tex_px
                })
            })
            .collect();

        Ok(json!({
            "world_pos": world_pos,
            "camera_bounds": cam_bounds,
            "viewport_size": [render_opts.width, render_opts.height],
            "hit_count": hits.len(),
            "top_hit": hits.first().cloned(),
            "hits": hits
        }))
    })?;

    json_text_result(&result)
}

pub fn tool_hit_test_texture_uv(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let textures = loaded.textures();
    if textures.is_empty() {
        bail!("No textures found in target mod");
    }

    let tex_idx = if let Some(name) = args.get("texture_name").and_then(|v| v.as_str()) {
        textures
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Texture {:?} not found", name))?
    } else {
        args.get("texture_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize
    };
    let tex = textures
        .get(tex_idx)
        .ok_or_else(|| anyhow!("Texture index {} out of range ({})", tex_idx, textures.len()))?;
    let (tw, th) = (tex.width.max(1), tex.height.max(1));

    let (u, v, px, py) = if let Some(parr) = args.get("pixel").and_then(|v| v.as_array()) {
        if parr.len() < 2 {
            bail!("'pixel' must be [x, y]");
        }
        let x = parr[0].as_f64().unwrap_or(0.0) as f32;
        let y = parr[1].as_f64().unwrap_or(0.0) as f32;
        ((x + 0.5) / tw as f32, (y + 0.5) / th as f32, x.clamp(0.0, (tw - 1) as f32) as u32, y.clamp(0.0, (th - 1) as f32) as u32)
    } else if let Some(uvarr) = args.get("uv").and_then(|v| v.as_array()) {
        if uvarr.len() < 2 {
            bail!("'uv' must be [u, v]");
        }
        let u = uvarr[0].as_f64().unwrap_or(0.0) as f32;
        let v = uvarr[1].as_f64().unwrap_or(0.0) as f32;
        (
            u,
            v,
            ((u.clamp(0.0, 1.0) * (tw - 1) as f32).round() as u32).min(tw - 1),
            ((v.clamp(0.0, 1.0) * (th - 1) as f32).round() as u32).min(th - 1),
        )
    } else {
        bail!("Provide 'pixel' [x, y] or 'uv' [u, v]");
    };

    let idx4 = ((py as usize) * (tw as usize) + (px as usize)) * 4;
    let rgba_px = if idx4 + 4 <= tex.rgba.len() {
        [tex.rgba[idx4], tex.rgba[idx4 + 1], tex.rgba[idx4 + 2], tex.rgba[idx4 + 3]]
    } else {
        [0, 0, 0, 0]
    };

    let mode = match args
        .get("grouping")
        .and_then(|v| v.as_str())
        .unwrap_or("mesh")
        .to_ascii_lowercase()
        .as_str()
    {
        "part" => RegionGroupingMode::ByPart,
        _ => RegionGroupingMode::ByMesh,
    };

    let regions = extract_texture_regions(loaded, tex_idx, mode);
    let hit_indices = hit_test_uv_regions(&regions, u, v);
    let hits: Vec<Value> = hit_indices
        .into_iter()
        .map(|ri| {
            let r = &regions[ri];
            json!({
                "region_id": r.id,
                "label": r.label,
                "sub_label": r.sub_label,
                "part_id": r.part_id,
                "part_name": r.part_name,
                "part_breadcrumb": r.part_breadcrumb.iter().map(|(_, s)| s).collect::<Vec<_>>(),
                "pixel_bounds": r.pixel_bounds,
                "uv_bounds": r.uv_bounds
            })
        })
        .collect();

    let _ = mod_tex_idx_to_l2d_slot;
    json_text_result(&json!({
        "texture_index": tex_idx,
        "texture_name": tex.name,
        "texture_size": [tw, th],
        "pixel": [px, py],
        "uv": [u, v],
        "pixel_rgba": rgba_px,
        "hit_count": hits.len(),
        "hits": hits
    }))
}

fn compute_mesh_bounds_summary(
    mesh: &mocari::moc3::Moc3DrawableMesh,
    tex_dims: Option<(u32, u32)>,
) -> (Option<[f32; 4]>, Option<[f32; 4]>, Option<[u32; 4]>) {
    if mesh.vertices().is_empty() || mesh.indices().is_empty() {
        return (None, None, None);
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut min_u = f32::INFINITY;
    let mut min_v = f32::INFINITY;
    let mut max_u = f32::NEG_INFINITY;
    let mut max_v = f32::NEG_INFINITY;

    for v in mesh.vertices() {
        let [x, y] = v.position();
        let [u, tv] = v.uv();
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        if u.is_finite() && tv.is_finite() {
            min_u = min_u.min(u.clamp(0.0, 1.0));
            min_v = min_v.min(tv.clamp(0.0, 1.0));
            max_u = max_u.max(u.clamp(0.0, 1.0));
            max_v = max_v.max(tv.clamp(0.0, 1.0));
        }
    }
    let wb = if min_x.is_finite() {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    };
    let uvb = if min_u.is_finite() {
        Some([min_u, min_v, max_u, max_v])
    } else {
        None
    };
    let pxb = match (uvb, tex_dims) {
        (Some(ub), Some((tw, th))) => Some(uv_bounds_to_pixel_bounds(ub, tw.max(1), th.max(1), 0)),
        _ => None,
    };
    (wb, uvb, pxb)
}
