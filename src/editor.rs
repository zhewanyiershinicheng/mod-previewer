use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::atlas::{repack_texture_atlas, LooseAtlasSprite};
use crate::live2d::{
    moc3_edit::{
        add_moc3_part, add_moc3_quad_art_mesh, delete_moc3_art_mesh, delete_moc3_part,
        edit_moc3_art_mesh, edit_moc3_parameter, remap_moc3_art_mesh_uvs, rename_moc3_part,
        restore_moc3_mesh_uvs, set_moc3_part_parent, snapshot_moc3_mesh_uvs, ArtMeshEdit,
        Moc3ParameterEdit, NewArtMeshSpec,
    },
    Live2dPhysicsEngine, Live2dTexture,
};
use crate::mod_loader::{LoadedMod, ModKind};
use crate::unity::{
    texture::DecodedUnityTexture,
    writer::{save_patched_unity_mod, BundleCompression, UnityModPatch},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionGroupingMode {
    ByPart,
    ByMesh,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RegionTarget {
    Live2dPart { part_idx: usize },
    Live2dDrawable { drawable_idx: usize, part_idx: Option<usize> },
    UnityMesh { mesh_idx: usize },
}

/// A selectable "used UV region" on a texture atlas, automatically linked to its owning Live2D Part or 3D Mesh.
#[derive(Debug, Clone)]
pub struct TextureUvRegion {
    pub id: String,
    pub target: RegionTarget,
    pub tex_idx: usize,
    pub label: String,
    pub sub_label: String,
    pub part_idx: Option<usize>,
    pub part_id: Option<String>,
    pub part_name: Option<String>,
    pub part_breadcrumb: Vec<(usize, String)>,
    pub drawable_indices: Vec<usize>,
    /// All UV triangles in normalized top-to-bottom texture coordinates `[0..1] x [0..1]`.
    pub uv_triangles: Vec<[[f32; 2]; 3]>,
    /// Union `[min_u, min_v, max_u, max_v]` across all triangles in this region.
    pub uv_bounds: [f32; 4],
    /// Tight per-drawable `[min_u, min_v, max_u, max_v]` boxes (prevents giant cross-atlas boxes for multi-mesh Parts).
    pub sub_uv_bounds: Vec<[f32; 4]>,
    /// Tight pixel bounds `[x0, y0, x1, y1]` (x1/y1 exclusive) on the texture.
    pub pixel_bounds: [u32; 4],
    /// Sum of UV triangle areas (used for hit-test specificity tie-breaking).
    pub uv_area: f32,
}

/// Non-destructive local edit layer bound to one used UV region on a texture.
#[derive(Debug, Clone)]
pub struct RegionEditLayer {
    pub region_id: String,
    pub label: String,
    pub linked_part_id: Option<String>,
    pub linked_part_idx: Option<usize>,
    pub tex_idx: usize,
    pub enabled: bool,
    pub uv_triangles: Vec<[[f32; 2]; 3]>,
    pub uv_bounds: [f32; 4],
    /// Edge dilation in pixels to cover Live2D/3D texture bleed margins (default 2).
    pub pad_px: u32,
    /// Soft mask feather radius in pixels (default 1).
    pub feather_px: u32,
    pub adjustments: TextureAdjustments,
    /// Optional colorize/tint multiplier RGB in `0.0..=1.0`.
    pub tint_rgb: [f32; 3],
    pub tint_strength: f32,
    /// Erase/hide only this region's pixels to transparent.
    pub erase_transparent: bool,
    /// Optional local replacement image: `(width, height, rgba_top_down, fit_to_bounds)`.
    pub replacement_image: Option<(u32, u32, Vec<u8>, bool)>,
    pub replacement_name: Option<String>,
}

impl RegionEditLayer {
    pub fn from_region(region: &TextureUvRegion) -> Self {
        Self {
            region_id: region.id.clone(),
            label: region.label.clone(),
            linked_part_id: region.part_id.clone(),
            linked_part_idx: region.part_idx,
            tex_idx: region.tex_idx,
            enabled: true,
            uv_triangles: region.uv_triangles.clone(),
            uv_bounds: region.uv_bounds,
            pad_px: 2,
            feather_px: 1,
            adjustments: TextureAdjustments::default(),
            tint_rgb: [1.0, 1.0, 1.0],
            tint_strength: 0.0,
            erase_transparent: false,
            replacement_image: None,
            replacement_name: None,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.adjustments.is_identity()
            && self.tint_strength <= 1e-4
            && !self.erase_transparent
            && self.replacement_image.is_none()
    }

    pub fn is_effective(&self) -> bool {
        self.enabled && !self.is_identity()
    }
}

/// Tight local rasterized alpha mask covering only a region's padded pixel bounding box.
pub struct LocalRegionMask {
    pub x0: u32,
    pub y0: u32,
    pub w: u32,
    pub h: u32,
    pub weights: Vec<f32>,
}

/// Map a Mod texture index into Live2D's texture atlas slot index (if used by Live2D).
pub fn mod_tex_idx_to_l2d_slot(loaded: &LoadedMod, tex_idx: usize) -> Option<usize> {
    if let Some(ref unity) = loaded.unity {
        unity
            .live2d
            .as_ref()
            .and_then(|ext| ext.texture_indices.iter().position(|&idx| idx == tex_idx))
    } else if loaded.live2d.is_some() {
        Some(tex_idx)
    } else {
        None
    }
}

/// Map a Live2D texture atlas slot index back to the Mod's global `textures()` index.
pub fn l2d_slot_to_mod_tex_idx(loaded: &LoadedMod, l2d_slot: usize) -> usize {
    if let Some(ref unity) = loaded.unity {
        if let Some(ref ext) = unity.live2d {
            if let Some(&idx) = ext.texture_indices.get(l2d_slot) {
                return idx;
            }
        }
    }
    l2d_slot
}

/// Extract all selectable used UV regions on `tex_idx` from the loaded Live2D or 3D Mesh mod.
pub fn extract_texture_regions(
    loaded: &LoadedMod,
    tex_idx: usize,
    mode: RegionGroupingMode,
) -> Vec<TextureUvRegion> {
    let Some(tex) = loaded.textures().get(tex_idx) else {
        return Vec::new();
    };
    let (tw, th) = (tex.width.max(1), tex.height.max(1));

    // 1. Live2D Mod: build exact ArtMesh / Part UV regions
    if let (Some(ref l2d), Some(l2d_slot)) = (&loaded.live2d, mod_tex_idx_to_l2d_slot(loaded, tex_idx))
    {
        let meshes = l2d.runtime.meshes();
        match mode {
            RegionGroupingMode::ByPart => {
                let mut grouped: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
                for (didx, mesh) in meshes.iter().enumerate() {
                    if mesh.indices().len() < 3 || mesh.vertices().is_empty() {
                        continue;
                    }
                    let slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
                    if slot != l2d_slot {
                        continue;
                    }
                    let p_idx = l2d.drawable_parent_parts.get(didx).copied().flatten();
                    grouped.entry(p_idx).or_default().push(didx);
                }

                let mut regions = Vec::with_capacity(grouped.len());
                for (p_opt, drawables) in grouped {
                    if let Some(p_idx) = p_opt {
                        if let Some(reg) =
                            build_live2d_part_region(l2d, tex_idx, tw, th, p_idx, &drawables)
                        {
                            regions.push(reg);
                        }
                    } else {
                        // Drawables without a parent part become individual regions
                        for didx in drawables {
                            if let Some(reg) =
                                build_live2d_drawable_region(l2d, tex_idx, tw, th, didx)
                            {
                                regions.push(reg);
                            }
                        }
                    }
                }
                return regions;
            }
            RegionGroupingMode::ByMesh => {
                let mut regions = Vec::new();
                for (didx, mesh) in meshes.iter().enumerate() {
                    if mesh.indices().len() < 3 || mesh.vertices().is_empty() {
                        continue;
                    }
                    let slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
                    if slot != l2d_slot {
                        continue;
                    }
                    if let Some(reg) = build_live2d_drawable_region(l2d, tex_idx, tw, th, didx) {
                        regions.push(reg);
                    }
                }
                return regions;
            }
        }
    }

    // 2. 3D Mesh Mod: extract each Unity Mesh's UV island (flipping Unity bottom-up V to top-down)
    let mut regions = Vec::new();
    for (mesh_idx, mesh) in loaded.meshes().iter().enumerate() {
        if mesh.uvs.len() != mesh.positions.len() || mesh.indices.len() < 3 {
            continue;
        }
        let mut tris = Vec::with_capacity(mesh.indices.len() / 3);
        let mut min_u = f32::INFINITY;
        let mut min_v = f32::INFINITY;
        let mut max_u = f32::NEG_INFINITY;
        let mut max_v = f32::NEG_INFINITY;
        let mut area = 0.0f32;

        for tri in mesh.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= mesh.uvs.len() || i1 >= mesh.uvs.len() || i2 >= mesh.uvs.len() {
                continue;
            }
            let norm = |uv: [f32; 2]| -> [f32; 2] {
                let u = if uv[0] >= 0.0 && uv[0] <= 1.0 {
                    uv[0]
                } else {
                    uv[0].rem_euclid(1.0)
                };
                let v_raw = 1.0 - uv[1];
                let v = if v_raw >= 0.0 && v_raw <= 1.0 {
                    v_raw
                } else {
                    v_raw.rem_euclid(1.0)
                };
                [u, v]
            };
            let a = norm(mesh.uvs[i0]);
            let b = norm(mesh.uvs[i1]);
            let c = norm(mesh.uvs[i2]);
            let tri_area = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() * 0.5;
            if tri_area < 1e-8 {
                continue;
            }
            for p in [a, b, c] {
                min_u = min_u.min(p[0]);
                min_v = min_v.min(p[1]);
                max_u = max_u.max(p[0]);
                max_v = max_v.max(p[1]);
            }
            area += tri_area;
            tris.push([a, b, c]);
        }

        if tris.is_empty() || !min_u.is_finite() {
            continue;
        }
        let uv_bounds = [min_u, min_v, max_u, max_v];
        let pixel_bounds = uv_bounds_to_pixel_bounds(uv_bounds, tw, th, 0);
        regions.push(TextureUvRegion {
            id: format!("mesh:{}:{}", mesh_idx, mesh.name),
            target: RegionTarget::UnityMesh { mesh_idx },
            tex_idx,
            label: mesh.name.clone(),
            sub_label: format!("Mesh #{} · {} 三角形", mesh_idx, tris.len()),
            part_idx: None,
            part_id: None,
            part_name: None,
            part_breadcrumb: Vec::new(),
            drawable_indices: Vec::new(),
            uv_triangles: tris,
            uv_bounds,
            sub_uv_bounds: vec![uv_bounds],
            pixel_bounds,
            uv_area: area,
        });
    }
    regions
}

/// Extract a composite UV region for a specific Live2D Part (automatically including child Parts if it's a container).
pub fn extract_region_for_live2d_part(
    loaded: &LoadedMod,
    tex_idx: usize,
    part_idx: usize,
) -> Option<TextureUvRegion> {
    let l2d = loaded.live2d.as_ref()?;
    let tex = loaded.textures().get(tex_idx)?;
    let l2d_slot = mod_tex_idx_to_l2d_slot(loaded, tex_idx)?;
    let meshes = l2d.runtime.meshes();

    let mut drawables: Vec<usize> = l2d
        .drawables_for_part(part_idx, false)
        .into_iter()
        .filter(|&d| {
            meshes
                .get(d)
                .is_some_and(|m| usize::try_from(m.texture_index()).unwrap_or(0) == l2d_slot)
        })
        .collect();
    if drawables.is_empty() {
        drawables = l2d
            .drawables_for_part(part_idx, true)
            .into_iter()
            .filter(|&d| {
                meshes
                    .get(d)
                    .is_some_and(|m| usize::try_from(m.texture_index()).unwrap_or(0) == l2d_slot)
            })
            .collect();
    }
    if drawables.is_empty() {
        return None;
    }
    build_live2d_part_region(l2d, tex_idx, tex.width.max(1), tex.height.max(1), part_idx, &drawables)
}

fn build_live2d_part_region(
    l2d: &crate::live2d::Live2dScene,
    tex_idx: usize,
    tw: u32,
    th: u32,
    part_idx: usize,
    drawables: &[usize],
) -> Option<TextureUvRegion> {
    let (tris, uv_bounds, sub_uv_bounds, area) = collect_live2d_uv_triangles(l2d, drawables)?;
    let part_id = l2d
        .runtime
        .part_ids()
        .get(part_idx)
        .cloned()
        .unwrap_or_else(|| format!("Part#{}", part_idx));
    let part_name = l2d.part_display_label(part_idx);
    let breadcrumb = l2d.part_breadcrumb(part_idx);
    let sub_label = if part_name != part_id {
        format!("{} · {} 网格", part_id, drawables.len())
    } else {
        format!("{} 网格", drawables.len())
    };
    let pixel_bounds = uv_bounds_to_pixel_bounds(uv_bounds, tw, th, 0);
    Some(TextureUvRegion {
        id: format!("l2d_part:{}", part_id),
        target: RegionTarget::Live2dPart { part_idx },
        tex_idx,
        label: part_name.clone(),
        sub_label,
        part_idx: Some(part_idx),
        part_id: Some(part_id),
        part_name: Some(part_name),
        part_breadcrumb: breadcrumb,
        drawable_indices: drawables.to_vec(),
        uv_triangles: tris,
        uv_bounds,
        sub_uv_bounds,
        pixel_bounds,
        uv_area: area,
    })
}

fn build_live2d_drawable_region(
    l2d: &crate::live2d::Live2dScene,
    tex_idx: usize,
    tw: u32,
    th: u32,
    didx: usize,
) -> Option<TextureUvRegion> {
    let (tris, uv_bounds, sub_uv_bounds, area) = collect_live2d_uv_triangles(l2d, &[didx])?;
    let mesh_id = l2d
        .drawable_ids
        .get(didx)
        .cloned()
        .unwrap_or_else(|| format!("ArtMesh{}", didx));
    let part_idx = l2d.drawable_parent_parts.get(didx).copied().flatten();
    let part_id = part_idx.and_then(|pi| l2d.runtime.part_ids().get(pi).cloned());
    let part_name = part_idx.map(|pi| l2d.part_display_label(pi));
    let breadcrumb = part_idx.map(|pi| l2d.part_breadcrumb(pi)).unwrap_or_default();
    let sub_label = match (&part_name, &part_id) {
        (Some(pn), Some(pid)) if pn != pid => format!("{} ({})", pn, pid),
        (Some(pn), _) => pn.clone(),
        _ => "未归属部件".to_string(),
    };
    let pixel_bounds = uv_bounds_to_pixel_bounds(uv_bounds, tw, th, 0);
    Some(TextureUvRegion {
        id: format!("l2d_mesh:{}", mesh_id),
        target: RegionTarget::Live2dDrawable {
            drawable_idx: didx,
            part_idx,
        },
        tex_idx,
        label: mesh_id,
        sub_label,
        part_idx,
        part_id,
        part_name,
        part_breadcrumb: breadcrumb,
        drawable_indices: vec![didx],
        uv_triangles: tris,
        uv_bounds,
        sub_uv_bounds,
        pixel_bounds,
        uv_area: area,
    })
}

fn collect_live2d_uv_triangles(
    l2d: &crate::live2d::Live2dScene,
    drawables: &[usize],
) -> Option<(Vec<[[f32; 2]; 3]>, [f32; 4], Vec<[f32; 4]>, f32)> {
    let meshes = l2d.runtime.meshes();
    let mut tris = Vec::new();
    let mut sub_bounds = Vec::new();
    let mut min_u = f32::INFINITY;
    let mut min_v = f32::INFINITY;
    let mut max_u = f32::NEG_INFINITY;
    let mut max_v = f32::NEG_INFINITY;
    let mut total_area = 0.0f32;

    for &didx in drawables {
        let Some(mesh) = meshes.get(didx) else {
            continue;
        };
        let verts = mesh.vertices();
        let mut s_min_u = f32::INFINITY;
        let mut s_min_v = f32::INFINITY;
        let mut s_max_u = f32::NEG_INFINITY;
        let mut s_max_v = f32::NEG_INFINITY;
        let mut has_tri = false;
        for tri in mesh.indices().chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                continue;
            }
            let a = verts[i0].uv();
            let b = verts[i1].uv();
            let c = verts[i2].uv();
            let area = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() * 0.5;
            if !area.is_finite() || area < 1e-9 {
                continue;
            }
            for p in [a, b, c] {
                let pu = p[0].clamp(0.0, 1.0);
                let pv = p[1].clamp(0.0, 1.0);
                min_u = min_u.min(pu);
                min_v = min_v.min(pv);
                max_u = max_u.max(pu);
                max_v = max_v.max(pv);
                s_min_u = s_min_u.min(pu);
                s_min_v = s_min_v.min(pv);
                s_max_u = s_max_u.max(pu);
                s_max_v = s_max_v.max(pv);
            }
            total_area += area;
            has_tri = true;
            tris.push([a, b, c]);
        }
        if has_tri && s_min_u.is_finite() {
            sub_bounds.push([s_min_u, s_min_v, s_max_u, s_max_v]);
        }
    }

    if tris.is_empty() || !min_u.is_finite() {
        return None;
    }
    Some((tris, [min_u, min_v, max_u, max_v], sub_bounds, total_area))
}

/// Convert normalized UV bounds `[min_u, min_v, max_u, max_v]` to clamped pixel bbox `[x0, y0, x1, y1]`.
pub fn uv_bounds_to_pixel_bounds(uv_bounds: [f32; 4], tw: u32, th: u32, pad_px: u32) -> [u32; 4] {
    let x0 = ((uv_bounds[0].clamp(0.0, 1.0) * tw as f32).floor() as i64 - pad_px as i64)
        .clamp(0, tw.saturating_sub(1) as i64) as u32;
    let y0 = ((uv_bounds[1].clamp(0.0, 1.0) * th as f32).floor() as i64 - pad_px as i64)
        .clamp(0, th.saturating_sub(1) as i64) as u32;
    let x1 = ((uv_bounds[2].clamp(0.0, 1.0) * tw as f32).ceil() as i64 + pad_px as i64)
        .clamp((x0 + 1) as i64, tw as i64) as u32;
    let y1 = ((uv_bounds[3].clamp(0.0, 1.0) * th as f32).ceil() as i64 + pad_px as i64)
        .clamp((y0 + 1) as i64, th as i64) as u32;
    [x0, y0, x1, y1]
}

/// Hit-test normalized texture point `(u, v)` against extracted UV regions.
/// Returns matching region indices sorted smallest-area-first (most specific hit first).
pub fn hit_test_uv_regions(regions: &[TextureUvRegion], u: f32, v: f32) -> Vec<usize> {
    let mut hits: Vec<(usize, f32)> = Vec::new();
    for (idx, r) in regions.iter().enumerate() {
        if u < r.uv_bounds[0] - 0.002
            || u > r.uv_bounds[2] + 0.002
            || v < r.uv_bounds[1] - 0.002
            || v > r.uv_bounds[3] + 0.002
        {
            continue;
        }
        let mut inside = false;
        for &[a, b, c] in &r.uv_triangles {
            if point_in_triangle_2d([u, v], a, b, c) {
                inside = true;
                break;
            }
        }
        if inside {
            hits.push((idx, r.uv_area));
        }
    }
    hits.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    hits.into_iter().map(|(i, _)| i).collect()
}

#[inline]
fn point_in_triangle_2d(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let d1 = (p[0] - b[0]) * (a[1] - b[1]) - (a[0] - b[0]) * (p[1] - b[1]);
    let d2 = (p[0] - c[0]) * (b[1] - c[1]) - (b[0] - c[0]) * (p[1] - c[1]);
    let d3 = (p[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (p[1] - a[1]);
    let has_neg = (d1 < -1e-6) || (d2 < -1e-6) || (d3 < -1e-6);
    let has_pos = (d1 > 1e-6) || (d2 > 1e-6) || (d3 > 1e-6);
    !(has_neg && has_pos)
}

/// Rasterize a region's exact UV triangles into a tight local mask with dilation (`pad_px`) and feather (`feather_px`).
pub fn rasterize_region_mask(
    uv_triangles: &[[[f32; 2]; 3]],
    uv_bounds: [f32; 4],
    tw: u32,
    th: u32,
    pad_px: u32,
    feather_px: u32,
) -> LocalRegionMask {
    let pad = pad_px.min(24);
    let feather = feather_px.min(16);
    let [x0, y0, x1, y1] = uv_bounds_to_pixel_bounds(uv_bounds, tw, th, pad + feather);
    let mw = (x1 - x0).max(1) as usize;
    let mh = (y1 - y0).max(1) as usize;
    let mut buf = vec![0.0f32; mw * mh];

    let tw_f = tw as f32;
    let th_f = th as f32;
    let x0_f = x0 as f32;
    let y0_f = y0 as f32;

    for &[a, b, c] in uv_triangles {
        let p0 = [a[0] * tw_f - x0_f, a[1] * th_f - y0_f];
        let p1 = [b[0] * tw_f - x0_f, b[1] * th_f - y0_f];
        let p2 = [c[0] * tw_f - x0_f, c[1] * th_f - y0_f];

        let area = (p2[0] - p0[0]) * (p1[1] - p0[1]) - (p2[1] - p0[1]) * (p1[0] - p0[0]);
        if area.abs() < 1e-5 {
            continue;
        }
        let inv = 1.0 / area;

        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil() as usize).min(mw - 1);
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil() as usize).min(mh - 1);
        if min_x > max_x || min_y > max_y {
            continue;
        }

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row = y * mw;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = ((px - p1[0]) * (p2[1] - p1[1]) - (py - p1[1]) * (p2[0] - p1[0])) * inv;
                let w1 = ((px - p2[0]) * (p0[1] - p2[1]) - (py - p2[1]) * (p0[0] - p2[0])) * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                    buf[row + x] = 1.0;
                }
            }
        }
    }

    // Separable box dilation (`pad_px`)
    if pad > 0 {
        let r = pad as isize;
        let mut tmp = vec![0.0f32; mw * mh];
        for y in 0..mh {
            let row = y * mw;
            for x in 0..mw {
                let lo = (x as isize - r).max(0) as usize;
                let hi = (x as isize + r).min(mw as isize - 1) as usize;
                let mut m = 0.0f32;
                for k in lo..=hi {
                    if buf[row + k] > m {
                        m = buf[row + k];
                        if m >= 1.0 {
                            break;
                        }
                    }
                }
                tmp[row + x] = m;
            }
        }
        for y in 0..mh {
            let lo = (y as isize - r).max(0) as usize;
            let hi = (y as isize + r).min(mh as isize - 1) as usize;
            for x in 0..mw {
                let mut m = 0.0f32;
                for ky in lo..=hi {
                    let v = tmp[ky * mw + x];
                    if v > m {
                        m = v;
                        if m >= 1.0 {
                            break;
                        }
                    }
                }
                buf[y * mw + x] = m;
            }
        }
    }

    // Separable box feather blur (`feather_px`)
    if feather > 0 {
        let r = feather as isize;
        let mut tmp = vec![0.0f32; mw * mh];
        for y in 0..mh {
            let row = y * mw;
            for x in 0..mw {
                let lo = (x as isize - r).max(0) as usize;
                let hi = (x as isize + r).min(mw as isize - 1) as usize;
                let mut sum = 0.0f32;
                for k in lo..=hi {
                    sum += buf[row + k];
                }
                tmp[row + x] = sum / (hi - lo + 1) as f32;
            }
        }
        for y in 0..mh {
            let lo = (y as isize - r).max(0) as usize;
            let hi = (y as isize + r).min(mh as isize - 1) as usize;
            let denom = (hi - lo + 1) as f32;
            for x in 0..mw {
                let mut sum = 0.0f32;
                for ky in lo..=hi {
                    sum += tmp[ky * mw + x];
                }
                buf[y * mw + x] = (sum / denom).clamp(0.0, 1.0);
            }
        }
    }

    LocalRegionMask {
        x0,
        y0,
        w: mw as u32,
        h: mh as u32,
        weights: buf,
    }
}

/// Apply one `RegionEditLayer` in-place onto an RGBA8 texture buffer `(tw, th)`.
pub fn apply_region_edit_layer_rgba(
    tw: u32,
    th: u32,
    rgba: &mut [u8],
    layer: &RegionEditLayer,
) {
    if !layer.is_effective() {
        return;
    }
    let mask = rasterize_region_mask(
        &layer.uv_triangles,
        layer.uv_bounds,
        tw,
        th,
        layer.pad_px,
        layer.feather_px,
    );
    let tw_u = tw as usize;
    let mw = mask.w as usize;
    let mh = mask.h as usize;

    // Snapshot the working bbox pixels first so local flip_h / flip_v reads cleanly without feedback
    let mut local_src = vec![0u8; mw * mh * 4];
    for ly in 0..mh {
        let gy = mask.y0 as usize + ly;
        let src_row_off = (gy * tw_u + mask.x0 as usize) * 4;
        let dst_row_off = ly * mw * 4;
        local_src[dst_row_off..dst_row_off + mw * 4]
            .copy_from_slice(&rgba[src_row_off..src_row_off + mw * 4]);
    }

    // Tight bbox (using pad_px) for 1:1 crop/import alignment
    let [bx0, by0, bx1, by1] = uv_bounds_to_pixel_bounds(layer.uv_bounds, tw, th, layer.pad_px);
    let bw_f = (bx1.saturating_sub(bx0)).max(1) as f32;
    let bh_f = (by1.saturating_sub(by0)).max(1) as f32;

    let hue_rad = layer.adjustments.hue_deg.to_radians();
    let cos_h = hue_rad.cos();
    let sin_h = hue_rad.sin();
    let do_hue = layer.adjustments.hue_deg.abs() > 1e-3;
    let do_sat = (layer.adjustments.saturation - 1.0).abs() > 1e-4;
    let do_bc = layer.adjustments.brightness.abs() > 1e-4
        || (layer.adjustments.contrast - 1.0).abs() > 1e-4;
    let do_alpha = (layer.adjustments.alpha_scale - 1.0).abs() > 1e-4;
    let do_tint = layer.tint_strength > 1e-4;
    let tint_s = layer.tint_strength.clamp(0.0, 1.0);

    for ly in 0..mh {
        let gy = mask.y0 as usize + ly;
        for lx in 0..mw {
            let m = mask.weights[ly * mw + lx];
            if m <= 1e-4 {
                continue;
            }
            let gx = mask.x0 as usize + lx;
            let dst_i = (gy * tw_u + gx) * 4;

            if layer.erase_transparent {
                let cur_a = rgba[dst_i + 3] as f32;
                rgba[dst_i + 3] = (cur_a * (1.0 - m)).clamp(0.0, 255.0).round() as u8;
                continue;
            }

            let src_px: [u8; 4] = if let Some((rw, rh, ref rdata, fit_to_bounds)) =
                layer.replacement_image
            {
                if fit_to_bounds {
                    let mut u = ((gx as f32 + 0.5) - bx0 as f32) / bw_f;
                    let mut v = ((gy as f32 + 0.5) - by0 as f32) / bh_f;
                    if layer.adjustments.flip_h {
                        u = 1.0 - u;
                    }
                    if layer.adjustments.flip_v {
                        v = 1.0 - v;
                    }
                    sample_rgba_bilinear(rw, rh, rdata, u, v)
                } else {
                    let mut sx = gx as f32 / tw.max(1) as f32;
                    let mut sy = gy as f32 / th.max(1) as f32;
                    if layer.adjustments.flip_h {
                        sx = 1.0 - sx;
                    }
                    if layer.adjustments.flip_v {
                        sy = 1.0 - sy;
                    }
                    sample_rgba_bilinear(rw, rh, rdata, sx, sy)
                }
            } else {
                let slx = if layer.adjustments.flip_h {
                    mw - 1 - lx
                } else {
                    lx
                };
                let sly = if layer.adjustments.flip_v {
                    mh - 1 - ly
                } else {
                    ly
                };
                let si = (sly * mw + slx) * 4;
                [
                    local_src[si],
                    local_src[si + 1],
                    local_src[si + 2],
                    local_src[si + 3],
                ]
            };

            let mut r = src_px[0] as f32 * (1.0 / 255.0);
            let mut g = src_px[1] as f32 * (1.0 / 255.0);
            let mut b = src_px[2] as f32 * (1.0 / 255.0);
            let mut a = src_px[3] as f32 * (1.0 / 255.0);

            if do_bc {
                r = (r - 0.5) * layer.adjustments.contrast + 0.5 + layer.adjustments.brightness;
                g = (g - 0.5) * layer.adjustments.contrast + 0.5 + layer.adjustments.brightness;
                b = (b - 0.5) * layer.adjustments.contrast + 0.5 + layer.adjustments.brightness;
            }
            if do_sat {
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = luma + (r - luma) * layer.adjustments.saturation;
                g = luma + (g - luma) * layer.adjustments.saturation;
                b = luma + (b - luma) * layer.adjustments.saturation;
            }
            if do_hue {
                let k = (1.0 - cos_h) / 3.0;
                let s = sin_h / 3.0_f32.sqrt();
                let nr = r * (cos_h + k) + g * (k - s) + b * (k + s);
                let ng = r * (k + s) + g * (cos_h + k) + b * (k - s);
                let nb = r * (k - s) + g * (k + s) + b * (cos_h + k);
                r = nr;
                g = ng;
                b = nb;
            }
            if do_tint {
                // Luminance-preserving tint colorize blend
                let tr = r * layer.tint_rgb[0];
                let tg = g * layer.tint_rgb[1];
                let tb = b * layer.tint_rgb[2];
                r = r * (1.0 - tint_s) + tr * tint_s;
                g = g * (1.0 - tint_s) + tg * tint_s;
                b = b * (1.0 - tint_s) + tb * tint_s;
            }
            if do_alpha {
                a *= layer.adjustments.alpha_scale;
            }

            let er = r.clamp(0.0, 1.0) * 255.0;
            let eg = g.clamp(0.0, 1.0) * 255.0;
            let eb = b.clamp(0.0, 1.0) * 255.0;
            let ea = a.clamp(0.0, 1.0) * 255.0;

            let inv_m = 1.0 - m;
            rgba[dst_i] = (rgba[dst_i] as f32 * inv_m + er * m + 0.5).clamp(0.0, 255.0) as u8;
            rgba[dst_i + 1] =
                (rgba[dst_i + 1] as f32 * inv_m + eg * m + 0.5).clamp(0.0, 255.0) as u8;
            rgba[dst_i + 2] =
                (rgba[dst_i + 2] as f32 * inv_m + eb * m + 0.5).clamp(0.0, 255.0) as u8;
            rgba[dst_i + 3] =
                (rgba[dst_i + 3] as f32 * inv_m + ea * m + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
}

/// Export only a single UV region as a cropped PNG (aligned to `pad_px` bounds, optionally masking outside pixels).
pub fn export_region_png(
    tw: u32,
    th: u32,
    rgba: &[u8],
    region: &TextureUvRegion,
    pad_px: u32,
    mask_outside: bool,
    output_path: &Path,
) -> Result<(u32, u32)> {
    let [bx0, by0, bx1, by1] = uv_bounds_to_pixel_bounds(region.uv_bounds, tw, th, pad_px);
    let cw = (bx1 - bx0).max(1);
    let ch = (by1 - by0).max(1);
    let mask = if mask_outside {
        Some(rasterize_region_mask(
            &region.uv_triangles,
            region.uv_bounds,
            tw,
            th,
            pad_px,
            0,
        ))
    } else {
        None
    };

    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for ly in 0..ch as usize {
        let gy = by0 as usize + ly;
        for lx in 0..cw as usize {
            let gx = bx0 as usize + lx;
            let si = (gy * tw as usize + gx) * 4;
            let di = (ly * cw as usize + lx) * 4;
            let mut px = [rgba[si], rgba[si + 1], rgba[si + 2], rgba[si + 3]];
            if let Some(ref m) = mask {
                if gx >= m.x0 as usize
                    && gy >= m.y0 as usize
                    && gx < (m.x0 + m.w) as usize
                    && gy < (m.y0 + m.h) as usize
                {
                    let w = m.weights[(gy - m.y0 as usize) * m.w as usize + (gx - m.x0 as usize)];
                    px[3] = (px[3] as f32 * w + 0.5).clamp(0.0, 255.0) as u8;
                } else {
                    px[3] = 0;
                }
            }
            out[di..di + 4].copy_from_slice(&px);
        }
    }

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let img = image::RgbaImage::from_raw(cw, ch, out)
        .ok_or_else(|| anyhow!("无法创建区域导出图像"))?;
    img.save(output_path)?;
    Ok((cw, ch))
}

#[inline]
fn sample_rgba_bilinear(w: u32, h: u32, data: &[u8], u: f32, v: f32) -> [u8; 4] {
    if w == 0 || h == 0 || data.len() < (w as usize) * (h as usize) * 4 {
        return [0, 0, 0, 0];
    }
    let fx = u.clamp(0.0, 1.0) * (w - 1) as f32;
    let fy = v.clamp(0.0, 1.0) * (h - 1) as f32;
    let x0 = (fx.floor() as usize).min(w as usize - 1);
    let y0 = (fy.floor() as usize).min(h as usize - 1);
    let x1 = (x0 + 1).min(w as usize - 1);
    let y1 = (y0 + 1).min(h as usize - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let wu = w as usize;
    let i00 = (y0 * wu + x0) * 4;
    let i10 = (y0 * wu + x1) * 4;
    let i01 = (y1 * wu + x0) * 4;
    let i11 = (y1 * wu + x1) * 4;

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let mut out = [0u8; 4];
    for c in 0..4 {
        let val = data[i00 + c] as f32 * w00
            + data[i10 + c] as f32 * w10
            + data[i01 + c] as f32 * w01
            + data[i11 + c] as f32 * w11;
        out[c] = (val + 0.5).clamp(0.0, 255.0) as u8;
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextureAdjustments {
    pub brightness: f32,  // -1.0 .. 1.0
    pub contrast: f32,    // 0.2 .. 2.5
    pub saturation: f32,  // 0.0 .. 2.5
    pub hue_deg: f32,     // -180.0 .. 180.0
    pub alpha_scale: f32, // 0.0 .. 2.0
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Default for TextureAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            hue_deg: 0.0,
            alpha_scale: 1.0,
            flip_h: false,
            flip_v: false,
        }
    }
}

impl TextureAdjustments {
    pub fn is_identity(&self) -> bool {
        self.brightness.abs() < 1e-4
            && (self.contrast - 1.0).abs() < 1e-4
            && (self.saturation - 1.0).abs() < 1e-4
            && self.hue_deg.abs() < 1e-3
            && (self.alpha_scale - 1.0).abs() < 1e-4
            && !self.flip_h
            && !self.flip_v
    }
}

/// Apply non-destructive color grading & flipping to RGBA8 pixel buffer.
pub fn apply_texture_adjustments_rgba(
    w: u32,
    h: u32,
    src: &[u8],
    adj: &TextureAdjustments,
) -> Vec<u8> {
    if adj.is_identity() {
        return src.to_vec();
    }
    let w = w as usize;
    let h = h as usize;
    let mut out = vec![0u8; w * h * 4];

    let hue_rad = adj.hue_deg.to_radians();
    let cos_h = hue_rad.cos();
    let sin_h = hue_rad.sin();
    let do_hue = adj.hue_deg.abs() > 1e-3;
    let do_sat = (adj.saturation - 1.0).abs() > 1e-4;
    let do_bc = adj.brightness.abs() > 1e-4 || (adj.contrast - 1.0).abs() > 1e-4;
    let do_alpha = (adj.alpha_scale - 1.0).abs() > 1e-4;

    for y in 0..h {
        let sy = if adj.flip_v { h - 1 - y } else { y };
        for x in 0..w {
            let sx = if adj.flip_h { w - 1 - x } else { x };
            let si = (sy * w + sx) * 4;
            let di = (y * w + x) * 4;

            let mut r = src[si] as f32 * (1.0 / 255.0);
            let mut g = src[si + 1] as f32 * (1.0 / 255.0);
            let mut b = src[si + 2] as f32 * (1.0 / 255.0);
            let mut a = src[si + 3] as f32 * (1.0 / 255.0);

            if do_bc {
                r = (r - 0.5) * adj.contrast + 0.5 + adj.brightness;
                g = (g - 0.5) * adj.contrast + 0.5 + adj.brightness;
                b = (b - 0.5) * adj.contrast + 0.5 + adj.brightness;
            }

            if do_sat {
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = luma + (r - luma) * adj.saturation;
                g = luma + (g - luma) * adj.saturation;
                b = luma + (b - luma) * adj.saturation;
            }

            if do_hue {
                // Rodrigues rotation around (1, 1, 1) luminance axis
                let k = (1.0 - cos_h) / 3.0;
                let s = sin_h / 3.0_f32.sqrt();
                let nr = r * (cos_h + k) + g * (k - s) + b * (k + s);
                let ng = r * (k + s) + g * (cos_h + k) + b * (k - s);
                let nb = r * (k - s) + g * (k + s) + b * (cos_h + k);
                r = nr;
                g = ng;
                b = nb;
            }

            if do_alpha {
                a *= adj.alpha_scale;
            }

            out[di] = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[di + 1] = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[di + 2] = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[di + 3] = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// Manages all pending non-destructive edits on the currently loaded mod and saves as a new mod.
#[derive(Default)]
pub struct ModEditSession {
    /// Original untouched texture snapshots: tex_idx -> (w, h, rgba)
    orig_textures: HashMap<usize, (u32, u32, Vec<u8>)>,
    /// Replaced base image (before color grading): tex_idx -> (w, h, rgba)
    replaced_bases: HashMap<usize, (u32, u32, Vec<u8>)>,
    /// Non-destructive color/flip adjustments per texture index
    pub tex_adjustments: HashMap<usize, TextureAdjustments>,
    /// Non-destructive local UV region edit layers per texture index
    pub region_edits: HashMap<usize, Vec<RegionEditLayer>>,
    /// Unbound standalone sprites inserted into an existing texture atlas (auto-repacked, zero overlap)
    pub loose_sprites: HashMap<usize, Vec<LooseAtlasSprite>>,
    /// Original untouched `.moc3` bytes snapshot before first structural/UV edit
    orig_moc3: Option<Vec<u8>>,
    /// Original untouched Live2D part display names before first part edit
    orig_part_display_names: Option<HashMap<String, String>>,
    /// Per-texture snapshot of original Live2D ArtMesh UV floats before first atlas repack
    orig_l2d_uvs_by_tex: HashMap<usize, HashMap<usize, Vec<f32>>>,
    /// Per-texture snapshot of original Unity 3D Mesh UVs before first atlas repack
    orig_mesh3d_uvs_by_tex: HashMap<usize, HashMap<usize, Vec<[f32; 2]>>>,
    /// Texture indices that have undergone atlas repacking (UV remapping)
    repacked_textures: HashSet<usize>,
    /// Monotonic counter for unique loose sprite / part / mesh IDs
    next_item_seq: u64,
    /// Original TextAsset contents: text_idx -> original_text
    orig_texts: HashMap<usize, String>,
    /// Applied asset JSON strings for UI round-trip display: (sf_idx, path_id) -> json
    pub edited_asset_jsons: HashMap<(usize, i64), String>,
    /// Unity binary repacking patch
    pub patch: UnityModPatch,
    /// Human-readable change log for UI display
    pub change_log: Vec<String>,
    /// Standalone dirty flag (for StandaloneLive2d / StandaloneImage)
    standalone_dirty_count: usize,
}

impl ModEditSession {
    pub fn reset(&mut self) {
        self.orig_textures.clear();
        self.replaced_bases.clear();
        self.tex_adjustments.clear();
        self.region_edits.clear();
        self.loose_sprites.clear();
        self.orig_moc3 = None;
        self.orig_part_display_names = None;
        self.orig_l2d_uvs_by_tex.clear();
        self.orig_mesh3d_uvs_by_tex.clear();
        self.repacked_textures.clear();
        self.next_item_seq = 0;
        self.orig_texts.clear();
        self.edited_asset_jsons.clear();
        self.patch.clear();
        self.change_log.clear();
        self.standalone_dirty_count = 0;
    }

    pub fn has_moc3_edits(&self) -> bool {
        self.orig_moc3.is_some()
    }

    fn ensure_orig_moc3(&mut self, loaded: &LoadedMod) {
        if self.orig_moc3.is_none() {
            if let Some(ref l2d) = loaded.live2d {
                self.orig_moc3 = Some(l2d.moc3_bytes.clone());
                self.orig_part_display_names = Some(l2d.part_display_names.clone());
            }
        }
    }

    pub fn edit_count(&self) -> usize {
        self.patch.total_edit_count() + self.standalone_dirty_count
    }

    pub fn has_edits(&self) -> bool {
        self.edit_count() > 0
    }

    fn ensure_orig_texture(&mut self, loaded: &LoadedMod, tex_idx: usize) {
        if !self.orig_textures.contains_key(&tex_idx) {
            if let Some(t) = loaded.textures().get(tex_idx) {
                self.orig_textures
                    .insert(tex_idx, (t.width, t.height, t.rgba.clone()));
            }
        }
    }

    /// Replace a texture from an external PNG/JPG/WebP/BMP file and sync live 2D/Live2D previews.
    pub fn replace_texture_from_file(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        img_path: &Path,
    ) -> Result<(u32, u32)> {
        let img = image::open(img_path)?.to_rgba8();
        let (w, h) = img.dimensions();
        let raw = img.into_raw();
        self.ensure_orig_texture(loaded, tex_idx);
        self.replaced_bases.insert(tex_idx, (w, h, raw));
        self.tex_adjustments
            .insert(tex_idx, TextureAdjustments::default());
        self.recompute_texture(loaded, tex_idx)?;
        let fname = img_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.push_log(format!("替换贴图 #{} ← {} ({}×{})", tex_idx, fname, w, h));
        Ok((w, h))
    }

    /// Apply live color/flip adjustments to texture `tex_idx` and update preview immediately.
    pub fn set_texture_adjustments(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        adj: TextureAdjustments,
    ) -> Result<()> {
        self.ensure_orig_texture(loaded, tex_idx);
        let is_id = adj.is_identity();
        self.tex_adjustments.insert(tex_idx, adj);
        self.recompute_texture(loaded, tex_idx)?;
        let prefix = format!("调色贴图 #{}", tex_idx);
        self.change_log.retain(|l| !l.starts_with(&prefix));
        if !is_id {
            self.push_log(format!("{} (已调整)", prefix));
        }
        Ok(())
    }

    /// Thoroughly revert a texture back to its original unmodified pixels AND restore any associated
    /// Live2D `.moc3` meshes/UVs and 3D Mesh UVs that were modified by atlas repacking or part/mesh edits.
    pub fn revert_texture(&mut self, loaded: &mut LoadedMod, tex_idx: usize) -> Result<bool> {
        let mut reverted_any = false;
        self.replaced_bases.remove(&tex_idx);
        self.tex_adjustments.remove(&tex_idx);
        self.region_edits.remove(&tex_idx);
        self.loose_sprites.remove(&tex_idx);

        if let Some((w, h, rgba)) = self.orig_textures.remove(&tex_idx) {
            let pid = write_texture_into_loaded(loaded, tex_idx, w, h, rgba);
            if let Some(pid) = pid {
                self.patch.texture_replacements.remove(&pid);
            }
            reverted_any = true;
        }

        // Restore original 3D Mesh UVs if repacked
        if let Some(saved_3d) = self.orig_mesh3d_uvs_by_tex.remove(&tex_idx) {
            if let Some(ref mut unity) = loaded.unity {
                for (midx, uvs) in saved_3d {
                    if let Some(m) = unity.meshes.get_mut(midx) {
                        m.uvs = uvs;
                        self.patch.mesh_replacements.remove(&m.path_id);
                    }
                }
            }
            reverted_any = true;
        }

        // Restore Live2D .moc3 UVs / meshes so texture pixels & UV geometry NEVER desync
        let was_repacked = self.repacked_textures.remove(&tex_idx);
        let saved_l2d_uvs = self.orig_l2d_uvs_by_tex.remove(&tex_idx);
        if self.orig_moc3.is_some() && (was_repacked || saved_l2d_uvs.is_some() || loaded.textures().len() <= 1) {
            if self.repacked_textures.is_empty() {
                // Thoroughly restore the exact original .moc3 + display names (restores UVs, deleted/added meshes & parts!)
                if let Some(orig_moc) = self.orig_moc3.take() {
                    if let Some(ref mut l2d) = loaded.live2d {
                        if let Some(orig_names) = self.orig_part_display_names.take() {
                            l2d.part_display_names = orig_names;
                        }
                        l2d.solo_part_index = None;
                        l2d.solo_drawable_index = None;
                        l2d.reload_moc3_preserving_state(orig_moc)?;
                    }
                    self.patch.moc3_replacement = None;
                    self.orig_l2d_uvs_by_tex.clear();
                    reverted_any = true;
                }
            } else if let Some(saved_uvs) = saved_l2d_uvs {
                // Multi-atlas mod where another texture still has an active repack: restore exact UVs for this texture
                if let Some(ref mut l2d) = loaded.live2d {
                    let mut moc = l2d.moc3_bytes.clone();
                    restore_moc3_mesh_uvs(&mut moc, &saved_uvs)?;
                    l2d.reload_moc3_preserving_state(moc.clone())?;
                    if loaded.unity.is_some() {
                        self.patch.moc3_replacement = Some(moc);
                    }
                    reverted_any = true;
                }
            }
        }

        if reverted_any {
            self.refresh_standalone_dirty();
            self.push_log(format!("彻底还原贴图 #{} 与关联网格 UV", tex_idx));
        }
        Ok(reverted_any)
    }

    fn refresh_standalone_dirty(&mut self) {
        if self.orig_textures.is_empty()
            && self.orig_moc3.is_none()
            && self.orig_texts.is_empty()
            && self.loose_sprites.values().all(|v| v.is_empty())
            && self.region_edits.values().all(|v| v.is_empty())
        {
            self.standalone_dirty_count = 0;
        }
    }

    /// Thoroughly revert all Live2D `.moc3` edits (Parts, Meshes, UVs) along with all repacked/modified textures.
    pub fn revert_moc3_and_atlases(&mut self, loaded: &mut LoadedMod) -> Result<bool> {
        let mut changed = false;

        // Restore all repacked textures back to original pixels & 3D UVs
        let repacked: Vec<usize> = self.repacked_textures.drain().collect();
        for tidx in repacked {
            self.replaced_bases.remove(&tidx);
            self.tex_adjustments.remove(&tidx);
            self.region_edits.remove(&tidx);
            self.loose_sprites.remove(&tidx);
            if let Some((w, h, rgba)) = self.orig_textures.remove(&tidx) {
                if let Some(pid) = write_texture_into_loaded(loaded, tidx, w, h, rgba) {
                    self.patch.texture_replacements.remove(&pid);
                }
                changed = true;
            }
            if let Some(saved_3d) = self.orig_mesh3d_uvs_by_tex.remove(&tidx) {
                if let Some(ref mut unity) = loaded.unity {
                    for (midx, uvs) in saved_3d {
                        if let Some(m) = unity.meshes.get_mut(midx) {
                            m.uvs = uvs;
                        }
                    }
                }
                changed = true;
            }
        }
        self.orig_l2d_uvs_by_tex.clear();

        if let Some(orig_moc) = self.orig_moc3.take() {
            if let Some(ref mut l2d) = loaded.live2d {
                if let Some(orig_names) = self.orig_part_display_names.take() {
                    l2d.part_display_names = orig_names;
                }
                l2d.manual_part_opacities.clear();
                l2d.solo_part_index = None;
                l2d.solo_drawable_index = None;
                l2d.reload_moc3_preserving_state(orig_moc)?;
            }
            self.patch.moc3_replacement = None;
            self.patch.cubism_part_opacities.clear();
            changed = true;
        }

        if changed {
            self.refresh_standalone_dirty();
            self.push_log("已彻底还原部件、网格与关联图集".to_string());
        }
        Ok(changed)
    }

    // ── Atlas Auto-Repacking & Texture / Mesh / Part CRUD ───────────────────

    /// Insert an external image directly into an existing texture atlas (`tex_idx`), automatically
    /// repacking all existing UV islands + unbound sprites with guaranteed ZERO overlap and remapping UVs.
    /// Does NOT require binding the added image to any mesh or part immediately.
    pub fn add_sprite_to_existing_atlas(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        img_path: &Path,
    ) -> Result<(LooseAtlasSprite, u32, u32)> {
        let img = image::open(img_path)?.to_rgba8();
        let (sw, sh) = img.dimensions();
        let raw = img.into_raw();
        let name = img_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sprite".to_string());
        self.next_item_seq += 1;
        let id = format!("loose_sprite_{}_{}", tex_idx, self.next_item_seq);
        let sprite = LooseAtlasSprite {
            id: id.clone(),
            name: name.clone(),
            width: sw,
            height: sh,
            rgba: raw,
            rect_in_atlas: [0, 0, sw, sh],
        };
        self.loose_sprites.entry(tex_idx).or_default().push(sprite);
        let (nw, nh, _) = self.repack_atlas_internal(loaded, tex_idx, &[], false)?;
        let placed = self
            .loose_sprites
            .get(&tex_idx)
            .and_then(|v| v.iter().find(|s| s.id == id))
            .cloned()
            .ok_or_else(|| anyhow!("重排后未找到新增贴图块"))?;
        self.push_log(format!(
            "向贴图 #{} 插入 [{}] ({}×{}) → 重排为 {}×{}",
            tex_idx, name, sw, sh, nw, nh
        ));
        Ok((placed, nw, nh))
    }

    /// Delete an unbound added sprite from an existing texture atlas and automatically repack cleanly.
    pub fn remove_loose_sprite_from_atlas(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        sprite_id: &str,
    ) -> Result<(u32, u32)> {
        let mut removed_name = None;
        if let Some(list) = self.loose_sprites.get_mut(&tex_idx) {
            if let Some(pos) = list.iter().position(|s| s.id == sprite_id) {
                removed_name = Some(list.remove(pos).name);
            }
        }
        let Some(name) = removed_name else {
            bail!("未找到未绑定贴图块 {}", sprite_id);
        };
        let (nw, nh, _) = self.repack_atlas_internal(loaded, tex_idx, &[], true)?;
        self.push_log(format!(
            "从贴图 #{} 删除 [{}] → 自动重排为 {}×{}",
            tex_idx, name, nw, nh
        ));
        Ok((nw, nh))
    }

    /// Re-pack an existing texture atlas cleanly (compacting dead space after deleting meshes/parts).
    pub fn repack_atlas_now(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        allow_shrink: bool,
    ) -> Result<(u32, u32, usize)> {
        let (nw, nh, cnt) = self.repack_atlas_internal(loaded, tex_idx, &[], allow_shrink)?;
        self.push_log(format!(
            "重排贴图 #{} ({} 个区块) → {}×{}",
            tex_idx, cnt, nw, nh
        ));
        Ok((nw, nh, cnt))
    }

    fn repack_atlas_internal(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        exclude_l2d_meshes: &[usize],
        allow_shrink: bool,
    ) -> Result<(u32, u32, usize)> {
        self.ensure_orig_texture(loaded, tex_idx);
        let (orig_w, orig_h, orig_rgba) = loaded
            .textures()
            .get(tex_idx)
            .map(|t| (t.width, t.height, t.rgba.clone()))
            .ok_or_else(|| anyhow!("贴图索引 {} 无效", tex_idx))?;

        let sprites = self
            .loose_sprites
            .get(&tex_idx)
            .cloned()
            .unwrap_or_default();

        let res = repack_texture_atlas(
            loaded,
            tex_idx,
            orig_w,
            orig_h,
            &orig_rgba,
            &sprites,
            exclude_l2d_meshes,
            allow_shrink,
        )?;

        // Update loose sprite coordinates
        if let Some(list) = self.loose_sprites.get_mut(&tex_idx) {
            for (sp, rect) in list.iter_mut().zip(res.sprite_rects.iter()) {
                sp.rect_in_atlas = *rect;
            }
        }

        // Remap Live2D .moc3 UVs if applicable
        if !res.l2d_uv_remaps.is_empty() {
            self.ensure_orig_moc3(loaded);
            if !self.orig_l2d_uvs_by_tex.contains_key(&tex_idx) {
                if let Some(ref l2d) = loaded.live2d {
                    let mids: Vec<usize> = res.l2d_uv_remaps.keys().copied().collect();
                    if let Ok(snap) = snapshot_moc3_mesh_uvs(&l2d.moc3_bytes, &mids) {
                        self.orig_l2d_uvs_by_tex.insert(tex_idx, snap);
                    }
                }
            }
            if let Some(ref mut l2d) = loaded.live2d {
                let mut moc = l2d.moc3_bytes.clone();
                remap_moc3_art_mesh_uvs(&mut moc, &res.l2d_uv_remaps)?;
                l2d.reload_moc3_preserving_state(moc.clone())?;
                if loaded.unity.is_some() {
                    self.patch.moc3_replacement = Some(moc);
                } else {
                    self.standalone_dirty_count += 1;
                }
            }
            self.repacked_textures.insert(tex_idx);
        }

        // Remap Unity 3D Mesh UVs if applicable
        if !res.mesh3d_uv_remaps.is_empty() {
            if !self.orig_mesh3d_uvs_by_tex.contains_key(&tex_idx) {
                if let Some(ref unity) = loaded.unity {
                    let mut snap = HashMap::new();
                    for &midx in res.mesh3d_uv_remaps.keys() {
                        if let Some(m) = unity.meshes.get(midx) {
                            snap.insert(midx, m.uvs.clone());
                        }
                    }
                    self.orig_mesh3d_uvs_by_tex.insert(tex_idx, snap);
                }
            }
            if let Some(ref mut unity) = loaded.unity {
                for (&midx, xform) in &res.mesh3d_uv_remaps {
                    if let Some(mesh) = unity.meshes.get_mut(midx) {
                        for uv in &mut mesh.uvs {
                            let v_top = 1.0 - uv[1];
                            let (nu, nv_top) = xform.apply(uv[0], v_top);
                            uv[0] = nu.clamp(0.0, 1.0);
                            uv[1] = (1.0 - nv_top).clamp(0.0, 1.0);
                        }
                        self.patch.mesh_replacements.insert(mesh.path_id, mesh.clone());
                    }
                }
            }
            self.repacked_textures.insert(tex_idx);
        }

        // Bake new atlas as current base & clear stale-UV region layers
        self.region_edits.remove(&tex_idx);
        self.tex_adjustments.remove(&tex_idx);
        self.replaced_bases
            .insert(tex_idx, (res.new_width, res.new_height, res.new_rgba));
        self.recompute_texture(loaded, tex_idx)?;
        Ok((res.new_width, res.new_height, res.island_count))
    }

    /// Add a brand-new standalone texture page (e.g. `texture_01`) to the loaded mod.
    pub fn add_new_texture_page(
        &mut self,
        loaded: &mut LoadedMod,
        img_path: &Path,
    ) -> Result<(usize, u32, u32)> {
        let img = image::open(img_path)?.to_rgba8();
        let (w, h) = img.dimensions();
        let raw = img.into_raw();
        let name = img_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("texture_{:02}", loaded.textures().len()));

        let new_idx = if let Some(ref mut unity) = loaded.unity {
            let idx = unity.textures.len();
            unity.textures.push(DecodedUnityTexture {
                path_id: -(100_000 + idx as i64),
                name: name.clone(),
                width: w,
                height: h,
                format_id: 4,
                format_name: "RGBA32 (新增)",
                mip_count: 1,
                rgba: raw.clone(),
            });
            if let Some(ref mut ext) = unity.live2d {
                ext.texture_indices.push(idx);
            }
            if let Some(ref mut l2d) = loaded.live2d {
                let vec = Arc::make_mut(&mut l2d.textures);
                vec.push(Live2dTexture {
                    name: name.clone(),
                    width: w,
                    height: h,
                    rgba: raw,
                });
                l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
            }
            self.standalone_dirty_count += 1;
            idx
        } else {
            let idx = loaded.standalone_textures.len();
            loaded.standalone_textures.push(DecodedUnityTexture {
                path_id: idx as i64,
                name: name.clone(),
                width: w,
                height: h,
                format_id: 4,
                format_name: "RGBA32 (新增)",
                mip_count: 1,
                rgba: raw.clone(),
            });
            if let Some(ref mut l2d) = loaded.live2d {
                let vec = Arc::make_mut(&mut l2d.textures);
                vec.push(Live2dTexture {
                    name: name.clone(),
                    width: w,
                    height: h,
                    rgba: raw,
                });
                l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
            }
            self.standalone_dirty_count += 1;
            idx
        };

        self.push_log(format!("新增贴图页 #{} [{}] ({}×{})", new_idx, name, w, h));
        Ok((new_idx, w, h))
    }

    /// Delete an entire texture page from the loaded mod (keeping at least 1 texture page for Live2D).
    pub fn delete_texture_page(&mut self, loaded: &mut LoadedMod, tex_idx: usize) -> Result<String> {
        if loaded.textures().len() <= 1 {
            bail!("至少保留 1 张贴图页；若要清除图内局部贴图，请选中区域或贴图块删除");
        }
        let removed_name = if let Some(ref mut unity) = loaded.unity {
            if tex_idx >= unity.textures.len() {
                bail!("贴图索引 {} 无效", tex_idx);
            }
            let removed = unity.textures.remove(tex_idx);
            self.patch.texture_replacements.remove(&removed.path_id);
            if let Some(ref mut ext) = unity.live2d {
                if let Some(pos) = ext.texture_indices.iter().position(|&i| i == tex_idx) {
                    ext.texture_indices.remove(pos);
                    if let Some(ref mut l2d) = loaded.live2d {
                        let vec = Arc::make_mut(&mut l2d.textures);
                        if pos < vec.len() {
                            vec.remove(pos);
                        }
                        l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
                    }
                }
                for slot in &mut ext.texture_indices {
                    if *slot > tex_idx {
                        *slot -= 1;
                    }
                }
            }
            removed.name
        } else {
            if tex_idx >= loaded.standalone_textures.len() {
                bail!("贴图索引 {} 无效", tex_idx);
            }
            let removed = loaded.standalone_textures.remove(tex_idx);
            if let Some(ref mut l2d) = loaded.live2d {
                let vec = Arc::make_mut(&mut l2d.textures);
                if tex_idx < vec.len() {
                    vec.remove(tex_idx);
                }
                l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
            }
            removed.name
        };

        self.orig_textures.remove(&tex_idx);
        self.replaced_bases.remove(&tex_idx);
        self.tex_adjustments.remove(&tex_idx);
        self.region_edits.remove(&tex_idx);
        self.loose_sprites.remove(&tex_idx);
        self.standalone_dirty_count += 1;
        self.push_log(format!("删除贴图页 #{} [{}]", tex_idx, removed_name));
        Ok(removed_name)
    }

    /// Add a new Live2D Part directly into `.moc3` and hot-reload preview.
    pub fn add_live2d_part(
        &mut self,
        loaded: &mut LoadedMod,
        new_id: &str,
        display_name: &str,
        parent_idx: Option<usize>,
    ) -> Result<usize> {
        self.ensure_orig_moc3(loaded);
        let Some(ref mut l2d) = loaded.live2d else {
            bail!("当前 Mod 不包含 Live2D 模型");
        };
        let clean_id = new_id.trim();
        if clean_id.is_empty() {
            bail!("部件 ID 不能为空");
        }
        if l2d.runtime.part_index(clean_id).is_some() {
            bail!("部件 ID '{}' 已存在", clean_id);
        }
        let mut moc = l2d.moc3_bytes.clone();
        let new_idx = add_moc3_part(&mut moc, clean_id, parent_idx)?;
        if !display_name.trim().is_empty() {
            l2d.part_display_names
                .insert(clean_id.to_string(), display_name.trim().to_string());
        }
        l2d.reload_moc3_preserving_state(moc.clone())?;
        if loaded.unity.is_some() {
            self.patch.moc3_replacement = Some(moc);
        } else {
            self.standalone_dirty_count += 1;
        }
        let lbl = if display_name.trim().is_empty() {
            clean_id.to_string()
        } else {
            display_name.trim().to_string()
        };
        self.push_log(format!("新建部件 [{}] ({})", lbl, clean_id));
        Ok(new_idx)
    }

    /// Edit an existing Live2D Part's ID, display name, or parent Part.
    pub fn edit_live2d_part(
        &mut self,
        loaded: &mut LoadedMod,
        part_idx: usize,
        new_id: Option<&str>,
        new_display_name: Option<&str>,
        new_parent: Option<Option<usize>>,
    ) -> Result<()> {
        self.ensure_orig_moc3(loaded);
        let Some(ref mut l2d) = loaded.live2d else {
            bail!("当前 Mod 不包含 Live2D 模型");
        };
        let old_id = l2d
            .runtime
            .part_ids()
            .get(part_idx)
            .cloned()
            .ok_or_else(|| anyhow!("部件索引 {} 无效", part_idx))?;
        let mut moc = l2d.moc3_bytes.clone();
        let mut effective_id = old_id.clone();

        if let Some(nid) = new_id.map(str::trim).filter(|s| !s.is_empty() && *s != old_id) {
            if l2d.runtime.part_index(nid).is_some() {
                bail!("部件 ID '{}' 已存在", nid);
            }
            rename_moc3_part(&mut moc, part_idx, nid)?;
            if let Some(old_disp) = l2d.part_display_names.remove(&old_id) {
                l2d.part_display_names.insert(nid.to_string(), old_disp);
            }
            effective_id = nid.to_string();
        }
        if let Some(dn) = new_display_name {
            if dn.trim().is_empty() {
                l2d.part_display_names.remove(&effective_id);
            } else {
                l2d.part_display_names
                    .insert(effective_id.clone(), dn.trim().to_string());
            }
        }
        if let Some(parent_opt) = new_parent {
            set_moc3_part_parent(&mut moc, part_idx, parent_opt)?;
        }

        l2d.reload_moc3_preserving_state(moc.clone())?;
        if loaded.unity.is_some() {
            self.patch.moc3_replacement = Some(moc);
        } else {
            self.standalone_dirty_count += 1;
        }
        self.push_log(format!("编辑部件 [{}]", effective_id));
        Ok(())
    }

    /// Delete a Live2D Part (and its owned ArtMeshes) from `.moc3`, optionally auto-repacking affected atlases!
    pub fn delete_live2d_part(
        &mut self,
        loaded: &mut LoadedMod,
        part_idx: usize,
        repack_atlas: bool,
    ) -> Result<usize> {
        self.ensure_orig_moc3(loaded);
        let (label, affected_tex_indices, deleted_cnt) = {
            let Some(ref mut l2d) = loaded.live2d else {
                bail!("当前 Mod 不包含 Live2D 模型");
            };
            let label = l2d.part_display_label(part_idx);
            let drawables = l2d.drawables_for_part(part_idx, true);
            let mut affected_slots: Vec<usize> = Vec::new();
            for &didx in &drawables {
                if let Some(m) = l2d.runtime.meshes().get(didx) {
                    if let Ok(slot) = usize::try_from(m.texture_index()) {
                        if !affected_slots.contains(&slot) {
                            affected_slots.push(slot);
                        }
                    }
                }
            }
            let mut moc = l2d.moc3_bytes.clone();
            let deleted = delete_moc3_part(&mut moc, part_idx)?;
            l2d.manual_part_opacities.remove(&part_idx);
            if l2d.solo_part_index == Some(part_idx) {
                l2d.solo_part_index = None;
            }
            l2d.reload_moc3_preserving_state(moc.clone())?;
            if loaded.unity.is_some() {
                self.patch.moc3_replacement = Some(moc);
            } else {
                self.standalone_dirty_count += 1;
            }
            (label, affected_slots, deleted.len())
        };

        if repack_atlas {
            for slot in affected_tex_indices {
                let tidx = l2d_slot_to_mod_tex_idx(loaded, slot);
                let _ = self.repack_atlas_internal(loaded, tidx, &[], true);
            }
        }
        self.push_log(format!("删除部件 [{}] (移除 {} 个网格)", label, deleted_cnt));
        Ok(deleted_cnt)
    }

    /// Add a brand-new textured quad ArtMesh to `.moc3` and hot-reload preview immediately.
    /// If `spec.uv_rect` matches an unbound loose sprite on that texture page, that loose sprite
    /// is promoted to a bound UV island so subsequent repacks will not duplicate it.
    pub fn add_live2d_mesh(
        &mut self,
        loaded: &mut LoadedMod,
        spec: NewArtMeshSpec,
    ) -> Result<usize> {
        self.ensure_orig_moc3(loaded);
        let tex_idx = l2d_slot_to_mod_tex_idx(loaded, spec.texture_index.max(0) as usize);
        let tex_dims = loaded
            .textures()
            .get(tex_idx)
            .map(|t| (t.width, t.height));

        let new_idx = {
            let Some(ref mut l2d) = loaded.live2d else {
                bail!("当前 Mod 不包含 Live2D 模型");
            };
            if spec.id.trim().is_empty() {
                bail!("网格 ID 不能为空");
            }
            let mut moc = l2d.moc3_bytes.clone();
            let idx = add_moc3_quad_art_mesh(&mut moc, &spec)?;
            l2d.reload_moc3_preserving_state(moc.clone())?;
            if loaded.unity.is_some() {
                self.patch.moc3_replacement = Some(moc);
            } else {
                self.standalone_dirty_count += 1;
            }
            idx
        };

        // Promote matching loose sprite to bound UV island so future repacks keep a single copy
        if let (Some((tw, th)), Some(list)) = (tex_dims, self.loose_sprites.get_mut(&tex_idx)) {
            list.retain(|sp| {
                let r = sp.uv_rect(tw, th);
                let eps = 2e-3;
                !((r[0] - spec.uv_rect[0]).abs() < eps
                    && (r[1] - spec.uv_rect[1]).abs() < eps
                    && (r[2] - spec.uv_rect[2]).abs() < eps
                    && (r[3] - spec.uv_rect[3]).abs() < eps)
            });
        }

        self.push_log(format!("新建网格 [{}] (#{})", spec.id, new_idx));
        Ok(new_idx)
    }

    /// Edit an existing Live2D ArtMesh's ID, owning Part, texture slot, blend mode, opacity, draw order, position/scale, or UVs.
    pub fn edit_live2d_mesh(
        &mut self,
        loaded: &mut LoadedMod,
        mesh_idx: usize,
        edit: ArtMeshEdit,
    ) -> Result<()> {
        self.ensure_orig_moc3(loaded);
        let target_slot = edit.texture_index.or_else(|| {
            loaded
                .live2d
                .as_ref()
                .and_then(|l| l.runtime.meshes().get(mesh_idx))
                .map(|m| m.texture_index())
        });
        let tex_idx = target_slot.map(|s| l2d_slot_to_mod_tex_idx(loaded, s.max(0) as usize));
        let tex_dims = tex_idx.and_then(|ti| loaded.textures().get(ti).map(|t| (t.width, t.height)));

        let old_name = {
            let Some(ref mut l2d) = loaded.live2d else {
                bail!("当前 Mod 不包含 Live2D 模型");
            };
            let old_name = l2d
                .drawable_ids
                .get(mesh_idx)
                .cloned()
                .unwrap_or_else(|| format!("ArtMesh{}", mesh_idx));
            let mut moc = l2d.moc3_bytes.clone();
            edit_moc3_art_mesh(&mut moc, mesh_idx, &edit)?;
            l2d.reload_moc3_preserving_state(moc.clone())?;
            if loaded.unity.is_some() {
                self.patch.moc3_replacement = Some(moc);
            } else {
                self.standalone_dirty_count += 1;
            }
            old_name
        };

        if let (Some(uv_rect), Some(ti), Some((tw, th))) = (edit.uv_rect_set, tex_idx, tex_dims) {
            if let Some(list) = self.loose_sprites.get_mut(&ti) {
                list.retain(|sp| {
                    let r = sp.uv_rect(tw, th);
                    let eps = 2e-3;
                    !((r[0] - uv_rect[0]).abs() < eps
                        && (r[1] - uv_rect[1]).abs() < eps
                        && (r[2] - uv_rect[2]).abs() < eps
                        && (r[3] - uv_rect[3]).abs() < eps)
                });
            }
        }

        let final_name = edit.new_id.unwrap_or(old_name);
        self.push_log(format!("编辑网格 [{}]", final_name));
        Ok(())
    }

    /// Delete a Live2D ArtMesh from `.moc3`, optionally auto-repacking its texture atlas with zero overlap.
    pub fn delete_live2d_mesh(
        &mut self,
        loaded: &mut LoadedMod,
        mesh_idx: usize,
        repack_atlas: bool,
    ) -> Result<String> {
        self.ensure_orig_moc3(loaded);
        let (name, tex_slot) = {
            let Some(ref mut l2d) = loaded.live2d else {
                bail!("当前 Mod 不包含 Live2D 模型");
            };
            let name = l2d
                .drawable_ids
                .get(mesh_idx)
                .cloned()
                .unwrap_or_else(|| format!("ArtMesh{}", mesh_idx));
            let slot = l2d
                .runtime
                .meshes()
                .get(mesh_idx)
                .and_then(|m| usize::try_from(m.texture_index()).ok());
            let mut moc = l2d.moc3_bytes.clone();
            delete_moc3_art_mesh(&mut moc, mesh_idx)?;
            if l2d.solo_drawable_index == Some(mesh_idx) {
                l2d.solo_drawable_index = None;
            }
            l2d.reload_moc3_preserving_state(moc.clone())?;
            if loaded.unity.is_some() {
                self.patch.moc3_replacement = Some(moc);
            } else {
                self.standalone_dirty_count += 1;
            }
            (name, slot)
        };

        if repack_atlas {
            if let Some(slot) = tex_slot {
                let tidx = l2d_slot_to_mod_tex_idx(loaded, slot);
                let _ = self.repack_atlas_internal(loaded, tidx, &[], true);
            }
        }
        self.push_log(format!("删除网格 [{}]", name));
        Ok(name)
    }

    /// Edit a Live2D Parameter's ID, display name, min, max, or default directly inside `.moc3`.
    pub fn edit_live2d_parameter(
        &mut self,
        loaded: &mut LoadedMod,
        param_idx: usize,
        edit: Moc3ParameterEdit,
        display_name: Option<&str>,
    ) -> Result<String> {
        self.ensure_orig_moc3(loaded);
        let Some(ref mut l2d) = loaded.live2d else {
            bail!("当前 Mod 不包含 Live2D 模型");
        };
        let old_id = l2d
            .runtime
            .parameter_ids()
            .get(param_idx)
            .cloned()
            .ok_or_else(|| anyhow!("参数索引 {} 无效", param_idx))?;
        let mut moc = l2d.moc3_bytes.clone();
        if let Some(ref nid) = edit.new_id {
            let trimmed = nid.trim();
            if !trimmed.is_empty() && trimmed != old_id && l2d.runtime.parameter_index(trimmed).is_some() {
                bail!("参数 ID '{}' 已存在", trimmed);
            }
        }
        edit_moc3_parameter(&mut moc, param_idx, &edit)?;
        let effective_id = edit
            .new_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| old_id.clone());
        if effective_id != old_id {
            if let Some(old_disp) = l2d.param_display_names.remove(&old_id) {
                l2d.param_display_names.insert(effective_id.clone(), old_disp);
            }
        }
        if let Some(dn) = display_name {
            if dn.trim().is_empty() {
                l2d.param_display_names.remove(&effective_id);
            } else {
                l2d.param_display_names
                    .insert(effective_id.clone(), dn.trim().to_string());
            }
        }
        if let Some(def_v) = edit.default_value {
            if loaded.unity.is_some() {
                self.patch.cubism_param_defaults.insert(effective_id.clone(), def_v);
            }
        }
        l2d.reload_moc3_preserving_state(moc.clone())?;
        if loaded.unity.is_some() {
            self.patch.moc3_replacement = Some(moc);
        } else {
            self.standalone_dirty_count += 1;
        }
        self.push_log(format!("编辑参数 [{}]", effective_id));
        Ok(effective_id)
    }

    /// Replace a Unity 3D Mesh's geometry from a Wavefront `.obj` file.
    pub fn replace_mesh_from_obj_file(
        &mut self,
        loaded: &mut LoadedMod,
        mesh_idx: usize,
        obj_path: &Path,
    ) -> Result<(usize, usize)> {
        let Some(ref mut unity) = loaded.unity else {
            bail!("当前 Mod 不包含 Unity 3D Mesh");
        };
        let Some(target) = unity.meshes.get_mut(mesh_idx) else {
            bail!("Mesh 索引 {} 无效", mesh_idx);
        };
        let obj_text = std::fs::read_to_string(obj_path)?;
        let mut parsed = crate::unity::mesh::DecodedUnityMesh::from_obj_string(&target.name, &obj_text)?;
        parsed.path_id = target.path_id;
        let vcnt = parsed.positions.len();
        let tcnt = parsed.triangle_count();
        self.patch.mesh_replacements.insert(target.path_id, parsed.clone());
        *target = parsed;
        self.push_log(format!("替换 3D Mesh #{} ({} 顶点, {} 三角形)", mesh_idx, vcnt, tcnt));
        Ok((vcnt, tcnt))
    }

    /// Apply a raw binary replacement for a Unity TextAsset.
    pub fn apply_text_binary_edit(
        &mut self,
        loaded: &mut LoadedMod,
        text_idx: usize,
        raw_bytes: Vec<u8>,
    ) -> Result<()> {
        let Some(ref mut unity) = loaded.unity else {
            bail!("当前 Mod 不包含 Unity TextAsset");
        };
        let Some(ta) = unity.text_assets.get_mut(text_idx) else {
            bail!("TextAsset 索引 {} 无效", text_idx);
        };
        self.orig_texts
            .entry(text_idx)
            .or_insert_with(|| ta.text.clone());
        let pid = ta.path_id;
        let name = ta.name.clone();
        ta.text = String::from_utf8_lossy(&raw_bytes).into_owned();
        ta.raw_bytes = raw_bytes.clone();
        self.patch.text_replacements.remove(&pid);
        self.patch.text_binary_replacements.insert(pid, raw_bytes);
        self.push_log(format!("修改二进制文本资源 {}", name));
        Ok(())
    }

    /// Look up an existing local edit layer for `region_id` on `tex_idx`.
    pub fn get_region_layer(&self, tex_idx: usize, region_id: &str) -> Option<&RegionEditLayer> {
        self.region_edits
            .get(&tex_idx)
            .and_then(|list| list.iter().find(|l| l.region_id == region_id))
    }

    /// Upsert a local UV region edit layer and immediately recomposite the texture & Live2D GPU atlas.
    pub fn upsert_region_layer(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        layer: RegionEditLayer,
    ) -> Result<()> {
        self.ensure_orig_texture(loaded, tex_idx);
        let label = layer.label.clone();
        let region_id = layer.region_id.clone();
        let is_id = layer.is_identity();
        let list = self.region_edits.entry(tex_idx).or_default();
        if let Some(pos) = list.iter().position(|l| l.region_id == region_id) {
            if is_id {
                list.remove(pos);
            } else {
                list[pos] = layer;
            }
        } else if !is_id {
            list.push(layer);
        }
        self.recompute_texture(loaded, tex_idx)?;

        let prefix = format!("编辑区域 [{}]", label);
        self.change_log.retain(|l| !l.starts_with(&prefix));
        if !is_id {
            self.push_log(format!("{} (贴图 #{})", prefix, tex_idx));
        }
        Ok(())
    }

    /// Replace only a selected UV region's pixels from an external image file.
    /// Automatically chooses full-atlas copy mode if image matches texture dimensions, else fits into region bounds.
    pub fn replace_region_from_file(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        region: &TextureUvRegion,
        img_path: &Path,
    ) -> Result<(u32, u32, bool)> {
        let img = image::open(img_path)?.to_rgba8();
        let (rw, rh) = img.dimensions();
        let raw = img.into_raw();
        let (tw, th) = loaded
            .textures()
            .get(tex_idx)
            .map(|t| (t.width, t.height))
            .unwrap_or((rw, rh));
        let fit_to_bounds = !(rw == tw && rh == th);

        let mut layer = self
            .get_region_layer(tex_idx, &region.id)
            .cloned()
            .unwrap_or_else(|| RegionEditLayer::from_region(region));
        layer.enabled = true;
        layer.erase_transparent = false;
        layer.replacement_image = Some((rw, rh, raw, fit_to_bounds));
        layer.replacement_name = img_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned());
        self.upsert_region_layer(loaded, tex_idx, layer)?;
        Ok((rw, rh, fit_to_bounds))
    }

    /// Remove/revert a single local UV region edit layer without touching other edited regions.
    pub fn remove_region_layer(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        region_id: &str,
    ) -> Result<bool> {
        let mut removed_label = None;
        if let Some(list) = self.region_edits.get_mut(&tex_idx) {
            if let Some(pos) = list.iter().position(|l| l.region_id == region_id) {
                removed_label = Some(list.remove(pos).label);
            }
        }
        if let Some(label) = removed_label {
            self.recompute_texture(loaded, tex_idx)?;
            let prefix = format!("编辑区域 [{}]", label);
            self.change_log.retain(|l| !l.starts_with(&prefix));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Get the pre-edit original texture pixels (or current texture if untouched), useful for clean region exports.
    pub fn base_texture_rgba<'a>(&'a self, loaded: &'a LoadedMod, tex_idx: usize) -> Option<(u32, u32, &'a [u8])> {
        if let Some((w, h, ref buf)) = self.replaced_bases.get(&tex_idx) {
            return Some((*w, *h, buf.as_slice()));
        }
        if let Some((w, h, ref buf)) = self.orig_textures.get(&tex_idx) {
            return Some((*w, *h, buf.as_slice()));
        }
        loaded
            .textures()
            .get(tex_idx)
            .map(|t| (t.width, t.height, t.rgba.as_slice()))
    }

    fn recompute_texture(&mut self, loaded: &mut LoadedMod, tex_idx: usize) -> Result<()> {
        let base = self
            .replaced_bases
            .get(&tex_idx)
            .or_else(|| self.orig_textures.get(&tex_idx))
            .ok_or_else(|| anyhow!("贴图索引 {} 无效", tex_idx))?;
        let (w, h) = (base.0, base.1);
        let adj = self
            .tex_adjustments
            .get(&tex_idx)
            .cloned()
            .unwrap_or_default();
        let mut composited = apply_texture_adjustments_rgba(w, h, &base.2, &adj);

        let mut any_region_edit = false;
        if let Some(layers) = self.region_edits.get(&tex_idx) {
            for layer in layers {
                if layer.is_effective() {
                    apply_region_edit_layer_rgba(w, h, &mut composited, layer);
                    any_region_edit = true;
                }
            }
        }

        let is_modified =
            self.replaced_bases.contains_key(&tex_idx) || !adj.is_identity() || any_region_edit;
        let pid = write_texture_into_loaded(loaded, tex_idx, w, h, composited.clone());
        if let Some(pid) = pid {
            if loaded.unity.is_some() {
                if is_modified {
                    self.patch.texture_replacements.insert(pid, (w, h, composited));
                } else {
                    self.patch.texture_replacements.remove(&pid);
                }
            } else if is_modified {
                self.standalone_dirty_count = self.standalone_dirty_count.max(1);
            }
        }
        Ok(())
    }

    /// Edit a TextAsset (e.g. physics3.json, config JSON, scripts) and hot-reload Live2D physics if applicable.
    pub fn apply_text_edit(
        &mut self,
        loaded: &mut LoadedMod,
        text_idx: usize,
        new_text: String,
    ) -> Result<()> {
        let Some(ref mut unity) = loaded.unity else {
            bail!("当前 Mod 不包含 Unity TextAsset");
        };
        let Some(ta) = unity.text_assets.get_mut(text_idx) else {
            bail!("TextAsset 索引 {} 无效", text_idx);
        };
        self.orig_texts
            .entry(text_idx)
            .or_insert_with(|| ta.text.clone());
        let pid = ta.path_id;
        let name = ta.name.clone();
        ta.text = new_text.clone();
        ta.raw_bytes = new_text.as_bytes().to_vec();
        self.patch.text_replacements.insert(pid, new_text.clone());

        // Hot-reload Live2D Physics3 engine if this TextAsset is physics3.json
        if name.to_ascii_lowercase().contains("physics3")
            || new_text.contains("\"PhysicsSettings\"")
        {
            if let Some(ref mut l2d) = loaded.live2d {
                if let Ok(phys) = Live2dPhysicsEngine::from_json_str(&new_text) {
                    l2d.gravity = phys.default_gravity;
                    l2d.wind = phys.default_wind;
                    l2d.physics = Some(phys);
                    l2d.physics3_json = Some(new_text);
                }
            }
        }

        self.push_log(format!("修改文本资源 {}", name));
        Ok(())
    }

    /// Revert a previously edited TextAsset back to its original contents.
    pub fn revert_text_edit(&mut self, loaded: &mut LoadedMod, text_idx: usize) -> bool {
        let Some(orig) = self.orig_texts.remove(&text_idx) else {
            return false;
        };
        if let Some(ref mut unity) = loaded.unity {
            if let Some(ta) = unity.text_assets.get_mut(text_idx) {
                let pid = ta.path_id;
                let name = ta.name.clone();
                ta.text = orig.clone();
                ta.raw_bytes = orig.as_bytes().to_vec();
                self.patch.text_replacements.remove(&pid);
                if name.to_ascii_lowercase().contains("physics3")
                    || orig.contains("\"PhysicsSettings\"")
                {
                    if let Some(ref mut l2d) = loaded.live2d {
                        if let Ok(phys) = Live2dPhysicsEngine::from_json_str(&orig) {
                            l2d.gravity = phys.default_gravity;
                            l2d.wind = phys.default_wind;
                            l2d.physics = Some(phys);
                            l2d.physics3_json = Some(orig);
                        }
                    }
                }
                self.push_log(format!("还原文本资源 {}", name));
                return true;
            }
        }
        false
    }

    /// Replace Live2D `.moc3` model data from a file and hot-swap the live preview!
    pub fn replace_moc3_from_file(
        &mut self,
        loaded: &mut LoadedMod,
        moc_path: &Path,
    ) -> Result<()> {
        let bytes = std::fs::read(moc_path)?;
        if !bytes.starts_with(b"MOC3") {
            bail!("文件不是有效的 Live2D .moc3（缺少 MOC3 文件头）");
        }
        // Validate .moc3 parses cleanly with mocari before committing
        let _ = mocari::moc3::Moc3CanvasInfo::parse(&bytes)
            .map_err(|e| anyhow!("无效的 .moc3 文件: {}", e))?;

        self.ensure_orig_moc3(loaded);
        if let Some(ref mut l2d) = loaded.live2d {
            l2d.reload_moc3(bytes.clone())?;
        }
        if loaded.unity.is_some() {
            self.patch.moc3_replacement = Some(bytes);
        } else {
            self.standalone_dirty_count += 1;
        }
        let fname = moc_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.push_log(format!("替换 MOC3 模型 ← {}", fname));
        Ok(())
    }

    /// Commit current Live2D manual parameter & part opacity overrides into the Unity Mod patch.
    pub fn commit_live2d_overrides(&mut self, loaded: &LoadedMod) -> usize {
        let Some(ref l2d) = loaded.live2d else {
            return 0;
        };
        let mut count = 0usize;
        let param_ids = l2d.runtime.parameter_ids();
        for (&idx, &val) in &l2d.manual_param_overrides {
            if let Some(id) = param_ids.get(idx) {
                self.patch.cubism_param_defaults.insert(id.clone(), val);
                count += 1;
            }
        }
        let part_ids = l2d.runtime.part_ids();
        for (&idx, &op) in &l2d.manual_part_opacities {
            if let Some(id) = part_ids.get(idx) {
                self.patch.cubism_part_opacities.insert(id.clone(), op);
                count += 1;
            }
        }
        if count > 0 {
            self.push_log(format!("写入 {} 项 Live2D 参数/部件默认值", count));
        }
        count
    }

    /// Apply an edited TypeTree JSON back onto any Unity object and verify binary re-serialization.
    pub fn apply_asset_json_edit(
        &mut self,
        loaded: &LoadedMod,
        asset_idx: usize,
        edited_json_str: &str,
    ) -> Result<String> {
        let Some(ref unity) = loaded.unity else {
            bail!("当前 Mod 不是 Unity 资源包");
        };
        let entry = unity
            .assets
            .get(asset_idx)
            .ok_or_else(|| anyhow!("资源索引 {} 无效", asset_idx))?;
        let sf = &unity.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];

        let parsed_json: serde_json::Value = serde_json::from_str(edited_json_str)
            .map_err(|e| anyhow!("JSON 语法错误: {}", e))?;
        let mut val = sf.read_object_value(obj)?;
        sf.merge_object_json(obj, &mut val, &parsed_json)?;
        let serialized = sf.write_object_value(obj, &val)?;
        let byte_len = serialized.len();

        self.patch
            .raw_object_overrides
            .insert((entry.sf_index, entry.path_id), serialized);
        self.edited_asset_jsons.insert(
            (entry.sf_index, entry.path_id),
            edited_json_str.to_string(),
        );
        self.push_log(format!(
            "修改对象 [{}] {} ({} B)",
            entry.class_name, entry.name, byte_len
        ));
        Ok(format!("已应用修改 ({} 字节)", byte_len))
    }

    /// Revert an edited Unity object back to its original binary data.
    pub fn revert_asset_json_edit(&mut self, loaded: &LoadedMod, asset_idx: usize) -> bool {
        let Some(ref unity) = loaded.unity else {
            return false;
        };
        let Some(entry) = unity.assets.get(asset_idx) else {
            return false;
        };
        let key = (entry.sf_index, entry.path_id);
        let removed = self.patch.raw_object_overrides.remove(&key).is_some();
        self.edited_asset_jsons.remove(&key);
        if removed {
            self.push_log(format!("还原对象 [{}] {}", entry.class_name, entry.name));
        }
        removed
    }

    /// Save all pending modifications as a brand-new Mod file or directory!
    /// Automatically merges live Live2D manual part hides/opacities & parameter overrides AND bakes them into `.moc3`
    /// so hidden parts stay permanently hidden when the saved mod is reopened or loaded in-game!
    pub fn save_as_new_mod(
        &self,
        loaded: &LoadedMod,
        output_path: &Path,
        compression: BundleCompression,
    ) -> Result<String> {
        match loaded.kind {
            ModKind::UnityLive2d
            | ModKind::UnityMesh3d
            | ModKind::UnityTexture2d
            | ModKind::UnityAssetBundle => {
                let Some(ref unity) = loaded.unity else {
                    bail!("缺少 Unity 包数据");
                };
                let mut effective_patch = self.patch.clone();

                // Always include live Live2D manual overrides & bake into .moc3 permanently!
                if let Some(ref l2d) = loaded.live2d {
                    let param_ids = l2d.runtime.parameter_ids();
                    for (&idx, &val) in &l2d.manual_param_overrides {
                        if let Some(id) = param_ids.get(idx) {
                            effective_patch.cubism_param_defaults.insert(id.clone(), val);
                        }
                    }
                    let part_ids = l2d.runtime.part_ids();
                    for (&idx, &op) in &l2d.manual_part_opacities {
                        if let Some(id) = part_ids.get(idx) {
                            effective_patch.cubism_part_opacities.insert(id.clone(), op);
                        }
                    }
                    let (baked_moc, moc_changed) = l2d.baked_moc3_bytes(
                        &effective_patch.cubism_part_opacities,
                        &effective_patch.cubism_param_defaults,
                    )?;
                    if moc_changed || effective_patch.moc3_replacement.is_some() {
                        effective_patch.moc3_replacement = Some(baked_moc);
                    }
                }

                let modified =
                    save_patched_unity_mod(unity, &effective_patch, output_path, compression)?;
                Ok(format!(
                    "已保存新 UnityFS Mod（修改 {} 项）→ {}",
                    modified,
                    output_path.display()
                ))
            }
            ModKind::StandaloneLive2d => {
                let Some(ref l2d) = loaded.live2d else {
                    bail!("缺少 Live2D 模型数据");
                };
                if output_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("moc3"))
                {
                    if let Some(parent) = output_path.parent() {
                        if !parent.as_os_str().is_empty() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    let (baked, _) = l2d.baked_moc3_bytes(
                        &self.patch.cubism_part_opacities,
                        &self.patch.cubism_param_defaults,
                    )?;
                    std::fs::write(output_path, &baked)?;
                    return Ok(format!(
                        "已保存新 .moc3 模型 ({} B) → {}",
                        baked.len(),
                        output_path.display()
                    ));
                }
                let (n, out_dir) = l2d.export_standard_live2d_folder_with_overrides(
                    output_path,
                    &self.patch.cubism_part_opacities,
                    &self.patch.cubism_param_defaults,
                )?;
                Ok(format!(
                    "已保存新 Live2D Mod 目录（{} 个文件）→ {}",
                    n,
                    out_dir.display()
                ))
            }
            ModKind::StandaloneImage => {
                let Some(tex) = loaded.textures().first() else {
                    bail!("缺少图片数据");
                };
                if let Some(parent) = output_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                let img = image::RgbaImage::from_raw(tex.width, tex.height, tex.rgba.clone())
                    .ok_or_else(|| anyhow!("无效的图片缓冲区"))?;
                img.save(output_path)?;
                Ok(format!("已保存新图片 → {}", output_path.display()))
            }
        }
    }

    /// Also allow overwriting raw texture pixels directly (e.g. after pixel-rect pasting or full compositing).
    pub fn set_texture_rgba(
        &mut self,
        loaded: &mut LoadedMod,
        tex_idx: usize,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        log_note: String,
    ) -> Result<()> {
        self.ensure_orig_texture(loaded, tex_idx);
        self.replaced_bases.insert(tex_idx, (w, h, rgba));
        self.tex_adjustments
            .insert(tex_idx, TextureAdjustments::default());
        self.region_edits.remove(&tex_idx);
        self.recompute_texture(loaded, tex_idx)?;
        self.push_log(log_note);
        Ok(())
    }

    fn push_log(&mut self, msg: String) {
        self.change_log.insert(0, msg);
        self.change_log.truncate(40);
    }
}

/// Write updated RGBA pixels into `loaded` (both Unity/standalone texture array and Live2D GPU textures).
fn write_texture_into_loaded(
    loaded: &mut LoadedMod,
    tex_idx: usize,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
) -> Option<i64> {
    let mut pid = None;
    let mut tex_name = String::new();

    if let Some(ref mut unity) = loaded.unity {
        if let Some(t) = unity.textures.get_mut(tex_idx) {
            t.width = w;
            t.height = h;
            t.rgba = rgba.clone();
            t.format_name = "RGBA32 (已编辑)";
            pid = Some(t.path_id);
            tex_name = t.name.clone();
        }
        // Sync into Live2D GPU textures if this texture belongs to Live2D
        if let (Some(ref ext), Some(ref mut l2d)) = (&unity.live2d, &mut loaded.live2d) {
            if let Some(l2d_slot) = ext.texture_indices.iter().position(|&idx| idx == tex_idx) {
                let vec = Arc::make_mut(&mut l2d.textures);
                if let Some(lt) = vec.get_mut(l2d_slot) {
                    lt.width = w;
                    lt.height = h;
                    lt.rgba = rgba;
                }
                l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
            }
        }
    } else if let Some(t) = loaded.standalone_textures.get_mut(tex_idx) {
        t.width = w;
        t.height = h;
        t.rgba = rgba.clone();
        pid = Some(t.path_id);
        tex_name = t.name.clone();
        if let Some(ref mut l2d) = loaded.live2d {
            let vec = Arc::make_mut(&mut l2d.textures);
            if let Some(lt) = vec.get_mut(tex_idx) {
                lt.width = w;
                lt.height = h;
                lt.rgba = rgba;
            }
            l2d.texture_generation = l2d.texture_generation.wrapping_add(1);
        }
    }
    let _ = tex_name;
    pid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_loader::load_mod_from_path;

    #[test]
    fn thorough_revert_restores_texture_and_moc3_uvs_and_meshes() {
        let sample = std::path::Path::new(r"c:\Users\az\Music\fengyun_4");
        if !sample.is_file() {
            return;
        }
        let mut loaded = load_mod_from_path(sample, 1).expect("load sample mod");
        let orig_tex = loaded.textures()[0].clone();
        let orig_moc3 = loaded.live2d.as_ref().unwrap().moc3_bytes.clone();
        let orig_regions = extract_texture_regions(&loaded, 0, RegionGroupingMode::ByPart);
        let orig_part82_uv = orig_regions
            .iter()
            .find(|r| r.part_id.as_deref() == Some("Part82"))
            .unwrap()
            .uv_bounds;

        let tmp_png = std::env::temp_dir().join("mod_previewer_revert_test_sprite.png");
        let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([255, 64, 64, 255]));
        img.save(&tmp_png).unwrap();

        let mut session = ModEditSession::default();
        // 1. Insert sprite -> atlas expands to 4096x2048 and UVs shrink horizontally by 0.5x
        let (_sp, nw, nh) = session
            .add_sprite_to_existing_atlas(&mut loaded, 0, &tmp_png)
            .expect("insert sprite");
        assert_eq!((nw, nh), (4096, 2048));
        let repacked_regions = extract_texture_regions(&loaded, 0, RegionGroupingMode::ByPart);
        let repacked_part82_uv = repacked_regions
            .iter()
            .find(|r| r.part_id.as_deref() == Some("Part82"))
            .unwrap()
            .uv_bounds;
        assert!(
            repacked_part82_uv[2] < orig_part82_uv[2] * 0.6,
            "UV should shrink horizontally after 4096x2048 repack"
        );

        // 2. Also delete a part & add a new part
        let p84_idx = loaded.live2d.as_ref().unwrap().runtime.part_index("Part84").unwrap();
        session.delete_live2d_part(&mut loaded, p84_idx, true).unwrap();
        session.add_live2d_part(&mut loaded, "PartTempRevertTest", "临时", None).unwrap();
        assert!(loaded.live2d.as_ref().unwrap().part_is_deleted(p84_idx));
        assert!(session.has_moc3_edits());

        // 3. Revert texture -> MUST restore BOTH 2048x2048 pixels AND original .moc3 UVs & deleted/added parts/meshes!
        assert!(session.revert_texture(&mut loaded, 0).unwrap());
        let _ = std::fs::remove_file(&tmp_png);

        assert_eq!(loaded.textures()[0].width, orig_tex.width);
        assert_eq!(loaded.textures()[0].height, orig_tex.height);
        assert_eq!(loaded.textures()[0].rgba, orig_tex.rgba);
        assert_eq!(loaded.live2d.as_ref().unwrap().moc3_bytes, orig_moc3);
        assert!(!loaded.live2d.as_ref().unwrap().part_is_deleted(p84_idx));
        assert!(loaded.live2d.as_ref().unwrap().runtime.part_index("PartTempRevertTest").is_none());
        assert!(!session.has_moc3_edits());
        assert!(!session.has_edits());

        let restored_regions = extract_texture_regions(&loaded, 0, RegionGroupingMode::ByPart);
        let restored_part82_uv = restored_regions
            .iter()
            .find(|r| r.part_id.as_deref() == Some("Part82"))
            .unwrap()
            .uv_bounds;
        for i in 0..4 {
            assert!(
                (restored_part82_uv[i] - orig_part82_uv[i]).abs() < 1e-5,
                "UV[{}] mismatch after revert: {} vs {}",
                i,
                restored_part82_uv[i],
                orig_part82_uv[i]
            );
        }
    }
}
