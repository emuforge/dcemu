//! Yamaha AICA 64-channel PCM / Yamaha 4-bit ADPCM / Noise synthesizer slot.
//!
//! Each channel occupies `0x80` bytes in the AICA register map (`0x0070_0000 + slot * 0x80`).

use dc_bus::map::AICA_RAM_SIZE;
use forge_state::{StateIo, Stateful};

use crate::tables::{
    ADPCM_SCALE, ADPCM_STEP_MAX, ADPCM_STEP_MIN, LFO_PHASE_STEP, SEND_LEVEL_TABLE, atten_to_gain,
    eg_attack_step, eg_decay_step, level_pan_gains,
};

/// Maximum 10.16 fixed-point envelope attenuation (silence).
const EG_SILENT: u32 = 0x03FF_0000;

/// Envelope Generator stage (`SGC` readback values 0..=3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EgState {
    /// Rising toward 0 dB (`AR`).
    Attack = 0,
    /// Decaying toward `DL` (`D1R`).
    Decay1 = 1,
    /// Sustaining / secondary decay (`D2R`).
    Decay2 = 2,
    /// Releasing toward silence after key-off (`RR`).
    Release = 3,
}

impl EgState {
    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Attack,
            1 => Self::Decay1,
            2 => Self::Decay2,
            _ => Self::Release,
        }
    }
}

/// Output of one channel sample tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChannelOutput {
    /// Direct stereo left contribution (scaled 16-bit-range `i32`).
    pub direct_left: i32,
    /// Direct stereo right contribution (scaled 16-bit-range `i32`).
    pub direct_right: i32,
    /// DSP input mix bus index (`ISEL`, `0..=15`).
    pub dsp_isel: usize,
    /// DSP send sample (20-bit signed contribution for `MIXS[ISEL]`).
    pub dsp_send: i32,
}

/// One Yamaha AICA sound synthesis channel (64 total).
#[derive(Clone, Debug)]
pub struct Channel {
    // --- Register fields ---
    /// Key-on bit (`+0x00[14]`, committed globally on `KYONEX`).
    pub kyonb: bool,
    /// Sound source (`+0x00[10]`: `false` = Wave RAM, `true` = noise LFSR).
    pub ssctl: bool,
    /// Loop enable (`+0x00[9]`).
    pub lpctl: bool,
    /// Sample format (`+0x00[8:7]`: `0`=PCM16, `1`=PCM8, `2`=ADPCM, `3`=ADPCM stream).
    pub pcms: u8,
    /// 21-bit Sample Start Address in Wave RAM (`+0x00[6:0] << 16 | +0x04[15:0]`).
    pub sa: u32,
    /// 16-bit Loop Start Address in samples (`+0x08`).
    pub lsa: u16,
    /// 16-bit Loop End Address in samples (`+0x0C`).
    pub lea: u16,
    /// Decay 2 Rate (`+0x10[15:11]`, 0..=31).
    pub d2r: u8,
    /// Decay 1 Rate (`+0x10[10:6]`, 0..=31).
    pub d1r: u8,
    /// Attack Rate (`+0x10[4:0]`, 0..=31).
    pub ar: u8,
    /// Loop Start Link (`+0x14[14]`).
    pub lpslnk: bool,
    /// Key Rate Scaling (`+0x14[13:10]`, `0xF` = disabled).
    pub krs: u8,
    /// Decay Level (`+0x14[9:5]`, 0..=31).
    pub dl: u8,
    /// Release Rate (`+0x14[4:0]`, 0..=31).
    pub rr: u8,
    /// Pitch Octave (`+0x18[14:11]`, 4-bit two's complement signed `-8..=+7`).
    pub oct: u8,
    /// Frequency Number Step (`+0x18[9:0]`, 0..=1023).
    pub fns: u16,
    /// LFO Reset (`+0x1C[15]`).
    pub lfore: bool,
    /// LFO Frequency (`+0x1C[14:10]`, 0..=31).
    pub lfof: u8,
    /// Pitch LFO Waveform (`+0x1C[9:8]`).
    pub plfows: u8,
    /// Pitch LFO Depth (`+0x1C[7:5]`).
    pub plfos: u8,
    /// Amplitude LFO Waveform (`+0x1C[4:3]`).
    pub alfows: u8,
    /// Amplitude LFO Depth (`+0x1C[2:0]`).
    pub alfos: u8,
    /// DSP Send Level (`+0x20[7:4]`, 0..=15).
    pub imxl: u8,
    /// DSP Input Select (`+0x20[3:0]`, 0..=15).
    pub isel: u8,
    /// Direct Send Level (`+0x24[11:8]`, 0..=15).
    pub disdl: u8,
    /// Direct Pan (`+0x24[4:0]`).
    pub dipan: u8,
    /// Total Level attenuation (`+0x28[15:8]`, 0..=255).
    pub tl: u8,
    /// Low-pass filter bypass (`+0x28[5]`: `true` = filter off).
    pub lpoff: bool,
    /// Filter resonance Q (`+0x28[4:0]`, 0..=31).
    pub q: u8,
    /// Filter cutoff envelope levels (`+0x2C..=+0x3C`, 13-bit each).
    pub flv: [u16; 5],
    /// Filter Decay 1 Rate (`+0x40[12:8]`).
    pub fd1r: u8,
    /// Filter Attack Rate (`+0x40[4:0]`).
    pub far: u8,
    /// Filter Release Rate (`+0x44[12:8]`).
    pub frr: u8,
    /// Filter Decay 2 Rate (`+0x44[4:0]`).
    pub fd2r: u8,

    // --- Runtime synthesis state ---
    /// Latched key-on state from the last `KYONEX` commit (real AICA hardware
    /// triggers key-on only on a `0 -> 1` edge of `KYONB` at `KYONEX`, so
    /// finished one-shot slots with `KYONB=1` never ghost-retrigger on unrelated
    /// `KYONEX` writes).
    pub keyed_on: bool,
    /// True while the channel is actively generating audio.
    pub active: bool,
    /// Sticky loop flag cleared when read through `MSLC` monitor (`0x2810` bit 15).
    pub looped: bool,
    /// Integer sample position relative to `sa`.
    pub sample_pos: u32,
    /// Fractional 10-bit sample phase (`0..=1023`).
    pub sample_frac: u16,
    /// Previous decoded raw sample (for linear interpolation).
    pub prev_sample: i16,
    /// Current decoded raw sample (for linear interpolation).
    pub curr_sample: i16,
    /// Current Yamaha 4-bit ADPCM predicted sample (`-32768..=32767`).
    pub adpcm_sample: i32,
    /// Current Yamaha 4-bit ADPCM step size (`127..=24576`).
    pub adpcm_step: i32,
    /// Snapshotted ADPCM sample at `LSA` (for `PCMS = 2` looping).
    pub adpcm_loop_sample: i32,
    /// Snapshotted ADPCM step at `LSA` (for `PCMS = 2` looping).
    pub adpcm_loop_step: i32,
    /// True once `PCMS = 2` loop snapshot at `LSA` has been captured.
    pub adpcm_loop_captured: bool,
    /// Next ADPCM nibble index to decode.
    pub adpcm_next_idx: u32,
    /// Current Envelope Generator stage.
    pub eg_state: EgState,
    /// Current Envelope Generator attenuation in 10.16 fixed-point (`0` = 0 dB, `EG_SILENT` = mute).
    pub eg_level: u32,
    /// Current LFO 32-bit phase accumulator.
    pub lfo_phase: u32,
    /// Pseudo-random LFSR state for noise generator / noise LFO.
    pub noise_lfsr: u32,
    /// Filter envelope current stage.
    pub fe_state: EgState,
    /// Filter cutoff current 13.12 fixed-point value.
    pub fe_level: u32,
    /// State-variable 12 dB/oct low-pass filter band state.
    pub lp_band: i32,
    /// State-variable 12 dB/oct low-pass filter low output state.
    pub lp_low: i32,
}

impl Default for Channel {
    fn default() -> Self {
        Self::new()
    }
}

impl Channel {
    /// Creates a silent channel in its hardware power-on reset state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            kyonb: false,
            ssctl: false,
            lpctl: false,
            pcms: 0,
            sa: 0,
            lsa: 0,
            lea: 0,
            d2r: 0,
            d1r: 0,
            ar: 0,
            lpslnk: false,
            krs: 0xF,
            dl: 0,
            rr: 0,
            oct: 0,
            fns: 0,
            lfore: false,
            lfof: 0,
            plfows: 0,
            plfos: 0,
            alfows: 0,
            alfos: 0,
            isel: 0,
            imxl: 0,
            disdl: 0,
            dipan: 0,
            tl: 0,
            lpoff: true,
            q: 0,
            flv: [0x1FF8; 5],
            fd1r: 0,
            far: 0,
            frr: 0,
            fd2r: 0,
            keyed_on: false,
            active: false,
            looped: false,
            sample_pos: 0,
            sample_frac: 0,
            prev_sample: 0,
            curr_sample: 0,
            adpcm_sample: 0,
            adpcm_step: ADPCM_STEP_MIN,
            adpcm_loop_sample: 0,
            adpcm_loop_step: ADPCM_STEP_MIN,
            adpcm_loop_captured: false,
            adpcm_next_idx: 0,
            eg_state: EgState::Release,
            eg_level: EG_SILENT,
            lfo_phase: 0,
            noise_lfsr: 0x1234_5678,
            fe_state: EgState::Release,
            fe_level: 0x1FF8 << 12,
            lp_band: 0,
            lp_low: 0,
        }
    }

    /// Reads a 16-bit channel register at 32-bit aligned slot offset `reg` (`0x00..=0x7C`).
    #[must_use]
    pub fn read_reg16(&self, reg: u32) -> u16 {
        match reg {
            0x00 => {
                (u16::from(self.kyonb) << 14)
                    | (u16::from(self.ssctl) << 10)
                    | (u16::from(self.lpctl) << 9)
                    | (u16::from(self.pcms & 3) << 7)
                    | ((self.sa >> 16) as u16 & 0x7F)
            }
            0x04 => (self.sa & 0xFFFF) as u16,
            0x08 => self.lsa,
            0x0C => self.lea,
            0x10 => {
                (u16::from(self.d2r & 0x1F) << 11)
                    | (u16::from(self.d1r & 0x1F) << 6)
                    | u16::from(self.ar & 0x1F)
            }
            0x14 => {
                (u16::from(self.lpslnk) << 14)
                    | (u16::from(self.krs & 0xF) << 10)
                    | (u16::from(self.dl & 0x1F) << 5)
                    | u16::from(self.rr & 0x1F)
            }
            0x18 => (u16::from(self.oct & 0xF) << 11) | (self.fns & 0x3FF),
            0x1C => {
                (u16::from(self.lfore) << 15)
                    | (u16::from(self.lfof & 0x1F) << 10)
                    | (u16::from(self.plfows & 3) << 8)
                    | (u16::from(self.plfos & 7) << 5)
                    | (u16::from(self.alfows & 3) << 3)
                    | u16::from(self.alfos & 7)
            }
            0x20 => (u16::from(self.imxl & 0xF) << 4) | u16::from(self.isel & 0xF),
            0x24 => (u16::from(self.disdl & 0xF) << 8) | u16::from(self.dipan & 0x1F),
            0x28 => {
                (u16::from(self.tl) << 8) | (u16::from(self.lpoff) << 5) | u16::from(self.q & 0x1F)
            }
            0x2C => self.flv[0] & 0x1FFF,
            0x30 => self.flv[1] & 0x1FFF,
            0x34 => self.flv[2] & 0x1FFF,
            0x38 => self.flv[3] & 0x1FFF,
            0x3C => self.flv[4] & 0x1FFF,
            0x40 => (u16::from(self.fd1r & 0x1F) << 8) | u16::from(self.far & 0x1F),
            0x44 => (u16::from(self.frr & 0x1F) << 8) | u16::from(self.fd2r & 0x1F),
            _ => 0,
        }
    }

    /// Writes a 16-bit channel register at 32-bit aligned slot offset `reg` (`0x00..=0x7C`).
    /// Returns `true` if `KYONEX` (bit 15 of `+0x00`) was asserted, triggering a global commit.
    pub fn write_reg16(&mut self, reg: u32, val: u16) -> bool {
        match reg {
            0x00 => {
                self.kyonb = (val & (1 << 14)) != 0;
                self.ssctl = (val & (1 << 10)) != 0;
                self.lpctl = (val & (1 << 9)) != 0;
                self.pcms = ((val >> 7) & 3) as u8;
                self.sa = (self.sa & 0x0000_FFFF) | ((u32::from(val & 0x7F) << 16) & 0x001F_0000);
                (val & (1 << 15)) != 0
            }
            0x04 => {
                self.sa = (self.sa & 0x001F_0000) | u32::from(val);
                false
            }
            0x08 => {
                self.lsa = val;
                false
            }
            0x0C => {
                self.lea = val;
                false
            }
            0x10 => {
                self.d2r = ((val >> 11) & 0x1F) as u8;
                self.d1r = ((val >> 6) & 0x1F) as u8;
                self.ar = (val & 0x1F) as u8;
                false
            }
            0x14 => {
                self.lpslnk = (val & (1 << 14)) != 0;
                self.krs = ((val >> 10) & 0xF) as u8;
                self.dl = ((val >> 5) & 0x1F) as u8;
                self.rr = (val & 0x1F) as u8;
                false
            }
            0x18 => {
                self.oct = ((val >> 11) & 0xF) as u8;
                self.fns = val & 0x3FF;
                false
            }
            0x1C => {
                self.lfore = (val & (1 << 15)) != 0;
                self.lfof = ((val >> 10) & 0x1F) as u8;
                self.plfows = ((val >> 8) & 3) as u8;
                self.plfos = ((val >> 5) & 7) as u8;
                self.alfows = ((val >> 3) & 3) as u8;
                self.alfos = (val & 7) as u8;
                if self.lfore {
                    self.lfo_phase = 0;
                }
                false
            }
            0x20 => {
                self.imxl = ((val >> 4) & 0xF) as u8;
                self.isel = (val & 0xF) as u8;
                false
            }
            0x24 => {
                self.disdl = ((val >> 8) & 0xF) as u8;
                self.dipan = (val & 0x1F) as u8;
                false
            }
            0x28 => {
                self.tl = ((val >> 8) & 0xFF) as u8;
                self.lpoff = (val & (1 << 5)) != 0;
                self.q = (val & 0x1F) as u8;
                false
            }
            0x2C => {
                self.flv[0] = val & 0x1FFF;
                false
            }
            0x30 => {
                self.flv[1] = val & 0x1FFF;
                false
            }
            0x34 => {
                self.flv[2] = val & 0x1FFF;
                false
            }
            0x38 => {
                self.flv[3] = val & 0x1FFF;
                false
            }
            0x3C => {
                self.flv[4] = val & 0x1FFF;
                false
            }
            0x40 => {
                self.fd1r = ((val >> 8) & 0x1F) as u8;
                self.far = (val & 0x1F) as u8;
                false
            }
            0x44 => {
                self.frr = ((val >> 8) & 0x1F) as u8;
                self.fd2r = (val & 0x1F) as u8;
                false
            }
            _ => false,
        }
    }

    /// Commits `KYONB` on a global `KYONEX` event (edge-triggered on `keyed_on`).
    pub fn commit_key(&mut self, wave_ram: &[u8]) {
        if self.kyonb && !self.keyed_on {
            self.keyed_on = true;
            self.key_on(wave_ram);
        } else if !self.kyonb && self.keyed_on {
            self.keyed_on = false;
            if self.active && self.eg_state != EgState::Release {
                self.eg_state = EgState::Release;
                self.fe_state = EgState::Release;
            }
        }
    }

    /// Starts playback from sample 0 at `SA`.
    fn key_on(&mut self, wave_ram: &[u8]) {
        self.active = true;
        self.looped = false;
        self.sample_pos = 0;
        self.sample_frac = 0;
        self.adpcm_sample = 0;
        self.adpcm_step = ADPCM_STEP_MIN;
        self.adpcm_loop_sample = 0;
        self.adpcm_loop_step = ADPCM_STEP_MIN;
        self.adpcm_loop_captured = false;
        self.adpcm_next_idx = 0;
        // Hardware always enters Attack (`SGC = 0`) on key-on so drivers polling
        // the slot monitor (`0x2810`/`0x2814`) while `CA == 0` see `SGC = Attack`
        // rather than mistaking a freshly triggered voice for a finished one.
        // Instant attack (`effective_rate(AR) >= 62`, e.g. `AR = 31` with `KRS = 15`
        // or non-negative octave) begins at 0 dB attenuation and advances to Decay1
        // on the first sample step; lower KRS-scaled rates ramp up from `EG_SILENT`.
        self.eg_state = EgState::Attack;
        self.eg_level = if self.effective_rate(self.ar) >= 62 { 0 } else { EG_SILENT };
        self.fe_state = EgState::Attack;
        self.fe_level = u32::from(self.flv[0]) << 12;
        self.lp_band = 0;
        self.lp_low = 0;
        if self.lfore {
            self.lfo_phase = 0;
        }
        // Prime initial sample pair: prev_sample holds sample at `sample_pos`,
        // curr_sample holds the lookahead sample at the next index (for click-free interpolation).
        self.prev_sample = self.decode_sample_at(0, wave_ram);
        self.curr_sample = self.decode_lookahead(0, wave_ram);
    }

    /// Decodes the lookahead sample immediately following `pos` (wrapping to `LSA` on loop).
    fn decode_lookahead(&mut self, pos: u32, wave_ram: &[u8]) -> i16 {
        let lea = u32::from(self.lea);
        let lsa = u32::from(self.lsa);
        let next_pos = pos.wrapping_add(1);
        if lea > 0 && next_pos >= lea {
            if self.lpctl {
                if self.pcms == 2 {
                    if self.adpcm_loop_captured {
                        self.adpcm_sample = self.adpcm_loop_sample;
                        self.adpcm_step = self.adpcm_loop_step;
                    } else {
                        self.adpcm_sample = 0;
                        self.adpcm_step = ADPCM_STEP_MIN;
                    }
                    self.adpcm_next_idx = lsa;
                } else if self.pcms == 3 {
                    self.adpcm_next_idx = lsa;
                }
                self.decode_sample_at(lsa, wave_ram)
            } else {
                0
            }
        } else if self.pcms == 3 && next_pos >= (AICA_RAM_SIZE as u32 * 2) {
            self.adpcm_next_idx = 0;
            self.decode_sample_at(0, wave_ram)
        } else {
            self.decode_sample_at(next_pos, wave_ram)
        }
    }

    /// Returns the `0x2810` monitor register (`[15]=LP` cleared on read, `[14:13]=SGC`, `[12:0]=EG`).
    pub fn read_monitor_eg_lp(&mut self) -> u16 {
        let lp = u16::from(self.looped);
        self.looped = false;
        let sgc = (self.eg_state as u16) & 3;
        let eg13 = ((self.eg_level >> 13) as u16) & 0x1FFF;
        (lp << 15) | (sgc << 13) | eg13
    }

    /// Returns the `0x2814` monitor register (`CA`: current sample address `[15:0]`).
    #[inline]
    #[must_use]
    pub const fn read_monitor_ca(&self) -> u16 {
        (self.sample_pos & 0xFFFF) as u16
    }

    /// Computes effective 6-bit envelope rate (`0..=63`) applying signed `KRS` key rate scaling.
    #[inline]
    fn effective_rate(&self, rate: u8) -> u32 {
        if rate == 0 {
            return 0;
        }
        let mut r = i32::from(rate) * 2;
        if self.krs != 0xF {
            let oct_signed =
                if (self.oct & 8) != 0 { i32::from(self.oct) - 16 } else { i32::from(self.oct) };
            let krs_delta = oct_signed + i32::from(self.krs) * 2 + i32::from((self.fns >> 9) & 1);
            r += krs_delta;
        }
        r.clamp(0, 63) as u32
    }

    /// Steps one Yamaha 4-bit ADPCM nibble at index `idx`.
    #[inline]
    fn decode_adpcm_nibble(&mut self, idx: u32, wave_ram: &[u8]) -> i16 {
        // Snapshot predictor state BEFORE decoding the nibble at LSA so restoring on
        // wrap and decoding LSA reproduces the exact same waveform sample.
        if self.pcms == 2 && !self.adpcm_loop_captured && idx == u32::from(self.lsa) {
            self.adpcm_loop_sample = self.adpcm_sample;
            self.adpcm_loop_step = self.adpcm_step;
            self.adpcm_loop_captured = true;
        }

        let byte_addr = (self.sa.wrapping_add(idx >> 1) as usize) & (AICA_RAM_SIZE - 1);
        let byte = wave_ram[byte_addr];
        let nibble = if (idx & 1) == 0 { byte & 0x0F } else { (byte >> 4) & 0x0F };

        let sign = (nibble >> 3) & 1;
        let mag = (nibble & 7) as usize;
        let diff = ((2 * (mag as i32) + 1) * self.adpcm_step) >> 3;
        if sign != 0 {
            self.adpcm_sample -= diff;
        } else {
            self.adpcm_sample += diff;
        }
        self.adpcm_sample = self.adpcm_sample.clamp(-32_768, 32_767);
        self.adpcm_step =
            ((self.adpcm_step * ADPCM_SCALE[mag]) >> 8).clamp(ADPCM_STEP_MIN, ADPCM_STEP_MAX);

        self.adpcm_sample as i16
    }

    /// Reads/decodes sample `idx` according to `SSCTL` and `PCMS`.
    fn decode_sample_at(&mut self, idx: u32, wave_ram: &[u8]) -> i16 {
        if self.ssctl {
            // 16-bit LFSR white noise generator.
            let bit = (self.noise_lfsr
                ^ (self.noise_lfsr >> 2)
                ^ (self.noise_lfsr >> 3)
                ^ (self.noise_lfsr >> 5))
                & 1;
            self.noise_lfsr = (self.noise_lfsr >> 1) | (bit << 31);
            return (self.noise_lfsr & 0xFFFF) as i16;
        }

        let mask = AICA_RAM_SIZE - 1;
        match self.pcms & 3 {
            0 => {
                // 16-bit signed PCM (little-endian)
                let addr = (self.sa.wrapping_add(idx.wrapping_mul(2)) as usize) & mask;
                let lo = wave_ram[addr];
                let hi = wave_ram[(addr + 1) & mask];
                i16::from_le_bytes([lo, hi])
            }
            1 => {
                // 8-bit signed PCM
                let addr = (self.sa.wrapping_add(idx) as usize) & mask;
                i16::from(wave_ram[addr] as i8) << 8
            }
            _ => {
                // 4-bit Yamaha ADPCM (PCMS = 2 looped snapshot, PCMS = 3 continuous stream)
                let mut out = self.adpcm_sample as i16;
                while self.adpcm_next_idx <= idx {
                    let cur = self.adpcm_next_idx;
                    self.adpcm_next_idx = cur.wrapping_add(1);
                    out = self.decode_adpcm_nibble(cur, wave_ram);
                }
                out
            }
        }
    }

    /// Advances LFO and returns `(pitch_mod_delta, amp_mod_atten_10bit)`.
    fn step_lfo(&mut self) -> (i32, u32) {
        if self.lfore {
            self.lfo_phase = 0;
            return (0, 0);
        }
        let prev_phase = self.lfo_phase;
        self.lfo_phase = self.lfo_phase.wrapping_add(LFO_PHASE_STEP[(self.lfof & 0x1F) as usize]);
        let phase8 = (prev_phase >> 24) as u8;

        let pitch_mod = if self.plfos == 0 {
            0
        } else {
            let wave: i32 = match self.plfows & 3 {
                0 => i32::from(phase8) - 128, // Saw
                1 => {
                    if phase8 < 128 {
                        127
                    } else {
                        -128
                    }
                } // Square
                2 => {
                    // Triangle
                    if phase8 < 64 {
                        i32::from(phase8) * 2
                    } else if phase8 < 192 {
                        255 - i32::from(phase8) * 2
                    } else {
                        i32::from(phase8) * 2 - 512
                    }
                }
                _ => ((self.noise_lfsr >> 16) as i8) as i32,
            };
            // Scale by depth (PLFOS 1..7)
            (wave << (self.plfos & 7)) >> 6
        };

        let amp_mod = if self.alfos == 0 {
            0
        } else {
            let wave: u32 = match self.alfows & 3 {
                0 => u32::from(phase8), // Saw 0..255
                1 => {
                    if phase8 < 128 {
                        0
                    } else {
                        255
                    }
                } // Square
                2 => {
                    if phase8 < 128 {
                        u32::from(phase8) * 2
                    } else {
                        (255 - u32::from(phase8)) * 2
                    }
                }
                _ => (self.noise_lfsr >> 24) & 0xFF,
            };
            (wave << (self.alfos & 7)) >> 5
        };

        (pitch_mod, amp_mod)
    }

    /// Advances the ADSR Envelope Generator by one 44.1 kHz sample.
    fn step_eg(&mut self) {
        match self.eg_state {
            EgState::Attack => {
                let eff = self.effective_rate(self.ar);
                let step = eg_attack_step(eff);
                if self.eg_level <= step {
                    self.eg_level = 0;
                    if !self.lpslnk || self.sample_pos >= u32::from(self.lsa) {
                        self.eg_state = EgState::Decay1;
                    }
                } else {
                    self.eg_level -= step;
                }
            }
            EgState::Decay1 => {
                let dl_target = if self.dl >= 31 {
                    EG_SILENT
                } else {
                    u32::from(self.dl) << 21 // dl * 32 in 10.16 fixed point
                };
                if self.eg_level >= dl_target {
                    self.eg_state = EgState::Decay2;
                } else {
                    let eff = self.effective_rate(self.d1r);
                    let step = eg_decay_step(eff);
                    self.eg_level = self.eg_level.saturating_add(step).min(dl_target);
                    if self.eg_level >= dl_target {
                        self.eg_state = EgState::Decay2;
                    }
                }
            }
            EgState::Decay2 => {
                let eff = self.effective_rate(self.d2r);
                let step = eg_decay_step(eff);
                self.eg_level = self.eg_level.saturating_add(step).min(EG_SILENT);
                if self.eg_level >= EG_SILENT && self.d2r != 0 {
                    self.active = false;
                }
            }
            EgState::Release => {
                let eff = self.effective_rate(self.rr);
                let step = eg_decay_step(eff);
                self.eg_level = self.eg_level.saturating_add(step).min(EG_SILENT);
                if self.eg_level >= EG_SILENT {
                    self.active = false;
                }
            }
        }
    }

    /// Steps the 12 dB/oct resonant low-pass filter envelope and filters one sample.
    fn apply_lowpass(&mut self, sample: i32) -> i32 {
        if self.lpoff {
            return sample;
        }
        // Advance filter cutoff envelope toward current stage target.
        let (target, rate) = match self.fe_state {
            EgState::Attack => (u32::from(self.flv[1]) << 12, self.far),
            EgState::Decay1 => (u32::from(self.flv[2]) << 12, self.fd1r),
            EgState::Decay2 => (u32::from(self.flv[3]) << 12, self.fd2r),
            EgState::Release => (u32::from(self.flv[4]) << 12, self.frr),
        };
        let step = eg_decay_step(u32::from(rate) * 2) >> 1;
        if step > 0 {
            if self.fe_level < target {
                self.fe_level = self.fe_level.saturating_add(step).min(target);
            } else if self.fe_level > target {
                self.fe_level = self.fe_level.saturating_sub(step).max(target);
            }
            if self.fe_level == target {
                self.fe_state = match self.fe_state {
                    EgState::Attack => EgState::Decay1,
                    EgState::Decay1 => EgState::Decay2,
                    other => other,
                };
            }
        }

        let flv = (self.fe_level >> 12).min(0x1FFF) as i32;
        // On Yamaha AICA, FLV >= 0x1FF0 is fully open (~Nyquist) and Q <= 4 is
        // flat/damped (<= 0 dB resonance); bypass cleanly so dry/BGM channels
        // configured with LPOFF=0, FLV=0x1FF8, Q=4 are never muffled.
        if flv >= 0x1FF0 && self.q <= 4 {
            self.lp_low = sample;
            self.lp_band = 0;
            return sample;
        }

        // 2x-oversampled state-variable 2-pole low-pass filter in Q12 fixed point:
        // Exponential-like FLV cutoff mapping (0x0000 -> ~35 Hz, 0x1FF8 -> ~18 kHz)
        // with Q=0..=4 damped/flat and Q=5..=31 smooth resonance without blowup.
        let oct = (flv >> 10).clamp(0, 7) as u32;
        let frac = flv & 0x3FF;
        let f_exp = ((1024 + frac) << oct) >> 7; // ~8..2048 in Q12 (at 2x Fs = 88.2 kHz)
        let f = f_exp.clamp(8, 2200);
        let q_excess = i32::from(self.q.saturating_sub(4));
        let damp = (5792 - q_excess * 185).clamp(768, 5792); // sqrt(2) Q12 down to ~0.187
        for _ in 0..2 {
            let high = sample - self.lp_low - ((damp * self.lp_band) >> 12);
            self.lp_band = (self.lp_band + ((f * high) >> 12)).clamp(-65_536, 65_535);
            self.lp_low = (self.lp_low + ((f * self.lp_band) >> 12)).clamp(-32_768, 32_767);
        }
        self.lp_low
    }

    /// Computes one 44.1 kHz audio sample for this channel and advances phase/EG/LFO/filter.
    pub fn step(&mut self, wave_ram: &[u8]) -> ChannelOutput {
        if !self.active {
            return ChannelOutput::default();
        }

        let (pitch_lfo, amp_lfo) = self.step_lfo();

        // Linear interpolation between prev_sample and curr_sample using 10-bit fractional phase.
        let frac = i32::from(self.sample_frac);
        let raw = (i32::from(self.prev_sample) * (1024 - frac)
            + i32::from(self.curr_sample) * frac)
            >> 10;

        // Optional 12 dB/oct resonant low-pass filter.
        let filtered = self.apply_lowpass(raw);

        // Apply Total Level (8-bit << 2) + EG (10-bit) + Amplitude LFO.
        let eg10 = self.eg_level >> 16;
        let total_atten = (u32::from(self.tl) << 2).saturating_add(eg10).saturating_add(amp_lfo);
        let gain = atten_to_gain(total_atten);
        let scaled = (filtered * gain) >> 16;

        // Direct stereo mix (`DISDL` / `DIPAN`).
        let (gl, gr) = level_pan_gains(self.disdl, self.dipan);
        let direct_left = (scaled * gl) >> 12;
        let direct_right = (scaled * gr) >> 12;

        // DSP input mix send (`ISEL` / `IMXL`).
        let imxl_gain = SEND_LEVEL_TABLE[(self.imxl & 0xF) as usize];
        let dsp_send = if imxl_gain > 0 { (scaled * imxl_gain) >> 8 } else { 0 };

        // Advance phase: step = (1024 + FNS + pitch_lfo) shifted by signed OCT (-8..+7).
        let oct_signed =
            if (self.oct & 8) != 0 { i32::from(self.oct) - 16 } else { i32::from(self.oct) };
        let base_step = (1024 + i32::from(self.fns) + pitch_lfo).max(1) as u32;
        let phase_step = if oct_signed >= 0 {
            base_step.wrapping_shl(oct_signed as u32)
        } else {
            (base_step >> ((-oct_signed) as u32)).max(1)
        };

        let new_frac_total = u32::from(self.sample_frac) + phase_step;
        let int_advance = new_frac_total >> 10;
        self.sample_frac = (new_frac_total & 0x3FF) as u16;

        if int_advance > 0 {
            self.advance_samples(int_advance, wave_ram);
        }

        // Advance ADSR envelope generator.
        self.step_eg();

        ChannelOutput { direct_left, direct_right, dsp_isel: (self.isel & 0xF) as usize, dsp_send }
    }

    /// Advances integer sample index by `count`, decoding intermediate ADPCM nibbles and
    /// handling one-shot stop or forward looping (`LSA..LEA`).
    fn advance_samples(&mut self, count: u32, wave_ram: &[u8]) {
        let lea = u32::from(self.lea);
        let lsa = u32::from(self.lsa);

        for _ in 0..count {
            self.prev_sample = self.curr_sample;
            self.sample_pos = self.sample_pos.wrapping_add(1);

            if lea > 0 && self.sample_pos >= lea {
                self.looped = true;
                if self.lpctl {
                    self.sample_pos = lsa;
                } else {
                    self.active = false;
                    self.eg_state = EgState::Release;
                    self.eg_level = EG_SILENT;
                    self.curr_sample = 0;
                    return;
                }
            } else if self.pcms == 3 && self.sample_pos >= (AICA_RAM_SIZE as u32 * 2) {
                self.sample_pos = 0;
            }

            self.curr_sample = self.decode_lookahead(self.sample_pos, wave_ram);
        }
    }
}

impl Stateful for Channel {
    fn state(&mut self, io: &mut StateIo) {
        self.kyonb.state(io);
        self.ssctl.state(io);
        self.lpctl.state(io);
        self.pcms.state(io);
        self.sa.state(io);
        self.lsa.state(io);
        self.lea.state(io);
        self.d2r.state(io);
        self.d1r.state(io);
        self.ar.state(io);
        self.lpslnk.state(io);
        self.krs.state(io);
        self.dl.state(io);
        self.rr.state(io);
        self.oct.state(io);
        self.fns.state(io);
        self.lfore.state(io);
        self.lfof.state(io);
        self.plfows.state(io);
        self.plfos.state(io);
        self.alfows.state(io);
        self.alfos.state(io);
        self.isel.state(io);
        self.imxl.state(io);
        self.disdl.state(io);
        self.dipan.state(io);
        self.tl.state(io);
        self.lpoff.state(io);
        self.q.state(io);
        for v in &mut self.flv {
            v.state(io);
        }
        self.fd1r.state(io);
        self.far.state(io);
        self.frr.state(io);
        self.fd2r.state(io);
        self.active.state(io);
        self.looped.state(io);
        self.sample_pos.state(io);
        self.sample_frac.state(io);
        self.prev_sample.state(io);
        self.curr_sample.state(io);
        self.adpcm_sample.state(io);
        self.adpcm_step.state(io);
        self.adpcm_loop_sample.state(io);
        self.adpcm_loop_step.state(io);
        self.adpcm_loop_captured.state(io);
        self.adpcm_next_idx.state(io);

        let mut eg_u8 = self.eg_state as u8;
        eg_u8.state(io);
        self.eg_state = EgState::from_u8(eg_u8);
        self.eg_level.state(io);

        self.lfo_phase.state(io);
        self.noise_lfsr.state(io);

        let mut fe_u8 = self.fe_state as u8;
        fe_u8.state(io);
        self.fe_state = EgState::from_u8(fe_u8);
        self.fe_level.state(io);

        self.lp_band.state(io);
        self.lp_low.state(io);
    }
}
