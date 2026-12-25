use eframe::egui;
use eframe::egui_wgpu::{self, wgpu, CallbackResources, CallbackTrait, ScreenDescriptor};
use mocari::{
    moc3::Moc3DrawableBlendMode,
    render::common::{draw_order_indices, ClippingPlan, ClippingRect, DrawableInfo, DrawableVertex},
};
use std::collections::HashMap;
use std::sync::Arc;

use crate::renderer::live2d_gl::Live2dFrameSnapshot;

const MASK_TEX_SIZE_STD: u32 = 1024;
const MASK_TEX_SIZE_LARGE: u32 = 2048;

const MASK_WGSL: &str = r#"
struct MaskUniforms {
    mask_mvp: mat4x4<f32>,
    channel_flag: vec4<f32>,
    base_rect: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: MaskUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_sampler: sampler;

struct VsIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) clip_pos: vec4<f32>,
};

@vertex
fn vs_mask(in: VsIn) -> VsOut {
    let clip = u.mask_mvp * vec4<f32>(in.pos, 0.0, 1.0);
    var out: VsOut;
    out.position = clip;
    out.uv = in.uv;
    out.clip_pos = clip;
    return out;
}

@fragment
fn fs_mask(in: VsOut) -> @location(0) vec4<f32> {
    let pos = in.clip_pos.xy / in.clip_pos.w;
    let inside = step(u.base_rect.x, pos.x)
               * step(u.base_rect.y, pos.y)
               * step(pos.x, u.base_rect.z)
               * step(pos.y, u.base_rect.w);
    let a = textureSample(u_tex, u_sampler, in.uv).a * inside;
    return u.channel_flag * a;
}
"#;

const LIVE2D_WGSL: &str = r#"
struct Live2dUniforms {
    mvp: mat4x4<f32>,
    clip_matrix: mat4x4<f32>,
    channel_flag: vec4<f32>,
    mask_uv_rect: vec4<f32>,
    flags: vec4<u32>, // x=use_mask, y=inverted_mask, z=wireframe, w=target_is_srgb
};

@group(0) @binding(0) var<uniform> u: Live2dUniforms;
@group(0) @binding(1) var u_mask_tex: texture_2d<f32>;
@group(0) @binding(2) var u_mask_sampler: sampler;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_sampler: sampler;

fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.04045) {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_ch(rgb.r),
        srgb_to_linear_ch(rgb.g),
        srgb_to_linear_ch(rgb.b),
    );
}

struct VsIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) opacity: f32,
    @location(3) multiply: vec3<f32>,
    @location(4) screen: vec3<f32>,
};

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) opacity: f32,
    @location(2) multiply: vec3<f32>,
    @location(3) screen: vec3<f32>,
    @location(4) clip_pos: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let pos = vec4<f32>(in.pos, 0.0, 1.0);
    var out: VsOut;
    out.position = u.mvp * pos;
    out.uv = in.uv;
    out.opacity = in.opacity;
    out.multiply = in.multiply;
    out.screen = in.screen;
    out.clip_pos = u.clip_matrix * pos;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Sample textures unconditionally in uniform control flow
    let tex = textureSample(u_tex, u_sampler, in.uv);
    let clip_xy = in.clip_pos.xy / in.clip_pos.w;
    let logical_uv = clip_xy * 0.5 + vec2<f32>(0.5, 0.5);
    let sample_uv = vec2<f32>(logical_uv.x, 1.0 - logical_uv.y);
    let mask_sample = textureSample(u_mask_tex, u_mask_sampler, sample_uv);

    if (u.flags.z != 0u) {
        var wcol = vec3<f32>(0.15, 0.85, 0.95);
        if (u.flags.w != 0u) {
            wcol = srgb_to_linear(wcol);
        }
        return vec4<f32>(wcol * 0.55, 0.55);
    }

    var rgb = tex.rgb * in.multiply;
    rgb = rgb + in.screen - rgb * in.screen;
    if (u.flags.w != 0u) {
        rgb = srgb_to_linear(rgb);
    }
    let alpha = tex.a * in.opacity;
    var color = vec4<f32>(rgb * alpha, alpha);

    if (u.flags.x != 0u) {
        let inside = step(u.mask_uv_rect.x, logical_uv.x)
                   * step(u.mask_uv_rect.y, logical_uv.y)
                   * step(logical_uv.x, u.mask_uv_rect.z)
                   * step(logical_uv.y, u.mask_uv_rect.w);
        let masked = dot(mask_sample, u.channel_flag) * inside;
        let mask_val = select(masked, 1.0 - masked, u.flags.y != 0u);
        color = color * mask_val;
    }

    return color;
}
"#;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MaskUniforms {
    mask_mvp: [f32; 16],
    channel_flag: [f32; 4],
    base_rect: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Live2dUniforms {
    mvp: [f32; 16],
    clip_matrix: [f32; 16],
    channel_flag: [f32; 4],
    mask_uv_rect: [f32; 4],
    flags: [u32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PipelineKind {
    Normal,
    Additive,
    Multiplicative,
    Wireframe,
}

struct PreparedDrawCmd {
    pipeline: PipelineKind,
    tex_idx: usize,
    uniform_offset: u32,
    first_index: u32,
    index_count: u32,
    base_vertex: i32,
}

struct MaskDrawCmd {
    tex_idx: usize,
    uniform_offset: u32,
    first_index: u32,
    index_count: u32,
    base_vertex: i32,
}

#[derive(Clone, Copy)]
struct MeshSlice {
    base_vertex: i32,
    first_index: u32,
    index_count: u32,
    wire_first_index: u32,
    wire_index_count: u32,
}

struct GpuTextureEntry {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub struct Live2dWgpuState {
    target_is_srgb: bool,
    uniform_align: usize,
    sampler: wgpu::Sampler,
    tex_bgl: wgpu::BindGroupLayout,
    mask_uniform_bgl: wgpu::BindGroupLayout,
    main_uniform_bgl: wgpu::BindGroupLayout,

    mask_pipeline: wgpu::RenderPipeline,
    pipeline_normal: wgpu::RenderPipeline,
    pipeline_additive: wgpu::RenderPipeline,
    pipeline_multiplicative: wgpu::RenderPipeline,
    pipeline_wireframe: wgpu::RenderPipeline,

    mask_tex_size: u32,
    mask_tex: wgpu::Texture,
    mask_view: wgpu::TextureView,

    white_tex: GpuTextureEntry,
    textures: Vec<GpuTextureEntry>,
    uploaded_generation: u64,

    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    index_buf: wgpu::Buffer,
    index_cap: usize,
    wire_index_buf: wgpu::Buffer,
    wire_index_cap: usize,

    mask_uniform_buf: wgpu::Buffer,
    mask_uniform_cap: usize,
    mask_uniform_bg: wgpu::BindGroup,

    main_uniform_buf: wgpu::Buffer,
    main_uniform_cap: usize,
    main_uniform_bg: wgpu::BindGroup,

    // Per-frame CPU scratch & command list
    vertex_scratch: Vec<u8>,
    mesh_vert_tmp: Vec<u8>,
    index_scratch: Vec<u16>,
    wire_index_scratch: Vec<u16>,
    mask_uniform_scratch: Vec<u8>,
    main_uniform_scratch: Vec<u8>,
    draw_cmds: Vec<PreparedDrawCmd>,
    wire_cmds: Vec<PreparedDrawCmd>,
}

impl Live2dWgpuState {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, target_format: wgpu::TextureFormat) -> Self {
        let target_is_srgb = target_format.is_srgb();
        let uniform_align = (device.limits().min_uniform_buffer_offset_alignment as usize).max(256);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("live2d_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live2d_tex_bgl"),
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

        let mask_uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live2d_mask_u_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<MaskUniforms>() as u64),
                },
                count: None,
            }],
        });

        let main_uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live2d_main_u_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Live2dUniforms>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let mask_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("live2d_mask_shader"),
            source: wgpu::ShaderSource::Wgsl(MASK_WGSL.into()),
        });
        let main_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("live2d_main_shader"),
            source: wgpu::ShaderSource::Wgsl(LIVE2D_WGSL.into()),
        });

        let stride = DrawableVertex::STRIDE as wgpu::BufferAddress;
        let mask_vertex_attrs = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 8,
                shader_location: 1,
            },
        ];
        let main_vertex_attrs = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 8,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32,
                offset: 16,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 20,
                shader_location: 3,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 32,
                shader_location: 4,
            },
        ];

        let mask_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("live2d_mask_pl"),
            bind_group_layouts: &[&mask_uniform_bgl, &tex_bgl],
            push_constant_ranges: &[],
        });

        let mask_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("live2d_mask_pipeline"),
            layout: Some(&mask_pl),
            vertex: wgpu::VertexState {
                module: &mask_shader,
                entry_point: Some("vs_mask"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: stride,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &mask_vertex_attrs,
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &mask_shader,
                entry_point: Some("fs_mask"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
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

        let main_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("live2d_main_pl"),
            bind_group_layouts: &[&main_uniform_bgl, &tex_bgl],
            push_constant_ranges: &[],
        });

        let make_main_pipeline =
            |label: &str, topology: wgpu::PrimitiveTopology, blend: wgpu::BlendState| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&main_pl),
                    vertex: wgpu::VertexState {
                        module: &main_shader,
                        entry_point: Some("vs_main"),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: stride,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &main_vertex_attrs,
                        }],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &main_shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: target_format,
                            blend: Some(blend),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology,
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview: None,
                    cache: None,
                })
            };

        let pipeline_normal = make_main_pipeline(
            "live2d_normal",
            wgpu::PrimitiveTopology::TriangleList,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        );
        let pipeline_additive = make_main_pipeline(
            "live2d_additive",
            wgpu::PrimitiveTopology::TriangleList,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        );
        let pipeline_multiplicative = make_main_pipeline(
            "live2d_multiplicative",
            wgpu::PrimitiveTopology::TriangleList,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Dst,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        );
        let pipeline_wireframe = make_main_pipeline(
            "live2d_wireframe",
            wgpu::PrimitiveTopology::LineList,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        );

        let (mask_tex, mask_view) = create_mask_texture(device, MASK_TEX_SIZE_STD);
        let white_tex = upload_rgba_texture(
            device,
            queue,
            &tex_bgl,
            &sampler,
            "live2d_white",
            1,
            1,
            &[255, 255, 255, 255],
        );

        let vertex_cap = 256 * 1024;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live2d_vbo"),
            size: vertex_cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let index_cap = 128 * 1024;
        let index_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live2d_ibo"),
            size: index_cap as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let wire_index_cap = 128 * 1024;
        let wire_index_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live2d_wire_ibo"),
            size: wire_index_cap as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mask_uniform_cap = uniform_align * 64;
        let mask_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live2d_mask_ubo"),
            size: mask_uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mask_uniform_bg = create_mask_uniform_bg(device, &mask_uniform_bgl, &mask_uniform_buf);

        let main_uniform_cap = uniform_align * 512;
        let main_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live2d_main_ubo"),
            size: main_uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let main_uniform_bg = create_main_uniform_bg(
            device,
            &main_uniform_bgl,
            &main_uniform_buf,
            &mask_view,
            &sampler,
        );

        Self {
            target_is_srgb,
            uniform_align,
            sampler,
            tex_bgl,
            mask_uniform_bgl,
            main_uniform_bgl,
            mask_pipeline,
            pipeline_normal,
            pipeline_additive,
            pipeline_multiplicative,
            pipeline_wireframe,
            mask_tex_size: MASK_TEX_SIZE_STD,
            mask_tex,
            mask_view,
            white_tex,
            textures: Vec::new(),
            uploaded_generation: 0,
            vertex_buf,
            vertex_cap,
            index_buf,
            index_cap,
            wire_index_buf,
            wire_index_cap,
            mask_uniform_buf,
            mask_uniform_cap,
            mask_uniform_bg,
            main_uniform_buf,
            main_uniform_cap,
            main_uniform_bg,
            vertex_scratch: Vec::with_capacity(256 * 1024),
            mesh_vert_tmp: Vec::with_capacity(65536),
            index_scratch: Vec::with_capacity(65536),
            wire_index_scratch: Vec::with_capacity(65536),
            mask_uniform_scratch: Vec::with_capacity(16384),
            main_uniform_scratch: Vec::with_capacity(65536),
            draw_cmds: Vec::with_capacity(512),
            wire_cmds: Vec::with_capacity(512),
        }
    }

    fn ensure_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        snapshot: &Live2dFrameSnapshot,
    ) {
        if self.uploaded_generation == snapshot.texture_generation {
            return;
        }
        self.textures.clear();
        let max_dim = device.limits().max_texture_dimension_2d;
        for (i, t) in snapshot.textures.iter().enumerate() {
            if t.width == 0 || t.height == 0 {
                continue;
            }
            let (w, h, pixels): (u32, u32, std::borrow::Cow<'_, [u8]>) =
                if t.width > max_dim || t.height > max_dim {
                    let scale = (max_dim as f32 / t.width as f32)
                        .min(max_dim as f32 / t.height as f32);
                    let nw = ((t.width as f32 * scale).floor() as u32).clamp(1, max_dim);
                    let nh = ((t.height as f32 * scale).floor() as u32).clamp(1, max_dim);
                    if let Some(img) = image::RgbaImage::from_raw(t.width, t.height, t.rgba.clone()) {
                        let resized = image::imageops::resize(
                            &img,
                            nw,
                            nh,
                            image::imageops::FilterType::Triangle,
                        );
                        (nw, nh, std::borrow::Cow::Owned(resized.into_raw()))
                    } else {
                        continue;
                    }
                } else {
                    (t.width, t.height, std::borrow::Cow::Borrowed(&t.rgba))
                };
            let entry = upload_rgba_texture(
                device,
                queue,
                &self.tex_bgl,
                &self.sampler,
                &format!("live2d_tex_{}", i),
                w,
                h,
                &pixels,
            );
            self.textures.push(entry);
        }
        self.uploaded_generation = snapshot.texture_generation;
    }

    fn tex_index_for(&self, index: i32) -> usize {
        if self.textures.is_empty() {
            return usize::MAX;
        }
        usize::try_from(index)
            .ok()
            .filter(|&i| i < self.textures.len())
            .unwrap_or(0)
    }

    fn tex_bind_group(&self, idx: usize) -> &wgpu::BindGroup {
        self.textures
            .get(idx)
            .map(|e| &e.bind_group)
            .unwrap_or(&self.white_tex.bind_group)
    }

    fn ensure_mask_size(&mut self, device: &wgpu::Device, target_size: u32) {
        if self.mask_tex_size == target_size {
            return;
        }
        let (tex, view) = create_mask_texture(device, target_size);
        self.mask_tex = tex;
        self.mask_view = view;
        self.mask_tex_size = target_size;
        self.main_uniform_bg = create_main_uniform_bg(
            device,
            &self.main_uniform_bgl,
            &self.main_uniform_buf,
            &self.mask_view,
            &self.sampler,
        );
    }

    fn prepare_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        snapshot: &Live2dFrameSnapshot,
    ) {
        self.draw_cmds.clear();
        self.wire_cmds.clear();
        self.ensure_textures(device, queue, snapshot);
        if snapshot.meshes.is_empty() {
            return;
        }

        // 1. Encode all non-empty meshes once into contiguous vertex & index buffers
        self.vertex_scratch.clear();
        self.index_scratch.clear();
        self.wire_index_scratch.clear();

        let mut slices: Vec<Option<MeshSlice>> = vec![None; snapshot.meshes.len()];
        let mut total_verts: i32 = 0;

        for (i, mesh) in snapshot.meshes.iter().enumerate() {
            if mesh.indices().is_empty() || mesh.vertices().is_empty() {
                continue;
            }
            let base_vertex = total_verts;
            let first_index = self.index_scratch.len() as u32;
            self.mesh_vert_tmp.clear();
            mocari::render::common::encode_vertices_from_drawable(mesh, &mut self.mesh_vert_tmp);
            self.vertex_scratch.extend_from_slice(&self.mesh_vert_tmp);
            self.index_scratch.extend_from_slice(mesh.indices());
            let index_count = mesh.indices().len() as u32;

            let wire_first_index = self.wire_index_scratch.len() as u32;
            let mut wire_index_count = 0u32;
            if snapshot.wireframe {
                for tri in mesh.indices().chunks_exact(3) {
                    self.wire_index_scratch.extend_from_slice(&[
                        tri[0], tri[1], tri[1], tri[2], tri[2], tri[0],
                    ]);
                    wire_index_count += 6;
                }
            }

            total_verts += mesh.vertices().len() as i32;
            slices[i] = Some(MeshSlice {
                base_vertex,
                first_index,
                index_count,
                wire_first_index,
                wire_index_count,
            });
        }

        if self.vertex_scratch.is_empty() || self.index_scratch.is_empty() {
            return;
        }

        // Upload vertex buffer
        if self.vertex_scratch.len() > self.vertex_cap {
            self.vertex_cap = self.vertex_scratch.len().next_power_of_two();
            self.vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live2d_vbo"),
                size: self.vertex_cap as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.vertex_buf, 0, &self.vertex_scratch);

        // Upload triangle index buffer (pad to 4-byte multiple for COPY_BUFFER_ALIGNMENT)
        if self.index_scratch.len() % 2 != 0 {
            self.index_scratch.push(0);
        }
        let idx_bytes: &[u8] = bytemuck::cast_slice(&self.index_scratch);
        if idx_bytes.len() > self.index_cap {
            self.index_cap = idx_bytes.len().next_power_of_two();
            self.index_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live2d_ibo"),
                size: self.index_cap as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.index_buf, 0, idx_bytes);

        if snapshot.wireframe && !self.wire_index_scratch.is_empty() {
            if self.wire_index_scratch.len() % 2 != 0 {
                self.wire_index_scratch.push(0);
            }
            let wire_bytes: &[u8] = bytemuck::cast_slice(&self.wire_index_scratch);
            if wire_bytes.len() > self.wire_index_cap {
                self.wire_index_cap = wire_bytes.len().next_power_of_two();
                self.wire_index_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("live2d_wire_ibo"),
                    size: self.wire_index_cap as u64,
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            queue.write_buffer(&self.wire_index_buf, 0, wire_bytes);
        }

        // 2. Build clipping plan & mask atlas layout (handles both <=36 and >36 contexts in 1 pass!)
        let drawable_infos: Vec<DrawableInfo> = snapshot
            .meshes
            .iter()
            .map(DrawableInfo::from_mesh)
            .collect();
        let order = draw_order_indices(&drawable_infos);

        let mut plan = ClippingPlan::from_drawables(&drawable_infos);
        let single_tex_ok = plan.prepare_single_texture_masks(&drawable_infos).is_ok();

        let num_contexts = plan.contexts().len();
        let desired_mask_size = if single_tex_ok || num_contexts <= 36 {
            MASK_TEX_SIZE_STD
        } else {
            MASK_TEX_SIZE_LARGE
        };
        self.ensure_mask_size(device, desired_mask_size);

        // Per-context resolved (clip_matrix, channel_flag, mask_uv_rect, inverted)
        struct ResolvedContext {
            clip_mat: [f32; 16],
            chan_flag: [f32; 4],
            uv_rect: [f32; 4],
            inverted: u32,
        }

        let mut resolved_contexts: Vec<Option<ResolvedContext>> = Vec::with_capacity(num_contexts);
        let mut drawable_to_ctx: HashMap<usize, usize> = HashMap::new();
        self.mask_uniform_scratch.clear();
        let mut mask_cmds: Vec<MaskDrawCmd> = Vec::new();

        let grid_n = if !single_tex_ok && num_contexts > 0 {
            let tiles = (num_contexts + 3) / 4;
            (tiles as f32).sqrt().ceil().max(1.0) as usize
        } else {
            1
        };

        for (cidx, ctx) in plan.contexts().iter().enumerate() {
            for &didx in ctx.drawable_indices() {
                drawable_to_ctx.insert(didx, cidx);
            }

            let inverted = u32::from(ctx.inverted());
            let resolved = if single_tex_ok {
                if let (Some(layout), Some(m)) = (ctx.layout(), ctx.matrix_for_mask()) {
                    let b = layout.bounds();
                    Some(ResolvedContext {
                        clip_mat: *m.as_slice(),
                        chan_flag: layout.channel_flag(),
                        uv_rect: [b.x(), b.y(), b.x() + b.width(), b.y() + b.height()],
                        inverted,
                    })
                } else {
                    None
                }
            } else {
                compute_dynamic_mask_matrix(ctx.drawable_indices(), &drawable_infos).map(|base| {
                    let tile_idx = cidx / 4;
                    let ch = cidx % 4;
                    let tx_cell = tile_idx % grid_n;
                    let ty_cell = tile_idx / grid_n;
                    let tw = 1.0 / grid_n as f32;
                    let th = 1.0 / grid_n as f32;
                    let bx = tx_cell as f32 * tw;
                    let by = ty_cell as f32 * th;
                    let ndc_x0 = bx * 2.0 - 1.0;
                    let ndc_y0 = by * 2.0 - 1.0;

                    let mut mat = base;
                    mat[0] *= tw;
                    mat[5] *= th;
                    mat[12] = base[12] * tw + (ndc_x0 + tw);
                    mat[13] = base[13] * th + (ndc_y0 + th);

                    let mut chan_flag = [0.0f32; 4];
                    chan_flag[ch] = 1.0;
                    ResolvedContext {
                        clip_mat: mat,
                        chan_flag,
                        uv_rect: [bx, by, bx + tw, by + th],
                        inverted,
                    }
                })
            };

            if let Some(ref rc) = resolved {
                let ndc_rect = [
                    rc.uv_rect[0] * 2.0 - 1.0,
                    rc.uv_rect[1] * 2.0 - 1.0,
                    rc.uv_rect[2] * 2.0 - 1.0,
                    rc.uv_rect[3] * 2.0 - 1.0,
                ];
                let uniform_offset = push_aligned_uniform(
                    &mut self.mask_uniform_scratch,
                    self.uniform_align,
                    &MaskUniforms {
                        mask_mvp: rc.clip_mat,
                        channel_flag: rc.chan_flag,
                        base_rect: ndc_rect,
                    },
                );

                for &midx in ctx.masks() {
                    let Ok(idx) = usize::try_from(midx) else {
                        continue;
                    };
                    let Some(ref sl) = slices.get(idx).and_then(|s| s.as_ref()) else {
                        continue;
                    };
                    let tex_idx = self.tex_index_for(snapshot.meshes[idx].texture_index());
                    mask_cmds.push(MaskDrawCmd {
                        tex_idx,
                        uniform_offset,
                        first_index: sl.first_index,
                        index_count: sl.index_count,
                        base_vertex: sl.base_vertex,
                    });
                }
            }
            resolved_contexts.push(resolved);
        }

        // PASS 1 (offscreen): render clipping masks into self.mask_view
        if !mask_cmds.is_empty() {
            if self.mask_uniform_scratch.len() > self.mask_uniform_cap {
                self.mask_uniform_cap = self.mask_uniform_scratch.len().next_power_of_two();
                self.mask_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("live2d_mask_ubo"),
                    size: self.mask_uniform_cap as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.mask_uniform_bg =
                    create_mask_uniform_bg(device, &self.mask_uniform_bgl, &self.mask_uniform_buf);
            }
            queue.write_buffer(&self.mask_uniform_buf, 0, &self.mask_uniform_scratch);

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("live2d_mask_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.mask_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.mask_pipeline);
            pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
            pass.set_index_buffer(self.index_buf.slice(..), wgpu::IndexFormat::Uint16);

            let mut last_tex: Option<usize> = None;
            for cmd in &mask_cmds {
                pass.set_bind_group(0, &self.mask_uniform_bg, &[cmd.uniform_offset]);
                if last_tex != Some(cmd.tex_idx) {
                    pass.set_bind_group(1, self.tex_bind_group(cmd.tex_idx), &[]);
                    last_tex = Some(cmd.tex_idx);
                }
                pass.draw_indexed(
                    cmd.first_index..(cmd.first_index + cmd.index_count),
                    cmd.base_vertex,
                    0..1,
                );
            }
        }

        // 3. Prepare PASS 2 draw commands & uniforms for egui's active RenderPass
        self.main_uniform_scratch.clear();
        let srgb_flag = u32::from(self.target_is_srgb);

        for &didx in &order {
            if let Some(ref allow) = snapshot.solo_drawables {
                if !allow.contains(&didx) {
                    continue;
                }
            }
            let mesh = &snapshot.meshes[didx];
            if mesh.opacity() <= 0.001 {
                continue;
            }
            let Some(ref sl) = slices[didx] else {
                continue;
            };

            let (use_mask, inverted, clip_mat, chan_flag, uv_rect) =
                if let Some(&cidx) = drawable_to_ctx.get(&didx) {
                    if let Some(Some(ref rc)) = resolved_contexts.get(cidx) {
                        (1u32, rc.inverted, rc.clip_mat, rc.chan_flag, rc.uv_rect)
                    } else {
                        (0u32, 0u32, identity_mat4(), [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 1.0])
                    }
                } else {
                    (0u32, 0u32, identity_mat4(), [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 1.0])
                };

            let uniform_offset = push_aligned_uniform(
                &mut self.main_uniform_scratch,
                self.uniform_align,
                &Live2dUniforms {
                    mvp: snapshot.mvp,
                    clip_matrix: clip_mat,
                    channel_flag: chan_flag,
                    mask_uv_rect: uv_rect,
                    flags: [use_mask, inverted, 0, srgb_flag],
                },
            );

            let pipeline = match mesh.blend_mode() {
                Moc3DrawableBlendMode::Normal => PipelineKind::Normal,
                Moc3DrawableBlendMode::Additive => PipelineKind::Additive,
                Moc3DrawableBlendMode::Multiplicative => PipelineKind::Multiplicative,
            };

            self.draw_cmds.push(PreparedDrawCmd {
                pipeline,
                tex_idx: self.tex_index_for(mesh.texture_index()),
                uniform_offset,
                first_index: sl.first_index,
                index_count: sl.index_count,
                base_vertex: sl.base_vertex,
            });
        }

        if snapshot.wireframe {
            let wire_uniform_offset = push_aligned_uniform(
                &mut self.main_uniform_scratch,
                self.uniform_align,
                &Live2dUniforms {
                    mvp: snapshot.mvp,
                    clip_matrix: identity_mat4(),
                    channel_flag: [1.0, 0.0, 0.0, 0.0],
                    mask_uv_rect: [0.0, 0.0, 1.0, 1.0],
                    flags: [0, 0, 1, srgb_flag],
                },
            );
            for &didx in &order {
                if let Some(ref allow) = snapshot.solo_drawables {
                    if !allow.contains(&didx) {
                        continue;
                    }
                }
                let mesh = &snapshot.meshes[didx];
                if mesh.opacity() <= 0.01 {
                    continue;
                }
                let Some(ref sl) = slices[didx] else {
                    continue;
                };
                if sl.wire_index_count == 0 {
                    continue;
                }
                self.wire_cmds.push(PreparedDrawCmd {
                    pipeline: PipelineKind::Wireframe,
                    tex_idx: usize::MAX,
                    uniform_offset: wire_uniform_offset,
                    first_index: sl.wire_first_index,
                    index_count: sl.wire_index_count,
                    base_vertex: sl.base_vertex,
                });
            }
        }

        if !self.main_uniform_scratch.is_empty() {
            if self.main_uniform_scratch.len() > self.main_uniform_cap {
                self.main_uniform_cap = self.main_uniform_scratch.len().next_power_of_two();
                self.main_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("live2d_main_ubo"),
                    size: self.main_uniform_cap as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.main_uniform_bg = create_main_uniform_bg(
                    device,
                    &self.main_uniform_bgl,
                    &self.main_uniform_buf,
                    &self.mask_view,
                    &self.sampler,
                );
            }
            queue.write_buffer(&self.main_uniform_buf, 0, &self.main_uniform_scratch);
        }
    }

    fn paint(&self, render_pass: &mut wgpu::RenderPass<'static>) {
        if self.draw_cmds.is_empty() && self.wire_cmds.is_empty() {
            return;
        }

        render_pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
        if !self.draw_cmds.is_empty() {
            render_pass.set_index_buffer(self.index_buf.slice(..), wgpu::IndexFormat::Uint16);
            let mut last_pipe: Option<PipelineKind> = None;
            let mut last_tex: Option<usize> = None;

            for cmd in &self.draw_cmds {
                if last_pipe != Some(cmd.pipeline) {
                    let pipe = match cmd.pipeline {
                        PipelineKind::Normal => &self.pipeline_normal,
                        PipelineKind::Additive => &self.pipeline_additive,
                        PipelineKind::Multiplicative => &self.pipeline_multiplicative,
                        PipelineKind::Wireframe => &self.pipeline_wireframe,
                    };
                    render_pass.set_pipeline(pipe);
                    last_pipe = Some(cmd.pipeline);
                }
                render_pass.set_bind_group(0, &self.main_uniform_bg, &[cmd.uniform_offset]);
                if last_tex != Some(cmd.tex_idx) {
                    render_pass.set_bind_group(1, self.tex_bind_group(cmd.tex_idx), &[]);
                    last_tex = Some(cmd.tex_idx);
                }
                render_pass.draw_indexed(
                    cmd.first_index..(cmd.first_index + cmd.index_count),
                    cmd.base_vertex,
                    0..1,
                );
            }
        }

        if !self.wire_cmds.is_empty() {
            render_pass.set_pipeline(&self.pipeline_wireframe);
            render_pass.set_index_buffer(self.wire_index_buf.slice(..), wgpu::IndexFormat::Uint16);
            render_pass.set_bind_group(1, &self.white_tex.bind_group, &[]);
            for cmd in &self.wire_cmds {
                render_pass.set_bind_group(0, &self.main_uniform_bg, &[cmd.uniform_offset]);
                render_pass.draw_indexed(
                    cmd.first_index..(cmd.first_index + cmd.index_count),
                    cmd.base_vertex,
                    0..1,
                );
            }
        }
    }
}

/// Stored in `CallbackResources` at startup so pipelines compile lazily on first use
/// instead of blocking GUI startup for ~1.3s compiling DX12 PSOs before Frame 1.
#[derive(Clone, Copy)]
pub struct WgpuTargetFormat(pub wgpu::TextureFormat);

pub struct Live2dWgpuCallback {
    snapshot: Arc<Live2dFrameSnapshot>,
}

impl Live2dWgpuCallback {
    pub fn new_paint_callback(rect: egui::Rect, snapshot: Arc<Live2dFrameSnapshot>) -> egui::PaintCallback {
        egui_wgpu::Callback::new_paint_callback(rect, Self { snapshot })
    }
}

impl CallbackTrait for Live2dWgpuCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if !callback_resources.contains::<Live2dWgpuState>() {
            if let Some(&WgpuTargetFormat(fmt)) = callback_resources.get::<WgpuTargetFormat>() {
                callback_resources.insert(Live2dWgpuState::new(device, queue, fmt));
            }
        }
        if let Some(state) = callback_resources.get_mut::<Live2dWgpuState>() {
            state.prepare_frame(device, queue, egui_encoder, &self.snapshot);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        if let Some(state) = callback_resources.get::<Live2dWgpuState>() {
            state.paint(render_pass);
        }
    }
}

fn push_aligned_uniform<T: bytemuck::Pod>(buf: &mut Vec<u8>, align: usize, val: &T) -> u32 {
    let offset = buf.len() as u32;
    let bytes = bytemuck::bytes_of(val);
    buf.extend_from_slice(bytes);
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
    offset
}

fn create_mask_texture(device: &wgpu::Device, size: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live2d_mask_tex"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn create_mask_uniform_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live2d_mask_u_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: 0,
                size: wgpu::BufferSize::new(std::mem::size_of::<MaskUniforms>() as u64),
            }),
        }],
    })
}

fn create_main_uniform_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
    mask_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live2d_main_u_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<Live2dUniforms>() as u64),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(mask_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

#[allow(clippy::too_many_arguments)]
fn upload_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    label: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> GpuTextureEntry {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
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
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * width),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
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
    GpuTextureEntry {
        _texture: texture,
        bind_group,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::mesh_wgpu::Mesh3dWgpuState;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

    fn block_on<F: Future>(mut fut: F) -> F::Output {
        fn clone(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        fn noop(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = unsafe { Pin::new_unchecked(&mut fut) };
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn wgpu_dx12_or_primary_creates_live2d_and_mesh3d_pipelines() {
        let backends = if cfg!(target_os = "windows") {
            wgpu::Backends::DX12
        } else {
            wgpu::Backends::PRIMARY
        };
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .or_else(|| {
            block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::None,
                compatible_surface: None,
                force_fallback_adapter: true,
            }))
        })
        .expect("No wgpu adapter available for configured backend");

        let info = adapter.get_info();
        eprintln!(
            "Selected test adapter: {} ({:?}, {:?})",
            info.name, info.backend, info.device_type
        );

        let (device, queue) = block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("wgpu_pipeline_test_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        ))
        .expect("Failed to create wgpu device");

        let _l2d = Live2dWgpuState::new(&device, &queue, wgpu::TextureFormat::Bgra8Unorm);
        let _mesh = Mesh3dWgpuState::new(&device, &queue, wgpu::TextureFormat::Bgra8Unorm);
        let _l2d_srgb = Live2dWgpuState::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);
        let _mesh_srgb = Mesh3dWgpuState::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);
    }
}
