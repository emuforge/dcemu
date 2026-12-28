//! Clean-room lookup tables and fixed-point conversion helpers for Yamaha AICA.
//!
//! References:
//! - Public Yamaha ADPCM-B / YMF278 / SCSP-family step adaptation constants
//! - Public KallistiOS (`dc/spu.h`, `dc/sound/aica_comm.h`) and `dreamcast.wiki`

/// Yamaha 4-bit ADPCM step-size adaptation scale factors (divided by 256).
pub const ADPCM_SCALE: [i32; 8] = [230, 230, 230, 230, 307, 409, 512, 614];

/// Minimum Yamaha 4-bit ADPCM quantization step size.
pub const ADPCM_STEP_MIN: i32 = 127;

/// Maximum Yamaha 4-bit ADPCM quantization step size.
pub const ADPCM_STEP_MAX: i32 = 24_576;

/// 3 dB per step linear gain table (`0` = mute, `1..=15` = -42 dB .. 0 dB, 0 dB = 4096).
/// Used for `DISDL`, `IMXL`, `EFSDL`, and `MVOL`.
pub const SEND_LEVEL_TABLE: [i32; 16] =
    [0, 32, 45, 64, 91, 128, 181, 256, 362, 512, 724, 1024, 1448, 2048, 2896, 4096];

/// Panning attenuation table (`0` = 0 dB / 4096, `1..=14` = -3 dB .. -42 dB, `15` = mute).
/// Used for `DIPAN` and `EFPAN`.
pub const PAN_ATTEN_TABLE: [i32; 16] =
    [4096, 2896, 2048, 1448, 1024, 724, 512, 362, 256, 181, 128, 91, 64, 45, 32, 0];

/// Exact 64-entry fractional base-2 decay table: `round(65535 * 2^(-i / 64))` for `i in 0..64`.
/// Every 64 attenuation steps (0.09375 dB/step * 64 = 6.0 dB) shifts right by 1.
const EXP2_FRAC_64: [u16; 64] = [
    65535, 64829, 64131, 63440, 62757, 62081, 61412, 60751, 60096, 59449, 58809, 58175, 57548,
    56928, 56315, 55709, 55109, 54515, 53928, 53347, 52772, 52204, 51641, 51085, 50535, 49991,
    49452, 48919, 48393, 47871, 47356, 46846, 46341, 45842, 45348, 44860, 44376, 43898, 43426,
    42958, 42495, 42037, 41585, 41137, 40694, 40255, 39822, 39393, 38968, 38549, 38133, 37723,
    37316, 36914, 36517, 36123, 35734, 35349, 34969, 34592, 34219, 33851, 33486, 33126,
];

/// Converts a 10-bit total attenuation (`0` = 0 dB full scale, `1023` = silence)
/// into a 16-bit unsigned linear amplitude multiplier (`0..=65535`).
#[inline]
#[must_use]
pub const fn atten_to_gain(atten: u32) -> i32 {
    if atten >= 960 {
        return 0;
    }
    let shift = atten >> 6;
    let frac = (atten & 63) as usize;
    (EXP2_FRAC_64[frac] >> shift) as i32
}

/// Computes stereo left/right fixed-point gain multipliers (`0..=4096` each) from
/// a 4-bit send level (`0..=15`) and a 5-bit pan register (`DIPAN` / `EFPAN`).
///
/// On Yamaha AICA, `pan[4] == 1` (`0x10..=0x1F`) attenuates the right channel
/// (panning left), and `pan[4] == 0` (`0x00..=0x0F`) attenuates the left channel
/// (panning right). `pan[3:0] == 0` (`0x00` or `0x10`) is dead center.
#[inline]
#[must_use]
pub const fn level_pan_gains(level: u8, pan: u8) -> (i32, i32) {
    let base = SEND_LEVEL_TABLE[(level & 0xF) as usize];
    if base == 0 {
        return (0, 0);
    }
    let atten = PAN_ATTEN_TABLE[(pan & 0xF) as usize];
    let reduced = (base * atten) >> 12;
    if (pan & 0x10) != 0 {
        // Bit 4 = 1: pan left (right attenuated; 0x1F = hard left)
        (base, reduced)
    } else {
        // Bit 4 = 0: pan right (left attenuated; 0x0F = hard right)
        (reduced, base)
    }
}

/// Effective envelope rate (`0..=63`) to per-sample step in 10.16 fixed-point attenuation
/// (`0x03FF_0000` = full 10-bit span).
///
/// Effective rates `0..=1` hold (0 step). Higher rates double every 4 steps, matching
/// Yamaha SCSP/AICA hardware decay times at 44.1 kHz (`eff_rate=4` ~59s, `eff_rate=16` ~7.3s,
/// `eff_rate=32` ~457ms, `eff_rate=48` ~29ms, `eff_rate>=60` instant).
#[inline]
#[must_use]
pub const fn eg_decay_step(eff_rate: u32) -> u32 {
    if eff_rate < 2 {
        return 0;
    }
    if eff_rate >= 60 {
        return 0x03FF_0000;
    }
    // Base mantissas for eff_rate % 4 = [0, 1, 2, 3], doubling every 4 steps.
    const MANT: [u32; 4] = [13, 15, 18, 22];
    let shift = eff_rate >> 2;
    let base = MANT[(eff_rate & 3) as usize];
    let step = base << shift;
    if step > 0x03FF_0000 { 0x03FF_0000 } else { step }
}

/// Effective envelope attack rate (`0..=63`) to per-sample attack step in 10.16 fixed-point.
///
/// On Yamaha SCSP/AICA hardware, effective rates `60` (~0.6 ms) and `61` (~0.4 ms)
/// still have short finite attack ramps, while `62..=63` are instantaneous (`0.0 ms`).
#[inline]
#[must_use]
pub const fn eg_attack_step(eff_rate: u32) -> u32 {
    if eff_rate < 2 {
        return 0;
    }
    if eff_rate >= 62 {
        return 0x03FF_0000;
    }
    const MANT: [u32; 4] = [13, 15, 18, 22];
    let shift = eff_rate >> 2;
    let base = MANT[(eff_rate & 3) as usize];
    let decay_step = base << shift;
    // Attack curves on Yamaha SCSP/AICA complete roughly 6x-7x faster than decay
    // for the same rate index (eff=60 ~0.59 ms / 26 samples, eff=61 ~0.51 ms / 23 samples).
    let step = decay_step.saturating_mul(6);
    if step > 0x03FF_0000 { 0x03FF_0000 } else { step }
}

/// Per-sample 32-bit LFO phase increments for `LFOF = 0..=31` (~0.17 Hz to ~172 Hz at 44.1 kHz).
pub const LFO_PHASE_STEP: [u32; 32] = [
    16_500,
    22_000,
    29_300,
    39_100,
    52_100,
    69_500,
    92_600,
    123_500,
    164_700,
    219_600,
    292_800,
    390_400,
    520_500,
    694_000,
    925_400,
    1_233_800,
    1_645_100,
    2_193_500,
    2_924_600,
    3_899_500,
    5_199_300,
    6_932_400,
    9_243_200,
    12_324_300,
    16_432_400,
    21_909_900,
    29_213_200,
    38_950_900,
    51_934_500,
    69_246_000,
    92_328_000,
    123_104_000,
];

/// Compresses a 24-bit signed DSP value into Yamaha AICA 16-bit pseudo-floating-point format
/// (`NOFL = 0`: bit 15 = sign, bits 14..11 = exponent 0..7, bits 10..0 = 11-bit mantissa).
#[inline]
#[must_use]
pub const fn dsp_pack_float16(sample24: i32) -> u16 {
    let val = (sample24 << 8) >> 8; // sign-extend 24-bit
    let sign = ((val >> 23) & 1) as u32;
    let mag = if sign != 0 { (!val) as u32 } else { val as u32 } & 0x007F_FFFF;

    // Count leading zero bits in bits [22:16], capped at 7.
    let mut exp: u32 = 0;
    let mut probe = mag;
    while exp < 7 && (probe & 0x0040_0000) == 0 {
        probe <<= 1;
        exp += 1;
    }

    let shift = if exp < 7 { 11 - exp } else { 5 };
    let mant = ((val as u32) >> shift) & 0x7FF;
    ((sign << 15) | (exp << 11) | mant) as u16
}

/// Decompresses a Yamaha AICA 16-bit pseudo-floating-point value (`NOFL = 0`) into a
/// 24-bit signed DSP value.
#[inline]
#[must_use]
pub const fn dsp_unpack_float16(packed: u16) -> i32 {
    let sign = (packed >> 15) & 1;
    let raw_exp = ((packed >> 11) & 0xF) as u32;
    let exp = if raw_exp > 7 { 7 } else { raw_exp };
    let mant = (packed & 0x7FF) as u32;

    let mut val = if sign != 0 { 0xFFFF_F800 | mant } else { mant };
    if exp < 7 {
        // Restore implicit leading bit opposite to sign.
        if sign == 0 {
            val |= 0x800;
        } else {
            val &= !0x800;
        }
        val <<= 11 - exp;
    } else {
        val <<= 5;
    }
    ((val as i32) << 8) >> 8
}
