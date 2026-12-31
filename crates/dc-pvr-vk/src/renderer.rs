//! Vulkan 1.1 PowerVR2 CLX2 hardware render pipeline orchestrator.
//!
//! Drives all 5 PowerVR2 render passes (Background plane, Opaque, Punch-Through,
//! Opaque Modifier Volumes with hardware stencil, and Translucent with per-pixel
//! linked-list OIT or hardware blending), FXAA post-processing, 1x VRAM
//! writeback, direct 2D CPU framebuffer upload, and zero-copy Unix presentation.

use std::collections::HashMap;

use ash::vk;
use dc_bus::config::{PvrRenderConfig, TextureFilter};
use dc_bus::map::VRAM_SIZE;
use dc_bus::traits::PvrFrame;
use dc_pvr::{
    CullingMode, DepthMode, FbWriteCtrl, FbWriteFormat, FilterMode, ModifierVolumeMode,
    PolygonParams, PvrScene, RenderExtras, SceneDrawGroup, TcwWord, TextureCache, TextureCacheKey,
    TspWord, VRAM_MASK, VramDirtyTracker, apply_widescreen_x, resolve_render_bounds,
    split_coplanar_oit_ranges, texture_byte_size, vram_write_u8_32, vram_write_u8_64,
    vram_write_u16_32, vram_write_u16_64, vram_write_u32_32, vram_write_u32_64,
};

use crate::shaders;
#[cfg(unix)]
use crate::share::{DmabufFrame, DmabufRing, SharedFrame, SharedPresent, SharedRing};
use crate::vulkan::{
    Buffer, BufferMem, ComputeDimsPush, ComputePipeline, GpuVertex, GraphicsPipelineKind, Image2D,
    PvrPushConstants, VkContext,
};

/// Number of in-flight 3D render frame slots allowing CPU/GPU overlap without stalls.
const FRAMES_IN_FLIGHT: usize = 2;

/// First command buffer slot reserved for rotating auxiliary / present submissions (`2..5`).
const AUX_SLOT_BASE: usize = FRAMES_IN_FLIGHT;
/// Number of rotating auxiliary / present command buffer slots (matches `SharedRing` depth).
const AUX_SLOT_COUNT: usize = 3;

/// Maximum cached GPU texture images before least-recently-used eviction.
const MAX_GPU_TEXTURES: usize = 1024;

/// Average translucent OIT layers provisioned per pixel in the linked-list arena.
const OIT_AVG_LAYERS: u32 = 8;

/// Cap on OIT node pool size (~64 MiB max at 16 bytes/node).
const OIT_MAX_NODES_CAP: u32 = 4 * 1024 * 1024;

/// Deferred 1x GPU-to-VRAM framebuffer writeback recorded on `STARTRENDER` and
/// flushed lazily only when VRAM is actually read back (render-to-texture,
/// SH-4 CPU VRAM read, savestate save, or explicit flush).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingVramWriteback {
    pub(crate) fb_w_sof1: u32,
    pub(crate) fb_w_sof2: u32,
    pub(crate) fb_w_64bit: bool,
    pub(crate) fb_w_ctrl: FbWriteCtrl,
    pub(crate) fb_w_linestride_bytes: usize,
    pub(crate) scaler_interlace: bool,
    pub(crate) base_w: u32,
    pub(crate) base_h: u32,
    pub(crate) min_x: u32,
    pub(crate) max_x: u32,
    pub(crate) min_y: u32,
    pub(crate) max_y: u32,
    /// Precomputed 32-bit VRAM range for field 1 (`[start, start + len)` mod 8 MiB).
    range1_start: u32,
    range1_len: u32,
    /// Precomputed 32-bit VRAM range for interlaced field 2 (`0` len when non-interlaced).
    range2_start: u32,
    range2_len: u32,
}

impl PendingVramWriteback {
    pub(crate) fn from_scene(
        scene: &PvrScene,
        min_x: u32,
        max_x: u32,
        min_y: u32,
        max_y: u32,
        base_w: u32,
        base_h: u32,
    ) -> Self {
        let bpp = scene.fb_w_ctrl.pack_mode.bytes_per_pixel();
        let clip_w = (max_x - min_x + 1) as usize;
        let clip_h = (max_y - min_y + 1) as usize;
        let row_bytes = clip_w * bpp;
        let stride = if scene.fb_w_linestride_bytes > 0 {
            scene.fb_w_linestride_bytes
        } else {
            (base_w as usize) * bpp
        };
        let interlace = !scene.fb_w_64bit
            && scene.scaler_interlace
            && scene.fb_w_sof2 != 0
            && scene.fb_w_sof2 != scene.fb_w_sof1;
        let (range1_start, range1_len, range2_start, range2_len) = if interlace {
            let y0 = (min_y as usize) >> 1;
            let y1 = (max_y as usize) >> 1;
            let x_off = (min_x as usize) * bpp;
            let start_off = (y0 * stride + x_off) as u32;
            let span = (y1.saturating_sub(y0) * stride + row_bytes) as u32;
            (
                scene.fb_w_sof1.wrapping_add(start_off) & VRAM_MASK,
                span,
                scene.fb_w_sof2.wrapping_add(start_off) & VRAM_MASK,
                span,
            )
        } else {
            let start_off = ((min_y as usize) * stride + (min_x as usize) * bpp) as u32;
            let span = (clip_h.saturating_sub(1) * stride + row_bytes) as u32;
            (scene.fb_w_sof1.wrapping_add(start_off) & VRAM_MASK, span, 0, 0)
        };
        Self {
            fb_w_sof1: scene.fb_w_sof1,
            fb_w_sof2: scene.fb_w_sof2,
            fb_w_64bit: scene.fb_w_64bit,
            fb_w_ctrl: scene.fb_w_ctrl,
            fb_w_linestride_bytes: scene.fb_w_linestride_bytes,
            scaler_interlace: scene.scaler_interlace,
            base_w,
            base_h,
            min_x,
            max_x,
            min_y,
            max_y,
            range1_start,
            range1_len,
            range2_start,
            range2_len,
        }
    }

    /// Fast O(1) check for whether canonical 32-bit VRAM range `[offset32 .. offset32 + len)`
    /// overlaps this pending framebuffer writeback (handling 8 MiB VRAM wraparound).
    #[inline]
    pub(crate) fn overlaps_32(&self, offset32: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        if self.fb_w_64bit {
            let half_len = (self.range1_len >> 1).saturating_add(4);
            let low_start = (self.range1_start >> 1) & 0x003F_FFFC;
            let off = offset32 & VRAM_MASK;
            return vram_ranges_overlap(low_start, half_len, off, len)
                || vram_ranges_overlap(0x0040_0000 | low_start, half_len, off, len);
        }
        vram_ranges_overlap(self.range1_start, self.range1_len, offset32 & VRAM_MASK, len)
            || (self.range2_len > 0
                && vram_ranges_overlap(
                    self.range2_start,
                    self.range2_len,
                    offset32 & VRAM_MASK,
                    len,
                ))
    }

    /// Checks whether a 64-bit interleaved VRAM range `[addr64 .. addr64 + byte_len)`
    /// overlaps this pending framebuffer writeback.
    #[inline]
    pub(crate) fn overlaps_64(&self, addr64: u32, byte_len: u32) -> bool {
        if byte_len == 0 {
            return false;
        }
        if byte_len >= VRAM_SIZE as u32 {
            return true;
        }
        if self.fb_w_64bit {
            return vram_ranges_overlap(
                self.range1_start,
                self.range1_len,
                addr64 & VRAM_MASK,
                byte_len,
            );
        }
        let start = addr64 & VRAM_MASK;
        let half_len = (byte_len >> 1).saturating_add(4);
        let low_start = (start >> 1) & 0x003F_FFFC;
        self.overlaps_32(low_start, half_len) || self.overlaps_32(0x0040_0000 | low_start, half_len)
    }

    /// Returns `true` if any texture sampled in `scene` overlaps this pending
    /// framebuffer writeback (indicating a Render-To-Texture pass).
    pub(crate) fn scene_samples_overlap(&self, scene: &PvrScene) -> bool {
        let stride = scene.text_stride_pixels;
        let check_tex = |tcw: TcwWord, tsp: TspWord| -> bool {
            let len =
                texture_byte_size(tcw, u32::from(tsp.tex_width), u32::from(tsp.tex_height), stride);
            self.overlaps_64(tcw.tex_addr_64, len)
        };
        if scene.background.present
            && scene.background.isp.texture
            && check_tex(scene.background.tcw, scene.background.tsp)
        {
            return true;
        }
        for g in &scene.opaque {
            if g.params.isp.texture {
                if check_tex(g.params.tcw, g.params.tsp) {
                    return true;
                }
                if g.params.two_volume && check_tex(g.params.tcw1, g.params.tsp1) {
                    return true;
                }
            }
        }
        for g in &scene.punch_through {
            if g.params.isp.texture && check_tex(g.params.tcw, g.params.tsp) {
                return true;
            }
        }
        for g in &scene.translucent {
            if g.params.isp.texture && check_tex(g.params.tcw, g.params.tsp) {
                return true;
            }
        }
        false
    }
}

#[inline]
fn vram_ranges_overlap(a_start: u32, a_len: u32, b_start: u32, b_len: u32) -> bool {
    if a_len == 0 || b_len == 0 {
        return false;
    }
    let vram_sz = VRAM_SIZE as u32;
    if a_len >= vram_sz || b_len >= vram_sz {
        return true;
    }
    let a_end = a_start + a_len;
    let b_end = b_start + b_len;
    let a_wraps = a_end > vram_sz;
    let b_wraps = b_end > vram_sz;
    if !a_wraps && !b_wraps {
        return a_start < b_end && b_start < a_end;
    }
    let a0 = (a_start, a_end.min(vram_sz));
    let a1 = if a_wraps { (0, a_end - vram_sz) } else { (0, 0) };
    let b0 = (b_start, b_end.min(vram_sz));
    let b1 = if b_wraps { (0, b_end - vram_sz) } else { (0, 0) };
    let seg_overlap =
        |x: (u32, u32), y: (u32, u32)| x.0 < x.1 && y.0 < y.1 && x.0 < y.1 && y.0 < x.1;
    seg_overlap(a0, b0) || seg_overlap(a0, b1) || seg_overlap(a1, b0) || seg_overlap(a1, b1)
}

struct CachedGpuTex {
    image: Image2D,
    content_hash: u64,
    /// Separate descriptor sets for Nearest and Bilinear sampling so a single
    /// texture bound with both filter modes in the same frame never clobbers
    /// its own sampler before command-buffer execution.
    desc_set_near: Option<vk::DescriptorSet>,
    desc_set_lin: Option<vk::DescriptorSet>,
    lin_anisotropy: u8,
    last_used: u64,
}

/// Per-in-flight-frame host-visible staging/geometry buffers and deferred retirements.
struct RenderSlot {
    upload_staging: Buffer,
    vtx_buf: Buffer,
    idx_buf: Buffer,
    mod_vtx_buf: Buffer,
    retired_textures: Vec<([Option<vk::DescriptorSet>; 2], Image2D)>,
}

/// Reusable per-frame CPU scratch vectors preventing heap allocations during steady 60 Hz rendering.
#[derive(Default)]
struct FrameScratch {
    sprite_verts: Vec<bool>,
    gpu_verts: Vec<GpuVertex>,
    gpu_indices: Vec<u32>,
    opaque_ranges: Vec<(u32, u32)>,
    pt_ranges: Vec<(u32, u32)>,
    trans_ranges: Vec<(u32, u32)>,
    mod_verts: Vec<[f32; 3]>,
    pending_uploads: Vec<(TextureCacheKey, u64)>,
    opaque_tex_sets: Vec<vk::DescriptorSet>,
    opaque_tex1_sets: Vec<vk::DescriptorSet>,
    pt_tex_sets: Vec<vk::DescriptorSet>,
    trans_tex_sets: Vec<vk::DescriptorSet>,
    opaque_pipes: Vec<vk::Pipeline>,
    two_vol_pipes: Vec<(usize, vk::Pipeline)>,
    pt_pipes: Vec<vk::Pipeline>,
    mod_parity_pipes: Vec<vk::Pipeline>,
    mod_direct_pipes: Vec<vk::Pipeline>,
    trans_pipes: Vec<vk::Pipeline>,
}

impl FrameScratch {
    fn clear(&mut self) {
        self.sprite_verts.clear();
        self.gpu_verts.clear();
        self.gpu_indices.clear();
        self.opaque_ranges.clear();
        self.pt_ranges.clear();
        self.trans_ranges.clear();
        self.mod_verts.clear();
        self.pending_uploads.clear();
        self.opaque_tex_sets.clear();
        self.opaque_tex1_sets.clear();
        self.pt_tex_sets.clear();
        self.trans_tex_sets.clear();
        self.opaque_pipes.clear();
        self.two_vol_pipes.clear();
        self.pt_pipes.clear();
        self.mod_parity_pipes.clear();
        self.mod_direct_pipes.clear();
        self.trans_pipes.clear();
    }
}

/// Dedicated off-screen render target set for 64-bit VRAM Render-To-Texture passes
/// (`FB_W_SOF1` bit 24), isolated from the display target set so RTT passes never
/// clobber or reallocate the presented 3D framebuffer.
struct RttTargets {
    base_w: u32,
    base_h: u32,
    scaled_w: u32,
    scaled_h: u32,
    color_img: Image2D,
    post_img: Image2D,
    depth_stencil_img: Image2D,
    framebuffer: vk::Framebuffer,
    readback_1x_img: Image2D,
    readback_1x_buf: Buffer,
    readback_full_buf: Buffer,
    oit_heads: Buffer,
    oit_nodes: Buffer,
    oit_max_nodes: u32,
    oit_capture_set: vk::DescriptorSet,
    oit_resolve_set: vk::DescriptorSet,
    fxaa_set: vk::DescriptorSet,
    final_in_post: bool,
}

impl RttTargets {
    #[allow(clippy::too_many_arguments)]
    fn new(
        vk: &VkContext,
        render_pass: vk::RenderPass,
        oit_capture_set_layout: vk::DescriptorSetLayout,
        oit_resolve_pipe: &ComputePipeline,
        fxaa_pipe: &ComputePipeline,
        oit_counter: &Buffer,
        base_w: u32,
        base_h: u32,
    ) -> Result<Self, String> {
        let base_w = base_w.clamp(1, 1024);
        let base_h = base_h.clamp(1, 1024);
        let color_img = create_color_target(vk, base_w, base_h)?;
        let post_img = create_color_target(vk, base_w, base_h)?;
        let depth_stencil_img = create_depth_target(vk, base_w, base_h)?;
        let framebuffer = vk.create_framebuffer(render_pass, &color_img, &depth_stencil_img)?;
        let readback_1x_img = create_color_target(vk, base_w, base_h)?;
        let readback_1x_buf = vk.create_buffer(
            u64::from(base_w) * u64::from(base_h) * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::HostReadback,
        )?;
        let readback_full_buf = vk.create_buffer(
            u64::from(base_w) * u64::from(base_h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::TRANSFER_SRC,
            BufferMem::HostReadback,
        )?;
        let oit_max_nodes =
            (base_w * base_h).saturating_mul(OIT_AVG_LAYERS).min(OIT_MAX_NODES_CAP);
        let oit_heads = vk.create_buffer(
            u64::from(base_w) * u64::from(base_h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::DeviceLocal,
        )?;
        let oit_nodes = vk.create_buffer(
            u64::from(oit_max_nodes) * 16,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            BufferMem::DeviceLocal,
        )?;
        let oit_capture_set = vk.alloc_descriptor_set(oit_capture_set_layout)?;
        vk.update_oit_capture_set(oit_capture_set, oit_counter, &oit_heads, &oit_nodes);
        let oit_resolve_set = vk.alloc_descriptor_set(oit_resolve_pipe.desc_layout)?;
        vk.update_oit_resolve_set(oit_resolve_set, &color_img, &oit_heads, &oit_nodes);
        let fxaa_set = vk.alloc_descriptor_set(fxaa_pipe.desc_layout)?;
        vk.update_fxaa_set(fxaa_set, &color_img, &post_img);
        Ok(Self {
            base_w,
            base_h,
            scaled_w: base_w,
            scaled_h: base_h,
            color_img,
            post_img,
            depth_stencil_img,
            framebuffer,
            readback_1x_img,
            readback_1x_buf,
            readback_full_buf,
            oit_heads,
            oit_nodes,
            oit_max_nodes,
            oit_capture_set,
            oit_resolve_set,
            fxaa_set,
            final_in_post: false,
        })
    }

    fn destroy(mut self, vk: &VkContext) {
        vk.destroy_framebuffer(self.framebuffer);
        vk.destroy_image(self.color_img);
        vk.destroy_image(self.post_img);
        vk.destroy_image(self.depth_stencil_img);
        vk.destroy_image(self.readback_1x_img);
        destroy_buf_in_place(vk, &mut self.readback_1x_buf);
        destroy_buf_in_place(vk, &mut self.readback_full_buf);
        destroy_buf_in_place(vk, &mut self.oit_heads);
        destroy_buf_in_place(vk, &mut self.oit_nodes);
        vk.free_descriptor_set(self.oit_capture_set);
        vk.free_descriptor_set(self.oit_resolve_set);
        vk.free_descriptor_set(self.fxaa_set);
    }
}

/// Complete Vulkan 1.1 PowerVR2 hardware rendering engine.
pub(crate) struct VkPvrRenderer {
    pub(crate) vk: VkContext,
    render_pass: vk::RenderPass,
    tex_fog_set_layout: vk::DescriptorSetLayout,
    oit_capture_set_layout: vk::DescriptorSetLayout,
    gfx_layout: vk::PipelineLayout,
    oit_gfx_layout: vk::PipelineLayout,
    pvr_vert: vk::ShaderModule,
    pvr_frag: vk::ShaderModule,
    oit_frag: vk::ShaderModule,
    modvol_vert: vk::ShaderModule,
    modvol_frag: vk::ShaderModule,
    fullscreen_vert: vk::ShaderModule,
    shadow_frag: vk::ShaderModule,
    pipelines: HashMap<GraphicsPipelineKind, vk::Pipeline>,
    oit_resolve_pipe: ComputePipeline,
    fxaa_pipe: ComputePipeline,
    present_pipe: ComputePipeline,
    samplers: HashMap<(bool, u8), vk::Sampler>,
    fog_ubo: Buffer,
    last_fog_table: [u32; 128],
    fog_ubo_init: bool,
    dummy_tex: Image2D,
    dummy_desc_set: vk::DescriptorSet,
    gpu_textures: HashMap<TextureCacheKey, CachedGpuTex>,
    tex_clock: u64,
    prev_frame_start_clock: u64,
    tex_staging_scratch: Vec<u8>,
    render_slots: [RenderSlot; FRAMES_IN_FLIGHT],
    render_slot_idx: usize,
    aux_slot_idx: usize,
    scratch: FrameScratch,
    // Render targets at current `(scaled_w, scaled_h)` and 1x `(base_w, base_h)`
    base_w: u32,
    base_h: u32,
    scaled_w: u32,
    scaled_h: u32,
    color_img: Image2D,
    post_img: Image2D,
    depth_stencil_img: Image2D,
    framebuffer: vk::Framebuffer,
    readback_1x_img: Image2D,
    readback_1x_buf: Buffer,
    readback_full_buf: Buffer,
    // OIT buffers & descriptor sets
    oit_counter: Buffer,
    oit_heads: Buffer,
    oit_nodes: Buffer,
    oit_max_nodes: u32,
    oit_capture_set: vk::DescriptorSet,
    oit_resolve_set: vk::DescriptorSet,
    fxaa_set: vk::DescriptorSet,
    present_readback_set: vk::DescriptorSet,
    /// True when `post_img` holds the latest output (FXAA enabled); false = `color_img`.
    final_in_post: bool,
    /// True when active target fields point to the display targets rather than `rtt_targets`.
    active_is_display: bool,
    /// Lazily allocated off-screen render targets for 64-bit RTT passes.
    rtt_targets: Option<RttTargets>,
    #[cfg(unix)]
    shared_ring: SharedRing,
    #[cfg(unix)]
    dmabuf_ring: DmabufRing,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: Option<forge_gpu_picture::Ring>,
}

impl VkPvrRenderer {
    pub(crate) fn new() -> Result<Self, String> {
        let mut vk = VkContext::new()?;

        let render_pass = vk.create_render_pass()?;

        let tex_fog_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let tex_fog_set_layout = vk.create_descriptor_set_layout(&tex_fog_bindings)?;

        let oit_capture_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let oit_capture_set_layout = vk.create_descriptor_set_layout(&oit_capture_bindings)?;

        let push_size = std::mem::size_of::<PvrPushConstants>() as u32;
        let gfx_layout = vk.create_pipeline_layout(
            &[tex_fog_set_layout],
            push_size,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
        )?;
        let oit_gfx_layout = vk.create_pipeline_layout(
            &[tex_fog_set_layout, oit_capture_set_layout],
            push_size,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
        )?;

        let pvr_vert = vk.create_shader_module(shaders::PVR_VERT)?;
        let pvr_frag = vk.create_shader_module(shaders::PVR_FRAG)?;
        let oit_frag = vk.create_shader_module(shaders::OIT_CAPTURE_FRAG)?;
        let modvol_vert = vk.create_shader_module(shaders::MODVOL_VERT)?;
        let modvol_frag = vk.create_shader_module(shaders::MODVOL_FRAG)?;
        let fullscreen_vert = vk.create_shader_module(shaders::FULLSCREEN_VERT)?;
        let shadow_frag = vk.create_shader_module(shaders::SHADOW_APPLY_FRAG)?;

        let comp_push_size = std::mem::size_of::<ComputeDimsPush>() as u32;
        let oit_resolve_pipe = vk.create_compute_pipeline(
            shaders::OIT_RESOLVE_COMP,
            &[
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ],
            comp_push_size,
        )?;
        let fxaa_pipe = vk.create_compute_pipeline(
            shaders::FXAA_COMP,
            &[
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ],
            comp_push_size,
        )?;
        let present_pipe = vk.create_compute_pipeline(
            shaders::PRESENT_COMP,
            &[
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ],
            comp_push_size,
        )?;

        let mut samplers = HashMap::new();
        let default_sampler = vk.create_sampler(false, 1)?;
        samplers.insert((false, 1), default_sampler);

        let fog_ubo = vk.create_buffer(
            512,
            vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::DeviceLocal,
        )?;
        let make_render_slot = |vk: &VkContext| -> Result<RenderSlot, String> {
            Ok(RenderSlot {
                upload_staging: vk.create_buffer(
                    4 * 1024 * 1024,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                    BufferMem::HostUpload,
                )?,
                vtx_buf: vk.create_buffer(
                    256 * 1024,
                    vk::BufferUsageFlags::VERTEX_BUFFER,
                    BufferMem::HostUpload,
                )?,
                idx_buf: vk.create_buffer(
                    64 * 1024,
                    vk::BufferUsageFlags::INDEX_BUFFER,
                    BufferMem::HostUpload,
                )?,
                mod_vtx_buf: vk.create_buffer(
                    64 * 1024,
                    vk::BufferUsageFlags::VERTEX_BUFFER,
                    BufferMem::HostUpload,
                )?,
                retired_textures: Vec::new(),
            })
        };
        let mut render_slots = [make_render_slot(&vk)?, make_render_slot(&vk)?];

        // Create & initialize 1x1 white fallback texture and zeroed Fog UBO.
        let mut dummy_tex = vk.create_image_2d(
            1,
            1,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
        )?;
        render_slots[0].upload_staging.copy_from_bytes(&[255, 255, 255, 255]);
        vk.begin_slot(0, 10_000_000_000)?;
        vk.cmd_upload_image_2d(&render_slots[0].upload_staging, &mut dummy_tex);
        vk.cmd_transition_image(
            &mut dummy_tex,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        vk.cmd_fill_buffer(&fog_ubo, 0);
        vk.cmd_memory_barrier(
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::UNIFORM_READ,
        );
        vk.submit_slot_and_wait(0)?;

        let dummy_desc_set = vk.alloc_descriptor_set(tex_fog_set_layout)?;
        vk.update_tex_fog_set(dummy_desc_set, &dummy_tex, default_sampler, &fog_ubo);

        // Initial 640x480 render targets.
        let (base_w, base_h, scaled_w, scaled_h) = (640, 480, 640, 480);
        let color_img = create_color_target(&vk, scaled_w, scaled_h)?;
        let post_img = create_color_target(&vk, scaled_w, scaled_h)?;
        let depth_stencil_img = create_depth_target(&vk, scaled_w, scaled_h)?;
        let framebuffer = vk.create_framebuffer(render_pass, &color_img, &depth_stencil_img)?;
        let readback_1x_img = create_color_target(&vk, base_w, base_h)?;
        let readback_1x_buf = vk.create_buffer(
            u64::from(base_w) * u64::from(base_h) * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::HostReadback,
        )?;
        let readback_full_buf = vk.create_buffer(
            u64::from(scaled_w) * u64::from(scaled_h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::TRANSFER_SRC,
            BufferMem::HostReadback,
        )?;

        let oit_max_nodes =
            (scaled_w * scaled_h).saturating_mul(OIT_AVG_LAYERS).min(OIT_MAX_NODES_CAP);
        let oit_counter = vk.create_buffer(
            16,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::DeviceLocal,
        )?;
        let oit_heads = vk.create_buffer(
            u64::from(scaled_w) * u64::from(scaled_h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            BufferMem::DeviceLocal,
        )?;
        let oit_nodes = vk.create_buffer(
            u64::from(oit_max_nodes) * 16,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            BufferMem::DeviceLocal,
        )?;

        let oit_capture_set = vk.alloc_descriptor_set(oit_capture_set_layout)?;
        vk.update_oit_capture_set(oit_capture_set, &oit_counter, &oit_heads, &oit_nodes);
        let oit_resolve_set = vk.alloc_descriptor_set(oit_resolve_pipe.desc_layout)?;
        vk.update_oit_resolve_set(oit_resolve_set, &color_img, &oit_heads, &oit_nodes);
        let fxaa_set = vk.alloc_descriptor_set(fxaa_pipe.desc_layout)?;
        vk.update_fxaa_set(fxaa_set, &color_img, &post_img);
        let present_readback_set = vk.alloc_present_descriptor_set(
            present_pipe.desc_layout,
            &color_img,
            &readback_full_buf,
        )?;

        #[cfg(any(target_os = "android", target_os = "macos"))]
        let pictures = vk.picture_ring();
        Ok(Self {
            vk,
            render_pass,
            tex_fog_set_layout,
            oit_capture_set_layout,
            gfx_layout,
            oit_gfx_layout,
            pvr_vert,
            pvr_frag,
            oit_frag,
            modvol_vert,
            modvol_frag,
            fullscreen_vert,
            shadow_frag,
            pipelines: HashMap::new(),
            oit_resolve_pipe,
            fxaa_pipe,
            present_pipe,
            samplers,
            fog_ubo,
            last_fog_table: [0; 128],
            fog_ubo_init: true,
            dummy_tex,
            dummy_desc_set,
            gpu_textures: HashMap::new(),
            tex_clock: 0,
            prev_frame_start_clock: 0,
            tex_staging_scratch: Vec::new(),
            render_slots,
            render_slot_idx: 0,
            aux_slot_idx: 0,
            scratch: FrameScratch::default(),
            base_w,
            base_h,
            scaled_w,
            scaled_h,
            color_img,
            post_img,
            depth_stencil_img,
            framebuffer,
            readback_1x_img,
            readback_1x_buf,
            readback_full_buf,
            oit_counter,
            oit_heads,
            oit_nodes,
            oit_max_nodes,
            oit_capture_set,
            oit_resolve_set,
            fxaa_set,
            present_readback_set,
            final_in_post: false,
            active_is_display: true,
            rtt_targets: None,
            #[cfg(unix)]
            shared_ring: SharedRing::new(),
            #[cfg(unix)]
            dmabuf_ring: DmabufRing::new(),
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures,
        })
    }

    pub(crate) fn output_dimensions(&self) -> (u32, u32) {
        (self.scaled_w, self.scaled_h)
    }

    #[inline]
    fn next_aux_slot(&mut self) -> usize {
        let slot = AUX_SLOT_BASE + self.aux_slot_idx;
        self.aux_slot_idx = (self.aux_slot_idx + 1) % AUX_SLOT_COUNT;
        slot
    }

    fn drain_retired_for_slot(&mut self, slot_idx: usize) {
        for (desc_sets, img) in self.render_slots[slot_idx].retired_textures.drain(..) {
            for ds in desc_sets.into_iter().flatten() {
                self.vk.free_descriptor_set(ds);
            }
            self.vk.destroy_image(img);
        }
    }

    pub(crate) fn wait_all_idle(&mut self) {
        self.vk.wait_idle_and_clear_slots();
        for i in 0..FRAMES_IN_FLIGHT {
            self.drain_retired_for_slot(i);
        }
    }

    fn ensure_targets(
        &mut self,
        base_w: u32,
        base_h: u32,
        scaled_w: u32,
        scaled_h: u32,
    ) -> Result<(), String> {
        let base_w = base_w.clamp(1, 1024);
        let base_h = base_h.clamp(1, 1024);
        let scaled_w = scaled_w.clamp(1, 4096);
        let scaled_h = scaled_h.clamp(1, 4096);

        if self.base_w == base_w
            && self.base_h == base_h
            && self.scaled_w == scaled_w
            && self.scaled_h == scaled_h
        {
            return Ok(());
        }

        self.wait_all_idle();
        let old_fb = self.framebuffer;
        let old_color = std::mem::replace(
            &mut self.color_img,
            create_color_target(&self.vk, scaled_w, scaled_h)?,
        );
        let old_post = std::mem::replace(
            &mut self.post_img,
            create_color_target(&self.vk, scaled_w, scaled_h)?,
        );
        let old_depth = std::mem::replace(
            &mut self.depth_stencil_img,
            create_depth_target(&self.vk, scaled_w, scaled_h)?,
        );
        self.framebuffer = self.vk.create_framebuffer(
            self.render_pass,
            &self.color_img,
            &self.depth_stencil_img,
        )?;
        let old_rb1 = std::mem::replace(
            &mut self.readback_1x_img,
            create_color_target(&self.vk, base_w, base_h)?,
        );
        let old_rb1_buf = std::mem::replace(
            &mut self.readback_1x_buf,
            self.vk.create_buffer(
                u64::from(base_w) * u64::from(base_h) * 4,
                vk::BufferUsageFlags::TRANSFER_DST,
                BufferMem::HostReadback,
            )?,
        );
        let old_rbf_buf = std::mem::replace(
            &mut self.readback_full_buf,
            self.vk.create_buffer(
                u64::from(scaled_w) * u64::from(scaled_h) * 4,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                BufferMem::HostReadback,
            )?,
        );

        let oit_max_nodes =
            (scaled_w * scaled_h).saturating_mul(OIT_AVG_LAYERS).min(OIT_MAX_NODES_CAP);
        let old_heads = std::mem::replace(
            &mut self.oit_heads,
            self.vk.create_buffer(
                u64::from(scaled_w) * u64::from(scaled_h) * 4,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                BufferMem::DeviceLocal,
            )?,
        );
        let old_nodes = std::mem::replace(
            &mut self.oit_nodes,
            self.vk.create_buffer(
                u64::from(oit_max_nodes) * 16,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                BufferMem::DeviceLocal,
            )?,
        );

        self.vk.destroy_framebuffer(old_fb);
        self.vk.destroy_image(old_color);
        self.vk.destroy_image(old_post);
        self.vk.destroy_image(old_depth);
        self.vk.destroy_image(old_rb1);
        self.vk.destroy_buffer(old_rb1_buf);
        self.vk.destroy_buffer(old_rbf_buf);
        self.vk.destroy_buffer(old_heads);
        self.vk.destroy_buffer(old_nodes);

        self.base_w = base_w;
        self.base_h = base_h;
        self.scaled_w = scaled_w;
        self.scaled_h = scaled_h;
        self.oit_max_nodes = oit_max_nodes;

        self.vk.update_oit_capture_set(
            self.oit_capture_set,
            &self.oit_counter,
            &self.oit_heads,
            &self.oit_nodes,
        );
        self.vk.update_oit_resolve_set(
            self.oit_resolve_set,
            &self.color_img,
            &self.oit_heads,
            &self.oit_nodes,
        );
        self.vk.update_fxaa_set(self.fxaa_set, &self.color_img, &self.post_img);
        if self.active_is_display {
            self.rebind_present_descriptors();
        }
        Ok(())
    }

    fn swap_active_with_rtt(&mut self, rtt: &mut RttTargets) {
        std::mem::swap(&mut self.base_w, &mut rtt.base_w);
        std::mem::swap(&mut self.base_h, &mut rtt.base_h);
        std::mem::swap(&mut self.scaled_w, &mut rtt.scaled_w);
        std::mem::swap(&mut self.scaled_h, &mut rtt.scaled_h);
        std::mem::swap(&mut self.color_img, &mut rtt.color_img);
        std::mem::swap(&mut self.post_img, &mut rtt.post_img);
        std::mem::swap(&mut self.depth_stencil_img, &mut rtt.depth_stencil_img);
        std::mem::swap(&mut self.framebuffer, &mut rtt.framebuffer);
        std::mem::swap(&mut self.readback_1x_img, &mut rtt.readback_1x_img);
        std::mem::swap(&mut self.readback_1x_buf, &mut rtt.readback_1x_buf);
        std::mem::swap(&mut self.readback_full_buf, &mut rtt.readback_full_buf);
        std::mem::swap(&mut self.oit_heads, &mut rtt.oit_heads);
        std::mem::swap(&mut self.oit_nodes, &mut rtt.oit_nodes);
        std::mem::swap(&mut self.oit_max_nodes, &mut rtt.oit_max_nodes);
        std::mem::swap(&mut self.oit_capture_set, &mut rtt.oit_capture_set);
        std::mem::swap(&mut self.oit_resolve_set, &mut rtt.oit_resolve_set);
        std::mem::swap(&mut self.fxaa_set, &mut rtt.fxaa_set);
        std::mem::swap(&mut self.final_in_post, &mut rtt.final_in_post);
    }

    /// Renders an off-screen 64-bit RTT pass (`FB_W_SOF1` bit 24) at 1x resolution into
    /// dedicated RTT targets and flushes the result into 64-bit VRAM without disturbing or
    /// reallocating the presented 3D display targets.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_and_writeback_rtt(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &mut [u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &mut VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) -> Result<(), String> {
        let (_, _, _, _, base_w, base_h) = resolve_render_bounds(scene, None);
        let mut rtt = match self.rtt_targets.take() {
            Some(existing) => existing,
            None => RttTargets::new(
                &self.vk,
                self.render_pass,
                self.oit_capture_set_layout,
                &self.oit_resolve_pipe,
                &self.fxaa_pipe,
                &self.oit_counter,
                base_w,
                base_h,
            )?,
        };
        let rtt_cfg = PvrRenderConfig { render_scale: 1, fxaa: false, ..config };
        self.swap_active_with_rtt(&mut rtt);
        self.active_is_display = false;
        let res = self
            .render_scene_with_extras(scene, rtt_cfg, vram, palette, tex_cache, dirty, extras)
            .and_then(|pending| self.execute_vram_writeback(&pending, vram, dirty));
        self.active_is_display = true;
        self.swap_active_with_rtt(&mut rtt);
        self.rtt_targets = Some(rtt);
        res
    }

    fn rebind_present_descriptors(&self) {
        let src = if self.final_in_post { &self.post_img } else { &self.color_img };
        self.vk.update_present_descriptor_set(
            self.present_readback_set,
            src,
            &self.readback_full_buf,
        );
        #[cfg(unix)]
        {
            self.shared_ring.rebind_source(&self.vk, src);
            self.dmabuf_ring.rebind_source(&self.vk, src);
        }
    }

    fn ensure_host_buffer(
        vk: &VkContext,
        buf: &mut Buffer,
        needed: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<(), String> {
        if buf.size >= needed {
            return Ok(());
        }
        let next_size = needed.next_power_of_two().max(4096);
        let new_buf = vk.create_buffer(next_size, usage, BufferMem::HostUpload)?;
        let old = std::mem::replace(buf, new_buf);
        vk.destroy_buffer(old);
        Ok(())
    }

    fn get_sampler(&mut self, bilinear: bool, anisotropy: u8) -> Result<vk::Sampler, String> {
        let key = (bilinear, anisotropy.max(1));
        if let Some(&s) = self.samplers.get(&key) {
            return Ok(s);
        }
        let s = self.vk.create_sampler(key.0, key.1)?;
        self.samplers.insert(key, s);
        Ok(s)
    }

    fn get_pipeline(&mut self, kind: GraphicsPipelineKind) -> Result<vk::Pipeline, String> {
        if let Some(&p) = self.pipelines.get(&kind) {
            return Ok(p);
        }
        let layout = match kind {
            GraphicsPipelineKind::OitCapture { .. } => self.oit_gfx_layout,
            _ => self.gfx_layout,
        };
        let p = self.vk.create_graphics_pipeline(
            kind,
            self.render_pass,
            layout,
            self.pvr_vert,
            self.pvr_frag,
            self.oit_frag,
            self.modvol_vert,
            self.modvol_frag,
            self.fullscreen_vert,
            self.shadow_frag,
        )?;
        self.pipelines.insert(kind, p);
        Ok(p)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_texture(
        &mut self,
        tcw: TcwWord,
        tsp: TspWord,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
        frame_start_clock: u64,
        prev_slot: usize,
        pending_uploads: &mut Vec<(TextureCacheKey, u64)>,
    ) -> Result<vk::DescriptorSet, String> {
        let key = TextureCacheKey::new(tcw, tsp, scene.text_stride_pixels, scene.palette_format);
        let bilinear = match config.texture_filter {
            TextureFilter::Native => tsp.filter_mode != FilterMode::Point,
            TextureFilter::Bilinear => true,
            TextureFilter::Nearest => false,
        };
        let aniso = config.anisotropy.max(1);
        let sampler = self.get_sampler(bilinear, aniso)?;

        let decoded = tex_cache.get_or_decode_with_extras(
            tcw,
            tsp,
            scene.text_stride_pixels,
            scene.palette_format,
            vram,
            palette,
            dirty,
            extras,
        );
        let hash = decoded.content_hash;
        let w = decoded.width;
        let h = decoded.height;
        self.tex_clock = self.tex_clock.wrapping_add(1);
        let now = self.tex_clock;

        if let Some(entry) = self.gpu_textures.get(&key) {
            let need_wait_for_aniso = bilinear
                && entry.image.width == w
                && entry.image.height == h
                && entry.desc_set_lin.is_some()
                && entry.lin_anisotropy != aniso
                && entry.last_used > self.prev_frame_start_clock
                && self.vk.in_flight[prev_slot];
            if need_wait_for_aniso {
                self.vk.wait_slot(prev_slot, 10_000_000_000)?;
                self.drain_retired_for_slot(prev_slot);
            }
        }

        if let Some(entry) = self.gpu_textures.get_mut(&key)
            && entry.image.width == w
            && entry.image.height == h
        {
            let content_changed = entry.content_hash != hash;
            if content_changed {
                let align_pad = (4 - (self.tex_staging_scratch.len() & 3)) & 3;
                self.tex_staging_scratch.resize(self.tex_staging_scratch.len() + align_pad, 0);
                let offset = self.tex_staging_scratch.len() as u64;
                self.tex_staging_scratch.extend_from_slice(&decoded.rgba);
                entry.content_hash = hash;
                pending_uploads.push((key, offset));
            }
            entry.last_used = now;
            let ds = if bilinear {
                if let Some(ds) = entry.desc_set_lin {
                    if entry.lin_anisotropy != aniso {
                        self.vk.update_tex_fog_set(ds, &entry.image, sampler, &self.fog_ubo);
                        entry.lin_anisotropy = aniso;
                    }
                    ds
                } else {
                    let ds = self.vk.alloc_descriptor_set(self.tex_fog_set_layout)?;
                    self.vk.update_tex_fog_set(ds, &entry.image, sampler, &self.fog_ubo);
                    entry.desc_set_lin = Some(ds);
                    entry.lin_anisotropy = aniso;
                    ds
                }
            } else if let Some(ds) = entry.desc_set_near {
                ds
            } else {
                let ds = self.vk.alloc_descriptor_set(self.tex_fog_set_layout)?;
                self.vk.update_tex_fog_set(ds, &entry.image, sampler, &self.fog_ubo);
                entry.desc_set_near = Some(ds);
                ds
            };
            return Ok(ds);
        }

        // Evict LRU GPU texture from an earlier frame if cache is full, deferring
        // destruction until `prev_slot` finishes if it may still reference the texture.
        if self.gpu_textures.len() >= MAX_GPU_TEXTURES
            && !self.gpu_textures.contains_key(&key)
            && let Some(&evict_key) = self
                .gpu_textures
                .iter()
                .filter(|(_, e)| e.last_used <= frame_start_clock)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k)
            && let Some(evicted) = self.gpu_textures.remove(&evict_key)
        {
            let sets = [evicted.desc_set_near, evicted.desc_set_lin];
            if self.vk.in_flight[prev_slot] && evicted.last_used > self.prev_frame_start_clock {
                self.render_slots[prev_slot].retired_textures.push((sets, evicted.image));
            } else {
                for ds in sets.into_iter().flatten() {
                    self.vk.free_descriptor_set(ds);
                }
                self.vk.destroy_image(evicted.image);
            }
        }

        // Replace stale entry if dimensions changed.
        if let Some(old) = self.gpu_textures.remove(&key) {
            let sets = [old.desc_set_near, old.desc_set_lin];
            if old.last_used > frame_start_clock {
                self.wait_all_idle();
                for ds in sets.into_iter().flatten() {
                    self.vk.free_descriptor_set(ds);
                }
                self.vk.destroy_image(old.image);
            } else if self.vk.in_flight[prev_slot] && old.last_used > self.prev_frame_start_clock {
                self.render_slots[prev_slot].retired_textures.push((sets, old.image));
            } else {
                for ds in sets.into_iter().flatten() {
                    self.vk.free_descriptor_set(ds);
                }
                self.vk.destroy_image(old.image);
            }
        }

        let align_pad = (4 - (self.tex_staging_scratch.len() & 3)) & 3;
        self.tex_staging_scratch.resize(self.tex_staging_scratch.len() + align_pad, 0);
        let offset = self.tex_staging_scratch.len() as u64;
        self.tex_staging_scratch.extend_from_slice(&decoded.rgba);

        let image = self.vk.create_image_2d(
            w,
            h,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
        )?;
        let desc_set = self.vk.alloc_descriptor_set(self.tex_fog_set_layout)?;
        self.vk.update_tex_fog_set(desc_set, &image, sampler, &self.fog_ubo);
        let (desc_set_near, desc_set_lin) =
            if bilinear { (None, Some(desc_set)) } else { (Some(desc_set), None) };
        self.gpu_textures.insert(
            key,
            CachedGpuTex {
                image,
                content_hash: hash,
                desc_set_near,
                desc_set_lin,
                lin_anisotropy: aniso,
                last_used: now,
            },
        );
        pending_uploads.push((key, offset));
        Ok(desc_set)
    }

    /// Renders a complete [`PvrScene`] asynchronously on the Vulkan GPU with
    /// 2-in-flight command/buffer pipelining, returning a [`PendingVramWriteback`]
    /// handle so 1x GPU->VRAM readback is deferred until actually needed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_scene_with_extras(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) -> Result<PendingVramWriteback, String> {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        let res = self.render_scene_inner(
            scene,
            config,
            vram,
            palette,
            tex_cache,
            dirty,
            extras,
            &mut scratch,
        );
        self.scratch = scratch;
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn render_scene_inner(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
        scratch: &mut FrameScratch,
    ) -> Result<PendingVramWriteback, String> {
        let ws_scale = extras.widescreen_scale();
        let (min_x, max_x, min_y, max_y, base_w, base_h) = resolve_render_bounds(scene, ws_scale);
        let scale = u32::from(config.render_scale.clamp(1, 8));
        let scaled_w = (base_w * scale).min(4096);
        let scaled_h = (base_h * scale).min(4096);
        let eff_scale_x = scaled_w as f32 / base_w as f32;

        self.ensure_targets(base_w, base_h, scaled_w, scaled_h)?;

        // If FXAA output target switches between `color_img` and `post_img`, wait
        // idle before updating presentation descriptor sets to keep validation spotless.
        if self.final_in_post != config.fxaa {
            self.wait_all_idle();
            self.final_in_post = config.fxaa;
            if self.active_is_display {
                self.rebind_present_descriptors();
            }
        }

        // Acquire the next in-flight render slot (`0` or `1`), waiting ONLY if the
        // submission from 2 frames ago has not finished yet.
        let cur_slot = self.render_slot_idx;
        let prev_slot = 1 - cur_slot;
        self.render_slot_idx = prev_slot;
        self.vk.wait_slot(cur_slot, 10_000_000_000)?;
        self.drain_retired_for_slot(cur_slot);

        // Identify sprite vertices only when widescreen is active (zero cost when disabled).
        let has_ws = ws_scale.is_some();
        if has_ws {
            scratch.sprite_verts.resize(scene.vertices.len(), false);
            for g in scene
                .opaque
                .iter()
                .chain(scene.punch_through.iter())
                .chain(scene.translucent.iter())
            {
                if g.params.is_sprite {
                    let s = g.index_start as usize;
                    let e = (s + g.index_count as usize).min(scene.indices.len());
                    for &vi in &scene.indices[s..e] {
                        if let Some(slot) = scratch.sprite_verts.get_mut(vi as usize) {
                            *slot = true;
                        }
                    }
                }
            }
        }

        // Compute exact screen-linear 1/W -> [0, 1] scale for D32_SFLOAT depth.
        // A linear mapping keeps coplanar 3D geometry (decals, crosswalks, shadow
        // volumes) perfectly flat in the Vulkan depth buffer without the concave
        // curvature distortion of inv_w / (inv_w + 1).
        let mut max_inv_w = 1.0_f32;
        for v in &scene.vertices {
            if v.inv_w.is_finite() && v.inv_w > max_inv_w {
                max_inv_w = v.inv_w;
            }
        }
        for t in &scene.opaque_mod_triangles {
            for v in t.verts {
                if v[2].is_finite() && v[2] > max_inv_w {
                    max_inv_w = v[2];
                }
            }
        }
        if scene.background.present
            && scene.background.depth.is_finite()
            && scene.background.depth > max_inv_w
        {
            max_inv_w = scene.background.depth;
        }
        // Choose an exact power-of-two scale so multiplying `inv_w` and `bg.depth`
        // only shifts the IEEE-754 exponent with zero mantissa rounding, keeping
        // close-ULP depth comparisons (e.g. WinCE `1e-6` quads against 28-bit
        // `ISP_BACKGND_D`) bit-exact on `D32_SFLOAT` depth attachments.
        let max_clamped = max_inv_w.clamp(1.0, 1.0e6);
        let exp = (((max_clamped.to_bits() >> 23) & 0xFF) as i32) - 127;
        let mut inv_z_scale = 0.5_f32.powi(exp + 1);
        if max_clamped * inv_z_scale > 0.999 {
            inv_z_scale *= 0.5;
        }

        // Build GPU vertex & index arrays into persistent scratch buffers (zero heap allocs).
        let vp_w = base_w as f32;
        scratch.gpu_verts.reserve(scene.vertices.len() + 4);
        for (vi, v) in scene.vertices.iter().enumerate() {
            let x = if has_ws {
                apply_widescreen_x(v.x, v.inv_w, vp_w, scratch.sprite_verts[vi], ws_scale)
            } else {
                v.x
            };
            let ndc_z = (v.inv_w.max(0.0) * inv_z_scale).clamp(0.0, 1.0);
            scratch.gpu_verts.push(GpuVertex {
                pos_z: [x, v.y, v.inv_w, ndc_z],
                uv: [v.u, v.v, v.u1, v.v1],
                base0: v.base_color,
                off0: v.offset_color,
                base1: v.base_color1,
                off1: v.offset_color1,
            });
        }

        scratch.gpu_indices.reserve(scene.indices.len() + 6);
        let append_group = |g: &SceneDrawGroup, dst: &mut Vec<u32>| -> (u32, u32) {
            let first = dst.len() as u32;
            let s = g.index_start as usize;
            let e = (s + g.index_count as usize).min(scene.indices.len());
            let flat = !g.params.isp.gouraud || g.params.is_sprite;
            for tri in scene.indices[s..e].as_chunks::<3>().0 {
                if flat {
                    // Rotate (i2, i0, i1) so PowerVR2's last-vertex provoking becomes Vulkan's first.
                    dst.extend_from_slice(&[tri[2], tri[0], tri[1]]);
                } else {
                    dst.extend_from_slice(tri);
                }
            }
            (first, dst.len() as u32 - first)
        };

        for g in &scene.opaque {
            scratch.opaque_ranges.push(append_group(g, &mut scratch.gpu_indices));
        }
        for g in &scene.punch_through {
            scratch.pt_ranges.push(append_group(g, &mut scratch.gpu_indices));
        }
        for g in &scene.translucent {
            scratch.trans_ranges.push(append_group(g, &mut scratch.gpu_indices));
        }

        // Determine clear color & whether background plane needs a drawn full-screen quad.
        let (clear_color, bg_quad_indices) = if scene.background.present {
            let bg = &scene.background;
            let solid_untex = !bg.isp.texture
                && colors_equal(bg.vertices[0].base_color, bg.vertices[1].base_color)
                && colors_equal(bg.vertices[0].base_color, bg.vertices[2].base_color);
            if solid_untex {
                let mut c = bg.vertices[0].base_color;
                if !bg.tsp.use_alpha {
                    c[3] = 1.0;
                }
                (c, None)
            } else {
                let b_idx = scratch.gpu_verts.len() as u32;
                let z = bg.depth.max(0.0);
                let ndc_z = (z * inv_z_scale).clamp(0.0, 1.0);
                let c0 = bg.vertices[0].base_color;
                let c1 = bg.vertices[1].base_color;
                let c2 = bg.vertices[2].base_color;
                scratch.gpu_verts.push(GpuVertex {
                    pos_z: [0.0, 0.0, z, ndc_z],
                    uv: [bg.vertices[0].u, bg.vertices[0].v, 0.0, 0.0],
                    base0: c0,
                    off0: bg.vertices[0].offset_color,
                    ..Default::default()
                });
                scratch.gpu_verts.push(GpuVertex {
                    pos_z: [base_w as f32, 0.0, z, ndc_z],
                    uv: [bg.vertices[1].u, bg.vertices[1].v, 0.0, 0.0],
                    base0: c1,
                    off0: bg.vertices[1].offset_color,
                    ..Default::default()
                });
                scratch.gpu_verts.push(GpuVertex {
                    pos_z: [base_w as f32, base_h as f32, z, ndc_z],
                    uv: [bg.vertices[2].u, bg.vertices[2].v, 0.0, 0.0],
                    base0: c2,
                    off0: bg.vertices[2].offset_color,
                    ..Default::default()
                });
                scratch.gpu_verts.push(GpuVertex {
                    pos_z: [0.0, base_h as f32, z, ndc_z],
                    uv: [bg.vertices[0].u, bg.vertices[2].v, 0.0, 0.0],
                    base0: c2,
                    off0: bg.vertices[2].offset_color,
                    ..Default::default()
                });
                let first = scratch.gpu_indices.len() as u32;
                scratch.gpu_indices.extend_from_slice(&[
                    b_idx,
                    b_idx + 1,
                    b_idx + 2,
                    b_idx,
                    b_idx + 2,
                    b_idx + 3,
                ]);
                (bg.clear_color, Some((first, 6u32)))
            }
        } else {
            (scene.background.clear_color, None)
        };

        // Upload vertex, index, and modifier volume buffers into this slot's private host buffers.
        if !scratch.gpu_verts.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.render_slots[cur_slot].vtx_buf,
                std::mem::size_of_val(scratch.gpu_verts.as_slice()) as u64,
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
            self.render_slots[cur_slot].vtx_buf.copy_from_slice(&scratch.gpu_verts);
        }
        if !scratch.gpu_indices.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.render_slots[cur_slot].idx_buf,
                std::mem::size_of_val(scratch.gpu_indices.as_slice()) as u64,
                vk::BufferUsageFlags::INDEX_BUFFER,
            )?;
            self.render_slots[cur_slot].idx_buf.copy_from_slice(&scratch.gpu_indices);
        }

        for t in &scene.opaque_mod_triangles {
            for v in t.verts {
                let x = if has_ws {
                    apply_widescreen_x(v[0], v[2], vp_w, false, ws_scale)
                } else {
                    v[0]
                };
                let ndc_z = (v[2].max(0.0) * inv_z_scale).clamp(0.0, 1.0);
                scratch.mod_verts.push([x, v[1], ndc_z]);
            }
        }
        if !scratch.mod_verts.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.render_slots[cur_slot].mod_vtx_buf,
                std::mem::size_of_val(scratch.mod_verts.as_slice()) as u64,
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
            self.render_slots[cur_slot].mod_vtx_buf.copy_from_slice(&scratch.mod_verts);
        }

        // Stage all new/updated textures for batched upload inside the main frame command buffer.
        let frame_start_clock = self.tex_clock;
        self.tex_staging_scratch.clear();
        let bg_tex_set = if bg_quad_indices.is_some() && scene.background.isp.texture {
            self.prepare_texture(
                scene.background.tcw,
                scene.background.tsp,
                scene,
                config,
                vram,
                palette,
                tex_cache,
                dirty,
                extras,
                frame_start_clock,
                prev_slot,
                &mut scratch.pending_uploads,
            )?
        } else {
            self.dummy_desc_set
        };

        for g in &scene.opaque {
            let s0 = if g.params.isp.texture {
                self.prepare_texture(
                    g.params.tcw,
                    g.params.tsp,
                    scene,
                    config,
                    vram,
                    palette,
                    tex_cache,
                    dirty,
                    extras,
                    frame_start_clock,
                    prev_slot,
                    &mut scratch.pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            let s1 = if g.params.two_volume && g.params.isp.texture {
                self.prepare_texture(
                    g.params.tcw1,
                    g.params.tsp1,
                    scene,
                    config,
                    vram,
                    palette,
                    tex_cache,
                    dirty,
                    extras,
                    frame_start_clock,
                    prev_slot,
                    &mut scratch.pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            scratch.opaque_tex_sets.push(s0);
            scratch.opaque_tex1_sets.push(s1);
        }

        for g in &scene.punch_through {
            let s = if g.params.isp.texture {
                self.prepare_texture(
                    g.params.tcw,
                    g.params.tsp,
                    scene,
                    config,
                    vram,
                    palette,
                    tex_cache,
                    dirty,
                    extras,
                    frame_start_clock,
                    prev_slot,
                    &mut scratch.pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            scratch.pt_tex_sets.push(s);
        }

        for g in &scene.translucent {
            let s = if g.params.isp.texture {
                self.prepare_texture(
                    g.params.tcw,
                    g.params.tsp,
                    scene,
                    config,
                    vram,
                    palette,
                    tex_cache,
                    dirty,
                    extras,
                    frame_start_clock,
                    prev_slot,
                    &mut scratch.pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            scratch.trans_tex_sets.push(s);
        }

        if !scratch.pending_uploads.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.render_slots[cur_slot].upload_staging,
                self.tex_staging_scratch.len() as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
            )?;
            self.render_slots[cur_slot].upload_staging.copy_from_bytes(&self.tex_staging_scratch);
        }

        // Skip OIT clear/capture/resolve passes completely on frames with zero translucent triangles.
        let has_translucent_tris = scratch.trans_ranges.iter().any(|&(_, c)| c > 0);
        let use_oit = has_translucent_tris
            && scene.autosort
            && config.per_pixel_oit
            && self.vk.supports_fragment_atomics;

        // Pre-warm every graphics pipeline needed for this frame so recording is straight-line.
        let bg_pipe = if bg_quad_indices.is_some() {
            Some(self.get_pipeline(GraphicsPipelineKind::Color {
                depth_mode: DepthMode::Always,
                depth_write: false,
                culling: CullingMode::None,
                blend: None,
                mark_shadow_affected: false,
                two_volume_stencil_test: false,
            })?)
        } else {
            None
        };

        for (i, g) in scene.opaque.iter().enumerate() {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            scratch.opaque_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
                depth_mode: g.params.isp.depth_mode,
                depth_write: !g.params.isp.z_write_disable,
                culling: cull,
                blend: None,
                mark_shadow_affected: g.params.shadow_affected,
                two_volume_stencil_test: false,
            })?);
            if g.params.two_volume && !scene.opaque_modifiers.is_empty() && !scene.simple_shadow {
                let p = self.get_pipeline(GraphicsPipelineKind::Color {
                    depth_mode: DepthMode::Equal,
                    depth_write: false,
                    culling: cull,
                    blend: None,
                    mark_shadow_affected: false,
                    two_volume_stencil_test: true,
                })?;
                scratch.two_vol_pipes.push((i, p));
            }
        }

        for g in &scene.punch_through {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            scratch.pt_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
                depth_mode: g.params.isp.depth_mode,
                depth_write: !g.params.isp.z_write_disable,
                culling: cull,
                blend: None,
                mark_shadow_affected: g.params.shadow_affected,
                two_volume_stencil_test: false,
            })?);
        }

        let (mod_inc_pipe, mod_exc_pipe, cheap_shadow_pipe) = if !scene.opaque_modifiers.is_empty()
        {
            for d in &scene.opaque_modifiers {
                scratch.mod_parity_pipes.push(self.get_pipeline(
                    GraphicsPipelineKind::ModifierParity { culling: d.culling_mode },
                )?);
                let direct_pipe = match d.mode {
                    ModifierVolumeMode::Normal => vk::Pipeline::null(),
                    ModifierVolumeMode::InclusionLast => {
                        self.get_pipeline(GraphicsPipelineKind::ModifierDirect {
                            culling: d.culling_mode,
                            inclusion: true,
                        })?
                    }
                    ModifierVolumeMode::ExclusionLast => {
                        self.get_pipeline(GraphicsPipelineKind::ModifierDirect {
                            culling: d.culling_mode,
                            inclusion: false,
                        })?
                    }
                };
                scratch.mod_direct_pipes.push(direct_pipe);
            }
            (
                Some(self.get_pipeline(GraphicsPipelineKind::ModifierResolve { inclusion: true })?),
                Some(
                    self.get_pipeline(GraphicsPipelineKind::ModifierResolve { inclusion: false })?,
                ),
                if scene.simple_shadow {
                    Some(self.get_pipeline(GraphicsPipelineKind::CheapShadowApply)?)
                } else {
                    None
                },
            )
        } else {
            (None, None, None)
        };

        for g in &scene.translucent {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            if use_oit {
                scratch
                    .trans_pipes
                    .push(self.get_pipeline(GraphicsPipelineKind::OitCapture { culling: cull })?);
            } else {
                scratch.trans_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
                    depth_mode: g.params.isp.depth_mode,
                    depth_write: !g.params.isp.z_write_disable,
                    culling: cull,
                    blend: Some((g.params.tsp.src_blend, g.params.tsp.dst_blend)),
                    mark_shadow_affected: false,
                    two_volume_stencil_test: false,
                })?);
            }
        }

        // Record single async GPU submission for the entire frame.
        self.vk.begin_slot(cur_slot, 10_000_000_000)?;

        // Update device-local 512-byte Fog Table UBO inline only when changed.
        if !self.fog_ubo_init || self.last_fog_table != scene.fog_table {
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::UNIFORM_READ,
                vk::AccessFlags::TRANSFER_WRITE,
            );
            self.vk.cmd_update_buffer(&self.fog_ubo, &scene.fog_table);
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::UNIFORM_READ,
            );
            self.last_fog_table = scene.fog_table;
            self.fog_ubo_init = true;
        }

        for &(key, offset) in &scratch.pending_uploads {
            if let Some(entry) = self.gpu_textures.get_mut(&key) {
                self.vk.cmd_upload_image_2d_offset(
                    &self.render_slots[cur_slot].upload_staging,
                    offset,
                    &mut entry.image,
                );
                self.vk.cmd_transition_image(
                    &mut entry.image,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::AccessFlags::TRANSFER_WRITE,
                    vk::AccessFlags::SHADER_READ,
                );
            }
        }

        if use_oit {
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::TRANSFER_WRITE,
            );
            self.vk.cmd_fill_buffer(&self.oit_counter, 0);
            self.vk.cmd_fill_buffer(&self.oit_heads, 0xFFFF_FFFF);
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            );
        }

        let bg_depth_ndc = (scene.background.depth.max(0.0) * inv_z_scale).clamp(0.0, 1.0);
        self.vk.cmd_begin_render_pass(
            self.render_pass,
            self.framebuffer,
            scaled_w,
            scaled_h,
            clear_color,
            bg_depth_ndc,
        );
        self.color_img.layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        self.depth_stencil_img.layout = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;

        let sc_x = (min_x * scale) as i32;
        let sc_y = (min_y * scale) as i32;
        let sc_w = ((max_x - min_x + 1) * scale).min(scaled_w.saturating_sub(sc_x as u32));
        let sc_h = ((max_y - min_y + 1) * scale).min(scaled_h.saturating_sub(sc_y as u32));
        self.vk.cmd_set_viewport_scissor(scaled_w as f32, scaled_h as f32, sc_x, sc_y, sc_w, sc_h);

        let has_geom = !scratch.gpu_verts.is_empty() && !scratch.gpu_indices.is_empty();
        if has_geom {
            self.vk.cmd_bind_vertex_index(
                &self.render_slots[cur_slot].vtx_buf,
                &self.render_slots[cur_slot].idx_buf,
            );
        }

        let mut last_pipe = vk::Pipeline::null();
        let mut last_set0 = vk::DescriptorSet::null();
        let mut last_layout = vk::PipelineLayout::null();

        // 1. Optional non-solid background plane quad.
        if let (Some(pipe), Some((first, count))) = (bg_pipe, bg_quad_indices) {
            let bg_params = PolygonParams {
                isp: scene.background.isp,
                tsp: scene.background.tsp,
                tcw: scene.background.tcw,
                ..Default::default()
            };
            let pc = build_push_constants(
                scene,
                bg_params,
                base_w,
                base_h,
                eff_scale_x,
                false,
                false,
                0,
                self.oit_max_nodes,
            );
            self.vk.cmd_bind_graphics(pipe, self.gfx_layout, &[bg_tex_set]);
            last_pipe = pipe;
            last_set0 = bg_tex_set;
            last_layout = self.gfx_layout;
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 2. Opaque pass.
        for (i, g) in scene.opaque.iter().enumerate() {
            let (first, count) = scratch.opaque_ranges[i];
            if count == 0 {
                continue;
            }
            let pc = build_push_constants(
                scene,
                g.params,
                base_w,
                base_h,
                eff_scale_x,
                false,
                false,
                0,
                self.oit_max_nodes,
            );
            let pipe = scratch.opaque_pipes[i];
            let set0 = scratch.opaque_tex_sets[i];
            if pipe != last_pipe {
                self.vk.cmd_bind_graphics_pipeline(pipe);
                last_pipe = pipe;
            }
            if set0 != last_set0 || last_layout != self.gfx_layout {
                self.vk.cmd_bind_graphics_sets(self.gfx_layout, &[set0]);
                last_set0 = set0;
                last_layout = self.gfx_layout;
            }
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 3. Punch-Through pass.
        for (i, g) in scene.punch_through.iter().enumerate() {
            let (first, count) = scratch.pt_ranges[i];
            if count == 0 {
                continue;
            }
            let pc = build_push_constants(
                scene,
                g.params,
                base_w,
                base_h,
                eff_scale_x,
                true,
                false,
                0,
                self.oit_max_nodes,
            );
            let pipe = scratch.pt_pipes[i];
            let set0 = scratch.pt_tex_sets[i];
            if pipe != last_pipe {
                self.vk.cmd_bind_graphics_pipeline(pipe);
                last_pipe = pipe;
            }
            if set0 != last_set0 || last_layout != self.gfx_layout {
                self.vk.cmd_bind_graphics_sets(self.gfx_layout, &[set0]);
                last_set0 = set0;
                last_layout = self.gfx_layout;
            }
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 4. Opaque Modifier Volume pass (stencil parity -> inclusion/exclusion -> shadow/2-vol).
        if !scene.opaque_modifiers.is_empty() && !scratch.mod_verts.is_empty() {
            let base_pc = PvrPushConstants {
                vp_fog: [base_w as f32, base_h as f32, scene.fog_density, 0.0],
                fog_ram: [
                    scene.fog_col_ram[0],
                    scene.fog_col_ram[1],
                    scene.fog_col_ram[2],
                    scene.shadow_scale,
                ],
                fog_vert: [
                    scene.fog_col_vert[0],
                    scene.fog_col_vert[1],
                    scene.fog_col_vert[2],
                    eff_scale_x,
                ],
                clamp_min: scene.fog_clamp_min,
                clamp_max: scene.fog_clamp_max,
                flags: [0, 0, 0, self.oit_max_nodes],
            };

            self.vk.cmd_bind_vertex_only(&self.render_slots[cur_slot].mod_vtx_buf);
            last_pipe = vk::Pipeline::null();
            last_set0 = vk::DescriptorSet::null();
            let mut parity_dirty = false;
            for (i, d) in scene.opaque_modifiers.iter().enumerate() {
                match d.mode {
                    ModifierVolumeMode::Normal => {
                        if d.tri_count > 0 {
                            let p = scratch.mod_parity_pipes[i];
                            if p != last_pipe {
                                self.vk.cmd_bind_graphics_pipeline(p);
                                last_pipe = p;
                            }
                            self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                            self.vk.cmd_draw(d.tri_count * 3, d.first_tri * 3);
                            parity_dirty = true;
                        }
                    }
                    ModifierVolumeMode::InclusionLast | ModifierVolumeMode::ExclusionLast => {
                        let resolve_pipe = if d.mode == ModifierVolumeMode::InclusionLast {
                            mod_inc_pipe
                        } else {
                            mod_exc_pipe
                        };
                        let mut rem_first = d.first_tri;
                        let mut rem_count = d.tri_count;
                        if parity_dirty {
                            if rem_count > 0 {
                                let p = scratch.mod_parity_pipes[i];
                                if p != last_pipe {
                                    self.vk.cmd_bind_graphics_pipeline(p);
                                    last_pipe = p;
                                }
                                self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                                self.vk.cmd_draw(3, rem_first * 3);
                                rem_first += 1;
                                rem_count -= 1;
                            }
                            if let Some(p) = resolve_pipe {
                                if p != last_pipe {
                                    self.vk.cmd_bind_graphics_pipeline(p);
                                    last_pipe = p;
                                }
                                self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                                self.vk.cmd_draw(3, 0);
                            }
                            parity_dirty = false;
                        }
                        if rem_count > 0 {
                            let p = scratch.mod_direct_pipes[i];
                            if p != last_pipe {
                                self.vk.cmd_bind_graphics_pipeline(p);
                                last_pipe = p;
                            }
                            self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                            self.vk.cmd_draw(rem_count * 3, rem_first * 3);
                        }
                    }
                }
            }

            if let Some(shadow_p) = cheap_shadow_pipe {
                self.vk.cmd_bind_graphics_pipeline(shadow_p);
                last_pipe = shadow_p;
                self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                self.vk.cmd_draw(3, 0);
            } else if !scratch.two_vol_pipes.is_empty() {
                self.vk.cmd_bind_vertex_index(
                    &self.render_slots[cur_slot].vtx_buf,
                    &self.render_slots[cur_slot].idx_buf,
                );
                for &(orig_idx, pipe) in &scratch.two_vol_pipes {
                    let g = &scene.opaque[orig_idx];
                    let (first, count) = scratch.opaque_ranges[orig_idx];
                    if count == 0 {
                        continue;
                    }
                    let pc = build_push_constants(
                        scene,
                        g.params,
                        base_w,
                        base_h,
                        eff_scale_x,
                        false,
                        true,
                        0,
                        self.oit_max_nodes,
                    );
                    let set1 = scratch.opaque_tex1_sets[orig_idx];
                    if pipe != last_pipe {
                        self.vk.cmd_bind_graphics_pipeline(pipe);
                        last_pipe = pipe;
                    }
                    if set1 != last_set0 || last_layout != self.gfx_layout {
                        self.vk.cmd_bind_graphics_sets(self.gfx_layout, &[set1]);
                        last_set0 = set1;
                        last_layout = self.gfx_layout;
                    }
                    self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
                    self.vk.cmd_draw_indexed(count, first);
                }
            }
            if has_geom && has_translucent_tris {
                self.vk.cmd_bind_vertex_index(
                    &self.render_slots[cur_slot].vtx_buf,
                    &self.render_slots[cur_slot].idx_buf,
                );
            }
        }

        // 5. Translucent pass (per-pixel OIT capture OR hardware blended fallback).
        if has_translucent_tris && has_geom {
            let mut oit_set_bound = false;
            let mut draw_seq = 0u32;
            let mut sub_ranges: Vec<(u32, u32)> = Vec::new();
            for (i, g) in scene.translucent.iter().enumerate() {
                let (first, count) = scratch.trans_ranges[i];
                if count == 0 {
                    continue;
                }
                let pipe = scratch.trans_pipes[i];
                let set0 = scratch.trans_tex_sets[i];
                if pipe != last_pipe {
                    self.vk.cmd_bind_graphics_pipeline(pipe);
                    last_pipe = pipe;
                }
                if use_oit {
                    if !oit_set_bound || set0 != last_set0 || last_layout != self.oit_gfx_layout {
                        self.vk.cmd_bind_graphics_sets(
                            self.oit_gfx_layout,
                            &[set0, self.oit_capture_set],
                        );
                        last_set0 = set0;
                        last_layout = self.oit_gfx_layout;
                        oit_set_bound = true;
                    }
                    split_coplanar_oit_ranges(scene, first, g, &mut sub_ranges);
                    for &(sub_first, sub_count) in &sub_ranges {
                        let pc = build_push_constants(
                            scene,
                            g.params,
                            base_w,
                            base_h,
                            eff_scale_x,
                            false,
                            false,
                            draw_seq,
                            self.oit_max_nodes,
                        );
                        draw_seq = draw_seq.wrapping_add(1);
                        self.vk.cmd_push_pvr_constants(self.oit_gfx_layout, &pc);
                        self.vk.cmd_draw_indexed(sub_count, sub_first);
                    }
                } else {
                    if set0 != last_set0 || last_layout != self.gfx_layout {
                        self.vk.cmd_bind_graphics_sets(self.gfx_layout, &[set0]);
                        last_set0 = set0;
                        last_layout = self.gfx_layout;
                    }
                    let pc = build_push_constants(
                        scene,
                        g.params,
                        base_w,
                        base_h,
                        eff_scale_x,
                        false,
                        false,
                        draw_seq,
                        self.oit_max_nodes,
                    );
                    draw_seq = draw_seq.wrapping_add(1);
                    self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
                    self.vk.cmd_draw_indexed(count, first);
                }
            }
        }

        self.vk.cmd_end_render_pass();

        let gx = scaled_w.div_ceil(16);
        let gy = scaled_h.div_ceil(16);

        // 6. Per-pixel OIT compute resolve pass (skipped completely when no translucent triangles).
        if use_oit {
            self.vk.cmd_transition_image(
                &mut self.color_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            );
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::SHADER_READ,
            );
            let push = ComputeDimsPush { dims: [scaled_w, scaled_h, 0, 0] };
            self.vk.cmd_dispatch_compute(
                &self.oit_resolve_pipe,
                self.oit_resolve_set,
                &push,
                gx,
                gy,
            );
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ,
            );
        }

        // 7. Optional FXAA compute post-process pass.
        if config.fxaa {
            if !use_oit {
                self.vk.cmd_transition_image(
                    &mut self.color_img,
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::SHADER_READ,
                );
            }
            if self.post_img.layout != vk::ImageLayout::GENERAL {
                self.vk.cmd_transition_image(
                    &mut self.post_img,
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::AccessFlags::empty(),
                    vk::AccessFlags::SHADER_WRITE,
                );
            } else {
                // Ensure any previous frame's present/readback finished reading `post_img`.
                self.vk.cmd_memory_barrier(
                    vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ,
                    vk::AccessFlags::SHADER_WRITE,
                );
            }
            let push = ComputeDimsPush { dims: [scaled_w, scaled_h, 0, 0] };
            self.vk.cmd_dispatch_compute(&self.fxaa_pipe, self.fxaa_set, &push, gx, gy);
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ,
            );
        } else if !use_oit {
            // Transition `color_img` directly to GENERAL for downstream present / lazy readback.
            self.vk.cmd_transition_image(
                &mut self.color_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ,
            );
        }

        // Submit asynchronously without blocking CPU or performing synchronous VRAM readback!
        self.vk.submit_slot_async(cur_slot)?;
        self.prev_frame_start_clock = frame_start_clock;

        Ok(PendingVramWriteback::from_scene(scene, min_x, max_x, min_y, max_y, base_w, base_h))
    }

    /// Executes a deferred 1x GPU->VRAM framebuffer writeback synchronously on demand
    /// (only invoked for Render-To-Texture, SH-4 CPU VRAM reads overlapping `FB_W_SOF`,
    /// savestate capture, or explicit [`crate::VulkanPvrBackend::flush_vram_writeback`]).
    pub(crate) fn execute_vram_writeback(
        &mut self,
        pending: &PendingVramWriteback,
        vram: &mut [u8],
        dirty: &mut VramDirtyTracker,
    ) -> Result<(), String> {
        let base_w = self.base_w;
        let base_h = self.base_h;
        if base_w != pending.base_w || base_h != pending.base_h {
            return Ok(());
        }
        let slot = self.next_aux_slot();
        self.vk.begin_slot(slot, 10_000_000_000)?;

        if self.scaled_w == base_w && self.scaled_h == base_h {
            let final_img =
                if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
            self.vk.cmd_copy_image_to_buffer(final_img, &self.readback_1x_buf);
            self.vk.cmd_transition_image(
                final_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::TRANSFER_READ,
                vk::AccessFlags::SHADER_READ,
            );
        } else {
            if self.final_in_post {
                self.vk.cmd_blit_image_2d(&mut self.post_img, &mut self.readback_1x_img);
            } else {
                self.vk.cmd_blit_image_2d(&mut self.color_img, &mut self.readback_1x_img);
            }
            self.vk.cmd_copy_image_to_buffer(&mut self.readback_1x_img, &self.readback_1x_buf);
            let final_img =
                if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
            self.vk.cmd_transition_image(
                final_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::TRANSFER_READ,
                vk::AccessFlags::SHADER_READ,
            );
        }

        self.vk.cmd_memory_barrier(
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::HOST,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::HOST_READ,
        );
        self.vk.submit_slot_and_wait(slot)?;

        if let Some(rgba_1x) = self.readback_1x_buf.as_slice() {
            pack_rgba_to_vram(rgba_1x, pending, vram, dirty);
        }
        Ok(())
    }

    /// Uploads a direct 2D CPU framebuffer (RGBA8) into the Vulkan display image
    /// so BIOS/2D screens present seamlessly via Vulkan readback, `SharedPresent`,
    /// or `DmabufFrame`.
    pub(crate) fn upload_2d_frame(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let w = width.clamp(1, 1024);
        let h = height.clamp(1, 1024);
        let expected = (w * h * 4) as usize;
        if rgba.len() < expected {
            return Ok(());
        }
        self.ensure_targets(w, h, w, h)?;
        if self.final_in_post {
            self.wait_all_idle();
            self.final_in_post = false;
            self.rebind_present_descriptors();
        }
        let cur_slot = self.render_slot_idx;
        self.render_slot_idx = 1 - cur_slot;
        self.vk.wait_slot(cur_slot, 10_000_000_000)?;
        self.drain_retired_for_slot(cur_slot);

        Self::ensure_host_buffer(
            &self.vk,
            &mut self.render_slots[cur_slot].upload_staging,
            expected as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        self.render_slots[cur_slot].upload_staging.copy_from_bytes(&rgba[..expected]);

        self.vk.begin_slot(cur_slot, 10_000_000_000)?;
        self.vk
            .cmd_upload_image_2d(&self.render_slots[cur_slot].upload_staging, &mut self.color_img);
        self.vk.cmd_transition_image(
            &mut self.color_img,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        self.vk.submit_slot_async(cur_slot)?;
        Ok(())
    }

    /// Reads out the latest high-resolution rendered RGBA8 frame to CPU memory.
    pub(crate) fn read_frame_rgba(&mut self, out: &mut PvrFrame) -> Result<(), String> {
        let w = self.scaled_w;
        let h = self.scaled_h;
        let gx = w.div_ceil(16);
        let gy = h.div_ceil(16);

        let slot = self.next_aux_slot();
        self.vk.begin_slot(slot, 10_000_000_000)?;
        let src = if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
        self.vk.cmd_transition_image(
            src,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        let push = ComputeDimsPush { dims: [w, h, w, 0] };
        self.vk.cmd_dispatch_compute(&self.present_pipe, self.present_readback_set, &push, gx, gy);
        self.vk.cmd_memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::HOST,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::HOST_READ,
        );
        self.vk.submit_slot_and_wait(slot)?;

        out.width = w;
        out.height = h;
        let byte_len = (w * h * 4) as usize;
        if out.rgba.len() != byte_len {
            out.rgba.resize(byte_len, 0);
        }
        if let Some(src_bytes) = self.readback_full_buf.as_slice() {
            out.rgba.copy_from_slice(&src_bytes[..byte_len]);
        }
        Ok(())
    }

    /// Copies the latest high-resolution rendered RGBA8 frame directly into a
    /// caller-provided destination slice (such as `forge-app`'s mapped
    /// `Screen::pixels(w, h)` Metal unified-memory buffer), avoiding intermediate
    /// `Vec<u8>` bounce copies.
    pub(crate) fn read_frame_rgba_into(&mut self, dst: &mut [u8]) -> Result<(u32, u32), String> {
        let w = self.scaled_w;
        let h = self.scaled_h;
        let byte_len = (w * h * 4) as usize;
        if dst.len() < byte_len {
            return Err(format!(
                "destination RGBA slice too small: got {} bytes, need {} ({w}x{h})",
                dst.len(),
                byte_len
            ));
        }
        let gx = w.div_ceil(16);
        let gy = h.div_ceil(16);

        let slot = self.next_aux_slot();
        self.vk.begin_slot(slot, 10_000_000_000)?;
        let src = if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
        self.vk.cmd_transition_image(
            src,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        let push = ComputeDimsPush { dims: [w, h, w, 0] };
        self.vk.cmd_dispatch_compute(&self.present_pipe, self.present_readback_set, &push, gx, gy);
        self.vk.cmd_memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::HOST,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::HOST_READ,
        );
        self.vk.submit_slot_and_wait(slot)?;

        if let Some(src_bytes) = self.readback_full_buf.as_slice() {
            dst[..byte_len].copy_from_slice(&src_bytes[..byte_len]);
        }
        Ok((w, h))
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) const fn shows_pictures(&self) -> bool {
        self.pictures.is_some()
    }

    /// The picture, for the system to show from where it is, or `None` while all are shown or wait
    /// to be.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn present_picture(&mut self) -> Result<Option<forge_gpu_picture::Frame>, String> {
        let (w, h) = (self.scaled_w, self.scaled_h);
        let ring = self.pictures.as_mut().ok_or("the GPU shares no pictures")?;
        let Some(target) = ring.begin((w, h))? else { return Ok(None) };
        let slot = self.next_aux_slot();
        self.vk.begin_slot(slot, 2_000_000_000)?;
        let src = if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
        self.vk.cmd_transition_image(
            src,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        // The buffer that the picture before was copied from.
        self.vk.cmd_memory_barrier(
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::TRANSFER_READ,
            vk::AccessFlags::SHADER_WRITE,
        );
        let push = ComputeDimsPush { dims: [w, h, w, 0] };
        self.vk.cmd_dispatch_compute(
            &self.present_pipe,
            self.present_readback_set,
            &push,
            w.div_ceil(16),
            h.div_ceil(16),
        );
        self.vk.cmd_memory_barrier(
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::TRANSFER_READ,
        );
        let ring = self.pictures.as_mut().ok_or("the GPU shares no pictures")?;
        self.vk.cmd_copy_to_picture(ring, &target, &self.readback_full_buf);
        self.vk.submit_slot_with_semaphores_async(slot, target.wait, target.signal)?;
        // The compositor waits for Android's fence. An `IOSurface` has none.
        #[cfg(target_os = "macos")]
        self.vk.wait_slot(slot, 2_000_000_000)?;
        ring.finish(target).map(Some)
    }

    #[cfg(unix)]
    pub(crate) fn mark_shared_released(&mut self, released_ids: &[u32]) {
        self.shared_ring.mark_released(released_ids);
    }

    #[cfg(unix)]
    pub(crate) fn mark_dmabuf_released(&mut self, released_ids: &[u32]) {
        self.dmabuf_ring.mark_released(released_ids);
    }

    #[cfg(unix)]
    pub(crate) fn present_shared(&mut self) -> Result<Option<SharedPresent>, String> {
        if !self.vk.can_export_shared {
            return Ok(None);
        }
        let w = self.scaled_w;
        let h = self.scaled_h;
        let stride = w * 4;
        let needed = u64::from(stride) * u64::from(h);
        let src_ref = if self.final_in_post { &self.post_img } else { &self.color_img };
        let new_buffers =
            self.shared_ring.ensure_capacity(&self.vk, needed, &self.present_pipe, src_ref)?;
        if !new_buffers.is_empty() {
            self.vk.in_flight.fill(false);
        }

        let Some((id, set, wait_sem, signal_sem)) = self.shared_ring.try_next_slot() else {
            return Ok(None);
        };
        let slot = self.next_aux_slot();
        // Bounded 2s wait on the recycled present command buffer from 3 frames ago so a
        // stalled host release semaphore can never wedge a process.
        self.vk.begin_slot(slot, 2_000_000_000)?;
        let src = if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
        self.vk.cmd_transition_image(
            src,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        let push = ComputeDimsPush { dims: [w, h, w, 0] };
        self.vk.cmd_dispatch_compute(
            &self.present_pipe,
            set,
            &push,
            w.div_ceil(16),
            h.div_ceil(16),
        );
        self.vk.submit_slot_with_semaphores_async(slot, wait_sem, Some(signal_sem))?;

        Ok(Some(SharedPresent {
            new_buffers,
            frame: SharedFrame { id, size: (w, h), offset: 0, stride },
        }))
    }

    #[cfg(unix)]
    pub(crate) fn present_dmabuf(&mut self) -> Result<Option<DmabufFrame>, String> {
        if !self.vk.can_export_dmabuf {
            return Ok(None);
        }
        let w = self.scaled_w;
        let h = self.scaled_h;
        // 256-byte row alignment for VA-API / NVENC / DRM PRIME zero-copy consumers.
        let stride = (w * 4).next_multiple_of(256);
        let stride_u32 = stride / 4;
        let needed = u64::from(stride) * u64::from(h);
        let src_ref = if self.final_in_post { &self.post_img } else { &self.color_img };
        self.dmabuf_ring.ensure_capacity(&self.vk, needed, &self.present_pipe, src_ref)?;

        let Some((id, fd, set)) = self.dmabuf_ring.try_next_slot()? else {
            return Ok(None);
        };
        let slot = self.next_aux_slot();
        self.vk.begin_slot(slot, 10_000_000_000)?;
        let src = if self.final_in_post { &mut self.post_img } else { &mut self.color_img };
        self.vk.cmd_transition_image(
            src,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        let push = ComputeDimsPush { dims: [w, h, stride_u32, 0] };
        self.vk.cmd_dispatch_compute(
            &self.present_pipe,
            set,
            &push,
            w.div_ceil(16),
            h.div_ceil(16),
        );
        self.vk.submit_slot_and_wait(slot)?;

        Ok(Some(DmabufFrame { id, fd, size: (w, h), offset: 0, stride }))
    }
}

impl Drop for VkPvrRenderer {
    fn drop(&mut self) {
        self.wait_all_idle();
        if let Some(rtt) = self.rtt_targets.take() {
            rtt.destroy(&self.vk);
        }
        #[cfg(unix)]
        {
            self.shared_ring.destroy_all(&self.vk);
            self.dmabuf_ring.destroy_all(&self.vk);
        }
        #[cfg(any(target_os = "android", target_os = "macos"))]
        if let Some(ring) = &mut self.pictures {
            ring.destroy();
        }
        for (_, tex) in self.gpu_textures.drain() {
            for ds in [tex.desc_set_near, tex.desc_set_lin].into_iter().flatten() {
                self.vk.free_descriptor_set(ds);
            }
            self.vk.destroy_image(tex.image);
        }
        for (_, pipe) in self.pipelines.drain() {
            self.vk.destroy_pipeline(pipe);
        }
        for (_, s) in self.samplers.drain() {
            self.vk.destroy_sampler(s);
        }

        // Destroy compute pipelines & descriptor sets.
        let oit_pipe = std::mem::replace(
            &mut self.oit_resolve_pipe,
            ComputePipeline {
                pipeline: vk::Pipeline::null(),
                layout: vk::PipelineLayout::null(),
                desc_layout: vk::DescriptorSetLayout::null(),
            },
        );
        let fxaa_pipe = std::mem::replace(
            &mut self.fxaa_pipe,
            ComputePipeline {
                pipeline: vk::Pipeline::null(),
                layout: vk::PipelineLayout::null(),
                desc_layout: vk::DescriptorSetLayout::null(),
            },
        );
        let present_pipe = std::mem::replace(
            &mut self.present_pipe,
            ComputePipeline {
                pipeline: vk::Pipeline::null(),
                layout: vk::PipelineLayout::null(),
                desc_layout: vk::DescriptorSetLayout::null(),
            },
        );
        self.vk.destroy_compute_pipeline(oit_pipe);
        self.vk.destroy_compute_pipeline(fxaa_pipe);
        self.vk.destroy_compute_pipeline(present_pipe);

        self.vk.destroy_shader_module(self.pvr_vert);
        self.vk.destroy_shader_module(self.pvr_frag);
        self.vk.destroy_shader_module(self.oit_frag);
        self.vk.destroy_shader_module(self.modvol_vert);
        self.vk.destroy_shader_module(self.modvol_frag);
        self.vk.destroy_shader_module(self.fullscreen_vert);
        self.vk.destroy_shader_module(self.shadow_frag);

        self.vk.destroy_framebuffer(self.framebuffer);
        self.vk.destroy_render_pass(self.render_pass);
        self.vk.destroy_pipeline_layout(self.gfx_layout);
        self.vk.destroy_pipeline_layout(self.oit_gfx_layout);
        self.vk.destroy_descriptor_set_layout(self.tex_fog_set_layout);
        self.vk.destroy_descriptor_set_layout(self.oit_capture_set_layout);

        let dummy_img = |aspect| Image2D {
            handle: vk::Image::null(),
            view: vk::ImageView::null(),
            memory: vk::DeviceMemory::null(),
            width: 0,
            height: 0,
            aspect,
            layout: vk::ImageLayout::UNDEFINED,
        };
        let dummy_buf = || {
            self.vk.create_buffer(16, vk::BufferUsageFlags::TRANSFER_DST, BufferMem::DeviceLocal)
        };
        // Destroy images & buffers directly without reallocating.
        let color = std::mem::replace(&mut self.color_img, dummy_img(vk::ImageAspectFlags::COLOR));
        let post = std::mem::replace(&mut self.post_img, dummy_img(vk::ImageAspectFlags::COLOR));
        let depth =
            std::mem::replace(&mut self.depth_stencil_img, dummy_img(vk::ImageAspectFlags::DEPTH));
        let rb1 =
            std::mem::replace(&mut self.readback_1x_img, dummy_img(vk::ImageAspectFlags::COLOR));
        let dtex = std::mem::replace(&mut self.dummy_tex, dummy_img(vk::ImageAspectFlags::COLOR));
        self.vk.destroy_image(color);
        self.vk.destroy_image(post);
        self.vk.destroy_image(depth);
        self.vk.destroy_image(rb1);
        self.vk.destroy_image(dtex);

        // Take ownership of buffers via helper swap onto temporary null buffers.
        let _ = dummy_buf;
        destroy_buf_in_place(&self.vk, &mut self.fog_ubo);
        for slot in &mut self.render_slots {
            destroy_buf_in_place(&self.vk, &mut slot.upload_staging);
            destroy_buf_in_place(&self.vk, &mut slot.vtx_buf);
            destroy_buf_in_place(&self.vk, &mut slot.idx_buf);
            destroy_buf_in_place(&self.vk, &mut slot.mod_vtx_buf);
        }
        destroy_buf_in_place(&self.vk, &mut self.readback_1x_buf);
        destroy_buf_in_place(&self.vk, &mut self.readback_full_buf);
        destroy_buf_in_place(&self.vk, &mut self.oit_counter);
        destroy_buf_in_place(&self.vk, &mut self.oit_heads);
        destroy_buf_in_place(&self.vk, &mut self.oit_nodes);
    }
}

fn destroy_buf_in_place(vk: &VkContext, slot: &mut Buffer) {
    if slot.handle == vk::Buffer::null() {
        return;
    }
    let taken = std::mem::replace(slot, Buffer::null());
    vk.destroy_buffer(taken);
}

fn create_color_target(vk: &VkContext, width: u32, height: u32) -> Result<Image2D, String> {
    vk.create_image_2d(
        width,
        height,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::STORAGE
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::SAMPLED,
        vk::ImageAspectFlags::COLOR,
    )
}

fn create_depth_target(vk: &VkContext, width: u32, height: u32) -> Result<Image2D, String> {
    vk.create_image_2d(
        width,
        height,
        vk.depth_stencil_format,
        vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
        vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_push_constants(
    scene: &PvrScene,
    params: PolygonParams,
    base_w: u32,
    base_h: u32,
    render_scale: f32,
    punch_through: bool,
    two_volume_pass: bool,
    draw_seq: u32,
    oit_max_nodes: u32,
) -> PvrPushConstants {
    let tsp = if two_volume_pass { params.tsp1 } else { params.tsp };
    let mut f = 0u32;
    if params.isp.texture {
        f |= 1 << 0;
    }
    if params.isp.offset {
        f |= 1 << 1;
    }
    if tsp.use_alpha {
        f |= 1 << 2;
    }
    if tsp.ignore_tex_alpha {
        f |= 1 << 3;
    }
    if tsp.color_clamp {
        f |= 1 << 4;
    }
    if punch_through {
        f |= 1 << 5;
    }
    if tsp.flip_u {
        f |= 1 << 6;
    }
    if tsp.flip_v {
        f |= 1 << 7;
    }
    if tsp.clamp_u {
        f |= 1 << 8;
    }
    if tsp.clamp_v {
        f |= 1 << 9;
    }
    if params.shadow_affected {
        f |= 1 << 10;
    }
    if params.two_volume {
        f |= 1 << 11;
    }
    if !params.isp.gouraud || params.is_sprite {
        f |= 1 << 12;
    }
    f |= (tsp.shading_mode as u32 & 3) << 13;
    f |= (tsp.fog_mode as u32 & 3) << 15;
    f |= (params.user_clip_mode as u32 & 3) << 17;
    if two_volume_pass {
        f |= 1 << 19;
    }

    let r = params.user_clip_rect;
    let clip_packed = (r.min_x & 0xFF)
        | ((r.min_y & 0xFF) << 8)
        | ((r.max_x & 0xFF) << 16)
        | ((r.max_y & 0xFF) << 24);

    let oit_meta = (tsp.src_blend as u32 & 7)
        | ((tsp.dst_blend as u32 & 7) << 3)
        | (u32::from(tsp.src_select) << 6)
        | (u32::from(tsp.dst_select) << 7)
        | ((draw_seq & 0xFFFF) << 8);

    PvrPushConstants {
        vp_fog: [
            base_w as f32,
            base_h as f32,
            scene.fog_density,
            f32::from(scene.pt_alpha_ref) / 255.0,
        ],
        fog_ram: [
            scene.fog_col_ram[0],
            scene.fog_col_ram[1],
            scene.fog_col_ram[2],
            scene.shadow_scale,
        ],
        fog_vert: [
            scene.fog_col_vert[0],
            scene.fog_col_vert[1],
            scene.fog_col_vert[2],
            render_scale,
        ],
        clamp_min: scene.fog_clamp_min,
        clamp_max: scene.fog_clamp_max,
        flags: [f, clip_packed, oit_meta, oit_max_nodes],
    }
}

#[inline]
fn colors_equal(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-6
        && (a[1] - b[1]).abs() < 1e-6
        && (a[2] - b[2]).abs() < 1e-6
        && (a[3] - b[3]).abs() < 1e-6
}

fn pack_rgba_to_vram(
    rgba_1x: &[u8],
    pending: &PendingVramWriteback,
    vram: &mut [u8],
    dirty: &mut VramDirtyTracker,
) {
    let fb_w = pending.base_w as usize;
    let min_x = pending.min_x as usize;
    let max_x = pending.max_x as usize;
    let min_y = pending.min_y as usize;
    let max_y = pending.max_y as usize;
    let ctrl: FbWriteCtrl = pending.fb_w_ctrl;
    let bpp = ctrl.pack_mode.bytes_per_pixel();
    let clip_w = max_x - min_x + 1;
    let clip_h = max_y - min_y + 1;
    let row_bytes = clip_w * bpp;
    let stride =
        if pending.fb_w_linestride_bytes > 0 { pending.fb_w_linestride_bytes } else { fb_w * bpp };
    let sof1 = pending.fb_w_sof1;
    let sof2 = pending.fb_w_sof2;
    let is_64bit = pending.fb_w_64bit;
    let interlace = !is_64bit && pending.scaler_interlace && sof2 != 0 && sof2 != sof1;
    let vram_mask = vram.len().saturating_sub(1);

    for y in min_y..=max_y {
        let row_addr = if interlace {
            let field_row = y >> 1;
            let base = if (y & 1) == 0 { sof1 } else { sof2 };
            base.wrapping_add((field_row * stride) as u32)
        } else {
            sof1.wrapping_add((y * stride) as u32)
        };
        let src_start = (y * fb_w + min_x) * 4;
        let src_end = src_start + clip_w * 4;
        let dst_off = (row_addr.wrapping_add((min_x * bpp) as u32) as usize) & vram_mask;
        if !is_64bit && src_end <= rgba_1x.len() && dst_off + row_bytes <= vram.len() {
            let src_row = &rgba_1x[src_start..src_end];
            let dst_row = &mut vram[dst_off..dst_off + row_bytes];
            match ctrl.pack_mode {
                FbWriteFormat::Krgb0555 => {
                    let k = u16::from(ctrl.k_val & 0x80) << 8;
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<2>().0)
                    {
                        let px = k
                            | (u16::from(px_in[0] >> 3) << 10)
                            | (u16::from(px_in[1] >> 3) << 5)
                            | u16::from(px_in[2] >> 3);
                        *px_out = px.to_le_bytes();
                    }
                }
                FbWriteFormat::Rgb565 => {
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<2>().0)
                    {
                        let px = (u16::from(px_in[0] >> 3) << 11)
                            | (u16::from(px_in[1] >> 2) << 5)
                            | u16::from(px_in[2] >> 3);
                        *px_out = px.to_le_bytes();
                    }
                }
                FbWriteFormat::Argb4444 => {
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<2>().0)
                    {
                        let px = (u16::from(px_in[3] >> 4) << 12)
                            | (u16::from(px_in[0] >> 4) << 8)
                            | (u16::from(px_in[1] >> 4) << 4)
                            | u16::from(px_in[2] >> 4);
                        *px_out = px.to_le_bytes();
                    }
                }
                FbWriteFormat::Argb1555 => {
                    let thresh = ctrl.alpha_threshold;
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<2>().0)
                    {
                        let a1 = if px_in[3] >= thresh { 0x8000u16 } else { 0 };
                        let px = a1
                            | (u16::from(px_in[0] >> 3) << 10)
                            | (u16::from(px_in[1] >> 3) << 5)
                            | u16::from(px_in[2] >> 3);
                        *px_out = px.to_le_bytes();
                    }
                }
                FbWriteFormat::Rgb888 => {
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<3>().0)
                    {
                        px_out[0] = px_in[2];
                        px_out[1] = px_in[1];
                        px_out[2] = px_in[0];
                    }
                }
                FbWriteFormat::Krgb0888 => {
                    let k = ctrl.k_val;
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0)
                    {
                        px_out[0] = px_in[2];
                        px_out[1] = px_in[1];
                        px_out[2] = px_in[0];
                        px_out[3] = k;
                    }
                }
                FbWriteFormat::Argb8888 => {
                    for (px_in, px_out) in
                        src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0)
                    {
                        px_out[0] = px_in[2];
                        px_out[1] = px_in[1];
                        px_out[2] = px_in[0];
                        px_out[3] = px_in[3];
                    }
                }
            }
            continue;
        }
        // 64-bit interleaved RTT path or wrapping fallback when a row straddles 8 MiB.
        for x in min_x..=max_x {
            let src = (y * fb_w + x) * 4;
            if src + 4 > rgba_1x.len() {
                continue;
            }
            let r = rgba_1x[src];
            let g = rgba_1x[src + 1];
            let b = rgba_1x[src + 2];
            let a = rgba_1x[src + 3];
            let dst_addr = row_addr.wrapping_add((x * bpp) as u32);
            match ctrl.pack_mode {
                FbWriteFormat::Krgb0555 => {
                    let k = u16::from(ctrl.k_val & 0x80) << 8;
                    let px = k
                        | (u16::from(r >> 3) << 10)
                        | (u16::from(g >> 3) << 5)
                        | u16::from(b >> 3);
                    if is_64bit {
                        vram_write_u16_64(vram, dst_addr, px);
                    } else {
                        vram_write_u16_32(vram, dst_addr, px);
                    }
                }
                FbWriteFormat::Rgb565 => {
                    let px =
                        (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3);
                    if is_64bit {
                        vram_write_u16_64(vram, dst_addr, px);
                    } else {
                        vram_write_u16_32(vram, dst_addr, px);
                    }
                }
                FbWriteFormat::Argb4444 => {
                    let px = (u16::from(a >> 4) << 12)
                        | (u16::from(r >> 4) << 8)
                        | (u16::from(g >> 4) << 4)
                        | u16::from(b >> 4);
                    if is_64bit {
                        vram_write_u16_64(vram, dst_addr, px);
                    } else {
                        vram_write_u16_32(vram, dst_addr, px);
                    }
                }
                FbWriteFormat::Argb1555 => {
                    let a1 = if a >= ctrl.alpha_threshold { 0x8000u16 } else { 0 };
                    let px = a1
                        | (u16::from(r >> 3) << 10)
                        | (u16::from(g >> 3) << 5)
                        | u16::from(b >> 3);
                    if is_64bit {
                        vram_write_u16_64(vram, dst_addr, px);
                    } else {
                        vram_write_u16_32(vram, dst_addr, px);
                    }
                }
                FbWriteFormat::Rgb888 => {
                    if is_64bit {
                        vram_write_u8_64(vram, dst_addr, b);
                        vram_write_u8_64(vram, dst_addr.wrapping_add(1), g);
                        vram_write_u8_64(vram, dst_addr.wrapping_add(2), r);
                    } else {
                        vram_write_u8_32(vram, dst_addr, b);
                        vram_write_u8_32(vram, dst_addr.wrapping_add(1), g);
                        vram_write_u8_32(vram, dst_addr.wrapping_add(2), r);
                    }
                }
                FbWriteFormat::Krgb0888 => {
                    let w = (u32::from(ctrl.k_val) << 24)
                        | (u32::from(r) << 16)
                        | (u32::from(g) << 8)
                        | u32::from(b);
                    if is_64bit {
                        vram_write_u32_64(vram, dst_addr, w);
                    } else {
                        vram_write_u32_32(vram, dst_addr, w);
                    }
                }
                FbWriteFormat::Argb8888 => {
                    let w = (u32::from(a) << 24)
                        | (u32::from(r) << 16)
                        | (u32::from(g) << 8)
                        | u32::from(b);
                    if is_64bit {
                        vram_write_u32_64(vram, dst_addr, w);
                    } else {
                        vram_write_u32_32(vram, dst_addr, w);
                    }
                }
            }
        }
    }

    if interlace {
        let y0 = min_y >> 1;
        let y1 = max_y >> 1;
        let start_off = (y0 * stride + min_x * bpp) as u32;
        let span = y1.saturating_sub(y0) * stride + row_bytes;
        dirty.mark_dirty_32(sof1.wrapping_add(start_off), span as u32);
        dirty.mark_dirty_32(sof2.wrapping_add(start_off), span as u32);
    } else {
        let start_off = (min_y * stride + min_x * bpp) as u32;
        let span = clip_h.saturating_sub(1) * stride + row_bytes;
        if is_64bit {
            dirty.mark_dirty_64(sof1.wrapping_add(start_off), span as u32);
        } else {
            dirty.mark_dirty_32(sof1.wrapping_add(start_off), span as u32);
        }
    }
}
