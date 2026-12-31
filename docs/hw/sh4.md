# Hitachi SH-4 (SH7091 / SH7750) CPU

The Sega Dreamcast main processor is a little-endian Hitachi SH-4 (SH7091 custom ASIC,
architecturally compatible with the SH7750) clocked at `200 MHz`, paired with a `100 MHz`
system bus and `50 MHz` peripheral clock (`PCLK`).

In `dcemu`, the CPU lives in two shared crates in `emuforge/forge`:

- **`forge-sh4`:** Reference interpreter, FPU, 64-entry UTLB / 4-entry ITLB MMU, Store Queues,
  OCRAM, and on-chip peripherals (CCN, UBC, BSC, DMAC, CPG, RTC, INTC, TMU, SCIF).
- **`forge-sh4-jit`:** Pure-Rust dynamic recompiler emitting native `x86_64` (SSE2) and `aarch64`
  (ARMv8-A + 128-bit NEON) machine code through `forge-jit-memory`.

Keeping both crates in `forge` allows future Sega NAOMI and Atomiswave cores to share the exact
same CPU, MMU, and JIT backends.

## Execution architecture

### Decoded block cache (`forge-sh4/src/code.rs`)

Straight-line SH-4 code is decoded into a flat `Vec<Op>` arena indexed by a 32K-entry
direct-mapped table keyed by `(pc, mode, asid)`, where `mode` packs the architectural bits that
alter instruction decoding:

| Bit | Source | Effect on decoding |
|---|---|---|
| `0` | `FPSCR.PR` | Single-precision (`0`) vs double-precision (`1`) FPU arithmetic |
| `1` | `FPSCR.SZ` | 32-bit `FR` (`0`) vs 64-bit `DR`/`XD` pair (`1`) `FMOV` transfers |
| `2` | `SR.FD` | FPU enabled (`0`) vs FPU-disabled traps (`0x800` / `0x820`) |
| `3` | `SR.MD` | User mode (`0`) vs privileged mode (`1`) |
| `4` | `MMUCR.AT` | Address translation disabled (`0`) vs enabled (`1`) |
| `5` | `MMUCR.SV` | Multiple Virtual Memory (`0`) vs Single Virtual Memory (`1`) |

Blocks terminate immediately on:

- Unconditional branches (`BRA`, `BSR`, `BRAF`, `BSRF`, `JMP`, `JSR`, `RTS`, `RTE`)
- Mode-changing writes (`LDC SR`, `LDC.L SR`, `LDS FPSCR`, `LDS.L FPSCR`, `FSCHG`, `LDTLB`)
- Exceptions and control ops (`TRAPA`, `SLEEP`, illegal / FPU-disabled traps)
- 1 KiB page boundaries when `MMUCR.AT == 1` in translated regions (`P0`/`U0`, `P3`)
- Self-modifying code writes overlapping decoded RAM halfwords (tracked via a per-32-byte-line
  `u16` halfword bitmask in `CacheState::code_lines`)

Delay slots are hoisted before their branch instruction using target/condition latches
(`LatchT`, `LatchR`, `LatchPr`, `LatchSpc`) whenever the slot writes a register or flag that the
branch reads. Every hoisted delay-slot op carries the branch PC as its fault-restart PC so
cross-page ITLB misses or slot exceptions save the architectural `SPC` of the branch instruction
(SH7750 Section 5.4). `RTE` restores `SR = SSR` while preserving delay-slot fetch/execution
semantics and jumping to the latched `SPC`.

Setting `Sh4::set_apart(true)` (or using `Sh4::step` / `Sh4::run_traced`) disables NOP elision
and comparison-branch fusion for instruction-level tracing and `SingleStepTests/sh4` verification.

### Exact idle-loop skip (`forge-sh4/src/spin.rs`)

When a backward fixed-target branch loops to the same PC twice in a row, the interpreter runs one
trial iteration watching all architectural state (`R0..R15`, `R0_BANK..R7_BANK`, `FR0..FR15`,
`XF0..XF15`, control/system registers, and RAM writes). If the iteration mutates nothing and polls
only stable addresses (`Bus::stable_until` or unchanging on-chip registers), whole identical
iterations are added directly to `cycles` up to the earliest timer or external scheduler deadline.

### Native dynamic recompiler (`forge-sh4-jit`)

`forge-sh4-jit` is a `#![forbid(unsafe_code)]` basic-block emitter supporting both `x86_64`
(SysV/Windows ABI, SSE2) and `aarch64` (AAPCS64, ARMv8-A + 128-bit NEON, `MAP_JIT` on macOS and
dual-mapped `memfd_create` + `CTR_EL0` cache sync on Linux/Android):

- **Callee-saved register pinning:** Both backends pin `JitContext`, Main RAM base pointer,
  cycle counter, budget deadline, and hot guest pointers in callee-saved registers (`X19..X28` on
  AArch64, leaving platform register `X18` untouched and `V8..V15` untouched).
- **Direct static block chaining:** Direct branches patch native relative jumps (`JMP rel32` on
  x86-64, `B imm26` on AArch64) directly to compiled successor blocks without returning to Rust.
- **Native MMU (`MMUCR.AT == 1`) & inline 4 KiB soft-TLB:** P1/P2 kernel accesses stay on the
  1-cycle flat RAM fast path, while P0/P3 virtual accesses hit an inline direct-mapped 4 KiB
  soft-TLB (populated on miss and selectively invalidated on `LDTLB` and UTLB array writes).
- **Inline L1+L2 SMC check and immediate HLE/DMA invalidation:** Main RAM stores test the coarse
  32-byte line bitmap (L1) and exact 16-bit halfword bitmap (L2) inline, taking an invalidation
  exit only on genuine code overlap. Board-side writes into code RAM (such as HLE BIOS overlay
  loads in `Bus::on_pc_hook` or immediate DMA transfers) assert `Bus::needs_jit_invalidation()`,
  which exits `Sh4Jit::run` and `Sh4::run` immediately before executing another guest instruction
  so the host flushes stale overlay blocks within the same slice.
- **Deferred IRQ limit reload:** When an I/O write narrows `Bus::next_event_cycle()`, both
  `x86_64` and `aarch64` backends reload the pinned host cycle-limit register from `ctx.limit`
  on return from I/O helpers so warm chained loops deliver deferred DMA IRQs on their exact
  target cycle.
- **Inline OCRAM, FPU, and ISR sysregs:** `0x7C00_0000` 8 KiB OCRAM accesses, `FRCHG` (8-insn
  `LDP Q`/`STP Q` on AArch64), `FTRV`/`FIPR` (native NEON `f64x2` / SSE2 packed math), `XTRCT`
  (`EXTR` on AArch64), `FPSCR`, `LDC SR`, `TAS.B`, and common ISR register saves execute inline.
- **Exact JIT idle spin-skip:** Tight polling loops matching proven side-effect-free patterns
  fast-forward cycles directly to the next TMU or HOLLY scheduler event inside compiled code.

## Instruction set and FPU

### Integer ISA

All little-endian SH-4 integer instructions are implemented:

- Dual banked general registers `R0..R7` / `R0_BANK..R7_BANK` (bank 0 forced in user mode
  `SR.MD == 0`; `MD && RB` selects bank 1).
- Byte, word, and longword loads/stores with sign-extension for `.B`/`.W` (with `MOV Rm, @-Rn`
  pre-decrementing `Rn` before storing when `Rm == Rn`).
- Dynamic shifts (`SHAD`, `SHLD`), rotates (`ROTL`, `ROTR`, `ROTCL`, `ROTCR`), arithmetic and
  logical shifts, `SWAP.B/W`, `XTRCT`, `CMP/STR`, `DT`.
- Multiply and accumulate (`MUL.L`, `MULS.W`, `MULU.W`, `DMULS.L`, `DMULU.L`, `MAC.L` with
  48-bit saturation when `SR.S == 1`, `MAC.W` with 32-bit saturation and `MACH |= 1`).
- Non-restoring divide step (`DIV0U`, `DIV0S`, `DIV1`).
- Atomic/cache ops (`TAS.B`, `MOVCA.L`, `OCBI`, `OCBP`, `OCBWB`, `PREF`).
- System/control instructions (`LDC`/`STC`/`LDS`/`STS` for `SR`, `GBR`, `VBR`, `SSR`, `SPC`,
  `SGR`, `DBR`, `MACH`, `MACL`, `PR`, `FPUL`, `FPSCR`, `R0_BANK..R7_BANK`), `TRAPA`, `RTE`,
  `SLEEP`, and `LDTLB`.

### Floating-Point Unit (`forge-sh4/src/fpu.rs`)

The SH-4 FPU provides two 16x32-bit banks (`FR0..FR15` and `XF0..XF15`, swapped by `FPSCR.FR` /
`FRCHG`), `FPSCR` (`PR`, `SZ`, `FR`, `DN`, `RM`, IEEE flags), and `FPUL`:

- **Single and double precision:** `FADD`, `FSUB`, `FMUL`, `FDIV`, `FSQRT`, `FMAC` (single),
  `FNEG`, `FABS`, `FCMP/EQ`, `FCMP/GT`, `FLOAT`, `FTRC` (with SH-4 overflow/NaN saturation),
  `FCNVDS`, `FCNVSD`, `FLDI0`, `FLDI1` (architecturally valid even when `FPSCR.PR == 1`, loading
  single-precision `0.0` / `1.0` into `FRn` without raising an illegal instruction trap), `FLDS`,
  `FSTS`.
- **Little-endian 64-bit `FMOV` (`FPSCR.SZ == 1`):** Double register `DR(2k)` always places the
  high 32 bits (sign/exponent/upper mantissa) in `FR(2k)` and the low 32 bits in `FR(2k + 1)`
  (`DRn = (FRn << 32) | FR(n + 1)`). In little-endian mode, 64-bit `FMOV` transfers `FR(2k)`
  (or `XF(2k)`) at `addr + 0` and `FR(2k + 1)` (or `XF(2k + 1)`) at `addr + 4`, keeping
  sequential 32-bit float pairs in memory order for `XMTRX` matrix loads and Store Queue vertex
  bursts.
- **3D graphics and vector ops:**
  - `FIPR FVm, FVn`: 4-element single-precision dot product stored in `FR[vn + 3]`
  - `FTRV XMTRX, FVn`: column-major 4x4 matrix `XF[0..16]` times 4-element vector `FVn`
  - `FSCA FPUL, DRn`: 16-bit angle sine/cosine (`2 * pi * (FPUL & 0xFFFF) / 65536`) with
    quadrant reduction for exact cardinal values (`0`, `1`, `-1`)
  - `FSRRA FRn`: single-precision reciprocal square root (`1 / sqrt(FRn)`)
- **Denormalization and lazy context switching:** When `FPSCR.DN == 1` (power-on default),
  subnormal inputs and outputs are flushed to signed zero. When `SR.FD == 1`, any FPU or
  `FPUL`/`FPSCR` instruction raises `FPU_DISABLED` (`0x800`) or `SLOT_FPU_DISABLED` (`0x820`).

## Address space, Store Queues, OCRAM, and MMU

### Virtual address regions

| Virtual range | Region | Behavior |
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

### Full MMU (`forge-sh4/src/mmu.rs`, required for Windows CE and Katana MMU)

When `MMUCR.AT == 0`, translation is bypassed with a single branch. When `MMUCR.AT == 1`, the
full SH7750 MMU is active:

- 64-entry UTLB and 4-entry ITLB (automatic ITLB refill from UTLB on fetch miss).
- All four SH-4 page sizes (`1 KiB`, `4 KiB`, `64 KiB`, `1 MiB`).
- `ASID` matching, shared-page `SH` bit, and Single Virtual Memory mode (`MMUCR.SV`).
- `LDTLB` loading `PTEH`, `PTEL`, and `PTEA` into `UTLB[MMUCR.URC]`; `URC` advances on TLB miss
  and wraps at `MMUCR.URB`.
- Memory-mapped ITLB/UTLB address and data arrays (`0xF2..0xF7`), including associative
  invalidation writes (`addr & 0x80 != 0`).
- Architectural exceptions saving `TEA`, `PTEH.VPN`, `SPC`, `SSR`, and `SGR = R15`:
  - `TLB_MISS_READ` (`0x040`) / `TLB_MISS_WRITE` (`0x060`) -> `VBR + 0x400`
  - `INITIAL_PAGE_WRITE` (`0x080`), `TLB_PROT_READ` (`0x0A0`), `TLB_PROT_WRITE` (`0x0C0`),
    `ADDR_ERR_READ` (`0x0E0`), `ADDR_ERR_WRITE` (`0x100`) -> `VBR + 0x100`

## On-chip peripherals (`forge-sh4/src/onchip.rs`)

Accessible at both `0xFF00_0000..=0xFFFF_FFFF` (P4) and `0x1F00_0000..=0x1FFF_FFFF` (Area 7):

| Module | Base | Implemented features |
|---|---|---|
| CCN | `0xFF00_0000` | `PTEH`, `PTEL`, `TTB`, `TEA`, `MMUCR`, `CCR`, `TRA`, `EXPEVT`, `INTEVT`, `PVR` (`0x0402_05C1`), `PTEA`, `QACR0`, `QACR1`, `PRR` |
| UBC | `0xFF20_0000` | `BARA`/`BAMRA`/`BBRA`, `BARB`/`BAMRB`/`BBRB`/`BDRB`/`BDMRB`, `BRCR` register backing |
| BSC | `0xFF80_0000` | `BCR1`/`BCR2`, `WCR1..3`, `MCR`, `PCR`, `RTCSR`/`RTCNT`/`RTCOR`, `RFCR`, `PCTRA`/`PDTRA` (Dreamcast cable detect bits), `PCTRB`/`PDTRB`, `GPIOIC`, `SDMR2`/`SDMR3` |
| DMAC | `0xFFA0_0000` | 4 channels (`SAR`/`DAR`/`DMATCR`/`CHCR`) + `DMAOR`; auto-request memory-to-memory transfers (`RS = 4`, including when `DMAOR.DDT = 1` is active for Dreamcast CH2, with 1/2/4/8/32-byte units), slice-safe `Bus::sync_dmac` flush before guest DMAC reads/writes, and external DDT trigger (`Bus::on_dmac_trigger`, used for Dreamcast CH2 TA/PVR DMA) |
| CPG | `0xFFC0_0000` | `FRQCR` (default `0x0E1A`, SH7750 Table 10.3 `PFC` divider table `[2, 3, 4, 6, 8]` for `PCLK = CPU / 4`), `STBCR`, `WTCNT`, `WTCSR`, `STBCR2` |
| RTC | `0xFFC8_0000` | Register backing (Dreamcast wall clock uses AICA RTC at `0x0071_0000`) |
| INTC | `0xFFD0_0000` | `ICR` (`IRLM` 15-level encoded and 4-pin modes), `IPRA`/`IPRB`/`IPRC`; HOLLY `IML6` (`IRL 9`, prio 6, `0x320`), `IML4` (`IRL 11`, prio 4, `0x360`), `IML2` (`IRL 13`, prio 2, `0x3A0`) |
| TMU | `0xFFD8_0000` | 3 countdown timers (`TOCR`, `TSTR`, `TCOR0..2`, `TCNT0..2`, `TCR0..2`, `TCPR2`), prescalers `PCLK/4` through `PCLK/1024`, lazy exact event scheduling, underflow IRQs (`0x400`/`0x420`/`0x440`) |
| SCIF | `0xFFE8_0000` | `SCSMR2`, `SCBRR2`, `SCSCR2`, `SCFTDR2` -> `Bus::scif_tx`, `SCFSR2`, `SCFRDR2` RX FIFO, `SCFCR2`, `SCFDR2`, `SCSPTR2`, `SCLSR2` |

## Savestates (`forge-sh4/src/state.rs`)

`Sh4` serializes all architectural state in a versioned `forge-state` section (`SH4\0`, version
3 with version 1 and 2 backward-compatible load, including `rte_delay_slot` and `FRQCR` clock
dividers). Before saving, TMU counters are synchronized to the current cycle counter. On load,
`FRQCR` re-derives the `PCLK` divider, `mmu.epoch` bumps to invalidate soft-TLB entries, and
derived interpreter and JIT caches (`Code`, `code_lines`, soft-TLB, `Spin`, and `next_event`)
are cleanly cleared and recomputed.

## Sources

| Fact | Source |
|---|---|
| SH-4 integer ISA, banked registers, exceptions, delay-slot `SPC`, FPU `FPSCR`/`FIPR`/`FTRV`/`FSCA`/`FSRRA` | Hitachi / Renesas *SH-4 CPU Core Architecture* |
| SH7750 memory regions (`P0..P4`), Store Queues (`QACR0/1`, `PREF`), OCRAM (`CCR.ORA`), 64-entry UTLB / 4-entry ITLB, `LDTLB`, and on-chip peripherals (CCN, UBC, BSC, DMAC, CPG, INTC, TMU, SCIF) | Hitachi / Renesas *SH7750 / SH7750S / SH7750R Series Hardware Manual* |
| Dreamcast `PVR = 0x0402_05C1`, `PDTRA` video cable strap bits, and `IRL` 9/11/13 HOLLY mapping | Marcus Comstedt (`mc.pp.se/dc`); KallistiOS (Modified BSD, facts only) |
| Per-instruction conformance vectors (228 groups, 110,470 cases) | External `SingleStepTests/sh4` (MIT; generated by an independent reference emulator) |

## What is verified vs. what is still a guess

- **Verified:**
  - **228/228 `SingleStepTests/sh4` groups (`110,470 / 110,470` cases)** pass on `forge-sh4` and
    `forge-sh4-jit` on both `x86_64` and Apple Silicon M2 `aarch64` (NEON).
  - Cross-architecture bit-for-bit determinism between `x86_64` SSE2 and `aarch64` NEON JITs
    verified across live 2,400-frame MMU gameplay runs.
  - Cross-page delay-slot ITLB miss `SPC`, `RTE` kernel-to-user delay-slot `SR.MD`, Store Queue
    bursts, OCRAM, and TMU/INTC/DMAC interactions covered by lockstep unit tests.
- **Estimates and unmodeled details:**
  - **Instruction cycle timing and dual-issue superscalar pairing:** Both interpreter and JIT
    charge a flat 1-cycle-per-instruction baseline (plus memory/stall waits where modeled) rather
    than modeling the SH-4's dual-issue EX/MT/BR/LS/FE/CO execution pipelines or cache-miss fill
    latencies.
  - **Instruction and Operand Cache contents:** `CCR.ORA` 8 KiB OCRAM and cache-array register
    accesses (including IC invalidation dropping compiled code) are modeled, but full 8 KiB IC /
    16 KiB OC line-by-line data coherency (such as stale-cache DMA aliasing without `OCBWB`/`OCBI`)
    is not simulated.
  - **UBC hardware breakpoints and Watchdog Timer resets:** UBC and WDT registers are backed for
    reads/writes, but hardware watchpoint exceptions and watchdog system resets are not triggered.
  - **`FSCA` / `FSRRA` exact last-bit precision:** `FSCA` uses 16-bit angle quadrant reduction
    with standard IEEE trigonometric evaluation and `FSRRA` uses IEEE `1.0 / sqrt(x)` rather than
    the SH7091 silicon's internal ROM lookup table (the last 1-2 ULPs may differ from physical
    hardware, though all `SingleStepTests/sh4` tolerances pass).
