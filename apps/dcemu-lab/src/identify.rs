//! Canonical Sega Dreamcast title identification and media discovery for `dcemu-lab`.
//!
//! Delegates all disc (`.chd`, `.gdi`, `.cdi`, `.cue`, `.iso`, `.zip`) and
//! standalone executable (`.elf`, `.bin`) identification directly to
//! `dc_core::identify::identify_path` so `apps/dcemu`, `apps/dcemu-core`,
//! `apps/dcemu-lab`, and `dcemu-compatibility/titles.json` stay in 1:1 agreement.

use std::path::{Path, PathBuf};

use dc_bus::config::Region;
use dc_bus::traits::{DiscFormat, DiscIdentity};

/// Supported file extensions (lowercase, without leading dot) for Dreamcast media.
pub(crate) const MEDIA_EXTENSIONS: &[&str] =
    &["chd", "gdi", "cdi", "cue", "iso", "zip", "elf", "bin"];

/// Canonical title identity shared across `identify`, `sweep`, `pack`, `serve`,
/// and `reload`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TitleIdentity {
    /// Permanently lowercase title identifier valid for `forge_lab::data::Title`.
    pub id: String,
    /// Lowercase release token valid for `forge_lab::data::Run::release`.
    pub release: String,
    /// Raw IP.BIN product number (e.g. `T1202N`), if present.
    pub product_number: Option<String>,
    /// Raw IP.BIN area symbols (e.g. `JUE`, `U`, `E`, `J`).
    pub area_symbols: String,
    /// Raw IP.BIN version string (e.g. `V1.001`).
    pub version: String,
    /// Raw IP.BIN boot executable filename (e.g. `1ST_READ.BIN`, `0WINCEOS.BIN`).
    pub boot_filename: String,
    /// Human-readable display label (IP.BIN title or filename stem).
    pub label: String,
    /// Detected container or executable format.
    pub format: Option<DiscFormat>,
    /// Resolved Dreamcast console region inferred from `area_symbols`.
    pub dc_region: Region,
    /// True when the title's boot filename indicates Windows CE (`0WINCEOS.BIN`).
    pub is_wince: bool,
}

impl TitleIdentity {
    /// Builds a [`TitleIdentity`] from `dc-core`'s [`DiscIdentity`] and fallback label.
    pub(crate) fn from_disc(core: DiscIdentity, fallback_name: &str) -> Self {
        let id = sanitize_word(&core.id);
        let release = release_word(&core.version);
        let product_number =
            (!core.product_number.trim().is_empty()).then(|| core.product_number.trim().to_owned());
        let dc_region = infer_region(&core.area_symbols);
        let is_wince = core.boot_filename.to_ascii_uppercase().contains("WINCE");
        let label = if core.title.trim().is_empty() {
            if !fallback_name.trim().is_empty() {
                fallback_name.trim().to_owned()
            } else {
                product_number.clone().unwrap_or_else(|| id[..id.len().min(12)].to_owned())
            }
        } else {
            core.title.trim().to_owned()
        };
        Self {
            id,
            release,
            product_number,
            area_symbols: core.area_symbols,
            version: core.version,
            boot_filename: core.boot_filename,
            label,
            format: core.format,
            dc_region,
            is_wince,
        }
    }
}

/// Converts a raw SHA-1 or identifier into a valid lowercase `forge_lab` word.
pub(crate) fn sanitize_word(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
            out.push(c);
        }
    }
    if out.is_empty() { "unknown".to_owned() } else { out }
}

/// Converts an IP.BIN version string (e.g. `V1.001`) into a valid lowercase
/// `forge_lab` release token (`[a-z0-9_-]`, length 1..=32).
pub(crate) fn release_word(version: &str) -> String {
    let mut out = String::new();
    for ch in version.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
            out.push(c);
        } else if c == '.' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() { "0".to_owned() } else { trimmed[..trimmed.len().min(32)].to_owned() }
}

/// Infers the preferred Dreamcast [`Region`] from IP.BIN `area_symbols`.
pub(crate) fn infer_region(area_symbols: &str) -> Region {
    let upper = area_symbols.to_ascii_uppercase();
    if upper.contains('U') {
        Region::Usa
    } else if upper.contains('E') {
        Region::Europe
    } else if upper.contains('J') {
        Region::Japan
    } else {
        Region::Usa
    }
}

/// Identifies a Sega Dreamcast disc image or executable at `path` strictly read-only.
pub(crate) fn identify_path(path: &Path) -> Result<TitleIdentity, String> {
    let core =
        dc_core::identify::identify_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    Ok(TitleIdentity::from_disc(core, stem))
}

/// Returns `true` if `path` has a supported Dreamcast media extension.
pub(crate) fn is_media_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| MEDIA_EXTENSIONS.iter().any(|k| ext.eq_ignore_ascii_case(k)))
}

/// Returns `true` if a file or folder name must be skipped per harness rules
/// (`[BIOS]` or `(Enhancement Chip)`).
pub(crate) fn is_skipped_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.contains("[BIOS]") || name.contains("(Enhancement Chip)")
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for path in children {
        if is_skipped_name(&path) {
            continue;
        }
        if path.is_dir() {
            collect_dir(&path, out)?;
        } else if path.is_file() && is_media_file(&path) {
            out.push(path);
        }
    }
    Ok(())
}

/// Discovers Dreamcast media files across explicit file paths and directories,
/// skipping `[BIOS]` and `(Enhancement Chip)` paths, sorted deterministically.
pub(crate) fn find_games(inputs: &[String]) -> Result<Vec<PathBuf>, String> {
    if inputs.is_empty() {
        return Err("no games; pass one or more Dreamcast files or folders".into());
    }
    let mut found = Vec::new();
    for raw in inputs {
        let path = Path::new(raw);
        if is_skipped_name(path) {
            continue;
        }
        if path.is_dir() {
            collect_dir(path, &mut found)?;
        } else if path.is_file() {
            found.push(path.to_path_buf());
        } else {
            return Err(format!("{}: no such file or directory", path.display()));
        }
    }
    found.sort();
    found.dedup();
    if found.is_empty() {
        return Err("no supported Dreamcast files found".into());
    }
    Ok(found)
}

/// Selects a deterministic, evenly stratified A-Z sample of `count` paths from
/// a sorted list (matching `forge/tools/builds.py cases --count`).
pub(crate) fn stratify_sample(mut files: Vec<PathBuf>, count: Option<usize>) -> Vec<PathBuf> {
    let Some(n) = count else {
        return files;
    };
    if n == 0 || n >= files.len() {
        return files;
    }
    if n == 1 {
        files.truncate(1);
        return files;
    }
    let step = (files.len() - 1) as f64 / (n - 1) as f64;
    (0..n).map(|i| files[(i as f64 * step).round() as usize].clone()).collect()
}
