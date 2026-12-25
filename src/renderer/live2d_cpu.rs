use image::RgbaImage;
use mocari::{
    moc3::{Moc3DrawableBlendMode, Moc3DrawableMesh},
    render::common::{draw_order_indices, DrawableInfo},
};
use std::collections::HashMap;

use crate::live2d::{Live2dScene, Live2dTexture};

/// Options for headless CPU Live2D rendering (camera framing, solo auto-framing, hide list, wireframe).
#[derive(Debug, Clone)]
pub struct Live2dRenderOptions {
    pub width: u32,
    pub height: u32,
    pub bg_rgba: Option<[u8; 4]>,
    pub camera_zoom: f32,
    pub camera_pan: [f32; 2],
    pub world_rect: Option<[f32; 4]>,
    pub auto_frame_solo: bool,
    pub allow_drawables: Option<Vec<usize>>,
    pub hide_drawables: Vec<usize>,
    pub wireframe: bool,
}

impl Default for Live2dRenderOptions {
    fn default() -> Self {
        Self {
            width: 768,
            height: 768,
            bg_rgba: Some([18, 22, 30, 255]),
            camera_zoom: 1.0,
            camera_pan: [0.0, 0.0],
            world_rect: None,
            auto_frame_solo: false,
            allow_drawables: None,
            hide_drawables: Vec::new(),
            wireframe: false,
        }
    }
}

/// Compute the world-space rectangle `[min_x, min_y, max_x, max_y]` mapped into the rendered viewport.
pub fn compute_live2d_camera_bounds(scene: &Live2dScene, opts: &Live2dRenderOptions) -> [f32; 4] {
    let base = if let Some(wr) = opts.world_rect {
        wr
    } else if opts.auto_frame_solo {
        let allow = opts
            .allow_drawables
            .clone()
            .or_else(|| scene.effective_solo_drawables());
        if let Some(ref subset) = allow {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let meshes = scene.runtime.meshes();
            for &didx in subset {
                if opts.hide_drawables.contains(&didx) {
                    continue;
                }
                if let Some(m) = meshes.get(didx) {
                    if m.indices().is_empty() || m.vertices().is_empty() {
                        continue;
                    }
                    for v in m.vertices() {
                        let [x, y] = v.position();
                        if x.is_finite() && y.is_finite() {
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
            }
            if min_x.is_finite() && (max_x - min_x) > 1e-4 && (max_y - min_y) > 1e-4 {
                [min_x, min_y, max_x, max_y]
            } else {
                scene.model_bounds
            }
        } else {
            scene.model_bounds
        }
    } else {
        scene.model_bounds
    };

    let zoom = opts.camera_zoom.clamp(0.1, 20.0);
    let bw = (base[2] - base[0]).max(0.05);
    let bh = (base[3] - base[1]).max(0.05);
    let cx = (base[0] + base[2]) * 0.5 + opts.camera_pan[0] * bw;
    let cy = (base[1] + base[3]) * 0.5 + opts.camera_pan[1] * bh;
    let hw = bw * 0.5 / zoom;
    let hh = bh * 0.5 / zoom;
    [cx - hw, cy - hh, cx + hw, cy + hh]
}

/// Convert rendered pixel `(px, py)` (top-left origin) back to exact Live2D world coordinates `[wx, wy]`.
pub fn screen_pixel_to_live2d_world(
    camera_bounds: [f32; 4],
    width: u32,
    height: u32,
    px: f32,
    py: f32,
) -> [f32; 2] {
    let w = width.clamp(64, 4096) as f32;
    let h = height.clamp(64, 4096) as f32;
    let cx = (camera_bounds[0] + camera_bounds[2]) * 0.5;
    let cy = (camera_bounds[1] + camera_bounds[3]) * 0.5;
    let bw = (camera_bounds[2] - camera_bounds[0]).max(0.05);
    let bh = (camera_bounds[3] - camera_bounds[1]).max(0.05);
    let scale = ((w * 0.90) / bw).min((h * 0.90) / bh);
    let wx = (px - w * 0.5) / scale + cx;
    let wy = (h * 0.5 - py) / scale + cy;
    [wx, wy]
}

/// Headless CPU software renderer for Live2D models.
/// Used by MCP `render_live2d_preview` and CLI `--render` without needing an OpenGL window.
pub fn render_live2d_rgba(
    scene: &Live2dScene,
    width: u32,
    height: u32,
    bg_rgba: Option<[u8; 4]>,
) -> RgbaImage {
    let opts = Live2dRenderOptions {
        width,
        height,
        bg_rgba,
        ..Default::default()
    };
    render_live2d_rgba_with_options(scene, &opts).0
}

/// Extended headless CPU Live2D renderer returning `(image, camera_bounds_used)`.
pub fn render_live2d_rgba_with_options(
    scene: &Live2dScene,
    opts: &Live2dRenderOptions,
) -> (RgbaImage, [f32; 4]) {
    let w = opts.width.clamp(64, 4096) as usize;
    let h = opts.height.clamp(64, 4096) as usize;
    let meshes = scene.runtime.meshes();

    // Compute world-to-pixel transform preserving aspect ratio and fitting bounds (~90%)
    let b = compute_live2d_camera_bounds(scene, opts);
    let cx = (b[0] + b[2]) * 0.5;
    let cy = (b[1] + b[3]) * 0.5;
    let bw = (b[2] - b[0]).max(0.05);
    let bh = (b[3] - b[1]).max(0.05);
    let scale = ((w as f32 * 0.90) / bw).min((h as f32 * 0.90) / bh);
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;

    let to_screen = |pos: [f32; 2]| -> [f32; 2] {
        [
            (pos[0] - cx) * scale + half_w,
            half_h - (pos[1] - cy) * scale,
        ]
    };

    // Premultiplied float RGBA framebuffer
    let mut fb = vec![[0.0f32; 4]; w * h];
    if let Some([r, g, b_c, a]) = opts.bg_rgba {
        let af = a as f32 / 255.0;
        let bg = [
            (r as f32 / 255.0) * af,
            (g as f32 / 255.0) * af,
            (b_c as f32 / 255.0) * af,
            af,
        ];
        fb.fill(bg);
    }

    let infos: Vec<DrawableInfo> = meshes.iter().map(DrawableInfo::from_mesh).collect();
    let order = draw_order_indices(&infos);

    // Cache rendered alpha mask buffers keyed by sorted mask drawable indices
    let mut mask_cache: HashMap<Vec<i32>, Vec<f32>> = HashMap::new();

    let solo_drawables = opts
        .allow_drawables
        .clone()
        .or_else(|| scene.effective_solo_drawables());

    for &didx in &order {
        if let Some(ref allow) = solo_drawables {
            if !allow.contains(&didx) {
                continue;
            }
        }
        if opts.hide_drawables.contains(&didx) {
            continue;
        }
        let mesh = &meshes[didx];
        let opacity = mesh.opacity();
        if opacity <= 0.001 || mesh.indices().is_empty() || mesh.vertices().is_empty() {
            continue;
        }
        let Some(tex) = texture_for(&scene.textures, mesh.texture_index()) else {
            continue;
        };

        let mask_buf: Option<&[f32]> = if !mesh.masks().is_empty() {
            let mut key = mesh.masks().to_vec();
            key.sort_unstable();
            let entry = mask_cache.entry(key).or_insert_with(|| {
                let mut m = vec![0.0f32; w * h];
                for &midx in mesh.masks() {
                    if let Ok(mi) = usize::try_from(midx) {
                        if let Some(mmesh) = meshes.get(mi) {
                            if let Some(mtex) =
                                texture_for(&scene.textures, mmesh.texture_index())
                            {
                                rasterize_mask_mesh(mmesh, mtex, w, h, &to_screen, &mut m);
                            }
                        }
                    }
                }
                m
            });
            Some(entry.as_slice())
        } else {
            None
        };

        rasterize_color_mesh(
            mesh,
            tex,
            w,
            h,
            &to_screen,
            mask_buf,
            mesh.is_inverted_mask(),
            &mut fb,
        );
    }

    // Unpremultiply to standard RGBA8
    let mut out = vec![0u8; w * h * 4];
    for (i, px) in fb.iter().enumerate() {
        let a = px[3].clamp(0.0, 1.0);
        let (r, g, b_c) = if a > 1e-5 {
            ((px[0] / a).clamp(0.0, 1.0), (px[1] / a).clamp(0.0, 1.0), (px[2] / a).clamp(0.0, 1.0))
        } else {
            (0.0, 0.0, 0.0)
        };
        let o = i * 4;
        out[o] = (r * 255.0 + 0.5) as u8;
        out[o + 1] = (g * 255.0 + 0.5) as u8;
        out[o + 2] = (b_c * 255.0 + 0.5) as u8;
        out[o + 3] = (a * 255.0 + 0.5) as u8;
    }

    if opts.wireframe {
        let wire_col = [38u8, 217, 242, 165];
        for &didx in &order {
            if let Some(ref allow) = solo_drawables {
                if !allow.contains(&didx) {
                    continue;
                }
            }
            if opts.hide_drawables.contains(&didx) {
                continue;
            }
            let mesh = &meshes[didx];
            if mesh.opacity() <= 0.001 || mesh.indices().is_empty() || mesh.vertices().is_empty() {
                continue;
            }
            let verts = mesh.vertices();
            for tri in mesh.indices().chunks_exact(3) {
                let p0 = to_screen(verts[tri[0] as usize].position());
                let p1 = to_screen(verts[tri[1] as usize].position());
                let p2 = to_screen(verts[tri[2] as usize].position());
                draw_wire_line(&mut out, w, h, p0[0], p0[1], p1[0], p1[1], wire_col);
                draw_wire_line(&mut out, w, h, p1[0], p1[1], p2[0], p2[1], wire_col);
                draw_wire_line(&mut out, w, h, p2[0], p2[1], p0[0], p0[1], wire_col);
            }
        }
    }

    (
        RgbaImage::from_raw(w as u32, h as u32, out).expect("valid RGBA image dimensions"),
        b,
    )
}

fn draw_wire_line(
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
    let inv_a = 1.0 - a;
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let x = (x0 + dx * t).round() as i32;
        let y = (y0 + dy * t).round() as i32;
        if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
            let o = (y as usize * w + x as usize) * 4;
            rgba[o] = (rgba[o] as f32 * inv_a + col[0] as f32 * a) as u8;
            rgba[o + 1] = (rgba[o + 1] as f32 * inv_a + col[1] as f32 * a) as u8;
            rgba[o + 2] = (rgba[o + 2] as f32 * inv_a + col[2] as f32 * a) as u8;
            rgba[o + 3] = rgba[o + 3].max(col[3]);
        }
    }
}

fn texture_for<'a>(textures: &'a [Live2dTexture], index: i32) -> Option<&'a Live2dTexture> {
    usize::try_from(index)
        .ok()
        .and_then(|i| textures.get(i))
        .or_else(|| textures.first())
}

#[inline]
fn sample_bilinear(tex: &Live2dTexture, u: f32, v: f32) -> [f32; 4] {
    let tw = tex.width as i32;
    let th = tex.height as i32;
    if tw <= 0 || th <= 0 {
        return [0.0; 4];
    }
    let fx = u.clamp(0.0, 1.0) * (tw - 1) as f32;
    let fy = v.clamp(0.0, 1.0) * (th - 1) as f32;
    let x0 = (fx.floor() as i32).clamp(0, tw - 1);
    let y0 = (fy.floor() as i32).clamp(0, th - 1);
    let x1 = (x0 + 1).min(tw - 1);
    let y1 = (y0 + 1).min(th - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let read = |x: i32, y: i32| -> [f32; 4] {
        let idx = ((y as usize) * (tw as usize) + (x as usize)) * 4;
        let p = &tex.rgba[idx..idx + 4];
        [
            p[0] as f32 * (1.0 / 255.0),
            p[1] as f32 * (1.0 / 255.0),
            p[2] as f32 * (1.0 / 255.0),
            p[3] as f32 * (1.0 / 255.0),
        ]
    };

    let c00 = read(x0, y0);
    let c10 = read(x1, y0);
    let c01 = read(x0, y1);
    let c11 = read(x1, y1);

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    [
        c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
        c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
        c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
        c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11,
    ]
}

#[inline]
fn edge_fn(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (c[0] - a[0]) * (b[1] - a[1]) - (c[1] - a[1]) * (b[0] - a[0])
}

fn rasterize_mask_mesh(
    mesh: &Moc3DrawableMesh,
    tex: &Live2dTexture,
    w: usize,
    h: usize,
    to_screen: &impl Fn([f32; 2]) -> [f32; 2],
    mask_buf: &mut [f32],
) {
    let verts = mesh.vertices();
    for tri in mesh.indices().chunks_exact(3) {
        let (v0, v1, v2) = (
            &verts[tri[0] as usize],
            &verts[tri[1] as usize],
            &verts[tri[2] as usize],
        );
        let p0 = to_screen(v0.position());
        let p1 = to_screen(v1.position());
        let p2 = to_screen(v2.position());
        let area = edge_fn(p0, p1, p2);
        if area.abs() < 1e-4 {
            continue;
        }
        let inv_area = 1.0 / area;

        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil() as usize).min(w.saturating_sub(1));
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil() as usize).min(h.saturating_sub(1));
        if min_x > max_x || min_y > max_y {
            continue;
        }

        let uv0 = v0.uv();
        let uv1 = v1.uv();
        let uv2 = v2.uv();

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row_off = y * w;
            for x in min_x..=max_x {
                let pt = [x as f32 + 0.5, py];
                let w0 = edge_fn(p1, p2, pt) * inv_area;
                let w1 = edge_fn(p2, p0, pt) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let u = uv0[0] * w0 + uv1[0] * w1 + uv2[0] * w2;
                    let v = uv0[1] * w0 + uv1[1] * w1 + uv2[1] * w2;
                    let a = sample_bilinear(tex, u, v)[3];
                    let slot = &mut mask_buf[row_off + x];
                    *slot = (*slot + a).min(1.0);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_color_mesh(
    mesh: &Moc3DrawableMesh,
    tex: &Live2dTexture,
    w: usize,
    h: usize,
    to_screen: &impl Fn([f32; 2]) -> [f32; 2],
    mask_buf: Option<&[f32]>,
    inverted_mask: bool,
    fb: &mut [[f32; 4]],
) {
    let verts = mesh.vertices();
    let opacity = mesh.opacity();
    let mul = mesh.multiply_color();
    let scr = mesh.screen_color();
    let blend = mesh.blend_mode();

    for tri in mesh.indices().chunks_exact(3) {
        let (v0, v1, v2) = (
            &verts[tri[0] as usize],
            &verts[tri[1] as usize],
            &verts[tri[2] as usize],
        );
        let p0 = to_screen(v0.position());
        let p1 = to_screen(v1.position());
        let p2 = to_screen(v2.position());
        let area = edge_fn(p0, p1, p2);
        if area.abs() < 1e-4 {
            continue;
        }
        let inv_area = 1.0 / area;

        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil() as usize).min(w.saturating_sub(1));
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil() as usize).min(h.saturating_sub(1));
        if min_x > max_x || min_y > max_y {
            continue;
        }

        let uv0 = v0.uv();
        let uv1 = v1.uv();
        let uv2 = v2.uv();

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row_off = y * w;
            for x in min_x..=max_x {
                let pt = [x as f32 + 0.5, py];
                let w0 = edge_fn(p1, p2, pt) * inv_area;
                let w1 = edge_fn(p2, p0, pt) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }

                let idx = row_off + x;
                let mask_val = if let Some(mb) = mask_buf {
                    let mv = mb[idx];
                    if inverted_mask { 1.0 - mv } else { mv }
                } else {
                    1.0
                };
                if mask_val <= 1e-4 {
                    continue;
                }

                let u = uv0[0] * w0 + uv1[0] * w1 + uv2[0] * w2;
                let v = uv0[1] * w0 + uv1[1] * w1 + uv2[1] * w2;
                let s = sample_bilinear(tex, u, v);
                let mut a = s[3] * opacity * mask_val;
                if a <= 1e-4 {
                    continue;
                }
                a = a.clamp(0.0, 1.0);

                let mut sr = s[0] * mul[0];
                let mut sg = s[1] * mul[1];
                let mut sb = s[2] * mul[2];
                sr = sr + scr[0] - sr * scr[0];
                sg = sg + scr[1] - sg * scr[1];
                sb = sb + scr[2] - sb * scr[2];

                // Premultiplied source color
                let pr = sr * a;
                let pg = sg * a;
                let pb = sb * a;

                let dst = &mut fb[idx];
                match blend {
                    Moc3DrawableBlendMode::Normal => {
                        let inv_a = 1.0 - a;
                        dst[0] = pr + dst[0] * inv_a;
                        dst[1] = pg + dst[1] * inv_a;
                        dst[2] = pb + dst[2] * inv_a;
                        dst[3] = a + dst[3] * inv_a;
                    }
                    Moc3DrawableBlendMode::Additive => {
                        dst[0] = (pr + dst[0]).min(1.0);
                        dst[1] = (pg + dst[1]).min(1.0);
                        dst[2] = (pb + dst[2]).min(1.0);
                    }
                    Moc3DrawableBlendMode::Multiplicative => {
                        let inv_a = 1.0 - a;
                        dst[0] = pr * dst[0] + dst[0] * inv_a;
                        dst[1] = pg * dst[1] + dst[1] * inv_a;
                        dst[2] = pb * dst[2] + dst[2] * inv_a;
                    }
                }
            }
        }
    }
}
