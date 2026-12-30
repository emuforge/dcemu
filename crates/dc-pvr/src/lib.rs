//! Sega Dreamcast PowerVR2 CLX2 / HOLLY graphics core.
//!
//! Provides:
//! - Complete PowerVR2 register file (`0x005F_8000..=0x005F_9FFF`), including
//!   128-entry Fog Table (`0x005F_8200..=0x005F_83FF`) and 1024-entry Palette
//!   RAM (`0x005F_9000..=0x005F_9FFF`).
//! - Dual-path 8 MiB Video RAM (`0x0400_0000` 64-bit interleaved and
//!   `0x0500_0000` 32-bit linear) plus `LMMODE0`/`LMMODE1` TA texture path and
//!   hardware YUV420/YUV422 macroblock converter (`0x1080_0000`).
//! - Full Tile Accelerator (TA) 32-byte/64-byte FIFO packet parser building a
//!   clean, backend-agnostic [`PvrScene`] shared by [`SoftwarePvrBackend`] and
//!   the Vulkan hardware backend (`dc-pvr-vk`).
//! - Full PowerVR2 texture decoder and dirty-tracked RGBA8888 texture cache
//!   (twiddled square/rectangular, non-twiddled/strided, VQ, mipmaps, YUV422,
//!   4bpp/8bpp paletted, BumpMap).
//! - Exact 1x software reference TBDR rasterizer implementing
//!   [`dc_bus::PvrBackend`], writing back into 32-bit VRAM and scanning out
//!   both 3D and direct 2D CPU framebuffers.
//! - Sync Pulse Generator (SPG) scanline/frame timing and `PVR2\0` `forge-state`
//!   savestate support.
#![forbid(unsafe_code)]

pub mod raster;
pub mod regs;
pub mod scene;
pub mod ta;
pub mod texture;
pub mod vram;
pub mod yuv;

use std::any::Any;

use dc_bus::clock::{Cycle, SH4_CYCLES_PER_NTSC_FRAME, SH4_CYCLES_PER_PAL_FRAME};
use dc_bus::config::PvrRenderConfig;
use dc_bus::extras::ExtraHooks;
use dc_bus::irq::{IrqController, isterr, istnrm};
use dc_bus::map::VRAM_SIZE;
use dc_bus::traits::{PvrBackend, PvrFrame};
use forge_state::{StateIo, Stateful};

pub use raster::{SoftwareRasterizer, scanout_display_rgba};
pub use regs::{
    FbReadCtrl, FbReadDepth, FbWriteCtrl, FbWriteFormat, PVR_CHIP_ID, PVR_REVISION, PaletteFormat,
    PvrRegs, YuvTexCtrl, fog_table_lookup_raw, reg_offset, unpack_argb8888_f32,
};
pub use scene::{
    BackgroundPlane, BlendFactor, CullingMode, DepthMode, FilterMode, FogMode, IspWord, ListType,
    ModifierTriangle, ModifierVolumeDraw, ModifierVolumeMode, PixelFormat, PolygonParams, PvrScene,
    SceneDrawGroup, SceneVertex, ShadingMode, TcwWord, TileClipRect, TspWord, UserClipMode,
    resolve_render_bounds, split_coplanar_oit_ranges,
};
pub use ta::{TaPacketEvent, TaParser, decode_uv16, encode_uv16};
pub use texture::{
    DecodedTexture, MIP_OFFSET_4B, MIP_OFFSET_8B, MIP_OFFSET_16B, MIP_OFFSET_VQ, RenderExtras,
    TextureCache, TextureCacheKey, VQ_CODEBOOK_BYTES, apply_widescreen_x, decode_argb1555,
    decode_argb4444, decode_palette_entry, decode_rgb565, decode_texture, fnv1a_hash64,
    mipmap_offset, texture_byte_size, twiddle_index,
};
pub use vram::{
    VRAM_MASK, VramDirtyTracker, vram_32_to_64_offset, vram_64_to_32_offset, vram_read_f32_32,
    vram_read_f32_64, vram_read_u8_32, vram_read_u8_64, vram_read_u16_32, vram_read_u16_64,
    vram_read_u32_32, vram_read_u32_64, vram_write_bytes_32, vram_write_bytes_64, vram_write_u8_32,
    vram_write_u8_64, vram_write_u16_32, vram_write_u16_64, vram_write_u32_32, vram_write_u32_64,
    write_ta_texture_path,
};
pub use yuv::{YuvConverter, yuv_to_rgb};

/// Combined `ISTNRM` bits raised when PowerVR2 finishes a `STARTRENDER` pass:
/// bit 0 (`END_OF_RENDER_VIDEO`), bit 1 (`END_OF_RENDER_ISP`), bit 2 (`END_OF_RENDER_TSP`).
const PVR_RENDER_DONE_ALL: u32 = (1 << 0) | (1 << 1) | istnrm::PVR_RENDER_DONE;

/// Exact 1x CPU reference PowerVR2 backend implementing [`dc_bus::PvrBackend`].
#[derive(Clone, Debug)]
pub struct SoftwarePvrBackend {
    config: PvrRenderConfig,
    regs: PvrRegs,
    ta: TaParser,
    scene: PvrScene,
    rasterizer: SoftwareRasterizer,
    tex_cache: TextureCache,
    dirty: VramDirtyTracker,
    last_palette_hash: u64,
    palette_dirty: bool,
    ta_packets: u64,
    renders: u64,
}

impl Default for SoftwarePvrBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwarePvrBackend {
    /// Creates a new software reference PowerVR2 renderer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: PvrRenderConfig::default(),
            regs: PvrRegs::default(),
            ta: TaParser::new(),
            scene: PvrScene::new(),
            rasterizer: SoftwareRasterizer::new(),
            tex_cache: TextureCache::new(),
            dirty: VramDirtyTracker::new(),
            last_palette_hash: 0,
            palette_dirty: true,
            ta_packets: 0,
            renders: 0,
        }
    }

    /// Synchronizes PowerVR2 core registers and the 128-entry Fog Table from [`Pvr`].
    pub fn sync_regs(&mut self, regs: &PvrRegs) {
        if self.regs.palette_format() != regs.palette_format() {
            self.dirty.mark_palette_dirty();
            self.palette_dirty = true;
        }
        self.regs = regs.clone();
    }

    /// Marks Palette RAM dirty for texture cache invalidation.
    pub fn notify_palette_write(&mut self) {
        self.dirty.mark_palette_dirty();
        self.palette_dirty = true;
    }

    /// Resets TA binning state and clears the pending scene (`TA_LIST_INIT`).
    pub fn list_init(&mut self) {
        self.ta.list_init(&mut self.scene);
    }

    /// Prepares the TA parser to append additional lists to the current scene (`TA_LIST_CONT`).
    pub fn list_continue(&mut self) {
        self.ta.list_continue();
    }

    /// Invalidates all cached textures (e.g., after loading a savestate).
    pub fn invalidate_caches(&mut self) {
        self.dirty.invalidate_all();
        self.tex_cache.clear();
        self.last_palette_hash = 0;
        self.palette_dirty = true;
    }

    /// Returns a read-only view of the currently binned [`PvrScene`].
    #[inline]
    #[must_use]
    pub fn scene(&self) -> &PvrScene {
        &self.scene
    }

    /// Returns `(hits, misses)` statistics from the decoded texture cache.
    #[inline]
    #[must_use]
    pub fn texture_cache_stats(&self) -> (u64, u64) {
        self.tex_cache.stats()
    }

    /// Returns total 32-byte TA packets submitted and total `STARTRENDER` passes executed.
    #[inline]
    #[must_use]
    pub const fn counters(&self) -> (u64, u64) {
        (self.ta_packets, self.renders)
    }

    /// Directly renders a pre-built [`PvrScene`] into 32-bit VRAM using this backend's
    /// software rasterizer and texture cache.
    pub fn render_scene(&mut self, scene: &PvrScene, vram: &mut [u8], palette: &[u32; 1024]) {
        let mut none = RenderExtras::default();
        self.render_scene_with_extras(scene, vram, palette, &mut none);
    }

    /// Directly renders a pre-built [`PvrScene`] into 32-bit VRAM with optional
    /// zero-cost extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`).
    pub fn render_scene_with_extras(
        &mut self,
        scene: &PvrScene,
        vram: &mut [u8],
        palette: &[u32; 1024],
        extras: &mut RenderExtras<'_>,
    ) {
        self.check_palette_hash(palette);
        self.rasterizer.render_scene_with_extras(
            scene,
            self.config,
            vram,
            palette,
            &mut self.tex_cache,
            &mut self.dirty,
            extras,
        );
        self.renders = self.renders.wrapping_add(1);
    }

    fn check_palette_hash(&mut self, palette: &[u32; 1024]) {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &entry in palette {
            h ^= u64::from(entry);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        if h != self.last_palette_hash {
            self.last_palette_hash = h;
            self.dirty.mark_palette_dirty();
        }
    }
}

impl PvrBackend for SoftwarePvrBackend {
    fn name(&self) -> &'static str {
        "Software"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.config = config;
    }

    fn config(&self) -> PvrRenderConfig {
        self.config
    }

    fn on_vram_write(&mut self, offset: u32, len: u32) {
        self.dirty.mark_dirty_32(offset, len);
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
        self.renders = self.renders.wrapping_add(1);
        if self.palette_dirty {
            self.check_palette_hash(palette);
            self.palette_dirty = false;
        }
        self.scene.populate_render_state(&self.regs, vram);
        let mut render_extras = RenderExtras::from_hooks(extras);
        self.rasterizer.render_scene_with_extras(
            &self.scene,
            self.config,
            vram,
            palette,
            &mut self.tex_cache,
            &mut self.dirty,
            &mut render_extras,
        );
    }

    fn sync_regs(&mut self, regs: &[u32; 128], fog_table: &[u32; 128]) {
        SoftwarePvrBackend::sync_regs(self, &PvrRegs { core: *regs, fog_table: *fog_table });
    }

    fn list_init(&mut self) {
        SoftwarePvrBackend::list_init(self);
    }

    fn list_continue(&mut self) {
        SoftwarePvrBackend::list_continue(self);
    }

    fn notify_palette_write(&mut self) {
        SoftwarePvrBackend::notify_palette_write(self);
    }

    fn invalidate_caches(&mut self) {
        SoftwarePvrBackend::invalidate_caches(self);
    }

    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame) {
        scanout_display_rgba(&self.regs, self.config, vram, out);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Snapshot of canonical Tile Accelerator parser and binned scenes handed to
/// hardware [`PvrBackend`] implementations via [`PvrBackend::restore_ta_state`]
/// after a savestate load.
#[derive(Clone, Debug)]
pub struct PvrTaSnapshot {
    /// Restored Tile Accelerator FIFO parser state.
    pub ta: TaParser,
    /// Restored active [`PvrScene`] currently being binned.
    pub scene: PvrScene,
    /// `TA_ISP_BASE` associated with `scene`.
    pub active_ta_isp_base: u32,
    /// Double-buffered completed scenes keyed by `TA_ISP_BASE`.
    pub stashed_scenes: Vec<(u32, PvrScene)>,
}

/// PowerVR2 CLX2 register file, SPG timing, TA parser, YUV converter, palette
/// RAM, Fog Table, and 8 MiB VRAM state.
pub struct Pvr {
    /// 8 MiB Video RAM stored in canonical 32-bit linear layout.
    pub vram: Vec<u8>,
    /// 1024-entry 32-bit Palette RAM (`0x005F_9000..=0x005F_9FFF`).
    pub palette: [u32; 1024],
    /// Core register file (`0x005F_8000..=0x005F_81FF`, 128 x `u32`).
    pub regs: [u32; 128],
    /// 128-entry logarithmic Fog Table (`0x005F_8200..=0x005F_83FF`).
    pub fog_table: [u32; 128],
    /// Canonical Tile Accelerator FIFO packet parser.
    pub ta: TaParser,
    /// Canonical parsed scene built by `ta` (shared with software or Vulkan backends).
    pub scene: PvrScene,
    /// `TA_ISP_BASE` address (masked to 8 MiB VRAM) associated with the active `scene`.
    active_ta_isp_base: u32,
    /// Completed scenes stashed on `TA_LIST_INIT` keyed by `TA_ISP_BASE` so
    /// double-buffered Kamui/Katana games that call `TA_LIST_INIT` for buffer B
    /// before `STARTRENDER` for buffer A (`PARAM_BASE`) render buffer A intact.
    stashed_scenes: Vec<(u32, PvrScene)>,
    /// Hardware YUV420/YUV422 macroblock converter (`0x1080_0000`).
    pub yuv: YuvConverter,
    /// Page-level VRAM and Palette RAM dirty tracker.
    pub dirty: VramDirtyTracker,
    /// Current SPG scanline (`0..total_lines`).
    pub scanline: u32,
    /// Total scanlines per frame (defaults to 525 for 480p / NTSC).
    pub total_lines: u32,
    /// Interlaced field parity (`false` = even / field 1, `true` = odd / field 2).
    pub field_num: bool,
    /// SH-4 cycle at which the current scanline began.
    pub line_start_cycle: Cycle,
    /// Most recent SH-4 cycle passed to [`Self::step_to`].
    last_step_cycle: Cycle,
    /// Deferred SH-4 cycle at which `PVR_RENDER_DONE_ALL` will fire after `STARTRENDER`.
    pending_render_done_at: Option<Cycle>,
    /// Active pluggable rendering backend (Software or Vulkan).
    pub backend: Box<dyn PvrBackend>,
    /// True when core registers or fog table changed since last `backend.sync_regs`.
    backend_regs_dirty: bool,
    /// Cached check for [`SoftwarePvrBackend`] to skip duplicate TA packet parsing.
    is_software_backend: bool,
}

impl Pvr {
    /// Creates a new PowerVR2 core with the provided [`PvrBackend`].
    #[must_use]
    pub fn new(mut backend: Box<dyn PvrBackend>) -> Self {
        let is_software_backend = backend.as_any_mut().is::<SoftwarePvrBackend>();
        let mut pvr = Self {
            vram: vec![0; VRAM_SIZE],
            palette: [0; 1024],
            regs: [0; 128],
            fog_table: [0; 128],
            ta: TaParser::new(),
            scene: PvrScene::new(),
            active_ta_isp_base: 0,
            stashed_scenes: Vec::new(),
            yuv: YuvConverter::new(),
            dirty: VramDirtyTracker::new(),
            scanline: 0,
            total_lines: 525,
            field_num: false,
            line_start_cycle: 0,
            last_step_cycle: 0,
            pending_render_done_at: None,
            backend,
            backend_regs_dirty: true,
            is_software_backend,
        };
        pvr.reset();
        pvr
    }

    /// Resets PowerVR2 registers, Fog Table, SPG timing, TA, YUV converter,
    /// VRAM, and palette RAM.
    pub fn reset(&mut self) {
        self.vram.fill(0);
        self.palette.fill(0);
        let defaults = PvrRegs::default();
        self.regs = defaults.core;
        self.fog_table = defaults.fog_table;
        self.ta.list_init(&mut self.scene);
        self.active_ta_isp_base = 0;
        self.stashed_scenes.clear();
        self.yuv.reset();
        self.dirty.invalidate_all();
        self.scanline = 0;
        self.total_lines = defaults.spg_total_lines();
        self.field_num = false;
        self.line_start_cycle = 0;
        self.last_step_cycle = 0;
        self.pending_render_done_at = None;
        self.backend.sync_regs(&self.regs, &self.fog_table);
        self.backend_regs_dirty = false;
        self.backend.list_init();
        self.backend.invalidate_caches();
    }

    /// Returns a cloned [`PvrRegs`] snapshot of the current core register file
    /// and 128-entry Fog Table.
    #[must_use]
    pub fn pvr_regs(&self) -> PvrRegs {
        PvrRegs { core: self.regs, fog_table: self.fog_table }
    }

    /// Clones all PowerVR2 registers, VRAM, palette, TA/scene, and SPG timing
    /// state using a fresh [`SoftwarePvrBackend`] synchronized to the current registers.
    #[must_use]
    pub fn clone_software(&self) -> Self {
        let mut backend = Box::new(SoftwarePvrBackend::new());
        backend.sync_regs(&self.pvr_regs());
        Self {
            vram: self.vram.clone(),
            palette: self.palette,
            regs: self.regs,
            fog_table: self.fog_table,
            ta: self.ta.clone(),
            scene: self.scene.clone(),
            active_ta_isp_base: self.active_ta_isp_base,
            stashed_scenes: self.stashed_scenes.clone(),
            yuv: self.yuv.clone(),
            dirty: self.dirty.clone(),
            scanline: self.scanline,
            total_lines: self.total_lines,
            field_num: self.field_num,
            line_start_cycle: self.line_start_cycle,
            last_step_cycle: self.last_step_cycle,
            pending_render_done_at: self.pending_render_done_at,
            backend,
            backend_regs_dirty: false,
            is_software_backend: true,
        }
    }

    /// Reads a 32-bit PowerVR2 register (`offset` relative to `0x005F_8000`,
    /// covering core regs `0x000..=0x1FF`, Fog Table `0x200..=0x3FF`, and
    /// Palette RAM `0x1000..=0x1FFF`).
    #[must_use]
    pub fn read_reg(&self, offset: u32) -> u32 {
        if (reg_offset::FOG_TABLE_START..=reg_offset::FOG_TABLE_END).contains(&offset) {
            let idx = ((offset - reg_offset::FOG_TABLE_START) >> 2) as usize;
            return self.fog_table[idx & 0x7F];
        }
        if (0x1000..=0x1FFF).contains(&offset) {
            let idx = ((offset - 0x1000) >> 2) as usize;
            return self.palette[idx & 0x3FF];
        }
        match offset {
            reg_offset::ID => PVR_CHIP_ID,
            reg_offset::REVISION => PVR_REVISION,
            reg_offset::SPG_STATUS => self.spg_status(),
            reg_offset::FB_C_SOF => self.current_fb_sof(),
            reg_offset::TA_YUV_TEX_CNT => {
                if std::env::var_os("DC_YUV_DBG").is_some() {
                    eprintln!("[YUV] read TA_YUV_TEX_CNT -> {}", self.yuv.macroblock_count());
                }
                self.yuv.macroblock_count()
            }
            // Write-only trigger strobes always read back 0 on PowerVR2 hardware.
            // Kamui2's multi-pass TA_LIST_CONT helper tail-calls ReadReg(TA_LIST_INIT)
            // as a flush and returns the read value directly as its status code.
            reg_offset::STARTRENDER | reg_offset::TA_LIST_INIT | reg_offset::TA_LIST_CONT => 0,
            _ => {
                let idx = (offset as usize) >> 2;
                self.regs.get(idx).copied().unwrap_or(0)
            }
        }
    }

    /// Writes a 32-bit PowerVR2 register (`offset` relative to `0x005F_8000`,
    /// covering core regs `0x000..=0x1FF`, Fog Table `0x200..=0x3FF`, and
    /// Palette RAM `0x1000..=0x1FFF`).
    pub fn write_reg(&mut self, offset: u32, val: u32, irqs: &mut dyn IrqController) {
        let mut none = ExtraHooks::default();
        self.write_reg_with_extras(offset, val, irqs, &mut none);
    }

    /// Writes a 32-bit PowerVR2 register with optional zero-cost extra hooks
    /// forwarded to `STARTRENDER` on both software and hardware backends.
    pub fn write_reg_with_extras(
        &mut self,
        offset: u32,
        val: u32,
        irqs: &mut dyn IrqController,
        extras: &mut ExtraHooks,
    ) {
        if (reg_offset::FOG_TABLE_START..=reg_offset::FOG_TABLE_END).contains(&offset) {
            let idx = ((offset - reg_offset::FOG_TABLE_START) >> 2) as usize;
            if self.fog_table[idx & 0x7F] != val {
                self.fog_table[idx & 0x7F] = val;
                self.backend_regs_dirty = true;
            }
            return;
        }
        if (0x1000..=0x1FFF).contains(&offset) {
            let idx = ((offset - 0x1000) >> 2) as usize;
            self.write_palette(idx & 0x3FF, val);
            return;
        }

        // Read-only hardware identity / status registers ignore writes.
        if matches!(
            offset,
            reg_offset::ID
                | reg_offset::REVISION
                | reg_offset::SPG_STATUS
                | reg_offset::FB_C_SOF
                | reg_offset::TA_YUV_TEX_CNT
        ) {
            return;
        }

        // Hardware `ISP_BACKGND_D` only latches the top 28 bits (`[31:4]`); bits `[3:0]` read as 0.
        let val = if offset == reg_offset::ISP_BACKGND_D { val & 0xFFFF_FFF0 } else { val };

        let idx = (offset as usize) >> 2;
        if let Some(slot) = self.regs.get_mut(idx)
            && *slot != val
        {
            *slot = val;
            self.backend_regs_dirty = true;
        }

        match offset {
            reg_offset::SOFTRESET => {
                if (val & 1) != 0 {
                    // Bit 0: Tile Accelerator soft reset.
                    // Hardware resets only the TA FSM, NOT the ISP/OPB data already
                    // written into VRAM. Stash any completed scene under its
                    // `active_ta_isp_base` so double-buffered Kamui games that issue
                    // `SOFTRESET(1)` -> `TA_ISP_BASE(B)` -> `TA_LIST_INIT` ->
                    // `STARTRENDER(A)` preserve buffer A intact.
                    self.flush_yuv_dirty_to_backend();
                    if self.scene.has_geometry() {
                        let finished = std::mem::take(&mut self.scene);
                        self.stash_completed_scene(self.active_ta_isp_base, finished);
                    }
                    self.ta.list_init(&mut self.scene);
                    self.yuv.reset();
                    self.backend.ta_soft_reset();
                }
                if (val & 2) != 0 {
                    // Bit 1: Core / ISP / TSP soft reset.
                    // Resets the rendering pipeline state only; VRAM and already-binned
                    // TA scenes (in `self.scene` / `self.stashed_scenes`) remain intact.
                    self.pending_render_done_at = None;
                }
            }
            reg_offset::SPG_LOAD => {
                let vcount = (val >> 16) & 0x3FF;
                self.total_lines = if vcount == 0 { 525 } else { vcount + 1 };
                if self.scanline >= self.total_lines {
                    self.scanline = 0;
                }
            }
            reg_offset::PAL_RAM_CTRL => {
                self.dirty.mark_palette_dirty();
                self.backend.notify_palette_write();
                self.sync_backend_regs_if_dirty();
            }
            reg_offset::FB_R_CTRL
            | reg_offset::FB_R_SOF1
            | reg_offset::FB_R_SOF2
            | reg_offset::FB_R_SIZE
            | reg_offset::VO_CONTROL => {
                self.sync_backend_regs_if_dirty();
            }
            reg_offset::TA_OL_BASE => {
                self.regs[(reg_offset::TA_NEXT_OPB as usize) >> 2] = val & 0x007F_FFE0;
                self.backend_regs_dirty = true;
            }
            reg_offset::TA_ISP_BASE => {
                self.regs[(reg_offset::TA_ITP_CURRENT as usize) >> 2] = val & 0x007F_FFFC;
                self.backend_regs_dirty = true;
            }
            reg_offset::TA_LIST_INIT => {
                if (val & 0x8000_0000) != 0 {
                    let new_isp_base =
                        self.regs[(reg_offset::TA_ISP_BASE as usize) >> 2] & 0x007F_FFFC;
                    self.regs[(reg_offset::TA_NEXT_OPB as usize) >> 2] =
                        self.regs[(reg_offset::TA_OL_BASE as usize) >> 2] & 0x007F_FFE0;
                    self.regs[(reg_offset::TA_ITP_CURRENT as usize) >> 2] = new_isp_base;
                    self.backend_regs_dirty = true;
                    // On hardware, TA_LIST_INIT starts binning into `new_isp_base`,
                    // overwriting any prior scene at `new_isp_base` while leaving
                    // completed double-buffered scenes at other `TA_ISP_BASE` addresses
                    // intact for `STARTRENDER` (`PARAM_BASE`).
                    if new_isp_base != self.active_ta_isp_base && self.scene.has_geometry() {
                        let finished = std::mem::take(&mut self.scene);
                        self.stash_completed_scene(self.active_ta_isp_base, finished);
                    }
                    self.stashed_scenes.retain(|(b, _)| *b != new_isp_base);
                    self.active_ta_isp_base = new_isp_base;
                    self.ta.list_init(&mut self.scene);
                    // Sync registers before backend.list_init so VulkanPvrBackend sees
                    // the updated TA_ISP_BASE when stashing its own double-buffered scene.
                    self.sync_backend_regs_if_dirty();
                    self.backend.list_init();
                }
            }
            reg_offset::TA_LIST_CONT => {
                if (val & 0x8000_0000) != 0 {
                    let next_init = self.regs[(reg_offset::TA_NEXT_OPB_INIT as usize) >> 2];
                    self.regs[(reg_offset::TA_NEXT_OPB as usize) >> 2] = next_init & 0x007F_FFE0;
                    self.backend_regs_dirty = true;
                    self.ta.list_continue();
                    self.backend.list_continue();
                }
            }
            reg_offset::TA_YUV_TEX_BASE => {
                // Flush any prior partial-grid YUV output before reconfiguring.
                self.flush_yuv_dirty_to_backend();
                let ctrl =
                    YuvTexCtrl::from_raw(self.regs[(reg_offset::TA_YUV_TEX_CTRL as usize) >> 2]);
                self.yuv.configure(val, ctrl);
            }
            reg_offset::TA_YUV_TEX_CTRL => {
                let ctrl = YuvTexCtrl::from_raw(val);
                self.yuv.set_ctrl(ctrl);
            }
            reg_offset::STARTRENDER => {
                self.flush_yuv_dirty_to_backend();
                self.sync_backend_regs_if_dirty();
                if self.is_software_backend {
                    let regs_snap = self.pvr_regs();
                    let param_base =
                        self.regs[(reg_offset::PARAM_BASE as usize) >> 2] & 0x007F_FFFC;
                    let use_stashed = param_base != self.active_ta_isp_base
                        && self.stashed_scenes.iter().any(|(b, _)| *b == param_base);
                    let mut render_extras = RenderExtras::from_hooks(extras);
                    if use_stashed {
                        if let Some((_, stashed)) =
                            self.stashed_scenes.iter_mut().find(|(b, _)| *b == param_base)
                        {
                            stashed.populate_render_state(&regs_snap, &self.vram);
                            if let Some(sw) =
                                self.backend.as_any_mut().downcast_mut::<SoftwarePvrBackend>()
                            {
                                sw.render_scene_with_extras(
                                    stashed,
                                    &mut self.vram,
                                    &self.palette,
                                    &mut render_extras,
                                );
                            }
                        }
                    } else {
                        self.scene.populate_render_state(&regs_snap, &self.vram);
                        if let Some(sw) =
                            self.backend.as_any_mut().downcast_mut::<SoftwarePvrBackend>()
                        {
                            sw.render_scene_with_extras(
                                &self.scene,
                                &mut self.vram,
                                &self.palette,
                                &mut render_extras,
                            );
                        }
                    }
                } else {
                    self.backend.start_render_with_extras(&mut self.vram, &self.palette, extras);
                }
                // Defer END_OF_RENDER by realistic tile-render latency (~160 us / 32,000
                // SH-4 cycles) once SPG stepping is active so Kamui2 games (e.g., MvC2)
                // finish setting their post-STARTRENDER in-progress flag before the ISR fires.
                const RENDER_DONE_LATENCY_CYCLES: u64 = 32_000;
                if self.last_step_cycle > 0 {
                    self.pending_render_done_at =
                        Some(self.last_step_cycle.saturating_add(RENDER_DONE_LATENCY_CYCLES));
                } else {
                    irqs.raise_normal(PVR_RENDER_DONE_ALL);
                }
            }
            _ => {}
        }
    }

    fn stash_completed_scene(&mut self, isp_base: u32, scene: PvrScene) {
        if let Some(pos) = self.stashed_scenes.iter().position(|(b, _)| *b == isp_base) {
            self.stashed_scenes.remove(pos);
        }
        if self.stashed_scenes.len() >= 8 {
            self.stashed_scenes.remove(0);
        }
        self.stashed_scenes.push((isp_base, scene));
    }

    /// Writes a 32-bit entry into Palette RAM (`0x005F_9000..=0x005F_9FFF`) and
    /// marks the texture cache palette generation dirty.
    pub fn write_palette(&mut self, index: usize, val: u32) {
        let idx = index & 0x3FF;
        if self.palette[idx] != val {
            self.palette[idx] = val;
            self.dirty.mark_palette_entry_dirty(idx);
            self.backend.notify_palette_write();
        }
    }

    /// Reads a 32-bit entry from Palette RAM (`0x005F_9000..=0x005F_9FFF`).
    #[inline]
    #[must_use]
    pub fn read_palette(&self, index: usize) -> u32 {
        self.palette[index & 0x3FF]
    }

    /// Writes a 32-byte burst to the Area 4 TA Texture Path (`0x1100_0000` with
    /// `SB_LMMODE0` or `0x1180_0000` with `SB_LMMODE1`) and invalidates affected
    /// VRAM dirty pages.
    pub fn write_ta_texture_burst(&mut self, offset: u32, data: &[u8; 32], lmmode: u32) {
        write_ta_texture_path(&mut self.vram, offset, data, lmmode);
        if (lmmode & 1) == 0 {
            self.dirty.mark_dirty_64(offset, 32);
            let low = ((offset & VRAM_MASK) >> 1) & 0x003F_FFFC;
            self.backend.on_vram_write(low, 20);
            self.backend.on_vram_write(0x0040_0000 | low, 20);
        } else {
            let off32 = offset & VRAM_MASK;
            self.dirty.mark_dirty_32(off32, 32);
            self.backend.on_vram_write(off32, 32);
        }
    }

    /// Submits a 32-byte burst to the Tile Accelerator Polygon FIFO (`0x1000_0000`),
    /// raising the exact list-complete `ISTNRM` IRQ on End-of-List packets.
    pub fn submit_ta_packet(&mut self, packet: &[u8; 32], irqs: &mut dyn IrqController) {
        let event = self.ta.submit_packet(packet, &mut self.scene);
        if !self.is_software_backend {
            self.backend.submit_ta_packet(packet, &self.vram);
        }
        match event {
            TaPacketEvent::None => {}
            TaPacketEvent::EndOfList(list_type) => {
                let irq_bit = match list_type {
                    ListType::Opaque => istnrm::TA_OPAQUE_DONE,
                    ListType::OpaqueModifier => istnrm::TA_OPAQUE_MOD_DONE,
                    ListType::Translucent => istnrm::TA_TRANS_DONE,
                    ListType::TranslucentModifier => istnrm::TA_TRANS_MOD_DONE,
                    ListType::PunchThrough => istnrm::TA_PUNCH_THROUGH_DONE,
                };
                irqs.raise_normal(irq_bit);
            }
            TaPacketEvent::IllegalParameter => {
                irqs.raise_error(isterr::TA_ILLEGAL_PARAM);
            }
        }
    }

    /// Submits a 32-byte burst to the Area 4 TA YUV Converter FIFO (`0x1080_0000`),
    /// writing decoded YUV422 macroblocks to 64-bit VRAM and raising
    /// `END_OF_TRANSFER_YUV` (`ISTNRM` bit 6) when the configured grid completes.
    pub fn submit_yuv_packet(&mut self, packet: &[u8; 32], irqs: &mut dyn IrqController) {
        let completed = self.yuv.submit_packet(packet, &mut self.vram, &mut self.dirty);
        if completed {
            self.flush_yuv_dirty_to_backend();
            irqs.raise_normal(istnrm::PVR_YUV_DONE);
        }
    }

    /// Notifies the active rendering backend of any 64-bit VRAM range written by
    /// the hardware YUV converter since the previous flush.
    ///
    /// Games such as Resident Evil 2 stream letterboxed FMV frames with fewer
    /// macroblocks than the configured `TA_YUV_TEX_CTRL` grid (`mb_x * mb_y`)
    /// and then reset or reconfigure the converter via `SOFTRESET` or
    /// `TA_YUV_TEX_BASE`, never reaching grid completion. Flushing on completion,
    /// reset, reconfiguration, and `STARTRENDER` keeps both software and Vulkan
    /// texture caches coherent for partial and full YUV grids.
    fn flush_yuv_dirty_to_backend(&mut self) {
        if let Some((start64, byte_len)) = self.yuv.take_dirty_range_64() {
            if byte_len >= VRAM_SIZE as u32 {
                self.backend.on_vram_write(0, VRAM_SIZE as u32);
                return;
            }
            let low = ((start64 & VRAM_MASK) >> 1) & 0x003F_FFFC;
            let half = (byte_len >> 1).saturating_add(4);
            if low.saturating_add(half) > 0x0040_0000 {
                self.backend.on_vram_write(0, VRAM_SIZE as u32);
            } else {
                self.backend.on_vram_write(low, half);
                self.backend.on_vram_write(0x0040_0000 | low, half);
            }
        }
    }

    /// Computes the live `SPG_STATUS` (`0x005F_810C`) register value.
    #[must_use]
    pub fn spg_status(&self) -> u32 {
        let vblank_raw = self.regs[(reg_offset::SPG_VBLANK as usize) >> 2];
        let vstart = vblank_raw & 0x3FF;
        let vbend = (vblank_raw >> 16) & 0x3FF;
        let in_vblank = if vstart == 0 && vbend == 0 {
            self.scanline >= 480
        } else if vstart <= vbend {
            self.scanline >= vstart && self.scanline <= vbend
        } else {
            self.scanline >= vstart || self.scanline <= vbend
        };
        (self.scanline & 0x3FF)
            | (u32::from(self.field_num) << 10)
            | (u32::from(in_vblank) << 11)
            | (u32::from(in_vblank) << 13)
    }

    /// Returns the active display framebuffer scanout address (`FB_C_SOF`, `0x005F_8114`).
    #[must_use]
    pub fn current_fb_sof(&self) -> u32 {
        let interlace = (self.regs[(reg_offset::SPG_CONTROL as usize) >> 2] & (1 << 4)) != 0;
        let sof2 = self.regs[(reg_offset::FB_R_SOF2 as usize) >> 2] & 0x007F_FFFC;
        if interlace && self.field_num && sof2 != 0 {
            sof2
        } else {
            self.regs[(reg_offset::FB_R_SOF1 as usize) >> 2] & 0x007F_FFFC
        }
    }

    /// Computes the number of SH-4 cycles per SPG scanline from `SPG_CONTROL`
    /// and `total_lines`.
    #[inline]
    fn cycles_per_line(&self) -> u64 {
        let spg_ctrl = self.regs[(reg_offset::SPG_CONTROL as usize) >> 2];
        let frame_cycles = if (spg_ctrl & (1 << 7)) != 0 {
            SH4_CYCLES_PER_PAL_FRAME
        } else {
            SH4_CYCLES_PER_NTSC_FRAME
        };
        let total_lines = self.total_lines.max(1);
        (frame_cycles / u64::from(total_lines)).max(1)
    }

    /// Returns the exact SH-4 cycle of the next PowerVR2 interrupt event
    /// (`VBLANK_IN`, `VBLANK_OUT`, `HBLANK_IN`, or deferred `STARTRENDER`
    /// completion), or `u64::MAX` if none can occur.
    ///
    /// Used by `dc-core` to clamp CPU execution slices to exact SPG interrupt
    /// deadlines instead of delivering `VBLANK_IN` on a floating fixed-slice
    /// boundary.
    #[must_use]
    pub fn next_irq_cycle(&self) -> Cycle {
        let total_lines = self.total_lines.max(1);
        let cycles_per_line = self.cycles_per_line();
        let cur = self.scanline % total_lines;

        let lines_until = |target: u32| -> Option<u32> {
            if target >= total_lines {
                return None;
            }
            Some(if target > cur { target - cur } else { total_lines - cur + target })
        };

        let vblank_raw = self.regs[(reg_offset::SPG_VBLANK_INT as usize) >> 2];
        let (vblank_in_line, vblank_out_line) = if vblank_raw == 0 {
            (480, 0)
        } else {
            (vblank_raw & 0x3FF, (vblank_raw >> 16) & 0x3FF)
        };

        let mut min_lines = u32::MAX;
        if let Some(d) = lines_until(vblank_in_line) {
            min_lines = min_lines.min(d);
        }
        if let Some(d) = lines_until(vblank_out_line) {
            min_lines = min_lines.min(d);
        }

        let hblank_raw = self.regs[(reg_offset::SPG_HBLANK_INT as usize) >> 2];
        let hblank_comp = hblank_raw & 0x3FF;
        let hblank_mode = (hblank_raw >> 12) & 3;
        let hblank_lines = match hblank_mode {
            0 => lines_until(hblank_comp),
            1 => {
                if hblank_comp > 0 {
                    let rem = cur % hblank_comp;
                    let step = hblank_comp - rem;
                    if cur.saturating_add(step) < total_lines {
                        Some(step)
                    } else {
                        // Wraps through scanline 0, which is always a multiple of hblank_comp.
                        Some(total_lines - cur)
                    }
                } else {
                    None
                }
            }
            _ => Some(1),
        };
        if let Some(d) = hblank_lines {
            min_lines = min_lines.min(d);
        }

        let mut next = if min_lines < u32::MAX {
            self.line_start_cycle
                .saturating_add(u64::from(min_lines).saturating_mul(cycles_per_line))
        } else {
            u64::MAX
        };
        if let Some(due) = self.pending_render_done_at {
            next = next.min(due);
        }
        next
    }

    /// Advances SPG scanline timing to SH-4 cycle `now` and raises configured
    /// `VBLANK_IN`, `VBLANK_OUT`, and `HBLANK_IN` ASIC IRQs.
    ///
    /// Returns `true` when a vertical blank-in boundary was crossed.
    pub fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController) -> bool {
        self.last_step_cycle = now;
        if let Some(due) = self.pending_render_done_at
            && now >= due
        {
            self.pending_render_done_at = None;
            irqs.raise_normal(PVR_RENDER_DONE_ALL);
        }
        let spg_ctrl = self.regs[(reg_offset::SPG_CONTROL as usize) >> 2];
        let total_lines = self.total_lines.max(1);
        let cycles_per_line = self.cycles_per_line();
        if now.saturating_sub(self.line_start_cycle) < cycles_per_line {
            return false;
        }
        let vblank_raw = self.regs[(reg_offset::SPG_VBLANK_INT as usize) >> 2];
        let (vblank_in_line, vblank_out_line) = if vblank_raw == 0 {
            (480, 0)
        } else {
            (vblank_raw & 0x3FF, (vblank_raw >> 16) & 0x3FF)
        };
        let hblank_raw = self.regs[(reg_offset::SPG_HBLANK_INT as usize) >> 2];
        let hblank_comp = hblank_raw & 0x3FF;
        let hblank_mode = (hblank_raw >> 12) & 3;
        let interlace = (spg_ctrl & (1 << 4)) != 0;

        let mut vblank_crossed = false;
        while now.saturating_sub(self.line_start_cycle) >= cycles_per_line {
            self.line_start_cycle = self.line_start_cycle.wrapping_add(cycles_per_line);
            self.scanline += 1;
            if self.scanline >= total_lines {
                self.scanline = 0;
                if interlace {
                    self.field_num = !self.field_num;
                } else {
                    self.field_num = false;
                }
            }

            if self.scanline == vblank_in_line {
                irqs.raise_normal(istnrm::VBLANK_IN);
                vblank_crossed = true;
            }
            if self.scanline == vblank_out_line {
                irqs.raise_normal(istnrm::VBLANK_OUT);
            }

            // On PowerVR2 SPG hardware, `SPG_HBLANK_INT` has no enable bit:
            // mode 0 with `line_comp_val == 0` (the reset value `0x0000_0000`)
            // still raises `HBLANK_IN` on scanline 0 every frame. KallistiOS
            // unmasks `IML2NRM[5]` (`HBLANK_IN`) with `SPG_HBLANK_INT == 0` to
            // drive its Maple bus polling loop.
            let fire_hblank = match hblank_mode {
                0 => self.scanline == hblank_comp,
                1 => hblank_comp > 0 && self.scanline.is_multiple_of(hblank_comp),
                _ => true,
            };
            if fire_hblank {
                irqs.raise_normal(istnrm::HBLANK_IN);
            }
        }
        vblank_crossed
    }

    /// Reads out the display picture into `out`.
    pub fn read_display_rgba(&mut self, out: &mut PvrFrame) {
        self.sync_backend_regs_if_dirty();
        self.backend.read_display_rgba(&self.vram, out);
    }

    /// Executes a `STARTRENDER` pass on [`SoftwarePvrBackend`] with optional
    /// zero-cost extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`),
    /// raising `END_OF_RENDER` IRQs on completion.
    pub fn start_render_with_extras(
        &mut self,
        irqs: &mut dyn IrqController,
        extras: &mut RenderExtras<'_>,
    ) {
        self.flush_yuv_dirty_to_backend();
        self.sync_backend_regs_if_dirty();
        let regs_snap = self.pvr_regs();
        self.scene.populate_render_state(&regs_snap, &self.vram);
        if let Some(sw) = self.backend.as_any_mut().downcast_mut::<SoftwarePvrBackend>() {
            sw.sync_regs(&regs_snap);
            sw.render_scene_with_extras(&self.scene, &mut self.vram, &self.palette, extras);
        } else {
            self.backend.start_render(&mut self.vram, &self.palette);
        }
        irqs.raise_normal(PVR_RENDER_DONE_ALL);
    }

    #[inline]
    fn sync_backend_regs_if_dirty(&mut self) {
        if self.backend_regs_dirty {
            self.backend.sync_regs(&self.regs, &self.fog_table);
            self.backend_regs_dirty = false;
        }
    }
}

impl Stateful for Pvr {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"PVR2", 4, |io, version| {
            self.vram.state(io);
            for p in &mut self.palette {
                p.state(io);
            }
            for r in &mut self.regs {
                r.state(io);
            }
            self.scanline.state(io);
            self.total_lines.state(io);
            self.line_start_cycle.state(io);
            if version >= 2 {
                for f in &mut self.fog_table {
                    f.state(io);
                }
                self.field_num.state(io);
                self.ta.state(io);
                self.yuv.state(io);
            }
            if version >= 3 {
                self.last_step_cycle.state(io);
                let mut has_pending = self.pending_render_done_at.is_some();
                let mut pending_due = self.pending_render_done_at.unwrap_or(0);
                has_pending.state(io);
                pending_due.state(io);
                if io.loading() {
                    self.pending_render_done_at =
                        if has_pending { Some(pending_due) } else { None };
                }
            } else if io.loading() {
                self.last_step_cycle = self.line_start_cycle;
                self.pending_render_done_at = None;
            }
            if version >= 4 {
                self.ta.state_global_and_strip(io);
                self.scene.state(io);
                self.active_ta_isp_base.state(io);
                let mut stash_len = self.stashed_scenes.len() as u32;
                stash_len.state(io);
                if io.loading() {
                    let count = (stash_len as usize).min(8);
                    self.stashed_scenes.clear();
                    self.stashed_scenes.reserve(count);
                    for _ in 0..count {
                        let mut base = 0u32;
                        let mut scene = PvrScene::new();
                        base.state(io);
                        scene.state(io);
                        self.stashed_scenes.push((base, scene));
                    }
                } else {
                    for (base, scene) in &mut self.stashed_scenes {
                        base.state(io);
                        scene.state(io);
                    }
                }
            } else if io.loading() {
                self.ta.reset_global_and_strip();
                self.scene.clear();
                self.active_ta_isp_base =
                    self.regs[(reg_offset::TA_ISP_BASE as usize) >> 2] & 0x007F_FFFC;
                self.stashed_scenes.clear();
            }
        });
        if io.loading() {
            self.dirty.invalidate_all();
            let regs_snap = self.pvr_regs();
            self.scene.populate_render_state(&regs_snap, &self.vram);
            self.backend.sync_regs(&self.regs, &self.fog_table);
            self.backend_regs_dirty = false;
            self.backend.invalidate_caches();
            if !self.is_software_backend {
                let snap = PvrTaSnapshot {
                    ta: self.ta.clone(),
                    scene: self.scene.clone(),
                    active_ta_isp_base: self.active_ta_isp_base,
                    stashed_scenes: self.stashed_scenes.clone(),
                };
                self.backend.restore_ta_state(&snap);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::state::{load_bytes, save_bytes};

    #[derive(Default)]
    struct MockIrq {
        normal: u32,
        external: u32,
        error: u32,
        normal_events: Vec<u32>,
    }

    impl IrqController for MockIrq {
        fn raise_normal(&mut self, bits: u32) {
            self.normal |= bits;
            self.normal_events.push(bits);
        }
        fn set_external(&mut self, bits: u32, asserted: bool) {
            if asserted {
                self.external |= bits;
            } else {
                self.external &= !bits;
            }
        }
        fn raise_error(&mut self, bits: u32) {
            self.error |= bits;
        }
        fn sh4_irl(&self) -> u8 {
            15
        }
    }

    fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
        buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }

    fn write_f32_le(buf: &mut [u8], off: usize, val: f32) {
        write_u32_le(buf, off, val.to_bits());
    }

    fn make_poly_global_32(list: ListType, flags: u32, isp: u32, tsp: u32, tcw: u32) -> [u8; 32] {
        let mut p = [0u8; 32];
        let pcw = (4u32 << 29) | ((list as u32) << 24) | flags;
        write_u32_le(&mut p, 0, pcw);
        write_u32_le(&mut p, 4, isp);
        write_u32_le(&mut p, 8, tsp);
        write_u32_le(&mut p, 12, tcw);
        p
    }

    fn make_eol() -> [u8; 32] {
        [0u8; 32]
    }

    fn make_vertex_type0(x: f32, y: f32, z: f32, argb: u32, eos: bool) -> [u8; 32] {
        let mut p = [0u8; 32];
        let pcw = (7u32 << 29) | (u32::from(eos) << 28);
        write_u32_le(&mut p, 0, pcw);
        write_f32_le(&mut p, 4, x);
        write_f32_le(&mut p, 8, y);
        write_f32_le(&mut p, 12, z);
        write_u32_le(&mut p, 24, argb);
        p
    }

    #[allow(clippy::too_many_arguments)]
    fn make_vertex_type3(
        x: f32,
        y: f32,
        z: f32,
        u: f32,
        v: f32,
        base: u32,
        off: u32,
        eos: bool,
    ) -> [u8; 32] {
        let mut p = [0u8; 32];
        let pcw = (7u32 << 29) | (u32::from(eos) << 28);
        write_u32_le(&mut p, 0, pcw);
        write_f32_le(&mut p, 4, x);
        write_f32_le(&mut p, 8, y);
        write_f32_le(&mut p, 12, z);
        write_f32_le(&mut p, 16, u);
        write_f32_le(&mut p, 20, v);
        write_u32_le(&mut p, 24, base);
        write_u32_le(&mut p, 28, off);
        p
    }

    fn setup_64x64_rgb565_pvr(pvr: &mut Pvr, irqs: &mut MockIrq, fb_addr: u32) {
        // 64x64 RGB565 framebuffer at fb_addr in 32-bit VRAM.
        pvr.write_reg(reg_offset::FB_X_CLIP, 63 << 16, irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 63 << 16, irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, fb_addr, irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 1, irqs); // RGB565
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (64 * 2) / 8, irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, fb_addr, irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (1 << 2), irqs); // enable + RGB565
        // width_words = 64*2/4 = 32 -> 31; height = 64 -> 63; modulus = 1
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 31, irqs);
        pvr.write_reg(reg_offset::ISP_BACKGND_D, 0.0f32.to_bits(), irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, irqs);
    }

    #[test]
    fn vram_64_to_32_bijection_and_lmmode() {
        assert_eq!(vram_64_to_32_offset(0x0000_0000), 0x0000_0000);
        assert_eq!(vram_64_to_32_offset(0x0000_0004), 0x0040_0000);
        assert_eq!(vram_64_to_32_offset(0x0000_0008), 0x0000_0004);
        assert_eq!(vram_64_to_32_offset(0x0000_000C), 0x0040_0004);

        for sample in [0u32, 3, 4, 7, 8, 0x1234, 0x3F_FFFC, 0x40_0000, 0x7F_FFFC, 0x7F_FFFF] {
            let o32 = vram_64_to_32_offset(sample) as u32;
            let back = vram_32_to_64_offset(o32) as u32;
            assert_eq!(back, sample & VRAM_MASK);
        }

        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let burst: [u8; 32] = core::array::from_fn(|i| (i as u8).wrapping_add(1));
        // LMMODE = 0 -> 64-bit interleaved path.
        pvr.write_ta_texture_burst(0x0000_0100, &burst, 0);
        for (i, &b) in burst.iter().enumerate() {
            assert_eq!(vram_read_u8_64(&pvr.vram, 0x0000_0100 + i as u32), b);
        }
        // LMMODE = 1 -> 32-bit linear path.
        pvr.write_ta_texture_burst(0x0000_0200, &burst, 1);
        for (i, &b) in burst.iter().enumerate() {
            assert_eq!(vram_read_u8_32(&pvr.vram, 0x0000_0200 + i as u32), b);
        }
    }

    #[test]
    fn ta_parser_all_lists_eol_irqs_and_strip_continuation() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);

        // Opaque strip of 4 vertices -> 2 triangles, followed by EndOfStrip and a 3-vertex triangle.
        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp = 0;
        let global = make_poly_global_32(ListType::Opaque, 0x02, isp, tsp, 0);
        pvr.submit_ta_packet(&global, &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(10.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 10.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(10.0, 10.0, 0.5, 0xFFFF_0000, true), &mut irqs);
        // Fresh strip under the same Global Parameter:
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 0.0, 0.5, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(30.0, 0.0, 0.5, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 10.0, 0.5, 0xFF00_FF00, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        assert_eq!(pvr.scene.triangle_count(ListType::Opaque), 3);
        assert_ne!(irqs.normal & istnrm::TA_OPAQUE_DONE, 0);

        // Verify all 5 list End-of-List IRQs fire on their exact bits.
        for (list, expected_irq) in [
            (ListType::OpaqueModifier, istnrm::TA_OPAQUE_MOD_DONE),
            (ListType::Translucent, istnrm::TA_TRANS_DONE),
            (ListType::TranslucentModifier, istnrm::TA_TRANS_MOD_DONE),
            (ListType::PunchThrough, istnrm::TA_PUNCH_THROUGH_DONE),
        ] {
            let g = make_poly_global_32(list, 0, isp, tsp, 0);
            pvr.submit_ta_packet(&g, &mut irqs);
            pvr.submit_ta_packet(&make_eol(), &mut irqs);
            assert_ne!(irqs.normal & expected_irq, 0, "missing IRQ for {list:?}");
        }
    }

    #[test]
    fn ta_parser_float_intensity_twovol_sprite_and_modifier_types() {
        let mut parser = TaParser::new();
        let mut scene = PvrScene::new();

        // 1. Type 5: 64-byte Textured Float Color (32-bit UV)
        let g_t5 = make_poly_global_32(ListType::Opaque, (1 << 4) | (1 << 3) | (1 << 2), 0, 0, 0);
        parser.submit_packet(&g_t5, &mut scene);
        for i in 0..3 {
            let mut h1 = [0u8; 32];
            let mut h2 = [0u8; 32];
            write_u32_le(&mut h1, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut h1, 4, (i * 10) as f32);
            write_f32_le(&mut h1, 8, if i == 2 { 10.0 } else { 0.0 });
            write_f32_le(&mut h1, 12, 0.5);
            write_f32_le(&mut h1, 16, 0.25);
            write_f32_le(&mut h1, 20, 0.75);
            // h2: Base ARGB (A=1.0, R=0.5, G=0.25, B=0.75), Off ARGB (A=0.5, R=0.1, G=0.2, B=0.3)
            write_f32_le(&mut h2, 0, 1.0);
            write_f32_le(&mut h2, 4, 0.5);
            write_f32_le(&mut h2, 8, 0.25);
            write_f32_le(&mut h2, 12, 0.75);
            write_f32_le(&mut h2, 16, 0.5);
            write_f32_le(&mut h2, 20, 0.1);
            write_f32_le(&mut h2, 24, 0.2);
            write_f32_le(&mut h2, 28, 0.3);
            parser.submit_packet(&h1, &mut scene);
            parser.submit_packet(&h2, &mut scene);
        }
        assert_eq!(scene.triangle_count(ListType::Opaque), 1);
        let v = scene.vertices[0];
        assert!((v.u - 0.25).abs() < 1e-6 && (v.v - 0.75).abs() < 1e-6);
        assert!((v.base_color[0] - 0.5).abs() < 1e-6);
        assert!((v.offset_color[3] - 0.5).abs() < 1e-6);

        // 2. Type 8: Intensity Mode 1 (64B global with Offset) + UV16
        let mut g1 = [0u8; 32];
        let mut g2 = [0u8; 32];
        // ColType=2 (Intensity1), Texture=1, Offset=1, UV16=1
        write_u32_le(&mut g1, 0, (4 << 29) | (2 << 4) | (1 << 3) | (1 << 2) | 1);
        write_f32_le(&mut g2, 0, 1.0); // Face Base A
        write_f32_le(&mut g2, 4, 1.0); // Face Base R
        write_f32_le(&mut g2, 8, 0.5); // Face Base G
        write_f32_le(&mut g2, 12, 0.0); // Face Base B
        write_f32_le(&mut g2, 16, 1.0); // Face Off A
        write_f32_le(&mut g2, 20, 0.5); // Face Off R
        parser.submit_packet(&g1, &mut scene);
        parser.submit_packet(&g2, &mut scene);
        for i in 0..3 {
            let mut vp = [0u8; 32];
            write_u32_le(&mut vp, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut vp, 4, (i * 5) as f32);
            write_f32_le(&mut vp, 8, if i == 2 { 5.0 } else { 0.0 });
            write_f32_le(&mut vp, 12, 0.4);
            write_u32_le(&mut vp, 16, encode_uv16(0.5, 1.0));
            write_f32_le(&mut vp, 24, 0.5); // base intensity
            write_f32_le(&mut vp, 28, 0.5); // offset intensity
            parser.submit_packet(&vp, &mut scene);
        }
        assert_eq!(scene.triangle_count(ListType::Opaque), 2);
        let vi = scene.vertices[3];
        assert!((vi.u - 0.5).abs() < 1e-4 && (vi.v - 1.0).abs() < 1e-4);
        assert!((vi.base_color[0] - 0.5).abs() < 1e-6);
        assert!((vi.base_color[1] - 0.25).abs() < 1e-6);
        assert!((vi.offset_color[0] - 0.25).abs() < 1e-6);

        // 3. Type 16: Textured Sprite Quad (2 triangles, 4 corners, computed D_UV)
        let mut sg = [0u8; 32];
        write_u32_le(&mut sg, 0, (5 << 29) | (1 << 3)); // ParaType=5, Opaque, Texture=1
        write_u32_le(&mut sg, 16, 0xFFFF_FFFF);
        parser.submit_packet(&sg, &mut scene);
        let mut s1 = [0u8; 32];
        let mut s2 = [0u8; 32];
        write_u32_le(&mut s1, 0, 7 << 29);
        write_f32_le(&mut s1, 4, 10.0);
        write_f32_le(&mut s1, 8, 10.0);
        write_f32_le(&mut s1, 12, 0.5); // A
        write_f32_le(&mut s1, 16, 20.0);
        write_f32_le(&mut s1, 20, 10.0);
        write_f32_le(&mut s1, 24, 0.5); // B
        write_f32_le(&mut s1, 28, 20.0);
        write_f32_le(&mut s2, 0, 20.0);
        write_f32_le(&mut s2, 4, 0.5); // C
        write_f32_le(&mut s2, 8, 10.0);
        write_f32_le(&mut s2, 12, 20.0); // D
        write_u32_le(&mut s2, 20, encode_uv16(0.0, 0.0)); // A_UV
        write_u32_le(&mut s2, 24, encode_uv16(1.0, 0.0)); // B_UV
        write_u32_le(&mut s2, 28, encode_uv16(1.0, 1.0)); // C_UV
        parser.submit_packet(&s1, &mut scene);
        parser.submit_packet(&s2, &mut scene);
        assert_eq!(scene.triangle_count(ListType::Opaque), 4);
        let d_vert = *scene.vertices.last().expect("sprite corner D");
        assert!((d_vert.u - 0.0).abs() < 1e-4 && (d_vert.v - 1.0).abs() < 1e-4);
        assert!((d_vert.inv_w - 0.5).abs() < 1e-6);

        // 4. Close Opaque list before opening Modifier Volume (List 1, InclusionLast)
        parser.submit_packet(&make_eol(), &mut scene);
        let mg = make_poly_global_32(ListType::OpaqueModifier, 1 << 6, 1 << 29, 0, 0);
        parser.submit_packet(&mg, &mut scene);
        let mut m1 = [0u8; 32];
        let mut m2 = [0u8; 32];
        write_u32_le(&mut m1, 0, 7 << 29);
        write_f32_le(&mut m1, 4, 0.0);
        write_f32_le(&mut m1, 8, 0.0);
        write_f32_le(&mut m1, 12, 0.8);
        write_f32_le(&mut m1, 16, 10.0);
        write_f32_le(&mut m1, 20, 0.0);
        write_f32_le(&mut m1, 24, 0.8);
        write_f32_le(&mut m1, 28, 0.0);
        write_f32_le(&mut m2, 0, 10.0);
        write_f32_le(&mut m2, 4, 0.8);
        parser.submit_packet(&m1, &mut scene);
        parser.submit_packet(&m2, &mut scene);
        assert_eq!(scene.triangle_count(ListType::OpaqueModifier), 1);
        assert_eq!(scene.opaque_modifiers[0].mode, ModifierVolumeMode::InclusionLast);
    }

    #[test]
    fn texture_twiddle_vq_mipmap_and_palettes() {
        let mut vram = vec![0u8; VRAM_SIZE];
        let mut palette = [0u32; 1024];

        // 1. Twiddled 8x8 RGB565 with mipmaps (offset 0x30 for 8x8 level).
        let base_mip = 0x0001_0000u32;
        let data_off = base_mip + mipmap_offset(8, PixelFormat::Rgb565, false);
        assert_eq!(mipmap_offset(8, PixelFormat::Rgb565, false), 0x00030);
        for y in 0..8u32 {
            for x in 0..8u32 {
                let tidx = twiddle_index(x, y, 8, 8);
                let px: u16 = if (x + y) % 2 == 0 { 0xF800 } else { 0x001F }; // Red / Blue
                vram_write_u16_64(&mut vram, data_off + tidx * 2, px);
            }
        }
        let tcw_mip = TcwWord::from_raw((1 << 31) | (1 << 27) | (base_mip >> 3));
        let dec = decode_texture(tcw_mip, 8, 8, 0, PaletteFormat::Argb1555, &vram, &palette);
        assert_eq!(&dec.rgba[0..4], &[255, 0, 0, 255]); // (0,0) red
        assert_eq!(&dec.rgba[4..8], &[0, 0, 255, 255]); // (1,0) blue

        // 2. VQ 8x8 ARGB1555 (codebook at base_vq, indices at base_vq + 2048).
        let base_vq = 0x0002_0000u32;
        // Codebook entry 5: (0,0)=Red, (0,1)=Green, (1,0)=Blue, (1,1)=White
        let cb5 = base_vq + 5 * 8;
        vram_write_u16_64(&mut vram, cb5, 0xFC00); // ARGB1555 Red
        vram_write_u16_64(&mut vram, cb5 + 2, 0x83E0); // ARGB1555 Green
        vram_write_u16_64(&mut vram, cb5 + 4, 0x801F); // ARGB1555 Blue
        vram_write_u16_64(&mut vram, cb5 + 6, 0xFFFF); // ARGB1555 White
        // Put code 5 at block (0, 0) -> twiddle_index(0, 0, 4, 4) = 0
        vram_write_u8_64(&mut vram, base_vq + VQ_CODEBOOK_BYTES, 5);
        let tcw_vq = TcwWord::from_raw((1 << 30) | (base_vq >> 3));
        let dec_vq = decode_texture(tcw_vq, 8, 8, 0, PaletteFormat::Argb1555, &vram, &palette);
        assert_eq!(&dec_vq.rgba[0..4], &[255, 0, 0, 255]); // (0,0) Red
        assert_eq!(&dec_vq.rgba[4..8], &[0, 0, 255, 255]); // (1,0) Blue
        assert_eq!(&dec_vq.rgba[8 * 4..8 * 4 + 4], &[0, 255, 0, 255]); // (0,1) Green
        assert_eq!(&dec_vq.rgba[(8 + 1) * 4..(8 + 1) * 4 + 4], &[255, 255, 255, 255]); // (1,1) White

        // 3. 4bpp Paletted with sub-palette 2 (base = 32) and ARGB8888 palette format.
        let base_pal4 = 0x0003_0000u32;
        palette[32 + 3] = 0x8011_2233;
        palette[32 + 7] = 0xFFAA_BBCC;
        // Twiddle index 0 = (0,0) low nibble 3; twiddle index 1 = (0,1) high nibble 7.
        vram_write_u8_64(&mut vram, base_pal4, 0x73);
        let tcw_p4 = TcwWord::from_raw((5 << 27) | (2 << 21) | (base_pal4 >> 3));
        let dec_p4 = decode_texture(tcw_p4, 8, 8, 0, PaletteFormat::Argb8888, &vram, &palette);
        assert_eq!(&dec_p4.rgba[0..4], &[0x11, 0x22, 0x33, 0x80]); // (0,0)
        assert_eq!(&dec_p4.rgba[8 * 4..8 * 4 + 4], &[0xAA, 0xBB, 0xCC, 0xFF]); // (0,1)
    }

    #[test]
    fn yuv420_macroblock_converter_writes_vram_and_raises_irq() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        let yuv_base = 0x0004_0000u32;
        // 1x1 macroblock (16x16), YUV420 (384B = 12 packets of 32B), single texture.
        pvr.write_reg(reg_offset::TA_YUV_TEX_CTRL, 0, &mut irqs);
        pvr.write_reg(reg_offset::TA_YUV_TEX_BASE, yuv_base, &mut irqs);

        // Fill neutral chroma (U=128, V=128) and luma Y=200 -> pure gray ~(200, 200, 200).
        let mut mb = [0u8; 384];
        mb[0..64].fill(128);
        mb[64..128].fill(128);
        mb[128..384].fill(200);

        for (i, chunk) in mb.as_chunks::<32>().0.iter().enumerate() {
            pvr.submit_yuv_packet(chunk, &mut irqs);
            if i < 11 {
                assert_eq!(irqs.normal & istnrm::PVR_YUV_DONE, 0);
            }
        }
        assert_ne!(irqs.normal & istnrm::PVR_YUV_DONE, 0);

        // Decode the resulting 16x16 non-twiddled YUV422 texture from 64-bit VRAM.
        let tcw = TcwWord::from_raw((3 << 27) | (1 << 26) | (yuv_base >> 3));
        let tex = decode_texture(tcw, 16, 16, 0, PaletteFormat::Argb1555, &pvr.vram, &pvr.palette);
        assert_eq!(&tex.rgba[0..4], &[200, 200, 200, 255]);
        assert_eq!(&tex.rgba[(15 * 16 + 15) * 4..(15 * 16 + 15) * 4 + 4], &[200, 200, 200, 255]);
    }

    #[test]
    fn software_rasterizer_colored_textured_translucent_and_modifier_readback() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb_addr = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb_addr);
        // Set border / clear color to pure black.
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x0000_0000, &mut irqs);
        // Enable simple shadow with 50% darkening (128 / 256).
        pvr.write_reg(reg_offset::FPU_SHAD_SCALE, (1 << 8) | 128, &mut irqs);

        // Upload an 8x8 solid green non-twiddled RGB565 texture at 64-bit VRAM 0x0008_0000.
        let tex_addr = 0x0008_0000u32;
        for i in 0..64u32 {
            vram_write_u16_64(&mut pvr.vram, tex_addr + i * 2, 0x07E0); // Pure green RGB565
        }

        // 1. Opaque red shadow-affected triangle covering top-left (0,0)-(40,0)-(0,40) at z=0.5.
        let isp_op = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp_op = (FogMode::Disabled as u32) << 22;
        // Shadow=1 (bit 7), Gouraud=1 (bit 1)
        let g_op = make_poly_global_32(ListType::Opaque, (1 << 7) | (1 << 1), isp_op, tsp_op, 0);
        pvr.submit_ta_packet(&g_op, &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(40.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 40.0, 0.5, 0xFFFF_0000, true), &mut irqs);

        // 2. Opaque textured green triangle at bottom-right (32,32)-(63,32)-(63,63) at z=0.6.
        let isp_tex = ((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25);
        let tsp_tex = ((FogMode::Disabled as u32) << 22) | ((ShadingMode::Decal as u32) << 6); // 8x8
        let tcw_tex = (1 << 27) | (1 << 26) | (tex_addr >> 3); // RGB565 non-twiddled
        let g_tex = make_poly_global_32(ListType::Opaque, 1 << 3, isp_tex, tsp_tex, tcw_tex);
        pvr.submit_ta_packet(&g_tex, &mut irqs);
        pvr.submit_ta_packet(
            &make_vertex_type3(32.0, 32.0, 0.6, 0.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(63.0, 32.0, 0.6, 1.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(63.0, 63.0, 0.6, 1.0, 1.0, 0xFFFF_FFFF, 0, true),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // 3. Opaque Modifier Volume (InclusionLast) shading pixels around (5, 5):
        // front face at z=0.9 (> 0.5), back face at z=0.1 (< 0.5) -> parity = 1 -> 50% darkened!
        let g_mod = make_poly_global_32(
            ListType::OpaqueModifier,
            1 << 6,
            (ModifierVolumeMode::InclusionLast as u32) << 29,
            0,
            0,
        );
        pvr.submit_ta_packet(&g_mod, &mut irqs);
        let push_mod_tri = |pvr: &mut Pvr, irqs: &mut MockIrq, z: f32| {
            let mut m1 = [0u8; 32];
            let mut m2 = [0u8; 32];
            write_u32_le(&mut m1, 0, 7 << 29);
            write_f32_le(&mut m1, 4, 0.0);
            write_f32_le(&mut m1, 8, 0.0);
            write_f32_le(&mut m1, 12, z);
            write_f32_le(&mut m1, 16, 12.0);
            write_f32_le(&mut m1, 20, 0.0);
            write_f32_le(&mut m1, 24, z);
            write_f32_le(&mut m1, 28, 0.0);
            write_f32_le(&mut m2, 0, 12.0);
            write_f32_le(&mut m2, 4, z);
            pvr.submit_ta_packet(&m1, irqs);
            pvr.submit_ta_packet(&m2, irqs);
        };
        push_mod_tri(&mut pvr, &mut irqs, 0.9);
        push_mod_tri(&mut pvr, &mut irqs, 0.1);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // 4. Translucent blue triangle (50% alpha, SrcAlpha / InvSrcAlpha) overlapping (15, 5) at z=0.7.
        let tsp_tr = ((BlendFactor::SrcAlpha as u32) << 29)
            | ((BlendFactor::InvSrcAlpha as u32) << 26)
            | ((FogMode::Disabled as u32) << 22)
            | (1 << 20); // UseAlpha
        let g_tr = make_poly_global_32(ListType::Translucent, 1 << 1, isp_op, tsp_tr, 0);
        pvr.submit_ta_packet(&g_tr, &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(12.0, 0.0, 0.7, 0x8000_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(28.0, 0.0, 0.7, 0x8000_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(12.0, 16.0, 0.7, 0x8000_00FF, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Trigger STARTRENDER and read back via FB_R_SOF1!
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        assert_ne!(irqs.normal & istnrm::PVR_RENDER_DONE, 0);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (64, 64));

        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Unshadowed red opaque pixel at (5, 25)
        let red = px(5, 25);
        assert!(red[0] > 240 && red[1] < 10 && red[2] < 10, "expected pure red, got {red:?}");

        // Shadowed red pixel inside modifier volume at (3, 3) -> ~50% red (~128)
        let shadowed = px(3, 3);
        assert!(
            (110..=145).contains(&shadowed[0]) && shadowed[1] < 10 && shadowed[2] < 10,
            "expected ~50% shadowed red, got {shadowed:?}"
        );

        // Translucent 50% blue over red at (15, 3) -> ~50% red + ~50% blue
        let blended = px(15, 3);
        assert!(
            (110..=145).contains(&blended[0])
                && blended[1] < 10
                && (110..=145).contains(&blended[2]),
            "expected ~50% red + ~50% blue blend, got {blended:?}"
        );

        // Textured green pixel at (55, 40)
        let green = px(55, 40);
        assert!(green[0] < 10 && green[1] > 240 && green[2] < 10, "expected green, got {green:?}");

        // Untouched background pixel at (5, 58)
        assert_eq!(px(5, 58), [0, 0, 0, 255]);
    }

    #[test]
    fn direct_2d_vram_scanout_without_startrender() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb = 0x0020_0000u32;

        // Configure 32x16 RGB0888 display directly in 32-bit VRAM (no STARTRENDER ever called).
        pvr.write_reg(reg_offset::FB_R_SOF1, fb, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (3 << 2), &mut irqs); // enable + 0888
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 31, &mut irqs);

        vram_write_u32_32(&mut pvr.vram, fb + (4 * 32 + 7) * 4, 0x0012_3456);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (32, 16));
        let off = (4 * 32 + 7) * 4;
        assert_eq!(&frame.rgba[off..off + 4], &[0x12, 0x34, 0x56, 255]);
    }

    #[test]
    fn spg_vblank_hblank_and_savestate_roundtrip() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Program 525 lines/frame, VBlank-in at line 480, VBlank-out at line 10, HBlank at line 200.
        pvr.write_reg(reg_offset::SPG_LOAD, (524 << 16) | 857, &mut irqs);
        pvr.write_reg(reg_offset::SPG_VBLANK_INT, (10 << 16) | 480, &mut irqs);
        pvr.write_reg(reg_offset::SPG_HBLANK_INT, 200, &mut irqs);
        pvr.write_reg(reg_offset::SPG_CONTROL, 1 << 4, &mut irqs); // interlace
        pvr.write_reg(reg_offset::FOG_TABLE_START + 4, 0x0000_8040, &mut irqs);
        pvr.write_palette(17, 0xDEAD_BEEF);

        let crossed = pvr.step_to(SH4_CYCLES_PER_NTSC_FRAME + 100_000, &mut irqs);
        assert!(crossed);
        assert_ne!(irqs.normal & istnrm::VBLANK_IN, 0);
        assert_ne!(irqs.normal & istnrm::VBLANK_OUT, 0);
        assert_ne!(irqs.normal & istnrm::HBLANK_IN, 0);
        assert!(pvr.field_num);

        // Savestate round-trip preserves regs, fog table, palette, scanline, field_num.
        let saved = save_bytes(&mut pvr);
        let mut restored = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        load_bytes(&mut restored, saved).expect("savestate load");
        assert_eq!(restored.scanline, pvr.scanline);
        assert_eq!(restored.total_lines, pvr.total_lines);
        assert_eq!(restored.field_num, pvr.field_num);
        assert_eq!(restored.read_reg(reg_offset::FOG_TABLE_START + 4), 0x0000_8040);
        assert_eq!(restored.read_palette(17), 0xDEAD_BEEF);
    }

    #[test]
    fn savestate_preserves_mid_strip_scene_and_stashed_double_buffer() {
        let mut a = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs_a = MockIrq::default();
        setup_64x64_rgb565_pvr(&mut a, &mut irqs_a, 0x0010_0000);

        // Buffer A (TA_ISP_BASE = 0x0020_0000): complete opaque triangle with PCW.Texture=1
        // while ISP raw word leaves bit 25 cleared (verifies PCW-overridden IspWord flags
        // survive savestate roundtrip).
        let tex_addr = 0x0008_0000u32;
        for i in 0..64u32 {
            vram_write_u16_64(&mut a.vram, tex_addr + i * 2, 0x07E0); // RGB565 green
        }
        a.write_reg(reg_offset::TA_ISP_BASE, 0x0020_0000, &mut irqs_a);
        a.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs_a);
        let isp_opaque = 6u32 << 29; // GreaterOrEqual, bit 25 (texture) intentionally 0
        let tsp_opaque = (1u32 << 29) | (2u32 << 22) | (3u32 << 6); // One/Zero, no fog, ModulateAlpha
        let tcw_opaque = (1u32 << 27) | (1u32 << 26) | (tex_addr >> 3); // RGB565, non-twiddled
        a.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 1 << 3, isp_opaque, tsp_opaque, tcw_opaque),
            &mut irqs_a,
        );
        a.submit_ta_packet(
            &make_vertex_type3(4.0, 4.0, 0.5, 0.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs_a,
        );
        a.submit_ta_packet(
            &make_vertex_type3(60.0, 4.0, 0.5, 1.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs_a,
        );
        a.submit_ta_packet(
            &make_vertex_type3(4.0, 60.0, 0.5, 0.0, 1.0, 0xFFFF_FFFF, 0, true),
            &mut irqs_a,
        );
        a.submit_ta_packet(&make_eol(), &mut irqs_a);

        // Buffer B (TA_ISP_BASE = 0x0030_0000): stashes buffer A, starts a Translucent strip
        // with 2 vertices submitted (mid-strip, mid-list) before taking a savestate!
        a.write_reg(reg_offset::TA_ISP_BASE, 0x0030_0000, &mut irqs_a);
        a.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs_a);
        let tsp_trans = (4u32 << 29) | (5u32 << 26) | (2u32 << 22) | (1u32 << 20) | (3u32 << 6);
        a.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 0, isp_opaque, tsp_trans, 0),
            &mut irqs_a,
        );
        a.submit_ta_packet(&make_vertex_type0(16.0, 16.0, 0.8, 0x80FF_0000, false), &mut irqs_a);
        a.submit_ta_packet(&make_vertex_type0(48.0, 16.0, 0.8, 0x80FF_0000, false), &mut irqs_a);

        let saved = save_bytes(&mut a);

        // Dirty machine B with unrelated geometry & stashed scene before reloading.
        let mut b = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs_b = MockIrq::default();
        setup_64x64_rgb565_pvr(&mut b, &mut irqs_b, 0x0010_0000);
        b.write_reg(reg_offset::TA_ISP_BASE, 0x0040_0000, &mut irqs_b);
        b.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs_b);
        b.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 0, isp_opaque, tsp_opaque, 0),
            &mut irqs_b,
        );
        b.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.2, 0xFFFF_FFFF, false), &mut irqs_b);
        b.submit_ta_packet(&make_vertex_type0(63.0, 0.0, 0.2, 0xFFFF_FFFF, false), &mut irqs_b);
        b.submit_ta_packet(&make_vertex_type0(0.0, 63.0, 0.2, 0xFFFF_FFFF, true), &mut irqs_b);
        b.write_reg(reg_offset::TA_ISP_BASE, 0x0050_0000, &mut irqs_b);
        b.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs_b);

        load_bytes(&mut b, saved).expect("savestate load");
        let stashed_a = b
            .stashed_scenes
            .iter()
            .find(|(base, _)| *base == 0x0020_0000)
            .map(|(_, s)| s)
            .expect("stashed scene 0x0020_0000 must be restored");
        assert!(
            stashed_a.opaque[0].params.isp.texture,
            "PCW-overridden isp.texture flag must survive savestate load"
        );
        irqs_a.normal = 0;
        irqs_b.normal = 0;

        // Finish the Translucent strip + EndOfList on both A and B.
        let v3 = make_vertex_type0(32.0, 48.0, 0.8, 0x80FF_0000, true);
        let eol = make_eol();
        a.submit_ta_packet(&v3, &mut irqs_a);
        b.submit_ta_packet(&v3, &mut irqs_b);
        a.submit_ta_packet(&eol, &mut irqs_a);
        b.submit_ta_packet(&eol, &mut irqs_b);

        assert_ne!(irqs_b.normal & istnrm::TA_TRANS_DONE, 0, "EndOfList must raise TA_TRANS_DONE");
        assert_eq!(irqs_a.normal, irqs_b.normal);

        // Render stashed Buffer A (PARAM_BASE = 0x0020_0000) first, then active Buffer B.
        for param_base in [0x0020_0000u32, 0x0030_0000u32] {
            a.write_reg(reg_offset::PARAM_BASE, param_base, &mut irqs_a);
            b.write_reg(reg_offset::PARAM_BASE, param_base, &mut irqs_b);
            a.write_reg(reg_offset::STARTRENDER, 1, &mut irqs_a);
            b.write_reg(reg_offset::STARTRENDER, 1, &mut irqs_b);
            let mut fa = PvrFrame::default();
            let mut fb = PvrFrame::default();
            a.read_display_rgba(&mut fa);
            b.read_display_rgba(&mut fb);
            assert_eq!(
                fa.rgba, fb.rgba,
                "rendered frame must match for PARAM_BASE={param_base:#X}"
            );
        }
    }

    #[test]
    fn ta_parser_all_remaining_vertex_types_0_to_16() {
        let mut parser = TaParser::new();
        let mut scene = PvrScene::new();

        // Type 1: Non-Tex Float (ColType=1)
        parser.submit_packet(&make_poly_global_32(ListType::Opaque, 1 << 4, 0, 0, 0), &mut scene);
        for i in 0..3 {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut p, 4, (i * 4) as f32);
            write_f32_le(&mut p, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut p, 12, 0.5);
            write_f32_le(&mut p, 16, 1.0); // A
            write_f32_le(&mut p, 20, 0.25); // R
            write_f32_le(&mut p, 24, 0.5); // G
            write_f32_le(&mut p, 28, 0.75); // B
            parser.submit_packet(&p, &mut scene);
        }
        assert!((scene.vertices[0].base_color[0] - 0.25).abs() < 1e-6);

        // Type 2: Non-Tex Intensity Mode 1 + Intensity Mode 2 reuse
        let mut g_i1 = make_poly_global_32(ListType::Opaque, 2 << 4, 0, 0, 0);
        write_f32_le(&mut g_i1, 16, 1.0); // Face A
        write_f32_le(&mut g_i1, 20, 0.8); // Face R
        write_f32_le(&mut g_i1, 24, 0.4); // Face G
        write_f32_le(&mut g_i1, 28, 0.2); // Face B
        parser.submit_packet(&g_i1, &mut scene);
        // Switch immediately to Intensity Mode 2 (ColType=3): must retain previous face color!
        parser.submit_packet(&make_poly_global_32(ListType::Opaque, 3 << 4, 0, 0, 0), &mut scene);
        for i in 0..3 {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut p, 4, (i * 4) as f32);
            write_f32_le(&mut p, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut p, 12, 0.5);
            write_f32_le(&mut p, 24, 0.5); // intensity
            parser.submit_packet(&p, &mut scene);
        }
        let v_i2 = scene.vertices[3];
        assert!((v_i2.base_color[0] - 0.4).abs() < 1e-6);
        assert!((v_i2.base_color[1] - 0.2).abs() < 1e-6);

        // Type 4: Tex Packed UV16
        parser.submit_packet(
            &make_poly_global_32(ListType::Opaque, (1 << 3) | 1, 0, 0, 0),
            &mut scene,
        );
        for i in 0..3 {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut p, 4, (i * 4) as f32);
            write_f32_le(&mut p, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut p, 12, 0.5);
            write_u32_le(&mut p, 16, encode_uv16(0.25, 0.5));
            write_u32_le(&mut p, 24, 0xFF10_2030);
            parser.submit_packet(&p, &mut scene);
        }
        assert!((scene.vertices[6].u - 0.25).abs() < 1e-4);

        // Type 6: Tex Float UV16 (64B)
        parser.submit_packet(
            &make_poly_global_32(ListType::Opaque, (1 << 4) | (1 << 3) | 1, 0, 0, 0),
            &mut scene,
        );
        for i in 0..3 {
            let mut h1 = [0u8; 32];
            let mut h2 = [0u8; 32];
            write_u32_le(&mut h1, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut h1, 4, (i * 4) as f32);
            write_f32_le(&mut h1, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut h1, 12, 0.5);
            write_u32_le(&mut h1, 16, encode_uv16(0.75, 0.25));
            write_f32_le(&mut h2, 0, 1.0);
            write_f32_le(&mut h2, 4, 0.9);
            parser.submit_packet(&h1, &mut scene);
            parser.submit_packet(&h2, &mut scene);
        }
        assert!((scene.vertices[9].u - 0.75).abs() < 1e-4);

        // Type 9: Two-Vol Non-Tex Packed (32B)
        parser.submit_packet(
            &make_poly_global_32(ListType::Opaque, (1 << 7) | (1 << 6), 0, 0, 0),
            &mut scene,
        );
        for i in 0..3 {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut p, 4, (i * 4) as f32);
            write_f32_le(&mut p, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut p, 12, 0.5);
            write_u32_le(&mut p, 16, 0xFFFF_0000);
            write_u32_le(&mut p, 20, 0xFF00_00FF);
            parser.submit_packet(&p, &mut scene);
        }
        assert!((scene.vertices[12].base_color[0] - 1.0).abs() < 1e-6);
        assert!((scene.vertices[12].base_color1[2] - 1.0).abs() < 1e-6);

        // Type 10: Two-Vol Non-Tex Intensity (64B global, 32B vertex)
        let mut g10_a =
            make_poly_global_32(ListType::Opaque, (1 << 7) | (1 << 6) | (2 << 4), 0, 0, 0);
        let mut g10_b = [0u8; 32];
        write_f32_le(&mut g10_b, 0, 1.0);
        write_f32_le(&mut g10_b, 4, 1.0); // Face0 R
        write_f32_le(&mut g10_b, 16, 1.0);
        write_f32_le(&mut g10_b, 28, 1.0); // Face1 B
        write_u32_le(&mut g10_a, 16, 0);
        parser.submit_packet(&g10_a, &mut scene);
        parser.submit_packet(&g10_b, &mut scene);
        for i in 0..3 {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut p, 4, (i * 4) as f32);
            write_f32_le(&mut p, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut p, 12, 0.5);
            write_f32_le(&mut p, 16, 0.5);
            write_f32_le(&mut p, 20, 0.25);
            parser.submit_packet(&p, &mut scene);
        }
        assert!((scene.vertices[15].base_color[0] - 0.5).abs() < 1e-6);
        assert!((scene.vertices[15].base_color1[2] - 0.25).abs() < 1e-6);

        // Types 11 & 12: Two-Vol Tex Packed (64B vertex, UV32 and UV16)
        parser.submit_packet(
            &make_poly_global_32(ListType::Opaque, (1 << 7) | (1 << 6) | (1 << 3), 0, 0, 0),
            &mut scene,
        );
        for i in 0..3 {
            let mut h1 = [0u8; 32];
            let mut h2 = [0u8; 32];
            write_u32_le(&mut h1, 0, (7 << 29) | (u32::from(i == 2) << 28));
            write_f32_le(&mut h1, 4, (i * 4) as f32);
            write_f32_le(&mut h1, 8, if i == 2 { 4.0 } else { 0.0 });
            write_f32_le(&mut h1, 12, 0.5);
            write_f32_le(&mut h1, 16, 0.1);
            write_f32_le(&mut h1, 20, 0.2);
            write_u32_le(&mut h1, 24, 0xFFFF_FFFF);
            write_f32_le(&mut h2, 0, 0.3);
            write_f32_le(&mut h2, 4, 0.4);
            write_u32_le(&mut h2, 8, 0xFF00_FF00);
            parser.submit_packet(&h1, &mut scene);
            parser.submit_packet(&h2, &mut scene);
        }
        assert!((scene.vertices[18].u1 - 0.3).abs() < 1e-6);
        assert!((scene.vertices[18].base_color1[1] - 1.0).abs() < 1e-6);

        // Type 15: Non-Tex Sprite (64B)
        let mut sg15 = [0u8; 32];
        write_u32_le(&mut sg15, 0, 5 << 29);
        write_u32_le(&mut sg15, 16, 0xFF00_FF00);
        parser.submit_packet(&sg15, &mut scene);
        let mut s1 = [0u8; 32];
        let mut s2 = [0u8; 32];
        write_u32_le(&mut s1, 0, 7 << 29);
        write_f32_le(&mut s1, 4, 0.0);
        write_f32_le(&mut s1, 8, 0.0);
        write_f32_le(&mut s1, 12, 0.5);
        write_f32_le(&mut s1, 16, 10.0);
        write_f32_le(&mut s1, 20, 0.0);
        write_f32_le(&mut s1, 24, 0.5);
        write_f32_le(&mut s1, 28, 10.0);
        write_f32_le(&mut s2, 0, 10.0);
        write_f32_le(&mut s2, 4, 0.5);
        write_f32_le(&mut s2, 8, 0.0);
        write_f32_le(&mut s2, 12, 10.0);
        parser.submit_packet(&s1, &mut scene);
        parser.submit_packet(&s2, &mut scene);

        // 7 single triangles + 1 sprite quad (2 triangles) = 9 opaque triangles
        assert_eq!(scene.triangle_count(ListType::Opaque), 9);
    }

    #[test]
    fn texture_rect_twiddle_stride_pal8_and_cache_invalidation() {
        let mut vram = vec![0u8; VRAM_SIZE];
        let mut palette = [0u32; 1024];
        let mut dirty = VramDirtyTracker::new();
        let mut cache = TextureCache::new();

        // 1. Rectangular twiddled 16x8 RGB565 (two 8x8 tiles horizontally)
        let base_rect = 0x0001_0000u32;
        let tidx_tile1 = twiddle_index(9, 2, 16, 8);
        assert!(tidx_tile1 >= 64);
        vram_write_u16_64(&mut vram, base_rect + tidx_tile1 * 2, 0x07E0); // Green
        let tcw_rect = TcwWord::from_raw((1 << 27) | (base_rect >> 3));
        let tsp_rect = TspWord::from_raw(1 << 3); // 16x8
        let dec = cache.get_or_decode(
            tcw_rect,
            tsp_rect,
            0,
            PaletteFormat::Argb1555,
            &vram,
            &palette,
            &dirty,
        );
        assert_eq!(&dec.rgba[(2 * 16 + 9) * 4..(2 * 16 + 9) * 4 + 4], &[0, 255, 0, 255]);
        assert_eq!(cache.stats(), (0, 1));

        // Second lookup without writes must be a cache hit.
        let _ = cache.get_or_decode(
            tcw_rect,
            tsp_rect,
            0,
            PaletteFormat::Argb1555,
            &vram,
            &palette,
            &dirty,
        );
        assert_eq!(cache.stats(), (1, 1));

        // Mutate VRAM + mark dirty -> must re-decode (miss).
        vram_write_u16_64(&mut vram, base_rect + tidx_tile1 * 2, 0x001F); // Blue
        dirty.mark_dirty_64(base_rect + tidx_tile1 * 2, 2);
        let dec2 = cache.get_or_decode(
            tcw_rect,
            tsp_rect,
            0,
            PaletteFormat::Argb1555,
            &vram,
            &palette,
            &dirty,
        );
        assert_eq!(&dec2.rgba[(2 * 16 + 9) * 4..(2 * 16 + 9) * 4 + 4], &[0, 0, 255, 255]);
        assert_eq!(cache.stats(), (1, 2));

        // 2. Non-twiddled ARGB4444 with TEXT_CONTROL stride = 64px for an 8x8 texture.
        let base_str = 0x0002_0000u32;
        vram_write_u16_64(&mut vram, base_str + (3 * 64 + 5) * 2, 0xF0F0); // A=15,R=0,G=15,B=0
        let tcw_str = TcwWord::from_raw((2 << 27) | (1 << 26) | (1 << 25) | (base_str >> 3));
        let tsp_8x8 = TspWord::from_raw(0);
        let dec_str = decode_texture(tcw_str, 8, 8, 64, PaletteFormat::Argb1555, &vram, &palette);
        assert_eq!(&dec_str.rgba[(3 * 8 + 5) * 4..(3 * 8 + 5) * 4 + 4], &[0, 255, 0, 255]);

        // 3. 8bpp Paletted bank 2 (base = 512) with RGB565 palette + cache palette invalidation.
        let base_p8 = 0x0003_0000u32;
        palette[512 + 42] = 0xF800; // Red RGB565
        vram_write_u8_64(&mut vram, base_p8 + twiddle_index(2, 1, 8, 8), 42);
        // Bank 2 -> TCW[26:25] = 2 -> bits [26:21] = 2 << 4 = 32
        let tcw_p8 = TcwWord::from_raw((6 << 27) | (2 << 25) | (base_p8 >> 3));
        let d_p8 =
            cache.get_or_decode(tcw_p8, tsp_8x8, 0, PaletteFormat::Rgb565, &vram, &palette, &dirty);
        assert_eq!(&d_p8.rgba[(8 + 2) * 4..(8 + 2) * 4 + 4], &[255, 0, 0, 255]);
        palette[512 + 42] = 0x001F; // Blue RGB565
        dirty.mark_palette_dirty();
        let d_p8_new =
            cache.get_or_decode(tcw_p8, tsp_8x8, 0, PaletteFormat::Rgb565, &vram, &palette, &dirty);
        assert_eq!(&d_p8_new.rgba[(8 + 2) * 4..(8 + 2) * 4 + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn rasterizer_oit_autosort_punch_through_background_plane_and_fog() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb_addr = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb_addr);

        // 1. Program a solid dark-gray ISP_BACKGND_T background plane in 32-bit VRAM.
        let param_base = 0x0005_0000u32;
        pvr.write_reg(reg_offset::PARAM_BASE, param_base, &mut irqs);
        // word_off = 0, skip = 1 (bit 24)
        pvr.write_reg(reg_offset::ISP_BACKGND_T, 1 << 24, &mut irqs);
        pvr.write_reg(reg_offset::ISP_BACKGND_D, 0.01f32.to_bits(), &mut irqs);
        vram_write_u32_32(&mut pvr.vram, param_base, 0); // ISP
        vram_write_u32_32(&mut pvr.vram, param_base + 4, (FogMode::Disabled as u32) << 22); // TSP
        vram_write_u32_32(&mut pvr.vram, param_base + 8, 0); // TCW
        for vi in 0..3u32 {
            let va = param_base + 12 + vi * 16;
            vram_write_u32_32(&mut pvr.vram, va, (if vi == 2 { 64.0f32 } else { 0.0 }).to_bits());
            vram_write_u32_32(
                &mut pvr.vram,
                va + 4,
                (if vi == 1 { 64.0f32 } else { 0.0 }).to_bits(),
            );
            vram_write_u32_32(&mut pvr.vram, va + 8, 0.01f32.to_bits());
            vram_write_u32_32(&mut pvr.vram, va + 12, 0xFF40_4040); // Gray (64,64,64)
        }

        // 2. Program Table Fog: pure white fog, density = 1.0 (mant=128, exp=0), table[0] = 0x8080 (50% fog).
        pvr.write_reg(reg_offset::FOG_COL_RAM, 0x00FF_FFFF, &mut irqs);
        pvr.write_reg(reg_offset::FOG_DENSITY, 128 << 8, &mut irqs);
        pvr.write_reg(reg_offset::FOG_TABLE_START, 0x0000_8080, &mut irqs);

        // 3. Punch-Through threshold = 128.
        pvr.write_reg(reg_offset::PT_ALPHA_REF, 128, &mut irqs);

        // Opaque black triangle with Table Fog enabled at z=0.5 (val=0.5 <= 1.0 -> 50% white fog = ~128 gray).
        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp_fog = (FogMode::LookupTable as u32) << 22;
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp_fog, 0), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 40.0, 0.5, 0xFF00_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 40.0, 0.5, 0xFF00_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 60.0, 0.5, 0xFF00_0000, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Punch-Through: one rejected (alpha=64 < 128) at (45, 5), one accepted (alpha=200 >= 128) at (45, 45).
        let tsp_pt = ((FogMode::Disabled as u32) << 22) | (1 << 20);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::PunchThrough, 0, isp, tsp_pt, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(40.0, 0.0, 0.5, 0x4000_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(60.0, 0.0, 0.5, 0x4000_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(40.0, 20.0, 0.5, 0x4000_FF00, true), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(40.0, 40.0, 0.5, 0xC800_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(60.0, 40.0, 0.5, 0xC800_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(40.0, 60.0, 0.5, 0xC800_FF00, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Translucent OIT autosort test: submit NEAR red (z=0.9, 50% alpha) BEFORE FAR blue (z=0.3, 100% alpha)!
        // Proper OIT sorts back-to-front: blue (0,0,255) first, then 50% red on top -> (~128, 0, ~128)!
        let tsp_tr = ((BlendFactor::SrcAlpha as u32) << 29)
            | ((BlendFactor::InvSrcAlpha as u32) << 26)
            | ((FogMode::Disabled as u32) << 22)
            | (1 << 20);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 0, isp, tsp_tr, 0),
            &mut irqs,
        );
        // Near 50% red first:
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.9, 0x80FF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 0.0, 0.9, 0x80FF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 20.0, 0.9, 0x80FF_0000, true), &mut irqs);
        // Far 100% blue second:
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.3, 0xFF00_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 0.0, 0.3, 0xFF00_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 20.0, 0.3, 0xFF00_00FF, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);

        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Background plane gray at untouched pixel (30, 30)
        let bg = px(30, 30);
        assert!((55..=75).contains(&bg[0]) && (55..=75).contains(&bg[1]), "bg={bg:?}");

        // Table-fogged black triangle at (5, 45) -> ~50% white fog (~128)
        let fogged = px(5, 45);
        assert!(
            (110..=145).contains(&fogged[0]) && (110..=145).contains(&fogged[2]),
            "fog={fogged:?}"
        );

        // Rejected Punch-Through at (45, 5) -> still background gray
        let pt_rej = px(45, 5);
        assert!((55..=75).contains(&pt_rej[1]), "expected bg gray, got {pt_rej:?}");

        // Accepted Punch-Through at (45, 45) -> pure green
        let pt_ok = px(45, 45);
        assert!(pt_ok[1] > 240 && pt_ok[0] < 10, "expected green PT, got {pt_ok:?}");

        // OIT back-to-front sorted translucent pixel at (5, 5) -> ~50% red + ~50% blue
        let oit = px(5, 5);
        assert!(
            (110..=145).contains(&oit[0]) && oit[1] < 10 && (110..=145).contains(&oit[2]),
            "expected OIT purple, got {oit:?}"
        );
    }

    #[test]
    fn rasterizer_user_tile_clip_culling_and_two_volume_exclusion() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb_addr = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb_addr);
        // Disable simple shadow so Two-Volume mode is active!
        pvr.write_reg(reg_offset::FPU_SHAD_SCALE, 0, &mut irqs);

        // User Tile Clip packet: restrict to tile (0, 0) = pixels 0..31 x 0..31.
        let mut clip_pkt = [0u8; 32];
        write_u32_le(&mut clip_pkt, 0, 1 << 29); // ParaType = 1 (User Tile Clip)
        write_u32_le(&mut clip_pkt, 16, 0); // xmin tile
        write_u32_le(&mut clip_pkt, 20, 0); // ymin tile
        write_u32_le(&mut clip_pkt, 24, 0); // xmax tile
        write_u32_le(&mut clip_pkt, 28, 0); // ymax tile
        pvr.submit_ta_packet(&clip_pkt, &mut irqs);

        // Two-volume opaque triangle covering full 64x64, clipped Inside tile (0,0):
        // outside color = Red, inside color = Green!
        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        // GroupEn=1 (bit 23), UserClip=Inside (2 << 16), Shadow=1 (bit 7), Volume=1 (bit 6)
        let flags = (1 << 23) | (2 << 16) | (1 << 7) | (1 << 6);
        let mut g2v = make_poly_global_32(ListType::Opaque, flags, isp, tsp, 0);
        write_u32_le(&mut g2v, 16, tsp); // TSP1
        pvr.submit_ta_packet(&g2v, &mut irqs);
        let make_v9 = |x: f32, y: f32, eos: bool| {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(eos) << 28));
            write_f32_le(&mut p, 4, x);
            write_f32_le(&mut p, 8, y);
            write_f32_le(&mut p, 12, 0.5);
            write_u32_le(&mut p, 16, 0xFFFF_0000); // outside = Red
            write_u32_le(&mut p, 20, 0xFF00_FF00); // inside = Green
            p
        };
        pvr.submit_ta_packet(&make_v9(0.0, 0.0, false), &mut irqs);
        pvr.submit_ta_packet(&make_v9(64.0, 0.0, false), &mut irqs);
        pvr.submit_ta_packet(&make_v9(0.0, 64.0, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Inclusion modifier covering (0..20, 0..20), then Exclusion modifier carving out (0..10, 0..10)!
        let submit_mod_box = |pvr: &mut Pvr,
                              irqs: &mut MockIrq,
                              mode: ModifierVolumeMode,
                              sz: f32| {
            let g =
                make_poly_global_32(ListType::OpaqueModifier, 1 << 6, (mode as u32) << 29, 0, 0);
            pvr.submit_ta_packet(&g, irqs);
            for z in [0.9f32, 0.1f32] {
                let mut m1 = [0u8; 32];
                let mut m2 = [0u8; 32];
                write_u32_le(&mut m1, 0, 7 << 29);
                write_f32_le(&mut m1, 4, 0.0);
                write_f32_le(&mut m1, 8, 0.0);
                write_f32_le(&mut m1, 12, z);
                write_f32_le(&mut m1, 16, sz);
                write_f32_le(&mut m1, 20, 0.0);
                write_f32_le(&mut m1, 24, z);
                write_f32_le(&mut m1, 28, 0.0);
                write_f32_le(&mut m2, 0, sz);
                write_f32_le(&mut m2, 4, z);
                pvr.submit_ta_packet(&m1, irqs);
                pvr.submit_ta_packet(&m2, irqs);
            }
        };
        submit_mod_box(&mut pvr, &mut irqs, ModifierVolumeMode::InclusionLast, 24.0);
        submit_mod_box(&mut pvr, &mut irqs, ModifierVolumeMode::ExclusionLast, 10.0);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);

        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // (2, 2): inside exclusion -> back to outside Red!
        assert!(px(2, 2)[0] > 240 && px(2, 2)[1] < 10);
        // (12, 2): inside inclusion, outside exclusion -> inside Green!
        assert!(px(12, 2)[1] > 240 && px(12, 2)[0] < 10);
        // (25, 2): outside modifier -> Red!
        assert!(px(25, 2)[0] > 240 && px(25, 2)[1] < 10);
        // (35, 2): outside User Tile Clip (tile 1, 0) -> clipped out (black)!
        assert_eq!(px(35, 2), [0, 0, 0, 255]);
    }

    #[test]
    fn fb_write_read_formats_interlace_culling_and_secondary_accum() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb = 0x0018_0000u32;

        // Verify FB_W_CTRL -> FB_R_CTRL round-trip across 0555, 565, 888, 0888/8888.
        for (w_mode, r_depth, bpp, width_words) in [
            (0u32, 0u32, 2u32, 8u32), // 0555 KRGB -> 0555 RGB (16px wide)
            (1, 1, 2, 8),             // 565 RGB -> 565 RGB
            (4, 2, 3, 12),            // 888 RGB -> 888 RGB (16px * 3B = 48B = 12 words)
            (6, 3, 4, 16),            // 8888 ARGB -> 0888 RGB (16px * 4B = 64B = 16 words)
        ] {
            pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
            pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
            pvr.write_reg(reg_offset::FB_W_SOF1, fb, &mut irqs);
            pvr.write_reg(reg_offset::FB_W_CTRL, w_mode, &mut irqs);
            pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (16 * bpp) / 8, &mut irqs);
            pvr.write_reg(reg_offset::FB_R_SOF1, fb, &mut irqs);
            pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (r_depth << 2), &mut irqs);
            pvr.write_reg(
                reg_offset::FB_R_SIZE,
                (1 << 20) | (15 << 10) | (width_words - 1),
                &mut irqs,
            );
            pvr.write_reg(reg_offset::VO_BORDER_COL, 0x00FF_00FF, &mut irqs); // Magenta
            pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
            pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

            let mut frame = PvrFrame::default();
            pvr.read_display_rgba(&mut frame);
            assert_eq!((frame.width, frame.height), (16, 16));
            assert!(
                frame.rgba[0] > 240 && frame.rgba[1] < 10 && frame.rgba[2] > 240,
                "mode {w_mode}/{r_depth} failed: {:?}",
                &frame.rgba[0..4]
            );
        }

        // Verify culling (PositiveCw culls CW triangle, preserves CCW triangle) + TA_LIST_CONT.
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0, &mut irqs);
        let isp_cull_cw =
            ((DepthMode::GreaterOrEqual as u32) << 29) | ((CullingMode::PositiveCw as u32) << 27);
        let tsp_nofog = (FogMode::Disabled as u32) << 22;
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 0, isp_cull_cw, tsp_nofog, 0),
            &mut irqs,
        );
        // CW triangle at (0,0)-(20,0)-(0,20) -> culled!
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 0.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 20.0, 0.5, 0xFFFF_0000, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Append CCW triangle via TA_LIST_CONT without clearing scene!
        pvr.write_reg(reg_offset::TA_LIST_CONT, 0x8000_0000, &mut irqs);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 0, isp_cull_cw, tsp_nofog, 0),
            &mut irqs,
        );
        // CCW triangle at (30,0)-(30,20)-(50,0) -> kept!
        pvr.submit_ta_packet(&make_vertex_type0(30.0, 0.0, 0.5, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(30.0, 20.0, 0.5, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(50.0, 0.0, 0.5, 0xFF00_FF00, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Secondary accumulation buffer test: translucent writes blue to secondary (DstSelect=1),
        // then next translucent copies secondary (SrcSelect=1) to primary (DstSelect=0).
        let tsp_to_sec = ((BlendFactor::One as u32) << 29)
            | ((BlendFactor::Zero as u32) << 26)
            | (1 << 24) // DstSelect = secondary
            | ((FogMode::Disabled as u32) << 22);
        let tsp_from_sec = ((BlendFactor::One as u32) << 29)
            | ((BlendFactor::Zero as u32) << 26)
            | (1 << 25) // SrcSelect = secondary
            | ((FogMode::Disabled as u32) << 22);
        let isp_ok = (DepthMode::GreaterOrEqual as u32) << 29;
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 0, isp_ok, tsp_to_sec, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 30.0, 0.5, 0xFF00_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 30.0, 0.5, 0xFF00_00FF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 50.0, 0.5, 0xFF00_00FF, true), &mut irqs);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 0, isp_ok, tsp_from_sec, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 30.0, 0.6, 0xFF00_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 30.0, 0.6, 0xFF00_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 50.0, 0.6, 0xFF00_0000, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };
        assert_eq!(px(5, 5), [0, 0, 0, 255]); // CW culled
        assert!(px(35, 5)[1] > 240); // CCW drawn
        assert!(px(5, 35)[2] > 240); // Secondary accum blue copied to primary!

        // SOFTRESET clears scene cleanly.
        pvr.write_reg(reg_offset::SOFTRESET, 3, &mut irqs);
        assert_eq!(pvr.scene.total_triangles(), 0);
    }

    #[test]
    fn rasterizer_top_left_fill_rule_zero_quad_diagonal_seam() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x0000_0000, &mut irqs);

        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp_op = (FogMode::Disabled as u32) << 22;

        // 1. Opaque 4-vertex strip quad covering [4..28) x [4..28) in pure red.
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 1 << 1, isp, tsp_op, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(4.0, 4.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(28.0, 4.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(4.0, 28.0, 0.5, 0xFFFF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(28.0, 28.0, 0.5, 0xFFFF_0000, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // 2. Translucent 50% white 4-vertex strip quad covering [32..56) x [4..28) over black.
        // Without top-left fill rule, the shared diagonal is double-blended (~192 instead of ~128)!
        let tsp_tr = ((BlendFactor::SrcAlpha as u32) << 29)
            | ((BlendFactor::InvSrcAlpha as u32) << 26)
            | ((FogMode::Disabled as u32) << 22)
            | (1 << 20);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 1 << 1, isp, tsp_tr, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(32.0, 4.0, 0.6, 0x80FF_FFFF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(56.0, 4.0, 0.6, 0x80FF_FFFF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(32.0, 28.0, 0.6, 0x80FF_FFFF, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(56.0, 28.0, 0.6, 0x80FF_FFFF, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);

        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Every single pixel inside the opaque quad must be solid red (zero 1px gaps).
        for y in 4..28 {
            for x in 4..28 {
                let c = px(x, y);
                assert!(c[0] > 240 && c[1] < 10 && c[2] < 10, "opaque seam at ({x},{y}): {c:?}");
            }
        }

        // Every single pixel inside the translucent 50% white quad must be uniform ~128 gray
        // (zero gaps = 0 and zero double-blended diagonal seam = ~192!).
        for y in 4..28 {
            for x in 32..56 {
                let c = px(x, y);
                assert!(
                    (115..=142).contains(&c[0])
                        && (115..=142).contains(&c[1])
                        && (115..=142).contains(&c[2]),
                    "translucent diagonal seam/gap at ({x},{y}): {c:?}"
                );
            }
        }
    }

    #[test]
    fn background_plane_32bit_vram_bank0_and_bank1() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb);

        // Verify both Bank 0 (0x0000_0000) and Bank 1 (0x0040_0000) PARAM_BASE background planes.
        for (param_base, bg_col, expect_rgb) in [
            (0x0000_0000u32, 0xFFFF_C500u32, (255u8, 197u8, 0u8)), // Crazy Taxi yellow
            (0x0040_0000u32, 0xFF28_2828u32, (40u8, 40u8, 40u8)),  // MvC1 dark gray
        ] {
            pvr.write_reg(reg_offset::PARAM_BASE, param_base, &mut irqs);
            pvr.write_reg(reg_offset::ISP_BACKGND_T, 1 << 24, &mut irqs); // skip=1
            pvr.write_reg(reg_offset::ISP_BACKGND_D, 1e-5f32.to_bits(), &mut irqs);
            vram_write_u32_32(&mut pvr.vram, param_base, 0x8080_0000);
            vram_write_u32_32(&mut pvr.vram, param_base + 4, 0x2088_0440); // Fog disabled
            vram_write_u32_32(&mut pvr.vram, param_base + 8, 0);
            for (vi, &(vx, vy)) in [(0.0f32, 0.0f32), (64.0, 0.0), (0.0, 64.0)].iter().enumerate() {
                let va = param_base + 12 + (vi as u32) * 16;
                vram_write_u32_32(&mut pvr.vram, va, vx.to_bits());
                vram_write_u32_32(&mut pvr.vram, va + 4, vy.to_bits());
                vram_write_u32_32(&mut pvr.vram, va + 8, 1e-5f32.to_bits());
                vram_write_u32_32(&mut pvr.vram, va + 12, bg_col);
            }
            pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
            let mut frame = PvrFrame::default();
            pvr.read_display_rgba(&mut frame);
            let c = &frame.rgba[0..4];
            assert!(
                c[0].abs_diff(expect_rgb.0) <= 10
                    && c[1].abs_diff(expect_rgb.1) <= 10
                    && c[2].abs_diff(expect_rgb.2) <= 10,
                "param_base={param_base:#x}: expected ~{expect_rgb:?}, got {c:?}"
            );
        }
    }

    #[test]
    fn render_extras_widescreen_hd_pack_and_tex_upscale() {
        use dc_bus::extras::{HdPackHook, TexUpscaleHook, TextureKey, WidescreenHook};

        struct MockWidescreen;
        impl WidescreenHook for MockWidescreen {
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
        struct MockHdPack {
            calls: usize,
        }
        impl HdPackHook for MockHdPack {
            fn enabled(&self) -> bool {
                true
            }
            fn lookup(&mut self, _key: TextureKey) -> Option<(u32, u32, Vec<u8>)> {
                self.calls += 1;
                // Replace with solid magenta 16x16 texture.
                let mut rgba = vec![0u8; 16 * 16 * 4];
                for px in rgba.as_chunks_mut::<4>().0 {
                    *px = [255, 0, 255, 255];
                }
                Some((16, 16, rgba))
            }
        }
        struct MockUpscaler {
            calls: usize,
        }
        impl TexUpscaleHook for MockUpscaler {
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

        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        let fb = 0x0010_0000u32;
        setup_64x64_rgb565_pvr(&mut pvr, &mut irqs, fb);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0, &mut irqs);

        // Upload 8x8 red non-twiddled RGB565 texture at 64-bit VRAM 0x0008_0000.
        let tex_addr = 0x0008_0000u32;
        for i in 0..64u32 {
            vram_write_u16_64(&mut pvr.vram, tex_addr + i * 2, 0xF800);
        }

        // Textured 3D quad covering x=[0..64], y=[0..32], z=0.5 (under 0.75 widescreen -> x=[8..56]).
        let isp_tex = ((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25);
        let tsp_tex = ((FogMode::Disabled as u32) << 22) | ((ShadingMode::Decal as u32) << 6);
        let tcw_tex = (1 << 27) | (1 << 26) | (tex_addr >> 3);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 1 << 3, isp_tex, tsp_tex, tcw_tex),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(0.0, 0.0, 0.5, 0.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(64.0, 0.0, 0.5, 1.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(0.0, 32.0, 0.5, 0.0, 1.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(64.0, 32.0, 0.5, 1.0, 1.0, 0xFFFF_FFFF, 0, true),
            &mut irqs,
        );
        // 2D near-plane HUD quad covering x=[0..64], y=[40..60], z=1.0 (preserved across full width!).
        let isp_hud = (DepthMode::GreaterOrEqual as u32) << 29;
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Opaque, 0, isp_hud, tsp_tex, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 40.0, 1.0, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(64.0, 40.0, 1.0, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 60.0, 1.0, 0xFF00_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(64.0, 60.0, 1.0, 0xFF00_FF00, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Pass 1: Widescreen + HD Pack + Upscaler (HD pack wins, upscaler skipped, cached on 2nd frame!).
        let ws = MockWidescreen;
        let mut hd = MockHdPack { calls: 0 };
        let mut up = MockUpscaler { calls: 0 };
        {
            let mut extras = RenderExtras {
                widescreen: Some(&ws),
                tex_upscale: Some(&mut up),
                hd_packs: Some(&mut hd),
            };
            pvr.start_render_with_extras(&mut irqs, &mut extras);
            pvr.start_render_with_extras(&mut irqs, &mut extras);
        }
        assert_eq!(hd.calls, 1, "HD pack lookup must be cached across frames");
        assert_eq!(up.calls, 0, "upscaler must be skipped when HD pack replaced texture");

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };
        // Widescreen squeezed 3D quad [0..64] -> [8..56]: (2, 16) is black, (32, 16) is HD magenta!
        assert_eq!(px(2, 16), [0, 0, 0, 255]);
        assert!(px(32, 16)[0] > 240 && px(32, 16)[2] > 240);
        // 2D near-plane HUD (inv_w=1.0) is preserved at x=2 (green)!
        assert!(px(2, 50)[1] > 240);

        // Pass 2: Upscaler only (no HD pack) -> texture becomes cyan and cached!
        {
            let mut extras =
                RenderExtras { widescreen: None, tex_upscale: Some(&mut up), hd_packs: None };
            pvr.start_render_with_extras(&mut irqs, &mut extras);
            pvr.start_render_with_extras(&mut irqs, &mut extras);
        }
        assert_eq!(up.calls, 1, "upscaler result must be cached across frames");
        pvr.read_display_rgba(&mut frame);
        let c = [
            frame.rgba[(16 * 64 + 2) * 4],
            frame.rgba[(16 * 64 + 2) * 4 + 1],
            frame.rgba[(16 * 64 + 2) * 4 + 2],
        ];
        assert!(c[0] < 10 && c[1] > 240 && c[2] > 240, "expected upscaled cyan at x=2, got {c:?}");
    }

    #[test]
    fn ta_latches_list_type_on_first_global_until_end_of_list() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);

        // Open a Translucent list (PCW[26:24] = 2).
        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp = (4 << 29) | (5 << 26);
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::Translucent, 0, isp, tsp, 0),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.5, 0x80FF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(10.0, 0.0, 0.5, 0x80FF_0000, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 10.0, 0.5, 0x80FF_0000, true), &mut irqs);

        // Subsequent 32B Poly Global leaves PCW[26:24] = 0 (Opaque) as Kamui/Shinobi games do.
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(10.0, 0.0, 0.5, 0x8000_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(20.0, 0.0, 0.5, 0x8000_FF00, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(10.0, 10.0, 0.5, 0x8000_FF00, true), &mut irqs);

        // Subsequent 64B Poly Global (Intensity1 + Offset) also leaves PCW[26:24] = 0.
        let mut g64_a = [0u8; 32];
        write_u32_le(&mut g64_a, 0, (4 << 29) | (2 << 4) | (1 << 2));
        write_u32_le(&mut g64_a, 4, isp);
        write_u32_le(&mut g64_a, 8, tsp);
        let mut g64_b = [0u8; 32];
        write_f32_le(&mut g64_b, 0, 1.0);
        write_f32_le(&mut g64_b, 4, 1.0);
        pvr.submit_ta_packet(&g64_a, &mut irqs);
        pvr.submit_ta_packet(&g64_b, &mut irqs);

        // Subsequent Sprite Global also leaves PCW[26:24] = 0.
        let mut spr = [0u8; 32];
        write_u32_le(&mut spr, 0, 5 << 29);
        write_u32_le(&mut spr, 4, isp);
        write_u32_le(&mut spr, 8, tsp);
        write_u32_le(&mut spr, 16, 0x8000_00FF);
        pvr.submit_ta_packet(&spr, &mut irqs);

        // End of List must fire TA_TRANS_DONE (0x200), NOT TA_OPAQUE_DONE (0x80)!
        pvr.submit_ta_packet(&make_eol(), &mut irqs);
        assert_ne!(irqs.normal & istnrm::TA_TRANS_DONE, 0);
        assert_eq!(irqs.normal & istnrm::TA_OPAQUE_DONE, 0);
        assert!(pvr.scene.opaque.is_empty());
        assert_eq!(pvr.scene.translucent.len(), 4);

        // Next list: TranslucentModifier (3), followed by a second global with OpaqueModifier (1).
        irqs.normal = 0;
        let mut mod_open = [0u8; 32];
        write_u32_le(&mut mod_open, 0, (4 << 29) | (3 << 24));
        let mut mod_cont = [0u8; 32];
        write_u32_le(&mut mod_cont, 0, (4 << 29) | (1 << 24));
        pvr.submit_ta_packet(&mod_open, &mut irqs);
        pvr.submit_ta_packet(&mod_cont, &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);
        assert_ne!(irqs.normal & istnrm::TA_TRANS_MOD_DONE, 0);
        assert_eq!(irqs.normal & istnrm::TA_OPAQUE_MOD_DONE, 0);
        assert!(pvr.scene.opaque_modifiers.is_empty());
        assert_eq!(pvr.scene.trans_modifiers.len(), 2);
    }

    #[test]
    fn clip_bounds_clamped_by_tile_clip_and_stride_prevents_vram_overflow() {
        // Reproduces Soulcalibur's exact register layout: FB_X_CLIP=(0,640), FB_Y_CLIP=(0,480),
        // TA_GLOB_TILE_CLIP=(20,15) tiles (640x480), Rgb888 (3 bpp), FB_W_LINESTRIDE=1920 bytes,
        // and a texture immediately following the framebuffer at 0x200000 + 640*480*3 = 0x2E1000.
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        let fb_addr = 0x0020_0000u32;
        let tex_after_fb = fb_addr + 640 * 480 * 3; // 0x002E_1000
        assert_eq!(tex_after_fb, 0x002E_1000);
        // Place non-zero sentinel bytes right at 0x2E1000..0x2E1020.
        for i in 0..32u32 {
            vram_write_u8_32(&mut pvr.vram, tex_after_fb + i, 0xA5);
        }

        pvr.write_reg(reg_offset::TA_GLOB_TILE_CLIP, (14 << 16) | 19, &mut irqs);
        pvr.write_reg(reg_offset::FB_X_CLIP, 640 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 480 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 4, &mut irqs); // Rgb888 (3 bpp)
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 1920 / 8, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 0x0080_0009, &mut irqs); // Rgb888 | enable
        pvr.write_reg(reg_offset::FB_R_SIZE, 0x0017_7DDF, &mut irqs); // 480 words * 4 / 3 = 640 x 480
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x00FF_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        assert_eq!(resolve_render_bounds(&pvr.scene, None), (0, 639, 0, 479, 640, 480));

        // Adjacent texture memory immediately after row 479 must be completely untouched!
        for i in 0..32u32 {
            assert_eq!(
                vram_read_u8_32(&pvr.vram, tex_after_fb + i),
                0xA5,
                "STARTRENDER overflowed past row 479 into adjacent texture byte +{i}"
            );
        }

        // Verify display scanout dimensions match FB_R_SIZE (Soulcalibur 640x480 and Ikaruga 640x478).
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (640, 480));

        // Animated top-down FB_Y_CLIP scissor wipe (0..=100) must keep target dimensions stable at 640x480!
        pvr.write_reg(reg_offset::FB_Y_CLIP, 100 << 16, &mut irqs);
        pvr.scene.populate_render_state(&pvr.pvr_regs(), &pvr.vram);
        assert_eq!(resolve_render_bounds(&pvr.scene, None), (0, 639, 0, 100, 640, 480));

        pvr.write_reg(reg_offset::FB_R_CTRL, 0x0080_0005, &mut irqs); // Rgb565 | enable
        pvr.write_reg(reg_offset::FB_R_SIZE, 0x0017_753F, &mut irqs); // 320 words * 2 = 640 x 478
        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (640, 478));
    }

    #[test]
    fn punch_through_default_alpha_ref_discards_transparent_text_boxes() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Do NOT write PT_ALPHA_REF: verify power-on default (0xFF) discards alpha=0 texels.
        assert_eq!(pvr.read_reg(reg_offset::PT_ALPHA_REF), 0xFF);

        let fb_addr = 0x0010_0000u32;
        let tex_addr = 0x0020_0000u32;
        pvr.write_reg(reg_offset::FB_X_CLIP, 31 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 31 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 1, &mut irqs); // RGB565
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (32 * 2) / 8, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (1 << 2), &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (31 << 10) | 15, &mut irqs);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x0000_8040, &mut irqs); // Teal background
        pvr.write_reg(reg_offset::ISP_BACKGND_D, 0.0f32.to_bits(), &mut irqs);

        // Pal4 ARGB1555 font texture: palette[0] = transparent black (0x0000), palette[1] = opaque white (0xFFFF).
        pvr.write_reg(reg_offset::PAL_RAM_CTRL, 0, &mut irqs);
        pvr.write_palette(0, 0x0000);
        pvr.write_palette(1, 0xFFFF);
        // 8x8 Pal4 twiddled texture: right half (x >= 4) uses index 1 (white), left half uses index 0 (transparent).
        for y in 0..8u32 {
            for x in 0..8u32 {
                let tidx = twiddle_index(x, y, 8, 8);
                let byte_addr = tex_addr + (tidx >> 1);
                let cur = vram_read_u8_64(&pvr.vram, byte_addr);
                let val = if x >= 4 { 1u8 } else { 0u8 };
                let next =
                    if (tidx & 1) == 0 { (cur & 0xF0) | val } else { (cur & 0x0F) | (val << 4) };
                vram_write_u8_64(&mut pvr.vram, byte_addr, next);
            }
        }

        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        let isp = ((DepthMode::GreaterOrEqual as u32) << 29) | (1 << 25);
        let tsp = (4 << 29) | (5 << 26) | (1 << 20) | (3 << 6); // SrcAlpha, InvSrcAlpha, use_alpha, ModulateAlpha, 8x8
        let tcw = (5 << 27) | (tex_addr >> 3); // Pal4, pal_sel=0
        pvr.submit_ta_packet(
            &make_poly_global_32(ListType::PunchThrough, 1 << 3, isp, tsp, tcw),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(0.0, 0.0, 0.5, 0.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(32.0, 0.0, 0.5, 1.0, 0.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(0.0, 32.0, 0.5, 0.0, 1.0, 0xFFFF_FFFF, 0, false),
            &mut irqs,
        );
        pvr.submit_ta_packet(
            &make_vertex_type3(32.0, 32.0, 0.5, 1.0, 1.0, 0xFFFF_FFFF, 0, true),
            &mut irqs,
        );
        pvr.submit_ta_packet(&make_eol(), &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 32 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };
        // Left half (alpha=0) must show teal background, NOT an opaque black box!
        assert!(px(6, 16)[1] > 110 && px(6, 16)[2] > 50, "expected teal bg, got {:?}", px(6, 16));
        // Right half (alpha=255) must render opaque white glyph.
        assert!(px(24, 16)[0] > 240 && px(24, 16)[1] > 240 && px(24, 16)[2] > 240);
    }

    #[test]
    fn ta_rejects_non_finite_and_behind_camera_vertices_preserving_strip_parity() {
        let mut parser = TaParser::new();
        let mut scene = PvrScene::new();

        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp = (1 << 29) | (2 << 22);
        parser.submit_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut scene);

        // 6-vertex strip: v0, v1 valid; v2 = (-inf, +inf, +inf) clipped; v3, v4, v5 valid.
        parser.submit_packet(&make_vertex_type0(10.0, 10.0, 0.5, 0xFFFF_0000, false), &mut scene);
        parser.submit_packet(&make_vertex_type0(20.0, 10.0, 0.5, 0xFFFF_0000, false), &mut scene);
        parser.submit_packet(
            &make_vertex_type0(f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY, 0xFFFF_0000, false),
            &mut scene,
        );
        parser.submit_packet(&make_vertex_type0(30.0, 10.0, 0.5, 0xFF00_FF00, false), &mut scene);
        parser.submit_packet(&make_vertex_type0(40.0, 10.0, 0.5, 0xFF00_FF00, false), &mut scene);
        parser.submit_packet(&make_vertex_type0(35.0, 30.0, 0.5, 0xFF00_FF00, true), &mut scene);

        // Also submit a behind-camera strip (inv_w <= 0.0).
        parser.submit_packet(&make_vertex_type0(10.0, 10.0, -0.2, 0xFF00_00FF, false), &mut scene);
        parser.submit_packet(&make_vertex_type0(20.0, 10.0, 0.5, 0xFF00_00FF, false), &mut scene);
        parser.submit_packet(&make_vertex_type0(15.0, 20.0, 0.5, 0xFF00_00FF, true), &mut scene);
        parser.submit_packet(&make_eol(), &mut scene);

        // Only the single valid triangle (v3, v4, v5) should be emitted (with odd parity swap: [v4, v3, v5]).
        assert_eq!(scene.triangle_count(ListType::Opaque), 1);
        assert_eq!(scene.indices, vec![4, 3, 5]);
    }

    #[test]
    fn per_sub_palette_dirty_tracking_isolates_unrelated_pal4_textures() {
        let vram = vec![0u8; VRAM_SIZE];
        let mut palette = [0xFFFFu32; 1024];
        let mut dirty = VramDirtyTracker::new();
        let mut cache = TextureCache::new();

        let tsp = TspWord::from_raw(0); // 8x8
        let tcw_sub0 = TcwWord::from_raw((5 << 27) | (0x1000 >> 3)); // Pal4 sub-palette 0
        let tcw_sub5 = TcwWord::from_raw((5 << 27) | (5 << 21) | (0x2000 >> 3)); // Pal4 sub-palette 5

        let _ =
            cache.get_or_decode(tcw_sub0, tsp, 0, PaletteFormat::Argb1555, &vram, &palette, &dirty);
        let _ =
            cache.get_or_decode(tcw_sub5, tsp, 0, PaletteFormat::Argb1555, &vram, &palette, &dirty);
        assert_eq!(cache.stats(), (0, 2));

        // Mutate an entry in sub-palette 5 only.
        palette[5 * 16 + 3] = 0xFC00;
        dirty.mark_palette_entry_dirty(5 * 16 + 3);

        // Sub-palette 0 MUST remain a cache hit; only sub-palette 5 misses!
        let _ =
            cache.get_or_decode(tcw_sub0, tsp, 0, PaletteFormat::Argb1555, &vram, &palette, &dirty);
        assert_eq!(cache.stats(), (1, 2));
        let _ =
            cache.get_or_decode(tcw_sub5, tsp, 0, PaletteFormat::Argb1555, &vram, &palette, &dirty);
        assert_eq!(cache.stats(), (1, 3));
    }

    #[test]
    fn rgb888_and_rgb0888_writeback_and_scanout_match_re2_wince() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Exact Resident Evil 2 (WinCE) 640x480 24-bit RGB888 register configuration:
        // FB_W_CTRL=4 (Rgb888), FB_W_LINESTRIDE=0xF0 (240 * 8 = 1920 bytes),
        // FB_R_CTRL=0x0080_0009 (enable + Rgb888 + vclk_div),
        // FB_R_SIZE=0x0017_7DDF (ww=480 words = 1920 bytes, h=480, mod=1),
        // progressive SPG_CONTROL=0x100, SCALER_CTL=0x400, non-zero FB_W_SOF2/FB_R_SOF2.
        let sof1 = 0x0010_7280u32;
        let sof2 = 0x0010_7A00u32; // +1920 bytes
        pvr.write_reg(reg_offset::FB_X_CLIP, 639 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 479 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, sof1, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF2, sof2, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 0x0000_0004, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 0x0000_00F0, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, sof1, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF2, sof2, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 0x0080_0009, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, 0x0017_7DDF, &mut irqs);
        pvr.write_reg(reg_offset::SPG_CONTROL, 0x0000_0100, &mut irqs);
        pvr.write_reg(reg_offset::SCALER_CTL, 0x0000_0400, &mut irqs);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x0018_2838, &mut irqs);
        pvr.write_reg(reg_offset::ISP_BACKGND_D, 0.0f32.to_bits(), &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);

        // Draw a red left bar (0..200) and a bright yellow right bar (440..640).
        let isp = (DepthMode::GreaterOrEqual as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 0.0, 0.5, 0xFFE0_2010, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(200.0, 0.0, 0.5, 0xFFE0_2010, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(0.0, 480.0, 0.5, 0xFFE0_2010, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(200.0, 480.0, 0.5, 0xFFE0_2010, true), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(440.0, 0.0, 0.5, 0xFFF0_D020, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(640.0, 0.0, 0.5, 0xFFF0_D020, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(440.0, 480.0, 0.5, 0xFFF0_D020, false), &mut irqs);
        pvr.submit_ta_packet(&make_vertex_type0(640.0, 480.0, 0.5, 0xFFF0_D020, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (640, 480));
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 640 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };
        // Exact 24-bit RGB888 colors at top, middle, and bottom rows (zero stride drift).
        for y in [10usize, 240, 470] {
            assert_eq!(px(100, y), [0xE0, 0x20, 0x10, 0xFF], "left red bar at y={y}");
            assert_eq!(px(320, y), [0x18, 0x28, 0x38, 0xFF], "center background at y={y}");
            assert_eq!(px(540, y), [0xF0, 0xD0, 0x20, 0xFF], "right yellow bar at y={y}");
        }

        // Also verify 32-bit Krgb0888 writeback + Rgb0888 scanout round-trip at 64x64.
        let sof32 = 0x0020_0000u32;
        pvr.write_reg(reg_offset::FB_X_CLIP, 63 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 63 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, sof32, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 0x0000_0005, &mut irqs); // Krgb0888
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (64 * 4) / 8, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, sof32, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (3 << 2), &mut irqs); // enable + Rgb0888
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 63, &mut irqs);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x0033_6699, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        pvr.read_display_rgba(&mut frame);
        assert_eq!((frame.width, frame.height), (64, 64));
        assert_eq!(&frame.rgba[0..4], &[0x33, 0x66, 0x99, 0xFF]);
        assert_eq!(
            &frame.rgba[(63 * 64 + 63) * 4..(63 * 64 + 63) * 4 + 4],
            &[0x33, 0x66, 0x99, 0xFF]
        );
    }

    #[test]
    fn ta_pcw_overrides_stale_isp_texture_bit_for_crazy_taxi_rings() {
        let mut ta = TaParser::new();
        let mut scene = PvrScene::new();
        ta.list_init(&mut scene);

        // Non-textured Translucent global parameter (PCW.Texture = 0), but with
        // stale ISP[25] = 1 (0x8300_0000) and dummy TCW = 0x0400_0000 (Crazy Taxi
        // customer pickup circle pattern). PCW must override ISP flags.
        let mut pkt = [0u8; 32];
        let pcw = (4u32 << 29) | (2u32 << 24); // ParaType=4, ListType=Translucent, Texture=0
        pkt[0..4].copy_from_slice(&pcw.to_le_bytes());
        pkt[4..8].copy_from_slice(&0x8300_0000u32.to_le_bytes()); // stale texture/offset bits
        pkt[8..12].copy_from_slice(&0x3058_0440u32.to_le_bytes());
        pkt[12..16].copy_from_slice(&0x0400_0000u32.to_le_bytes());
        let ev = ta.submit_packet(&pkt, &mut scene);
        assert_eq!(ev, TaPacketEvent::None);
        assert_eq!(scene.translucent.len(), 1);
        assert!(
            !scene.translucent[0].params.isp.texture,
            "PCW.Texture=0 must override stale ISP bit 25"
        );
        assert!(!scene.translucent[0].params.isp.offset);
    }

    #[test]
    fn fb_w_sof1_bit24_writes_64bit_vram_rtt_and_defers_end_of_render_irq() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Advance SPG once so PVR knows cycle-stepped execution is active.
        pvr.step_to(10_000, &mut irqs);
        irqs.normal = 0;

        // Render 16x16 pure orange to 64-bit VRAM (bit 24 set, Rez RTT pattern).
        let rtt_addr_64 = 0x0018_0000u32;
        pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 0x0000_0001, &mut irqs); // RGB565
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 4, &mut irqs); // 16*2/8
        pvr.write_reg(reg_offset::FB_W_SOF1, 0x0100_0000 | rtt_addr_64, &mut irqs);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x00F8_8000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        // END_OF_RENDER must NOT fire synchronously at 0 cycles (MvC2 Kamui2 race).
        assert_eq!(
            irqs.normal & PVR_RENDER_DONE_ALL,
            0,
            "END_OF_RENDER must be deferred past STARTRENDER"
        );
        pvr.step_to(20_000, &mut irqs);
        assert_eq!(irqs.normal & PVR_RENDER_DONE_ALL, 0);
        pvr.step_to(45_000, &mut irqs);
        assert_eq!(irqs.normal & PVR_RENDER_DONE_ALL, PVR_RENDER_DONE_ALL);

        // Verify the rendered 16x16 image is readable via 64-bit non-twiddled texture decode.
        let tcw = TcwWord::from_raw((1 << 27) | (1 << 26) | (rtt_addr_64 >> 3)); // RGB565 non-twiddled
        let decoded =
            decode_texture(tcw, 16, 16, 0, PaletteFormat::Argb1555, &pvr.vram, &pvr.palette);
        let px = &decoded.rgba[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4];
        assert!(
            px[0] > 230 && (115..=145).contains(&px[1]) && px[2] < 16,
            "expected orange 64-bit RTT texel, got {px:?}"
        );
    }

    #[test]
    fn partial_yuv_frame_invalidates_backend_texture_cache_without_completion() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Resident Evil 2 WinCE FMV pattern: configure a 32x32 macroblock grid
        // (512x512 texture = 1024 macroblocks), stream only a partial letterboxed
        // subset (1 macroblock here, never completing the 1024-MB grid), render,
        // then SOFTRESET + reconfigure TA_YUV_TEX_BASE and stream a new frame.
        let yuv_base = 0x0051_B800u32;
        let sof = 0x0010_0000u32;
        pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 0x0000_0001, &mut irqs); // RGB565
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 4, &mut irqs); // 16*2/8
        pvr.write_reg(reg_offset::FB_W_SOF1, sof, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, sof, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 1 | (1 << 2), &mut irqs); // enable + RGB565
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 7, &mut irqs);
        pvr.write_reg(reg_offset::ISP_BACKGND_D, 0.0f32.to_bits(), &mut irqs);

        let stream_partial_mb =
            |pvr: &mut Pvr, irqs: &mut MockIrq, y_val: u8, u_val: u8, v_val: u8| {
                pvr.write_reg(reg_offset::TA_YUV_TEX_CTRL, 0x0000_1F1F, irqs); // 32x32 YUV420
                pvr.write_reg(reg_offset::TA_YUV_TEX_BASE, yuv_base, irqs);
                // One YUV420 macroblock = 384 bytes = 12 x 32-byte FIFO bursts:
                // packets 0..2 = U, 2..4 = V, 4..12 = Y0..Y3.
                for pkt_idx in 0..12 {
                    let fill = if pkt_idx < 2 {
                        u_val
                    } else if pkt_idx < 4 {
                        v_val
                    } else {
                        y_val
                    };
                    pvr.submit_yuv_packet(&[fill; 32], irqs);
                }
                assert_eq!(irqs.normal & istnrm::PVR_YUV_DONE, 0, "grid must remain incomplete");
            };

        let render_yuv_quad = |pvr: &mut Pvr, irqs: &mut MockIrq| -> [u8; 4] {
            pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, irqs);
            // Textured opaque quad sampling top-left (0..16, 0..16) of the 512x512 YUV422 texture.
            let isp = (DepthMode::Always as u32) << 29;
            // TSP: Decal (0), 512x512 (size_u=6 << 3, size_v=6), no fog (2 << 22).
            let tsp = (FogMode::Disabled as u32) << 22 | (6 << 3) | 6;
            // TCW: PixelFormat::Yuv422 (3 << 27), non-twiddled (1 << 26), addr = yuv_base >> 3.
            let tcw = (3 << 27) | (1 << 26) | (yuv_base >> 3);
            pvr.submit_ta_packet(
                &make_poly_global_32(ListType::Opaque, 1 << 3, isp, tsp, tcw),
                irqs,
            );
            let mut v = |x: f32, y: f32, u: f32, v_coord: f32, eos: bool| {
                let mut pkt = [0u8; 32];
                write_u32_le(&mut pkt, 0, (7 << 29) | (u32::from(eos) << 28));
                write_f32_le(&mut pkt, 4, x);
                write_f32_le(&mut pkt, 8, y);
                write_f32_le(&mut pkt, 12, 0.5);
                write_f32_le(&mut pkt, 16, u);
                write_f32_le(&mut pkt, 20, v_coord);
                write_u32_le(&mut pkt, 24, 0xFFFF_FFFF);
                pvr.submit_ta_packet(&pkt, irqs);
            };
            v(0.0, 0.0, 0.0, 0.0, false);
            v(16.0, 0.0, 15.0 / 512.0, 0.0, false);
            v(0.0, 16.0, 0.0, 15.0 / 512.0, false);
            v(16.0, 16.0, 15.0 / 512.0, 15.0 / 512.0, true);
            pvr.submit_ta_packet(&make_eol(), irqs);
            pvr.write_reg(reg_offset::STARTRENDER, 1, irqs);
            let mut frame = PvrFrame::default();
            pvr.read_display_rgba(&mut frame);
            let o = (8 * 16 + 8) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2], frame.rgba[o + 3]]
        };

        // Frame 0: dark grey (Y=32, U=128, V=128) -> warms SoftwarePvrBackend TextureCache.
        stream_partial_mb(&mut pvr, &mut irqs, 32, 128, 128);
        let px0 = render_yuv_quad(&mut pvr, &mut irqs);
        assert!(px0[0] < 60 && px0[1] < 60 && px0[2] < 60, "frame 0 should be dark, got {px0:?}");

        // Frame 1: RE2 issues SOFTRESET(1), rewrites TA_YUV_TEX_BASE, streams bright white
        // (Y=240, U=128, V=128) as a partial grid, and renders. Cache MUST invalidate!
        pvr.write_reg(reg_offset::SOFTRESET, 1, &mut irqs);
        stream_partial_mb(&mut pvr, &mut irqs, 240, 128, 128);
        let px1 = render_yuv_quad(&mut pvr, &mut irqs);
        assert!(
            px1[0] > 210 && px1[1] > 210 && px1[2] > 210,
            "frame 1 must invalidate backend texture cache for partial YUV grid, got {px1:?}"
        );
    }

    #[test]
    fn double_buffered_ta_list_init_before_startrender_preserves_param_base_scene() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        pvr.write_reg(reg_offset::FB_W_CTRL, 1, &mut irqs); // RGB565
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 4, &mut irqs); // 32 bytes = 16 px
        pvr.write_reg(reg_offset::FB_W_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, (1 << 2) | 1, &mut irqs); // RGB565 + enable
        pvr.write_reg(reg_offset::FB_R_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 7, &mut irqs);

        // Buffer A at TA_ISP_BASE = 0x0000_0000: submit a bright red opaque quad.
        pvr.write_reg(reg_offset::TA_ISP_BASE, 0x0000_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        let isp = (DepthMode::Always as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut irqs);
        let mut v = |x: f32, y: f32, eos: bool| {
            let mut pkt = [0u8; 32];
            write_u32_le(&mut pkt, 0, (7 << 29) | (u32::from(eos) << 28));
            write_f32_le(&mut pkt, 4, x);
            write_f32_le(&mut pkt, 8, y);
            write_f32_le(&mut pkt, 12, 0.5);
            write_u32_le(&mut pkt, 24, 0xFFFF_0000); // bright red
            pvr.submit_ta_packet(&pkt, &mut irqs);
        };
        v(0.0, 0.0, false);
        v(16.0, 0.0, false);
        v(0.0, 16.0, false);
        v(16.0, 16.0, true);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Double-buffered Kamui pattern: issue SOFTRESET(1) + TA_LIST_INIT for Buffer B
        // (0x0040_0000) BEFORE issuing STARTRENDER for Buffer A (PARAM_BASE = 0x0000_0000).
        pvr.write_reg(reg_offset::SOFTRESET, 1, &mut irqs);
        pvr.write_reg(reg_offset::TA_ISP_BASE, 0x0040_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::PARAM_BASE, 0x0000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let o = (8 * 16 + 8) * 4;
        assert!(
            frame.rgba[o] > 200 && frame.rgba[o + 1] < 20 && frame.rgba[o + 2] < 20,
            "stashed Buffer A scene must render red even after TA_LIST_INIT for Buffer B, got {:?}",
            &frame.rgba[o..o + 4]
        );
    }

    #[test]
    fn isp_backgnd_d_truncates_low_four_bits_for_greater_depth_quads() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // WinCE DirectDraw writes 1.0e-6f (0x358637BD) to both ISP_BACKGND_D and quad vertices
        // with DepthMode::Greater. Hardware truncates ISP_BACKGND_D to 28 bits (0x358637B0).
        let raw_1e6 = 1.0e-6f32.to_bits();
        assert_eq!(raw_1e6, 0x3586_37BD);
        pvr.write_reg(reg_offset::ISP_BACKGND_D, raw_1e6, &mut irqs);
        assert_eq!(pvr.read_reg(reg_offset::ISP_BACKGND_D), 0x3586_37B0);
        assert_eq!(pvr.pvr_regs().isp_backgnd_d().to_bits(), 0x3586_37B0);

        pvr.write_reg(reg_offset::FB_W_CTRL, 1, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 4, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, (1 << 2) | 1, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 7, &mut irqs);

        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        let isp = (DepthMode::Greater as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut irqs);
        let mut v = |x: f32, y: f32, eos: bool| {
            let mut pkt = [0u8; 32];
            write_u32_le(&mut pkt, 0, (7 << 29) | (u32::from(eos) << 28));
            write_f32_le(&mut pkt, 4, x);
            write_f32_le(&mut pkt, 8, y);
            write_f32_le(&mut pkt, 12, 1.0e-6f32);
            write_u32_le(&mut pkt, 24, 0xFF00_FF00);
            pvr.submit_ta_packet(&pkt, &mut irqs);
        };
        v(0.0, 0.0, false);
        v(16.0, 0.0, false);
        v(0.0, 16.0, false);
        v(16.0, 16.0, true);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        for y in 0..16 {
            for x in 0..16 {
                let o = (y * 16 + x) * 4;
                assert!(
                    frame.rgba[o + 1] > 230,
                    "pixel ({x},{y}) must pass DepthMode::Greater against 28-bit ISP_BACKGND_D, got {:?}",
                    &frame.rgba[o..o + 4]
                );
            }
        }
    }

    #[test]
    fn spg_hblank_int_zero_fires_hblank_on_scanline_zero() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();
        assert_eq!(pvr.read_reg(reg_offset::SPG_HBLANK_INT), 0);

        // Advance one full NTSC frame (~3.33M SH-4 cycles) so scanline wraps to 0.
        pvr.step_to(SH4_CYCLES_PER_NTSC_FRAME + 10_000, &mut irqs);
        assert_ne!(
            irqs.normal & istnrm::HBLANK_IN,
            0,
            "SPG_HBLANK_INT=0 (mode 0, line 0) must raise HBLANK_IN when scanline wraps to 0"
        );
    }

    #[test]
    fn softreset_core_bit1_preserves_stashed_ta_scene() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Configure 16x16 RGB565 render target at 0x200000.
        pvr.write_reg(reg_offset::FB_W_CTRL, 1, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 4, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_X_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 15 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, (1 << 2) | 1, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, 0x0020_0000, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (15 << 10) | 7, &mut irqs);

        // Bin a blue quad into Bank 0 (TA_ISP_BASE = 0x000000).
        pvr.write_reg(reg_offset::TA_ISP_BASE, 0x0000_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        let isp = (DepthMode::Always as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        pvr.submit_ta_packet(&make_poly_global_32(ListType::Opaque, 0, isp, tsp, 0), &mut irqs);
        let mut v = |x: f32, y: f32, eos: bool| {
            let mut pkt = [0u8; 32];
            write_u32_le(&mut pkt, 0, (7 << 29) | (u32::from(eos) << 28));
            write_f32_le(&mut pkt, 4, x);
            write_f32_le(&mut pkt, 8, y);
            write_f32_le(&mut pkt, 12, 0.5f32);
            write_u32_le(&mut pkt, 24, 0xFF00_00FF);
            pvr.submit_ta_packet(&pkt, &mut irqs);
        };
        v(0.0, 0.0, false);
        v(16.0, 0.0, false);
        v(0.0, 16.0, false);
        v(16.0, 16.0, true);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Double-buffer switch to Bank 1 + Core soft reset (SOFTRESET bit 1) before STARTRENDER(Bank 0).
        pvr.write_reg(reg_offset::TA_ISP_BASE, 0x0040_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::SOFTRESET, 2, &mut irqs);
        pvr.write_reg(reg_offset::SOFTRESET, 0, &mut irqs);
        pvr.write_reg(reg_offset::PARAM_BASE, 0x0000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let o = (8 * 16 + 8) * 4;
        assert!(
            frame.rgba[o + 2] > 230,
            "SOFTRESET bit 1 must not wipe stashed VRAM TA scenes, got {:?}",
            &frame.rgba[o..o + 4]
        );
    }

    #[test]
    fn write_only_trigger_regs_read_zero() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_CONT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 0xFFFF_FFFF, &mut irqs);

        assert_eq!(pvr.read_reg(reg_offset::TA_LIST_INIT), 0);
        assert_eq!(pvr.read_reg(reg_offset::TA_LIST_CONT), 0);
        assert_eq!(pvr.read_reg(reg_offset::STARTRENDER), 0);
    }

    #[test]
    fn next_irq_cycle_matches_exact_vblank_hblank_and_render_done_deadlines() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        // Configure NTSC 525 lines, VBLANK_OUT = 21, VBLANK_IN = 480, HBLANK mode 0 line 0.
        pvr.write_reg(reg_offset::SPG_LOAD, (524 << 16) | 857, &mut irqs);
        pvr.write_reg(reg_offset::SPG_VBLANK_INT, (21 << 16) | 480, &mut irqs);
        pvr.write_reg(reg_offset::SPG_HBLANK_INT, 0, &mut irqs);

        let cpl = SH4_CYCLES_PER_NTSC_FRAME / 525;
        assert_eq!(pvr.next_irq_cycle(), 21 * cpl);

        // One cycle before VBLANK_OUT raises nothing; exact cycle raises VBLANK_OUT.
        pvr.step_to(21 * cpl - 1, &mut irqs);
        assert_eq!(irqs.normal, 0);
        pvr.step_to(21 * cpl, &mut irqs);
        assert_ne!(irqs.normal & istnrm::VBLANK_OUT, 0);

        // Next deadline after line 21 is VBLANK_IN at line 480.
        irqs.normal = 0;
        assert_eq!(pvr.next_irq_cycle(), 480 * cpl);
        pvr.step_to(480 * cpl - 1, &mut irqs);
        assert_eq!(irqs.normal, 0);
        assert!(pvr.step_to(480 * cpl, &mut irqs));
        assert_ne!(irqs.normal & istnrm::VBLANK_IN, 0);

        // Next deadline after line 480 is HBLANK_IN at line 0 (wrap at line 525).
        irqs.normal = 0;
        assert_eq!(pvr.next_irq_cycle(), 525 * cpl);

        // Deferred STARTRENDER completion overrides a later SPG line deadline.
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        assert_eq!(pvr.next_irq_cycle(), 480 * cpl + 32_000);
        pvr.step_to(480 * cpl + 32_000, &mut irqs);
        assert_ne!(irqs.normal & istnrm::PVR_RENDER_DONE, 0);
        assert_eq!(pvr.next_irq_cycle(), 525 * cpl);

        // Mode 1 HBLANK_IN (every 10 lines): from line 480, next multiple is line 490.
        pvr.write_reg(reg_offset::SPG_HBLANK_INT, (1 << 12) | 10, &mut irqs);
        assert_eq!(pvr.next_irq_cycle(), 490 * cpl);
    }

    #[test]
    fn overlapping_inclusion_last_modifier_triangles_do_not_cancel_shadows() {
        // Reproduces Soulcalibur's flat projected character shadows: multiple overlapping
        // triangles submitted under a single InclusionLast header with no preceding Normal
        // polygons must union into a solid shadow without XOR parity holes.
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        let fb_addr = 0x0010_0000u32;
        pvr.write_reg(reg_offset::TA_GLOB_TILE_CLIP, (1 << 16) | 1, &mut irqs); // 64x64
        pvr.write_reg(reg_offset::FB_X_CLIP, 63 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 63 << 16, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_CTRL, 6, &mut irqs); // ARGB8888
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (64 * 4) / 8, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 0x0000_000D, &mut irqs); // RGB0888 | enable
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 63, &mut irqs);
        pvr.write_reg(reg_offset::FPU_SHAD_SCALE, 0x0000_0180, &mut irqs); // simple shadow 0.5x
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);

        // Shadow-affected white opaque floor quad at z=0.5 covering (0..64, 0..64).
        let isp = (DepthMode::Always as u32) << 29;
        let tsp = (FogMode::Disabled as u32) << 22;
        let g_opq = make_poly_global_32(ListType::Opaque, 1 << 7, isp, tsp, 0);
        pvr.submit_ta_packet(&g_opq, &mut irqs);
        let make_v0 = |x: f32, y: f32, eos: bool| {
            let mut p = [0u8; 32];
            write_u32_le(&mut p, 0, (7 << 29) | (u32::from(eos) << 28));
            write_f32_le(&mut p, 4, x);
            write_f32_le(&mut p, 8, y);
            write_f32_le(&mut p, 12, 0.5);
            write_u32_le(&mut p, 24, 0xFFFF_FFFF);
            p
        };
        pvr.submit_ta_packet(&make_v0(0.0, 0.0, false), &mut irqs);
        pvr.submit_ta_packet(&make_v0(64.0, 0.0, false), &mut irqs);
        pvr.submit_ta_packet(&make_v0(0.0, 64.0, false), &mut irqs);
        pvr.submit_ta_packet(&make_v0(64.0, 64.0, true), &mut irqs);
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        // Two IDENTICAL overlapping triangles at z=0.9 under a single InclusionLast header.
        let g_mod = make_poly_global_32(
            ListType::OpaqueModifier,
            0,
            (ModifierVolumeMode::InclusionLast as u32) << 29,
            0,
            0,
        );
        pvr.submit_ta_packet(&g_mod, &mut irqs);
        for _ in 0..2 {
            let mut m1 = [0u8; 32];
            let mut m2 = [0u8; 32];
            write_u32_le(&mut m1, 0, 7 << 29);
            write_f32_le(&mut m1, 4, 4.0);
            write_f32_le(&mut m1, 8, 4.0);
            write_f32_le(&mut m1, 12, 0.9);
            write_f32_le(&mut m1, 16, 40.0);
            write_f32_le(&mut m1, 20, 4.0);
            write_f32_le(&mut m1, 24, 0.9);
            write_f32_le(&mut m1, 28, 4.0);
            write_f32_le(&mut m2, 0, 40.0);
            write_f32_le(&mut m2, 4, 0.9);
            pvr.submit_ta_packet(&m1, &mut irqs);
            pvr.submit_ta_packet(&m2, &mut irqs);
        }
        pvr.submit_ta_packet(&make_eol(), &mut irqs);

        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);
        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);

        let px = |x: usize, y: usize| frame.rgba[(y * 64 + x) * 4];
        // Inside overlapping triangles (10, 10): darkened to ~128 instead of cancelling to 255!
        assert!(px(10, 10) < 150, "overlapping InclusionLast shadow cancelled: {}", px(10, 10));
        // Outside triangles (55, 55): remains full white 255.
        assert!(px(55, 55) > 240, "outside pixel unexpectedly darkened: {}", px(55, 55));
    }

    #[test]
    fn zero_fb_clip_with_programmed_tile_clip_and_nonzero_min_clip_writeback() {
        let mut pvr = Pvr::new(Box::new(SoftwarePvrBackend::new()));
        let mut irqs = MockIrq::default();

        let fb_addr = 0x0010_0000u32;
        pvr.write_reg(reg_offset::TA_GLOB_TILE_CLIP, (1 << 16) | 1, &mut irqs); // 64x64
        pvr.write_reg(reg_offset::FB_W_CTRL, 6, &mut irqs); // ARGB8888
        pvr.write_reg(reg_offset::FB_W_LINESTRIDE, (64 * 4) / 8, &mut irqs);
        pvr.write_reg(reg_offset::FB_W_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SOF1, fb_addr, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_CTRL, 0x0000_000D, &mut irqs);
        pvr.write_reg(reg_offset::FB_R_SIZE, (1 << 20) | (63 << 10) | 63, &mut irqs);
        pvr.write_reg(reg_offset::VO_BORDER_COL, 0x00FF_0000, &mut irqs);

        // Explicit FB_X_CLIP = 0, FB_Y_CLIP = 0 with TA_GLOB_TILE_CLIP programmed must
        // NOT expand to full screen (0..63, 0..63).
        pvr.write_reg(reg_offset::FB_X_CLIP, 0, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, 0, &mut irqs);
        pvr.scene.populate_render_state(&pvr.pvr_regs(), &pvr.vram);
        assert_eq!(resolve_render_bounds(&pvr.scene, None), (0, 0, 0, 0, 64, 64));

        // Non-zero (min_x, min_y) scissor (20..=30, 16..=24) must write to (20..=30, 16..=24)
        // in VRAM rather than shifting to (0, 0).
        pvr.write_reg(reg_offset::FB_X_CLIP, (30 << 16) | 20, &mut irqs);
        pvr.write_reg(reg_offset::FB_Y_CLIP, (24 << 16) | 16, &mut irqs);
        pvr.write_reg(reg_offset::TA_LIST_INIT, 0x8000_0000, &mut irqs);
        pvr.write_reg(reg_offset::STARTRENDER, 1, &mut irqs);

        let mut frame = PvrFrame::default();
        pvr.read_display_rgba(&mut frame);
        let px = |x: usize, y: usize| {
            let o = (y * 64 + x) * 4;
            [frame.rgba[o], frame.rgba[o + 1], frame.rgba[o + 2]]
        };
        assert_eq!(px(0, 0), [0, 0, 0], "top-left outside clip must stay untouched");
        assert_eq!(px(25, 20), [255, 0, 0], "center inside clip must receive red background");
    }
}
