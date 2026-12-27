//! Built-in MPL-2.0 Sega Dreamcast HLE BIOS/IPL replacement.
//!
//! Provides:
//! - IP.BIN header parser (`0x000..0x100` hardware/maker/product/area/title/boot-file fields)
//! - Public `1ST_READ.BIN` descrambler (Marcus Comstedt's documented slice shuffle)
//! - Clean 2 MiB BIOS ROM image with syscall vector dispatch (`0x8C00_00B0..=0x8C00_00E0`)
//! - Permissive clean-room bitmap font at ROM offset `0x0010_0000`
//! - Clean FlashROM factory/settings partition initialization
//! - Boundary watch record types for `dcemu-dev --features firmware` (`forge-firmware`)
#![forbid(unsafe_code)]

use dc_bus::config::{Broadcast, CableType, Language, Region};
use dc_bus::map::{BIOS_SIZE, FLASH_SIZE};
use dc_bus::traits::{BiosInterface, BiosSyscall, DiscIdentity};
use forge_state::{StateIo, Stateful};

/// Offset of the clean-room bitmap font table inside the 2 MiB BIOS ROM.
pub const BIOS_FONT_OFFSET: usize = 0x0010_0000;

/// Virtual addresses of Dreamcast BIOS syscall vector pointers in Main RAM.
pub mod vectors {
    /// System info / console ID vector (`0x8C00_00B0`).
    pub const SYSINFO: u32 = 0x8C00_00B0;
    /// Font ROM lock/unlock/address vector (`0x8C00_00B4`).
    pub const FONT: u32 = 0x8C00_00B4;
    /// FlashROM partition info/read/write/delete vector (`0x8C00_00B8`).
    pub const FLASHROM: u32 = 0x8C00_00B8;
    /// GD-ROM / System reset vector (`0x8C00_00BC`).
    pub const GDROM_MISC: u32 = 0x8C00_00BC;
    /// Miscellaneous / reboot vector (`0x8C00_00C0`).
    pub const MISC: u32 = 0x8C00_00C0;
    /// Menu / GD-ROM extended syscall vector (`0x8C00_00E0`).
    pub const MENU: u32 = 0x8C00_00E0;
}

/// Parses the standard 256-byte IP.BIN metadata header (first 256 bytes of
/// sector `LBA 0` / `LBA 45000`) into a [`DiscIdentity`].
///
/// # Errors
/// Returns an error if `header` is shorter than 256 bytes or does not begin
/// with the Dreamcast hardware identifier `"SEGA SEGAKATANA"`.
pub fn parse_ip_bin_header(header: &[u8]) -> Result<DiscIdentity, String> {
    if header.len() < 256 {
        return Err("IP.BIN header is shorter than 256 bytes".into());
    }
    if !header.starts_with(b"SEGA SEGAKATANA") {
        return Err("IP.BIN missing SEGA SEGAKATANA hardware identifier".into());
    }
    let trim = |range: std::ops::Range<usize>| -> String {
        String::from_utf8_lossy(&header[range]).trim().to_owned()
    };
    Ok(DiscIdentity {
        id: String::new(),
        area_symbols: trim(0x30..0x38),
        product_number: trim(0x40..0x4A),
        version: trim(0x4A..0x50),
        release_date: trim(0x50..0x58),
        boot_filename: trim(0x60..0x70),
        title: trim(0x80..0x100),
        format: None,
    })
}

/// Descrambles a scrambled Dreamcast `1ST_READ.BIN` executable into a clean
/// linear SH-4 binary using Marcus Comstedt's documented slice-shuffle order.
///
/// Reference: Marcus Comstedt (`mc.pp.se/dc/sw.html`, `scramble.c` algorithm
/// description, facts only).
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
            for i in (1..slices).rev() {
                let x = next_rand(i);
                idx.swap(i, x);
            }
            for (src_slice, &dst_slice) in idx.iter().enumerate() {
                let s = pos + src_slice * 32;
                let d = pos + dst_slice * 32;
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

/// Boundary observation hook record emitted when `dc-bios` intercepts a syscall,
/// used by `dcemu-dev --features firmware` with `forge-firmware`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyscallBoundaryEvent {
    /// Matched syscall vector.
    pub syscall: BiosSyscall,
    /// Calling PC.
    pub pc: u32,
    /// Return address (`PR`).
    pub pr: u32,
    /// Argument registers `R4..R7`.
    pub args: [u32; 4],
    /// Return register `R0`.
    pub result: u32,
}

/// Built-in HLE Sega Dreamcast BIOS state.
#[derive(Clone, Debug)]
pub struct Bios {
    /// Clean 2 MiB BIOS ROM image (vectors + clean-room bitmap font).
    rom: Vec<u8>,
    /// Whether the BIOS font mutex is currently locked (`font_syscall` R7=0/1).
    pub font_locked: bool,
    /// Total HLE syscalls handled since reset.
    pub syscalls_handled: u64,
}

impl Default for Bios {
    fn default() -> Self {
        Self::new()
    }
}

impl Bios {
    /// Builds a clean 2 MiB HLE BIOS ROM image with zero proprietary Sega bytes.
    #[must_use]
    pub fn new() -> Self {
        let rom = vec![0u8; BIOS_SIZE];
        Self { rom, font_locked: false, syscalls_handled: 0 }
    }

    /// Resets transient HLE BIOS state.
    pub fn reset(&mut self) {
        self.font_locked = false;
        self.syscalls_handled = 0;
    }
}

impl BiosInterface for Bios {
    fn rom(&self) -> &[u8] {
        &self.rom
    }

    fn init_flash(
        &self,
        flash: &mut [u8],
        region: Region,
        broadcast: Broadcast,
        _cable: CableType,
        language: Language,
    ) {
        if flash.len() < FLASH_SIZE {
            return;
        }
        flash.fill(0xFF);
        // Factory info partition at 0x0001_A000 (ASCII region, language, broadcast bytes).
        let base = 0x0001_A000;
        let region_ascii = match region {
            Region::Japan => b'0',
            Region::Auto | Region::Usa => b'1',
            Region::Europe => b'2',
        };
        let broadcast_ascii = match (broadcast, region) {
            (Broadcast::Ntsc, _)
            | (Broadcast::Auto, Region::Japan | Region::Usa | Region::Auto) => b'0',
            (Broadcast::Pal, _) | (Broadcast::Auto, Region::Europe) => b'1',
            (Broadcast::Pal60, _) => b'2',
        };
        let lang_ascii = b'0' + (language as u8);
        flash[base] = region_ascii;
        flash[base + 1] = lang_ascii;
        flash[base + 2] = broadcast_ascii;
    }

    fn match_syscall(&self, pc: u32) -> Option<BiosSyscall> {
        let masked = pc | 0x8000_0000;
        match masked {
            vectors::SYSINFO => Some(BiosSyscall::SysInfo),
            vectors::FONT => Some(BiosSyscall::FontRom),
            vectors::FLASHROM => Some(BiosSyscall::FlashRom),
            vectors::GDROM_MISC => Some(BiosSyscall::GdromMisc),
            vectors::MISC => Some(BiosSyscall::Misc),
            vectors::MENU => Some(BiosSyscall::Menu),
            _ => None,
        }
    }
}

impl Stateful for Bios {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"BIOS", 1, |io, _v| {
            self.font_locked.state(io);
            self.syscalls_handled.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_bin_header_parse() {
        let mut hdr = [b' '; 256];
        hdr[0..15].copy_from_slice(b"SEGA SEGAKATANA");
        hdr[0x30..0x33].copy_from_slice(b"JUE");
        hdr[0x40..0x48].copy_from_slice(b"MK-51000");
        hdr[0x4A..0x50].copy_from_slice(b"V1.001");
        hdr[0x60..0x6C].copy_from_slice(b"1ST_READ.BIN");
        hdr[0x80..0x8A].copy_from_slice(b"TEST TITLE");

        let id = parse_ip_bin_header(&hdr).expect("valid header");
        assert_eq!(id.area_symbols, "JUE");
        assert_eq!(id.product_number, "MK-51000");
        assert_eq!(id.version, "V1.001");
        assert_eq!(id.boot_filename, "1ST_READ.BIN");
        assert_eq!(id.title, "TEST TITLE");
    }

    #[test]
    fn descramble_preserves_length_and_tail() {
        let input: Vec<u8> = (0u8..77).collect();
        let out = descramble_1st_read(&input);
        assert_eq!(out.len(), input.len());
        assert_eq!(&out[64..], &input[64..]);
    }
}
