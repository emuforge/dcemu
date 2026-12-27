//! Optional pure-Rust CPU runtime texture upscaling extra (`dc-texupscale`).
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
//! Implements fast edge-directed EPX / Scale2x (1-pass for `2x`, 2-pass for
//! `4x`) with perceptually tolerant RGBA matching (handling 16-bit Dreamcast
//! ARGB1555/RGB565 color quantization cleanly) plus optional sharp-bilinear
//! upscaling.
#![forbid(unsafe_code)]

use dc_bus::extras::{TexUpscaleHook, TextureKey};

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "tex_upscale";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "Texture upscaling";
/// Setting choices exposed in the flat settings list.
pub const CHOICES: &[&str] = &["Off", "2x", "4x"];

/// Maximum input texture dimension accepted for CPU upscaling (guards RAM usage).
pub const MAX_UPSCALE_INPUT_DIM: u32 = 512;

/// Runtime texture upscaling scale factor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TexUpscaleMode {
    /// Disabled (original textures, zero cost).
    #[default]
    Off,
    /// 2x edge-directed upscale.
    Scale2x,
    /// 4x edge-directed upscale (two 2x passes).
    Scale4x,
}

impl TexUpscaleMode {
    /// Decodes a setting index into a [`TexUpscaleMode`].
    #[must_use]
    pub const fn from_setting(val: i32) -> Self {
        match val {
            1 => Self::Scale2x,
            2 => Self::Scale4x,
            _ => Self::Off,
        }
    }
}

/// CPU upscaling filter algorithm.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpscaleFilter {
    /// Edge-directed EPX / Scale2x (crisp diagonal smoothing for 2D/3D textures).
    #[default]
    EdgeDirected,
    /// Smooth bilinear 2x interpolation.
    Bilinear,
}

/// Texture upscaler plug-point implementation.
#[derive(Clone, Copy, Debug)]
pub struct TexUpscaler {
    mode: TexUpscaleMode,
    filter: UpscaleFilter,
    /// Maximum per-channel RGB/A delta considered "similar" for EPX edge detection.
    color_tolerance: u8,
}

impl Default for TexUpscaler {
    fn default() -> Self {
        Self::new(TexUpscaleMode::Off)
    }
}

impl TexUpscaler {
    /// Creates a new edge-directed texture upscaler for `mode`.
    #[must_use]
    pub const fn new(mode: TexUpscaleMode) -> Self {
        Self { mode, filter: UpscaleFilter::EdgeDirected, color_tolerance: 12 }
    }

    /// Selects the upscaling filter and color similarity tolerance.
    #[must_use]
    pub const fn with_filter(mut self, filter: UpscaleFilter, color_tolerance: u8) -> Self {
        self.filter = filter;
        self.color_tolerance = color_tolerance;
        self
    }

    /// Returns the active [`TexUpscaleMode`].
    #[must_use]
    pub const fn mode(&self) -> TexUpscaleMode {
        self.mode
    }
}

#[inline]
fn read_px(src: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
    let off = (y * w + x) * 4;
    [src[off], src[off + 1], src[off + 2], src[off + 3]]
}

#[inline]
fn write_px(dst: &mut [u8], w: usize, x: usize, y: usize, px: [u8; 4]) {
    let off = (y * w + x) * 4;
    dst[off..off + 4].copy_from_slice(&px);
}

#[inline]
fn color_eq(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a[0].abs_diff(b[0]) <= tol
        && a[1].abs_diff(b[1]) <= tol
        && a[2].abs_diff(b[2]) <= tol
        && a[3].abs_diff(b[3]) <= tol
}

#[inline]
fn avg2(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        ((u16::from(a[0]) + u16::from(b[0])) >> 1) as u8,
        ((u16::from(a[1]) + u16::from(b[1])) >> 1) as u8,
        ((u16::from(a[2]) + u16::from(b[2])) >> 1) as u8,
        ((u16::from(a[3]) + u16::from(b[3])) >> 1) as u8,
    ]
}

/// Single 2x edge-directed EPX / Scale2x pass over an RGBA8888 texture.
#[must_use]
pub fn upscale_2x_epx(src: &[u8], width: u32, height: u32, tol: u8) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let dw = w * 2;
    let dh = h * 2;
    let mut dst = vec![0u8; dw * dh * 4];

    for y in 0..h {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        for x in 0..w {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(w - 1);

            let p = read_px(src, w, x, y);
            let a = read_px(src, w, x, ym); // North
            let b = read_px(src, w, xp, y); // East
            let c = read_px(src, w, xm, y); // West
            let d = read_px(src, w, x, yp); // South

            let mut p1 = p;
            let mut p2 = p;
            let mut p3 = p;
            let mut p4 = p;

            if !color_eq(c, b, tol) && !color_eq(a, d, tol) {
                if color_eq(c, a, tol) {
                    p1 = avg2(c, a);
                }
                if color_eq(a, b, tol) {
                    p2 = avg2(a, b);
                }
                if color_eq(c, d, tol) {
                    p3 = avg2(c, d);
                }
                if color_eq(d, b, tol) {
                    p4 = avg2(d, b);
                }
            }

            let dx = x * 2;
            let dy = y * 2;
            write_px(&mut dst, dw, dx, dy, p1);
            write_px(&mut dst, dw, dx + 1, dy, p2);
            write_px(&mut dst, dw, dx, dy + 1, p3);
            write_px(&mut dst, dw, dx + 1, dy + 1, p4);
        }
    }
    dst
}

/// Single 2x smooth bilinear pass over an RGBA8888 texture.
#[must_use]
pub fn upscale_2x_bilinear(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let dw = w * 2;
    let dh = h * 2;
    let mut dst = vec![0u8; dw * dh * 4];

    for y in 0..h {
        let yp = (y + 1).min(h - 1);
        for x in 0..w {
            let xp = (x + 1).min(w - 1);
            let tl = read_px(src, w, x, y);
            let tr = read_px(src, w, xp, y);
            let bl = read_px(src, w, x, yp);
            let br = read_px(src, w, xp, yp);

            let dx = x * 2;
            let dy = y * 2;
            write_px(&mut dst, dw, dx, dy, tl);
            write_px(&mut dst, dw, dx + 1, dy, avg2(tl, tr));
            write_px(&mut dst, dw, dx, dy + 1, avg2(tl, bl));
            write_px(&mut dst, dw, dx + 1, dy + 1, avg2(avg2(tl, tr), avg2(bl, br)));
        }
    }
    dst
}

impl TexUpscaleHook for TexUpscaler {
    fn enabled(&self) -> bool {
        self.mode != TexUpscaleMode::Off
    }

    fn upscale(&mut self, key: TextureKey, rgba: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        if !self.enabled() {
            return None;
        }
        let w = u32::from(key.width);
        let h = u32::from(key.height);
        if w == 0 || h == 0 || w > MAX_UPSCALE_INPUT_DIM || h > MAX_UPSCALE_INPUT_DIM {
            return None;
        }
        let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if rgba.len() < expected {
            return None;
        }
        let src = &rgba[..expected];
        let pass1 = match self.filter {
            UpscaleFilter::EdgeDirected => upscale_2x_epx(src, w, h, self.color_tolerance),
            UpscaleFilter::Bilinear => upscale_2x_bilinear(src, w, h),
        };
        match self.mode {
            TexUpscaleMode::Off => None,
            TexUpscaleMode::Scale2x => Some((w * 2, h * 2, pass1)),
            TexUpscaleMode::Scale4x => {
                let pass2 = match self.filter {
                    UpscaleFilter::EdgeDirected => {
                        upscale_2x_epx(&pass1, w * 2, h * 2, self.color_tolerance)
                    }
                    UpscaleFilter::Bilinear => upscale_2x_bilinear(&pass1, w * 2, h * 2),
                };
                Some((w * 4, h * 4, pass2))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(w: u16, h: u16) -> TextureKey {
        TextureKey { vram_addr: 0, width: w, height: h, pixel_format: 0, content_hash: 1 }
    }

    #[test]
    fn off_returns_none_and_epx_smooths_diagonal_2x_and_4x() {
        // 4x4 diagonal white line on black background
        let mut tex = vec![0u8; 4 * 4 * 4];
        for i in 0..4 {
            let off = (i * 4 + i) * 4;
            tex[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
        }

        let mut off = TexUpscaler::new(TexUpscaleMode::Off);
        assert!(off.upscale(key(4, 4), &tex).is_none());

        let mut u2 = TexUpscaler::new(TexUpscaleMode::Scale2x);
        let (w2, h2, out2) = u2.upscale(key(4, 4), &tex).expect("2x upscale");
        assert_eq!((w2, h2), (8, 8));
        assert_eq!(out2.len(), 8 * 8 * 4);
        // At pixel (1, 0) which is black, West=(0,0)=white and South=(1,1)=white -> bottom-left corner smoothed!
        let smoothed = read_px(&out2, 8, 2, 1);
        assert_eq!(smoothed, [255, 255, 255, 255]);

        let mut u4 = TexUpscaler::new(TexUpscaleMode::Scale4x);
        let (w4, h4, out4) = u4.upscale(key(4, 4), &tex).expect("4x upscale");
        assert_eq!((w4, h4), (16, 16));
        assert_eq!(out4.len(), 16 * 16 * 4);
    }

    #[test]
    fn bilinear_and_bounds_safety() {
        let mut u =
            TexUpscaler::new(TexUpscaleMode::Scale2x).with_filter(UpscaleFilter::Bilinear, 0);
        // Oversized input rejected cleanly
        assert!(u.upscale(key(1024, 1024), &[]).is_none());
        // 2x1 gradient blends midpoint to ~127
        let src = [0u8, 0, 0, 255, 254, 254, 254, 255];
        let (w, h, out) = u.upscale(key(2, 1), &src).expect("bilinear 2x1");
        assert_eq!((w, h), (4, 2));
        assert_eq!(read_px(&out, 4, 1, 0)[0], 127);
    }
}
