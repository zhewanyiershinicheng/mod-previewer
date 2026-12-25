use image::RgbaImage;

use crate::unity::{mesh::DecodedUnityMesh, texture::DecodedUnityTexture};

#[derive(Debug, Clone)]
pub struct Mesh3dRenderOptions {
    pub width: u32,
    pub height: u32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub distance: f32,
    pub pan: [f32; 2],
    pub fov_deg: f32,
    pub wireframe: bool,
    pub bg_rgba: Option<[u8; 4]>,
}

impl Default for Mesh3dRenderOptions {
    fn default() -> Self {
        Self {
            width: 768,
            height: 768,
            yaw_deg: 25.0,
            pitch_deg: 15.0,
            distance: 2.8,
            pan: [0.0, 0.0],
            fov_deg: 45.0,
            wireframe: false,
            bg_rgba: Some([18, 22, 30, 255]),
        }
    }
}

/// Pure-Rust Z-buffered CPU software renderer for Unity 3D Meshes.
/// Enables headless 3D inspection via MCP `render_mesh_preview` without needing an OpenGL context.
pub fn render_mesh_rgba(
    mesh: &DecodedUnityMesh,
    texture: Option<&DecodedUnityTexture>,
    opts: &Mesh3dRenderOptions,
) -> RgbaImage {
    let w = opts.width.clamp(64, 2048) as usize;
    let h = opts.height.clamp(64, 2048) as usize;
    let mut rgba = vec![0u8; w * h * 4];
    if let Some([r, g, b, a]) = opts.bg_rgba {
        for px in rgba.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = a;
        }
    }

    if mesh.positions.is_empty() || mesh.indices.len() < 3 {
        return RgbaImage::from_raw(w as u32, h as u32, rgba).expect("valid RGBA image");
    }

    let center = [
        (mesh.bounds_min[0] + mesh.bounds_max[0]) * 0.5,
        (mesh.bounds_min[1] + mesh.bounds_max[1]) * 0.5,
        (mesh.bounds_min[2] + mesh.bounds_max[2]) * 0.5,
    ];
    let dx = mesh.bounds_max[0] - mesh.bounds_min[0];
    let dy = mesh.bounds_max[1] - mesh.bounds_min[1];
    let dz = mesh.bounds_max[2] - mesh.bounds_min[2];
    let radius = ((dx * dx + dy * dy + dz * dz).sqrt() * 0.5).max(0.01);
    let scale = 1.0 / radius;

    let yaw = opts.yaw_deg.to_radians();
    let pitch = opts.pitch_deg.to_radians();
    let model = mat4_mul(
        mat4_mul(mat4_rot_x(pitch), mat4_rot_y(yaw)),
        mat4_mul(
            mat4_scale(scale),
            mat4_translate(-center[0], -center[1], -center[2]),
        ),
    );
    let view = mat4_translate(opts.pan[0], opts.pan[1], -opts.distance.max(0.25));
    let aspect = (w as f32 / h as f32).max(0.01);
    let proj = mat4_perspective(opts.fov_deg.clamp(10.0, 120.0).to_radians(), aspect, 0.05, 100.0);
    let mvp = mat4_mul(proj, mat4_mul(view, model));

    let has_uv = mesh.uvs.len() == mesh.positions.len();
    let has_tex = texture.is_some() && has_uv;
    let key_dir = normalize3([0.55, 0.8, 0.65]);
    let fill_dir = normalize3([-0.6, 0.25, -0.5]);

    // Pre-transform vertices
    let vcount = mesh.positions.len();
    let mut screen_pts = Vec::with_capacity(vcount);
    let mut world_norms = Vec::with_capacity(vcount);
    let mut clip_w_inv = Vec::with_capacity(vcount);
    let mut valid_v = Vec::with_capacity(vcount);

    for i in 0..vcount {
        let p = mesh.positions[i];
        let clip = mat4_mul_vec4(&mvp, [p[0], p[1], p[2], 1.0]);
        if clip[3] <= 0.02 {
            screen_pts.push([0.0, 0.0, 2.0]);
            clip_w_inv.push(0.0);
            valid_v.push(false);
        } else {
            let inv_w = 1.0 / clip[3];
            let ndc_x = clip[0] * inv_w;
            let ndc_y = clip[1] * inv_w;
            let ndc_z = clip[2] * inv_w;
            let sx = (ndc_x * 0.5 + 0.5) * w as f32;
            let sy = (0.5 - ndc_y * 0.5) * h as f32;
            screen_pts.push([sx, sy, ndc_z]);
            clip_w_inv.push(inv_w);
            valid_v.push(true);
        }
        let n = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
        let wn = normalize3(mat4_mul_dir3(&model, n));
        world_norms.push(wn);
    }

    let mut zbuf = vec![f32::INFINITY; w * h];

    for tri in mesh.indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= vcount || i1 >= vcount || i2 >= vcount {
            continue;
        }
        if !valid_v[i0] || !valid_v[i1] || !valid_v[i2] {
            continue;
        }
        let p0 = screen_pts[i0];
        let p1 = screen_pts[i1];
        let p2 = screen_pts[i2];

        let area = (p2[0] - p0[0]) * (p1[1] - p0[1]) - (p2[1] - p0[1]) * (p1[0] - p0[0]);
        if area.abs() < 1e-4 {
            continue;
        }
        let inv_area = 1.0 / area;

        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil() as usize).min(w - 1);
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil() as usize).min(h - 1);
        if min_x > max_x || min_y > max_y {
            continue;
        }

        let n0 = world_norms[i0];
        let n1 = world_norms[i1];
        let n2 = world_norms[i2];
        let uv0 = if has_uv { mesh.uvs[i0] } else { [0.0, 0.0] };
        let uv1 = if has_uv { mesh.uvs[i1] } else { [0.0, 0.0] };
        let uv2 = if has_uv { mesh.uvs[i2] } else { [0.0, 0.0] };
        let w0_inv = clip_w_inv[i0];
        let w1_inv = clip_w_inv[i1];
        let w2_inv = clip_w_inv[i2];

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row = y * w;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let b0 = ((px - p1[0]) * (p2[1] - p1[1]) - (py - p1[1]) * (p2[0] - p1[0])) * inv_area;
                let b1 = ((px - p2[0]) * (p0[1] - p2[1]) - (py - p2[1]) * (p0[0] - p2[0])) * inv_area;
                let b2 = 1.0 - b0 - b1;
                if b0 < 0.0 || b1 < 0.0 || b2 < 0.0 {
                    continue;
                }
                let z = p0[2] * b0 + p1[2] * b1 + p2[2] * b2;
                if z < -1.0 || z > 1.0 {
                    continue;
                }
                let idx = row + x;
                if z >= zbuf[idx] {
                    continue;
                }
                zbuf[idx] = z;

                // Perspective-correct interpolation weights
                let pw0 = b0 * w0_inv;
                let pw1 = b1 * w1_inv;
                let pw2 = b2 * w2_inv;
                let psum = pw0 + pw1 + pw2;
                let (c0, c1, c2) = if psum > 1e-8 {
                    (pw0 / psum, pw1 / psum, pw2 / psum)
                } else {
                    (b0, b1, b2)
                };

                let n = normalize3([
                    n0[0] * c0 + n1[0] * c1 + n2[0] * c2,
                    n0[1] * c0 + n1[1] * c1 + n2[1] * c2,
                    n0[2] * c0 + n1[2] * c1 + n2[2] * c2,
                ]);
                let diff_key = dot3(n, key_dir).max(0.0);
                let diff_fill = dot3(n, fill_dir).max(0.0) * 0.35;
                let hemi = 0.28 + 0.18 * n[1];
                let shade = hemi + diff_key * 0.82 + diff_fill;

                let base = if has_tex {
                    if let Some(tex) = texture {
                        let u = uv0[0] * c0 + uv1[0] * c1 + uv2[0] * c2;
                        let v = 1.0 - (uv0[1] * c0 + uv1[1] * c1 + uv2[1] * c2);
                        sample_tex_rgb(tex, u, v)
                    } else {
                        [0.76, 0.80, 0.86]
                    }
                } else {
                    [0.76, 0.80, 0.86]
                };

                let o = idx * 4;
                rgba[o] = ((base[0] * shade).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[o + 1] = ((base[1] * shade).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[o + 2] = ((base[2] * shade).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[o + 3] = 255;
            }
        }
    }

    if opts.wireframe {
        let wire_col = [51u8, 217, 255, 210];
        for tri in mesh.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= vcount || i1 >= vcount || i2 >= vcount {
                continue;
            }
            if !valid_v[i0] || !valid_v[i1] || !valid_v[i2] {
                continue;
            }
            let p0 = screen_pts[i0];
            let p1 = screen_pts[i1];
            let p2 = screen_pts[i2];
            draw_line_blend(&mut rgba, w, h, p0[0], p0[1], p1[0], p1[1], wire_col);
            draw_line_blend(&mut rgba, w, h, p1[0], p1[1], p2[0], p2[1], wire_col);
            draw_line_blend(&mut rgba, w, h, p2[0], p2[1], p0[0], p0[1], wire_col);
        }
    }

    RgbaImage::from_raw(w as u32, h as u32, rgba).expect("valid RGBA image")
}

fn sample_tex_rgb(tex: &DecodedUnityTexture, u: f32, v: f32) -> [f32; 3] {
    let tw = tex.width as i32;
    let th = tex.height as i32;
    if tw <= 0 || th <= 0 || tex.rgba.len() < (tw as usize) * (th as usize) * 4 {
        return [0.76, 0.80, 0.86];
    }
    let u = u.rem_euclid(1.0);
    let v = v.rem_euclid(1.0);
    let fx = u * (tw - 1) as f32;
    let fy = v * (th - 1) as f32;
    let x0 = (fx.floor() as i32).clamp(0, tw - 1);
    let y0 = (fy.floor() as i32).clamp(0, th - 1);
    let x1 = (x0 + 1).min(tw - 1);
    let y1 = (y0 + 1).min(th - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let read = |x: i32, y: i32| -> [f32; 3] {
        let i = ((y as usize) * (tw as usize) + (x as usize)) * 4;
        [
            tex.rgba[i] as f32 / 255.0,
            tex.rgba[i + 1] as f32 / 255.0,
            tex.rgba[i + 2] as f32 / 255.0,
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
    ]
}

fn draw_line_blend(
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

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-6 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut r = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            r[col * 4 + row] = sum;
        }
    }
    r
}

fn mat4_mul_vec4(m: &[f32; 16], v: [f32; 4]) -> [f32; 4] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12] * v[3],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13] * v[3],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14] * v[3],
        m[3] * v[0] + m[7] * v[1] + m[11] * v[2] + m[15] * v[3],
    ]
}

fn mat4_mul_dir3(m: &[f32; 16], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
    ]
}

fn mat4_translate(x: f32, y: f32, z: f32) -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        x, y, z, 1.0,
    ]
}

fn mat4_scale(s: f32) -> [f32; 16] {
    [
        s, 0.0, 0.0, 0.0, //
        0.0, s, 0.0, 0.0, //
        0.0, 0.0, s, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_rot_y(rad: f32) -> [f32; 16] {
    let (s, c) = rad.sin_cos();
    [
        c, 0.0, -s, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        s, 0.0, c, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_rot_x(rad: f32) -> [f32; 16] {
    let (s, c) = rad.sin_cos();
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, c, s, 0.0, //
        0.0, -s, c, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fovy * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        f / aspect, 0.0, 0.0, 0.0, //
        0.0, f, 0.0, 0.0, //
        0.0, 0.0, (far + near) * nf, -1.0, //
        0.0, 0.0, 2.0 * far * near * nf, 0.0,
    ]
}
