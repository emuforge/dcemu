//! Vulkan 1.1 hardware PowerVR2 CLX2 renderer implementing
//! [`dc_bus::PvrBackend`].
//!
//! Architecture:
//! - Consumes `dc_pvr`'s [`PvrScene`], [`PvrRegs`], [`TaParser`], and
//!   [`TextureCache`] directly so TA packet parsing and PowerVR2 texture
//!   decoding are never duplicated.
//! - True per-pixel Order-Independent Transparency (OIT) via GPU linked-list
//!   A-buffer (`oit_capture.frag` + `oit_resolve.comp`) matching PowerVR2
//!   hardware per-pixel translucency autosorting, with fast hardware-blended
//!   pre-sorted fallback.
//! - Hardware stencil modifier volumes (Cheap Shadow & Two-Volume shading),
//!   configurable `1x..=8x` internal render scale, FXAA compute post-process,
//!   and `1x..=16x` anisotropic filtering.
//! - Direct 2D CPU framebuffer (`FB_R_SOF`) upload when games/BIOS write to
//!   32-bit VRAM without calling `STARTRENDER`, plus 1x VRAM writeback for
//!   render-to-texture readback.
//! - Unix zero-copy Vulkan-to-OpenGL external-memory buffer ring
//!   ([`SharedBufferExport`] / [`SharedPresent`]) and Linux DRM PRIME DMA-BUF
//!   zero-copy presentation ([`DmabufFrame`]).
#![deny(unsafe_code)]

mod renderer;
mod shaders;
#[cfg(unix)]
mod share;
mod vulkan;

use std::any::Any;

use dc_bus::config::PvrRenderConfig;
use dc_bus::extras::ExtraHooks;
use dc_bus::traits::{PvrBackend, PvrFrame};
use dc_pvr::{
    PvrRegs, PvrScene, PvrTaSnapshot, RenderExtras, TaParser, TextureCache, VramDirtyTracker,
    reg_offset, scanout_display_rgba,
};

use crate::renderer::{PendingVramWriteback, VkPvrRenderer};
#[cfg(unix)]
pub use crate::share::{DmabufFrame, SharedBufferExport, SharedFrame, SharedPresent};
pub use crate::vulkan::{DeviceInfo, DeviceKind, enumerate_devices};

/// Vulkan 1.1 hardware PowerVR2 CLX2 backend implementing [`dc_bus::PvrBackend`].
pub struct VulkanPvrBackend {
    config: PvrRenderConfig,
    regs: PvrRegs,
    ta: TaParser,
    scene: PvrScene,
    /// `TA_ISP_BASE` associated with `scene` for double-buffered `PARAM_BASE` matching.
    active_ta_isp_base: u32,
    /// Completed scenes stashed on `TA_LIST_INIT` keyed by `TA_ISP_BASE`.
    stashed_scenes: Vec<(u32, PvrScene)>,
    tex_cache: TextureCache,
    dirty: VramDirtyTracker,
    last_palette_sub_hashes: [u64; 64],
    palette_hashes_init: bool,
    /// Set by `notify_palette_write` / `PAL_RAM_CTRL` change; avoids hashing all 1024 entries on steady frames.
    palette_dirty: bool,
    renderer: VkPvrRenderer,
    /// Deferred 1x GPU->VRAM framebuffer writeback flushed lazily on RTT, CPU VRAM read, or savestate.
    pending_writeback: Option<PendingVramWriteback>,
    /// Ring of recently observed display scanout addresses (`FB_R_SOF1`/`FB_R_SOF2`) to identify display double-buffers.
    known_display_sofs: [u32; 4],
    known_display_cursor: usize,
    /// Total lazy GPU->VRAM writeback flushes executed (0 on steady display-only frames).
    vram_writeback_flushes: u64,
    /// True after a 3D `STARTRENDER` until overwritten by a direct CPU write into `FB_R_SOF`.
    has_3d_frame: bool,
    /// Precomputed `(fb_r_sof1, fb_r_bytes)` when `FB_R_CTRL.enable` is true (avoids decoding 3 regs per VRAM burst).
    fb_r_active_range: (u32, u32),
    /// True after `upload_2d_vram_display` uploads a direct 2D CPU framebuffer.
    has_2d_frame: bool,
    /// Scratch buffer for direct 2D CPU VRAM scanout uploads.
    scanout_2d_scratch: PvrFrame,
    ta_packets: u64,
    renders: u64,
}

impl VulkanPvrBackend {
    /// Attempts to initialize the Vulkan 1.1 PowerVR2 backend on the best
    /// available GPU (Discrete > Integrated > Virtual > CPU).
    ///
    /// # Errors
    /// Returns a human-readable error if no compatible Vulkan loader or device
    /// is available so callers can fall back cleanly to [`dc_pvr::SoftwarePvrBackend`].
    pub fn try_new(config: PvrRenderConfig) -> Result<Self, String> {
        let renderer = VkPvrRenderer::new()?;
        Ok(Self {
            config,
            regs: PvrRegs::default(),
            ta: TaParser::new(),
            scene: PvrScene::new(),
            active_ta_isp_base: 0,
            stashed_scenes: Vec::new(),
            tex_cache: TextureCache::new(),
            dirty: VramDirtyTracker::new(),
            last_palette_sub_hashes: [0; 64],
            palette_hashes_init: false,
            palette_dirty: true,
            renderer,
            pending_writeback: None,
            known_display_sofs: [0; 4],
            known_display_cursor: 0,
            vram_writeback_flushes: 0,
            has_3d_frame: false,
            fb_r_active_range: (0, 0),
            has_2d_frame: false,
            scanout_2d_scratch: PvrFrame::default(),
            ta_packets: 0,
            renders: 0,
        })
    }

    /// Returns the name of the active Vulkan physical device.
    #[inline]
    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.renderer.vk.device_name
    }

    /// Returns `true` when the latest presented GPU target came from a 3D
    /// `STARTRENDER` pass rather than a direct 2D CPU VRAM framebuffer write.
    #[inline]
    #[must_use]
    pub const fn has_3d_frame(&self) -> bool {
        self.has_3d_frame
    }

    /// Returns the current scaled GPU render target dimensions `(width, height)`.
    #[inline]
    #[must_use]
    pub fn output_dimensions(&self) -> (u32, u32) {
        self.renderer.output_dimensions()
    }

    /// Returns `true` when a deferred 1x GPU-to-VRAM framebuffer writeback is pending.
    #[inline]
    #[must_use]
    pub const fn has_pending_vram_writeback(&self) -> bool {
        self.pending_writeback.is_some()
    }

    /// Returns the total number of lazy GPU-to-VRAM writeback flushes executed.
    #[inline]
    #[must_use]
    pub const fn vram_writeback_flushes(&self) -> u64 {
        self.vram_writeback_flushes
    }

    /// Fast O(1) check returning `true` when canonical 32-bit VRAM range
    /// `[offset32 .. offset32 + len)` overlaps an unflushed GPU `STARTRENDER`
    /// framebuffer (`FB_W_SOF1`/`FB_W_SOF2`).
    ///
    /// Callers (such as `dc-core` on SH-4 CPU VRAM reads or PVR DMA readback)
    /// should call [`Self::flush_vram_writeback`] only when this returns `true`.
    #[inline]
    #[must_use]
    pub fn overlaps_pending_writeback(&self, offset32: u32, len: u32) -> bool {
        self.pending_writeback.as_ref().is_some_and(|p| p.overlaps_32(offset32, len))
    }

    /// Fast O(1) check returning `true` when 64-bit interleaved VRAM range
    /// `[addr64 .. addr64 + len)` overlaps an unflushed GPU `STARTRENDER`
    /// framebuffer in either 4 MiB SDRAM bank.
    #[inline]
    #[must_use]
    pub fn overlaps_pending_writeback_64(&self, addr64: u32, len: u32) -> bool {
        self.pending_writeback.as_ref().is_some_and(|p| p.overlaps_64(addr64, len))
    }

    /// Flushes any deferred 1x GPU-to-VRAM framebuffer writeback into 32-bit
    /// `vram` (`FB_W_SOF1`/`FB_W_SOF2`) and marks the written VRAM pages dirty
    /// for subsequent texture decodes. No-op when no writeback is pending.
    pub fn flush_vram_writeback(&mut self, vram: &mut [u8]) {
        let Some(pending) = self.pending_writeback.take() else {
            return;
        };
        if self.renderer.execute_vram_writeback(&pending, vram, &mut self.dirty).is_ok() {
            self.vram_writeback_flushes = self.vram_writeback_flushes.wrapping_add(1);
        }
    }

    /// Synchronizes PowerVR2 core registers and the 128-entry Fog Table from [`dc_pvr::Pvr`].
    pub fn sync_regs(&mut self, regs: &PvrRegs) {
        if self.regs.palette_format() != regs.palette_format() {
            self.dirty.mark_palette_dirty();
            self.palette_dirty = true;
        }
        self.regs = regs.clone();
        let fb_ctrl = self.regs.fb_r_ctrl();
        self.fb_r_active_range = if fb_ctrl.enable {
            let sof = self.regs.fb_r_sof1();
            let (ww, h, modulus) = self.regs.fb_r_size();
            let fb_bytes =
                ww.saturating_add(modulus.saturating_sub(1)).saturating_mul(4).saturating_mul(h);
            (sof, fb_bytes)
        } else {
            (0, 0)
        };
        self.record_display_sof(self.regs.fb_r_sof1());
        self.record_display_sof(self.regs.fb_r_sof2());
    }

    fn record_display_sof(&mut self, sof: u32) {
        if sof == 0 || self.known_display_sofs.contains(&sof) {
            return;
        }
        self.known_display_sofs[self.known_display_cursor] = sof;
        self.known_display_cursor = (self.known_display_cursor + 1) % self.known_display_sofs.len();
    }

    fn is_likely_display_target(&self, pending: &PendingVramWriteback) -> bool {
        if pending.fb_w_64bit {
            return false;
        }
        let sof1 = pending.fb_w_sof1;
        if sof1 == self.regs.fb_r_sof1()
            || (sof1 != 0 && sof1 == self.regs.fb_r_sof2())
            || (sof1 != 0 && self.known_display_sofs.contains(&sof1))
        {
            return true;
        }
        if self.regs.get(dc_pvr::reg_offset::FB_R_SIZE) != 0 {
            let fb_ctrl = self.regs.fb_r_ctrl();
            let bpp = fb_ctrl.depth.bytes_per_pixel() as u32;
            let (words_per_row, fb_r_h, _) = self.regs.fb_r_size();
            let fb_r_w = (words_per_row * 4).checked_div(bpp).unwrap_or(0);
            if fb_r_w > 0
                && fb_r_h > 0
                && pending.base_w == fb_r_w
                && (pending.base_h == fb_r_h || pending.base_h == fb_r_h * 2)
            {
                return true;
            }
        }
        false
    }

    /// Marks Palette RAM dirty for texture cache invalidation.
    ///
    /// Sets the fast dirty flag so [`Self::check_palette_hash`] only scans and
    /// hashes Palette RAM on frames where palette entries were actually written,
    /// isolating invalidations to changed 16-entry sub-palettes.
    pub fn notify_palette_write(&mut self) {
        self.palette_dirty = true;
    }

    /// Resets the TA parser on `SOFTRESET` bit 0 while stashing any already-binned
    /// scene under `active_ta_isp_base` so double-buffered `STARTRENDER` finds it.
    pub fn ta_soft_reset(&mut self) {
        if self.scene.has_geometry() {
            let finished = std::mem::take(&mut self.scene);
            let base = self.active_ta_isp_base;
            if let Some(pos) = self.stashed_scenes.iter().position(|(b, _)| *b == base) {
                self.stashed_scenes.remove(pos);
            }
            if self.stashed_scenes.len() >= 8 {
                self.stashed_scenes.remove(0);
            }
            self.stashed_scenes.push((base, finished));
        }
        self.ta.list_init(&mut self.scene);
    }

    /// Resets TA binning state and clears the pending scene (`TA_LIST_INIT`),
    /// stashing any completed scene keyed by its `TA_ISP_BASE` for double-buffered
    /// `PARAM_BASE` rendering.
    pub fn list_init(&mut self) {
        let new_base = self.regs.get(reg_offset::TA_ISP_BASE) & 0x007F_FFFC;
        if new_base != self.active_ta_isp_base && self.scene.has_geometry() {
            let finished = std::mem::take(&mut self.scene);
            let base = self.active_ta_isp_base;
            if let Some(pos) = self.stashed_scenes.iter().position(|(b, _)| *b == base) {
                self.stashed_scenes.remove(pos);
            }
            if self.stashed_scenes.len() >= 8 {
                self.stashed_scenes.remove(0);
            }
            self.stashed_scenes.push((base, finished));
        }
        self.stashed_scenes.retain(|(b, _)| *b != new_base);
        self.active_ta_isp_base = new_base;
        self.ta.list_init(&mut self.scene);
    }

    /// Prepares the TA parser to append additional lists to the current scene (`TA_LIST_CONT`).
    pub fn list_continue(&mut self) {
        self.ta.list_continue();
    }

    /// Invalidates decoded CPU and GPU texture caches (e.g., on savestate restore).
    pub fn invalidate_caches(&mut self) {
        self.ta.list_init(&mut self.scene);
        self.active_ta_isp_base = 0;
        self.stashed_scenes.clear();
        self.dirty.invalidate_all();
        self.tex_cache.clear();
        self.last_palette_sub_hashes.fill(0);
        self.palette_hashes_init = false;
        self.palette_dirty = true;
        self.pending_writeback = None;
        self.has_3d_frame = false;
        self.has_2d_frame = false;
    }

    /// Returns a read-only view of the currently binned [`PvrScene`].
    #[inline]
    #[must_use]
    pub fn scene(&self) -> &PvrScene {
        &self.scene
    }

    /// Directly renders a pre-built [`PvrScene`] on the Vulkan GPU without
    /// duplicating TA packet parsing. 1x GPU-to-VRAM writeback is deferred lazily
    /// until needed (render-to-texture or [`Self::flush_vram_writeback`]).
    ///
    /// # Errors
    /// Returns an error if a Vulkan command submission or allocation fails.
    pub fn render_scene(
        &mut self,
        scene: &PvrScene,
        vram: &mut [u8],
        palette: &[u32; 1024],
    ) -> Result<(), String> {
        let mut none = RenderExtras::default();
        self.render_scene_with_extras(scene, vram, palette, &mut none)
    }

    /// Directly renders a pre-built [`PvrScene`] on the Vulkan GPU with optional
    /// zero-cost extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`).
    /// 1x GPU-to-VRAM writeback is deferred lazily until render-to-texture or
    /// [`Self::flush_vram_writeback`].
    ///
    /// # Errors
    /// Returns an error if a Vulkan command submission or allocation fails.
    pub fn render_scene_with_extras(
        &mut self,
        scene: &PvrScene,
        vram: &mut [u8],
        palette: &[u32; 1024],
        extras: &mut RenderExtras<'_>,
    ) -> Result<(), String> {
        self.check_palette_hash(palette);
        self.palette_dirty = false;
        self.flush_if_needed_before_scene(scene, vram);
        if scene.fb_w_64bit {
            self.renderer.render_and_writeback_rtt(
                scene,
                self.config,
                vram,
                palette,
                &mut self.tex_cache,
                &mut self.dirty,
                extras,
            )?;
            self.vram_writeback_flushes = self.vram_writeback_flushes.wrapping_add(1);
            self.renders = self.renders.wrapping_add(1);
            return Ok(());
        }
        let pending = self.renderer.render_scene_with_extras(
            scene,
            self.config,
            vram,
            palette,
            &mut self.tex_cache,
            &self.dirty,
            extras,
        )?;
        self.pending_writeback = Some(pending);
        self.has_3d_frame = true;
        self.renders = self.renders.wrapping_add(1);
        Ok(())
    }

    fn flush_if_needed_before_scene(&mut self, next_scene: &PvrScene, vram: &mut [u8]) {
        let Some(pending) = self.pending_writeback else {
            return;
        };
        let needs_flush = next_scene.fb_w_64bit
            || pending.scene_samples_overlap(next_scene)
            || (pending.fb_w_sof1 != next_scene.fb_w_sof1
                && !self.is_likely_display_target(&pending));
        if needs_flush {
            self.flush_vram_writeback(vram);
        } else {
            self.pending_writeback = None;
        }
    }

    /// Uploads the current 2D CPU display framebuffer (`FB_R_SOF1/2`) from
    /// 32-bit VRAM into Vulkan so BIOS/2D screens present through `present_dmabuf`
    /// or `present_shared` even when `STARTRENDER` was never invoked.
    ///
    /// # Errors
    /// Returns an error if the Vulkan upload submission fails.
    pub fn upload_2d_vram_display(&mut self, vram: &[u8]) -> Result<(), String> {
        self.pending_writeback = None;
        scanout_display_rgba(&self.regs, self.config, vram, &mut self.scanout_2d_scratch);
        self.renderer.upload_2d_frame(
            &self.scanout_2d_scratch.rgba,
            self.scanout_2d_scratch.width,
            self.scanout_2d_scratch.height,
        )?;
        self.has_2d_frame = true;
        Ok(())
    }

    /// Returns `(device_uuid, driver_uuid)` for `forge-app` `Screen::sharing`
    /// negotiation when external-memory sharing is available.
    #[cfg(unix)]
    #[must_use]
    pub fn sharing_ids(&self) -> Option<([u8; 16], [u8; 16])> {
        self.renderer.vk.sharing_ids()
    }

    /// Presents the latest rendered frame via Linux DRM PRIME DMA-BUF zero-copy
    /// when `VK_EXT_external_memory_dma_buf` is supported by the active GPU.
    ///
    /// # Errors
    /// Returns an error if DMA-BUF export or compute dispatch fails.
    #[cfg(unix)]
    pub fn present_dmabuf(
        &mut self,
        released_ids: Vec<u32>,
    ) -> Result<Option<DmabufFrame>, String> {
        self.renderer.mark_dmabuf_released(&released_ids);
        if !self.has_3d_frame && !self.has_2d_frame && self.renders == 0 {
            return Ok(None);
        }
        self.renderer.present_dmabuf()
    }

    /// Convenience alias for [`Self::present_dmabuf`].
    ///
    /// # Errors
    /// Returns an error if DMA-BUF export or compute dispatch fails.
    #[cfg(unix)]
    pub fn dmabuf_frame(&mut self, released_ids: Vec<u32>) -> Result<Option<DmabufFrame>, String> {
        self.present_dmabuf(released_ids)
    }

    /// Presents the latest rendered frame via Vulkan-to-OpenGL external-memory
    /// sharing when `VK_KHR_external_memory_fd` and `VK_KHR_external_semaphore_fd`
    /// are supported by the active GPU.
    ///
    /// # Errors
    /// Returns an error if external-memory export or submission fails.
    #[cfg(unix)]
    pub fn present_shared(
        &mut self,
        released_ids: Vec<u32>,
    ) -> Result<Option<SharedPresent>, String> {
        self.renderer.mark_shared_released(&released_ids);
        if !self.has_3d_frame && !self.has_2d_frame && self.renders == 0 {
            return Ok(None);
        }
        self.renderer.present_shared()
    }

    /// Convenience alias for [`Self::present_shared`].
    ///
    /// # Errors
    /// Returns an error if external-memory export or submission fails.
    #[cfg(unix)]
    pub fn shared_present(
        &mut self,
        released_ids: Vec<u32>,
    ) -> Result<Option<SharedPresent>, String> {
        self.present_shared(released_ids)
    }

    /// Whether the system can show this GPU's pictures from where they are (Android and macOS).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    #[must_use]
    pub const fn shows_pictures(&self) -> bool {
        self.renderer.shows_pictures()
    }

    /// The latest frame, for the system to show from where it is, or `None` when there is none, or
    /// while all pictures are shown or wait to be.
    ///
    /// # Errors
    /// The GPU shares no pictures, or failed.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn present_picture(&mut self) -> Result<Option<forge_gpu_picture::Frame>, String> {
        if !self.has_3d_frame && !self.has_2d_frame && self.renders == 0 {
            return Ok(None);
        }
        self.renderer.present_picture()
    }

    /// Copies the latest rendered RGBA8 frame directly into a caller-provided
    /// slice (such as `forge-app`'s mapped `Screen::pixels(w, h)` buffer on
    /// macOS unified memory), avoiding extra intermediate `Vec<u8>` copies.
    ///
    /// # Errors
    /// Returns an error if `dst` is smaller than `width * height * 4` or if
    /// the Vulkan present dispatch fails.
    pub fn read_frame_rgba_into(&mut self, dst: &mut [u8]) -> Result<(u32, u32), String> {
        self.renderer.read_frame_rgba_into(dst)
    }

    fn check_palette_hash(&mut self, palette: &[u32; 1024]) {
        for (sub, chunk) in palette.as_chunks::<16>().0.iter().enumerate() {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for &entry in chunk {
                h ^= u64::from(entry);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            if !self.palette_hashes_init || h != self.last_palette_sub_hashes[sub] {
                self.last_palette_sub_hashes[sub] = h;
                self.dirty.mark_palette_sub_dirty(sub);
            }
        }
        self.palette_hashes_init = true;
    }
}

impl PvrBackend for VulkanPvrBackend {
    fn name(&self) -> &'static str {
        "Vulkan"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.config = config;
    }

    fn config(&self) -> PvrRenderConfig {
        self.config
    }

    fn on_vram_write(&mut self, offset: u32, len: u32) {
        self.dirty.mark_dirty_32(offset, len);
        // If CPU/DMA overwrites the pending GPU render target, cancel the deferred
        // writeback so stale GPU pixels can never clobber fresh CPU/DMA VRAM writes,
        // and switch display scanout back to 2D VRAM (for double-buffered 2D-over-3D
        // titles like Marionette Company that submit a 3D clear to the back buffer
        // FB_W_SOF1, CPU-blit 2D DirectDraw graphics over it, then flip FB_R_SOF1).
        if self.overlaps_pending_writeback(offset, len) {
            self.pending_writeback = None;
            self.has_3d_frame = false;
        }
        // If CPU writes directly into the active display framebuffer after STARTRENDER,
        // switch display scanout back to direct 2D VRAM readout.
        if self.has_3d_frame {
            let (sof, fb_bytes) = self.fb_r_active_range;
            if fb_bytes > 0
                && offset < sof.saturating_add(fb_bytes)
                && offset.saturating_add(len) > sof
            {
                self.has_3d_frame = false;
            }
        }
    }

    fn submit_ta_packet(&mut self, packet: &[u8; 32], _vram: &[u8]) {
        self.ta_packets = self.ta_packets.wrapping_add(1);
        let _ = self.ta.submit_packet(packet, &mut self.scene);
    }

    fn start_render(&mut self, vram: &mut [u8], palette: &[u32; 1024]) {
        let mut none = ExtraHooks::default();
        PvrBackend::start_render_with_extras(self, vram, palette, &mut none);
    }

    fn start_render_with_extras(
        &mut self,
        vram: &mut [u8],
        palette: &[u32; 1024],
        extras: &mut ExtraHooks,
    ) {
        if self.palette_dirty || !self.palette_hashes_init {
            self.check_palette_hash(palette);
            self.palette_dirty = false;
        }
        let param_base = self.regs.get(reg_offset::PARAM_BASE) & 0x007F_FFFC;
        let use_stashed = param_base != self.active_ta_isp_base
            && self.stashed_scenes.iter().any(|(b, _)| *b == param_base);
        let target_scene: &mut PvrScene = if use_stashed {
            self.stashed_scenes
                .iter_mut()
                .find(|(b, _)| *b == param_base)
                .map_or(&mut self.scene, |(_, s)| s)
        } else {
            &mut self.scene
        };
        target_scene.populate_render_state(&self.regs, vram);
        let target_fb_w_64bit = target_scene.fb_w_64bit;
        let target_fb_w_sof1 = target_scene.fb_w_sof1;
        let target_overlaps = self
            .pending_writeback
            .is_some_and(|pending| pending.scene_samples_overlap(target_scene));
        if let Some(pending) = self.pending_writeback {
            let needs_flush = target_fb_w_64bit
                || target_overlaps
                || (pending.fb_w_sof1 != target_fb_w_sof1
                    && !self.is_likely_display_target(&pending));
            if needs_flush {
                self.flush_vram_writeback(vram);
            } else {
                self.pending_writeback = None;
            }
        }
        let mut render_extras = RenderExtras::from_hooks(extras);
        let render_scene_ref: &PvrScene = if use_stashed {
            self.stashed_scenes
                .iter()
                .find(|(b, _)| *b == param_base)
                .map_or(&self.scene, |(_, s)| s)
        } else {
            &self.scene
        };
        if target_fb_w_64bit {
            if self
                .renderer
                .render_and_writeback_rtt(
                    render_scene_ref,
                    self.config,
                    vram,
                    palette,
                    &mut self.tex_cache,
                    &mut self.dirty,
                    &mut render_extras,
                )
                .is_ok()
            {
                self.vram_writeback_flushes = self.vram_writeback_flushes.wrapping_add(1);
                self.renders = self.renders.wrapping_add(1);
            }
            return;
        }
        if let Ok(pending) = self.renderer.render_scene_with_extras(
            render_scene_ref,
            self.config,
            vram,
            palette,
            &mut self.tex_cache,
            &self.dirty,
            &mut render_extras,
        ) {
            self.pending_writeback = Some(pending);
            self.has_3d_frame = true;
            self.renders = self.renders.wrapping_add(1);
        }
    }

    fn sync_regs(&mut self, regs: &[u32; 128], fog_table: &[u32; 128]) {
        VulkanPvrBackend::sync_regs(self, &PvrRegs { core: *regs, fog_table: *fog_table });
    }

    fn list_init(&mut self) {
        VulkanPvrBackend::list_init(self);
    }

    fn ta_soft_reset(&mut self) {
        VulkanPvrBackend::ta_soft_reset(self);
    }

    fn list_continue(&mut self) {
        VulkanPvrBackend::list_continue(self);
    }

    fn notify_palette_write(&mut self) {
        VulkanPvrBackend::notify_palette_write(self);
    }

    fn invalidate_caches(&mut self) {
        VulkanPvrBackend::invalidate_caches(self);
    }

    fn restore_ta_state(&mut self, snapshot: &dyn Any) {
        if let Some(snap) = snapshot.downcast_ref::<PvrTaSnapshot>() {
            self.ta = snap.ta.clone();
            self.scene = snap.scene.clone();
            self.active_ta_isp_base = snap.active_ta_isp_base;
            self.stashed_scenes = snap.stashed_scenes.clone();
        }
    }

    fn flush_vram_writeback(&mut self, vram: &mut [u8]) {
        VulkanPvrBackend::flush_vram_writeback(self, vram);
    }

    fn flush_vram_writeback_if_overlapping(&mut self, offset32: u32, len: u32, vram: &mut [u8]) {
        if self.overlaps_pending_writeback(offset32, len) {
            VulkanPvrBackend::flush_vram_writeback(self, vram);
        }
    }

    fn flush_vram_writeback_if_overlapping_64(&mut self, addr64: u32, len: u32, vram: &mut [u8]) {
        if self.overlaps_pending_writeback_64(addr64, len) {
            VulkanPvrBackend::flush_vram_writeback(self, vram);
        }
    }

    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame) {
        let fb_ctrl = self.regs.fb_r_ctrl();
        if self.has_3d_frame
            && !self.regs.vo_blank_video()
            && (fb_ctrl.enable || self.renders > 0)
            && self.renderer.read_frame_rgba(out).is_ok()
        {
            return;
        }
        // Direct 2D CPU VRAM scanout (BIOS menus, 2D homebrew without STARTRENDER).
        scanout_display_rgba(&self.regs, self.config, vram, out);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::map::VRAM_SIZE;
    use dc_pvr::{
        BlendFactor, CullingMode, DepthMode, FogMode, IspWord, ListType, ModifierTriangle,
        ModifierVolumeDraw, ModifierVolumeMode, PolygonParams, SceneDrawGroup, SceneVertex,
        ShadingMode, TcwWord, TspWord, reg_offset, vram_write_u16_64, vram_write_u32_32,
    };

    fn make_test_scene(vram: &mut [u8], fb_addr: u32) -> (PvrRegs, PvrScene) {
        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        regs.set(reg_offset::FB_W_SOF1, fb_addr);
        regs.set(reg_offset::FB_W_CTRL, 1); // RGB565
        regs.set(reg_offset::FB_W_LINESTRIDE, (64 * 2) / 8);
        regs.set(reg_offset::FB_R_SOF1, fb_addr);
        regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        regs.set(reg_offset::VO_BORDER_COL, 0x0010_2030); // Dark slate background
        regs.set(reg_offset::ISP_BACKGND_D, 0.0f32.to_bits());
        regs.set(reg_offset::FPU_SHAD_SCALE, (1 << 8) | 128); // 50% cheap shadow

        // Upload 8x8 solid green non-twiddled RGB565 texture in 64-bit VRAM at 0x0008_0000.
        let tex_addr = 0x0008_0000u32;
        for i in 0..64u32 {
            vram_write_u16_64(vram, tex_addr + i * 2, 0x07E0);
        }

        let mut scene = PvrScene::new();
        scene.populate_render_state(&regs, vram);

        // 1. Opaque red shadow-affected triangle at top-left (0,0)-(40,0)-(0,40), z=0.5.
        let base_op = scene.vertices.len() as u32;
        for &(x, y) in &[(0.0, 0.0), (40.0, 0.0), (0.0, 40.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                base_color: [1.0, 0.0, 0.0, 1.0],
                ..Default::default()
            });
        }
        let idx0 = scene.indices.len() as u32;
        scene.indices.extend_from_slice(&[base_op, base_op + 1, base_op + 2]);
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw(((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 23)),
                tsp: TspWord::from_raw((FogMode::Disabled as u32) << 22),
                shadow_affected: true,
                ..Default::default()
            },
            index_start: idx0,
            index_count: 3,
        });

        // 2. Opaque textured green triangle at bottom-right (32,32)-(63,32)-(63,63), z=0.6.
        let base_tex = scene.vertices.len() as u32;
        for &(x, y, u, v) in
            &[(32.0, 32.0, 0.0, 0.0), (63.0, 32.0, 1.0, 0.0), (63.0, 63.0, 1.0, 1.0)]
        {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.6,
                u,
                v,
                base_color: [1.0, 1.0, 1.0, 1.0],
                ..Default::default()
            });
        }
        let idx1 = scene.indices.len() as u32;
        scene.indices.extend_from_slice(&[base_tex, base_tex + 1, base_tex + 2]);
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw(((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25)),
                tsp: TspWord::from_raw(
                    ((FogMode::Disabled as u32) << 22) | ((ShadingMode::Decal as u32) << 6),
                ),
                tcw: TcwWord::from_raw((1 << 27) | (1 << 26) | (tex_addr >> 3)),
                ..Default::default()
            },
            index_start: idx1,
            index_count: 3,
        });

        // 3. Opaque Modifier Volume (InclusionLast) shading (0..12, 0..12): front z=0.9, back z=0.1.
        scene.opaque_mod_triangles.push(ModifierTriangle {
            verts: [[0.0, 0.0, 0.9], [12.0, 0.0, 0.9], [0.0, 12.0, 0.9]],
        });
        scene.opaque_mod_triangles.push(ModifierTriangle {
            verts: [[0.0, 0.0, 0.1], [12.0, 0.0, 0.1], [0.0, 12.0, 0.1]],
        });
        scene.opaque_modifiers.push(ModifierVolumeDraw {
            mode: ModifierVolumeMode::InclusionLast,
            culling_mode: CullingMode::None,
            first_tri: 0,
            tri_count: 2,
        });

        // 4. Translucent OIT test: submit NEAR 50% blue (z=0.9) BEFORE FAR 100% yellow (z=0.6)
        // overlapping (15, 3) -> OIT sorts back-to-front: yellow (255,255,0) then 50% blue -> (~128, ~128, ~128)!
        let base_tr = scene.vertices.len() as u32;
        for &(x, y) in &[(12.0, 0.0), (28.0, 0.0), (12.0, 16.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.9,
                base_color: [0.0, 0.0, 1.0, 0.5],
                ..Default::default()
            });
        }
        for &(x, y) in &[(12.0, 0.0), (28.0, 0.0), (12.0, 16.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.6,
                base_color: [1.0, 1.0, 0.0, 1.0],
                ..Default::default()
            });
        }
        let idx2 = scene.indices.len() as u32;
        scene.indices.extend_from_slice(&[
            base_tr,
            base_tr + 1,
            base_tr + 2,
            base_tr + 3,
            base_tr + 4,
            base_tr + 5,
        ]);
        scene.translucent.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Translucent,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw(
                    ((BlendFactor::SrcAlpha as u32) << 29)
                        | ((BlendFactor::InvSrcAlpha as u32) << 26)
                        | ((FogMode::Disabled as u32) << 22)
                        | (1 << 20),
                ),
                ..Default::default()
            },
            index_start: idx2,
            index_count: 6,
        });

        (regs, scene)
    }

    #[test]
    fn vulkan_renders_textured_translucent_oit_modifier_and_2x_scale() {
        let cfg = PvrRenderConfig {
            render_scale: 2,
            fxaa: true,
            anisotropy: 4,
            per_pixel_oit: true,
            ..PvrRenderConfig::default()
        };
        let mut backend = match VulkanPvrBackend::try_new(cfg) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan GPU test (no Vulkan device available): {e}");
                return;
            }
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];
        let fb_addr = 0x0010_0000u32;
        let (regs, scene) = make_test_scene(&mut vram, fb_addr);
        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("vulkan render_scene");

        let mut frame = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut frame);
        assert_eq!((frame.width, frame.height), (128, 128));

        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 128 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Background color (0x10, 0x20, 0x30) at untouched bottom-left (10, 116)
        let bg = px(10, 116);
        assert!(
            (10..=24).contains(&bg[0]) && (24..=40).contains(&bg[1]) && (40..=56).contains(&bg[2]),
            "unexpected background {bg:?}"
        );

        // Unshadowed red opaque pixel at 2x (10, 50)
        let red = px(10, 50);
        assert!(red[0] > 230 && red[1] < 20 && red[2] < 20, "expected red, got {red:?}");

        // Cheap-shadowed red inside modifier volume at 2x (6, 6) -> ~50% red (~128)
        let shad = px(6, 6);
        assert!(
            (105..=150).contains(&shad[0]) && shad[1] < 20 && shad[2] < 20,
            "expected ~50% shadowed red, got {shad:?}"
        );

        // OIT back-to-front sorted pixel at 2x (30, 6): 50% blue over 100% yellow -> (~128, ~128, ~128)
        let oit = px(30, 6);
        assert!(
            (105..=150).contains(&oit[0])
                && (105..=150).contains(&oit[1])
                && (105..=150).contains(&oit[2]),
            "expected OIT gray blend, got {oit:?}"
        );

        // Textured green pixel at 2x (112, 84)
        let green = px(112, 84);
        assert!(green[0] < 20 && green[1] > 230 && green[2] < 20, "expected green, got {green:?}");

        // Verify lazy VRAM writeback: no synchronous writeback occurred yet,
        // `overlaps_pending_writeback` reports true for `fb_addr`, and explicit
        // `flush_vram_writeback` populates 32-bit VRAM accurately!
        assert!(backend.has_pending_vram_writeback());
        assert_eq!(backend.vram_writeback_flushes(), 0);
        assert!(backend.overlaps_pending_writeback(fb_addr, 64));
        assert!(!backend.overlaps_pending_writeback(0x0040_0000, 64));
        backend.flush_vram_writeback(&mut vram);
        assert!(!backend.has_pending_vram_writeback());
        assert_eq!(backend.vram_writeback_flushes(), 1);

        let mut vram_frame = PvrFrame::default();
        scanout_display_rgba(&regs, cfg, &vram, &mut vram_frame);
        assert_eq!((vram_frame.width, vram_frame.height), (64, 64));
        let off = (42 * 64 + 56) * 4;
        assert!(
            vram_frame.rgba[off + 1] > 230,
            "expected green in 1x VRAM writeback, got {:?}",
            &vram_frame.rgba[off..off + 4]
        );
    }

    #[test]
    fn vulkan_direct_2d_vram_scanout_and_unix_exports() {
        let mut backend = match VulkanPvrBackend::try_new(PvrRenderConfig::default()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan 2D/export test (no Vulkan device available): {e}");
                return;
            }
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let fb = 0x0020_0000u32;
        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_R_SOF1, fb);
        regs.set(reg_offset::FB_R_CTRL, 1 | (3 << 2)); // enable + 0888
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 31); // 32x16
        vram_write_u32_32(&mut vram, fb + (4 * 32 + 7) * 4, 0x00AB_CDEF);

        backend.sync_regs(&regs);
        let mut frame = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut frame);
        assert_eq!((frame.width, frame.height), (32, 16));
        let off = (4 * 32 + 7) * 4;
        assert_eq!(&frame.rgba[off..off + 4], &[0xAB, 0xCD, 0xEF, 255]);

        // Upload 2D frame to Vulkan and exercise Unix SharedPresent / DmabufFrame paths when supported.
        backend.upload_2d_vram_display(&vram).expect("upload 2d");
        #[cfg(unix)]
        {
            backend.has_3d_frame = true;
            if backend.sharing_ids().is_some() {
                let present = backend
                    .present_shared(Vec::new())
                    .expect("present_shared")
                    .expect("shared frame");
                assert_eq!(present.new_buffers.len(), 3);
                assert_eq!(present.frame.size, (32, 16));
                assert_eq!(present.frame.stride, 32 * 4);
            }
            if let Ok(Some(dmabuf)) = backend.present_dmabuf(Vec::new()) {
                assert_eq!(dmabuf.size, (32, 16));
                assert_eq!(dmabuf.stride, 256);
            }
        }

        // Double-buffered 2D-over-3D presentation (e.g. Marionette Company):
        // render a black 3D clear to back buffer FB_W_SOF1 while FB_R_SOF1 shows front
        // buffer, CPU-blit 2D green pixels into the back buffer, then flip FB_R_SOF1.
        let palette = [0u32; 1024];
        let front_fb = 0x0010_8000u32;
        let back_fb = 0x0050_8000u32;
        let mut db_regs = PvrRegs::default();
        db_regs.set(reg_offset::FB_W_CTRL, 0x0000_0001); // RGB565
        db_regs.set(reg_offset::FB_W_LINESTRIDE, 16); // 64px * 2B / 8
        db_regs.set(reg_offset::FB_W_SOF1, back_fb);
        db_regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        db_regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        db_regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        db_regs.set(reg_offset::FB_R_SOF1, front_fb);
        db_regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        db_regs.set(reg_offset::VO_BORDER_COL, 0);

        let mut scene = PvrScene::new();
        scene.populate_render_state(&db_regs, &vram);
        backend.sync_regs(&db_regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("render black back buffer");
        assert!(backend.has_3d_frame());

        for i in 0..(64 * 64) {
            let off = (back_fb as usize) + i * 2;
            vram[off..off + 2].copy_from_slice(&0x07E0u16.to_le_bytes());
        }
        backend.on_vram_write(back_fb, 64 * 64 * 2);
        assert!(
            !backend.has_3d_frame(),
            "CPU write overlapping pending back-buffer writeback must switch display to 2D scanout"
        );

        db_regs.set(reg_offset::FB_R_SOF1, back_fb);
        backend.sync_regs(&db_regs);
        let mut out = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut out);
        let mid = (32 * 64 + 32) * 4;
        assert!(
            out.rgba[mid + 1] > 230 && out.rgba[mid] < 20 && out.rgba[mid + 2] < 20,
            "flipped back buffer must display 2D CPU green pixels, got {:?}",
            &out.rgba[mid..mid + 4]
        );
    }

    #[test]
    fn vulkan_punch_through_fog_user_clip_two_volume_and_presort_blend() {
        let cfg = PvrRenderConfig {
            render_scale: 1,
            fxaa: false,
            per_pixel_oit: false, // Exercise hardware blend fallback path too!
            ..PvrRenderConfig::default()
        };
        let mut backend = match VulkanPvrBackend::try_new(cfg) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan PT/fog/two-vol test (no Vulkan device available): {e}");
                return;
            }
        };
        assert!(!backend.device_name().is_empty());
        let devices = enumerate_devices().expect("enumerate_devices");
        assert!(!devices.is_empty());

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];
        let fb_addr = 0x0010_0000u32;

        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        regs.set(reg_offset::FB_W_SOF1, fb_addr);
        regs.set(reg_offset::FB_W_CTRL, 1);
        regs.set(reg_offset::FB_W_LINESTRIDE, (64 * 2) / 8);
        regs.set(reg_offset::FB_R_SOF1, fb_addr);
        regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        regs.set(reg_offset::VO_BORDER_COL, 0);
        regs.set(reg_offset::FPU_SHAD_SCALE, 0); // Two-Volume mode!
        regs.set(reg_offset::PT_ALPHA_REF, 128);
        regs.set(reg_offset::FOG_COL_RAM, 0x00FF_FFFF);
        regs.set(reg_offset::FOG_DENSITY, 128 << 8); // density = 1.0
        regs.fog_table[0] = 0x0000_8080; // 50% white fog for inv_w * 1.0 <= 1.0

        let mut scene = PvrScene::new();
        scene.populate_render_state(&regs, &vram);

        // 1. Two-volume opaque triangle clipped Inside tile (0,0): outside = Red, inside = Green.
        for &(x, y) in &[(0.0, 0.0), (64.0, 0.0), (0.0, 64.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                base_color: [1.0, 0.0, 0.0, 1.0],
                base_color1: [0.0, 1.0, 0.0, 1.0],
                ..Default::default()
            });
        }
        scene.indices.extend_from_slice(&[0, 1, 2]);
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw((FogMode::Disabled as u32) << 22),
                tsp1: TspWord::from_raw((FogMode::Disabled as u32) << 22),
                two_volume: true,
                shadow_affected: true,
                user_clip_mode: dc_pvr::UserClipMode::Inside,
                user_clip_rect: dc_pvr::TileClipRect { min_x: 0, min_y: 0, max_x: 0, max_y: 0 },
                ..Default::default()
            },
            index_start: 0,
            index_count: 3,
        });

        // 2. Table-fogged black opaque triangle at bottom-left (0,40)-(20,40)-(0,60) -> ~50% gray.
        for &(x, y) in &[(0.0, 40.0), (20.0, 40.0), (0.0, 60.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                base_color: [0.0, 0.0, 0.0, 1.0],
                ..Default::default()
            });
        }
        scene.indices.extend_from_slice(&[3, 4, 5]);
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw((FogMode::LookupTable as u32) << 22),
                ..Default::default()
            },
            index_start: 3,
            index_count: 3,
        });

        // 3. Punch-Through: rejected alpha=0.25 at (45,5), accepted alpha=0.8 at (45,45).
        for &(x, y) in &[(40.0, 0.0), (60.0, 0.0), (40.0, 20.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                base_color: [0.0, 0.0, 1.0, 0.25],
                ..Default::default()
            });
        }
        for &(x, y) in &[(40.0, 40.0), (60.0, 40.0), (40.0, 60.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                base_color: [0.0, 0.0, 1.0, 0.8],
                ..Default::default()
            });
        }
        scene.indices.extend_from_slice(&[6, 7, 8, 9, 10, 11]);
        scene.punch_through.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::PunchThrough,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw(((FogMode::Disabled as u32) << 22) | (1 << 20)),
                ..Default::default()
            },
            index_start: 6,
            index_count: 6,
        });

        // 4. Modifier volume inclusion covering (0..16, 0..16).
        scene.opaque_mod_triangles.push(ModifierTriangle {
            verts: [[0.0, 0.0, 0.9], [16.0, 0.0, 0.9], [0.0, 16.0, 0.9]],
        });
        scene.opaque_mod_triangles.push(ModifierTriangle {
            verts: [[0.0, 0.0, 0.1], [16.0, 0.0, 0.1], [0.0, 16.0, 0.1]],
        });
        scene.opaque_modifiers.push(ModifierVolumeDraw {
            mode: ModifierVolumeMode::InclusionLast,
            culling_mode: CullingMode::None,
            first_tri: 0,
            tri_count: 2,
        });

        // 5. Pre-sorted hardware alpha blend translucent triangle over (20, 4): 50% blue over red.
        for &(x, y) in &[(16.0, 0.0), (30.0, 0.0), (16.0, 14.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.7,
                base_color: [0.0, 0.0, 1.0, 0.5],
                ..Default::default()
            });
        }
        scene.indices.extend_from_slice(&[12, 13, 14]);
        scene.translucent.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Translucent,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw(
                    ((BlendFactor::SrcAlpha as u32) << 29)
                        | ((BlendFactor::InvSrcAlpha as u32) << 26)
                        | ((FogMode::Disabled as u32) << 22)
                        | (1 << 20),
                ),
                ..Default::default()
            },
            index_start: 12,
            index_count: 3,
        });

        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("vulkan render");
        let mut frame = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut frame);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Inside two-volume modifier at (4, 4) -> Green!
        assert!(px(4, 4)[1] > 230 && px(4, 4)[0] < 20, "two-vol inside: {:?}", px(4, 4));
        // Outside modifier, inside user clip at (4, 24) -> Red!
        assert!(px(4, 24)[0] > 230 && px(4, 24)[1] < 20, "two-vol outside: {:?}", px(4, 24));
        // Outside user clip tile (0,0) at (36, 4) -> Clipped out (black)!
        assert_eq!(px(36, 4), [0, 0, 0, 255]);
        // Table-fogged black triangle at (5, 45) -> ~50% gray
        assert!((110..=145).contains(&px(5, 45)[0]), "fogged: {:?}", px(5, 45));
        // Punch-through rejected at (45, 5) -> black; accepted at (45, 45) -> blue!
        assert_eq!(px(45, 5), [0, 0, 0, 255]);
        assert!(px(45, 45)[2] > 230, "pt accepted: {:?}", px(45, 45));
        // Pre-sorted hardware alpha blend at (20, 4): 50% blue over red -> purple (~128, 0, ~128)
        let b = px(20, 4);
        assert!((110..=145).contains(&b[0]) && (110..=145).contains(&b[2]), "presort: {b:?}");
    }

    #[test]
    fn vulkan_render_extras_widescreen_hd_pack_and_tex_upscale() {
        use dc_bus::extras::{HdPackHook, TexUpscaleHook, TextureKey, WidescreenHook};

        struct MockWs;
        impl WidescreenHook for MockWs {
            fn enabled(&self) -> bool {
                true
            }
            fn preferred_aspect(&self) -> Option<f64> {
                Some(16.0 / 9.0)
            }
            fn horizontal_scale(&self) -> f32 {
                0.75
            }
        }
        struct MockHd {
            calls: usize,
        }
        impl HdPackHook for MockHd {
            fn enabled(&self) -> bool {
                true
            }
            fn lookup(&mut self, _key: TextureKey) -> Option<(u32, u32, Vec<u8>)> {
                self.calls += 1;
                let mut rgba = vec![0u8; 16 * 16 * 4];
                for px in rgba.as_chunks_mut::<4>().0 {
                    *px = [255, 0, 255, 255]; // Magenta HD replacement
                }
                Some((16, 16, rgba))
            }
        }
        struct MockUp {
            calls: usize,
        }
        impl TexUpscaleHook for MockUp {
            fn enabled(&self) -> bool {
                true
            }
            fn upscale(&mut self, key: TextureKey, _rgba: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
                self.calls += 1;
                let nw = u32::from(key.width) * 2;
                let nh = u32::from(key.height) * 2;
                let mut out = vec![0u8; (nw * nh * 4) as usize];
                for px in out.as_chunks_mut::<4>().0 {
                    *px = [0, 255, 255, 255]; // Cyan upscaled marker
                }
                Some((nw, nh, out))
            }
        }

        let mut backend = match VulkanPvrBackend::try_new(PvrRenderConfig::default()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan extras test (no Vulkan device available): {e}");
                return;
            }
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];
        let fb = 0x0010_0000u32;
        let tex_addr = 0x0008_0000u32;
        for i in 0..64u32 {
            vram_write_u16_64(&mut vram, tex_addr + i * 2, 0xF800); // Red 8x8 RGB565
        }

        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        regs.set(reg_offset::FB_W_SOF1, fb);
        regs.set(reg_offset::FB_W_CTRL, 1);
        regs.set(reg_offset::FB_W_LINESTRIDE, (64 * 2) / 8);
        regs.set(reg_offset::FB_R_SOF1, fb);
        regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        regs.set(reg_offset::VO_BORDER_COL, 0);

        let mut scene = PvrScene::new();
        scene.populate_render_state(&regs, &vram);

        // Textured 3D quad x=[0..64], y=[0..32], z=0.5 (squeezed to [8..56] under 0.75 widescreen).
        for &(x, y, u, v) in &[
            (0.0, 0.0, 0.0, 0.0),
            (64.0, 0.0, 1.0, 0.0),
            (64.0, 32.0, 1.0, 1.0),
            (0.0, 32.0, 0.0, 1.0),
        ] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                u,
                v,
                base_color: [1.0; 4],
                ..Default::default()
            });
        }
        // 2D near-plane HUD quad x=[0..64], y=[40..60], z=1.0 (preserved!).
        for &(x, y) in &[(0.0, 40.0), (64.0, 40.0), (64.0, 60.0), (0.0, 60.0)] {
            scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 1.0,
                base_color: [0.0, 1.0, 0.0, 1.0],
                ..Default::default()
            });
        }
        scene.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw(((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25)),
                tsp: TspWord::from_raw(
                    ((FogMode::Disabled as u32) << 22) | ((ShadingMode::Decal as u32) << 6),
                ),
                tcw: TcwWord::from_raw((1 << 27) | (1 << 26) | (tex_addr >> 3)),
                ..Default::default()
            },
            index_start: 0,
            index_count: 6,
        });
        scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw((DepthMode::GreaterOrEqual as u32) << 29),
                tsp: TspWord::from_raw((FogMode::Disabled as u32) << 22),
                ..Default::default()
            },
            index_start: 6,
            index_count: 6,
        });

        backend.sync_regs(&regs);

        // Pass 1: Widescreen + HD Pack + Upscaler (HD pack wins & caches across 2 frames).
        let ws = MockWs;
        let mut hd = MockHd { calls: 0 };
        let mut up = MockUp { calls: 0 };
        {
            let mut extras = RenderExtras {
                widescreen: Some(&ws),
                tex_upscale: Some(&mut up),
                hd_packs: Some(&mut hd),
            };
            backend
                .render_scene_with_extras(&scene, &mut vram, &palette, &mut extras)
                .expect("vk1");
            backend
                .render_scene_with_extras(&scene, &mut vram, &palette, &mut extras)
                .expect("vk2");
        }
        assert_eq!(hd.calls, 1);
        assert_eq!(up.calls, 0);

        let mut frame = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut frame);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };
        assert_eq!(px(2, 16), [0, 0, 0, 255]); // Squeezed 3D left pillar
        assert!(px(32, 16)[0] > 230 && px(32, 16)[2] > 230); // HD magenta
        assert!(px(2, 50)[1] > 230); // Preserved 2D HUD green at x=2

        // Pass 2: Upscaler only -> Cyan and cached across 2 frames!
        {
            let mut extras =
                RenderExtras { widescreen: None, tex_upscale: Some(&mut up), hd_packs: None };
            backend
                .render_scene_with_extras(&scene, &mut vram, &palette, &mut extras)
                .expect("vk3");
            backend
                .render_scene_with_extras(&scene, &mut vram, &palette, &mut extras)
                .expect("vk4");
        }
        assert_eq!(up.calls, 1);
        backend.read_display_rgba(&vram, &mut frame);
        let o = (16 * 64 + 2) * 4;
        assert!(
            frame.rgba[o] < 20 && frame.rgba[o + 1] > 230 && frame.rgba[o + 2] > 230,
            "expected cyan upscaled tex on Vulkan, got {:?}",
            &frame.rgba[o..o + 4]
        );
    }

    #[cfg(unix)]
    #[test]
    fn vulkan_shared_and_dmabuf_rings_never_block_when_all_slots_held_by_host() {
        let Ok(mut backend) = VulkanPvrBackend::try_new(PvrRenderConfig::default()) else {
            return;
        };
        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];
        let (regs, scene) = make_test_scene(&mut vram, 0x0010_0000);
        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("render");

        if backend.sharing_ids().is_some() {
            let p1 = backend.present_shared(Vec::new()).expect("s1").expect("slot 1");
            let p2 = backend.present_shared(Vec::new()).expect("s2").expect("slot 2");
            let p3 = backend.present_shared(Vec::new()).expect("s3").expect("slot 3");
            assert_ne!(p1.frame.id, p2.frame.id);
            assert_ne!(p2.frame.id, p3.frame.id);
            // All 3 slots are InUseByHost: 4th call MUST return Ok(None) immediately without waiting!
            assert!(
                backend.present_shared(Vec::new()).expect("s4").is_none(),
                "SharedRing must return None when all slots are held by host"
            );
        }

        if let Some(d1) = backend.present_dmabuf(Vec::new()).expect("d1") {
            let d2 = backend.present_dmabuf(Vec::new()).expect("d2").expect("dmabuf 2");
            let d3 = backend.present_dmabuf(Vec::new()).expect("d3").expect("dmabuf 3");
            assert_ne!(d1.id, d2.id);
            assert_ne!(d2.id, d3.id);
            // All 3 slots held -> must return Ok(None).
            assert!(backend.present_dmabuf(Vec::new()).expect("d4").is_none());
            // Releasing d1 allows immediate reuse of d1.id!
            let d5 = backend
                .present_dmabuf(vec![d1.id])
                .expect("d5")
                .expect("reused released dmabuf slot");
            assert_eq!(d5.id, d1.id);
        }
    }

    #[test]
    fn vulkan_lazy_vram_writeback_zero_flushes_steady_and_auto_flushes_rtt() {
        let cfg = PvrRenderConfig { render_scale: 1, fxaa: false, ..PvrRenderConfig::default() };
        let Ok(mut backend) = VulkanPvrBackend::try_new(cfg) else {
            return;
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];

        // 1. Steady double-buffered display frames (64x64 at 0x0010_0000 and 0x0012_0000):
        // must execute ZERO synchronous GPU->VRAM flushes across 6 consecutive async frames!
        let fb_a = 0x0010_0000u32;
        let fb_b = 0x0012_0000u32;
        let (regs_a, mut scene_a) = make_test_scene(&mut vram, fb_a);
        let (mut regs_b, mut scene_b) = make_test_scene(&mut vram, fb_b);
        regs_b.set(reg_offset::FB_R_SOF1, fb_a);
        scene_a.populate_render_state(&regs_a, &vram);
        scene_b.populate_render_state(&regs_b, &vram);
        for frame_idx in 0..6 {
            if frame_idx % 2 == 0 {
                backend.sync_regs(&regs_a);
                backend.render_scene(&scene_a, &mut vram, &palette).expect("steady A");
            } else {
                backend.sync_regs(&regs_b);
                backend.render_scene(&scene_b, &mut vram, &palette).expect("steady B");
            }
        }
        assert_eq!(
            backend.vram_writeback_flushes(),
            0,
            "steady display frames must never trigger synchronous VRAM writeback"
        );
        assert!(backend.overlaps_pending_writeback(fb_b, 128));
        assert!(!backend.overlaps_pending_writeback(fb_a, 128));

        // 2. Render-To-Texture (RTT): Render solid cyan to 32-bit VRAM at `rtt_32 = 0x0020_0000`
        // (which aliases 64-bit `rtt_64 = 0x0040_0000` in Bank 0), then immediately render a second
        // scene sampling a non-twiddled RGB565 texture at `rtt_64` WITHOUT manual flush!
        let rtt_32 = 0x0020_0000u32;
        let rtt_64 = 0x0040_0000u32;
        let mut rtt_regs = PvrRegs::default();
        rtt_regs.set(reg_offset::FB_X_CLIP, 15 << 16);
        rtt_regs.set(reg_offset::FB_Y_CLIP, 15 << 16);
        rtt_regs.set(reg_offset::FB_W_SOF1, rtt_32);
        rtt_regs.set(reg_offset::FB_W_CTRL, 1); // RGB565
        rtt_regs.set(reg_offset::FB_W_LINESTRIDE, (16 * 2) / 8);
        rtt_regs.set(reg_offset::VO_BORDER_COL, 0x0000_FFFF); // Solid cyan clear!
        rtt_regs.set(reg_offset::FB_R_SOF1, fb_a);
        rtt_regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        rtt_regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);

        let mut rtt_scene = PvrScene::new();
        rtt_scene.populate_render_state(&rtt_regs, &vram);
        backend.sync_regs(&rtt_regs);
        backend.render_scene(&rtt_scene, &mut vram, &palette).expect("rtt pass 1");
        assert!(backend.overlaps_pending_writeback(rtt_32, 32));
        assert!(backend.overlaps_pending_writeback_64(rtt_64, 512));

        // Pass 2: sample `rtt_64` as a 16x16 non-twiddled RGB565 texture onto a full-screen quad!
        let mut disp_regs = regs_a.clone();
        disp_regs.set(reg_offset::VO_BORDER_COL, 0);
        let mut disp_scene = PvrScene::new();
        disp_scene.populate_render_state(&disp_regs, &vram);
        for &(x, y, u, v) in &[
            (0.0, 0.0, 0.0, 0.0),
            (64.0, 0.0, 1.0, 0.0),
            (64.0, 64.0, 1.0, 1.0),
            (0.0, 64.0, 0.0, 1.0),
        ] {
            disp_scene.vertices.push(SceneVertex {
                x,
                y,
                inv_w: 0.5,
                u,
                v,
                base_color: [1.0; 4],
                ..Default::default()
            });
        }
        disp_scene.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        disp_scene.opaque.push(SceneDrawGroup {
            params: PolygonParams {
                list_type: ListType::Opaque,
                isp: IspWord::from_raw(((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25)),
                // 16x16 (tex_u=1, tex_v=1), Decal shading, Fog disabled
                tsp: TspWord::from_raw(
                    ((FogMode::Disabled as u32) << 22)
                        | ((ShadingMode::Decal as u32) << 6)
                        | (1 << 3)
                        | 1,
                ),
                // RGB565 (1<<27), Non-twiddled (1<<26), tex_addr_64 = rtt_64
                tcw: TcwWord::from_raw((1 << 27) | (1 << 26) | (rtt_64 >> 3)),
                ..Default::default()
            },
            index_start: 0,
            index_count: 6,
        });
        backend.sync_regs(&disp_regs);
        backend.render_scene(&disp_scene, &mut vram, &palette).expect("rtt pass 2");

        // Automatic RTT flush MUST have fired exactly once before Pass 2!
        assert_eq!(backend.vram_writeback_flushes(), 1);
        assert_eq!(dc_pvr::vram_read_u16_32(&vram, rtt_32), 0x07FF);
        let mut frame = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut frame);
        // `rtt_32` wrote RGB565 cyan (`0x07FF`) linearly to Bank 0 (`0x0020_0000`),
        // so texel (0, 0) sampled via 64-bit `rtt_64` at screen (2, 2) reads exact cyan (0, 255, 255)!
        let px = &frame.rgba[(2 * 64 + 2) * 4..(2 * 64 + 2) * 4 + 4];
        assert!(
            px[0] < 20 && px[1] > 230 && px[2] > 230,
            "expected cyan RTT texel after automatic lazy flush, got {px:?}"
        );

        // 3. CPU write overlapping pending writeback cancels deferred flush so fresh CPU data wins.
        assert!(backend.overlaps_pending_writeback(fb_a, 16));
        backend.on_vram_write(fb_a, 16);
        assert!(!backend.has_pending_vram_writeback());
    }

    #[test]
    fn read_frame_rgba_into_writes_directly_without_bounce_buffer() {
        let cfg = PvrRenderConfig { render_scale: 1, ..PvrRenderConfig::default() };
        let mut backend = match VulkanPvrBackend::try_new(cfg) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping read_frame_rgba_into test (no Vulkan device): {e}");
                return;
            }
        };
        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];
        let (regs, scene) = make_test_scene(&mut vram, 0x0010_0000);
        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("render_scene");

        let (w, h) = backend.output_dimensions();
        let mut direct = vec![0u8; (w * h * 4) as usize];
        let got = backend.read_frame_rgba_into(&mut direct).expect("read_frame_rgba_into");
        assert_eq!(got, (w, h));
        // Unshadowed red triangle at (5, 25)
        let o = (25 * w as usize + 5) * 4;
        assert!(
            direct[o] > 230 && direct[o + 1] < 20 && direct[o + 2] < 20,
            "expected red pixel, got {:?}",
            &direct[o..o + 4]
        );
    }

    #[test]
    fn vulkan_64bit_rtt_writeback_and_linear_depth_ordering() {
        let mut backend = match VulkanPvrBackend::try_new(PvrRenderConfig {
            render_scale: 1,
            fxaa: false,
            anisotropy: 1,
            ..PvrRenderConfig::default()
        }) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan test (no Vulkan device available): {e}");
                return;
            }
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];

        // 1. Render-To-Texture to 64-bit VRAM (FB_W_SOF1 bit 24 = 0x0100_0000, Rez pattern).
        let rtt_addr_64 = 0x0020_0000u32;
        let mut rtt_regs = PvrRegs::default();
        rtt_regs.set(reg_offset::FB_W_CTRL, 0x0000_0001); // RGB565
        rtt_regs.set(reg_offset::FB_W_LINESTRIDE, 4); // 16 px * 2B / 8 = 4
        rtt_regs.set(reg_offset::FB_W_SOF1, 0x0100_0000 | rtt_addr_64);
        rtt_regs.set(reg_offset::FB_X_CLIP, 15 << 16);
        rtt_regs.set(reg_offset::FB_Y_CLIP, 15 << 16);
        rtt_regs.set(reg_offset::TA_GLOB_TILE_CLIP, (19 << 16) | 19);
        rtt_regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (479 << 10) | 319);

        let mut rtt_scene = PvrScene::new();
        rtt_scene.populate_render_state(&rtt_regs, &vram);
        assert!(rtt_scene.fb_w_64bit);
        rtt_scene.background.present = false;
        rtt_scene.background.clear_color = [0.0, 1.0, 0.0, 1.0]; // Pure green
        backend.sync_regs(&rtt_regs);
        backend.render_scene(&rtt_scene, &mut vram, &palette).expect("render 64-bit RTT scene");
        // 64-bit RTT writes immediately into 64-bit interleaved VRAM without presenting RTT.
        let tcw = TcwWord::from_raw((1 << 27) | (1 << 26) | (rtt_addr_64 >> 3)); // RGB565 non-twiddled
        let decoded = dc_pvr::decode_texture(
            tcw,
            16,
            16,
            0,
            dc_pvr::PaletteFormat::Argb1555,
            &vram,
            &palette,
        );
        let px = &decoded.rgba[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4];
        assert!(
            px[0] < 16 && px[1] > 230 && px[2] < 16,
            "expected green 64-bit RTT texel, got {px:?}"
        );

        // 1b. A 64-bit RTT pass after a 3D display pass must keep `has_3d_frame` true
        // and leave the 3D display targets and dimensions intact (no 640x480 <-> 640x478
        // fallback or display target teardown).
        let (disp_regs, disp_scene) = make_test_scene(&mut vram, 0x0010_0000);
        backend.sync_regs(&disp_regs);
        backend.render_scene(&disp_scene, &mut vram, &palette).expect("render display scene");
        assert!(backend.has_3d_frame());
        let disp_dims = backend.output_dimensions();
        backend.sync_regs(&rtt_regs);
        backend.render_scene(&rtt_scene, &mut vram, &palette).expect("render 64-bit RTT after 3D");
        assert!(backend.has_3d_frame(), "64-bit RTT must not clear has_3d_frame");
        assert_eq!(
            backend.output_dimensions(),
            disp_dims,
            "64-bit RTT must not resize display render targets"
        );

        // 2. Verify exact screen-linear 1/W depth: a small green quad slightly in front
        // of a large tilted red quad spanning inv_w = 0.01..1.0 must win the depth test.
        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_W_CTRL, 0x0000_0001);
        regs.set(reg_offset::FB_W_LINESTRIDE, 16); // 64 px * 2B / 8
        regs.set(reg_offset::FB_W_SOF1, 0x0000_0000);
        regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        let mut scene = PvrScene::new();
        scene.populate_render_state(&regs, &vram);
        scene.background.present = true;
        scene.background.depth = 0.0001;
        scene.background.clear_color = [0.0, 0.0, 0.0, 1.0];

        // Large tilted red quad from y=0 (inv_w=0.01) to y=64 (inv_w=1.0).
        // True screen-linear inv_w at y=32 is 0.505.
        let red = [1.0, 0.0, 0.0, 1.0];
        let v0 = scene.vertices.len() as u32;
        scene.vertices.extend_from_slice(&[
            SceneVertex { x: 0.0, y: 0.0, inv_w: 0.01, base_color: red, ..Default::default() },
            SceneVertex { x: 64.0, y: 0.0, inv_w: 0.01, base_color: red, ..Default::default() },
            SceneVertex { x: 64.0, y: 64.0, inv_w: 1.0, base_color: red, ..Default::default() },
            SceneVertex { x: 0.0, y: 64.0, inv_w: 1.0, base_color: red, ..Default::default() },
        ]);
        scene.indices.extend_from_slice(&[v0, v0 + 1, v0 + 2, v0, v0 + 2, v0 + 3]);
        let mut p_red = PolygonParams::default();
        p_red.isp.depth_mode = DepthMode::GreaterOrEqual;
        p_red.tsp.fog_mode = FogMode::Disabled;
        scene.opaque.push(SceneDrawGroup { params: p_red, index_start: 0, index_count: 6 });

        // Small blue quad at y=28..36 with inv_w=0.45 (BEHIND true road 0.505, so red MUST win!).
        // Under old non-linear inv_w/(inv_w+1), road at y=32 got 0.255 while blue got 0.310 (wrong!).
        let blue = [0.0, 0.0, 1.0, 1.0];
        let v1 = scene.vertices.len() as u32;
        scene.vertices.extend_from_slice(&[
            SceneVertex { x: 24.0, y: 28.0, inv_w: 0.45, base_color: blue, ..Default::default() },
            SceneVertex { x: 40.0, y: 28.0, inv_w: 0.45, base_color: blue, ..Default::default() },
            SceneVertex { x: 40.0, y: 36.0, inv_w: 0.45, base_color: blue, ..Default::default() },
            SceneVertex { x: 24.0, y: 36.0, inv_w: 0.45, base_color: blue, ..Default::default() },
        ]);
        scene.indices.extend_from_slice(&[v1, v1 + 1, v1 + 2, v1, v1 + 2, v1 + 3]);
        scene.opaque.push(SceneDrawGroup { params: p_red, index_start: 6, index_count: 6 });

        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("render linear depth test");
        let mut out = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut out);
        let mid = (32 * 64 + 32) * 4;
        assert!(
            out.rgba[mid] > 230 && out.rgba[mid + 2] < 20,
            "expected red front plane to beat blue behind plane at linear inv_w=0.505 > 0.45, got {:?}",
            &out.rgba[mid..mid + 4]
        );
    }

    #[test]
    fn vulkan_wince_1e6_quad_passes_greater_against_28bit_isp_backgnd_d() {
        let mut backend = match VulkanPvrBackend::try_new(PvrRenderConfig::default()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("skipping Vulkan test (no Vulkan device available): {e}");
                return;
            }
        };

        let mut vram = vec![0u8; VRAM_SIZE];
        let palette = [0u32; 1024];

        let mut regs = PvrRegs::default();
        regs.set(reg_offset::FB_W_CTRL, 0x0000_0001);
        regs.set(reg_offset::FB_W_LINESTRIDE, 16);
        regs.set(reg_offset::FB_W_SOF1, 0x0000_0000);
        regs.set(reg_offset::FB_X_CLIP, 63 << 16);
        regs.set(reg_offset::FB_Y_CLIP, 63 << 16);
        regs.set(reg_offset::FB_R_CTRL, 1 | (1 << 2));
        regs.set(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31);
        regs.set(reg_offset::ISP_BACKGND_D, 1.0e-6f32.to_bits());

        let mut scene = PvrScene::new();
        scene.populate_render_state(&regs, &vram);
        assert_eq!(scene.background.depth.to_bits(), 0x3586_37B0);

        let green = [0.0, 1.0, 0.0, 1.0];
        scene.vertices.extend_from_slice(&[
            SceneVertex { x: 0.0, y: 0.0, inv_w: 1.0e-6, base_color: green, ..Default::default() },
            SceneVertex { x: 64.0, y: 0.0, inv_w: 1.0e-6, base_color: green, ..Default::default() },
            SceneVertex {
                x: 64.0,
                y: 64.0,
                inv_w: 1.0e-6,
                base_color: green,
                ..Default::default()
            },
            SceneVertex { x: 0.0, y: 64.0, inv_w: 1.0e-6, base_color: green, ..Default::default() },
        ]);
        scene.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        let mut params = PolygonParams::default();
        params.isp.depth_mode = DepthMode::Greater;
        params.tsp.fog_mode = FogMode::Disabled;
        scene.opaque.push(SceneDrawGroup { params, index_start: 0, index_count: 6 });

        backend.sync_regs(&regs);
        backend.render_scene(&scene, &mut vram, &palette).expect("render WinCE 1e-6 quad");
        let mut out = PvrFrame::default();
        backend.read_display_rgba(&vram, &mut out);
        let mid = (32 * 64 + 32) * 4;
        assert!(
            out.rgba[mid + 1] > 230 && out.rgba[mid] < 20,
            "expected green 1e-6 quad to pass DepthMode::Greater against 28-bit ISP_BACKGND_D, got {:?}",
            &out.rgba[mid..mid + 4]
        );
    }
}
