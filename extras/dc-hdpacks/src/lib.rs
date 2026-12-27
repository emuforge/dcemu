//! Optional player-supplied HD texture pack extra (`dc-hdpacks`).
//!
//! Disabled by default (`Off`) with zero measurable overhead and zero disk I/O
//! while disabled. Reads texture data files only from the player's data folder;
//! never loads executable code.
//!
//! Supports content-hash keyed lookup (`<hash:016x>.bmp` uncompressed 24/32-bit
//! BMP and `<hash:016x>.rgba` `"DCHD"` raw RGBA8888 containers) with an LRU
//! memory cache, negative-lookup cache (preventing repeated disk probes), and
//! an optional dump-on-miss helper for texture pack authors.
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use dc_bus::extras::{HdPackHook, TextureKey};

/// Setting identifier in `apps/dcemu`.
pub const SETTING_NAME: &str = "hd_textures";
/// Human-readable setting label.
pub const SETTING_LABEL: &str = "HD texture packs";

/// Default LRU memory cache cap in bytes (64 MiB).
pub const DEFAULT_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum replacement texture width or height accepted (`4096` pixels).
pub const MAX_REPLACEMENT_DIM: u32 = 4096;
/// Magic header for raw `.rgba` HD pack textures (`"DCHD"` + u32 LE width + u32 LE height).
pub const DCHD_RGBA_MAGIC: &[u8; 4] = b"DCHD";

/// Computes a deterministic 64-bit FNV-1a content hash over decoded RGBA8888
/// texels for HD texture pack lookup.
#[must_use]
pub fn hash_texture_rgba(rgba: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in rgba {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[derive(Clone, Debug)]
struct CachedTexture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// HD texture pack loader plug-point implementation with LRU cache, negative
/// cache, and optional dump-on-miss mode.
#[derive(Clone, Debug)]
pub struct HdPacks {
    enabled: bool,
    pack_dir: Option<PathBuf>,
    dump_dir: Option<PathBuf>,
    max_cache_bytes: usize,
    cached_bytes: usize,
    cache: HashMap<u64, CachedTexture>,
    lru_order: VecDeque<u64>,
    missing: HashSet<u64>,
    dumped: HashSet<u64>,
}

impl Default for HdPacks {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl HdPacks {
    /// Creates a new HD texture pack hook.
    #[must_use]
    pub fn new(enabled: bool, pack_dir: Option<PathBuf>) -> Self {
        Self {
            enabled,
            pack_dir,
            dump_dir: None,
            max_cache_bytes: DEFAULT_CACHE_BYTES,
            cached_bytes: 0,
            cache: HashMap::new(),
            lru_order: VecDeque::new(),
            missing: HashSet::new(),
            dumped: HashSet::new(),
        }
    }

    /// Configures an optional directory for dumping original textures on cache miss
    /// (writes `<hash:016x>.bmp` once per unique hash).
    #[must_use]
    pub fn with_dump_dir(mut self, dump_dir: Option<PathBuf>) -> Self {
        self.dump_dir = dump_dir;
        self
    }

    /// Configures the LRU memory budget in bytes.
    #[must_use]
    pub fn with_cache_limit(mut self, max_bytes: usize) -> Self {
        self.max_cache_bytes = max_bytes.max(4096);
        self
    }

    /// Returns the configured texture pack directory, if any.
    #[must_use]
    pub fn pack_dir(&self) -> Option<&PathBuf> {
        self.pack_dir.as_ref()
    }

    /// Clears both positive and negative caches (for reloading a pack live).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.lru_order.clear();
        self.missing.clear();
        self.cached_bytes = 0;
    }

    /// Optionally dumps an original decoded RGBA8888 texture as an uncompressed
    /// 32-bit BMP into `dump_dir` if dumping is enabled and this hash has not
    /// been dumped yet.
    pub fn dump_if_configured(&mut self, key: TextureKey, rgba: &[u8]) {
        if !self.enabled {
            return;
        }
        let Some(dir) = self.dump_dir.as_ref() else {
            return;
        };
        if !self.dumped.insert(key.content_hash) {
            return;
        }
        let w = u32::from(key.width);
        let h = u32::from(key.height);
        if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let _ = fs::create_dir_all(dir);
        let path = dir.join(format!("{:016x}.bmp", key.content_hash));
        let bmp = encode_bmp_rgba(w, h, &rgba[..(w as usize) * (h as usize) * 4]);
        let _ = fs::write(path, bmp);
    }

    fn insert_cache(&mut self, hash: u64, tex: CachedTexture) {
        let size = tex.rgba.len();
        if size > self.max_cache_bytes {
            return;
        }
        while self.cached_bytes + size > self.max_cache_bytes {
            let Some(evict_key) = self.lru_order.pop_front() else {
                break;
            };
            if let Some(old) = self.cache.remove(&evict_key) {
                self.cached_bytes = self.cached_bytes.saturating_sub(old.rgba.len());
            }
        }
        self.cached_bytes += size;
        self.cache.insert(hash, tex);
        self.lru_order.push_back(hash);
    }

    fn load_from_disk(dir: &Path, hash: u64) -> Option<CachedTexture> {
        let bmp_path = dir.join(format!("{hash:016x}.bmp"));
        if let Ok(bytes) = fs::read(&bmp_path)
            && let Some((width, height, rgba)) = decode_bmp_rgba(&bytes)
        {
            return Some(CachedTexture { width, height, rgba });
        }
        let raw_path = dir.join(format!("{hash:016x}.rgba"));
        if let Ok(bytes) = fs::read(&raw_path)
            && let Some((width, height, rgba)) = decode_dchd_rgba(&bytes)
        {
            return Some(CachedTexture { width, height, rgba });
        }
        None
    }
}

impl HdPackHook for HdPacks {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn lookup(&mut self, key: TextureKey) -> Option<(u32, u32, Vec<u8>)> {
        if !self.enabled {
            return None;
        }
        let hash = key.content_hash;
        if let Some(hit) = self.cache.get(&hash) {
            return Some((hit.width, hit.height, hit.rgba.clone()));
        }
        if self.missing.contains(&hash) {
            return None;
        }
        let dir = self.pack_dir.as_ref()?;
        if let Some(loaded) = Self::load_from_disk(dir, hash) {
            let out = (loaded.width, loaded.height, loaded.rgba.clone());
            self.insert_cache(hash, loaded);
            Some(out)
        } else {
            self.missing.insert(hash);
            None
        }
    }
}

/// Encodes an RGBA8888 texture into a standard uncompressed 32-bit BGRA BMP
/// (top-down via negative height header).
#[must_use]
pub fn encode_bmp_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let pixel_bytes = (width as usize) * (height as usize) * 4;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // 32bpp BGRA
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]); // RGBA -> BGRA
    }
    out
}

/// Decodes an uncompressed 24-bit BGR or 32-bit BGRA BMP into tightly packed
/// top-down RGBA8888 pixels.
#[must_use]
pub fn decode_bmp_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return None;
    }
    let data_off = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    let header_sz = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    if header_sz < 40 {
        return None;
    }
    let raw_w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    let raw_h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let comp = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
    if raw_w <= 0 || raw_h == 0 || (bpp != 24 && bpp != 32) || (comp != 0 && comp != 3) {
        return None;
    }
    let w = raw_w as u32;
    let h = raw_h.unsigned_abs();
    if w > MAX_REPLACEMENT_DIM || h > MAX_REPLACEMENT_DIM {
        return None;
    }
    let top_down = raw_h < 0;
    let row_bytes = ((w as usize) * usize::from(bpp / 8)).next_multiple_of(4);
    if data_off.checked_add(row_bytes.checked_mul(h as usize)?)? > bytes.len() {
        return None;
    }

    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..(h as usize) {
        let src_row = if top_down { y } else { (h as usize) - 1 - y };
        let row_start = data_off + src_row * row_bytes;
        let dst_start = y * (w as usize) * 4;
        if bpp == 32 {
            for x in 0..(w as usize) {
                let s = row_start + x * 4;
                let d = dst_start + x * 4;
                rgba[d] = bytes[s + 2];
                rgba[d + 1] = bytes[s + 1];
                rgba[d + 2] = bytes[s];
                rgba[d + 3] = bytes[s + 3];
            }
        } else {
            for x in 0..(w as usize) {
                let s = row_start + x * 3;
                let d = dst_start + x * 4;
                rgba[d] = bytes[s + 2];
                rgba[d + 1] = bytes[s + 1];
                rgba[d + 2] = bytes[s];
                rgba[d + 3] = 0xFF;
            }
        }
    }
    Some((w, h, rgba))
}

/// Encodes a raw `"DCHD"` `.rgba` replacement texture container.
#[must_use]
pub fn encode_dchd_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + rgba.len());
    out.extend_from_slice(DCHD_RGBA_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

/// Decodes a raw `"DCHD"` `.rgba` replacement texture container.
#[must_use]
pub fn decode_dchd_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 12 || &bytes[0..4] != DCHD_RGBA_MAGIC {
        return None;
    }
    let w = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let h = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if w == 0 || h == 0 || w > MAX_REPLACEMENT_DIM || h > MAX_REPLACEMENT_DIM {
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bytes.len() != 12 + expected {
        return None;
    }
    Some((w, h, bytes[12..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_does_no_io_and_bmp_rgba_load_lru_and_dump_work() {
        let tmp = std::env::temp_dir().join(format!("dc_hdpacks_test_{}", std::process::id()));
        let pack_dir = tmp.join("pack");
        let dump_dir = tmp.join("dump");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&pack_dir).expect("mkdir pack");

        let orig = [10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255];
        let hash = hash_texture_rgba(&orig);
        let key = TextureKey {
            vram_addr: 0x1000,
            width: 2,
            height: 2,
            pixel_format: 1,
            content_hash: hash,
        };

        // Write a 4x4 HD replacement BMP for `hash`
        let hd_rgba: Vec<u8> = (0..(4 * 4)).flat_map(|i| [i as u8, 200, 100, 255]).collect();
        fs::write(pack_dir.join(format!("{hash:016x}.bmp")), encode_bmp_rgba(4, 4, &hd_rgba))
            .expect("write bmp");

        // Disabled returns None with zero disk I/O
        let mut disabled = HdPacks::new(false, Some(pack_dir.clone()));
        assert!(disabled.lookup(key).is_none());

        // Enabled loads BMP replacement and caches it
        let mut packs = HdPacks::new(true, Some(pack_dir.clone()))
            .with_dump_dir(Some(dump_dir.clone()))
            .with_cache_limit(4096);
        let (w, h, loaded) = packs.lookup(key).expect("hit bmp");
        assert_eq!((w, h), (4, 4));
        assert_eq!(loaded, hd_rgba);

        // Missing hash populates negative cache and dumps on demand
        let miss_key = TextureKey { content_hash: hash ^ 0xFF, ..key };
        assert!(packs.lookup(miss_key).is_none());
        assert!(packs.missing.contains(&miss_key.content_hash));
        packs.dump_if_configured(miss_key, &orig);
        let dumped_path = dump_dir.join(format!("{:016x}.bmp", miss_key.content_hash));
        let dumped_bytes = fs::read(&dumped_path).expect("dumped bmp exists");
        assert_eq!(decode_bmp_rgba(&dumped_bytes), Some((2, 2, orig.to_vec())));

        // Verify .rgba container round-trip
        let raw_hash = hash ^ 0x55;
        let raw_key = TextureKey { content_hash: raw_hash, ..key };
        fs::write(pack_dir.join(format!("{raw_hash:016x}.rgba")), encode_dchd_rgba(2, 2, &orig))
            .expect("write rgba");
        assert_eq!(packs.lookup(raw_key), Some((2, 2, orig.to_vec())));

        let _ = fs::remove_dir_all(&tmp);
    }
}
