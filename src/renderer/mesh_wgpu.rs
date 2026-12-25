use eframe::egui;
use eframe::egui_wgpu::{self, wgpu, CallbackResources, CallbackTrait, ScreenDescriptor};
use std::sync::Arc;

use crate::renderer::mesh_gl::Mesh3dFrame;

const MESH_WGSL: &str = r#"
struct MeshUniforms {
    mvp: mat4x4<f32>,
    model: mat4x4<f32>,
    flags: vec4<u32>, // x=has_tex, y=wireframe
};

@group(0) @binding(0) var<uniform> u: MeshUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_sampler: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_mesh(in: VsIn) -> VsOut {
    var out: VsOut;
    out.position = u.mvp * vec4<f32>(in.pos, 1.0);
    let m3 = mat3x3<f32>(u.model[0].xyz, u.model[1].xyz, u.model[2].xyz);
    out.normal = normalize(m3 * in.normal);
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_mesh(in: VsOut) -> @location(0) vec4<f32> {
    let tex_rgb = textureSample(u_tex, u_sampler, vec2<f32>(in.uv.x, 1.0 - in.uv.y)).rgb;
    if (u.flags.y != 0u) {
        return vec4<f32>(0.2, 0.85, 1.0, 0.85);
    }
    let n = normalize(in.normal);
    let key_dir = normalize(vec3<f32>(0.55, 0.8, 0.65));
    let fill_dir = normalize(vec3<f32>(-0.6, 0.25, -0.5));
    let diff_key = max(dot(n, key_dir), 0.0);
    let diff_fill = max(dot(n, fill_dir), 0.0) * 0.35;
    let hemi = 0.28 + 0.18 * n.y;
    let base = select(vec3<f32>(0.76, 0.80, 0.86), tex_rgb, u.flags.x != 0u);
    let lit = base * (hemi + diff_key * 0.82 + diff_fill);
    return vec4<f32>(lit, 1.0);
}
"#;

const BLIT_WGSL: &str = r#"
struct BlitUniforms {
    target_is_srgb: vec4<u32>,
};

@group(0) @binding(0) var u_tex: texture_2d<f32>;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var<uniform> u_blit: BlitUniforms;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.04045) {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

@vertex
fn vs_blit(@builtin(vertex_index) vid: u32) -> VsOut {
    // Fullscreen triangle covering [-1, 1] x [-1, 1]
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var uv = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(pos[vid], 0.0, 1.0);
    out.uv = uv[vid];
    return out;
}

@fragment
fn fs_blit(in: VsOut) -> @location(0) vec4<f32> {
    var col = textureSample(u_tex, u_sampler, in.uv);
    if (u_blit.target_is_srgb.x != 0u) {
        col = vec4<f32>(
            srgb_to_linear_ch(col.r),
            srgb_to_linear_ch(col.g),
            srgb_to_linear_ch(col.b),
            col.a,
        );
    }
    return col;
}
"#;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshUniforms {
    mvp: [f32; 16],
    model: [f32; 16],
    flags: [u32; 4],
}

pub struct Mesh3dWgpuState {
    sampler: wgpu::Sampler,
    tex_bgl: wgpu::BindGroupLayout,
    blit_bgl: wgpu::BindGroupLayout,

    mesh_pipeline: wgpu::RenderPipeline,
    wire_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,

    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    wire_uniform_buf: wgpu::Buffer,
    wire_uniform_bg: wgpu::BindGroup,
    blit_uniform_buf: wgpu::Buffer,

    vbo: Option<wgpu::Buffer>,
    ibo: Option<wgpu::Buffer>,
    wire_ibo: Option<wgpu::Buffer>,
    index_count: u32,
    wire_index_count: u32,
    center: [f32; 3],
    radius: f32,

    uploaded_mesh_key: u64,
    uploaded_tex_key: u64,

    _mesh_tex: wgpu::Texture,
    mesh_tex_bg: wgpu::BindGroup,

    // Offscreen color + depth render targets resized dynamically to viewport
    rt_size: [u32; 2],
    _rt_color: Option<wgpu::Texture>,
    rt_color_view: Option<wgpu::TextureView>,
    _rt_depth: Option<wgpu::Texture>,
    rt_depth_view: Option<wgpu::TextureView>,
    blit_bg: Option<wgpu::BindGroup>,
    has_rendered: bool,
}

impl Mesh3dWgpuState {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, target_format: wgpu::TextureFormat) -> Self {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mesh3d_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh3d_u_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<MeshUniforms>() as u64),
                },
                count: None,
            }],
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh3d_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh3d_blit_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });

        let mesh_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mesh3d_shader"),
            source: wgpu::ShaderSource::Wgsl(MESH_WGSL.into()),
        });
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mesh3d_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let mesh_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh3d_pl"),
            bind_group_layouts: &[&uniform_bgl, &tex_bgl],
            push_constant_ranges: &[],
        });

        let vattrs = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 12,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 24,
                shader_location: 2,
            },
        ];

        let make_mesh_pipe = |label: &str, topology: wgpu::PrimitiveTopology, depth_write: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&mesh_pl),
                vertex: wgpu::VertexState {
                    module: &mesh_shader,
                    entry_point: Some("vs_mesh"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<MeshVertex>() as wgpu::BufferAddress,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &vattrs,
                    }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &mesh_shader,
                    entry_point: Some("fs_mesh"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth24Plus,
                    depth_write_enabled: depth_write,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };

        let mesh_pipeline = make_mesh_pipe("mesh3d_solid", wgpu::PrimitiveTopology::TriangleList, true);
        let wire_pipeline = make_mesh_pipe("mesh3d_wire", wgpu::PrimitiveTopology::LineList, false);

        let blit_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh3d_blit_pl"),
            bind_group_layouts: &[&blit_bgl],
            push_constant_ranges: &[],
        });

        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh3d_blit_pipe"),
            layout: Some(&blit_pl),
            vertex: wgpu::VertexState {
                module: &blit_shader,
                entry_point: Some("vs_blit"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &blit_shader,
                entry_point: Some("fs_blit"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh3d_ubo"),
            size: std::mem::size_of::<MeshUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh3d_u_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        let wire_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh3d_wire_ubo"),
            size: std::mem::size_of::<MeshUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let wire_uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh3d_wire_u_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wire_uniform_buf.as_entire_binding(),
            }],
        });

        let blit_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh3d_blit_ubo"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let srgb_flag: [u32; 4] = [u32::from(target_format.is_srgb()), 0, 0, 0];
        queue.write_buffer(&blit_uniform_buf, 0, bytemuck::cast_slice(&srgb_flag));

        let (mesh_tex, mesh_tex_bg) = create_rgba_tex(
            device,
            queue,
            &tex_bgl,
            &sampler,
            1,
            1,
            &[255, 255, 255, 255],
        );

        Self {
            sampler,
            tex_bgl,
            blit_bgl,
            mesh_pipeline,
            wire_pipeline,
            blit_pipeline,
            uniform_buf,
            uniform_bg,
            wire_uniform_buf,
            wire_uniform_bg,
            blit_uniform_buf,
            vbo: None,
            ibo: None,
            wire_ibo: None,
            index_count: 0,
            wire_index_count: 0,
            center: [0.0; 3],
            radius: 1.0,
            uploaded_mesh_key: 0,
            uploaded_tex_key: 0,
            _mesh_tex: mesh_tex,
            mesh_tex_bg,
            rt_size: [0, 0],
            _rt_color: None,
            rt_color_view: None,
            _rt_depth: None,
            rt_depth_view: None,
            blit_bg: None,
            has_rendered: false,
        }
    }

    fn ensure_rt(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        if self.rt_size == [width, height] && self.rt_color_view.is_some() {
            return;
        }
        let color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mesh3d_rt_color"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());

        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mesh3d_rt_depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let blit_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh3d_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.blit_uniform_buf.as_entire_binding(),
                },
            ],
        });

        self.rt_size = [width, height];
        self._rt_color = Some(color);
        self.rt_color_view = Some(color_view);
        self._rt_depth = Some(depth);
        self.rt_depth_view = Some(depth_view);
        self.blit_bg = Some(blit_bg);
    }

    fn prepare_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Mesh3dFrame,
        viewport_px: [u32; 2],
    ) {
        self.has_rendered = false;
        let max_dim = device.limits().max_texture_dimension_2d;
        let w = viewport_px[0].min(max_dim);
        let h = viewport_px[1].min(max_dim);
        if w == 0 || h == 0 {
            return;
        }

        if frame.mesh_key != self.uploaded_mesh_key {
            if let Some(ref m) = frame.mesh_upload {
                let mut verts = Vec::with_capacity(m.positions.len());
                for i in 0..m.positions.len() {
                    let p = m.positions[i];
                    let n = m.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
                    let uv = m.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    verts.push(MeshVertex { pos: p, normal: n, uv });
                }
                if !verts.is_empty() && !m.indices.is_empty() {
                    let vbytes: &[u8] = bytemuck::cast_slice(&verts);
                    let vbo = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("mesh3d_vbo"),
                        size: vbytes.len() as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    queue.write_buffer(&vbo, 0, vbytes);

                    let ibytes: &[u8] = bytemuck::cast_slice(&m.indices);
                    let ibo = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("mesh3d_ibo"),
                        size: ibytes.len() as u64,
                        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    queue.write_buffer(&ibo, 0, ibytes);

                    let mut wire_indices = Vec::with_capacity(m.indices.len() * 2);
                    for tri in m.indices.chunks_exact(3) {
                        wire_indices.extend_from_slice(&[
                            tri[0], tri[1], tri[1], tri[2], tri[2], tri[0],
                        ]);
                    }
                    let wbytes: &[u8] = bytemuck::cast_slice(&wire_indices);
                    let wire_ibo = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("mesh3d_wire_ibo"),
                        size: wbytes.len().max(4) as u64,
                        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    if !wbytes.is_empty() {
                        queue.write_buffer(&wire_ibo, 0, wbytes);
                    }

                    self.vbo = Some(vbo);
                    self.ibo = Some(ibo);
                    self.wire_ibo = Some(wire_ibo);
                    self.index_count = m.indices.len() as u32;
                    self.wire_index_count = wire_indices.len() as u32;
                    self.center = [
                        (m.bounds_min[0] + m.bounds_max[0]) * 0.5,
                        (m.bounds_min[1] + m.bounds_max[1]) * 0.5,
                        (m.bounds_min[2] + m.bounds_max[2]) * 0.5,
                    ];
                    let dx = m.bounds_max[0] - m.bounds_min[0];
                    let dy = m.bounds_max[1] - m.bounds_min[1];
                    let dz = m.bounds_max[2] - m.bounds_min[2];
                    self.radius = ((dx * dx + dy * dy + dz * dz).sqrt() * 0.5).max(0.01);
                } else {
                    self.index_count = 0;
                    self.wire_index_count = 0;
                }
                self.uploaded_mesh_key = frame.mesh_key;
            }
        }

        if frame.tex_key != self.uploaded_tex_key {
            if let Some((tw, th, ref rgba)) = frame.tex_upload {
                if tw > 0 && th > 0 {
                    let (tex, bg) = create_rgba_tex(
                        device,
                        queue,
                        &self.tex_bgl,
                        &self.sampler,
                        tw,
                        th,
                        rgba,
                    );
                    self._mesh_tex = tex;
                    self.mesh_tex_bg = bg;
                }
                self.uploaded_tex_key = frame.tex_key;
            }
        }

        if self.index_count == 0 || self.vbo.is_none() || self.ibo.is_none() {
            return;
        }

        self.ensure_rt(device, w, h);
        let (Some(ref vbo), Some(ref ibo)) = (&self.vbo, &self.ibo) else {
            return;
        };
        let (Some(ref color_view), Some(ref depth_view)) = (&self.rt_color_view, &self.rt_depth_view)
        else {
            return;
        };

        let scale = 1.0 / self.radius;
        let model = mat4_mul(
            mat4_mul(mat4_rot_x(frame.pitch), mat4_rot_y(frame.yaw)),
            mat4_mul(
                mat4_scale(scale),
                mat4_translate(-self.center[0], -self.center[1], -self.center[2]),
            ),
        );
        let view = mat4_translate(frame.pan[0], frame.pan[1], -frame.distance);
        let proj = mat4_perspective_wgpu(45.0_f32.to_radians(), frame.aspect.max(0.01), 0.05, 100.0);
        let mvp = mat4_mul(proj, mat4_mul(view, model));

        let solid_u = MeshUniforms {
            mvp,
            model,
            flags: [u32::from(frame.has_texture), 0, 0, 0],
        };
        queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&solid_u));

        if frame.wireframe {
            let wire_u = MeshUniforms {
                mvp,
                model,
                flags: [0, 1, 0, 0],
            };
            queue.write_buffer(&self.wire_uniform_buf, 0, bytemuck::bytes_of(&wire_u));
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mesh3d_offscreen_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        pass.set_pipeline(&self.mesh_pipeline);
        pass.set_bind_group(0, &self.uniform_bg, &[]);
        pass.set_bind_group(1, &self.mesh_tex_bg, &[]);
        pass.set_vertex_buffer(0, vbo.slice(..));
        pass.set_index_buffer(ibo.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.index_count, 0, 0..1);

        if frame.wireframe && self.wire_index_count > 0 {
            if let Some(ref wire_ibo) = self.wire_ibo {
                pass.set_pipeline(&self.wire_pipeline);
                pass.set_bind_group(0, &self.wire_uniform_bg, &[]);
                pass.set_bind_group(1, &self.mesh_tex_bg, &[]);
                pass.set_vertex_buffer(0, vbo.slice(..));
                pass.set_index_buffer(wire_ibo.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.wire_index_count, 0, 0..1);
            }
        }

        self.has_rendered = true;
    }

    fn paint(&self, render_pass: &mut wgpu::RenderPass<'static>) {
        if !self.has_rendered {
            return;
        }
        let Some(ref blit_bg) = self.blit_bg else {
            return;
        };
        render_pass.set_pipeline(&self.blit_pipeline);
        render_pass.set_bind_group(0, blit_bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

pub struct Mesh3dWgpuCallback {
    frame: Arc<Mesh3dFrame>,
    viewport_px: [u32; 2],
}

impl Mesh3dWgpuCallback {
    pub fn new_paint_callback(
        rect: egui::Rect,
        pixels_per_point: f32,
        frame: Arc<Mesh3dFrame>,
    ) -> egui::PaintCallback {
        let w = (rect.width() * pixels_per_point).round().max(0.0) as u32;
        let h = (rect.height() * pixels_per_point).round().max(0.0) as u32;
        egui_wgpu::Callback::new_paint_callback(
            rect,
            Self {
                frame,
                viewport_px: [w, h],
            },
        )
    }
}

impl CallbackTrait for Mesh3dWgpuCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if !callback_resources.contains::<Mesh3dWgpuState>() {
            if let Some(&crate::renderer::live2d_wgpu::WgpuTargetFormat(fmt)) =
                callback_resources.get::<crate::renderer::live2d_wgpu::WgpuTargetFormat>()
            {
                callback_resources.insert(Mesh3dWgpuState::new(device, queue, fmt));
            }
        }
        if let Some(state) = callback_resources.get_mut::<Mesh3dWgpuState>() {
            state.prepare_frame(device, queue, egui_encoder, &self.frame, self.viewport_px);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        if let Some(state) = callback_resources.get::<Mesh3dWgpuState>() {
            state.paint(render_pass);
        }
    }
}

fn create_rgba_tex(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::BindGroup) {
    let max_dim = device.limits().max_texture_dimension_2d;
    let (w, h, pixels): (u32, u32, std::borrow::Cow<'_, [u8]>) =
        if width > max_dim || height > max_dim {
            let scale = (max_dim as f32 / width as f32).min(max_dim as f32 / height as f32);
            let nw = ((width as f32 * scale).floor() as u32).clamp(1, max_dim);
            let nh = ((height as f32 * scale).floor() as u32).clamp(1, max_dim);
            if let Some(img) = image::RgbaImage::from_raw(width, height, rgba.to_vec()) {
                let resized =
                    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
                (nw, nh, std::borrow::Cow::Owned(resized.into_raw()))
            } else {
                (1, 1, std::borrow::Cow::Borrowed(&[255, 255, 255, 255]))
            }
        } else {
            (width, height, std::borrow::Cow::Borrowed(rgba))
        };

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mesh3d_tex"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * w),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mesh3d_tex_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bg)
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

/// Right-handed perspective projection mapping depth to wgpu's [0, 1] clip range.
fn mat4_perspective_wgpu(fovy: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fovy * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        f / aspect, 0.0, 0.0, 0.0, //
        0.0, f, 0.0, 0.0, //
        0.0, 0.0, far * nf, -1.0, //
        0.0, 0.0, far * near * nf, 0.0,
    ]
}
