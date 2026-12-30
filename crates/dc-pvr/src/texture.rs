//! PowerVR2 texture decoder and dirty-tracked RGBA8888 texture cache.
//!
//! Supports all PowerVR2 texel formats (`ARGB1555`, `RGB565`, `ARGB4444`,
//! `YUV422`, `BumpMap`, `Pal4`, `Pal8`), layouts (square & rectangular Morton
//! twiddling, non-twiddled scanline + `TEXT_CONTROL` stride, VQ compressed
//! 2048-byte codebook, and smallest-first mipmaps), and Palette RAM formats
//! (`ARGB1555`, `RGB565`, `ARGB4444`, `ARGB8888`).
//!
//! Exposed publicly so both [`crate::SoftwarePvrBackend`] and `dc-pvr-vk` share
//! one exact, clean-room texture decoding implementation.

use std::collections::HashMap;

use dc_bus::extras::{ExtraHooks, HdPackHook, TexUpscaleHook, TextureKey, WidescreenHook};

use crate::regs::PaletteFormat;
use crate::scene::{PixelFormat, TcwWord, TspWord};
use crate::vram::{
    VRAM_MASK, VramDirtyTracker, vram_read_u8_64, vram_read_u16_64, vram_read_u32_64,
};
use crate::yuv::{yuv_to_rgb, yuv_to_rgba_pair};

/// Size in bytes of a PowerVR2 VQ codebook (256 entries x 2x2 16-bit texels).
pub const VQ_CODEBOOK_BYTES: u32 = 2048;

/// Maximum cached decoded textures before oldest entries are evicted.
const MAX_CACHE_ENTRIES: usize = 1024;

/// Smallest-first mipmap byte offsets for 16-bit twiddled formats (1x1..1024x1024).
pub const MIP_OFFSET_16B: [u32; 11] = [
    0x00006, 0x00008, 0x00010, 0x00030, 0x000B0, 0x002B0, 0x00AB0, 0x02AB0, 0x0AAB0, 0x2AAB0,
    0xAAAB0,
];

/// Smallest-first mipmap byte offsets for 8bpp paletted textures (1x1..1024x1024).
pub const MIP_OFFSET_8B: [u32; 11] = [
    0x00003, 0x00004, 0x00008, 0x00018, 0x00058, 0x00158, 0x00558, 0x01558, 0x05558, 0x15558,
    0x55558,
];

/// Smallest-first mipmap byte offsets for 4bpp paletted textures (1x1..1024x1024).
pub const MIP_OFFSET_4B: [u32; 11] = [
    0x00003, 0x00004, 0x00006, 0x0000E, 0x0002E, 0x000AE, 0x002AE, 0x00AAE, 0x02AAE, 0x0AAAE,
    0x2AAAE,
];

/// Smallest-first mipmap byte offsets for VQ textures after the 2048-byte codebook (1x1..1024x1024).
pub const MIP_OFFSET_VQ: [u32; 11] = [
    0x00000, 0x00001, 0x00002, 0x00006, 0x00016, 0x00056, 0x00156, 0x00556, 0x01556, 0x05556,
    0x15556,
];

/// Precomputed bit-spread table mapping 10-bit coordinate `0..1024` to even bit positions.
const TWIDDLE_LUT: [u32; 1024] = {
    let mut table = [0u32; 1024];
    let mut i = 0usize;
    while i < 1024 {
        let mut v = 0u32;
        let mut b = 0u32;
        while b < 10 {
            if (i & (1 << b)) != 0 {
                v |= 1 << (b * 2);
            }
            b += 1;
        }
        table[i] = v;
        i += 1;
    }
    table
};

/// Computes the PowerVR2 Morton (twiddled) texel index for coordinates `(x, y)`
/// inside a `width x height` texture (square or rectangular).
///
/// For square textures, `Y` occupies even bit positions and `X` occupies odd
/// bit positions. For rectangular textures, the texture is partitioned into
/// `min(W, H) x min(W, H)` square twiddled tiles along the longer axis.
#[inline]
#[must_use]
pub const fn twiddle_index(x: u32, y: u32, width: u32, height: u32) -> u32 {
    let min_dim = if width < height { width } else { height };
    let mask = min_dim - 1;
    let tx = (x & mask) as usize;
    let ty = (y & mask) as usize;
    let base = TWIDDLE_LUT[ty] | (TWIDDLE_LUT[tx] << 1);
    if width > height {
        let tile = x / min_dim;
        tile * (min_dim * min_dim) + base
    } else if height > width {
        let tile = y / min_dim;
        tile * (min_dim * min_dim) + base
    } else {
        base
    }
}

/// Returns the byte offset of the top-level `size x size` mipmap (after the
/// 2048-byte codebook when `vq_compressed == true`).
#[inline]
#[must_use]
pub const fn mipmap_offset(size: u32, format: PixelFormat, vq_compressed: bool) -> u32 {
    let level = size.trailing_zeros() as usize;
    let idx = if level < 11 { level } else { 10 };
    if vq_compressed {
        MIP_OFFSET_VQ[idx]
    } else {
        match format {
            PixelFormat::Pal4 => MIP_OFFSET_4B[idx],
            PixelFormat::Pal8 => MIP_OFFSET_8B[idx],
            _ => MIP_OFFSET_16B[idx],
        }
    }
}

/// Expands a 5-bit color channel (`0..=31`) to 8-bit (`0..=255`).
#[inline]
#[must_use]
pub const fn expand5(v: u16) -> u8 {
    let c = (v & 0x1F) as u8;
    (c << 3) | (c >> 2)
}

/// Expands a 6-bit color channel (`0..=63`) to 8-bit (`0..=255`).
#[inline]
#[must_use]
pub const fn expand6(v: u16) -> u8 {
    let c = (v & 0x3F) as u8;
    (c << 2) | (c >> 4)
}

/// Expands a 4-bit color channel (`0..=15`) to 8-bit (`0..=255`).
#[inline]
#[must_use]
pub const fn expand4(v: u16) -> u8 {
    let c = (v & 0xF) as u8;
    c | (c << 4)
}

/// Decodes one 16-bit `ARGB1555` texel to RGBA8888 `[r, g, b, a]`.
#[inline]
#[must_use]
pub const fn decode_argb1555(px: u16) -> [u8; 4] {
    [expand5(px >> 10), expand5(px >> 5), expand5(px), if (px & 0x8000) != 0 { 255 } else { 0 }]
}

/// Decodes one 16-bit `RGB565` texel to opaque RGBA8888 `[r, g, b, 255]`.
#[inline]
#[must_use]
pub const fn decode_rgb565(px: u16) -> [u8; 4] {
    [expand5(px >> 11), expand6(px >> 5), expand5(px), 255]
}

/// Decodes one 16-bit `ARGB4444` texel to RGBA8888 `[r, g, b, a]`.
#[inline]
#[must_use]
pub const fn decode_argb4444(px: u16) -> [u8; 4] {
    [expand4(px >> 8), expand4(px >> 4), expand4(px), expand4(px >> 12)]
}

/// Decodes one 32-bit Palette RAM entry according to `PAL_RAM_CTRL`.
#[inline]
#[must_use]
pub const fn decode_palette_entry(raw: u32, fmt: PaletteFormat) -> [u8; 4] {
    match fmt {
        PaletteFormat::Argb1555 => decode_argb1555(raw as u16),
        PaletteFormat::Rgb565 => decode_rgb565(raw as u16),
        PaletteFormat::Argb4444 => decode_argb4444(raw as u16),
        PaletteFormat::Argb8888 => [
            ((raw >> 16) & 0xFF) as u8,
            ((raw >> 8) & 0xFF) as u8,
            (raw & 0xFF) as u8,
            ((raw >> 24) & 0xFF) as u8,
        ],
    }
}

/// Computes the 64-bit FNV-1a content hash of a decoded RGBA8888 texture buffer.
#[must_use]
pub fn fnv1a_hash64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Fast 8-byte-at-a-time 64-bit content hash for internal GPU texture cache
/// deduplication when external HD texture packs (which key on [`fnv1a_hash64`])
/// are disabled.
#[inline]
#[must_use]
fn fast_hash64(bytes: &[u8]) -> u64 {
    let mut h0 = 0x9E37_79B9_7F4A_7C15u64 ^ (bytes.len() as u64);
    let mut h1 = 0xBF58_476D_1CE4_E5B9u64;
    let (chunks, rem) = bytes.as_chunks::<16>();
    for c in chunks {
        let w0 = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let w1 = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        h0 = (h0 ^ w0).wrapping_mul(0x94D0_49BB_1331_11EB);
        h1 = (h1 ^ w1).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    }
    for &b in rem {
        h0 = (h0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    let h = h0 ^ h1.rotate_left(31);
    h ^ (h >> 33)
}

/// Computes the approximate byte span occupied by a texture in 64-bit VRAM
/// (including VQ codebook and mipmap pyramid if enabled).
#[must_use]
pub const fn texture_byte_size(tcw: TcwWord, width: u32, height: u32, stride_pixels: u32) -> u32 {
    if tcw.vq_compressed {
        let index_bytes = (width / 2) * (height / 2);
        let mip = if tcw.mipmapped { mipmap_offset(width, tcw.pixel_format, true) } else { 0 };
        return VQ_CODEBOOK_BYTES + mip + index_bytes;
    }

    let mip = if tcw.mipmapped { mipmap_offset(width, tcw.pixel_format, false) } else { 0 };
    let level_bytes = match tcw.pixel_format {
        PixelFormat::Pal4 => (width * height) / 2,
        PixelFormat::Pal8 => width * height,
        _ => {
            let row_px = if tcw.non_twiddled && tcw.stride_select && stride_pixels > 0 {
                stride_pixels
            } else {
                width
            };
            row_px * height * 2
        }
    };
    mip + level_bytes
}

/// Decoded RGBA8888 texture ready for software sampling or Vulkan upload.
#[derive(Clone, Debug)]
pub struct DecodedTexture {
    /// Width in texels (`8..=1024`).
    pub width: u32,
    /// Height in texels (`8..=1024`).
    pub height: u32,
    /// Tightly packed RGBA8888 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    /// Source 64-bit VRAM address (`TCW.tex_addr_64`).
    pub vram_addr_64: u32,
    /// Source byte length in 64-bit VRAM (used for dirty tracking).
    pub byte_len: u32,
    /// 64-bit FNV-1a content hash of `rgba` (for HD texture packs / GPU cache keying).
    pub content_hash: u64,
}

/// Cache key uniquely identifying a PowerVR2 texture state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureCacheKey {
    /// Raw Texture Control Word (`TCW`).
    pub tcw_raw: u32,
    /// Texture width in texels.
    pub width: u16,
    /// Texture height in texels.
    pub height: u16,
    /// Stride in pixels when `TCW.stride_select` is active, else `0`.
    pub stride_pixels: u16,
    /// Palette format when `TCW.pixel_format.is_paletted()`, else `0`.
    pub pal_fmt: u8,
}

impl TextureCacheKey {
    /// Constructs a cache key from `TCW`, `TSP`, `TEXT_CONTROL` stride, and `PAL_RAM_CTRL`.
    #[inline]
    #[must_use]
    pub const fn new(
        tcw: TcwWord,
        tsp: TspWord,
        stride_pixels: u32,
        pal_fmt: PaletteFormat,
    ) -> Self {
        Self {
            tcw_raw: tcw.raw,
            width: tsp.tex_width,
            height: tsp.tex_height,
            stride_pixels: if tcw.stride_select { stride_pixels as u16 } else { 0 },
            pal_fmt: if tcw.pixel_format.is_paletted() { pal_fmt as u8 } else { 0 },
        }
    }
}

/// Decodes a PowerVR2 texture into a caller-supplied RGBA8888 buffer (resized as needed).
#[allow(clippy::too_many_arguments)]
fn decode_texture_into(
    tcw: TcwWord,
    w: u32,
    h: u32,
    stride_pixels: u32,
    pal_fmt: PaletteFormat,
    vram: &[u8],
    palette: &[u32; 1024],
    rgba: &mut Vec<u8>,
) -> u32 {
    let needed = (w * h * 4) as usize;
    if rgba.len() != needed {
        rgba.resize(needed, 0);
    }
    let byte_len = texture_byte_size(tcw, w, h, stride_pixels);

    if tcw.vq_compressed {
        decode_vq(tcw, w, h, vram, rgba);
    } else {
        match tcw.pixel_format {
            PixelFormat::Pal4 => decode_pal4(tcw, w, h, pal_fmt, vram, palette, rgba),
            PixelFormat::Pal8 => decode_pal8(tcw, w, h, pal_fmt, vram, palette, rgba),
            PixelFormat::Yuv422 => decode_yuv422(tcw, w, h, stride_pixels, vram, rgba),
            _ => decode_16bit(tcw, w, h, stride_pixels, vram, rgba),
        }
    }
    byte_len
}

/// Decodes a PowerVR2 texture directly from 64-bit VRAM and Palette RAM into
/// tightly packed RGBA8888 pixels.
#[must_use]
pub fn decode_texture(
    tcw: TcwWord,
    width: u32,
    height: u32,
    stride_pixels: u32,
    pal_fmt: PaletteFormat,
    vram: &[u8],
    palette: &[u32; 1024],
) -> DecodedTexture {
    let w = width.clamp(8, 1024);
    let h = height.clamp(8, 1024);
    let mut rgba = Vec::new();
    let byte_len = decode_texture_into(tcw, w, h, stride_pixels, pal_fmt, vram, palette, &mut rgba);
    let content_hash = fnv1a_hash64(&rgba);
    DecodedTexture {
        width: w,
        height: h,
        rgba,
        vram_addr_64: tcw.tex_addr_64,
        byte_len,
        content_hash,
    }
}

#[inline]
fn decode_16bit_pixel(px: u16, fmt: PixelFormat) -> [u8; 4] {
    match fmt {
        PixelFormat::Argb1555 | PixelFormat::ReservedArgb1555 => decode_argb1555(px),
        PixelFormat::Rgb565 => decode_rgb565(px),
        PixelFormat::Argb4444 => decode_argb4444(px),
        PixelFormat::BumpMap => {
            // S (elevation) in [15:8], R (azimuth) in [7:0]; store normalized in RG, opaque.
            let s = ((px >> 8) & 0xFF) as u8;
            let r = (px & 0xFF) as u8;
            [s, r, 255, 255]
        }
        _ => decode_argb1555(px),
    }
}

fn decode_16bit(tcw: TcwWord, w: u32, h: u32, stride_pixels: u32, vram: &[u8], out: &mut [u8]) {
    let mip = if tcw.mipmapped { mipmap_offset(w, tcw.pixel_format, false) } else { 0 };
    let base = tcw.tex_addr_64.wrapping_add(mip);

    if tcw.non_twiddled && !tcw.mipmapped {
        let row_px = if tcw.stride_select && stride_pixels > 0 { stride_pixels } else { w };
        for y in 0..h {
            let row_addr = base.wrapping_add(y * row_px * 2);
            let dst_row = (y * w * 4) as usize;
            for x in 0..w {
                let px = vram_read_u16_64(vram, row_addr.wrapping_add(x * 2));
                let c = decode_16bit_pixel(px, tcw.pixel_format);
                let dst = dst_row + (x * 4) as usize;
                out[dst..dst + 4].copy_from_slice(&c);
            }
        }
    } else {
        for y in 0..h {
            let dst_row = (y * w * 4) as usize;
            for x in 0..w {
                let tidx = twiddle_index(x, y, w, h);
                let px = vram_read_u16_64(vram, base.wrapping_add(tidx * 2));
                let c = decode_16bit_pixel(px, tcw.pixel_format);
                let dst = dst_row + (x * 4) as usize;
                out[dst..dst + 4].copy_from_slice(&c);
            }
        }
    }
}

fn decode_yuv422(tcw: TcwWord, w: u32, h: u32, stride_pixels: u32, vram: &[u8], out: &mut [u8]) {
    let mip = if tcw.mipmapped { mipmap_offset(w, PixelFormat::Yuv422, false) } else { 0 };
    let base = tcw.tex_addr_64.wrapping_add(mip);

    if tcw.non_twiddled && !tcw.mipmapped {
        let row_px = if tcw.stride_select && stride_pixels > 0 { stride_pixels } else { w };
        let row_bytes64 = row_px * 2;
        let can_bank_fast =
            vram.len() >= 0x0080_0000 && (base & 7) == 0 && (row_bytes64 & 7) == 0 && (w & 3) == 0;
        if can_bank_fast {
            let quads = (w / 4) as usize;
            for y in 0..h {
                let row_addr = base.wrapping_add(y * row_bytes64) & VRAM_MASK;
                let bank_off = (row_addr >> 1) as usize;
                let bank_end = bank_off + quads * 4;
                let dst_row = (y * w * 4) as usize;
                if bank_end <= 0x0040_0000 {
                    let b0 = &vram[bank_off..bank_end];
                    let b1 = &vram[0x0040_0000 + bank_off..0x0040_0000 + bank_end];
                    let dst_slice = &mut out[dst_row..dst_row + (w * 4) as usize];
                    for q in 0..quads {
                        let s = q * 4;
                        let d = q * 16;
                        let p0 = yuv_to_rgba_pair(b0[s + 1], b0[s + 3], b0[s], b0[s + 2]);
                        let p1 = yuv_to_rgba_pair(b1[s + 1], b1[s + 3], b1[s], b1[s + 2]);
                        dst_slice[d..d + 8].copy_from_slice(&p0);
                        dst_slice[d + 8..d + 16].copy_from_slice(&p1);
                    }
                    continue;
                }
                for pair in 0..(w / 2) {
                    let x = pair * 2;
                    let word = vram_read_u32_64(vram, row_addr.wrapping_add(x * 2)).to_le_bytes();
                    let rgba8 = yuv_to_rgba_pair(word[1], word[3], word[0], word[2]);
                    let dst = dst_row + (x * 4) as usize;
                    out[dst..dst + 8].copy_from_slice(&rgba8);
                }
            }
        } else {
            for y in 0..h {
                let row_addr = base.wrapping_add(y * row_bytes64);
                let dst_row = (y * w * 4) as usize;
                for pair in 0..(w / 2) {
                    let x = pair * 2;
                    let p0 = vram_read_u16_64(vram, row_addr.wrapping_add(x * 2));
                    let p1 = vram_read_u16_64(vram, row_addr.wrapping_add((x + 1) * 2));
                    let rgba8 = yuv_to_rgba_pair(
                        (p0 >> 8) as u8,
                        (p1 >> 8) as u8,
                        (p0 & 0xFF) as u8,
                        (p1 & 0xFF) as u8,
                    );
                    let dst = dst_row + (x * 4) as usize;
                    out[dst..dst + 8].copy_from_slice(&rgba8);
                }
            }
        }
    } else {
        for y in 0..h {
            let dst_row = (y * w * 4) as usize;
            for pair in 0..(w / 2) {
                let x = pair * 2;
                let i0 = twiddle_index(x, y, w, h);
                let i1 = twiddle_index(x + 1, y, w, h);
                let p0 = vram_read_u16_64(vram, base.wrapping_add(i0 * 2));
                let p1 = vram_read_u16_64(vram, base.wrapping_add(i1 * 2));
                let rgba8 = yuv_to_rgba_pair(
                    (p0 >> 8) as u8,
                    (p1 >> 8) as u8,
                    (p0 & 0xFF) as u8,
                    (p1 & 0xFF) as u8,
                );
                let dst = dst_row + (x * 4) as usize;
                out[dst..dst + 8].copy_from_slice(&rgba8);
            }
        }
    }
}

fn decode_pal4(
    tcw: TcwWord,
    w: u32,
    h: u32,
    pal_fmt: PaletteFormat,
    vram: &[u8],
    palette: &[u32; 1024],
    out: &mut [u8],
) {
    let mip = if tcw.mipmapped { mipmap_offset(w, PixelFormat::Pal4, false) } else { 0 };
    let base = tcw.tex_addr_64.wrapping_add(mip);
    let pal_base = tcw.palette_base_index();

    let mut lut = [[0u8; 4]; 16];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = decode_palette_entry(palette[(pal_base + i) & 0x3FF], pal_fmt);
    }

    for y in 0..h {
        let dst_row = (y * w * 4) as usize;
        for x in 0..w {
            let tidx = twiddle_index(x, y, w, h);
            let byte = vram_read_u8_64(vram, base.wrapping_add(tidx >> 1));
            let nibble = if (tidx & 1) == 0 { byte & 0xF } else { byte >> 4 } as usize;
            let dst = dst_row + (x * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&lut[nibble]);
        }
    }
}

fn decode_pal8(
    tcw: TcwWord,
    w: u32,
    h: u32,
    pal_fmt: PaletteFormat,
    vram: &[u8],
    palette: &[u32; 1024],
    out: &mut [u8],
) {
    let mip = if tcw.mipmapped { mipmap_offset(w, PixelFormat::Pal8, false) } else { 0 };
    let base = tcw.tex_addr_64.wrapping_add(mip);
    let pal_base = tcw.palette_base_index();

    let mut lut = [[0u8; 4]; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = decode_palette_entry(palette[(pal_base + i) & 0x3FF], pal_fmt);
    }

    for y in 0..h {
        let dst_row = (y * w * 4) as usize;
        for x in 0..w {
            let tidx = twiddle_index(x, y, w, h);
            let idx = vram_read_u8_64(vram, base.wrapping_add(tidx)) as usize;
            let dst = dst_row + (x * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&lut[idx]);
        }
    }
}

fn decode_vq(tcw: TcwWord, w: u32, h: u32, vram: &[u8], out: &mut [u8]) {
    // Decode all 256 codebook entries (each 2x2 texels stored in twiddled order:
    // [0]=(0,0), [1]=(0,1), [2]=(1,0), [3]=(1,1)).
    let cb_base = tcw.tex_addr_64;
    let mut codebook = [[[0u8; 4]; 4]; 256];

    for (entry_idx, block) in codebook.iter_mut().enumerate() {
        let e_addr = cb_base.wrapping_add((entry_idx as u32) * 8);
        let p00 = vram_read_u16_64(vram, e_addr);
        let p01 = vram_read_u16_64(vram, e_addr.wrapping_add(2));
        let p10 = vram_read_u16_64(vram, e_addr.wrapping_add(4));
        let p11 = vram_read_u16_64(vram, e_addr.wrapping_add(6));

        if tcw.pixel_format == PixelFormat::Yuv422 {
            // Top pair: (p00, p10), bottom pair: (p01, p11).
            let [r00, g00, b00] =
                yuv_to_rgb((p00 >> 8) as u8, (p00 & 0xFF) as u8, (p10 & 0xFF) as u8);
            let [r10, g10, b10] =
                yuv_to_rgb((p10 >> 8) as u8, (p00 & 0xFF) as u8, (p10 & 0xFF) as u8);
            let [r01, g01, b01] =
                yuv_to_rgb((p01 >> 8) as u8, (p01 & 0xFF) as u8, (p11 & 0xFF) as u8);
            let [r11, g11, b11] =
                yuv_to_rgb((p11 >> 8) as u8, (p01 & 0xFF) as u8, (p11 & 0xFF) as u8);
            block[0] = [r00, g00, b00, 255];
            block[1] = [r01, g01, b01, 255];
            block[2] = [r10, g10, b10, 255];
            block[3] = [r11, g11, b11, 255];
        } else {
            block[0] = decode_16bit_pixel(p00, tcw.pixel_format);
            block[1] = decode_16bit_pixel(p01, tcw.pixel_format);
            block[2] = decode_16bit_pixel(p10, tcw.pixel_format);
            block[3] = decode_16bit_pixel(p11, tcw.pixel_format);
        }
    }

    let mip = if tcw.mipmapped { mipmap_offset(w, tcw.pixel_format, true) } else { 0 };
    let idx_base = cb_base.wrapping_add(VQ_CODEBOOK_BYTES).wrapping_add(mip);
    let bw = w / 2;
    let bh = h / 2;

    for by in 0..bh {
        for bx in 0..bw {
            let tidx = twiddle_index(bx, by, bw, bh);
            let code = vram_read_u8_64(vram, idx_base.wrapping_add(tidx)) as usize;
            let block = &codebook[code];

            let x = bx * 2;
            let y = by * 2;
            let row0 = (y * w * 4 + x * 4) as usize;
            let row1 = ((y + 1) * w * 4 + x * 4) as usize;
            out[row0..row0 + 4].copy_from_slice(&block[0]);
            out[row0 + 4..row0 + 8].copy_from_slice(&block[2]);
            out[row1..row1 + 4].copy_from_slice(&block[1]);
            out[row1 + 4..row1 + 8].copy_from_slice(&block[3]);
        }
    }
}

/// Optional borrowed extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`)
/// passed into software or Vulkan rendering.
///
/// When all fields are `None` (default), rendering takes the pure hardware fast
/// path with zero overhead.
#[derive(Default)]
pub struct RenderExtras<'a> {
    /// Optional widescreen horizontal 3D projection & clip hook (`dc-widescreen`).
    pub widescreen: Option<&'a dyn WidescreenHook>,
    /// Optional runtime texture upscaler (`dc-texupscale`).
    pub tex_upscale: Option<&'a mut (dyn TexUpscaleHook + 'static)>,
    /// Optional HD texture replacement pack loader (`dc-hdpacks`).
    pub hd_packs: Option<&'a mut (dyn HdPackHook + 'static)>,
}

impl<'a> RenderExtras<'a> {
    /// Borrows only the currently enabled renderer-side hooks from [`ExtraHooks`].
    #[must_use]
    pub fn from_hooks(hooks: &'a mut ExtraHooks) -> Self {
        let widescreen = hooks.widescreen.as_deref().filter(|h| h.enabled());
        let tex_upscale = hooks.tex_upscale.as_deref_mut().filter(|h| h.enabled());
        let hd_packs = hooks.hd_packs.as_deref_mut().filter(|h| h.enabled());
        Self { widescreen, tex_upscale, hd_packs }
    }

    /// Returns the active widescreen horizontal scale factor (`< 1.0`), or `None`
    /// when widescreen is absent or disabled.
    #[inline]
    #[must_use]
    pub fn widescreen_scale(&self) -> Option<f32> {
        let ws = self.widescreen?;
        if !ws.enabled() {
            return None;
        }
        let s = ws.horizontal_scale();
        ((s - 1.0).abs() > 1e-4 && s.is_finite() && s > 0.0).then_some(s)
    }

    /// Returns a compact bitmask of active texture-modifying hooks for cache keying.
    #[inline]
    #[must_use]
    pub fn texture_mode_bits(&self) -> u8 {
        let mut bits = 0u8;
        if self.hd_packs.as_ref().is_some_and(|h| h.enabled()) {
            bits |= 1;
        }
        if self.tex_upscale.as_ref().is_some_and(|u| u.enabled()) {
            bits |= 2;
        }
        bits
    }
}

/// Transforms a screen-space X coordinate for widescreen rendering when `ws_scale`
/// is `Some(scale)`: 3D geometry (`!is_sprite && inv_w < 0.999`) scales around
/// `viewport_width * 0.5`, while 2D near-plane HUD layers and sprites are preserved.
#[inline]
#[must_use]
pub fn apply_widescreen_x(
    x: f32,
    inv_w: f32,
    viewport_width: f32,
    is_sprite: bool,
    ws_scale: Option<f32>,
) -> f32 {
    let Some(scale) = ws_scale else {
        return x;
    };
    if is_sprite || inv_w >= 0.999 {
        return x;
    }
    let center = viewport_width * 0.5;
    center + (x - center) * scale
}

#[derive(Clone, Debug)]
struct CacheEntry {
    tex: DecodedTexture,
    vram_gen: u64,
    palette_gen: u64,
    extras_mode: u8,
    last_used: u64,
}

/// Dirty-tracked texture cache keyed on [`TextureCacheKey`] and [`VramDirtyTracker`].
#[derive(Clone, Debug, Default)]
pub struct TextureCache {
    entries: HashMap<TextureCacheKey, CacheEntry>,
    use_clock: u64,
    hits: u64,
    misses: u64,
}

impl TextureCache {
    /// Creates an empty texture cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all cached textures.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns `(hits, misses)` cache statistics.
    #[inline]
    #[must_use]
    pub const fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    /// Looks up or decodes the texture described by `(tcw, tsp, stride_pixels, pal_fmt)`,
    /// automatically re-decoding whenever underlying VRAM pages or Palette RAM changed.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_decode(
        &mut self,
        tcw: TcwWord,
        tsp: TspWord,
        stride_pixels: u32,
        pal_fmt: PaletteFormat,
        vram: &[u8],
        palette: &[u32; 1024],
        dirty: &VramDirtyTracker,
    ) -> &DecodedTexture {
        let mut none = RenderExtras::default();
        self.get_or_decode_with_extras(
            tcw,
            tsp,
            stride_pixels,
            pal_fmt,
            vram,
            palette,
            dirty,
            &mut none,
        )
    }

    /// Looks up or decodes the texture and optionally applies [`HdPackHook`] (checked
    /// first by content hash) or [`TexUpscaleHook`] (when no HD pack replaced the
    /// texture), caching the result so disk I/O and upscaling happen at most once
    /// per unique texture state.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_decode_with_extras(
        &mut self,
        tcw: TcwWord,
        tsp: TspWord,
        stride_pixels: u32,
        pal_fmt: PaletteFormat,
        vram: &[u8],
        palette: &[u32; 1024],
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) -> &DecodedTexture {
        self.use_clock = self.use_clock.wrapping_add(1);
        let now = self.use_clock;
        let key = TextureCacheKey::new(tcw, tsp, stride_pixels, pal_fmt);
        let is_pal = tcw.pixel_format.is_paletted();
        let cur_pal_gen = if is_pal {
            dirty.palette_gen_for(tcw.pixel_format == PixelFormat::Pal8, tcw.palette_select)
        } else {
            0
        };
        let extras_mode = extras.texture_mode_bits();

        let needs_decode = match self.entries.get(&key) {
            Some(entry) => {
                let vram_dirty =
                    dirty.max_gen_64(entry.tex.vram_addr_64, entry.tex.byte_len) > entry.vram_gen;
                let pal_dirty = is_pal && entry.palette_gen != cur_pal_gen;
                let extras_changed = entry.extras_mode != extras_mode;
                vram_dirty || pal_dirty || extras_changed
            }
            None => true,
        };

        if !needs_decode {
            self.hits = self.hits.wrapping_add(1);
            let entry = self.entries.get_mut(&key).expect("checked present");
            entry.last_used = now;
            return &entry.tex;
        }

        self.misses = self.misses.wrapping_add(1);
        let w = u32::from(tsp.tex_width).clamp(8, 1024);
        let h = u32::from(tsp.tex_height).clamp(8, 1024);

        // Reuse existing allocation in-place on dirty re-decodes (crucial for 30fps FMV textures).
        let mut rgba = if let Some(prev) = self.entries.remove(&key) {
            prev.tex.rgba
        } else {
            if self.entries.len() >= MAX_CACHE_ENTRIES
                && let Some((&evict_key, _)) = self.entries.iter().min_by_key(|(_, e)| e.last_used)
            {
                self.entries.remove(&evict_key);
            }
            Vec::new()
        };

        let byte_len =
            decode_texture_into(tcw, w, h, stride_pixels, pal_fmt, vram, palette, &mut rgba);
        let content_hash = if extras_mode != 0 { fnv1a_hash64(&rgba) } else { fast_hash64(&rgba) };
        let mut tex = DecodedTexture {
            width: w,
            height: h,
            rgba,
            vram_addr_64: tcw.tex_addr_64,
            byte_len,
            content_hash,
        };

        // Zero-cost fast path: skip hook checks completely when no texture extras are active.
        if extras_mode != 0 {
            let tex_key = TextureKey {
                vram_addr: tcw.tex_addr_64,
                width: tex.width as u16,
                height: tex.height as u16,
                pixel_format: tcw.pixel_format as u8,
                content_hash: tex.content_hash,
            };
            let mut replaced = false;
            if let Some(hd) = extras.hd_packs.as_deref_mut()
                && hd.enabled()
            {
                if let Some((nw, nh, rgba)) = hd.lookup(tex_key)
                    && nw > 0
                    && nh > 0
                    && rgba.len() == (nw as usize) * (nh as usize) * 4
                {
                    tex.width = nw;
                    tex.height = nh;
                    tex.content_hash = fnv1a_hash64(&rgba);
                    tex.rgba = rgba;
                    replaced = true;
                } else {
                    hd.on_miss(tex_key, &tex.rgba);
                }
            }
            if !replaced
                && let Some(up) = extras.tex_upscale.as_deref_mut()
                && up.enabled()
                && let Some((nw, nh, rgba)) = up.upscale(tex_key, &tex.rgba)
                && nw > 0
                && nh > 0
                && rgba.len() == (nw as usize) * (nh as usize) * 4
            {
                tex.width = nw;
                tex.height = nh;
                tex.content_hash = fnv1a_hash64(&rgba);
                tex.rgba = rgba;
            }
        }

        let vram_gen = dirty.max_gen_64(tex.vram_addr_64, tex.byte_len);
        self.entries.insert(
            key,
            CacheEntry { tex, vram_gen, palette_gen: cur_pal_gen, extras_mode, last_used: now },
        );
        &self.entries.get(&key).expect("just inserted").tex
    }
}
