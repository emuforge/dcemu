# Yamaha AICA Sound & RTC Subsystem (`dc-aica`)

The Sega Dreamcast audio subsystem is built around the Yamaha **AICA** sound processor, combining
an embedded **ARM7DI** (ARMv3) CPU, **64 PCM / ADPCM sound channels**, a **128-step Audio DSP**,
**2 MiB of shared Wave RAM**, three hardware timers, dual interrupt controllers, and a
battery-backed **Real-Time Clock (RTC)**.

In `dcemu`, the AICA synthesizer, DSP, timers, interrupts, and RTC live in `crates/dc-aica`,
while the ARM7DI CPU core (interpreter + native `x86_64` and 1:1 `aarch64` ARMv3 JITs) lives in
the shared `forge-arm7tdmi` crate (`../forge/crates/forge-arm7tdmi`).

## Dual-CPU Memory Map

| Resource | SH-4 physical address | ARM7DI address | Notes |
|---|---|---|---|
| **AICA Wave RAM (2 MiB)** | `0x0080_0000..=0x009F_FFFF` | `0x0000_0000..=0x001F_FFFF` | Mirrored across `0x0000_0000..=0x007F_FFFF` on ARM7 |
| **64 Channel Slots** | `0x0070_0000..=0x0070_1FFF` | `0x0080_0000..=0x0080_1FFF` | `0x80` bytes per slot (`+0x00..=+0x44`) |
| **DSP / CDDA Return Mix** | `0x0070_2000..=0x0070_2047` | `0x0080_2000..=0x0080_2047` | 16 `EFREG` + 2 `EXTS` (`EFSDL`/`EFPAN`) |
| **Common / Timers / IRQs** | `0x0070_2800..=0x0070_2D07` | `0x0080_2800..=0x0080_2D07` | `MVOL`, `RBP`/`RBL`, `MSLC`/`CA`/`LP`, `TIMA..C`, `SC*`/`MC*`, `ARMRST`, `INTREQ` |
| **128-Step DSP** | `0x0070_3000..=0x0070_45FF` | `0x0080_3000..=0x0080_45FF` | `COEF`, `MADRS`, `MPRO`, `TEMP`, `MEMS`, `MIXS`, `EFREG`, `EXTS` |
| **Real-Time Clock (RTC)** | `0x0071_0000..=0x0071_000B` | Not mapped | 32-bit seconds counter since `1950-01-01 00:00:00` |

Registers are 16-bit wide internally on 32-bit boundaries; `dc-aica` supports 8-bit, 16-bit, and
32-bit accesses from both the SH-4 and ARM7DI.

## Clocking & ARM7DI Execution (`forge-arm7tdmi`)

- **Crystal:** `45.1584 MHz` (`44,100 Hz * 1024`).
- **Audio output:** `44,100 Hz` interleaved 16-bit stereo PCM, paced accurately against the
  `200 MHz` SH-4 master cycle counter via exact rational accumulation.
- **ARM7DI core (`ArmArch::Armv3`):** Runs at an effective `2.8224 MHz` (**64 ARM7 cycles per
  44.1 kHz sample**, matching real Wave RAM bus-arbitrated ARM7DI throughput where instruction
  fetches compete with 64-channel audio and DSP DMA), stepped sample-by-sample in lockstep with
  the 44.1 kHz synthesizer so SH-4 / ARM7 command ring buffers and `CA` monitor polling loops
  stay tightly synchronized without multi-sample batching lag or overly fast ARM7 spin loops:
  - Resets to Supervisor mode (`CPSR = 0xD3`, `I=1`, `F=1`, `PC = 0`) when `ARMRST` (`0x2C00`
    bit 0) transitions from `1` to `0`. Bits `[9:8]` of `0x2C00` expose the read/write `VREG`
    video cable strap latch initialized from SH-4 `PDTRA[9:8]` on HLE boot (read by Katana /
    Shinobi `syCblCheck`).
  - Runs strictly in 32-bit ARM mode (Thumb bit masked off; ARMv4T-only opcodes trap as
    undefined).
  - Unaligned 32-bit loads rotate right by `(addr & 3) * 8`.
  - All AICA `SCIEB & SCIPD` interrupt sources wire to ARM7 **FIQ** (`0x0000_001C`) with 3-bit
    priority encoding (`SCILV0..2` -> `INTREQ` at `0x2D00`).
- **Native ARMv3 JITs (`forge-arm7tdmi`, `features = ["jit"]`):**
  - Both `x86_64` and `aarch64` host architectures compile Wave RAM ARMv3 basic blocks directly
    to native machine code (with a 1-bit-per-word SMC bitmap, direct static block chaining via
    `JMP rel32` / `B imm26`, atomic MMIO/SPSR fallback, Booth early-termination `MUL`/`MLA`
    cycles, and instant `B .` idle fast-forward).
  - The `aarch64` backend maps ARMv3 `NZCV` flags and shifted-register operands (`LSL`/`LSR`/
    `ASR`/`ROR`) 1:1 onto AArch64 `ADDS`/`SUBS`/`ANDS`/`BICS` and native `B.<cond>` branches,
    running in batched sample horizons up to the next timer/IRQ deadline.

## 64-Channel Synthesizer (`dc-aica/src/channel.rs`)

### Per-channel register map (`slot * 0x80`)

| Offset | Bits | Fields |
|---|---|---|
| `+0x00` | `[15]` `KYONEX`, `[14]` `KYONB`, `[10]` `SSCTL`, `[9]` `LPCTL`, `[8:7]` `PCMS`, `[6:0]` `SA[22:16]` | Global edge-triggered key-on (`KYONEX` commits all 64 slots and clears), source/loop/format, high sample address |
| `+0x04` | `[15:0]` `SA[15:0]` | Low 16 bits of 21-bit Wave RAM start address |
| `+0x08` | `[15:0]` `LSA` | 16-bit Loop Start Address (in samples) |
| `+0x0C` | `[15:0]` `LEA` | 16-bit Loop End Address (in samples) |
| `+0x10` | `[15:11]` `D2R`, `[10:6]` `D1R`, `[4:0]` `AR` | ADSR envelope rates (`0..=31`) |
| `+0x14` | `[14]` `LPSLNK`, `[13:10]` `KRS`, `[9:5]` `DL`, `[4:0]` `RR` | Loop-start link, key rate scaling, decay level (`DL=0` clamps immediately to `Decay2` at 0 dB), release rate |
| `+0x18` | `[14:11]` `OCT`, `[9:0]` `FNS` | Signed 4-bit octave (`-8..=+7`) and 10-bit fractional pitch step |
| `+0x1C` | `[15]` `LFORE`, `[14:10]` `LFOF`, `[9:8]` `PLFOWS`, `[7:5]` `PLFOS`, `[4:3]` `ALFOWS`, `[2:0]` `ALFOS` | 4-waveform Pitch and Amplitude LFO controls |
| `+0x20` | `[7:4]` `IMXL`, `[3:0]` `ISEL` | DSP input send level (`IMXL`) and `MIXS[0..15]` target bus (`ISEL`) |
| `+0x24` | `[15:12]` `DISDL`, `[11:8]` `DIPAN`, `[7:0]` `TL` | Direct send level, 5-bit stereo pan (`[4]` sign, `[3:0]` attenuation), total level (`0..=255`) |
| `+0x28..=+0x44` | `Q`, `LPOFF`, `FLV0..4`, `FAR`, `FD1R`, `FD2R`, `FRR` | 2-pole 12 dB/oct state-variable resonant low-pass filter and filter envelope |

### Waveforms and Yamaha 4-bit ADPCM formula (`tables.rs`)

- **`PCMS = 0` / `1`:** Signed 16-bit and signed 8-bit PCM with linear interpolation between
  adjacent samples.
- **`PCMS = 2` / `3` (Yamaha 4-bit ADPCM):** Each nibble (`n = [sign, d2, d1, d0]`) updates the
  16-bit signed predictor `sample` and step size `step` (clamped to `[127, 24576]`, initial
  `sample = 0`, `step = 127`):

```text
diff   = ((2 * (n & 7) + 1) * step) / 8
sample = clamp_i16(sample + (if n & 8 != 0 { -diff } else { diff }))
step   = clamp(127..=24576, (step * ADPCM_SCALE[n & 7]) >> 8)
where ADPCM_SCALE = [230, 230, 230, 230, 307, 409, 512, 614]
```

`PCMS = 2` snapshots `(sample, step)` on first passing `LSA` for seamless ADPCM looping;
`PCMS = 3` runs continuous streaming ring-buffer ADPCM without resetting predictor state.
`SSCTL = 1` selects a 16-bit LFSR noise generator. A 64-bit active-channel bitmask skips silent
slots in O(active).

- **Monitor readback:** `MSLC` (`0x280C[13:8]`) selects a channel whose sticky `LP` flag
  (cleared on read) + `SGC` + `EG` are exposed at `0x2810` and 16-bit `CA` sample position at
  `0x2814`.

## 128-Step Audio DSP (`dc-aica/src/dsp.rs`)

Executes 128 microcode steps (`MPRO`, 4 x 16-bit words per step) per 44.1 kHz sample (pre-compiled
into compact non-NOP op runs and skipped in O(1) when `MPRO` is empty):

- **Memory spaces:** `COEF[128]` (13-bit signed in `[15:3]`), `MADRS[64]` (16-bit Wave RAM ring
  offsets), `TEMP[128]` (24-bit ring-indexed temps), `MEMS[32]` (24-bit memory inputs),
  `MIXS[16]` (20-bit channel send stack), `EFREG[16]` (16-bit DSP outputs), `EXTS[2]` (16-bit
  CD-DA stereo inputs).
- **Pipeline latencies:** `SHIFTED` latches into `TWT`/`EWT` with a 1-step pipeline delay, and
  `MRD -> IWT` Wave RAM ring reads complete with a 2-step delay.
- **Wave RAM delay line (`RBP`/`RBL`/`MDEC_CT`):** Supports both 16-bit linear (`NOFL = 1`) and
  Yamaha 16-bit pseudo-floating-point (`NOFL = 0`: sign + 4-bit exponent + 11-bit mantissa)
  storage.
- **Final mix:** `EFREG[0..15]` and CD-DA `EXTS[0..1]` mix via the 18 `EFSDL`/`EFPAN` return
  channels (`0x2000..=0x2047`), scaled by Master Volume (`MVOL`) and `MONO` downmix.

## Timers, Interrupts & RTC

- **Timers A, B, C** (`0x2890`, `0x2894`, `0x2898`): 8-bit up-counters with `2^prescale`
  (`1..=128` samples) prescalers raising bits 6, 7, and 8 of `SCIPD` and `MCIPD` on overflow.
- **Dual interrupt controllers:** `SCIEB`/`SCIPD`/`SCIRE` (`0x289C..0x28A4`) drive ARM7 FIQ;
  `MCIEB`/`MCIPD`/`MCIRE` (`0x28B4..0x28BC`) drive SH-4 HOLLY external interrupt `ISTEXT::AICA`.
  Bit 5 (`CPU_INT`) enables bidirectional SH-4 <-> ARM7 software interrupts.
- **Real-Time Clock (`0x0071_0000..=0x0071_000B`):** 32-bit seconds counter ticking at 1 Hz from
  the Dreamcast epoch (`1950-01-01 00:00:00`), gated by the write-enable latch at `0x0071_0008`.

## Savestates

Serialized under section tag `AICA` (version 4, backward-compatible with versions 1..3) in
`forge-state`, capturing 2 MiB Wave RAM, ARM7DI (`ARM7` v1 with `ArmArch::Armv3`), all 64
channels and latched `keyed_on` states (`v2`), full 128-step DSP memories and pipeline latches,
timers, interrupt registers, `VREG` (`0x2C00[9:8]`, `v4`), RTC, queued CD-DA stereo samples
(`v3`), and sample pacing accumulators.

## Sources

| Fact | Source |
|---|---|
| ARM7DI (ARMv3) instruction set, FIQ banking, unaligned load rotation, and reset state | ARM Limited *ARM7DI Data Sheet* and *ARM Architecture Reference Manual* |
| AICA memory map, 64 channel slot registers (`+0x00..+0x44`), common/timer/IRQ registers, RTC epoch (`1950-01-01`), and `SCILV0..2 -> INTREQ` | Marcus Comstedt (`mc.pp.se/dc/memory.html`); KallistiOS `dc/sound/` and `dc/spu.h` (facts only); `dreamcast.wiki` |
| Yamaha 4-bit ADPCM scale table, step bounds (`127..=24576`), and 128-step DSP microcode structure / pseudo-float format | Public Yamaha SCSP/AICA programming documentation (`dreamcast.wiki`, public audio DSP references, facts only) |

## What is verified vs. what is still a guess

- **Verified:**
  - ARM7DI ARMv3 interpreter and both `x86_64` and `aarch64` JIT backends pass 11/11 lockstep
    tests (`forge-arm7tdmi`) including FIQ banking, shifts/overflows, `LDM`/`STM`, unaligned
    `LDR` rotation, SMC invalidation, and MMIO fallback.
  - 19 `dc-aica` unit tests verify `KYONEX` edge-latching, PCM/ADPCM decoding, ADSR `DL=0`
    clamping, `ISEL`/`IMXL` routing, 1-step/2-step DSP latencies, timers/IRQs, `0x2C00` `VREG`
    bits, per-sample `CA` visibility at 64 cycles/sample, RTC write-enable, and savestate
    round-trip equivalence.
- **Estimates and unmodeled details:**
  - **Envelope attenuation & LPF curves:** Total level, pan attenuation, and resonant filter
    coefficients use standard logarithmic approximations rather than bit-exact Yamaha silicon ROM
    lookup tables.
  - **DSP rare microcode flags:** Uncommon `MPRO` flag combinations (such as simultaneous
    conflicting `ADRL`/`FRCL`/`YRL` edge cases) await dedicated hardware DSP test programs.
  - **Wave RAM bus contention:** SH-4 G2 accesses, ARM7DI instruction fetches, 64-channel sample
    fetches, and DSP delay-line reads access Wave RAM without modeling cycle-level SDRAM slot
    arbitration stalls.
