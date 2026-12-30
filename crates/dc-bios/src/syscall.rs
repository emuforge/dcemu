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
    /// Extended streaming PIO read (`0x27`, used by WinCE `gdrom.dll` scatter-gather PIO).
    pub const PIOREAD_STREAM_EX: u32 = 39;
    /// Query GD-ROM BIOS / GDC firmware version string (`0x28`).
    pub const GET_VERS: u32 = 40;
}

/// Pending hardware CD-DA control action emitted by BIOS HLE `GDC` audio
/// syscalls (`PLAY`, `PLAY2`, `PAUSE`, `RELEASE`, `STOP`) for `dc-core` to
/// forward to `dc-gdrom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CddaCommand {
    /// Start CD-DA playback over `[start_fad, end_fad)` with repeat count (`0x0F` = loop).
    Play {
        /// First Frame Address Data to play.
        start_fad: u32,
        /// Exclusive ending Frame Address Data.
        end_fad: u32,
        /// Repeat count nibble (`0x0F` = infinite loop).
        repeat: u8,
    },
    /// Pause active CD-DA playback at the current FAD.
    Pause,
    /// Resume paused CD-DA playback from the current FAD.
    Resume,
    /// Stop CD-DA playback and return the drive to standby.
    Stop,
}

/// Deferred `PIOREAD` / `DMAREAD` command queued by `GDCCMD_REQ_CMD` (`r7 = 0`)
/// and executed when the caller pumps `GDCCMD_EXEC_SERVER` (`r7 = 2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingGdcRead {
    /// Starting Frame Address Data (`params[0]`).
    pub fad: u32,
    /// Number of sectors to transfer (`params[1]`).
    pub count: u32,
    /// Destination guest virtual or physical buffer address (`params[2]`).
    pub dst_va: u32,
    /// True for `DMAREAD`, false for `PIOREAD`.
    pub is_dma: bool,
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
    /// True when a `REQ_PIO_TRANS` chunk completed and `EXEC_SERVER` should invoke `pio_callback`.
    pub pio_callback_pending: bool,
    /// Current playback/drive state (`2` = Standby, `3` = Play, `1` = Pause).
    pub drive_state: u32,
    /// Current FAD head position.
    pub current_fad: u32,
    /// Whether a streaming read (`DMAREAD_STREAM` / `PIOREAD_STREAM`) is open.
    pub stream_active: bool,
    /// Whether the active stream is DMA (`true`) or PIO (`false`).
    pub stream_is_dma: bool,
    /// Starting FAD of the active streaming read.
    pub stream_start_fad: u32,
    /// Sector byte size locked when the stream opened (`2048` or `2352`).
    pub stream_sec_size: u32,
    /// Total bytes scheduled for the active stream (`count * stream_sec_size`).
    pub stream_total_bytes: u32,
    /// Number of bytes already transferred from the active stream.
    pub stream_offset: u32,
    /// Byte count moved by the most recent `REQ_DMA_TRANS` / `REQ_PIO_TRANS`.
    pub stream_last_chunk: u32,
    /// Bytes already written within an in-progress `REQ_*_TRANS` chunk before a
    /// guest SH-4 TLB miss (resumed on retry so >256 KiB transfers never thrash
    /// the 64-entry UTLB).
    pub stream_chunk_progress: u32,
    /// Sectors already written within an in-progress `PIOREAD`/`DMAREAD`/`READ`
    /// command before a guest SH-4 TLB miss.
    pub read_progress: u32,
    /// Queued `PIOREAD` / `DMAREAD` command waiting for `GDCCMD_EXEC_SERVER` (`r7 = 2`).
    pub pending_read: Option<PendingGdcRead>,
    /// Transient CD-DA action drained by `dc-core` right after syscall dispatch.
    pub pending_cdda: Option<CddaCommand>,
    /// Transient `(callback_pc, param)` tail-call drained by `dc-core` on `EXEC_SERVER`.
    pub pending_pio_callback: Option<(u32, u32)>,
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
            pio_callback_pending: false,
            drive_state: 1, // Pause (disc spun up & ready, matching retail BIOS GET_DRV_STAT)
            current_fad: 45_150,
            stream_active: false,
            stream_is_dma: false,
            stream_start_fad: 0,
            stream_sec_size: 2048,
            stream_total_bytes: 0,
            stream_offset: 0,
            stream_last_chunk: 0,
            stream_chunk_progress: 0,
            read_progress: 0,
            pending_read: None,
            pending_cdda: None,
            pending_pio_callback: None,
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
        self.pio_callback_pending.state(io);
        self.drive_state.state(io);
        self.current_fad.state(io);
        self.stream_active.state(io);
        self.stream_is_dma.state(io);
        self.stream_start_fad.state(io);
        self.stream_sec_size.state(io);
        self.stream_total_bytes.state(io);
        self.stream_offset.state(io);
        self.stream_last_chunk.state(io);
        self.stream_chunk_progress.state(io);
        self.read_progress.state(io);
        if io.loading() {
            self.pending_read = None;
            self.pending_cdda = None;
            self.pending_pio_callback = None;
        }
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
        // 0x8C00_0048: Boot ROM boot status word (0 = normal boot; IP.BIN
        // Bootstrap 1 aborts to Menu(r4=1) when this word is 6, 7, or 9).
        ram[0x48..0x4C].copy_from_slice(&0u32.to_le_bytes());
        // 0x8C00_0068: 8-byte console ID, 0x8C00_0070: 5-byte region/lang/broadcast string.
        ram[0x68..0x70].copy_from_slice(&flash[0x1A056..0x1A05E]);
        ram[0x70..0x75].copy_from_slice(&flash[0x1A000..0x1A005]);
        // 0x8C00_0078..0x8C00_0080: 8-byte cached SYSCONFIG payload (block 0x0005
        // payload bytes 0..8, including language at 0x8C00_007D and audio at 0x8C00_007E).
        if flash.len() >= 0x1C080 && u16::from_le_bytes([flash[0x1C040], flash[0x1C041]]) == 0x0005
        {
            ram[0x78..0x80].copy_from_slice(&flash[0x1C042..0x1C04A]);
        }
    }
}

/// Physical-memory write callback `(phys_addr, bytes) -> bool` for non-RAM
/// G1 GD-DMA / PIO targets such as 64-bit/32-bit VRAM and AICA Wave RAM.
pub type PhysWriteHook<'a> = &'a mut dyn FnMut(u32, &[u8]) -> bool;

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
    /// Optional SH-4 virtual-to-physical translator `(va, is_write) -> Result<phys, ()>`.
    /// When `None`, falls back to direct `va & 0x1FFF_FFFF` masking. Returning
    /// `Err(())` signals a guest TLB miss so the syscall aborts with
    /// `tlb_fault = true` and `dc-core` can raise the SH-4 MMU fault to retry.
    pub translate_va: Option<&'a mut dyn FnMut(u32, bool) -> Result<u32, ()>>,
    /// Set to `true` when any guest access during [`dispatch_syscall`] hit a
    /// TLB miss via `translate_va`. No syscall state is committed when `true`.
    pub tlb_fault: bool,
    /// Set to `true` when an HLE streaming GD-ROM DMA transfer (`REQ_DMA_TRANS`, `r7 = 6`)
    /// completes so `dc-core` raises HOLLY `istnrm::GDROM_DMA_DONE` (bit 14).
    /// Synchronous `DMAREAD` (`cmd = 17`) does not raise the IRQ because Katana
    /// games poll `GET_CMD_STAT` rather than clearing `ISTNRM[14]` themselves.
    pub raise_gdrom_dma_irq: bool,
    /// Optional physical-memory write hook `(phys_addr, bytes) -> bool` for
    /// non-RAM G1 GD-DMA / PIO targets such as 64-bit VRAM (`0x0400_0000`),
    /// 32-bit VRAM (`0x0500_0000`), and AICA Wave RAM (`0x0080_0000`).
    pub write_phys: Option<PhysWriteHook<'a>>,
}

#[inline]
fn phys_to_ram_off(phys: u32) -> Option<usize> {
    let p = phys & 0x1FFF_FFFF;
    if (0x0C00_0000..0x0D00_0000).contains(&p) { Some((p - 0x0C00_0000) as usize) } else { None }
}

/// Returns `true` for physical G1 GD-DMA target ranges (Main RAM, 64-bit VRAM,
/// 32-bit VRAM, and AICA Wave RAM) that bypass SH-4 MMU translation when passed
/// directly to `DMAREAD` / `REQ_DMA_TRANS`.
#[inline]
fn is_non_ram_dma_phys(phys: u32) -> bool {
    let p = phys & 0x1FFF_FFFF;
    (0x0400_0000..0x0480_0000).contains(&p)
        || (0x0500_0000..0x0580_0000).contains(&p)
        || (0x0080_0000..0x00A0_0000).contains(&p)
}

#[inline]
fn direct_dma_phys_addr(is_dma: bool, dst_va: u32) -> Option<u32> {
    if !is_dma {
        return None;
    }
    let is_direct = dst_va >= 0x8000_0000
        || (0x0C00_0000..0x0D00_0000).contains(&dst_va)
        || (0x0400_0000..0x0480_0000).contains(&dst_va)
        || (0x0500_0000..0x0580_0000).contains(&dst_va)
        || (0x0080_0000..0x00A0_0000).contains(&dst_va);
    if is_direct {
        let p = dst_va & 0x1FFF_FFFF;
        if phys_to_ram_off(p).is_some() || is_non_ram_dma_phys(p) { Some(p) } else { None }
    } else {
        None
    }
}

impl SyscallContext<'_> {
    fn translate_phys(&mut self, va: u32, is_write: bool) -> Result<u32, ()> {
        if let Some(ref mut tr) = self.translate_va {
            match tr(va, is_write) {
                Ok(p) => Ok(p & 0x1FFF_FFFF),
                Err(()) => {
                    self.tlb_fault = true;
                    Err(())
                }
            }
        } else {
            Ok(va & 0x1FFF_FFFF)
        }
    }

    fn translate_ram_off(&mut self, va: u32, is_write: bool) -> Result<Option<usize>, ()> {
        Ok(phys_to_ram_off(self.translate_phys(va, is_write)?))
    }

    /// Writes `data` directly to a physical address (Main RAM or non-RAM target
    /// such as 64-bit/32-bit VRAM or AICA Wave RAM via `write_phys`).
    fn write_phys_bytes(&mut self, phys: u32, data: &[u8]) -> bool {
        if let Some(off) = phys_to_ram_off(phys) {
            if off.saturating_add(data.len()) > self.ram.len() {
                return false;
            }
            self.ram[off..off + data.len()].copy_from_slice(data);
            return true;
        }
        if is_non_ram_dma_phys(phys)
            && let Some(ref mut hook) = self.write_phys
        {
            return hook(phys & 0x1FFF_FFFF, data);
        }
        false
    }

    /// Probes every 4 KiB page covered by `[va .. va + len)` so multi-page
    /// guest accesses are atomic with respect to SH-4 TLB misses.
    fn probe_guest_pages(&mut self, va: u32, len: usize, is_write: bool) -> Result<bool, ()> {
        if len == 0 {
            return Ok(true);
        }
        let mut cur_va = va;
        let mut remaining = len;
        while remaining > 0 {
            let page_rem = 0x1000 - ((cur_va as usize) & 0xFFF);
            let step = remaining.min(page_rem);
            let phys = self.translate_phys(cur_va, is_write)?;
            if let Some(off) = phys_to_ram_off(phys) {
                if off.saturating_add(step) > self.ram.len() {
                    return Ok(false);
                }
            } else if !(is_write && is_non_ram_dma_phys(phys) && self.write_phys.is_some()) {
                return Ok(false);
            }
            cur_va = cur_va.wrapping_add(step as u32);
            remaining -= step;
        }
        Ok(true)
    }

    fn read_guest_bytes(&mut self, va: u32, out: &mut [u8]) -> Result<bool, ()> {
        if !self.probe_guest_pages(va, out.len(), false)? {
            return Ok(false);
        }
        let mut cur_va = va;
        let mut pos = 0usize;
        while pos < out.len() {
            let page_rem = 0x1000 - ((cur_va as usize) & 0xFFF);
            let step = (out.len() - pos).min(page_rem);
            let Some(off) = self.translate_ram_off(cur_va, false)? else {
                return Ok(false);
            };
            out[pos..pos + step].copy_from_slice(&self.ram[off..off + step]);
            cur_va = cur_va.wrapping_add(step as u32);
            pos += step;
        }
        Ok(true)
    }

    fn write_guest_bytes(&mut self, va: u32, data: &[u8]) -> Result<bool, ()> {
        if !self.probe_guest_pages(va, data.len(), true)? {
            return Ok(false);
        }
        let mut cur_va = va;
        let mut pos = 0usize;
        while pos < data.len() {
            let page_rem = 0x1000 - ((cur_va as usize) & 0xFFF);
            let step = (data.len() - pos).min(page_rem);
            let phys = self.translate_phys(cur_va, true)?;
            if !self.write_phys_bytes(phys, &data[pos..pos + step]) {
                return Ok(false);
            }
            cur_va = cur_va.wrapping_add(step as u32);
            pos += step;
        }
        Ok(true)
    }

    fn read_guest_u32(&mut self, va: u32) -> Result<Option<u32>, ()> {
        let mut buf = [0u8; 4];
        if self.read_guest_bytes(va, &mut buf)? {
            Ok(Some(u32::from_le_bytes(buf)))
        } else {
            Ok(None)
        }
    }
}

/// Dispatches an intercepted Dreamcast BIOS HLE syscall, updating `ctx.r[0]`,
/// `ctx.ram`, `ctx.flash`, and `bios` state, and optionally recording a
/// [`SyscallBoundaryEvent`] for `forge-firmware` comparison.
///
/// If a guest virtual address triggers a TLB miss via `ctx.translate_va`, this
/// returns with `ctx.tlb_fault == true` without mutating `ctx.r[0]`,
/// `bios.gdc`, `bios.syscalls_handled`, or `bios.boundary_events`.
pub fn dispatch_syscall(bios: &mut Bios, syscall: BiosSyscall, ctx: &mut SyscallContext<'_>) {
    ctx.tlb_fault = false;
    ctx.raise_gdrom_dma_irq = false;
    let args = [ctx.r[4], ctx.r[5], ctx.r[6], ctx.r[7]];
    let saved_gdc = bios.gdc.clone();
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
        BiosSyscall::Misc => {
            if ctx.r[7] == 0 {
                bios.menu_exit_requested = true;
            } else if ctx.r[7] == 1 {
                bios.reboot_requested = true;
            }
            0
        }
        BiosSyscall::Menu => {
            // System / Boot vector (`0x8C00_00E0`, selector in `r4`):
            // - `r4 == 0`: Reboot requested (`SYS_REBOOT`).
            // - `r4 == 1`: `IP.BIN` Bootstrap 2 license/boot check (`0x8C00_D820`
            //   calls `0x8C00_00E0(r4=1)` before jumping to `0WINCEOS.BIN` /
            //   `1ST_READ.BIN`); returns 0 without rebooting or exiting.
            // - `r4 == 2`: Multi-disc `GD_CHECK_DISC` / `syBtCheckBoot` (used by
            //   Shinobi/Katana multi-disc games such as Deep Fighter). Re-reads the
            //   currently mounted disc's 256-byte `IP.BIN` header into `0x8C00_8100`
            //   (leaving the boot disc's header at `0x8C00_8000` intact) and returns 0.
            // - `r4 == 0xFFFF_FFFF` (`-1`): Exit to BIOS menu requested.
            if ctx.r[4] == 2 {
                if let Some(disc) = ctx.disc.as_deref_mut()
                    && let Some((fad, _)) = crate::boot::boot_session_start(disc)
                {
                    let mut sector = [0u8; 2048];
                    if disc.read_sector_data(fad, &mut sector).is_ok() && ctx.ram.len() >= 0x8200 {
                        ctx.ram[0x8100..0x8200].copy_from_slice(&sector[..256]);
                        0
                    } else {
                        u32::MAX
                    }
                } else {
                    u32::MAX
                }
            } else if ctx.r[4] == 0 {
                bios.reboot_requested = true;
                0
            } else if ctx.r[4] == 1 {
                0
            } else {
                bios.menu_exit_requested = true;
                0
            }
        }
    };
    if ctx.tlb_fault {
        let chunk_prog = bios.gdc.stream_chunk_progress;
        let read_prog = bios.gdc.read_progress;
        bios.gdc = saved_gdc;
        bios.gdc.stream_chunk_progress = chunk_prog;
        bios.gdc.read_progress = read_prog;
        ctx.raise_gdrom_dma_irq = false;
        return;
    }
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
            let zeros = [0u8; 704];
            if ctx.write_guest_bytes(ctx.r[5], &zeros).unwrap_or(false) { 0 } else { u32::MAX }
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
                let mut buf = [0u8; 8];
                buf[0..4].copy_from_slice(&start.to_le_bytes());
                buf[4..8].copy_from_slice(&size.to_le_bytes());
                let _ = ctx.write_guest_bytes(ctx.r[5], &buf);
                0
            } else {
                u32::MAX
            }
        }
        1 => {
            // FLASHROM_READ(pos=r4, buf=r5, len=r6) -> 0 on success, -1 on error
            // (verified via forge-firmware boundary comparison on Dreamcast BIOS v1.01d).
            let pos = ctx.r[4] as usize;
            let len = ctx.r[6] as usize;
            if pos.saturating_add(len) <= FLASH_SIZE {
                let data = ctx.flash[pos..pos + len].to_vec();
                if ctx.write_guest_bytes(ctx.r[5], &data).unwrap_or(false) {
                    return 0;
                }
            }
            u32::MAX
        }
        2 => {
            // FLASHROM_WRITE(pos=r4, buf=r5, len=r6) -> bytes written or -1
            let pos = ctx.r[4] as usize;
            let len = ctx.r[6] as usize;
            // Refuse writes overlapping factory read-only Partition 0 (0x1A000..0x1C000).
            if pos < 0x1C000 && pos.saturating_add(len) > 0x1A000 {
                return u32::MAX;
            }
            if pos.saturating_add(len) <= FLASH_SIZE {
                let mut src = vec![0u8; len];
                if ctx.read_guest_bytes(ctx.r[5], &mut src).unwrap_or(false) {
                    for i in 0..len {
                        ctx.flash[pos + i] &= src[i];
                    }
                    return len as u32;
                }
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

            // Only read the parameter words actually required by each GDC command
            // so commands passing `params_ptr = 0` or stack pointers near a page
            // boundary never cause spurious TLB faults.
            let param_count: usize = match cmd {
                gdc_cmd::REQSTAT => 4,
                gdc_cmd::PIOREAD
                | gdc_cmd::DMAREAD
                | gdc_cmd::PLAY
                | gdc_cmd::PLAY2
                | gdc_cmd::GETSCD
                | gdc_cmd::GETSES => 3,
                gdc_cmd::READ
                | gdc_cmd::PIOREAD_STREAM
                | gdc_cmd::DMAREAD_STREAM
                | gdc_cmd::PIOREAD_STREAM_EX
                | gdc_cmd::GETTOC
                | gdc_cmd::GETTOC2 => 2,
                gdc_cmd::SEEK | gdc_cmd::GET_VERS => 1,
                _ => 0,
            };
            let mut params = [0u32; 4];
            if param_count > 0 && p_ptr != 0 {
                for (i, slot) in params.iter_mut().take(param_count).enumerate() {
                    let Ok(opt) = ctx.read_guest_u32(p_ptr.wrapping_add((i as u32) * 4)) else {
                        return 0;
                    };
                    *slot = opt.unwrap_or(0);
                }
            }
            let [p0, p1, p2, p3] = params;

            // On real Dreamcast BIOS, the GDC command server executes one
            // command at a time and returns 0 (busy / queue full) if a caller
            // attempts to enqueue another command while a prior command handle
            // has not yet been retired via GET_CMD_STAT or READ_ABORT.
            if bios.gdc.last_cmd_id != 0 && bios.gdc.last_cmd_status != 0 {
                return 0;
            }

            let cmd_id = bios.gdc.next_cmd_id;
            bios.gdc.last_bytes_transferred = 0;
            bios.gdc.stream_active = false;
            bios.gdc.stream_offset = 0;
            bios.gdc.stream_total_bytes = 0;
            bios.gdc.stream_last_chunk = 0;
            bios.gdc.stream_chunk_progress = 0;
            bios.gdc.pending_read = None;
            bios.gdc.read_progress = 0;

            match cmd {
                gdc_cmd::PIOREAD | gdc_cmd::DMAREAD => {
                    // On real Dreamcast BIOS, GDCCMD_REQ_CMD only queues PIOREAD/DMAREAD
                    // without touching the guest buffer yet; actual sector transfers run
                    // when the caller pumps GDCCMD_EXEC_SERVER (r7 = 2). Titles such as
                    // Rush Rush Rally Racing write completion sentinels (0x55AA_AAAA) into
                    // the destination buffer right after REQ_CMD returns.
                    bios.gdc.pending_read = Some(PendingGdcRead {
                        fad: p0,
                        count: p1,
                        dst_va: p2,
                        is_dma: cmd == gdc_cmd::DMAREAD,
                    });
                    bios.gdc.last_cmd_status = 1; // BUSY until EXEC_SERVER executes it
                }
                gdc_cmd::READ
                | gdc_cmd::PIOREAD_STREAM
                | gdc_cmd::DMAREAD_STREAM
                | gdc_cmd::PIOREAD_STREAM_EX => {
                    // Streaming read (`params = [fad, count]`): opens a cursor
                    // drained in chunks via `REQ_DMA_TRANS` (r7=6) / `REQ_PIO_TRANS` (r7=12).
                    // Note: Shinobi/Katana games (e.g. Majo no Ochakai) issue `READ` (0x1C)
                    // with `[fad, count]` and drain chunks with `REQ_DMA_TRANS` (r7=6).
                    let fad = p0;
                    let count = p1;
                    let sec_size = if bios.gdc.sector_mode[2] == 2352 { 2352u32 } else { 2048u32 };
                    let total_bytes = count.saturating_mul(sec_size);
                    if ctx.disc.is_none() {
                        bios.gdc.last_cmd_status = -1;
                    } else if total_bytes == 0 {
                        bios.gdc.last_cmd_status = 2;
                    } else {
                        bios.gdc.stream_active = true;
                        bios.gdc.stream_is_dma =
                            matches!(cmd, gdc_cmd::DMAREAD_STREAM | gdc_cmd::READ);
                        bios.gdc.stream_start_fad = fad;
                        bios.gdc.stream_sec_size = sec_size;
                        bios.gdc.stream_total_bytes = total_bytes;
                        bios.gdc.stream_offset = 0;
                        bios.gdc.stream_last_chunk = 0;
                        bios.gdc.current_fad = fad;
                        bios.gdc.last_cmd_status = 3; // CD_CMD_STREAMING
                    }
                }
                gdc_cmd::GETTOC | gdc_cmd::GETTOC2 => {
                    let want_hd = p0 != 0;
                    let dst_va = p1;
                    let mut ok = false;
                    if let Some(disc) = ctx.disc.as_deref() {
                        let toc = build_toc_408(disc, want_hd);
                        match ctx.write_guest_bytes(dst_va, &toc) {
                            Ok(true) => {
                                bios.gdc.last_bytes_transferred = 408;
                                ok = true;
                            }
                            Ok(false) => {}
                            Err(()) => return 0,
                        }
                    }
                    bios.gdc.last_cmd_status = if ok { 2 } else { -1 };
                }
                gdc_cmd::PLAY => {
                    // params: [start_track, end_track, repeat]
                    let start_tr = p0 as u8;
                    let end_tr = p1 as u8;
                    let repeat = (p2 & 0x0F) as u8;
                    let range = ctx.disc.as_deref().and_then(|disc| {
                        let tracks = disc.tracks();
                        let s = tracks.iter().find(|t| t.number == start_tr)?;
                        let e = tracks.iter().find(|t| t.number == end_tr).unwrap_or(s);
                        Some((s.start_fad, e.end_fad.saturating_add(1)))
                    });
                    if let Some((start_fad, end_fad)) = range {
                        bios.gdc.current_fad = start_fad;
                        bios.gdc.drive_state = 3; // Play
                        bios.gdc.pending_cdda =
                            Some(CddaCommand::Play { start_fad, end_fad, repeat });
                        bios.gdc.last_cmd_status = 2;
                    } else {
                        bios.gdc.last_cmd_status = -1;
                    }
                }
                gdc_cmd::PLAY2 => {
                    // params: [start_fad, end_fad, repeat]
                    let start_fad = p0 & 0x00FF_FFFF;
                    let end_fad = p1 & 0x00FF_FFFF;
                    let repeat = (p2 & 0x0F) as u8;
                    bios.gdc.current_fad = start_fad;
                    bios.gdc.drive_state = 3; // Play
                    bios.gdc.pending_cdda = Some(CddaCommand::Play { start_fad, end_fad, repeat });
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::RELEASE => {
                    bios.gdc.drive_state = 3; // Play
                    bios.gdc.pending_cdda = Some(CddaCommand::Resume);
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::PAUSE => {
                    bios.gdc.drive_state = 1; // Pause
                    bios.gdc.pending_cdda = Some(CddaCommand::Pause);
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::STOP => {
                    bios.gdc.drive_state = 2; // Standby
                    bios.gdc.pending_cdda = Some(CddaCommand::Stop);
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::SEEK => {
                    bios.gdc.current_fad = p0;
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GET_VERS => {
                    const GDC_VER: &[u8] = b"GDC Version 1.10 1999-03-31\0\0\0\0\0";
                    match ctx.write_guest_bytes(p0, GDC_VER) {
                        Ok(true) => {
                            bios.gdc.last_bytes_transferred = GDC_VER.len() as u32;
                        }
                        Ok(false) => {}
                        Err(()) => return 0,
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::REQSTAT => {
                    // `REQ_STAT` (`cmd = 36`) writes 4 individual `u32` status words
                    // to the 4 output pointers `params[0..4]`:
                    //   *p0 = drive_state (0=Busy, 1=Pause, 2=Standby, 3=Play, 6=Open, 7=NoDisc)
                    //   *p1 = (disc_format_nibble << 4) | repeat_count (e.g. 0x80 for GD-ROM)
                    //   *p2 = (ctrl << 28) | (adr << 24) | (fad & 0x00FF_FFFF)
                    //   *p3 = (track << 8) | index (or 0)
                    let disc_type = match ctx.disc.as_deref().map(|d| d.kind()) {
                        Some(DiscKind::GdRom) => 0x80u32,
                        Some(DiscKind::CdRom) => 0x20u32,
                        _ => 0x00u32,
                    };
                    let words = [
                        bios.gdc.drive_state,
                        disc_type,
                        (0x41u32 << 24) | (bios.gdc.current_fad & 0x00FF_FFFF),
                        0x0000_0301u32,
                    ];
                    let ptrs = [p0, p1, p2, p3];
                    let mut written = 0u32;
                    for (ptr, word) in ptrs.into_iter().zip(words) {
                        if ptr != 0 {
                            match ctx.write_guest_bytes(ptr, &word.to_le_bytes()) {
                                Ok(true) => written += 4,
                                Ok(false) => {}
                                Err(()) => return 0,
                            }
                        }
                    }
                    bios.gdc.last_bytes_transferred = written;
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GETSES => {
                    // `GETSES` (`cmd = 35` / `0x23`) takes 3 parameter words:
                    //   params[0] = session (0 = query total sessions & lead-out FAD;
                    //                        1..N = query first track & start FAD of session N)
                    //   params[1] = out pointer for `u32` (session count or first track number)
                    //   params[2] = out pointer for `u32` (lead-out FAD or session start FAD)
                    let session = p0;
                    if let Some(disc) = ctx.disc.as_deref() {
                        let tracks = disc.tracks();
                        // Partition tracks into sessions by HD transition or >1000-sector
                        // multi-session lead-out/lead-in gap (matches GD-ROM SPI REQ_SES).
                        let mut sessions: Vec<(u8, u32, u32)> = Vec::new();
                        if !tracks.is_empty() {
                            let mut first_tr = tracks[0].number;
                            let mut start_fad = tracks[0].start_fad;
                            let mut prev_end = tracks[0].end_fad;
                            let mut prev_hd = tracks[0].high_density;
                            for t in &tracks[1..] {
                                if t.high_density != prev_hd
                                    || t.start_fad.saturating_sub(prev_end) > 1000
                                {
                                    sessions.push((first_tr, start_fad, prev_end));
                                    first_tr = t.number;
                                    start_fad = t.start_fad;
                                }
                                prev_end = t.end_fad;
                                prev_hd = t.high_density;
                            }
                            sessions.push((first_tr, start_fad, prev_end));
                        }
                        let (track_or_cnt, fad) = if session == 0 {
                            let count = sessions.len().max(1) as u8;
                            let lead_out = sessions.last().map_or(549_300, |s| s.2);
                            (count, lead_out)
                        } else if let Some(&(tr, sfad, _)) =
                            sessions.get((session as usize).saturating_sub(1))
                        {
                            (tr, sfad)
                        } else {
                            let first = tracks.first();
                            (first.map_or(1, |t| t.number), first.map_or(150, |t| t.start_fad))
                        };
                        let mut written = 0u32;
                        if p1 != 0 {
                            match ctx.write_guest_bytes(p1, &u32::from(track_or_cnt).to_le_bytes())
                            {
                                Ok(true) => written += 4,
                                Ok(false) => {}
                                Err(()) => return 0,
                            }
                        }
                        if p2 != 0 {
                            match ctx.write_guest_bytes(p2, &(fad & 0x00FF_FFFF).to_le_bytes()) {
                                Ok(true) => written += 4,
                                Ok(false) => {}
                                Err(()) => return 0,
                            }
                        }
                        bios.gdc.last_bytes_transferred = written;
                    }
                    bios.gdc.last_cmd_status = 2;
                }
                gdc_cmd::GETSCD => {
                    // params: [format, size, out_buf]
                    let sz = (p1 as usize).min(100);
                    let mut buf = [0u8; 100];
                    if sz >= 14 {
                        let audio_st = match bios.gdc.drive_state {
                            3 => 0x11, // playing
                            1 => 0x12, // paused
                            _ => 0x15, // no audio status / idle
                        };
                        buf[1] = audio_st;
                        buf[3] = 14; // length
                        buf[4] = 0x41; // ctrl=data, adr=1
                        buf[5] = 0x03; // track
                        buf[6] = 0x01; // index
                        let fad = bios.gdc.current_fad;
                        buf[8] = ((fad >> 16) & 0xFF) as u8;
                        buf[9] = ((fad >> 8) & 0xFF) as u8;
                        buf[10] = (fad & 0xFF) as u8;
                    }
                    match ctx.write_guest_bytes(p2, &buf[..sz]) {
                        Ok(true) => bios.gdc.last_bytes_transferred = sz as u32,
                        Ok(false) => {}
                        Err(()) => return 0,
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
            bios.gdc.next_cmd_id = bios.gdc.next_cmd_id.wrapping_add(1).max(1);
            bios.gdc.last_cmd_id = cmd_id;
            cmd_id
        }
        1 => {
            // GDCCMD_GET_CMD_STAT(cmd_id=r4, status_buf=r5) -> 0 idle, 1 busy, 2 done, 3 streaming, -1 err
            if ctx.r[4] == bios.gdc.last_cmd_id && bios.gdc.last_cmd_status != 0 {
                let st = ctx.r[5];
                if st != 0 {
                    let mut buf = [0u8; 16];
                    buf[8..12].copy_from_slice(&bios.gdc.last_bytes_transferred.to_le_bytes());
                    let rem = if bios.gdc.stream_active {
                        bios.gdc.stream_total_bytes.saturating_sub(bios.gdc.stream_offset)
                    } else {
                        0
                    };
                    buf[12..16].copy_from_slice(&rem.to_le_bytes());
                    if ctx.write_guest_bytes(st, &buf).is_err() {
                        return 0;
                    }
                }
                let res = bios.gdc.last_cmd_status as u32;
                // Retire completed/errored command slots once reported so callers
                // polling `while (check_cmd(id) > 0)` (e.g. Quake III) see 0 next.
                // Streaming commands (`status == 3`) stay active until drained or aborted.
                if bios.gdc.last_cmd_status == 2 || bios.gdc.last_cmd_status < 0 {
                    bios.gdc.last_cmd_status = 0;
                }
                res
            } else {
                0
            }
        }
        2 => {
            // GDCCMD_EXEC_SERVER (MAINLOOP): execute any queued PIOREAD/DMAREAD
            // sector transfer, then fire any pending PIO completion callback
            // registered via SET_PIO_CALLBACK (r7=11) after REQ_PIO_TRANS (r7=12).
            if let Some(req) = bios.gdc.pending_read {
                let sec_size = if bios.gdc.sector_mode[2] == 2352 { 2352usize } else { 2048 };
                // G1 GD-DMA targets physical Main RAM, VRAM (0x0400_0000 / 0x0500_0000),
                // or AICA Wave RAM (0x0080_0000) directly even with MMUCR.AT=1
                // (e.g. Ikaruga/Rez RAM reads and WinCE Rainbow Six VRAM textures).
                let direct_phys = direct_dma_phys_addr(req.is_dma, req.dst_va);

                let mut ok = false;
                let start_sec = bios.gdc.read_progress.min(req.count);
                if ctx.disc.is_some() {
                    ok = true;
                    let mut raw = [0u8; 2352];
                    let mut user = [0u8; 2048];
                    for i in start_sec..req.count {
                        let read_res = if sec_size == 2352 {
                            ctx.disc
                                .as_deref_mut()
                                .expect("disc checked")
                                .read_sector_raw(req.fad + i, &mut raw)
                        } else {
                            ctx.disc
                                .as_deref_mut()
                                .expect("disc checked")
                                .read_sector_data(req.fad + i, &mut user)
                        };
                        if read_res.is_err() {
                            ok = false;
                            break;
                        }
                        let slice: &[u8] = if sec_size == 2352 { &raw } else { &user };
                        if let Some(base_phys) = direct_phys {
                            let dst_phys = base_phys.wrapping_add(i.wrapping_mul(sec_size as u32));
                            if !ctx.write_phys_bytes(dst_phys, slice) {
                                ok = false;
                                break;
                            }
                        } else {
                            let cur_va = req.dst_va.wrapping_add(i.wrapping_mul(sec_size as u32));
                            match ctx.write_guest_bytes(cur_va, slice) {
                                Ok(true) => {}
                                Ok(false) => {
                                    ok = false;
                                    break;
                                }
                                Err(()) => {
                                    // Preserve progress so retries resume at sector `i`
                                    // instead of thrashing the 64-entry SH-4 UTLB.
                                    bios.gdc.read_progress = i;
                                    return 0;
                                }
                            }
                        }
                    }
                }
                bios.gdc.pending_read = None;
                bios.gdc.read_progress = 0;
                if ok {
                    bios.gdc.last_bytes_transferred = req.count.saturating_mul(sec_size as u32);
                    bios.gdc.current_fad = req.fad.wrapping_add(req.count);
                }
                bios.gdc.last_cmd_status = if ok { 2 } else { -1 };
            }
            if bios.gdc.pio_callback_pending && bios.gdc.pio_callback != 0 {
                bios.gdc.pio_callback_pending = false;
                bios.gdc.pending_pio_callback =
                    Some((bios.gdc.pio_callback, bios.gdc.pio_callback_param));
            }
            0
        }
        3 => {
            // GDCCMD_INIT_SYSTEM
            bios.gdc = GdcState::new();
            0
        }
        4 => {
            // GDCCMD_GET_DRV_STAT(out_buf=r4 -> [drive_state, disc_type])
            // Verified via forge-firmware against Dreamcast BIOS v1.01d:
            // GD-ROM = 0x80, CD-ROM XA / MIL-CD = 0x20, CD-DA = 0x00.
            let disc_type = match ctx.disc.as_deref().map(|d| d.kind()) {
                Some(DiscKind::GdRom) => 0x80u32,
                Some(DiscKind::CdRom) => 0x20u32,
                Some(DiscKind::CdDa) => 0x00u32,
                Some(DiscKind::None) | None => 0x00u32,
            };
            let mut buf = [0u8; 8];
            buf[0..4].copy_from_slice(&bios.gdc.drive_state.to_le_bytes());
            buf[4..8].copy_from_slice(&disc_type.to_le_bytes());
            let _ = ctx.write_guest_bytes(ctx.r[4], &buf);
            0
        }
        5 => {
            // GDCCMD_G1_DMA_END(callback=r4, param=r5)
            bios.gdc.dma_callback = ctx.r[4];
            bios.gdc.dma_callback_param = ctx.r[5];
            0
        }
        6 | 12 => {
            // REQ_DMA_TRANS (r7=6) / REQ_PIO_TRANS (r7=12):
            //   r4 = cmd_id, r5 = params_ptr -> [dst_addr, byte_len]
            let is_dma = ctx.r[7] == 6;
            handle_stream_transfer(bios, ctx, is_dma)
        }
        7 => {
            // CHECK_DMA_TRANS (r7=7):
            //   r4 = cmd_id, r5 = out_ptr (u32 bytes ready in the DMA stream buffer).
            // Matches CHECK_PIO_TRANS (r7=13): callers (e.g. Majo no Ochakai after
            // GDC cmd READ 0x1C) poll CHECK_DMA_TRANS before issuing REQ_DMA_TRANS (r7=6)
            // and wait for `*out_ptr > 0` to learn how many bytes can be transferred.
            let out_ptr = ctx.r[5];
            let ready = if ctx.r[4] == bios.gdc.last_cmd_id
                && bios.gdc.stream_active
                && bios.gdc.stream_is_dma
            {
                bios.gdc.stream_total_bytes.saturating_sub(bios.gdc.stream_offset)
            } else {
                0
            };
            if out_ptr != 0 && ctx.write_guest_bytes(out_ptr, &ready.to_le_bytes()).is_err() {
                return 0;
            }
            0
        }
        13 => {
            // CHECK_PIO_TRANS (r7=13):
            //   r4 = cmd_id, r5 = out_ptr (u32 bytes ready in the PIO stream buffer).
            // WinCE gdrom.dll polls CHECK_PIO_TRANS before calling REQ_PIO_TRANS (r7=12)
            // and transfers `min(sg_entry_len, *out_ptr)` bytes; returning 0 causes it to
            // clear the PIO callback and stall forever.
            let out_ptr = ctx.r[5];
            let ready = if ctx.r[4] == bios.gdc.last_cmd_id
                && bios.gdc.stream_active
                && !bios.gdc.stream_is_dma
            {
                bios.gdc.stream_total_bytes.saturating_sub(bios.gdc.stream_offset)
            } else {
                0
            };
            if out_ptr != 0 && ctx.write_guest_bytes(out_ptr, &ready.to_le_bytes()).is_err() {
                return 0;
            }
            0
        }
        8 => {
            // READ_ABORT
            bios.gdc.stream_active = false;
            bios.gdc.stream_chunk_progress = 0;
            bios.gdc.pending_read = None;
            bios.gdc.read_progress = 0;
            bios.gdc.pio_callback_pending = false;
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
            let Ok(rw_opt) = ctx.read_guest_u32(ptr) else {
                return 0;
            };
            let rw = rw_opt.unwrap_or(0);
            if rw == 0 {
                // Write mode
                let Ok(m0) = ctx.read_guest_u32(ptr.wrapping_add(4)) else {
                    return 0;
                };
                let Ok(m1) = ctx.read_guest_u32(ptr.wrapping_add(8)) else {
                    return 0;
                };
                let Ok(m2) = ctx.read_guest_u32(ptr.wrapping_add(12)) else {
                    return 0;
                };
                bios.gdc.sector_mode[0] = m0.unwrap_or(0);
                bios.gdc.sector_mode[1] = m1.unwrap_or(0);
                bios.gdc.sector_mode[2] = m2.unwrap_or(0);
            } else {
                // Read mode
                let mut buf = [0u8; 12];
                buf[0..4].copy_from_slice(&bios.gdc.sector_mode[0].to_le_bytes());
                buf[4..8].copy_from_slice(&bios.gdc.sector_mode[1].to_le_bytes());
                buf[8..12].copy_from_slice(&bios.gdc.sector_mode[2].to_le_bytes());
                let _ = ctx.write_guest_bytes(ptr.wrapping_add(4), &buf);
            }
            0
        }
        11 => {
            // SET_PIO_CALLBACK(callback=r4, param=r5)
            bios.gdc.pio_callback = ctx.r[4];
            bios.gdc.pio_callback_param = ctx.r[5];
            if ctx.r[4] == 0 {
                bios.gdc.pio_callback_pending = false;
            }
            0
        }
        _ => 0,
    }
}

/// Handles `REQ_DMA_TRANS` (`r7 = 6`) and `REQ_PIO_TRANS` (`r7 = 12`) for an
/// open `DMAREAD_STREAM` / `PIOREAD_STREAM` command (`params = [dst_addr, byte_len]`).
fn handle_stream_transfer(bios: &mut Bios, ctx: &mut SyscallContext<'_>, is_dma: bool) -> u32 {
    if ctx.r[4] != bios.gdc.last_cmd_id || !bios.gdc.stream_active {
        return u32::MAX;
    }
    let p_ptr = ctx.r[5];
    if p_ptr == 0 {
        return u32::MAX;
    }
    let Ok(dst_opt) = ctx.read_guest_u32(p_ptr) else {
        return 0;
    };
    let Ok(len_opt) = ctx.read_guest_u32(p_ptr.wrapping_add(4)) else {
        return 0;
    };
    let dst_va = dst_opt.unwrap_or(0);
    let req_len = len_opt.unwrap_or(0);

    let remaining_in_stream = bios.gdc.stream_total_bytes.saturating_sub(bios.gdc.stream_offset);
    let len = req_len.min(remaining_in_stream);
    if len == 0 {
        bios.gdc.stream_last_chunk = 0;
        if bios.gdc.stream_offset >= bios.gdc.stream_total_bytes {
            bios.gdc.stream_active = false;
            bios.gdc.last_cmd_status = 2;
        }
        return 0;
    }

    let direct_phys = direct_dma_phys_addr(is_dma, dst_va);

    if ctx.disc.is_none() {
        bios.gdc.stream_active = false;
        bios.gdc.stream_chunk_progress = 0;
        bios.gdc.last_cmd_status = -1;
        return u32::MAX;
    }

    let sec_size = if bios.gdc.stream_sec_size == 2352 { 2352usize } else { 2048usize };
    let mut raw = [0u8; 2352];
    let mut user = [0u8; 2048];
    let total = len as usize;
    let mut moved = (bios.gdc.stream_chunk_progress as usize).min(total);
    let start_off = bios.gdc.stream_offset as usize;
    let mut ok = true;

    while moved < total {
        let cur_off = start_off + moved;
        let sec_idx = (cur_off / sec_size) as u32;
        let in_sec = cur_off % sec_size;
        let take = (sec_size - in_sec).min(total - moved);
        let fad = bios.gdc.stream_start_fad.wrapping_add(sec_idx);

        let read_res = if sec_size == 2352 {
            ctx.disc.as_deref_mut().expect("disc checked").read_sector_raw(fad, &mut raw)
        } else {
            ctx.disc.as_deref_mut().expect("disc checked").read_sector_data(fad, &mut user)
        };
        if read_res.is_err() {
            ok = false;
            break;
        }
        let slice = if sec_size == 2352 {
            &raw[in_sec..in_sec + take]
        } else {
            &user[in_sec..in_sec + take]
        };

        if let Some(base_phys) = direct_phys {
            let dst_phys = base_phys.wrapping_add(moved as u32);
            if !ctx.write_phys_bytes(dst_phys, slice) {
                ok = false;
                break;
            }
        } else {
            let cur_va = dst_va.wrapping_add(moved as u32);
            match ctx.write_guest_bytes(cur_va, slice) {
                Ok(true) => {}
                Ok(false) => {
                    ok = false;
                    break;
                }
                Err(()) => {
                    // Save intra-chunk progress so retries after WinCE refills
                    // the UTLB resume at `moved` instead of re-probing evicted
                    // earlier pages in >256 KiB transfers.
                    bios.gdc.stream_chunk_progress = moved as u32;
                    return 0;
                }
            }
        }
        moved += take;
    }

    bios.gdc.stream_chunk_progress = 0;
    if !ok {
        bios.gdc.stream_active = false;
        bios.gdc.last_cmd_status = -1;
        return u32::MAX;
    }

    bios.gdc.stream_offset = bios.gdc.stream_offset.saturating_add(len);
    bios.gdc.stream_last_chunk = len;
    bios.gdc.last_bytes_transferred = bios.gdc.stream_offset;
    bios.gdc.current_fad =
        bios.gdc.stream_start_fad.wrapping_add(bios.gdc.stream_offset / (sec_size as u32));
    if bios.gdc.stream_offset >= bios.gdc.stream_total_bytes {
        bios.gdc.stream_active = false;
        bios.gdc.last_cmd_status = 2; // CD_CMD_COMPLETED
    } else {
        bios.gdc.last_cmd_status = 3; // CD_CMD_STREAMING
    }
    if is_dma {
        ctx.raise_gdrom_dma_irq = true;
    } else if bios.gdc.pio_callback != 0 {
        bios.gdc.pio_callback_pending = true;
    }
    0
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
