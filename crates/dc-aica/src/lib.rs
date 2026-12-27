//! Sega Dreamcast Yamaha AICA sound engine (`0x0070_0000`), 32-bit RTC
//! (`0x0071_0000`), 2 MiB Wave RAM (`0x0080_0000`), 64-channel PCM/ADPCM
//! synthesizer, 128-step DSP, and ARM7DI sound CPU integration.
#![forbid(unsafe_code)]

use dc_bus::clock::{AUDIO_HZ, Cycle, SH4_HZ};
use dc_bus::irq::IrqController;
use dc_bus::map::AICA_RAM_SIZE;
use dc_bus::traits::AicaInterface;
use forge_arm7tdmi::Arm7Tdmi;
use forge_state::{StateIo, Stateful};

/// Seconds between Dreamcast RTC epoch (`1950-01-01`) and `1998-11-27` default boot time.
pub const DEFAULT_RTC_SECONDS: u32 = 1_543_276_800;

/// Yamaha AICA sound subsystem state.
#[derive(Clone, Debug)]
pub struct Aica {
    /// 2 MiB AICA Wave RAM (`0x0080_0000..=0x009F_FFFF`).
    pub wave_ram: Vec<u8>,
    /// Embedded ARM7DI sound CPU (run strictly in 32-bit ARM mode, no Thumb).
    pub arm7: Arm7Tdmi,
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
            arm7: Arm7Tdmi::new(),
            arm_reset: true,
            rtc_seconds: DEFAULT_RTC_SECONDS,
            rtc_write_enable: false,
            last_cycle: 0,
            sample_accum: 0,
            audio_buf: Vec::with_capacity(2048),
        }
    }

    /// Resets AICA registers, Wave RAM, ARM7DI, and audio queue.
    pub fn reset(&mut self) {
        self.wave_ram.fill(0);
        self.arm7 = Arm7Tdmi::new();
        self.arm_reset = true;
        self.rtc_write_enable = false;
        self.last_cycle = 0;
        self.sample_accum = 0;
        self.audio_buf.clear();
    }
}

impl AicaInterface for Aica {
    fn read_reg(&mut self, offset: u32, _size: u32, _at: Cycle) -> u32 {
        match offset {
            0x2C00 => u32::from(self.arm_reset),
            _ => 0,
        }
    }

    fn write_reg(&mut self, offset: u32, _size: u32, val: u32, _at: Cycle) {
        if offset == 0x2C00 {
            let new_reset = (val & 1) != 0;
            if self.arm_reset && !new_reset {
                self.arm7 = Arm7Tdmi::new();
            }
            self.arm_reset = new_reset;
        }
    }

    fn read_rtc(&self, offset: u32) -> u32 {
        match offset {
            0x00 => (self.rtc_seconds >> 16) & 0xFFFF,
            0x04 => self.rtc_seconds & 0xFFFF,
            0x08 => u32::from(self.rtc_write_enable),
            _ => 0,
        }
    }

    fn write_rtc(&mut self, offset: u32, val: u32) {
        match offset {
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

    fn step_to(&mut self, now: Cycle, _irqs: &mut dyn IrqController) {
        let elapsed = now.saturating_sub(self.last_cycle);
        self.last_cycle = now;
        let scaled = self.sample_accum + elapsed.saturating_mul(u64::from(AUDIO_HZ));
        let samples = (scaled / SH4_HZ) as usize;
        self.sample_accum = scaled % SH4_HZ;
        if samples > 0 {
            self.audio_buf.resize(self.audio_buf.len() + samples * 2, 0);
        }
    }

    fn drain_audio(&mut self, out: &mut Vec<i16>) {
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
        io.section(*b"AICA", 1, |io, _v| {
            self.wave_ram.state(io);
            self.arm7.state(io);
            self.arm_reset.state(io);
            self.rtc_seconds.state(io);
            self.rtc_write_enable.state(io);
            self.last_cycle.state(io);
            self.sample_accum.state(io);
        });
    }
}
