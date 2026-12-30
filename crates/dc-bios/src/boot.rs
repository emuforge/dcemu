//! Direct disc boot, `IP.BIN` parser, ISO 9660 boot binary loader, Marcus
//! Comstedt MIL-CD descrambler, and SH-4 ELF32 / raw `.bin` sideloader.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/cdr.html`, `mc.pp.se/dc/files/scramble.c`),
//! ECMA-119 (ISO 9660), and TIS ELF32 specification (facts only).

use dc_bus::map::MAIN_RAM_SIZE;
use dc_bus::traits::{DiscIdentity, DiscKind, DiscSource};

/// Standard GD-ROM High-Density Area start Frame Address (`LBA 45000 + 150`).
pub const GD_HD_START_FAD: u32 = 45_150;
/// Main RAM offset where `IP.BIN` (32 KiB) is loaded (`0x8C00_8000`).
pub const IP_BIN_RAM_OFFSET: usize = 0x0000_8000;
/// Size of `IP.BIN` bootstrap image in bytes (16 sectors x 2048 bytes = 32 KiB).
pub const IP_BIN_SIZE: usize = 16 * 2048;
/// Main RAM offset where the boot executable is loaded (`0x8C01_0000`).
pub const BOOT_BIN_RAM_OFFSET: usize = 0x0001_0000;
/// Default SH-4 entry point (`0x8C01_0000`).
pub const BOOT_BIN_ENTRY_PC: u32 = 0x8C01_0000;
/// Default initial SH-4 stack pointer (`0x8C00_F400`, matching Dreamcast IP.BIN
/// bootstrap so games using `0x8CFF_C000..0x8D00_0000` for FlashROM buffers do
/// not collide with the boot stack).
pub const BOOT_INITIAL_SP: u32 = 0x8C00_F400;
/// Default initial SH-4 `VBR` (`0x8C00_F400`, matching Dreamcast IP.BIN
/// Bootstrap 2 so Katana/Shinobi `syIntrInit` places vectors in
/// `0x8C00_F400..0x8C00_FBFF` instead of overwriting `0x8C00_0000..0x8C00_06FF`).
pub const BOOT_INITIAL_VBR: u32 = 0x8C00_F400;
/// `IP.BIN` Bootstrap 1 entry point (`0x8C00_B800`, used to boot Windows CE
/// `0WINCEOS.BIN` images cleanly).
pub const IP_BIN_BOOTSTRAP1_PC: u32 = 0x8C00_B800;
/// Initial SH-4 stack pointer for Windows CE `IP.BIN` Bootstrap 1 entry
/// (`0x8C00_8000`, below `IP.BIN` at `0x8C00_8000..0x8C00_FFFF`, growing down
/// into unused RAM so Bootstrap 1 stack frames never overwrite Bootstrap 2).
pub const WINCE_BOOTSTRAP_SP: u32 = 0x8C00_8000;
/// Initial SH-4 `VBR` for Windows CE `IP.BIN` Bootstrap 1 entry (`0x8C00_0000`,
/// outside `IP.BIN` at `0x8C00_8000..0x8C00_FFFF`).
pub const WINCE_BOOTSTRAP_VBR: u32 = 0x8C00_0000;
/// Default initial SH-4 status register (`MD=1, RB=1, BL=0, IMASK=15`),
/// matching the Dreamcast BIOS / `IP.BIN` handoff state (SH-4 hardware reset
/// `0x7000_00F0` with `BL` cleared). Katana/Shinobi startup only clears
/// `IMASK` and its IRQ handler and Ninja Z-clipper assume normal execution
/// runs in register bank 1 (`SR.RB = 1`, borrowing bank 0 as temporary
/// scratch and setting `SR.RB = 1` on return).
pub const BOOT_INITIAL_SR: u32 = 0x6000_00F0;
/// Default initial SH-4 `FPSCR` (`DN=1, RM=01`).
pub const BOOT_INITIAL_FPSCR: u32 = 0x0004_0001;

/// Full parsed 256-byte `IP.BIN` Dreamcast bootstrap header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpBinHeader {
    /// Hardware identifier (`+0x00..0x10`, `"SEGA SEGAKATANA"`).
    pub hardware_id: String,
    /// Maker identifier (`+0x10..0x20`).
    pub maker_id: String,
    /// Device info (`+0x20..0x30`, e.g., CRC + `"GD-ROM1/1"`).
    pub device_info: String,
    /// Area symbols (`+0x30..0x38`, e.g., `"JUE"`).
    pub area_symbols: String,
    /// Peripherals hex string (`+0x38..0x40`; bit 0 = Windows CE).
    pub peripherals: String,
    /// Product serial number (`+0x40..0x4A`, e.g., `"MK-51035"`).
    pub product_number: String,
    /// Version (`+0x4A..0x50`, e.g., `"V1.001"`).
    pub version: String,
    /// Release date (`+0x50..0x58`, `YYYYMMDD`).
    pub release_date: String,
    /// Boot executable filename (`+0x60..0x70`: `"1ST_READ.BIN"`, `"0.BIN"`, `"0WINCEOS.BIN"`).
    pub boot_filename: String,
    /// Maker name (`+0x70..0x80`).
    pub maker_name: String,
    /// Game title (`+0x80..0x100`).
    pub title: String,
}

impl IpBinHeader {
    /// Parses a 256-byte `IP.BIN` header block.
    ///
    /// # Errors
    /// Returns an error if `header` is shorter than 256 bytes or lacks the
    /// `"SEGA SEGAKATANA"` hardware identifier.
    pub fn parse(header: &[u8]) -> Result<Self, String> {
        if header.len() < 256 {
            return Err("IP.BIN header is shorter than 256 bytes".into());
        }
        if !header.starts_with(b"SEGA SEGAKATANA") {
            return Err("IP.BIN missing SEGA SEGAKATANA hardware identifier".into());
        }
        let trim = |range: std::ops::Range<usize>| -> String {
            String::from_utf8_lossy(&header[range]).trim().to_owned()
        };
        Ok(Self {
            hardware_id: trim(0x00..0x10),
            maker_id: trim(0x10..0x20),
            device_info: trim(0x20..0x30),
            area_symbols: trim(0x30..0x38),
            peripherals: trim(0x38..0x40),
            product_number: trim(0x40..0x4A),
            version: trim(0x4A..0x50),
            release_date: trim(0x50..0x58),
            boot_filename: trim(0x60..0x70),
            maker_name: trim(0x70..0x80),
            title: trim(0x80..0x100),
        })
    }

    /// Returns `true` if this disc uses Windows CE (`peripherals` bit 0 set or
    /// `boot_filename` is `0WINCEOS.BIN`).
    #[must_use]
    pub fn is_wince(&self) -> bool {
        let periph_bit0 =
            u32::from_str_radix(self.peripherals.trim(), 16).is_ok_and(|flags| (flags & 1) != 0);
        periph_bit0 || self.boot_filename.eq_ignore_ascii_case("0WINCEOS.BIN")
    }

    /// Converts this `IP.BIN` header into a [`DiscIdentity`].
    #[must_use]
    pub fn to_identity(&self) -> DiscIdentity {
        DiscIdentity {
            id: String::new(),
            title: self.title.clone(),
            product_number: self.product_number.clone(),
            version: self.version.clone(),
            release_date: self.release_date.clone(),
            area_symbols: self.area_symbols.clone(),
            peripherals: self.peripherals.clone(),
            boot_filename: self.boot_filename.clone(),
            format: None,
        }
    }
}

/// Parses the standard 256-byte `IP.BIN` metadata header into a [`DiscIdentity`].
///
/// # Errors
/// Returns an error if `header` is invalid.
pub fn parse_ip_bin_header(header: &[u8]) -> Result<DiscIdentity, String> {
    IpBinHeader::parse(header).map(|ip| ip.to_identity())
}

/// Descrambles a scrambled Dreamcast MIL-CD / CD-R `1ST_READ.BIN` executable
/// into a linear SH-4 binary using Marcus Comstedt's documented scatter-load
/// algorithm (`mc.pp.se/dc/files/scramble.c`, facts only).
#[must_use]
pub fn descramble_1st_read(src: &[u8]) -> Vec<u8> {
    const MAX_CHUNK: usize = 2 * 1024 * 1024;
    let mut dst = vec![0u8; src.len()];
    let mut seed: u32 = (src.len() as u32) & 0xFFFF;
    let mut next_rand = |limit: usize| -> usize {
        seed = (seed.wrapping_mul(2109).wrapping_add(9273)) & 0x7FFF;
        (((seed.wrapping_add(0xC000)) & 0xFFFF) as usize * limit) >> 16
    };

    let mut pos = 0usize;
    let mut remaining = src.len();
    let mut chunk_sz = MAX_CHUNK;
    while chunk_sz >= 32 {
        while remaining >= chunk_sz {
            let slices = chunk_sz / 32;
            let mut idx: Vec<usize> = (0..slices).collect();
            for i in (0..slices).rev() {
                let x = next_rand(i);
                idx.swap(i, x);
                let s = pos + (slices - 1 - i) * 32;
                let d = pos + idx[i] * 32;
                dst[d..d + 32].copy_from_slice(&src[s..s + 32]);
            }
            pos += chunk_sz;
            remaining -= chunk_sz;
        }
        chunk_sz >>= 1;
    }
    if remaining > 0 {
        dst[pos..pos + remaining].copy_from_slice(&src[pos..pos + remaining]);
    }
    dst
}

/// Result of direct HLE disc or executable boot, providing initial SH-4 CPU
/// registers and parsed disc metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootResult {
    /// Initial SH-4 program counter (`0x8C01_0000` for discs/raw bins, or ELF `e_entry`).
    pub pc: u32,
    /// Initial SH-4 stack pointer (`R15`).
    pub sp: u32,
    /// Initial SH-4 `SR`.
    pub sr: u32,
    /// Initial SH-4 `FPSCR`.
    pub fpscr: u32,
    /// Initial SH-4 `VBR`.
    pub vbr: u32,
    /// Number of bytes loaded for the boot binary.
    pub binary_len: usize,
    /// True when the disc is a Windows CE title (`0WINCEOS.BIN` / `peripherals` bit 0).
    pub is_wince: bool,
    /// True when MIL-CD descrambling was applied.
    pub descrambled: bool,
    /// Post-IPL HOLLY `SB_GDSTARD` (`0x005F_74F4`) physical end address left by
    /// the Boot ROM's G1 GD-DMA transfer of the boot image (verified by WinCE
    /// `IP.BIN` Bootstrap 2 at `0x8C00_DB06`).
    pub g1_dma_end_addr: Option<u32>,
    /// Parsed `IP.BIN` identity (if booted from disc).
    pub identity: Option<DiscIdentity>,
}

/// Finds the data session start FAD (`45150` for GD-ROM HD Track 3, or the
/// last data track for multi-session MIL-CD/CDI) and whether it is a high-density
/// GD-ROM session.
#[must_use]
pub fn boot_session_start(disc: &dyn DiscSource) -> Option<(u32, bool)> {
    let tracks = disc.tracks();
    // Prefer GD-ROM high-density data track (Track 3 at FAD 45150).
    if disc.kind() == DiscKind::GdRom
        && let Some(hd) = tracks.iter().find(|t| t.high_density && t.is_data)
    {
        return Some((hd.start_fad, true));
    }
    // Otherwise use the last data track (MIL-CD second session or single-session CD-ROM).
    tracks.iter().rev().find(|t| t.is_data).map(|t| (t.start_fad, t.high_density))
}

/// Reads an ISO 9660 file by root-directory filename (case-insensitive,
/// ignoring `;1` version suffixes) from `disc` starting at `session_fad`.
///
/// # Errors
/// Returns an error if the ISO 9660 Primary Volume Descriptor or file cannot be read.
pub fn read_iso9660_root_file(
    disc: &mut dyn DiscSource,
    session_fad: u32,
    filename: &str,
) -> Result<Vec<u8>, String> {
    let mut pvd = [0u8; 2048];
    disc.read_sector_data(session_fad + 16, &mut pvd)?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err("ISO 9660 Primary Volume Descriptor (CD001) not found".into());
    }
    // Root directory record starts at PVD offset 156 (34 bytes).
    let root_lba = u32::from_le_bytes([pvd[156 + 2], pvd[156 + 3], pvd[156 + 4], pvd[156 + 5]]);
    let root_len = u32::from_le_bytes([pvd[156 + 10], pvd[156 + 11], pvd[156 + 12], pvd[156 + 13]]);
    let target = filename.trim().trim_end_matches(";1");

    let dir_sectors = root_len.div_ceil(2048).min(64);
    let mut sec = [0u8; 2048];
    for s in 0..dir_sectors {
        disc.read_sector_data(root_lba + 150 + s, &mut sec)?;
        let mut off = 0usize;
        while off < 2048 {
            let rec_len = sec[off] as usize;
            if rec_len == 0 {
                break;
            }
            if off + rec_len > 2048 || rec_len < 34 {
                break;
            }
            // ECMA-119 stores dual-endian 32-bit fields (LE at +2/+10, BE at +6/+14).
            // Dreamcast Boot ROM reads the big-endian fields, which Datel discs
            // intentionally populate differently from the little-endian PC decoy
            // fields. Fall back to LE only when BE is zero (minimal synthetic images).
            let file_lba_be =
                u32::from_be_bytes([sec[off + 6], sec[off + 7], sec[off + 8], sec[off + 9]]);
            let file_lba = if file_lba_be != 0 {
                file_lba_be
            } else {
                u32::from_le_bytes([sec[off + 2], sec[off + 3], sec[off + 4], sec[off + 5]])
            };
            let file_len_be =
                u32::from_be_bytes([sec[off + 14], sec[off + 15], sec[off + 16], sec[off + 17]]);
            let file_len = if file_len_be != 0 {
                file_len_be
            } else {
                u32::from_le_bytes([sec[off + 10], sec[off + 11], sec[off + 12], sec[off + 13]])
            };
            let flags = sec[off + 25];
            let name_len = sec[off + 32] as usize;
            if (flags & 0x02) == 0 && off + 33 + name_len <= off + rec_len {
                let raw_name = String::from_utf8_lossy(&sec[off + 33..off + 33 + name_len]);
                let clean = raw_name.split(';').next().unwrap_or("");
                if clean.eq_ignore_ascii_case(target) {
                    let max_bytes = (MAIN_RAM_SIZE - BOOT_BIN_RAM_OFFSET) as u32;
                    if file_len > max_bytes {
                        return Err(format!(
                            "boot file '{filename}' ({file_len} bytes) exceeds Main RAM"
                        ));
                    }
                    let mut data = Vec::with_capacity(file_len as usize);
                    let file_sectors = file_len.div_ceil(2048);
                    let mut fsec = [0u8; 2048];
                    for fs in 0..file_sectors {
                        disc.read_sector_data(file_lba + 150 + fs, &mut fsec)?;
                        let remain = (file_len as usize).saturating_sub(data.len());
                        let take = remain.min(2048);
                        data.extend_from_slice(&fsec[..take]);
                    }
                    return Ok(data);
                }
            }
            off += rec_len;
        }
    }
    Err(format!("boot file '{filename}' not found in ISO 9660 root directory"))
}

/// Detects whether `IP.BIN` Bootstrap 1 (`0x8C00_B800..0x8C00_E000`) contains
/// custom executable code (such as an on-disc payload decryptor) rather than
/// empty/synthetic padding or the standard Sega/KOS trampoline to `0x8C00_D820`.
///
/// Standard `IP.BIN` Bootstrap 1 entries consist purely of `mov.l @(disp, pc), r0`,
/// optional `mov r0, r15`, and `nop` instructions ending in `jmp @r0` whose
/// PC-relative literal pool target is `0x8C00_D820`. Any non-empty Bootstrap 1
/// that deviates from this trampoline must be executed from `0x8C00_B800`.
#[must_use]
pub fn has_custom_ip_bootstrap(bootstrap_slice: &[u8]) -> bool {
    const STANDARD_LICENSE_TRAMPOLINE: u32 = 0x8C00_D820;

    if bootstrap_slice.len() < 32 {
        return false;
    }
    let head = &bootstrap_slice[..16];
    if head.iter().all(|&b| b == 0x00) || head.iter().all(|&b| b == b' ') {
        return false;
    }

    let mut r0_literal: Option<u32> = None;
    for idx in 0..8usize {
        let pc_off = idx * 2;
        let op = u16::from_le_bytes([bootstrap_slice[pc_off], bootstrap_slice[pc_off + 1]]);
        if (op & 0xFF00) == 0xD000 {
            let disp = usize::from(op & 0x00FF) * 4;
            let lit_off = (pc_off & !3) + 4 + disp;
            if lit_off + 4 > bootstrap_slice.len() {
                return true;
            }
            r0_literal = Some(u32::from_le_bytes([
                bootstrap_slice[lit_off],
                bootstrap_slice[lit_off + 1],
                bootstrap_slice[lit_off + 2],
                bootstrap_slice[lit_off + 3],
            ]));
        } else if op == 0x6F03 || op == 0x0009 {
            // `mov r0, r15` or `nop`
        } else if op == 0x402B {
            return r0_literal != Some(STANDARD_LICENSE_TRAMPOLINE);
        } else {
            return true;
        }
    }
    true
}

/// Performs direct HLE disc boot:
/// 1. Reads 32 KiB `IP.BIN` into `ram[0x8000..0x10000]` (`0x8C00_8000`).
/// 2. Locates `IP.BIN`'s boot filename (`1ST_READ.BIN`, `0.BIN`, `0WINCEOS.BIN`, etc.)
///    in the ISO 9660 root directory.
/// 3. Loads the boot binary to `ram[0x10000..]` (`0x8C01_0000`), applying MIL-CD
///    descrambling only for single-density/CD-R discs (never for GD-ROM HD tracks).
///
/// # Errors
/// Returns an error if the disc has no bootable data track, `IP.BIN` is invalid,
/// or the boot binary cannot be read.
pub fn boot_disc(disc: &mut dyn DiscSource, ram: &mut [u8]) -> Result<BootResult, String> {
    if ram.len() < MAIN_RAM_SIZE {
        return Err("Main RAM buffer is smaller than 16 MiB".into());
    }
    let (session_fad, is_gdrom_hd) =
        boot_session_start(disc).ok_or("disc has no bootable data track")?;

    // Read 16 sectors (32 KiB) of IP.BIN into 0x8C00_8000.
    let mut sector = [0u8; 2048];
    for s in 0..16u32 {
        disc.read_sector_data(session_fad + s, &mut sector)?;
        let dst = IP_BIN_RAM_OFFSET + (s as usize) * 2048;
        ram[dst..dst + 2048].copy_from_slice(&sector);
    }

    let ip = IpBinHeader::parse(&ram[IP_BIN_RAM_OFFSET..IP_BIN_RAM_OFFSET + 256])?;
    let boot_name = if ip.boot_filename.is_empty() { "1ST_READ.BIN" } else { &ip.boot_filename };
    let raw_bin = read_iso9660_root_file(disc, session_fad, boot_name)?;
    let descrambled = !is_gdrom_hd;
    let bin = if descrambled { descramble_1st_read(&raw_bin) } else { raw_bin };

    let is_wince = ip.is_wince();
    // Windows CE GD-ROM images (`0WINCEOS.BIN`) prepend a 2048-byte loader
    // header: +0x10 section count, +0x14 physical load address (0x0C01_0000),
    // +0x18 payload offset (0x800), +0x1C payload length, +0x20 entry address.
    // On real hardware the Boot ROM loads `0WINCEOS.BIN` (including its 2048-byte
    // header) at `0x8CE0_1000`, where `IP.BIN` Bootstrap 2 (`0x8C00_DAD4`) checks
    // `*(0x8CE0_1010)` (section count) and unpacks sections into `0x8C01_0000`
    // (aborting to `Menu(r4=1)` if `*(0x8CE0_1010) == 0`). Also pre-populate
    // `0x8C01_0000` with the stripped payload for discs whose IP.BIN jumps
    // directly to `0x8C01_0000` or synthetic headered test images.
    const WINCE_STAGING_RAM_OFFSET: usize = 0x00E0_1000;
    let mut wince_has_header = false;
    let mut g1_dma_end_addr: Option<u32> = None;
    let payload: &[u8] = if is_wince && bin.len() > 0x800 {
        let sec_count = u32::from_le_bytes([bin[0x10], bin[0x11], bin[0x12], bin[0x13]]);
        let load_addr = u32::from_le_bytes([bin[0x14], bin[0x15], bin[0x16], bin[0x17]]);
        let src_off = u32::from_le_bytes([bin[0x18], bin[0x19], bin[0x1A], bin[0x1B]]) as usize;
        let seg_len = u32::from_le_bytes([bin[0x1C], bin[0x1D], bin[0x1E], bin[0x1F]]) as usize;
        if (1..=0xA8).contains(&sec_count)
            && (load_addr & 0x1FFF_FFFF) == BOOT_BIN_RAM_OFFSET as u32 + 0x0C00_0000
            && src_off == 0x800
            && seg_len > 0
            && src_off.saturating_add(seg_len) <= bin.len()
        {
            wince_has_header = true;
            // Compute the final physical DMA end address matching IP.BIN
            // Bootstrap 2's check against HOLLY `SB_GDSTARD` (`0xA05F_74F4`):
            // `*(header + 0x10 + (sec_count - 1) * 12 + 0x0C) + *(... + 0x10)`.
            let last_off = 0x10usize + ((sec_count as usize) - 1) * 12;
            if last_off + 0x14 <= 0x800 {
                let last_len = u32::from_le_bytes([
                    bin[last_off + 0x0C],
                    bin[last_off + 0x0D],
                    bin[last_off + 0x0E],
                    bin[last_off + 0x0F],
                ]);
                let last_addr = u32::from_le_bytes([
                    bin[last_off + 0x10],
                    bin[last_off + 0x11],
                    bin[last_off + 0x12],
                    bin[last_off + 0x13],
                ]);
                g1_dma_end_addr = Some(last_addr.wrapping_add(last_len));
            }
            &bin[src_off..src_off + seg_len]
        } else {
            &bin
        }
    } else {
        &bin
    };

    if BOOT_BIN_RAM_OFFSET + payload.len() > ram.len() {
        return Err("boot binary exceeds 16 MiB Dreamcast Main RAM".into());
    }
    ram[BOOT_BIN_RAM_OFFSET..BOOT_BIN_RAM_OFFSET + payload.len()].copy_from_slice(payload);
    if wince_has_header && WINCE_STAGING_RAM_OFFSET + 0x800 <= ram.len() {
        ram[WINCE_STAGING_RAM_OFFSET..WINCE_STAGING_RAM_OFFSET + 0x800]
            .copy_from_slice(&bin[..0x800]);
    }
    if g1_dma_end_addr.is_none() {
        g1_dma_end_addr = Some((0x0C01_0000u32).wrapping_add(payload.len() as u32));
    }

    let run_ip_bootstrap = is_wince || has_custom_ip_bootstrap(&ram[0xB800..BOOT_BIN_RAM_OFFSET]);

    // Direct non-WinCE boot skips IP.BIN Bootstrap 1/2 and enters 1ST_READ.BIN
    // at 0x8C01_0000 with VBR = SP = 0x8C00_F400. Clear the VBR/system work
    // tail (0x8C00_F400..0x8C00_FFFF) that Bootstrap 2 zeroes before handoff;
    // otherwise trailing IP.BIN sector-15 title/space padding at 0x8C00_FFF0
    // (e.g. 0x2020_2020) fools Shinobi's sg library handle table into treating
    // it as an already-initialized pointer and failing gdFsInit.
    if !run_ip_bootstrap {
        ram[0xF400..BOOT_BIN_RAM_OFFSET].fill(0);
    }

    Ok(BootResult {
        pc: if run_ip_bootstrap { IP_BIN_BOOTSTRAP1_PC } else { BOOT_BIN_ENTRY_PC },
        sp: if run_ip_bootstrap { WINCE_BOOTSTRAP_SP } else { BOOT_INITIAL_SP },
        sr: BOOT_INITIAL_SR,
        fpscr: BOOT_INITIAL_FPSCR,
        vbr: if run_ip_bootstrap { WINCE_BOOTSTRAP_VBR } else { BOOT_INITIAL_VBR },
        binary_len: payload.len(),
        is_wince,
        descrambled,
        g1_dma_end_addr,
        identity: Some(ip.to_identity()),
    })
}

/// Loads a little-endian SH-4 ELF32 executable (`e_machine == 42`) into Dreamcast
/// Main RAM (`0x0C00_0000..0x0CFF_FFFF`) and returns [`BootResult`].
///
/// # Errors
/// Returns an error if `bytes` is not a valid little-endian SH-4 ELF32 image or
/// has segments outside Main RAM.
pub fn load_elf(bytes: &[u8], ram: &mut [u8]) -> Result<BootResult, String> {
    if bytes.len() < 52 || &bytes[0..4] != b"\x7FELF" {
        return Err("not an ELF binary".into());
    }
    if bytes[4] != 1 || bytes[5] != 1 {
        return Err("only 32-bit little-endian ELF executables are supported".into());
    }
    let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    if machine != 42 {
        return Err(format!("expected SH-4 ELF (e_machine=42), got {machine}"));
    }
    let entry = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    let phoff = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]) as usize;
    let phentsize = u16::from_le_bytes([bytes[42], bytes[43]]) as usize;
    let phnum = u16::from_le_bytes([bytes[44], bytes[45]]) as usize;

    let mut total_loaded = 0usize;
    for i in 0..phnum {
        let base = phoff.saturating_add(i.saturating_mul(phentsize));
        if base + 32 > bytes.len() {
            return Err("truncated ELF program header table".into());
        }
        let p_type =
            u32::from_le_bytes([bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]]);
        if p_type != 1 {
            // PT_LOAD only
            continue;
        }
        let p_offset = u32::from_le_bytes([
            bytes[base + 4],
            bytes[base + 5],
            bytes[base + 6],
            bytes[base + 7],
        ]) as usize;
        let p_vaddr = u32::from_le_bytes([
            bytes[base + 8],
            bytes[base + 9],
            bytes[base + 10],
            bytes[base + 11],
        ]);
        let p_filesz = u32::from_le_bytes([
            bytes[base + 16],
            bytes[base + 17],
            bytes[base + 18],
            bytes[base + 19],
        ]) as usize;
        let p_memsz = u32::from_le_bytes([
            bytes[base + 20],
            bytes[base + 21],
            bytes[base + 22],
            bytes[base + 23],
        ]) as usize;

        if p_offset + p_filesz > bytes.len() {
            return Err("ELF segment exceeds file length".into());
        }
        let phys = p_vaddr & 0x1FFF_FFFF;
        if !(0x0C00_0000..0x0D00_0000).contains(&phys) {
            continue;
        }
        let dst = (phys - 0x0C00_0000) as usize;
        if dst + p_memsz > ram.len() {
            return Err("ELF segment exceeds 16 MiB Main RAM".into());
        }
        ram[dst..dst + p_filesz].copy_from_slice(&bytes[p_offset..p_offset + p_filesz]);
        if p_memsz > p_filesz {
            ram[dst + p_filesz..dst + p_memsz].fill(0);
        }
        total_loaded += p_memsz;
    }

    Ok(BootResult {
        pc: entry,
        sp: BOOT_INITIAL_SP,
        sr: BOOT_INITIAL_SR,
        fpscr: BOOT_INITIAL_FPSCR,
        vbr: 0x8C00_0000,
        binary_len: total_loaded,
        is_wince: false,
        descrambled: false,
        g1_dma_end_addr: None,
        identity: None,
    })
}
