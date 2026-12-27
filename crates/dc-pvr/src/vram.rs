//! Dual-path PowerVR2 8 MiB Video RAM addressing and dirty-page tracking.
//!
//! Dreamcast VRAM is wired across two 4 MiB 32-bit SDRAM banks:
//! - **32-bit linear path (`0x0500_0000`):** sequential Bank 0 (`0..4 MiB`)
//!   followed by Bank 1 (`4..8 MiB`). Used for framebuffers (`FB_R_SOF1/2`,
//!   `FB_W_SOF1/2`) and `LMMODE == 1` TA texture transfers.
//! - **64-bit interleaved path (`0x0400_0000`):** alternates 32-bit words
//!   between Bank 0 (even words, bit 2 = 0) and Bank 1 (odd words, bit 2 = 1).
//!   Used for textures (`TCW`), TA/ISP buffers, YUV converter output, and
//!   `LMMODE == 0` TA texture transfers.
//!
//! `dc-pvr` stores the 8 MiB backing array in canonical 32-bit linear layout so
//! framebuffer writes and display scanout operate on contiguous memory, while
//! 64-bit path reads and writes translate through [`vram_64_to_32_offset`].

use dc_bus::map::VRAM_SIZE;

/// Mask wrapping any VRAM byte offset into the 8 MiB VRAM window.
pub const VRAM_MASK: u32 = (VRAM_SIZE as u32) - 1;

/// Granularity in bytes for VRAM dirty-page tracking (4 KiB).
pub const VRAM_PAGE_SHIFT: u32 = 12;
/// Size of one VRAM dirty-tracking page in bytes (4 KiB).
pub const VRAM_PAGE_SIZE: usize = 1 << VRAM_PAGE_SHIFT;
/// Total number of 4 KiB pages across 8 MiB of VRAM (2048 pages).
pub const VRAM_PAGE_COUNT: usize = VRAM_SIZE / VRAM_PAGE_SIZE;

/// Translates a 64-bit VRAM path byte offset (`0x0400_0000`) into the canonical
/// 32-bit linear VRAM byte offset (`0..8 MiB`).
///
/// Bit 2 selects the upper/lower 4 MiB bank (`bit 22`), while bits `22:3` shift
/// down by one bit and byte lanes `1:0` stay unchanged.
#[inline]
#[must_use]
pub const fn vram_64_to_32_offset(offset: u32) -> usize {
    let off = offset & VRAM_MASK;
    let bank = (off & 4) << 20;
    let rest = ((off & 0x007F_FFF8) >> 1) | (off & 3);
    (bank | rest) as usize
}

/// Translates a canonical 32-bit linear VRAM byte offset (`0x0500_0000`) back
/// into the corresponding 64-bit interleaved VRAM path byte offset (`0..8 MiB`).
#[inline]
#[must_use]
pub const fn vram_32_to_64_offset(offset: u32) -> usize {
    let off = offset & VRAM_MASK;
    let high = (off & 0x003F_FFFC) << 1;
    let bank = (off & 0x0040_0000) >> 20;
    let lane = off & 3;
    (high | bank | lane) as usize
}

/// Reads one byte from 32-bit linear VRAM.
#[inline]
#[must_use]
pub fn vram_read_u8_32(vram: &[u8], addr32: u32) -> u8 {
    let off = (addr32 & VRAM_MASK) as usize;
    vram.get(off).copied().unwrap_or(0)
}

/// Reads a little-endian `u16` from 32-bit linear VRAM.
#[inline]
#[must_use]
pub fn vram_read_u16_32(vram: &[u8], addr32: u32) -> u16 {
    let b0 = vram_read_u8_32(vram, addr32);
    let b1 = vram_read_u8_32(vram, addr32.wrapping_add(1));
    u16::from_le_bytes([b0, b1])
}

/// Reads a little-endian `u32` from 32-bit linear VRAM.
#[inline]
#[must_use]
pub fn vram_read_u32_32(vram: &[u8], addr32: u32) -> u32 {
    let off = (addr32 & VRAM_MASK) as usize;
    if off + 4 <= vram.len() {
        u32::from_le_bytes([vram[off], vram[off + 1], vram[off + 2], vram[off + 3]])
    } else {
        let b0 = vram_read_u8_32(vram, addr32);
        let b1 = vram_read_u8_32(vram, addr32.wrapping_add(1));
        let b2 = vram_read_u8_32(vram, addr32.wrapping_add(2));
        let b3 = vram_read_u8_32(vram, addr32.wrapping_add(3));
        u32::from_le_bytes([b0, b1, b2, b3])
    }
}

/// Reads an IEEE-754 `f32` from 32-bit linear VRAM.
#[inline]
#[must_use]
pub fn vram_read_f32_32(vram: &[u8], addr32: u32) -> f32 {
    f32::from_bits(vram_read_u32_32(vram, addr32))
}

/// Writes one byte to 32-bit linear VRAM.
#[inline]
pub fn vram_write_u8_32(vram: &mut [u8], addr32: u32, val: u8) {
    let off = (addr32 & VRAM_MASK) as usize;
    if let Some(slot) = vram.get_mut(off) {
        *slot = val;
    }
}

/// Writes a little-endian `u16` to 32-bit linear VRAM.
#[inline]
pub fn vram_write_u16_32(vram: &mut [u8], addr32: u32, val: u16) {
    let [b0, b1] = val.to_le_bytes();
    vram_write_u8_32(vram, addr32, b0);
    vram_write_u8_32(vram, addr32.wrapping_add(1), b1);
}

/// Writes a little-endian `u32` to 32-bit linear VRAM.
#[inline]
pub fn vram_write_u32_32(vram: &mut [u8], addr32: u32, val: u32) {
    let bytes = val.to_le_bytes();
    let off = (addr32 & VRAM_MASK) as usize;
    if off + 4 <= vram.len() {
        vram[off..off + 4].copy_from_slice(&bytes);
    } else {
        for (i, &b) in bytes.iter().enumerate() {
            vram_write_u8_32(vram, addr32.wrapping_add(i as u32), b);
        }
    }
}

/// Writes a byte slice sequentially into 32-bit linear VRAM.
pub fn vram_write_bytes_32(vram: &mut [u8], addr32: u32, data: &[u8]) {
    let start = (addr32 & VRAM_MASK) as usize;
    if start + data.len() <= vram.len() {
        vram[start..start + data.len()].copy_from_slice(data);
    } else {
        for (i, &b) in data.iter().enumerate() {
            vram_write_u8_32(vram, addr32.wrapping_add(i as u32), b);
        }
    }
}

/// Reads one byte from 64-bit interleaved VRAM space (`0x0400_0000` layout).
#[inline]
#[must_use]
pub fn vram_read_u8_64(vram: &[u8], addr64: u32) -> u8 {
    let off = vram_64_to_32_offset(addr64);
    vram.get(off).copied().unwrap_or(0)
}

/// Reads a little-endian `u16` from 64-bit interleaved VRAM space.
#[inline]
#[must_use]
pub fn vram_read_u16_64(vram: &[u8], addr64: u32) -> u16 {
    if (addr64 & 1) == 0 {
        // Aligned 16-bit reads never cross a 4-byte bank boundary.
        let off = vram_64_to_32_offset(addr64);
        if off + 2 <= vram.len() {
            return u16::from_le_bytes([vram[off], vram[off + 1]]);
        }
    }
    let b0 = vram_read_u8_64(vram, addr64);
    let b1 = vram_read_u8_64(vram, addr64.wrapping_add(1));
    u16::from_le_bytes([b0, b1])
}

/// Reads a little-endian `u32` from 64-bit interleaved VRAM space.
#[inline]
#[must_use]
pub fn vram_read_u32_64(vram: &[u8], addr64: u32) -> u32 {
    if (addr64 & 3) == 0 {
        // Aligned 32-bit reads stay contiguous inside one SDRAM bank.
        let off = vram_64_to_32_offset(addr64);
        if off + 4 <= vram.len() {
            return u32::from_le_bytes([vram[off], vram[off + 1], vram[off + 2], vram[off + 3]]);
        }
    }
    let b0 = vram_read_u8_64(vram, addr64);
    let b1 = vram_read_u8_64(vram, addr64.wrapping_add(1));
    let b2 = vram_read_u8_64(vram, addr64.wrapping_add(2));
    let b3 = vram_read_u8_64(vram, addr64.wrapping_add(3));
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// Reads an IEEE-754 `f32` from 64-bit interleaved VRAM space.
#[inline]
#[must_use]
pub fn vram_read_f32_64(vram: &[u8], addr64: u32) -> f32 {
    f32::from_bits(vram_read_u32_64(vram, addr64))
}

/// Writes one byte into 64-bit interleaved VRAM space.
#[inline]
pub fn vram_write_u8_64(vram: &mut [u8], addr64: u32, val: u8) {
    let off = vram_64_to_32_offset(addr64);
    if let Some(slot) = vram.get_mut(off) {
        *slot = val;
    }
}

/// Writes a little-endian `u16` into 64-bit interleaved VRAM space.
#[inline]
pub fn vram_write_u16_64(vram: &mut [u8], addr64: u32, val: u16) {
    let [b0, b1] = val.to_le_bytes();
    if (addr64 & 1) == 0 {
        let off = vram_64_to_32_offset(addr64);
        if off + 2 <= vram.len() {
            vram[off] = b0;
            vram[off + 1] = b1;
            return;
        }
    }
    vram_write_u8_64(vram, addr64, b0);
    vram_write_u8_64(vram, addr64.wrapping_add(1), b1);
}

/// Writes a little-endian `u32` into 64-bit interleaved VRAM space.
#[inline]
pub fn vram_write_u32_64(vram: &mut [u8], addr64: u32, val: u32) {
    let bytes = val.to_le_bytes();
    if (addr64 & 3) == 0 {
        let off = vram_64_to_32_offset(addr64);
        if off + 4 <= vram.len() {
            vram[off..off + 4].copy_from_slice(&bytes);
            return;
        }
    }
    for (i, &b) in bytes.iter().enumerate() {
        vram_write_u8_64(vram, addr64.wrapping_add(i as u32), b);
    }
}

/// Writes a byte slice sequentially into 64-bit interleaved VRAM space.
pub fn vram_write_bytes_64(vram: &mut [u8], addr64: u32, data: &[u8]) {
    if (addr64 & 3) == 0 && data.len().is_multiple_of(4) {
        let mut a = addr64;
        for chunk in data.as_chunks::<4>().0 {
            let off = vram_64_to_32_offset(a);
            if off + 4 <= vram.len() {
                vram[off..off + 4].copy_from_slice(chunk);
            }
            a = a.wrapping_add(4);
        }
    } else {
        for (i, &b) in data.iter().enumerate() {
            vram_write_u8_64(vram, addr64.wrapping_add(i as u32), b);
        }
    }
}

/// Writes a TA Texture Path (`0x1100_0000` or `0x1180_0000`) burst into VRAM
/// according to `SB_LMMODE0` / `SB_LMMODE1`:
/// - `lmmode & 1 == 0`: 64-bit interleaved VRAM space (default for textures).
/// - `lmmode & 1 == 1`: 32-bit linear VRAM space.
pub fn write_ta_texture_path(vram: &mut [u8], offset: u32, data: &[u8], lmmode: u32) {
    if (lmmode & 1) == 0 {
        vram_write_bytes_64(vram, offset, data);
    } else {
        vram_write_bytes_32(vram, offset, data);
    }
}

/// Page-level dirty generation tracker over canonical 32-bit VRAM and Palette RAM.
///
/// Used by the texture cache (both software and Vulkan backends) to detect
/// whether any texel or palette entry underlying a cached texture changed since
/// it was last decoded.
#[derive(Clone, Debug)]
pub struct VramDirtyTracker {
    /// Per-4-KiB-page write generation counter (`2048` pages covering 8 MiB).
    pages: Vec<u64>,
    /// Monotonic global write counter bumped on every VRAM modification.
    global_gen: u64,
    /// Monotonic palette generation counter bumped on Palette RAM or format writes.
    palette_gen: u64,
    /// Per-16-entry sub-palette generation counters (64 sub-palettes = 1024 entries).
    palette_sub_gens: [u64; 64],
}

impl Default for VramDirtyTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl VramDirtyTracker {
    /// Creates a new tracker initialized at generation 1.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pages: vec![1; VRAM_PAGE_COUNT],
            global_gen: 1,
            palette_gen: 1,
            palette_sub_gens: [1; 64],
        }
    }

    /// Resets all page and palette generations, invalidating all cached textures.
    pub fn invalidate_all(&mut self) {
        self.global_gen = self.global_gen.wrapping_add(1).max(1);
        self.palette_gen = self.palette_gen.wrapping_add(1).max(1);
        self.palette_sub_gens.fill(self.palette_gen);
        self.pages.fill(self.global_gen);
    }

    /// Marks a canonical 32-bit VRAM byte range `[offset .. offset + len)` dirty.
    #[inline]
    pub fn mark_dirty_32(&mut self, offset: u32, len: u32) {
        if len == 0 {
            return;
        }
        self.global_gen = self.global_gen.wrapping_add(1).max(1);
        let cur_gen = self.global_gen;
        let start = offset & VRAM_MASK;
        let first_page = (start >> VRAM_PAGE_SHIFT) as usize;
        if len <= VRAM_PAGE_SIZE as u32 {
            let end_byte = start.wrapping_add(len - 1);
            let last_page = ((end_byte & VRAM_MASK) >> VRAM_PAGE_SHIFT) as usize;
            self.pages[first_page] = cur_gen;
            if last_page != first_page {
                self.pages[last_page] = cur_gen;
            }
            return;
        }
        let len_clamped = len.min(VRAM_SIZE as u32);
        let end_byte = start.wrapping_add(len_clamped - 1);
        let page_span = ((end_byte >> VRAM_PAGE_SHIFT) - (start >> VRAM_PAGE_SHIFT)) as usize + 1;
        let count = page_span.min(VRAM_PAGE_COUNT);
        for i in 0..count {
            let p = (first_page + i) & (VRAM_PAGE_COUNT - 1);
            self.pages[p] = cur_gen;
        }
    }

    /// Marks a 64-bit VRAM byte range `[addr64 .. addr64 + len)` dirty across both
    /// interleaved 4 MiB SDRAM banks.
    pub fn mark_dirty_64(&mut self, addr64: u32, len: u32) {
        if len == 0 {
            return;
        }
        if len >= VRAM_SIZE as u32 {
            self.invalidate_all();
            return;
        }
        let start = addr64 & VRAM_MASK;
        let half_len = (len >> 1).saturating_add(4);
        let low_bank_off = (start >> 1) & 0x003F_FFFC;
        let high_bank_off = 0x0040_0000 | low_bank_off;
        self.mark_dirty_32(low_bank_off, half_len);
        self.mark_dirty_32(high_bank_off, half_len);
    }

    /// Bumps all palette generation counters (called on `PAL_RAM_CTRL` format changes
    /// or bulk palette invalidations).
    pub fn mark_palette_dirty(&mut self) {
        self.palette_gen = self.palette_gen.wrapping_add(1).max(1);
        self.palette_sub_gens.fill(self.palette_gen);
    }

    /// Bumps only the 16-entry sub-palette containing `index` (`0..1024`).
    #[inline]
    pub fn mark_palette_entry_dirty(&mut self, index: usize) {
        self.mark_palette_sub_dirty((index & 0x3FF) >> 4);
    }

    /// Bumps only the specified 16-entry sub-palette (`0..64`).
    #[inline]
    pub fn mark_palette_sub_dirty(&mut self, sub_palette: usize) {
        self.palette_gen = self.palette_gen.wrapping_add(1).max(1);
        self.palette_sub_gens[sub_palette & 0x3F] = self.palette_gen;
    }

    /// Returns the palette generation affecting a `Pal4` (16-entry) or `Pal8`
    /// (256-entry) texture with the given `palette_select` (`TCW[26:21]`).
    #[inline]
    #[must_use]
    pub fn palette_gen_for(&self, is_pal8: bool, palette_select: u8) -> u64 {
        if !is_pal8 {
            return self.palette_sub_gens[(palette_select as usize) & 0x3F];
        }
        let bank_start = (((palette_select as usize) >> 4) & 3) * 16;
        let mut max_g = 0u64;
        for &g in &self.palette_sub_gens[bank_start..bank_start + 16] {
            max_g = max_g.max(g);
        }
        max_g
    }

    /// Returns the current global VRAM write generation.
    #[inline]
    #[must_use]
    pub const fn global_gen(&self) -> u64 {
        self.global_gen
    }

    /// Returns the current Palette RAM generation.
    #[inline]
    #[must_use]
    pub const fn palette_gen(&self) -> u64 {
        self.palette_gen
    }

    /// Returns the maximum page generation overlapping a 64-bit VRAM byte range
    /// `[addr64 .. addr64 + len)` (checking both interleaved 4 MiB SDRAM banks).
    #[must_use]
    pub fn max_gen_64(&self, addr64: u32, len: u32) -> u64 {
        if len == 0 {
            return 0;
        }
        if len >= VRAM_SIZE as u32 {
            return self.global_gen;
        }
        let start = addr64 & VRAM_MASK;
        let half_len = (len >> 1).saturating_add(4);
        let low_start = (start >> 1) & 0x003F_FFFC;
        let low_max = self.max_gen_32_bank(low_start, half_len, 0);
        let high_max = self.max_gen_32_bank(low_start, half_len, VRAM_PAGE_COUNT / 2);
        low_max.max(high_max)
    }

    fn max_gen_32_bank(&self, bank_off: u32, len: u32, page_base: usize) -> u64 {
        let half_pages = VRAM_PAGE_COUNT / 2;
        let first = (bank_off >> VRAM_PAGE_SHIFT) as usize;
        let end = bank_off.saturating_add(len.saturating_sub(1));
        let span = (((end >> VRAM_PAGE_SHIFT) as usize).saturating_sub(first) + 1).min(half_pages);
        let mut max_g = 0u64;
        for i in 0..span {
            let p = page_base + ((first + i) & (half_pages - 1));
            max_g = max_g.max(self.pages[p]);
        }
        max_g
    }
}
