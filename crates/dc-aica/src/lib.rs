//! Sega Dreamcast Yamaha AICA sound engine (`0x0070_0000`), 32-bit RTC
//! (`0x0071_0000`), 2 MiB Wave RAM (`0x0080_0000`), 64-channel PCM/ADPCM
//! synthesizer, 128-step DSP, and ARM7DI (ARMv3) sound CPU integration.
#![forbid(unsafe_code)]

pub mod channel;
pub mod dsp;
pub mod tables;

use std::collections::VecDeque;

use dc_bus::clock::{AUDIO_HZ, Cycle, SH4_HZ};
use dc_bus::irq::{IrqController, istext};
use dc_bus::map::AICA_RAM_SIZE;
use dc_bus::traits::AicaInterface;
use forge_arm7tdmi::{Arm7Jit, Arm7Tdmi, ArmArch, ArmBus};
use forge_state::{StateIo, Stateful};

/// Maximum ARM7DI cycles accumulated before flushing a JIT slice (1 audio sample
/// = 64 effective ARM7 cycles so ARM7 sound drivers such as WinCE `SNDCORE.dll`
/// that poll `CA` at `0x0080_2814` immediately after `KYONEX` observe advancing
/// sample positions instead of a multi-sample frozen `CA`).
const ARM7_BATCH_CYCLES: i32 = ARM_CYCLES_PER_SAMPLE;

use crate::channel::Channel;
use crate::dsp::Dsp;
use crate::tables::{SEND_LEVEL_TABLE, level_pan_gains};

/// Seconds between Dreamcast RTC epoch (`1950-01-01`) and `1998-11-27` default boot time.
pub const DEFAULT_RTC_SECONDS: u32 = 1_543_276_800;

/// Effective ARM7DI cycles executed per 44.1 kHz audio sample
/// (`45.1584 MHz / 16 / 44,100 Hz = 64`, ~2.8224 MHz effective throughput across
/// the shared 16-bit Wave RAM SDRAM bus, matching real Dreamcast AICA hardware).
pub const ARM_CYCLES_PER_SAMPLE: i32 = 64;

/// Interrupt bit masks for `SCIEB`/`SCIPD`/`SCIRE` (ARM7) and `MCIEB`/`MCIPD`/`MCIRE` (SH-4).
pub mod irq_bits {
    /// MIDI input interrupt (bit 3).
    pub const MIDI_IN: u16 = 1 << 3;
    /// DMA end interrupt (bit 4).
    pub const DMA_END: u16 = 1 << 4;
    /// CPU-to-CPU software interrupt (bit 5).
    pub const CPU_INT: u16 = 1 << 5;
    /// Timer A overflow interrupt (bit 6).
    pub const TIMER_A: u16 = 1 << 6;
    /// Timer B overflow interrupt (bit 7).
    pub const TIMER_B: u16 = 1 << 7;
    /// Timer C overflow interrupt (bit 8).
    pub const TIMER_C: u16 = 1 << 8;
    /// MIDI output interrupt (bit 9).
    pub const MIDI_OUT: u16 = 1 << 9;
    /// 44.1 kHz sample interval interrupt (bit 10).
    pub const SAMPLE: u16 = 1 << 10;
    /// Valid interrupt bit mask (bits 0..=10).
    pub const MASK: u16 = 0x07FF;
}

/// One AICA hardware timer (`TIMA`, `TIMB`, or `TIMC`).
#[derive(Clone, Copy, Debug, Default)]
pub struct AicaTimer {
    /// Prescaler exponent (`0..=7`: increments every `1 << prescale` samples).
    pub prescale: u8,
    /// Current 8-bit up-counter (fires IRQ when wrapping `0xFF -> 0x00`).
    pub counter: u8,
    /// Sub-sample prescaler accumulator.
    pub accum: u16,
}

impl AicaTimer {
    /// Reads the packed 16-bit timer register (`[10:8]` prescale, `[7:0]` counter).
    #[inline]
    #[must_use]
    pub const fn read16(&self) -> u16 {
        (((self.prescale & 7) as u16) << 8) | (self.counter as u16)
    }

    /// Writes the packed 16-bit timer register (`[10:8]` prescale, `[7:0]` counter).
    #[inline]
    pub fn write16(&mut self, val: u16) {
        self.prescale = ((val >> 8) & 7) as u8;
        self.counter = (val & 0xFF) as u8;
        self.accum = 0;
    }

    /// Advances the timer by one 44.1 kHz sample; returns `true` on `0xFF -> 0x00` overflow.
    #[inline]
    pub fn tick(&mut self) -> bool {
        let period = 1u16 << (self.prescale & 7);
        self.accum += 1;
        if self.accum >= period {
            self.accum = 0;
            let (next, overflow) = self.counter.overflowing_add(1);
            self.counter = next;
            return overflow;
        }
        false
    }
}

impl Stateful for AicaTimer {
    fn state(&mut self, io: &mut StateIo) {
        self.prescale.state(io);
        self.counter.state(io);
        self.accum.state(io);
    }
}

/// Internal AICA registers, channels, DSP, timers, and interrupt state (kept separate from
/// [`Aica::arm7`] and [`Aica::wave_ram`] so [`AicaArmBus`] can borrow cleanly without `unsafe`).
#[derive(Clone, Debug)]
struct AicaState {
    channels: Box<[Channel; 64]>,
    /// Bitmask of currently active channels (`bit i == channels[i].active`).
    active_mask: u64,
    dsp: Box<Dsp>,
    /// 18 effect / external output return mix registers (`0x2000..=0x2047`: `EFSDL`/`EFPAN`).
    ef_mix: [u16; 18],
    /// 18-bit mask of `ef_mix` entries with non-zero `EFSDL`.
    ef_active_mask: u32,
    /// Common register `0x2800`: Master volume `[3:0]`, `VER` `[7:4]`, `DAC18B` `[8]`, `MONO` `[15]`.
    master_ctrl: u16,
    /// Monitor slot select (`0x280C[13:8]`, 0..=63).
    mslc: u8,
    /// AFSET monitor mode bit (`0x280C[14]`).
    afset: bool,
    /// Memory access inhibit register (`0x2880`).
    mrwinh: u16,
    /// Hardware timers A, B, C (`0x2890`, `0x2894`, `0x2898`).
    timers: [AicaTimer; 3],
    /// ARM7 interrupt enable mask (`0x289C`).
    scieb: u16,
    /// ARM7 interrupt pending flags (`0x28A0`).
    scipd: u16,
    /// ARM7 FIQ priority encoding registers `SCILV0..2` (`0x28A8`, `0x28AC`, `0x28B0`).
    scilv: [u8; 3],
    /// SH-4 interrupt enable mask (`0x28B4`).
    mcieb: u16,
    /// SH-4 interrupt pending flags (`0x28B8`).
    mcipd: u16,
    /// Latched highest pending encoded ARM7 interrupt level (`0x2D00[2:0]`).
    intreq_latched: u8,
    /// True when an unacknowledged ARM7 FIQ edge is active.
    arm_fiq_pending: bool,
    /// Video/cable mode bits `[9:8]` stored in `0x2C00` (`VREG`, copied from `PDTRA[9:8]` by Boot ROM).
    vreg: u8,
    /// 44.1 kHz sample counter for 1 Hz RTC ticking.
    rtc_sample_accum: u32,
}

impl Default for AicaState {
    fn default() -> Self {
        Self::new()
    }
}

impl AicaState {
    fn new() -> Self {
        Self {
            channels: Box::new(std::array::from_fn(|_| Channel::new())),
            active_mask: 0,
            dsp: Box::new(Dsp::new()),
            ef_mix: [0; 18],
            ef_active_mask: 0,
            master_ctrl: 0x000F, // Full master volume by default
            mslc: 0,
            afset: false,
            mrwinh: 0,
            timers: [AicaTimer::default(); 3],
            scieb: 0,
            scipd: 0,
            scilv: [0; 3],
            mcieb: 0,
            mcipd: 0,
            intreq_latched: 0,
            arm_fiq_pending: false,
            vreg: 0,
            rtc_sample_accum: 0,
        }
    }

    fn reset(&mut self) {
        for ch in self.channels.iter_mut() {
            *ch = Channel::new();
        }
        self.active_mask = 0;
        self.dsp.reset();
        self.ef_mix.fill(0);
        self.ef_active_mask = 0;
        self.master_ctrl = 0x000F;
        self.mslc = 0;
        self.afset = false;
        self.mrwinh = 0;
        self.timers = [AicaTimer::default(); 3];
        self.scieb = 0;
        self.scipd = 0;
        self.scilv = [0; 3];
        self.mcieb = 0;
        self.mcipd = 0;
        self.intreq_latched = 0;
        self.vreg = 0;
        self.arm_fiq_pending = false;
        self.rtc_sample_accum = 0;
    }

    fn rebuild_masks(&mut self) {
        let mut ch_mask = 0u64;
        for (i, ch) in self.channels.iter().enumerate() {
            if ch.active {
                ch_mask |= 1u64 << i;
            }
        }
        self.active_mask = ch_mask;

        let mut ef_mask = 0u32;
        for (i, &word) in self.ef_mix.iter().enumerate() {
            if ((word >> 8) & 0xF) != 0 {
                ef_mask |= 1u32 << i;
            }
        }
        self.ef_active_mask = ef_mask;
    }

    /// Recomputes the highest pending encoded ARM7 FIQ level (`0..=7`) from `SCIEB & SCIPD`
    /// and `SCILV0..2`.
    fn evaluate_arm_fiq(&mut self) {
        let active = self.scieb & self.scipd;
        if active == 0 {
            self.arm_fiq_pending = false;
            self.intreq_latched = 0;
            return;
        }
        // Map bits 0..=10 onto SCILV0..2 bit indices (bits 7..=10 share SCILV bit 7).
        let mut best_level: u8 = 0;
        for bit in 0..=10u16 {
            if (active & (1 << bit)) != 0 {
                let lv_bit = if bit >= 7 { 7 } else { bit as u8 };
                let mask = 1u8 << lv_bit;
                let lv = u8::from((self.scilv[0] & mask) != 0)
                    | (u8::from((self.scilv[1] & mask) != 0) << 1)
                    | (u8::from((self.scilv[2] & mask) != 0) << 2);
                if lv > best_level {
                    best_level = lv;
                }
            }
        }
        if best_level == 0 {
            self.arm_fiq_pending = false;
            self.intreq_latched = 0;
            return;
        }
        self.intreq_latched = best_level;
        self.arm_fiq_pending = true;
    }

    /// Returns `true` if any SH-4 AICA interrupt is enabled and pending.
    #[inline]
    const fn sh4_irq_pending(&self) -> bool {
        (self.mcieb & self.mcipd) != 0
    }

    /// Reads an aligned 16-bit AICA register (`reg_offset` is 32-bit aligned in `0x0000..=0x7FFC`).
    fn read_reg16(&mut self, reg_offset: u32, arm_reset: bool) -> u16 {
        match reg_offset {
            0x0000..=0x1FFC => {
                let slot = ((reg_offset >> 7) & 0x3F) as usize;
                let reg = reg_offset & 0x7C;
                self.channels[slot].read_reg16(reg)
            }
            0x2000..=0x2044 => {
                let idx = ((reg_offset - 0x2000) >> 2) as usize;
                self.ef_mix[idx]
            }
            0x2800 => self.master_ctrl,
            0x2804 => ((u16::from(self.dsp.rbl & 3)) << 13) | (self.dsp.rbp & 0x0FFF),
            0x2808 => 0x0900, // MIEMP=1 (bit 8), MOEMP=1 (bit 11)
            0x280C => (u16::from(self.afset) << 14) | (u16::from(self.mslc & 0x3F) << 8),
            0x2810 => self.channels[(self.mslc & 0x3F) as usize].read_monitor_eg_lp(),
            0x2814 => self.channels[(self.mslc & 0x3F) as usize].read_monitor_ca(),
            0x2880 => self.mrwinh,
            0x2890 => self.timers[0].read16(),
            0x2894 => self.timers[1].read16(),
            0x2898 => self.timers[2].read16(),
            0x289C => self.scieb,
            0x28A0 => self.scipd,
            0x28A8 => u16::from(self.scilv[0]),
            0x28AC => u16::from(self.scilv[1]),
            0x28B0 => u16::from(self.scilv[2]),
            0x28B4 => self.mcieb,
            0x28B8 => self.mcipd,
            0x2C00 => ((u16::from(self.vreg & 3)) << 8) | u16::from(arm_reset),
            0x2D00 => u16::from(self.intreq_latched & 7),
            0x3000..=0x45FC => self.dsp.read_reg16(reg_offset),
            _ => 0,
        }
    }

    /// Writes an aligned 16-bit AICA register (`reg_offset` is 32-bit aligned in `0x0000..=0x7FFC`).
    /// Returns `Some(new_arm_reset)` if `ARMRST` (`0x2C00`) was written.
    fn write_reg16(&mut self, reg_offset: u32, val: u16, wave_ram: &[u8]) -> Option<bool> {
        match reg_offset {
            0x0000..=0x1FFC => {
                let slot = ((reg_offset >> 7) & 0x3F) as usize;
                let reg = reg_offset & 0x7C;
                if self.channels[slot].write_reg16(reg, val) {
                    // KYONEX commits KYONB across all 64 slots simultaneously!
                    let mut mask = 0u64;
                    for (i, ch) in self.channels.iter_mut().enumerate() {
                        ch.commit_key(wave_ram);
                        if ch.active {
                            mask |= 1u64 << i;
                        }
                    }
                    self.active_mask = mask;
                }
            }
            0x2000..=0x2044 => {
                let idx = ((reg_offset - 0x2000) >> 2) as usize;
                let masked = val & 0x0F1F;
                self.ef_mix[idx] = masked;
                if ((masked >> 8) & 0xF) != 0 {
                    self.ef_active_mask |= 1u32 << idx;
                } else {
                    self.ef_active_mask &= !(1u32 << idx);
                }
            }
            0x2800 => {
                self.master_ctrl = val & 0x83FF;
            }
            0x2804 => {
                self.dsp.rbp = val & 0x0FFF;
                self.dsp.rbl = ((val >> 13) & 3) as u8;
            }
            0x280C => {
                self.afset = (val & (1 << 14)) != 0;
                self.mslc = ((val >> 8) & 0x3F) as u8;
            }
            0x2880 => {
                self.mrwinh = val;
            }
            0x2890 => self.timers[0].write16(val),
            0x2894 => self.timers[1].write16(val),
            0x2898 => self.timers[2].write16(val),
            0x289C => {
                self.scieb = val & irq_bits::MASK;
                self.evaluate_arm_fiq();
            }
            0x28A0 => {
                // Only bit 5 (CPU-to-ARM7 interrupt) is software-writable in SCIPD.
                if (val & irq_bits::CPU_INT) != 0 {
                    self.scipd |= irq_bits::CPU_INT;
                    self.evaluate_arm_fiq();
                }
            }
            0x28A4 => {
                // SCIRE: write-1-to-clear SCIPD bits.
                self.scipd &= !(val & irq_bits::MASK);
                self.evaluate_arm_fiq();
            }
            0x28A8 => {
                self.scilv[0] = (val & 0xFF) as u8;
                self.evaluate_arm_fiq();
            }
            0x28AC => {
                self.scilv[1] = (val & 0xFF) as u8;
                self.evaluate_arm_fiq();
            }
            0x28B0 => {
                self.scilv[2] = (val & 0xFF) as u8;
                self.evaluate_arm_fiq();
            }
            0x28B4 => {
                self.mcieb = val & irq_bits::MASK;
            }
            0x28B8 => {
                // Only bit 5 (ARM7-to-SH-4 interrupt) is software-writable in MCIPD.
                if (val & irq_bits::CPU_INT) != 0 {
                    self.mcipd |= irq_bits::CPU_INT;
                }
            }
            0x28BC => {
                // MCIRE: write-1-to-clear MCIPD bits.
                self.mcipd &= !(val & irq_bits::MASK);
            }
            0x2C00 => {
                self.vreg = ((val >> 8) & 3) as u8;
                return Some((val & 1) != 0);
            }
            0x2D04 => {
                // INTCLR: re-evaluate ARM7 FIQ pending latch.
                if (val & 1) != 0 {
                    self.arm_fiq_pending = false;
                    self.intreq_latched = 0;
                    self.evaluate_arm_fiq();
                }
            }
            0x3000..=0x45FC => self.dsp.write_reg16(reg_offset, val),
            _ => {}
        }
        None
    }

    /// Reads 8, 16, or 32 bits from an AICA register offset (`0x0000..=0x7FFF`).
    fn read_reg(&mut self, offset: u32, size: u32, arm_reset: bool) -> u32 {
        let aligned = offset & 0x7FFC;
        let sub = offset & 3;
        let reg16 = self.read_reg16(aligned, arm_reset);
        match size {
            1 => match sub {
                0 => u32::from(reg16 & 0xFF),
                1 => u32::from((reg16 >> 8) & 0xFF),
                _ => 0,
            },
            2 => {
                if sub == 0 {
                    u32::from(reg16)
                } else {
                    0
                }
            }
            _ => u32::from(reg16),
        }
    }

    /// Writes 8, 16, or 32 bits to an AICA register offset (`0x0000..=0x7FFF`).
    fn write_reg(
        &mut self,
        offset: u32,
        size: u32,
        val: u32,
        arm_reset: bool,
        wave_ram: &[u8],
    ) -> Option<bool> {
        let aligned = offset & 0x7FFC;
        let sub = offset & 3;
        let next16 = match size {
            1 => {
                // Byte write: read-modify-write the target half of the 16-bit register,
                // avoiding side effects on read-only monitor registers.
                let cur = if aligned == 0x2810 || aligned == 0x2814 {
                    0
                } else {
                    self.read_reg16(aligned, arm_reset)
                };
                match sub {
                    0 => (cur & 0xFF00) | (val as u16 & 0x00FF),
                    1 => (cur & 0x00FF) | ((val as u16 & 0x00FF) << 8),
                    _ => return None,
                }
            }
            2 => {
                if sub == 0 {
                    val as u16
                } else {
                    return None;
                }
            }
            _ => val as u16,
        };
        self.write_reg16(aligned, next16, wave_ram)
    }

    /// Mixes one 44.1 kHz stereo sample from active channels + 128-step DSP + CDDA `EXTS`.
    fn synthesize_sample(&mut self, wave_ram: &mut [u8]) -> (i16, i16) {
        let mut mix_l: i32 = 0;
        let mut mix_r: i32 = 0;

        let mut mask = self.active_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let ch = &mut self.channels[idx];
            let out = ch.step(wave_ram);
            if !ch.active {
                self.active_mask &= !(1u64 << idx);
            }
            mix_l += out.direct_left;
            mix_r += out.direct_right;
            if out.dsp_send != 0 {
                self.dsp.add_mixs(out.dsp_isel, out.dsp_send);
            }
        }

        // Execute pre-decoded & NOP-compacted Audio DSP.
        self.dsp.step(wave_ram);

        // Mix active DSP output registers (`EFREG[0..15]`) + CDDA inputs (`EXTS[0..1]`).
        let mut ef_mask = self.ef_active_mask;
        while ef_mask != 0 {
            let i = ef_mask.trailing_zeros() as usize;
            ef_mask &= ef_mask - 1;
            let ef_word = self.ef_mix[i];
            let efsdl = ((ef_word >> 8) & 0xF) as u8;
            let efpan = (ef_word & 0x1F) as u8;
            let sample = if i < 16 {
                i32::from(self.dsp.efreg[i])
            } else {
                i32::from(self.dsp.exts[i - 16])
            };
            let (gl, gr) = level_pan_gains(efsdl, efpan);
            mix_l += (sample * gl) >> 12;
            mix_r += (sample * gr) >> 12;
        }

        if (mix_l | mix_r) == 0 {
            return (0, 0);
        }

        // Apply Master Volume (`MVOL`, bits `[3:0]`), 6 dB multi-channel mixer
        // headroom (`>> 1`, matching Yamaha AICA's 64-slot summing bus into the
        // 16-bit DAC so BGM + DSP wet returns + concurrent SFX do not hard-clip),
        // and optional `MONO` downmix (`bit 15`).
        let mvol = SEND_LEVEL_TABLE[(self.master_ctrl & 0xF) as usize];
        mix_l = (mix_l * mvol) >> 13;
        mix_r = (mix_r * mvol) >> 13;

        if (self.master_ctrl & 0x8000) != 0 {
            let mono = (mix_l + mix_r) >> 1;
            mix_l = mono;
            mix_r = mono;
        }

        (mix_l.clamp(-32_768, 32_767) as i16, mix_r.clamp(-32_768, 32_767) as i16)
    }
}

/// Temporary ARM7DI bus adapter bridging `forge-arm7tdmi` directly to AICA Wave RAM & registers.
struct AicaArmBus<'a> {
    wave_ram: &'a mut [u8],
    state: &'a mut AicaState,
    arm_reset: &'a mut bool,
    target_cycles: i32,
}

impl ArmBus for AicaArmBus<'_> {
    #[inline(always)]
    fn flat_ram_mut(&mut self) -> Option<&mut [u8]> {
        Some(self.wave_ram)
    }

    #[inline(always)]
    fn load32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        let word = if address < 0x0080_0000 {
            let aligned = ((address & !3) as usize) & (AICA_RAM_SIZE - 1);
            u32::from_le_bytes([
                self.wave_ram[aligned],
                self.wave_ram[aligned + 1],
                self.wave_ram[aligned + 2],
                self.wave_ram[aligned + 3],
            ])
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            self.state.read_reg(address & 0x7FFC, 4, *self.arm_reset)
        } else {
            0
        };
        // ARM7DI rotates unaligned 32-bit loads right by `(address & 3) * 8`.
        word.rotate_right((address & 3) * 8)
    }

    #[inline(always)]
    fn load16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        if address < 0x0080_0000 {
            let aligned = ((address & !1) as usize) & (AICA_RAM_SIZE - 1);
            u32::from(u16::from_le_bytes([self.wave_ram[aligned], self.wave_ram[aligned + 1]]))
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            self.state.read_reg(address & 0x7FFF, 2, *self.arm_reset)
        } else {
            0
        }
    }

    #[inline(always)]
    fn load8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        if address < 0x0080_0000 {
            let idx = (address as usize) & (AICA_RAM_SIZE - 1);
            u32::from(self.wave_ram[idx])
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            self.state.read_reg(address & 0x7FFF, 1, *self.arm_reset)
        } else {
            0
        }
    }

    #[inline(always)]
    fn store32(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u32, _cycles: &mut i32) {
        if address < 0x0080_0000 {
            let aligned = ((address & !3) as usize) & (AICA_RAM_SIZE - 1);
            self.wave_ram[aligned..aligned + 4].copy_from_slice(&value.to_le_bytes());
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            if let Some(new_rst) =
                self.state.write_reg(address & 0x7FFC, 4, value, *self.arm_reset, self.wave_ram)
            {
                *self.arm_reset = new_rst;
                if new_rst {
                    cpu.next_event = cpu.cycles;
                }
            }
            if self.state.arm_fiq_pending && !cpu.cpsr.fiq_disable() {
                cpu.next_event = cpu.cycles;
            }
        }
    }

    #[inline(always)]
    fn store16(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u16, _cycles: &mut i32) {
        if address < 0x0080_0000 {
            let aligned = ((address & !1) as usize) & (AICA_RAM_SIZE - 1);
            self.wave_ram[aligned..aligned + 2].copy_from_slice(&value.to_le_bytes());
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            if let Some(new_rst) = self.state.write_reg(
                address & 0x7FFF,
                2,
                u32::from(value),
                *self.arm_reset,
                self.wave_ram,
            ) {
                *self.arm_reset = new_rst;
            }
            if self.state.arm_fiq_pending && !cpu.cpsr.fiq_disable() {
                cpu.next_event = cpu.cycles;
            }
        }
    }

    #[inline(always)]
    fn store8(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u8, _cycles: &mut i32) {
        if address < 0x0080_0000 {
            let idx = (address as usize) & (AICA_RAM_SIZE - 1);
            self.wave_ram[idx] = value;
        } else if (0x0080_0000..0x0080_8000).contains(&address) {
            if let Some(new_rst) = self.state.write_reg(
                address & 0x7FFF,
                1,
                u32::from(value),
                *self.arm_reset,
                self.wave_ram,
            ) {
                *self.arm_reset = new_rst;
            }
            if self.state.arm_fiq_pending && !cpu.cpsr.fiq_disable() {
                cpu.next_event = cpu.cycles;
            }
        }
    }

    #[inline(always)]
    fn fetch32(&self, masked_offset: u32) -> u32 {
        let idx = (masked_offset as usize) & (AICA_RAM_SIZE - 4);
        u32::from_le_bytes([
            self.wave_ram[idx],
            self.wave_ram[idx + 1],
            self.wave_ram[idx + 2],
            self.wave_ram[idx + 3],
        ])
    }

    fn fetch16(&self, masked_offset: u32) -> u16 {
        let idx = (masked_offset as usize) & (AICA_RAM_SIZE - 2);
        u16::from_le_bytes([self.wave_ram[idx], self.wave_ram[idx + 1]])
    }

    fn set_active_region(&mut self, cpu: &mut Arm7Tdmi, _address: u32) {
        cpu.active_mask = (AICA_RAM_SIZE as u32) - 4; // 0x001F_FFFC
        cpu.active_seq_cycles32 = 0;
        cpu.active_nonseq_cycles32 = 0;
        cpu.active_seq_cycles16 = 0;
        cpu.active_nonseq_cycles16 = 0;
    }

    fn process_events(&mut self, cpu: &mut Arm7Tdmi) {
        if *self.arm_reset {
            cpu.cycles = self.target_cycles;
            cpu.next_event = self.target_cycles;
            return;
        }
        if self.state.arm_fiq_pending && !cpu.cpsr.fiq_disable() {
            cpu.raise_fiq(self);
        }
        cpu.next_event = self.target_cycles;
    }

    fn read_cpsr(&mut self, cpu: &mut Arm7Tdmi) {
        if self.state.arm_fiq_pending && !cpu.cpsr.fiq_disable() {
            cpu.next_event = cpu.cycles;
        }
    }
}

/// Yamaha AICA sound subsystem state.
#[derive(Clone, Debug)]
pub struct Aica {
    /// 2 MiB AICA Wave RAM (`0x0080_0000..=0x009F_FFFF`).
    pub wave_ram: Vec<u8>,
    /// Embedded ARM7DI (ARMv3) sound CPU (run strictly in 32-bit ARM mode, no Thumb).
    pub arm7: Arm7Tdmi,
    /// Native x86-64 ARMv3 JIT code cache (non-persistent; rebuilt on demand).
    arm7_jit: Arm7Jit,
    /// Pending ARM7DI cycles accumulated across samples for horizon batching.
    arm7_pending_cycles: i32,
    /// True while ARM7 reset line (`0x0070_2C00` bit 0) is held in reset.
    pub arm_reset: bool,
    /// 32-bit Real-Time Clock seconds since `1950-01-01 00:00:00`.
    pub rtc_seconds: u32,
    /// RTC write-enable latch (`0x0071_0008` bit 0).
    pub rtc_write_enable: bool,
    /// Last SH-4 cycle synced to.
    pub last_cycle: Cycle,
    /// Fractional SH-4 cycles accumulated toward the next 44.1 kHz audio sample.
    pub sample_accum: u64,
    /// Internal registers, 64 channels, 128-step DSP, timers, and IRQ controllers.
    state: AicaState,
    /// Per-sample stereo CD-DA queue fed by GD-ROM before each `step_to`.
    cdda_queue: VecDeque<(i16, i16)>,
    /// Generated interleaved stereo PCM samples awaiting drain.
    audio_buf: Vec<i16>,
}

impl Default for Aica {
    fn default() -> Self {
        Self::new()
    }
}

impl Aica {
    /// Creates a new Yamaha AICA sound engine in its power-on reset state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            wave_ram: vec![0; AICA_RAM_SIZE],
            arm7: Arm7Tdmi::new_armv3(),
            arm7_jit: Arm7Jit::new(),
            arm7_pending_cycles: 0,
            arm_reset: true,
            rtc_seconds: DEFAULT_RTC_SECONDS,
            rtc_write_enable: false,
            last_cycle: 0,
            sample_accum: 0,
            state: AicaState::new(),
            cdda_queue: VecDeque::with_capacity(2048),
            audio_buf: Vec::with_capacity(2048),
        }
    }

    /// Resets AICA registers, 64 channels, DSP, Wave RAM, ARM7DI, and audio queue.
    pub fn reset(&mut self) {
        self.wave_ram.fill(0);
        self.arm7 = Arm7Tdmi::new_armv3();
        self.arm7_jit.invalidate_all();
        self.arm7_pending_cycles = 0;
        self.arm_reset = true;
        self.rtc_write_enable = false;
        self.last_cycle = 0;
        self.sample_accum = 0;
        self.state.reset();
        self.cdda_queue.clear();
        self.audio_buf.clear();
    }

    /// Feeds one stereo CD-DA audio sample from GD-ROM into AICA external inputs `EXTS[0..1]`.
    #[inline]
    pub fn set_cdda_sample(&mut self, left: i16, right: i16) {
        self.state.dsp.exts[0] = left;
        self.state.dsp.exts[1] = right;
    }

    /// Enqueues interleaved stereo 44.1 kHz CD-DA samples from GD-ROM so each
    /// 44.1 kHz AICA sample step consumes its own stereo pair into `EXTS[0..1]`.
    pub fn push_cdda_samples(&mut self, interleaved: &[i16]) {
        const MAX_CDDA_QUEUE: usize = 4096;
        for pair in interleaved.as_chunks::<2>().0 {
            if self.cdda_queue.len() >= MAX_CDDA_QUEUE {
                self.cdda_queue.pop_front();
            }
            self.cdda_queue.push_back((pair[0], pair[1]));
        }
    }

    /// Returns `true` if AICA is asserting its external SH-4 HOLLY interrupt line (`ISTEXT[1]`).
    #[inline]
    #[must_use]
    pub const fn sh4_irq_pending(&self) -> bool {
        self.state.sh4_irq_pending()
    }

    /// Returns a read-only slice of all 64 sound channels (useful for inspection/testing).
    #[inline]
    #[must_use]
    pub fn channels(&self) -> &[Channel; 64] {
        &self.state.channels
    }

    /// Returns a read-only reference to the 128-step Audio DSP.
    #[inline]
    #[must_use]
    pub fn dsp(&self) -> &Dsp {
        &self.state.dsp
    }

    /// Releases ARM7DI from reset, initializing its ARMv3 state and filling prefetch from `0x0000_0000`.
    fn reset_arm7(&mut self) {
        self.arm7 = Arm7Tdmi::new_armv3();
        self.arm7_jit.invalidate_all();
        self.arm7_pending_cycles = 0;
        let mut dummy_reset = false;
        let mut bus = AicaArmBus {
            wave_ram: &mut self.wave_ram,
            state: &mut self.state,
            arm_reset: &mut dummy_reset,
            target_cycles: 0,
        };
        self.arm7.reset(&mut bus);
    }

    /// Runs the embedded ARM7DI core for `cycles` ARM cycles using `Arm7Jit` when available.
    fn run_arm7(&mut self, cycles: i32) {
        if self.arm_reset || cycles <= 0 {
            return;
        }
        self.arm7.cycles = 0;
        self.arm7.next_event = cycles;
        let mut bus = AicaArmBus {
            wave_ram: &mut self.wave_ram,
            state: &mut self.state,
            arm_reset: &mut self.arm_reset,
            target_cycles: cycles,
        };
        // Deliver any pending FIQ immediately before running the slice.
        if bus.state.arm_fiq_pending && !self.arm7.cpsr.fiq_disable() {
            self.arm7.raise_fiq(&mut bus);
        }
        if !*bus.arm_reset && self.arm7.cycles < cycles {
            self.arm7_jit.run_armv3(&mut self.arm7, &mut bus, 0x0080_0000, cycles);
        }
        self.arm7.cycles = 0;
        self.arm7.next_event = 0;
    }

    /// Flushes any horizon-batched ARM7DI cycles immediately.
    #[inline]
    fn flush_arm7(&mut self) {
        let pending = self.arm7_pending_cycles;
        if pending > 0 {
            self.arm7_pending_cycles = 0;
            self.run_arm7(pending);
        }
    }

    /// Sets the 2-bit `VREG` field (`0x0070_2C00` bits `[9:8]`), matching the
    /// Dreamcast Boot ROM / `IP.BIN` copy of `PDTRA[9:8]` cable bits.
    pub fn set_vreg(&mut self, bits: u16) {
        self.state.vreg = (bits & 3) as u8;
    }

    /// Returns the 2-bit `VREG` field (`0x0070_2C00` bits `[9:8]`).
    #[must_use]
    pub const fn vreg(&self) -> u8 {
        self.state.vreg & 3
    }

    /// Advances AICA by exactly one 44.1 kHz audio sample period.
    fn step_one_sample(&mut self) {
        // 1. Real-Time Clock 1 Hz tick.
        self.state.rtc_sample_accum += 1;
        if self.state.rtc_sample_accum >= AUDIO_HZ {
            self.state.rtc_sample_accum -= AUDIO_HZ;
            self.rtc_seconds = self.rtc_seconds.wrapping_add(1);
        }

        // 2. Hardware Timers A, B, C + 44.1 kHz Sample Interval IRQ.
        let mut irq_raised: u16 = irq_bits::SAMPLE;
        if self.state.timers[0].tick() {
            irq_raised |= irq_bits::TIMER_A;
        }
        if self.state.timers[1].tick() {
            irq_raised |= irq_bits::TIMER_B;
        }
        if self.state.timers[2].tick() {
            irq_raised |= irq_bits::TIMER_C;
        }
        let newly_raised = irq_raised & !self.state.scipd;
        self.state.scipd |= irq_raised;
        self.state.mcipd |= irq_raised;
        let fiq_event = (self.state.scieb & newly_raised) != 0;
        if fiq_event {
            // Flush prior ARM7 cycles up to the exact FIQ edge before raising FIQ.
            self.flush_arm7();
            self.state.evaluate_arm_fiq();
        }

        // 3. Accumulate ARM7DI cycles (64 effective cycles per 44.1 kHz sample) and
        // flush on FIQ edges or horizon batch threshold.
        if !self.arm_reset {
            self.arm7_pending_cycles += ARM_CYCLES_PER_SAMPLE;
            if fiq_event
                || self.state.arm_fiq_pending
                || self.arm7_pending_cycles >= ARM7_BATCH_CYCLES
            {
                self.flush_arm7();
            }
        }

        // 4. Pop the next queued CD-DA stereo sample (if any) into EXTS[0..1], then
        // synthesize one 44.1 kHz stereo sample (active channels + compacted DSP + CDDA EXTS).
        if let Some((cdda_l, cdda_r)) = self.cdda_queue.pop_front() {
            self.state.dsp.exts[0] = cdda_l;
            self.state.dsp.exts[1] = cdda_r;
        }
        let (left, right) = self.state.synthesize_sample(&mut self.wave_ram);
        self.audio_buf.push(left);
        self.audio_buf.push(right);
    }
}

impl AicaInterface for Aica {
    fn read_reg(&mut self, offset: u32, size: u32, _at: Cycle) -> u32 {
        self.flush_arm7();
        self.state.read_reg(offset & 0x7FFF, size, self.arm_reset)
    }

    fn write_reg(&mut self, offset: u32, size: u32, val: u32, _at: Cycle) {
        self.flush_arm7();
        if let Some(new_reset) =
            self.state.write_reg(offset & 0x7FFF, size, val, self.arm_reset, &self.wave_ram)
        {
            let released = self.arm_reset && !new_reset;
            self.arm_reset = new_reset;
            if released {
                self.reset_arm7();
            }
        }
    }

    fn read_rtc(&self, offset: u32) -> u32 {
        match offset & 0xC {
            0x00 => (self.rtc_seconds >> 16) & 0xFFFF,
            0x04 => self.rtc_seconds & 0xFFFF,
            0x08 => u32::from(self.rtc_write_enable),
            _ => 0,
        }
    }

    fn write_rtc(&mut self, offset: u32, val: u32) {
        match offset & 0xC {
            0x00 if self.rtc_write_enable => {
                self.rtc_seconds = (self.rtc_seconds & 0x0000_FFFF) | ((val & 0xFFFF) << 16);
            }
            0x04 if self.rtc_write_enable => {
                self.rtc_seconds = (self.rtc_seconds & 0xFFFF_0000) | (val & 0xFFFF);
                self.rtc_write_enable = false;
            }
            0x08 => {
                self.rtc_write_enable = (val & 1) != 0;
            }
            _ => {}
        }
    }

    fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController) {
        let elapsed = now.saturating_sub(self.last_cycle);
        self.last_cycle = now;
        let scaled = self.sample_accum + elapsed.saturating_mul(u64::from(AUDIO_HZ));
        let samples = (scaled / SH4_HZ) as usize;
        self.sample_accum = scaled % SH4_HZ;

        for _ in 0..samples {
            self.step_one_sample();
        }
        // Always keep SH-4 external IRQ line coherent even on sub-sample sync calls.
        irqs.set_external(istext::AICA, self.state.sh4_irq_pending());
    }

    fn drain_audio(&mut self, out: &mut Vec<i16>) {
        self.flush_arm7();
        out.extend_from_slice(&self.audio_buf);
        self.audio_buf.clear();
    }

    fn wave_ram(&self) -> &[u8] {
        &self.wave_ram
    }

    fn wave_ram_mut(&mut self) -> &mut [u8] {
        &mut self.wave_ram
    }
}

impl Stateful for Aica {
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() {
            self.flush_arm7();
        }
        io.section(*b"AICA", 4, |io, v| {
            self.wave_ram.state(io);
            self.arm7.arch = ArmArch::Armv3;
            self.arm7.state(io);
            self.arm7.arch = ArmArch::Armv3;
            self.arm_reset.state(io);
            self.rtc_seconds.state(io);
            self.rtc_write_enable.state(io);
            self.last_cycle.state(io);
            self.sample_accum.state(io);

            for ch in self.state.channels.iter_mut() {
                ch.state(io);
            }
            self.state.dsp.state(io);
            for val in &mut self.state.ef_mix {
                val.state(io);
            }
            self.state.master_ctrl.state(io);
            self.state.mslc.state(io);
            self.state.afset.state(io);
            self.state.mrwinh.state(io);
            for t in &mut self.state.timers {
                t.state(io);
            }
            self.state.scieb.state(io);
            self.state.scipd.state(io);
            for lv in &mut self.state.scilv {
                lv.state(io);
            }
            self.state.mcieb.state(io);
            self.state.mcipd.state(io);
            self.state.intreq_latched.state(io);
            self.state.arm_fiq_pending.state(io);
            self.state.rtc_sample_accum.state(io);
            if v >= 2 {
                for ch in self.state.channels.iter_mut() {
                    ch.keyed_on.state(io);
                }
            } else if io.loading() {
                for ch in self.state.channels.iter_mut() {
                    ch.keyed_on = ch.kyonb;
                }
            }
            if v >= 3 {
                self.cdda_queue.state(io);
            } else if io.loading() {
                self.cdda_queue.clear();
            }
            if v >= 4 {
                self.state.vreg.state(io);
                if io.loading() {
                    self.state.vreg &= 3;
                }
            } else if io.loading() {
                self.state.vreg = 0;
            }
            if io.loading() {
                self.audio_buf.clear();
                self.arm7_pending_cycles = 0;
                self.arm7_jit.invalidate_all();
                self.state.rebuild_masks();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct DummyIrq {
        ext: u32,
    }

    impl IrqController for DummyIrq {
        fn raise_normal(&mut self, _bits: u32) {}
        fn set_external(&mut self, bits: u32, asserted: bool) {
            if asserted {
                self.ext |= bits;
            } else {
                self.ext &= !bits;
            }
        }
        fn raise_error(&mut self, _bits: u32) {}
        fn sh4_irl(&self) -> u8 {
            15
        }
    }

    /// Helper: advance AICA by `n` whole 44.1 kHz samples.
    fn step_samples(aica: &mut Aica, irqs: &mut DummyIrq, n: u64) {
        let delta = (n * SH4_HZ).div_ceil(u64::from(AUDIO_HZ));
        let target = aica.last_cycle + delta;
        aica.step_to(target, irqs);
    }

    #[test]
    fn pcm16_playback_pan_kyonex_and_monitor_ca_lp() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Write a 4-sample 16-bit PCM waveform at Wave RAM 0x1000.
        let samples: [i16; 4] = [10_000, 20_000, -10_000, -20_000];
        for (i, s) in samples.iter().enumerate() {
            let off = 0x1000 + i * 2;
            aica.wave_ram[off..off + 2].copy_from_slice(&s.to_le_bytes());
        }

        // Configure slot 3: PCM16, loop enabled, SA=0x1000, LSA=1, LEA=4, AR=31, DISDL=15, DIPAN=0 (left full, right full=center).
        let slot3 = 3u32 * 0x80;
        aica.write_reg(slot3 + 0x04, 4, 0x1000, 0); // SA low
        aica.write_reg(slot3 + 0x08, 4, 1, 0); // LSA = 1
        aica.write_reg(slot3 + 0x0C, 4, 4, 0); // LEA = 4
        aica.write_reg(slot3 + 0x10, 4, 31, 0); // AR = 31 (instant attack), D1R=0, D2R=0
        aica.write_reg(slot3 + 0x14, 4, 0x3C00, 0); // KRS=15, DL=0, RR=0
        aica.write_reg(slot3 + 0x18, 4, 0x0000, 0); // OCT=0, FNS=0 (1.0 sample/tick)
        aica.write_reg(slot3 + 0x24, 4, 0x0F1F, 0); // DISDL=15, DIPAN=0x1F (hard left: L full, R mute)
        aica.write_reg(slot3 + 0x28, 4, 0x0020, 0); // TL=0, LPOFF=1
        // Set KYONB=1, LPCTL=1 on slot 3 (without KYONEX yet -> channel stays inactive).
        aica.write_reg(slot3, 4, (1 << 14) | (1 << 9), 0);
        assert!(!aica.channels()[3].active);

        // Trigger KYONEX via slot 0 (must commit slot 3 globally!).
        aica.write_reg(0x00, 4, 1 << 15, 0);
        assert!(aica.channels()[3].active);

        // Step 6 samples (crosses LEA=4 and loops back to LSA=1).
        step_samples(&mut aica, &mut irqs, 6);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        assert!(out.len() >= 12);
        // Hard-left pan (with 6 dB multi-channel mixer headroom): left ~5000, right muted (0).
        assert!(out[0] > 4500 && out[0] <= 5000, "unexpected hard-left level: {}", out[0]);
        assert_eq!(out[1], 0);

        // Verify MSLC monitor readback: LP flag set and cleared on read; CA reports sample_pos.
        aica.write_reg(0x280C, 4, 3 << 8, 0); // MSLC = 3
        let eg_lp_first = aica.read_reg(0x2810, 4, 0);
        assert_ne!(eg_lp_first & 0x8000, 0, "LP bit must be set after loop");
        let eg_lp_second = aica.read_reg(0x2810, 4, 0);
        assert_eq!(eg_lp_second & 0x8000, 0, "LP bit must clear on read");
        let ca = aica.read_reg(0x2814, 4, 0);
        assert!((1..4).contains(&ca), "CA should be inside loop [1,4), got {ca}");
    }

    #[test]
    fn yamaha_adpcm_decoding_and_loop_snapshot() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Fill Wave RAM 0x2000 with 8 ADPCM nibbles (4 bytes): positive ramp nibbles 0x2, 0x3, 0x4, 0x5, 0x6, 0x7, 0x1, 0x0
        aica.wave_ram[0x2000] = 0x32;
        aica.wave_ram[0x2001] = 0x54;
        aica.wave_ram[0x2002] = 0x76;
        aica.wave_ram[0x2003] = 0x01;

        // Slot 0: PCMS=2 (Yamaha 4-bit ADPCM with loop snapshot), LPCTL=1, LSA=2, LEA=6.
        aica.write_reg(0x04, 4, 0x2000, 0);
        aica.write_reg(0x08, 4, 2, 0); // LSA = 2
        aica.write_reg(0x0C, 4, 6, 0); // LEA = 6
        aica.write_reg(0x10, 4, 31, 0); // AR = 31
        aica.write_reg(0x14, 4, 0x3C00, 0); // KRS=15
        aica.write_reg(0x24, 4, 0x0F00, 0); // DISDL=15, DIPAN=0 (center)
        aica.write_reg(0x28, 4, 0x0020, 0); // TL=0, LPOFF=1
        // KYONEX=1 | KYONB=1 | LPCTL=1 | PCMS=2
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9) | (2 << 7), 0);

        step_samples(&mut aica, &mut irqs, 12);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);

        // Nibble 0 = 2, step = 127 -> diff = (5 * 127) >> 3 = 79; mixer headroom >> 1 -> ~39.
        assert_eq!(out[0], out[1]);
        assert!(out[0] >= 35 && out[0] <= 40, "expected ~39, got {}", out[0]);
        // Loop snapshot captured at LSA=2 -> samples 6..10 must repeat samples 2..6 cleanly!
        assert!(aica.channels()[0].adpcm_loop_captured);
        assert_eq!(out[4], out[12], "looped ADPCM sample must repeat snapshot exactly");
        assert_eq!(out[6], out[14], "looped ADPCM second sample must repeat snapshot");
    }

    #[test]
    fn envelope_generator_decays_and_releases_to_silence() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Constant DC waveform in Wave RAM 0x3000.
        for i in 0..16 {
            let off = 0x3000 + i * 2;
            aica.wave_ram[off..off + 2].copy_from_slice(&16_000i16.to_le_bytes());
        }

        aica.write_reg(0x04, 4, 0x3000, 0);
        aica.write_reg(0x08, 4, 0, 0);
        aica.write_reg(0x0C, 4, 16, 0);
        // AR=31 (instant), D1R=20, D2R=15, DL=8, RR=24
        aica.write_reg(0x10, 4, (15 << 11) | (20 << 6) | 31, 0);
        aica.write_reg(0x14, 4, (15 << 10) | (8 << 5) | 24, 0);
        aica.write_reg(0x24, 4, 0x0F00, 0);
        aica.write_reg(0x28, 4, 0x0020, 0);
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9), 0);

        step_samples(&mut aica, &mut irqs, 100);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        assert!(out[0] > 7_000);
        let later = out[out.len() - 2];
        assert!(
            later < out[0],
            "EG decay should reduce amplitude: start={}, later={}",
            out[0],
            later
        );

        // Key-off and run until released to inactive (RR=24 -> ~29ms = ~1260 samples).
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 9), 0); // KYONB=0, KYONEX=1
        step_samples(&mut aica, &mut irqs, 1500);
        assert!(!aica.channels()[0].active, "channel must deactivate after full EG release");
    }

    #[test]
    fn timer_triggers_arm7_fiq_which_signals_sh4_irq() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Write a tiny ARMv3 program into Wave RAM (0x0000_0000):
        //   0x00: B 0x100                  (0xEA00_003E)
        //   0x1C (FIQ vector):
        //     MOV R8, #0x0080_0000         (0xE3A0_8502) -> 2 ROR 10 = 0x0080_0000
        //     ADD R8, R8, #0x2800          (0xE288_8B0A) -> 0xA ROR 22 = 0x2800
        //     MOV R9, #0x40                (0xE3A0_9040) -> Timer A bit 6
        //     STR R9, [R8, #0xA4]          (0xE588_90A4) -> SCIRE clear Timer A
        //     MOV R9, #0x20                (0xE3A0_9020) -> CPU_INT bit 5
        //     STR R9, [R8, #0xB8]          (0xE588_90B8) -> MCIPD |= CPU_INT (signal SH-4!)
        //     MOV R9, #0xAA                (0xE3A0_90AA) -> marker
        //     STR R9, [R10]                (0xE58A_9000) -> write marker to Wave RAM 0x200
        //     SUBS PC, LR, #4              (0xE25E_F004)
        //   0x100 (main):
        //     MOV R10, #0x200              (0xE3A0_A002? No: 0xE3A0_A802? Let's encode 0x200 = 2 ROR 24 = rot 12 = 0xC -> 0xE3A0_AC02)
        //     MSR CPSR_c, #0x93            (0xE321_F093) -> Supervisor, I=1, F=0 (enable FIQ!)
        //   0x108: B 0x108                 (0xEAFF_FFFE) -> idle loop
        let write_arm = |ram: &mut [u8], addr: usize, word: u32| {
            ram[addr..addr + 4].copy_from_slice(&word.to_le_bytes());
        };
        write_arm(&mut aica.wave_ram, 0x00, 0xEA00_003E);
        write_arm(&mut aica.wave_ram, 0x1C, 0xE3A0_8502);
        write_arm(&mut aica.wave_ram, 0x20, 0xE288_8B0A);
        write_arm(&mut aica.wave_ram, 0x24, 0xE3A0_9040);
        write_arm(&mut aica.wave_ram, 0x28, 0xE588_90A4);
        write_arm(&mut aica.wave_ram, 0x2C, 0xE3A0_9020);
        write_arm(&mut aica.wave_ram, 0x30, 0xE588_90B8);
        write_arm(&mut aica.wave_ram, 0x34, 0xE3A0_90AA);
        write_arm(&mut aica.wave_ram, 0x38, 0xE580_9000); // STR R9, [R0] (R0 is shared across modes)
        write_arm(&mut aica.wave_ram, 0x3C, 0xE25E_F004);
        write_arm(&mut aica.wave_ram, 0x100, 0xE3A0_0C02); // R0 = 0x200
        write_arm(&mut aica.wave_ram, 0x104, 0xE321_F093); // enable FIQ (F=0)
        write_arm(&mut aica.wave_ram, 0x108, 0xEAFF_FFFE); // B .

        // Enable Timer A IRQ on ARM7 (SCIEB bit 6) and CPU_INT on SH-4 (MCIEB bit 5).
        aica.write_reg(0x289C, 4, u32::from(irq_bits::TIMER_A), 0);
        aica.write_reg(0x28A8, 4, 0x40, 0); // SCILV0 bit 6 = level 1
        aica.write_reg(0x28B4, 4, u32::from(irq_bits::CPU_INT), 0);
        // Timer A: prescale=0 (1 sample/tick), counter=0xFE (overflows in 2 samples).
        aica.write_reg(0x2890, 4, 0x00FE, 0);
        // Release ARM7 from reset.
        aica.write_reg(0x2C00, 4, 0, 0);

        assert_eq!(irqs.ext & istext::AICA, 0);
        step_samples(&mut aica, &mut irqs, 4);

        assert_eq!(aica.wave_ram[0x200], 0xAA, "ARM7 FIQ handler must have executed");
        assert_ne!(irqs.ext & istext::AICA, 0, "ARM7 MCIPD write must raise SH-4 ISTEXT::AICA");

        // SH-4 clears MCIPD via MCIRE and syncs -> external IRQ line deasserts.
        aica.write_reg(0x28BC, 4, u32::from(irq_bits::CPU_INT), 0);
        aica.step_to(aica.last_cycle, &mut irqs);
        assert_eq!(irqs.ext & istext::AICA, 0);
    }

    #[test]
    fn dsp_wet_send_and_cdda_exts_mixing() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Program DSP step 0: read MIXS[3] (IRA=0x23), XSEL=1, YSEL=1 (COEF[0]=0x4000 = +0.5),
        // ZERO=1 -> shifted = MIXS[3] * 0.5.
        // Step 1 (1-step SHIFTED pipeline): EWT=1, EWA=2 -> writes step 0's shifted into EFREG[2].
        aica.write_reg(0x3000, 4, 0x4000, 0);
        let s0_w1 = (1u32 << 15) | (1 << 13) | (0x23 << 7);
        let s0_w2 = 1u32 << 1; // ZERO=1
        aica.write_reg(0x3400, 4, 0, 0);
        aica.write_reg(0x3404, 4, s0_w1, 0);
        aica.write_reg(0x3408, 4, s0_w2, 0);
        aica.write_reg(0x340C, 4, 0, 0);

        let s1_w2 = (1u32 << 12) | (2 << 8); // EWT=1, EWA=2
        aica.write_reg(0x3410, 4, 0, 0);
        aica.write_reg(0x3414, 4, 0, 0);
        aica.write_reg(0x3418, 4, s1_w2, 0);
        aica.write_reg(0x341C, 4, 0, 0);

        // Route EFREG[2] to output: EFSDL=15, EFPAN=0 (center).
        aica.write_reg(0x2008, 4, 0x0F00, 0);
        // Route EXTS[0] (slot 16 at 0x2040) hard left (0x1F), EXTS[1] (slot 17 at 0x2044) hard right (0x0F).
        aica.write_reg(0x2040, 4, 0x0F1F, 0); // L only
        aica.write_reg(0x2044, 4, 0x0F0F, 0); // R only

        // Channel 0: constant DC 8000, DISDL=0 (dry muted!), IMXL=15 ([7:4]), ISEL=3 ([3:0]).
        for i in 0..8 {
            let off = 0x4000 + i * 2;
            aica.wave_ram[off..off + 2].copy_from_slice(&8000i16.to_le_bytes());
        }
        aica.write_reg(0x04, 4, 0x4000, 0);
        aica.write_reg(0x0C, 4, 8, 0);
        aica.write_reg(0x10, 4, 31, 0);
        aica.write_reg(0x14, 4, 0x3C00, 0);
        aica.write_reg(0x20, 4, 0x00F3, 0); // IMXL=15, ISEL=3
        aica.write_reg(0x24, 4, 0x0000, 0); // DISDL=0 (dry off)
        aica.write_reg(0x28, 4, 0x0020, 0); // TL=0, LPOFF=1
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9), 0);

        // Also feed stereo CDDA sample (+1000 L, -2000 R).
        aica.set_cdda_sample(1000, -2000);
        step_samples(&mut aica, &mut irqs, 2);

        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        // EFREG[2] should carry 8000 * 0.5 ~= 4000 and L > R due to CDDA (+1000 L, -2000 R).
        assert!(
            (3900..=4100).contains(&aica.dsp().efreg[2]),
            "DSP EFREG[2] should carry wet signal ~4000, got {}",
            aica.dsp().efreg[2]
        );
        assert!(
            out[0] > out[1],
            "CDDA L=+1000 / R=-2000 must offset stereo channels: L={}, R={}",
            out[0],
            out[1]
        );
    }

    #[test]
    fn rtc_write_enable_tick_and_savestate_roundtrip() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Writes ignored while write_enable == false.
        let initial = aica.rtc_seconds;
        aica.write_rtc(0x00, 0x1234);
        assert_eq!(aica.rtc_seconds, initial);

        // Enable, write HIGH then LOW (LOW clears write_enable).
        aica.write_rtc(0x08, 1);
        aica.write_rtc(0x00, 0x5ABC);
        aica.write_rtc(0x04, 0xDEF0);
        assert_eq!(aica.rtc_seconds, 0x5ABC_DEF0);
        assert_eq!(aica.read_rtc(0x08), 0);

        // Advance exactly 1 second (44,100 samples) -> rtc_seconds increments by 1.
        step_samples(&mut aica, &mut irqs, u64::from(AUDIO_HZ));
        assert_eq!(aica.rtc_seconds, 0x5ABC_DEF1);

        // Savestate round-trip preserves full AICA state + ARMv3 mode.
        aica.wave_ram[0x1234] = 0x5A;
        aica.write_reg(0x289C, 4, 0x0040, 0);
        let mut writer = StateIo::save();
        aica.state(&mut writer);
        assert!(writer.failed().is_none());
        let bytes = writer.into_bytes();

        let mut restored = Aica::new();
        let mut reader = StateIo::load(bytes);
        restored.state(&mut reader);
        assert!(reader.failed().is_none());
        assert_eq!(restored.rtc_seconds, 0x5ABC_DEF1);
        assert_eq!(restored.wave_ram[0x1234], 0x5A);
        assert_eq!(restored.read_reg(0x289C, 4, 0), 0x0040);
        assert_eq!(restored.arm7.arch, ArmArch::Armv3);
    }

    #[test]
    fn pcm8_lowpass_filter_and_dsp_ring_buffer_delay() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // 8-bit signed PCM alternating +100 / -100 Nyquist wave at 0x5000.
        for i in 0..32 {
            aica.wave_ram[0x5000 + i] = if i % 2 == 0 { 100u8 } else { (-100i8) as u8 };
        }
        // Slot 1: PCMS=1 (8-bit PCM), LPCTL=1, LEA=32, AR=31, DISDL=15, LPOFF=0, FLV0=0x0100 (low cutoff).
        let slot1 = 0x80;
        aica.write_reg(slot1 + 0x04, 4, 0x5000, 0);
        aica.write_reg(slot1 + 0x0C, 4, 32, 0);
        aica.write_reg(slot1 + 0x10, 4, 31, 0);
        aica.write_reg(slot1 + 0x14, 4, 0x3C00, 0);
        aica.write_reg(slot1 + 0x24, 4, 0x0F00, 0);
        aica.write_reg(slot1 + 0x2C, 4, 0x0100, 0); // low cutoff FLV0
        aica.write_reg(slot1 + 0x28, 4, 0x0000, 0); // TL=0, LPOFF=0 (filter enabled)
        aica.write_reg(slot1, 4, (1 << 15) | (1 << 14) | (1 << 9) | (1 << 7), 0);

        step_samples(&mut aica, &mut irqs, 16);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        // Low-pass filter must strongly attenuate the +/-25600 Nyquist signal.
        let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak < 6000, "low-pass filter should attenuate Nyquist wave, peak={peak}");

        // Verify Yamaha DSP 16-bit pseudo-float pack/unpack round-trip accuracy.
        for &val in &[0i32, 0x0012_3400, -0x0012_3400, 0x0000_7800, -0x0000_7800] {
            let packed = crate::tables::dsp_pack_float16(val);
            let unpacked = crate::tables::dsp_unpack_float16(packed);
            let err = (val - unpacked).abs();
            assert!(
                err <= (val.abs() >> 9) + 64,
                "float16 round-trip error too large: {val} -> {unpacked}"
            );
        }
    }

    #[test]
    fn arm7_fiq_level_zero_does_not_assert() {
        let mut aica = Aica::new();
        // Enable Sample Interval (bit 10) and CPU_INT (bit 5), raise CPU_INT,
        // but keep SCILV0..2 == 0 so encoded level is 0 (masked).
        aica.write_reg(0x289C, 4, u32::from(irq_bits::SAMPLE | irq_bits::CPU_INT), 0);
        aica.write_reg(0x28A0, 4, u32::from(irq_bits::CPU_INT), 0);
        assert_eq!(aica.read_reg(0x2D00, 4, 0), 0);
        assert!(!aica.state.arm_fiq_pending);

        // Assign non-zero level (level 2) to bit 5 via SCILV1 -> FIQ now asserts at level 2.
        aica.write_reg(0x28AC, 4, 1 << 5, 0);
        assert_eq!(aica.read_reg(0x2D00, 4, 0), 2);
        assert!(aica.state.arm_fiq_pending);
    }

    #[test]
    fn kyonex_edge_trigger_does_not_ghost_retrigger_finished_oneshots() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // 4-sample one-shot PCM16 burst at 0x6000.
        for i in 0..4 {
            let off = 0x6000 + i * 2;
            aica.wave_ram[off..off + 2].copy_from_slice(&12_000i16.to_le_bytes());
        }

        // Slot 0: one-shot (LPCTL=0), LEA=4, AR=31, DISDL=15, KYONB=1 + KYONEX=1.
        aica.write_reg(0x04, 4, 0x6000, 0);
        aica.write_reg(0x0C, 4, 4, 0);
        aica.write_reg(0x10, 4, 31, 0);
        aica.write_reg(0x14, 4, 0x3C00, 0);
        aica.write_reg(0x24, 4, 0x0F00, 0);
        aica.write_reg(0x28, 4, 0x0020, 0);
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14), 0);
        assert!(aica.channels()[0].active);
        assert!(aica.channels()[0].keyed_on);

        // Run past LEA=4 so the one-shot finishes while KYONB remains 1.
        step_samples(&mut aica, &mut irqs, 8);
        assert!(!aica.channels()[0].active);
        assert!(aica.channels()[0].kyonb);
        assert!(aica.channels()[0].keyed_on);

        // Unrelated slot 1 triggers KYONEX: slot 0 must NOT ghost-retrigger!
        let slot1 = 0x80;
        aica.write_reg(slot1 + 0x04, 4, 0x6000, 0);
        aica.write_reg(slot1 + 0x0C, 4, 4, 0);
        aica.write_reg(slot1 + 0x10, 4, 31, 0);
        aica.write_reg(slot1 + 0x14, 4, 0x3C00, 0);
        aica.write_reg(slot1 + 0x24, 4, 0x0F00, 0);
        aica.write_reg(slot1 + 0x28, 4, 0x0020, 0);
        aica.write_reg(slot1, 4, (1 << 15) | (1 << 14), 0);
        assert!(
            !aica.channels()[0].active,
            "finished one-shot must not ghost-retrigger on unrelated KYONEX"
        );
        assert!(aica.channels()[1].active);

        // Explicit key-off (KYONB=0 + KYONEX) followed by key-on (KYONB=1 + KYONEX) re-triggers slot 0 cleanly.
        aica.write_reg(0x00, 4, 1 << 15, 0);
        assert!(!aica.channels()[0].keyed_on);
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14), 0);
        assert!(aica.channels()[0].active);
        assert!(aica.channels()[0].keyed_on);
    }

    #[test]
    fn lowpass_bypasses_open_flv_with_flat_q_and_attenuates_low_cutoff() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Alternating +16000 / -16000 Nyquist PCM16 wave at 0x7000.
        for i in 0..16 {
            let off = 0x7000 + i * 2;
            let s: i16 = if i % 2 == 0 { 16_000 } else { -16_000 };
            aica.wave_ram[off..off + 2].copy_from_slice(&s.to_le_bytes());
        }

        // Slot 0: LPOFF=0, Q=4, FLV=0x1FF8 (fully open, matches Soulcalibur BGM/SFX channels).
        aica.write_reg(0x04, 4, 0x7000, 0);
        aica.write_reg(0x0C, 4, 16, 0);
        aica.write_reg(0x10, 4, 31, 0);
        aica.write_reg(0x14, 4, 0x3C00, 0);
        aica.write_reg(0x24, 4, 0x0F00, 0);
        aica.write_reg(0x2C, 4, 0x1FF8, 0);
        aica.write_reg(0x28, 4, 0x0004, 0); // TL=0, LPOFF=0, Q=4
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9), 0);

        step_samples(&mut aica, &mut irqs, 8);
        let mut open_out = Vec::new();
        aica.drain_audio(&mut open_out);
        let open_peak = open_out.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(
            open_peak >= 7500,
            "open FLV=0x1FF8 with Q=4 must not muffle high frequencies, peak={open_peak}"
        );
    }

    #[test]
    fn dsp_pipelined_mrd_iwt_mwt_and_mixs_saturation() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // 1. Verify 20-bit signed MIXS saturation (never wraps to negative!).
        aica.state.dsp.add_mixs(3, 0x0006_0000);
        aica.state.dsp.add_mixs(3, 0x0006_0000);
        assert_eq!(aica.state.dsp.mixs[3], 0x0007_FFFF);
        aica.state.dsp.add_mixs(4, -0x0006_0000);
        aica.state.dsp.add_mixs(4, -0x0006_0000);
        assert_eq!(aica.state.dsp.mixs[4], -0x0008_0000);
        aica.state.dsp.mixs.fill(0);

        // 2. Verify 1-step MWT + 2-step MRD->IWT Wave RAM delay-line roundtrip:
        //    RBP = 0x100 (byte base 0x080000), RBL = 0 (8192 words), MADRS[0] = 0, MADRS[1] = 1.
        //    Step 0: MIXS[0] * 1.0 -> shifted
        //    Step 1: MWT=1, MASA=0, NOFL=1 -> writes prev_shifted to ring[mdec_ct + 0]
        //    Step 2: MRD=1, MASA=1, NOFL=1 -> reads ring[mdec_ct + 1] (written 1 sample ago!)
        //    Step 4 (2 steps after MRD): IWT=1, IWA=0 -> MEMS[0] = mem_rd_ready
        //    Step 5: XSEL=1, IRA=0 (MEMS[0]), COEF[5]=+1.0, ZERO=1 -> shifted = MEMS[0]
        //    Step 6: EWT=1, EWA=0 -> EFREG[0] = prev_shifted >> 8
        aica.write_reg(0x2804, 4, 0x0100, 0); // RBP=0x100, RBL=0
        aica.write_reg(0x3200, 4, 0, 0); // MADRS[0] = 0
        aica.write_reg(0x3204, 4, 1, 0); // MADRS[1] = 1 (1 sample delay as mdec_ct decrements)
        aica.write_reg(0x3000, 4, 0x7FF8, 0); // COEF[0] = +1.0
        aica.write_reg(0x3014, 4, 0x7FF8, 0); // COEF[5] = +1.0

        // Step 0
        aica.write_reg(0x3404, 4, (1 << 15) | (1 << 13) | (0x20 << 7), 0);
        aica.write_reg(0x3408, 4, 1 << 1, 0); // ZERO=1
        // Step 1: MWT=1 (w2 bit 14), MASA=0, NOFL=1 (w3 bit 15)
        aica.write_reg(0x3418, 4, 1 << 14, 0);
        aica.write_reg(0x341C, 4, 1 << 15, 0);
        // Step 2: MRD=1 (w2 bit 13), MASA=1 (w3 bits 14:9), NOFL=1 (w3 bit 15)
        aica.write_reg(0x3428, 4, 1 << 13, 0);
        aica.write_reg(0x342C, 4, (1 << 15) | (1 << 9), 0);
        // Step 4: IWT=1 (w1 bit 6), IWA=0
        aica.write_reg(0x3444, 4, 1 << 6, 0);
        // Step 5: XSEL=1, YSEL=1, IRA=0 (MEMS[0]), ZERO=1
        aica.write_reg(0x3454, 4, (1 << 15) | (1 << 13), 0);
        aica.write_reg(0x3458, 4, 1 << 1, 0);
        // Step 6: EWT=1 (w2 bit 12), EWA=0
        aica.write_reg(0x3468, 4, 1 << 12, 0);

        // Sample 1: inject +10000 into MIXS[0] (stored at mdec_ct=0); EFREG[0] still 0.
        aica.state.dsp.add_mixs(0, 10_000 << 4);
        aica.state.dsp.step(&mut aica.wave_ram);
        assert_eq!(aica.dsp().efreg[0], 0);

        // Sample 2: mdec_ct=-1; MRD at MADRS[1]=1 reads mdec_ct+1 = 0 -> EFREG[0] ~= 10000!
        aica.state.dsp.step(&mut aica.wave_ram);
        assert!(
            (9900..=10_000).contains(&aica.dsp().efreg[0]),
            "2-step MRD->IWT ring buffer delay should return ~10000, got {}",
            aica.dsp().efreg[0]
        );
        let _ = &mut irqs;
    }

    #[test]
    fn volume_tables_and_stereo_pan_polarity_match_hardware() {
        // Stereo pan polarity: bit 4 = 1 pans Left (R attenuated), bit 4 = 0 pans Right (L attenuated).
        assert_eq!(level_pan_gains(15, 0x1F), (4096, 0));
        assert_eq!(level_pan_gains(15, 0x0F), (0, 4096));
        assert_eq!(level_pan_gains(15, 0x00), (4096, 4096));
        assert_eq!(level_pan_gains(15, 0x10), (4096, 4096));
        assert_eq!(level_pan_gains(0, 0x00), (0, 0));

        // 3 dB send steps: every 2 steps halves linear amplitude (6 dB).
        assert_eq!(SEND_LEVEL_TABLE[15], 4096);
        assert_eq!(SEND_LEVEL_TABLE[13], 2048);
        assert_eq!(SEND_LEVEL_TABLE[11], 1024);

        // TL/EG 10-bit attenuation: every 64 steps = 6 dB (halves gain).
        assert_eq!(crate::tables::atten_to_gain(0), 65535);
        assert_eq!(crate::tables::atten_to_gain(64), 32767);
        assert_eq!(crate::tables::atten_to_gain(128), 16383);
        assert_eq!(crate::tables::atten_to_gain(960), 0);

        // EG decay step monotonicity and hardware timing: eff_rate 0..=1 hold, doubling every 4 steps.
        assert_eq!(crate::tables::eg_decay_step(0), 0);
        assert_eq!(crate::tables::eg_decay_step(1), 0);
        for r in 2..60u32 {
            assert!(crate::tables::eg_decay_step(r) <= crate::tables::eg_decay_step(r + 1));
        }
        assert_eq!(crate::tables::eg_decay_step(8), crate::tables::eg_decay_step(4) * 2);
        assert_eq!(crate::tables::eg_decay_step(60), 0x03FF_0000);
    }

    #[test]
    fn decay1_clamps_to_dl_zero_for_streaming_bgm_channels() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Constant +16000 16-bit PCM ring buffer (matching CRI ADX / Sega Manatee BGM streaming).
        for i in 0..32 {
            let off = 0x8000 + i * 2;
            aica.wave_ram[off..off + 2].copy_from_slice(&16_000i16.to_le_bytes());
        }

        // Standard Katana / CRI ADX streaming slot configuration:
        // AR=31 (instant attack), D1R=31 (fastest decay 1), D2R=0 (infinite sustain),
        // DL=0 (sustain at 0 dB full volume), KRS=15, RR=31.
        aica.write_reg(0x04, 4, 0x8000, 0);
        aica.write_reg(0x08, 4, 0, 0);
        aica.write_reg(0x0C, 4, 32, 0);
        aica.write_reg(0x10, 4, 0x07DF, 0); // D2R=0, D1R=31, AR=31
        aica.write_reg(0x14, 4, 0x3C1F, 0); // KRS=15, DL=0, RR=31
        aica.write_reg(0x24, 4, 0x0F00, 0); // DISDL=15, center
        aica.write_reg(0x28, 4, 0x0020, 0); // TL=0, LPOFF=1
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9), 0); // KYONEX|KYONB|LPCTL

        step_samples(&mut aica, &mut irqs, 128);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);

        // Channel must transition cleanly to Decay2 at 0 dB (eg_level == 0), never overshooting
        // to EG_SILENT on sample 1.
        assert_eq!(aica.channels()[0].eg_state, crate::channel::EgState::Decay2);
        assert_eq!(aica.channels()[0].eg_level, 0);
        let last_l = out[out.len() - 2];
        assert!(
            last_l >= 7_500,
            "streaming BGM slot with D1R=31, DL=0, D2R=0 must sustain at full volume, got {last_l}"
        );
    }

    #[test]
    fn cdda_queue_feeds_distinct_samples_per_tick() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Route EXTS[0] hard left, EXTS[1] hard right at full send level.
        aica.write_reg(0x2040, 4, 0x0F1F, 0);
        aica.write_reg(0x2044, 4, 0x0F0F, 0);

        aica.push_cdda_samples(&[4000, -4000, 12_000, -12_000, -8000, 8000]);
        step_samples(&mut aica, &mut irqs, 3);
        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        assert_eq!(out.len(), 6);
        // Each tick must reflect its own queued CD-DA stereo pair (halved by 6 dB mixer headroom).
        assert!((out[0] - 2000).abs() <= 4, "sample 0 L mismatch: {}", out[0]);
        assert!((out[1] + 2000).abs() <= 4, "sample 0 R mismatch: {}", out[1]);
        assert!((out[2] - 6000).abs() <= 4, "sample 1 L mismatch: {}", out[2]);
        assert!((out[3] + 6000).abs() <= 4, "sample 1 R mismatch: {}", out[3]);
        assert!((out[4] + 4000).abs() <= 4, "sample 2 L mismatch: {}", out[4]);
        assert!((out[5] - 4000).abs() <= 4, "sample 2 R mismatch: {}", out[5]);
    }

    #[test]
    fn dsp_nop_compaction_and_silent_skip_wake_cleanly() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Place active DSP steps with an interior NOP gap and trailing NOP tail:
        // Step 0: MIXS[0] * +0.5 -> shifted
        // Step 1: EWT=1, EWA=0 -> EFREG[0] = shifted >> 8
        // Steps 2..10: all-zero NOPs (collapsed into SkipNops(9))
        // Step 11: MIXS[1] * +0.5 -> shifted
        // Step 12: EWT=1, EWA=1 -> EFREG[1] = shifted >> 8
        // Steps 13..127: trailing NOPs (truncated)
        aica.write_reg(0x3000, 4, 0x4000, 0); // COEF[0] = +0.5
        aica.write_reg(0x302C, 4, 0x4000, 0); // COEF[11] = +0.5

        aica.write_reg(0x3404, 4, (1 << 15) | (1 << 13) | (0x20 << 7), 0);
        aica.write_reg(0x3408, 4, 1 << 1, 0); // ZERO=1
        aica.write_reg(0x3418, 4, 1 << 12, 0); // EWT=1, EWA=0

        let s11 = 0x3400 + 11 * 16;
        aica.write_reg(s11 + 4, 4, (1 << 15) | (1 << 13) | (0x21 << 7), 0);
        aica.write_reg(s11 + 8, 4, 1 << 1, 0); // ZERO=1
        let s12 = 0x3400 + 12 * 16;
        aica.write_reg(s12 + 8, 4, (1 << 12) | (1 << 8), 0); // EWT=1, EWA=1

        // Run past one full 8K ring revolution with zero inputs so silent skip activates.
        for _ in 0..8400 {
            aica.state.dsp.step(&mut aica.wave_ram);
        }
        assert_eq!(aica.dsp().efreg[0], 0);
        assert_eq!(aica.dsp().efreg[1], 0);

        // Inject non-zero MIXS[0] and MIXS[1] -> DSP must wake immediately on the same sample!
        aica.state.dsp.add_mixs(0, 8000 << 4);
        aica.state.dsp.add_mixs(1, -6000 << 4);
        aica.state.dsp.step(&mut aica.wave_ram);
        assert!((3950..=4050).contains(&aica.dsp().efreg[0]), "EFREG[0]={}", aica.dsp().efreg[0]);
        assert!((-3050..=-2950).contains(&aica.dsp().efreg[1]), "EFREG[1]={}", aica.dsp().efreg[1]);
        let _ = &mut irqs;
    }

    #[test]
    fn key_on_starts_in_attack_and_krs_scales_negative_octave_attack() {
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Constant +100 8-bit PCM SFX waveform at Wave RAM 0x9000.
        for i in 0..64 {
            aica.wave_ram[0x9000 + i] = 100u8;
        }

        // Slot 0: Sega Manatee one-shot SFX pattern (Crazy Taxi):
        // PCMS=1 (8-bit PCM), LPCTL=0, LEA=64, AR=31, D1R=10, DL=22, D2R=16, RR=31,
        // KRS=0 (enabled), OCT=13 (-3), FNS=909 (~0.235 samples/tick -> CA stays 0 for 4 samples).
        aica.write_reg(0x04, 4, 0x9000, 0);
        aica.write_reg(0x08, 4, 0, 0);
        aica.write_reg(0x0C, 4, 64, 0);
        aica.write_reg(0x10, 4, (16 << 11) | (10 << 6) | 31, 0);
        aica.write_reg(0x14, 4, (22 << 5) | 31, 0); // KRS=0, DL=22, RR=31
        aica.write_reg(0x18, 4, (13 << 11) | 909, 0); // OCT=-3, FNS=909
        aica.write_reg(0x24, 4, 0x0F00, 0); // DISDL=15, center
        aica.write_reg(0x28, 4, 0x0020, 0); // TL=0, LPOFF=1
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 7), 0); // KYONEX|KYONB|PCMS=1

        // Immediately after KYONEX (t=0, CA=0): SGC (0x2810 bits [14:13]) must be Attack (0),
        // never Decay1 (1), so Manatee's CA==0 slot monitor check does not kill the voice.
        aica.write_reg(0x280C, 4, 0, 0); // MSLC=0
        assert_eq!(aica.read_reg(0x2814, 4, 0), 0);
        let mon0 = aica.read_reg(0x2810, 4, 0);
        assert_eq!(
            (mon0 >> 13) & 3,
            0,
            "SGC must be Attack (0) immediately on key-on: 0x{mon0:04X}"
        );

        // After 2 samples: CA is still 0 (~0.47 sample phase), and KRS-scaled AR=31 (eff=60)
        // must still be in Attack (SGC == 0).
        step_samples(&mut aica, &mut irqs, 2);
        assert_eq!(aica.read_reg(0x2814, 4, 0), 0);
        let mon2 = aica.read_reg(0x2810, 4, 0);
        assert_eq!(
            (mon2 >> 13) & 3,
            0,
            "SGC must remain Attack (0) while KRS-scaled slow-pitch slot has CA==0: 0x{mon2:04X}"
        );

        // After 32 samples (~0.72 ms): CA has advanced well past 0, Attack completes into Decay1,
        // and the SFX produces strong non-silent output.
        step_samples(&mut aica, &mut irqs, 30);
        assert!(aica.read_reg(0x2814, 4, 0) >= 6);
        let mon32 = aica.read_reg(0x2810, 4, 0);
        assert_eq!((mon32 >> 13) & 3, 1, "SGC should reach Decay1 (1) after ~0.6 ms attack");
        let mut out = Vec::new();
        aica.drain_audio(&mut out);
        let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak >= 10_000, "SFX slot must reach full volume after attack, peak={peak}");

        // Also verify KRS=15 (disabled) + AR=31 starts in Attack (SGC=0) at t=0 and reaches
        // full 0 dB immediately on sample 0 before transitioning to Decay1 on sample 1.
        let slot1 = 0x80;
        aica.write_reg(slot1 + 0x04, 4, 0x9000, 0);
        aica.write_reg(slot1 + 0x0C, 4, 64, 0);
        aica.write_reg(slot1 + 0x10, 4, 31, 0); // AR=31
        aica.write_reg(slot1 + 0x14, 4, 0x3C1F, 0); // KRS=15
        aica.write_reg(slot1 + 0x24, 4, 0x0F00, 0);
        aica.write_reg(slot1 + 0x28, 4, 0x0020, 0);
        aica.write_reg(slot1, 4, (1 << 15) | (1 << 14) | (1 << 7), 0);
        aica.write_reg(0x280C, 4, 1 << 8, 0); // MSLC=1
        let s1_mon0 = aica.read_reg(0x2810, 4, 0);
        assert_eq!(
            (s1_mon0 >> 13) & 3,
            0,
            "KRS=15 instant attack still starts in SGC=Attack at t=0"
        );
        assert_eq!(s1_mon0 & 0x1FFF, 0, "KRS=15 instant attack starts at 0 dB attenuation");
    }

    #[test]
    fn arm7_sees_ca_advance_every_sample_without_32_sample_freeze() {
        // WinCE SNDCORE.dll's ARM7 driver keys on a voice and shortly after polls
        // CA (0x0080_2814), killing the channel if CA does not advance. Verify that
        // stepping 2 audio samples lets the ARM7 observe CA > 0 (not frozen across
        // a 32-sample batch horizon).
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Configure slot 0 with a 64-sample looping PCM16 voice and select MSLC=0.
        aica.write_reg(0x04, 4, 0x2000, 0);
        aica.write_reg(0x0C, 4, 64, 0);
        aica.write_reg(0x10, 4, 31, 0);
        aica.write_reg(0x14, 4, 0x3C00, 0);
        aica.write_reg(0x24, 4, 0x0F00, 0);
        aica.write_reg(0x280C, 4, 0, 0); // MSLC = 0
        aica.write_reg(0x00, 4, (1 << 15) | (1 << 14) | (1 << 9), 0); // KYONEX|KYONB|LPCTL

        // Tiny ARMv3 program at 0x0000:
        //   r0 = 0x0080_2814 (CA)
        //   r1 = 0x0000_0100 (Wave RAM log slot)
        // loop:
        //   ldr r2, [r0]
        //   str r2, [r1]
        //   b loop
        let prog: [u32; 7] = [
            0xE59F_0010, // ldr r0, [pc, #16] -> 0x0018
            0xE59F_1010, // ldr r1, [pc, #16] -> 0x001C
            0xE590_2000, // ldr r2, [r0]
            0xE581_2000, // str r2, [r1]
            0xEAFF_FFFC, // b -8 (back to ldr r2)
            0x0000_0000,
            0x0080_2814,
        ];
        for (i, word) in prog.iter().enumerate() {
            aica.wave_ram[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        aica.wave_ram[0x1C..0x20].copy_from_slice(&0x0000_0100u32.to_le_bytes());
        // Release ARM7 from reset.
        aica.write_reg(0x2C00, 4, 0, 0);

        step_samples(&mut aica, &mut irqs, 4);
        let observed_ca = u32::from_le_bytes(aica.wave_ram[0x100..0x104].try_into().unwrap());
        assert!(
            observed_ca >= 2,
            "ARM7 must observe advancing CA within 4 samples, got {observed_ca}"
        );
    }

    #[test]
    fn aica_2c00_vreg_read_write_and_savestate_roundtrip() {
        let mut aica = Aica::new();
        assert_eq!(aica.vreg(), 0);
        assert_eq!(aica.read_reg(0x2C00, 4, 0), 0x0001); // arm_reset=1, vreg=0

        // Boot ROM / HLE initialization sets VREG bits [9:8] (e.g. RGB cable = 2).
        aica.set_vreg(0b10);
        assert_eq!(aica.vreg(), 2);
        assert_eq!(aica.read_reg(0x2C00, 4, 0), 0x0201);

        // Byte write to 0x2C00 (bit 0 = 0) releases ARM7 without clobbering VREG.
        aica.write_reg(0x2C00, 1, 0, 0);
        assert!(!aica.arm_reset);
        assert_eq!(aica.read_reg(0x2C00, 4, 0), 0x0200);

        // 32-bit write updates VREG bits [9:8] and arm_reset bit 0 together.
        aica.write_reg(0x2C00, 4, 0x0301, 0);
        assert!(aica.arm_reset);
        assert_eq!(aica.vreg(), 3);
        assert_eq!(aica.read_reg(0x2C00, 4, 0), 0x0301);

        // Savestate v4 roundtrip preserves VREG.
        let mut writer = StateIo::save();
        aica.state(&mut writer);
        let bytes = writer.into_bytes();

        let mut restored = Aica::new();
        let mut reader = StateIo::load(bytes);
        restored.state(&mut reader);
        assert!(reader.failed().is_none());
        assert_eq!(restored.vreg(), 3);
        assert_eq!(restored.read_reg(0x2C00, 4, 0), 0x0301);
    }

    #[test]
    fn arm7_sees_ca_advance_for_22khz_voice_after_sndcore_delay_loops() {
        // Reproduces WinCE SNDCORE.dll's ARM7 voice startup check:
        // Keys on a 22,050 Hz (OCT = -1 -> 0x7800, 0.5 samples/tick) looping PCM8
        // voice on slot 48, runs two 17-iteration delay loops straddling MSLC=48
        // (matching SNDCORE 0x6E8C..0x6EE8), then reads CA (0x0080_2814). With
        // realistic Wave RAM throughput (64 cycles/sample), the delay spans >= 2
        // audio samples so CA advances >= 1 instead of reading 0 and killing the voice.
        let mut aica = Aica::new();
        let mut irqs = DummyIrq::default();

        // Configure slot 48 (offset 48 * 0x80 = 0x1800): 22.05 kHz looping PCM8.
        let slot48 = 48 * 0x80;
        aica.write_reg(slot48 + 0x04, 4, 0x4000, 0); // SA_LO
        aica.write_reg(slot48 + 0x0C, 4, 2939, 0); // LEA
        aica.write_reg(slot48 + 0x10, 4, 31, 0); // AR=31
        aica.write_reg(slot48 + 0x14, 4, 0x3C00, 0);
        aica.write_reg(slot48 + 0x18, 4, 0x7800, 0); // OCT = -1 (0xF << 11), FNS = 0 -> 22,050 Hz
        aica.write_reg(slot48 + 0x24, 4, 0x0F00, 0);

        // ARMv3 program at 0x0000:
        //   0x00: ldr r0, [pc, #68]   ; 0x004C = 0x0080_1800 (slot 48 ctrl)
        //   0x04: ldr r1, [pc, #68]   ; 0x0050 = 0x0000_C280 (KYONEX|KYONB|LPCTL|PCM8)
        //   0x08: str r1, [r0]        ; key on slot 48
        //   0x0C: mov r13, #0x200     ; scratch stack slot in Wave RAM
        //   0x10: mov r2, #17
        // loop1 (0x14):
        //   0x14: nop
        //   0x18: str r7, [r13]
        //   0x1C: ldr r7, [r13]
        //   0x20: subs r2, r2, #1
        //   0x24: bpl loop1           ; 0x14 (-6 -> 0xEAFF_FFFA)
        //   0x28: ldr r0, [pc, #36]   ; 0x0054 = 0x0080_280C (MSLC)
        //   0x2C: mov r1, #0x3000     ; MSLC = 48 (48 << 8)
        //   0x30: str r1, [r0]
        //   0x34: mov r2, #17
        // loop2 (0x38):
        //   0x38: nop
        //   0x3C: str r7, [r13]
        //   0x40: ldr r7, [r13]
        //   0x44: subs r2, r2, #1
        //   0x48: bpl loop2           ; 0x38 (-6 -> 0xEAFF_FFFA)
        //   0x4C: b read_ca           ; skip literal pool? Place literal pool at 0x60!
        let prog: [u32; 29] = [
            0xE59F_0058, // 0x00: ldr r0, [pc, #0x58] -> 0x60 (0x0080_1800)
            0xE59F_1058, // 0x04: ldr r1, [pc, #0x58] -> 0x64 (0x0000_C280)
            0xE580_1000, // 0x08: str r1, [r0]
            0xE3A0_D402, // 0x0C: mov sp, #0x02000000 -> use #0x200 below!
            0xE3A0_2011, // 0x10: mov r2, #17
            0xE1A0_0000, // 0x14: nop
            0xE58D_7000, // 0x18: str r7, [sp]
            0xE59D_7000, // 0x1C: ldr r7, [sp]
            0xE252_2001, // 0x20: subs r2, r2, #1
            0x5AFF_FFFA, // 0x24: bpl 0x14
            0xE59F_0038, // 0x28: ldr r0, [pc, #0x38] -> 0x68 (0x0080_280C)
            0xE3A0_1C30, // 0x2C: mov r1, #0x3000 (48 << 8)
            0xE580_1000, // 0x30: str r1, [r0]
            0xE3A0_2011, // 0x34: mov r2, #17
            0xE1A0_0000, // 0x38: nop
            0xE58D_7000, // 0x3C: str r7, [sp]
            0xE59D_7000, // 0x40: ldr r7, [sp]
            0xE252_2001, // 0x44: subs r2, r2, #1
            0x5AFF_FFFA, // 0x48: bpl 0x38
            0xE59F_0018, // 0x4C: ldr r0, [pc, #0x18] -> 0x6C (0x0080_2814 CA)
            0xE590_3000, // 0x50: ldr r3, [r0]
            0xE59F_1014, // 0x54: ldr r1, [pc, #0x14] -> 0x70 (0x0000_0100 result)
            0xE581_3000, // 0x58: str r3, [r1]
            0xEAFF_FFFE, // 0x5C: b . (halt loop)
            0x0080_1800, // 0x60
            0x0000_C280, // 0x64 (KYONEX|KYONB|LPCTL|PCM8)
            0x0080_280C, // 0x68 (MSLC)
            0x0080_2814, // 0x6C (CA)
            0x0000_0100, // 0x70 (result slot)
        ];
        for (i, &word) in prog.iter().enumerate() {
            // Fix 0x0C: mov sp, #0x200 -> rotate right by 24 (imm8=2, rot=12 -> 0xE3A0_DC02)
            let w = if i == 3 { 0xE3A0_DC02 } else { word };
            aica.wave_ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        // Marker 0xFFFF_FFFF in result slot to prove the ARM7 completed both delay loops.
        aica.wave_ram[0x100..0x104].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

        // Release ARM7 from reset and run 16 audio samples (~1024 effective ARM7 cycles).
        aica.write_reg(0x2C00, 4, 0, 0);
        step_samples(&mut aica, &mut irqs, 16);

        let observed_ca = u32::from_le_bytes(aica.wave_ram[0x100..0x104].try_into().unwrap());
        assert_ne!(observed_ca, 0xFFFF_FFFF, "ARM7 should have finished both 17-iter delay loops");
        assert!(
            observed_ca >= 1,
            "22.05 kHz voice must advance CA >= 1 during SNDCORE's two 17-iter delay loops, got {observed_ca}"
        );
    }
}
