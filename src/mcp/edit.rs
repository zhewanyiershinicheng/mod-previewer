use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::Path;

use crate::atlas::LooseAtlasSprite;
use crate::editor::{
    apply_region_edit_layer_rgba, apply_texture_adjustments_rgba, extract_region_for_live2d_part,
    extract_texture_regions, mod_tex_idx_to_l2d_slot, ModEditSession, RegionEditLayer,
    RegionGroupingMode, TextureAdjustments,
};
use crate::live2d::moc3_edit::{
    inspect_all_moc3_drawables_meta, inspect_moc3_structure, ArtMeshEdit, Moc3ParameterEdit,
    NewArtMeshSpec,
};
use crate::mod_loader::{load_mod_from_path, LoadedMod};
use crate::unity::writer::BundleCompression;

use super::inspect::find_unity_asset;
use super::state::McpState;
use super::{base64_decode, json_text_result, require_str};

pub struct ApplyEditsReport {
    pub actions: Vec<String>,
    pub sprite_reports: Vec<Value>,
}

/// Unified editing engine shared by `patch_mod`, `patch_unity_mod`, and `edit_session_apply`.
/// Operates cleanly on ALL mod kinds (UnityFS, `.assets`, Standalone Live2D, Standalone Images).
pub fn apply_edits_to_session(
    working: &mut LoadedMod,
    session: &mut ModEditSession,
    args: &Value,
) -> Result<ApplyEditsReport> {
    let mut actions: Vec<String> = Vec::new();
    let mut sprite_reports: Vec<Value> = Vec::new();

    // 0. Optional base .moc3 replacement applied first before structural edits
    if let Some(moc_p) = args.get("replace_moc3_path").and_then(|v| v.as_str()) {
        session.replace_moc3_from_file(working, Path::new(moc_p))?;
        actions.push(format!("replace moc3 ← {}", moc_p));
    }

    // 1. Standalone texture page add/delete operations
    if let Some(arr) = args.get("texture_page_operations").and_then(|v| v.as_array()) {
        for item in arr {
            let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
            match op {
                "add_page" => {
                    let img_p = item
                        .get("image_path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("texture_page_operations add_page requires 'image_path'"))?;
                    let (idx, w, h) = session.add_new_texture_page(working, Path::new(img_p))?;
                    actions.push(format!("texture_page add #{} ({}x{}) ← {}", idx, w, h, img_p));
                }
                "delete_page" => {
                    let tidx = item
                        .get("texture_index")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| anyhow!("texture_page_operations delete_page requires 'texture_index'"))?
                        as usize;
                    let nm = session.delete_texture_page(working, tidx)?;
                    actions.push(format!("texture_page delete #{} '{}'", tidx, nm));
                }
                other => bail!("Unsupported texture_page_operations op: {:?}", other),
            }
        }
    }

    // 2. Atlas operations (add_sprite / repack / remove_sprite)
    let mut added_sprites: Vec<(usize, LooseAtlasSprite, u32, u32)> = Vec::new();
    if let Some(arr) = args.get("atlas_operations").and_then(|v| v.as_array()) {
        for item in arr {
            let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
            let tex_idx = item
                .get("texture_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            match op {
                "add_sprite" => {
                    let img_p = item
                        .get("image_path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("atlas_operations add_sprite requires 'image_path'"))?;
                    let (sp, nw, nh) =
                        session.add_sprite_to_existing_atlas(working, tex_idx, Path::new(img_p))?;
                    let uv = sp.uv_rect(nw, nh);
                    sprite_reports.push(json!({
                        "sprite_index": added_sprites.len(),
                        "id": sp.id,
                        "name": sp.name,
                        "texture_index": tex_idx,
                        "atlas_size": [nw, nh],
                        "rect_in_atlas": sp.rect_in_atlas,
                        "uv_rect": uv
                    }));
                    actions.push(format!(
                        "atlas #{} add_sprite '{}' ({}x{}) → repacked {}x{} at {:?}",
                        tex_idx, sp.name, sp.width, sp.height, nw, nh, sp.rect_in_atlas
                    ));
                    added_sprites.push((tex_idx, sp, nw, nh));
                }
                "repack" => {
                    let allow_shrink = item
                        .get("allow_shrink")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let (nw, nh, cnt) = session.repack_atlas_now(working, tex_idx, allow_shrink)?;
                    actions.push(format!(
                        "atlas #{} repack ({} islands) → {}x{}",
                        tex_idx, cnt, nw, nh
                    ));
                }
                "remove_sprite" => {
                    let sid = item
                        .get("sprite_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("atlas_operations remove_sprite requires 'sprite_id'"))?;
                    let (nw, nh) = session.remove_loose_sprite_from_atlas(working, tex_idx, sid)?;
                    actions.push(format!(
                        "atlas #{} remove_sprite '{}' → {}x{}",
                        tex_idx, sid, nw, nh
                    ));
                }
                other => bail!("Unsupported atlas_operations op: {:?}", other),
            }
        }
    }

    // 3. Live2D Part edits (add / edit / rename / delete)
    if let Some(arr) = args.get("live2d_part_edits").and_then(|v| v.as_array()) {
        for item in arr {
            let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
            match op {
                "add" => {
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("live2d_part_edits add requires 'id'"))?;
                    let disp = item.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                    let parent_idx = resolve_opt_part_idx(working, item.get("parent_part_id"))?.flatten();
                    let idx = session.add_live2d_part(working, id, disp, parent_idx)?;
                    actions.push(format!("part add '{}' (#{})", id, idx));
                }
                "edit" | "rename" => {
                    let pid = item
                        .get("part_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("live2d_part_edits edit requires 'part_id'"))?;
                    let part_idx = working
                        .live2d
                        .as_ref()
                        .and_then(|l| l.runtime.part_index(pid))
                        .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
                    let new_id = item.get("new_id").and_then(|v| v.as_str());
                    let new_disp = item.get("display_name").and_then(|v| v.as_str());
                    let new_parent = resolve_opt_part_idx(working, item.get("parent_part_id"))?;
                    session.edit_live2d_part(working, part_idx, new_id, new_disp, new_parent)?;
                    actions.push(format!("part edit '{}'", pid));
                }
                "delete" => {
                    let pid = item
                        .get("part_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("live2d_part_edits delete requires 'part_id'"))?;
                    let part_idx = working
                        .live2d
                        .as_ref()
                        .and_then(|l| l.runtime.part_index(pid))
                        .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
                    let repack = item
                        .get("repack_atlas")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let del_cnt = session.delete_live2d_part(working, part_idx, repack)?;
                    actions.push(format!(
                        "part delete '{}' (removed {} meshes, repack={})",
                        pid, del_cnt, repack
                    ));
                }
                other => bail!("Unsupported live2d_part_edits op: {:?}", other),
            }
        }
    }

    // 4. Live2D ArtMesh edits (add / edit / delete)
    if let Some(arr) = args.get("live2d_mesh_edits").and_then(|v| v.as_array()) {
        for item in arr {
            let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
            match op {
                "add" => {
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("live2d_mesh_edits add requires 'id'"))?;
                    let parent_part_idx =
                        resolve_opt_part_idx(working, item.get("parent_part_id"))?.flatten();
                    let parent_deformer_idx = resolve_deformer_target(working, item)?.flatten();

                    let (tex_idx, uv_rect, aspect) =
                        if let Some(si) = item.get("sprite_index").and_then(|v| v.as_u64()) {
                            resolve_added_sprite(working, session, &added_sprites, si as usize)?
                        } else {
                            let tidx = item
                                .get("texture_index")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize;
                            let uv = parse_f32_4(item.get("uv_rect")).unwrap_or([0.0, 0.0, 1.0, 1.0]);
                            let (tw, th) = working
                                .textures()
                                .get(tidx)
                                .map(|t| (t.width.max(1) as f32, t.height.max(1) as f32))
                                .unwrap_or((1.0, 1.0));
                            let asp = (((uv[2] - uv[0]).abs() * tw).max(1.0))
                                / (((uv[3] - uv[1]).abs() * th).max(1.0));
                            (tidx, uv, asp)
                        };

                    let l2d_slot = mod_tex_idx_to_l2d_slot(working, tex_idx).unwrap_or(0) as i32;
                    let world_rect = if let Some(wr) = parse_f32_4(item.get("world_rect")) {
                        wr
                    } else {
                        let scale = item.get("scale").and_then(|v| v.as_f64()).unwrap_or(0.35) as f32;
                        let b = working
                            .live2d
                            .as_ref()
                            .map(|l| l.model_bounds)
                            .unwrap_or([-1.0, -1.0, 1.0, 1.0]);
                        let cx = (b[0] + b[2]) * 0.5;
                        let cy = (b[1] + b[3]) * 0.5;
                        let half_h = (b[3] - b[1]).max(0.2) * 0.5 * scale.clamp(0.05, 1.5);
                        let half_w = half_h * aspect.clamp(0.1, 10.0);
                        [cx - half_w, cy - half_h, cx + half_w, cy + half_h]
                    };

                    let spec = NewArtMeshSpec {
                        id: id.to_string(),
                        parent_part_idx,
                        parent_deformer_idx,
                        texture_index: l2d_slot,
                        world_rect,
                        uv_rect,
                        draw_order: item.get("draw_order").and_then(|v| v.as_f64()).unwrap_or(900.0) as f32,
                        opacity: item.get("opacity").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                        blend_flags: item.get("blend_mode").and_then(|v| v.as_u64()).unwrap_or(0) as u8,
                    };
                    let new_idx = session.add_live2d_mesh(working, spec)?;
                    actions.push(format!("mesh add '{}' (#{})", id, new_idx));
                }
                "edit" => {
                    let (mesh_idx, mesh_label) = resolve_drawable_idx(working, item)?;
                    let mut edit = ArtMeshEdit::default();
                    edit.new_id = item.get("new_id").and_then(|v| v.as_str()).map(|s| s.to_string());
                    edit.parent_part_idx = resolve_opt_part_idx(working, item.get("parent_part_id"))?;
                    edit.parent_deformer_idx = resolve_deformer_target(working, item)?;

                    if let Some(si) = item.get("sprite_index").and_then(|v| v.as_u64()) {
                        let (tidx, uv_rect, _) =
                            resolve_added_sprite(working, session, &added_sprites, si as usize)?;
                        let slot = mod_tex_idx_to_l2d_slot(working, tidx).unwrap_or(0) as i32;
                        edit.texture_index = Some(slot);
                        edit.uv_rect_set = Some(uv_rect);
                    } else {
                        if let Some(tidx) = item.get("texture_index").and_then(|v| v.as_u64()) {
                            let slot =
                                mod_tex_idx_to_l2d_slot(working, tidx as usize).unwrap_or(0) as i32;
                            edit.texture_index = Some(slot);
                        }
                        edit.uv_rect_set = parse_f32_4(item.get("uv_rect"));
                    }

                    edit.blend_mode = item.get("blend_mode").and_then(|v| v.as_u64()).map(|v| v as u8);
                    edit.is_visible = item.get("is_visible").and_then(|v| v.as_bool());
                    edit.is_enabled = item.get("is_enabled").and_then(|v| v.as_bool());
                    edit.is_double_sided = item.get("is_double_sided").and_then(|v| v.as_bool());
                    edit.is_inverted_mask = item.get("is_inverted_mask").and_then(|v| v.as_bool());
                    edit.clear_masks = item.get("clear_masks").and_then(|v| v.as_bool()).unwrap_or(false);
                    if let Some(src_did) = item.get("copy_masks_from").and_then(|v| v.as_str()) {
                        let src_idx = working
                            .live2d
                            .as_ref()
                            .and_then(|l| l.drawable_ids.iter().position(|s| s == src_did))
                            .ok_or_else(|| anyhow!("copy_masks_from ArtMesh {:?} not found", src_did))?;
                        edit.copy_masks_from = Some(src_idx);
                    }
                    edit.opacity_set = item.get("opacity").and_then(|v| v.as_f64()).map(|v| v as f32);
                    edit.opacity_scale = item.get("opacity_scale").and_then(|v| v.as_f64()).map(|v| v as f32);
                    edit.draw_order_set = item.get("draw_order").and_then(|v| v.as_f64()).map(|v| v as f32);
                    edit.draw_order_delta = item.get("draw_order_delta").and_then(|v| v.as_f64()).map(|v| v as f32);
                    edit.translate_xy = parse_f32_2(item.get("translate_xy"));
                    edit.scale_xy = parse_f32_2(item.get("scale_xy"));
                    edit.rotate_deg = item.get("rotate_deg").and_then(|v| v.as_f64()).map(|v| v as f32);
                    edit.set_vertices = parse_vec_f32_2(item.get("set_vertices"));
                    edit.set_uvs = parse_vec_f32_2(item.get("set_uvs"));

                    session.edit_live2d_mesh(working, mesh_idx, edit)?;
                    actions.push(format!("mesh edit '{}'", mesh_label));
                }
                "delete" => {
                    let (mesh_idx, mesh_label) = resolve_drawable_idx(working, item)?;
                    let repack = item
                        .get("repack_atlas")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    session.delete_live2d_mesh(working, mesh_idx, repack)?;
                    actions.push(format!("mesh delete '{}' (repack={})", mesh_label, repack));
                }
                other => bail!("Unsupported live2d_mesh_edits op: {:?}", other),
            }
        }
    }

    // 5. Live2D Parameter binary edits (min/max/default/rename/display_name)
    if let Some(arr) = args.get("live2d_parameter_edits").and_then(|v| v.as_array()) {
        for item in arr {
            let pid = item
                .get("parameter_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("live2d_parameter_edits item requires 'parameter_id'"))?;
            let param_idx = working
                .live2d
                .as_ref()
                .and_then(|l| l.runtime.parameter_index(pid))
                .ok_or_else(|| anyhow!("Parameter {:?} not found", pid))?;
            let edit = Moc3ParameterEdit {
                new_id: item.get("new_id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                min_value: item.get("min").and_then(|v| v.as_f64()).map(|v| v as f32),
                max_value: item.get("max").and_then(|v| v.as_f64()).map(|v| v as f32),
                default_value: item.get("default").and_then(|v| v.as_f64()).map(|v| v as f32),
            };
            let disp = item.get("display_name").and_then(|v| v.as_str());
            let eff_id = session.edit_live2d_parameter(working, param_idx, edit, disp)?;
            actions.push(format!("parameter edit '{}'", eff_id));
        }
    }

    // 6. Texture replacements / color adjustments / pixel-rect paste_images / UV-masked region_edits
    if let Some(arr) = args.get("replace_textures").and_then(|v| v.as_array()) {
        for item in arr {
            let (tex_idx, tex_name, tex_w, tex_h, tex_rgba) = {
                let textures = working.textures();
                if textures.is_empty() {
                    bail!("Target mod contains no textures");
                }
                if let Some(pid) = item.get("path_id").and_then(|v| v.as_i64()) {
                    let (i, t) = textures
                        .iter()
                        .enumerate()
                        .find(|(_, t)| t.path_id == pid)
                        .ok_or_else(|| anyhow!("Texture PathID {} not found", pid))?;
                    (i, t.name.clone(), t.width, t.height, t.rgba.clone())
                } else if let Some(name) = item.get("texture_name").and_then(|v| v.as_str()) {
                    let (i, t) = textures
                        .iter()
                        .enumerate()
                        .find(|(_, t)| t.name.eq_ignore_ascii_case(name))
                        .ok_or_else(|| anyhow!("Texture {:?} not found", name))?;
                    (i, t.name.clone(), t.width, t.height, t.rgba.clone())
                } else {
                    let idx = item
                        .get("texture_index")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let t = textures
                        .get(idx)
                        .ok_or_else(|| anyhow!("Texture index {} out of range", idx))?;
                    (idx, t.name.clone(), t.width, t.height, t.rgba.clone())
                }
            };

            let (w, h, base_rgba) = if let Some(img_p) = item.get("image_path").and_then(|v| v.as_str()) {
                let img = image::open(img_p)?.to_rgba8();
                let (iw, ih) = img.dimensions();
                (iw, ih, img.into_raw())
            } else {
                (tex_w, tex_h, tex_rgba)
            };

            let adj = TextureAdjustments {
                brightness: item.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                contrast: item.get("contrast").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                saturation: item.get("saturation").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                hue_deg: item.get("hue_deg").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                alpha_scale: item.get("alpha_scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                flip_h: item.get("flip_h").and_then(|v| v.as_bool()).unwrap_or(false),
                flip_v: item.get("flip_v").and_then(|v| v.as_bool()).unwrap_or(false),
            };
            let mut final_rgba = apply_texture_adjustments_rgba(w, h, &base_rgba, &adj);

            // Optional direct pixel-rect image pasting
            if let Some(pastes) = item.get("paste_images").and_then(|v| v.as_array()) {
                for ps in pastes {
                    let img_p = ps
                        .get("image_path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("paste_images item requires 'image_path'"))?;
                    let dx = ps.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let dy = ps.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let alpha_blend = ps.get("alpha_blend").and_then(|v| v.as_bool()).unwrap_or(true);
                    let mut pimg = image::open(img_p)?.to_rgba8();
                    let (pw, ph) = pimg.dimensions();
                    let target_w = ps.get("width").and_then(|v| v.as_u64()).map(|v| v as u32).unwrap_or(pw).max(1);
                    let target_h = ps.get("height").and_then(|v| v.as_u64()).map(|v| v as u32).unwrap_or(ph).max(1);
                    if target_w != pw || target_h != ph {
                        pimg = image::imageops::resize(
                            &pimg,
                            target_w,
                            target_h,
                            image::imageops::FilterType::CatmullRom,
                        );
                    }
                    composite_paste_rgba(&mut final_rgba, w, h, pimg.as_raw(), target_w, target_h, dx, dy, alpha_blend);
                    actions.push(format!(
                        "paste '{}' ({}x{}) at ({},{}) onto texture '{}'",
                        img_p, target_w, target_h, dx, dy, tex_name
                    ));
                }
            }

            // Optional localized UV-masked region edits
            if let Some(reg_edits) = item.get("region_edits").and_then(|v| v.as_array()) {
                let part_regions = extract_texture_regions(working, tex_idx, RegionGroupingMode::ByPart);
                let mesh_regions = extract_texture_regions(working, tex_idx, RegionGroupingMode::ByMesh);

                for re in reg_edits {
                    let target_region = if let Some(pid) = re.get("part_id").and_then(|v| v.as_str()) {
                        if let Some(p_idx) = working.live2d.as_ref().and_then(|l| l.runtime.part_index(pid)) {
                            extract_region_for_live2d_part(working, tex_idx, p_idx)
                        } else {
                            None
                        }
                    } else if let Some(did) = re.get("drawable_id").and_then(|v| v.as_str()) {
                        mesh_regions.iter().find(|r| r.label.eq_ignore_ascii_case(did)).cloned()
                    } else if let Some(rid) = re.get("region_id").and_then(|v| v.as_str()) {
                        part_regions
                            .iter()
                            .chain(mesh_regions.iter())
                            .find(|r| r.id == rid)
                            .cloned()
                    } else {
                        bail!("region_edits item requires 'part_id', 'drawable_id', or 'region_id'");
                    };

                    let region = target_region.ok_or_else(|| {
                        anyhow!("Matching UV texture region not found on texture #{}", tex_idx)
                    })?;

                    let mut layer = RegionEditLayer::from_region(&region);
                    layer.pad_px = re.get("pad_px").and_then(|v| v.as_u64()).unwrap_or(2) as u32;
                    layer.feather_px = re.get("feather_px").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                    layer.erase_transparent = re.get("erase_transparent").and_then(|v| v.as_bool()).unwrap_or(false);
                    layer.adjustments = TextureAdjustments {
                        brightness: re.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        contrast: re.get("contrast").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                        saturation: re.get("saturation").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                        hue_deg: re.get("hue_deg").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        alpha_scale: re.get("alpha_scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                        flip_h: re.get("flip_h").and_then(|v| v.as_bool()).unwrap_or(false),
                        flip_v: re.get("flip_v").and_then(|v| v.as_bool()).unwrap_or(false),
                    };
                    if let Some(arr_rgb) = re.get("tint_rgb").and_then(|v| v.as_array()) {
                        if arr_rgb.len() >= 3 {
                            layer.tint_rgb = [
                                arr_rgb[0].as_f64().unwrap_or(1.0) as f32,
                                arr_rgb[1].as_f64().unwrap_or(1.0) as f32,
                                arr_rgb[2].as_f64().unwrap_or(1.0) as f32,
                            ];
                        }
                    }
                    layer.tint_strength = re.get("tint_strength").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;

                    if let Some(img_p) = re.get("image_path").and_then(|v| v.as_str()) {
                        let img = image::open(img_p)?.to_rgba8();
                        let (rw, rh) = img.dimensions();
                        let fit = re
                            .get("fit_to_bounds")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(!(rw == w && rh == h));
                        layer.replacement_image = Some((rw, rh, img.into_raw(), fit));
                    }

                    apply_region_edit_layer_rgba(w, h, &mut final_rgba, &layer);
                    actions.push(format!("region '{}' on texture '{}'", region.label, tex_name));
                }
            }

            session.set_texture_rgba(
                working,
                tex_idx,
                w,
                h,
                final_rgba,
                format!("修改贴图 #{} '{}' ({}×{})", tex_idx, tex_name, w, h),
            )?;
            actions.push(format!("texture '{}' ({}x{})", tex_name, w, h));
        }
    }

    // 7. TextAsset replacements (inline content / file_path / base64 binary; also physics3.json on StandaloneLive2d)
    if let Some(arr) = args.get("replace_text_assets").and_then(|v| v.as_array()) {
        for item in arr {
            let is_binary_flag = item.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            enum Payload {
                Text(String),
                Binary(Vec<u8>),
            }
            let payload = if let Some(b64) = item.get("base64").and_then(|v| v.as_str()) {
                Payload::Binary(base64_decode(b64)?)
            } else if let Some(fp) = item.get("file_path").and_then(|v| v.as_str()) {
                if is_binary_flag {
                    Payload::Binary(std::fs::read(fp)?)
                } else {
                    Payload::Text(std::fs::read_to_string(fp)?)
                }
            } else if let Some(c) = item.get("content").and_then(|v| v.as_str()) {
                Payload::Text(c.to_string())
            } else {
                bail!("replace_text_assets item requires 'content', 'file_path', or 'base64'");
            };

            if working.unity.is_some() {
                let text_idx = {
                    let u = working.unity.as_ref().unwrap();
                    if let Some(pid) = item.get("path_id").and_then(|v| v.as_i64()) {
                        u.text_assets
                            .iter()
                            .position(|t| t.path_id == pid)
                            .ok_or_else(|| anyhow!("TextAsset PathID {} not found", pid))?
                    } else if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                        u.text_assets
                            .iter()
                            .position(|t| t.name.eq_ignore_ascii_case(name))
                            .ok_or_else(|| anyhow!("TextAsset {:?} not found", name))?
                    } else {
                        bail!("replace_text_assets item requires 'path_id' or 'name'");
                    }
                };
                let tname = working.unity.as_ref().unwrap().text_assets[text_idx].name.clone();
                match payload {
                    Payload::Text(s) => {
                        let len = s.len();
                        session.apply_text_edit(working, text_idx, s)?;
                        actions.push(format!("text_asset '{}' ({} B)", tname, len));
                    }
                    Payload::Binary(b) => {
                        let len = b.len();
                        session.apply_text_binary_edit(working, text_idx, b)?;
                        actions.push(format!("text_asset_binary '{}' ({} B)", tname, len));
                    }
                }
            } else if let Some(ref mut l2d) = working.live2d {
                // Standalone Live2D: support replacing physics3.json directly!
                if let Payload::Text(s) = payload {
                    let phys = crate::live2d::Live2dPhysicsEngine::from_json_str(&s)?;
                    l2d.gravity = phys.default_gravity;
                    l2d.wind = phys.default_wind;
                    l2d.physics = Some(phys);
                    l2d.physics3_json = Some(s.clone());
                    actions.push(format!("physics3.json ({} B)", s.len()));
                } else {
                    bail!("Standalone Live2D text replacement expects UTF-8 physics3.json text");
                }
            } else {
                bail!("Target mod does not support TextAssets");
            }
        }
    }

    // 8. 3D Mesh replacements from Wavefront .obj
    if let Some(arr) = args.get("replace_meshes").and_then(|v| v.as_array()) {
        for item in arr {
            let obj_path = item
                .get("obj_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("replace_meshes item requires 'obj_path'"))?;
            let mesh_idx = {
                let meshes = working.meshes();
                if meshes.is_empty() {
                    bail!("Target mod contains no 3D meshes");
                }
                if let Some(pid) = item.get("path_id").and_then(|v| v.as_i64()) {
                    meshes
                        .iter()
                        .position(|m| m.path_id == pid)
                        .ok_or_else(|| anyhow!("Mesh PathID {} not found", pid))?
                } else if let Some(nm) = item.get("mesh_name").and_then(|v| v.as_str()) {
                    meshes
                        .iter()
                        .position(|m| m.name.eq_ignore_ascii_case(nm))
                        .ok_or_else(|| anyhow!("Mesh {:?} not found", nm))?
                } else {
                    item.get("mesh_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize
                }
            };
            let (vcnt, tcnt) = session.replace_mesh_from_obj_file(working, mesh_idx, Path::new(obj_path))?;
            actions.push(format!("mesh #{} replaced from {} ({} verts, {} tris)", mesh_idx, obj_path, vcnt, tcnt));
        }
    }

    // 9. CubismParameter default values (live preview + saved patch + .moc3 baking)
    if let Some(map) = args.get("cubism_parameters").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                let f = num as f32;
                session.patch.cubism_param_defaults.insert(k.clone(), f);
                if let Some(ref mut l2d) = working.live2d {
                    if let Some(pidx) = l2d.runtime.parameter_index(k) {
                        l2d.manual_param_overrides.insert(pidx, f);
                    }
                }
                actions.push(format!("param '{}' = {}", k, f));
            }
        }
    }

    // 10. CubismPart opacities (live preview + saved patch + permanent .moc3 baking)
    if let Some(map) = args.get("cubism_parts").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                let f = (num as f32).clamp(0.0, 1.0);
                session.patch.cubism_part_opacities.insert(k.clone(), f);
                if let Some(ref mut l2d) = working.live2d {
                    if let Some(pidx) = l2d.runtime.part_index(k) {
                        l2d.manual_part_opacities.insert(pidx, f);
                    }
                }
                actions.push(format!("part '{}' = {}", k, f));
            }
        }
    }

    // 11. Generic TypeTree JSON patches (TypeTree-aware: supports array resizing & $base64/$file!)
    if let Some(arr) = args.get("patch_assets").and_then(|v| v.as_array()) {
        let Some(ref unity) = working.unity else {
            bail!("patch_assets requires a UnityFS / .assets mod");
        };
        for item in arr {
            let pid = item
                .get("path_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("patch_assets item missing integer 'path_id'"))?;
            let sf_idx = item.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
            let json_patch = item
                .get("json_patch")
                .ok_or_else(|| anyhow!("patch_assets item missing 'json_patch'"))?;
            let entry = find_unity_asset(unity, pid, sf_idx)?;
            let sf = &unity.serialized_files[entry.sf_index];
            let obj = &sf.objects[entry.obj_index];
            let mut val = if let Some(existing) = session
                .patch
                .raw_object_overrides
                .get(&(entry.sf_index, pid))
            {
                sf.read_object_value_from_slice(obj, existing)?
            } else {
                sf.read_object_value(obj)?
            };
            sf.merge_object_json(obj, &mut val, json_patch)?;
            let serialized = sf.write_object_value(obj, &val)?;
            session
                .patch
                .raw_object_overrides
                .insert((entry.sf_index, pid), serialized);
            actions.push(format!("asset [{}] '{}'", entry.class_name, entry.name));
        }
    }

    // 12. Raw binary Unity object overrides
    if let Some(arr) = args.get("replace_raw_objects").and_then(|v| v.as_array()) {
        let Some(ref unity) = working.unity else {
            bail!("replace_raw_objects requires a UnityFS / .assets mod");
        };
        for item in arr {
            let pid = item
                .get("path_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("replace_raw_objects item missing integer 'path_id'"))?;
            let sf_idx = item.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
            let entry = find_unity_asset(unity, pid, sf_idx)?;
            let raw = if let Some(fp) = item.get("file_path").and_then(|v| v.as_str()) {
                std::fs::read(fp)?
            } else if let Some(b64) = item.get("base64").and_then(|v| v.as_str()) {
                base64_decode(b64)?
            } else {
                bail!("replace_raw_objects item requires 'file_path' or 'base64'");
            };
            let len = raw.len();
            session
                .patch
                .raw_object_overrides
                .insert((entry.sf_index, entry.path_id), raw);
            actions.push(format!(
                "raw_object [{}] '{}' ({} B)",
                entry.class_name, entry.name, len
            ));
        }
    }

    // 13. Raw UnityFS resource stream overrides (.resS / .resource)
    if let Some(arr) = args.get("replace_resources").and_then(|v| v.as_array()) {
        if working.unity.is_none() {
            bail!("replace_resources requires a UnityFS bundle");
        }
        for item in arr {
            let rname = item
                .get("resource_name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("replace_resources item requires 'resource_name'"))?;
            let raw = if let Some(fp) = item.get("file_path").and_then(|v| v.as_str()) {
                std::fs::read(fp)?
            } else if let Some(b64) = item.get("base64").and_then(|v| v.as_str()) {
                base64_decode(b64)?
            } else {
                bail!("replace_resources item requires 'file_path' or 'base64'");
            };
            let len = raw.len();
            session.patch.raw_resource_overrides.insert(rname.to_string(), raw);
            actions.push(format!("resource '{}' ({} B)", rname, len));
        }
    }

    Ok(ApplyEditsReport {
        actions,
        sprite_reports,
    })
}

pub fn tool_patch_mod(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let output_path = require_str(args, "output_path")?;
    let compression = parse_compression(args);

    let mut working = load_mod_from_path(Path::new(path), state.next_generation())?;
    let mut session = ModEditSession::default();
    let report = apply_edits_to_session(&mut working, &mut session, args)?;

    let out_p = Path::new(output_path);
    let save_msg = session.save_as_new_mod(&working, out_p, compression)?;
    // Invalidate read cache so subsequent inspect/render on output_path always reads fresh bytes!
    state.invalidate_path(out_p);

    let out_size = std::fs::metadata(out_p).map(|m| m.len()).unwrap_or(0);
    let mut resp = json!({
        "source_path": path,
        "output_path": output_path,
        "mod_kind": working.kind.label(),
        "output_size_bytes": out_size,
        "compression": match compression {
            BundleCompression::Lz4 => "lz4",
            BundleCompression::None => "none",
        },
        "save_summary": save_msg,
        "applied_changes": report.actions
    });
    if !report.sprite_reports.is_empty() {
        resp["added_sprites"] = Value::Array(report.sprite_reports);
    }

    json_text_result(&resp)
}

pub fn tool_edit_session_open(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let req_id = args.get("session_id").and_then(|v| v.as_str());
    let sess = state.open_session(path, req_id)?;

    json_text_result(&json!({
        "session_id": sess.id,
        "source_path": sess.source_path.display().to_string(),
        "display_name": sess.loaded.display_name,
        "kind": sess.loaded.kind.label(),
        "textures": sess.loaded.textures().len(),
        "meshes": sess.loaded.meshes().len(),
        "has_live2d": sess.loaded.live2d.is_some(),
        "tip": format!("Pass session_id='{}' (or path='session:{}') to any inspect/render/pick/export tool to preview live unsaved edits.", sess.id, sess.id)
    }))
}

pub fn tool_edit_session_apply(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let sid = require_str(args, "session_id")?;
    let sess = state
        .sessions
        .get_mut(sid)
        .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?;

    let report = apply_edits_to_session(&mut sess.loaded, &mut sess.editor, args)?;
    let mut resp = json!({
        "session_id": sid,
        "applied_changes": report.actions,
        "pending_edit_count": sess.editor.edit_count(),
        "change_log": sess.editor.change_log
    });
    if !report.sprite_reports.is_empty() {
        resp["added_sprites"] = Value::Array(report.sprite_reports);
    }
    json_text_result(&resp)
}

pub fn tool_edit_session_status(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    if let Some(sid) = args.get("session_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        let sess = state
            .sessions
            .get(sid)
            .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?;
        let loose: Vec<Value> = sess
            .editor
            .loose_sprites
            .iter()
            .flat_map(|(&tidx, list)| {
                let (tw, th) = sess
                    .loaded
                    .textures()
                    .get(tidx)
                    .map(|t| (t.width, t.height))
                    .unwrap_or((1, 1));
                list.iter().map(move |sp| {
                    json!({
                        "texture_index": tidx,
                        "id": sp.id,
                        "name": sp.name,
                        "size": [sp.width, sp.height],
                        "rect_in_atlas": sp.rect_in_atlas,
                        "uv_rect": sp.uv_rect(tw, th)
                    })
                })
            })
            .collect();

        return json_text_result(&json!({
            "session_id": sess.id,
            "source_path": sess.source_path.display().to_string(),
            "display_name": sess.loaded.display_name,
            "kind": sess.loaded.kind.label(),
            "pending_edit_count": sess.editor.edit_count(),
            "has_moc3_edits": sess.editor.has_moc3_edits(),
            "modified_textures": sess.editor.patch.texture_replacements.len(),
            "modified_text_assets": sess.editor.patch.text_replacements.len() + sess.editor.patch.text_binary_replacements.len(),
            "modified_meshes": sess.editor.patch.mesh_replacements.len(),
            "modified_raw_objects": sess.editor.patch.raw_object_overrides.len(),
            "modified_resources": sess.editor.patch.raw_resource_overrides.len(),
            "cubism_param_overrides": sess.editor.patch.cubism_param_defaults,
            "cubism_part_overrides": sess.editor.patch.cubism_part_opacities,
            "loose_sprites": loose,
            "change_log": sess.editor.change_log
        }));
    }

    let mut list: Vec<Value> = state
        .sessions
        .values()
        .map(|s| {
            json!({
                "session_id": s.id,
                "source_path": s.source_path.display().to_string(),
                "display_name": s.loaded.display_name,
                "kind": s.loaded.kind.label(),
                "pending_edit_count": s.editor.edit_count()
            })
        })
        .collect();
    list.sort_by(|a, b| a["session_id"].as_str().cmp(&b["session_id"].as_str()));
    json_text_result(&json!({
        "active_sessions": list.len(),
        "sessions": list
    }))
}

pub fn tool_edit_session_revert(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let sid = require_str(args, "session_id")?;
    let scope = require_str(args, "scope")?;

    if scope == "all" {
        let src = state
            .sessions
            .get(sid)
            .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?
            .source_path
            .clone();
        let gen = state.next_generation();
        let fresh = load_mod_from_path(&src, gen)?;
        let sess = state.sessions.get_mut(sid).unwrap();
        sess.loaded = fresh;
        sess.editor.reset();
        return json_text_result(&json!({
            "session_id": sid,
            "scope": "all",
            "reverted": true,
            "pending_edit_count": 0
        }));
    }

    let sess = state
        .sessions
        .get_mut(sid)
        .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?;

    let reverted = match scope {
        "texture" => {
            let tidx = args.get("texture_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            sess.editor.revert_texture(&mut sess.loaded, tidx)?
        }
        "region" => {
            let tidx = args.get("texture_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let rid = require_str(args, "region_id")?;
            sess.editor.remove_region_layer(&mut sess.loaded, tidx, rid)?
        }
        "moc3" => sess.editor.revert_moc3_and_atlases(&mut sess.loaded)?,
        "text_asset" => {
            let Some(ref unity) = sess.loaded.unity else {
                bail!("Session mod has no Unity TextAssets");
            };
            let idx = if let Some(pid) = args.get("path_id").and_then(|v| v.as_i64()) {
                unity
                    .text_assets
                    .iter()
                    .position(|t| t.path_id == pid)
                    .ok_or_else(|| anyhow!("TextAsset PathID {} not found", pid))?
            } else if let Some(nm) = args.get("name").and_then(|v| v.as_str()) {
                unity
                    .text_assets
                    .iter()
                    .position(|t| t.name.eq_ignore_ascii_case(nm))
                    .ok_or_else(|| anyhow!("TextAsset {:?} not found", nm))?
            } else {
                bail!("scope='text_asset' requires 'path_id' or 'name'");
            };
            sess.editor.revert_text_edit(&mut sess.loaded, idx)
        }
        "asset" => {
            let pid = args
                .get("path_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("scope='asset' requires 'path_id'"))?;
            let Some(ref unity) = sess.loaded.unity else {
                bail!("Session mod has no Unity assets");
            };
            let idx = unity
                .assets
                .iter()
                .position(|a| a.path_id == pid)
                .ok_or_else(|| anyhow!("Asset PathID {} not found", pid))?;
            sess.editor.revert_asset_json_edit(&sess.loaded, idx)
        }
        "loose_sprite" => {
            let tidx = args.get("texture_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let sp_id = require_str(args, "sprite_id")?;
            sess.editor
                .remove_loose_sprite_from_atlas(&mut sess.loaded, tidx, sp_id)?;
            true
        }
        other => bail!("Unsupported revert scope: {:?}", other),
    };

    json_text_result(&json!({
        "session_id": sid,
        "scope": scope,
        "reverted": reverted,
        "pending_edit_count": sess.editor.edit_count(),
        "change_log": sess.editor.change_log
    }))
}

pub fn tool_edit_session_save(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let sid = require_str(args, "session_id")?;
    let output_path = require_str(args, "output_path")?;
    let compression = parse_compression(args);
    let close_after = args
        .get("close_after_save")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let out_p = Path::new(output_path);
    let (save_msg, kind_label, edit_cnt) = {
        let sess = state
            .sessions
            .get(sid)
            .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?;
        let msg = sess.editor.save_as_new_mod(&sess.loaded, out_p, compression)?;
        (msg, sess.loaded.kind.label(), sess.editor.edit_count())
    };

    state.invalidate_path(out_p);
    if close_after {
        state.sessions.remove(sid);
    }

    let out_size = std::fs::metadata(out_p).map(|m| m.len()).unwrap_or(0);
    json_text_result(&json!({
        "session_id": sid,
        "output_path": output_path,
        "mod_kind": kind_label,
        "output_size_bytes": out_size,
        "pending_edits_saved": edit_cnt,
        "save_summary": save_msg,
        "session_closed": close_after
    }))
}

pub fn tool_edit_session_close(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let sid = require_str(args, "session_id")?;
    let existed = state.sessions.remove(sid).is_some();
    json_text_result(&json!({
        "session_id": sid,
        "closed": existed
    }))
}

fn parse_compression(args: &Value) -> BundleCompression {
    match args
        .get("compression")
        .and_then(|v| v.as_str())
        .unwrap_or("lz4")
        .to_ascii_lowercase()
        .as_str()
    {
        "none" | "uncompressed" => BundleCompression::None,
        _ => BundleCompression::Lz4,
    }
}

fn resolve_opt_part_idx(working: &LoadedMod, val: Option<&Value>) -> Result<Option<Option<usize>>> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() || v.as_str() == Some("") {
        return Ok(Some(None));
    }
    if let Some(pid) = v.as_str() {
        let pi = working
            .live2d
            .as_ref()
            .and_then(|l| l.runtime.part_index(pid))
            .ok_or_else(|| anyhow!("parent_part_id {:?} not found", pid))?;
        return Ok(Some(Some(pi)));
    }
    Ok(None)
}

fn resolve_deformer_target(working: &LoadedMod, item: &Value) -> Result<Option<Option<usize>>> {
    if let Some(src_did) = item.get("copy_deformer_from").and_then(|v| v.as_str()) {
        let l2d = working
            .live2d
            .as_ref()
            .ok_or_else(|| anyhow!("No Live2D model loaded"))?;
        let src_idx = l2d
            .drawable_ids
            .iter()
            .position(|s| s == src_did)
            .ok_or_else(|| anyhow!("copy_deformer_from ArtMesh {:?} not found", src_did))?;
        let metas = inspect_all_moc3_drawables_meta(&l2d.moc3_bytes)?;
        let def_idx = metas.get(src_idx).and_then(|m| m.parent_deformer_idx);
        return Ok(Some(def_idx));
    }
    if let Some(v) = item.get("parent_deformer_index") {
        if v.is_null() {
            return Ok(Some(None));
        }
        if let Some(i) = v.as_i64() {
            if i < 0 {
                return Ok(Some(None));
            }
            return Ok(Some(Some(i as usize)));
        }
    }
    if let Some(v) = item.get("parent_deformer_id") {
        if v.is_null() || v.as_str() == Some("") {
            return Ok(Some(None));
        }
        if let Some(did) = v.as_str() {
            let l2d = working
                .live2d
                .as_ref()
                .ok_or_else(|| anyhow!("No Live2D model loaded"))?;
            let st = inspect_moc3_structure(&l2d.moc3_bytes)?;
            let idx = st
                .deformers
                .iter()
                .position(|d| d.id == did)
                .ok_or_else(|| anyhow!("parent_deformer_id {:?} not found", did))?;
            return Ok(Some(Some(idx)));
        }
    }
    Ok(None)
}

fn resolve_drawable_idx(working: &LoadedMod, item: &Value) -> Result<(usize, String)> {
    let l2d = working
        .live2d
        .as_ref()
        .ok_or_else(|| anyhow!("No Live2D model loaded"))?;
    if let Some(did) = item.get("drawable_id").and_then(|v| v.as_str()) {
        let idx = l2d
            .drawable_ids
            .iter()
            .position(|s| s == did)
            .ok_or_else(|| anyhow!("ArtMesh {:?} not found", did))?;
        Ok((idx, did.to_string()))
    } else if let Some(idx) = item.get("drawable_index").and_then(|v| v.as_u64()) {
        let i = idx as usize;
        let lbl = l2d
            .drawable_ids
            .get(i)
            .cloned()
            .ok_or_else(|| anyhow!("drawable_index {} out of range", i))?;
        Ok((i, lbl))
    } else {
        bail!("live2d_mesh_edits requires 'drawable_id' or 'drawable_index'")
    }
}

fn resolve_added_sprite(
    working: &LoadedMod,
    session: &ModEditSession,
    added_sprites: &[(usize, LooseAtlasSprite, u32, u32)],
    si: usize,
) -> Result<(usize, [f32; 4], f32)> {
    let (tidx, ref sp, aw, ah) = added_sprites
        .get(si)
        .ok_or_else(|| anyhow!("sprite_index {} out of range", si))?;
    let live_sp = session
        .loose_sprites
        .get(tidx)
        .and_then(|v| v.iter().find(|s| s.id == sp.id))
        .unwrap_or(sp);
    let (cur_w, cur_h) = working
        .textures()
        .get(*tidx)
        .map(|t| (t.width, t.height))
        .unwrap_or((*aw, *ah));
    let asp = live_sp.width.max(1) as f32 / live_sp.height.max(1) as f32;
    Ok((*tidx, live_sp.uv_rect(cur_w, cur_h), asp))
}

fn parse_f32_2(v: Option<&Value>) -> Option<[f32; 2]> {
    let arr = v?.as_array()?;
    if arr.len() < 2 {
        return None;
    }
    Some([
        arr[0].as_f64().unwrap_or(0.0) as f32,
        arr[1].as_f64().unwrap_or(0.0) as f32,
    ])
}

fn parse_f32_4(v: Option<&Value>) -> Option<[f32; 4]> {
    let arr = v?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        arr[0].as_f64().unwrap_or(0.0) as f32,
        arr[1].as_f64().unwrap_or(0.0) as f32,
        arr[2].as_f64().unwrap_or(1.0) as f32,
        arr[3].as_f64().unwrap_or(1.0) as f32,
    ])
}

fn parse_vec_f32_2(v: Option<&Value>) -> Option<Vec<[f32; 2]>> {
    let arr = v?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for pt in arr {
        let p = pt.as_array()?;
        if p.len() < 2 {
            return None;
        }
        out.push([
            p[0].as_f64().unwrap_or(0.0) as f32,
            p[1].as_f64().unwrap_or(0.0) as f32,
        ]);
    }
    Some(out)
}

fn composite_paste_rgba(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dx: i32,
    dy: i32,
    alpha_blend: bool,
) {
    let dw = dst_w as i32;
    let dh = dst_h as i32;
    for sy in 0..src_h as i32 {
        let ty = dy + sy;
        if ty < 0 || ty >= dh {
            continue;
        }
        for sx in 0..src_w as i32 {
            let tx = dx + sx;
            if tx < 0 || tx >= dw {
                continue;
            }
            let si = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
            let di = ((ty as usize) * (dst_w as usize) + (tx as usize)) * 4;
            if !alpha_blend {
                dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
            } else {
                let sa = src[si + 3] as f32 / 255.0;
                if sa <= 0.0 {
                    continue;
                }
                let da = dst[di + 3] as f32 / 255.0;
                let out_a = sa + da * (1.0 - sa);
                if out_a <= 1e-6 {
                    dst[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    for c in 0..3 {
                        let sc = src[si + c] as f32 / 255.0;
                        let dc = dst[di + c] as f32 / 255.0;
                        let oc = (sc * sa + dc * da * (1.0 - sa)) / out_a;
                        dst[di + c] = (oc.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                    dst[di + 3] = (out_a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
}
