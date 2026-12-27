//! Optional on-screen 48x32 VMU LCD overlay extra (`dc-vmu-overlay`).
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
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

/// VMU LCD overlay compositor implementing [`VmuOverlayHook`].
#[derive(Clone, Copy, Debug, Default)]
pub struct VmuOverlay {
    mode: VmuOverlayMode,
}

impl VmuOverlay {
    /// Creates a new VMU overlay hook for `mode`.
    #[must_use]
    pub const fn new(mode: VmuOverlayMode) -> Self {
        Self { mode }
    }
}

impl VmuOverlayHook for VmuOverlay {
    fn enabled(&self) -> bool {
        self.mode != VmuOverlayMode::Off
    }

    fn composite(&mut self, frame: &mut PvrFrame, lcds: &[(MaplePort, VmuLcdFrame)]) {
        if !self.enabled()
            || frame.width < VMU_LCD_WIDTH as u32
            || frame.height < VMU_LCD_HEIGHT as u32
        {
            return;
        }
        let Some((_port, lcd)) = lcds.first() else {
            return;
        };
        let scale = (frame.height / 240).clamp(1, 4);
        let draw_w = VMU_LCD_WIDTH as u32 * scale;
        let draw_h = VMU_LCD_HEIGHT as u32 * scale;
        let pad = 8 * scale;
        let (x0, y0) = match self.mode {
            VmuOverlayMode::Off => return,
            VmuOverlayMode::TopLeft => (pad, pad),
            VmuOverlayMode::TopRight => (frame.width.saturating_sub(draw_w + pad), pad),
            VmuOverlayMode::BottomLeft => (pad, frame.height.saturating_sub(draw_h + pad)),
            VmuOverlayMode::BottomRight => (
                frame.width.saturating_sub(draw_w + pad),
                frame.height.saturating_sub(draw_h + pad),
            ),
        };
        for py in 0..VMU_LCD_HEIGHT {
            for px in 0..VMU_LCD_WIDTH {
                let bit_idx = py * VMU_LCD_WIDTH + px;
                let on = ((lcd.pixels[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0;
                let color = if on { [0x1C, 0x26, 0x38, 0xFF] } else { [0x9C, 0xB8, 0x9C, 0xFF] };
                for sy in 0..scale {
                    for sx in 0..scale {
                        let fx = x0 + px as u32 * scale + sx;
                        let fy = y0 + py as u32 * scale + sy;
                        if fx < frame.width && fy < frame.height {
                            let idx = ((fy * frame.width + fx) * 4) as usize;
                            if idx + 4 <= frame.rgba.len() {
                                frame.rgba[idx..idx + 4].copy_from_slice(&color);
                            }
                        }
                    }
                }
            }
        }
    }
}
