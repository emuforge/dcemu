//! PowerVR2 Tile Accelerator YUV420/YUV422 hardware macroblock converter
//! (`0x1080_0000`, `TA_YUV_TEX_BASE`, `TA_YUV_TEX_CTRL`, `TA_YUV_TEX_CNT`).
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/pvr.html`), KallistiOS (Modified BSD)
//! `dc/pvr.h`, and `dreamcast.wiki` (facts only).

use dc_bus::map::VRAM_SIZE;
use forge_state::{StateIo, Stateful};

use crate::regs::YuvTexCtrl;
use crate::vram::{VramDirtyTracker, vram_write_u32_64};

/// Precomputed 16.16 fixed-point BT.601 chroma-to-RGB offset tables (`(c - 128) * coeff * 65536`).
const fn make_chroma_table(scale: i32) -> [i32; 256] {
    let mut t = [0i32; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = (i as i32 - 128) * scale;
        i += 1;
    }
    t
}

/// Fixed-point `1.370_705 * 65536` (`V -> R`) table.
pub const YUV_VR: [i32; 256] = make_chroma_table(89_831);
/// Fixed-point `-0.698_001 * 65536` (`V -> G`) table.
pub const YUV_VG: [i32; 256] = make_chroma_table(-45_744);
/// Fixed-point `-0.337_633 * 65536` (`U -> G`) table.
pub const YUV_UG: [i32; 256] = make_chroma_table(-22_127);
/// Fixed-point `1.732_446 * 65536` (`U -> B`) table.
pub const YUV_UB: [i32; 256] = make_chroma_table(113_538);

/// Converts one ITU-R BT.601 YUV pixel (`Y`, `U`, `V` in `0..=255`, chroma
/// centered at 128) to clamped RGB888 `[r, g, b]` using 16.16 fixed-point LUTs.
#[inline(always)]
#[must_use]
pub const fn yuv_to_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let ys = ((y as i32) << 16) + 32_768;
    let r = (ys + YUV_VR[v as usize]) >> 16;
    let g = (ys + YUV_VG[v as usize] + YUV_UG[u as usize]) >> 16;
    let b = (ys + YUV_UB[u as usize]) >> 16;
    [clamp_u8(r), clamp_u8(g), clamp_u8(b)]
}

/// Converts a shared-chroma YUV422 pixel pair `(y0, y1, u, v)` directly into
/// 8 RGBA8888 bytes `[r0, g0, b0, 255, r1, g1, b1, 255]`.
#[inline(always)]
#[must_use]
pub const fn yuv_to_rgba_pair(y0: u8, y1: u8, u: u8, v: u8) -> [u8; 8] {
    let dr = YUV_VR[v as usize];
    let dg = YUV_VG[v as usize] + YUV_UG[u as usize];
    let db = YUV_UB[u as usize];
    let y0s = ((y0 as i32) << 16) + 32_768;
    let y1s = ((y1 as i32) << 16) + 32_768;
    [
        clamp_u8((y0s + dr) >> 16),
        clamp_u8((y0s + dg) >> 16),
        clamp_u8((y0s + db) >> 16),
        255,
        clamp_u8((y1s + dr) >> 16),
        clamp_u8((y1s + dg) >> 16),
        clamp_u8((y1s + db) >> 16),
        255,
    ]
}

#[inline(always)]
const fn clamp_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

/// Hardware TA YUV420 / YUV422 -> YUV422 macroblock streaming converter.
///
/// Accepts 32-byte FIFO bursts written to `0x1080_0000..=0x10FF_FFFF`,
/// accumulates 384 bytes (YUV420) or 512 bytes (YUV422) per 16x16 macroblock,
/// writes interleaved YUV422 pixel pairs `[U, Y0, V, Y1]` into 64-bit VRAM at
/// `TA_YUV_TEX_BASE`, and reports completion once `mb_x * mb_y` macroblocks
/// have been converted so `Pvr` can raise `END_OF_TRANSFER_YUV`.
#[derive(Clone, Debug)]
pub struct YuvConverter {
    /// Staging buffer for one incoming macroblock (max 512 bytes).
    buf: [u8; 512],
    /// Number of valid bytes currently buffered in `buf`.
    buf_len: usize,
    /// Configured 64-bit VRAM destination base address (`TA_YUV_TEX_BASE`).
    base_addr_64: u32,
    /// Decoded `TA_YUV_TEX_CTRL` configuration.
    ctrl: YuvTexCtrl,
    /// Number of completed macroblocks (`TA_YUV_TEX_CNT`).
    macroblock_count: u32,
    /// Unflushed 64-bit VRAM byte range `(start64, end64)` written by macroblocks
    /// since the last [`Self::take_dirty_range_64`] call.
    dirty_range_64: Option<(u32, u32)>,
}

impl Default for YuvConverter {
    fn default() -> Self {
        Self::new()
    }
}

impl YuvConverter {
    /// Creates a fresh, idle YUV converter.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: [0; 512],
            buf_len: 0,
            base_addr_64: 0,
            ctrl: YuvTexCtrl::from_raw(0),
            macroblock_count: 0,
            dirty_range_64: None,
        }
    }

    /// Resets the YUV converter state.
    pub fn reset(&mut self) {
        self.buf.fill(0);
        self.buf_len = 0;
        self.base_addr_64 = 0;
        self.ctrl = YuvTexCtrl::from_raw(0);
        self.macroblock_count = 0;
        self.dirty_range_64 = None;
    }

    /// Configures a new YUV transfer (triggered on `TA_YUV_TEX_BASE` write).
    pub fn configure(&mut self, base_addr_64: u32, ctrl: YuvTexCtrl) {
        self.base_addr_64 = base_addr_64 & 0x007F_FFF8;
        self.ctrl = ctrl;
        self.buf_len = 0;
        self.macroblock_count = 0;
    }

    /// Updates `TA_YUV_TEX_CTRL` without resetting base address.
    pub fn set_ctrl(&mut self, ctrl: YuvTexCtrl) {
        self.ctrl = ctrl;
    }

    /// Returns the number of macroblocks converted so far (`TA_YUV_TEX_CNT`).
    #[inline]
    #[must_use]
    pub const fn macroblock_count(&self) -> u32 {
        self.macroblock_count
    }

    /// Takes and clears the unflushed 64-bit VRAM range `(start64, byte_len)`
    /// written by converted macroblocks since the previous flush.
    #[inline]
    pub fn take_dirty_range_64(&mut self) -> Option<(u32, u32)> {
        let (start64, end64) = self.dirty_range_64.take()?;
        Some((start64, end64.saturating_sub(start64)))
    }

    #[inline]
    fn record_dirty_64(&mut self, start64: u32, byte_len: u32) {
        if byte_len == 0 {
            return;
        }
        let end64 = start64.saturating_add(byte_len);
        self.dirty_range_64 = Some(match self.dirty_range_64 {
            Some((cur_start, cur_end)) => (cur_start.min(start64), cur_end.max(end64)),
            None => (start64, end64),
        });
    }

    /// Submits one 32-byte FIFO burst from `0x1080_0000`.
    ///
    /// Returns `true` when the final macroblock of the configured texture has
    /// completed and `END_OF_TRANSFER_YUV` (`ISTNRM` bit 6) should be raised.
    pub fn submit_packet(
        &mut self,
        packet: &[u8; 32],
        vram: &mut [u8],
        dirty: &mut VramDirtyTracker,
    ) -> bool {
        let mb_bytes = self.ctrl.bytes_per_macroblock();
        let copy_len = 32.min(mb_bytes.saturating_sub(self.buf_len));
        self.buf[self.buf_len..self.buf_len + copy_len].copy_from_slice(&packet[..copy_len]);
        self.buf_len += copy_len;

        if self.buf_len < mb_bytes {
            return false;
        }
        self.buf_len = 0;

        self.flush_macroblock(vram, dirty);
        self.macroblock_count = self.macroblock_count.wrapping_add(1);

        let total = self.ctrl.total_macroblocks().max(1);
        if self.macroblock_count >= total {
            self.macroblock_count = 0;
            return true;
        }
        false
    }

    /// Converts the staged 16x16 macroblock into packed YUV422 `[U, Y0, V, Y1]`
    /// words in 64-bit VRAM.
    fn flush_macroblock(&mut self, vram: &mut [u8], dirty: &mut VramDirtyTracker) {
        let mb_x = self.ctrl.mb_x.max(1);
        let mb_idx = self.macroblock_count;
        let mb_col = mb_idx % mb_x;
        let mb_row = mb_idx / mb_x;

        let (mb_base, mb_span) = if self.ctrl.is_yuv422_input {
            self.flush_yuv422_mb(mb_idx, mb_col, mb_row, mb_x, vram, dirty)
        } else {
            self.flush_yuv420_mb(mb_idx, mb_col, mb_row, mb_x, vram, dirty)
        };
        if mb_base.saturating_add(mb_span) > VRAM_SIZE as u32 {
            self.record_dirty_64(0, VRAM_SIZE as u32);
        } else {
            self.record_dirty_64(mb_base, mb_span);
        }
    }

    fn flush_yuv420_mb(
        &self,
        mb_idx: u32,
        mb_col: u32,
        mb_row: u32,
        mb_x: u32,
        vram: &mut [u8],
        dirty: &mut VramDirtyTracker,
    ) -> (u32, u32) {
        // YUV420 layout (384 bytes):
        //   0..64:   U (8x8)
        //   64..128: V (8x8)
        //   128..192: Y0 (top-left 8x8)
        //   192..256: Y1 (top-right 8x8)
        //   256..320: Y2 (bottom-left 8x8)
        //   320..384: Y3 (bottom-right 8x8)
        let u_plane = &self.buf[0..64];
        let v_plane = &self.buf[64..128];
        let y_planes = &self.buf[128..384];

        let row_stride_bytes = if self.ctrl.multi_tex { 16 * 2 } else { mb_x * 16 * 2 };
        let mb_base = if self.ctrl.multi_tex {
            self.base_addr_64.wrapping_add(mb_idx * 512)
        } else {
            self.base_addr_64
                .wrapping_add(mb_row * 16 * row_stride_bytes)
                .wrapping_add(mb_col * 16 * 2)
        };

        for y in 0..16u32 {
            let dst_row = mb_base.wrapping_add(y * row_stride_bytes);
            let uv_row = (y >> 1) as usize * 8;
            let y_quad_row = (y >> 3) as usize;
            let y_sub_row = (y & 7) as usize * 8;

            for pair in 0..8u32 {
                let x = pair * 2;
                let uv_idx = uv_row + pair as usize;
                let u = u_plane[uv_idx];
                let v = v_plane[uv_idx];

                let quad = (y_quad_row << 1) | ((x >> 3) as usize);
                let y_off = quad * 64 + y_sub_row + ((x & 7) as usize);
                let y0 = y_planes[y_off];
                let y1 = y_planes[y_off + 1];

                // Little-endian 32-bit word: p0 = (Y0 << 8) | U, p1 = (Y1 << 8) | V.
                let word = u32::from_le_bytes([u, y0, v, y1]);
                vram_write_u32_64(vram, dst_row.wrapping_add(pair * 4), word);
            }
            dirty.mark_dirty_64(dst_row, 32);
        }
        (mb_base, 15u32.saturating_mul(row_stride_bytes).saturating_add(32))
    }

    fn flush_yuv422_mb(
        &self,
        mb_idx: u32,
        mb_col: u32,
        mb_row: u32,
        mb_x: u32,
        vram: &mut [u8],
        dirty: &mut VramDirtyTracker,
    ) -> (u32, u32) {
        // YUV422 layout (512 bytes):
        //   0..128:   U (four 4x8 sub-blocks)
        //   128..256: V (four 4x8 sub-blocks)
        //   256..512: Y0..Y3 (four 8x8 sub-blocks)
        let u_plane = &self.buf[0..128];
        let v_plane = &self.buf[128..256];
        let y_planes = &self.buf[256..512];

        let row_stride_bytes = if self.ctrl.multi_tex { 16 * 2 } else { mb_x * 16 * 2 };
        let mb_base = if self.ctrl.multi_tex {
            self.base_addr_64.wrapping_add(mb_idx * 512)
        } else {
            self.base_addr_64
                .wrapping_add(mb_row * 16 * row_stride_bytes)
                .wrapping_add(mb_col * 16 * 2)
        };

        for y in 0..16u32 {
            let dst_row = mb_base.wrapping_add(y * row_stride_bytes);
            let y_quad_row = (y >> 3) as usize;
            let sub_y = (y & 7) as usize;

            for pair in 0..8u32 {
                let x = pair * 2;
                let quad = (y_quad_row << 1) | ((x >> 3) as usize);
                let uv_idx = quad * 32 + sub_y * 4 + ((pair & 3) as usize);
                let u = u_plane[uv_idx];
                let v = v_plane[uv_idx];

                let y_off = quad * 64 + sub_y * 8 + ((x & 7) as usize);
                let y0 = y_planes[y_off];
                let y1 = y_planes[y_off + 1];

                let word = u32::from_le_bytes([u, y0, v, y1]);
                vram_write_u32_64(vram, dst_row.wrapping_add(pair * 4), word);
            }
            dirty.mark_dirty_64(dst_row, 32);
        }
        (mb_base, 15u32.saturating_mul(row_stride_bytes).saturating_add(32))
    }
}

impl Stateful for YuvConverter {
    fn state(&mut self, io: &mut StateIo) {
        self.buf.state(io);
        let mut len = self.buf_len as u32;
        len.state(io);
        self.buf_len = (len as usize).min(self.buf.len());
        self.base_addr_64.state(io);
        let mut raw_ctrl = (self.ctrl.mb_x.saturating_sub(1) & 0x3F)
            | ((self.ctrl.mb_y.saturating_sub(1) & 0x3F) << 8)
            | (u32::from(self.ctrl.is_yuv422_input) << 16)
            | (u32::from(self.ctrl.multi_tex) << 24);
        raw_ctrl.state(io);
        self.ctrl = YuvTexCtrl::from_raw(raw_ctrl);
        self.macroblock_count.state(io);
        if io.loading() {
            self.dirty_range_64 = None;
        }
    }
}
