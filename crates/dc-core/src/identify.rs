//! Canonical Sega Dreamcast game identification for `dcemu`, `dcemu-core`,
//! `dcemu-libretro`, and `dcemu-lab`.

use std::path::Path;

use dc_bus::traits::{DiscFormat, DiscIdentity};
use dc_gdrom::detect_format;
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

/// Identifies a Sega Dreamcast disc image or executable at `path` (read-only).
///
/// # Errors
/// Returns an error if `path` cannot be opened or has an unsupported extension.
pub fn identify_path(path: &Path) -> Result<DiscIdentity, String> {
    let format = detect_format(path)
        .ok_or_else(|| format!("unsupported Dreamcast media file: {}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Dreamcast").to_owned();
    match format {
        DiscFormat::Elf | DiscFormat::Bin => {
            let data = std::fs::read(path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            Ok(identify_binary_bytes(&data, &stem, format))
        }
        DiscFormat::Gdi | DiscFormat::Cdi | DiscFormat::Chd | DiscFormat::Cue | DiscFormat::Iso => {
            // Milestone 1 scaffold: hash the first 64 KiB until Milestone 3 GD-ROM TOC/IP.BIN
            // sector readers land, preserving strict read-only access.
            use std::io::Read;
            let mut file = std::fs::File::open(path)
                .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
            let mut buf = vec![0u8; 64 * 1024];
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            buf.truncate(n);
            Ok(DiscIdentity {
                id: sha1_hex(&buf),
                title: stem,
                format: Some(format),
                ..DiscIdentity::default()
            })
        }
    }
}
