//! Canonical Sega Dreamcast game identification for `dcemu`, `dcemu-core`,
//! `dcemu-libretro`, and `dcemu-lab`.

use std::path::Path;

use dc_bus::traits::{DiscFormat, DiscIdentity};
use dc_gdrom::identify_opened;
use sha1::{Digest, Sha1};

/// Computes a lowercase 40-character SHA-1 hex digest over `bytes`.
#[must_use]
pub fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Identifies a standalone Dreamcast executable (`.elf` / `.bin`) from bytes.
#[must_use]
pub fn identify_binary_bytes(bytes: &[u8], name: &str, format: DiscFormat) -> DiscIdentity {
    DiscIdentity {
        id: sha1_hex(bytes),
        title: name.to_owned(),
        format: Some(format),
        ..DiscIdentity::default()
    }
}

/// Identifies a Sega Dreamcast disc image (`.gdi`, `.cdi`, `.chd`, `.cue`,
/// `.iso`, `.zip`) or executable (`.elf`, `.bin`) at `path` strictly read-only,
/// supporting local paths as well as `forge_disc::opened` virtual/SAF streams.
///
/// # Errors
/// Returns an error if `path` cannot be opened or has an unsupported format.
pub fn identify_path(path: &Path) -> Result<DiscIdentity, String> {
    identify_opened(path)
}
