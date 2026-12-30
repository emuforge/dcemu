//! Full Sega Dreamcast machine core assembling `forge-sh4`, `dc-holly`,
//! `dc-pvr`, `dc-aica`, `dc-maple`, `dc-gdrom`, and `dc-bios`.
//!
//! `dc-core` never depends on `extras/*` or `ash`/Vulkan directly:
//! - Graphics backends plug in through [`dc_bus::PvrBackend`].
//! - Optional extras plug in through [`dc_bus::ExtraHooks`] (all `None` by
//!   default for zero overhead).
#![forbid(unsafe_code)]

pub mod identify;

use std::path::Path;

use dc_aica::Aica;
use dc_bios::boot::BOOT_INITIAL_VBR;
use dc_bios::{
    BOOT_INITIAL_FPSCR, BOOT_INITIAL_SP, BOOT_INITIAL_SR, Bios, BootResult, CddaCommand,
    SyscallContext, boot_disc, install_hle_ram_vectors, load_elf,
};
use dc_bus::clock::{SH4_CYCLES_PER_NTSC_FRAME, SH4_CYCLES_PER_PAL_FRAME};
use dc_bus::config::{Broadcast, CableType, CpuMode, GpuMode, PowerOn, PvrRenderConfig, Region};
use dc_bus::dma::{DmaDirection, HollyDmaChannel};
use dc_bus::extras::ExtraHooks;
use dc_bus::irq::{IrqController, istnrm};
use dc_bus::map::{
    AICA_RAM_BASE, AICA_RAM_SIZE, AICA_REG_BASE, AICA_REG_END, AICA_RTC_BASE, AICA_RTC_END,
    BIOS_BASE, BIOS_SIZE, FLASH_BASE, FLASH_END, G1_DMA_BASE, G1_DMA_END, G2_DMA_BASE, G2_DMA_END,
    GDROM_BASE, GDROM_END, HOLLY_BASE, HOLLY_END, MAIN_RAM_AREA_END, MAIN_RAM_BASE, MAIN_RAM_SIZE,
    MAPLE_BASE, MAPLE_END, PHYS_MASK, PVR_DMA_BASE, PVR_DMA_END, PVR_PALETTE_BASE, PVR_PALETTE_END,
    PVR_REG_BASE, PVR_REG_END, TA_POLY_FIFO_BASE, TA_POLY_FIFO_END, TA_TEX_BASE, TA_TEX_END,
    TA_YUV_FIFO_BASE, TA_YUV_FIFO_END, VRAM_32_BASE, VRAM_32_END, VRAM_64_BASE, VRAM_64_END,
};
use dc_bus::traits::{
    AicaInterface, BiosInterface, BiosSyscall, ControllerInput, DiscIdentity, DiscSource,
    GdromDrive, MapleBusInterface, MaplePort, PvrBackend, PvrFrame, RumbleState,
};
pub use dc_gdrom::SharedDiscSource;
use dc_gdrom::iso9660::identify_disc;
pub use dc_gdrom::read_opened_bytes;
use dc_gdrom::{ForgeDiscSource, Gdrom, detect_format};
use dc_holly::{Holly, HollyEvent};
use dc_maple::MapleBus;
pub use dc_maple::{KeyboardInput, LightGunInput, MouseInput, PortDeviceKind, mouse_buttons};
use dc_pvr::{
    Pvr, SoftwarePvrBackend, reg_offset, vram_64_to_32_offset, vram_read_u8_32, vram_read_u8_64,
    vram_read_u16_32, vram_read_u16_64, vram_read_u32_32, vram_read_u32_64, vram_write_u8_32,
    vram_write_u8_64, vram_write_u16_32, vram_write_u16_64, vram_write_u32_32, vram_write_u32_64,
};
use forge_sh4::Sh4;
#[cfg(not(target_arch = "wasm32"))]
use forge_sh4_jit::{JitStats, Sh4Jit};
use forge_state::{StateIo, Stateful};

/// Runtime telemetry counters collected by [`Machine`] for headless bring-up
/// and developer diagnostics (`dcemu-dev`).
#[derive(Clone, Debug, Default)]
pub struct MachineTelemetry {
    /// Total 32-byte TA polygon FIFO packets submitted.
    pub ta_packets: u64,
    /// Total 32-byte TA YUV converter packets submitted.
    pub yuv_packets: u64,
    /// Total `STARTRENDER` writes received by PowerVR2.
    pub start_renders: u64,
    /// Total Maple DMA chains executed.
    pub maple_dmas: u64,
    /// Total G1 GD-ROM DMAs executed.
    pub g1_dmas: u64,
    /// Total G2 DMAs executed (AICA / Ext / Dev).
    pub g2_dmas: u64,
    /// Total SH-4 Ch2 -> HOLLY burst DMAs executed.
    pub ch2_dmas: u64,
    /// Total PVR Texture DMAs executed.
    pub pvr_dmas: u64,
    /// Total Sort-DMAs executed.
    pub sort_dmas: u64,
    /// Total SPG VBlank-in boundaries crossed.
    pub vblanks: u64,
    /// Serial console output bytes transmitted via SH-4 SCIF.
    pub scif_output: String,
}

/// Optional bus observer used by `dcemu-dev --features firmware` (`forge-firmware`)
/// to record firmware data reads and hardware I/O port writes during single-step
/// boundary comparison. Never allocated in normal `run_frame` execution.
#[derive(Clone, Debug, Default)]
pub struct BusWatch {
    /// Whether to record data reads from Boot ROM (`0x0000_0000..0x0020_0000`)
    /// and resident BIOS RAM (`0x0C00_0000..0x0C00_8000`).
    pub record_firmware_reads: bool,
    /// Recorded physical addresses of firmware data reads (`0x0000_0000..` for Boot ROM,
    /// `0x0C00_0000..0x0C00_8000` for resident BIOS RAM).
    pub firmware_reads: Vec<u32>,
    /// Whether to record hardware I/O port writes.
    pub record_port_writes: bool,
    /// First `max_port_writes` I/O writes `(phys_addr, value, bytes)`.
    pub port_writes: Vec<(u32, u32, u8)>,
    /// Total hardware I/O port writes seen since recording started.
    pub total_port_writes: usize,
    /// Maximum stored entries in `port_writes`.
    pub max_port_writes: usize,
}

/// Complete Sega Dreamcast hardware machine.
pub struct Machine {
    /// Hitachi SH-4 main processor (`200 MHz`).
    pub cpu: Sh4,
    /// Optional native SH-4 dynamic recompiler (`forge-sh4-jit`), enabled by
    /// default when supported by the host CPU unless `CpuMode::Interpreter` is chosen.
    #[cfg(not(target_arch = "wasm32"))]
    jit: Option<Sh4Jit>,
    /// 16 MiB Main System SDRAM (`0x0C00_0000..=0x0CFF_FFFF`).
    pub ram: Vec<u8>,
    /// HOLLY ASIC (system bus, IRQs, DMA registers, 128 KiB FlashROM).
    pub holly: Holly,
    /// PowerVR2 CLX2 graphics core and pluggable rendering backend.
    pub pvr: Pvr,
    /// Yamaha AICA sound engine, 2 MiB Wave RAM, RTC, and ARM7DI.
    pub aica: Aica,
    /// Maple Bus (controllers, VMUs, Puru Puru rumble).
    pub maple: MapleBus,
    /// G1 Bus GD-ROM optical drive.
    pub gdrom: Gdrom,
    /// Built-in MPL-2.0 HLE BIOS/IPL replacement.
    pub bios: Bios,
    /// Optional local Boot ROM loaded only by `dcemu-dev --features firmware`
    /// for boundary comparison against an owner's own dump (never bundled).
    external_bios: Option<Vec<u8>>,
    /// Standalone `.elf`/`.bin` executable image kept for soft-reset reboots.
    loaded_binary: Option<Vec<u8>>,
    /// Power-on settings snapshot.
    pub power_on: PowerOn,
    /// Resolved broadcast mode (`Ntsc`, `Pal`, or `Pal60`).
    pub broadcast: Broadcast,
    /// Resolved physical video cable wired to SH-4 `PDTRA[9:8]` (`Vga`, `Rgb`, or `Composite`).
    pub cable: CableType,
    /// Zero-cost optional extra plug points (all `None` by default).
    pub extras: ExtraHooks,
    /// Total video frames completed since power-on.
    pub frame_count: u64,
    /// Runtime telemetry counters for bring-up and diagnostics.
    pub telemetry: MachineTelemetry,
    /// Staging buffer for non-Store-Queue 32-bit writes to the TA Polygon FIFO.
    ta_word_buf: [u8; 32],
    /// Number of bytes buffered in `ta_word_buf` (`0..32`).
    ta_word_len: usize,
    /// Scratch buffer for draining CD-DA audio into AICA.
    cdda_scratch: Vec<i16>,
    /// Scratch buffer for HOLLY DMA events per slice.
    holly_events: Vec<HollyEvent>,
    /// Scratch list of `(phys_addr, byte_len)` Main RAM ranges dirtied during a CPU slice.
    dirty_ram_ranges: Vec<(u32, u32)>,
    /// Shadow of SH-4 DMAC channel 2 `SAR2` kept in sync via `on_dmac_trigger`
    /// so `SB_C2DST` transfers execute in strict FIFO order relative to Store Queue bursts.
    dmac2_sar: u32,
    /// Whether one or more CH2 DMAs completed during the active CPU slice.
    dmac2_completed: bool,
    /// Pending CH2 DMA completion IRQs held until `ch2_irq_deliver_at` SH-4 cycles
    /// so Kamui2 finishes post-`SB_C2DST` queue bookkeeping before IRL6 preempts
    /// while queued CH2 chains finish well before subsequent Store Queue TA bursts.
    ch2_irq_nrm: u32,
    /// Pending CH2 DMA error IRQs.
    ch2_irq_err: u32,
    /// Target SH-4 cycle at which `ch2_irq_nrm`/`ch2_irq_err` become visible.
    ch2_irq_deliver_at: u64,
    /// Pending HOLLY Maple DMA completion (`SB_MDST = 0` + `MAPLE_DMA_DONE`)
    /// deferred until `maple_irq_deliver_at` SH-4 cycles so Shinobi's
    /// `mdStartMapleDma` finishes its post-`SB_MDST` epilogue before the ISR fires.
    maple_irq_pending: bool,
    /// Target SH-4 cycle at which the pending Maple DMA completes.
    maple_irq_deliver_at: u64,
    /// Pending HOLLY G2 DMA completions (`0=AICA, 1=Ext1, 2=Ext2, 3=Dev`)
    /// deferred by realistic G2 bus transfer latency (~8 SH-4 cycles/byte,
    /// 4,096-cycle floor) so sound drivers finish post-`SB_ADST` state updates
    /// before `AICA_DMA_DONE` fires.
    g2_irq_pending: [bool; 4],
    /// Target SH-4 cycle at which each pending G2 DMA channel completes.
    g2_irq_deliver_at: [u64; 4],
    /// Byte length to commit via `holly.g2_dma[ch].finish(len)` on completion.
    g2_pending_len: [u32; 4],
}

impl Machine {
    /// Powers on a new Sega Dreamcast machine with the given settings and
    /// pluggable [`PvrBackend`].
    #[must_use]
    pub fn new(power_on: PowerOn, pvr_backend: Box<dyn PvrBackend>) -> Self {
        let broadcast = match (power_on.broadcast, power_on.region) {
            (Broadcast::Auto, Region::Europe) => Broadcast::Pal,
            (Broadcast::Auto, _) => Broadcast::Ntsc,
            (explicit, _) => explicit,
        };
        let cable = match power_on.cable {
            CableType::Auto => {
                if broadcast == Broadcast::Pal {
                    CableType::Composite
                } else {
                    CableType::Vga
                }
            }
            explicit => explicit,
        };
        #[cfg(not(target_arch = "wasm32"))]
        let jit = match power_on.cpu {
            CpuMode::Interpreter => None,
            CpuMode::Automatic | CpuMode::Jit => {
                if forge_sh4_jit::is_available() {
                    match Sh4Jit::new() {
                        Ok(j) => Some(j),
                        Err(err) => {
                            log::warn!("SH-4 JIT unavailable ({err}), using interpreter");
                            None
                        }
                    }
                } else {
                    None
                }
            }
        };
        let mut machine = Self {
            cpu: Sh4::new(),
            #[cfg(not(target_arch = "wasm32"))]
            jit,
            ram: vec![0; MAIN_RAM_SIZE],
            holly: Holly::new(),
            pvr: Pvr::new(pvr_backend),
            aica: Aica::new(),
            maple: MapleBus::new(power_on.port_a_vmu, power_on.port_b_vmu, power_on.rumble_pack),
            gdrom: Gdrom::new(),
            bios: Bios::new(),
            external_bios: None,
            loaded_binary: None,
            power_on,
            broadcast,
            cable,
            extras: ExtraHooks::default(),
            frame_count: 0,
            telemetry: MachineTelemetry::default(),
            ta_word_buf: [0; 32],
            ta_word_len: 0,
            cdda_scratch: Vec::with_capacity(2048),
            holly_events: Vec::with_capacity(8),
            dirty_ram_ranges: Vec::with_capacity(16),
            dmac2_sar: 0,
            dmac2_completed: false,
            ch2_irq_nrm: 0,
            ch2_irq_err: 0,
            ch2_irq_deliver_at: 0,
            maple_irq_pending: false,
            maple_irq_deliver_at: 0,
            g2_irq_pending: [false; 4],
            g2_irq_deliver_at: [0; 4],
            g2_pending_len: [0; 4],
        };
        machine.pvr.backend.set_config(power_on.render);
        machine.gdrom.set_speed(power_on.disc_speed);
        machine.reset();
        machine
    }

    /// Returns the active SH-4 execution engine name (`"JIT"` or `"Interpreter"`).
    #[inline]
    #[must_use]
    pub fn cpu_backend_name(&self) -> &'static str {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.jit.is_some() { "JIT" } else { "Interpreter" }
        }
        #[cfg(target_arch = "wasm32")]
        {
            "Interpreter"
        }
    }

    /// Returns the active PowerVR2 renderer name (`"Vulkan"`, `"WebGPU/WebGL2"`, or `"Software"`).
    #[inline]
    #[must_use]
    pub fn gpu_backend_name(&self) -> &'static str {
        self.pvr.backend.name()
    }

    /// Returns runtime SH-4 JIT statistics when the native recompiler is active.
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn jit_stats(&self) -> Option<JitStats> {
        self.jit.as_ref().map(Sh4Jit::stats)
    }

    /// Invalidates interpreter block cache and any compiled JIT blocks overlapping
    /// physical Main RAM range `[phys, phys + len)`.
    pub fn invalidate_ram_range(&mut self, phys: u32, len: u32) {
        if len == 0 {
            return;
        }
        let p = phys & PHYS_MASK;
        let off = p.wrapping_sub(MAIN_RAM_BASE);
        if off < MAIN_RAM_SIZE as u32 {
            self.cpu.invalidate_code_range(MAIN_RAM_BASE, MAIN_RAM_SIZE as u32, p, len);
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(jit) = self.jit.as_mut() {
                jit.invalidate_range(p, len);
            }
        }
    }

    /// Invalidates all cached SH-4 interpreter and JIT blocks.
    pub fn invalidate_all_code(&mut self) {
        self.cpu.drop_code();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
    }

    /// Creates a new machine using the exact 1x software reference PowerVR2 renderer.
    #[must_use]
    pub fn new_software(power_on: PowerOn) -> Self {
        Self::new(power_on, Box::new(SoftwarePvrBackend::new()))
    }

    /// Loads an owner's local 2 MiB Boot ROM for developer boundary comparison
    /// (`dcemu-dev --features firmware` only). Passing `None` restores built-in HLE BIOS.
    ///
    /// # Errors
    /// Returns an error if the provided dump is not exactly 2 MiB.
    pub fn set_external_bios(&mut self, rom: Option<Vec<u8>>) -> Result<(), String> {
        if let Some(ref bytes) = rom
            && bytes.len() != BIOS_SIZE
        {
            return Err(format!("expected {BIOS_SIZE}-byte Boot ROM, got {} bytes", bytes.len()));
        }
        self.external_bios = rom;
        Ok(())
    }

    /// Returns the loaded local Boot ROM bytes when developer boundary watch is active.
    #[must_use]
    pub fn external_bios(&self) -> Option<&[u8]> {
        self.external_bios.as_deref()
    }

    /// Clones this machine into an Interpreter + Software PVR instance sharing `disc`.
    /// Used by `dcemu-dev --features firmware` (`forge_firmware::Watched`).
    #[must_use]
    pub fn clone_software_with_disc(&self, disc: Option<Box<dyn DiscSource>>) -> Self {
        let mut power_on = self.power_on;
        power_on.cpu = CpuMode::Interpreter;
        power_on.gpu = GpuMode::Software;
        Self {
            cpu: self.cpu.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            jit: None,
            ram: self.ram.clone(),
            holly: self.holly.clone(),
            pvr: self.pvr.clone_software(),
            aica: self.aica.clone(),
            maple: self.maple.clone(),
            gdrom: self.gdrom.clone_with_disc(disc),
            bios: self.bios.clone(),
            external_bios: self.external_bios.clone(),
            loaded_binary: self.loaded_binary.clone(),
            power_on,
            broadcast: self.broadcast,
            cable: self.cable,
            extras: ExtraHooks::default(),
            frame_count: self.frame_count,
            telemetry: self.telemetry.clone(),
            ta_word_buf: self.ta_word_buf,
            ta_word_len: self.ta_word_len,
            cdda_scratch: Vec::with_capacity(2048),
            holly_events: Vec::with_capacity(8),
            dirty_ram_ranges: Vec::with_capacity(16),
            dmac2_sar: self.dmac2_sar,
            dmac2_completed: self.dmac2_completed,
            ch2_irq_nrm: self.ch2_irq_nrm,
            ch2_irq_err: self.ch2_irq_err,
            ch2_irq_deliver_at: self.ch2_irq_deliver_at,
            maple_irq_pending: self.maple_irq_pending,
            maple_irq_deliver_at: self.maple_irq_deliver_at,
            g2_irq_pending: self.g2_irq_pending,
            g2_irq_deliver_at: self.g2_irq_deliver_at,
            g2_pending_len: self.g2_pending_len,
        }
    }

    /// Resolves `Region::Auto` from the mounted disc's `IP.BIN` area symbols
    /// (`U` -> USA, `J` -> Japan, `E` -> Europe) so region-locked bootstraps
    /// (such as JP/EU Windows CE `IP.BIN` Bootstrap 1) and Katana games see a
    /// matching console region in FlashROM Partition 0 and `0x8C00_0070`.
    fn effective_region(&self) -> Region {
        if self.power_on.region != Region::Auto {
            return self.power_on.region;
        }
        if let Some(id) = self.gdrom.identity() {
            let areas = id.area_symbols.to_ascii_uppercase();
            if areas.contains('U') {
                return Region::Usa;
            }
            if areas.contains('J') {
                return Region::Japan;
            }
            if areas.contains('E') {
                return Region::Europe;
            }
        }
        Region::Usa
    }

    /// Resolves `CableType::Auto` from the active broadcast mode and the mounted
    /// disc's `IP.BIN` peripherals flags (bit 4 = VGA box support): PAL (`50 Hz`)
    /// and non-VGA discs select `CableType::Composite` (`PDTRA[9:8] = 0b11`), while
    /// NTSC/PAL60 VGA-capable discs (and homebrew without `IP.BIN` flags) select
    /// `CableType::Vga` (`PDTRA[9:8] = 0b00`).
    fn effective_cable(&self) -> CableType {
        match self.power_on.cable {
            CableType::Auto => {
                if self.broadcast == Broadcast::Pal {
                    return CableType::Composite;
                }
                if self.gdrom.identity().and_then(DiscIdentity::supports_vga) == Some(false) {
                    return CableType::Composite;
                }
                CableType::Vga
            }
            explicit => explicit,
        }
    }

    /// Resets the Dreamcast console to power-on state while preserving persistent
    /// VMU flash images and mounted media.
    pub fn reset(&mut self) {
        self.cpu.reset();
        self.ram.fill(0);
        self.holly.reset();
        let region = self.effective_region();
        self.broadcast = match self.power_on.broadcast {
            Broadcast::Auto => match region {
                Region::Europe => Broadcast::Pal,
                Region::Auto | Region::Japan | Region::Usa => Broadcast::Ntsc,
            },
            explicit => explicit,
        };
        self.cable = self.effective_cable();
        self.bios.init_flash(
            &mut self.holly.flash,
            region,
            self.broadcast,
            self.cable,
            self.power_on.language,
        );
        self.pvr.reset();
        self.aica.reset();
        self.maple.reset();
        self.gdrom.reset();
        self.bios.reset();
        // Wire Dreamcast video cable type onto SH-4 BSC PDTRA[9:8] external inputs,
        // and couple Port A pins 0 and 1 per Dreamcast motherboard wiring.
        // For HLE boot, initialize PCTRA to the post-BIOS non-zero configuration
        // (pins 9:8 as external inputs with pull-ups disabled) so WinCE ddi.dll's
        // PCTRA != 0 check proceeds to read PDTRA[9:8] instead of defaulting to VGA.
        self.cpu.onchip.pctra = if self.external_bios.is_none() { 0x000A_0000 } else { 0 };
        self.cpu.onchip.pdtra_ext_mask = 0x0300;
        self.cpu.onchip.pdtra_ext_val = self.cable.pdtra_bits() << 8;
        self.cpu.onchip.pdtra_coupled_01 = true;
        self.cpu.onchip.pdtra = self.cpu.onchip.pdtra_ext_val;
        self.frame_count = 0;
        self.telemetry = MachineTelemetry::default();
        self.ta_word_len = 0;
        self.cdda_scratch.clear();
        self.holly_events.clear();
        self.dirty_ram_ranges.clear();
        self.dmac2_sar = 0;
        self.dmac2_completed = false;
        self.ch2_irq_nrm = 0;
        self.ch2_irq_err = 0;
        self.ch2_irq_deliver_at = 0;
        self.maple_irq_pending = false;
        self.maple_irq_deliver_at = 0;
        self.g2_irq_pending = [false; 4];
        self.g2_irq_deliver_at = [0; 4];
        self.g2_pending_len = [0; 4];

        if self.external_bios.is_none() {
            // Dreamcast Boot ROM initializes DMAOR = 0x8201 (DDT=1, PR=10, DME=1)
            // before launching 1ST_READ.BIN; KOS pvr_dma_transfer requires
            // (DMAOR & 0x8007) == 0x8001.
            self.cpu.onchip.dmaor = 0x8201;
            // Copy PDTRA[9:8] cable bits into AICA 0x0070_2C00[9:8] (VREG),
            // matching Dreamcast Boot ROM / IP.BIN initialization.
            self.aica.set_vreg(self.cable.pdtra_bits());
            install_hle_ram_vectors(&mut self.ram, &self.holly.flash);
            self.init_hle_video_defaults();
        }
        self.invalidate_all_code();
    }

    /// Initializes PowerVR2 SPG and display registers to the standard BIOS
    /// post-IPL defaults so direct-booted games receive VBlank interrupts and
    /// have a valid 640x480 framebuffer immediately.
    fn init_hle_video_defaults(&mut self) {
        let mut dummy_irq = dc_holly::HollyIrq::default();
        let is_pal = self.broadcast == Broadcast::Pal;
        let vcount: u32 = if is_pal { 624 } else { 524 };
        let hcount: u32 = 857;
        // SPG_LOAD: [25:16] vcount, [9:0] hcount
        self.pvr.write_reg(reg_offset::SPG_LOAD, (vcount << 16) | hcount, &mut dummy_irq);
        // SPG_VBLANK_INT: [25:16] vblank_out (21), [9:0] vblank_in (501 / 480)
        self.pvr.write_reg(reg_offset::SPG_VBLANK_INT, (21 << 16) | 480, &mut dummy_irq);
        // SPG_VBLANK: [25:16] vbend (40), [9:0] vbstart (516)
        self.pvr.write_reg(reg_offset::SPG_VBLANK, (40 << 16) | 516, &mut dummy_irq);
        // SPG_HBLANK: [25:16] hbend (166), [9:0] hbstart (845)
        self.pvr.write_reg(reg_offset::SPG_HBLANK, (166 << 16) | 845, &mut dummy_irq);
        // SPG_CONTROL: sync enable
        self.pvr.write_reg(reg_offset::SPG_CONTROL, 0x0000_0100, &mut dummy_irq);
        // FB_R_SOF1/2 + FB_R_CTRL + FB_R_SIZE: match the post-IPL / Sega license
        // screen display configuration (640x480 RGB0888 at VRAM 0x0020_0000) so
        // FB-direct titles that blit straight into 0xA520_0000 without rewriting
        // display registers (e.g. Action Replay CDX, DC-UA) scan out cleanly.
        self.pvr.write_reg(reg_offset::FB_R_SOF1, 0x0020_0000, &mut dummy_irq);
        self.pvr.write_reg(reg_offset::FB_R_SOF2, 0x0020_0000, &mut dummy_irq);
        // FB_R_CTRL: bit 0 = fb_enable (1), bits 3:2 = fb_depth (3 = Rgb0888)
        self.pvr.write_reg(reg_offset::FB_R_CTRL, 0x0000_000D, &mut dummy_irq);
        // FB_R_SIZE: 640x480 RGB0888 -> x_size = (640*4/4)-1 = 639, y_size = 479, modulus = 1
        let fb_r_size = (1u32 << 20) | (479u32 << 10) | 639u32;
        self.pvr.write_reg(reg_offset::FB_R_SIZE, fb_r_size, &mut dummy_irq);
        // FB_W_CTRL: RGB565 (1)
        self.pvr.write_reg(reg_offset::FB_W_CTRL, 0x0000_0001, &mut dummy_irq);
        // FB_W_LINESTRIDE: 640*2 / 8 = 160
        self.pvr.write_reg(reg_offset::FB_W_LINESTRIDE, 160, &mut dummy_irq);
        // FB_X_CLIP / FB_Y_CLIP: 0..639, 0..479
        self.pvr.write_reg(reg_offset::FB_X_CLIP, 639 << 16, &mut dummy_irq);
        self.pvr.write_reg(reg_offset::FB_Y_CLIP, 479 << 16, &mut dummy_irq);
    }

    /// Initializes SH-4 `TMU0` to standard post-`IP.BIN` Shinobi defaults
    /// (`Pphi / 64` free-running countdown started on channel 0) so direct-booted
    /// non-WinCE HLE games that skip `IP.BIN` can call `syTmrGetCount()` before
    /// `sbInitSystem()` / `syTmrInit()`.
    fn init_hle_tmu0_defaults(&mut self) {
        self.cpu.onchip.tmu_tocr = 0;
        self.cpu.onchip.tmu[0].tcor = 0xFFFF_FFFF;
        self.cpu.onchip.tmu[0].tcnt = 0xFFFF_FFFF;
        self.cpu.onchip.tmu[0].tcr = 0x0002;
        self.cpu.onchip.tmu[0].cycle_accum = 0;
        self.cpu.onchip.tmu_tstr = 0x01;
        self.cpu.onchip.sync_tmu(self.cpu.cycles);
    }

    fn apply_boot_result(&mut self, boot: &BootResult) {
        self.cpu.pc = boot.pc;
        self.cpu.r[15] = boot.sp;
        self.cpu.set_sr(boot.sr);
        self.cpu.set_fpscr(boot.fpscr);
        self.cpu.vbr = boot.vbr;
        if self.external_bios.is_none() {
            if let Some(end_addr) = boot.g1_dma_end_addr {
                self.holly.sb_gdstard = end_addr;
                self.holly.sb_gdlend = boot.binary_len as u32;
            }
            if !boot.is_wince {
                self.init_hle_tmu0_defaults();
            }
            if boot.identity.is_some() {
                let prod_off = dc_bios::boot::IP_BIN_RAM_OFFSET + 0x40;
                dc_bios::flash_init::seed_playlog_entry(
                    &mut self.holly.flash,
                    &self.ram[prod_off..prod_off + 10],
                );
            }
        }
        self.invalidate_all_code();
    }

    /// Resets the Dreamcast console and re-boots the currently mounted disc or
    /// standalone executable (or cold-boots into an external Boot ROM if loaded).
    ///
    /// Unlike [`Self::reset`], which only clears hardware state back to raw power-on
    /// (`PC = 0xA000_0000`, zeroed RAM), `reboot` restores the loaded game's boot
    /// handoff so menu soft-resets and in-game reset syscalls restart the game
    /// cleanly instead of stalling on a black screen.
    ///
    /// # Errors
    /// Returns an error if the mounted disc or stored executable fails to re-boot.
    pub fn reboot(&mut self) -> Result<(), String> {
        self.reset();
        if self.external_bios.is_some() {
            return Ok(());
        }
        if self.gdrom.disc_mut().is_some() {
            let boot = {
                let disc = self
                    .gdrom
                    .disc_mut()
                    .ok_or_else(|| "mounted disc source unexpectedly missing".to_owned())?;
                boot_disc(disc, &mut self.ram)?
            };
            install_hle_ram_vectors(&mut self.ram, &self.holly.flash);
            self.apply_boot_result(&boot);
        } else if let Some(bytes) = self.loaded_binary.clone() {
            self.boot_binary_bytes(&bytes)?;
        }
        Ok(())
    }

    fn boot_binary_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        const LOAD_OFFSET: usize = 0x0001_0000;
        if bytes.is_empty() {
            return Err("executable is empty".into());
        }
        if bytes.len() >= 4 && &bytes[0..4] == b"\x7FELF" {
            let boot = load_elf(bytes, &mut self.ram)?;
            install_hle_ram_vectors(&mut self.ram, &self.holly.flash);
            self.apply_boot_result(&boot);
        } else {
            if LOAD_OFFSET + bytes.len() > MAIN_RAM_SIZE {
                return Err("executable exceeds 16 MiB Dreamcast Main RAM".into());
            }
            self.ram[LOAD_OFFSET..LOAD_OFFSET + bytes.len()].copy_from_slice(bytes);
            install_hle_ram_vectors(&mut self.ram, &self.holly.flash);
            self.cpu.pc = 0x8C01_0000;
            self.cpu.r[15] = BOOT_INITIAL_SP;
            self.cpu.set_sr(BOOT_INITIAL_SR);
            self.cpu.set_fpscr(BOOT_INITIAL_FPSCR);
            self.cpu.vbr = BOOT_INITIAL_VBR;
            if self.external_bios.is_none() {
                self.init_hle_tmu0_defaults();
            }
            self.invalidate_all_code();
        }
        Ok(())
    }

    /// Mounts a pre-opened [`DiscSource`] (such as [`SharedDiscSource`]) and boots it.
    ///
    /// # Errors
    /// Returns an error if the disc cannot be booted via HLE BIOS.
    pub fn load_disc_source(
        &mut self,
        disc: Box<dyn DiscSource>,
        id: DiscIdentity,
    ) -> Result<(), String> {
        self.loaded_binary = None;
        self.gdrom.mount(disc, id);
        self.reboot()
    }

    /// Mounts a Dreamcast disc image (`.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`,
    /// `.zip`) from `path` strictly read-only and boots it via the built-in HLE
    /// BIOS (or cold-boots into an external BIOS if loaded via `dcemu-dev`).
    ///
    /// # Errors
    /// Returns an error if the disc cannot be opened or booted.
    pub fn load_disc_path(&mut self, path: &Path) -> Result<DiscIdentity, String> {
        let id = self.gdrom.mount_path(path)?;
        self.loaded_binary = None;
        self.reboot()?;
        Ok(id)
    }

    /// Mounts a Dreamcast disc image through `forge_disc::opened` (local path,
    /// Android SAF grant, or `emuserver` / `provide_sources` virtual stream)
    /// strictly read-only and boots it via the built-in HLE BIOS.
    ///
    /// # Errors
    /// Returns an error if the disc cannot be opened or booted.
    pub fn load_disc_opened(&mut self, path: &Path) -> Result<DiscIdentity, String> {
        let id = self.gdrom.mount_opened(path)?;
        self.loaded_binary = None;
        self.reboot()?;
        Ok(id)
    }

    /// Simulates opening the GD-ROM lid for 2 seconds of console time (`400_000_000`
    /// SH-4 cycles) and mounting a replacement disc from `path` via `forge_disc::opened`
    /// (multi-disc swap supporting local paths, Android SAF, and virtual streams).
    ///
    /// # Errors
    /// Returns an error if the replacement disc cannot be opened or identified.
    pub fn swap_disc_path(&mut self, path: &Path) -> Result<DiscIdentity, String> {
        const LID_OPEN_CYCLES: u64 = 400_000_000;
        let mut source = ForgeDiscSource::open_opened(path)?;
        let format = detect_format(path);
        let id = identify_disc(&mut source, format)?;
        self.gdrom.swap_disc(Box::new(source), id.clone(), LID_OPEN_CYCLES);
        Ok(id)
    }

    /// Loads a standalone executable (`.elf` or raw `.bin`) into Main RAM and
    /// initializes SH-4 state for immediate execution.
    ///
    /// # Errors
    /// Returns an error if `bytes` is empty, invalid ELF, or exceeds Main RAM.
    pub fn load_binary(&mut self, bytes: &[u8], identity: DiscIdentity) -> Result<(), String> {
        if bytes.is_empty() {
            return Err("executable is empty".into());
        }
        self.reset();
        self.boot_binary_bytes(bytes)?;
        self.loaded_binary = Some(bytes.to_vec());
        self.gdrom.set_identity(identity);
        Ok(())
    }

    /// Updates live PowerVR2 rendering settings without resetting the machine.
    pub fn set_render_config(&mut self, config: PvrRenderConfig) {
        self.power_on.render = config;
        self.pvr.backend.set_config(config);
    }

    /// Returns the active display refresh rate in Hz.
    #[must_use]
    pub const fn frame_rate(&self) -> f64 {
        match self.broadcast {
            Broadcast::Pal => 50.0,
            Broadcast::Auto | Broadcast::Ntsc | Broadcast::Pal60 => 60_000.0 / 1001.0,
        }
    }

    /// Returns the preferred display aspect ratio if a widescreen extra is active.
    #[must_use]
    pub fn preferred_aspect(&self) -> Option<f64> {
        self.extras.widescreen.as_ref().filter(|w| w.enabled()).and_then(|w| w.preferred_aspect())
    }

    /// Updates controller state for Maple port `port`.
    pub fn set_controller(&mut self, port: MaplePort, input: ControllerInput) {
        self.maple.set_controller(port, input);
    }

    /// Sets the attached Maple main peripheral kind on `port`.
    pub fn set_device_kind(&mut self, port: MaplePort, kind: PortDeviceKind) {
        self.maple.set_device_kind(port, kind);
    }

    /// Updates Dreamcast Light Gun aim and trigger/reload state on `port`.
    pub fn set_lightgun(&mut self, port: MaplePort, gun: LightGunInput) {
        self.maple.set_lightgun(port, gun);
    }

    /// Updates Dreamcast Keyboard state on `port`.
    pub fn set_keyboard(&mut self, port: MaplePort, keyboard: KeyboardInput) {
        self.maple.set_keyboard(port, keyboard);
    }

    /// Updates Dreamcast Mouse buttons and accumulates relative motion deltas on `port`.
    pub fn push_mouse_input(&mut self, port: MaplePort, buttons: u8, dx: i16, dy: i16, dz: i16) {
        self.maple.push_mouse_input(port, buttons, dx, dy, dz);
    }

    /// Latches the aimed beam coordinates for Light Gun port `port_idx` into
    /// PowerVR2 `SPG_TRIGGER_POS` (`0x005F_80C4`) and raises `HBLANK_IN` when
    /// `SPG_HBLANK_INT` is configured for external trigger mode.
    fn latch_lightgun_spg(&mut self, port_idx: usize) {
        latch_lightgun_spg_with(&mut self.pvr, &self.maple, &mut self.holly.irq, port_idx);
    }

    /// Returns Puru Puru rumble intensity for Maple port `port`.
    #[must_use]
    pub fn rumble(&self, port: MaplePort) -> RumbleState {
        self.maple.rumble(port)
    }

    /// Executes any queued HOLLY DMA / soft-reset events after a CPU slice.
    fn service_holly_events(&mut self) {
        if self.dmac2_completed {
            self.cpu.onchip.dmac[2].sar = self.dmac2_sar;
            self.cpu.onchip.dmac[2].dmatcr = 0;
            self.cpu.onchip.dmac[2].chcr |= 2; // TE (Transfer End)
            self.dmac2_completed = false;
        }
        if (self.ch2_irq_nrm | self.ch2_irq_err) != 0 && self.cpu.cycles >= self.ch2_irq_deliver_at
        {
            if self.ch2_irq_nrm != 0 {
                self.holly.irq.raise_normal(self.ch2_irq_nrm);
                self.ch2_irq_nrm = 0;
            }
            if self.ch2_irq_err != 0 {
                self.holly.irq.raise_error(self.ch2_irq_err);
                self.ch2_irq_err = 0;
            }
            self.ch2_irq_deliver_at = 0;
        }
        if self.maple_irq_pending && self.cpu.cycles >= self.maple_irq_deliver_at {
            self.holly.sb_mdst = 0;
            self.holly.irq.raise_normal(istnrm::MAPLE_DMA_DONE);
            self.maple_irq_pending = false;
            self.maple_irq_deliver_at = 0;
        }
        for ch in 0..4 {
            if self.g2_irq_pending[ch] && self.cpu.cycles >= self.g2_irq_deliver_at[ch] {
                self.holly.g2_dma[ch].finish(self.g2_pending_len[ch]);
                self.holly.irq.raise_normal(g2_irq_bit(ch));
                self.g2_irq_pending[ch] = false;
                self.g2_irq_deliver_at[ch] = 0;
                self.g2_pending_len[ch] = 0;
            }
        }

        self.holly_events.clear();
        self.holly.drain_events(&mut self.holly_events);
        if self.holly_events.is_empty() {
            return;
        }
        let mut events = std::mem::take(&mut self.holly_events);
        let mut need_soft_reset = false;

        for ev in events.drain(..) {
            match ev {
                HollyEvent::Ch2Dma { dst, len } => {
                    self.execute_ch2_dma(dst, len);
                }
                HollyEvent::SortDma => {
                    let count = self.holly.sort_dma.execute(&self.ram, |pkt| {
                        self.pvr.submit_ta_packet(pkt, &mut self.holly.irq);
                        self.telemetry.ta_packets += 1;
                    });
                    let _ = count;
                    self.holly.irq.raise_normal(istnrm::SORT_DMA_DONE);
                    self.telemetry.sort_dmas += 1;
                }
                HollyEvent::MapleDma { mdstar } => {
                    self.invalidate_maple_recv_buffers(mdstar);
                    self.maple.process_dma(mdstar, &mut self.ram, &mut self.holly.irq);
                    if let Some(port_idx) = self.maple.take_gun_latch() {
                        self.latch_lightgun_spg(port_idx);
                    }
                    self.holly.sb_mdst = 0;
                    self.telemetry.maple_dmas += 1;
                }
                HollyEvent::G1GdromDma(req) => {
                    let ram = &mut self.ram;
                    let pvr = &mut self.pvr;
                    let aica = &mut self.aica;
                    let transferred = self.gdrom.run_g1_dma_with(
                        req.dst,
                        req.len,
                        &mut self.holly.irq,
                        |phys, chunk| {
                            let p = phys & PHYS_MASK;
                            if (VRAM_64_BASE..=VRAM_64_END).contains(&p) {
                                let off = p - VRAM_64_BASE;
                                dc_pvr::vram_write_bytes_64(&mut pvr.vram, off, chunk);
                                pvr.dirty.mark_dirty_64(off, chunk.len() as u32);
                                let low = ((off & dc_pvr::VRAM_MASK) >> 1) & 0x003F_FFFC;
                                let half = ((chunk.len() as u32) >> 1).saturating_add(4);
                                if low.saturating_add(half) > 0x0040_0000 {
                                    pvr.backend.on_vram_write(0, dc_bus::map::VRAM_SIZE as u32);
                                } else {
                                    pvr.backend.on_vram_write(low, half);
                                    pvr.backend.on_vram_write(0x0040_0000 | low, half);
                                }
                            } else if (VRAM_32_BASE..=VRAM_32_END).contains(&p) {
                                let off = p - VRAM_32_BASE;
                                dc_pvr::vram_write_bytes_32(&mut pvr.vram, off, chunk);
                                pvr.dirty.mark_dirty_32(off, chunk.len() as u32);
                                pvr.backend.on_vram_write(off, chunk.len() as u32);
                            } else if (AICA_RAM_BASE..AICA_RAM_BASE + AICA_RAM_SIZE as u32)
                                .contains(&p)
                            {
                                let aica_ram = aica.wave_ram_mut();
                                let aica_mask = aica_ram.len().saturating_sub(1);
                                let base = (p - AICA_RAM_BASE) as usize;
                                for (i, &b) in chunk.iter().enumerate() {
                                    aica_ram[(base + i) & aica_mask] = b;
                                }
                            } else {
                                let ram_mask = ram.len().saturating_sub(1);
                                let mut dst_off = (p as usize) & ram_mask;
                                for &b in chunk {
                                    ram[dst_off & ram_mask] = b;
                                    dst_off = dst_off.wrapping_add(1);
                                }
                            }
                        },
                    );
                    self.holly.finish_g1_dma(transferred);
                    self.telemetry.g1_dmas += 1;
                    self.invalidate_ram_range(req.dst, transferred);
                }
                HollyEvent::G2Dma(req) => {
                    let ch = match req.channel {
                        HollyDmaChannel::G2Aica => 0,
                        HollyDmaChannel::G2Ext1 => 1,
                        HollyDmaChannel::G2Ext2 => 2,
                        _ => 3,
                    };
                    let len = req.len as usize;
                    let ram_mask = MAIN_RAM_SIZE - 1;
                    let aica_mask = AICA_RAM_SIZE - 1;
                    match req.dir {
                        DmaDirection::RamToDevice => {
                            let dst_p = req.dst & PHYS_MASK;
                            if (AICA_RAM_BASE..AICA_RAM_BASE + 0x0080_0000).contains(&dst_p) {
                                let aica_ram = self.aica.wave_ram_mut();
                                for i in 0..len {
                                    let s = (req.src as usize + i) & ram_mask;
                                    let d = ((dst_p - AICA_RAM_BASE) as usize + i) & aica_mask;
                                    aica_ram[d] = self.ram[s];
                                }
                            }
                        }
                        DmaDirection::DeviceToRam => {
                            let src_p = req.src & PHYS_MASK;
                            if (AICA_RAM_BASE..AICA_RAM_BASE + 0x0080_0000).contains(&src_p) {
                                let aica_ram = self.aica.wave_ram();
                                for i in 0..len {
                                    let s = ((src_p - AICA_RAM_BASE) as usize + i) & aica_mask;
                                    let d = (req.dst as usize + i) & ram_mask;
                                    self.ram[d] = aica_ram[s];
                                }
                                self.invalidate_ram_range(req.dst, req.len);
                            }
                        }
                    }
                    self.holly.g2_dma[ch].finish(req.len);
                    let irq_bit = match ch {
                        0 => istnrm::AICA_DMA_DONE,
                        1 => istnrm::EXT1_DMA_DONE,
                        2 => istnrm::EXT2_DMA_DONE,
                        _ => istnrm::DEV_DMA_DONE,
                    };
                    self.holly.irq.raise_normal(irq_bit);
                    self.telemetry.g2_dmas += 1;
                }
                HollyEvent::PvrDma(req) => {
                    let len = req.len as usize;
                    let ram_mask = MAIN_RAM_SIZE - 1;
                    match req.dir {
                        DmaDirection::RamToDevice => {
                            let dst_p = req.dst & PHYS_MASK;
                            let mut off = 0usize;
                            while off + 32 <= len {
                                let mut pkt = [0u8; 32];
                                for (j, b) in pkt.iter_mut().enumerate() {
                                    *b = self.ram[(req.src as usize + off + j) & ram_mask];
                                }
                                self.write_area4_or_vram_burst(
                                    dst_p.wrapping_add(off as u32),
                                    &pkt,
                                );
                                off += 32;
                            }
                        }
                        DmaDirection::DeviceToRam => {
                            let src_p = req.src & PHYS_MASK;
                            let is_64 = (VRAM_64_BASE..=VRAM_64_END).contains(&src_p)
                                || (0x0600_0000..=0x06FF_FFFF).contains(&src_p);
                            if is_64 {
                                self.pvr.backend.flush_vram_writeback_if_overlapping_64(
                                    src_p,
                                    req.len,
                                    &mut self.pvr.vram,
                                );
                            } else {
                                self.pvr.backend.flush_vram_writeback_if_overlapping(
                                    src_p & 0x007F_FFFF,
                                    req.len,
                                    &mut self.pvr.vram,
                                );
                            }
                            for i in 0..len {
                                let byte = if is_64 {
                                    vram_read_u8_64(&self.pvr.vram, src_p.wrapping_add(i as u32))
                                } else {
                                    vram_read_u8_32(&self.pvr.vram, src_p.wrapping_add(i as u32))
                                };
                                self.ram[(req.dst as usize + i) & ram_mask] = byte;
                            }
                            self.invalidate_ram_range(req.dst, req.len);
                        }
                    }
                    self.holly.pvr_dma.finish(req.len);
                    self.holly.irq.raise_normal(1 << 11); // PVR_DMA
                    self.telemetry.pvr_dmas += 1;
                }
                HollyEvent::SoftReset => {
                    need_soft_reset = true;
                }
            }
        }

        if need_soft_reset {
            let _ = self.reboot();
        }
        self.holly_events = events;
    }

    /// Walks the Maple DMA descriptor chain at `mdstar` and invalidates any
    /// JIT/interpreter blocks overlapping the destination receive buffers.
    fn invalidate_maple_recv_buffers(&mut self, mdstar: u32) {
        let ram_mask = MAIN_RAM_SIZE - 1;
        let mut cursor = (mdstar as usize) & ram_mask;
        for _ in 0..64 {
            let desc = read_slice_le(&self.ram, cursor, 4);
            let end_of_list = (desc & 0x8000_0000) != 0;
            let pattern = (desc >> 8) & 0x07;
            let extra_words = (desc & 0xFF) as usize;
            if pattern == 0 {
                let recv_addr = read_slice_le(&self.ram, (cursor + 4) & ram_mask, 4) & 0x1FFF_FFE0;
                self.invalidate_ram_range(MAIN_RAM_BASE | (recv_addr & (ram_mask as u32)), 1024);
                cursor = (cursor + (extra_words + 3) * 4) & ram_mask;
            } else {
                cursor = (cursor + 4) & ram_mask;
            }
            if end_of_list {
                break;
            }
        }
    }

    fn execute_ch2_dma(&mut self, dst: u32, len: u32) {
        let src = self.cpu.onchip.dmac[2].sar;
        let byte_len = (len as usize) & !31;
        let ram_mask = MAIN_RAM_SIZE - 1;
        let dst_p = dst & PHYS_MASK;

        let mut off = 0usize;
        while off < byte_len {
            let mut pkt = [0u8; 32];
            for (j, b) in pkt.iter_mut().enumerate() {
                *b = self.ram[(src as usize + off + j) & ram_mask];
            }
            self.write_area4_or_vram_burst(dst_p.wrapping_add(off as u32), &pkt);
            off += 32;
        }

        self.cpu.onchip.dmac[2].sar = src.wrapping_add(byte_len as u32);
        self.cpu.onchip.dmac[2].dmatcr = 0;
        self.cpu.onchip.dmac[2].chcr |= 2; // TE (Transfer End)
        self.holly.sb_c2dst = 0;
        self.holly.irq.raise_normal(istnrm::PVR_CH2_DMA_DONE);
        self.telemetry.ch2_dmas += 1;
    }

    fn write_area4_or_vram_burst(&mut self, phys: u32, pkt: &[u8; 32]) {
        write_area4_or_vram_burst_with(
            &mut self.pvr,
            self.holly.sb_lmmode0,
            self.holly.sb_lmmode1,
            &mut self.holly.irq,
            &mut self.telemetry,
            phys,
            pkt,
        );
    }

    /// Returns the number of SH-4 CPU cycles per video frame for the active broadcast mode.
    #[must_use]
    pub const fn frame_cycles(&self) -> u64 {
        match self.broadcast {
            Broadcast::Pal => SH4_CYCLES_PER_PAL_FRAME,
            Broadcast::Auto | Broadcast::Ntsc | Broadcast::Pal60 => SH4_CYCLES_PER_NTSC_FRAME,
        }
    }

    /// Catches up PowerVR2 SPG, Maple VBlank DMA, GD-ROM, CD-DA, and AICA to
    /// `self.cpu.cycles`.
    pub fn catch_up_peripherals(&mut self) {
        let now = self.cpu.cycles;
        let vblank = self.pvr.step_to(now, &mut self.holly.irq);
        if vblank {
            self.telemetry.vblanks += 1;
            if self.holly.sb_mdtsel == 1 && self.holly.sb_mden == 1 {
                let mdstar = self.holly.sb_mdstar;
                self.invalidate_maple_recv_buffers(mdstar);
                self.maple.process_dma(mdstar, &mut self.ram, &mut self.holly.irq);
                self.holly.irq.raise_normal(istnrm::MAPLE_VBLANK_OVER);
                self.telemetry.maple_dmas += 1;
            }
        }
        self.gdrom.step_to(now, &mut self.holly.irq);
        if self.gdrom.is_cdda_playing() {
            self.cdda_scratch.clear();
            self.gdrom.drain_cdda_audio(&mut self.cdda_scratch);
            self.aica.push_cdda_samples(&self.cdda_scratch);
        }
        self.aica.step_to(now, &mut self.holly.irq);
    }

    /// Executes one SH-4 interpreter instruction (with optional [`BusWatch`]
    /// recording) and services any triggered HOLLY DMA events. Returns `true`
    /// if the step entered an interrupt handler (`VBR + 0x600`).
    pub fn step_instruction(&mut self, watch: Option<&mut BusWatch>) -> bool {
        let irq_vec = self.cpu.vbr.wrapping_add(0x600);
        let prev_pc = self.cpu.pc;
        self.dirty_ram_ranges.clear();
        self.dmac2_sar = self.cpu.onchip.dmac[2].sar;
        let deferred_irq_at = calc_deferred_irq_at(
            self.ch2_irq_nrm,
            self.ch2_irq_err,
            self.ch2_irq_deliver_at,
            self.maple_irq_pending,
            self.maple_irq_deliver_at,
            &self.g2_irq_pending,
            &self.g2_irq_deliver_at,
        );
        {
            let mut bus = SystemBus {
                ram: &mut self.ram,
                holly: &mut self.holly,
                pvr: &mut self.pvr,
                aica: &mut self.aica,
                maple: &mut self.maple,
                gdrom: &mut self.gdrom,
                bios: &mut self.bios,
                extras: &mut self.extras,
                external_bios: self.external_bios.as_deref(),
                telemetry: &mut self.telemetry,
                ta_word_buf: &mut self.ta_word_buf,
                ta_word_len: &mut self.ta_word_len,
                dirty_ram_ranges: &mut self.dirty_ram_ranges,
                dmac2_sar: &mut self.dmac2_sar,
                dmac2_completed: &mut self.dmac2_completed,
                ch2_irq_nrm: &mut self.ch2_irq_nrm,
                ch2_irq_err: &mut self.ch2_irq_err,
                ch2_irq_deliver_at: &mut self.ch2_irq_deliver_at,
                maple_irq_pending: &mut self.maple_irq_pending,
                maple_irq_deliver_at: &mut self.maple_irq_deliver_at,
                g2_irq_pending: &mut self.g2_irq_pending,
                g2_irq_deliver_at: &mut self.g2_irq_deliver_at,
                g2_pending_len: &mut self.g2_pending_len,
                deferred_irq_at,
                watch,
            };
            self.cpu.step(&mut bus);
        }
        if !self.dirty_ram_ranges.is_empty() {
            for &(phys, len) in &self.dirty_ram_ranges {
                self.cpu.invalidate_code_range(MAIN_RAM_BASE, MAIN_RAM_SIZE as u32, phys, len);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(jit) = self.jit.as_mut() {
                    jit.invalidate_range(phys, len);
                }
            }
            self.dirty_ram_ranges.clear();
        }
        self.service_holly_events();
        prev_pc != irq_vec && self.cpu.pc == irq_vec
    }

    /// Runs the Dreamcast hardware for one complete video frame.
    pub fn run_frame(&mut self) {
        let budget = self.frame_cycles();
        let target = self.cpu.cycles.wrapping_add(budget);
        // Step in scanline-sized slices (~6,367 SH-4 cycles per NTSC scanline)
        // so SPG HBlank/VBlank, HOLLY DMAs, AICA, and GD-ROM stay tightly coupled.
        const SLICE: u64 = 4096;
        while self.cpu.cycles < target {
            let next_pvr_irq = self.pvr.next_irq_cycle();
            let pvr_budget = next_pvr_irq.saturating_sub(self.cpu.cycles).max(1);
            let chunk = SLICE.min(target - self.cpu.cycles).min(pvr_budget);
            self.dirty_ram_ranges.clear();
            self.dmac2_sar = self.cpu.onchip.dmac[2].sar;
            let deferred_irq_at = calc_deferred_irq_at(
                self.ch2_irq_nrm,
                self.ch2_irq_err,
                self.ch2_irq_deliver_at,
                self.maple_irq_pending,
                self.maple_irq_deliver_at,
                &self.g2_irq_pending,
                &self.g2_irq_deliver_at,
            );
            {
                let mut bus = SystemBus {
                    ram: &mut self.ram,
                    holly: &mut self.holly,
                    pvr: &mut self.pvr,
                    aica: &mut self.aica,
                    maple: &mut self.maple,
                    gdrom: &mut self.gdrom,
                    bios: &mut self.bios,
                    extras: &mut self.extras,
                    external_bios: self.external_bios.as_deref(),
                    telemetry: &mut self.telemetry,
                    ta_word_buf: &mut self.ta_word_buf,
                    ta_word_len: &mut self.ta_word_len,
                    dirty_ram_ranges: &mut self.dirty_ram_ranges,
                    dmac2_sar: &mut self.dmac2_sar,
                    dmac2_completed: &mut self.dmac2_completed,
                    ch2_irq_nrm: &mut self.ch2_irq_nrm,
                    ch2_irq_err: &mut self.ch2_irq_err,
                    ch2_irq_deliver_at: &mut self.ch2_irq_deliver_at,
                    maple_irq_pending: &mut self.maple_irq_pending,
                    maple_irq_deliver_at: &mut self.maple_irq_deliver_at,
                    g2_irq_pending: &mut self.g2_irq_pending,
                    g2_irq_deliver_at: &mut self.g2_irq_deliver_at,
                    g2_pending_len: &mut self.g2_pending_len,
                    deferred_irq_at,
                    watch: None,
                };
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(jit) = self.jit.as_mut() {
                    let until = self.cpu.cycles.wrapping_add(chunk);
                    jit.run(&mut self.cpu, &mut bus, until);
                } else {
                    self.cpu.run(&mut bus, chunk);
                }
                #[cfg(target_arch = "wasm32")]
                self.cpu.run(&mut bus, chunk);
            }
            if !self.dirty_ram_ranges.is_empty() {
                for &(phys, len) in &self.dirty_ram_ranges {
                    self.cpu.invalidate_code_range(MAIN_RAM_BASE, MAIN_RAM_SIZE as u32, phys, len);
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(jit) = self.jit.as_mut() {
                        jit.invalidate_range(phys, len);
                    }
                }
                self.dirty_ram_ranges.clear();
            }
            self.service_holly_events();
            if self.bios.reboot_requested
                || (self.bios.menu_exit_requested
                    && (self.gdrom.disc_mut().is_some() || self.loaded_binary.is_some()))
            {
                let _ = self.reboot();
                break;
            }
            self.catch_up_peripherals();
        }

        self.maple.tick_frame();
        self.frame_count = self.frame_count.wrapping_add(1);
    }

    /// Captures the latest RGBA8888 display picture, applying the optional VMU
    /// LCD overlay extra only when installed and enabled.
    pub fn capture_frame(&mut self, out: &mut PvrFrame) {
        self.pvr.read_display_rgba(out);
        if let Some(overlay) = self.extras.vmu_overlay.as_mut()
            && overlay.enabled()
        {
            let lcds = self.maple.active_vmu_lcds();
            overlay.composite(out, &lcds);
        }
    }

    /// Drains generated 44.1 kHz stereo PCM audio into `out`.
    pub fn drain_audio(&mut self, out: &mut Vec<i16>) {
        self.aica.drain_audio(out);
    }

    /// Serializes the entire machine state into versioned `forge-state` bytes.
    #[must_use]
    pub fn save_state(&mut self) -> Vec<u8> {
        dc_bus::state::save_bytes(self)
    }

    /// Restores machine state from versioned `forge-state` bytes atomically.
    ///
    /// # Errors
    /// Returns an error string if the state stream is invalid or corrupted.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut check = StateIo::load(bytes.to_vec());
        let mut probe = Self::new_software(self.power_on);
        probe.state(&mut check);
        if let Some(err) = check.failed() {
            return Err(format!("invalid dcemu savestate: {err}"));
        }
        dc_bus::state::load_bytes(self, bytes.to_vec())?;
        self.invalidate_all_code();
        Ok(())
    }
}

impl Stateful for Machine {
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() {
            self.pvr.backend.flush_vram_writeback(&mut self.pvr.vram);
        }
        io.section(*b"DCEM", 6, |io, v| {
            self.cpu.state(io);
            self.ram.state(io);
            self.holly.state(io);
            self.pvr.state(io);
            self.aica.state(io);
            self.maple.state(io);
            self.gdrom.state(io);
            self.bios.state(io);
            self.frame_count.state(io);
            if v >= 2 {
                self.ch2_irq_nrm.state(io);
                self.ch2_irq_err.state(io);
                self.ch2_irq_deliver_at.state(io);
            } else if io.loading() {
                self.ch2_irq_nrm = 0;
                self.ch2_irq_err = 0;
                self.ch2_irq_deliver_at = 0;
            }
            if v >= 3 {
                self.ta_word_buf.state(io);
                let mut ta_len = self.ta_word_len as u32;
                ta_len.state(io);
                if io.loading() {
                    self.ta_word_len = (ta_len as usize).min(self.ta_word_buf.len()) & !3;
                }
                self.dmac2_sar.state(io);
                self.dmac2_completed.state(io);
                let mut bcast = match self.broadcast {
                    Broadcast::Auto => 0u8,
                    Broadcast::Ntsc => 1u8,
                    Broadcast::Pal => 2u8,
                    Broadcast::Pal60 => 3u8,
                };
                bcast.state(io);
                if io.loading() {
                    self.broadcast = match bcast {
                        1 => Broadcast::Ntsc,
                        2 => Broadcast::Pal,
                        3 => Broadcast::Pal60,
                        _ => Broadcast::Auto,
                    };
                }
            } else if io.loading() {
                self.ta_word_buf = [0; 32];
                self.ta_word_len = 0;
                self.dmac2_sar = self.cpu.onchip.dmac[2].sar;
                self.dmac2_completed = false;
            }
            if v >= 4 {
                let mut cable = match self.cable {
                    CableType::Auto | CableType::Vga => 0u8,
                    CableType::Rgb => 1u8,
                    CableType::Composite => 2u8,
                };
                cable.state(io);
                if io.loading() {
                    self.cable = match cable {
                        1 => CableType::Rgb,
                        2 => CableType::Composite,
                        _ => CableType::Vga,
                    };
                    self.cpu.onchip.pdtra_ext_val = self.cable.pdtra_bits() << 8;
                }
            } else if io.loading() {
                self.cable = self.effective_cable();
                self.cpu.onchip.pdtra_ext_val = self.cable.pdtra_bits() << 8;
            }
            if v >= 5 {
                self.maple_irq_pending.state(io);
                self.maple_irq_deliver_at.state(io);
            } else if io.loading() {
                self.maple_irq_pending = false;
                self.maple_irq_deliver_at = 0;
            }
            if v >= 6 {
                for ch in 0..4 {
                    self.g2_irq_pending[ch].state(io);
                    self.g2_irq_deliver_at[ch].state(io);
                    self.g2_pending_len[ch].state(io);
                }
            } else if io.loading() {
                self.g2_irq_pending = [false; 4];
                self.g2_irq_deliver_at = [0; 4];
                self.g2_pending_len = [0; 4];
            }
        });
    }
}

/// Collects normal/error IRQs produced during an in-slice CH2 DMA burst.
#[derive(Default)]
struct Ch2IrqSink {
    normal: u32,
    error: u32,
}

impl IrqController for Ch2IrqSink {
    fn raise_normal(&mut self, bits: u32) {
        self.normal |= bits;
    }

    fn set_external(&mut self, _bits: u32, _asserted: bool) {}

    fn raise_error(&mut self, bits: u32) {
        self.error |= bits;
    }

    fn sh4_irl(&self) -> u8 {
        15
    }
}

fn write_area4_or_vram_burst_with(
    pvr: &mut Pvr,
    lmmode0: u32,
    lmmode1: u32,
    irqs: &mut dyn IrqController,
    telemetry: &mut MachineTelemetry,
    phys: u32,
    pkt: &[u8; 32],
) {
    // Area 4 mirrors bit 25 (0x1200_0000..=0x13FF_FFFF mirrors 0x1000_0000..=0x11FF_FFFF).
    let p = phys & PHYS_MASK;
    if (0x1000_0000..=0x13FF_FFFF).contains(&p) {
        let a4 = p & !0x0200_0000;
        if (TA_POLY_FIFO_BASE..=TA_POLY_FIFO_END).contains(&a4) {
            pvr.submit_ta_packet(pkt, irqs);
            telemetry.ta_packets += 1;
        } else if (TA_YUV_FIFO_BASE..=TA_YUV_FIFO_END).contains(&a4) {
            pvr.submit_yuv_packet(pkt, irqs);
            telemetry.yuv_packets += 1;
        } else if (TA_TEX_BASE..=0x117F_FFFF).contains(&a4) {
            pvr.write_ta_texture_burst(a4 - TA_TEX_BASE, pkt, lmmode0);
        } else if (0x1180_0000..=TA_TEX_END).contains(&a4) {
            pvr.write_ta_texture_burst(a4 - 0x1180_0000, pkt, lmmode1);
        }
        return;
    }
    if (VRAM_64_BASE..=VRAM_64_END).contains(&p) || (0x0600_0000..=0x06FF_FFFF).contains(&p) {
        for (i, chunk) in pkt.as_chunks::<4>().0.iter().enumerate() {
            vram_write_u32_64(
                &mut pvr.vram,
                p.wrapping_add((i as u32) * 4),
                u32::from_le_bytes(*chunk),
            );
        }
        let low = ((p & 0x007F_FFFF) >> 1) & 0x003F_FFFC;
        pvr.dirty.mark_dirty_64(p, 32);
        pvr.backend.on_vram_write(low, 20);
        pvr.backend.on_vram_write(0x0040_0000 | low, 20);
    } else if (VRAM_32_BASE..=VRAM_32_END).contains(&p) || (0x0700_0000..=0x07FF_FFFF).contains(&p)
    {
        for (i, chunk) in pkt.as_chunks::<4>().0.iter().enumerate() {
            vram_write_u32_32(
                &mut pvr.vram,
                p.wrapping_add((i as u32) * 4),
                u32::from_le_bytes(*chunk),
            );
        }
        let off32 = p & 0x007F_FFFF;
        pvr.dirty.mark_dirty_32(off32, 32);
        pvr.backend.on_vram_write(off32, 32);
    }
}

/// Disjoint borrow view implementing [`forge_sh4::Bus`] over all Dreamcast
/// memory regions and hardware registers.
struct SystemBus<'a> {
    ram: &'a mut [u8],
    holly: &'a mut Holly,
    pvr: &'a mut Pvr,
    aica: &'a mut Aica,
    maple: &'a mut MapleBus,
    gdrom: &'a mut Gdrom,
    bios: &'a mut Bios,
    extras: &'a mut ExtraHooks,
    external_bios: Option<&'a [u8]>,
    telemetry: &'a mut MachineTelemetry,
    ta_word_buf: &'a mut [u8; 32],
    ta_word_len: &'a mut usize,
    dirty_ram_ranges: &'a mut Vec<(u32, u32)>,
    dmac2_sar: &'a mut u32,
    dmac2_completed: &'a mut bool,
    ch2_irq_nrm: &'a mut u32,
    ch2_irq_err: &'a mut u32,
    ch2_irq_deliver_at: &'a mut u64,
    maple_irq_pending: &'a mut bool,
    maple_irq_deliver_at: &'a mut u64,
    g2_irq_pending: &'a mut [bool; 4],
    g2_irq_deliver_at: &'a mut [u64; 4],
    g2_pending_len: &'a mut [u32; 4],
    deferred_irq_at: u64,
    watch: Option<&'a mut BusWatch>,
}

#[inline]
fn calc_deferred_irq_at(
    ch2_nrm: u32,
    ch2_err: u32,
    ch2_at: u64,
    maple_pending: bool,
    maple_at: u64,
    g2_pending: &[bool; 4],
    g2_at: &[u64; 4],
) -> u64 {
    let mut next = u64::MAX;
    if (ch2_nrm | ch2_err) != 0 {
        next = next.min(ch2_at);
    }
    if maple_pending {
        next = next.min(maple_at);
    }
    for ch in 0..4 {
        if g2_pending[ch] {
            next = next.min(g2_at[ch]);
        }
    }
    next
}

#[inline]
const fn g2_irq_bit(ch: usize) -> u32 {
    match ch {
        0 => istnrm::AICA_DMA_DONE,
        1 => istnrm::EXT1_DMA_DONE,
        2 => istnrm::EXT2_DMA_DONE,
        _ => istnrm::DEV_DMA_DONE,
    }
}

impl SystemBus<'_> {
    #[inline]
    fn refresh_deferred_irq_at(&mut self) {
        self.deferred_irq_at = calc_deferred_irq_at(
            *self.ch2_irq_nrm,
            *self.ch2_irq_err,
            *self.ch2_irq_deliver_at,
            *self.maple_irq_pending,
            *self.maple_irq_deliver_at,
            self.g2_irq_pending,
            self.g2_irq_deliver_at,
        );
    }

    #[inline(always)]
    fn flush_ch2_irqs_if_due(&mut self, at: u64) {
        if at < self.deferred_irq_at {
            return;
        }
        self.flush_ch2_irqs_slow(at);
    }

    #[cold]
    #[inline(never)]
    fn flush_ch2_irqs_slow(&mut self, at: u64) {
        if (*self.ch2_irq_nrm | *self.ch2_irq_err) != 0 && at >= *self.ch2_irq_deliver_at {
            if *self.ch2_irq_nrm != 0 {
                self.holly.irq.raise_normal(*self.ch2_irq_nrm);
                *self.ch2_irq_nrm = 0;
            }
            if *self.ch2_irq_err != 0 {
                self.holly.irq.raise_error(*self.ch2_irq_err);
                *self.ch2_irq_err = 0;
            }
            *self.ch2_irq_deliver_at = 0;
        }
        if *self.maple_irq_pending && at >= *self.maple_irq_deliver_at {
            self.holly.sb_mdst = 0;
            self.holly.irq.raise_normal(istnrm::MAPLE_DMA_DONE);
            *self.maple_irq_pending = false;
            *self.maple_irq_deliver_at = 0;
        }
        for ch in 0..4 {
            if self.g2_irq_pending[ch] && at >= self.g2_irq_deliver_at[ch] {
                self.holly.g2_dma[ch].finish(self.g2_pending_len[ch]);
                self.holly.irq.raise_normal(g2_irq_bit(ch));
                self.g2_irq_pending[ch] = false;
                self.g2_irq_deliver_at[ch] = 0;
                self.g2_pending_len[ch] = 0;
            }
        }
        self.refresh_deferred_irq_at();
    }

    fn read_le(&mut self, addr: u32, size: u32, at: u64) -> u32 {
        self.flush_ch2_irqs_if_due(at);
        let p = addr & PHYS_MASK;
        if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
            let off = (p as usize) & (MAIN_RAM_SIZE - 1);
            if off < 0x8000
                && let Some(w) = self.watch.as_deref_mut()
                && w.record_firmware_reads
            {
                for b in 0..size {
                    w.firmware_reads.push(MAIN_RAM_BASE + ((off as u32 + b) & 0x7FFF));
                }
            }
            return read_slice_le(self.ram, off, size);
        }
        if p < BIOS_BASE + BIOS_SIZE as u32 {
            if let Some(w) = self.watch.as_deref_mut()
                && w.record_firmware_reads
            {
                for b in 0..size {
                    w.firmware_reads.push((p + b) & (BIOS_SIZE as u32 - 1));
                }
            }
            let rom = self.external_bios.unwrap_or_else(|| self.bios.rom());
            return read_slice_le(rom, p as usize, size);
        }
        if (FLASH_BASE..=FLASH_END).contains(&p) {
            let off = p - FLASH_BASE;
            return match size {
                1 => u32::from(self.holly.read_flash_u8(off)),
                2 => u32::from(self.holly.read_flash_u16(off)),
                _ => self.holly.read_flash_u32(off),
            };
        }
        if (VRAM_64_BASE..=VRAM_64_END).contains(&p) || (0x0600_0000..=0x06FF_FFFF).contains(&p) {
            self.pvr.backend.flush_vram_writeback_if_overlapping_64(p, size, &mut self.pvr.vram);
            return match size {
                1 => u32::from(vram_read_u8_64(&self.pvr.vram, p)),
                2 => u32::from(vram_read_u16_64(&self.pvr.vram, p)),
                _ => vram_read_u32_64(&self.pvr.vram, p),
            };
        }
        if (VRAM_32_BASE..=VRAM_32_END).contains(&p) || (0x0700_0000..=0x07FF_FFFF).contains(&p) {
            self.pvr.backend.flush_vram_writeback_if_overlapping(
                p & 0x007F_FFFF,
                size,
                &mut self.pvr.vram,
            );
            return match size {
                1 => u32::from(vram_read_u8_32(&self.pvr.vram, p)),
                2 => u32::from(vram_read_u16_32(&self.pvr.vram, p)),
                _ => vram_read_u32_32(&self.pvr.vram, p),
            };
        }
        if (AICA_RAM_BASE..=0x00FF_FFFF).contains(&p) {
            let off = ((p - AICA_RAM_BASE) as usize) & (AICA_RAM_SIZE - 1);
            return read_slice_le(self.aica.wave_ram(), off, size);
        }
        if (HOLLY_BASE..=HOLLY_END).contains(&p)
            || (MAPLE_BASE..=MAPLE_END).contains(&p)
            || (G1_DMA_BASE..=G1_DMA_END).contains(&p)
            || (G2_DMA_BASE..=G2_DMA_END).contains(&p)
            || (PVR_DMA_BASE..=PVR_DMA_END).contains(&p)
        {
            return self.holly.read_u32(p & !3);
        }
        if (GDROM_BASE..=GDROM_END).contains(&p) {
            let off = p - GDROM_BASE;
            let val = self.gdrom.read_reg(off, size, at);
            if off == 0x9C {
                self.gdrom.sync_irq(&mut self.holly.irq);
            }
            return val;
        }
        if (PVR_REG_BASE..=PVR_REG_END).contains(&p) {
            return self.pvr.read_reg(p - PVR_REG_BASE);
        }
        if (PVR_PALETTE_BASE..=PVR_PALETTE_END).contains(&p) {
            let idx = ((p - PVR_PALETTE_BASE) as usize) >> 2;
            return self.pvr.read_palette(idx);
        }
        if (AICA_REG_BASE..=AICA_REG_END).contains(&p) {
            return self.aica.read_reg(p - AICA_REG_BASE, size, at);
        }
        if (AICA_RTC_BASE..=AICA_RTC_END).contains(&p) {
            return self.aica.read_rtc(p - AICA_RTC_BASE);
        }
        0
    }

    fn write_le(&mut self, addr: u32, size: u32, val: u32, at: u64) {
        self.flush_ch2_irqs_if_due(at);
        let p = addr & PHYS_MASK;
        if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
            let off = (p as usize) & (MAIN_RAM_SIZE - 1);
            write_slice_le(self.ram, off, size, val);
            return;
        }
        if (FLASH_BASE..=FLASH_END).contains(&p) {
            if size == 1 {
                self.holly.write_flash_u8(p - FLASH_BASE, val as u8);
            }
            return;
        }
        if (VRAM_64_BASE..=VRAM_64_END).contains(&p) || (0x0600_0000..=0x06FF_FFFF).contains(&p) {
            match size {
                1 => vram_write_u8_64(&mut self.pvr.vram, p, val as u8),
                2 => vram_write_u16_64(&mut self.pvr.vram, p, val as u16),
                _ => vram_write_u32_64(&mut self.pvr.vram, p, val),
            }
            let off32 = vram_64_to_32_offset(p) as u32;
            self.pvr.dirty.mark_dirty_64(p, size);
            self.pvr.backend.on_vram_write(off32, size);
            return;
        }
        if (VRAM_32_BASE..=VRAM_32_END).contains(&p) || (0x0700_0000..=0x07FF_FFFF).contains(&p) {
            match size {
                1 => vram_write_u8_32(&mut self.pvr.vram, p, val as u8),
                2 => vram_write_u16_32(&mut self.pvr.vram, p, val as u16),
                _ => vram_write_u32_32(&mut self.pvr.vram, p, val),
            }
            let off32 = p & 0x007F_FFFF;
            self.pvr.dirty.mark_dirty_32(off32, size);
            self.pvr.backend.on_vram_write(off32, size);
            return;
        }
        if (AICA_RAM_BASE..=0x00FF_FFFF).contains(&p) {
            let off = ((p - AICA_RAM_BASE) as usize) & (AICA_RAM_SIZE - 1);
            write_slice_le(self.aica.wave_ram_mut(), off, size, val);
            return;
        }
        if (HOLLY_BASE..=HOLLY_END).contains(&p)
            || (MAPLE_BASE..=MAPLE_END).contains(&p)
            || (G1_DMA_BASE..=G1_DMA_END).contains(&p)
            || (G2_DMA_BASE..=G2_DMA_END).contains(&p)
            || (PVR_DMA_BASE..=PVR_DMA_END).contains(&p)
        {
            if let Some(w) = self.watch.as_deref_mut()
                && w.record_port_writes
            {
                w.total_port_writes += 1;
                if w.port_writes.len() < w.max_port_writes {
                    w.port_writes.push((p & !3, val, size as u8));
                }
            }
            let reg = p & !3;
            if reg == 0x005F_6808 && (val & 1) != 0 {
                // Execute CH2 DMA bursts immediately in strict FIFO order relative to
                // Store Queue TA writes, while deferring completion IRQ delivery by
                // 2 SH-4 block exits (~20-40 cycles) so Kamui2 finishes post-SB_C2DST
                // queue bookkeeping (e.g. Alone in the Dark) before IRL6 preempts yet
                // queued CH2 chains finish well before later SQ bursts (Vanishing Point).
                let src = *self.dmac2_sar;
                let dst_p = self.holly.sb_c2dstat & PHYS_MASK;
                let byte_len = (self.holly.sb_c2dlen as usize) & !31;
                let ram_mask = MAIN_RAM_SIZE - 1;
                let lmmode0 = self.holly.sb_lmmode0;
                let lmmode1 = self.holly.sb_lmmode1;
                let mut sink = Ch2IrqSink::default();
                let mut off = 0usize;
                while off < byte_len {
                    let mut pkt = [0u8; 32];
                    for (j, b) in pkt.iter_mut().enumerate() {
                        *b = self.ram[(src as usize + off + j) & ram_mask];
                    }
                    write_area4_or_vram_burst_with(
                        self.pvr,
                        lmmode0,
                        lmmode1,
                        &mut sink,
                        self.telemetry,
                        dst_p.wrapping_add(off as u32),
                        &pkt,
                    );
                    off += 32;
                }
                *self.dmac2_sar = src.wrapping_add(byte_len as u32);
                *self.dmac2_completed = true;
                self.holly.sb_c2dst = 0;
                *self.ch2_irq_nrm |= sink.normal | istnrm::PVR_CH2_DMA_DONE;
                *self.ch2_irq_err |= sink.error;
                // Realistic HOLLY CH2 DMA latency (~256 SH-4 cycles bus setup +
                // 0.5 cycles/byte = 400 MB/s peak 100 MHz 32-bit root bus, capped at
                // 8,192 cycles): gives Kamui2 ample time for post-SB_C2DST queue
                // bookkeeping across all games (Power Stone 2, Prism Heart, Evangelion,
                // Sakura Wars 3, Alone in the Dark) while finishing 64B TA chains
                // (~288 cycles) well before main-thread Store Queue writes (Vanishing Point).
                let latency = 256u64.saturating_add(((byte_len as u64) >> 1).min(8192));
                *self.ch2_irq_deliver_at = at.saturating_add(latency);
                self.refresh_deferred_irq_at();
                self.telemetry.ch2_dmas += 1;
                return;
            }
            if reg == 0x005F_6C18 {
                let start = (val & 1) != 0;
                if start && self.holly.sb_mden != 0 {
                    let mdstar = self.holly.sb_mdstar;
                    self.holly.sb_mdst = 1;
                    record_maple_recv_buffers(self.ram, mdstar, self.dirty_ram_ranges);
                    let mut sink = Ch2IrqSink::default();
                    self.maple.process_dma(mdstar, self.ram, &mut sink);
                    if let Some(port_idx) = self.maple.take_gun_latch() {
                        latch_lightgun_spg_with(
                            self.pvr,
                            self.maple,
                            &mut self.holly.irq,
                            port_idx,
                        );
                    }
                    // Realistic Maple serial bus latency (~100,000 SH-4 cycles = ~0.5 ms
                    // at 2 Mbps) gives Shinobi mdStartMapleDma ample time to finish its
                    // post-SB_MDST epilogue even if higher-priority IRL6 CH2/PVR IRQs
                    // preempt it before MAPLE_DMA_DONE fires.
                    *self.maple_irq_pending = true;
                    *self.maple_irq_deliver_at = at.saturating_add(100_000);
                    self.refresh_deferred_irq_at();
                    self.telemetry.maple_dmas += 1;
                } else if !start {
                    self.holly.sb_mdst = 0;
                }
                return;
            }
            if reg == 0x005F_6C14 && (val & 1) == 0 {
                *self.maple_irq_pending = false;
                *self.maple_irq_deliver_at = 0;
                self.refresh_deferred_irq_at();
            }
            if (0x005F_7800..=0x005F_787C).contains(&reg) {
                self.flush_ch2_irqs_if_due(at);
                let ch = ((reg - 0x005F_7800) >> 5) as usize;
                let sub = (reg - 0x005F_7800) & 0x1F;
                if sub == 0x18 {
                    let start = (val & 1) != 0;
                    if start && self.holly.g2_dma[ch].en != 0 {
                        self.holly.g2_dma[ch].st = 1;
                        let chan = match ch {
                            0 => HollyDmaChannel::G2Aica,
                            1 => HollyDmaChannel::G2Ext1,
                            2 => HollyDmaChannel::G2Ext2,
                            _ => HollyDmaChannel::G2Dev,
                        };
                        let req = self.holly.g2_dma[ch].request(chan);
                        let len = req.len as usize;
                        let ram_mask = MAIN_RAM_SIZE - 1;
                        let aica_mask = AICA_RAM_SIZE - 1;
                        match req.dir {
                            DmaDirection::RamToDevice => {
                                let dst_p = req.dst & PHYS_MASK;
                                if (AICA_RAM_BASE..AICA_RAM_BASE + 0x0080_0000).contains(&dst_p) {
                                    let aica_ram = self.aica.wave_ram_mut();
                                    for i in 0..len {
                                        let s = (req.src as usize + i) & ram_mask;
                                        let d = ((dst_p - AICA_RAM_BASE) as usize + i) & aica_mask;
                                        aica_ram[d] = self.ram[s];
                                    }
                                }
                            }
                            DmaDirection::DeviceToRam => {
                                let src_p = req.src & PHYS_MASK;
                                if (AICA_RAM_BASE..AICA_RAM_BASE + 0x0080_0000).contains(&src_p) {
                                    let aica_ram = self.aica.wave_ram();
                                    for i in 0..len {
                                        let s = ((src_p - AICA_RAM_BASE) as usize + i) & aica_mask;
                                        let d = (req.dst as usize + i) & ram_mask;
                                        self.ram[d] = aica_ram[s];
                                    }
                                    self.dirty_ram_ranges.push((req.dst & PHYS_MASK, req.len));
                                }
                            }
                        }
                        // Realistic G2 bus bandwidth (~20 MB/s = 10 SH-4 cycles/byte at 200 MHz,
                        // with a 2,048-cycle floor) keeps SB_ADST busy and defers completion IRQ
                        // so sound drivers finish post-SB_ADST state updates before ISR preemption.
                        let latency = u64::from(req.len).saturating_mul(10).max(2_048);
                        self.g2_irq_pending[ch] = true;
                        self.g2_irq_deliver_at[ch] = at.saturating_add(latency);
                        self.g2_pending_len[ch] = req.len;
                        self.refresh_deferred_irq_at();
                        self.telemetry.g2_dmas += 1;
                    } else if !start {
                        self.holly.g2_dma[ch].st = 0;
                        self.g2_irq_pending[ch] = false;
                        self.g2_irq_deliver_at[ch] = 0;
                        self.g2_pending_len[ch] = 0;
                        self.refresh_deferred_irq_at();
                    }
                    return;
                }
            }
            self.holly.write_u32(reg, val);
            return;
        }
        if (GDROM_BASE..=GDROM_END).contains(&p) {
            if let Some(w) = self.watch.as_deref_mut()
                && w.record_port_writes
            {
                w.total_port_writes += 1;
                if w.port_writes.len() < w.max_port_writes {
                    w.port_writes.push((p, val, size as u8));
                }
            }
            self.gdrom.write_reg(p - GDROM_BASE, size, val, at, &mut self.holly.irq);
            return;
        }
        if (PVR_REG_BASE..=PVR_REG_END).contains(&p) {
            if let Some(w) = self.watch.as_deref_mut()
                && w.record_port_writes
            {
                w.total_port_writes += 1;
                if w.port_writes.len() < w.max_port_writes {
                    w.port_writes.push((p, val, size as u8));
                }
            }
            let off = p - PVR_REG_BASE;
            if off == reg_offset::STARTRENDER {
                self.telemetry.start_renders += 1;
            }
            self.pvr.write_reg_with_extras(off, val, &mut self.holly.irq, self.extras);
            return;
        }
        if (PVR_PALETTE_BASE..=PVR_PALETTE_END).contains(&p) {
            let idx = ((p - PVR_PALETTE_BASE) as usize) >> 2;
            self.pvr.write_palette(idx, val);
            return;
        }
        if (AICA_REG_BASE..=AICA_REG_END).contains(&p) {
            self.aica.write_reg(p - AICA_REG_BASE, size, val, at);
            return;
        }
        if (AICA_RTC_BASE..=AICA_RTC_END).contains(&p) {
            self.aica.write_rtc(p - AICA_RTC_BASE, val);
            return;
        }
        // Area 4 direct CPU writes into TA Polygon FIFO (32-bit streaming fallback).
        if (0x1000_0000..=0x13FF_FFFF).contains(&p) {
            let a4 = p & !0x0200_0000;
            if (TA_POLY_FIFO_BASE..=TA_POLY_FIFO_END).contains(&a4) && size == 4 {
                let pos = *self.ta_word_len;
                self.ta_word_buf[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
                *self.ta_word_len = pos + 4;
                if *self.ta_word_len >= 32 {
                    let pkt = *self.ta_word_buf;
                    *self.ta_word_len = 0;
                    self.pvr.submit_ta_packet(&pkt, &mut self.holly.irq);
                    self.telemetry.ta_packets += 1;
                }
            }
        }
    }
}

impl forge_sh4::Bus for SystemBus<'_> {
    #[inline]
    fn ram_base(&self) -> u32 {
        MAIN_RAM_BASE
    }

    #[inline]
    fn ram(&self) -> &[u8] {
        self.ram
    }

    #[inline]
    fn ram_mut(&mut self) -> &mut [u8] {
        self.ram
    }

    #[inline]
    fn ram_area_size(&self) -> u32 {
        MAIN_RAM_AREA_END - MAIN_RAM_BASE + 1
    }

    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.read_le(addr, 1, at) as u8
    }

    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.read_le(addr, 2, at) as u16
    }

    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.read_le(addr, 4, at)
    }

    fn read_u64(&mut self, addr: u32, at: u64) -> u64 {
        self.flush_ch2_irqs_if_due(at);
        let p = addr & PHYS_MASK;
        if (AICA_RAM_BASE..=0x00FF_FFFF).contains(&p) {
            let off = ((p - AICA_RAM_BASE) as usize) & (AICA_RAM_SIZE - 1);
            if let Some(s) = self.aica.wave_ram().get(off..off + 8) {
                return u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
            }
        }
        let lo = u64::from(self.read_le(addr, 4, at));
        let hi = u64::from(self.read_le(addr.wrapping_add(4), 4, at));
        lo | (hi << 32)
    }

    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        self.write_le(addr, 1, u32::from(val), at);
    }

    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        self.write_le(addr, 2, u32::from(val), at);
    }

    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.write_le(addr, 4, val, at);
    }

    fn write_u64(&mut self, addr: u32, val: u64, at: u64) {
        self.flush_ch2_irqs_if_due(at);
        let p = addr & PHYS_MASK;
        if (AICA_RAM_BASE..=0x00FF_FFFF).contains(&p) {
            let off = ((p - AICA_RAM_BASE) as usize) & (AICA_RAM_SIZE - 1);
            if let Some(s) = self.aica.wave_ram_mut().get_mut(off..off + 8) {
                s.copy_from_slice(&val.to_le_bytes());
                return;
            }
        }
        self.write_le(addr, 4, val as u32, at);
        self.write_le(addr.wrapping_add(4), 4, (val >> 32) as u32, at);
    }

    fn store_queue_burst(&mut self, addr: u32, data: &[u8; 32], at: u64) {
        let p = addr & PHYS_MASK;
        if (0x1000_0000..=0x13FF_FFFF).contains(&p) {
            let a4 = p & !0x0200_0000;
            if (TA_POLY_FIFO_BASE..=TA_POLY_FIFO_END).contains(&a4) {
                self.pvr.submit_ta_packet(data, &mut self.holly.irq);
                self.telemetry.ta_packets += 1;
                return;
            }
            if (TA_YUV_FIFO_BASE..=TA_YUV_FIFO_END).contains(&a4) {
                self.pvr.submit_yuv_packet(data, &mut self.holly.irq);
                self.telemetry.yuv_packets += 1;
                return;
            }
            if (TA_TEX_BASE..=0x117F_FFFF).contains(&a4) {
                self.pvr.write_ta_texture_burst(a4 - TA_TEX_BASE, data, self.holly.sb_lmmode0);
                return;
            }
            if (0x1180_0000..=TA_TEX_END).contains(&a4) {
                self.pvr.write_ta_texture_burst(a4 - 0x1180_0000, data, self.holly.sb_lmmode1);
                return;
            }
        }
        if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
            let off = (p as usize) & (MAIN_RAM_SIZE - 1);
            if off + 32 <= MAIN_RAM_SIZE {
                self.ram[off..off + 32].copy_from_slice(data);
                self.dirty_ram_ranges.push((MAIN_RAM_BASE | (off as u32), 32));
                return;
            }
        }
        for (idx, chunk) in data.as_chunks::<4>().0.iter().enumerate() {
            let word = u32::from_le_bytes(*chunk);
            self.write_u32(addr.wrapping_add((idx as u32) * 4), word, at);
        }
    }

    #[inline]
    fn irl_level(&self) -> u8 {
        self.holly.irq.sh4_irl()
    }

    #[inline]
    fn irl_level_at(&self, at: u64) -> u8 {
        if at < self.deferred_irq_at {
            return self.holly.irq.sh4_irl();
        }
        let mut nrm = 0u32;
        let mut err = 0u32;
        if (*self.ch2_irq_nrm | *self.ch2_irq_err) != 0 && at >= *self.ch2_irq_deliver_at {
            nrm |= *self.ch2_irq_nrm;
            err |= *self.ch2_irq_err;
        }
        if *self.maple_irq_pending && at >= *self.maple_irq_deliver_at {
            nrm |= istnrm::MAPLE_DMA_DONE;
        }
        for ch in 0..4 {
            if self.g2_irq_pending[ch] && at >= self.g2_irq_deliver_at[ch] {
                nrm |= g2_irq_bit(ch);
            }
        }
        if (nrm | err) != 0 {
            return self.holly.irq.sh4_irl_with(nrm, err);
        }
        self.holly.irq.sh4_irl()
    }

    #[inline(always)]
    fn next_event_cycle(&self) -> u64 {
        self.deferred_irq_at
    }

    #[inline]
    fn has_pc_hooks(&self) -> bool {
        self.external_bios.is_none()
    }

    #[inline(always)]
    fn pc_may_hook(&self, pc: u32) -> bool {
        self.external_bios.is_none() && (pc & 0x1FFF_E000) == 0x0C00_0000
    }

    #[inline]
    fn needs_jit_invalidation(&self) -> bool {
        !self.dirty_ram_ranges.is_empty()
    }

    #[inline(always)]
    fn on_pc_hook(&mut self, pc: u32, cpu: &mut Sh4) -> bool {
        // Fast range filter: all HLE BIOS syscall vectors & stubs reside in
        // 0x8C00_0000..0x8C00_2000 (P0/P1/P2 mirror). Skipping out-of-range
        // PCs here avoids the trait/match dispatch on every block entry.
        if (pc & 0x1FFF_E000) != 0x0C00_0000 || self.external_bios.is_some() {
            return false;
        }
        if let Some(syscall) = self.bios.match_syscall(pc) {
            // Snapshot destination registers before the syscall modifies them so we can
            // invalidate any JIT code pages overwritten by GDC/FlashROM/SysInfo reads.
            let mut regs = cpu.r;
            let r4 = regs[4];
            let r5 = regs[5];
            let r6 = regs[6];
            let r7 = regs[7];
            let mut mmu_fault = None;

            let gdc_p_va = if syscall == BiosSyscall::GdromMisc
                && (r7 == 0 || r7 == 2 || r7 == 6 || r7 == 12)
            {
                let read_p = |cpu: &mut Sh4, delta: u32| -> Option<u32> {
                    let phys = cpu.translate_va(r5.wrapping_add(delta), false).ok()?;
                    let p = phys & PHYS_MASK;
                    if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
                        let off = (p as usize) & (MAIN_RAM_SIZE - 1);
                        Some(read_slice_le(self.ram, off, 4))
                    } else {
                        None
                    }
                };
                if r7 == 2 {
                    self.bios.gdc.pending_read.map(|req| req.dst_va)
                } else if r7 == 6 || r7 == 12 {
                    read_p(cpu, 0) // REQ_DMA_TRANS / REQ_PIO_TRANS dst = params[0]
                } else {
                    match r4 {
                        16 | 17 | 28 => read_p(cpu, 8), // PIOREAD/DMAREAD/READ dst = p2
                        18 | 19 | 35 => read_p(cpu, 4), // GETTOC/GETSES dst = p1
                        34 => read_p(cpu, 8),           // GETSCD dst = p2
                        36 | 40 => read_p(cpu, 0),      // REQSTAT/GET_VERS dst = p0
                        39 => read_p(cpu, 8),           // PIOREAD_STREAM_EX dst = p2
                        _ => None,
                    }
                }
            } else {
                None
            };

            let pr = cpu.pr;
            let (tlb_fault, raise_gdrom_dma_irq, pending_cdda, pending_pio_cb) = {
                let mut translate = |va: u32, is_write: bool| -> Result<u32, ()> {
                    match cpu.translate_va(va, is_write) {
                        Ok(phys) => Ok(phys),
                        Err(fault) => {
                            mmu_fault = Some(fault);
                            Err(())
                        }
                    }
                };
                if syscall == BiosSyscall::GdromMisc {
                    if self.gdrom.is_cdda_playing() {
                        self.bios.gdc.current_fad = self.gdrom.current_fad();
                    } else if self.bios.gdc.drive_state == 3 {
                        self.bios.gdc.drive_state = 2;
                    }
                }
                let pvr = &mut *self.pvr;
                let aica = &mut *self.aica;
                let mut write_phys = |phys: u32, data: &[u8]| -> bool {
                    let p = phys & PHYS_MASK;
                    if (VRAM_64_BASE..=VRAM_64_END).contains(&p) {
                        let off = p - VRAM_64_BASE;
                        dc_pvr::vram_write_bytes_64(&mut pvr.vram, off, data);
                        pvr.dirty.mark_dirty_64(off, data.len() as u32);
                        let low = ((off & dc_pvr::VRAM_MASK) >> 1) & 0x003F_FFFC;
                        let half = ((data.len() as u32) >> 1).saturating_add(4);
                        if low.saturating_add(half) > 0x0040_0000 {
                            pvr.backend.on_vram_write(0, dc_bus::map::VRAM_SIZE as u32);
                        } else {
                            pvr.backend.on_vram_write(low, half);
                            pvr.backend.on_vram_write(0x0040_0000 | low, half);
                        }
                        return true;
                    }
                    if (VRAM_32_BASE..=VRAM_32_END).contains(&p) {
                        let off = p - VRAM_32_BASE;
                        dc_pvr::vram_write_bytes_32(&mut pvr.vram, off, data);
                        pvr.dirty.mark_dirty_32(off, data.len() as u32);
                        pvr.backend.on_vram_write(off, data.len() as u32);
                        return true;
                    }
                    if (AICA_RAM_BASE..AICA_RAM_BASE + AICA_RAM_SIZE as u32).contains(&p) {
                        let aica_ram = aica.wave_ram_mut();
                        let aica_mask = aica_ram.len().saturating_sub(1);
                        let base = (p - AICA_RAM_BASE) as usize;
                        for (i, &b) in data.iter().enumerate() {
                            aica_ram[(base + i) & aica_mask] = b;
                        }
                        return true;
                    }
                    false
                };
                let mut ctx = SyscallContext {
                    r: &mut regs,
                    pc,
                    pr,
                    ram: self.ram,
                    flash: &mut self.holly.flash,
                    disc: self.gdrom.disc_mut(),
                    translate_va: Some(&mut translate),
                    tlb_fault: false,
                    raise_gdrom_dma_irq: false,
                    write_phys: Some(&mut write_phys),
                };
                self.bios.handle_syscall(syscall, &mut ctx);
                (
                    ctx.tlb_fault,
                    ctx.raise_gdrom_dma_irq,
                    self.bios.gdc.pending_cdda.take(),
                    self.bios.gdc.pending_pio_callback.take(),
                )
            };

            if tlb_fault {
                if let Some(fault) = mmu_fault {
                    cpu.raise_mmu_fault(fault, pc);
                }
                return true;
            }

            if let Some(cdda) = pending_cdda {
                match cdda {
                    CddaCommand::Play { start_fad, end_fad, repeat } => {
                        self.gdrom.start_cdda(start_fad, end_fad, repeat);
                    }
                    CddaCommand::Pause => self.gdrom.pause_cdda(),
                    CddaCommand::Resume => self.gdrom.resume_cdda(),
                    CddaCommand::Stop => self.gdrom.stop_cdda(),
                }
            }

            if raise_gdrom_dma_irq && syscall == BiosSyscall::GdromMisc && r7 == 6 {
                self.holly.irq.raise_normal(istnrm::GDROM_DMA_DONE);
                self.telemetry.g1_dmas += 1;
            }
            if syscall == BiosSyscall::GdromMisc && r7 == 5 {
                // `GDCCMD_G1_DMA_END` is invoked by the guest's G1-DMA IRQ chain
                // (e.g. Shinobi `syChain`) to acknowledge `ISTNRM.GDROM_DMA_DONE`.
                self.holly.irq.write_istnrm(istnrm::GDROM_DMA_DONE);
            }

            cpu.r = regs;
            if let Some((cb_pc, cb_param)) = pending_pio_cb {
                // Tail-call the registered PIO completion callback `cb(param)` so
                // its `rts` returns directly to `EXEC_SERVER`'s caller (`cpu.pr`).
                cpu.r[4] = cb_param;
                cpu.pc = cb_pc;
            } else if syscall == BiosSyscall::GdromMisc && r7 == 5 && r4 != 0 {
                // `GDCCMD_G1_DMA_END(callback=r4, param=r5)` clears `GDROM_DMA_DONE`
                // and invokes `callback(param)` immediately when non-null.
                cpu.r[4] = r5;
                cpu.pc = r4;
            } else {
                cpu.pc = cpu.pr;
            }

            // Record Main RAM destination written by the syscall for JIT SMC safety.
            let mut record_dirty = |va: u32, len: u32| {
                if len == 0 {
                    return;
                }
                if !cpu.mmu.enabled() {
                    self.dirty_ram_ranges.push((va & PHYS_MASK, len));
                    return;
                }
                // Translate each 1 KiB page so P0/P3 mapped syscall destinations invalidate
                // any compiled JIT blocks backed by those physical RAM pages.
                let mut cur = va;
                let mut rem = len;
                while rem > 0 {
                    let page_rem = 1024 - (cur & 0x3FF);
                    let chunk = rem.min(page_rem);
                    if let Ok(phys) = cpu.translate_va(cur, true) {
                        self.dirty_ram_ranges.push((phys & PHYS_MASK, chunk));
                    }
                    cur = cur.wrapping_add(chunk);
                    rem -= chunk;
                }
            };
            match syscall {
                BiosSyscall::GdromMisc => {
                    if let Some(dst_va) = gdc_p_va {
                        let dirty_len = if r7 == 6 || r7 == 12 {
                            self.bios.gdc.stream_last_chunk
                        } else {
                            self.bios.gdc.last_bytes_transferred
                        };
                        if dirty_len > 0 {
                            record_dirty(dst_va, dirty_len);
                        }
                    }
                }
                BiosSyscall::FlashRom => {
                    if r7 == 0 {
                        record_dirty(r5, 8);
                    } else if r7 == 1 && r6 > 0 {
                        record_dirty(r5, r6);
                    }
                }
                BiosSyscall::SysInfo => {
                    if r7 == 0 {
                        self.dirty_ram_ranges.push((MAIN_RAM_BASE + 0x68, 0x100));
                    } else if r7 == 2 {
                        record_dirty(r5, 704);
                    }
                }
                _ => {}
            }
            return true;
        }
        false
    }

    fn sync_dmac(&mut self, ch: usize, dmac: &mut forge_sh4::onchip::DmacChannel) {
        if ch == 2 && *self.dmac2_completed {
            dmac.sar = *self.dmac2_sar;
            dmac.dmatcr = 0;
            dmac.chcr |= 2; // TE (Transfer End)
            *self.dmac2_completed = false;
        }
    }

    fn on_dmac_write(&mut self, ch: usize, reg: u32, val: u32) {
        if ch == 2 && reg == 0 {
            *self.dmac2_sar = val;
        }
    }

    fn on_dmac_trigger(&mut self, ch: usize, cpu: &mut Sh4, _at: u64) {
        if ch == 2 {
            *self.dmac2_sar = cpu.onchip.dmac[2].sar;
        }
    }

    fn scif_tx(&mut self, byte: u8) {
        if self.telemetry.scif_output.len() < 4096 {
            self.telemetry.scif_output.push(byte as char);
        }
    }
}

fn latch_lightgun_spg_with(
    pvr: &mut Pvr,
    maple: &MapleBus,
    irq: &mut dc_holly::HollyIrq,
    port_idx: usize,
) {
    let Some(port) = maple.ports.get(port_idx) else {
        return;
    };
    let gun = port.lightgun;
    let trig_idx = (reg_offset::SPG_TRIGGER_POS as usize) >> 2;
    if gun.on_screen && !gun.reload {
        let vo_startx_raw = pvr.regs[(reg_offset::VO_STARTX as usize) >> 2] & 0x3FF;
        let vo_startx = if vo_startx_raw != 0 { vo_startx_raw } else { 168 };
        let vo_starty_raw = pvr.regs[(reg_offset::VO_STARTY as usize) >> 2];
        let f1 = vo_starty_raw & 0x3FF;
        let f2 = (vo_starty_raw >> 16) & 0x3FF;
        let vo_starty = if pvr.field_num && f2 != 0 {
            f2
        } else if f1 != 0 {
            f1
        } else {
            40
        };
        let spg_control = pvr.regs[(reg_offset::SPG_CONTROL as usize) >> 2];
        let spg_load = pvr.regs[(reg_offset::SPG_LOAD as usize) >> 2];
        let interlace = (spg_control & (1 << 4)) != 0;
        let vcount = (spg_load >> 16) & 0x3FF;
        let active_w = 640.0f32;
        let active_h = if !interlace && vcount >= 480 { 480.0f32 } else { 240.0f32 };
        let h = (vo_startx + (gun.x.clamp(0.0, 1.0) * active_w).round() as u32).min(0x3FF);
        let v = (vo_starty + (gun.y.clamp(0.0, 1.0) * active_h).round() as u32).min(0x3FF);
        pvr.regs[trig_idx] = (v << 16) | h;

        let spg_hblank_int = pvr.regs[(reg_offset::SPG_HBLANK_INT as usize) >> 2];
        if ((spg_hblank_int >> 12) & 0x3) == 1 {
            irq.raise_normal(istnrm::HBLANK_IN);
        }
    } else {
        pvr.regs[trig_idx] = 0;
    }
}

fn record_maple_recv_buffers(ram: &[u8], mdstar: u32, dirty: &mut Vec<(u32, u32)>) {
    let ram_mask = MAIN_RAM_SIZE - 1;
    let mut cursor = (mdstar as usize) & ram_mask;
    for _ in 0..64 {
        let desc = read_slice_le(ram, cursor, 4);
        let end_of_list = (desc & 0x8000_0000) != 0;
        let pattern = (desc >> 8) & 0x07;
        let extra_words = (desc & 0xFF) as usize;
        if pattern == 0 {
            let recv_addr = read_slice_le(ram, (cursor + 4) & ram_mask, 4) & 0x1FFF_FFE0;
            dirty.push((MAIN_RAM_BASE | (recv_addr & (ram_mask as u32)), 1024));
            cursor = (cursor + (extra_words + 3) * 4) & ram_mask;
        } else {
            cursor = (cursor + 4) & ram_mask;
        }
        if end_of_list {
            break;
        }
    }
}

#[inline]
fn read_slice_le(slice: &[u8], off: usize, size: u32) -> u32 {
    match size {
        1 => slice.get(off).copied().map_or(0, u32::from),
        2 => {
            if off + 2 <= slice.len() {
                u32::from(u16::from_le_bytes([slice[off], slice[off + 1]]))
            } else {
                0
            }
        }
        _ => {
            if off + 4 <= slice.len() {
                u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
            } else {
                0
            }
        }
    }
}

#[inline]
fn write_slice_le(slice: &mut [u8], off: usize, size: u32, val: u32) {
    match size {
        1 => {
            if let Some(slot) = slice.get_mut(off) {
                *slot = val as u8;
            }
        }
        2 => {
            if off + 2 <= slice.len() {
                let bytes = (val as u16).to_le_bytes();
                slice[off..off + 2].copy_from_slice(&bytes);
            }
        }
        _ => {
            if off + 4 <= slice.len() {
                let bytes = val.to_le_bytes();
                slice[off..off + 4].copy_from_slice(&bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_step_and_savestate_roundtrip() {
        let mut machine = Machine::new_software(PowerOn::default());
        let id =
            DiscIdentity { id: "test".into(), title: "Test".into(), ..DiscIdentity::default() };
        // Tiny SH-4 loop: BRA -2; NOP (0xAFFE, 0x0009)
        machine.load_binary(&[0xFE, 0xAF, 0x09, 0x00], id).expect("load");
        machine.run_frame();
        assert_eq!(machine.frame_count, 1);
        assert!(machine.telemetry.vblanks >= 1);

        let state = machine.save_state();
        machine.run_frame();
        assert_eq!(machine.frame_count, 2);

        machine.load_state(&state).expect("reload");
        assert_eq!(machine.frame_count, 1);
    }

    #[test]
    fn maple_lightgun_pattern2_latches_spg_trigger_pos_and_offscreen_clears() {
        let mut machine = Machine::new_software(PowerOn::default());
        let mut dummy_irq = dc_holly::HollyIrq::default();
        // Configure standard 640x480 VGA SPG timing with VO_STARTX=168, VO_STARTY=40,
        // and external-trigger HBLANK_IN mode (SPG_HBLANK_INT[13:12] = 1).
        machine.pvr.write_reg(reg_offset::VO_STARTX, 168, &mut dummy_irq);
        machine.pvr.write_reg(reg_offset::VO_STARTY, (40 << 16) | 40, &mut dummy_irq);
        machine.pvr.write_reg(reg_offset::SPG_HBLANK_INT, 1 << 12, &mut dummy_irq);

        machine.set_device_kind(MaplePort::A, PortDeviceKind::LightGun);
        machine.set_lightgun(
            MaplePort::A,
            LightGunInput { x: 0.5, y: 0.25, on_screen: true, trigger: true, reload: false },
        );

        // Write Maple Pattern 2 (Light Gun arm) descriptor at Main RAM 0x0000_0100.
        write_slice_le(&mut machine.ram, 0x100, 4, 0x8000_0200);
        // Trigger Maple DMA via HOLLY registers (SB_MDSTAR=0x0C00_0100, SB_MDEN=1, SB_MDST=1).
        machine.holly.write_u32(0x005F_6C04, 0x0C00_0100);
        machine.holly.write_u32(0x005F_6C14, 1);
        machine.holly.write_u32(0x005F_6C18, 1);
        machine.service_holly_events();

        let trig = machine.pvr.read_reg(reg_offset::SPG_TRIGGER_POS);
        let h = trig & 0x3FF;
        let v = (trig >> 16) & 0x3FF;
        assert_eq!(h, 168 + 320); // 0.5 * 640
        assert_eq!(v, 40 + 120); // 0.25 * 480
        assert_ne!(machine.holly.irq.istnrm & istnrm::HBLANK_IN, 0);

        // Off-screen reload clears SPG_TRIGGER_POS to 0 (no beam hit).
        machine.holly.irq.istnrm = 0;
        machine.set_lightgun(
            MaplePort::A,
            LightGunInput { x: 0.5, y: 0.25, on_screen: true, trigger: false, reload: true },
        );
        machine.holly.write_u32(0x005F_6C18, 1);
        machine.service_holly_events();
        assert_eq!(machine.pvr.read_reg(reg_offset::SPG_TRIGGER_POS), 0);
        assert_eq!(machine.holly.irq.istnrm & istnrm::HBLANK_IN, 0);
    }

    #[test]
    fn ch2_dma_executes_immediately_in_fifo_order_before_store_queue_burst() {
        use forge_sh4::Bus;

        let mut machine = Machine::new_software(PowerOn::default());
        // Prepare a 64-byte Translucent list (Global + End-of-List) at Main RAM 0x0002_0000.
        write_slice_le(&mut machine.ram, 0x20000, 4, 0x828C_0002); // ParaType=4, ListType=2 (Translucent)
        write_slice_le(&mut machine.ram, 0x20020, 4, 0x0000_0000); // ParaType=0 (End of List)

        // Program DMAC Ch2 SAR2 + HOLLY SB_C2DSTAT/SB_C2DLEN and start CH2 DMA via SystemBus,
        // then immediately submit an Opaque Sprite Global via Store Queue in the same slice.
        machine.dmac2_sar = 0x8C02_0000;
        {
            let mut bus = SystemBus {
                ram: &mut machine.ram,
                holly: &mut machine.holly,
                pvr: &mut machine.pvr,
                aica: &mut machine.aica,
                maple: &mut machine.maple,
                gdrom: &mut machine.gdrom,
                bios: &mut machine.bios,
                extras: &mut machine.extras,
                external_bios: None,
                telemetry: &mut machine.telemetry,
                ta_word_buf: &mut machine.ta_word_buf,
                ta_word_len: &mut machine.ta_word_len,
                dirty_ram_ranges: &mut machine.dirty_ram_ranges,
                dmac2_sar: &mut machine.dmac2_sar,
                dmac2_completed: &mut machine.dmac2_completed,
                ch2_irq_nrm: &mut machine.ch2_irq_nrm,
                ch2_irq_err: &mut machine.ch2_irq_err,
                ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
                maple_irq_pending: &mut machine.maple_irq_pending,
                maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
                g2_irq_pending: &mut machine.g2_irq_pending,
                g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
                g2_pending_len: &mut machine.g2_pending_len,
                deferred_irq_at: u64::MAX,
                watch: None,
            };
            bus.write_u32(0x005F_6800, 0x1000_0000, 0); // SB_C2DSTAT = TA_FIFO_POLY
            bus.write_u32(0x005F_6804, 0x40, 1); // SB_C2DLEN = 64 bytes
            bus.write_u32(0x005F_6808, 1, 2); // SB_C2DST = 1 (deliver_at = 2 + 256 + 32 = 290)

            let mut opaque_sq = [0u8; 32];
            opaque_sq[0..4].copy_from_slice(&0xA082_0000u32.to_le_bytes()); // Opaque Sprite Global
            bus.store_queue_burst(0x1000_0000, &opaque_sq, 10);
            // CH2 completion IRQs stay masked until target cycle 290, then assert IRL6.
            assert_eq!(bus.next_event_cycle(), 290);
            assert_eq!(bus.irl_level_at(10), 15);
        }
        machine.cpu.cycles = 290;
        machine.service_holly_events();

        // CH2 DMA must have completed before the SQ burst, raising TA_TRANS_DONE (not TA_OPAQUE_DONE).
        assert_ne!(machine.holly.irq.istnrm & istnrm::PVR_CH2_DMA_DONE, 0);
        assert_ne!(machine.holly.irq.istnrm & istnrm::TA_TRANS_DONE, 0);
        assert_eq!(machine.holly.irq.istnrm & istnrm::TA_OPAQUE_DONE, 0);
        assert_eq!(machine.holly.sb_c2dst, 0);
        assert_eq!(machine.dmac2_sar, 0x8C02_0040);
    }

    #[test]
    fn savestate_roundtrips_ta_word_buf_dmac2_and_broadcast() {
        let mut a = Machine::new_software(PowerOn::default());
        a.broadcast = Broadcast::Pal;
        a.ta_word_buf[..12].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        a.ta_word_len = 12;
        a.dmac2_sar = 0x8C05_4320;
        a.dmac2_completed = true;
        let saved = a.save_state();

        let mut b = Machine::new_software(PowerOn::default());
        b.broadcast = Broadcast::Ntsc;
        b.ta_word_buf.fill(0xEE);
        b.ta_word_len = 28;
        b.dmac2_sar = 0;
        b.dmac2_completed = false;
        b.load_state(&saved).expect("load_state");

        assert_eq!(b.broadcast, Broadcast::Pal);
        assert_eq!(b.ta_word_len, 12);
        assert_eq!(&b.ta_word_buf[..12], &a.ta_word_buf[..12]);
        assert_eq!(b.dmac2_sar, 0x8C05_4320);
        assert!(b.dmac2_completed);
    }

    #[test]
    fn hle_boot_starts_tmu0_and_ticks_for_non_wince() {
        let mut machine = Machine::new_software(PowerOn::default());
        // Minimal SH-4 spin loop at 0x8C01_0000: `bra -2; nop` (0xAFFE, 0x0009).
        let bin = [0xFE, 0xAF, 0x09, 0x00];
        machine.load_binary(&bin, DiscIdentity::default()).expect("load_binary");

        assert_eq!(machine.cpu.onchip.tmu_tocr, 0);
        assert_eq!(machine.cpu.onchip.tmu_tstr, 0x01);
        assert_eq!(machine.cpu.onchip.tmu[0].tcor, 0xFFFF_FFFF);
        assert_eq!(machine.cpu.onchip.tmu[0].tcnt, 0xFFFF_FFFF);
        assert_eq!(machine.cpu.onchip.tmu[0].tcr, 0x0002);
        assert_eq!(machine.cpu.onchip.tmu[0].cycle_accum, 0);

        machine.run_frame();
        machine.cpu.onchip.sync_tmu(machine.cpu.cycles);
        assert!(
            machine.cpu.onchip.tmu[0].tcnt < 0xFFFF_FFFF,
            "TMU0 TCNT0 must decrement after HLE non-WinCE boot"
        );

        // WinCE HLE boot runs IP.BIN Bootstrap 1 itself and must keep TMU0 stopped.
        machine.reset();
        let wince_boot = BootResult {
            pc: 0x8C00_B800,
            sp: BOOT_INITIAL_SP,
            sr: BOOT_INITIAL_SR,
            fpscr: BOOT_INITIAL_FPSCR,
            vbr: BOOT_INITIAL_VBR,
            binary_len: 0x001A_0000,
            is_wince: true,
            descrambled: false,
            g1_dma_end_addr: Some(0x0C1B_0000),
            identity: None,
        };
        machine.apply_boot_result(&wince_boot);
        assert_eq!(machine.cpu.onchip.tmu_tstr, 0);
        assert_eq!(machine.cpu.onchip.tmu[0].tcr, 0);
        assert_eq!(machine.holly.sb_gdstard, 0x0C1B_0000);
        assert_eq!(machine.holly.sb_gdlend, 0x001A_0000);
    }

    #[test]
    fn cable_auto_resolves_ntsc_vga_pal_composite_and_non_vga_composite() {
        // 1. NTSC + VGA-capable disc (peripherals bit 4 set) -> CableType::Vga (PDTRA[9:8] = 0b00)
        let mut machine = Machine::new_software(PowerOn::default());
        assert_eq!(machine.power_on.cable, CableType::Auto);
        machine.gdrom.set_identity(DiscIdentity {
            area_symbols: "U".into(),
            peripherals: "0799A10".into(),
            ..DiscIdentity::default()
        });
        machine.reset();
        assert_eq!(machine.broadcast, Broadcast::Ntsc);
        assert_eq!(machine.cable, CableType::Vga);
        assert_eq!(machine.cpu.onchip.pctra, 0x000A_0000);
        assert_eq!(machine.cpu.onchip.pdtra_ext_val, 0x0000);
        assert_eq!(machine.aica.vreg(), 0);

        // 2. PAL disc (Europe) -> CableType::Composite (PDTRA[9:8] = 0b11), even if VGA bit is set
        machine.gdrom.set_identity(DiscIdentity {
            area_symbols: "E".into(),
            peripherals: "0799A10".into(),
            ..DiscIdentity::default()
        });
        machine.reset();
        assert_eq!(machine.broadcast, Broadcast::Pal);
        assert_eq!(machine.cable, CableType::Composite);
        assert_eq!(machine.cpu.onchip.pdtra_ext_val, 0x0300);
        assert_eq!(machine.aica.vreg(), 3);

        // 3. NTSC + non-VGA disc (peripherals bit 4 cleared) -> CableType::Composite (PDTRA[9:8] = 0b11)
        machine.gdrom.set_identity(DiscIdentity {
            area_symbols: "U".into(),
            peripherals: "0799A00".into(),
            ..DiscIdentity::default()
        });
        machine.reset();
        assert_eq!(machine.broadcast, Broadcast::Ntsc);
        assert_eq!(machine.cable, CableType::Composite);
        assert_eq!(machine.cpu.onchip.pdtra_ext_val, 0x0300);
        assert_eq!(machine.aica.vreg(), 3);

        // 4. Savestate preserves resolved cable + pdtra_ext_val even onto explicit-VGA machine
        let saved = machine.save_state();
        let mut other =
            Machine::new_software(PowerOn { cable: CableType::Vga, ..PowerOn::default() });
        assert_eq!(other.cable, CableType::Vga);
        assert_eq!(other.cpu.onchip.pdtra_ext_val, 0x0000);
        other.load_state(&saved).expect("load_state");
        assert_eq!(other.cable, CableType::Composite);
        assert_eq!(other.cpu.onchip.pdtra_ext_val, 0x0300);

        // 5. Explicit CableType::Vga override stays Vga even on PAL
        let mut forced_vga =
            Machine::new_software(PowerOn { cable: CableType::Vga, ..PowerOn::default() });
        forced_vga.gdrom.set_identity(DiscIdentity {
            area_symbols: "E".into(),
            peripherals: "0799A00".into(),
            ..DiscIdentity::default()
        });
        forced_vga.reset();
        assert_eq!(forced_vga.broadcast, Broadcast::Pal);
        assert_eq!(forced_vga.cable, CableType::Vga);
        assert_eq!(forced_vga.cpu.onchip.pdtra_ext_val, 0x0000);
    }

    #[test]
    fn hle_reset_initializes_dmaor_and_ch2_sync_dmac_prevents_sar2_clobber() {
        let mut machine = Machine::new_software(PowerOn::default());
        assert_eq!(
            machine.cpu.onchip.dmaor, 0x8201,
            "HLE reset must initialize DMAOR = 0x8201 for KOS pvr_dma_transfer"
        );

        // Simulate CH2 DMA #1 completing inside a CPU slice (dmac2_completed = true,
        // dmac2_sar = 0x8C02_0040), followed immediately by guest writing new SAR2 = 0x8C05_0000
        // before the slice ends and service_holly_events() runs.
        machine.cpu.onchip.dmac[2].sar = 0x8C02_0000;
        machine.cpu.onchip.dmac[2].dmatcr = 2;
        machine.cpu.onchip.dmac[2].chcr = 0x12C1;
        machine.dmac2_sar = 0x8C02_0040;
        machine.dmac2_completed = true;

        // Guest program at 0x8C01_0000 writes 0x8C05_0000 to SAR2 (0xFFA0_0020) and sleeps.
        //   0x8C01_0000: mov.l @(8, pc), r0   (0xD002 -> 0x8C01_000C = 0xFFA0_0020)
        //   0x8C01_0002: mov.l @(12, pc), r1  (0xD103 -> 0x8C01_0010 = 0x8C05_0000)
        //   0x8C01_0004: mov.l r1, @r0        (0x2012)
        //   0x8C01_0006: sleep                (0x001B)
        let code: [u16; 4] = [0xD002, 0xD103, 0x2012, 0x001B];
        for (i, w) in code.iter().enumerate() {
            write_slice_le(&mut machine.ram, 0x1_0000 + i * 2, 2, u32::from(*w));
        }
        write_slice_le(&mut machine.ram, 0x1_000C, 4, 0xFFA0_0020);
        write_slice_le(&mut machine.ram, 0x1_0010, 4, 0x8C05_0000);
        machine.cpu.pc = 0x8C01_0000;
        machine.cpu.set_sr(BOOT_INITIAL_SR);
        {
            let mut bus = SystemBus {
                ram: &mut machine.ram,
                holly: &mut machine.holly,
                pvr: &mut machine.pvr,
                aica: &mut machine.aica,
                maple: &mut machine.maple,
                gdrom: &mut machine.gdrom,
                bios: &mut machine.bios,
                extras: &mut machine.extras,
                external_bios: None,
                telemetry: &mut machine.telemetry,
                ta_word_buf: &mut machine.ta_word_buf,
                ta_word_len: &mut machine.ta_word_len,
                dirty_ram_ranges: &mut machine.dirty_ram_ranges,
                dmac2_sar: &mut machine.dmac2_sar,
                dmac2_completed: &mut machine.dmac2_completed,
                ch2_irq_nrm: &mut machine.ch2_irq_nrm,
                ch2_irq_err: &mut machine.ch2_irq_err,
                ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
                maple_irq_pending: &mut machine.maple_irq_pending,
                maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
                g2_irq_pending: &mut machine.g2_irq_pending,
                g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
                g2_pending_len: &mut machine.g2_pending_len,
                deferred_irq_at: u64::MAX,
                watch: None,
            };
            machine.cpu.run(&mut bus, 32);
        }
        // End-of-slice service_holly_events() must NOT clobber SAR2 back to 0x8C02_0040!
        machine.service_holly_events();
        assert_eq!(machine.cpu.onchip.dmac[2].sar, 0x8C05_0000);
        assert_eq!(machine.dmac2_sar, 0x8C05_0000);
        assert!(!machine.dmac2_completed);
        assert_ne!(
            machine.cpu.onchip.dmac[2].chcr & 2,
            0,
            "previous completion TE flag must have been flushed before guest SAR2 write"
        );
    }

    #[test]
    fn maple_dma_defers_sb_mdst_clear_and_irq_until_target_cycle() {
        use forge_sh4::Bus;

        let mut machine = Machine::new_software(PowerOn::default());
        // Enable Maple DMA (SB_MDEN = 1) and point SB_MDSTAR at 0x0C02_0000.
        machine.holly.write_u32(0x005F_6C14, 1);
        machine.holly.write_u32(0x005F_6C04, 0x0C02_0000);
        // Single end-of-list DEVINFO descriptor on Port A writing response to 0x0C02_0400.
        write_slice_le(&mut machine.ram, 0x2_0000, 4, 0x8000_0000);
        write_slice_le(&mut machine.ram, 0x2_0004, 4, 0x0C02_0400);
        write_slice_le(&mut machine.ram, 0x2_0008, 4, (0x20 << 8) | 0x01); // DEVINFO
        machine.holly.irq.iml6nrm = istnrm::MAPLE_DMA_DONE;

        {
            let mut bus = SystemBus {
                ram: &mut machine.ram,
                holly: &mut machine.holly,
                pvr: &mut machine.pvr,
                aica: &mut machine.aica,
                maple: &mut machine.maple,
                gdrom: &mut machine.gdrom,
                bios: &mut machine.bios,
                extras: &mut machine.extras,
                external_bios: None,
                telemetry: &mut machine.telemetry,
                ta_word_buf: &mut machine.ta_word_buf,
                ta_word_len: &mut machine.ta_word_len,
                dirty_ram_ranges: &mut machine.dirty_ram_ranges,
                dmac2_sar: &mut machine.dmac2_sar,
                dmac2_completed: &mut machine.dmac2_completed,
                ch2_irq_nrm: &mut machine.ch2_irq_nrm,
                ch2_irq_err: &mut machine.ch2_irq_err,
                ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
                maple_irq_pending: &mut machine.maple_irq_pending,
                maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
                g2_irq_pending: &mut machine.g2_irq_pending,
                g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
                g2_pending_len: &mut machine.g2_pending_len,
                deferred_irq_at: u64::MAX,
                watch: None,
            };
            bus.write_u32(0x005F_6C18, 1, 100); // SB_MDST = 1 at cycle 100
            // Immediately after SB_MDST = 1: busy, IRQ deferred until cycle 100_100.
            assert_eq!(bus.read_u32(0x005F_6C18, 150), 1);
            assert_eq!(bus.next_event_cycle(), 100_100);
            assert_eq!(bus.irl_level_at(150), 15);
            assert_eq!(bus.irl_level_at(100_100), 9); // IRL6 -> 15 - 6 = 9
            // At target cycle 100_100, reading SB_MDST flushes completion -> 0 + MAPLE_DMA_DONE.
            assert_eq!(bus.read_u32(0x005F_6C18, 100_100), 0);
        }
        assert_ne!(machine.holly.irq.istnrm & istnrm::MAPLE_DMA_DONE, 0);
        assert!(!machine.maple_irq_pending);

        // Verify savestate v5 roundtrips pending Maple DMA completion.
        machine.maple_irq_pending = true;
        machine.maple_irq_deliver_at = 54321;
        let saved = machine.save_state();
        let mut restored = Machine::new_software(PowerOn::default());
        restored.load_state(&saved).expect("load_state");
        assert!(restored.maple_irq_pending);
        assert_eq!(restored.maple_irq_deliver_at, 54321);
    }

    #[test]
    fn run_frame_clamps_cpu_slice_to_exact_pvr_spg_irq_cycle() {
        let mut machine =
            Machine::new_software(PowerOn { cpu: CpuMode::Interpreter, ..PowerOn::default() });
        let mut dummy_irq = dc_holly::HollyIrq::default();
        // Scanline 1 fires VBLANK_OUT at exactly 6355 SH-4 cycles (not a 4096 multiple).
        machine.pvr.write_reg(reg_offset::SPG_LOAD, (524 << 16) | 857, &mut dummy_irq);
        machine.pvr.write_reg(reg_offset::SPG_VBLANK_INT, (1 << 16) | 480, &mut dummy_irq);
        machine.holly.irq.iml6nrm = istnrm::VBLANK_OUT;

        // Tight counting loop at 0x8C01_0000: add #1, r0; bra -6; nop (3 insns/iter).
        let loop_code: [u16; 3] = [0x7001, 0xAFFD, 0x0009];
        for (i, &w) in loop_code.iter().enumerate() {
            write_slice_le(&mut machine.ram, 0x1_0000 + i * 2, 2, u32::from(w));
        }
        // IRQ handler at VBR + 0x600 (0x8C00_FA00): mov.l r0, @r1; bra -2; nop.
        let isr_code: [u16; 3] = [0x2102, 0xAFFE, 0x0009];
        for (i, &w) in isr_code.iter().enumerate() {
            write_slice_le(&mut machine.ram, 0x0_FA00 + i * 2, 2, u32::from(w));
        }
        machine.cpu.pc = 0x8C01_0000;
        machine.cpu.vbr = BOOT_INITIAL_VBR;
        machine.cpu.set_sr(0x6000_0000); // MD=1, RB=1, BL=0, IMASK=0 (shares bank 1 with ISR)
        machine.cpu.r[0] = 0;
        machine.cpu.r[1] = 0x8C02_0000;

        machine.run_frame();
        let iters = read_slice_le(&machine.ram, 0x2_0000, 4);
        // Without clamping, VBLANK_OUT would wait for slice 2 (8192 cycles -> >2048 iters).
        // With clamping to next_irq_cycle() (6355 cycles), delivery lands within one block.
        assert!(iters > 0, "VBLANK_OUT ISR must have fired");
        let approx_cycles = u64::from(iters) * 3;
        assert!(
            approx_cycles <= 6450,
            "VBLANK_OUT fired too late: {iters} iters (~{approx_cycles} cycles, expected <= 6450)"
        );
    }

    #[test]
    fn g2_dma_defers_completion_and_roundtrips_savestate() {
        use forge_sh4::Bus;

        let mut machine = Machine::new_software(PowerOn::default());
        for i in 0..1024usize {
            machine.ram[0x3_0000 + i] = (i & 0xFF) as u8;
        }
        machine.holly.irq.iml6nrm = istnrm::AICA_DMA_DONE;

        {
            let mut bus = SystemBus {
                ram: &mut machine.ram,
                holly: &mut machine.holly,
                pvr: &mut machine.pvr,
                aica: &mut machine.aica,
                maple: &mut machine.maple,
                gdrom: &mut machine.gdrom,
                bios: &mut machine.bios,
                extras: &mut machine.extras,
                external_bios: None,
                telemetry: &mut machine.telemetry,
                ta_word_buf: &mut machine.ta_word_buf,
                ta_word_len: &mut machine.ta_word_len,
                dirty_ram_ranges: &mut machine.dirty_ram_ranges,
                dmac2_sar: &mut machine.dmac2_sar,
                dmac2_completed: &mut machine.dmac2_completed,
                ch2_irq_nrm: &mut machine.ch2_irq_nrm,
                ch2_irq_err: &mut machine.ch2_irq_err,
                ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
                maple_irq_pending: &mut machine.maple_irq_pending,
                maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
                g2_irq_pending: &mut machine.g2_irq_pending,
                g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
                g2_pending_len: &mut machine.g2_pending_len,
                deferred_irq_at: u64::MAX,
                watch: None,
            };
            // Program AICA G2 DMA ch0: 1024 bytes RAM 0x0C03_0000 -> Wave RAM 0x0080_1000.
            bus.write_u32(0x005F_7800, 0x0080_1000, 100); // SB_ADSTAG
            bus.write_u32(0x005F_7804, 0x0C03_0000, 100); // SB_ADSTAR
            bus.write_u32(0x005F_7808, 0x8000_0400, 100); // SB_ADLEN (1024B + auto-disable)
            bus.write_u32(0x005F_780C, 0, 100); // SB_ADDIR (RAM -> AICA)
            bus.write_u32(0x005F_7814, 1, 100); // SB_ADEN = 1
            bus.write_u32(0x005F_7818, 1, 200); // SB_ADST = 1 at cycle 200 -> due at 200 + 10240 = 10440

            assert_eq!(bus.read_u32(0x005F_7818, 300), 1);
            assert_eq!(bus.next_event_cycle(), 10_440);
            assert_eq!(bus.irl_level_at(300), 15);
            assert_eq!(bus.irl_level_at(10_440), 9); // IRL6 -> 15 - 6 = 9
            // Reading SB_ADST at/after due cycle flushes completion -> 0 + AICA_DMA_DONE.
            assert_eq!(bus.read_u32(0x005F_7818, 10_440), 0);
        }

        assert_ne!(machine.holly.irq.istnrm & istnrm::AICA_DMA_DONE, 0);
        assert_eq!(machine.holly.g2_dma[0].en, 0); // bit 31 auto-disable honored
        assert_eq!(machine.holly.g2_dma[0].lend, 1024);
        assert_eq!(&machine.aica.wave_ram()[0x1000..0x1010], &machine.ram[0x3_0000..0x3_0010]);
        assert!(!machine.g2_irq_pending[0]);

        // Verify savestate v6 roundtrips pending G2 DMA completion state.
        machine.g2_irq_pending[0] = true;
        machine.g2_irq_deliver_at[0] = 98_765;
        machine.g2_pending_len[0] = 4096;
        let saved = machine.save_state();
        let mut restored = Machine::new_software(PowerOn::default());
        restored.load_state(&saved).expect("load_state");
        assert!(restored.g2_irq_pending[0]);
        assert_eq!(restored.g2_irq_deliver_at[0], 98_765);
        assert_eq!(restored.g2_pending_len[0], 4096);
    }

    #[test]
    fn hle_video_defaults_configure_post_ipl_rgb0888_at_vram_0x200000() {
        let machine = Machine::new_software(PowerOn::default());
        assert_eq!(machine.pvr.read_reg(reg_offset::FB_R_SOF1), 0x0020_0000);
        assert_eq!(machine.pvr.read_reg(reg_offset::FB_R_SOF2), 0x0020_0000);
        assert_eq!(machine.pvr.read_reg(reg_offset::FB_R_CTRL), 0x0000_000D);
        assert_eq!(
            machine.pvr.read_reg(reg_offset::FB_R_SIZE),
            (1u32 << 20) | (479u32 << 10) | 639u32
        );
    }

    #[test]
    fn system_bus_requests_immediate_jit_invalidation_when_ram_dirtied() {
        use forge_sh4::Bus;

        let mut machine = Machine::new_software(PowerOn::default());
        let bus = SystemBus {
            ram: &mut machine.ram,
            holly: &mut machine.holly,
            pvr: &mut machine.pvr,
            aica: &mut machine.aica,
            maple: &mut machine.maple,
            gdrom: &mut machine.gdrom,
            bios: &mut machine.bios,
            extras: &mut machine.extras,
            external_bios: None,
            telemetry: &mut machine.telemetry,
            ta_word_buf: &mut machine.ta_word_buf,
            ta_word_len: &mut machine.ta_word_len,
            dirty_ram_ranges: &mut machine.dirty_ram_ranges,
            dmac2_sar: &mut machine.dmac2_sar,
            dmac2_completed: &mut machine.dmac2_completed,
            ch2_irq_nrm: &mut machine.ch2_irq_nrm,
            ch2_irq_err: &mut machine.ch2_irq_err,
            ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
            maple_irq_pending: &mut machine.maple_irq_pending,
            maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
            g2_irq_pending: &mut machine.g2_irq_pending,
            g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
            g2_pending_len: &mut machine.g2_pending_len,
            deferred_irq_at: u64::MAX,
            watch: None,
        };
        assert!(!bus.needs_jit_invalidation());
        bus.dirty_ram_ranges.push((MAIN_RAM_BASE + 0x14_0000, 2048));
        assert!(bus.needs_jit_invalidation());
    }

    #[test]
    fn g2_dma_aden_clear_preserves_inflight_completion_and_blocks_disabled_start() {
        use forge_sh4::Bus;

        let mut machine = Machine::new_software(PowerOn::default());
        machine.holly.irq.iml6nrm = istnrm::AICA_DMA_DONE;
        {
            let mut bus = SystemBus {
                ram: &mut machine.ram,
                holly: &mut machine.holly,
                pvr: &mut machine.pvr,
                aica: &mut machine.aica,
                maple: &mut machine.maple,
                gdrom: &mut machine.gdrom,
                bios: &mut machine.bios,
                extras: &mut machine.extras,
                external_bios: None,
                telemetry: &mut machine.telemetry,
                ta_word_buf: &mut machine.ta_word_buf,
                ta_word_len: &mut machine.ta_word_len,
                dirty_ram_ranges: &mut machine.dirty_ram_ranges,
                dmac2_sar: &mut machine.dmac2_sar,
                dmac2_completed: &mut machine.dmac2_completed,
                ch2_irq_nrm: &mut machine.ch2_irq_nrm,
                ch2_irq_err: &mut machine.ch2_irq_err,
                ch2_irq_deliver_at: &mut machine.ch2_irq_deliver_at,
                maple_irq_pending: &mut machine.maple_irq_pending,
                maple_irq_deliver_at: &mut machine.maple_irq_deliver_at,
                g2_irq_pending: &mut machine.g2_irq_pending,
                g2_irq_deliver_at: &mut machine.g2_irq_deliver_at,
                g2_pending_len: &mut machine.g2_pending_len,
                deferred_irq_at: u64::MAX,
                watch: None,
            };

            // 1. Writing SB_ADST = 1 while SB_ADEN == 0 must be ignored (never wedge st = 1).
            bus.write_u32(0x005F_7814, 0, 50); // SB_ADEN = 0
            bus.write_u32(0x005F_7818, 1, 50); // SB_ADST = 1
            assert_eq!(bus.read_u32(0x005F_7818, 60), 0);
            assert_eq!(bus.next_event_cycle(), u64::MAX);

            // 2. Start a 2048-byte G2 DMA with bit 31 = 0, then immediately clear SB_ADEN = 0
            // (matching audio64.drv in THPS / NBA Hoopz). Transfer must still finish at due cycle.
            bus.write_u32(0x005F_7800, 0x0080_2000, 100); // SB_ADSTAG
            bus.write_u32(0x005F_7804, 0x0C04_0000, 100); // SB_ADSTAR
            bus.write_u32(0x005F_7808, 0x0000_0800, 100); // SB_ADLEN (2048B, bit 31 = 0)
            bus.write_u32(0x005F_780C, 0, 100); // SB_ADDIR
            bus.write_u32(0x005F_7814, 1, 100); // SB_ADEN = 1
            bus.write_u32(0x005F_7818, 1, 100); // SB_ADST = 1 -> due at 100 + 20480 = 20580
            bus.write_u32(0x005F_7814, 0, 150); // SB_ADEN = 0 while in flight

            assert_eq!(bus.read_u32(0x005F_7814, 200), 0);
            assert_eq!(bus.read_u32(0x005F_7818, 200), 1);
            assert_eq!(bus.next_event_cycle(), 20_580);
            assert_eq!(bus.irl_level_at(20_580), 9); // IRL6 asserted at due cycle
            assert_eq!(bus.read_u32(0x005F_7818, 20_580), 0);
        }
        assert_ne!(machine.holly.irq.istnrm & istnrm::AICA_DMA_DONE, 0);
        assert_eq!(machine.holly.g2_dma[0].lend, 2048);
        assert_eq!(machine.holly.g2_dma[0].st, 0);
        assert!(!machine.g2_irq_pending[0]);
    }

    #[test]
    fn reboot_reloads_binary_and_bios_reboot_syscall_restarts_execution() {
        let mut machine = Machine::new_software(PowerOn::default());
        // Simple SH-4 binary at 0x8C01_0000: mov #42, r0; bra -2; nop
        let prog = [0x2A, 0xE0, 0xFE, 0xAF, 0x09, 0x00];
        let id = DiscIdentity::default();
        machine.load_binary(&prog, id).expect("load_binary");

        // Run a frame, mutate RAM/PC, then reboot: must restore PC=0x8C01_0000 and prog bytes.
        machine.run_frame();
        assert_eq!(machine.cpu.r[0], 42);
        machine.ram[0x0001_0000..0x0001_0006].fill(0);
        machine.cpu.r[0] = 0;

        machine.reboot().expect("reboot");
        assert_eq!(machine.cpu.pc, 0x8C01_0000);
        assert_eq!(&machine.ram[0x0001_0000..0x0001_0006], &prog);
        machine.run_frame();
        assert_eq!(machine.cpu.r[0], 42);

        // Simulated BIOS reboot syscall flag must also cleanly reboot during run_frame().
        machine.bios.reboot_requested = true;
        machine.cpu.r[0] = 0;
        machine.run_frame();
        assert!(!machine.bios.reboot_requested);
        assert_eq!(machine.cpu.pc, 0x8C01_0000);
        assert_eq!(&machine.ram[0x0001_0000..0x0001_0006], &prog);
    }
}
