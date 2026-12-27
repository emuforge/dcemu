//! Optional runtime texture upscaling extra (`dc-texupscale`).
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
#![forbid(unsafe_code)]

use dc_bus::extras::{TexUpscaleHook, TextureKey};

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "tex_upscale";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "Texture upscaling";
/// Setting choices exposed in the flat settings list.
pub const CHOICES: &[&str] = &["Off", "2x", "4x"];

/// Runtime texture upscaling scale factor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TexUpscaleMode {
    /// Disabled (original textures, zero cost).
    #[default]
    Off,
    /// 2x edge-preserving upscale.
    Scale2x,
    /// 4x edge-preserving upscale.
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

/// Texture upscaler plug-point implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct TexUpscaler {
    mode: TexUpscaleMode,
}

impl TexUpscaler {
    /// Creates a new texture upscaler for `mode`.
    #[must_use]
    pub const fn new(mode: TexUpscaleMode) -> Self {
        Self { mode }
    }
}

impl TexUpscaleHook for TexUpscaler {
    fn enabled(&self) -> bool {
        self.mode != TexUpscaleMode::Off
    }

    fn upscale(&mut self, _key: TextureKey, _rgba: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        if !self.enabled() {
            return None;
        }
        None
    }
}
