//! Optional on-screen 48x32 VMU LCD overlay extra (`dc-vmu-overlay`).
//!
//! Composites active Port A-D [`VmuLcdFrame`] bitmaps onto an RGBA8888 output
//! framebuffer with crisp integer scaling, authentic green-tinted LCD or
//! monochrome palette, subtle bezel, and configurable opacity. Disabled by
//! default (`Off`) with zero measurable overhead while disabled or blank.
#![forbid(unsafe_code)]

use dc_bus::extras::VmuOverlayHook;
use dc_bus::traits::{MaplePort, PvrFrame, VMU_LCD_HEIGHT, VMU_LCD_WIDTH, VmuLcdFrame};

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "vmu_overlay";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "VMU LCD overlay";
/// Setting choices exposed in the flat settings list.
pub const CHOICES: &[&str] = &["Off", "Top-Left", "Top-Right", "Bottom-Left", "Bottom-Right"];

/// Corner placement for the VMU LCD overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VmuOverlayMode {
    /// Disabled (zero cost).
    #[default]
    Off,
    /// Top-left corner of the picture.
    TopLeft,
    /// Top-right corner of the picture.
    TopRight,
    /// Bottom-left corner of the picture.
    BottomLeft,
    /// Bottom-right corner of the picture.
    BottomRight,
}

impl VmuOverlayMode {
    /// Decodes a setting index into a [`VmuOverlayMode`].
    #[must_use]
    pub const fn from_setting(val: i32) -> Self {
        match val {
            1 => Self::TopLeft,
            2 => Self::TopRight,
            3 => Self::BottomLeft,
            4 => Self::BottomRight,
            _ => Self::Off,
        }
    }
}

/// Visual color theme for the VMU monochrome LCD overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VmuPalette {
    /// Classic Dreamcast olive-green reflective LCD (`#9EB89A` bg, `#1B2638` fg).
    #[default]
    ClassicGreen,
    /// Crisp high-contrast monochrome (`#DCDFE4` bg, `#181C24` fg).
    Monochrome,
}

impl VmuPalette {
    const fn colors(self) -> ([u8; 3], [u8; 3], [u8; 3]) {
        match self {
            // (pixel_off_bg, pixel_on_fg, bezel_border)
            Self::ClassicGreen => ([0x9E, 0xB8, 0x9A], [0x1B, 0x26, 0x38], [0x3A, 0x46, 0x52]),
            Self::Monochrome => ([0xDC, 0xDF, 0xE4], [0x18, 0x1C, 0x24], [0x48, 0x4E, 0x58]),
        }
    }
}

/// VMU LCD overlay compositor implementing [`VmuOverlayHook`].
#[derive(Clone, Copy, Debug)]
pub struct VmuOverlay {
    mode: VmuOverlayMode,
    palette: VmuPalette,
    /// Alpha blend opacity (`0` = transparent, `255` = fully opaque, default `224`).
    opacity: u8,
    /// When `false` (default), VMUs that have never received a non-blank LCD write
    /// (`revision == 0`) are skipped for zero clutter and zero cost.
    show_blank: bool,
}

impl Default for VmuOverlay {
    fn default() -> Self {
        Self::new(VmuOverlayMode::Off)
    }
}

impl VmuOverlay {
    /// Creates a new VMU overlay hook for `mode`.
    #[must_use]
    pub const fn new(mode: VmuOverlayMode) -> Self {
        Self { mode, palette: VmuPalette::ClassicGreen, opacity: 224, show_blank: false }
    }

    /// Configures palette, opacity (`0..=255`), and whether blank VMUs are drawn.
    #[must_use]
    pub const fn with_style(mut self, palette: VmuPalette, opacity: u8, show_blank: bool) -> Self {
        self.palette = palette;
        self.opacity = opacity;
        self.show_blank = show_blank;
        self
    }

    /// Returns the active placement mode.
    #[must_use]
    pub const fn mode(&self) -> VmuOverlayMode {
        self.mode
    }
}

#[inline]
fn blend_pixel(dst: &mut [u8], rgb: [u8; 3], alpha: u8) {
    if alpha == 255 {
        dst[0] = rgb[0];
        dst[1] = rgb[1];
        dst[2] = rgb[2];
        dst[3] = 0xFF;
    } else if alpha > 0 {
        let a = u16::from(alpha);
        let inv = 255u16 - a;
        dst[0] = ((u16::from(rgb[0]) * a + u16::from(dst[0]) * inv) / 255) as u8;
        dst[1] = ((u16::from(rgb[1]) * a + u16::from(dst[1]) * inv) / 255) as u8;
        dst[2] = ((u16::from(rgb[2]) * a + u16::from(dst[2]) * inv) / 255) as u8;
        dst[3] = 0xFF;
    }
}

impl VmuOverlayHook for VmuOverlay {
    fn enabled(&self) -> bool {
        self.mode != VmuOverlayMode::Off
    }

    fn composite(&mut self, frame: &mut PvrFrame, lcds: &[(MaplePort, VmuLcdFrame)]) {
        if !self.enabled() || self.opacity == 0 {
            return;
        }
        let scale = (frame.height / 240).clamp(1, 4);
        let bezel = 2 * scale;
        let inner_w = VMU_LCD_WIDTH as u32 * scale;
        let inner_h = VMU_LCD_HEIGHT as u32 * scale;
        let box_w = inner_w + bezel * 2;
        let box_h = inner_h + bezel * 2;
        let margin = 8 * scale;
        let gap = 6 * scale;

        if frame.width < box_w + margin || frame.height < box_h + margin {
            return;
        }

        let visible: Vec<&VmuLcdFrame> = lcds
            .iter()
            .filter_map(|(_port, lcd)| {
                let has_content = lcd.revision > 0 || lcd.pixels.iter().any(|&b| b != 0);
                (self.show_blank || has_content).then_some(lcd)
            })
            .take(4)
            .collect();
        if visible.is_empty() {
            return;
        }

        let (bg, fg, border) = self.palette.colors();
        let stride = (frame.width as usize) * 4;

        for (slot_idx, lcd) in visible.iter().enumerate() {
            let idx = slot_idx as u32;
            let (bx, by) = match self.mode {
                VmuOverlayMode::Off => return,
                VmuOverlayMode::TopLeft => (margin + idx * (box_w + gap), margin),
                VmuOverlayMode::TopRight => {
                    let right_edge = frame.width.saturating_sub(margin + box_w);
                    (right_edge.saturating_sub(idx * (box_w + gap)), margin)
                }
                VmuOverlayMode::BottomLeft => {
                    let bottom_edge = frame.height.saturating_sub(margin + box_h);
                    (margin + idx * (box_w + gap), bottom_edge)
                }
                VmuOverlayMode::BottomRight => {
                    let right_edge = frame.width.saturating_sub(margin + box_w);
                    let bottom_edge = frame.height.saturating_sub(margin + box_h);
                    (right_edge.saturating_sub(idx * (box_w + gap)), bottom_edge)
                }
            };
            if bx + box_w > frame.width || by + box_h > frame.height {
                continue;
            }

            // Draw subtle 2*scale bezel around the 48x32 LCD panel.
            for dy in 0..box_h {
                let fy = (by + dy) as usize;
                let row_base = fy * stride;
                let is_y_border = dy < bezel || dy >= box_h - bezel;
                for dx in 0..box_w {
                    if is_y_border || dx < bezel || dx >= box_w - bezel {
                        let off = row_base + ((bx + dx) as usize) * 4;
                        if off + 4 <= frame.rgba.len() {
                            blend_pixel(&mut frame.rgba[off..off + 4], border, self.opacity);
                        }
                    }
                }
            }

            // Draw scaled 48x32 1bpp monochrome LCD pixels.
            let x0 = bx + bezel;
            let y0 = by + bezel;
            for py in 0..VMU_LCD_HEIGHT {
                for px in 0..VMU_LCD_WIDTH {
                    let bit_idx = py * VMU_LCD_WIDTH + px;
                    let on = ((lcd.pixels[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0;
                    let rgb = if on { fg } else { bg };
                    for sy in 0..scale {
                        let fy = (y0 + py as u32 * scale + sy) as usize;
                        let row_base = fy * stride;
                        for sx in 0..scale {
                            let fx = (x0 + px as u32 * scale + sx) as usize;
                            let off = row_base + fx * 4;
                            if off + 4 <= frame.rgba.len() {
                                blend_pixel(&mut frame.rgba[off..off + 4], rgb, self.opacity);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_and_blank_skip_work_and_active_lcd_composites_cleanly() {
        let mut frame = PvrFrame { width: 640, height: 480, rgba: vec![0x10; 640 * 480 * 4] };
        let blank_lcd = VmuLcdFrame::default();

        // Off mode does zero work
        let mut off = VmuOverlay::new(VmuOverlayMode::Off);
        off.composite(&mut frame, &[(MaplePort::A, blank_lcd)]);
        assert!(frame.rgba.iter().all(|&b| b == 0x10));

        // Enabled mode skips blank uninitialized VMUs by default
        let mut ov = VmuOverlay::new(VmuOverlayMode::TopLeft).with_style(
            VmuPalette::ClassicGreen,
            255,
            false,
        );
        ov.composite(&mut frame, &[(MaplePort::A, blank_lcd)]);
        assert!(frame.rgba.iter().all(|&b| b == 0x10));

        // Active VMU with top-left pixel set renders bezel + dark fg pixel
        let mut active = VmuLcdFrame { pixels: [0; 192], revision: 1 };
        active.pixels[0] = 0x80; // pixel (0, 0) ON
        ov.composite(&mut frame, &[(MaplePort::A, active)]);

        // Scale at 480p = 2, margin = 16, bezel = 4 -> inner (0,0) starts at (20, 20)
        let px_off = (20 * 640 + 20) * 4;
        assert_eq!(&frame.rgba[px_off..px_off + 3], &[0x1B, 0x26, 0x38]);
        // Pixel (1, 0) is OFF -> classic green bg at (22, 20)
        let bg_off = (20 * 640 + 22) * 4;
        assert_eq!(&frame.rgba[bg_off..bg_off + 3], &[0x9E, 0xB8, 0x9A]);
        // Bezel at (16, 16)
        let bz_off = (16 * 640 + 16) * 4;
        assert_eq!(&frame.rgba[bz_off..bz_off + 3], &[0x3A, 0x46, 0x52]);
    }
}
