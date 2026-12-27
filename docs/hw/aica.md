# Yamaha AICA Sound & RTC Subsystem (`dc-aica`)

The Sega Dreamcast audio subsystem is built around the Yamaha **AICA** sound processor, combining
an embedded **ARM7DI** (ARMv3) CPU, **64 PCM / ADPCM sound channels**, a **128-step Audio DSP**,
**2 MiB of shared Wave RAM**, three hardware timers, dual interrupt controllers, and a battery-backed
**Real-Time Clock (RTC)**.

## Dual-CPU Memory Map

| Resource | SH-4 Physical Address | ARM7DI Address | Notes |
|---|---|---|---|
| **AICA Wave RAM (2 MiB)** | `0x0080_0000` - `0x009F_FFFF` | `0x0000_0000` - `0x001F_FFFF` | Mirrored across `0x0000_0000..=0x007F_FFFF` on ARM7 |
| **64 Channel Slots** | `0x0070_0000` - `0x0070_1FFF` | `0x0080_0000` - `0x0080_1FFF` | `0x80` bytes per slot (`+0x00..=+0x44`) |
| **DSP / CDDA Return Mix** | `0x0070_2000` - `0x0070_2047` | `0x0080_2000` - `0x0080_2047` | 16 `EFREG` + 2 `EXTS` (`EFSDL`/`EFPAN`) |
| **Common / Timers / IRQs** | `0x0070_2800` - `0x0070_2D07` | `0x0080_2800` - `0x0080_2D07` | `MVOL`, `RBP`/`RBL`, `MSLC`/`CA`/`LP`, `TIMA..C`, `SC*`/`MC*`, `ARMRST`, `INTREQ` |
| **128-Step DSP** | `0x0070_3000` - `0x0070_45FF` | `0x0080_3000` - `0x0080_45FF` | `COEF`, `MADRS`, `MPRO`, `TEMP`, `MEMS`, `MIXS`, `EFREG`, `EXTS` |
| **Real-Time Clock (RTC)** | `0x0071_0000` - `0x0071_000B` | Not mapped | 32-bit seconds counter since `1950-01-01 00:00:00` |

Registers are 16-bit wide internally on 32-bit boundaries; `dc-aica` supports 8-bit, 16-bit, and
32-bit accesses from both the SH-4 and ARM7DI.

## Clocking & ARM7DI Execution

- **Crystal**: `45.1584 MHz` (`44,100 Hz * 1024`).
- **Audio Output**: `44,100 Hz` interleaved 16-bit stereo PCM, paced accurately against the
  `200 MHz` SH-4 master cycle counter via exact integer accumulation.
- **ARM7DI Core**: Runs at `22.5792 MHz` (**512 ARM7 cycles per 44.1 kHz sample**) via
  `forge-arm7tdmi` configured in `ArmArch::Armv3` mode:
  - Resets to Supervisor mode (`CPSR = 0xD3`, `I=1`, `F=1`, `PC = 0`) when `ARMRST` (`0x2C00` bit 0)
    transitions from `1` to `0`.
  - Runs strictly in 32-bit ARM mode (Thumb bit masked off; ARMv4T-only opcodes trap as undefined).
  - Unaligned 32-bit loads rotate right by `(addr & 3) * 8`.
  - All AICA `SCIEB & SCIPD` interrupt sources are wired to ARM7 **FIQ** (`0x0000_001C`) with
    3-bit priority encoding (`SCILV0..2` -> `INTREQ` at `0x2D00`).

## 64-Channel Synthesizer (`channel.rs`)

Each slot supports:
- **Waveforms (`PCMS` / `SSCTL`)**: 16-bit signed PCM (`0`), 8-bit signed PCM (`1`), 4-bit Yamaha
  ADPCM (`2` with `LSA` predictor snapshot on loop wrap, `3` continuous streaming ring-buffer
  ADPCM), and 16-bit LFSR noise (`SSCTL = 1`).
- **Global Key-On (`KYONEX`)**: Writing bit 15 of `+0x00` on any slot commits `KYONB` across all
  64 slots simultaneously.
- **Pitch & Interpolation**: Signed 4-bit `OCT` (`-8..+7`) and 10-bit `FNS` fractional phase
  increment with linear interpolation between adjacent samples.
- **Envelope Generator (ADSR)**: Attack (`AR`), Decay 1 (`D1R` -> `DL`), Decay 2 (`D2R`), Release
  (`RR`), Key Rate Scaling (`KRS`), and Loop Start Link (`LPSLNK`).
- **LFO & Resonant Filter**: 4-waveform Pitch/Amplitude LFO (`LFORE`, `LFOF`, `PLFO*`, `ALFO*`)
  and 2-pole 12 dB/oct state-variable resonant low-pass filter (`LPOFF`, `Q`, `FLV0..4`,
  `FAR`/`FD1R`/`FD2R`/`FRR`).
- **Monitor Readback**: `MSLC` (`0x280C[13:8]`) selects a channel whose sticky `LP` flag (cleared
  on read) + `SGC` + `EG` are exposed at `0x2810` and 16-bit `CA` sample position at `0x2814`.

## 128-Step Audio DSP (`dsp.rs`)

Executes 128 microcode steps (`MPRO`) per 44.1 kHz sample (skipped in O(1) when `MPRO` is empty):
- Channels send into `MIXS[0..15]` via `ISEL`/`IMXL`.
- Wave RAM ring buffer (`RBP`/`RBL`/`MDEC_CT`) supports both 16-bit linear (`NOFL = 1`) and
  Yamaha 16-bit pseudo-floating-point (`NOFL = 0`) delay-line storage.
- Outputs `EFREG[0..15]` and external GD-ROM CD-DA stereo inputs `EXTS[0..1]` are mixed into the
  final stereo bus via the 18 `EFSDL`/`EFPAN` return channels (`0x2000..=0x2047`) and scaled by
  Master Volume (`MVOL`) and `MONO` downmix.

## Timers, Interrupts & RTC

- **Timers A, B, C** (`0x2890`, `0x2894`, `0x2898`): 8-bit up-counters with `2^prescale`
  (`1..=128` samples) prescalers raising bits 6, 7, and 8 of `SCIPD` and `MCIPD` on overflow.
- **Dual Interrupt Controllers**: `SCIEB`/`SCIPD`/`SCIRE` (`0x289C..0x28A4`) drive ARM7 FIQ;
  `MCIEB`/`MCIPD`/`MCIRE` (`0x28B4..0x28BC`) drive SH-4 HOLLY external interrupt `ISTEXT::AICA`.
  Bit 5 (`CPU_INT`) allows bidirectional SH-4 <-> ARM7 software interrupts.
- **Real-Time Clock** (`0x0071_0000..=0x0071_000B`): 32-bit seconds counter ticking at 1 Hz from
  the Dreamcast epoch (`1950-01-01 00:00:00`), gated by the write-enable latch at `0x0071_0008`.

## Savestates

Serialized under section tag `AICA` (version 1) in `forge-state`, capturing Wave RAM, ARM7DI
(`ARM7` v1 with `ArmArch::Armv3`), all 64 channels, full 128-step DSP memories, timers, interrupt
registers, RTC, and sample pacing accumulators.
