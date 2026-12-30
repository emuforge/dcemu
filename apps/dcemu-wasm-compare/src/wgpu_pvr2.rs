//! Native headless `wgpu` runner executing the literal WGSL shaders from
//! `apps/dcemu-wasm/dcemu-gpu.mjs` against `"PVR2"` binary command packets.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;

use dc_pvr_packet::{
    PASS_BG_QUAD, PASS_OPAQUE, PASS_OPAQUE_TWO_VOL, PASS_PUNCH_THROUGH, PASS_TRANSLUCENT,
    PVR2_DRAW_OP_BYTES, PVR2_FLAG_AUTOSORT, PVR2_FLAG_FXAA, PVR2_FLAG_HAS_2D_FRAME,
    PVR2_FLAG_HAS_3D, PVR2_FLAG_HAS_BG_QUAD, PVR2_FLAG_HAS_MODVOLS, PVR2_FLAG_PER_PIXEL_OIT,
    PVR2_FLAG_RESET_TEX_CACHE, PVR2_FLAG_SIMPLE_SHADOW, PVR2_FOG_TABLE_BYTES, PVR2_FORMAT,
    PVR2_HEADER_BYTES, PVR2_MOD_OP_BYTES, PVR2_VERTEX_BYTES,
};
use forge_wasm_compare::extract_js_template;

const MAX_TEX_SLOTS: usize = 1024;
const UNIFORM_STRIDE: usize = 256;

pub struct TexUpload<'a> {
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

#[allow(dead_code)]
pub struct ParsedPvr2<'a> {
    pub flags: u32,
    pub has_3d: bool,
    pub has_2d: bool,
    pub reset_tex_cache: bool,
    pub fxaa: bool,
    pub has_bg_quad: bool,
    pub has_modvols: bool,
    pub per_pixel_oit: bool,
    pub autosort: bool,
    pub simple_shadow: bool,
    pub base_w: u32,
    pub base_h: u32,
    pub scaled_w: u32,
    pub scaled_h: u32,
    pub scale: u32,
    pub clear_color: [f32; 4],
    pub fog_density: f32,
    pub pt_alpha_ref: f32,
    pub shadow_scale: f32,
    pub anisotropy: u32,
    pub fog_col_ram: [f32; 3],
    pub bg_depth_ndc: f32,
    pub fog_col_vert: [f32; 3],
    pub eff_scale_x: f32,
    pub fog_clamp_min: [f32; 4],
    pub fog_clamp_max: [f32; 4],
    pub scissor_x: u32,
    pub scissor_y: u32,
    pub scissor_w: u32,
    pub scissor_h: u32,
    pub fog_table: &'a [u8],
    pub fb2d_w: u32,
    pub fb2d_h: u32,
    pub fb2d_rgba: &'a [u8],
    pub tex_uploads: Vec<TexUpload<'a>>,
    pub vert_count: u32,
    pub verts: &'a [u8],
    pub index_count: u32,
    pub indices: &'a [u8],
    pub mod_vert_count: u32,
    pub mod_verts: &'a [u8],
    pub draw_op_count: u32,
    pub draw_ops: Vec<u32>,
    pub mod_op_count: u32,
    pub mod_ops: Vec<u32>,
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn rd_f32(b: &[u8], off: usize) -> f32 {
    f32::from_bits(rd_u32(b, off))
}

pub fn parse_pvr2(bytes: &[u8]) -> Result<ParsedPvr2<'_>, String> {
    if bytes.len() < PVR2_HEADER_BYTES + PVR2_FOG_TABLE_BYTES {
        return Err(format!("PVR2 packet too short ({} bytes)", bytes.len()));
    }
    if bytes[0..4] != PVR2_FORMAT {
        return Err("bad PVR2 magic".into());
    }
    let flags = rd_u32(bytes, 8);
    let base_w = rd_u32(bytes, 12).max(1);
    let base_h = rd_u32(bytes, 16).max(1);
    let scaled_w = rd_u32(bytes, 20).max(1);
    let scaled_h = rd_u32(bytes, 24).max(1);
    let scale = rd_u32(bytes, 28).clamp(1, 8);
    let clear_color = [rd_f32(bytes, 32), rd_f32(bytes, 36), rd_f32(bytes, 40), rd_f32(bytes, 44)];
    let fog_density = rd_f32(bytes, 48);
    let pt_alpha_ref = rd_f32(bytes, 52);
    let shadow_scale = rd_f32(bytes, 56);
    let anisotropy = rd_u32(bytes, 60).clamp(1, 16);
    let fog_col_ram = [rd_f32(bytes, 64), rd_f32(bytes, 68), rd_f32(bytes, 72)];
    let bg_depth_ndc = rd_f32(bytes, 76);
    let fog_col_vert = [rd_f32(bytes, 80), rd_f32(bytes, 84), rd_f32(bytes, 88)];
    let eff_scale_x = {
        let v = rd_f32(bytes, 92);
        if v > 0.0 { v } else { scale as f32 }
    };
    let fog_clamp_min =
        [rd_f32(bytes, 96), rd_f32(bytes, 100), rd_f32(bytes, 104), rd_f32(bytes, 108)];
    let fog_clamp_max =
        [rd_f32(bytes, 112), rd_f32(bytes, 116), rd_f32(bytes, 120), rd_f32(bytes, 124)];
    let tex_upload_count = rd_u32(bytes, 128);
    let vert_count = rd_u32(bytes, 132);
    let index_count = rd_u32(bytes, 136);
    let mod_vert_count = rd_u32(bytes, 140);
    let draw_op_count = rd_u32(bytes, 144);
    let mod_op_count = rd_u32(bytes, 148);
    let word38 = rd_u32(bytes, 152);
    let word39 = rd_u32(bytes, 156);

    let mut off = PVR2_HEADER_BYTES;
    let fog_table = &bytes[off..off + PVR2_FOG_TABLE_BYTES];
    off += PVR2_FOG_TABLE_BYTES;

    let has_2d = (flags & PVR2_FLAG_HAS_2D_FRAME) != 0;
    let has_3d = (flags & PVR2_FLAG_HAS_3D) != 0;

    let mut fb2d_w = 0;
    let mut fb2d_h = 0;
    let mut fb2d_rgba: &[u8] = &[];
    let mut scissor_x = 0;
    let mut scissor_y = 0;
    let mut scissor_w = scaled_w;
    let mut scissor_h = scaled_h;
    let mut tex_uploads = Vec::new();
    let mut verts: &[u8] = &[];
    let mut indices: &[u8] = &[];
    let mut mod_verts: &[u8] = &[];
    let mut draw_ops = Vec::new();
    let mut mod_ops = Vec::new();

    if has_2d {
        fb2d_w = word38.max(1);
        fb2d_h = word39.max(1);
        let len = (fb2d_w as usize) * (fb2d_h as usize) * 4;
        fb2d_rgba = &bytes[off..off + len];
    } else if has_3d {
        scissor_x = word38 & 0xFFFF;
        scissor_y = word38 >> 16;
        scissor_w = (word39 & 0xFFFF).max(1);
        scissor_h = (word39 >> 16).max(1);
        tex_uploads.reserve(tex_upload_count as usize);
        for _ in 0..tex_upload_count {
            let slot = rd_u32(bytes, off);
            let width = rd_u32(bytes, off + 4);
            let height = rd_u32(bytes, off + 8);
            let byte_len = rd_u32(bytes, off + 12) as usize;
            off += 16;
            let rgba = &bytes[off..off + byte_len];
            off += byte_len;
            tex_uploads.push(TexUpload { slot, width, height, rgba });
        }
        let vb = vert_count as usize * PVR2_VERTEX_BYTES;
        verts = &bytes[off..off + vb];
        off += vb;
        let ib = index_count as usize * 4;
        indices = &bytes[off..off + ib];
        off += ib;
        let mvb = mod_vert_count as usize * 12;
        mod_verts = &bytes[off..off + mvb];
        off += mvb;
        let dob = draw_op_count as usize * PVR2_DRAW_OP_BYTES;
        draw_ops = bytes[off..off + dob]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        off += dob;
        let mob = mod_op_count as usize * PVR2_MOD_OP_BYTES;
        mod_ops = bytes[off..off + mob]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
    }

    Ok(ParsedPvr2 {
        flags,
        has_3d,
        has_2d,
        reset_tex_cache: (flags & PVR2_FLAG_RESET_TEX_CACHE) != 0,
        fxaa: (flags & PVR2_FLAG_FXAA) != 0,
        has_bg_quad: (flags & PVR2_FLAG_HAS_BG_QUAD) != 0,
        has_modvols: (flags & PVR2_FLAG_HAS_MODVOLS) != 0,
        per_pixel_oit: (flags & PVR2_FLAG_PER_PIXEL_OIT) != 0,
        autosort: (flags & PVR2_FLAG_AUTOSORT) != 0,
        simple_shadow: (flags & PVR2_FLAG_SIMPLE_SHADOW) != 0,
        base_w,
        base_h,
        scaled_w,
        scaled_h,
        scale,
        clear_color,
        fog_density,
        pt_alpha_ref,
        shadow_scale,
        anisotropy,
        fog_col_ram,
        bg_depth_ndc,
        fog_col_vert,
        eff_scale_x,
        fog_clamp_min,
        fog_clamp_max,
        scissor_x,
        scissor_y,
        scissor_w,
        scissor_h,
        fog_table,
        fb2d_w,
        fb2d_h,
        fb2d_rgba,
        tex_uploads,
        vert_count,
        verts,
        index_count,
        indices,
        mod_vert_count,
        mod_verts,
        draw_op_count,
        draw_ops,
        mod_op_count,
        mod_ops,
    })
}

struct TexSlot {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    bg_near: wgpu::BindGroup,
    bg_lin: wgpu::BindGroup,
}

pub struct WgpuPvr2Runner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pvr_mod: wgpu::ShaderModule,
    oit_cap_mod: wgpu::ShaderModule,
    modvol_mod: wgpu::ShaderModule,
    fog_buf: wgpu::Buffer,
    draw_uniform_buf: wgpu::Buffer,
    draw_uniform_cap: usize,
    draw_uniform_cpu: Vec<u8>,
    vtx_buf: wgpu::Buffer,
    vtx_cap: usize,
    idx_buf: wgpu::Buffer,
    idx_cap: usize,
    mod_vtx_buf: wgpu::Buffer,
    mod_vtx_cap: usize,
    oit_clear_uniform: wgpu::Buffer,
    oit_res_uniform: wgpu::Buffer,
    fxaa_uniform: wgpu::Buffer,
    samp_near: wgpu::Sampler,
    samp_lin: wgpu::Sampler,
    anisotropy: u32,
    bgl_tex_fog: wgpu::BindGroupLayout,
    bgl_dyn_params: wgpu::BindGroupLayout,
    bgl_oit_cap: wgpu::BindGroupLayout,
    pl_pvr: wgpu::PipelineLayout,
    pl_oit_cap: wgpu::PipelineLayout,
    pl_modvol: wgpu::PipelineLayout,
    bg_dyn_params: wgpu::BindGroup,
    oit_clear_pipe: wgpu::ComputePipeline,
    oit_res_pipe: wgpu::ComputePipeline,
    fxaa_pipe: wgpu::ComputePipeline,
    mod_inc_pipe: wgpu::RenderPipeline,
    mod_exc_pipe: wgpu::RenderPipeline,
    cheap_shadow_pipe: wgpu::RenderPipeline,
    pvr_pipes: HashMap<u32, wgpu::RenderPipeline>,
    oit_cap_pipes: HashMap<u32, wgpu::RenderPipeline>,
    mod_parity_pipes: HashMap<u32, wgpu::RenderPipeline>,
    mod_direct_pipes: HashMap<u32, wgpu::RenderPipeline>,
    _dummy_tex: wgpu::Texture,
    dummy_bg: wgpu::BindGroup,
    tex_slots: Vec<Option<TexSlot>>,
    depth_format: wgpu::TextureFormat,
    target_w: u32,
    target_h: u32,
    color_tex: Option<wgpu::Texture>,
    color_view: Option<wgpu::TextureView>,
    depth_tex: Option<wgpu::Texture>,
    depth_view: Option<wgpu::TextureView>,
    oit_out_tex: Option<wgpu::Texture>,
    oit_out_view: Option<wgpu::TextureView>,
    fxaa_tex: Option<wgpu::Texture>,
    fxaa_view: Option<wgpu::TextureView>,
    oit_ctr_buf: Option<wgpu::Buffer>,
    oit_heads_buf: Option<wgpu::Buffer>,
    oit_nodes_buf: Option<wgpu::Buffer>,
    oit_max_nodes: u32,
    bg_oit_cap: Option<wgpu::BindGroup>,
    bg_oit_clear: Option<wgpu::BindGroup>,
    bg_oit_res: Option<wgpu::BindGroup>,
    bg_fxaa_color: Option<wgpu::BindGroup>,
    bg_fxaa_oit: Option<wgpu::BindGroup>,
    readback_buf: Option<wgpu::Buffer>,
    readback_cap: usize,
}

fn map_depth_compare(mode: u32) -> wgpu::CompareFunction {
    match mode & 7 {
        0 => wgpu::CompareFunction::Never,
        1 => wgpu::CompareFunction::Less,
        2 => wgpu::CompareFunction::Equal,
        3 => wgpu::CompareFunction::LessEqual,
        4 => wgpu::CompareFunction::Greater,
        5 => wgpu::CompareFunction::NotEqual,
        6 => wgpu::CompareFunction::GreaterEqual,
        _ => wgpu::CompareFunction::Always,
    }
}

fn map_cull(mode: u32) -> Option<wgpu::Face> {
    match mode & 3 {
        2 => Some(wgpu::Face::Back),
        3 => Some(wgpu::Face::Front),
        _ => None,
    }
}

fn map_blend_factor(factor: u32, is_src: bool) -> wgpu::BlendFactor {
    match factor & 7 {
        0 => wgpu::BlendFactor::Zero,
        1 => wgpu::BlendFactor::One,
        2 => {
            if is_src {
                wgpu::BlendFactor::Dst
            } else {
                wgpu::BlendFactor::Src
            }
        }
        3 => {
            if is_src {
                wgpu::BlendFactor::OneMinusDst
            } else {
                wgpu::BlendFactor::OneMinusSrc
            }
        }
        4 => wgpu::BlendFactor::SrcAlpha,
        5 => wgpu::BlendFactor::OneMinusSrcAlpha,
        6 => wgpu::BlendFactor::DstAlpha,
        _ => wgpu::BlendFactor::OneMinusDstAlpha,
    }
}

fn pvr_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 16,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 32,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 48,
            shader_location: 3,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 64,
            shader_location: 4,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 80,
            shader_location: 5,
        },
    ];
    wgpu::VertexBufferLayout {
        array_stride: PVR2_VERTEX_BYTES as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

impl WgpuPvr2Runner {
    pub fn new(mjs_path: &Path, gpu_filter: Option<&str>, force_d24: bool) -> Result<Self, String> {
        let js = std::fs::read_to_string(mjs_path)
            .map_err(|e| format!("read {}: {e}", mjs_path.display()))?;
        let common = extract_js_template(&js, "const WGSL_COMMON_TYPES = /* wgsl */ `")?;
        let pvr_src = extract_js_template(&js, "const WGSL_PVR_SHADER = /* wgsl */ `")?
            .replace("${WGSL_COMMON_TYPES}", &common);
        let oit_cap_src = extract_js_template(&js, "const WGSL_OIT_CAPTURE = /* wgsl */ `")?
            .replace("${WGSL_COMMON_TYPES}", &common);
        let oit_clr_src = extract_js_template(&js, "const WGSL_OIT_CLEAR = /* wgsl */ `")?;
        let oit_res_src = extract_js_template(&js, "const WGSL_OIT_RESOLVE = /* wgsl */ `")?;
        let modvol_src = extract_js_template(&js, "const WGSL_MODVOL = /* wgsl */ `")?;
        let fxaa_src = extract_js_template(&js, "const WGSL_FXAA = /* wgsl */ `")?;

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = if let Some(filter) = gpu_filter {
            let low = filter.to_ascii_lowercase();
            instance
                .enumerate_adapters(wgpu::Backends::all())
                .into_iter()
                .find(|a| a.get_info().name.to_ascii_lowercase().contains(&low))
                .ok_or_else(|| format!("no adapter matching `{filter}`"))?
        } else {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            }))
            .map_err(|e| format!("wgpu request_adapter failed: {e}"))?
        };
        let info = adapter.get_info();
        eprintln!("dcemu-wasm-compare: wgpu adapter = {} ({:?})", info.name, info.backend);

        let has_d32s8 =
            !force_d24 && adapter.features().contains(wgpu::Features::DEPTH32FLOAT_STENCIL8);
        let depth_format = if has_d32s8 {
            wgpu::TextureFormat::Depth32FloatStencil8
        } else {
            wgpu::TextureFormat::Depth24PlusStencil8
        };
        eprintln!("dcemu-wasm-compare: depth_format = {depth_format:?}");
        let required_features =
            if has_d32s8 { wgpu::Features::DEPTH32FLOAT_STENCIL8 } else { wgpu::Features::empty() };
        let adapter_limits = adapter.limits();
        let required_limits = wgpu::Limits {
            max_storage_buffer_binding_size: adapter_limits
                .max_storage_buffer_binding_size
                .min(256 * 1024 * 1024),
            max_buffer_size: adapter_limits.max_buffer_size.min(256 * 1024 * 1024),
            ..wgpu::Limits::default()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("dcemu-wasm-compare"),
            required_features,
            required_limits,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("wgpu request_device failed: {e}"))?;

        let pvr_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pvr"),
            source: wgpu::ShaderSource::Wgsl(pvr_src.into()),
        });
        let oit_cap_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oit_cap"),
            source: wgpu::ShaderSource::Wgsl(oit_cap_src.into()),
        });
        let oit_clr_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oit_clr"),
            source: wgpu::ShaderSource::Wgsl(oit_clr_src.into()),
        });
        let oit_res_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oit_res"),
            source: wgpu::ShaderSource::Wgsl(oit_res_src.into()),
        });
        let modvol_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("modvol"),
            source: wgpu::ShaderSource::Wgsl(modvol_src.into()),
        });
        let fxaa_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fxaa"),
            source: wgpu::ShaderSource::Wgsl(fxaa_src.into()),
        });

        let fog_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fog"),
            size: PVR2_FOG_TABLE_BYTES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let draw_uniform_cap = 64 * UNIFORM_STRIDE;
        let draw_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("draw_uniform"),
            size: draw_uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vtx_cap = 65536;
        let vtx_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vtx"),
            size: vtx_cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let idx_cap = 65536;
        let idx_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("idx"),
            size: idx_cap as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mod_vtx_cap = 16384;
        let mod_vtx_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mod_vtx"),
            size: mod_vtx_cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let oit_clear_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oit_clr_u"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let oit_res_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oit_res_u"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let fxaa_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fxaa_u"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let samp_near = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let samp_lin = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            anisotropy_clamp: 1,
            ..Default::default()
        });

        let bgl_tex_fog = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl_tex_fog"),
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
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let bgl_dyn_params = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl_dyn"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(96),
                },
                count: None,
            }],
        });
        let bgl_oit_cap = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl_oit_cap"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pl_pvr = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pl_pvr"),
            bind_group_layouts: &[&bgl_tex_fog, &bgl_dyn_params],
            push_constant_ranges: &[],
        });
        let pl_oit_cap = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pl_oit_cap"),
            bind_group_layouts: &[&bgl_tex_fog, &bgl_dyn_params, &bgl_oit_cap],
            push_constant_ranges: &[],
        });
        let pl_modvol = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pl_modvol"),
            bind_group_layouts: &[&bgl_dyn_params],
            push_constant_ranges: &[],
        });

        let bg_dyn_params = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_dyn"),
            layout: &bgl_dyn_params,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &draw_uniform_buf,
                    offset: 0,
                    size: std::num::NonZeroU64::new(96),
                }),
            }],
        });

        let oit_clear_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("oit_clear"),
            layout: None,
            module: &oit_clr_mod,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let oit_res_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("oit_res"),
            layout: None,
            module: &oit_res_mod,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let fxaa_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("fxaa"),
            layout: None,
            module: &fxaa_mod,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let mod_inc_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mod_inc"),
            layout: Some(&pl_modvol),
            vertex: wgpu::VertexState {
                module: &modvol_mod,
                entry_point: Some("vs_fullscreen"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &modvol_mod,
                entry_point: Some("fs_noop"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState {
                    front: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::NotEqual,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Replace,
                    },
                    back: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::NotEqual,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Replace,
                    },
                    read_mask: 0x01,
                    write_mask: 0x03,
                },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let mod_exc_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mod_exc"),
            layout: Some(&pl_modvol),
            vertex: wgpu::VertexState {
                module: &modvol_mod,
                entry_point: Some("vs_fullscreen"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &modvol_mod,
                entry_point: Some("fs_noop"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState {
                    front: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::Equal,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Zero,
                    },
                    back: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::Equal,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Zero,
                    },
                    read_mask: 0x01,
                    write_mask: 0x03,
                },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let cheap_shadow_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cheap_shadow"),
            layout: Some(&pl_modvol),
            vertex: wgpu::VertexState {
                module: &modvol_mod,
                entry_point: Some("vs_fullscreen"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &modvol_mod,
                entry_point: Some("fs_shadow"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Dst,
                            dst_factor: wgpu::BlendFactor::Zero,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Zero,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState {
                    front: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::Equal,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Keep,
                    },
                    back: wgpu::StencilFaceState {
                        compare: wgpu::CompareFunction::Equal,
                        fail_op: wgpu::StencilOperation::Keep,
                        depth_fail_op: wgpu::StencilOperation::Keep,
                        pass_op: wgpu::StencilOperation::Keep,
                    },
                    read_mask: 0x06,
                    write_mask: 0x00,
                },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy_tex.as_image_copy(),
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_view = dummy_tex.create_view(&Default::default());
        let dummy_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dummy_bg"),
            layout: &bgl_tex_fog,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&dummy_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&samp_near),
                },
                wgpu::BindGroupEntry { binding: 2, resource: fog_buf.as_entire_binding() },
            ],
        });

        let mut tex_slots = Vec::with_capacity(MAX_TEX_SLOTS);
        for _ in 0..MAX_TEX_SLOTS {
            tex_slots.push(None);
        }

        Ok(Self {
            device,
            queue,
            pvr_mod,
            oit_cap_mod,
            modvol_mod,
            fog_buf,
            draw_uniform_buf,
            draw_uniform_cap,
            draw_uniform_cpu: vec![0u8; draw_uniform_cap],
            vtx_buf,
            vtx_cap,
            idx_buf,
            idx_cap,
            mod_vtx_buf,
            mod_vtx_cap,
            oit_clear_uniform,
            oit_res_uniform,
            fxaa_uniform,
            samp_near,
            samp_lin,
            anisotropy: 1,
            bgl_tex_fog,
            bgl_dyn_params,
            bgl_oit_cap,
            pl_pvr,
            pl_oit_cap,
            pl_modvol,
            bg_dyn_params,
            oit_clear_pipe,
            oit_res_pipe,
            fxaa_pipe,
            mod_inc_pipe,
            mod_exc_pipe,
            cheap_shadow_pipe,
            pvr_pipes: HashMap::new(),
            oit_cap_pipes: HashMap::new(),
            mod_parity_pipes: HashMap::new(),
            mod_direct_pipes: HashMap::new(),
            _dummy_tex: dummy_tex,
            dummy_bg,
            tex_slots,
            depth_format,
            target_w: 0,
            target_h: 0,
            color_tex: None,
            color_view: None,
            depth_tex: None,
            depth_view: None,
            oit_out_tex: None,
            oit_out_view: None,
            fxaa_tex: None,
            fxaa_view: None,
            oit_ctr_buf: None,
            oit_heads_buf: None,
            oit_nodes_buf: None,
            oit_max_nodes: 0,
            bg_oit_cap: None,
            bg_oit_clear: None,
            bg_oit_res: None,
            bg_fxaa_color: None,
            bg_fxaa_oit: None,
            readback_buf: None,
            readback_cap: 0,
        })
    }

    fn make_tex_fog_bg(
        &self,
        view: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tex_fog_bg"),
            layout: &self.bgl_tex_fog,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry { binding: 2, resource: self.fog_buf.as_entire_binding() },
            ],
        })
    }

    fn ensure_targets(&mut self, w: u32, h: u32) {
        if w == self.target_w && h == self.target_h && self.color_tex.is_some() {
            return;
        }
        self.target_w = w;
        self.target_h = h;
        let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&Default::default());
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.depth_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&Default::default());
        let depth_only_view = depth_tex.create_view(&wgpu::TextureViewDescriptor {
            aspect: wgpu::TextureAspect::DepthOnly,
            ..Default::default()
        });
        let oit_out_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("oit_out"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let oit_out_view = oit_out_tex.create_view(&Default::default());
        let fxaa_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fxaa"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let fxaa_view = fxaa_tex.create_view(&Default::default());

        let pixel_count = (w as usize) * (h as usize);
        let max_binding = self.device.limits().max_storage_buffer_binding_size as usize;
        let max_nodes_by_limit = max_binding.min(256 * 1024 * 1024) / 16;
        self.oit_max_nodes = (pixel_count * 8).max(1 << 20).min(max_nodes_by_limit) as u32;

        let oit_ctr_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oit_ctr"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let oit_heads_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oit_heads"),
            size: (pixel_count * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let oit_nodes_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oit_nodes"),
            size: (self.oit_max_nodes as u64) * 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        self.bg_oit_cap = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_oit_cap"),
            layout: &self.bgl_oit_cap,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: oit_ctr_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: oit_heads_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: oit_nodes_buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&depth_only_view),
                },
            ],
        }));
        self.bg_oit_clear = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_oit_clr"),
            layout: &self.oit_clear_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.oit_clear_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry { binding: 1, resource: oit_ctr_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: oit_heads_buf.as_entire_binding() },
            ],
        }));
        self.bg_oit_res = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_oit_res"),
            layout: &self.oit_res_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.oit_res_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&oit_out_view),
                },
                wgpu::BindGroupEntry { binding: 3, resource: oit_heads_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: oit_nodes_buf.as_entire_binding() },
            ],
        }));
        self.bg_fxaa_color = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_fxaa_c"),
            layout: &self.fxaa_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.fxaa_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&fxaa_view),
                },
            ],
        }));
        self.bg_fxaa_oit = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_fxaa_o"),
            layout: &self.fxaa_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.fxaa_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&oit_out_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&fxaa_view),
                },
            ],
        }));

        self.color_tex = Some(color_tex);
        self.color_view = Some(color_view);
        self.depth_tex = Some(depth_tex);
        self.depth_view = Some(depth_view);
        self.oit_out_tex = Some(oit_out_tex);
        self.oit_out_view = Some(oit_out_view);
        self.fxaa_tex = Some(fxaa_tex);
        self.fxaa_view = Some(fxaa_view);
        self.oit_ctr_buf = Some(oit_ctr_buf);
        self.oit_heads_buf = Some(oit_heads_buf);
        self.oit_nodes_buf = Some(oit_nodes_buf);
    }

    fn ensure_pvr_pipe(
        &mut self,
        depth_mode: u32,
        depth_write: bool,
        cull_mode: u32,
        blend_key: u32,
        stencil_mode: u32,
    ) -> u32 {
        let key = (depth_mode & 7)
            | (u32::from(depth_write) << 3)
            | ((cull_mode & 3) << 4)
            | ((stencil_mode & 3) << 6)
            | ((blend_key & 0x7F) << 8);
        if self.pvr_pipes.contains_key(&key) {
            return key;
        }
        let blend = if (blend_key & 0x40) != 0 {
            let sf = map_blend_factor(blend_key & 7, true);
            let df = map_blend_factor((blend_key >> 3) & 7, false);
            Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: sf,
                    dst_factor: df,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: sf,
                    dst_factor: df,
                    operation: wgpu::BlendOperation::Add,
                },
            })
        } else {
            None
        };
        let (read_mask, write_mask, face) = if stencil_mode == 2 {
            (
                0x02,
                0x00,
                wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Keep,
                },
            )
        } else {
            (
                0xFF,
                0x04,
                wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Always,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Replace,
                },
            )
        };
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pvr_pipe"),
            layout: Some(&self.pl_pvr),
            vertex: wgpu::VertexState {
                module: &self.pvr_mod,
                entry_point: Some("vs_main"),
                buffers: &[pvr_vertex_layout()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.pvr_mod,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Cw,
                cull_mode: map_cull(cull_mode),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: self.depth_format,
                depth_write_enabled: depth_write,
                depth_compare: map_depth_compare(depth_mode),
                stencil: wgpu::StencilState { front: face, back: face, read_mask, write_mask },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        self.pvr_pipes.insert(key, pipe);
        key
    }

    fn ensure_oit_cap_pipe(&mut self, cull_mode: u32) -> u32 {
        let key = cull_mode & 3;
        if self.oit_cap_pipes.contains_key(&key) {
            return key;
        }
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("oit_cap_pipe"),
            layout: Some(&self.pl_oit_cap),
            vertex: wgpu::VertexState {
                module: &self.oit_cap_mod,
                entry_point: Some("vs_main"),
                buffers: &[pvr_vertex_layout()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.oit_cap_mod,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Cw,
                cull_mode: map_cull(key),
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        self.oit_cap_pipes.insert(key, pipe);
        key
    }

    fn ensure_mod_parity_pipe(&mut self, cull_mode: u32) -> u32 {
        let key = cull_mode & 3;
        if self.mod_parity_pipes.contains_key(&key) {
            return key;
        }
        let face = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Invert,
        };
        const ATTR: &[wgpu::VertexAttribute] = &[wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        }];
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mod_parity"),
            layout: Some(&self.pl_modvol),
            vertex: wgpu::VertexState {
                module: &self.modvol_mod,
                entry_point: Some("vs_modvol"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 12,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: ATTR,
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.modvol_mod,
                entry_point: Some("fs_noop"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Cw,
                cull_mode: map_cull(key),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: self.depth_format,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Greater,
                stencil: wgpu::StencilState {
                    front: face,
                    back: face,
                    read_mask: 0x01,
                    write_mask: 0x01,
                },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        self.mod_parity_pipes.insert(key, pipe);
        key
    }

    fn ensure_mod_direct_pipe(&mut self, cull_mode: u32, inclusion: bool) -> u32 {
        let key = (cull_mode & 3) | if inclusion { 4 } else { 0 };
        if self.mod_direct_pipes.contains_key(&key) {
            return key;
        }
        let face = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: if inclusion {
                wgpu::StencilOperation::Replace
            } else {
                wgpu::StencilOperation::Zero
            },
        };
        const ATTR: &[wgpu::VertexAttribute] = &[wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        }];
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mod_direct"),
            layout: Some(&self.pl_modvol),
            vertex: wgpu::VertexState {
                module: &self.modvol_mod,
                entry_point: Some("vs_modvol"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 12,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: ATTR,
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.modvol_mod,
                entry_point: Some("fs_noop"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Cw,
                cull_mode: map_cull(cull_mode & 3),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: self.depth_format,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Greater,
                stencil: wgpu::StencilState {
                    front: face,
                    back: face,
                    read_mask: 0x02,
                    write_mask: 0x02,
                },
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        self.mod_direct_pipes.insert(key, pipe);
        key
    }

    fn write_uniform_slot(
        &mut self,
        slot_idx: usize,
        p: &ParsedPvr2<'_>,
        flags_x: u32,
        user_clip: u32,
        oit_meta: u32,
    ) {
        let base = slot_idx * UNIFORM_STRIDE;
        let depth24_bit = if self.depth_format != wgpu::TextureFormat::Depth32FloatStencil8 {
            1u32 << 20
        } else {
            0
        };
        let words: [u32; 24] = [
            (p.base_w as f32).to_bits(),
            (p.base_h as f32).to_bits(),
            p.fog_density.to_bits(),
            p.pt_alpha_ref.to_bits(),
            p.fog_col_ram[0].to_bits(),
            p.fog_col_ram[1].to_bits(),
            p.fog_col_ram[2].to_bits(),
            p.shadow_scale.to_bits(),
            p.fog_col_vert[0].to_bits(),
            p.fog_col_vert[1].to_bits(),
            p.fog_col_vert[2].to_bits(),
            p.eff_scale_x.to_bits(),
            p.fog_clamp_min[0].to_bits(),
            p.fog_clamp_min[1].to_bits(),
            p.fog_clamp_min[2].to_bits(),
            p.fog_clamp_min[3].to_bits(),
            p.fog_clamp_max[0].to_bits(),
            p.fog_clamp_max[1].to_bits(),
            p.fog_clamp_max[2].to_bits(),
            p.fog_clamp_max[3].to_bits(),
            flags_x | depth24_bit,
            user_clip,
            oit_meta,
            self.oit_max_nodes,
        ];
        for (i, w) in words.iter().enumerate() {
            let o = base + i * 4;
            self.draw_uniform_cpu[o..o + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    pub fn render(&mut self, packet_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
        self.render_prefix(packet_bytes, None)
    }

    pub fn render_prefix(
        &mut self,
        packet_bytes: &[u8],
        max_draw_ops: Option<usize>,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let p = parse_pvr2(packet_bytes)?;
        let op_limit =
            max_draw_ops.unwrap_or(p.draw_op_count as usize).min(p.draw_op_count as usize);
        if p.reset_tex_cache {
            for slot in &mut self.tex_slots {
                *slot = None;
            }
        }
        if p.has_2d {
            return Ok((p.fb2d_w, p.fb2d_h, p.fb2d_rgba.to_vec()));
        }

        let out_w = p.scaled_w;
        let out_h = p.scaled_h;
        if p.anisotropy != self.anisotropy {
            self.anisotropy = p.anisotropy;
            self.samp_lin = self.device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                anisotropy_clamp: self.anisotropy.clamp(1, 16) as u16,
                ..Default::default()
            });
            for i in 0..MAX_TEX_SLOTS {
                if let Some(entry) = self.tex_slots[i].as_ref() {
                    let bg_lin = self.make_tex_fog_bg(&entry.view, &self.samp_lin);
                    self.tex_slots[i].as_mut().unwrap().bg_lin = bg_lin;
                }
            }
        }
        self.ensure_targets(out_w, out_h);

        for u in &p.tex_uploads {
            let slot_idx = u.slot as usize;
            if slot_idx >= MAX_TEX_SLOTS || u.width == 0 || u.height == 0 {
                continue;
            }
            let need_new = self.tex_slots[slot_idx]
                .as_ref()
                .is_none_or(|e| e.width != u.width || e.height != u.height);
            if need_new {
                let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("pvr_tex"),
                    size: wgpu::Extent3d {
                        width: u.width,
                        height: u.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = tex.create_view(&Default::default());
                let bg_near = self.make_tex_fog_bg(&view, &self.samp_near);
                let bg_lin = self.make_tex_fog_bg(&view, &self.samp_lin);
                self.tex_slots[slot_idx] =
                    Some(TexSlot { tex, view, width: u.width, height: u.height, bg_near, bg_lin });
            }
            let entry = self.tex_slots[slot_idx].as_ref().unwrap();
            self.queue.write_texture(
                entry.tex.as_image_copy(),
                u.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(u.width * 4),
                    rows_per_image: Some(u.height),
                },
                wgpu::Extent3d { width: u.width, height: u.height, depth_or_array_layers: 1 },
            );
        }

        self.queue.write_buffer(&self.fog_buf, 0, p.fog_table);
        if !p.verts.is_empty() {
            if p.verts.len() > self.vtx_cap {
                self.vtx_cap = p.verts.len().next_power_of_two();
                self.vtx_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("vtx"),
                    size: self.vtx_cap as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            self.queue.write_buffer(&self.vtx_buf, 0, p.verts);
        }
        if !p.indices.is_empty() {
            if p.indices.len() > self.idx_cap {
                self.idx_cap = p.indices.len().next_power_of_two();
                self.idx_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("idx"),
                    size: self.idx_cap as u64,
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            self.queue.write_buffer(&self.idx_buf, 0, p.indices);
        }
        if !p.mod_verts.is_empty() {
            if p.mod_verts.len() > self.mod_vtx_cap {
                self.mod_vtx_cap = p.mod_verts.len().next_power_of_two();
                self.mod_vtx_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mod_vtx"),
                    size: self.mod_vtx_cap as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            self.queue.write_buffer(&self.mod_vtx_buf, 0, p.mod_verts);
        }

        let total_slots = 1 + p.draw_op_count as usize;
        let needed_u = total_slots * UNIFORM_STRIDE;
        if needed_u > self.draw_uniform_cap {
            self.draw_uniform_cap = needed_u.next_power_of_two();
            self.draw_uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("draw_uniform"),
                size: self.draw_uniform_cap as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.draw_uniform_cpu.resize(self.draw_uniform_cap, 0);
            self.bg_dyn_params = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_dyn"),
                layout: &self.bgl_dyn_params,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.draw_uniform_buf,
                        offset: 0,
                        size: std::num::NonZeroU64::new(96),
                    }),
                }],
            });
        }
        self.write_uniform_slot(0, &p, 0, 0, 0);

        let mut has_translucent = false;
        let mut op_pipe_keys = vec![0u32; p.draw_op_count as usize];
        for i in 0..p.draw_op_count as usize {
            let b = i * 9;
            let pass_id = p.draw_ops[b];
            if pass_id == PASS_TRANSLUCENT {
                has_translucent = true;
            }
            self.write_uniform_slot(
                i + 1,
                &p,
                p.draw_ops[b + 4],
                p.draw_ops[b + 5],
                p.draw_ops[b + 6],
            );
        }
        let use_oit = p.per_pixel_oit && p.autosort && has_translucent;

        // Pre-warm all needed pipelines before opening the render pass.
        for (i, slot) in op_pipe_keys.iter_mut().enumerate().take(p.draw_op_count as usize) {
            let b = i * 9;
            let pass_id = p.draw_ops[b];
            let oit_meta = p.draw_ops[b + 6];
            let state = p.draw_ops[b + 7];
            let depth_mode = state & 7;
            let depth_write = ((state >> 3) & 1) != 0;
            let cull_mode = (state >> 4) & 3;
            let shadow_aff = ((state >> 7) & 1) != 0;
            *slot = match pass_id {
                PASS_BG_QUAD => self.ensure_pvr_pipe(7, false, 0, 0, 0),
                PASS_OPAQUE | PASS_PUNCH_THROUGH => self.ensure_pvr_pipe(
                    depth_mode,
                    depth_write,
                    cull_mode,
                    0,
                    u32::from(shadow_aff),
                ),
                PASS_OPAQUE_TWO_VOL => self.ensure_pvr_pipe(2, false, cull_mode, 0, 2),
                PASS_TRANSLUCENT => {
                    if use_oit {
                        self.ensure_oit_cap_pipe(cull_mode)
                    } else {
                        self.ensure_pvr_pipe(
                            depth_mode,
                            depth_write,
                            cull_mode,
                            0x40 | (oit_meta & 0x3F),
                            0,
                        )
                    }
                }
                _ => 0,
            };
        }
        for i in 0..p.mod_op_count as usize {
            let mode = p.mod_ops[i * 3 + 2];
            let kind = mode & 3;
            let cull = (mode >> 2) & 3;
            let _ = self.ensure_mod_parity_pipe(cull);
            if kind == 1 || kind == 2 {
                let _ = self.ensure_mod_direct_pipe(cull, kind == 1);
            }
        }

        self.queue.write_buffer(&self.draw_uniform_buf, 0, &self.draw_uniform_cpu[..needed_u]);

        let mut encoder = self.device.create_command_encoder(&Default::default());
        if use_oit {
            let pixel_count = out_w * out_h;
            let u: [u32; 4] = [pixel_count, 0, 0, 0];
            let mut ubytes = [0u8; 16];
            for (i, w) in u.iter().enumerate() {
                ubytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.queue.write_buffer(&self.oit_clear_uniform, 0, &ubytes);
            let mut cpass = encoder.begin_compute_pass(&Default::default());
            cpass.set_pipeline(&self.oit_clear_pipe);
            cpass.set_bind_group(0, self.bg_oit_clear.as_ref().unwrap(), &[]);
            cpass.dispatch_workgroups(pixel_count.div_ceil(256), 1, 1);
        }

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pvr2_main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self.color_view.as_ref().unwrap(),
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(p.clear_color[0]),
                            g: f64::from(p.clear_color[1]),
                            b: f64::from(p.clear_color[2]),
                            a: f64::from(p.clear_color[3]),
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth_view.as_ref().unwrap(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(p.bg_depth_ndc),
                        store: if use_oit { wgpu::StoreOp::Store } else { wgpu::StoreOp::Discard },
                    }),
                    stencil_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0),
                        store: wgpu::StoreOp::Discard,
                    }),
                }),
                ..Default::default()
            });
            rpass.set_viewport(0.0, 0.0, out_w as f32, out_h as f32, 0.0, 1.0);
            let sx = p.scissor_x.min(out_w - 1);
            let sy = p.scissor_y.min(out_h - 1);
            let sw = p.scissor_w.min(out_w - sx).max(1);
            let sh = p.scissor_h.min(out_h - sy).max(1);
            rpass.set_scissor_rect(sx, sy, sw, sh);

            let has_geom = p.vert_count > 0 && p.index_count > 0;
            if has_geom {
                rpass.set_vertex_buffer(0, self.vtx_buf.slice(..));
                rpass.set_index_buffer(self.idx_buf.slice(..), wgpu::IndexFormat::Uint32);
            }

            let draw_pass = |rpass: &mut wgpu::RenderPass<'_>, target_pass: u32, is_oit: bool| {
                if !has_geom {
                    return;
                }
                for i in 0..op_limit {
                    let b = i * 9;
                    if p.draw_ops[b] != target_pass {
                        continue;
                    }
                    let first_idx = p.draw_ops[b + 1];
                    let idx_count = p.draw_ops[b + 2];
                    if idx_count == 0 {
                        continue;
                    }
                    let tex_slot = p.draw_ops[b + 3];
                    let state = p.draw_ops[b + 7];
                    let bilinear = ((state >> 6) & 1) != 0;
                    let shadow_aff = ((state >> 7) & 1) != 0;

                    if is_oit {
                        rpass.set_pipeline(&self.oit_cap_pipes[&op_pipe_keys[i]]);
                        rpass.set_bind_group(2, self.bg_oit_cap.as_ref().unwrap(), &[]);
                    } else {
                        rpass.set_pipeline(&self.pvr_pipes[&op_pipe_keys[i]]);
                        let sref = match target_pass {
                            PASS_OPAQUE | PASS_PUNCH_THROUGH if shadow_aff => 0x04,
                            PASS_OPAQUE_TWO_VOL => 0x02,
                            _ => 0x00,
                        };
                        rpass.set_stencil_reference(sref);
                    }
                    let tex_bg = if tex_slot != u32::MAX && (tex_slot as usize) < MAX_TEX_SLOTS {
                        if let Some(entry) = self.tex_slots[tex_slot as usize].as_ref() {
                            if bilinear { &entry.bg_lin } else { &entry.bg_near }
                        } else {
                            &self.dummy_bg
                        }
                    } else {
                        &self.dummy_bg
                    };
                    rpass.set_bind_group(0, tex_bg, &[]);
                    rpass.set_bind_group(
                        1,
                        &self.bg_dyn_params,
                        &[((i + 1) * UNIFORM_STRIDE) as u32],
                    );
                    rpass.draw_indexed(first_idx..first_idx + idx_count, 0, 0..1);
                }
            };

            if p.has_bg_quad {
                draw_pass(&mut rpass, PASS_BG_QUAD, false);
            }
            draw_pass(&mut rpass, PASS_OPAQUE, false);
            draw_pass(&mut rpass, PASS_PUNCH_THROUGH, false);

            if p.has_modvols && p.mod_op_count > 0 && p.mod_vert_count > 0 {
                rpass.set_vertex_buffer(0, self.mod_vtx_buf.slice(..));
                let mut parity_dirty = false;
                for i in 0..p.mod_op_count as usize {
                    let b = i * 3;
                    let first_v = p.mod_ops[b];
                    let count_v = p.mod_ops[b + 1];
                    let mode = p.mod_ops[b + 2];
                    let kind = mode & 3;
                    let cull = (mode >> 2) & 3;
                    if kind == 0 {
                        if count_v > 0 {
                            rpass.set_pipeline(&self.mod_parity_pipes[&cull]);
                            rpass.set_stencil_reference(0x01);
                            rpass.set_bind_group(0, &self.bg_dyn_params, &[0]);
                            rpass.draw(first_v..first_v + count_v, 0..1);
                            parity_dirty = true;
                        }
                    } else if kind == 1 || kind == 2 {
                        let inclusion = kind == 1;
                        let mut rem_first = first_v;
                        let mut rem_count = count_v;
                        if parity_dirty {
                            if rem_count >= 3 {
                                rpass.set_pipeline(&self.mod_parity_pipes[&cull]);
                                rpass.set_stencil_reference(0x01);
                                rpass.set_bind_group(0, &self.bg_dyn_params, &[0]);
                                rpass.draw(rem_first..rem_first + 3, 0..1);
                                rem_first += 3;
                                rem_count -= 3;
                            }
                            if inclusion {
                                rpass.set_pipeline(&self.mod_inc_pipe);
                                rpass.set_stencil_reference(0x02);
                            } else {
                                rpass.set_pipeline(&self.mod_exc_pipe);
                                rpass.set_stencil_reference(0x01);
                            }
                            rpass.set_bind_group(0, &self.bg_dyn_params, &[0]);
                            rpass.draw(0..3, 0..1);
                            parity_dirty = false;
                        }
                        if rem_count > 0 {
                            let dkey = (cull & 3) | if inclusion { 4 } else { 0 };
                            rpass.set_pipeline(&self.mod_direct_pipes[&dkey]);
                            rpass.set_stencil_reference(if inclusion { 0x02 } else { 0x00 });
                            rpass.set_bind_group(0, &self.bg_dyn_params, &[0]);
                            rpass.draw(rem_first..rem_first + rem_count, 0..1);
                        }
                    }
                }
                if p.simple_shadow {
                    rpass.set_pipeline(&self.cheap_shadow_pipe);
                    rpass.set_stencil_reference(0x06);
                    rpass.set_bind_group(0, &self.bg_dyn_params, &[0]);
                    rpass.draw(0..3, 0..1);
                } else if has_geom {
                    rpass.set_vertex_buffer(0, self.vtx_buf.slice(..));
                    rpass.set_index_buffer(self.idx_buf.slice(..), wgpu::IndexFormat::Uint32);
                    draw_pass(&mut rpass, PASS_OPAQUE_TWO_VOL, false);
                }
                if has_geom && has_translucent {
                    rpass.set_vertex_buffer(0, self.vtx_buf.slice(..));
                    rpass.set_index_buffer(self.idx_buf.slice(..), wgpu::IndexFormat::Uint32);
                }
            }

            if has_translucent && !use_oit {
                draw_pass(&mut rpass, PASS_TRANSLUCENT, false);
            }
        }

        if use_oit && p.vert_count > 0 && p.index_count > 0 {
            let mut oit_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pvr2_oit_capture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self.color_view.as_ref().unwrap(),
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            oit_pass.set_viewport(0.0, 0.0, out_w as f32, out_h as f32, 0.0, 1.0);
            let sx = p.scissor_x.min(out_w - 1);
            let sy = p.scissor_y.min(out_h - 1);
            let sw = p.scissor_w.min(out_w - sx).max(1);
            let sh = p.scissor_h.min(out_h - sy).max(1);
            oit_pass.set_scissor_rect(sx, sy, sw, sh);
            oit_pass.set_vertex_buffer(0, self.vtx_buf.slice(..));
            oit_pass.set_index_buffer(self.idx_buf.slice(..), wgpu::IndexFormat::Uint32);
            for i in 0..op_limit {
                let b = i * 9;
                if p.draw_ops[b] != PASS_TRANSLUCENT {
                    continue;
                }
                let first_idx = p.draw_ops[b + 1];
                let idx_count = p.draw_ops[b + 2];
                if idx_count == 0 {
                    continue;
                }
                let tex_slot = p.draw_ops[b + 3];
                let state = p.draw_ops[b + 7];
                if (state & 7) == 0 {
                    continue;
                }
                let bilinear = ((state >> 6) & 1) != 0;
                oit_pass.set_pipeline(&self.oit_cap_pipes[&op_pipe_keys[i]]);
                let tex_bg = if tex_slot != u32::MAX && (tex_slot as usize) < MAX_TEX_SLOTS {
                    if let Some(entry) = self.tex_slots[tex_slot as usize].as_ref() {
                        if bilinear { &entry.bg_lin } else { &entry.bg_near }
                    } else {
                        &self.dummy_bg
                    }
                } else {
                    &self.dummy_bg
                };
                oit_pass.set_bind_group(0, tex_bg, &[]);
                oit_pass.set_bind_group(
                    1,
                    &self.bg_dyn_params,
                    &[((i + 1) * UNIFORM_STRIDE) as u32],
                );
                oit_pass.set_bind_group(2, self.bg_oit_cap.as_ref().unwrap(), &[]);
                oit_pass.draw_indexed(first_idx..first_idx + idx_count, 0, 0..1);
            }
        }

        if use_oit {
            let u: [u32; 4] = [out_w, out_h, u32::from(p.autosort), 0];
            let mut ubytes = [0u8; 16];
            for (i, w) in u.iter().enumerate() {
                ubytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.queue.write_buffer(&self.oit_res_uniform, 0, &ubytes);
            let mut cpass = encoder.begin_compute_pass(&Default::default());
            cpass.set_pipeline(&self.oit_res_pipe);
            cpass.set_bind_group(0, self.bg_oit_res.as_ref().unwrap(), &[]);
            cpass.dispatch_workgroups(out_w.div_ceil(16), out_h.div_ceil(16), 1);
        }

        if p.fxaa {
            let u: [u32; 4] = [out_w, out_h, 0, 0];
            let mut ubytes = [0u8; 16];
            for (i, w) in u.iter().enumerate() {
                ubytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.queue.write_buffer(&self.fxaa_uniform, 0, &ubytes);
            let mut cpass = encoder.begin_compute_pass(&Default::default());
            cpass.set_pipeline(&self.fxaa_pipe);
            cpass.set_bind_group(
                0,
                if use_oit {
                    self.bg_fxaa_oit.as_ref().unwrap()
                } else {
                    self.bg_fxaa_color.as_ref().unwrap()
                },
                &[],
            );
            cpass.dispatch_workgroups(out_w.div_ceil(16), out_h.div_ceil(16), 1);
        }

        let src_tex = if p.fxaa {
            self.fxaa_tex.as_ref().unwrap()
        } else if use_oit {
            self.oit_out_tex.as_ref().unwrap()
        } else {
            self.color_tex.as_ref().unwrap()
        };

        let unpadded_bpr = out_w * 4;
        let padded_bpr = unpadded_bpr.div_ceil(256) * 256;
        let read_size = (padded_bpr as usize) * (out_h as usize);
        if read_size > self.readback_cap {
            self.readback_cap = read_size.next_power_of_two();
            self.readback_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: self.readback_cap as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
        }
        let rbuf = self.readback_buf.as_ref().unwrap();
        encoder.copy_texture_to_buffer(
            src_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: rbuf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(out_h),
                },
            },
            wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = rbuf.slice(..read_size as u64);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv()
            .map_err(|_| "map_async channel closed".to_owned())?
            .map_err(|e| format!("{e}"))?;

        let mapped = slice.get_mapped_range();
        let mut rgba = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        for y in 0..out_h as usize {
            let src_off = y * (padded_bpr as usize);
            let dst_off = y * (unpadded_bpr as usize);
            rgba[dst_off..dst_off + unpadded_bpr as usize]
                .copy_from_slice(&mapped[src_off..src_off + unpadded_bpr as usize]);
        }
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        drop(mapped);
        rbuf.unmap();

        Ok((out_w, out_h, rgba))
    }
}
