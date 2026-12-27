//! Vulkan 1.1 PowerVR2 CLX2 hardware render pipeline orchestrator.
//!
//! Drives all 5 PowerVR2 render passes (Background plane, Opaque, Punch-Through,
//! Opaque Modifier Volumes with hardware stencil, and Translucent with per-pixel
//! linked-list OIT or hardware blending), FXAA post-processing, 1x VRAM
//! writeback, direct 2D CPU framebuffer upload, and zero-copy Unix presentation.

use std::collections::HashMap;

use ash::vk;
use dc_bus::config::{PvrRenderConfig, TextureFilter};
use dc_bus::traits::PvrFrame;
use dc_pvr::{
    CullingMode, DepthMode, FbWriteCtrl, FbWriteFormat, FilterMode, ModifierVolumeMode,
    PolygonParams, PvrScene, RenderExtras, SceneDrawGroup, TcwWord, TextureCache, TextureCacheKey,
    TspWord, VramDirtyTracker, apply_widescreen_x, resolve_render_bounds, vram_write_u8_32,
    vram_write_u16_32, vram_write_u32_32,
};

use crate::shaders;
#[cfg(unix)]
use crate::share::{DmabufFrame, DmabufRing, SharedFrame, SharedPresent, SharedRing};
use crate::vulkan::{
    Buffer, BufferMem, ComputeDimsPush, ComputePipeline, GpuVertex, GraphicsPipelineKind, Image2D,
    PvrPushConstants, VkContext,
};

/// Maximum cached GPU texture images before least-recently-used eviction.
const MAX_GPU_TEXTURES: usize = 1024;

/// Average translucent OIT layers provisioned per pixel in the linked-list arena.
const OIT_AVG_LAYERS: u32 = 8;

/// Cap on OIT node pool size (~64 MiB max at 16 bytes/node).
const OIT_MAX_NODES_CAP: u32 = 4 * 1024 * 1024;

struct CachedGpuTex {
    image: Image2D,
    content_hash: u64,
    desc_set: vk::DescriptorSet,
    sampler_key: (bool, u8),
    last_used: u64,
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
    dummy_tex: Image2D,
    dummy_desc_set: vk::DescriptorSet,
    gpu_textures: HashMap<TextureCacheKey, CachedGpuTex>,
    tex_clock: u64,
    tex_staging_scratch: Vec<u8>,
    upload_staging: Buffer,
    vtx_buf: Buffer,
    idx_buf: Buffer,
    mod_vtx_buf: Buffer,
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
    #[cfg(unix)]
    shared_ring: SharedRing,
    #[cfg(unix)]
    dmabuf_ring: DmabufRing,
}

impl VkPvrRenderer {
    pub(crate) fn new() -> Result<Self, String> {
        let vk = VkContext::new()?;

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

        let fog_ubo =
            vk.create_buffer(512, vk::BufferUsageFlags::UNIFORM_BUFFER, BufferMem::HostUpload)?;
        let mut upload_staging = vk.create_buffer(
            4 * 1024 * 1024,
            vk::BufferUsageFlags::TRANSFER_SRC,
            BufferMem::HostUpload,
        )?;

        // Create & initialize 1x1 white fallback texture.
        let mut dummy_tex = vk.create_image_2d(
            1,
            1,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
        )?;
        upload_staging.copy_from_bytes(&[255, 255, 255, 255]);
        vk.begin_cmd()?;
        vk.cmd_upload_image_2d(&upload_staging, &mut dummy_tex);
        vk.cmd_transition_image(
            &mut dummy_tex,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        vk.submit_and_wait()?;

        let dummy_desc_set = vk.alloc_descriptor_set(tex_fog_set_layout)?;
        vk.update_tex_fog_set(dummy_desc_set, &dummy_tex, default_sampler, &fog_ubo);

        let vtx_buf = vk.create_buffer(
            256 * 1024,
            vk::BufferUsageFlags::VERTEX_BUFFER,
            BufferMem::HostUpload,
        )?;
        let idx_buf =
            vk.create_buffer(64 * 1024, vk::BufferUsageFlags::INDEX_BUFFER, BufferMem::HostUpload)?;
        let mod_vtx_buf = vk.create_buffer(
            64 * 1024,
            vk::BufferUsageFlags::VERTEX_BUFFER,
            BufferMem::HostUpload,
        )?;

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
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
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
            dummy_tex,
            dummy_desc_set,
            gpu_textures: HashMap::new(),
            tex_clock: 0,
            tex_staging_scratch: Vec::new(),
            upload_staging,
            vtx_buf,
            idx_buf,
            mod_vtx_buf,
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
            #[cfg(unix)]
            shared_ring: SharedRing::new(),
            #[cfg(unix)]
            dmabuf_ring: DmabufRing::new(),
        })
    }

    pub(crate) fn output_dimensions(&self) -> (u32, u32) {
        (self.scaled_w, self.scaled_h)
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

        self.vk.wait_idle();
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
        self.rebind_present_descriptors();
        Ok(())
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
        pending_uploads: &mut Vec<(TextureCacheKey, u64)>,
    ) -> Result<vk::DescriptorSet, String> {
        let key = TextureCacheKey::new(tcw, tsp, scene.text_stride_pixels, scene.palette_format);
        let bilinear = match config.texture_filter {
            TextureFilter::Native => tsp.filter_mode != FilterMode::Point,
            TextureFilter::Bilinear => true,
            TextureFilter::Nearest => false,
        };
        let sampler_key = (bilinear, config.anisotropy.max(1));
        let sampler = self.get_sampler(sampler_key.0, sampler_key.1)?;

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

        if let Some(entry) = self.gpu_textures.get_mut(&key) {
            if entry.content_hash == hash && entry.image.width == w && entry.image.height == h {
                entry.last_used = now;
                if entry.sampler_key != sampler_key {
                    self.vk.update_tex_fog_set(
                        entry.desc_set,
                        &entry.image,
                        sampler,
                        &self.fog_ubo,
                    );
                    entry.sampler_key = sampler_key;
                }
                return Ok(entry.desc_set);
            }
            if entry.image.width == w && entry.image.height == h {
                // In-place update: reuse existing VkImage & DescriptorSet without vkDeviceWaitIdle!
                let align_pad = (4 - (self.tex_staging_scratch.len() & 3)) & 3;
                self.tex_staging_scratch.resize(self.tex_staging_scratch.len() + align_pad, 0);
                let offset = self.tex_staging_scratch.len() as u64;
                self.tex_staging_scratch.extend_from_slice(&decoded.rgba);
                entry.content_hash = hash;
                entry.last_used = now;
                if entry.sampler_key != sampler_key {
                    self.vk.update_tex_fog_set(
                        entry.desc_set,
                        &entry.image,
                        sampler,
                        &self.fog_ubo,
                    );
                    entry.sampler_key = sampler_key;
                }
                pending_uploads.push((key, offset));
                return Ok(entry.desc_set);
            }
        }

        // Evict LRU GPU texture from a previous frame if cache is full (previous frame fence already done).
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
            self.vk.free_descriptor_set(evicted.desc_set);
            self.vk.destroy_image(evicted.image);
        }

        // Replace stale entry if dimensions changed (only wait_idle if already bound in this frame).
        if let Some(old) = self.gpu_textures.remove(&key) {
            if old.last_used > frame_start_clock {
                self.vk.wait_idle();
            }
            self.vk.free_descriptor_set(old.desc_set);
            self.vk.destroy_image(old.image);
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
        self.gpu_textures.insert(
            key,
            CachedGpuTex { image, content_hash: hash, desc_set, sampler_key, last_used: now },
        );
        pending_uploads.push((key, offset));
        Ok(desc_set)
    }

    /// Renders a complete [`PvrScene`] on the Vulkan GPU with optional zero-cost
    /// extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`), writes 1x
    /// pixels back to 32-bit VRAM at `FB_W_SOF1`, and leaves the high-res output
    /// ready for `read_frame_rgba`, `present_shared`, or `present_dmabuf`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_scene_with_extras(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &mut [u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &mut VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) -> Result<(), String> {
        let ws_scale = extras.widescreen_scale();
        let (min_x, max_x, min_y, max_y, base_w, base_h) = resolve_render_bounds(scene, ws_scale);
        let scale = u32::from(config.render_scale.clamp(1, 8));
        let scaled_w = (base_w * scale).min(4096);
        let scaled_h = (base_h * scale).min(4096);
        let eff_scale_x = scaled_w as f32 / base_w as f32;

        self.ensure_targets(base_w, base_h, scaled_w, scaled_h)?;

        // Upload 128-entry Fog Table UBO.
        self.fog_ubo.copy_from_slice(&scene.fog_table);

        // Identify sprite vertices only when widescreen is active (zero cost when disabled).
        let sprite_verts = if ws_scale.is_some() {
            let mut flags = vec![false; scene.vertices.len()];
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
                        if let Some(slot) = flags.get_mut(vi as usize) {
                            *slot = true;
                        }
                    }
                }
            }
            Some(flags)
        } else {
            None
        };

        // Build GPU vertex & index arrays (including optional textured/gradient background quad).
        let vp_w = base_w as f32;
        let mut gpu_verts: Vec<GpuVertex> = Vec::with_capacity(scene.vertices.len() + 4);
        for (vi, v) in scene.vertices.iter().enumerate() {
            let x = if let Some(ref sp) = sprite_verts {
                apply_widescreen_x(v.x, v.inv_w, vp_w, sp[vi], ws_scale)
            } else {
                v.x
            };
            gpu_verts.push(GpuVertex {
                pos_z: [x, v.y, v.inv_w, 0.0],
                uv: [v.u, v.v, v.u1, v.v1],
                base0: v.base_color,
                off0: v.offset_color,
                base1: v.base_color1,
                off1: v.offset_color1,
            });
        }

        let mut gpu_indices: Vec<u32> = Vec::with_capacity(scene.indices.len() + 6);
        let mut opaque_ranges = Vec::with_capacity(scene.opaque.len());
        let mut pt_ranges = Vec::with_capacity(scene.punch_through.len());
        let mut trans_ranges = Vec::with_capacity(scene.translucent.len());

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
            opaque_ranges.push(append_group(g, &mut gpu_indices));
        }
        for g in &scene.punch_through {
            pt_ranges.push(append_group(g, &mut gpu_indices));
        }
        for g in &scene.translucent {
            trans_ranges.push(append_group(g, &mut gpu_indices));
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
                let b_idx = gpu_verts.len() as u32;
                let z = bg.depth.max(0.0);
                let c0 = bg.vertices[0].base_color;
                let c1 = bg.vertices[1].base_color;
                let c2 = bg.vertices[2].base_color;
                gpu_verts.push(GpuVertex {
                    pos_z: [0.0, 0.0, z, 0.0],
                    uv: [bg.vertices[0].u, bg.vertices[0].v, 0.0, 0.0],
                    base0: c0,
                    off0: bg.vertices[0].offset_color,
                    ..Default::default()
                });
                gpu_verts.push(GpuVertex {
                    pos_z: [base_w as f32, 0.0, z, 0.0],
                    uv: [bg.vertices[1].u, bg.vertices[1].v, 0.0, 0.0],
                    base0: c1,
                    off0: bg.vertices[1].offset_color,
                    ..Default::default()
                });
                gpu_verts.push(GpuVertex {
                    pos_z: [base_w as f32, base_h as f32, z, 0.0],
                    uv: [bg.vertices[2].u, bg.vertices[2].v, 0.0, 0.0],
                    base0: c2,
                    off0: bg.vertices[2].offset_color,
                    ..Default::default()
                });
                gpu_verts.push(GpuVertex {
                    pos_z: [0.0, base_h as f32, z, 0.0],
                    uv: [bg.vertices[0].u, bg.vertices[2].v, 0.0, 0.0],
                    base0: c2,
                    off0: bg.vertices[2].offset_color,
                    ..Default::default()
                });
                let first = gpu_indices.len() as u32;
                gpu_indices.extend_from_slice(&[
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

        // Upload vertex, index, and modifier volume buffers.
        if !gpu_verts.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.vtx_buf,
                std::mem::size_of_val(gpu_verts.as_slice()) as u64,
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
            self.vtx_buf.copy_from_slice(&gpu_verts);
        }
        if !gpu_indices.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.idx_buf,
                std::mem::size_of_val(gpu_indices.as_slice()) as u64,
                vk::BufferUsageFlags::INDEX_BUFFER,
            )?;
            self.idx_buf.copy_from_slice(&gpu_indices);
        }

        let mut mod_verts: Vec<[f32; 3]> = Vec::with_capacity(scene.opaque_mod_triangles.len() * 3);
        for t in &scene.opaque_mod_triangles {
            if ws_scale.is_some() {
                for v in t.verts {
                    mod_verts.push([
                        apply_widescreen_x(v[0], v[2], vp_w, false, ws_scale),
                        v[1],
                        v[2],
                    ]);
                }
            } else {
                mod_verts.extend_from_slice(&t.verts);
            }
        }
        if !mod_verts.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.mod_vtx_buf,
                std::mem::size_of_val(mod_verts.as_slice()) as u64,
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
            self.mod_vtx_buf.copy_from_slice(&mod_verts);
        }

        // Stage all new/updated textures for batched upload inside the main frame command buffer.
        let frame_start_clock = self.tex_clock;
        self.tex_staging_scratch.clear();
        let mut pending_uploads: Vec<(TextureCacheKey, u64)> = Vec::new();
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
                &mut pending_uploads,
            )?
        } else {
            self.dummy_desc_set
        };

        let mut opaque_tex_sets = Vec::with_capacity(scene.opaque.len());
        let mut opaque_tex1_sets = Vec::with_capacity(scene.opaque.len());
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
                    &mut pending_uploads,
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
                    &mut pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            opaque_tex_sets.push(s0);
            opaque_tex1_sets.push(s1);
        }

        let mut pt_tex_sets = Vec::with_capacity(scene.punch_through.len());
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
                    &mut pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            pt_tex_sets.push(s);
        }

        let mut trans_tex_sets = Vec::with_capacity(scene.translucent.len());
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
                    &mut pending_uploads,
                )?
            } else {
                self.dummy_desc_set
            };
            trans_tex_sets.push(s);
        }

        if !pending_uploads.is_empty() {
            Self::ensure_host_buffer(
                &self.vk,
                &mut self.upload_staging,
                self.tex_staging_scratch.len() as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
            )?;
            self.upload_staging.copy_from_bytes(&self.tex_staging_scratch);
        }

        let use_oit = !scene.translucent.is_empty()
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

        let mut opaque_pipes = Vec::with_capacity(scene.opaque.len());
        let mut two_vol_pipes = Vec::new();
        for (i, g) in scene.opaque.iter().enumerate() {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            opaque_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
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
                two_vol_pipes.push((i, p));
            }
        }

        let mut pt_pipes = Vec::with_capacity(scene.punch_through.len());
        for g in &scene.punch_through {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            pt_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
                depth_mode: g.params.isp.depth_mode,
                depth_write: !g.params.isp.z_write_disable,
                culling: cull,
                blend: None,
                mark_shadow_affected: g.params.shadow_affected,
                two_volume_stencil_test: false,
            })?);
        }

        let mut mod_parity_pipes = Vec::with_capacity(scene.opaque_modifiers.len());
        let (mod_inc_pipe, mod_exc_pipe, cheap_shadow_pipe) = if !scene.opaque_modifiers.is_empty()
        {
            for d in &scene.opaque_modifiers {
                mod_parity_pipes.push(self.get_pipeline(GraphicsPipelineKind::ModifierParity {
                    culling: d.culling_mode,
                })?);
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

        let mut trans_pipes = Vec::with_capacity(scene.translucent.len());
        for g in &scene.translucent {
            let cull =
                if g.params.is_sprite { CullingMode::None } else { g.params.isp.culling_mode };
            if use_oit {
                trans_pipes
                    .push(self.get_pipeline(GraphicsPipelineKind::OitCapture { culling: cull })?);
            } else {
                trans_pipes.push(self.get_pipeline(GraphicsPipelineKind::Color {
                    depth_mode: g.params.isp.depth_mode,
                    depth_write: !g.params.isp.z_write_disable,
                    culling: cull,
                    blend: Some((g.params.tsp.src_blend, g.params.tsp.dst_blend)),
                    mark_shadow_affected: false,
                    two_volume_stencil_test: false,
                })?);
            }
        }

        // Record single GPU submission for the entire frame (including all batched texture uploads).
        self.vk.begin_cmd()?;

        for (key, offset) in pending_uploads {
            if let Some(entry) = self.gpu_textures.get_mut(&key) {
                self.vk.cmd_upload_image_2d_offset(&self.upload_staging, offset, &mut entry.image);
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
            self.vk.cmd_fill_buffer(&self.oit_counter, 0);
            self.vk.cmd_fill_buffer(&self.oit_heads, 0xFFFF_FFFF);
            self.vk.cmd_memory_barrier(
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            );
        }

        let bg_depth_ndc =
            (scene.background.depth / (scene.background.depth + 1.0)).clamp(0.0, 1.0);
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

        if !gpu_verts.is_empty() && !gpu_indices.is_empty() {
            self.vk.cmd_bind_vertex_index(&self.vtx_buf, &self.idx_buf);
        }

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
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 2. Opaque pass.
        for (i, g) in scene.opaque.iter().enumerate() {
            let (first, count) = opaque_ranges[i];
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
            self.vk.cmd_bind_graphics(opaque_pipes[i], self.gfx_layout, &[opaque_tex_sets[i]]);
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 3. Punch-Through pass.
        for (i, g) in scene.punch_through.iter().enumerate() {
            let (first, count) = pt_ranges[i];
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
            self.vk.cmd_bind_graphics(pt_pipes[i], self.gfx_layout, &[pt_tex_sets[i]]);
            self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
            self.vk.cmd_draw_indexed(count, first);
        }

        // 4. Opaque Modifier Volume pass (stencil parity -> inclusion/exclusion -> shadow/2-vol).
        if !scene.opaque_modifiers.is_empty() && !mod_verts.is_empty() {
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

            self.vk.cmd_bind_vertex_only(&self.mod_vtx_buf);
            for (i, d) in scene.opaque_modifiers.iter().enumerate() {
                if d.tri_count > 0 {
                    self.vk.cmd_bind_graphics(mod_parity_pipes[i], self.gfx_layout, &[]);
                    self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                    self.vk.cmd_draw(d.tri_count * 3, d.first_tri * 3);
                }
                match d.mode {
                    ModifierVolumeMode::Normal => {}
                    ModifierVolumeMode::InclusionLast => {
                        if let Some(p) = mod_inc_pipe {
                            self.vk.cmd_bind_graphics(p, self.gfx_layout, &[]);
                            self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                            self.vk.cmd_draw(3, 0);
                        }
                    }
                    ModifierVolumeMode::ExclusionLast => {
                        if let Some(p) = mod_exc_pipe {
                            self.vk.cmd_bind_graphics(p, self.gfx_layout, &[]);
                            self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                            self.vk.cmd_draw(3, 0);
                        }
                    }
                }
            }

            if let Some(shadow_p) = cheap_shadow_pipe {
                self.vk.cmd_bind_graphics(shadow_p, self.gfx_layout, &[]);
                self.vk.cmd_push_pvr_constants(self.gfx_layout, &base_pc);
                self.vk.cmd_draw(3, 0);
            } else if !two_vol_pipes.is_empty() {
                self.vk.cmd_bind_vertex_index(&self.vtx_buf, &self.idx_buf);
                for (orig_idx, pipe) in two_vol_pipes {
                    let g = &scene.opaque[orig_idx];
                    let (first, count) = opaque_ranges[orig_idx];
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
                    self.vk.cmd_bind_graphics(pipe, self.gfx_layout, &[opaque_tex1_sets[orig_idx]]);
                    self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
                    self.vk.cmd_draw_indexed(count, first);
                }
            }
        }

        // 5. Translucent pass (per-pixel OIT capture OR hardware blended fallback).
        if !scene.translucent.is_empty() && !gpu_verts.is_empty() && !gpu_indices.is_empty() {
            self.vk.cmd_bind_vertex_index(&self.vtx_buf, &self.idx_buf);
            for (i, g) in scene.translucent.iter().enumerate() {
                let (first, count) = trans_ranges[i];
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
                    i as u32,
                    self.oit_max_nodes,
                );
                if use_oit {
                    self.vk.cmd_bind_graphics(
                        trans_pipes[i],
                        self.oit_gfx_layout,
                        &[trans_tex_sets[i], self.oit_capture_set],
                    );
                    self.vk.cmd_push_pvr_constants(self.oit_gfx_layout, &pc);
                } else {
                    self.vk.cmd_bind_graphics(
                        trans_pipes[i],
                        self.gfx_layout,
                        &[trans_tex_sets[i]],
                    );
                    self.vk.cmd_push_pvr_constants(self.gfx_layout, &pc);
                }
                self.vk.cmd_draw_indexed(count, first);
            }
        }

        self.vk.cmd_end_render_pass();

        let gx = scaled_w.div_ceil(16);
        let gy = scaled_h.div_ceil(16);

        // 6. Per-pixel OIT compute resolve pass (back-to-front sort + 8x8 blend).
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

        let prev_final_in_post = self.final_in_post;
        // 7. Optional FXAA compute post-process pass.
        if config.fxaa {
            self.vk.cmd_transition_image(
                &mut self.color_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::MEMORY_WRITE,
                vk::AccessFlags::SHADER_READ,
            );
            self.vk.cmd_transition_image(
                &mut self.post_img,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::empty(),
                vk::AccessFlags::SHADER_WRITE,
            );
            let push = ComputeDimsPush { dims: [scaled_w, scaled_h, 0, 0] };
            self.vk.cmd_dispatch_compute(&self.fxaa_pipe, self.fxaa_set, &push, gx, gy);
            self.final_in_post = true;
        } else {
            self.final_in_post = false;
        }

        // 8. Copy (at 1x) or blit+copy (at >1x) render target for 32-bit VRAM framebuffer writeback.
        if scaled_w == base_w && scaled_h == base_h {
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

            // Leave final image in GENERAL layout for present compute dispatches.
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

        self.vk.submit_and_wait()?;
        if prev_final_in_post != self.final_in_post {
            self.rebind_present_descriptors();
        }

        // Pack 1x rendered image back into 32-bit VRAM (`FB_W_SOF1`, `FB_W_CTRL`).
        if let Some(rgba_1x) = self.readback_1x_buf.as_slice() {
            pack_rgba_to_vram(
                rgba_1x,
                base_w as usize,
                min_x as usize,
                max_x as usize,
                min_y as usize,
                max_y as usize,
                scene,
                vram,
                dirty,
            );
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
        Self::ensure_host_buffer(
            &self.vk,
            &mut self.upload_staging,
            expected as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        self.upload_staging.copy_from_bytes(&rgba[..expected]);

        self.vk.begin_cmd()?;
        self.vk.cmd_upload_image_2d(&self.upload_staging, &mut self.color_img);
        self.vk.cmd_transition_image(
            &mut self.color_img,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
        );
        self.vk.submit_and_wait()?;
        self.final_in_post = false;
        self.rebind_present_descriptors();
        Ok(())
    }

    /// Reads out the latest high-resolution rendered RGBA8 frame to CPU memory.
    pub(crate) fn read_frame_rgba(&mut self, out: &mut PvrFrame) -> Result<(), String> {
        let w = self.scaled_w;
        let h = self.scaled_h;
        let gx = w.div_ceil(16);
        let gy = h.div_ceil(16);

        self.vk.begin_cmd()?;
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
        self.vk.submit_and_wait()?;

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

        let Some((id, set, wait_sem, signal_sem)) = self.shared_ring.try_next_slot() else {
            return Ok(None);
        };
        self.vk.begin_cmd()?;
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
        self.vk.submit_with_semaphores(wait_sem, signal_sem)?;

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
        self.vk.begin_cmd()?;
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
        self.vk.submit_and_wait()?;

        Ok(Some(DmabufFrame { id, fd, size: (w, h), offset: 0, stride }))
    }
}

impl Drop for VkPvrRenderer {
    fn drop(&mut self) {
        self.vk.wait_idle();
        #[cfg(unix)]
        {
            self.shared_ring.destroy_all(&self.vk);
            self.dmabuf_ring.destroy_all(&self.vk);
        }
        for (_, tex) in self.gpu_textures.drain() {
            self.vk.free_descriptor_set(tex.desc_set);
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
        destroy_buf_in_place(&self.vk, &mut self.upload_staging);
        destroy_buf_in_place(&self.vk, &mut self.vtx_buf);
        destroy_buf_in_place(&self.vk, &mut self.idx_buf);
        destroy_buf_in_place(&self.vk, &mut self.mod_vtx_buf);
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

#[allow(clippy::too_many_arguments)]
fn pack_rgba_to_vram(
    rgba_1x: &[u8],
    fb_w: usize,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
    scene: &PvrScene,
    vram: &mut [u8],
    dirty: &mut VramDirtyTracker,
) {
    let ctrl: FbWriteCtrl = scene.fb_w_ctrl;
    let bpp = ctrl.pack_mode.bytes_per_pixel();
    let clip_w = max_x - min_x + 1;
    let clip_h = max_y - min_y + 1;
    let row_bytes = clip_w * bpp;
    let stride =
        if scene.fb_w_linestride_bytes > 0 { scene.fb_w_linestride_bytes } else { fb_w * bpp };
    let sof1 = scene.fb_w_sof1;
    let sof2 = scene.fb_w_sof2;
    let interlace = scene.scaler_interlace && sof2 != 0 && sof2 != sof1;
    let vram_mask = vram.len().saturating_sub(1);

    for y in min_y..=max_y {
        let row_addr = if interlace {
            let field_row = (y - min_y) >> 1;
            let base = if ((y - min_y) & 1) == 0 { sof1 } else { sof2 };
            base.wrapping_add((field_row * stride) as u32)
        } else {
            sof1.wrapping_add(((y - min_y) * stride) as u32)
        };
        let src_start = (y * fb_w + min_x) * 4;
        let src_end = src_start + clip_w * 4;
        let dst_off = (row_addr as usize) & vram_mask;
        if src_end <= rgba_1x.len() && dst_off + row_bytes <= vram.len() {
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
        // Wrapping fallback when a row straddles the 8 MiB VRAM boundary.
        for x in min_x..=max_x {
            let src = (y * fb_w + x) * 4;
            if src + 4 > rgba_1x.len() {
                continue;
            }
            let r = rgba_1x[src];
            let g = rgba_1x[src + 1];
            let b = rgba_1x[src + 2];
            let a = rgba_1x[src + 3];
            let dst_addr = row_addr.wrapping_add(((x - min_x) * bpp) as u32);
            match ctrl.pack_mode {
                FbWriteFormat::Krgb0555 => {
                    let k = u16::from(ctrl.k_val & 0x80) << 8;
                    let px = k
                        | (u16::from(r >> 3) << 10)
                        | (u16::from(g >> 3) << 5)
                        | u16::from(b >> 3);
                    vram_write_u16_32(vram, dst_addr, px);
                }
                FbWriteFormat::Rgb565 => {
                    let px =
                        (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3);
                    vram_write_u16_32(vram, dst_addr, px);
                }
                FbWriteFormat::Argb4444 => {
                    let px = (u16::from(a >> 4) << 12)
                        | (u16::from(r >> 4) << 8)
                        | (u16::from(g >> 4) << 4)
                        | u16::from(b >> 4);
                    vram_write_u16_32(vram, dst_addr, px);
                }
                FbWriteFormat::Argb1555 => {
                    let a1 = if a >= ctrl.alpha_threshold { 0x8000u16 } else { 0 };
                    let px = a1
                        | (u16::from(r >> 3) << 10)
                        | (u16::from(g >> 3) << 5)
                        | u16::from(b >> 3);
                    vram_write_u16_32(vram, dst_addr, px);
                }
                FbWriteFormat::Rgb888 => {
                    vram_write_u8_32(vram, dst_addr, b);
                    vram_write_u8_32(vram, dst_addr.wrapping_add(1), g);
                    vram_write_u8_32(vram, dst_addr.wrapping_add(2), r);
                }
                FbWriteFormat::Krgb0888 => {
                    let w = (u32::from(ctrl.k_val) << 24)
                        | (u32::from(r) << 16)
                        | (u32::from(g) << 8)
                        | u32::from(b);
                    vram_write_u32_32(vram, dst_addr, w);
                }
                FbWriteFormat::Argb8888 => {
                    let w = (u32::from(a) << 24)
                        | (u32::from(r) << 16)
                        | (u32::from(g) << 8)
                        | u32::from(b);
                    vram_write_u32_32(vram, dst_addr, w);
                }
            }
        }
    }

    if interlace {
        let field_rows = clip_h.div_ceil(2);
        let span = field_rows.saturating_sub(1) * stride + row_bytes;
        dirty.mark_dirty_32(sof1, span as u32);
        dirty.mark_dirty_32(sof2, span as u32);
    } else {
        let span = clip_h.saturating_sub(1) * stride + row_bytes;
        dirty.mark_dirty_32(sof1, span as u32);
    }
}
