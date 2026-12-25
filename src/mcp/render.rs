use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

use crate::editor::{
    export_region_png, extract_region_for_live2d_part, extract_texture_regions,
    l2d_slot_to_mod_tex_idx, RegionGroupingMode, TextureUvRegion,
};
use crate::live2d::Live2dScene;
use crate::renderer::{
    live2d_cpu::{render_live2d_rgba_with_options, Live2dRenderOptions},
    mesh_cpu::{render_mesh_rgba, Mesh3dRenderOptions},
};

use super::inspect::find_unity_asset;
use super::state::McpState;
use super::{base64_encode, encode_rgba_png, json_text_result, require_str, resize_if_larger};

pub struct AppliedPoseMeta {
    pub motion: Option<String>,
    pub motion_time: f32,
    pub expression: Option<String>,
    pub solo_parts: Vec<String>,
    pub solo_drawables: Vec<String>,
    pub allow_drawables: Option<Vec<usize>>,
    pub hide_drawables: Vec<usize>,
}

/// Temporarily evaluate a Live2D pose (motion, expression, look-at, physics, param/part overrides, solo/hide)
/// without permanently mutating the cached or session `Live2dScene` state!
pub fn with_live2d_pose<T, F>(l2d: &mut Live2dScene, args: &Value, f: F) -> Result<T>
where
    F: FnOnce(&Live2dScene, AppliedPoseMeta) -> Result<T>,
{
    // Save ephemeral playback state so active edit sessions aren't clobbered by previews
    let saved_active_motion = l2d.active_motion;
    let saved_motion_time = l2d.motion_time;
    let saved_playing = l2d.playing;
    let saved_loop = l2d.loop_motion;
    let saved_expression = l2d.active_expression;
    let saved_physics_en = l2d.physics_enabled;
    let saved_look_en = l2d.look_at_enabled;
    let saved_breath_en = l2d.breathing_enabled;
    let saved_gravity = l2d.gravity;
    let saved_wind = l2d.wind;
    let saved_param_ov = l2d.manual_param_overrides.clone();
    let saved_part_ov = l2d.manual_part_opacities.clone();
    let saved_solo_part = l2d.solo_part_index;
    let saved_solo_draw = l2d.solo_drawable_index;

    let res = (|| -> Result<T> {
        // Preserve any session-level manual overrides, then overlay per-call overrides on top
        l2d.solo_part_index = None;
        l2d.solo_drawable_index = None;
        l2d.look_at_enabled = false;
        l2d.breathing_enabled = false;
        l2d.physics_enabled = false;
        l2d.active_expression = None;

        let mut solo_parts_names = Vec::new();
        let mut solo_drawables_names = Vec::new();
        let mut allow_set: Vec<usize> = Vec::new();
        let mut has_solo = false;

        if let Some(pid) = args.get("solo_part").and_then(|v| v.as_str()) {
            let idx = l2d
                .runtime
                .part_index(pid)
                .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
            has_solo = true;
            solo_parts_names.push(pid.to_string());
            for d in l2d.drawables_for_part(idx, true) {
                if !allow_set.contains(&d) {
                    allow_set.push(d);
                }
            }
            ensure_part_chain_visible(l2d, idx);
        }
        if let Some(arr) = args.get("solo_parts").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(pid) = v.as_str() {
                    let idx = l2d
                        .runtime
                        .part_index(pid)
                        .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
                    has_solo = true;
                    solo_parts_names.push(pid.to_string());
                    for d in l2d.drawables_for_part(idx, true) {
                        if !allow_set.contains(&d) {
                            allow_set.push(d);
                        }
                    }
                    ensure_part_chain_visible(l2d, idx);
                }
            }
        }
        if let Some(did) = args.get("solo_drawable").and_then(|v| v.as_str()) {
            let idx = l2d
                .drawable_ids
                .iter()
                .position(|id| id == did)
                .ok_or_else(|| anyhow!("Drawable/ArtMesh {:?} not found", did))?;
            has_solo = true;
            solo_drawables_names.push(did.to_string());
            if !allow_set.contains(&idx) {
                allow_set.push(idx);
            }
            if let Some(pidx) = l2d.drawable_parent_parts.get(idx).copied().flatten() {
                ensure_part_chain_visible(l2d, pidx);
            }
        }
        if let Some(arr) = args.get("solo_drawables").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(did) = v.as_str() {
                    let idx = l2d
                        .drawable_ids
                        .iter()
                        .position(|id| id == did)
                        .ok_or_else(|| anyhow!("Drawable/ArtMesh {:?} not found", did))?;
                    has_solo = true;
                    solo_drawables_names.push(did.to_string());
                    if !allow_set.contains(&idx) {
                        allow_set.push(idx);
                    }
                    if let Some(pidx) = l2d.drawable_parent_parts.get(idx).copied().flatten() {
                        ensure_part_chain_visible(l2d, pidx);
                    }
                }
            }
        }

        let mut hide_drawables: Vec<usize> = Vec::new();
        if let Some(arr) = args.get("hide_parts").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(pid) = v.as_str() {
                    let pidx = l2d
                        .runtime
                        .part_index(pid)
                        .ok_or_else(|| anyhow!("hide_parts Part {:?} not found", pid))?;
                    l2d.manual_part_opacities.insert(pidx, 0.0);
                    for d in l2d.drawables_for_part(pidx, true) {
                        if !hide_drawables.contains(&d) {
                            hide_drawables.push(d);
                        }
                    }
                }
            }
        }
        if let Some(arr) = args.get("hide_drawables").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(did) = v.as_str() {
                    let didx = l2d
                        .drawable_ids
                        .iter()
                        .position(|id| id == did)
                        .ok_or_else(|| anyhow!("hide_drawables ArtMesh {:?} not found", did))?;
                    if !hide_drawables.contains(&didx) {
                        hide_drawables.push(didx);
                    }
                }
            }
        }

        let applied_motion: Option<String> =
            if let Some(mname) = args.get("motion_name").and_then(|v| v.as_str()) {
                let idx = l2d
                    .motions
                    .iter()
                    .position(|m| m.name().eq_ignore_ascii_case(mname))
                    .ok_or_else(|| anyhow!("Motion {:?} not found", mname))?;
                l2d.select_motion(Some(idx));
                l2d.motion_time = args
                    .get("motion_time")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32;
                l2d.playing = false;
                Some(l2d.motions[idx].name().to_string())
            } else {
                l2d.select_motion(None);
                None
            };

        let applied_expression: Option<String> =
            if let Some(ename) = args.get("expression_name").and_then(|v| v.as_str()) {
                let idx = l2d
                    .expressions
                    .iter()
                    .position(|(n, _)| n.eq_ignore_ascii_case(ename))
                    .ok_or_else(|| anyhow!("Expression {:?} not found", ename))?;
                l2d.active_expression = Some(idx);
                Some(l2d.expressions[idx].0.clone())
            } else {
                None
            };

        if let Some(map) = args.get("parameters").and_then(|v| v.as_object()) {
            let mut param_map: HashMap<String, f32> = HashMap::new();
            for (k, v) in map {
                if let Some(num) = v.as_f64() {
                    param_map.insert(k.clone(), num as f32);
                }
            }
            for (k, v) in param_map {
                if let Some(idx) = l2d.runtime.parameter_index(&k) {
                    l2d.manual_param_overrides.insert(idx, v);
                }
            }
        }

        if let Some(map) = args.get("part_opacities").and_then(|v| v.as_object()) {
            for (k, v) in map {
                if let Some(num) = v.as_f64() {
                    if let Some(idx) = l2d.runtime.part_index(k) {
                        l2d.manual_part_opacities.insert(idx, num as f32);
                    }
                }
            }
        }

        let target_look = args
            .get("look_at")
            .and_then(|v| v.as_array())
            .filter(|a| a.len() >= 2)
            .map(|a| {
                [
                    (a[0].as_f64().unwrap_or(0.0) as f32).clamp(-1.0, 1.0),
                    (a[1].as_f64().unwrap_or(0.0) as f32).clamp(-1.0, 1.0),
                ]
            });
        if target_look.is_some() {
            l2d.look_at_enabled = true;
        }

        let sim_sec = args
            .get("simulate_physics_seconds")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .clamp(0.0, 5.0) as f32;
        if let Some(g) = args.get("gravity").and_then(|v| v.as_array()).filter(|a| a.len() >= 2) {
            l2d.gravity = [
                g[0].as_f64().unwrap_or(0.0) as f32,
                g[1].as_f64().unwrap_or(-1.0) as f32,
            ];
        }
        if let Some(w) = args.get("wind").and_then(|v| v.as_array()).filter(|a| a.len() >= 2) {
            l2d.wind = [
                w[0].as_f64().unwrap_or(0.0) as f32,
                w[1].as_f64().unwrap_or(0.0) as f32,
            ];
        }

        if sim_sec > 0.0 && l2d.physics.is_some() {
            l2d.physics_enabled = true;
            if let Some(ref mut phys) = l2d.physics {
                phys.reset();
            }
            let steps = ((sim_sec * 60.0).ceil() as usize).clamp(1, 300);
            for _ in 0..steps {
                l2d.step(1.0 / 60.0, target_look);
            }
        } else if target_look.is_some() {
            // Converge smoothed look-at quickly
            for _ in 0..20 {
                l2d.step(0.1, target_look);
            }
        } else {
            l2d.step(0.0, None);
        }

        let meta = AppliedPoseMeta {
            motion: applied_motion,
            motion_time: l2d.motion_time,
            expression: applied_expression,
            solo_parts: solo_parts_names,
            solo_drawables: solo_drawables_names,
            allow_drawables: if has_solo { Some(allow_set) } else { None },
            hide_drawables,
        };
        f(l2d, meta)
    })();

    // Always restore original state
    l2d.active_motion = saved_active_motion;
    l2d.motion_time = saved_motion_time;
    l2d.playing = saved_playing;
    l2d.loop_motion = saved_loop;
    l2d.active_expression = saved_expression;
    l2d.physics_enabled = saved_physics_en;
    l2d.look_at_enabled = saved_look_en;
    l2d.breathing_enabled = saved_breath_en;
    l2d.gravity = saved_gravity;
    l2d.wind = saved_wind;
    l2d.manual_param_overrides = saved_param_ov;
    l2d.manual_part_opacities = saved_part_ov;
    l2d.solo_part_index = saved_solo_part;
    l2d.solo_drawable_index = saved_solo_draw;

    res
}

fn ensure_part_chain_visible(l2d: &mut Live2dScene, target_part: usize) {
    let mut chain = l2d.part_descendant_indices(target_part);
    for (anc, _) in l2d.part_breadcrumb(target_part) {
        if !chain.contains(&anc) {
            chain.push(anc);
        }
    }
    for p in chain {
        l2d.manual_part_opacities.insert(p, 1.0);
    }
}

pub fn build_live2d_render_options(
    _scene: &Live2dScene,
    args: &Value,
    applied: &AppliedPoseMeta,
) -> Result<Live2dRenderOptions> {
    let width = args
        .get("width")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;
    let height = args
        .get("height")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;
    let transparent = args
        .get("transparent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let bg_rgba = if let Some(bg) = args
        .get("background_rgba")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 4)
    {
        Some([
            bg[0].as_u64().unwrap_or(18).min(255) as u8,
            bg[1].as_u64().unwrap_or(22).min(255) as u8,
            bg[2].as_u64().unwrap_or(30).min(255) as u8,
            bg[3].as_u64().unwrap_or(255).min(255) as u8,
        ])
    } else if transparent {
        None
    } else {
        Some([18, 22, 30, 255])
    };
    let camera_zoom = args
        .get("camera_zoom")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0) as f32;
    let camera_pan = args
        .get("camera_pan")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 2)
        .map(|a| {
            [
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
            ]
        })
        .unwrap_or([0.0, 0.0]);
    let world_rect = args
        .get("world_rect")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 4)
        .map(|a| {
            [
                a[0].as_f64().unwrap_or(-1.0) as f32,
                a[1].as_f64().unwrap_or(-1.0) as f32,
                a[2].as_f64().unwrap_or(1.0) as f32,
                a[3].as_f64().unwrap_or(1.0) as f32,
            ]
        });
    let auto_frame_solo = args
        .get("auto_frame_solo")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let wireframe = args
        .get("wireframe")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok(Live2dRenderOptions {
        width,
        height,
        bg_rgba,
        camera_zoom,
        camera_pan,
        world_rect,
        auto_frame_solo,
        allow_drawables: applied.allow_drawables.clone(),
        hide_drawables: applied.hide_drawables.clone(),
        wireframe,
    })
}

pub fn tool_export_texture_png(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let textures = loaded.textures();
    if textures.is_empty() {
        bail!("No textures found in target mod");
    }

    let tex_idx = if let Some(pid) = args.get("path_id").and_then(|v| v.as_i64()) {
        textures
            .iter()
            .position(|t| t.path_id == pid)
            .ok_or_else(|| anyhow!("Texture PathID {} not found", pid))?
    } else if let Some(name) = args.get("texture_name").and_then(|v| v.as_str()) {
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
    let tex_name = tex.name.clone();
    let tex_fmt = tex.format_name;
    let (tw, th) = (tex.width, tex.height);

    let channel = args
        .get("channel")
        .and_then(|v| v.as_str())
        .unwrap_or("rgba")
        .to_ascii_lowercase();
    let mut work_rgba = apply_channel_filter_rgba(&tex.rgba, &channel);

    let overlay_uv = args
        .get("overlay_uv")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let hl_part = args.get("highlight_part_id").and_then(|v| v.as_str());
    let hl_draw = args.get("highlight_drawable_id").and_then(|v| v.as_str());

    if overlay_uv || hl_part.is_some() || hl_draw.is_some() {
        let mode = match args
            .get("overlay_grouping")
            .and_then(|v| v.as_str())
            .unwrap_or("part")
            .to_ascii_lowercase()
            .as_str()
        {
            "mesh" | "drawable" => RegionGroupingMode::ByMesh,
            _ => RegionGroupingMode::ByPart,
        };
        let regions = extract_texture_regions(loaded, tex_idx, mode);
        if overlay_uv {
            draw_uv_regions_overlay(&mut work_rgba, tw, th, &regions, hl_part, hl_draw);
        } else {
            // Draw only the highlighted target region
            let mut hl_regions = Vec::new();
            if let Some(pid) = hl_part {
                if let Some(p_idx) = loaded.live2d.as_ref().and_then(|l| l.runtime.part_index(pid)) {
                    if let Some(reg) = extract_region_for_live2d_part(loaded, tex_idx, p_idx) {
                        hl_regions.push(reg);
                    }
                }
            }
            if let Some(did) = hl_draw {
                let mesh_regs = extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByMesh);
                if let Some(reg) = mesh_regs.into_iter().find(|r| r.label.eq_ignore_ascii_case(did)) {
                    hl_regions.push(reg);
                }
            }
            draw_uv_regions_overlay(&mut work_rgba, tw, th, &hl_regions, hl_part, hl_draw);
        }
    }

    let mut img = image::RgbaImage::from_raw(tw, th, work_rgba)
        .ok_or_else(|| anyhow!("Invalid RGBA buffer for texture {:?}", tex_name))?;

    let mut applied_crop: Option<[u32; 4]> = None;
    if let Some(carr) = args.get("crop_rect").and_then(|v| v.as_array()).filter(|a| a.len() >= 4) {
        let cx = (carr[0].as_u64().unwrap_or(0) as u32).min(tw.saturating_sub(1));
        let cy = (carr[1].as_u64().unwrap_or(0) as u32).min(th.saturating_sub(1));
        let cw = (carr[2].as_u64().unwrap_or(tw as u64) as u32)
            .max(1)
            .min(tw.saturating_sub(cx));
        let ch = (carr[3].as_u64().unwrap_or(th as u64) as u32)
            .max(1)
            .min(th.saturating_sub(cy));
        img = image::imageops::crop_imm(&img, cx, cy, cw, ch).to_image();
        applied_crop = Some([cx, cy, cw, ch]);
    }

    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());
    let max_preview_size = args
        .get("max_preview_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        img.save(p)?;
    }

    let (out_w, out_h) = img.dimensions();
    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "texture_index": tex_idx,
            "texture_name": tex_name,
            "texture_size": [tw, th],
            "output_size": [out_w, out_h],
            "format": tex_fmt,
            "channel": channel,
            "crop_rect": applied_crop,
            "overlay_uv": overlay_uv,
            "saved_to": output_path
        }))?
    })];

    if return_image {
        let preview = resize_if_larger(img, max_preview_size);
        let png_bytes = encode_rgba_png(&preview)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    Ok(content)
}

pub fn tool_export_texture_region_png(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let pad_px = args.get("pad_px").and_then(|v| v.as_u64()).unwrap_or(2) as u32;
    let mask_outside = args
        .get("mask_outside")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());
    let max_preview_size = args
        .get("max_preview_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;

    // Infer texture_index automatically from part_id/drawable_id when omitted
    let explicit_tex = args.get("texture_index").and_then(|v| v.as_u64()).map(|v| v as usize);
    let tex_idx = if let Some(ti) = explicit_tex {
        ti
    } else if let Some(pid) = args.get("part_id").and_then(|v| v.as_str()) {
        loaded
            .live2d
            .as_ref()
            .and_then(|l| l.runtime.part_index(pid).and_then(|pi| l.part_primary_texture_slot(pi)))
            .map(|slot| l2d_slot_to_mod_tex_idx(loaded, slot))
            .unwrap_or(0)
    } else if let Some(did) = args.get("drawable_id").and_then(|v| v.as_str()) {
        loaded
            .live2d
            .as_ref()
            .and_then(|l| {
                l.drawable_ids
                    .iter()
                    .position(|s| s == did)
                    .and_then(|di| l.runtime.meshes().get(di))
                    .and_then(|m| usize::try_from(m.texture_index()).ok())
            })
            .map(|slot| l2d_slot_to_mod_tex_idx(loaded, slot))
            .unwrap_or(0)
    } else {
        0
    };

    let tex = loaded
        .textures()
        .get(tex_idx)
        .ok_or_else(|| anyhow!("Texture index {} out of range", tex_idx))?;
    let (tw, th, rgba) = (tex.width, tex.height, tex.rgba.clone());

    let region: TextureUvRegion = if let Some(pid) = args.get("part_id").and_then(|v| v.as_str()) {
        let p_idx = loaded
            .live2d
            .as_ref()
            .and_then(|l| l.runtime.part_index(pid))
            .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
        extract_region_for_live2d_part(loaded, tex_idx, p_idx)
            .ok_or_else(|| anyhow!("Part {:?} has no UV triangles on texture #{}", pid, tex_idx))?
    } else if let Some(did) = args.get("drawable_id").and_then(|v| v.as_str()) {
        let mesh_regs = extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByMesh);
        mesh_regs
            .into_iter()
            .find(|r| r.label.eq_ignore_ascii_case(did))
            .ok_or_else(|| anyhow!("ArtMesh {:?} not found on texture #{}", did, tex_idx))?
    } else if let Some(rid) = args.get("region_id").and_then(|v| v.as_str()) {
        let part_regs = extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByPart);
        let mesh_regs = extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByMesh);
        part_regs
            .into_iter()
            .chain(mesh_regs.into_iter())
            .find(|r| r.id == rid)
            .ok_or_else(|| anyhow!("Region {:?} not found on texture #{}", rid, tex_idx))?
    } else {
        bail!("Provide 'part_id', 'drawable_id', or 'region_id'");
    };

    let tmp_path = std::env::temp_dir().join(format!(
        "mod_previewer_region_{}_{}.png",
        std::process::id(),
        tex_idx
    ));
    let dest = output_path.map(Path::new).unwrap_or(tmp_path.as_path());
    let (cw, ch) = export_region_png(tw, th, &rgba, &region, pad_px, mask_outside, dest)?;

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "texture_index": tex_idx,
            "region_id": region.id,
            "label": region.label,
            "part_id": region.part_id,
            "pixel_bounds": region.pixel_bounds,
            "uv_bounds": region.uv_bounds,
            "cropped_size": [cw, ch],
            "pad_px": pad_px,
            "mask_outside": mask_outside,
            "saved_to": output_path
        }))?
    })];

    if return_image {
        let img = image::open(dest)?.to_rgba8();
        let preview = resize_if_larger(img, max_preview_size);
        let png_bytes = encode_rgba_png(&preview)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    if output_path.is_none() {
        let _ = std::fs::remove_file(&tmp_path);
    }

    Ok(content)
}

pub fn tool_render_live2d_preview(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let loaded = state.resolve_target_mut(args)?;
    let Some(ref mut l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let (img, meta_json) = with_live2d_pose(l2d, args, |scene, applied| {
        let opts = build_live2d_render_options(scene, args, &applied)?;
        let (img, cam_bounds) = render_live2d_rgba_with_options(scene, &opts);
        let meta = json!({
            "model_name": scene.model_name,
            "width": opts.width,
            "height": opts.height,
            "camera_bounds": cam_bounds,
            "motion": applied.motion,
            "motion_time": applied.motion_time,
            "expression": applied.expression,
            "solo_parts": applied.solo_parts,
            "solo_drawables": applied.solo_drawables,
            "hidden_drawable_count": applied.hide_drawables.len(),
            "wireframe": opts.wireframe,
            "saved_to": output_path
        });
        Ok((img, meta))
    })?;

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        img.save(p)?;
    }

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&meta_json)?
    })];

    if return_image {
        let png_bytes = encode_rgba_png(&img)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    Ok(content)
}

pub fn tool_render_mesh_preview(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let loaded = state.resolve_target_mut(args)?;
    let meshes = loaded.meshes();
    if meshes.is_empty() {
        bail!("No 3D meshes found in target mod");
    }

    let mesh_idx = if let Some(name) = args.get("mesh_name").and_then(|v| v.as_str()) {
        meshes
            .iter()
            .position(|m| m.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Mesh {:?} not found", name))?
    } else {
        args.get("mesh_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize
    };
    let mesh = meshes
        .get(mesh_idx)
        .ok_or_else(|| anyhow!("Mesh index {} out of range ({})", mesh_idx, meshes.len()))?;

    let apply_tex = args
        .get("apply_texture")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let tex_opt = if apply_tex && !loaded.textures().is_empty() {
        if let Some(tname) = args.get("texture_name").and_then(|v| v.as_str()) {
            loaded
                .textures()
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(tname))
        } else {
            let ti = args
                .get("texture_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            loaded.textures().get(ti)
        }
    } else {
        None
    };

    let transparent = args
        .get("transparent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let opts = Mesh3dRenderOptions {
        width: args.get("width").and_then(|v| v.as_u64()).unwrap_or(768).clamp(64, 2048) as u32,
        height: args.get("height").and_then(|v| v.as_u64()).unwrap_or(768).clamp(64, 2048) as u32,
        yaw_deg: args.get("yaw_deg").and_then(|v| v.as_f64()).unwrap_or(25.0) as f32,
        pitch_deg: args.get("pitch_deg").and_then(|v| v.as_f64()).unwrap_or(15.0) as f32,
        distance: args.get("distance").and_then(|v| v.as_f64()).unwrap_or(2.8) as f32,
        pan: args
            .get("pan")
            .and_then(|v| v.as_array())
            .filter(|a| a.len() >= 2)
            .map(|a| [a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32])
            .unwrap_or([0.0, 0.0]),
        fov_deg: args.get("fov_deg").and_then(|v| v.as_f64()).unwrap_or(45.0) as f32,
        wireframe: args.get("wireframe").and_then(|v| v.as_bool()).unwrap_or(false),
        bg_rgba: if transparent { None } else { Some([18, 22, 30, 255]) },
    };

    let img = render_mesh_rgba(mesh, tex_opt, &opts);
    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        img.save(p)?;
    }

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "mesh_index": mesh_idx,
            "mesh_name": mesh.name,
            "vertices": mesh.positions.len(),
            "triangles": mesh.triangle_count(),
            "texture_used": tex_opt.map(|t| t.name.as_str()),
            "width": opts.width,
            "height": opts.height,
            "yaw_deg": opts.yaw_deg,
            "pitch_deg": opts.pitch_deg,
            "distance": opts.distance,
            "wireframe": opts.wireframe,
            "saved_to": output_path
        }))?
    })];

    if return_image {
        let png_bytes = encode_rgba_png(&img)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    Ok(content)
}

pub fn tool_export_live2d_folder(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let out_dir = require_str(args, "output_dir")?;
    let (loaded, sess_opt) = state.resolve_target_with_session_mut(args)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in target mod");
    };

    let (count, final_dir) = if let Some(sess) = sess_opt {
        l2d.export_standard_live2d_folder_with_overrides(
            Path::new(out_dir),
            &sess.patch.cubism_part_opacities,
            &sess.patch.cubism_param_defaults,
        )?
    } else {
        l2d.export_standard_live2d_folder(Path::new(out_dir))?
    };

    json_text_result(&json!({
        "model_name": l2d.model_name,
        "output_dir": final_dir.display().to_string(),
        "files_written": count
    }))
}

pub fn tool_export_mesh_obj(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let output_path = require_str(args, "output_path")?;
    let loaded = state.resolve_target_mut(args)?;
    let meshes = loaded.meshes();
    if meshes.is_empty() {
        bail!("No 3D meshes found in target mod");
    }

    let mesh = if let Some(name) = args.get("mesh_name").and_then(|v| v.as_str()) {
        meshes
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Mesh {:?} not found", name))?
    } else {
        let idx = args
            .get("mesh_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        meshes
            .get(idx)
            .ok_or_else(|| anyhow!("Mesh index {} out of range ({})", idx, meshes.len()))?
    };

    let p = Path::new(output_path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(p, mesh.to_obj_string())?;

    json_text_result(&json!({
        "mesh_name": mesh.name,
        "vertices": mesh.positions.len(),
        "triangles": mesh.triangle_count(),
        "saved_to": output_path
    }))
}

pub fn tool_export_raw_asset(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let target = require_str(args, "target")?;
    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_b64 = args
        .get("return_base64")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());

    let (loaded, sess_opt) = state.resolve_target_with_session_mut(args)?;

    let (label, full_bytes): (String, Vec<u8>) = match target {
        "moc3" => {
            let Some(ref l2d) = loaded.live2d else {
                bail!("No Live2D model found in target mod");
            };
            let bytes = if let Some(sess) = sess_opt {
                l2d.baked_moc3_bytes(
                    &sess.patch.cubism_part_opacities,
                    &sess.patch.cubism_param_defaults,
                )?
                .0
            } else {
                l2d.moc3_bytes.clone()
            };
            (format!("{}.moc3", l2d.model_name), bytes)
        }
        "asset" => {
            let Some(ref unity) = loaded.unity else {
                bail!("Target mod is not a UnityFS / .assets container");
            };
            let pid = args
                .get("path_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("target='asset' requires integer 'path_id'"))?;
            let sf_idx = args.get("sf_index").and_then(|v| v.as_u64()).map(|v| v as usize);
            let entry = find_unity_asset(unity, pid, sf_idx)?;
            let bytes = sess_opt
                .and_then(|s| s.patch.raw_object_overrides.get(&(entry.sf_index, entry.path_id)).cloned())
                .or_else(|| unity.read_asset_raw_bytes(entry).map(|s| s.to_vec()))
                .ok_or_else(|| anyhow!("Failed reading raw bytes for PathID {}", pid))?;
            (format!("{}#{}", entry.name, entry.path_id), bytes)
        }
        "resource" => {
            let Some(ref unity) = loaded.unity else {
                bail!("Target mod is not a UnityFS / .assets container");
            };
            let rname = args
                .get("resource_name")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("target='resource' requires 'resource_name'"))?;
            let bytes = sess_opt
                .and_then(|s| s.patch.raw_resource_overrides.get(rname).cloned())
                .or_else(|| unity.resources.get(rname).cloned())
                .or_else(|| {
                    unity
                        .resources
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(rname) || k.ends_with(rname))
                        .map(|(_, v)| v.clone())
                })
                .ok_or_else(|| anyhow!("Resource stream {:?} not found", rname))?;
            (rname.to_string(), bytes)
        }
        "serialized_file" => {
            let Some(ref unity) = loaded.unity else {
                bail!("Target mod is not a UnityFS / .assets container");
            };
            let sf_idx = args.get("sf_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let sf = unity
                .serialized_files
                .get(sf_idx)
                .ok_or_else(|| anyhow!("sf_index {} out of range", sf_idx))?;
            (sf.name.clone(), sf.raw_data.clone())
        }
        "text_asset" => {
            let Some(ref unity) = loaded.unity else {
                bail!("Target mod is not a UnityFS / .assets container");
            };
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
                    .ok_or_else(|| anyhow!("TextAsset {:?} not found", nm))?
            } else {
                bail!("target='text_asset' requires 'path_id' or 'name'");
            };
            (ta.name.clone(), ta.raw_bytes.clone())
        }
        other => bail!("Unsupported export_raw_asset target: {:?}", other),
    };

    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let slice_start = offset.min(full_bytes.len());
    let slice_end = args
        .get("length")
        .and_then(|v| v.as_u64())
        .map(|l| (slice_start.saturating_add(l as usize)).min(full_bytes.len()))
        .unwrap_or(full_bytes.len());
    let payload = &full_bytes[slice_start..slice_end];

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(p, payload)?;
    }

    let mut resp = json!({
        "target": target,
        "label": label,
        "total_bytes": full_bytes.len(),
        "extracted_offset": slice_start,
        "extracted_bytes": payload.len(),
        "saved_to": output_path
    });

    if return_b64 {
        let cap = 512 * 1024;
        let b64_slice = &payload[..payload.len().min(cap)];
        resp["base64"] = json!(base64_encode(b64_slice));
        resp["base64_truncated"] = json!(payload.len() > cap);
    }

    json_text_result(&resp)
}

pub fn tool_launch_gui_preview(args: &Value) -> Result<Vec<Value>> {
    let target = args.get("path").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let target_pb = target.map(std::path::PathBuf::from);

    // 1. If running inside the unified Mod Studio host process, wake & show its GUI directly.
    if crate::host::try_show_host_gui(target_pb.clone()) {
        return json_text_result(&json!({
            "mode": "in_process_host",
            "shown": true,
            "target": target
        }));
    }

    // 2. If another Mod Studio host instance is already running in background, wake it via IPC.
    if crate::host::notify_existing_instance_wake(true, target_pb.as_ref()) {
        return json_text_result(&json!({
            "mode": "existing_instance_ipc",
            "shown": true,
            "target": target
        }));
    }

    // 3. Otherwise spawn the unified main executable in GUI mode.
    let current_exe = std::env::current_exe()?;
    let gui_name = if cfg!(target_os = "windows") {
        "mod-previewer.exe"
    } else {
        "mod-previewer"
    };
    let gui_exe = current_exe
        .parent()
        .map(|d| d.join(gui_name))
        .filter(|p| p.is_file())
        .unwrap_or(current_exe);

    let mut cmd = std::process::Command::new(&gui_exe);
    cmd.arg("--gui");
    if let Some(p) = target {
        cmd.arg(p);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;

    json_text_result(&json!({
        "mode": "spawned",
        "launched": gui_exe.display().to_string(),
        "target": target
    }))
}

fn apply_channel_filter_rgba(src: &[u8], channel: &str) -> Vec<u8> {
    if channel == "rgba" {
        return src.to_vec();
    }
    let mut out = src.to_vec();
    for px in out.chunks_exact_mut(4) {
        match channel {
            "rgb" => px[3] = 255,
            "r" => {
                px[1] = px[0];
                px[2] = px[0];
                px[3] = 255;
            }
            "g" => {
                px[0] = px[1];
                px[2] = px[1];
                px[3] = 255;
            }
            "b" => {
                px[0] = px[2];
                px[1] = px[2];
                px[3] = 255;
            }
            "a" => {
                let a = px[3];
                px[0] = a;
                px[1] = a;
                px[2] = a;
                px[3] = 255;
            }
            _ => {}
        }
    }
    out
}

fn draw_uv_regions_overlay(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    regions: &[TextureUvRegion],
    hl_part: Option<&str>,
    hl_draw: Option<&str>,
) {
    let wu = w as usize;
    let hu = h as usize;
    let palette: [[u8; 4]; 8] = [
        [56, 189, 248, 170],
        [52, 211, 153, 170],
        [167, 139, 250, 170],
        [244, 114, 182, 170],
        [251, 146, 60, 170],
        [96, 165, 250, 170],
        [163, 230, 53, 170],
        [45, 212, 191, 170],
    ];

    for (idx, reg) in regions.iter().enumerate() {
        let is_hl = hl_part.is_some_and(|p| reg.part_id.as_deref() == Some(p))
            || hl_draw.is_some_and(|d| reg.label.eq_ignore_ascii_case(d));
        let col = if is_hl {
            [255, 215, 0, 240]
        } else {
            palette[idx % palette.len()]
        };
        let box_col = if is_hl {
            [255, 230, 64, 255]
        } else {
            [col[0], col[1], col[2], 220]
        };

        // Draw UV triangles
        for &[a, b, c] in &reg.uv_triangles {
            let ax = a[0] * w as f32;
            let ay = a[1] * h as f32;
            let bx = b[0] * w as f32;
            let by = b[1] * h as f32;
            let cx = c[0] * w as f32;
            let cy = c[1] * h as f32;
            draw_line_rgba(rgba, wu, hu, ax, ay, bx, by, col);
            draw_line_rgba(rgba, wu, hu, bx, by, cx, cy, col);
            draw_line_rgba(rgba, wu, hu, cx, cy, ax, ay, col);
        }

        // Draw tight bounding boxes
        for ub in &reg.sub_uv_bounds {
            let x0 = ub[0] * w as f32;
            let y0 = ub[1] * h as f32;
            let x1 = ub[2] * w as f32;
            let y1 = ub[3] * h as f32;
            draw_line_rgba(rgba, wu, hu, x0, y0, x1, y0, box_col);
            draw_line_rgba(rgba, wu, hu, x1, y0, x1, y1, box_col);
            draw_line_rgba(rgba, wu, hu, x1, y1, x0, y1, box_col);
            draw_line_rgba(rgba, wu, hu, x0, y1, x0, y0, box_col);
        }
    }
}

fn draw_line_rgba(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    col: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil().min(4096.0) as i32;
    if steps <= 0 {
        return;
    }
    let a = col[3] as f32 / 255.0;
    let inv = 1.0 - a;
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let x = (x0 + dx * t).round() as i32;
        let y = (y0 + dy * t).round() as i32;
        if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
            let o = (y as usize * w + x as usize) * 4;
            rgba[o] = (rgba[o] as f32 * inv + col[0] as f32 * a) as u8;
            rgba[o + 1] = (rgba[o + 1] as f32 * inv + col[1] as f32 * a) as u8;
            rgba[o + 2] = (rgba[o + 2] as f32 * inv + col[2] as f32 * a) as u8;
            rgba[o + 3] = rgba[o + 3].max(col[3]);
        }
    }
}
