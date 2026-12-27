//! Optional widescreen (`16:9` / `21:9`) extra (`dc-widescreen`) for `dcemu`.
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
//! Expands 3D horizontal clip/viewport coordinates around screen center while
//! offering an optional 2D-layer / near-plane safety threshold so HUD elements
//! remain cleanly aligned.
#![forbid(unsafe_code)]

use dc_bus::extras::WidescreenHook;

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "widescreen";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "Widescreen (16:9)";
/// Setting choices exposed in the flat settings list.
pub const CHOICES: &[&str] = &["Off", "16:9", "21:9"];

/// Standard Dreamcast native 4:3 aspect ratio.
pub const NATIVE_ASPECT: f64 = 4.0 / 3.0;
/// 16:9 widescreen aspect ratio.
pub const ASPECT_16_9: f64 = 16.0 / 9.0;
/// 21:9 ultrawide aspect ratio.
pub const ASPECT_21_9: f64 = 21.0 / 9.0;

/// Widescreen mode selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WidescreenMode {
    /// Disabled (console-native 4:3, zero cost).
    #[default]
    Off,
    /// Expand 3D horizontal viewport and request 16:9 display aspect.
    Aspect16x9,
    /// Expand 3D horizontal viewport and request 21:9 display aspect.
    Aspect21x9,
}

impl WidescreenMode {
    /// Decodes a setting index into a [`WidescreenMode`].
    #[must_use]
    pub const fn from_setting(val: i32) -> Self {
        match val {
            1 => Self::Aspect16x9,
            2 => Self::Aspect21x9,
            _ => Self::Off,
        }
    }
}

/// Widescreen plug-point implementation with 3D viewport expansion and 2D/HUD
/// near-plane protection heuristics.
#[derive(Clone, Copy, Debug)]
pub struct Widescreen {
    mode: WidescreenMode,
    /// When true, vertices whose `1/W` exceeds `hud_inv_w_threshold` (typically
    /// orthographic 2D UI overlays drawn at `z/inv_w >= 1.0`) are left at 4:3
    /// scale centered horizontally instead of stretched.
    preserve_2d_hud: bool,
    /// `1/W` threshold above which a vertex is treated as a 2D overlay layer.
    hud_inv_w_threshold: f32,
}

impl Default for Widescreen {
    fn default() -> Self {
        Self::new(WidescreenMode::Off)
    }
}

impl Widescreen {
    /// Creates a new widescreen hook for `mode` with 2D HUD preservation enabled.
    #[must_use]
    pub const fn new(mode: WidescreenMode) -> Self {
        Self { mode, preserve_2d_hud: true, hud_inv_w_threshold: 0.999 }
    }

    /// Configures 2D HUD / near-plane preservation heuristic.
    #[must_use]
    pub const fn with_hud_preservation(mut self, preserve: bool, inv_w_threshold: f32) -> Self {
        self.preserve_2d_hud = preserve;
        self.hud_inv_w_threshold = inv_w_threshold;
        self
    }

    /// Returns the active [`WidescreenMode`].
    #[must_use]
    pub const fn mode(&self) -> WidescreenMode {
        self.mode
    }

    /// Transforms a screen-space X coordinate around `viewport_width * 0.5`
    /// using the active widescreen ratio.
    ///
    /// - When disabled, returns `x` unchanged.
    /// - For 3D vertices, scales `(x - center)` inward by `horizontal_scale()`
    ///   so that stretching the rendered framebuffer to 16:9 / 21:9 produces
    ///   geometrically undistorted widescreen FOV.
    /// - When `is_2d_layer` is true (or `preserve_2d_hud` triggers on `inv_w`),
    ///   also pillarboxes the 2D element cleanly to native 4:3 proportions in
    ///   the center of the screen so HUD icons stay round rather than stretched.
    #[inline]
    #[must_use]
    pub fn transform_vertex_x(
        &self,
        x: f32,
        inv_w: f32,
        viewport_width: f32,
        is_2d_layer: bool,
    ) -> f32 {
        if !self.enabled() {
            return x;
        }
        let is_hud = is_2d_layer || inv_w >= self.hud_inv_w_threshold;
        if is_hud && !self.preserve_2d_hud {
            return x;
        }
        let scale = self.horizontal_scale();
        let center = viewport_width * 0.5;
        center + (x - center) * scale
    }

    /// Expands a 4:3 scissor / clip rectangle `[x_min, x_max]` so 3D geometry
    /// outside the original 4:3 frustum edges is not clipped off when rendering
    /// widescreen.
    #[inline]
    #[must_use]
    pub fn expand_clip_x(&self, x_min: f32, x_max: f32, viewport_width: f32) -> (f32, f32) {
        if !self.enabled() {
            return (x_min, x_max);
        }
        // Full-width clip rects expand to full framebuffer width; partial clip
        // rects map through the same center-relative horizontal scale.
        if x_min <= 1.0 && x_max >= viewport_width - 1.0 {
            (0.0, viewport_width)
        } else {
            let scale = self.horizontal_scale();
            let center = viewport_width * 0.5;
            (center + (x_min - center) * scale, center + (x_max - center) * scale)
        }
    }
}

impl WidescreenHook for Widescreen {
    fn enabled(&self) -> bool {
        self.mode != WidescreenMode::Off
    }

    fn preferred_aspect(&self) -> Option<f64> {
        match self.mode {
            WidescreenMode::Off => None,
            WidescreenMode::Aspect16x9 => Some(ASPECT_16_9),
            WidescreenMode::Aspect21x9 => Some(ASPECT_21_9),
        }
    }

    fn horizontal_scale(&self) -> f32 {
        match self.mode {
            WidescreenMode::Off => 1.0,
            WidescreenMode::Aspect16x9 => (NATIVE_ASPECT / ASPECT_16_9) as f32,
            WidescreenMode::Aspect21x9 => (NATIVE_ASPECT / ASPECT_21_9) as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_is_noop_and_16_9_and_21_9_scale_around_center() {
        let off = Widescreen::new(WidescreenMode::Off);
        assert!(!off.enabled());
        assert_eq!(off.preferred_aspect(), None);
        assert_eq!(off.horizontal_scale(), 1.0);
        assert_eq!(off.transform_vertex_x(100.0, 0.2, 640.0, false), 100.0);

        let w16 = Widescreen::new(WidescreenMode::Aspect16x9);
        assert!(w16.enabled());
        assert!((w16.preferred_aspect().unwrap() - 16.0 / 9.0).abs() < 1e-6);
        assert!((w16.horizontal_scale() - 0.75).abs() < 1e-6);
        // Center stays fixed at 320.0; left edge 0.0 moves inward to 80.0; right 640.0 -> 560.0
        assert!((w16.transform_vertex_x(320.0, 0.2, 640.0, false) - 320.0).abs() < 1e-4);
        assert!((w16.transform_vertex_x(0.0, 0.2, 640.0, false) - 80.0).abs() < 1e-4);
        assert!((w16.transform_vertex_x(640.0, 0.2, 640.0, false) - 560.0).abs() < 1e-4);

        let (c0, c1) = w16.expand_clip_x(0.0, 640.0, 640.0);
        assert_eq!((c0, c1), (0.0, 640.0));

        let w21 = Widescreen::new(WidescreenMode::Aspect21x9);
        assert!((w21.horizontal_scale() - (4.0 / 7.0)).abs() < 1e-5);
    }
}
