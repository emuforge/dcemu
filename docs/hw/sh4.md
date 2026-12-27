# Hitachi SH-4 (SH7091 / SH7750) CPU

The Sega Dreamcast main processor is a little-endian Hitachi SH-4 (SH7091 custom ASIC,
architecturally compatible with the SH7750) clocked at `200 MHz`, paired with a `100 MHz`
system bus and `50 MHz` peripheral clock (`PCLK`).

In `dcemu`, the CPU lives in the reusable `forge-sh4` crate (`../dcemu-forge/crates/forge-sh4`),
written from scratch under MPL-2.0 from Hitachi / Renesas public manuals:

- *SH-4 CPU Core Architecture* (programming manual)
- *SH7750 / SH7750S / SH7750R Series Hardware Manual*

Keeping the SH-4 core in `forge-sh4` allows future Sega NAOMI and Atomiswave cores to share the
exact same CPU, FPU, MMU, Store Queue, and on-chip peripheral implementation.

## Execution architecture

### Decoded block cache (`code.rs`)

Straight-line SH-4 code is decoded into a flat `Vec<Op>` arena indexed by a 32K-entry
direct-mapped table keyed by `(pc, mode, asid)`, where `mode` packs the four architectural bits
that alter decoding:

| Bit | Source | Effect on decoding |
|---|---|---|
| `0` | `FPSCR.PR` | Single-precision (`0`) vs double-precision (`1`) FPU arithmetic |
| `1` | `FPSCR.SZ` | 32-bit `FR` (`0`) vs 64-bit `DR`/`XD` pair (`1`) `FMOV` transfers |
| `2` | `SR.FD` | FPU enabled (`0`) vs FPU-disabled traps (`0x800` / `0x820`) |
| `3` | `SR.MD` | User mode (`0`) vs privileged mode (`1`) |

Blocks terminate immediately on:

- Unconditional branches (`BRA`, `BSR`, `BRAF`, `BSRF`, `JMP`, `JSR`, `RTS`, `RTE`)
- Mode-changing writes (`LDC SR`, `LDC.L SR`, `LDS FPSCR`, `LDS.L FPSCR`, `FSCHG`, `LDTLB`)
- Exceptions and control ops (`TRAPA`, `SLEEP`, illegal / FPU-disabled traps)
- 1 KiB page boundaries when `MMUCR.AT == 1` in translated regions (`P0`/`U0`, `P3`)
- Self-modifying code writes overlapping decoded RAM halfwords (tracked via a per-32-byte-line
  `u16` halfword bitmask in `CacheState::code_lines`)

Delay slots are hoisted before their branch instruction using target/condition latches
(`LatchT`, `LatchR`, `LatchPr`, `LatchSpc`) whenever the slot writes a register or flag that the
branch reads. `RTE` restores `SR = SSR` before executing its delay slot while latching `SPC`.
Every hoisted delay-slot op carries the branch PC as its fault-restart PC so MMU or slot
exceptions save the architectural `SPC` of the branch instruction.

Setting `Sh4::set_apart(true)` (or using `Sh4::step` / `Sh4::run_traced`) disables NOP elision
and comparison-branch fusion for instruction-level tracing and single-step conformance testing.

### Single-loop executor and exact idle-loop skip (`exec.rs`, `spin.rs`)

`Sh4::exec` is parameterized by a zero-cost `Mode` trait (`Plain`, `Trace`, `Trial`). When a
backward fixed-target branch loops to the same PC twice in a row, `spin.rs` executes one trial
iteration in `Trial` mode watching all architectural state (`R0..R15`, `R0_BANK..R7_BANK`,
`FR0..FR15`, `XF0..XF15`, control/system registers, and RAM writes). If the iteration mutates
nothing and polls only stable addresses (`Bus::stable_until` or unchanging on-chip registers),
whole identical iterations are added directly to `cycles` up to the earliest timer or external
scheduler deadline.

## Instruction set and FPU

### Integer ISA

All little-endian SH-4 integer instructions are implemented:

- Dual banked general registers `R0..R7` / `R0_BANK..R7_BANK` (bank 0 forced in user mode
  `SR.MD == 0`; `MD && RB` selects bank 1)
- Byte, word, and longword loads/stores with sign-extension for `.B`/`.W`
- Dynamic shifts (`SHAD`, `SHLD`), rotates (`ROTL`, `ROTR`, `ROTCL`, `ROTCR`), arithmetic and
  logical shifts, `SWAP.B/W`, `XTRCT`, `CMP/STR`, `DT`
- Multiply and accumulate (`MUL.L`, `MULS.W`, `MULU.W`, `DMULS.L`, `DMULU.L`, `MAC.L` with
  48-bit saturation when `SR.S == 1`, `MAC.W` with 32-bit saturation and `MACH |= 1`)
- Non-restoring divide step (`DIV0U`, `DIV0S`, `DIV1`)
- Atomic/cache ops (`TAS.B`, `MOVCA.L`, `OCBI`, `OCBP`, `OCBWB`, `PREF`)
- System/control instructions (`LDC`/`STC`/`LDS`/`STS` for `SR`, `GBR`, `VBR`, `SSR`, `SPC`,
  `SGR`, `DBR`, `MACH`, `MACL`, `PR`, `FPUL`, `FPSCR`, `R0_BANK..R7_BANK`), `TRAPA`, `RTE`,
  `SLEEP`, and `LDTLB`

### Floating-Point Unit (`fpu.rs`)

The SH-4 FPU provides two 16x32-bit banks (`FR0..FR15` and `XF0..XF15`, swapped by `FPSCR.FR` /
`FRCHG`), `FPSCR` (`PR`, `SZ`, `FR`, `DN`, `RM`, IEEE flags), and `FPUL`:

- **Single and double precision**: `FADD`, `FSUB`, `FMUL`, `FDIV`, `FSQRT`, `FMAC` (single),
  `FNEG`, `FABS`, `FCMP/EQ`, `FCMP/GT`, `FLOAT`, `FTRC` (with SH-4 overflow/NaN saturation),
  `FCNVDS`, `FCNVSD`, `FLDI0`, `FLDI1`, `FLDS`, `FSTS`
- **Little-endian 64-bit `FMOV` (`FPSCR.SZ == 1`)**: Double register `DR(2k)` always places the
  high 32 bits (sign/exponent/upper mantissa) in `FR(2k)` and the low 32 bits in `FR(2k + 1)`
  (`DRn = (FRn << 32) | FR(n + 1)`). In little-endian mode, 64-bit `FMOV` transfers `FR(2k)`
  (or `XF(2k)`) at `addr + 0` and `FR(2k + 1)` (or `XF(2k + 1)`) at `addr + 4`, keeping
  sequential 32-bit float pairs in memory order for `XMTRX` matrix loads and Store Queue vertex
  bursts.
- **3D graphics and vector ops**:
  - `FIPR FVm, FVn`: 4-element single-precision dot product stored in `FR[vn + 3]`
  - `FTRV XMTRX, FVn`: column-major 4x4 matrix `XF[0..16]` times 4-element vector `FVn`
  - `FSCA FPUL, DRn`: 16-bit angle sine/cosine (`2 * pi * (FPUL & 0xFFFF) / 65536`) with
    quadrant reduction for exact cardinal values (`0`, `1`, `-1`)
  - `FSRRA FRn`: single-precision reciprocal square root (`1 / sqrt(FRn)`)
- **Denormalization and lazy context switching**: When `FPSCR.DN == 1` (power-on default),
  subnormal inputs and outputs are flushed to signed zero. When `SR.FD == 1`, any FPU or
  `FPUL`/`FPSCR` instruction raises `FPU_DISABLED` (`0x800`) or `SLOT_FPU_DISABLED` (`0x820`).

## Address space, Store Queues, OCRAM, and MMU

### Virtual address regions

| Virtual Range | Region | Behavior |
|---|---|---|
| `0x0000_0000..=0x7BFF_FFFF` | P0 / U0 | `va & 0x1FFF_FFFF` if `MMUCR.AT == 0`; else ITLB/UTLB |
| `0x7C00_0000..=0x7FFF_FFFF` | P0 / OCRAM | 8 KiB Operand Cache RAM when `CCR.ORA == 1` (bypasses MMU) |
| `0x8000_0000..=0x9FFF_FFFF` | P1 | Unmapped fixed `va & 0x1FFF_FFFF` (privileged) |
| `0xA000_0000..=0xBFFF_FFFF` | P2 | Unmapped uncached `va & 0x1FFF_FFFF` (privileged; `0xBF00_0000` aliases on-chip regs) |
| `0xC000_0000..=0xDFFF_FFFF` | P3 | Translated via ITLB/UTLB when `MMUCR.AT == 1` (privileged) |
| `0xE000_0000..=0xE3FF_FFFF` | P4 Store Queues | Two 32-byte write buffers (`SQ0` bit 5 = 0, `SQ1` bit 5 = 1) |
| `0xF000_0000..=0xF5FF_FFFF` | P4 Cache Arrays | Memory-mapped IC/OC address and data arrays (IC writes drop decoded code) |
| `0xF200_0000..=0xF7FF_FFFF` | P4 TLB Arrays | Memory-mapped ITLB (`0xF2`/`0xF3`) and UTLB (`0xF6`/`0xF7`) address/data arrays |
| `0xFF00_0000..=0xFFFF_FFFF` | P4 On-Chip | SH-4 on-chip control registers (also reachable via Area 7 `0x1F00_0000`) |

### Store Queues (`SQ0` / `SQ1`) and `PREF`

Writes to `0xE000_0000..=0xE3FF_FFFF` populate `SQ0` (`addr & 0x20 == 0`) or `SQ1`
(`addr & 0x20 != 0`). Executing `PREF @Rn` within this range flushes the 32-byte queue through
`Bus::store_queue_burst(phys, &[u8; 32], at)`:

- With `MMUCR.AT == 0`: `phys = ((qacr & 0x1C) << 24) | (Rn & 0x03FF_FFE0)` using `QACR0`/`QACR1`
  (Dreamcast games typically set `QACR0 = QACR1 = 0x10` for Area 4 TA FIFO `0x1000_0000` or
  VRAM path `0x1100_0000`).
- With `MMUCR.AT == 1`: `Rn` is translated through UTLB (checking `MMUCR.SQMD`, write protection,
  and dirty bit).

### Full MMU (`mmu.rs`, required for Windows CE)

When `MMUCR.AT == 0`, translation is bypassed with a single branch. When `MMUCR.AT == 1`, the
full SH7750 MMU is active:

- 64-entry UTLB and 4-entry ITLB (automatic ITLB refill from UTLB on fetch miss)
- All four SH-4 page sizes (`1 KiB`, `4 KiB`, `64 KiB`, `1 MiB`)
- `ASID` matching, shared-page `SH` bit, and Single Virtual Memory mode (`MMUCR.SV`)
- `LDTLB` loading `PTEH`, `PTEL`, and `PTEA` into `UTLB[MMUCR.URC]`; `URC` advances on TLB miss
  and wraps at `MMUCR.URB`
- Memory-mapped ITLB/UTLB address and data arrays (`0xF2..0xF7`), including associative
  invalidation writes (`addr & 0x80 != 0`) used by Windows CE
- Architectural exceptions saving `TEA`, `PTEH.VPN`, `SPC`, `SSR`, and `SGR = R15`:
  - `TLB_MISS_READ` (`0x040`) / `TLB_MISS_WRITE` (`0x060`) -> `VBR + 0x400`
  - `INITIAL_PAGE_WRITE` (`0x080`), `TLB_PROT_READ` (`0x0A0`), `TLB_PROT_WRITE` (`0x0C0`),
    `ADDR_ERR_READ` (`0x0E0`), `ADDR_ERR_WRITE` (`0x100`) -> `VBR + 0x100`

## On-chip peripherals (`onchip.rs`)

Accessible at both `0xFF00_0000..=0xFFFF_FFFF` (P4) and `0x1F00_0000..=0x1FFF_FFFF` (Area 7):

| Module | Base | Implemented features |
|---|---|---|
| CCN | `0xFF00_0000` | `PTEH`, `PTEL`, `TTB`, `TEA`, `MMUCR`, `CCR`, `TRA`, `EXPEVT`, `INTEVT`, `PVR` (`0x0402_05C1`), `PTEA`, `QACR0`, `QACR1`, `PRR` |
| UBC | `0xFF20_0000` | `BARA`/`BAMRA`/`BBRA`, `BARB`/`BAMRB`/`BBRB`/`BDRB`/`BDMRB`, `BRCR` register storage |
| BSC | `0xFF80_0000` | `BCR1`/`BCR2`, `WCR1..3`, `MCR`, `PCR`, `RTCSR`/`RTCNT`/`RTCOR`, `RFCR`, `PCTRA`/`PDTRA` (Dreamcast cable detect), `PCTRB`/`PDTRB`, `GPIOIC`, `SDMR2`/`SDMR3` |
| DMAC | `0xFFA0_0000` | 4 channels (`SAR`/`DAR`/`DMATCR`/`CHCR`) + `DMAOR`; auto-request memory-to-memory transfers (1/2/4/8/32-byte units) and external DDT trigger (`Bus::on_dmac_trigger`, used for Dreamcast CH2 TA/PVR DMA) |
| CPG | `0xFFC0_0000` | `FRQCR` (default `0x0E1A`, `PCLK = CPU / 4`), `STBCR`, `WTCNT`, `WTCSR`, `STBCR2` |
| RTC | `0xFFC8_0000` | Register backing (Dreamcast wall clock uses AICA RTC at `0x0071_0000`) |
| INTC | `0xFFD0_0000` | `ICR` (`IRLM` 15-level encoded and 4-pin modes), `IPRA`/`IPRB`/`IPRC`; HOLLY `IML6` (`IRL 9`, prio 6, `0x320`), `IML4` (`IRL 11`, prio 4, `0x360`), `IML2` (`IRL 13`, prio 2, `0x3A0`) |
| TMU | `0xFFD8_0000` | 3 countdown timers (`TOCR`, `TSTR`, `TCOR0..2`, `TCNT0..2`, `TCR0..2`, `TCPR2`), prescalers `PCLK/4` through `PCLK/1024`, lazy exact event scheduling, underflow IRQs (`0x400`/`0x420`/`0x440`) |
| SCIF | `0xFFE8_0000` | `SCSMR2`, `SCBRR2`, `SCSCR2`, `SCFTDR2` -> `Bus::scif_tx`, `SCFSR2`, `SCFRDR2` RX FIFO, `SCFCR2`, `SCFDR2`, `SCSPTR2`, `SCLSR2` |

## Savestates (`state.rs`)

`Sh4` serializes all architectural state in a versioned `forge-state` section (`SH4\0`, version
2 with version 1 backward-compatible load). Before saving, TMU counters are synchronized to the
current cycle counter. On load, derived caches (`Code`, `code_lines`, `Spin`, and `next_event`)
are cleanly cleared and recomputed.
