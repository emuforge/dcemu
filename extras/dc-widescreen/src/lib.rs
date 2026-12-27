//! Optional 16:9 widescreen extra (`dc-widescreen`) for `dcemu`.
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
#![forbid(unsafe_code)]

use dc_bus::extras::WidescreenHook;

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "widescreen";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "Widescreen (16:9)";
/// Setting choices exposed in the flat settings list.
pub const CHOICES: &[&str] = &["Off", "16:9"];

/// Widescreen mode selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WidescreenMode {
    /// Disabled (console-native 4:3, zero cost).
    #[default]
    Off,
    /// Expand 3D horizontal viewport and request 16:9 display aspect.
    Aspect16x9,
}

impl WidescreenMode {
    /// Decodes a setting index into a [`WidescreenMode`].
    #[must_use]
    pub const fn from_setting(val: i32) -> Self {
        if val == 1 { Self::Aspect16x9 } else { Self::Off }
    }
}

/// Widescreen plug-point implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct Widescreen {
    mode: WidescreenMode,
}

impl Widescreen {
    /// Creates a new widescreen hook for `mode`.
    #[must_use]
    pub const fn new(mode: WidescreenMode) -> Self {
        Self { mode }
    }
}

impl WidescreenHook for Widescreen {
    fn enabled(&self) -> bool {
        self.mode != WidescreenMode::Off
    }

    fn preferred_aspect(&self) -> Option<f64> {
        match self.mode {
            WidescreenMode::Off => None,
            WidescreenMode::Aspect16x9 => Some(16.0 / 9.0),
        }
    }

    fn horizontal_scale(&self) -> f32 {
        match self.mode {
            WidescreenMode::Off => 1.0,
            WidescreenMode::Aspect16x9 => 0.75,
        }
    }
}
