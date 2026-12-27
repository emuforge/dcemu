//! Optional player-supplied HD texture pack extra (`dc-hdpacks`).
//!
//! Disabled by default (`Off`) with zero measurable overhead while disabled.
//! Reads texture data files only from the user's data directory; never loads
//! executable code.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use dc_bus::extras::{HdPackHook, TextureKey};

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "hd_textures";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "HD texture packs";

/// HD texture pack loader plug-point implementation.
#[derive(Clone, Debug, Default)]
pub struct HdPacks {
    enabled: bool,
    pack_dir: Option<PathBuf>,
}

impl HdPacks {
    /// Creates a new HD texture pack hook.
    #[must_use]
    pub const fn new(enabled: bool, pack_dir: Option<PathBuf>) -> Self {
        Self { enabled, pack_dir }
    }

    /// Returns the configured texture pack directory, if any.
    #[must_use]
    pub fn pack_dir(&self) -> Option<&PathBuf> {
        self.pack_dir.as_ref()
    }
}

impl HdPackHook for HdPacks {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn lookup(&mut self, _key: TextureKey) -> Option<(u32, u32, Vec<u8>)> {
        if !self.enabled {
            return None;
        }
        None
    }
}
