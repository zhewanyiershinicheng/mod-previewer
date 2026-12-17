use glow::HasContext;

use crate::unity::mesh::DecodedUnityMesh;

const MESH_VS: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec2 a_uv;

uniform mat4 u_mvp;
uniform mat4 u_model;

out vec3 v_normal;
out vec2 v_uv;

void main() {
    gl_Position = u_mvp * vec4(a_pos, 1.0);
    v_normal = normalize(mat3(u_model) * a_normal);
    v_uv = a_uv;
}
"#;

const MESH_FS: &str = r#"#version 330 core
in vec3 v_normal;
in vec2 v_uv;

uniform sampler2D u_tex;
uniform int u_has_tex;
uniform int u_wireframe;

out vec4 frag_color;

void main() {
    if (u_wireframe != 0) {
        frag_color = vec4(0.2, 0.85, 1.0, 0.85);
        return;
    }
    vec3 n = normalize(v_normal);
    vec3 key_dir = normalize(vec3(0.55, 0.8, 0.65));
    vec3 fill_dir = normalize(vec3(-0.6, 0.25, -0.5));
    float diff_key = max(dot(n, key_dir), 0.0);
    float diff_fill = max(dot(n, fill_dir), 0.0) * 0.35;
    float hemi = 0.28 + 0.18 * n.y;
    vec3 base = (u_has_tex != 0)
        ? texture(u_tex, vec2(v_uv.x, 1.0 - v_uv.y)).rgb
        : vec3(0.76, 0.80, 0.86);
    vec3 lit = base * (hemi + diff_key * 0.82 + diff_fill);
    frag_color = vec4(lit, 1.0);
}
"#;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

pub struct Mesh3dFrame {
    pub mesh_key: u64,
    pub mesh_upload: Option<DecodedUnityMesh>,
    pub tex_key: u64,
    pub tex_upload: Option<(u32, u32, Vec<u8>)>,
    pub has_texture: bool,
    pub wireframe: bool,
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub pan: [f32; 2],
    pub aspect: f32,
}

pub struct Mesh3dGlRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    tex: glow::Texture,
    uploaded_mesh_key: u64,
    uploaded_tex_key: u64,
    index_count: i32,
    center: [f32; 3],
    radius: f32,
}

impl Mesh3dGlRenderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let program = compile_program(gl, MESH_VS, MESH_FS)?;
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            let ebo = gl.create_buffer()?;
            let tex = gl.create_texture()?;

            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));

            let stride = std::mem::size_of::<MeshVertex>() as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, stride, 12);
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 2, glow::FLOAT, false, stride, 24);
            gl.bind_vertex_array(None);

            Ok(Self {
                program,
                vao,
                vbo,
                ebo,
                tex,
                uploaded_mesh_key: 0,
                uploaded_tex_key: 0,
                index_count: 0,
                center: [0.0; 3],
                radius: 1.0,
            })
        }
    }

    pub fn paint(&mut self, gl: &glow::Context, frame: &Mesh3dFrame) {
        unsafe {
            if frame.mesh_key != self.uploaded_mesh_key {
                if let Some(ref m) = frame.mesh_upload {
                    let mut verts = Vec::with_capacity(m.positions.len());
                    for i in 0..m.positions.len() {
                        let p = m.positions[i];
                        let n = m.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
                        let uv = m.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                        verts.push(MeshVertex { pos: p, normal: n, uv });
                    }
                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
                    gl.buffer_data_u8_slice(
                        glow::ARRAY_BUFFER,
                        bytemuck::cast_slice(&verts),
                        glow::STATIC_DRAW,
                    );
                    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
                    gl.buffer_data_u8_slice(
                        glow::ELEMENT_ARRAY_BUFFER,
                        bytemuck::cast_slice(&m.indices),
                        glow::STATIC_DRAW,
                    );
                    self.index_count = m.indices.len() as i32;
                    self.center = [
                        (m.bounds_min[0] + m.bounds_max[0]) * 0.5,
                        (m.bounds_min[1] + m.bounds_max[1]) * 0.5,
                        (m.bounds_min[2] + m.bounds_max[2]) * 0.5,
                    ];
                    let dx = m.bounds_max[0] - m.bounds_min[0];
                    let dy = m.bounds_max[1] - m.bounds_min[1];
                    let dz = m.bounds_max[2] - m.bounds_min[2];
                    self.radius = ((dx * dx + dy * dy + dz * dz).sqrt() * 0.5).max(0.01);
                    self.uploaded_mesh_key = frame.mesh_key;
                }
            }

            if frame.tex_key != self.uploaded_tex_key {
                if let Some((w, h, ref rgba)) = frame.tex_upload {
                    gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w as i32,
                        h as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(rgba)),
                    );
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    self.uploaded_tex_key = frame.tex_key;
                }
            }

            if self.index_count == 0 {
                return;
            }

            let prev_depth = gl.is_enabled(glow::DEPTH_TEST);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.disable(glow::CULL_FACE);

            let scale = 1.0 / self.radius;
            let model = mat4_mul(
                mat4_mul(mat4_rot_x(frame.pitch), mat4_rot_y(frame.yaw)),
                mat4_mul(
                    mat4_scale(scale),
                    mat4_translate(-self.center[0], -self.center[1], -self.center[2]),
                ),
            );
            let view = mat4_translate(frame.pan[0], frame.pan[1], -frame.distance);
            let proj = mat4_perspective(45.0_f32.to_radians(), frame.aspect.max(0.01), 0.05, 100.0);
            let mvp = mat4_mul(proj, mat4_mul(view, model));

            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            if let Some(loc) = gl.get_uniform_location(self.program, "u_mvp") {
                gl.uniform_matrix_4_f32_slice(Some(&loc), false, &mvp);
            }
            if let Some(loc) = gl.get_uniform_location(self.program, "u_model") {
                gl.uniform_matrix_4_f32_slice(Some(&loc), false, &model);
            }
            if let Some(loc) = gl.get_uniform_location(self.program, "u_tex") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            if let Some(loc) = gl.get_uniform_location(self.program, "u_has_tex") {
                gl.uniform_1_i32(Some(&loc), i32::from(frame.has_texture));
            }
            if let Some(loc) = gl.get_uniform_location(self.program, "u_wireframe") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));

            gl.draw_elements(glow::TRIANGLES, self.index_count, glow::UNSIGNED_INT, 0);

            if frame.wireframe {
                if let Some(loc) = gl.get_uniform_location(self.program, "u_wireframe") {
                    gl.uniform_1_i32(Some(&loc), 1);
                }
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::LINE);
                gl.draw_elements(glow::TRIANGLES, self.index_count, glow::UNSIGNED_INT, 0);
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
            }

            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            if !prev_depth {
                gl.disable(glow::DEPTH_TEST);
            }
        }
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            gl.delete_texture(self.tex);
            gl.delete_buffer(self.vbo);
            gl.delete_buffer(self.ebo);
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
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

unsafe fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
) -> Result<glow::Program, String> {
    let vs = gl.create_shader(glow::VERTEX_SHADER)?;
    gl.shader_source(vs, vs_src);
    gl.compile_shader(vs);
    if !gl.get_shader_compile_status(vs) {
        let log = gl.get_shader_info_log(vs);
        gl.delete_shader(vs);
        return Err(format!("Mesh VS error: {}", log));
    }
    let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
    gl.shader_source(fs, fs_src);
    gl.compile_shader(fs);
    if !gl.get_shader_compile_status(fs) {
        let log = gl.get_shader_info_log(fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        return Err(format!("Mesh FS error: {}", log));
    }
    let prog = gl.create_program()?;
    gl.attach_shader(prog, vs);
    gl.attach_shader(prog, fs);
    gl.link_program(prog);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    if !gl.get_program_link_status(prog) {
        let log = gl.get_program_info_log(prog);
        gl.delete_program(prog);
        return Err(format!("Mesh link error: {}", log));
    }
    Ok(prog)
}
