//! Sega Dreamcast master clock domains and cycle accounting.
//!
//! All subsystems advance on a single monotonic SH-4 master cycle counter
//! (`200_000_000` Hz) so lazy catch-up, event scheduling, and deterministic
//! software execution agree to the cycle.

/// Master cycle timestamp in SH-4 CPU cycles (`200 MHz`).
pub type Cycle = u64;

/// Scheduled event timestamp in SH-4 CPU cycles.
pub type Deadline = u64;

/// Sentinel timestamp indicating no scheduled event is pending.
pub const NEVER: Deadline = u64::MAX;

/// Hitachi SH-4 (SH7091) CPU frequency in Hz (`200 MHz`).
pub const SH4_HZ: u64 = 200_000_000;

/// HOLLY ASIC system bus clock frequency in Hz (`100 MHz`).
pub const HOLLY_HZ: u64 = 100_000_000;

/// PowerVR2 CLX2 core clock frequency in Hz (`100 MHz`).
pub const PVR_HZ: u64 = 100_000_000;

/// Yamaha AICA master audio crystal frequency in Hz (`45.1584 MHz = 44,100 * 1024`).
pub const AICA_CRYSTAL_HZ: u64 = 45_158_400;

/// Standard Dreamcast AICA PCM stereo output sample rate in Hz (`44.1 kHz`).
pub const AUDIO_HZ: u32 = 44_100;

/// Hardware clock domain identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Domain {
    /// SH-4 main CPU (`200 MHz`).
    Sh4,
    /// HOLLY system bus (`100 MHz`).
    Holly,
    /// PowerVR2 CLX2 graphics core (`100 MHz`).
    Pvr2,
    /// Yamaha AICA sound engine (`44.1 kHz` sample domain / `45.1584 MHz` crystal).
    Aica,
    /// GD-ROM optical drive.
    Gdrom,
}

/// Converts a count of SH-4 cycles to whole AICA audio samples at `44,100 Hz`
/// using integer arithmetic (truncating toward zero).
#[inline]
#[must_use]
pub const fn sh4_cycles_to_audio_samples(cycles: u64) -> u64 {
    (cycles as u128 * AUDIO_HZ as u128 / SH4_HZ as u128) as u64
}

/// Approximate SH-4 cycles per NTSC 59.94 Hz frame (`200_000_000 * 1001 / 60000`).
pub const SH4_CYCLES_PER_NTSC_FRAME: u64 = 3_336_667;

/// Approximate SH-4 cycles per PAL 50.00 Hz frame (`200_000_000 / 50`).
pub const SH4_CYCLES_PER_PAL_FRAME: u64 = 4_000_000;

/// Lazy catch-up contract for subsystems scheduled on the master SH-4 clock.
pub trait Timed {
    /// Advances this subsystem up to SH-4 master cycle `now`.
    fn catch_up(&mut self, now: Cycle);

    /// Earliest SH-4 cycle at which this subsystem may produce an externally
    /// observable event (such as an interrupt or DMA completion). Returning
    /// [`NEVER`] means no pending event.
    fn next_event(&self) -> Deadline {
        NEVER
    }
}
