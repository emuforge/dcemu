//! Canonical Sega Dreamcast game identification for `dcemu`, `dcemu-core`,
//! `dcemu-libretro`, and `dcemu-lab`.

use std::path::Path;

use dc_bus::traits::{DiscFormat, DiscIdentity};
use dc_gdrom::{ForgeDiscSource, detect_format, iso9660::identify_disc};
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
/// `.iso`, `.zip`) or executable (`.elf`, `.bin`) at `path` strictly read-only.
///
/// # Errors
/// Returns an error if `path` cannot be opened or has an unsupported format.
pub fn identify_path(path: &Path) -> Result<DiscIdentity, String> {
    let is_zip =
        path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    let format = detect_format(path).or_else(|| is_zip.then_some(DiscFormat::Cue));
    let format =
        format.ok_or_else(|| format!("unsupported Dreamcast media file: {}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Dreamcast").to_owned();
    match format {
        DiscFormat::Elf | DiscFormat::Bin => {
            let data = std::fs::read(path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            Ok(identify_binary_bytes(&data, &stem, format))
        }
        DiscFormat::Gdi | DiscFormat::Cdi | DiscFormat::Chd | DiscFormat::Cue | DiscFormat::Iso => {
            let mut disc = ForgeDiscSource::open_start(path)?;
            let mut id = identify_disc(&mut disc, Some(format))?;
            if id.title.is_empty() {
                id.title = stem;
            }
            if id.id.is_empty() {
                id.id = sha1_hex(id.title.as_bytes());
            }
            Ok(id)
        }
    }
}
