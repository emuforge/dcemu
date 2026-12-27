//! Full Sega Dreamcast machine core assembling `forge-sh4`, `dc-holly`,
//! `dc-pvr`, `dc-aica`, `dc-maple`, `dc-gdrom`, and `dc-bios`.
//!
//! `dc-core` never depends on `extras/*` or `ash`/Vulkan directly:
//! - Graphics backends plug in through [`dc_bus::PvrBackend`].
//! - Optional extras plug in through [`dc_bus::ExtraHooks`] (all `None` by
//!   default for zero overhead).
#![forbid(unsafe_code)]

pub mod identify;

use dc_aica::Aica;
use dc_bios::Bios;
use dc_bus::clock::{SH4_CYCLES_PER_NTSC_FRAME, SH4_CYCLES_PER_PAL_FRAME};
use dc_bus::config::{Broadcast, PowerOn, PvrRenderConfig, Region};
use dc_bus::extras::ExtraHooks;
use dc_bus::irq::IrqController;
use dc_bus::map::{
    AICA_RAM_BASE, AICA_RAM_END, AICA_REG_BASE, AICA_REG_END, AICA_RTC_BASE, AICA_RTC_END,
    BIOS_BASE, BIOS_SIZE, FLASH_BASE, FLASH_END, FLASH_SIZE, G1_DMA_BASE, G1_DMA_END, GDROM_BASE,
    GDROM_END, HOLLY_BASE, HOLLY_END, MAIN_RAM_AREA_END, MAIN_RAM_BASE, MAIN_RAM_SIZE, MAPLE_BASE,
    MAPLE_END, PHYS_MASK, PVR_PALETTE_BASE, PVR_PALETTE_END, PVR_REG_BASE, PVR_REG_END,
    TA_POLY_FIFO_BASE, TA_POLY_FIFO_END, VRAM_32_BASE, VRAM_32_END, VRAM_64_BASE, VRAM_64_END,
    VRAM_SIZE,
};
use dc_bus::traits::{
    AicaInterface, BiosInterface, ControllerInput, DiscIdentity, GdromDrive, MapleBusInterface,
    MaplePort, PvrBackend, PvrFrame, RumbleState,
};
use dc_gdrom::Gdrom;
use dc_holly::Holly;
use dc_maple::MapleBus;
use dc_pvr::{Pvr, SoftwarePvrBackend, vram_64_to_32_offset};
use forge_sh4::Sh4;
use forge_state::{StateIo, Stateful};

/// Complete Sega Dreamcast hardware machine.
pub struct Machine {
    /// Hitachi SH-4 main processor (`200 MHz`).
    pub cpu: Sh4,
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
    /// Power-on settings snapshot.
    pub power_on: PowerOn,
    /// Resolved broadcast mode (`Ntsc`, `Pal`, or `Pal60`).
    pub broadcast: Broadcast,
    /// Zero-cost optional extra plug points (all `None` by default).
    pub extras: ExtraHooks,
    /// Total video frames completed since power-on.
    pub frame_count: u64,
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
        let mut machine = Self {
            cpu: Sh4::new(),
            ram: vec![0; MAIN_RAM_SIZE],
            holly: Holly::new(),
            pvr: Pvr::new(pvr_backend),
            aica: Aica::new(),
            maple: MapleBus::new(power_on.port_a_vmu, power_on.port_b_vmu, power_on.rumble_pack),
            gdrom: Gdrom::new(),
            bios: Bios::new(),
            power_on,
            broadcast,
            extras: ExtraHooks::default(),
            frame_count: 0,
        };
        machine.pvr.backend.set_config(power_on.render);
        machine.gdrom.set_speed(power_on.disc_speed);
        machine.reset();
        machine
    }

    /// Creates a new machine using the exact 1x software reference PowerVR2 renderer.
    #[must_use]
    pub fn new_software(power_on: PowerOn) -> Self {
        Self::new(power_on, Box::new(SoftwarePvrBackend::new()))
    }

    /// Resets the Dreamcast console to power-on state while preserving persistent
    /// VMU flash images and mounted media.
    pub fn reset(&mut self) {
        self.cpu.reset();
        self.ram.fill(0);
        self.holly.reset();
        self.bios.init_flash(
            &mut self.holly.flash,
            self.power_on.region,
            self.broadcast,
            self.power_on.cable,
            self.power_on.language,
        );
        self.pvr.reset();
        self.aica.reset();
        self.maple.reset();
        self.gdrom.reset();
        self.bios.reset();
        // Wire Dreamcast video cable type onto SH-4 BSC PDTRA[9:8].
        self.cpu.onchip.pdtra = self.power_on.cable.pdtra_bits() << 8;
        self.frame_count = 0;
    }

    /// Loads a standalone binary (`.bin` / `.elf`) into Main RAM at `0x0C01_0000`
    /// (`0x8C01_0000` P1 cached) and sets `PC` to the entry point.
    ///
    /// # Errors
    /// Returns an error if `bytes` is empty or exceeds available Main RAM.
    pub fn load_binary(&mut self, bytes: &[u8], identity: DiscIdentity) -> Result<(), String> {
        const LOAD_OFFSET: usize = 0x0001_0000;
        if bytes.is_empty() {
            return Err("executable is empty".into());
        }
        if LOAD_OFFSET + bytes.len() > MAIN_RAM_SIZE {
            return Err("executable exceeds 16 MiB Dreamcast Main RAM".into());
        }
        self.reset();
        self.ram[LOAD_OFFSET..LOAD_OFFSET + bytes.len()].copy_from_slice(bytes);
        self.cpu.pc = 0x8C01_0000;
        self.cpu.r[15] = 0x8CFF_FF00;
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

    /// Returns Puru Puru rumble intensity for Maple port `port`.
    #[must_use]
    pub fn rumble(&self, port: MaplePort) -> RumbleState {
        self.maple.rumble(port)
    }

    /// Runs the Dreamcast hardware for one complete video frame.
    pub fn run_frame(&mut self) {
        let budget = match self.broadcast {
            Broadcast::Pal => SH4_CYCLES_PER_PAL_FRAME,
            Broadcast::Auto | Broadcast::Ntsc | Broadcast::Pal60 => SH4_CYCLES_PER_NTSC_FRAME,
        };
        let target = self.cpu.cycles.wrapping_add(budget);
        // Step in modest slices so SPG/AICA/GD-ROM stay tightly coupled.
        const SLICE: u64 = 4096;
        while self.cpu.cycles < target {
            let chunk = SLICE.min(target - self.cpu.cycles);
            let mut bus = SystemBus {
                ram: &mut self.ram,
                holly: &mut self.holly,
                pvr: &mut self.pvr,
                aica: &mut self.aica,
                maple: &mut self.maple,
                gdrom: &mut self.gdrom,
                bios: &mut self.bios,
            };
            self.cpu.run(&mut bus, chunk);
            let now = self.cpu.cycles;
            self.pvr.step_to(now, &mut self.holly.irq);
            self.aica.step_to(now, &mut self.holly.irq);
            self.gdrom.step_to(now, &mut self.holly.irq);
        }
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
        // Validate the stream first before mutating live state.
        let mut check = StateIo::load(bytes.to_vec());
        let mut probe = Self::new_software(self.power_on);
        probe.state(&mut check);
        if let Some(err) = check.failed() {
            return Err(format!("invalid dcemu savestate: {err}"));
        }
        dc_bus::state::load_bytes(self, bytes.to_vec())
    }
}

impl Stateful for Machine {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"DCEM", 1, |io, _v| {
            self.cpu.state(io);
            self.ram.state(io);
            self.holly.state(io);
            self.pvr.state(io);
            self.aica.state(io);
            self.maple.state(io);
            self.gdrom.state(io);
            self.bios.state(io);
            self.frame_count.state(io);
        });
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
}

impl SystemBus<'_> {
    fn read_le(&mut self, addr: u32, size: u32, at: u64) -> u32 {
        let p = addr & PHYS_MASK;
        if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
            let off = (p as usize) & (MAIN_RAM_SIZE - 1);
            return read_slice_le(self.ram, off, size);
        }
        if p < BIOS_BASE + BIOS_SIZE as u32 {
            return read_slice_le(self.bios.rom(), p as usize, size);
        }
        if (FLASH_BASE..=FLASH_END).contains(&p) {
            let off = (p - FLASH_BASE) as usize & (FLASH_SIZE - 1);
            return read_slice_le(&self.holly.flash, off, size);
        }
        if (VRAM_32_BASE..=VRAM_32_END).contains(&p) {
            let off = (p as usize) & (VRAM_SIZE - 1);
            return read_slice_le(&self.pvr.vram, off, size);
        }
        if (VRAM_64_BASE..=VRAM_64_END).contains(&p) {
            let off = vram_64_to_32_offset(p - VRAM_64_BASE);
            return read_slice_le(&self.pvr.vram, off, size);
        }
        if (AICA_RAM_BASE..=AICA_RAM_END).contains(&p) {
            let off = (p - AICA_RAM_BASE) as usize;
            return read_slice_le(self.aica.wave_ram(), off, size);
        }
        if (HOLLY_BASE..=HOLLY_END).contains(&p)
            || (MAPLE_BASE..=MAPLE_END).contains(&p)
            || (G1_DMA_BASE..=G1_DMA_END).contains(&p)
        {
            return self.holly.read_u32(p);
        }
        if (GDROM_BASE..=GDROM_END).contains(&p) {
            return self.gdrom.read_reg(p - GDROM_BASE, size, at);
        }
        if (PVR_REG_BASE..=PVR_REG_END).contains(&p) {
            return self.pvr.read_reg(p - PVR_REG_BASE);
        }
        if (PVR_PALETTE_BASE..=PVR_PALETTE_END).contains(&p) {
            let idx = ((p - PVR_PALETTE_BASE) as usize) >> 2;
            return self.pvr.palette[idx & 0x3FF];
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
        let p = addr & PHYS_MASK;
        if (MAIN_RAM_BASE..=MAIN_RAM_AREA_END).contains(&p) {
            let off = (p as usize) & (MAIN_RAM_SIZE - 1);
            write_slice_le(self.ram, off, size, val);
            return;
        }
        if (VRAM_32_BASE..=VRAM_32_END).contains(&p) {
            let off = (p as usize) & (VRAM_SIZE - 1);
            write_slice_le(&mut self.pvr.vram, off, size, val);
            self.pvr.backend.on_vram_write(off as u32, size);
            return;
        }
        if (VRAM_64_BASE..=VRAM_64_END).contains(&p) {
            let off = vram_64_to_32_offset(p - VRAM_64_BASE);
            write_slice_le(&mut self.pvr.vram, off, size, val);
            self.pvr.backend.on_vram_write(off as u32, size);
            return;
        }
        if (AICA_RAM_BASE..=AICA_RAM_END).contains(&p) {
            let off = (p - AICA_RAM_BASE) as usize;
            write_slice_le(self.aica.wave_ram_mut(), off, size, val);
            return;
        }
        if (HOLLY_BASE..=HOLLY_END).contains(&p)
            || (MAPLE_BASE..=MAPLE_END).contains(&p)
            || (G1_DMA_BASE..=G1_DMA_END).contains(&p)
        {
            self.holly.write_u32(p, val);
            if p == 0x005F_6C18 && (val & 1) != 0 && self.holly.sb_mden != 0 {
                self.maple.process_dma(self.holly.sb_mdstar, self.ram, &mut self.holly.irq);
                self.holly.sb_mdst = 0;
            }
            return;
        }
        if (GDROM_BASE..=GDROM_END).contains(&p) {
            self.gdrom.write_reg(p - GDROM_BASE, size, val, at, &mut self.holly.irq);
            return;
        }
        if (PVR_REG_BASE..=PVR_REG_END).contains(&p) {
            self.pvr.write_reg(p - PVR_REG_BASE, val, &mut self.holly.irq);
            return;
        }
        if (PVR_PALETTE_BASE..=PVR_PALETTE_END).contains(&p) {
            let idx = ((p - PVR_PALETTE_BASE) as usize) >> 2;
            self.pvr.palette[idx & 0x3FF] = val;
            return;
        }
        if (AICA_REG_BASE..=AICA_REG_END).contains(&p) {
            self.aica.write_reg(p - AICA_REG_BASE, size, val, at);
            return;
        }
        if (AICA_RTC_BASE..=AICA_RTC_END).contains(&p) {
            self.aica.write_rtc(p - AICA_RTC_BASE, val);
        }
    }
}

impl forge_sh4::Bus for SystemBus<'_> {
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.read_le(addr, 1, at) as u8
    }

    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.read_le(addr, 2, at) as u16
    }

    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.read_le(addr, 4, at)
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

    fn store_queue_burst(&mut self, addr: u32, data: &[u8; 32], at: u64) {
        let p = addr & PHYS_MASK;
        if (TA_POLY_FIFO_BASE..=TA_POLY_FIFO_END).contains(&p) {
            self.pvr.submit_ta_packet(data, &mut self.holly.irq);
            return;
        }
        for (idx, chunk) in data.as_chunks::<4>().0.iter().enumerate() {
            let word = u32::from_le_bytes(*chunk);
            self.write_u32(addr.wrapping_add((idx as u32) * 4), word, at);
        }
    }

    fn irl_level(&self) -> u8 {
        self.holly.irq.sh4_irl()
    }

    fn on_pc_hook(&mut self, pc: u32, cpu: &mut Sh4) -> bool {
        if let Some(_syscall) = self.bios.match_syscall(pc) {
            self.bios.syscalls_handled = self.bios.syscalls_handled.wrapping_add(1);
            cpu.pc = cpu.pr;
            return true;
        }
        false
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
        machine.load_binary(&[0x09, 0x00, 0x09, 0x00], id).expect("load");
        machine.run_frame();
        assert_eq!(machine.frame_count, 1);

        let state = machine.save_state();
        machine.run_frame();
        assert_eq!(machine.frame_count, 2);

        machine.load_state(&state).expect("reload");
        assert_eq!(machine.frame_count, 1);
    }
}
