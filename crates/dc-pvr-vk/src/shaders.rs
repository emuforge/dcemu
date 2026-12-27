//! Compiled Vulkan 1.1 SPIR-V shaders embedded at compile time.
//!
//! Regenerate with `shaders/build.sh` whenever any `.vert`, `.frag`, or `.comp`
//! source file changes.

macro_rules! shader {
    ($name:ident, $file:literal) => {
        pub(crate) const $name: &[u8] = include_bytes!(concat!("../shaders/spv/", $file, ".spv"));
    };
}

shader!(PVR_VERT, "pvr_vert");
shader!(PVR_FRAG, "pvr_frag");
shader!(OIT_CAPTURE_FRAG, "oit_capture_frag");
shader!(OIT_RESOLVE_COMP, "oit_resolve_comp");
shader!(MODVOL_VERT, "modvol_vert");
shader!(MODVOL_FRAG, "modvol_frag");
shader!(FULLSCREEN_VERT, "fullscreen_vert");
shader!(SHADOW_APPLY_FRAG, "shadow_apply_frag");
shader!(FXAA_COMP, "fxaa_comp");
shader!(PRESENT_COMP, "present_comp");

/// Converts a little-endian SPIR-V byte slice into aligned `u32` words.
#[must_use]
pub(crate) fn to_words(bytes: &[u8]) -> Vec<u32> {
    assert!(bytes.len().is_multiple_of(4), "SPIR-V binary length must be a multiple of 4");
    bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
}
