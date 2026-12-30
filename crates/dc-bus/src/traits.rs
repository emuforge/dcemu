//! Frozen subsystem trait contracts shared across all `dcemu` crates.

use std::any::Any;

use crate::clock::Cycle;
use crate::config::{Broadcast, CableType, DiscSpeed, Language, PvrRenderConfig, Region};
use crate::irq::IrqController;

/// Standard Dreamcast VMU flash size in bytes (128 KiB = 256 blocks x 512 bytes).
pub const VMU_FLASH_SIZE: usize = 128 * 1024;
/// Standard Dreamcast VMU monochrome LCD width in pixels.
pub const VMU_LCD_WIDTH: usize = 48;
/// Standard Dreamcast VMU monochrome LCD height in pixels.
pub const VMU_LCD_HEIGHT: usize = 32;

/// One rendered RGBA8888 video frame produced by a [`PvrBackend`].
#[derive(Clone, Debug, Default)]
pub struct PvrFrame {
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8888 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Pluggable PowerVR2 CLX2 rendering backend implemented by both the exact 1x
/// software renderer (`dc-pvr`) and the Vulkan 1.1 hardware renderer (`dc-pvr-vk`).
pub trait PvrBackend: Send {
    /// Human-readable backend name (`"Software"`, `"Vulkan"`).
    fn name(&self) -> &'static str;

    /// Updates live rendering settings (`render_scale`, `fxaa`, `anisotropy`, etc.).
    fn set_config(&mut self, config: PvrRenderConfig);

    /// Returns the current rendering configuration.
    fn config(&self) -> PvrRenderConfig;

    /// Notifies the backend that VRAM bytes `[offset .. offset + len]` were written
    /// by the CPU or DMA so cached textures / render targets can be invalidated.
    fn on_vram_write(&mut self, offset: u32, len: u32);

    /// Submits a 32-byte Tile Accelerator command packet (`TA_FIFO_POLY`).
    fn submit_ta_packet(&mut self, packet: &[u8; 32], vram: &[u8]);

    /// Executes a `STARTRENDER` pass over the currently binned TA scene into VRAM /
    /// internal GPU targets.
    fn start_render(&mut self, vram: &mut [u8], palette: &[u32; 1024]);

    /// Executes a `STARTRENDER` pass with optional zero-cost extra hooks.
    fn start_render_with_extras(
        &mut self,
        vram: &mut [u8],
        palette: &[u32; 1024],
        _extras: &mut crate::extras::ExtraHooks,
    ) {
        self.start_render(vram, palette);
    }

    /// Synchronizes PowerVR2 core registers (`0x000..=0x1FF`) and the 128-entry
    /// Fog Table (`0x200..=0x3FF`) from the core PVR register file.
    fn sync_regs(&mut self, _regs: &[u32; 128], _fog_table: &[u32; 128]) {}

    /// Resets TA binning state and clears the pending scene (`TA_LIST_INIT`).
    fn list_init(&mut self) {}

    /// Resets the TA parser on `SOFTRESET` bit 0 while preserving any already-binned
    /// scene in VRAM for double-buffered `PARAM_BASE` rendering.
    fn ta_soft_reset(&mut self) {
        self.list_init();
    }

    /// Prepares the TA parser to append additional lists to the current scene (`TA_LIST_CONT`).
    fn list_continue(&mut self) {}

    /// Marks Palette RAM dirty for texture cache invalidation.
    fn notify_palette_write(&mut self) {}

    /// Invalidates cached textures and transient render targets (reset / savestate load).
    fn invalidate_caches(&mut self) {}

    /// Restores backend-owned TA parser, active scene, and double-buffered stashed scenes
    /// from a `dc-pvr` snapshot after a savestate load.
    fn restore_ta_state(&mut self, _snapshot: &dyn Any) {}

    /// Flushes any deferred GPU-to-VRAM framebuffer writeback into 32-bit `vram`.
    fn flush_vram_writeback(&mut self, _vram: &mut [u8]) {}

    /// Flushes any deferred GPU-to-VRAM writeback only if it overlaps 32-bit VRAM
    /// `[offset32 .. offset32 + len)`.
    fn flush_vram_writeback_if_overlapping(&mut self, _offset32: u32, _len: u32, _vram: &mut [u8]) {
    }

    /// Flushes any deferred GPU-to-VRAM writeback only if it overlaps 64-bit VRAM
    /// `[addr64 .. addr64 + len)`.
    fn flush_vram_writeback_if_overlapping_64(
        &mut self,
        _addr64: u32,
        _len: u32,
        _vram: &mut [u8],
    ) {
    }

    /// Reads out the latest display frame as tightly packed RGBA8888 pixels.
    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame);

    /// Downcast hook so `apps/dcemu` can access Vulkan zero-copy sharing APIs
    /// without coupling `dc-core` to `ash`.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Yamaha AICA sound engine + ARM7DI + RTC interface.
pub trait AicaInterface {
    /// Reads an AICA register (`offset` relative to `0x0070_0000`).
    fn read_reg(&mut self, offset: u32, size: u32, at: Cycle) -> u32;
    /// Writes an AICA register (`offset` relative to `0x0070_0000`).
    fn write_reg(&mut self, offset: u32, size: u32, val: u32, at: Cycle);
    /// Reads the 32-bit AICA Real-Time Clock register (`0x0071_0000..=0x0071_000C`).
    fn read_rtc(&self, offset: u32) -> u32;
    /// Writes the 32-bit AICA Real-Time Clock register.
    fn write_rtc(&mut self, offset: u32, val: u32);
    /// Advances AICA sound synthesis, timers, and ARM7DI up to SH-4 cycle `now`.
    fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController);
    /// Drains generated interleaved stereo 16-bit PCM samples (`44.1 kHz`) into `out`.
    fn drain_audio(&mut self, out: &mut Vec<i16>);
    /// Direct slice of the 2 MiB AICA Wave RAM.
    fn wave_ram(&self) -> &[u8];
    /// Mutable slice of the 2 MiB AICA Wave RAM.
    fn wave_ram_mut(&mut self) -> &mut [u8];
}

/// Dreamcast standard controller digital button bitmasks (active-high in
/// [`ControllerInput::buttons`]; inverted to active-low on Maple wire).
pub mod controller_buttons {
    /// C button (arcade / 6-button pad).
    pub const C: u16 = 1 << 0;
    /// B button (east).
    pub const B: u16 = 1 << 1;
    /// A button (south).
    pub const A: u16 = 1 << 2;
    /// Start button.
    pub const START: u16 = 1 << 3;
    /// D-Pad Up.
    pub const UP: u16 = 1 << 4;
    /// D-Pad Down.
    pub const DOWN: u16 = 1 << 5;
    /// D-Pad Left.
    pub const LEFT: u16 = 1 << 6;
    /// D-Pad Right.
    pub const RIGHT: u16 = 1 << 7;
    /// Z button (arcade / 6-button pad).
    pub const Z: u16 = 1 << 8;
    /// Y button (north).
    pub const Y: u16 = 1 << 9;
    /// X button (west).
    pub const X: u16 = 1 << 10;
    /// D button.
    pub const D: u16 = 1 << 11;
    /// Secondary D-Pad Up.
    pub const UP2: u16 = 1 << 12;
    /// Secondary D-Pad Down.
    pub const DOWN2: u16 = 1 << 13;
    /// Secondary D-Pad Left.
    pub const LEFT2: u16 = 1 << 14;
    /// Secondary D-Pad Right.
    pub const RIGHT2: u16 = 1 << 15;
}

/// Normalized Dreamcast controller input for one Maple port (`A..D`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControllerInput {
    /// Active-high button bitmask (see [`controller_buttons`]).
    pub buttons: u16,
    /// Analog left trigger (`0..=255`, `0` = released).
    pub l_trigger: u8,
    /// Analog right trigger (`0..=255`, `0` = released).
    pub r_trigger: u8,
    /// Primary analog stick X (`0..=255`, `128` = center, `255` = right).
    pub stick_x: u8,
    /// Primary analog stick Y (`0..=255`, `128` = center, `255` = down).
    pub stick_y: u8,
    /// Secondary analog stick X (`128` = center).
    pub stick2_x: u8,
    /// Secondary analog stick Y (`128` = center).
    pub stick2_y: u8,
}

impl Default for ControllerInput {
    fn default() -> Self {
        Self {
            buttons: 0,
            l_trigger: 0,
            r_trigger: 0,
            stick_x: 128,
            stick_y: 128,
            stick2_x: 128,
            stick2_y: 128,
        }
    }
}

/// Dreamcast Maple Bus physical port (`A..D`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MaplePort {
    /// Port A (Player 1).
    A = 0,
    /// Port B (Player 2).
    B = 1,
    /// Port C (Player 3).
    C = 2,
    /// Port D (Player 4).
    D = 3,
}

/// Expansion slot on a Dreamcast controller (`Slot1` or `Slot2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MapleSlot {
    /// Main controller device itself.
    Main = 0,
    /// Expansion slot 1 (typically VMU).
    Slot1 = 1,
    /// Expansion slot 2 (typically Puru Puru / Jump Pack or second VMU).
    Slot2 = 2,
}

/// 48x32 1-bit monochrome VMU LCD bitmap (192 bytes, MSB-first per row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmuLcdFrame {
    /// Raw 48x32 1-bit LCD pixels (`48 * 32 / 8 = 192` bytes).
    pub pixels: [u8; (VMU_LCD_WIDTH * VMU_LCD_HEIGHT) / 8],
    /// Monotonic revision counter incremented whenever the game writes a new LCD frame.
    pub revision: u64,
}

impl Default for VmuLcdFrame {
    fn default() -> Self {
        Self { pixels: [0; (VMU_LCD_WIDTH * VMU_LCD_HEIGHT) / 8], revision: 0 }
    }
}

/// Normalized Puru Puru / Jump Pack rumble intensities for one player.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RumbleState {
    /// Low-frequency (strong) motor intensity (`0.0..=1.0`).
    pub low: f32,
    /// High-frequency (weak) motor intensity (`0.0..=1.0`).
    pub high: f32,
}

/// Single Maple Bus peripheral device handling Maple command frames.
pub trait MapleDevice: Send {
    /// Processes a Maple command (`cmd`) with payload `params` and writes response
    /// words into `reply`, returning the Maple response command byte.
    fn handle_command(&mut self, cmd: u8, params: &[u32], reply: &mut Vec<u32>) -> u8;
}

/// Maple Bus host interface exposed to `dc-core` and `dc-holly`.
pub trait MapleBusInterface {
    /// Executes a Maple DMA frame list stored in main RAM starting at `mdstar`.
    fn process_dma(&mut self, mdstar: u32, ram: &mut [u8], irqs: &mut dyn IrqController);
    /// Updates controller state for `port`.
    fn set_controller(&mut self, port: MaplePort, input: ControllerInput);
    /// Returns the current rumble intensity for `port`.
    fn rumble(&self, port: MaplePort) -> RumbleState;
    /// Returns the latest 48x32 VMU LCD bitmap for `port` (if a VMU is present).
    fn vmu_lcd(&self, port: MaplePort) -> Option<&VmuLcdFrame>;
    /// Returns a read-only view of a port's 128 KiB VMU flash image (for persistence).
    fn vmu_flash(&self, port: MaplePort) -> Option<&[u8]>;
    /// Loads a 128 KiB VMU flash image into `port` (outside savestates).
    fn load_vmu_flash(&mut self, port: MaplePort, data: &[u8]);
}

/// Supported Dreamcast media container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscFormat {
    /// Standard GD-ROM `.gdi` text descriptor with track files.
    Gdi,
    /// DiscJuggler `.cdi` multi-session MIL-CD image.
    Cdi,
    /// Compressed Hunks of Data `.chd` (GD-ROM or CD-ROM).
    Chd,
    /// Cue/bin `.cue` sheet image.
    Cue,
    /// Raw `.iso` data image.
    Iso,
    /// Standalone SH-4 `.elf` homebrew executable.
    Elf,
    /// Standalone SH-4 `.bin` (`1ST_READ.BIN` unscrambled or scrambled) executable.
    Bin,
}

/// Physical disc type reported to GD-ROM `REQ_STAT` / `GET_TOC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscKind {
    /// No disc in drive (tray empty / open).
    None,
    /// Standard audio CD-DA.
    CdDa,
    /// Standard CD-ROM / MIL-CD.
    CdRom,
    /// Sega GD-ROM (single-density + high-density regions).
    GdRom,
}

/// Single track entry in a disc Table of Contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackEntry {
    /// 1-based track number (`1..=99`).
    pub number: u8,
    /// First Frame Address Data (`FAD = LBA + 150`).
    pub start_fad: u32,
    /// End FAD (exclusive).
    pub end_fad: u32,
    /// True for data tracks (`CTRL = 0x04`), false for CD-DA audio (`CTRL = 0x00`).
    pub is_data: bool,
    /// True when the track resides in the GD-ROM high-density area (`FAD >= 45150`).
    pub high_density: bool,
}

/// Canonical Dreamcast title identity parsed from IP.BIN (or SHA-1 for homebrew).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscIdentity {
    /// Canonical emuforge game id (SHA-1 hex over canonical IP.BIN / executable bytes).
    pub id: String,
    /// Game title from IP.BIN (`0x80..0x100`).
    pub title: String,
    /// Product serial number from IP.BIN (`0x40..0x4A`, e.g., `MK-51000`).
    pub product_number: String,
    /// Version string from IP.BIN (`0x4A..0x50`, e.g., `V1.001`).
    pub version: String,
    /// Release date string from IP.BIN (`0x50..0x58`, `YYYYMMDD`).
    pub release_date: String,
    /// Area symbols from IP.BIN (`0x30..0x38`, e.g., `"JUE"`).
    pub area_symbols: String,
    /// Peripherals hex flags from IP.BIN (`0x38..0x40`, bit 0 = WinCE, bit 4 = VGA box).
    pub peripherals: String,
    /// Boot executable filename from IP.BIN (`0x60..0x70`, usually `"1ST_READ.BIN"`).
    pub boot_filename: String,
    /// Media container format.
    pub format: Option<DiscFormat>,
}

impl DiscIdentity {
    /// Returns `Some(true)` if `IP.BIN` peripherals hex flags set bit 4 (VGA box
    /// support), `Some(false)` if peripherals flags are present and clear bit 4,
    /// or `None` when no `IP.BIN` peripherals field is available (e.g. homebrew).
    #[must_use]
    pub fn supports_vga(&self) -> Option<bool> {
        let trimmed = self.peripherals.trim();
        if trimmed.is_empty() {
            return None;
        }
        u32::from_str_radix(trimmed, 16).ok().map(|flags| (flags & 0x10) != 0)
    }
}

/// Read-only sector source backing a Dreamcast optical disc image.
pub trait DiscSource: Send {
    /// Returns the physical disc kind (`GdRom`, `CdRom`, `CdDa`, or `None`).
    fn kind(&self) -> DiscKind;
    /// Returns the ordered tracks in the disc TOC.
    fn tracks(&self) -> &[TrackEntry];
    /// Reads one raw 2352-byte sector at Frame Address Data `fad` (`LBA + 150`).
    fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String>;
    /// Reads one 2048-byte user data sector at Frame Address Data `fad`.
    fn read_sector_data(&mut self, fad: u32, out: &mut [u8; 2048]) -> Result<(), String> {
        let mut raw = [0u8; 2352];
        self.read_sector_raw(fad, &mut raw)?;
        // Mode 1 user data starts at byte 16; Mode 2 Form 1 at byte 24.
        let mode = raw[15];
        let offset = if mode == 2 { 24 } else { 16 };
        out.copy_from_slice(&raw[offset..offset + 2048]);
        Ok(())
    }
}

/// G1 Bus GD-ROM optical drive interface.
pub trait GdromDrive {
    /// Reads a G1 GD-ROM ATA/SPI register (`offset` relative to `0x005F_7000`).
    fn read_reg(&mut self, offset: u32, size: u32, at: Cycle) -> u32;
    /// Writes a G1 GD-ROM ATA/SPI register (`offset` relative to `0x005F_7000`).
    fn write_reg(
        &mut self,
        offset: u32,
        size: u32,
        val: u32,
        at: Cycle,
        irqs: &mut dyn IrqController,
    );
    /// Sets drive speed (`Console` vs `Fast`).
    fn set_speed(&mut self, speed: DiscSpeed);
    /// Advances pending seek / read / CD-DA timers up to SH-4 cycle `now`.
    fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController);
    /// Performs a GD-DMA read chunk into `dst` (for `SB_GD*` transfers).
    fn dma_read_chunk(&mut self, dst: &mut [u8]) -> usize;
    /// Returns the currently loaded disc's canonical identity, if any.
    fn identity(&self) -> Option<&DiscIdentity>;
}

/// Dreamcast BIOS HLE syscall vector identifiers (`0x8C00_00B0..=0x8C00_00E0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BiosSyscall {
    /// System info / ID vector (`0x8C00_00B0`, `R7 = 0..3`).
    SysInfo,
    /// Font ROM access vector (`0x8C00_00B4`: lock, unlock, address).
    FontRom,
    /// FlashROM query/read/write/delete vector (`0x8C00_00B8`).
    FlashRom,
    /// GD-ROM / System reset / Menu vector (`0x8C00_00BC`).
    GdromMisc,
    /// Miscellaneous / reboot vector (`0x8C00_00C0`).
    Misc,
    /// Menu / GD-ROM BIOS vector (`0x8C00_00E0`).
    Menu,
}

/// Built-in HLE BIOS/IPL replacement contract (`dc-bios`).
pub trait BiosInterface {
    /// Returns a read-only view of the clean 2 MiB BIOS ROM image (including
    /// syscall vector stubs and clean-room bitmap font at `0x0010_0000`).
    fn rom(&self) -> &[u8];

    /// Initializes the 128 KiB FlashROM factory and user settings partitions
    /// for the chosen console region, broadcast mode, cable, and language.
    fn init_flash(
        &self,
        flash: &mut [u8],
        region: Region,
        broadcast: Broadcast,
        cable: CableType,
        language: Language,
    );

    /// Identifies whether a virtual `pc` matches a BIOS HLE syscall vector.
    fn match_syscall(&self, pc: u32) -> Option<BiosSyscall>;
}
