# How it was made

`dcemu` is our own MPL-2.0 implementation of the Sega Dreamcast, written from scratch in Rust
from public chip datasheets, public hardware documentation, open standards, and external test
suites. See [Attribution](../ATTRIBUTION.md) for license and credit details.

## Technical sources and scope

| Subsystem | Public sources and standards |
|---|---|
| Main CPU (`forge-sh4`, `forge-sh4-jit`) | Hitachi / Renesas *SH-4 CPU Core Architecture* and *SH7750 / SH7750S / SH7750R Series Hardware Manual*; external `SingleStepTests/sh4` JSON vectors (MIT, kept outside the repo) |
| Sound CPU (`forge-arm7tdmi`) | ARM Limited *ARM7DI Data Sheet* and *ARM Architecture Reference Manual* (ARMv3) |
| Dreamcast ASICs, PVR2, AICA, Maple, GD-ROM, FlashROM | Marcus Comstedt *Sega Dreamcast Programming* (`mc.pp.se/dc/`); KallistiOS (Modified BSD) public hardware register notes (facts only); `dreamcast.wiki`; public Tile-Based Deferred Rendering (TBDR) patents; Macronix MX29LV002 flash datasheet |
| Disc, binary, and media standards | ANSI NCITS 317-1998 (ATA/ATAPI-4), ECMA-119 (ISO 9660), ECMA-130 (CD-ROM), TIS ELF32, ITU-R BT.601 |
| Built-in ROMFONT (`dc-bios`) | Google *Noto Sans CJK JP Regular* (SIL Open Font License 1.1), rasterized reproducibly by `tools/gen_romfont.py` into `crates/dc-bios/src/romfont_ofl.lzss` |

- **No ported Dreamcast emulator code:** `dcemu` has no Dreamcast emulator base and includes zero
  bytes from any Sega Boot ROM or FlashROM dump.
- **`SingleStepTests/sh4` (MIT, external):** Run strictly from `$SH4_TESTS` outside the
  repository. Where an external vector disagrees with Hitachi's *SH-4 CPU Core Architecture*
  manual or hardware behavior, the manual decides.
- **Developer firmware boundary watch (`forge-firmware`):** Core crates have zero `firmware`
  Cargo feature. Only the opt-in developer CLI (`apps/dcemu-dev --features firmware`) observes
  syscall boundary inputs and outputs locally against an owner's own console dump.

## Owner decisions vs agent work

| Decision or task | Who | Summary |
|---|---|---|
| License and architecture | Owner | MPL-2.0 from scratch in Rust, built strictly from public manuals, standards, and tests |
| Shared `forge` crates | Owner | Place `forge-sh4`, `forge-sh4-jit`, `forge-arm7tdmi` ARMv3/FIQ/JIT, `forge-disc` GD-ROM support, `forge-libretro` `LiveFrameGate`, and Dreamcast touch controls in `../dcemu-forge` so future NAOMI and Atomiswave cores share them |
| Base settings and 4 default-built extras | Owner | Flat 18-setting list (14 base options + 4 zero-cost optional extras `dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`, all defaulting to `Off`) |
| Target platforms and art direction | Owner | Native Linux (`x86_64`), macOS (`arm64` Apple Silicon + MoltenVK), and Android (`arm64` Vulkan); brand-free top-down Dreamcast logo and authentic controller SVG |
| Hardware specs, `dc-bios`, ROMFONT, and docs | Agents | Authored subsystem hardware specs from public documentation; implemented `dc-bios`, FlashROM init, streaming GDC syscalls, SIL OFL-1.1 24x24 JIS X 0208 ROMFONT (`tools/gen_romfont.py`), and `docs/` |
| SH-4 CPU and `x86_64` / `aarch64`+NEON JITs | Agents | Implemented `forge-sh4` and `forge-sh4-jit` (`x86_64` SSE2 + `aarch64` NEON), verified on 228/228 `SingleStepTests/sh4` groups on both `x86_64` and Apple M2 `aarch64` |
| PowerVR2 software and Vulkan 1.1 OIT renderers | Agents | Implemented `dc-pvr` 1x TBDR software reference and `dc-pvr-vk` Vulkan 1.1 per-pixel OIT backend with 2-in-flight async pipelining, lazy VRAM writeback, MoltenVK, Android Vulkan, and DMA-BUF sharing |
| HOLLY, AICA, ARMv3 JIT, Maple, GD-ROM, apps, extras, CI | Agents | Implemented `dc-holly`, `dc-aica`, `forge-arm7tdmi` `x86_64` + 1:1 `aarch64` ARMv3 JITs, `dc-maple`, `dc-gdrom`, `dc-core`, all 4 extras, all 5 apps, `dcemu-compatibility`, and CI workflows |
| Hands-on hardware testing | Owner | Tested release builds directly on Linux desktop, Apple Silicon macOS, and Android hardware and directed graphics, audio, performance, and art refinements |

## Build chronicle (git milestones)

1. **Milestone 1 - Workspace scaffold and frozen contracts** (`dcemu`: `f00aa8e`; `dcemu-forge`:
   `e3bf778`): Established the workspace layout, acyclic `dc-bus` traits (`PvrBackend`,
   `MapleBusInterface`, `GdromDrive`, `BiosInterface`, `ExtraHooks`), physical memory map, HOLLY
   IRQ constants, and savestate section contracts.
2. **Milestone 2 - Shared SH-4 CPU, GD-ROM containers, and ARMv3 sound CPU** (`dcemu-forge`:
   `425a6c6`, `a95fcd1`, `8e5712f`, `cf13726`): Implemented the Hitachi SH-4 interpreter, FPU,
   64-entry UTLB / 4-entry ITLB MMU, Store Queues, OCRAM, and on-chip peripherals in `forge-sh4`
   (228/228 `SingleStepTests/sh4` groups); added Redump `.cue`, `.gdi`, `.chd` (`CHGD`/`CHGT`),
   and `.cdi` readers to `forge-disc`; added `ArmArch::Armv3` and FIQ handling to `forge-arm7tdmi`.
3. **Milestone 3 - Core Dreamcast hardware subsystems** (`dcemu`: `336ae7a`, `b2ec4fa`, `30047fc`,
   `29c0b05`, `b37e245`, `8671d37`, `dc83049`): Implemented `dc-holly`, `dc-maple`, `dc-bios`,
   `dc-gdrom`, `dc-aica`, `dc-pvr`, `dc-pvr-vk` (Vulkan 1.1 per-pixel OIT + DMA-BUF/external-memory
   sharing), all 4 optional extras, and full `dc-core` + 5-app integration.
4. **Milestone 4 - Pure-Rust `x86_64` SH-4 JIT and hardware accuracy wave** (`dcemu-forge`:
   `306243b`, `d281ad8`, `16e9ced`; `dcemu`: `7a1cb1b`, `c8cab6c`, `301d902`, `513617b`,
   `5c3bd82`, `6023625`, `b255e70`, `14d3d81`, `595abe5`, `02f6cd6`): Built the `x86_64` SSE2
   SH-4 JIT (228/228 `SingleStepTests/sh4`), added `LiveFrameGate` pacing to `forge-libretro`,
   and locked down the PVR2, Sort-DMA, FlashROM, Maple, WinCE GDC streaming, and AICA hardware
   behaviors listed below.
5. **Milestone 5 - Native MMU JIT, ARMv3 JIT, async Vulkan, JIS X 0208 ROMFONT, and cross-platform
   AArch64 release readiness** (`dcemu-forge`: `5ef37a7`, `917be61`, `644f693`, `95d4acd`,
   `3b2f73f`, `063b1d1`; `dcemu`: `48c2abd`, `71bacab`, `a2812cb`, `5e4f864`, `e95a6c0`, `04a02bf`,
   `63b421d`, `647b7ef`, `1446b02`, `784e07d`, `a4d51b5`): Added native MMU (`MMUCR.AT == 1`)
   JIT execution with inline 4 KiB soft-TLB, inline OCRAM, L1+L2 SMC invalidation, and JIT idle
   spin-skip; implemented native `x86_64` and 1:1 `aarch64` ARMv3 JITs (`forge-arm7tdmi`) and the
   native `aarch64` + 128-bit NEON SH-4 JIT (`forge-sh4-jit`, 228/228 `SingleStepTests/sh4` on
   Apple Silicon M2); added 2-in-flight async Vulkan submission, lazy 1x VRAM writeback, macOS
   MoltenVK bundling, Android `android_main` + Dreamcast touch controls, and the SIL OFL-1.1
   24x24 JIS X 0208 ROMFONT (`tools/gen_romfont.py`).

## Key hardware behaviors verified by tests

### SH-4 CPU and MMU (`forge-sh4`, `forge-sh4-jit`)

- **`MOV.L Rm, @-Rn` self-decrement order (`Rn == Rm`):** Pre-decrements `Rn` before storing so
  the stored word matches the decremented register (`SingleStepTests/sh4`).
- **Little-endian 64-bit `FMOV` (`FPSCR.SZ == 1`) pair order:** Places `FR(2k)` at `addr + 0` and
  `FR(2k + 1)` at `addr + 4` so 32-bit float pairs stay contiguous in memory for `XMTRX` loads
  and Store Queue bursts.
- **Cross-page delay-slot ITLB miss `SPC` (`d281ad8`):** When a delayed branch ends a mapped page
  (`0x...._EFFE`) and its delay slot falls on an unmapped next page, `SPC` saves the branch PC
  per SH7750 Section 5.4 so `RTE` restarts cleanly after UTLB refill.
- **`RTE` kernel-to-user delay-slot `SR.MD` (`5ef37a7`):** Restores `SSR -> SR` while preserving
  delay-slot fetch/execution and jumping to the latched `SPC` (`rte_kernel_to_user_delay_slot_step_matches_run`).

### HOLLY ASIC and Sort-DMA (`dc-holly`, `dc-core`)

- **Sort-DMA single-word link table and embedded continuation links (`14d3d81`):** `SB_SDWLT`
  selects 16-bit (`0`) or 32-bit (`1`) link-table entries holding the next packet index directly,
  walking embedded continuation indices at `word[6]` / `word[7]` inside 32-byte TA packets until
  terminator `1` and raising `ISTNRM::SORT_DMA_DONE` (bit 20).

### PowerVR2 CLX2 (`dc-pvr`, `dc-pvr-vk`)

- **`ISP_BACKGND_T` 32-bit linear VRAM addressing (`7a1cb1b`):** Background vertex records
  fetched via `PARAM_BASE + tag_offset` read 32-bit linear VRAM matching software layout.
- **TA first-global list-type latching (`7a1cb1b`):** The active polygon list latches on the
  first Global Parameter packet after `TA_LIST_INIT` or `EndOfList`, keeping mid-list parameter
  updates on the active list.
- **Top-left fill rule (`7a1cb1b`), clip clamping, and `PT_ALPHA_REF=0xFF` (`b255e70`):** Strict
  top-left rasterization removes shared-edge seams; `FB_X_CLIP`/`FB_Y_CLIP` clamp to
  `TA_GLOB_TILE_CLIP` and `FB_W_LINESTRIDE` to prevent VRAM texture overflow; `PT_ALPHA_REF`
  resets to `0xFF`; non-finite (`NaN`, `+/-inf`) vertices are rejected prior to rasterization.
- **Vulkan ring reclamation (`71bacab`, `a2812cb`):** Returning released slot IDs in
  `SharedRing`/`DmabufRing` and holding the worker gate mutex across `Condvar` waits prevents
  savestate fence deadlocks.

### Yamaha AICA (`dc-aica`, `forge-arm7tdmi`)

- **`KYONEX` edge-latching & `ISEL`/`IMXL` layout (`595abe5`):** `KYONEX` commits `KYONB` across
  all 64 slots on write and clears immediately; channel `+0x20` places `IMXL` in `[7:4]` and
  `ISEL` in `[3:0]`.
- **DSP pipeline delays & `Decay1` `DL == 0` clamp (`595abe5`, `48c2abd`):** `SHIFTED` feeds
  `TWT`/`EWT` with a 1-step delay and `MRD -> IWT` completes with a 2-step delay; `DL == 0`
  transitions immediately to `Decay2` at 0 dB attenuation, and CD-DA samples stream into
  `EXTS[0..1]`.

### Maple Bus, FlashROM, and Built-In HLE BIOS (`dc-maple`, `dc-bios`)

- **VMU `DEVINFO` big-endian `function_data` ordering & `SP`/`VBR` (`c8cab6c`):** `function_data`
  words follow descending big-endian function bit order (`Clock`, `LCD`, `MemCard`), and direct
  boot initializes `SP = VBR = 0x8C00_F400` matching `IP.BIN` Bootstrap 2.
- **FlashROM Partition 2 `SYSCONFIG` offsets (`14d3d81`):** Inside block `0x0005`, `language`
  sits at byte `7` (mirrored at `0x8C00_007D`), `audio` at byte `8`, and `autostart` at byte `9`,
  while Partition 0 `0x1A05E..0x1A060` stay erased (`0xFF, 0xFF`).
- **Windows CE `GDC` streaming syscalls (`14d3d81`):** `0WINCEOS.BIN` strips its 2,048-byte
  loader header, translates P0 virtual pointers through UTLB with TLB-fault retry, and streams
  through `DMAREAD_STREAM` (`38`) / `PIOREAD_STREAM` (`37`) + `REQ_DMA_TRANS` (`r7 = 6`, raising
  `ISTNRM::GDROM_DMA_DONE`) without triggering spurious IRQs on synchronous `DMAREAD` (`17`).
- **Full 24x24 JIS X 0208 ROMFONT (`e95a6c0`):** `tools/gen_romfont.py` rasterizes **Noto Sans
  CJK JP Regular** (SIL OFL-1.1) into `romfont_ofl.lzss` (`313,129` bytes, expanding to the full
  `519,984`-byte table at `0xA010_0020`).

## Verification status

- **Verified:** `tools/check.sh` (`fmt`, `clippy --all-targets -- -D warnings`, 71/71 workspace
  unit tests, `cargo deny check`, `forge-docs check .`), 228/228 external `SingleStepTests/sh4`
  (`110,470 / 110,470` cases) on `forge-sh4` and `forge-sh4-jit` across both `x86_64` and Apple
  Silicon M2 `aarch64`, 11/11 `forge-arm7tdmi` ARMv3 JIT lockstep tests on both architectures,
  Khronos Vulkan validation layers on `dc-pvr-vk`, `forge-libretro-check --live`, `forge-c`
  v0.2/v0.5 ABI probes, macOS strict `codesign` + `otool -L` bundle verification, and Android
  ARM64 APK + Mali-G715 Vulkan execution on Pixel 8 Pro.
- **Pending hardware measurements:** Direct oscilloscope/logic-analyzer timing captures on a
  physical Dreamcast console have not been run; per-game playability is tracked separately in the
  compatibility database after hands-on testing or recorded runs.
