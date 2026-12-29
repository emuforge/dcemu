//! PowerVR2 CLX2 register file (`0x005F_8000..=0x005F_9FFF`), typed field
//! decoders, and 128-entry logarithmic Fog Table evaluation.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/pvr.html`, `video.html`),
//! KallistiOS (Modified BSD) `dc/pvr.h` register definitions, and
//! `dreamcast.wiki` (facts only).

use forge_state::{StateIo, Stateful};

/// PowerVR2 hardware chip ID (`PVR_ID`, `0x005F_8000`).
pub const PVR_CHIP_ID: u32 = 0x17FD_11DB;
/// PowerVR2 hardware revision (`PVR_REVISION`, `0x005F_8004`).
pub const PVR_REVISION: u32 = 0x0000_0011;

/// PowerVR2 register byte offsets relative to `0x005F_8000`.
pub mod reg_offset {
    /// Device ID (R, `0x17FD_11DB`).
    pub const ID: u32 = 0x000;
    /// Chip revision (R, `0x0000_0011`).
    pub const REVISION: u32 = 0x004;
    /// Soft reset (bit 0: TA, bit 1: Core/ISP/TSP, bit 2: SDRAM).
    pub const SOFTRESET: u32 = 0x008;
    /// Trigger 3D render pass (W).
    pub const STARTRENDER: u32 = 0x014;
    /// Hardware test select.
    pub const TEST_SELECT: u32 = 0x018;
    /// Base address of ISP/TSP vertex parameters in 64-bit VRAM.
    pub const PARAM_BASE: u32 = 0x020;
    /// Base address of Region Array in 64-bit VRAM.
    pub const REGION_BASE: u32 = 0x02C;
    /// Span sort configuration (bit 0: span sort enable).
    pub const SPAN_SORT_CFG: u32 = 0x030;
    /// Video output border color (`0x00RRGGBB`, bit 24: chroma).
    pub const VO_BORDER_COL: u32 = 0x040;
    /// Display framebuffer read control.
    pub const FB_R_CTRL: u32 = 0x044;
    /// Render target framebuffer write control.
    pub const FB_W_CTRL: u32 = 0x048;
    /// Render target stride in 8-byte (64-bit) units.
    pub const FB_W_LINESTRIDE: u32 = 0x04C;
    /// Display framebuffer field 1 start address in 32-bit VRAM.
    pub const FB_R_SOF1: u32 = 0x050;
    /// Display framebuffer field 2 start address in 32-bit VRAM.
    pub const FB_R_SOF2: u32 = 0x054;
    /// Display framebuffer size (`[9:0]` width_words-1, `[19:10]` height-1, `[29:20]` modulus).
    pub const FB_R_SIZE: u32 = 0x05C;
    /// Render target field 1 start address in 32-bit VRAM.
    pub const FB_W_SOF1: u32 = 0x060;
    /// Render target field 2 start address in 32-bit VRAM.
    pub const FB_W_SOF2: u32 = 0x064;
    /// Render X clip (`[10:0]` min_x, `[26:16]` max_x inclusive).
    pub const FB_X_CLIP: u32 = 0x068;
    /// Render Y clip (`[9:0]` min_y, `[25:16]` max_y inclusive).
    pub const FB_Y_CLIP: u32 = 0x06C;
    /// Shadow volume intensity scale (bit 8: simple shadow enable, `[7:0]` scale/256).
    pub const FPU_SHAD_SCALE: u32 = 0x074;
    /// Minimum triangle area culling threshold (`f32`).
    pub const FPU_CULL_VAL: u32 = 0x078;
    /// FPU/Region Array parameter configuration.
    pub const FPU_PARAM_CFG: u32 = 0x07C;
    /// Texel/pixel half-offset control.
    pub const HALF_OFFSET: u32 = 0x080;
    /// Perpendicular triangle threshold (`f32`).
    pub const FPU_PERP_VAL: u32 = 0x084;
    /// Background plane depth (`1/W`, `f32`).
    pub const ISP_BACKGND_D: u32 = 0x088;
    /// Background plane ISP parameter tag in 64-bit VRAM.
    pub const ISP_BACKGND_T: u32 = 0x08C;
    /// ISP feed / presort mode configuration.
    pub const ISP_FEED_CFG: u32 = 0x098;
    /// SDRAM refresh timing.
    pub const SDRAM_REFRESH: u32 = 0x0A0;
    /// SDRAM arbiter configuration.
    pub const SDRAM_ARB_CFG: u32 = 0x0A4;
    /// SDRAM configuration.
    pub const SDRAM_CFG: u32 = 0x0A8;
    /// Lookup-table fog RGB color (`0x00RRGGBB`).
    pub const FOG_COL_RAM: u32 = 0x0B0;
    /// Per-vertex fog RGB color (`0x00RRGGBB`).
    pub const FOG_COL_VERT: u32 = 0x0B4;
    /// Fog density scale (`[15:8]` mantissa/128, `[7:0]` signed exponent).
    pub const FOG_DENSITY: u32 = 0x0B8;
    /// Color clamp maximum ARGB8888.
    pub const FOG_CLAMP_MAX: u32 = 0x0BC;
    /// Color clamp minimum ARGB8888.
    pub const FOG_CLAMP_MIN: u32 = 0x0C0;
    /// Light gun / external trigger position latch (R).
    pub const SPG_TRIGGER_POS: u32 = 0x0C4;
    /// SPG HBlank interrupt configuration.
    pub const SPG_HBLANK_INT: u32 = 0x0C8;
    /// SPG VBlank-in and VBlank-out interrupt lines.
    pub const SPG_VBLANK_INT: u32 = 0x0CC;
    /// SPG sync/interlace/NTSC/PAL control.
    pub const SPG_CONTROL: u32 = 0x0D0;
    /// SPG horizontal blank start/end.
    pub const SPG_HBLANK: u32 = 0x0D4;
    /// SPG total clocks/line and lines/frame minus 1.
    pub const SPG_LOAD: u32 = 0x0D8;
    /// SPG vertical blank start/end.
    pub const SPG_VBLANK: u32 = 0x0DC;
    /// SPG sync pulse widths.
    pub const SPG_WIDTH: u32 = 0x0E0;
    /// Non-twiddled texture stride (`[4:0] * 32` px) and endianness control.
    pub const TEXT_CONTROL: u32 = 0x0E4;
    /// Video output sync polarity, blanking, and pixel doubling control.
    pub const VO_CONTROL: u32 = 0x0E8;
    /// Active display horizontal start.
    pub const VO_STARTX: u32 = 0x0EC;
    /// Active display vertical start (field 1 & field 2).
    pub const VO_STARTY: u32 = 0x0F0;
    /// Display vertical/horizontal scaler and interlace mode.
    pub const SCALER_CTL: u32 = 0x0F4;
    /// Palette RAM pixel format (`0`=ARGB1555, `1`=RGB565, `2`=ARGB4444, `3`=ARGB8888).
    pub const PAL_RAM_CTRL: u32 = 0x108;
    /// SPG status (R: scanline, field, blank, hsync, vsync).
    pub const SPG_STATUS: u32 = 0x10C;
    /// Framebuffer burst configuration.
    pub const FB_BURSTCTRL: u32 = 0x110;
    /// Current display framebuffer scanout address (R).
    pub const FB_C_SOF: u32 = 0x114;
    /// Y-filter coefficients.
    pub const Y_COEFF: u32 = 0x118;
    /// Punch-through alpha test reference threshold (`[7:0]`).
    pub const PT_ALPHA_REF: u32 = 0x11C;
    /// TA Object List Pointer Buffer start address in 64-bit VRAM.
    pub const TA_OL_BASE: u32 = 0x124;
    /// TA ISP/TSP parameter buffer start address in 64-bit VRAM.
    pub const TA_ISP_BASE: u32 = 0x128;
    /// TA Object List buffer limit address.
    pub const TA_OL_LIMIT: u32 = 0x12C;
    /// TA ISP/TSP buffer limit address.
    pub const TA_ISP_LIMIT: u32 = 0x130;
    /// TA current next free OPB address (R).
    pub const TA_NEXT_OPB: u32 = 0x134;
    /// TA current ISP/TSP write pointer (R).
    pub const TA_ITP_CURRENT: u32 = 0x138;
    /// TA global tile clip (`[5:0]` tiles_x - 1, `[19:16]` tiles_y - 1).
    pub const TA_GLOB_TILE_CLIP: u32 = 0x13C;
    /// TA OPB allocation sizes per list and allocation direction.
    pub const TA_ALLOC_CTRL: u32 = 0x140;
    /// TA list initialization trigger (W: bit 31 = 1).
    pub const TA_LIST_INIT: u32 = 0x144;
    /// TA YUV converter output base address in 64-bit VRAM.
    pub const TA_YUV_TEX_BASE: u32 = 0x148;
    /// TA YUV converter control (macroblocks X/Y, format, single/multi).
    pub const TA_YUV_TEX_CTRL: u32 = 0x14C;
    /// TA YUV converter completed macroblock counter (R).
    pub const TA_YUV_TEX_CNT: u32 = 0x150;
    /// TA list continuation trigger (W: bit 31 = 1).
    pub const TA_LIST_CONT: u32 = 0x160;
    /// TA initial next-OPB pointer for `TA_LIST_CONT`.
    pub const TA_NEXT_OPB_INIT: u32 = 0x164;
    /// Start offset of the 128-entry Fog Table (`0x005F_8200`).
    pub const FOG_TABLE_START: u32 = 0x200;
    /// Inclusive end offset of the 128-entry Fog Table (`0x005F_83FF`).
    pub const FOG_TABLE_END: u32 = 0x3FF;
}

/// Display framebuffer read pixel depth (`FB_R_CTRL[3:2]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FbReadDepth {
    /// 16-bit `0555 RGB` (`xRGB1555`).
    Rgb0555 = 0,
    /// 16-bit `565 RGB` (`RGB565`).
    #[default]
    Rgb565 = 1,
    /// 24-bit packed `888 RGB` (BGR byte order).
    Rgb888 = 2,
    /// 32-bit `0888 RGB` (`xRGB8888`).
    Rgb0888 = 3,
}

impl FbReadDepth {
    /// Decodes a 2-bit `FB_R_CTRL.fb_depth` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Rgb0555,
            1 => Self::Rgb565,
            2 => Self::Rgb888,
            _ => Self::Rgb0888,
        }
    }

    /// Bytes per pixel in 32-bit VRAM for this display format.
    #[inline]
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb0555 | Self::Rgb565 => 2,
            Self::Rgb888 => 3,
            Self::Rgb0888 => 4,
        }
    }
}

/// Decoded `FB_R_CTRL` (`0x005F_8044`) display read control register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbReadCtrl {
    /// Display output enable (`bit 0`). When false, display outputs border color.
    pub enable: bool,
    /// Scanline doubling (`bit 1`).
    pub line_double: bool,
    /// Display pixel format (`bits [3:2]`).
    pub depth: FbReadDepth,
    /// Low-bit channel concatenation value for 16-bit modes (`bits [6:4]`).
    pub concat: u8,
    /// Video clock divider (`bit 23`: false = 13.5 MHz, true = 27 MHz VGA).
    pub vclk_div: bool,
}

impl FbReadCtrl {
    /// Decodes `FB_R_CTRL` from its raw 32-bit register value.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            enable: (raw & 1) != 0,
            line_double: (raw & (1 << 1)) != 0,
            depth: FbReadDepth::from_bits(raw >> 2),
            concat: ((raw >> 4) & 7) as u8,
            vclk_div: (raw & (1 << 23)) != 0,
        }
    }
}

/// Render target framebuffer write pack mode (`FB_W_CTRL[2:0]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FbWriteFormat {
    /// 16-bit `0555 KRGB` (MSB set from `k_val[7]`).
    Krgb0555 = 0,
    /// 16-bit `565 RGB`.
    #[default]
    Rgb565 = 1,
    /// 16-bit `4444 ARGB`.
    Argb4444 = 2,
    /// 16-bit `1555 ARGB` (alpha bit thresholded against `alpha_threshold`).
    Argb1555 = 3,
    /// 24-bit packed `888 RGB` (BGR byte order).
    Rgb888 = 4,
    /// 32-bit `0888 KRGB` (alpha byte = `k_val`).
    Krgb0888 = 5,
    /// 32-bit `8888 ARGB`.
    Argb8888 = 6,
}

impl FbWriteFormat {
    /// Decodes a 3-bit `FB_W_CTRL.fb_packmode` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => Self::Krgb0555,
            1 => Self::Rgb565,
            2 => Self::Argb4444,
            3 => Self::Argb1555,
            4 => Self::Rgb888,
            5 => Self::Krgb0888,
            _ => Self::Argb8888,
        }
    }

    /// Bytes per pixel written into 32-bit VRAM.
    #[inline]
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Krgb0555 | Self::Rgb565 | Self::Argb4444 | Self::Argb1555 => 2,
            Self::Rgb888 => 3,
            Self::Krgb0888 | Self::Argb8888 => 4,
        }
    }
}

/// Decoded `FB_W_CTRL` (`0x005F_8048`) render write control register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbWriteCtrl {
    /// Pixel pack format (`bits [2:0]`).
    pub pack_mode: FbWriteFormat,
    /// Enable 4x4 ordered dithering for 16-bit formats (`bit 3`).
    pub dither: bool,
    /// Constant alpha / K-value byte (`bits [15:8]`).
    pub k_val: u8,
    /// Alpha threshold for `ARGB1555` (`bits [23:16]`).
    pub alpha_threshold: u8,
}

impl FbWriteCtrl {
    /// Decodes `FB_W_CTRL` from its raw 32-bit register value.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            pack_mode: FbWriteFormat::from_bits(raw),
            dither: (raw & (1 << 3)) != 0,
            k_val: ((raw >> 8) & 0xFF) as u8,
            alpha_threshold: ((raw >> 16) & 0xFF) as u8,
        }
    }
}

/// Palette RAM entry pixel format (`PAL_RAM_CTRL[1:0]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PaletteFormat {
    /// 16-bit `ARGB1555`.
    #[default]
    Argb1555 = 0,
    /// 16-bit `RGB565`.
    Rgb565 = 1,
    /// 16-bit `ARGB4444`.
    Argb4444 = 2,
    /// 32-bit `ARGB8888`.
    Argb8888 = 3,
}

impl PaletteFormat {
    /// Decodes `PAL_RAM_CTRL[1:0]`.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        match raw & 3 {
            0 => Self::Argb1555,
            1 => Self::Rgb565,
            2 => Self::Argb4444,
            _ => Self::Argb8888,
        }
    }
}

/// Decoded `TA_YUV_TEX_CTRL` (`0x005F_814C`) register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct YuvTexCtrl {
    /// Number of 16x16 macroblocks horizontally (`(u_size & 0x3F) + 1`).
    pub mb_x: u32,
    /// Number of 16x16 macroblocks vertically (`(v_size & 0x3F) + 1`).
    pub mb_y: u32,
    /// `false` = YUV420 (384 bytes/MB), `true` = YUV422 (512 bytes/MB).
    pub is_yuv422_input: bool,
    /// `false` = single linear texture, `true` = multiple 16x16 textures.
    pub multi_tex: bool,
}

impl YuvTexCtrl {
    /// Decodes `TA_YUV_TEX_CTRL` from its raw 32-bit register value.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            mb_x: (raw & 0x3F) + 1,
            mb_y: ((raw >> 8) & 0x3F) + 1,
            is_yuv422_input: (raw & (1 << 16)) != 0,
            multi_tex: (raw & (1 << 24)) != 0,
        }
    }

    /// Bytes consumed from the YUV FIFO per 16x16 macroblock (`384` or `512`).
    #[inline]
    #[must_use]
    pub const fn bytes_per_macroblock(self) -> usize {
        if self.is_yuv422_input { 512 } else { 384 }
    }

    /// Total number of macroblocks in one transfer (`mb_x * mb_y`).
    #[inline]
    #[must_use]
    pub const fn total_macroblocks(self) -> u32 {
        self.mb_x * self.mb_y
    }
}

/// Complete snapshot of PowerVR2 core registers (`0x005F_8000..=0x005F_81FF`)
/// and the 128-entry Fog Table (`0x005F_8200..=0x005F_83FF`).
#[derive(Clone, Debug)]
pub struct PvrRegs {
    /// Core and TA registers (`0x005F_8000..=0x005F_81FF`, 128 x `u32`).
    pub core: [u32; 128],
    /// 128-entry logarithmic Fog Table (`0x005F_8200..=0x005F_83FF`).
    pub fog_table: [u32; 128],
}

impl Default for PvrRegs {
    fn default() -> Self {
        let mut regs = Self { core: [0; 128], fog_table: [0; 128] };
        regs.reset();
        regs
    }
}

impl PvrRegs {
    /// Resets all core registers and fog table entries to power-on defaults.
    pub fn reset(&mut self) {
        self.core.fill(0);
        self.fog_table.fill(0);
        self.set(reg_offset::ID, PVR_CHIP_ID);
        self.set(reg_offset::REVISION, PVR_REVISION);
        self.set(reg_offset::FOG_CLAMP_MAX, 0xFFFF_FFFF);
        self.set(reg_offset::FOG_CLAMP_MIN, 0x0000_0000);
        // Default VGA 480p SPG geometry: 858 clocks/line, 525 lines/frame.
        self.set(reg_offset::SPG_LOAD, (524 << 16) | 857);
        self.set(reg_offset::SPG_VBLANK_INT, 480);
        self.set(reg_offset::SPG_VBLANK, (524 << 16) | 480);
        self.set(reg_offset::SCALER_CTL, 0x0400);
        // Dreamcast BIOS initializes PT_ALPHA_REF to 0xFF (discard alpha < 255 in punch-through).
        self.set(reg_offset::PT_ALPHA_REF, 0x0000_00FF);
    }

    /// Reads a raw core register by byte offset (`0x000..=0x1FC`).
    #[inline]
    #[must_use]
    pub fn get(&self, offset: u32) -> u32 {
        let idx = (offset as usize) >> 2;
        self.core.get(idx).copied().unwrap_or(0)
    }

    /// Writes a raw core register by byte offset (`0x000..=0x1FC`).
    #[inline]
    pub fn set(&mut self, offset: u32, val: u32) {
        let idx = (offset as usize) >> 2;
        if let Some(slot) = self.core.get_mut(idx) {
            *slot = val;
        }
    }

    /// Decodes `FB_R_CTRL`.
    #[inline]
    #[must_use]
    pub fn fb_r_ctrl(&self) -> FbReadCtrl {
        FbReadCtrl::from_raw(self.get(reg_offset::FB_R_CTRL))
    }

    /// Decodes `FB_W_CTRL`.
    #[inline]
    #[must_use]
    pub fn fb_w_ctrl(&self) -> FbWriteCtrl {
        FbWriteCtrl::from_raw(self.get(reg_offset::FB_W_CTRL))
    }

    /// Returns `FB_W_LINESTRIDE` converted to bytes (`(reg & 0x1FF) * 8`).
    #[inline]
    #[must_use]
    pub fn fb_w_linestride_bytes(&self) -> usize {
        ((self.get(reg_offset::FB_W_LINESTRIDE) & 0x1FF) as usize) * 8
    }

    /// Returns `(width_in_32bit_words, height_lines, modulus_words)` from `FB_R_SIZE`.
    #[inline]
    #[must_use]
    pub fn fb_r_size(&self) -> (u32, u32, u32) {
        let raw = self.get(reg_offset::FB_R_SIZE);
        let width_words = (raw & 0x3FF) + 1;
        let height = ((raw >> 10) & 0x3FF) + 1;
        let modulus = (raw >> 20) & 0x3FF;
        (width_words, height, modulus)
    }

    /// Returns `FB_R_SOF1` masked to the 8 MiB 32-bit VRAM address space.
    #[inline]
    #[must_use]
    pub fn fb_r_sof1(&self) -> u32 {
        self.get(reg_offset::FB_R_SOF1) & 0x007F_FFFC
    }

    /// Returns `FB_R_SOF2` masked to the 8 MiB 32-bit VRAM address space.
    #[inline]
    #[must_use]
    pub fn fb_r_sof2(&self) -> u32 {
        self.get(reg_offset::FB_R_SOF2) & 0x007F_FFFC
    }

    /// Returns `FB_W_SOF1` masked to the 8 MiB 32-bit VRAM address space.
    #[inline]
    #[must_use]
    pub fn fb_w_sof1(&self) -> u32 {
        self.get(reg_offset::FB_W_SOF1) & 0x007F_FFFC
    }

    /// Returns `FB_W_SOF2` masked to the 8 MiB 32-bit VRAM address space.
    #[inline]
    #[must_use]
    pub fn fb_w_sof2(&self) -> u32 {
        self.get(reg_offset::FB_W_SOF2) & 0x007F_FFFC
    }

    /// Returns `true` when `FB_W_SOF1` bit 24 (`0x0100_0000`) is set, routing
    /// `STARTRENDER` writeback through the 64-bit interleaved VRAM texture path
    /// (used for Render-To-Texture passes such as Rez).
    #[inline]
    #[must_use]
    pub fn fb_w_is_64bit(&self) -> bool {
        (self.get(reg_offset::FB_W_SOF1) & 0x0100_0000) != 0
    }

    /// Returns inclusive `(min_x, max_x)` from `FB_X_CLIP`.
    #[inline]
    #[must_use]
    pub fn fb_x_clip(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::FB_X_CLIP);
        (raw & 0x7FF, (raw >> 16) & 0x7FF)
    }

    /// Returns inclusive `(min_y, max_y)` from `FB_Y_CLIP`.
    #[inline]
    #[must_use]
    pub fn fb_y_clip(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::FB_Y_CLIP);
        (raw & 0x3FF, (raw >> 16) & 0x3FF)
    }

    /// Returns `TA_GLOB_TILE_CLIP` as `(tile_count_x, tile_count_y)`.
    #[inline]
    #[must_use]
    pub fn ta_glob_tile_clip(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::TA_GLOB_TILE_CLIP);
        ((raw & 0x3F) + 1, ((raw >> 16) & 0x0F) + 1)
    }

    /// Returns whether `TA_GLOB_TILE_CLIP` has been programmed (non-zero).
    #[inline]
    #[must_use]
    pub fn ta_glob_tile_clip_programmed(&self) -> bool {
        self.get(reg_offset::TA_GLOB_TILE_CLIP) != 0
    }

    /// Returns `VO_BORDER_COL` as opaque RGBA8888 `[r, g, b, 255]`.
    #[inline]
    #[must_use]
    pub fn vo_border_rgba(&self) -> [u8; 4] {
        let raw = self.get(reg_offset::VO_BORDER_COL);
        [((raw >> 16) & 0xFF) as u8, ((raw >> 8) & 0xFF) as u8, (raw & 0xFF) as u8, 255]
    }

    /// Returns `VO_BORDER_COL` as normalized RGBA `[r, g, b, 1.0]`.
    #[inline]
    #[must_use]
    pub fn vo_border_rgba_f32(&self) -> [f32; 4] {
        let [r, g, b, _] = self.vo_border_rgba();
        [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, 1.0]
    }

    /// Returns `PARAM_BASE` masked to 8 MiB 64-bit VRAM.
    #[inline]
    #[must_use]
    pub fn param_base(&self) -> u32 {
        self.get(reg_offset::PARAM_BASE) & 0x007F_FFFF
    }

    /// Returns `REGION_BASE` masked to 8 MiB 64-bit VRAM.
    #[inline]
    #[must_use]
    pub fn region_base(&self) -> u32 {
        self.get(reg_offset::REGION_BASE) & 0x007F_FFFF
    }

    /// Returns `ISP_BACKGND_D` decoded as an IEEE-754 `f32` (`1/W`).
    ///
    /// On PowerVR2 CLX2 hardware, `ISP_BACKGND_D` (`0x005F_8088`) only stores
    /// the upper 28 bits (`[31:4]`) of the IEEE-754 float; bits `[3:0]` are
    /// hardwired to zero. WinCE DirectDraw FMV blits rely on this truncation
    /// (writing `1.0e-6f` = `0x358637BD` to both `ISP_BACKGND_D` and quad
    /// vertices with `DepthMode::Greater`, passing because `0x358637BD > 0x358637B0`).
    #[inline]
    #[must_use]
    pub fn isp_backgnd_d(&self) -> f32 {
        let d = f32::from_bits(self.get(reg_offset::ISP_BACKGND_D) & 0xFFFF_FFF0);
        if d.is_finite() { d } else { 0.0 }
    }

    /// Returns `ISP_BACKGND_T` raw value.
    #[inline]
    #[must_use]
    pub fn isp_backgnd_t(&self) -> u32 {
        self.get(reg_offset::ISP_BACKGND_T)
    }

    /// Returns `(simple_shadow_enable, shadow_scale_factor)` from `FPU_SHAD_SCALE`.
    #[inline]
    #[must_use]
    pub fn fpu_shad_scale(&self) -> (bool, f32) {
        let raw = self.get(reg_offset::FPU_SHAD_SCALE);
        let enable = (raw & (1 << 8)) != 0;
        let scale = (raw & 0xFF) as f32 / 256.0;
        (enable, scale)
    }

    /// Returns `FPU_CULL_VAL` decoded as an IEEE-754 `f32`.
    #[inline]
    #[must_use]
    pub fn fpu_cull_val(&self) -> f32 {
        let v = f32::from_bits(self.get(reg_offset::FPU_CULL_VAL));
        if v.is_finite() && v > 0.0 { v } else { 0.0 }
    }

    /// Returns whether hardware translucent autosort is enabled.
    ///
    /// On PowerVR2, autosort is enabled unless `ISP_FEED_CFG` bit 0 (`presort`)
    /// is set or `SPAN_SORT_CFG` explicitly disables span sorting.
    #[inline]
    #[must_use]
    pub fn autosort_enabled(&self) -> bool {
        let feed_presort = (self.get(reg_offset::ISP_FEED_CFG) & 1) != 0;
        let span_sort = (self.get(reg_offset::SPAN_SORT_CFG) & 1) != 0;
        !feed_presort || span_sort
    }

    /// Returns `PT_ALPHA_REF` (`0..=255`).
    #[inline]
    #[must_use]
    pub fn pt_alpha_ref(&self) -> u8 {
        (self.get(reg_offset::PT_ALPHA_REF) & 0xFF) as u8
    }

    /// Returns `PAL_RAM_CTRL` decoded as [`PaletteFormat`].
    #[inline]
    #[must_use]
    pub fn palette_format(&self) -> PaletteFormat {
        PaletteFormat::from_raw(self.get(reg_offset::PAL_RAM_CTRL))
    }

    /// Returns non-twiddled texture stride in pixels (`(TEXT_CONTROL & 0x1F) * 32`).
    #[inline]
    #[must_use]
    pub fn text_stride_pixels(&self) -> u32 {
        (self.get(reg_offset::TEXT_CONTROL) & 0x1F) * 32
    }

    /// Returns `FOG_COL_RAM` as normalized RGB `[r, g, b]`.
    #[inline]
    #[must_use]
    pub fn fog_col_ram_rgb(&self) -> [f32; 3] {
        let raw = self.get(reg_offset::FOG_COL_RAM);
        [
            ((raw >> 16) & 0xFF) as f32 / 255.0,
            ((raw >> 8) & 0xFF) as f32 / 255.0,
            (raw & 0xFF) as f32 / 255.0,
        ]
    }

    /// Returns `FOG_COL_VERT` as normalized RGB `[r, g, b]`.
    #[inline]
    #[must_use]
    pub fn fog_col_vert_rgb(&self) -> [f32; 3] {
        let raw = self.get(reg_offset::FOG_COL_VERT);
        [
            ((raw >> 16) & 0xFF) as f32 / 255.0,
            ((raw >> 8) & 0xFF) as f32 / 255.0,
            (raw & 0xFF) as f32 / 255.0,
        ]
    }

    /// Returns `FOG_DENSITY` scale factor `(mantissa / 128.0) * 2^exp`.
    #[inline]
    #[must_use]
    pub fn fog_density_scale(&self) -> f32 {
        let raw = self.get(reg_offset::FOG_DENSITY);
        let mantissa = ((raw >> 8) & 0xFF) as f32 / 128.0;
        let exp = (raw & 0xFF) as i8 as i32;
        let scale = mantissa * 2.0f32.powi(exp);
        if scale.is_finite() { scale } else { 0.0 }
    }

    /// Returns `FOG_CLAMP_MIN` as normalized RGBA `[r, g, b, a]`.
    #[inline]
    #[must_use]
    pub fn fog_clamp_min_rgba(&self) -> [f32; 4] {
        unpack_argb8888_f32(self.get(reg_offset::FOG_CLAMP_MIN))
    }

    /// Returns `FOG_CLAMP_MAX` as normalized RGBA `[r, g, b, a]`.
    #[inline]
    #[must_use]
    pub fn fog_clamp_max_rgba(&self) -> [f32; 4] {
        unpack_argb8888_f32(self.get(reg_offset::FOG_CLAMP_MAX))
    }

    /// Returns whether `VO_CONTROL` bit 3 (`blank_video`) is set.
    #[inline]
    #[must_use]
    pub fn vo_blank_video(&self) -> bool {
        (self.get(reg_offset::VO_CONTROL) & (1 << 3)) != 0
    }

    /// Returns whether `SPG_CONTROL` bit 4 (`interlace`) is set.
    #[inline]
    #[must_use]
    pub fn spg_interlace(&self) -> bool {
        (self.get(reg_offset::SPG_CONTROL) & (1 << 4)) != 0
    }

    /// Returns whether `SPG_CONTROL` bit 7 (`PAL`) is set.
    #[inline]
    #[must_use]
    pub fn spg_pal(&self) -> bool {
        (self.get(reg_offset::SPG_CONTROL) & (1 << 7)) != 0
    }

    /// Returns `SCALER_CTL` bit 16 (`interlace`).
    #[inline]
    #[must_use]
    pub fn scaler_interlace(&self) -> bool {
        (self.get(reg_offset::SCALER_CTL) & (1 << 16)) != 0
    }

    /// Returns `SPG_LOAD` total lines per frame (`((raw >> 16) & 0x3FF) + 1`).
    #[inline]
    #[must_use]
    pub fn spg_total_lines(&self) -> u32 {
        let vcount = (self.get(reg_offset::SPG_LOAD) >> 16) & 0x3FF;
        if vcount == 0 { 525 } else { vcount + 1 }
    }

    /// Returns `(vblank_in_line, vblank_out_line)` from `SPG_VBLANK_INT`.
    #[inline]
    #[must_use]
    pub fn spg_vblank_int_lines(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::SPG_VBLANK_INT);
        if raw == 0 { (480, 0) } else { (raw & 0x3FF, (raw >> 16) & 0x3FF) }
    }

    /// Returns `(vstart, vbend)` from `SPG_VBLANK`.
    #[inline]
    #[must_use]
    pub fn spg_vblank_range(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::SPG_VBLANK);
        (raw & 0x3FF, (raw >> 16) & 0x3FF)
    }

    /// Returns `(line_comp_val, mode)` from `SPG_HBLANK_INT`.
    #[inline]
    #[must_use]
    pub fn spg_hblank_int(&self) -> (u32, u32) {
        let raw = self.get(reg_offset::SPG_HBLANK_INT);
        (raw & 0x3FF, (raw >> 12) & 3)
    }

    /// Decodes `TA_YUV_TEX_CTRL`.
    #[inline]
    #[must_use]
    pub fn yuv_tex_ctrl(&self) -> YuvTexCtrl {
        YuvTexCtrl::from_raw(self.get(reg_offset::TA_YUV_TEX_CTRL))
    }

    /// Returns `TA_YUV_TEX_BASE` masked to 8 MiB 64-bit VRAM (8-byte aligned).
    #[inline]
    #[must_use]
    pub fn yuv_tex_base(&self) -> u32 {
        self.get(reg_offset::TA_YUV_TEX_BASE) & 0x007F_FFF8
    }

    /// Evaluates the 128-entry logarithmic PowerVR2 Fog Table for pixel depth
    /// `inv_w` (`1/W`), returning a fog blend factor in `0.0..=1.0`.
    #[must_use]
    pub fn fog_table_lookup(&self, inv_w: f32) -> f32 {
        fog_table_lookup_raw(&self.fog_table, self.fog_density_scale(), inv_w)
    }
}

impl Stateful for PvrRegs {
    fn state(&mut self, io: &mut StateIo) {
        for r in &mut self.core {
            r.state(io);
        }
        for f in &mut self.fog_table {
            f.state(io);
        }
    }
}

/// Evaluates the 128-entry PowerVR2 logarithmic Fog Table using `density_scale`
/// and pixel `inv_w` (`1/W`).
///
/// `val = clamp(inv_w * density_scale, 1.0, 256.0)` is mapped logarithmically into
/// 8 octaves (`2^0..2^7`) x 16 sub-intervals = 128 entries:
/// - Entry `0` corresponds to `val <= 1.0` (farthest distance).
/// - Entry `127` corresponds to `val >= 256.0` (nearest distance).
///
/// Each entry packs `[15:8]` = upper bound (`tbl[idx]`) and `[7:0]` = lower
/// bound (`tbl[idx + 1]`).
#[inline]
#[must_use]
pub fn fog_table_lookup_raw(fog_table: &[u32; 128], density_scale: f32, inv_w: f32) -> f32 {
    let scaled = inv_w * density_scale;
    if !scaled.is_finite() || scaled <= 1.0 {
        let upper = ((fog_table[0] >> 8) & 0xFF) as f32;
        return upper / 255.0;
    }
    if scaled >= 256.0 {
        let lower = (fog_table[127] & 0xFF) as f32;
        return lower / 255.0;
    }
    let bits = scaled.to_bits();
    let exp = ((bits >> 23) & 0xFF).saturating_sub(127).min(7);
    let mant_hi = (bits >> 19) & 0xF;
    let frac = ((bits >> 11) & 0xFF) as f32 / 256.0;
    let idx = ((exp << 4) | mant_hi) as usize;
    let entry = fog_table[idx.min(127)];
    let upper = ((entry >> 8) & 0xFF) as f32;
    let lower = (entry & 0xFF) as f32;
    (upper * (1.0 - frac) + lower * frac) / 255.0
}

/// Unpacks a packed 32-bit `ARGB8888` color into normalized `[r, g, b, a]` floats.
#[inline]
#[must_use]
pub fn unpack_argb8888_f32(c: u32) -> [f32; 4] {
    [
        ((c >> 16) & 0xFF) as f32 / 255.0,
        ((c >> 8) & 0xFF) as f32 / 255.0,
        (c & 0xFF) as f32 / 255.0,
        ((c >> 24) & 0xFF) as f32 / 255.0,
    ]
}
