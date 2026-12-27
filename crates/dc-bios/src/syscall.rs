//! Built-in HLE Dreamcast BIOS syscall vectors, SH-4 trampoline installation,
//! and full syscall handlers (`SYSINFO`, `ROMFONT`, `FLASHROM`, `GDROM`/`GDC`,
//! `MISC`, and `MENU`).
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/syscalls.html`) and KallistiOS
//! `dc/syscalls.h` / `dc/flashrom.h` / `dc/cdrom.h` (facts only).

use dc_bus::map::{FLASH_SIZE, MAIN_RAM_SIZE};
use dc_bus::traits::{BiosSyscall, DiscKind, DiscSource};
use forge_state::{StateIo, Stateful};

use crate::flash_init::FLASH_PARTITIONS;
use crate::font::BIOS_FONT_VIRTUAL_ADDR;
use crate::{Bios, SyscallBoundaryEvent};

/// Virtual addresses of Dreamcast BIOS syscall indirect vector pointers in Main RAM.
pub mod vectors {
    /// System info / console ID indirect pointer (`0x8C00_00B0`).
    pub const SYSINFO: u32 = 0x8C00_00B0;
    /// Font ROM lock/unlock/address indirect pointer (`0x8C00_00B4`, selector in `R1`!).
    pub const FONT: u32 = 0x8C00_00B4;
    /// FlashROM query/read/write/delete indirect pointer (`0x8C00_00B8`).
    pub const FLASHROM: u32 = 0x8C00_00B8;
    /// GD-ROM (`R6 == 0`) / Misc (`R6 == -1`) indirect pointer (`0x8C00_00BC`).
    pub const GDROM_MISC: u32 = 0x8C00_00BC;
    /// GD-ROM wait / menu indirect pointer (`0x8C00_00C0`).
    pub const MISC: u32 = 0x8C00_00C0;
    /// System reset / menu extended indirect pointer (`0x8C00_00E0`).
    pub const MENU: u32 = 0x8C00_00E0;
}

/// Fixed Main RAM trampoline target addresses pointed to by `0x8C00_00B0..=0x8C00_00E0`.
/// Each holds SH-4 `RTS; NOP` (`0x000B`, `0x0009`) and is intercepted by `on_pc_hook`.
pub mod stubs {
    /// Stub for `SYSINFO` (`0x8C00_00B0`).
    pub const SYSINFO: u32 = 0x8C00_1000;
    /// Stub for `ROMFONT` (`0x8C00_00B4`).
    pub const FONT: u32 = 0x8C00_1010;
    /// Stub for `FLASHROM` (`0x8C00_00B8`).
    pub const FLASHROM: u32 = 0x8C00_1020;
    /// Stub for `GDROM` / `MISC` (`0x8C00_00BC`). Placed at `0x8C00_10F0`,
    /// matching the standard Dreamcast Boot ROM RAM entry point that Shinobi
    /// `gdFs` v1.11+ (e.g. Quake III) also invokes directly.
    pub const GDROM_MISC: u32 = 0x8C00_10F0;
    /// Stub for `GDROM_WAIT` / `MENU` (`0x8C00_00C0`).
    pub const MISC: u32 = 0x8C00_1040;
    /// Stub for `SYSTEM_RESET` / `MENU` (`0x8C00_00E0`).
    pub const MENU: u32 = 0x8C00_1050;
}

/// High-level GD-ROM BIOS `SEND_CMD` command numbers (`r6=0, r7=0, r4=cmd`).
pub mod gdc_cmd {
    /// PIO sector read (`params = [fad, count, buf_ptr, 0]`).
    pub const PIOREAD: u32 = 16;
    /// DMA sector read (`params = [fad, count, buf_ptr, 0]`).
    pub const DMAREAD: u32 = 17;
    /// Get TOC (`params = [session, buf_ptr]`).
    pub const GETTOC: u32 = 18;
    /// Get extended TOC2 (`params = [session, buf_ptr]`).
    pub const GETTOC2: u32 = 19;
    /// Play CD-DA by track range.
    pub const PLAY: u32 = 20;
    /// Play CD-DA by FAD range.
    pub const PLAY2: u32 = 21;
    /// Pause CD-DA playback.
    pub const PAUSE: u32 = 22;
    /// Resume CD-DA playback.
    pub const RELEASE: u32 = 23;
    /// Initialize GD-ROM drive.
    pub const INIT: u32 = 24;
    /// Seek drive head.
    pub const SEEK: u32 = 27;
    /// Generic read.
    pub const READ: u32 = 28;
    /// Stop CD-DA playback.
    pub const STOP: u32 = 33;
    /// Read subcode Q data.
    pub const GETSCD: u32 = 34;
    /// Read session information.
    pub const GETSES: u32 = 35;
    /// Request drive status.
    pub const REQSTAT: u32 = 36;
    /// Streaming PIO read.
    pub const PIOREAD_STREAM: u32 = 37;
    /// Streaming DMA read.
    pub const DMAREAD_STREAM: u32 = 38;
    /// Query GD-ROM BIOS / GDC firmware version string (`0x28`).
    pub const GET_VERS: u32 = 40;
}

/// GD-ROM BIOS HLE command server state (`0x8C00_00BC`, `r6 == 0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GdcState {
    /// Monotonic command ID counter (`1..`).
    pub next_cmd_id: u32,
    /// Last command ID issued.
    pub last_cmd_id: u32,
    /// Status code of last command (`2` = completed, `0` = idle, `-1` = error).
    pub last_cmd_status: i32,
    /// Transfer byte count reported by `CHECK_CMD` (`status[2]`).
    pub last_bytes_transferred: u32,
    /// Current sector read mode (`[mode, sec_type, sec_size]`, default `2048`).
    pub sector_mode: [u32; 3],
    /// Registered DMA completion callback address (`r7 = 5`).
    pub dma_callback: u32,
    /// Registered DMA callback user parameter.
    pub dma_callback_param: u32,
    /// Registered PIO completion callback address (`r7 = 11`).
    pub pio_callback: u32,
    /// Registered PIO callback user parameter.
    pub pio_callback_param: u32,
    /// Current playback/drive state (`2` = Standby, `3` = Play, `1` = Pause).
    pub drive_state: u32,
    /// Current FAD head position.
    pub current_fad: u32,
}

impl Default for GdcState {
    fn default() -> Self {
        Self::new()
    }
}

impl GdcState {
    /// Creates a reset GD-ROM HLE server state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_cmd_id: 1,
            last_cmd_id: 0,
            last_cmd_status: 0,
            last_bytes_transferred: 0,
            sector_mode: [0, 2048, 2048],
            dma_callback: 0,
            dma_callback_param: 0,
            pio_callback: 0,
            pio_callback_param: 0,
            drive_state: 2, // Standby
            current_fad: 45_150,
        }
    }
}

impl Stateful for GdcState {
    fn state(&mut self, io: &mut StateIo) {
        self.next_cmd_id.state(io);
        self.last_cmd_id.state(io);
        self.last_cmd_status.state(io);
        self.last_bytes_transferred.state(io);
        self.sector_mode.state(io);
        self.dma_callback.state(io);
        self.dma_callback_param.state(io);
        self.pio_callback.state(io);
        self.pio_callback_param.state(io);
        self.drive_state.state(io);
        self.current_fad.state(io);
    }
}

/// Installs the Dreamcast BIOS indirect syscall vector pointers at
/// `0x8C00_00B0..=0x8C00_00E0`, SH-4 `RTS; NOP` trampoline stubs at
/// `0x8C00_1000..=0x8C00_1054`, and factory sysinfo ID at `0x8C00_0068`.
pub fn install_hle_ram_vectors(ram: &mut [u8], flash: &[u8]) {
    if ram.len() < 0x2000 {
        return;
    }
    // Install standard Dreamcast BIOS `RTE; NOP` (0x002B, 0x0009) trampolines
    // at 0x8C00_0000 (VBR+0x000) and 0x8C00_0010 (P2 0xAC00_0010 return stub)
    // used by Katana/Shinobi interrupt epilogues (e.g. Quake III / Ginsu).
    for stub_off in [0x0000usize, 0x0010usize] {
        ram[stub_off..stub_off + 2].copy_from_slice(&0x002Bu16.to_le_bytes());
        ram[stub_off + 2..stub_off + 4].copy_from_slice(&0x0009u16.to_le_bytes());
    }
    let pairs = [
        (vectors::SYSINFO, stubs::SYSINFO),
        (vectors::FONT, stubs::FONT),
        (vectors::FLASHROM, stubs::FLASHROM),
        (vectors::GDROM_MISC, stubs::GDROM_MISC),
        (vectors::MISC, stubs::MISC),
        (vectors::MENU, stubs::MENU),
    ];
    for (vec_va, stub_va) in pairs {
        let vec_off = (vec_va as usize) & (MAIN_RAM_SIZE - 1);
        ram[vec_off..vec_off + 4].copy_from_slice(&stub_va.to_le_bytes());

        // Write SH-4 `RTS` (0x000B) followed by delay-slot `NOP` (0x0009).
        let stub_off = (stub_va as usize) & (MAIN_RAM_SIZE - 1);
        ram[stub_off..stub_off + 2].copy_from_slice(&0x000Bu16.to_le_bytes());
        ram[stub_off + 2..stub_off + 4].copy_from_slice(&0x0009u16.to_le_bytes());
    }
    copy_sysinfo_to_ram(ram, flash);
}

fn copy_sysinfo_to_ram(ram: &mut [u8], flash: &[u8]) {
    if ram.len() >= 0x80 && flash.len() >= 0x1A060 {
        // 0x8C00_0048: Boot ROM boot-type status word (6 = GD-ROM boot, checked
        // by IP.BIN Bootstrap 1 at 0x8C00_D888).
        ram[0x48..0x4C].copy_from_slice(&6u32.to_le_bytes());
        // 0x8C00_0068: 8-byte console ID, 0x8C00_0070: 5-byte region/lang/broadcast string.
        ram[0x68..0x70].copy_from_slice(&flash[0x1A056..0x1A05E]);
        ram[0x70..0x75].copy_from_slice(&flash[0x1A000..0x1A005]);
    }
}

/// Mutable view of machine state passed into [`dispatch_syscall`] by `dc-core`.
pub struct SyscallContext<'a> {
    /// SH-4 general-purpose registers `R0..R15` (read args `R1`, `R4..R7`; writes `R0`).
    pub r: &'a mut [u32; 16],
    /// Calling PC (matched syscall stub or vector).
    pub pc: u32,
    /// Return address (`PR`).
    pub pr: u32,
    /// 16 MiB Main RAM.
    pub ram: &'a mut [u8],
    /// 128 KiB FlashROM.
    pub flash: &'a mut [u8],
    /// Optional mounted disc for GD-ROM HLE commands.
    pub disc: Option<&'a mut (dyn DiscSource + 'static)>,
}

#[inline]
fn ram_off(va: u32) -> Option<usize> {
    let phys = va & 0x1FFF_FFFF;
    if (0x0C00_0000..0x0D00_0000).contains(&phys) {
        Some((phys - 0x0C00_0000) as usize)
    } else {
        None
    }
}

fn ram_read_u32(ram: &[u8], va: u32) -> u32 {
    if let Some(off) = ram_off(va)
        && off + 4 <= ram.len()
    {
        return u32::from_le_bytes([ram[off], ram[off + 1], ram[off + 2], ram[off + 3]]);
    }
    0
}

fn ram_write_u32(ram: &mut [u8], va: u32, val: u32) {
    if let Some(off) = ram_off(va)
        && off + 4 <= ram.len()
    {
        ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }
}

/// Dispatches an intercepted Dreamcast BIOS HLE syscall, updating `ctx.r[0]`,
/// `ctx.ram`, `ctx.flash`, and `bios` state, and optionally recording a
/// [`SyscallBoundaryEvent`] for `forge-firmware` comparison.
pub fn dispatch_syscall(bios: &mut Bios, syscall: BiosSyscall, ctx: &mut SyscallContext<'_>) {
    let args = [ctx.r[4], ctx.r[5], ctx.r[6], ctx.r[7]];
    let result = match syscall {
        BiosSyscall::SysInfo => handle_sysinfo(ctx),
        BiosSyscall::FontRom => handle_font(bios, ctx),
        BiosSyscall::FlashRom => handle_flashrom(ctx),
        BiosSyscall::GdromMisc => {
            if ctx.r[6] == 0xFFFF_FFFF {
                handle_misc(ctx)
            } else {
                handle_gdc(bios, ctx)
            }
        }
        BiosSyscall::Misc | BiosSyscall::Menu => {
            if ctx.r[7] == 0 {
                bios.menu_exit_requested = true;
            } else if ctx.r[7] == 1 {
                bios.reboot_requested = true;
            }
            0
        }
    };
    ctx.r[0] = result;
    bios.syscalls_handled = bios.syscalls_handled.wrapping_add(1);
    if bios.record_boundary_events {
        bios.boundary_events.push(SyscallBoundaryEvent {
            syscall,
            pc: ctx.pc,
            pr: ctx.pr,
            args,
            result,
        });
    }
}

fn handle_sysinfo(ctx: &mut SyscallContext<'_>) -> u32 {
    match ctx.r[7] {
        0 => {
            // SYSINFO_INIT
            copy_sysinfo_to_ram(ctx.ram, ctx.flash);
            0
        }
        2 => {
            // SYSINFO_ICON: writes a clean 704-byte VMU icon into buffer at R5.
            if let Some(off) = ram_off(ctx.r[5])
                && off + 704 <= ctx.ram.len()
            {
                ctx.ram[off..off + 704].fill(0);
                return 0;
            }
            u32::MAX
        }
        3 => {
            // SYSINFO_ID: returns pointer to 8-byte console ID at 0x8C00_0068.
            0x8C00_0068
        }
        _ => 0,
    }
}

fn handle_font(bios: &mut Bios, ctx: &mut SyscallContext<'_>) -> u32 {
    // IMPORTANT: ROMFONT selects its sub-function in R1 (not R7!).
    match ctx.r[1] {
        0 => BIOS_FONT_VIRTUAL_ADDR,
        1 => {
            if bios.font_locked {
                u32::MAX
            } else {
                bios.font_locked = true;
                0
            }
        }
        2 => {
            bios.font_locked = false;
            0
        }
        _ => 0,
    }
}

fn handle_flashrom(ctx: &mut SyscallContext<'_>) -> u32 {
    match ctx.r[7] {
        0 => {
            // FLASHROM_INFO(part=r4, out_buf=r5 -> [start, size])
            let part = ctx.r[4] as usize;
            if let Some(&(start, size)) = FLASH_PARTITIONS.get(part) {
                ram_write_u32(ctx.ram, ctx.r[5], start);
                ram_write_u32(ctx.ram, ctx.r[5].wrapping_add(4), size);
                0
            } else {
                u32::MAX
            }
        }
        1 => {
            // FLASHROM_READ(pos=r4, buf=r5, len=r6) -> bytes read or -1
            let pos = ctx.r[4] as usize;
            let len = ctx.r[6] as usize;
            if pos + len <= FLASH_SIZE
                && let Some(dst) = ram_off(ctx.r[5])
                && dst + len <= ctx.ram.len()
            {
                ctx.ram[dst..dst + len].copy_from_slice(&ctx.flash[pos..pos + len]);
                return len as u32;
            }
            u32::MAX
        }
        2 => {
            // FLASHROM_WRITE(pos=r4, buf=r5, len=r6) -> bytes written or -1
            let pos = ctx.r[4] as usize;
            let len = ctx.r[6] as usize;
            // Refuse writes overlapping factory read-only Partition 0 (0x1A000..0x1C000).
            if pos < 0x1C000 && pos + len > 0x1A000 {
                return u32::MAX;
            }
            if pos + len <= FLASH_SIZE
                && let Some(src) = ram_off(ctx.r[5])
                && src + len <= ctx.ram.len()
            {
                for i in 0..len {
                    ctx.flash[pos + i] &= ctx.ram[src + i];
                }
                return len as u32;
            }
            u32::MAX
        }
        3 => {
            // FLASHROM_DELETE(pos=r4): erase the writable partition containing `pos`.
            let pos = ctx.r[4];
            for &(start, size) in &FLASH_PARTITIONS {
                if pos >= start && pos < start + size {
                    if start == 0x1A000 {
                        return u32::MAX; // Partition 0 is factory RO
                    }
                    let s = start as usize;
                    let e = (s + size as usize).min(ctx.flash.len());
                    ctx.flash[s..e].fill(0xFF);
                    return 0;
                }
            }
            u32::MAX
        }
        _ => u32::MAX,
    }
}

fn handle_misc(ctx: &mut SyscallContext<'_>) -> u32 {
    match ctx.r[7] {
        0 => 0, // MISC_INIT
        1 => 0, // MISC_ROUTESET
        _ => 0,
    }
}

fn handle_gdc(bios: &mut Bios, ctx: &mut SyscallContext<'_>) -> u32 {
    match ctx.r[7] {
        0 => {
            // GDCCMD_REQ_CMD(cmd=r4, params_ptr=r5) -> cmd_id
            let cmd = ctx.r[4];
            let p_ptr = ctx.r[5];
            let p0 = ram_read_u32(ctx.ram, p_ptr);
            let p1 = ram_read_u32(ctx.ram, p_ptr.wrapping_add(4));
            let p2 = ram_read_u32(ctx.ram, p_ptr.wrapping_add(8));

            let cmd_id = bios.gdc.next_cmd_id;
            bios.gdc.next_cmd_id = bios.gdc.next_cmd_id.wrapping_add(1).max(1);
            bios.gdc.last_cmd_id = cmd_id;
            bios.gdc.last_bytes_transferred = 0;

            match cmd {
                gdc_cmd::PIOREAD
                | gdc_cmd::DMAREAD
                | gdc_cmd::READ
                | gdc_cmd::PIOREAD_STREAM
                | gdc_cmd::DMAREAD_STREAM => {
                    let fad = p0;
                    let count = p1;
                    let dst_va = p2;
                    let sec_size = if bios.gdc.sector_mode[2] == 2352 { 2352usize } else { 2048 };
                    let mut ok = false;
                    if let (Some(disc), Some(mut dst)) = (ctx.disc.as_deref_mut(), ram_off(dst_va))
                    {
                        ok = true;
                        let mut raw = [0u8; 2352];
                        let mut user = [0u8; 2048];
                        for i in 0..count {
                            if dst + sec_size > ctx.ram.len() {
                                ok = false;
                                break;
                            }
                            let res = if sec_size == 2352 {
                                disc.read_sector_raw(fad + i, &mut raw).map(|()| {
                                    ctx.ram[dst..dst + 2352].copy_from_slice(&raw);
                                })
                            } else {
                                disc.read_sector_data(fad + i, &mut user).map(|()| {
                                    ctx.ram[dst..dst + 2048].copy_from_slice(&user);
                                })
                            };
                            if res.is_err() {
                                ok = false;
                                break;
                            }
                            dst += sec_size;
                            bios.gdc.last_bytes_transferred += sec_size as u32;
                            bios.gdc.current_fad = fad + i + 1;
                        }
                    }
                    bios.gdc.last_cmd_status = if ok { 2 } else { -1 };
                }
                gdc_cmd::GETTOC | gdc_cmd::GETTOC2 => {
                    let want_hd = p0 != 0;
                    let dst_va = p1;
                    let mut ok = false;
                    if let (Some(disc), Some(dst)) = (ctx.disc.as_deref(), ram_off(dst_va))
                        && dst + 408 <= ctx.ram.len()
                    {
                        let toc = build_toc_408(disc, want_hd);
                        ctx.ram[dst..dst + 408].copy_from_slice(&toc);
                        bios.gdc.last_bytes_transferred = 408;
                        ok = true;
                    }
                    bios.gdc.last_cmd_status = if ok { 2 } else { -1 };
                }
                gdc_cmd::PLAY | gdc_cmd::PLAY2 | gdc_cmd::RELEASE => {
                    bios.gdc.drive_state = 3; // Play
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::PAUSE => {
                    bios.gdc.drive_state = 1; // Pause
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::STOP => {
                    bios.gdc.drive_state = 2; // Standby
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::SEEK => {
                    bios.gdc.current_fad = p0;
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GET_VERS => {
                    const GDC_VER: &[u8] = b"GDC Version 1.10 1999-03-31\0\0\0\0\0";
                    if let Some(dst) = ram_off(p0)
                        && dst + GDC_VER.len() <= ctx.ram.len()
                    {
                        ctx.ram[dst..dst + GDC_VER.len()].copy_from_slice(GDC_VER);
                        bios.gdc.last_bytes_transferred = GDC_VER.len() as u32;
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::REQSTAT => {
                    // Output 4 u32 words to p0: [drive_state, disc_type, fad, track/flags]
                    if p0 != 0 {
                        let disc_type = match ctx.disc.as_deref().map(|d| d.kind()) {
                            Some(DiscKind::GdRom) => 0x80u32,
                            Some(DiscKind::CdRom) => 0x10u32,
                            _ => 0x00u32,
                        };
                        ram_write_u32(ctx.ram, p0, bios.gdc.drive_state);
                        ram_write_u32(ctx.ram, p0.wrapping_add(4), disc_type);
                        ram_write_u32(ctx.ram, p0.wrapping_add(8), bios.gdc.current_fad);
                        ram_write_u32(ctx.ram, p0.wrapping_add(12), 0);
                        bios.gdc.last_bytes_transferred = 16;
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GETSES => {
                    // params: [session, out_buf] -> write 6 bytes: [status, 0, track/sessions, fad_hi, fad_mid, fad_lo]
                    let session = p0;
                    if let (Some(disc), Some(dst)) = (ctx.disc.as_deref(), ram_off(p1))
                        && dst + 8 <= ctx.ram.len()
                    {
                        let tracks = disc.tracks();
                        let (track_or_cnt, fad) = if session == 0 {
                            let sessions = if disc.kind() == DiscKind::GdRom { 2u8 } else { 1u8 };
                            let lead_out = tracks.last().map_or(549_300, |t| t.end_fad);
                            (sessions, lead_out)
                        } else if session == 2 && disc.kind() == DiscKind::GdRom {
                            let hd = tracks.iter().find(|t| t.high_density);
                            (hd.map_or(3, |t| t.number), hd.map_or(45_150, |t| t.start_fad))
                        } else {
                            let first = tracks.first();
                            (first.map_or(1, |t| t.number), first.map_or(150, |t| t.start_fad))
                        };
                        let buf = [
                            bios.gdc.drive_state as u8,
                            0,
                            track_or_cnt,
                            ((fad >> 16) & 0xFF) as u8,
                            ((fad >> 8) & 0xFF) as u8,
                            (fad & 0xFF) as u8,
                            0,
                            0,
                        ];
                        ctx.ram[dst..dst + 8].copy_from_slice(&buf);
                        bios.gdc.last_bytes_transferred = 6;
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GETSCD => {
                    // params: [format, size, out_buf]
                    let sz = (p1 as usize).min(100);
                    if let Some(dst) = ram_off(p2)
                        && dst + sz <= ctx.ram.len()
                    {
                        ctx.ram[dst..dst + sz].fill(0);
                        if sz >= 14 {
                            let audio_st = match bios.gdc.drive_state {
                                3 => 0x11, // playing
                                1 => 0x12, // paused
                                _ => 0x15, // no audio status / idle
                            };
                            ctx.ram[dst + 1] = audio_st;
                            ctx.ram[dst + 3] = 14; // length
                            ctx.ram[dst + 4] = 0x41; // ctrl=data, adr=1
                            ctx.ram[dst + 5] = 0x03; // track
                            ctx.ram[dst + 6] = 0x01; // index
                            let fad = bios.gdc.current_fad;
                            ctx.ram[dst + 8] = ((fad >> 16) & 0xFF) as u8;
                            ctx.ram[dst + 9] = ((fad >> 8) & 0xFF) as u8;
                            ctx.ram[dst + 10] = (fad & 0xFF) as u8;
                        }
                        bios.gdc.last_bytes_transferred = sz as u32;
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::INIT => {
                    bios.gdc.last_cmd_status = 2;
                }
                _ => {
                    bios.gdc.last_cmd_status = 2;
                }
            }
            cmd_id
        }
        1 => {
            // GDCCMD_GET_CMD_STAT(cmd_id=r4, status_buf=r5) -> 0 idle, 1 busy, 2 done, -1 err
            if ctx.r[4] == bios.gdc.last_cmd_id && bios.gdc.last_cmd_status != 0 {
                let st = ctx.r[5];
                if st != 0 {
                    ram_write_u32(ctx.ram, st, 0);
                    ram_write_u32(ctx.ram, st.wrapping_add(4), 0);
                    ram_write_u32(ctx.ram, st.wrapping_add(8), bios.gdc.last_bytes_transferred);
                    ram_write_u32(ctx.ram, st.wrapping_add(12), 0);
                }
                let res = bios.gdc.last_cmd_status as u32;
                // Retire completed/errored command slots once reported so callers
                // polling `while (check_cmd(id) > 0)` (e.g. Quake III) see 0 next.
                if bios.gdc.last_cmd_status == 2 || bios.gdc.last_cmd_status < 0 {
                    bios.gdc.last_cmd_status = 0;
                }
                res
            } else {
                0
            }
        }
        2 => 0, // GDCCMD_EXEC_SERVER (MAINLOOP)
        3 => {
            // GDCCMD_INIT_SYSTEM
            bios.gdc = GdcState::new();
            0
        }
        4 => {
            // GDCCMD_GET_DRV_STAT(out_buf=r4 -> [drive_state, disc_type])
            let disc_type = match ctx.disc.as_deref().map(|d| d.kind()) {
                Some(DiscKind::GdRom) => 0x80u32,
                Some(DiscKind::CdRom) => 0x10u32,
                Some(DiscKind::CdDa) => 0x00u32,
                Some(DiscKind::None) | None => 0x00u32,
            };
            ram_write_u32(ctx.ram, ctx.r[4], bios.gdc.drive_state);
            ram_write_u32(ctx.ram, ctx.r[4].wrapping_add(4), disc_type);
            0
        }
        5 => {
            // GDCCMD_G1_DMA_END(callback=r4, param=r5)
            bios.gdc.dma_callback = ctx.r[4];
            bios.gdc.dma_callback_param = ctx.r[5];
            0
        }
        6 | 7 => 0, // REQ_DMA_TRANS / CHECK_DMA_TRANS
        8 => {
            // READ_ABORT
            bios.gdc.last_cmd_status = 0;
            0
        }
        9 => {
            // RESET
            bios.gdc = GdcState::new();
            0
        }
        10 => {
            // CHANGE_DATA_TYPE(params_ptr=r4 -> [rw, mode, sec_type, sec_size])
            let ptr = ctx.r[4];
            let rw = ram_read_u32(ctx.ram, ptr);
            if rw == 0 {
                // Write mode
                bios.gdc.sector_mode[0] = ram_read_u32(ctx.ram, ptr.wrapping_add(4));
                bios.gdc.sector_mode[1] = ram_read_u32(ctx.ram, ptr.wrapping_add(8));
                bios.gdc.sector_mode[2] = ram_read_u32(ctx.ram, ptr.wrapping_add(12));
            } else {
                // Read mode
                ram_write_u32(ctx.ram, ptr.wrapping_add(4), bios.gdc.sector_mode[0]);
                ram_write_u32(ctx.ram, ptr.wrapping_add(8), bios.gdc.sector_mode[1]);
                ram_write_u32(ctx.ram, ptr.wrapping_add(12), bios.gdc.sector_mode[2]);
            }
            0
        }
        11 => {
            // SET_PIO_CALLBACK(callback=r4, param=r5)
            bios.gdc.pio_callback = ctx.r[4];
            bios.gdc.pio_callback_param = ctx.r[5];
            0
        }
        _ => 0,
    }
}

/// Builds a 408-byte Dreamcast GD-ROM TOC buffer (99 x 4B entries + Start + End + Lead-Out).
///
/// Format: each entry is 4 bytes (byte 0 = `(ctrl << 4) | adr`, bytes 1..3 = BE24 FAD)
/// stored as little-endian `u32` words for `GETTOC`/`GETTOC2` RAM output (KOS `CDROM_TOC`).
#[must_use]
pub fn build_toc_408(disc: &dyn DiscSource, high_density: bool) -> [u8; 408] {
    let mut toc = [0xFFu8; 408];
    let tracks = disc.tracks();
    let matching: Vec<_> =
        tracks
            .iter()
            .filter(|t| {
                if disc.kind() == DiscKind::GdRom { t.high_density == high_density } else { true }
            })
            .collect();

    let encode_entry = |ctrl: u8, adr: u8, fad: u32| -> [u8; 4] {
        let word =
            ((u32::from(ctrl) & 0xF) << 28) | ((u32::from(adr) & 0xF) << 24) | (fad & 0x00FF_FFFF);
        word.to_le_bytes()
    };

    for t in &matching {
        if (1..=99).contains(&t.number) {
            let idx = (t.number - 1) as usize;
            let ctrl = if t.is_data { 4 } else { 0 };
            toc[idx * 4..idx * 4 + 4].copy_from_slice(&encode_entry(ctrl, 1, t.start_fad));
        }
    }

    if let (Some(first), Some(last)) = (matching.first(), matching.last()) {
        let fctrl = if first.is_data { 4 } else { 0 };
        let lctrl = if last.is_data { 4 } else { 0 };
        // Start track (entry 99): track number in bits 23:16.
        toc[99 * 4..100 * 4].copy_from_slice(&encode_entry(
            fctrl,
            1,
            u32::from(first.number) << 16,
        ));
        // End track (entry 100): track number in bits 23:16.
        toc[100 * 4..101 * 4].copy_from_slice(&encode_entry(
            lctrl,
            1,
            u32::from(last.number) << 16,
        ));
        // Lead-out (entry 101): end FAD of last track.
        toc[101 * 4..102 * 4].copy_from_slice(&encode_entry(lctrl, 1, last.end_fad));
    }
    toc
}
