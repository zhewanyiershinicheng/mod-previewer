use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

use crate::editor::{mod_tex_idx_to_l2d_slot, rasterize_region_mask, uv_bounds_to_pixel_bounds};
use crate::live2d::moc3_edit::UvAffineTransform;
use crate::mod_loader::LoadedMod;

const ISLAND_BLEED_PAD: u32 = 3;
const PACK_GAP: u32 = 4;

/// A standalone texture block inserted into an existing atlas (not required to be bound to a mesh/part).
#[derive(Debug, Clone)]
pub struct LooseAtlasSprite {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Current `[x0, y0, x1, y1]` placement inside the texture atlas (exclusive x1/y1).
    pub rect_in_atlas: [u32; 4],
}

impl LooseAtlasSprite {
    pub fn uv_rect(&self, atlas_w: u32, atlas_h: u32) -> [f32; 4] {
        let aw = atlas_w.max(1) as f32;
        let ah = atlas_h.max(1) as f32;
        [
            self.rect_in_atlas[0] as f32 / aw,
            self.rect_in_atlas[1] as f32 / ah,
            self.rect_in_atlas[2] as f32 / aw,
            self.rect_in_atlas[3] as f32 / ah,
        ]
    }
}

/// Output of an atlas auto-repack operation.
pub struct RepackAtlasResult {
    pub new_width: u32,
    pub new_height: u32,
    pub new_rgba: Vec<u8>,
    /// Live2D ArtMesh index -> exact affine UV transform into the repacked atlas.
    pub l2d_uv_remaps: HashMap<usize, UvAffineTransform>,
    /// Unity 3D Mesh index -> exact affine UV transform into the repacked atlas.
    pub mesh3d_uv_remaps: HashMap<usize, UvAffineTransform>,
    /// Updated placements for all loose sprites (in matching order).
    pub sprite_rects: Vec<[u32; 4]>,
    pub island_count: usize,
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Rect {
    fn intersects(&self, o: &Rect) -> bool {
        self.x < o.x + o.w && self.x + self.w > o.x && self.y < o.y + o.h && self.y + self.h > o.y
    }

    fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.x + o.w <= self.x + self.w && o.y + o.h <= self.y + self.h
    }
}

struct MeshFootprint {
    is_live2d: bool,
    mesh_idx: usize,
    bbox: [u32; 4], // [x0, y0, x1, y1]
    uv_bounds: [f32; 4],
    uv_triangles: Vec<[[f32; 2]; 3]>,
}

struct AtomicIsland {
    bbox: [u32; 4],
    members: Vec<MeshFootprint>,
    rgba_cutout: Vec<u8>, // tight bbox width * height * 4
}

/// Auto-repack an existing texture atlas containing all active UV islands + `loose_sprites`.
/// Mathematically guarantees ZERO overlap between any two islands or loose sprites.
/// Optionally compacts down to smaller power-of-two dimensions when `allow_shrink` is true.
pub fn repack_texture_atlas(
    loaded: &LoadedMod,
    tex_idx: usize,
    orig_w: u32,
    orig_h: u32,
    orig_rgba: &[u8],
    loose_sprites: &[LooseAtlasSprite],
    exclude_l2d_meshes: &[usize],
    allow_shrink: bool,
) -> Result<RepackAtlasResult> {
    if orig_w == 0 || orig_h == 0 || orig_rgba.len() < (orig_w as usize) * (orig_h as usize) * 4 {
        bail!("无效的源图集尺寸 {}x{}", orig_w, orig_h);
    }

    // 1. Collect all active mesh UV footprints on this texture
    let mut footprints: Vec<MeshFootprint> = Vec::new();
    if let (Some(ref l2d), Some(l2d_slot)) =
        (&loaded.live2d, mod_tex_idx_to_l2d_slot(loaded, tex_idx))
    {
        for (didx, mesh) in l2d.runtime.meshes().iter().enumerate() {
            if exclude_l2d_meshes.contains(&didx) {
                continue;
            }
            if mesh.indices().len() < 3 || mesh.vertices().is_empty() {
                continue;
            }
            let slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
            if slot != l2d_slot {
                continue;
            }
            let verts = mesh.vertices();
            let mut tris = Vec::with_capacity(mesh.indices().len() / 3);
            let mut min_u = f32::INFINITY;
            let mut min_v = f32::INFINITY;
            let mut max_u = f32::NEG_INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            for tri in mesh.indices().chunks_exact(3) {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                    continue;
                }
                let a = verts[i0].uv();
                let b = verts[i1].uv();
                let c = verts[i2].uv();
                for p in [a, b, c] {
                    min_u = min_u.min(p[0].clamp(0.0, 1.0));
                    min_v = min_v.min(p[1].clamp(0.0, 1.0));
                    max_u = max_u.max(p[0].clamp(0.0, 1.0));
                    max_v = max_v.max(p[1].clamp(0.0, 1.0));
                }
                tris.push([a, b, c]);
            }
            if tris.is_empty() || !min_u.is_finite() {
                continue;
            }
            let uv_bounds = [min_u, min_v, max_u, max_v];
            let bbox = uv_bounds_to_pixel_bounds(uv_bounds, orig_w, orig_h, ISLAND_BLEED_PAD);
            footprints.push(MeshFootprint {
                is_live2d: true,
                mesh_idx: didx,
                bbox,
                uv_bounds,
                uv_triangles: tris,
            });
        }
    } else if !loaded.meshes().is_empty() {
        for (midx, mesh) in loaded.meshes().iter().enumerate() {
            if mesh.uvs.len() != mesh.positions.len() || mesh.indices.len() < 3 {
                continue;
            }
            let mut tris = Vec::new();
            let mut min_u = f32::INFINITY;
            let mut min_v = f32::INFINITY;
            let mut max_u = f32::NEG_INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            for tri in mesh.indices.chunks_exact(3) {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                if i0 >= mesh.uvs.len() || i1 >= mesh.uvs.len() || i2 >= mesh.uvs.len() {
                    continue;
                }
                let norm = |uv: [f32; 2]| -> [f32; 2] {
                    [uv[0].clamp(0.0, 1.0), (1.0 - uv[1]).clamp(0.0, 1.0)]
                };
                let (a, b, c) = (norm(mesh.uvs[i0]), norm(mesh.uvs[i1]), norm(mesh.uvs[i2]));
                for p in [a, b, c] {
                    min_u = min_u.min(p[0]);
                    min_v = min_v.min(p[1]);
                    max_u = max_u.max(p[0]);
                    max_v = max_v.max(p[1]);
                }
                tris.push([a, b, c]);
            }
            if tris.is_empty() || !min_u.is_finite() {
                continue;
            }
            let uv_bounds = [min_u, min_v, max_u, max_v];
            let bbox = uv_bounds_to_pixel_bounds(uv_bounds, orig_w, orig_h, ISLAND_BLEED_PAD);
            footprints.push(MeshFootprint {
                is_live2d: false,
                mesh_idx: midx,
                bbox,
                uv_bounds,
                uv_triangles: tris,
            });
        }
    }

    // 2. Cluster overlapping mesh bboxes via Union-Find into disjoint Atomic UV Islands
    let mut islands: Vec<AtomicIsland> = cluster_footprints_into_islands(
        footprints,
        orig_w,
        orig_h,
        orig_rgba,
    );

    // If this texture has NO meshes at all (plain Texture2D / StandaloneImage), treat existing non-transparent art as 1 island
    let has_mesh_islands = !islands.is_empty();
    let mut plain_art_block: Option<(u32, u32, Vec<u8>)> = None;
    if !has_mesh_islands {
        if let Some((bx0, by0, bx1, by1)) = find_opaque_bounds(orig_w, orig_h, orig_rgba) {
            let bw = bx1 - bx0;
            let bh = by1 - by0;
            let mut cut = vec![0u8; (bw as usize) * (bh as usize) * 4];
            for y in 0..bh as usize {
                let si = ((by0 as usize + y) * orig_w as usize + bx0 as usize) * 4;
                let di = y * (bw as usize) * 4;
                cut[di..di + (bw as usize) * 4]
                    .copy_from_slice(&orig_rgba[si..si + (bw as usize) * 4]);
            }
            plain_art_block = Some((bw, bh, cut));
        }
    }

    // 3. Assemble list of rectangular blocks to pack:
    //    0..islands.len() -> UV islands
    //    optional plain_art_block -> index islands.len()
    //    loose_sprites -> following indices
    #[derive(Clone, Copy)]
    enum PackKind {
        Island(usize),
        PlainArt,
        Sprite(usize),
    }

    let mut block_kinds: Vec<PackKind> = Vec::new();
    let mut pack_inputs: Vec<(usize, u32, u32)> = Vec::new();

    for (i, isl) in islands.iter().enumerate() {
        let bw = (isl.bbox[2] - isl.bbox[0]).max(1);
        let bh = (isl.bbox[3] - isl.bbox[1]).max(1);
        let id = block_kinds.len();
        block_kinds.push(PackKind::Island(i));
        pack_inputs.push((id, bw, bh));
    }
    if let Some((bw, bh, _)) = &plain_art_block {
        let id = block_kinds.len();
        block_kinds.push(PackKind::PlainArt);
        pack_inputs.push((id, (*bw).max(1), (*bh).max(1)));
    }
    for (si, sp) in loose_sprites.iter().enumerate() {
        let id = block_kinds.len();
        block_kinds.push(PackKind::Sprite(si));
        pack_inputs.push((id, sp.width.max(1), sp.height.max(1)));
    }

    if pack_inputs.is_empty() {
        return Ok(RepackAtlasResult {
            new_width: orig_w,
            new_height: orig_h,
            new_rgba: vec![0u8; (orig_w as usize) * (orig_h as usize) * 4],
            l2d_uv_remaps: HashMap::new(),
            mesh3d_uv_remaps: HashMap::new(),
            sprite_rects: Vec::new(),
            island_count: 0,
        });
    }

    // 4. Choose target power-of-two canvas size & pack with MaxRects-BSSF guaranteeing ZERO overlap
    let mut candidates: Vec<(u32, u32)> = Vec::new();
    if allow_shrink {
        for &(cw, ch) in &[
            (512, 512),
            (1024, 512),
            (1024, 1024),
            (2048, 1024),
            (2048, 2048),
            (4096, 2048),
            (4096, 4096),
            (8192, 4096),
            (8192, 8192),
        ] {
            candidates.push((cw, ch));
        }
    } else {
        // Prefer keeping current atlas dimensions first if everything fits without overlap
        candidates.push((orig_w, orig_h));
        let start_area = (orig_w as u64) * (orig_h as u64);
        for &(cw, ch) in &[
            (1024, 1024),
            (2048, 1024),
            (2048, 2048),
            (4096, 2048),
            (2048, 4096),
            (4096, 4096),
            (8192, 4096),
            (8192, 8192),
        ] {
            if (cw as u64) * (ch as u64) >= start_area && !candidates.contains(&(cw, ch)) {
                candidates.push((cw, ch));
            }
        }
    }

    let mut chosen: Option<(u32, u32, Vec<(usize, Rect)>)> = None;
    for (cw, ch) in candidates {
        if let Some(placed) = pack_maxrects_bssf(&pack_inputs, cw, ch, PACK_GAP) {
            verify_zero_overlap(&placed)?;
            chosen = Some((cw, ch, placed));
            break;
        }
    }

    let (new_w, new_h, placed) = chosen
        .ok_or_else(|| anyhow!("图集块总面积超过最大支持尺寸 (8192×8192)，请缩小图片或添加为独立新贴图页"))?;

    // 5. Blit all blocks onto fresh transparent canvas & compute exact affine UV remaps
    let mut new_rgba = vec![0u8; (new_w as usize) * (new_h as usize) * 4];
    let mut l2d_uv_remaps = HashMap::new();
    let mut mesh3d_uv_remaps = HashMap::new();
    let mut sprite_rects = vec![[0u32; 4]; loose_sprites.len()];

    for (id, rect) in placed {
        match block_kinds[id] {
            PackKind::Island(isl_idx) => {
                let isl = &islands[isl_idx];
                let old_x0 = isl.bbox[0];
                let old_y0 = isl.bbox[1];
                let bw = isl.bbox[2] - isl.bbox[0];
                let bh = isl.bbox[3] - isl.bbox[1];
                blit_rgba(&mut new_rgba, new_w, new_h, &isl.rgba_cutout, bw, bh, rect.x, rect.y);

                let xform = UvAffineTransform {
                    scale_u: orig_w as f32 / new_w as f32,
                    offset_u: (rect.x as f32 - old_x0 as f32) / new_w as f32,
                    scale_v: orig_h as f32 / new_h as f32,
                    offset_v: (rect.y as f32 - old_y0 as f32) / new_h as f32,
                };
                for m in &isl.members {
                    if m.is_live2d {
                        l2d_uv_remaps.insert(m.mesh_idx, xform);
                    } else {
                        mesh3d_uv_remaps.insert(m.mesh_idx, xform);
                    }
                }
            }
            PackKind::PlainArt => {
                if let Some((bw, bh, ref cut)) = plain_art_block {
                    blit_rgba(&mut new_rgba, new_w, new_h, cut, bw, bh, rect.x, rect.y);
                }
            }
            PackKind::Sprite(si) => {
                let sp = &loose_sprites[si];
                blit_rgba(&mut new_rgba, new_w, new_h, &sp.rgba, sp.width, sp.height, rect.x, rect.y);
                sprite_rects[si] = [rect.x, rect.y, rect.x + sp.width, rect.y + sp.height];
            }
        }
    }

    let island_count = islands.len();
    islands.clear();

    Ok(RepackAtlasResult {
        new_width: new_w,
        new_height: new_h,
        new_rgba,
        l2d_uv_remaps,
        mesh3d_uv_remaps,
        sprite_rects,
        island_count,
    })
}

fn cluster_footprints_into_islands(
    footprints: Vec<MeshFootprint>,
    orig_w: u32,
    orig_h: u32,
    orig_rgba: &[u8],
) -> Vec<AtomicIsland> {
    let n = footprints.len();
    if n == 0 {
        return Vec::new();
    }

    // Union-Find on overlapping padded pixel bounding boxes
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }

    for i in 0..n {
        let bi = footprints[i].bbox;
        for j in (i + 1)..n {
            let bj = footprints[j].bbox;
            let overlap = bi[0] < bj[2] && bi[2] > bj[0] && bi[1] < bj[3] && bi[3] > bj[1];
            if overlap {
                union(&mut parent, i, j);
            }
        }
    }

    let mut groups: HashMap<usize, Vec<MeshFootprint>> = HashMap::new();
    for (i, fp) in footprints.into_iter().enumerate() {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(fp);
    }

    let mut islands = Vec::with_capacity(groups.len());
    for (_, members) in groups {
        let mut x0 = u32::MAX;
        let mut y0 = u32::MAX;
        let mut x1 = 0u32;
        let mut y1 = 0u32;
        let mut all_tris: Vec<[[f32; 2]; 3]> = Vec::new();
        let mut min_u = f32::INFINITY;
        let mut min_v = f32::INFINITY;
        let mut max_u = f32::NEG_INFINITY;
        let mut max_v = f32::NEG_INFINITY;

        for m in &members {
            x0 = x0.min(m.bbox[0]);
            y0 = y0.min(m.bbox[1]);
            x1 = x1.max(m.bbox[2]);
            y1 = y1.max(m.bbox[3]);
            min_u = min_u.min(m.uv_bounds[0]);
            min_v = min_v.min(m.uv_bounds[1]);
            max_u = max_u.max(m.uv_bounds[2]);
            max_v = max_v.max(m.uv_bounds[3]);
            all_tris.extend_from_slice(&m.uv_triangles);
        }

        let bw = (x1 - x0).max(1);
        let bh = (y1 - y0).max(1);
        // Rasterize exact UV mask with ISLAND_BLEED_PAD so pixels from any deleted neighbors are cleanly excluded!
        let mask = rasterize_region_mask(
            &all_tris,
            [min_u, min_v, max_u, max_v],
            orig_w,
            orig_h,
            ISLAND_BLEED_PAD,
            0,
        );

        let mut cutout = vec![0u8; (bw as usize) * (bh as usize) * 4];
        for ly in 0..bh as usize {
            let gy = y0 as usize + ly;
            for lx in 0..bw as usize {
                let gx = x0 as usize + lx;
                let inside = if gx >= mask.x0 as usize
                    && gy >= mask.y0 as usize
                    && gx < (mask.x0 + mask.w) as usize
                    && gy < (mask.y0 + mask.h) as usize
                {
                    mask.weights[(gy - mask.y0 as usize) * mask.w as usize + (gx - mask.x0 as usize)]
                        > 0.01
                } else {
                    false
                };
                if inside {
                    let si = (gy * orig_w as usize + gx) * 4;
                    let di = (ly * bw as usize + lx) * 4;
                    cutout[di..di + 4].copy_from_slice(&orig_rgba[si..si + 4]);
                }
            }
        }

        islands.push(AtomicIsland {
            bbox: [x0, y0, x1, y1],
            members,
            rgba_cutout: cutout,
        });
    }

    // Deterministic ordering
    islands.sort_by_key(|isl| (isl.bbox[1], isl.bbox[0]));
    islands
}

fn find_opaque_bounds(w: u32, h: u32, rgba: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let mut x0 = w;
    let mut y0 = h;
    let mut x1 = 0u32;
    let mut y1 = 0u32;
    for y in 0..h {
        let row = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            if rgba[row + (x as usize) * 4 + 3] > 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x0 < x1 && y0 < y1 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

/// MaxRects Best-Short-Side-Fit (BSSF) 2D rectangle packer.
/// Returns exact non-overlapping placements `(id, Rect)` (with `gap` margin enforced between all items).
fn pack_maxrects_bssf(
    items: &[(usize, u32, u32)],
    canvas_w: u32,
    canvas_h: u32,
    gap: u32,
) -> Option<Vec<(usize, Rect)>> {
    let mut order: Vec<(usize, u32, u32)> = items.to_vec();
    // Sort largest side descending, then largest area descending
    order.sort_by(|a, b| {
        b.1.max(b.2)
            .cmp(&a.1.max(a.2))
            .then_with(|| ((b.1 as u64) * (b.2 as u64)).cmp(&((a.1 as u64) * (a.2 as u64))))
    });

    let mut free_rects = vec![Rect {
        x: 0,
        y: 0,
        w: canvas_w,
        h: canvas_h,
    }];
    let mut placed = Vec::with_capacity(items.len());

    for (id, w, h) in order {
        let pw = w.checked_add(gap)?;
        let ph = h.checked_add(gap)?;

        let mut best_rect: Option<Rect> = None;
        let mut best_short = u32::MAX;
        let mut best_long = u32::MAX;

        for fr in &free_rects {
            // Allow placing exact item if it fits cleanly inside free rect
            let rw = if fr.w >= pw { pw } else if fr.w >= w { w } else { continue };
            let rh = if fr.h >= ph { ph } else if fr.h >= h { h } else { continue };
            let left_w = fr.w - rw;
            let left_h = fr.h - rh;
            let short_side = left_w.min(left_h);
            let long_side = left_w.max(left_h);
            if short_side < best_short || (short_side == best_short && long_side < best_long) {
                best_short = short_side;
                best_long = long_side;
                best_rect = Some(Rect {
                    x: fr.x,
                    y: fr.y,
                    w: rw,
                    h: rh,
                });
            }
        }

        let used = best_rect?;
        // Store actual content rect (without trailing gap)
        let content_rect = Rect {
            x: used.x,
            y: used.y,
            w,
            h,
        };
        // Reserve `used` padded by `gap` so no subsequent rect can touch or overlap
        let reserved = Rect {
            x: used.x,
            y: used.y,
            w: (w + gap).min(canvas_w.saturating_sub(used.x)),
            h: (h + gap).min(canvas_h.saturating_sub(used.y)),
        };
        placed.push((id, content_rect));

        // Split intersecting free rects
        let mut i = 0;
        while i < free_rects.len() {
            let fr = free_rects[i];
            if split_free_rect(&fr, &reserved, &mut free_rects) {
                free_rects.swap_remove(i);
            } else {
                i += 1;
            }
        }
        prune_contained_free_rects(&mut free_rects);
    }

    Some(placed)
}

fn split_free_rect(free: &Rect, used: &Rect, out: &mut Vec<Rect>) -> bool {
    if !free.intersects(used) {
        return false;
    }
    if used.x < free.x + free.w && used.x + used.w > free.x {
        if used.y > free.y && used.y < free.y + free.h {
            out.push(Rect {
                x: free.x,
                y: free.y,
                w: free.w,
                h: used.y - free.y,
            });
        }
        if used.y + used.h < free.y + free.h {
            out.push(Rect {
                x: free.x,
                y: used.y + used.h,
                w: free.w,
                h: (free.y + free.h) - (used.y + used.h),
            });
        }
    }
    if used.y < free.y + free.h && used.y + used.h > free.y {
        if used.x > free.x && used.x < free.x + free.w {
            out.push(Rect {
                x: free.x,
                y: free.y,
                w: used.x - free.x,
                h: free.h,
            });
        }
        if used.x + used.w < free.x + free.w {
            out.push(Rect {
                x: used.x + used.w,
                y: free.y,
                w: (free.x + free.w) - (used.x + used.w),
                h: free.h,
            });
        }
    }
    true
}

fn prune_contained_free_rects(free_rects: &mut Vec<Rect>) {
    let mut i = 0;
    while i < free_rects.len() {
        let mut j = i + 1;
        let mut removed_i = false;
        while j < free_rects.len() {
            if free_rects[j].contains(&free_rects[i]) {
                free_rects.swap_remove(i);
                removed_i = true;
                break;
            }
            if free_rects[i].contains(&free_rects[j]) {
                free_rects.swap_remove(j);
            } else {
                j += 1;
            }
        }
        if !removed_i {
            i += 1;
        }
    }
}

fn verify_zero_overlap(placed: &[(usize, Rect)]) -> Result<()> {
    for i in 0..placed.len() {
        for j in (i + 1)..placed.len() {
            if placed[i].1.intersects(&placed[j].1) {
                bail!(
                    "内部校验失败：图集重排矩形 {} 与 {} 存在重叠",
                    placed[i].0,
                    placed[j].0
                );
            }
        }
    }
    Ok(())
}

fn blit_rgba(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dx: u32,
    dy: u32,
) {
    let copy_w = src_w.min(dst_w.saturating_sub(dx)) as usize;
    let copy_h = src_h.min(dst_h.saturating_sub(dy)) as usize;
    for y in 0..copy_h {
        let si = y * (src_w as usize) * 4;
        let di = ((dy as usize + y) * (dst_w as usize) + dx as usize) * 4;
        dst[di..di + copy_w * 4].copy_from_slice(&src[si..si + copy_w * 4]);
    }
}
