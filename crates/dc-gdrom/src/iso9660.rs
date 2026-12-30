//! Clean-room ECMA-119 (ISO 9660) file system reader, Sega Dreamcast `IP.BIN`
//! header extraction, and canonical SHA-1 title identification.
//!
//! Reference: ECMA-119 (ISO 9660) clauses 6.2, 8.4, and 9.1; Marcus Comstedt's
//! Dreamcast programming documentation (`mc.pp.se/dc/`); FIPS 180-4 SHA-1.

use dc_bus::traits::{DiscFormat, DiscIdentity, DiscKind, DiscSource};

/// Standard GD-ROM High-Density Area starting FAD (`LBA 45,000 + 150`).
pub const GD_HD_START_FAD: u32 = 45_150;

/// Sector offset of the ECMA-119 Primary Volume Descriptor within a session.
const PVD_SECTOR_OFFSET: u32 = 16;

/// Size in bytes of one ISO 9660 logical data sector.
const SECTOR_DATA_SIZE: usize = 2048;

/// Clean-room FIPS 180-4 SHA-1 digest returning 40 lowercase hex characters.
#[must_use]
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp =
                a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

/// Returns the boot data session's starting FAD (`45150` for GD-ROM Track 3, or
/// the last data track's start FAD for MIL-CD / CD-ROM).
#[must_use]
pub fn boot_session_start_fad(disc: &dyn DiscSource) -> Option<u32> {
    let tracks = disc.tracks();
    if disc.kind() == DiscKind::GdRom
        && let Some(t3) = tracks.iter().find(|t| t.high_density && t.is_data)
    {
        return Some(t3.start_fad);
    }
    // For multi-session MIL-CD / CDI, boot data is on the last session's first data track
    // (or track 1 on single-session CD-ROM).
    let mut best: Option<u32> = None;
    for t in tracks {
        if t.is_data {
            best = Some(t.start_fad);
        }
    }
    best
}

/// Returns `true` when the 256-byte `IP.BIN` header marks a Windows CE title
/// (peripherals bit 0 set or boot filename equal to `0WINCEOS.BIN`).
#[must_use]
pub fn is_wince_ip_bin(header: &[u8]) -> bool {
    if header.len() < 0x70 {
        return false;
    }
    let boot = String::from_utf8_lossy(&header[0x60..0x70]).trim().to_ascii_uppercase();
    if boot.contains("WINCE") {
        return true;
    }
    let periph = String::from_utf8_lossy(&header[0x38..0x40]).trim().to_owned();
    u32::from_str_radix(&periph, 16).is_ok_and(|flags| (flags & 1) != 0)
}

/// Parses a 256-byte `IP.BIN` header slice into a [`DiscIdentity`] (without computing `id`).
///
/// # Errors
/// Returns an error if `header` is shorter than 256 bytes or does not begin with
/// `"SEGA SEGAKATANA"`.
pub fn parse_ip_bin_header(header: &[u8]) -> Result<DiscIdentity, String> {
    if header.len() < 256 {
        return Err("IP.BIN header is shorter than 256 bytes".into());
    }
    if !header.starts_with(b"SEGA SEGAKATANA") {
        return Err("IP.BIN missing SEGA SEGAKATANA hardware identifier".into());
    }
    let trim = |range: std::ops::Range<usize>| -> String {
        String::from_utf8_lossy(&header[range])
            .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0')
            .to_owned()
    };
    Ok(DiscIdentity {
        id: String::new(),
        area_symbols: trim(0x30..0x38),
        peripherals: trim(0x38..0x40),
        product_number: trim(0x40..0x4A),
        version: trim(0x4A..0x50),
        release_date: trim(0x50..0x58),
        boot_filename: trim(0x60..0x70),
        title: trim(0x80..0x100),
        format: None,
    })
}

/// Reads the 16-sector (32 KiB) `IP.BIN` bootstrap from the disc's boot data session
/// and returns `(ip_bin_bytes, session_start_fad)`.
///
/// # Errors
/// Returns an error if the disc has no data track or sector reads fail.
pub fn read_ip_bin(disc: &mut dyn DiscSource) -> Result<(Vec<u8>, u32), String> {
    let start_fad =
        boot_session_start_fad(disc).ok_or_else(|| "disc has no bootable data track".to_owned())?;
    let mut ip_bin = vec![0u8; 16 * SECTOR_DATA_SIZE];
    let mut sec = [0u8; SECTOR_DATA_SIZE];
    for i in 0..16u32 {
        disc.read_sector_data(start_fad + i, &mut sec)?;
        let off = i as usize * SECTOR_DATA_SIZE;
        ip_bin[off..off + SECTOR_DATA_SIZE].copy_from_slice(&sec);
    }
    Ok((ip_bin, start_fad))
}

/// Extracts canonical [`DiscIdentity`] from a mounted Dreamcast [`DiscSource`] by
/// reading `IP.BIN` at the boot data track and hashing its canonical header bytes.
///
/// # Errors
/// Returns an error if `IP.BIN` cannot be read or lacks the Dreamcast magic header.
pub fn identify_disc(
    disc: &mut dyn DiscSource,
    format: Option<DiscFormat>,
) -> Result<DiscIdentity, String> {
    let start_fad =
        boot_session_start_fad(disc).ok_or_else(|| "disc has no bootable data track".to_owned())?;
    let mut first_sector = [0u8; SECTOR_DATA_SIZE];
    disc.read_sector_data(start_fad, &mut first_sector)?;
    let mut id = parse_ip_bin_header(&first_sector[..256])?;
    id.id = sha1_hex(&first_sector[..256]);
    id.format = format;
    Ok(id)
}

/// One entry in an ECMA-119 (ISO 9660) directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoFileEntry {
    /// File or directory name (version suffix `;1` stripped).
    pub name: String,
    /// Starting logical block address (LBA; Dreamcast `FAD = lba + 150`).
    pub lba: u32,
    /// Byte length of the file or directory extent.
    pub size: u32,
    /// `true` when this entry is a subdirectory (ECMA-119 file flags bit 1).
    pub is_dir: bool,
}

/// Parsed ECMA-119 (ISO 9660) Primary Volume Descriptor for a Dreamcast disc session.
#[derive(Clone, Debug)]
pub struct Iso9660Volume {
    /// Volume identifier string from PVD bytes `40..72`.
    pub volume_id: String,
    /// Volume space size in logical blocks.
    pub volume_blocks: u32,
    /// Logical block size in bytes (always `2048` on Dreamcast discs).
    pub block_size: u16,
    /// Root directory starting LBA.
    pub root_lba: u32,
    /// Root directory byte size.
    pub root_size: u32,
}

impl Iso9660Volume {
    /// Opens the ISO 9660 Primary Volume Descriptor at `session_start_fad + 16`.
    ///
    /// # Errors
    /// Returns an error if the PVD sector cannot be read or lacks `"CD001"` magic.
    pub fn open(disc: &mut dyn DiscSource, session_start_fad: u32) -> Result<Self, String> {
        let mut sector = [0u8; SECTOR_DATA_SIZE];
        // Scan volume descriptors starting at session_start_fad + 16 until PVD (type 1) or
        // terminator (type 255).
        for offset in 0..16u32 {
            disc.read_sector_data(session_start_fad + PVD_SECTOR_OFFSET + offset, &mut sector)?;
            if &sector[1..6] != b"CD001" {
                return Err("ISO 9660 Primary Volume Descriptor missing CD001 signature".into());
            }
            match sector[0] {
                0x01 => {
                    let volume_id = String::from_utf8_lossy(&sector[40..72]).trim().to_owned();
                    let volume_blocks =
                        u32::from_le_bytes([sector[80], sector[81], sector[82], sector[83]]);
                    let block_size = u16::from_le_bytes([sector[128], sector[129]]);
                    let root = &sector[156..190];
                    if root[0] < 34 {
                        return Err("ISO 9660 root directory record is truncated".into());
                    }
                    let root_lba = u32::from_le_bytes([root[2], root[3], root[4], root[5]]);
                    let root_size = u32::from_le_bytes([root[10], root[11], root[12], root[13]]);
                    return Ok(Self {
                        volume_id,
                        volume_blocks,
                        block_size: if block_size == 0 { 2048 } else { block_size },
                        root_lba,
                        root_size,
                    });
                }
                0xFF => break,
                _ => continue,
            }
        }
        Err("ISO 9660 Primary Volume Descriptor not found".into())
    }

    /// Opens the ISO 9660 volume for the disc's boot data session automatically.
    ///
    /// # Errors
    /// Returns an error if no bootable data track exists or PVD parsing fails.
    pub fn open_boot_session(disc: &mut dyn DiscSource) -> Result<Self, String> {
        let start_fad = boot_session_start_fad(disc)
            .ok_or_else(|| "disc has no bootable data track".to_owned())?;
        Self::open(disc, start_fad)
    }

    /// Reads all directory entries in the directory extent `(dir_lba, dir_size)`.
    ///
    /// # Errors
    /// Returns an error if sector reads fail.
    pub fn read_dir(
        &self,
        disc: &mut dyn DiscSource,
        dir_lba: u32,
        dir_size: u32,
    ) -> Result<Vec<IsoFileEntry>, String> {
        let sector_count = dir_size.div_ceil(SECTOR_DATA_SIZE as u32);
        let mut entries = Vec::new();
        let mut buf = [0u8; SECTOR_DATA_SIZE];
        let mut bytes_remaining = dir_size as usize;

        for s in 0..sector_count {
            disc.read_sector_data(dir_lba.saturating_add(150).saturating_add(s), &mut buf)?;
            let limit = bytes_remaining.min(SECTOR_DATA_SIZE);
            let mut pos = 0usize;
            while pos < limit {
                let rec_len = usize::from(buf[pos]);
                if rec_len == 0 {
                    // Zero length pads the rest of the current 2048-byte sector.
                    break;
                }
                if rec_len < 33 || pos + rec_len > limit {
                    break;
                }
                let rec = &buf[pos..pos + rec_len];
                let lba = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]);
                let size = u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]);
                let flags = rec[25];
                let name_len = usize::from(rec[32]);
                if 33 + name_len <= rec_len {
                    let raw_name = &rec[33..33 + name_len];
                    // Skip `.` (0x00) and `..` (0x01) special entries.
                    if raw_name != [0x00] && raw_name != [0x01] {
                        let name_str = String::from_utf8_lossy(raw_name);
                        let clean = name_str.split(';').next().unwrap_or(&name_str).trim();
                        entries.push(IsoFileEntry {
                            name: clean.to_owned(),
                            lba,
                            size,
                            is_dir: (flags & 0x02) != 0,
                        });
                    }
                }
                pos += rec_len;
            }
            bytes_remaining = bytes_remaining.saturating_sub(SECTOR_DATA_SIZE);
        }
        Ok(entries)
    }

    /// Lists all entries in the root directory.
    ///
    /// # Errors
    /// Returns an error if sector reads fail.
    pub fn list_root(&self, disc: &mut dyn DiscSource) -> Result<Vec<IsoFileEntry>, String> {
        self.read_dir(disc, self.root_lba, self.root_size)
    }

    /// Finds a file or directory by path (case-insensitive, `/` or `\` separated).
    ///
    /// # Errors
    /// Returns an error if any path component is missing or sector reads fail.
    pub fn find_entry(
        &self,
        disc: &mut dyn DiscSource,
        path: &str,
    ) -> Result<IsoFileEntry, String> {
        let components: Vec<&str> =
            path.split(['/', '\\']).map(str::trim).filter(|c| !c.is_empty()).collect();
        if components.is_empty() {
            return Err("ISO 9660 path is empty".into());
        }

        let mut dir_lba = self.root_lba;
        let mut dir_size = self.root_size;
        for (i, comp) in components.iter().enumerate() {
            let target = comp.split(';').next().unwrap_or(comp);
            let entries = self.read_dir(disc, dir_lba, dir_size)?;
            let found = entries
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(target))
                .ok_or_else(|| format!("ISO 9660 entry not found: {path}"))?;
            if i + 1 == components.len() {
                return Ok(found);
            }
            if !found.is_dir {
                return Err(format!("ISO 9660 component is not a directory: {comp}"));
            }
            dir_lba = found.lba;
            dir_size = found.size;
        }
        Err(format!("ISO 9660 entry not found: {path}"))
    }

    /// Reads the complete contents of a file from the ISO 9660 volume.
    ///
    /// # Errors
    /// Returns an error if the file is not found, is a directory, or sector reads fail.
    pub fn read_file(&self, disc: &mut dyn DiscSource, path: &str) -> Result<Vec<u8>, String> {
        let entry = self.find_entry(disc, path)?;
        if entry.is_dir {
            return Err(format!("ISO 9660 path is a directory: {path}"));
        }
        let size = entry.size as usize;
        let sectors = entry.size.div_ceil(SECTOR_DATA_SIZE as u32);
        let mut out = Vec::with_capacity(size);
        let mut buf = [0u8; SECTOR_DATA_SIZE];
        let mut left = size;
        for s in 0..sectors {
            disc.read_sector_data(entry.lba.saturating_add(150).saturating_add(s), &mut buf)?;
            let take = left.min(SECTOR_DATA_SIZE);
            out.extend_from_slice(&buf[..take]);
            left -= take;
        }
        Ok(out)
    }
}
