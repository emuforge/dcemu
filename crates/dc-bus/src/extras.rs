//! Zero-cost plug-point contracts for optional extras (`Commandment 8`).
//!
//! Nothing in `crates/` depends on any crate in `extras/`. Instead, `dc-core`
//! holds optional boxed trait objects (`Option<Box<dyn ...>>`) that default to
//! `None`, guaranteeing zero overhead when extras are disabled or omitted.

use crate::traits::{MaplePort, PvrFrame, VmuLcdFrame};

/// Stable texture identity passed to texture upscale / HD pack hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureKey {
    /// Byte address in PowerVR2 VRAM (`0..8 MiB`).
    pub vram_addr: u32,
    /// Texture width in texels.
    pub width: u16,
    /// Texture height in texels.
    pub height: u16,
    /// PowerVR2 pixel format tag (`ARGB1555`, `RGB565`, `ARGB4444`, `YUV422`, `Pal4`, `Pal8`).
    pub pixel_format: u8,
    /// 64-bit content hash over decoded texels (for HD texture pack matching).
    pub content_hash: u64,
}

/// Plug point for widescreen aspect and 3D projection hacks (`dc-widescreen`).
pub trait WidescreenHook: Send {
    /// Returns whether widescreen override is currently active.
    fn enabled(&self) -> bool;
    /// Optional preferred display aspect ratio (e.g., `Some(16.0 / 9.0)`).
    fn preferred_aspect(&self) -> Option<f64>;
    /// Horizontal scale factor applied to 3D viewport / clip coordinates (`1.0` = 4:3).
    fn horizontal_scale(&self) -> f32;
}

/// Plug point for compositing live 48x32 VMU LCD screens onto the output picture
/// (`dc-vmu-overlay`).
pub trait VmuOverlayHook: Send {
    /// Returns whether the VMU LCD overlay is currently active.
    fn enabled(&self) -> bool;
    /// Composites up to 4 VMU LCD bitmaps onto `frame` in place.
    fn composite(&mut self, frame: &mut PvrFrame, lcds: &[(MaplePort, VmuLcdFrame)]);
}

/// Plug point for runtime texture upscaling filters (`dc-texupscale`).
pub trait TexUpscaleHook: Send {
    /// Returns whether texture upscaling is currently active (`scale > 1`).
    fn enabled(&self) -> bool;
    /// Upscales RGBA8888 texels `(width, height)` returning `(new_w, new_h, rgba)`
    /// or `None` to leave the texture untouched.
    fn upscale(&mut self, key: TextureKey, rgba: &[u8]) -> Option<(u32, u32, Vec<u8>)>;
}

/// Plug point for player-supplied HD texture replacement packs (`dc-hdpacks`).
pub trait HdPackHook: Send {
    /// Returns whether HD texture replacement is currently active.
    fn enabled(&self) -> bool;
    /// Looks up a replacement RGBA8888 texture by [`TextureKey`].
    fn lookup(&mut self, key: TextureKey) -> Option<(u32, u32, Vec<u8>)>;
    /// Optional notification invoked on a lookup miss with the original decoded
    /// RGBA8888 texels (used for texture-pack dumping when configured).
    fn on_miss(&mut self, _key: TextureKey, _rgba: &[u8]) {}
}

/// Collection of optional extra hooks attached to a running `dc-core` machine.
///
/// Every slot defaults to `None` (zero cost, pure hardware behavior).
#[derive(Default)]
pub struct ExtraHooks {
    /// Optional widescreen extra (`dc-widescreen`).
    pub widescreen: Option<Box<dyn WidescreenHook>>,
    /// Optional VMU LCD overlay extra (`dc-vmu-overlay`).
    pub vmu_overlay: Option<Box<dyn VmuOverlayHook>>,
    /// Optional texture upscaler extra (`dc-texupscale`).
    pub tex_upscale: Option<Box<dyn TexUpscaleHook>>,
    /// Optional HD texture pack extra (`dc-hdpacks`).
    pub hd_packs: Option<Box<dyn HdPackHook>>,
}
