//! Boundary comparison against a developer's own Sega Dreamcast Boot ROM dump
//! using `forge-firmware` (`guides/firmware.md`).
//!
//! Compiled strictly under `--features firmware`, off by default, and never
//! enabled in standard, app, lab, CI, or published builds.
//!
//! Rules enforced here:
//! - Both Boot ROM (`0x0000_0000..0x0020_0000`) and Boot-ROM-resident low Main
//!   RAM (`0x0C00_0000..0x0C00_7FFF`) are treated as firmware space: no
//!   instructions inside them are logged, their bytes are never shown or
//!   directly compared, and reads from either region mask matching values.
//! - User/game RAM (`0x0C00_8000..0x0D00_0000`) is compared and followed.
//! - No retail BIOS bytes or disassembly ever appear in source or logs.

use std::borrow::Cow;
use std::path::Path;

use dc_bios::stubs;
use dc_bus::config::{CpuMode, GpuMode, PowerOn, Region};
use dc_bus::map::{BIOS_SIZE, MAIN_RAM_BASE, MAIN_RAM_SIZE, PHYS_MASK};
use dc_bus::traits::{ControllerInput, MaplePort, PvrBackend};
use dc_core::{BusWatch, Machine, SharedDiscSource};
use dc_gdrom::{ForgeDiscSource, detect_format, iso9660::identify_disc};
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
use forge_firmware::{Call, Known, Memory, Options, Register, Watched, Write};

/// Known good Sega Dreamcast 2 MiB Boot ROM SHA-1 hashes (facts only).
pub const KNOWN_DUMPS: &[Known] = &[
    Known {
        sha1: "8951d1bb219ab2ff8583033d2119c899cc81f18c",
        name: "Dreamcast BIOS v1.01d (World/US/EU)",
    },
    Known { sha1: "e551672c0a1252936b110f924616c1d3221d4f49", name: "Dreamcast BIOS v1.01c (JP)" },
    Known { sha1: "c2383c7288812800988787725667486752745534", name: "Dreamcast BIOS v1.004 (JP)" },
];

/// Physical start of user/game Main RAM (`IP.BIN` at `0x8C00_8000`, game at `0x8C01_0000`).
const USER_RAM_PHYS_BASE: u32 = MAIN_RAM_BASE + 0x8000;
/// Offset of user/game Main RAM inside `Machine::ram`.
const USER_RAM_OFFSET: usize = 0x8000;
/// Maximum hardware port writes retained per watched call.
const MAX_RECORDED_WRITES: usize = 64;
/// Peripheral catch-up cadence during single-stepped firmware comparison.
const PERIPHERAL_STEP_CYCLES: u64 = 4096;

/// SH-4 `SR` architectural bits compared across BIOS calls (T, S, IMASK, Q, M,
/// FD, BL, RB, MD).
const SR_COMPARED_MASK: u32 = 0x7000_83F3;

#[inline]
const fn phys_addr(vaddr: u32) -> u32 {
    vaddr & PHYS_MASK
}

#[inline]
const fn is_firmware_phys(phys: u32) -> bool {
    phys < BIOS_SIZE as u32 || (phys >= MAIN_RAM_BASE && phys < USER_RAM_PHYS_BASE)
}

#[inline]
fn read_ram_u32(ram: &[u8], off: usize) -> u32 {
    if off + 4 <= ram.len() {
        u32::from_le_bytes([ram[off], ram[off + 1], ram[off + 2], ram[off + 3]])
    } else {
        0
    }
}

/// Which documented Dreamcast BIOS vector a firmware entry target corresponds to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchedVector {
    SysInfo,
    RomFont,
    FlashRom,
    GdromMisc,
    Misc,
    Menu,
}

/// Dreamcast machine wrapper implementing [`forge_firmware::Watched`].
pub struct WatchedDreamcast {
    machine: Machine,
    disc: SharedDiscSource,
    watch: BusWatch,
    last_peripheral_cycle: u64,
    /// Snapshot of indirect vector targets installed by the retail Boot ROM in
    /// `0x8C00_00B0..=0x8C00_00E0` (physical addresses).
    vec_targets: [(u32, MatchedVector); 6],
    /// Matched vector of the call currently entering `use_ours`.
    pending_vector: Option<MatchedVector>,
}

impl Clone for WatchedDreamcast {
    fn clone(&self) -> Self {
        let disc = self.disc.clone();
        Self {
            machine: self.machine.clone_software_with_disc(Some(Box::new(disc.clone()))),
            disc,
            watch: BusWatch { max_port_writes: MAX_RECORDED_WRITES, ..BusWatch::default() },
            last_peripheral_cycle: self.last_peripheral_cycle,
            vec_targets: self.vec_targets,
            pending_vector: self.pending_vector,
        }
    }
}

impl WatchedDreamcast {
    fn infer_region(area_symbols: &str) -> Region {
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

    fn refresh_vectors(&mut self) {
        let read_vec = |off: usize| phys_addr(read_ram_u32(&self.machine.ram, off));
        self.vec_targets = [
            (read_vec(0xB0), MatchedVector::SysInfo),
            (read_vec(0xB4), MatchedVector::RomFont),
            (read_vec(0xB8), MatchedVector::FlashRom),
            (read_vec(0xBC), MatchedVector::GdromMisc),
            (read_vec(0xC0), MatchedVector::Misc),
            (read_vec(0xE0), MatchedVector::Menu),
        ];
    }

    fn match_vector(&self, pc_phys: u32) -> Option<MatchedVector> {
        for &(target, kind) in &self.vec_targets {
            if target != 0 && target == pc_phys {
                return Some(kind);
            }
        }
        // Standard Boot ROM direct RAM entry point for GD-ROM/MISC (`0x8C00_10F0`).
        if pc_phys == (MAIN_RAM_BASE + 0x10F0) {
            return Some(MatchedVector::GdromMisc);
        }
        None
    }

    fn encode_entry(&self, pc_phys: u32, kind: Option<MatchedVector>) -> u32 {
        let r = &self.machine.cpu.r;
        match kind {
            Some(MatchedVector::SysInfo) => 0x00B0_0000 | (r[7] & 0xFFFF),
            Some(MatchedVector::RomFont) => 0x00B4_0000 | (r[1] & 0xFFFF),
            Some(MatchedVector::FlashRom) => 0x00B8_0000 | (r[7] & 0xFFFF),
            Some(MatchedVector::GdromMisc) => {
                if r[6] == 0 {
                    let sub = r[7] & 0xFF;
                    let cmd = if sub == 0 { r[4] & 0xFF } else { 0 };
                    0x00BC_0000 | (sub << 8) | cmd
                } else {
                    0x00BC_FF00 | (r[7] & 0xFF)
                }
            }
            Some(MatchedVector::Misc) => 0x00C0_0000 | (r[7] & 0xFFFF),
            Some(MatchedVector::Menu) => 0x00E0_0000 | (r[7] & 0xFFFF),
            None => pc_phys,
        }
    }
}

impl Watched for WatchedDreamcast {
    fn begin_frame(&mut self, input: u32) -> u64 {
        let mut scratch = Vec::new();
        self.machine.drain_audio(&mut scratch);
        self.machine.set_controller(
            MaplePort::A,
            ControllerInput { buttons: input as u16, ..Default::default() },
        );
        self.machine.cpu.cycles.saturating_add(self.machine.frame_cycles())
    }

    fn end_frame(&mut self) {
        self.machine.catch_up_peripherals();
        self.last_peripheral_cycle = self.machine.cpu.cycles;
        self.machine.maple.tick_frame();
        self.machine.frame_count = self.machine.frame_count.wrapping_add(1);
    }

    fn step(&mut self) -> bool {
        let watch = if self.watch.record_firmware_reads || self.watch.record_port_writes {
            Some(&mut self.watch)
        } else {
            None
        };
        let irq = self.machine.step_instruction(watch);
        if self.machine.cpu.cycles.saturating_sub(self.last_peripheral_cycle)
            >= PERIPHERAL_STEP_CYCLES
        {
            self.machine.catch_up_peripherals();
            self.last_peripheral_cycle = self.machine.cpu.cycles;
        }
        irq
    }

    fn cycles(&self) -> u64 {
        self.machine.cpu.cycles
    }

    fn frame_cycles(&self) -> u64 {
        self.machine.frame_cycles()
    }

    fn pc(&self) -> u32 {
        self.machine.cpu.pc
    }

    fn sp(&self) -> u32 {
        let p = phys_addr(self.machine.cpu.r[15]);
        if (USER_RAM_PHYS_BASE..=MAIN_RAM_BASE + MAIN_RAM_SIZE as u32).contains(&p) {
            p
        } else {
            USER_RAM_PHYS_BASE
        }
    }

    fn in_firmware(&self, address: u32) -> bool {
        is_firmware_phys(phys_addr(address))
    }

    fn entered(&self, from: u32) -> Option<Call> {
        if self.in_firmware(from) {
            return None;
        }
        let pc_phys = phys_addr(self.machine.cpu.pc);
        if !is_firmware_phys(pc_phys) {
            return None;
        }
        // Ignore the low-RAM `RTE; NOP` epilogue stubs at 0x8C00_0000 / 0x8C00_0010.
        if pc_phys == MAIN_RAM_BASE || pc_phys == MAIN_RAM_BASE + 0x10 {
            return None;
        }
        let kind = self.match_vector(pc_phys);
        let entry = self.encode_entry(pc_phys, kind);
        Some(Call { entry, from, back: self.sp() })
    }

    fn registers(&self) -> Vec<Register> {
        let r = &self.machine.cpu.r;
        let names = [
            "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13",
            "r14", "sp",
        ];
        let mut out: Vec<Register> = names
            .iter()
            .enumerate()
            .map(|(i, &name)| Register {
                name,
                value: u64::from(r[i]),
                bytes: 4,
                compared: 0xFFFF_FFFF,
            })
            .collect();
        out.push(Register {
            name: "pr",
            value: u64::from(self.machine.cpu.pr),
            bytes: 4,
            compared: 0xFFFF_FFFF,
        });
        out.push(Register {
            name: "sr",
            value: u64::from(self.machine.cpu.sr),
            bytes: 4,
            compared: u64::from(SR_COMPARED_MASK),
        });
        out
    }

    fn take_registers(&mut self, from: &Self) {
        self.machine.cpu.r = from.machine.cpu.r;
        self.machine.cpu.pr = from.machine.cpu.pr;
        self.machine.cpu.set_sr(from.machine.cpu.sr);
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        // Expose user/game RAM (0x0C00_8000..0x0D00_0000); keep Boot-ROM-owned
        // low RAM (0x0C00_0000..0x0C00_7FFF) completely out of direct byte diffs.
        vec![Memory {
            name: "ram",
            base: USER_RAM_PHYS_BASE,
            bytes: Cow::Borrowed(&self.machine.ram[USER_RAM_OFFSET..]),
            stack: true,
            followed: true,
        }]
    }

    fn take_memory(&mut self, name: &str, from: &Self) {
        if name == "ram" {
            self.machine.ram[USER_RAM_OFFSET..]
                .copy_from_slice(&from.machine.ram[USER_RAM_OFFSET..]);
        }
    }

    fn note_reads(&mut self) {
        self.watch.firmware_reads.clear();
        self.watch.record_firmware_reads = true;
    }

    fn take_reads(&mut self) -> Vec<u32> {
        self.watch.record_firmware_reads = false;
        std::mem::take(&mut self.watch.firmware_reads)
    }

    fn note_writes(&mut self) {
        self.watch.port_writes.clear();
        self.watch.total_port_writes = 0;
        self.watch.max_port_writes = MAX_RECORDED_WRITES;
        self.watch.record_port_writes = true;
    }

    fn take_writes(&mut self) -> (Vec<Write>, usize) {
        self.watch.record_port_writes = false;
        let total = self.watch.total_port_writes;
        let list = std::mem::take(&mut self.watch.port_writes)
            .into_iter()
            .map(|(address, value, bytes)| Write { address, value, bytes })
            .collect();
        (list, total)
    }

    fn firmware_byte(&self, address: u32) -> u8 {
        if address < BIOS_SIZE as u32 {
            self.machine
                .external_bios()
                .and_then(|rom| rom.get(address as usize))
                .copied()
                .unwrap_or(0)
        } else if (MAIN_RAM_BASE..USER_RAM_PHYS_BASE).contains(&address) {
            let off = (address - MAIN_RAM_BASE) as usize;
            self.machine.ram.get(off).copied().unwrap_or(0)
        } else {
            0
        }
    }

    fn use_ours(&mut self) {
        let pc_phys = phys_addr(self.machine.cpu.pc);
        let matched = self.match_vector(pc_phys);
        self.pending_vector = matched;
        // Switch from the external retail Boot ROM to our built-in HLE BIOS.
        let _ = self.machine.set_external_bios(None);
        if let Some(kind) = matched {
            let stub = match kind {
                MatchedVector::SysInfo => stubs::SYSINFO,
                MatchedVector::RomFont => stubs::FONT,
                MatchedVector::FlashRom => stubs::FLASHROM,
                MatchedVector::GdromMisc => stubs::GDROM_MISC,
                MatchedVector::Misc => stubs::MISC,
                MatchedVector::Menu => stubs::MENU,
            };
            self.machine.cpu.pc = stub;
            self.machine.cpu.in_delay_slot = false;
            self.machine.invalidate_all_code();
        }
    }
}

/// Parameters for [`run`].
pub struct CompareArgs {
    /// Maximum frames to fast-forward the retail Boot ROM using SH-4 JIT until
    /// execution enters game code (`0x8C01_0000+`).
    pub boot_frames: usize,
    /// Number of game frames to compare with `forge_firmware::compare`.
    pub frames: usize,
    /// Number of differing calls to print in full detail.
    pub detail: usize,
    /// Optional hex entry filter (`--only`).
    pub only: Option<u32>,
    /// Frames to follow after each differing call (`--follow`).
    pub follow: u64,
    /// Maximum frames allowed per single BIOS call (`--budget`).
    pub budget: u64,
    /// Periodic button taps `(mask, start_frame)` during comparison.
    pub taps: Vec<(u16, u64)>,
}

/// Boots `game_path` under the developer's local 2 MiB `firmware_path` dump
/// (fast-forwarding the IPL swirl via SH-4 JIT until game entry), then runs
/// `forge_firmware::compare` and prints the report + JSON summary line.
pub fn run(game_path: &Path, firmware_path: &Path, args: &CompareArgs) -> Result<(), String> {
    let dump = std::fs::read(firmware_path)
        .map_err(|e| format!("failed to read local dump {}: {e}", firmware_path.display()))?;
    if dump.len() != BIOS_SIZE {
        return Err(format!(
            "expected {BIOS_SIZE}-byte Dreamcast Boot ROM, got {} bytes",
            dump.len()
        ));
    }
    match forge_firmware::identify(&dump, KNOWN_DUMPS) {
        Ok(name) => eprintln!("dcemu-dev compare: firmware = {name}"),
        Err(sha1) => eprintln!("dcemu-dev compare: firmware sha1 = {sha1} (unlisted)"),
    }

    let mut raw_disc = ForgeDiscSource::open(game_path)?;
    let fmt = detect_format(game_path);
    let id = identify_disc(&mut raw_disc, fmt)?;
    let shared_disc = SharedDiscSource::new(Box::new(raw_disc));
    let region = WatchedDreamcast::infer_region(&id.area_symbols);

    // Phase 1: fast-forward the retail Boot ROM IPL with SH-4 JIT + Vulkan GPU
    // (falling back to Software PVR) until execution reaches the game's boot
    // binary (`0x8C01_0000+`). Use Composite cable so non-VGA games also boot
    // cleanly under the retail BIOS.
    let (gpu_mode, backend): (GpuMode, Box<dyn PvrBackend>) =
        match VulkanPvrBackend::try_new(PowerOn::default().render) {
            Ok(vk) => (GpuMode::Vulkan, Box::new(vk)),
            Err(_) => (GpuMode::Software, Box::new(SoftwarePvrBackend::new())),
        };
    let power_on = PowerOn {
        cpu: CpuMode::Automatic,
        gpu: gpu_mode,
        cable: dc_bus::config::CableType::Composite,
        region,
        ..PowerOn::default()
    };
    let mut boot_machine = Machine::new(power_on, backend);
    boot_machine.set_external_bios(Some(dump))?;
    boot_machine.load_disc_source(Box::new(shared_disc.clone()), id)?;

    let mut booted_frame = None;
    let mut ipl_sig = [0u8; 64];
    let mut ipl_sig_captured = false;
    for f in 1..=args.boot_frames {
        boot_machine.run_frame();
        if f == 50 && boot_machine.ram.len() >= 0x10040 {
            ipl_sig.copy_from_slice(&boot_machine.ram[0x10000..0x10040]);
            ipl_sig_captured = true;
        }
        let ip_loaded = boot_machine.ram.len() >= 0x10040
            && &boot_machine.ram[0x8000..0x800F] == b"SEGA SEGAKATANA";
        let bootstrap_loaded =
            ip_loaded && boot_machine.ram[0xB800..0xB810].iter().any(|&b| b != 0);
        let game_loaded =
            bootstrap_loaded && ipl_sig_captured && boot_machine.ram[0x10000..0x10040] != ipl_sig;
        let pc_phys = phys_addr(boot_machine.cpu.pc);
        if game_loaded
            && (MAIN_RAM_BASE + 0x10000..MAIN_RAM_BASE + MAIN_RAM_SIZE as u32).contains(&pc_phys)
        {
            booted_frame = Some(f);
            break;
        }
    }
    match booted_frame {
        Some(f) => eprintln!(
            "dcemu-dev compare: retail BIOS entered game at frame {f} (pc=0x{:08X})",
            boot_machine.cpu.pc
        ),
        None => eprintln!(
            "dcemu-dev compare: warning: retail BIOS did not reach 0x8C010000 within {} frames (pc=0x{:08X})",
            args.boot_frames, boot_machine.cpu.pc
        ),
    }

    // Phase 2: switch to cloneable Interpreter + Software machine for boundary comparison.
    let interp_machine = boot_machine.clone_software_with_disc(Some(Box::new(shared_disc.clone())));
    let mut watched = WatchedDreamcast {
        last_peripheral_cycle: interp_machine.cpu.cycles,
        machine: interp_machine,
        disc: shared_disc,
        watch: BusWatch { max_port_writes: MAX_RECORDED_WRITES, ..BusWatch::default() },
        vec_targets: [(0, MatchedVector::SysInfo); 6],
        pending_vector: None,
    };
    watched.refresh_vectors();

    let opts = Options {
        frames: args.frames,
        detail: args.detail,
        only: args.only,
        budget: args.budget,
        follow: args.follow,
        followed: 2,
        digits: 8,
        ..Options::default()
    };
    let taps = &args.taps;
    let report = forge_firmware::compare(
        &mut watched,
        &|frame| {
            let f = frame as u64;
            let mut buttons = 0u16;
            for &(mask, start_f) in taps {
                if f >= start_f && f < start_f + 10 {
                    buttons |= mask;
                }
            }
            u32::from(buttons)
        },
        &opts,
    );
    print!("{}", report.text());
    Ok(())
}
