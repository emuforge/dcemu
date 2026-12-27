# Attribution

**dcemu is our own implementation, written from public documentation and tests,** and not a port of
any other Sega Dreamcast emulator. It has no base. Our code is MPL-2.0 (`COPYING`). No part of it is
ported from another Dreamcast emulator, and porting one would need a new decision by an owner, with
its own entry below. It is not called a clean room: AI agents write it with a person, and what they
learned in their training cannot be ruled out. [How it was made](docs/how-it-was-made.md) says how,
and [the harness](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md) has the
general rules.

It rests on the research of many people. They have no part in dcemu: please report its problems
here, and not to them. If somebody is missing or something is wrong, please say so: that comes
first.

## The people whose research it rests on

- **Hitachi / Renesas Electronics,** for the public *SH-4 CPU Core Architecture* programming manual
  and *SH7750 Series Hardware Manual* that `forge-sh4` rests on.
- **ARM Limited,** for the public *ARM7DI Data Sheet* and *ARM Architecture Reference Manual* that
  the AICA sound CPU integration rests on.
- **Marcus Comstedt (`mc.pp.se/dc`),** for the public Sega Dreamcast hardware documentation covering
  the SH-4 memory map, Maple Bus protocol, VMU storage/LCD, PowerVR2 / Tile Accelerator, AICA,
  GD-ROM, BIOS syscall vectors, and IP.BIN / 1ST_READ.BIN bootstrap format.
- **The KallistiOS (KOS) contributors,** for public Dreamcast hardware register definitions and
  technical notes under the Modified BSD license (facts only; no code copied into dcemu).
- **SingleStepTests contributors,** for public SH-4 processor test vectors (used strictly as
  external test data with the caveat below).
- **The standards bodies** whose public standards for ATA/ATAPI-4, CD-ROM, ISO 9660, and TBDR
  graphics architecture are listed below.

## Caveat about SingleStepTests/sh4

`SingleStepTests/sh4` test vectors are allowed as an external test harness outside the repository
(`$SH4_TESTS`) under this caveat:

- **External data only:** test files are never committed into this repository.
- **Hardware manual decides:** `SingleStepTests/sh4` vectors are generated against reference models
  or hardware captures and may contain edge-case assumptions (such as FPU rounding/NaN payload or
  privileged bit masking). When a vector disagrees with Hitachi's *SH-4 CPU Core Architecture* manual
  or a real Dreamcast hardware test, the hardware manual and real-hardware behavior decide, and any
  discrepancy is recorded in `docs/status.md`.

## Not used

- **The source of any other Dreamcast emulator,** in any language or form, whatever its license is
  (including Flycast, Reicast, nullDC, WashingtonDC, lxdream, Demul, Redream, or any GPL/LGPL/
  proprietary emulator or HDL core).
- **Leaked or confidential documents,** including leaked Sega Dreamcast SDK documents (Katana,
  Shinobi, Ninja, Kamui, Windows CE SDK, hardware specifications marked confidential, or NEC/
  VideoLogic internal manuals).
- **Disassemblies, decompilations, listings, or bytes of Sega's Dreamcast BIOS/IPL, FlashROM
  factory dumps, GD-ROM drive firmware, or commercial games.** Where a public page embeds BIOS
  disassemblies or ROM bytes, that content is never used.
- **What an agent learned in its training** as a source for undocumented hardware values or for
  `dc-bios`.

## What is ported

No Dreamcast emulator code is ported. `dcemu` reuses `forge`'s shared MPL-2.0 crates, including
`forge-arm7tdmi` (which itself is ported from mGBA under MPL-2.0; see `forge`'s attribution).

## Documents and tests

Facts only are taken from documents. A test that is committed has a license that allows it.

| What | By | License | Used for |
|---|---|---|---|
| *SH-4 CPU Core Architecture* Programming Manual & *SH7750 Series Hardware Manual* | Hitachi / Renesas | public chip maker manuals | SH-4 instruction set, FPU, MMU, caches, Store Queues, OCRAM, TMU, DMAC, INTC, SCIF (`forge-sh4`) |
| *ARM7DI Data Sheet* & *ARM Architecture Reference Manual* | ARM Limited | public chip maker manuals | ARM7DI 32-bit sound CPU behavior and FIQ handling (`dc-aica`) |
| [Sega Dreamcast Programming (`mc.pp.se/dc`)](https://mc.pp.se/dc/) | Marcus Comstedt | public hardware documentation | Dreamcast physical memory map, HOLLY registers, Maple Bus, VMU, PowerVR2 TA, AICA, GD-ROM SPI packets, BIOS syscall entry vectors, IP.BIN/1ST_READ.BIN descrambling. Facts only |
| [KallistiOS (KOS)](https://github.com/KallistiOS/KallistiOS) hardware docs and register references | KallistiOS contributors | Modified BSD / KOS license | Hardware register bitfields, SPG video timings, Maple/VMU/Puru Puru protocols, PVR2 TA headers, and GD-ROM commands. Facts only |
| ANSI NCITS 317-1998 (ATA/ATAPI-4) | T13 / ANSI | public standard | GD-ROM G1 ATA task file registers and ATAPI packet protocol (`dc-gdrom`) |
| ECMA-119 (ISO 9660) and ECMA-130 (CD-ROM) | Ecma International | public standards | Disc sector formats, CD-DA, and ISO 9660 filesystem parsing (`forge-disc`, `dc-gdrom`) |
| Public Tile-Based Deferred Rendering (TBDR) patents (e.g. US 5,651,104; US 5,936,629; US 6,160,558; VideoLogic / Imagination Technologies) | Imagination Technologies / VideoLogic | public patents | Public architectural concepts for PowerVR2 tile binning, ISP hidden-surface removal, and per-pixel translucency sorting (`dc-pvr`, `dc-pvr-vk`). Facts only |
| `SingleStepTests/sh4` | SingleStepTests contributors | external test data (see caveat above) | Local offline SH-4 instruction verification (`$SH4_TESTS`, never committed to the repository) |
| The console's own BIOS, from a dump that an owner made of their own console | | | **Local comparison only,** through `forge-firmware` behind `dcemu-dev --features firmware`, watched only at the syscall boundary and never disassembled; none of its bytes are in this repository |
| Owners' own game discs | | | Local checks and sweeps only, on the owners' machines. No game is in the repository or any build |

## What the BIOS rests on

`dc-bios` is our own MPL-2.0 implementation of the Dreamcast boot loader (IP.BIN / 1ST_READ.BIN
descrambling), syscall vectors (`0x8C00_00B0..0x8C00_00E0`), FlashROM factory partition
initialization, and a clean-room bitmap font. It rests on public documentation (above) and what
games and homebrew tests are seen to do at the syscall boundary. The original BIOS is watched only
at its boundary from owners' own dumps via `forge-firmware`, and is never disassembled or included.

## emuforge's own code that it reuses

| What | From | License | Used for |
|---|---|---|---|
| [forge](https://github.com/emuforge/forge) (`forge-sh4`, `forge-arm7tdmi`, `forge-app`, `forge-c`, `forge-libretro`, `forge-disc`, `forge-state`, `forge-firmware`, `forge-jit-memory`, `forge-lab`, `forge-sweep`) | emuforge | MPL-2.0 | Shared SH-4 CPU (`forge-sh4`), ARM7 sound CPU (`forge-arm7tdmi`), standalone app, `forge-c` v0.2 C API, libretro adapter, disc readers, versioned savestates, opt-in firmware boundary watch, JIT memory, and compatibility lab |

## Crates that it is built with

`cargo deny check` verifies that every dependency crate's license is compatible with MPL-2.0
(`deny.toml`).

This software is based in part on the work of the Independent JPEG Group (through the `jpeg-encoder`
crate, which writes screenshots and lab frame captures).
