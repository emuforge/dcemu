//! Built-in MPL-2.0 Sega Dreamcast HLE BIOS/IPL replacement.
//!
//! Provides:
//! - Clean 2 MiB BIOS ROM image with zero proprietary Sega bytes and a clean-room
//!   12x24 bitmap font at `0x0010_0020` (`0xA010_0020`)
//! - Clean 128 KiB FlashROM factory/settings initializer with non-sequential
//!   partitions and valid inverted CRC-16-CCITT (`flash_init`)
//! - Direct disc boot (`IP.BIN` parser, ISO 9660 boot file loader supporting
//!   `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN`, Marcus Comstedt MIL-CD descrambler,
//!   and SH-4 ELF32 sideloader) (`boot`)
//! - Complete HLE BIOS syscall dispatch (`0x8C00_00B0..=0x8C00_00E0`) + SH-4
//!   trampoline installation (`syscall`)
//! - `SyscallBoundaryEvent` tracing for `dcemu-dev --features firmware` (`forge-firmware`)
#![forbid(unsafe_code)]

pub mod boot;
pub mod flash_init;
pub mod font;
pub mod syscall;

pub use boot::{
    BOOT_BIN_ENTRY_PC, BOOT_BIN_RAM_OFFSET, BOOT_INITIAL_FPSCR, BOOT_INITIAL_SP, BOOT_INITIAL_SR,
    BootResult, GD_HD_START_FAD, IP_BIN_RAM_OFFSET, IP_BIN_SIZE, IpBinHeader, boot_disc,
    boot_session_start, descramble_1st_read, load_elf, parse_ip_bin_header, read_iso9660_root_file,
};
pub use flash_init::{FLASH_PARTITIONS, KATANA_FLASH_MAGIC, flash_crc16, init_clean_flash};
pub use font::{
    BIOS_FONT_ROM_OFFSET, BIOS_FONT_VIRTUAL_ADDR, FULL_WIDTH_GLYPH_BYTES, HALF_WIDTH_GLYPH_BYTES,
    ROMFONT_HWKANA_OFFSET, ROMFONT_ICONS_OFFSET, ROMFONT_L1_KANJI_OFFSET, ROMFONT_L2_KANJI_OFFSET,
    ROMFONT_LATIN1_OFFSET, ROMFONT_NONKANJI_OFFSET, ROMFONT_RAW_BYTES, jis_kuten_offset,
};
pub use syscall::{
    CddaCommand, GdcState, PendingGdcRead, SyscallContext, build_toc_408, dispatch_syscall,
    gdc_cmd, install_hle_ram_vectors, stubs, vectors,
};

use dc_bus::config::{Broadcast, CableType, Language, Region};
use dc_bus::map::BIOS_SIZE;
use dc_bus::traits::{BiosInterface, BiosSyscall};
use forge_state::{StateIo, Stateful};

/// Legacy constant alias for the BIOS font offset inside the 2 MiB ROM.
pub const BIOS_FONT_OFFSET: usize = BIOS_FONT_ROM_OFFSET;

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
    /// Clean 2 MiB BIOS ROM image (clean-room bitmap font at `0x0010_0020`).
    rom: Vec<u8>,
    /// Whether the BIOS font mutex is currently locked (`ROMFONT` `r1 = 1`/`2`).
    pub font_locked: bool,
    /// Total HLE syscalls handled since reset.
    pub syscalls_handled: u64,
    /// High-level GD-ROM BIOS command server state (`0x8C00_00BC`, `r6 == 0`).
    pub gdc: GdcState,
    /// Set when a game calls the BIOS menu exit syscall.
    pub menu_exit_requested: bool,
    /// Set when a game calls the BIOS system reboot syscall.
    pub reboot_requested: bool,
    /// Enables recording [`SyscallBoundaryEvent`] entries for `forge-firmware`.
    pub record_boundary_events: bool,
    /// Captured boundary events (empty unless `record_boundary_events` is true).
    pub boundary_events: Vec<SyscallBoundaryEvent>,
}

impl Default for Bios {
    fn default() -> Self {
        Self::new()
    }
}

impl Bios {
    /// Builds a clean 2 MiB HLE BIOS ROM image with zero proprietary Sega bytes.
    ///
    /// Keeps `0x0000_0000..0x0000_0400` and `0x0000_1000..0x0010_0000` zeroed
    /// so accidental NULL-struct pointer reads safely see `NULL` without
    /// forming self-referential pointer loops in `dlmalloc`, while filling
    /// `0x0000_0400..0x0000_1000` with clean-room SH-4 `NOP` opcodes (`0x0009`
    /// little-endian, `0x0009_0009` per `u32`, bit 0 == 1) and leaving the font
    /// region (`0x0010_0000..0x0020_0000`) untouched.
    #[must_use]
    pub fn new() -> Self {
        const NOP_FILL_START: usize = 0x0000_0400;
        const NOP_FILL_END: usize = 0x0000_1000;
        let mut rom = vec![0u8; BIOS_SIZE];
        for pair in rom[NOP_FILL_START..NOP_FILL_END].as_chunks_mut::<2>().0 {
            pair[0] = 0x09;
            pair[1] = 0x00;
        }
        font::populate_clean_font(&mut rom);
        Self {
            rom,
            font_locked: false,
            syscalls_handled: 0,
            gdc: GdcState::new(),
            menu_exit_requested: false,
            reboot_requested: false,
            record_boundary_events: false,
            boundary_events: Vec::new(),
        }
    }

    /// Resets transient HLE BIOS state (preserving the immutable ROM image).
    pub fn reset(&mut self) {
        self.font_locked = false;
        self.syscalls_handled = 0;
        self.gdc = GdcState::new();
        self.menu_exit_requested = false;
        self.reboot_requested = false;
        self.boundary_events.clear();
    }

    /// Dispatches a matched BIOS HLE syscall with the supplied [`SyscallContext`].
    pub fn handle_syscall(&mut self, syscall: BiosSyscall, ctx: &mut SyscallContext<'_>) {
        syscall::dispatch_syscall(self, syscall, ctx);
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
        cable: CableType,
        language: Language,
    ) {
        flash_init::init_clean_flash(flash, region, broadcast, cable, language);
    }

    fn match_syscall(&self, pc: u32) -> Option<BiosSyscall> {
        // Normalize P0/P1/P2 mirror into P1 (0x8C00_xxxx) for matching both
        // direct vector addresses and installed trampoline stub targets.
        let p1 = (pc & 0x1FFF_FFFF) | 0x8000_0000;
        match p1 {
            vectors::SYSINFO | stubs::SYSINFO => Some(BiosSyscall::SysInfo),
            vectors::FONT | stubs::FONT => Some(BiosSyscall::FontRom),
            vectors::FLASHROM | stubs::FLASHROM => Some(BiosSyscall::FlashRom),
            vectors::GDROM_MISC | stubs::GDROM_MISC => Some(BiosSyscall::GdromMisc),
            vectors::MISC | stubs::MISC => Some(BiosSyscall::Misc),
            vectors::MENU | stubs::MENU => Some(BiosSyscall::Menu),
            _ => None,
        }
    }
}

impl Stateful for Bios {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"BIOS", 4, |io, v| {
            self.font_locked.state(io);
            self.syscalls_handled.state(io);
            if v >= 3 {
                self.gdc.state(io);
                self.menu_exit_requested.state(io);
                self.reboot_requested.state(io);
                if v >= 4 {
                    let mut has_pending = self.gdc.pending_read.is_some();
                    has_pending.state(io);
                    if has_pending {
                        let mut req = self.gdc.pending_read.unwrap_or(PendingGdcRead {
                            fad: 0,
                            count: 0,
                            dst_va: 0,
                            is_dma: false,
                        });
                        req.fad.state(io);
                        req.count.state(io);
                        req.dst_va.state(io);
                        req.is_dma.state(io);
                        if io.loading() {
                            self.gdc.pending_read = Some(req);
                        }
                    } else if io.loading() {
                        self.gdc.pending_read = None;
                    }
                } else if io.loading() {
                    self.gdc.pending_read = None;
                }
            } else if v == 2 {
                // Backwards-compatible load for v2 savestates prior to GdcState streaming fields.
                self.gdc.next_cmd_id.state(io);
                self.gdc.last_cmd_id.state(io);
                self.gdc.last_cmd_status.state(io);
                self.gdc.last_bytes_transferred.state(io);
                self.gdc.sector_mode.state(io);
                self.gdc.dma_callback.state(io);
                self.gdc.dma_callback_param.state(io);
                self.gdc.pio_callback.state(io);
                self.gdc.pio_callback_param.state(io);
                self.gdc.drive_state.state(io);
                self.gdc.current_fad.state(io);
                self.menu_exit_requested.state(io);
                self.reboot_requested.state(io);
                if io.loading() {
                    self.gdc.pio_callback_pending = false;
                    self.gdc.stream_active = false;
                    self.gdc.stream_is_dma = false;
                    self.gdc.stream_start_fad = 0;
                    self.gdc.stream_sec_size = 2048;
                    self.gdc.stream_total_bytes = 0;
                    self.gdc.stream_offset = 0;
                    self.gdc.stream_last_chunk = 0;
                    self.gdc.stream_chunk_progress = 0;
                    self.gdc.read_progress = 0;
                    self.gdc.pending_read = None;
                    self.gdc.pending_cdda = None;
                    self.gdc.pending_pio_callback = None;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::map::{FLASH_SIZE, MAIN_RAM_SIZE};
    use dc_bus::traits::{DiscKind, DiscSource, TrackEntry};

    struct SyntheticDisc {
        kind: DiscKind,
        tracks: Vec<TrackEntry>,
        sectors: std::collections::BTreeMap<u32, [u8; 2048]>,
    }

    impl DiscSource for SyntheticDisc {
        fn kind(&self) -> DiscKind {
            self.kind
        }
        fn tracks(&self) -> &[TrackEntry] {
            &self.tracks
        }
        fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String> {
            let user = self.sectors.get(&fad).ok_or_else(|| format!("missing sector {fad}"))?;
            out.fill(0);
            out[15] = 1; // Mode 1
            out[16..16 + 2048].copy_from_slice(user);
            Ok(())
        }
    }

    fn build_synthetic_disc(boot_name: &str, periph: &str, bin: &[u8]) -> SyntheticDisc {
        let mut sectors = std::collections::BTreeMap::new();
        let base_fad = GD_HD_START_FAD;

        // IP.BIN (16 sectors at base_fad)
        let mut ip = [b' '; 2048];
        ip[0..15].copy_from_slice(b"SEGA SEGAKATANA");
        ip[0x30..0x33].copy_from_slice(b"JUE");
        ip[0x38..0x38 + periph.len()].copy_from_slice(periph.as_bytes());
        ip[0x40..0x48].copy_from_slice(b"T1202N  ");
        ip[0x4A..0x50].copy_from_slice(b"V1.001");
        ip[0x60..0x60 + boot_name.len()].copy_from_slice(boot_name.as_bytes());
        ip[0x80..0x8A].copy_from_slice(b"TEST GAME ");
        sectors.insert(base_fad, ip);
        for s in 1..16 {
            sectors.insert(base_fad + s, [0u8; 2048]);
        }

        // ISO 9660 PVD at base_fad + 16, pointing root dir to LBA 45020 (FAD 45170)
        let mut pvd = [0u8; 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        let root_lba = 45_020u32;
        pvd[156 + 2..156 + 6].copy_from_slice(&root_lba.to_le_bytes());
        pvd[156 + 10..156 + 14].copy_from_slice(&2048u32.to_le_bytes());
        sectors.insert(base_fad + 16, pvd);

        // Root directory at FAD 45170 with one file entry pointing to LBA 45030 (FAD 45180)
        let mut dir = [0u8; 2048];
        let iso_name = format!("{boot_name};1");
        let rec_len = (33 + iso_name.len() + 1) & !1;
        dir[0] = rec_len as u8;
        dir[2..6].copy_from_slice(&45_030u32.to_le_bytes());
        dir[10..14].copy_from_slice(&(bin.len() as u32).to_le_bytes());
        dir[25] = 0; // regular file
        dir[32] = iso_name.len() as u8;
        dir[33..33 + iso_name.len()].copy_from_slice(iso_name.as_bytes());
        sectors.insert(root_lba + 150, dir);

        // Boot file data starting at FAD 45180 (spans multiple sectors if > 2048 bytes)
        for (i, chunk) in bin.chunks(2048).enumerate() {
            let mut file_sec = [0u8; 2048];
            file_sec[..chunk.len()].copy_from_slice(chunk);
            sectors.insert(45_030 + 150 + i as u32, file_sec);
        }

        SyntheticDisc {
            kind: DiscKind::GdRom,
            tracks: vec![TrackEntry {
                number: 3,
                start_fad: base_fad,
                end_fad: base_fad + 1000,
                is_data: true,
                high_density: true,
            }],
            sectors,
        }
    }

    #[test]
    fn ip_bin_wince_detection_and_direct_boot() {
        // Test non-1ST_READ.BIN filename ("0.BIN" like Marvel vs. Capcom)
        let payload = [0x09u8, 0x00, 0x0B, 0x00, 0x12, 0x34, 0x56, 0x78];
        let mut disc = build_synthetic_disc("0.BIN", "0799A10", &payload);
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let booted = boot_disc(&mut disc, &mut ram).expect("boot 0.BIN");
        assert_eq!(booted.pc, BOOT_BIN_ENTRY_PC);
        assert_eq!(booted.sp, BOOT_INITIAL_SP);
        assert_eq!(booted.vbr, boot::BOOT_INITIAL_VBR);
        assert!(!booted.is_wince);
        assert!(!booted.descrambled);
        assert_eq!(&ram[BOOT_BIN_RAM_OFFSET..BOOT_BIN_RAM_OFFSET + payload.len()], &payload);
        assert_eq!(booted.identity.as_ref().expect("id").boot_filename, "0.BIN");

        // Test Windows CE ("0WINCEOS.BIN" + peripherals bit 0) boots via IP.BIN Bootstrap 1
        // with SP/VBR placed below IP.BIN (0x8C00_8000 / 0x8C00_0000) so Bootstrap 1 stack
        // frames never overwrite Bootstrap 2 code at 0x8C00_F3EC..0x8C00_F3FF.
        let mut ce_disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &payload);
        let ce = boot_disc(&mut ce_disc, &mut ram).expect("boot WinCE");
        assert!(ce.is_wince);
        assert_eq!(ce.pc, boot::IP_BIN_BOOTSTRAP1_PC);
        assert_eq!(ce.sp, boot::WINCE_BOOTSTRAP_SP);
        assert_eq!(ce.vbr, boot::WINCE_BOOTSTRAP_VBR);
    }

    #[test]
    fn flash_init_valid_crc_and_syscalls() {
        let mut bios = Bios::new();
        bios.record_boundary_events = true;
        let mut flash = vec![0u8; FLASH_SIZE];
        bios.init_flash(
            &mut flash,
            Region::Usa,
            Broadcast::Ntsc,
            CableType::Vga,
            Language::English,
        );

        // Verify Partition 0 factory bytes and Partition 2 block 0x0005 inverted CRC-16
        assert_eq!(&flash[0x1A000..0x1A005], b"00110");
        assert_eq!(&flash[0x1C000..0x1C010], KATANA_FLASH_MAGIC);
        assert_eq!(flash[0x1FFC0], 0x7F); // MSB-first logical block 1 allocated
        let blk1 = &flash[0x1C040..0x1C080];
        let stored_crc = u16::from_le_bytes([blk1[62], blk1[63]]);
        assert_eq!(stored_crc, flash_crc16(&blk1[0..62]));

        // Verify clean-room bitmap font is non-empty for 'A'
        let a_off = BIOS_FONT_ROM_OFFSET + ((b'A' - 0x20) as usize) * HALF_WIDTH_GLYPH_BYTES;
        assert!(bios.rom()[a_off..a_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));

        // Install RAM vectors and test ROMFONT (R1!), FLASHROM_INFO, SYSINFO_ID, and GDC PIOREAD
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        install_hle_ram_vectors(&mut ram, &flash);
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0xAA, 0xBB, 0xCC, 0xDD]);

        // ROMFONT_ADDRESS (R1 = 0)
        let mut r = [0u32; 16];
        r[1] = 0;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::FONT,
            pr: 0x8C01_0004,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::FontRom, &mut ctx);
        assert_eq!(r[0], BIOS_FONT_VIRTUAL_ADDR);

        // ROMFONT_LOCK (R1 = 1) succeeds once, then fails while locked
        r[1] = 1;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::FONT,
            pr: 0x8C01_0008,
            ram: &mut ram,
            flash: &mut flash,
            disc: None,
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::FontRom, &mut ctx);
        assert_eq!(r[0], 0);
        assert!(bios.font_locked);

        // FLASHROM_INFO(part = 2 -> 0x1C000, 0x4000)
        r = [0u32; 16];
        r[4] = 2;
        r[5] = 0x8C02_0000;
        r[7] = 0;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::FLASHROM,
            pr: 0x8C01_000C,
            ram: &mut ram,
            flash: &mut flash,
            disc: None,
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::FlashRom, &mut ctx);
        assert_eq!(r[0], 0);
        assert_eq!(
            u32::from_le_bytes([ram[0x20000], ram[0x20001], ram[0x20002], ram[0x20003]]),
            0x1C000
        );

        // FLASHROM_READ(pos = 0x1C000, buf = 0x8C02_0040, len = 0x40) -> returns 0 on success
        r = [0u32; 16];
        r[4] = 0x1C000;
        r[5] = 0x8C02_0040;
        r[6] = 0x40;
        r[7] = 1;
        let mut ctx_fr = SyscallContext {
            r: &mut r,
            pc: stubs::FLASHROM,
            pr: 0x8C01_0010,
            ram: &mut ram,
            flash: &mut flash,
            disc: None,
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::FlashRom, &mut ctx_fr);
        assert_eq!(r[0], 0, "FLASHROM_READ must return 0 on success");
        assert_eq!(&ram[0x20040..0x20050], &flash[0x1C000..0x1C010]);
        assert_eq!(
            u32::from_le_bytes([ram[0x20004], ram[0x20005], ram[0x20006], ram[0x20007]]),
            0x4000
        );

        // GDC PIOREAD of IP.BIN sector (FAD 45150, 1 sector -> 0x8C03_0000)
        let params_off = 0x21000;
        ram[params_off..params_off + 4].copy_from_slice(&GD_HD_START_FAD.to_le_bytes());
        ram[params_off + 4..params_off + 8].copy_from_slice(&1u32.to_le_bytes());
        ram[params_off + 8..params_off + 12].copy_from_slice(&0x8C03_0000u32.to_le_bytes());
        r = [0u32; 16];
        r[4] = gdc_cmd::PIOREAD;
        r[5] = 0x8C02_1000;
        r[6] = 0;
        r[7] = 0;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0010,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        assert_eq!(r[0], 1); // cmd id 1
        // Pump GDCCMD_EXEC_SERVER (r7 = 2) to execute the queued PIOREAD.
        r = [0u32; 16];
        r[6] = 0;
        r[7] = 2;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0014,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        assert_eq!(&ram[0x30000..0x3000F], b"SEGA SEGAKATANA");
        assert_eq!(bios.boundary_events.len(), 6);
    }

    #[test]
    fn descramble_roundtrip_and_tail() {
        // Implement the inverse (scrambling) per Marcus Comstedt's documented algorithm
        // and verify `descramble_1st_read(scramble(orig)) == orig` across multi-chunk sizes.
        fn scramble_for_test(src: &[u8]) -> Vec<u8> {
            let mut dst = vec![0u8; src.len()];
            let mut seed: u32 = (src.len() as u32) & 0xFFFF;
            let mut next_rand = |limit: usize| -> usize {
                seed = (seed.wrapping_mul(2109).wrapping_add(9273)) & 0x7FFF;
                (((seed.wrapping_add(0xC000)) & 0xFFFF) as usize * limit) >> 16
            };
            let mut pos = 0usize;
            let mut remaining = src.len();
            let mut chunk_sz = 2 * 1024 * 1024;
            while chunk_sz >= 32 {
                while remaining >= chunk_sz {
                    let slices = chunk_sz / 32;
                    let mut idx: Vec<usize> = (0..slices).collect();
                    for i in (0..slices).rev() {
                        let x = next_rand(i);
                        idx.swap(i, x);
                        let s = pos + idx[i] * 32;
                        let d = pos + (slices - 1 - i) * 32;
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

        for &len in &[105usize, 200, 4111] {
            let orig: Vec<u8> = (0..len).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
            let scrambled = scramble_for_test(&orig);
            if len >= 128 {
                assert_ne!(scrambled, orig);
            }
            let descrambled = descramble_1st_read(&scrambled);
            assert_eq!(descrambled, orig);
        }
    }

    #[test]
    fn elf32_sh4_loader_and_gdc_toc_and_savestate() {
        // Minimal valid 32-bit LE SH-4 ELF32 (e_machine = 42) with 1 PT_LOAD at 0x8C01_0000
        let mut elf = vec![0u8; 52 + 32 + 16];
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 1; // ELFCLASS32
        elf[5] = 1; // ELFDATA2LSB
        elf[18..20].copy_from_slice(&42u16.to_le_bytes()); // EM_SH
        elf[24..28].copy_from_slice(&0x8C01_0000u32.to_le_bytes()); // e_entry
        elf[28..32].copy_from_slice(&52u32.to_le_bytes()); // e_phoff
        elf[42..44].copy_from_slice(&32u16.to_le_bytes()); // e_phentsize
        elf[44..46].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        // Program header at offset 52
        elf[52..56].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        elf[56..60].copy_from_slice(&84u32.to_le_bytes()); // p_offset
        elf[60..64].copy_from_slice(&0x8C01_0000u32.to_le_bytes()); // p_vaddr
        elf[68..72].copy_from_slice(&8u32.to_le_bytes()); // p_filesz
        elf[72..76].copy_from_slice(&16u32.to_le_bytes()); // p_memsz (8B BSS zero-fill)
        elf[84..92].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let mut ram = vec![0xEEu8; MAIN_RAM_SIZE];
        let res = load_elf(&elf, &mut ram).expect("valid SH-4 ELF");
        assert_eq!(res.pc, 0x8C01_0000);
        assert_eq!(res.binary_len, 16);
        assert_eq!(&ram[0x10000..0x10008], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&ram[0x10008..0x10010], &[0u8; 8]);

        // Test GDC GETTOC + CHECK_CMD + BIOS savestate round-trip
        let mut bios = Bios::new();
        let mut flash = vec![0u8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0x09, 0x00]);
        let params_off = 0x22000;
        ram[params_off..params_off + 4].copy_from_slice(&1u32.to_le_bytes()); // HD area
        ram[params_off + 4..params_off + 8].copy_from_slice(&0x8C04_0000u32.to_le_bytes());
        let mut r = [0u32; 16];
        r[4] = gdc_cmd::GETTOC2;
        r[5] = 0x8C02_2000;
        r[6] = 0;
        r[7] = 0;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0020,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        let cmd_id = r[0];
        assert_eq!(cmd_id, 1);
        // Track 3 entry sits at index 2 (offset 8 in TOC) with FAD 45150 (0x00B05E)
        let t3 = u32::from_le_bytes([ram[0x40008], ram[0x40009], ram[0x4000A], ram[0x4000B]]);
        assert_eq!(t3 & 0x00FF_FFFF, GD_HD_START_FAD);

        let saved = dc_bus::state::save_bytes(&mut bios);
        let mut restored = Bios::new();
        dc_bus::state::load_bytes(&mut restored, saved).expect("load bios state");
        assert_eq!(restored.gdc.last_cmd_id, 1);
        assert_eq!(restored.gdc.last_bytes_transferred, 408);
    }

    #[test]
    fn wince_header_strip_vbr_sp_trampolines_and_gdc_retirement() {
        // Build a WinCE 0WINCEOS.BIN with the standard 2048-byte loader header.
        let mut wince = vec![0u8; 0x800 + 0x100];
        wince[0x00..0x04].copy_from_slice(&0x0000_1AD6u32.to_le_bytes());
        wince[0x10..0x14].copy_from_slice(&1u32.to_le_bytes()); // section count
        wince[0x14..0x18].copy_from_slice(&0x0C01_0000u32.to_le_bytes()); // load phys addr
        wince[0x18..0x1C].copy_from_slice(&0x0000_0800u32.to_le_bytes()); // payload offset
        wince[0x1C..0x20].copy_from_slice(&0x0000_0100u32.to_le_bytes()); // payload len
        wince[0x20..0x24].copy_from_slice(&0x0C01_0000u32.to_le_bytes()); // entry phys addr
        wince[0x800..0x808].copy_from_slice(&[0x09, 0x00, 0x09, 0x00, 0x01, 0xD0, 0x09, 0x00]);
        wince[0x840..0x844].copy_from_slice(b"ECEC");

        let mut disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &wince);
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let booted = boot_disc(&mut disc, &mut ram).expect("boot WinCE headered");
        assert!(booted.is_wince);
        assert_eq!(booted.pc, boot::IP_BIN_BOOTSTRAP1_PC);
        assert_eq!(booted.sp, boot::WINCE_BOOTSTRAP_SP);
        assert_eq!(booted.vbr, boot::WINCE_BOOTSTRAP_VBR);
        assert_eq!(booted.sp, 0x8C00_8000);
        assert_eq!(booted.vbr, 0x8C00_0000);
        assert_eq!(booted.binary_len, 0x100);
        assert_eq!(booted.g1_dma_end_addr, Some(0x0C01_0100));
        assert_eq!(
            u32::from_le_bytes([
                ram[0x00E0_1010],
                ram[0x00E0_1011],
                ram[0x00E0_1012],
                ram[0x00E0_1013]
            ]),
            1,
            "WinCE 2048-byte header must be staged at 0x8CE0_1000 for IP.BIN Bootstrap 2"
        );
        assert_eq!(&ram[BOOT_BIN_RAM_OFFSET + 0x40..BOOT_BIN_RAM_OFFSET + 0x44], b"ECEC");

        // Verify HLE RAM vectors: RTE;NOP trampolines, boot-mode word, and 0x8C00_10F0 GDC stub.
        let mut bios = Bios::new();
        let mut flash = vec![0u8; FLASH_SIZE];
        bios.init_flash(
            &mut flash,
            Region::Usa,
            Broadcast::Ntsc,
            CableType::Vga,
            Language::English,
        );
        install_hle_ram_vectors(&mut ram, &flash);
        assert_eq!(stubs::GDROM_MISC, 0x8C00_10F0);
        assert_eq!(&ram[0x0000..0x0004], &[0x2B, 0x00, 0x09, 0x00]);
        assert_eq!(&ram[0x0010..0x0014], &[0x2B, 0x00, 0x09, 0x00]);
        assert_eq!(u32::from_le_bytes([ram[0x48], ram[0x49], ram[0x4A], ram[0x4B]]), 0);

        // Verify GDC GET_VERS and GET_CMD_STAT retiring completed commands from 2 -> 0.
        let p_off = 0x24000usize;
        ram[p_off..p_off + 4].copy_from_slice(&0x8C02_5000u32.to_le_bytes());
        let mut r = [0u32; 16];
        r[4] = gdc_cmd::GET_VERS;
        r[5] = 0x8C02_4000;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0040,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        let cmd_id = r[0];
        assert!(ram[0x25000..0x25020].starts_with(b"GDC Version "));

        // First CHECK_CMD returns 2 (completed); second poll returns 0 (retired/idle).
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x8C02_6000;
        r[7] = 1;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0044,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        assert_eq!(r[0], 2);

        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x8C02_6000;
        r[7] = 1;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0048,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        assert_eq!(r[0], 0);
    }

    #[test]
    fn syscall_virtual_address_translation_and_tlb_fault_retry() {
        let mut bios = Bios::new();
        let mut flash = vec![0u8; FLASH_SIZE];
        bios.init_flash(
            &mut flash,
            Region::Usa,
            Broadcast::Ntsc,
            CableType::Vga,
            Language::English,
        );
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &[0x09, 0x00]);

        // Map WinCE P0 virtual pages to non-contiguous physical Main RAM pages:
        //   VA 0x080D_F000 -> PA 0x0C05_0000 (params + first part of TOC)
        //   VA 0x080E_0000 -> PA 0x0C09_0000 (second part of TOC across 4 KiB boundary)
        // Initially leave 0x080E_0000 unmapped to verify atomic TLB miss & retry.
        let mut map_second_page = false;
        let params_va = 0x080D_F790u32;
        let toc_va = 0x080D_FF00u32; // 256 bytes in page 0x080D_F000, 152 bytes in page 0x080E_0000
        // Write GETTOC2 params [1 (HD), toc_va] into physical page 0x0C05_0000 + 0x790.
        ram[0x50790..0x50794].copy_from_slice(&1u32.to_le_bytes());
        ram[0x50794..0x50798].copy_from_slice(&toc_va.to_le_bytes());

        let mut r = [0u32; 16];
        r[0] = 0xDEAD_BEEF;
        r[4] = gdc_cmd::GETTOC2;
        r[5] = params_va;
        r[6] = 0;
        r[7] = 0;

        // First attempt: page 0x080E_0000 is unmapped -> TLB fault, zero state mutation.
        {
            let mut tr = |va: u32, _is_write: bool| -> Result<u32, ()> {
                match va & !0xFFF {
                    0x080D_F000 => Ok(0x0C05_0000 | (va & 0xFFF)),
                    0x080E_0000 if map_second_page => Ok(0x0C09_0000 | (va & 0xFFF)),
                    _ => Err(()),
                }
            };
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_293E,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(ctx.tlb_fault);
        }
        assert_eq!(r[0], 0xDEAD_BEEF);
        assert_eq!(bios.syscalls_handled, 0);
        assert_eq!(bios.gdc.next_cmd_id, 1);
        assert_eq!(bios.gdc.last_cmd_id, 0);

        // Retry after WinCE VBR+0x400 maps 0x080E_0000 -> succeeds across both physical pages!
        map_second_page = true;
        {
            let mut tr = |va: u32, _is_write: bool| -> Result<u32, ()> {
                match va & !0xFFF {
                    0x080D_F000 => Ok(0x0C05_0000 | (va & 0xFFF)),
                    0x080E_0000 if map_second_page => Ok(0x0C09_0000 | (va & 0xFFF)),
                    _ => Err(()),
                }
            };
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_293E,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        assert_eq!(r[0], 1);
        assert_eq!(bios.syscalls_handled, 1);
        assert_eq!(bios.gdc.last_cmd_status, 2);
        // Track 3 entry at TOC + 8 -> VA 0x080D_FF08 -> PA 0x0C05_0F08.
        let t3 = u32::from_le_bytes([ram[0x50F08], ram[0x50F09], ram[0x50F0A], ram[0x50F0B]]);
        assert_eq!(t3 & 0x00FF_FFFF, GD_HD_START_FAD);
        // Lead-out entry at TOC + 404 (entry 101) -> VA 0x080E_0094 -> PA 0x0C09_0094!
        let lead_out = u32::from_le_bytes([ram[0x90094], ram[0x90095], ram[0x90096], ram[0x90097]]);
        assert_eq!(lead_out & 0x00FF_FFFF, GD_HD_START_FAD + 1000);
    }

    #[test]
    fn flash_sysconfig_offsets_and_sysinfo_cache() {
        let bios = Bios::new();
        let mut flash = vec![0u8; FLASH_SIZE];
        let mut ram = vec![0u8; MAIN_RAM_SIZE];

        // Default Region::Auto + Language::English + Broadcast::Auto -> USA / English / NTSC.
        bios.init_flash(
            &mut flash,
            Region::Auto,
            Broadcast::Auto,
            CableType::Vga,
            Language::English,
        );
        assert_eq!(&flash[0x1A000..0x1A005], b"00110");
        assert_eq!(&flash[0x1A0A0..0x1A0A5], b"00110");
        // P0 + 0x5E..0x60 must stay erased (0xFF, 0xFF) so Katana sySysInfoInit
        // does not overwrite 0x8C00_0070..0x72.
        assert_eq!(&flash[0x1A05E..0x1A060], &[0xFF, 0xFF]);

        // Partition 2 block 1 (0x1C040) = block_id 0x0005 (SYSCONFIG):
        //   blk[7] = language (1 = English), blk[8] = audio (0 = Stereo), blk[9] = autostart (0 = On).
        let blk = &flash[0x1C040..0x1C080];
        assert_eq!(u16::from_le_bytes([blk[0], blk[1]]), 0x0005);
        assert_ne!(
            u32::from_le_bytes([blk[2], blk[3], blk[4], blk[5]]),
            0,
            "SYSCONFIG timestamp must be initialized so retail BIOS skips Date/Time setup"
        );
        assert_eq!(blk[7], Language::English as u8);
        assert_eq!(blk[8], 0);
        assert_eq!(blk[9], 0);
        assert_eq!(u16::from_le_bytes([blk[62], blk[63]]), flash_crc16(&blk[0..62]));

        // install_hle_ram_vectors caches SYSINFO + SYSCONFIG at 0x8C00_0068..0x80.
        install_hle_ram_vectors(&mut ram, &flash);
        assert_eq!(&ram[0x70..0x75], b"00110");
        assert_eq!(ram[0x7D], Language::English as u8);
        assert_eq!(ram[0x7E], 0);
        assert_eq!(ram[0x7F], 0);

        // Japan + Japanese -> "00000" and blk[7] == 0.
        bios.init_flash(
            &mut flash,
            Region::Japan,
            Broadcast::Auto,
            CableType::Vga,
            Language::Japanese,
        );
        assert_eq!(&flash[0x1A000..0x1A005], b"00000");
        assert_eq!(flash[0x1C040 + 7], Language::Japanese as u8);
        install_hle_ram_vectors(&mut ram, &flash);
        assert_eq!(ram[0x7D], 0);

        // Europe + French + Broadcast::Auto -> "00231" (PAL) and blk[7] == 3.
        bios.init_flash(
            &mut flash,
            Region::Europe,
            Broadcast::Auto,
            CableType::Vga,
            Language::French,
        );
        assert_eq!(&flash[0x1A000..0x1A005], b"00231");
        assert_eq!(flash[0x1C040 + 7], Language::French as u8);
        install_hle_ram_vectors(&mut ram, &flash);
        assert_eq!(ram[0x7D], Language::French as u8);
    }

    #[test]
    fn gdc_dmaread_stream_chunked_transfer_and_tlb_retry() {
        let mut bios = Bios::new();
        let mut flash = vec![0u8; FLASH_SIZE];
        let mut ram = vec![0u8; MAIN_RAM_SIZE];

        // Synthetic disc with 3 distinct 2048-byte sectors at FAD 45150..45152.
        let mut sectors = std::collections::BTreeMap::new();
        for s in 0..3u32 {
            let mut buf = [0u8; 2048];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((s as usize * 67 + i) & 0xFF) as u8;
            }
            sectors.insert(GD_HD_START_FAD + s, buf);
        }
        let mut disc = SyntheticDisc {
            kind: DiscKind::GdRom,
            tracks: vec![TrackEntry {
                number: 3,
                start_fad: GD_HD_START_FAD,
                end_fad: GD_HD_START_FAD + 100,
                is_data: true,
                high_density: true,
            }],
            sectors,
        };

        // Open DMAREAD_STREAM(fad=45150, count=3, dst=0) via virtual params VA 0x0204_F000.
        ram[0x60000..0x60004].copy_from_slice(&GD_HD_START_FAD.to_le_bytes());
        ram[0x60004..0x60008].copy_from_slice(&3u32.to_le_bytes());
        ram[0x60008..0x6000C].copy_from_slice(&0u32.to_le_bytes()); // intentionally NULL!

        let mut map_page_b = false;
        let make_tr = |mapped: bool| {
            move |va: u32, _is_write: bool| -> Result<u32, ()> {
                match va & !0xFFF {
                    0x0204_F000 => Ok(0x0C06_0000 | (va & 0xFFF)), // params & status
                    0x0800_0000 => Ok(0x0C07_0000 | (va & 0xFFF)), // stream dst page 0
                    0x0800_1000 if mapped => Ok(0x0C08_0000 | (va & 0xFFF)), // stream dst page 1
                    _ => Err(()),
                }
            }
        };

        let mut r = [0u32; 16];
        r[4] = gdc_cmd::DMAREAD_STREAM;
        r[5] = 0x0204_F000;
        r[6] = 0;
        r[7] = 0;
        {
            let mut tr = make_tr(false);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2DC2,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        let cmd_id = r[0];
        assert_eq!(cmd_id, 1);
        assert!(bios.gdc.stream_active);
        assert_eq!(bios.gdc.last_cmd_status, 3); // CD_CMD_STREAMING

        // GET_CMD_STAT reports 3 (streaming) and remaining = 6144 bytes.
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F100;
        r[7] = 1;
        {
            let mut tr = make_tr(false);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2DD0,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        assert_eq!(r[0], 3);
        assert_eq!(
            u32::from_le_bytes([ram[0x6010C], ram[0x6010D], ram[0x6010E], ram[0x6010F]]),
            6144
        );

        // Chunk 1: REQ_DMA_TRANS(cmd_id, [0x0800_0000, 5000]) crosses into unmapped 0x0800_1000
        // -> atomic TLB fault, stream_offset stays 0!
        ram[0x60200..0x60204].copy_from_slice(&0x0800_0000u32.to_le_bytes());
        ram[0x60204..0x60208].copy_from_slice(&5000u32.to_le_bytes());
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F200;
        r[7] = 6;
        {
            let mut tr = make_tr(map_page_b);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2DE0,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(ctx.tlb_fault);
            assert!(!ctx.raise_gdrom_dma_irq);
        }
        assert_eq!(bios.gdc.stream_offset, 0);
        assert!(bios.gdc.stream_active);

        // Map page 0x0800_1000 and retry Chunk 1 (5000 bytes across 2.44 sectors + 2 pages).
        map_page_b = true;
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F200;
        r[7] = 6;
        {
            let mut tr = make_tr(map_page_b);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2DE0,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
            assert!(ctx.raise_gdrom_dma_irq);
        }
        assert_eq!(r[0], 0);
        assert_eq!(bios.gdc.stream_offset, 5000);
        assert_eq!(bios.gdc.last_cmd_status, 3);
        // Verify byte 0 (sector 0 byte 0) and byte 4096 (sector 2 byte 0 in second physical page).
        assert_eq!(ram[0x70000], 0);
        assert_eq!(ram[0x80000], (2 * 67) as u8);

        // CHECK_DMA_TRANS reports the remaining 1144 bytes ready in the stream buffer.
        ram[0x60300..0x60304].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F300;
        r[7] = 7;
        {
            let mut tr = make_tr(map_page_b);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2DF0,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        assert_eq!(r[0], 0);
        assert_eq!(u32::from_le_bytes(ram[0x60300..0x60304].try_into().unwrap()), 1144);

        // Chunk 2: drain remaining 1144 bytes -> status becomes 2 (COMPLETED).
        ram[0x60200..0x60204].copy_from_slice(&0x8C09_0000u32.to_le_bytes());
        ram[0x60204..0x60208].copy_from_slice(&1144u32.to_le_bytes());
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F200;
        r[7] = 6;
        {
            let mut tr = make_tr(map_page_b);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2E00,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        assert_eq!(r[0], 0);
        assert!(!bios.gdc.stream_active);
        assert_eq!(bios.gdc.last_cmd_status, 2);
        // Byte 5000 is sector 2 byte (5000 - 4096) = 904.
        assert_eq!(ram[0x90000], ((2 * 67 + 904) & 0xFF) as u8);

        // Final GET_CMD_STAT returns 2 (completed) and retires to 0.
        r = [0u32; 16];
        r[4] = cmd_id;
        r[5] = 0x0204_F100;
        r[7] = 1;
        {
            let mut tr = make_tr(map_page_b);
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_2E10,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut tr),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            assert!(!ctx.tlb_fault);
        }
        assert_eq!(r[0], 2);
        assert_eq!(bios.gdc.last_cmd_status, 0);
    }

    #[test]
    fn romfont_covers_ascii_latin1_hwkana_and_jis_x_0208_ikaruga_glyphs() {
        let bios = Bios::new();
        let rom = bios.rom();

        // Half-width ASCII: space (0x20) is blank, 'A' and Yen (index 95 = 0x0D5C) are populated.
        let space_off = BIOS_FONT_ROM_OFFSET;
        assert!(rom[space_off..space_off + HALF_WIDTH_GLYPH_BYTES].iter().all(|&b| b == 0));
        let a_off = BIOS_FONT_ROM_OFFSET + ((b'A' - 0x20) as usize) * HALF_WIDTH_GLYPH_BYTES;
        assert!(rom[a_off..a_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));
        let yen_off = BIOS_FONT_ROM_OFFSET + 95 * HALF_WIDTH_GLYPH_BYTES;
        assert_eq!(yen_off - BIOS_FONT_ROM_OFFSET, 0x0D5C);
        assert!(rom[yen_off..yen_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));

        // Half-width ISO-8859-1 (e.g. 0xE9 = 'é') and Half-width Katakana (e.g. 0xB1 = 'ｱ').
        let eacute_off =
            BIOS_FONT_ROM_OFFSET + ROMFONT_LATIN1_OFFSET + (0xE9 - 0xA0) * HALF_WIDTH_GLYPH_BYTES;
        assert!(rom[eacute_off..eacute_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));
        let hwkana_off =
            BIOS_FONT_ROM_OFFSET + ROMFONT_HWKANA_OFFSET + (0xB1 - 0xA0) * HALF_WIDTH_GLYPH_BYTES;
        assert!(rom[hwkana_off..hwkana_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));

        // Ideographic full-width space (Ku 1, Ten 1) is blank at 0x02880.
        let id_space = BIOS_FONT_ROM_OFFSET + jis_kuten_offset(1, 1).expect("Ku 1 Ten 1");
        assert_eq!(id_space - BIOS_FONT_ROM_OFFSET, ROMFONT_NONKANJI_OFFSET);
        assert!(rom[id_space..id_space + FULL_WIDTH_GLYPH_BYTES].iter().all(|&b| b == 0));

        // Exact JIS X 0208 (ku, ten) glyphs used in Ikaruga's startup VMU prompt:
        // "【 データファイルを作成中です 】 / メモリーカードを抜かないで下さい。 / スタート...開始..."
        let ikaruga_glyphs: &[(&str, u8, u8)] = &[
            ("【", 1, 58),
            ("】", 1, 59),
            ("。", 1, 3),
            ("ー", 1, 28),
            ("デ", 5, 39),
            ("タ", 5, 31),
            ("ス", 5, 25),
            ("を", 4, 82),
            ("作", 26, 78),
            ("成", 32, 46),
            ("中", 35, 70),
            ("開", 19, 11),
            ("始", 27, 47),
            // Level-2 Kanji check: Ku 48 Ten 1 ('弌') at exact 0x42F90 boundary
            ("弌", 48, 1),
        ];
        assert_eq!(jis_kuten_offset(16, 1), Some(ROMFONT_L1_KANJI_OFFSET));
        assert_eq!(jis_kuten_offset(48, 1), Some(ROMFONT_L2_KANJI_OFFSET));
        for &(label, ku, ten) in ikaruga_glyphs {
            let rel = jis_kuten_offset(ku, ten).expect("valid JIS Ku-Ten");
            let off = BIOS_FONT_ROM_OFFSET + rel;
            let glyph = &rom[off..off + FULL_WIDTH_GLYPH_BYTES];
            assert!(
                glyph.iter().any(|&b| b != 0),
                "expected non-empty 24x24 glyph for '{label}' (Ku {ku}, Ten {ten}, rel 0x{rel:X})"
            );
        }

        // Clean geometric VMU/controller icons at 0x7E900..0x7EF30.
        let icon0 = BIOS_FONT_ROM_OFFSET + ROMFONT_ICONS_OFFSET;
        assert!(rom[icon0..icon0 + FULL_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));
    }

    #[test]
    fn boot_initial_sr_selects_register_bank_1() {
        // Dreamcast BIOS / IP.BIN hands off with MD=1, RB=1, BL=0, IMASK=15
        // (0x6000_00F0). Katana/Shinobi games such as Sonic Adventure keep
        // SR.RB=1 during normal execution and temporarily clear SR.RB=0 to
        // borrow bank 0 as scratch in Ninja Z-clipping routines before
        // unconditionally restoring SR.RB=1 on return.
        assert_eq!(BOOT_INITIAL_SR, 0x6000_00F0);
        assert_ne!(BOOT_INITIAL_SR & (1 << 30), 0, "MD must be set");
        assert_ne!(BOOT_INITIAL_SR & (1 << 29), 0, "RB must be set (bank 1)");
        assert_eq!(BOOT_INITIAL_SR & (1 << 28), 0, "BL must be clear");
        assert_eq!(BOOT_INITIAL_SR & 0xF0, 0xF0, "IMASK must be 15");

        let payload = [0x09u8, 0x00, 0x0B, 0x00];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &payload);
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let booted = boot_disc(&mut disc, &mut ram).expect("boot 1ST_READ.BIN");
        assert_eq!(booted.sr, 0x6000_00F0);
    }

    #[test]
    fn direct_non_wince_boot_clears_vbr_and_sg_handle_tail() {
        // Early Shinobi 1.0x discs pad IP.BIN sector 15 (0x8C00_F800..0x8C00_FFFF)
        // with title text and ASCII spaces (0x2020_2020). Direct non-WinCE boot
        // skips IP.BIN Bootstrap 2, so it must zero 0x8C00_F400..0x8C00_FFFF to
        // keep Shinobi's sg library handle pointer at 0x8C00_FFF0 clear.
        let payload = [0x09u8, 0x00, 0x0B, 0x00];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &payload);
        // Fill IP.BIN sector 15 (FAD 45150 + 15) with space padding.
        disc.sectors.insert(GD_HD_START_FAD + 15, [0x20u8; 2048]);

        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let booted = boot_disc(&mut disc, &mut ram).expect("boot 1ST_READ.BIN");
        assert!(!booted.is_wince);
        assert!(ram[0xF400..0x10000].iter().all(|&b| b == 0));
        // IP.BIN header at 0x8C00_8000 remains intact.
        assert!(ram[0x8000..0x8010].starts_with(b"SEGA SEGAKATANA"));
    }

    #[test]
    fn gdc_play_play2_pause_release_stop_emit_cdda_commands() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0x09, 0x00, 0x0B, 0x00]);
        disc.tracks.push(TrackEntry {
            number: 4,
            start_fad: 50_000,
            end_fad: 52_000,
            is_data: false,
            high_density: true,
        });

        let p_va = 0x8C02_6000u32;
        let run_gdc = |bios: &mut Bios,
                       ram: &mut [u8],
                       flash: &mut [u8],
                       disc: &mut SyntheticDisc,
                       cmd: u32,
                       params: &[u32]| {
            for (i, &w) in params.iter().enumerate() {
                let off = 0x02_6000 + i * 4;
                ram[off..off + 4].copy_from_slice(&w.to_le_bytes());
            }
            let mut r = [0u32; 16];
            r[4] = cmd;
            r[5] = p_va;
            r[6] = 0;
            r[7] = 0;
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram,
                flash,
                disc: Some(disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            let id = r[0];
            // Retire via GET_CMD_STAT so next command can enqueue.
            r[4] = id;
            r[5] = 0;
            r[7] = 1;
            let mut ctx2 = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram,
                flash,
                disc: Some(disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx2);
        };

        run_gdc(&mut bios, &mut ram, &mut flash, &mut disc, gdc_cmd::PLAY, &[4, 4, 0x0F]);
        assert_eq!(
            bios.gdc.pending_cdda.take(),
            Some(CddaCommand::Play { start_fad: 50_000, end_fad: 52_001, repeat: 0x0F })
        );
        run_gdc(&mut bios, &mut ram, &mut flash, &mut disc, gdc_cmd::PAUSE, &[]);
        assert_eq!(bios.gdc.pending_cdda.take(), Some(CddaCommand::Pause));
        run_gdc(&mut bios, &mut ram, &mut flash, &mut disc, gdc_cmd::RELEASE, &[]);
        assert_eq!(bios.gdc.pending_cdda.take(), Some(CddaCommand::Resume));
        run_gdc(&mut bios, &mut ram, &mut flash, &mut disc, gdc_cmd::PLAY2, &[50_100, 51_000, 2]);
        assert_eq!(
            bios.gdc.pending_cdda.take(),
            Some(CddaCommand::Play { start_fad: 50_100, end_fad: 51_000, repeat: 2 })
        );
        run_gdc(&mut bios, &mut ram, &mut flash, &mut disc, gdc_cmd::STOP, &[]);
        assert_eq!(bios.gdc.pending_cdda.take(), Some(CddaCommand::Stop));
    }

    #[test]
    fn gdc_pioread_stream_ex_check_pio_trans_and_callback_dispatch() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &[0x09, 0x00, 0x0B, 0x00]);
        let mut sec0 = [0u8; 2048];
        let mut sec1 = [0u8; 2048];
        sec0.fill(0xA5);
        sec1.fill(0x5A);
        disc.sectors.insert(45_200, sec0);
        disc.sectors.insert(45_201, sec1);

        let call = |bios: &mut Bios,
                    ram: &mut [u8],
                    flash: &mut [u8],
                    disc: &mut SyntheticDisc,
                    r4: u32,
                    r5: u32,
                    r7: u32|
         -> u32 {
            let mut r = [0u32; 16];
            r[4] = r4;
            r[5] = r5;
            r[7] = r7;
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01DE_1000,
                ram,
                flash,
                disc: Some(disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            r[0]
        };

        // REQ_CMD(PIOREAD_STREAM_EX = 0x27, [fad=45200, count=2]) -> cmd_id
        ram[0x02_0000..0x02_0004].copy_from_slice(&45_200u32.to_le_bytes());
        ram[0x02_0004..0x02_0008].copy_from_slice(&2u32.to_le_bytes());
        let id = call(
            &mut bios,
            &mut ram,
            &mut flash,
            &mut disc,
            gdc_cmd::PIOREAD_STREAM_EX,
            0x8C02_0000,
            0,
        );
        assert_ne!(id, 0);
        assert_eq!(call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0020, 1), 3);

        // Register PIO completion callback (r7 = 11).
        call(&mut bios, &mut ram, &mut flash, &mut disc, 0x01DE_5724, 0x0003_0124, 11);

        // CHECK_PIO_TRANS (r7 = 13) reports 4096 ready bytes.
        call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0040, 13);
        let ready = u32::from_le_bytes(ram[0x02_0040..0x02_0044].try_into().unwrap());
        assert_eq!(ready, 4096);

        // REQ_PIO_TRANS (r7 = 12) transfers first 2048 bytes to 0x8C03_0000.
        ram[0x02_0050..0x02_0054].copy_from_slice(&0x8C03_0000u32.to_le_bytes());
        ram[0x02_0054..0x02_0058].copy_from_slice(&2048u32.to_le_bytes());
        assert_eq!(call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0050, 12), 0);
        assert!(ram[0x03_0000..0x03_0800].iter().all(|&b| b == 0xA5));

        // EXEC_SERVER (r7 = 2) emits the registered PIO callback tail-call.
        call(&mut bios, &mut ram, &mut flash, &mut disc, 0, 0, 2);
        assert_eq!(bios.gdc.pending_pio_callback.take(), Some((0x01DE_5724, 0x0003_0124)));

        // Second CHECK_PIO_TRANS reports 2048 bytes remaining, REQ_PIO_TRANS completes stream.
        call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0040, 13);
        assert_eq!(u32::from_le_bytes(ram[0x02_0040..0x02_0044].try_into().unwrap()), 2048);
        ram[0x02_0050..0x02_0054].copy_from_slice(&0x8C04_0000u32.to_le_bytes());
        ram[0x02_0054..0x02_0058].copy_from_slice(&2048u32.to_le_bytes());
        assert_eq!(call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0050, 12), 0);
        assert!(ram[0x04_0000..0x04_0800].iter().all(|&b| b == 0x5A));
        assert_eq!(call(&mut bios, &mut ram, &mut flash, &mut disc, id, 0x8C02_0020, 1), 2);
    }

    #[test]
    fn gdc_stream_transfer_resumes_past_evicted_tlb_pages_for_large_reads() {
        // Simulate a 32-entry LRU TLB on a 68-page (272 KiB) REQ_PIO_TRANS.
        // Without intra-chunk resume progress, re-probing from page 0 after
        // page 32 evicts page 0 would livelock forever (observed in WinCE Troia).
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &[0x09, 0x00, 0x0B, 0x00]);
        let num_sectors = 136u32; // 136 * 2048 = 278,528 B = 68 x 4 KiB pages
        for s in 0..num_sectors {
            let mut buf = [0u8; 2048];
            buf.fill((s & 0xFF) as u8);
            disc.sectors.insert(45_300 + s, buf);
        }

        // Open PIOREAD_STREAM_EX for 136 sectors.
        ram[0x02_0000..0x02_0004].copy_from_slice(&45_300u32.to_le_bytes());
        ram[0x02_0004..0x02_0008].copy_from_slice(&num_sectors.to_le_bytes());
        let mut r = [0u32; 16];
        r[4] = gdc_cmd::PIOREAD_STREAM_EX;
        r[5] = 0x8C02_0000;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x01D5_1000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        let id = r[0];
        assert_ne!(id, 0);

        // params = [dst_va = 0x0C01_0000, len = 278_528]
        ram[0x02_0050..0x02_0054].copy_from_slice(&0x0C01_0000u32.to_le_bytes());
        ram[0x02_0054..0x02_0058].copy_from_slice(&(num_sectors * 2048).to_le_bytes());

        let mut tlb: std::collections::VecDeque<u32> = std::collections::VecDeque::new();
        let mut faults = 0u32;
        loop {
            let mut r = [0u32; 16];
            r[4] = id;
            r[5] = 0x8C02_0050;
            r[7] = 12; // REQ_PIO_TRANS
            let mut fault_va = None;
            let mut tr = |va: u32, _w: bool| -> Result<u32, ()> {
                if va >= 0x8000_0000 {
                    return Ok(va & 0x1FFF_FFFF);
                }
                let page = va & !0xFFF;
                if tlb.contains(&page) {
                    Ok(0x0C00_0000 + (va - 0x0C00_0000) + 0x0010_0000)
                } else {
                    fault_va = Some(page);
                    Err(())
                }
            };
            let tlb_fault = {
                let mut ctx = SyscallContext {
                    r: &mut r,
                    pc: stubs::GDROM_MISC,
                    pr: 0x01D5_188A,
                    ram: &mut ram,
                    flash: &mut flash,
                    disc: Some(&mut disc),
                    translate_va: Some(&mut tr),
                    tlb_fault: false,
                    raise_gdrom_dma_irq: false,
                    write_phys: None,
                };
                bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
                ctx.tlb_fault
            };
            if !tlb_fault {
                assert_eq!(r[0], 0);
                break;
            }
            faults += 1;
            assert!(faults <= 80, "livelocked on UTLB eviction after {faults} faults");
            if let Some(p) = fault_va {
                if tlb.len() >= 32 {
                    tlb.pop_front();
                }
                tlb.push_back(p);
            }
        }
        assert_eq!(faults, 68);
        assert_eq!(bios.gdc.stream_chunk_progress, 0);
        assert_eq!(ram[0x11_0000], 0);
        assert_eq!(ram[0x11_0000 + 135 * 2048], 135);
    }

    #[test]
    fn gdc_reqstat_writes_four_individual_u32_outputs_without_clobbering_adjacent_globals() {
        // WinCE gdrom.dll (e.g. Resident Evil 2) passes four separate u32 output
        // pointers in descending order [0x8C02_6140, 0x8C02_613C, 0x8C02_6138, 0x8C02_6134]
        // to GDCCMD_REQ_STAT (cmd = 36). Writing a contiguous 16-byte struct to
        // params[0] would both leave params[1..4] unwritten and clobber adjacent
        // driver globals at 0x8C02_6144..0x8C02_614F.
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("0WINCEOS.BIN", "0799A11", &[0x09, 0x00, 0x0B, 0x00]);

        let p0 = 0x8C02_6140u32;
        let p1 = 0x8C02_613Cu32;
        let p2 = 0x8C02_6138u32;
        let p3 = 0x8C02_6134u32;
        let sentinel0 = 0x0003_0124u32;
        let sentinel1 = 0x0CFC_ACE6u32;
        let sentinel2 = 0x0CFC_AD1Eu32;
        ram[0x02_6144..0x02_6148].copy_from_slice(&sentinel0.to_le_bytes());
        ram[0x02_6148..0x02_614C].copy_from_slice(&sentinel1.to_le_bytes());
        ram[0x02_614C..0x02_6150].copy_from_slice(&sentinel2.to_le_bytes());

        let params_va = 0x8C02_6000u32;
        for (i, ptr) in [p0, p1, p2, p3].into_iter().enumerate() {
            let off = 0x02_6000 + i * 4;
            ram[off..off + 4].copy_from_slice(&ptr.to_le_bytes());
        }

        let mut regs = [0u32; 16];
        regs[4] = gdc_cmd::REQSTAT;
        regs[5] = params_va;
        regs[6] = 0;
        regs[7] = 0; // REQ_CMD
        let mut ctx = SyscallContext {
            r: &mut regs,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0000,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        let cmd_id = regs[0];
        assert_ne!(cmd_id, 0);

        let read_u32 = |buf: &[u8], off: usize| -> u32 {
            u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
        };
        assert_eq!(read_u32(&ram, 0x02_6140), 1, "p0 must receive drive_state (Pause/ready)");
        assert_eq!(read_u32(&ram, 0x02_613C), 0x80, "p1 must receive GD-ROM disc format");
        assert_eq!(read_u32(&ram, 0x02_6138) & 0x00FF_FFFF, 45_150, "p2 must receive current FAD");
        assert_eq!(read_u32(&ram, 0x02_6134), 0x0301, "p3 must receive track/index");
        assert_eq!(read_u32(&ram, 0x02_6144), sentinel0, "p0+4 must not be clobbered");
        assert_eq!(read_u32(&ram, 0x02_6148), sentinel1, "p0+8 must not be clobbered");
        assert_eq!(read_u32(&ram, 0x02_614C), sentinel2, "p0+12 must not be clobbered");
    }

    #[test]
    fn gdc_req_cmd_returns_busy_zero_while_previous_command_unretired() {
        // Shinobi gdFs (e.g. Jet Set Radio) relies on GDCCMD_REQ_CMD returning 0
        // (busy / queue full) when an asynchronous DMAREAD handle has not yet been
        // retired via GET_CMD_STAT, so periodic GETSCD polls do not displace the
        // active DMAREAD handle before gdFsExecServer polls it.
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0x09, 0x00, 0x0B, 0x00]);

        // Issue DMAREAD of 1 sector at GD_HD_START_FAD into 0x0C03_0000.
        let dma_params = 0x8C02_0000u32;
        ram[0x02_0000..0x02_0004].copy_from_slice(&GD_HD_START_FAD.to_le_bytes());
        ram[0x02_0004..0x02_0008].copy_from_slice(&1u32.to_le_bytes());
        ram[0x02_0008..0x02_000C].copy_from_slice(&0x0C03_0000u32.to_le_bytes());

        let mut regs = [0u32; 16];
        regs[4] = gdc_cmd::DMAREAD;
        regs[5] = dma_params;
        regs[6] = 0;
        regs[7] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        let dma_id = regs[0];
        assert_ne!(dma_id, 0);

        // Interleaved GETSCD while DMAREAD is unretired must return 0 (busy)
        // and leave `dma_id` intact.
        let scd_params = 0x8C02_0040u32;
        ram[0x02_0040..0x02_0044].copy_from_slice(&1u32.to_le_bytes());
        ram[0x02_0044..0x02_0048].copy_from_slice(&14u32.to_le_bytes());
        ram[0x02_0048..0x02_004C].copy_from_slice(&0x8C02_0100u32.to_le_bytes());
        regs = [0u32; 16];
        regs[4] = gdc_cmd::GETSCD;
        regs[5] = scd_params;
        regs[6] = 0;
        regs[7] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert_eq!(regs[0], 0, "interleaved REQ_CMD must return 0 while prior handle is unretired");

        // Pump EXEC_SERVER (r7 = 2) so the queued DMAREAD completes.
        regs = [0u32; 16];
        regs[6] = 0;
        regs[7] = 2; // EXEC_SERVER
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }

        // Polling GET_CMD_STAT(dma_id) must report COMPLETED (2) and retire it.
        regs = [0u32; 16];
        regs[4] = dma_id;
        regs[5] = 0x8C02_0200;
        regs[6] = 0;
        regs[7] = 1; // GET_CMD_STAT
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert_eq!(regs[0], 2, "DMAREAD handle must complete with status 2");

        // Now that DMAREAD is retired, GETSCD must succeed with a new handle.
        regs = [0u32; 16];
        regs[4] = gdc_cmd::GETSCD;
        regs[5] = scd_params;
        regs[6] = 0;
        regs[7] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert_ne!(regs[0], 0, "GETSCD must succeed once prior handle is retired");
    }

    #[test]
    fn gdc_getses_reports_two_sessions_for_multisession_milcd() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = SyntheticDisc {
            kind: DiscKind::CdRom,
            tracks: vec![
                TrackEntry {
                    number: 1,
                    start_fad: 150,
                    end_fad: 2586,
                    is_data: false,
                    high_density: false,
                },
                TrackEntry {
                    number: 2,
                    start_fad: 13_986,
                    end_fad: 15_250,
                    is_data: true,
                    high_density: false,
                },
            ],
            sectors: std::collections::BTreeMap::new(),
        };

        let call_getses = |bios: &mut Bios,
                           ram: &mut [u8],
                           flash: &mut [u8],
                           disc: &mut SyntheticDisc,
                           session: u32,
                           out_tr_off: usize,
                           out_fad_off: usize| {
            let params_off = 0x2_0000usize;
            ram[params_off..params_off + 4].copy_from_slice(&session.to_le_bytes());
            ram[params_off + 4..params_off + 8]
                .copy_from_slice(&((0x8C00_0000u32 + out_tr_off as u32).to_le_bytes()));
            ram[params_off + 8..params_off + 12]
                .copy_from_slice(&((0x8C00_0000u32 + out_fad_off as u32).to_le_bytes()));
            let mut regs = [0u32; 16];
            regs[4] = gdc_cmd::GETSES;
            regs[5] = 0x8C02_0000;
            regs[6] = 0;
            regs[7] = 0;
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram,
                flash,
                disc: Some(disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            let cmd_id = regs[0];
            assert_ne!(cmd_id, 0);
            // Retire handle via GET_CMD_STAT
            let mut r2 = [0u32; 16];
            r2[4] = cmd_id;
            r2[5] = 0x8C02_0100;
            r2[6] = 0;
            r2[7] = 1;
            let mut ctx2 = SyscallContext {
                r: &mut r2,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram,
                flash,
                disc: Some(disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx2);
        };

        // Session 0 -> 2 sessions total, lead-out = 15250
        call_getses(&mut bios, &mut ram, &mut flash, &mut disc, 0, 0x2_0204, 0x2_0200);
        let cnt = u32::from_le_bytes(ram[0x2_0204..0x2_0208].try_into().unwrap());
        let lead_out = u32::from_le_bytes(ram[0x2_0200..0x2_0204].try_into().unwrap());
        assert_eq!(cnt, 2);
        assert_eq!(lead_out, 15_250);

        // Session 2 -> Track 2 at FAD 13986
        call_getses(&mut bios, &mut ram, &mut flash, &mut disc, 2, 0x2_0224, 0x2_0220);
        let tr = u32::from_le_bytes(ram[0x2_0224..0x2_0228].try_into().unwrap());
        let ses2_fad = u32::from_le_bytes(ram[0x2_0220..0x2_0224].try_into().unwrap());
        assert_eq!(tr, 2);
        assert_eq!(ses2_fad, 13_986);

        // GET_DRV_STAT (r7=4) reports CD-ROM XA / MIL-CD disc type 0x20 (matching retail BIOS).
        let mut r_stat = [0u32; 16];
        r_stat[4] = 0x8C02_0240;
        r_stat[6] = 0;
        r_stat[7] = 4;
        let mut ctx_stat = SyscallContext {
            r: &mut r_stat,
            pc: stubs::GDROM_MISC,
            pr: 0x8C01_0000,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx_stat);
        assert_eq!(u32::from_le_bytes(ram[0x2_0240..0x2_0244].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(ram[0x2_0244..0x2_0248].try_into().unwrap()), 0x20);
    }

    #[test]
    fn gdc_dmaread_stream_targets_vram_via_write_phys() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut vram_writes: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut disc = SyntheticDisc {
            kind: DiscKind::GdRom,
            tracks: vec![TrackEntry {
                number: 3,
                start_fad: 45_150,
                end_fad: 45_200,
                is_data: true,
                high_density: true,
            }],
            sectors: [(45_150, [0x5Au8; 2048])].into_iter().collect(),
        };

        // Open DMAREAD_STREAM (0x26) for 1 sector at FAD 45150.
        ram[0x2_0000..0x2_0004].copy_from_slice(&45_150u32.to_le_bytes());
        ram[0x2_0004..0x2_0008].copy_from_slice(&1u32.to_le_bytes());
        let mut r = [0u32; 16];
        r[4] = gdc_cmd::DMAREAD_STREAM;
        r[5] = 0x8C02_0000;
        r[7] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        let cmd_id = r[0];
        assert_ne!(cmd_id, 0);

        // Stream directly into 64-bit VRAM physical address 0x0433_A600 (WinCE pattern).
        ram[0x2_0010..0x2_0014].copy_from_slice(&0x0433_A600u32.to_le_bytes());
        ram[0x2_0014..0x2_0018].copy_from_slice(&2048u32.to_le_bytes());
        let mut r2 = [0u32; 16];
        r2[4] = cmd_id;
        r2[5] = 0x8C02_0010;
        r2[7] = 6; // REQ_DMA_TRANS
        let raised = {
            let mut hook = |phys: u32, data: &[u8]| -> bool {
                vram_writes.push((phys, data.to_vec()));
                true
            };
            let mut ctx = SyscallContext {
                r: &mut r2,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: Some(&mut hook),
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
            ctx.raise_gdrom_dma_irq
        };
        assert_eq!(r2[0], 0);
        assert!(raised, "REQ_DMA_TRANS to 64-bit VRAM must raise GDROM_DMA_DONE");
        assert_eq!(vram_writes.len(), 1);
        assert_eq!(vram_writes[0].0, 0x0433_A600);
        assert_eq!(vram_writes[0].1, vec![0x5Au8; 2048]);
    }

    #[test]
    fn menu_check_disc_r4_2_writes_ip_header_to_0x8c00_8100() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut ip_sector = [b' '; 2048];
        ip_sector[0x00..0x0F].copy_from_slice(b"SEGA SEGAKATANA");
        ip_sector[0x25..0x2E].copy_from_slice(b"GD-ROM1/2");
        ip_sector[0x40..0x4A].copy_from_slice(b"T17704N   ");
        let mut disc = SyntheticDisc {
            kind: DiscKind::GdRom,
            tracks: vec![TrackEntry {
                number: 3,
                start_fad: 45_150,
                end_fad: 45_200,
                is_data: true,
                high_density: true,
            }],
            sectors: [(45_150, ip_sector)].into_iter().collect(),
        };

        // Pre-populate 0x8C00_8100 with TOC1 (as loaded by boot_disc) and verify
        // Menu(r4 = 2) replaces it with the mounted disc's 256-byte IP.BIN header.
        ram[0x8100..0x8104].copy_from_slice(b"TOC1");
        let mut r = [0u32; 16];
        r[4] = 2;
        let mut ctx = SyscallContext {
            r: &mut r,
            pc: stubs::MENU,
            pr: 0x8C14_18DE,
            ram: &mut ram,
            flash: &mut flash,
            disc: Some(&mut disc),
            translate_va: None,
            tlb_fault: false,
            raise_gdrom_dma_irq: false,
            write_phys: None,
        };
        bios.handle_syscall(BiosSyscall::Menu, &mut ctx);
        assert_eq!(r[0], 0);
        assert_eq!(&ram[0x8100..0x810F], b"SEGA SEGAKATANA");
        assert_eq!(&ram[0x8125..0x812E], b"GD-ROM1/2");
        assert_eq!(&ram[0x8140..0x814A], b"T17704N   ");
    }

    #[test]
    fn menu_r4_1_and_neg1_request_menu_exit_and_r4_0_requests_reboot() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];

        // r4 = 1: in-game A+B+X+Y+Start soft reset (`syBtExit`) requests menu exit.
        let mut r = [0u32; 16];
        r[4] = 1;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::MENU,
                pr: 0x0C02_A1D8,
                ram: &mut ram,
                flash: &mut flash,
                disc: None,
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::Menu, &mut ctx);
        }
        assert_eq!(r[0], 0);
        assert!(bios.menu_exit_requested);
        assert!(!bios.reboot_requested);

        // r4 = 0: reboot requested.
        bios.menu_exit_requested = false;
        r[4] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::MENU,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: None,
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::Menu, &mut ctx);
        }
        assert!(bios.reboot_requested);
        assert!(!bios.menu_exit_requested);

        // r4 = 0xFFFF_FFFF: exit to BIOS menu requested.
        bios.reboot_requested = false;
        r[4] = 0xFFFF_FFFF;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::MENU,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: None,
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::Menu, &mut ctx);
        }
        assert!(bios.menu_exit_requested);
        assert!(!bios.reboot_requested);
    }

    #[test]
    fn gdc_cmd_read_prereads_without_writing_guest_ram() {
        let mut bios = Bios::new();
        let mut ram = vec![0xAAu8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0x09, 0x00, 0x0B, 0x00]);

        // Params at 0x8C02_0000: [fad = 45150, count = 1, p2 = 0x0000_0000]
        ram[0x02_0000..0x02_0004].copy_from_slice(&45_150u32.to_le_bytes());
        ram[0x02_0004..0x02_0008].copy_from_slice(&1u32.to_le_bytes());
        ram[0x02_0008..0x02_000C].copy_from_slice(&0u32.to_le_bytes());

        // Map VA 0 -> physical 0x0C01_1000 (simulating an MMU game with VA 0 mapped).
        let mut translate = |va: u32, _is_write: bool| -> Result<u32, ()> {
            if va < 0x1000 { Ok(0x0C01_1000 + va) } else { Ok(va & 0x1FFF_FFFF) }
        };

        let mut r = [0u32; 16];
        r[4] = gdc_cmd::READ;
        r[5] = 0x8C02_0000;
        r[6] = 0;
        r[7] = 0;
        {
            let mut ctx = SyscallContext {
                r: &mut r,
                pc: stubs::GDROM_MISC,
                pr: 0x8C02_0FC6,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: Some(&mut translate),
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert_ne!(r[0], 0);
        assert!(bios.gdc.stream_active);
        assert_eq!(bios.gdc.current_fad, 45_150);
        assert_eq!(bios.gdc.last_cmd_status, 3);
        // Guest RAM at 0x0C01_1000 (mapped from VA 0) must remain completely untouched.
        assert!(ram[0x01_1000..0x01_1800].iter().all(|&b| b == 0xAA));
    }

    #[test]
    fn seed_playlog_entry_writes_valid_partition3_blocks_and_crcs() {
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        flash_init::init_clean_flash(
            &mut flash,
            Region::Japan,
            Broadcast::Ntsc,
            CableType::Vga,
            Language::Japanese,
        );
        // Before seeding, Partition 3 allocation bitmap is all free (0xFF).
        assert_eq!(flash[0x17FC0], 0xFF);

        flash_init::seed_playlog_entry(&mut flash, b"HDR-0115  ");
        assert_eq!(flash[0x17FC0], 0x0F);

        let mut combined = [0u8; 240];
        for i in 0..4usize {
            let off = 0x10000 + (i + 1) * 64;
            let blk = &flash[off..off + 64];
            let block_id = u16::from_le_bytes([blk[0], blk[1]]);
            assert_eq!(block_id, 24 + i as u16);
            let stored_crc = u16::from_le_bytes([blk[62], blk[63]]);
            assert_eq!(stored_crc, flash_init::flash_crc16(&blk[0..62]));
            combined[i * 60..(i + 1) * 60].copy_from_slice(&blk[2..62]);
        }
        assert_eq!(&combined[2..12], b"HDR-0115  ");
        let payload_crc = u16::from_le_bytes([combined[112], combined[113]]);
        assert_eq!(payload_crc, flash_init::flash_crc16(&combined[2..112]));
    }

    #[test]
    fn hle_bios_rom_fills_non_font_region_with_sh4_nop() {
        let bios = Bios::new();
        let rom = bios.rom();
        assert_eq!(rom.len(), BIOS_SIZE);

        // Low 1 KiB (0x0000_0000..0x0000_0400) stays zeroed so NULL-struct reads see NULL.
        assert!(rom[..0x0000_0400].iter().all(|&b| b == 0));
        // 0x0000_0400..0x0000_1000 is filled with SH-4 NOP (0x0009 LE, bit 0 == 1).
        for chunk in rom[0x0000_0400..0x0000_1000].as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*chunk);
            assert_eq!(word, 0x0009_0009);
            assert_eq!(word & 1, 1);
        }
        // 0x0000_1000..BIOS_FONT_ROM_OFFSET stays zeroed (prevents 0x0009_0009 pointer loops)
        // and font table at 0x0010_0020 is intact.
        assert!(rom[0x0000_1000..BIOS_FONT_ROM_OFFSET].iter().all(|&b| b == 0));
        let a_off = BIOS_FONT_ROM_OFFSET + ((b'A' - 0x20) as usize) * HALF_WIDTH_GLYPH_BYTES;
        assert!(rom[a_off..a_off + HALF_WIDTH_GLYPH_BYTES].iter().any(|&b| b != 0));
    }

    #[test]
    fn iso9660_root_file_prefers_big_endian_extent_and_length_over_le_decoy() {
        let decoy = b"Thanks for buying this product";
        let real_bin = [0x09u8, 0x00, 0x0B, 0x00, 0xDE, 0xAD, 0xBE, 0xEF];
        let mut disc = build_synthetic_disc("WWWXXXXX.TXT", "0799A10", decoy);

        // Place real executable at LBA 45_050 (FAD 45_200) and update the root
        // directory record's ECMA-119 big-endian extent (+6..+10) and length
        // (+14..+18) while leaving the little-endian fields pointing at the decoy.
        let mut real_sec = [0u8; 2048];
        real_sec[..real_bin.len()].copy_from_slice(&real_bin);
        disc.sectors.insert(45_050 + 150, real_sec);

        let dir = disc.sectors.get_mut(&(45_020 + 150)).expect("root dir sector");
        dir[6..10].copy_from_slice(&45_050u32.to_be_bytes());
        dir[14..18].copy_from_slice(&(real_bin.len() as u32).to_be_bytes());

        let loaded =
            read_iso9660_root_file(&mut disc, GD_HD_START_FAD, "WWWXXXXX.TXT").expect("read BE");
        assert_eq!(loaded, real_bin);
    }

    #[test]
    fn custom_ip_bootstrap_detected_while_standard_trampolines_use_direct_boot() {
        let payload = [0x09u8, 0x00, 0x0B, 0x00, 0x12, 0x34, 0x56, 0x78];

        // 1. Standard Katana trampoline at IP.BIN +0x3800 (sector 7): sets SP and jumps to 0x8C00_D820.
        let mut katana = build_synthetic_disc("1ST_READ.BIN", "0799A10", &payload);
        let bs1_sec = katana.sectors.get_mut(&(GD_HD_START_FAD + 7)).expect("ip sector 7");
        let katana_stub: [u16; 6] = [0xD005, 0x6F03, 0x0009, 0x0009, 0xD004, 0x402B];
        for (i, w) in katana_stub.iter().enumerate() {
            bs1_sec[i * 2..i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        bs1_sec[0x18..0x1C].copy_from_slice(&0x8D00_0000u32.to_le_bytes());
        bs1_sec[0x1C..0x20].copy_from_slice(&0x8C00_D820u32.to_le_bytes());
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let res_katana = boot_disc(&mut katana, &mut ram).expect("boot katana");
        assert_eq!(res_katana.pc, BOOT_BIN_ENTRY_PC);
        assert_eq!(res_katana.sp, BOOT_INITIAL_SP);
        assert_eq!(res_katana.vbr, boot::BOOT_INITIAL_VBR);

        // 2. Standard MIL-CD / KOS trampoline: immediate jump to 0x8C00_D820.
        let mut kos = build_synthetic_disc("1ST_READ.BIN", "0799A10", &payload);
        let kos_sec = kos.sectors.get_mut(&(GD_HD_START_FAD + 7)).expect("ip sector 7");
        kos_sec[0..2].copy_from_slice(&0xD006u16.to_le_bytes());
        kos_sec[2..4].copy_from_slice(&0x402Bu16.to_le_bytes());
        kos_sec[0x1C..0x20].copy_from_slice(&0x8C00_D820u32.to_le_bytes());
        let res_kos = boot_disc(&mut kos, &mut ram).expect("boot kos");
        assert_eq!(res_kos.pc, BOOT_BIN_ENTRY_PC);

        // 3. Custom Bootstrap 1 (writes key byte and calls custom Bootstrap 2 at 0x8C00_E000):
        // must enter at 0x8C00_B800 with SP=0x8C00_8000, VBR=0x8C00_0000, preserving 0xF400..0x10000.
        let mut custom = build_synthetic_disc("09.DAT", "0799A10", &payload);
        let custom_bs1 = custom.sectors.get_mut(&(GD_HD_START_FAD + 7)).expect("ip sector 7");
        let custom_stub: [u16; 6] = [0xD004, 0xE14E, 0x2010, 0xD002, 0x0009, 0x400B];
        for (i, w) in custom_stub.iter().enumerate() {
            custom_bs1[i * 2..i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        custom_bs1[0x10..0x14].copy_from_slice(&0x8C00_E000u32.to_le_bytes());
        custom_bs1[0x14..0x18].copy_from_slice(&0xAC99_9999u32.to_le_bytes());
        let tail_sec = custom.sectors.get_mut(&(GD_HD_START_FAD + 15)).expect("ip sector 15");
        tail_sec[0..4].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());

        let res_custom = boot_disc(&mut custom, &mut ram).expect("boot custom bs1");
        assert!(!res_custom.is_wince);
        assert_eq!(res_custom.pc, boot::IP_BIN_BOOTSTRAP1_PC);
        assert_eq!(res_custom.sp, boot::WINCE_BOOTSTRAP_SP);
        assert_eq!(res_custom.vbr, boot::WINCE_BOOTSTRAP_VBR);
        assert_eq!(
            u32::from_le_bytes([ram[0xF800], ram[0xF801], ram[0xF802], ram[0xF803]]),
            0xCAFE_BABE,
            "custom IP.BIN Bootstrap 1/2 tail at 0x8C00_F400..0x8C01_0000 must stay intact"
        );
    }

    #[test]
    fn gdc_pioread_defers_sector_copy_to_exec_server_past_post_req_sentinel() {
        let mut bios = Bios::new();
        let mut ram = vec![0u8; MAIN_RAM_SIZE];
        let mut flash = vec![0xFFu8; FLASH_SIZE];
        let mut disc = build_synthetic_disc("1ST_READ.BIN", "0799A10", &[0x09, 0x00, 0x0B, 0x00]);

        // Enqueue PIOREAD of 1 sector (FAD 45150 -> 0x8C04_0000).
        ram[0x02_0000..0x02_0004].copy_from_slice(&GD_HD_START_FAD.to_le_bytes());
        ram[0x02_0004..0x02_0008].copy_from_slice(&1u32.to_le_bytes());
        ram[0x02_0008..0x02_000C].copy_from_slice(&0x8C04_0000u32.to_le_bytes());
        let mut regs = [0u32; 16];
        regs[4] = gdc_cmd::PIOREAD;
        regs[5] = 0x8C02_0000;
        regs[6] = 0;
        regs[7] = 0; // REQ_CMD
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        let cmd_id = regs[0];
        assert_eq!(cmd_id, 1);
        assert!(bios.gdc.pending_read.is_some());
        // REQ_CMD must NOT have copied sectors into guest RAM yet.
        assert!(ram[0x04_0000..0x04_0800].iter().all(|&b| b == 0));

        // Simulate Rush Rush Rally Racing writing 0x55AA_AAAA sentinel to sector end after REQ_CMD.
        ram[0x04_07FC..0x04_0800].copy_from_slice(&0x55AA_AAAAu32.to_le_bytes());

        // GET_CMD_STAT before EXEC_SERVER reports BUSY (1) without retiring the command.
        regs = [0u32; 16];
        regs[4] = cmd_id;
        regs[5] = 0x8C02_0100;
        regs[6] = 0;
        regs[7] = 1; // GET_CMD_STAT
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            bios.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert_eq!(regs[0], 1, "queued PIOREAD must report BUSY before EXEC_SERVER");

        // Verify BIOS v4 savestate preserves pending_read across reload.
        let saved = dc_bus::state::save_bytes(&mut bios);
        let mut restored = Bios::new();
        dc_bus::state::load_bytes(&mut restored, saved).expect("load BIOS v4 state");
        assert_eq!(restored.gdc.pending_read, bios.gdc.pending_read);

        // Pump EXEC_SERVER (r7 = 2): copies real sector data, overwriting 0x55AA_AAAA sentinel.
        regs = [0u32; 16];
        regs[6] = 0;
        regs[7] = 2; // EXEC_SERVER
        {
            let mut ctx = SyscallContext {
                r: &mut regs,
                pc: stubs::GDROM_MISC,
                pr: 0x8C01_0000,
                ram: &mut ram,
                flash: &mut flash,
                disc: Some(&mut disc),
                translate_va: None,
                tlb_fault: false,
                raise_gdrom_dma_irq: false,
                write_phys: None,
            };
            restored.handle_syscall(BiosSyscall::GdromMisc, &mut ctx);
        }
        assert!(restored.gdc.pending_read.is_none());
        assert_eq!(&ram[0x04_0000..0x04_000F], b"SEGA SEGAKATANA");
        assert_eq!(
            &ram[0x04_07FC..0x04_0800],
            b"    ",
            "EXEC_SERVER must overwrite post-REQ_CMD sentinel with actual sector tail bytes"
        );
        assert_eq!(restored.gdc.last_cmd_status, 2);
    }
}
