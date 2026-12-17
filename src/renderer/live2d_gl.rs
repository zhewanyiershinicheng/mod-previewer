use glow::HasContext;
use mocari::{
    moc3::{Moc3DrawableBlendMode, Moc3DrawableMesh},
    render::common::{draw_order_indices, ClippingPlan, ClippingRect, DrawableInfo, DrawableVertex},
};
use std::collections::HashMap;
use std::sync::Arc;

use crate::live2d::Live2dTexture;

const MASK_FBO_SIZE: i32 = 1024;

const LIVE2D_VS: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_uv;
layout(location = 2) in float a_opacity;
layout(location = 3) in vec3 a_multiply;
layout(location = 4) in vec3 a_screen;

uniform mat4 u_mvp;
uniform mat4 u_clip_matrix;

out vec2 v_uv;
out float v_opacity;
out vec3 v_multiply;
out vec3 v_screen;
out vec4 v_clip_pos;

void main() {
    vec4 pos = vec4(a_pos, 0.0, 1.0);
    gl_Position = u_mvp * pos;
    v_uv = a_uv;
    v_opacity = a_opacity;
    v_multiply = a_multiply;
    v_screen = a_screen;
    v_clip_pos = u_clip_matrix * pos;
}
"#;

const LIVE2D_FS: &str = r#"#version 330 core
in vec2 v_uv;
in float v_opacity;
in vec3 v_multiply;
in vec3 v_screen;
in vec4 v_clip_pos;

uniform sampler2D u_tex;
uniform sampler2D u_mask_tex;
uniform int u_use_mask;
uniform vec4 u_channel_flag;
uniform vec4 u_mask_uv_rect; // (min_u, min_v, max_u, max_v)
uniform int u_inverted_mask;
uniform int u_wireframe;

out vec4 frag_color;

void main() {
    if (u_wireframe != 0) {
        frag_color = vec4(0.15, 0.85, 0.95, 0.55);
        return;
    }

    vec4 tex = texture(u_tex, v_uv);
    vec3 rgb = tex.rgb * v_multiply;
    rgb = rgb + v_screen - rgb * v_screen;
    float alpha = tex.a * v_opacity;
    vec4 color = vec4(rgb * alpha, alpha);

    if (u_use_mask != 0) {
        vec2 mask_uv = (v_clip_pos.xy / v_clip_pos.w) * 0.5 + 0.5;
        float inside = step(u_mask_uv_rect.x, mask_uv.x)
                     * step(u_mask_uv_rect.y, mask_uv.y)
                     * step(mask_uv.x, u_mask_uv_rect.z)
                     * step(mask_uv.y, u_mask_uv_rect.w);
        vec4 mask_sample = texture(u_mask_tex, mask_uv);
        float masked = dot(mask_sample, u_channel_flag) * inside;
        float mask_val = (u_inverted_mask != 0) ? (1.0 - masked) : masked;
        color *= mask_val;
    }

    frag_color = color;
}
"#;

const MASK_VS: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_uv;

uniform mat4 u_mask_mvp;

out vec2 v_uv;
out vec4 v_clip_pos;

void main() {
    vec4 clip = u_mask_mvp * vec4(a_pos, 0.0, 1.0);
    gl_Position = clip;
    v_uv = a_uv;
    v_clip_pos = clip;
}
"#;

const MASK_FS: &str = r#"#version 330 core
in vec2 v_uv;
in vec4 v_clip_pos;

uniform sampler2D u_tex;
uniform vec4 u_channel_flag;
uniform vec4 u_base_rect; // NDC (min_x, min_y, max_x, max_y)

out vec4 frag_color;

void main() {
    vec2 pos = v_clip_pos.xy / v_clip_pos.w;
    float inside = step(u_base_rect.x, pos.x)
                 * step(u_base_rect.y, pos.y)
                 * step(pos.x, u_base_rect.z)
                 * step(pos.y, u_base_rect.w);
    float a = texture(u_tex, v_uv).a * inside;
    frag_color = u_channel_flag * a;
}
"#;

/// Snapshot of deformed meshes uploaded for one frame's GL paint callback.
pub struct Live2dFrameSnapshot {
    pub texture_generation: u64,
    pub textures: Arc<Vec<Live2dTexture>>,
    pub meshes: Vec<Moc3DrawableMesh>,
    pub mvp: [f32; 16],
    pub wireframe: bool,
    pub solo_drawables: Option<Vec<usize>>,
}

pub struct Live2dGlRenderer {
    program: glow::Program,
    mask_program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    mask_fbo: glow::Framebuffer,
    mask_tex: glow::Texture,
    white_tex: glow::Texture,
    textures: Vec<glow::Texture>,
    uploaded_generation: u64,
    vertex_scratch: Vec<u8>,
}

impl Live2dGlRenderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let program = compile_program(gl, LIVE2D_VS, LIVE2D_FS)?;
            let mask_program = compile_program(gl, MASK_VS, MASK_FS)?;

            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            let ebo = gl.create_buffer()?;

            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));

            let stride = DrawableVertex::STRIDE as i32; // 44 bytes
            // location 0: position (2 f32)
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            // location 1: uv (2 f32)
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
            // location 2: opacity (1 f32)
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 1, glow::FLOAT, false, stride, 16);
            // location 3: multiply (3 f32)
            gl.enable_vertex_attrib_array(3);
            gl.vertex_attrib_pointer_f32(3, 3, glow::FLOAT, false, stride, 20);
            // location 4: screen (3 f32)
            gl.enable_vertex_attrib_array(4);
            gl.vertex_attrib_pointer_f32(4, 3, glow::FLOAT, false, stride, 32);

            gl.bind_vertex_array(None);

            // Create offscreen RGBA8 clipping mask FBO
            let mask_fbo = gl.create_framebuffer()?;
            let mask_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(mask_tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                MASK_FBO_SIZE,
                MASK_FBO_SIZE,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(mask_fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(mask_tex),
                0,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);

            // Fallback 1x1 white texture
            let white_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(white_tex));
            let white_px: [u8; 4] = [255, 255, 255, 255];
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                1,
                1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&white_px)),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            Ok(Self {
                program,
                mask_program,
                vao,
                vbo,
                ebo,
                mask_fbo,
                mask_tex,
                white_tex,
                textures: Vec::new(),
                uploaded_generation: 0,
                vertex_scratch: Vec::with_capacity(65536),
            })
        }
    }

    fn ensure_textures(&mut self, gl: &glow::Context, snapshot: &Live2dFrameSnapshot) {
        if self.uploaded_generation == snapshot.texture_generation {
            return;
        }
        unsafe {
            for tex in self.textures.drain(..) {
                gl.delete_texture(tex);
            }
            for t in snapshot.textures.iter() {
                if let Ok(gl_tex) = gl.create_texture() {
                    gl.bind_texture(glow::TEXTURE_2D, Some(gl_tex));
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MIN_FILTER,
                        glow::LINEAR as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MAG_FILTER,
                        glow::LINEAR as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_WRAP_S,
                        glow::CLAMP_TO_EDGE as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_WRAP_T,
                        glow::CLAMP_TO_EDGE as i32,
                    );
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        t.width as i32,
                        t.height as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(&t.rgba)),
                    );
                    self.textures.push(gl_tex);
                }
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.uploaded_generation = snapshot.texture_generation;
    }

    pub fn paint(&mut self, gl: &glow::Context, snapshot: &Live2dFrameSnapshot) {
        self.ensure_textures(gl, snapshot);
        if snapshot.meshes.is_empty() {
            return;
        }

        let drawable_infos: Vec<DrawableInfo> = snapshot
            .meshes
            .iter()
            .map(DrawableInfo::from_mesh)
            .collect();
        let order = draw_order_indices(&drawable_infos);

        // Prepare clipping plan (fast single-FBO path for <=36 contexts, dynamic fallback for >36)
        let mut plan = ClippingPlan::from_drawables(&drawable_infos);
        let single_tex_ok = plan.prepare_single_texture_masks(&drawable_infos).is_ok();

        // Map drawable_index -> context_index
        let mut drawable_to_ctx: HashMap<usize, usize> = HashMap::new();
        for (cidx, ctx) in plan.contexts().iter().enumerate() {
            for &didx in ctx.drawable_indices() {
                drawable_to_ctx.insert(didx, cidx);
            }
        }

        unsafe {
            // Save egui_glow's current FBO, viewport, scissor state
            let prev_fbo = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) as u32;
            let mut prev_viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut prev_viewport);
            let prev_scissor_enabled = gl.is_enabled(glow::SCISSOR_TEST);
            let prev_blend_enabled = gl.is_enabled(glow::BLEND);
            let prev_depth_enabled = gl.is_enabled(glow::DEPTH_TEST);

            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.bind_vertex_array(Some(self.vao));

            // PASS 1 (fast single-FBO): render all masks once
            if single_tex_ok && !plan.contexts().is_empty() {
                gl.disable(glow::SCISSOR_TEST);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.mask_fbo));
                gl.viewport(0, 0, MASK_FBO_SIZE, MASK_FBO_SIZE);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);

                gl.use_program(Some(self.mask_program));
                gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
                gl.active_texture(glow::TEXTURE0);
                if let Some(loc) = gl.get_uniform_location(self.mask_program, "u_tex") {
                    gl.uniform_1_i32(Some(&loc), 0);
                }

                for ctx in plan.contexts() {
                    let (Some(layout), Some(mask_mat)) = (ctx.layout(), ctx.matrix_for_mask()) else {
                        continue;
                    };
                    let b = layout.bounds();
                    let ndc_rect = [
                        b.x() * 2.0 - 1.0,
                        b.y() * 2.0 - 1.0,
                        (b.x() + b.width()) * 2.0 - 1.0,
                        (b.y() + b.height()) * 2.0 - 1.0,
                    ];
                    self.render_mask_context(
                        gl,
                        &snapshot.meshes,
                        ctx.masks(),
                        mask_mat.as_slice(),
                        layout.channel_flag(),
                        ndc_rect,
                    );
                }

                // Restore main framebuffer & viewport
                gl.bind_framebuffer(
                    glow::FRAMEBUFFER,
                    if prev_fbo == 0 {
                        None
                    } else {
                        Some(glow::NativeFramebuffer(
                            std::num::NonZeroU32::new(prev_fbo).unwrap(),
                        ))
                    },
                );
                gl.viewport(
                    prev_viewport[0],
                    prev_viewport[1],
                    prev_viewport[2],
                    prev_viewport[3],
                );
                if prev_scissor_enabled {
                    gl.enable(glow::SCISSOR_TEST);
                }
            }

            // PASS 2: draw all visible drawables in sorted order
            gl.use_program(Some(self.program));
            let loc_mvp = gl.get_uniform_location(self.program, "u_mvp");
            let loc_clip = gl.get_uniform_location(self.program, "u_clip_matrix");
            let loc_tex = gl.get_uniform_location(self.program, "u_tex");
            let loc_mask_tex = gl.get_uniform_location(self.program, "u_mask_tex");
            let loc_use_mask = gl.get_uniform_location(self.program, "u_use_mask");
            let loc_chan = gl.get_uniform_location(self.program, "u_channel_flag");
            let loc_rect = gl.get_uniform_location(self.program, "u_mask_uv_rect");
            let loc_inv = gl.get_uniform_location(self.program, "u_inverted_mask");
            let loc_wire = gl.get_uniform_location(self.program, "u_wireframe");

            gl.uniform_matrix_4_f32_slice(loc_mvp.as_ref(), false, &snapshot.mvp);
            gl.uniform_1_i32(loc_tex.as_ref(), 0);
            gl.uniform_1_i32(loc_mask_tex.as_ref(), 1);
            gl.uniform_1_i32(loc_wire.as_ref(), 0);

            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.mask_tex));

            let mut active_dynamic_ctx: Option<usize> = None;
            let mut active_dynamic_mat: [f32; 16] = identity_mat4();

            for &didx in &order {
                if let Some(ref allow) = snapshot.solo_drawables {
                    if !allow.contains(&didx) {
                        continue;
                    }
                }
                let mesh = &snapshot.meshes[didx];
                if mesh.opacity() <= 0.001 || mesh.indices().is_empty() || mesh.vertices().is_empty()
                {
                    continue;
                }

                // Dynamic fallback mask pass if model has >36 clipping contexts
                let mut use_mask = 0;
                let mut clip_mat = identity_mat4();
                let mut chan_flag = [1.0f32, 0.0, 0.0, 0.0];
                let mut uv_rect = [0.0f32, 0.0, 1.0, 1.0];
                let mut inverted = 0;

                if let Some(&cidx) = drawable_to_ctx.get(&didx) {
                    let ctx = &plan.contexts()[cidx];
                    inverted = i32::from(ctx.inverted());
                    if single_tex_ok {
                        if let (Some(layout), Some(m)) = (ctx.layout(), ctx.matrix_for_mask()) {
                            use_mask = 1;
                            clip_mat = *m.as_slice();
                            chan_flag = layout.channel_flag();
                            let b = layout.bounds();
                            uv_rect = [b.x(), b.y(), b.x() + b.width(), b.y() + b.height()];
                        }
                    } else {
                        // On-demand single-context mask render
                        if active_dynamic_ctx != Some(cidx) {
                            if let Some(mat) = compute_dynamic_mask_matrix(ctx.drawable_indices(), &drawable_infos) {
                                gl.disable(glow::SCISSOR_TEST);
                                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.mask_fbo));
                                gl.viewport(0, 0, MASK_FBO_SIZE, MASK_FBO_SIZE);
                                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                                gl.clear(glow::COLOR_BUFFER_BIT);
                                gl.use_program(Some(self.mask_program));
                                gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
                                gl.active_texture(glow::TEXTURE0);
                                if let Some(loc) = gl.get_uniform_location(self.mask_program, "u_tex") {
                                    gl.uniform_1_i32(Some(&loc), 0);
                                }
                                self.render_mask_context(
                                    gl,
                                    &snapshot.meshes,
                                    ctx.masks(),
                                    &mat,
                                    [1.0, 0.0, 0.0, 0.0],
                                    [-1.0, -1.0, 1.0, 1.0],
                                );
                                gl.bind_framebuffer(
                                    glow::FRAMEBUFFER,
                                    if prev_fbo == 0 {
                                        None
                                    } else {
                                        Some(glow::NativeFramebuffer(
                                            std::num::NonZeroU32::new(prev_fbo).unwrap(),
                                        ))
                                    },
                                );
                                gl.viewport(
                                    prev_viewport[0],
                                    prev_viewport[1],
                                    prev_viewport[2],
                                    prev_viewport[3],
                                );
                                if prev_scissor_enabled {
                                    gl.enable(glow::SCISSOR_TEST);
                                }
                                gl.use_program(Some(self.program));
                                gl.uniform_matrix_4_f32_slice(loc_mvp.as_ref(), false, &snapshot.mvp);
                                gl.uniform_1_i32(loc_tex.as_ref(), 0);
                                gl.uniform_1_i32(loc_mask_tex.as_ref(), 1);
                                gl.uniform_1_i32(loc_wire.as_ref(), 0);
                                gl.active_texture(glow::TEXTURE1);
                                gl.bind_texture(glow::TEXTURE_2D, Some(self.mask_tex));
                                active_dynamic_ctx = Some(cidx);
                                active_dynamic_mat = mat;
                            }
                        }
                        if active_dynamic_ctx == Some(cidx) {
                            use_mask = 1;
                            clip_mat = active_dynamic_mat;
                            chan_flag = [1.0, 0.0, 0.0, 0.0];
                            uv_rect = [0.0, 0.0, 1.0, 1.0];
                        }
                    }
                }

                // Set Live2D blend mode (premultiplied alpha shader output)
                match mesh.blend_mode() {
                    Moc3DrawableBlendMode::Normal => {
                        gl.blend_func_separate(
                            glow::ONE,
                            glow::ONE_MINUS_SRC_ALPHA,
                            glow::ONE,
                            glow::ONE_MINUS_SRC_ALPHA,
                        );
                    }
                    Moc3DrawableBlendMode::Additive => {
                        gl.blend_func_separate(glow::ONE, glow::ONE, glow::ZERO, glow::ONE);
                    }
                    Moc3DrawableBlendMode::Multiplicative => {
                        gl.blend_func_separate(
                            glow::DST_COLOR,
                            glow::ONE_MINUS_SRC_ALPHA,
                            glow::ZERO,
                            glow::ONE,
                        );
                    }
                }

                gl.uniform_1_i32(loc_use_mask.as_ref(), use_mask);
                gl.uniform_matrix_4_f32_slice(loc_clip.as_ref(), false, &clip_mat);
                gl.uniform_4_f32_slice(loc_chan.as_ref(), &chan_flag);
                gl.uniform_4_f32_slice(loc_rect.as_ref(), &uv_rect);
                gl.uniform_1_i32(loc_inv.as_ref(), inverted);

                let tex = self.texture_for(mesh.texture_index());
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));

                self.upload_and_draw_mesh(gl, mesh);
            }

            // Optional wireframe overlay pass
            if snapshot.wireframe {
                gl.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
                gl.uniform_1_i32(loc_use_mask.as_ref(), 0);
                gl.uniform_1_i32(loc_wire.as_ref(), 1);
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::LINE);
                for &didx in &order {
                    if let Some(ref allow) = snapshot.solo_drawables {
                        if !allow.contains(&didx) {
                            continue;
                        }
                    }
                    let mesh = &snapshot.meshes[didx];
                    if mesh.opacity() > 0.01 && !mesh.indices().is_empty() {
                        self.upload_and_draw_mesh(gl, mesh);
                    }
                }
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
            }

            // Restore GL state cleanly for egui
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE_MINUS_DST_ALPHA,
                glow::ONE,
            );
            if !prev_blend_enabled {
                gl.disable(glow::BLEND);
            }
            if prev_depth_enabled {
                gl.enable(glow::DEPTH_TEST);
            }
        }
    }

    unsafe fn render_mask_context(
        &mut self,
        gl: &glow::Context,
        meshes: &[Moc3DrawableMesh],
        mask_indices: &[i32],
        mask_mat: &[f32; 16],
        channel_flag: [f32; 4],
        ndc_rect: [f32; 4],
    ) {
        if let Some(loc) = gl.get_uniform_location(self.mask_program, "u_mask_mvp") {
            gl.uniform_matrix_4_f32_slice(Some(&loc), false, mask_mat);
        }
        if let Some(loc) = gl.get_uniform_location(self.mask_program, "u_channel_flag") {
            gl.uniform_4_f32_slice(Some(&loc), &channel_flag);
        }
        if let Some(loc) = gl.get_uniform_location(self.mask_program, "u_base_rect") {
            gl.uniform_4_f32_slice(Some(&loc), &ndc_rect);
        }

        for &midx in mask_indices {
            let Ok(idx) = usize::try_from(midx) else {
                continue;
            };
            let Some(mask_mesh) = meshes.get(idx) else {
                continue;
            };
            if mask_mesh.indices().is_empty() || mask_mesh.vertices().is_empty() {
                continue;
            }
            let tex = self.texture_for(mask_mesh.texture_index());
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.upload_and_draw_mesh(gl, mask_mesh);
        }
    }

    unsafe fn upload_and_draw_mesh(&mut self, gl: &glow::Context, mesh: &Moc3DrawableMesh) {
        mocari::render::common::encode_vertices_from_drawable(mesh, &mut self.vertex_scratch);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        gl.buffer_data_u8_slice(
            glow::ARRAY_BUFFER,
            &self.vertex_scratch,
            glow::STREAM_DRAW,
        );

        let idx_bytes: &[u8] = bytemuck::cast_slice(mesh.indices());
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
        gl.buffer_data_u8_slice(
            glow::ELEMENT_ARRAY_BUFFER,
            idx_bytes,
            glow::STREAM_DRAW,
        );

        gl.draw_elements(
            glow::TRIANGLES,
            mesh.indices().len() as i32,
            glow::UNSIGNED_SHORT,
            0,
        );
    }

    fn texture_for(&self, index: i32) -> glow::Texture {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.textures.get(i).copied())
            .or_else(|| self.textures.first().copied())
            .unwrap_or(self.white_tex)
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            for t in self.textures.drain(..) {
                gl.delete_texture(t);
            }
            gl.delete_texture(self.mask_tex);
            gl.delete_texture(self.white_tex);
            gl.delete_framebuffer(self.mask_fbo);
            gl.delete_buffer(self.vbo);
            gl.delete_buffer(self.ebo);
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
            gl.delete_program(self.mask_program);
        }
    }
}

fn identity_mat4() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn compute_dynamic_mask_matrix(
    drawable_indices: &[usize],
    infos: &[DrawableInfo],
) -> Option<[f32; 16]> {
    let mut bounds: Option<ClippingRect> = None;
    for &i in drawable_indices {
        let Some(b) = infos.get(i).and_then(|d| d.bounds()) else {
            continue;
        };
        bounds = Some(match bounds {
            None => b,
            Some(acc) => {
                let min_x = acc.x().min(b.x());
                let min_y = acc.y().min(b.y());
                let max_x = (acc.x() + acc.width()).max(b.x() + b.width());
                let max_y = (acc.y() + acc.height()).max(b.y() + b.height());
                ClippingRect::new(min_x, min_y, max_x - min_x, max_y - min_y)
            }
        });
    }
    let b = bounds?;
    let mx = b.width() * 0.05;
    let my = b.height() * 0.05;
    let x = b.x() - mx;
    let y = b.y() - my;
    let w = b.width() + mx * 2.0;
    let h = b.height() + my * 2.0;
    if w <= 1e-6 || h <= 1e-6 {
        return None;
    }
    let sx = 2.0 / w;
    let sy = 2.0 / h;
    let tx = -x * sx - 1.0;
    let ty = -y * sy - 1.0;
    Some([
        sx, 0.0, 0.0, 0.0, //
        0.0, sy, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        tx, ty, 0.0, 1.0,
    ])
}

pub fn build_live2d_mvp(
    bounds: [f32; 4],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    pan: [f32; 2],
) -> [f32; 16] {
    let cx = (bounds[0] + bounds[2]) * 0.5;
    let cy = (bounds[1] + bounds[3]) * 0.5;
    let bw = (bounds[2] - bounds[0]).max(0.1);
    let bh = (bounds[3] - bounds[1]).max(0.1);

    let aspect = (viewport_w / viewport_h.max(1.0)).max(0.01);
    // Fit model bounds inside ~88% of viewport height/width
    let fit_y = 1.76 / bh;
    let fit_x = (1.76 * aspect) / bw;
    let scale = fit_y.min(fit_x) * zoom;

    let sx = scale / aspect;
    let sy = scale;
    let tx = -cx * sx + pan[0];
    let ty = -cy * sy + pan[1];

    [
        sx, 0.0, 0.0, 0.0, //
        0.0, sy, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        tx, ty, 0.0, 1.0,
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
        return Err(format!("Vertex shader compile error: {}", log));
    }

    let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
    gl.shader_source(fs, fs_src);
    gl.compile_shader(fs);
    if !gl.get_shader_compile_status(fs) {
        let log = gl.get_shader_info_log(fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        return Err(format!("Fragment shader compile error: {}", log));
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
        return Err(format!("Shader program link error: {}", log));
    }
    Ok(prog)
}
