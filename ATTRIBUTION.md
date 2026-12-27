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
  and *SH7750 / SH7750S / SH7750R Hardware Manual* that `forge-sh4` and `forge-sh4-jit` rest on.
- **ARM Limited,** for the public *ARM7DI Data Sheet* and *ARM Architecture Reference Manual* that
  the AICA sound CPU integration rests on.
- **Marcus Comstedt (`mc.pp.se/dc`),** for the public Sega Dreamcast hardware documentation covering
  the SH-4 memory map, HOLLY registers, Maple Bus protocol, VMU storage and LCD, PowerVR2 / Tile
  Accelerator, AICA, GD-ROM, FlashROM layout and CRC, BIOS syscall vectors, and `IP.BIN` /
  `1ST_READ.BIN` descrambling.
- **The KallistiOS (KOS) contributors,** for public Dreamcast hardware register definitions and
  technical notes under the Modified BSD license (facts only; no code copied into `dcemu`).
- **The Dreamcast.wiki contributors,** for public hardware reference summaries covering PowerVR2,
  AICA, Maple, GD-ROM, and KallistiOS syscall conventions (facts only; no code copied).
- **SingleStepTests contributors,** for public `SingleStepTests/sh4` processor test vectors (MIT
  license, used strictly as external test data with the caveat below).
- **Google Corporation and Noto CJK contributors,** for the **Noto Sans CJK JP** font (SIL Open
  Font License 1.1) rasterized by `tools/gen_romfont.py` to populate `dc-bios`'s Dreamcast ROMFONT
  12x24 half-width and 24x24 JIS X 0208 tables.
- **The standards bodies** whose public standards for ATA/ATAPI-4, CD-ROM, ISO 9660, ELF32, and
  Tile-Based Deferred Rendering (TBDR) graphics architecture are listed below.

## Caveat about SingleStepTests/sh4

`SingleStepTests/sh4` (MIT license) test vectors are allowed as an external test harness outside the
repository (`$SH4_TESTS`) under this caveat:

- **External data only:** test files are never committed into this repository.
- **Hardware manual decides:** `SingleStepTests/sh4` vectors are generated against reference models
  or hardware captures and may contain edge-case assumptions (such as FPU rounding/NaN payload or
  privileged bit masking). When a vector disagrees with Hitachi's *SH-4 CPU Core Architecture* manual
  or a real Dreamcast hardware test, the hardware manual and real-hardware behavior decide, and any
  discrepancy is recorded in `docs/status.md`.

## Not used

- **The source of any other Dreamcast emulator,** in any language or form, whatever its license is
  (including Flycast, Reicast, nullDC, WashingtonDC, lxdream, Demul, Redream, or any GPL/LGPL/
  proprietary emulator or HDL core). Closed-box visual or behavioral reference captures from an
  unmodified binary may be viewed by the developer on their own games, without ever reading,
  decompiling, or inspecting its source code.
- **Leaked or confidential documents,** including leaked Sega Dreamcast SDK documents (Katana,
  Shinobi, Ninja, Kamui, Windows CE SDK, leaked Yamaha audio manuals, hardware specifications
  marked confidential, or NEC/VideoLogic internal manuals).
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
| *SH-4 CPU Core Architecture* Programming Manual & *SH7750 Series Hardware Manual* | Hitachi / Renesas | public chip maker manuals | SH-4 instruction set, FPU, MMU, caches, Store Queues, OCRAM, TMU, DMAC, INTC, SCIF (`forge-sh4`, `forge-sh4-jit`) |
| *ARM7DI Data Sheet* & *ARM Architecture Reference Manual* | ARM Limited | public chip maker manuals | ARM7DI 32-bit sound CPU behavior and FIQ handling (`dc-aica`, `forge-arm7tdmi`) |
| [Sega Dreamcast Programming (`mc.pp.se/dc`)](https://mc.pp.se/dc/) | Marcus Comstedt | public hardware documentation | Dreamcast physical memory map, HOLLY registers, Maple Bus, VMU, PowerVR2 TA, AICA, GD-ROM SPI packets, FlashROM partitions/CRC, BIOS syscall entry vectors, `IP.BIN`/`1ST_READ.BIN` descrambling. Facts only |
| [KallistiOS (KOS)](https://github.com/KallistiOS/KallistiOS) hardware docs and register references | KallistiOS contributors | Modified BSD / KOS license | Hardware register bitfields, SPG video timings, Maple/VMU/Puru Puru protocols, PVR2 TA headers, FlashROM `SYSCONFIG` block, and GD-ROM commands. Facts only |
| [Dreamcast.wiki](https://dreamcast.wiki/) hardware notes | Dreamcast.wiki contributors | public documentation | Cross-checking hardware register definitions and KallistiOS syscall signatures. Facts only |
| ANSI NCITS 317-1998 (ATA/ATAPI-4) | T13 / ANSI | public standard | GD-ROM G1 ATA task file registers and ATAPI packet protocol (`dc-gdrom`) |
| ECMA-119 (ISO 9660) and ECMA-130 (CD-ROM) | Ecma International | public standards | Disc sector formats, CD-DA, and ISO 9660 filesystem parsing (`forge-disc`, `dc-gdrom`, `dc-bios`) |
| Tool Interface Standard (TIS) ELF32 Specification | TIS Committee | public standard | Standalone SH-4 `.elf` executable sideloading (`dc-bios`) |
| Public Tile-Based Deferred Rendering (TBDR) patents (e.g. US 5,651,104; US 5,936,629; US 6,160,558; VideoLogic / Imagination Technologies) | Imagination Technologies / VideoLogic | public patents | Public architectural concepts for PowerVR2 tile binning, ISP hidden-surface removal, and per-pixel translucency sorting (`dc-pvr`, `dc-pvr-vk`). Facts only |
| `SingleStepTests/sh4` | SingleStepTests contributors | MIT (external test data; see caveat above) | Local offline SH-4 instruction verification for both `forge-sh4` and `forge-sh4-jit` (`$SH4_TESTS`, never committed to the repository) |
| The console's own BIOS, from a dump that an owner made of their own console | | | **Local comparison only,** through `forge-firmware` behind `dcemu-dev --features firmware`, watched only at the syscall boundary and never disassembled; none of its bytes are in this repository |
| Owners' own game discs | | | Local checks and sweeps only, on the owners' machines. No game is in the repository or any build |

## What the BIOS rests on

`dc-bios` is our own MPL-2.0 implementation of the Dreamcast boot loader (`IP.BIN` / `1ST_READ.BIN`
descrambling and Windows CE `0WINCEOS.BIN` loader header stripping), syscall vectors
(`0x8C00_00B0..=0x8C00_00E0`), FlashROM factory and `0x0005` `SYSCONFIG` partition initialization,
and a built-in ROMFONT (`0x0010_0020`). It rests on public documentation (above) and what games and
homebrew tests are seen to do at the syscall boundary. The original BIOS is watched only at its
boundary from owners' own dumps via `forge-firmware`, and is never disassembled or included.

### Embedded ROMFONT attribution (`crates/dc-bios/src/romfont_ofl.lzss`)

The compressed 1bpp Dreamcast ROMFONT bitmap table (`crates/dc-bios/src/romfont_ofl.lzss`,
covering 12x24 ASCII / ISO-8859-1 / half-width Katakana and 24x24 JIS X 0208 Non-Kanji, Level-1
Kanji, and Level-2 Kanji) is reproducibly generated from **Noto Sans CJK JP Regular**
(`/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc`, subfont index 0) using:

```
python3 tools/gen_romfont.py
```

The bitmap font data in `crates/dc-bios/src/romfont_ofl.lzss` is derived from **Noto Sans CJK JP**,
Copyright 2010-2012 Google Corporation, and is distributed under the **SIL Open Font License
Version 1.1 (OFL-1.1)** with no Reserved Font Name. All Rust source code in `dc-bios` remains
licensed under MPL-2.0.

```text
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
Copyright (c) 2010-2012, Google Corporation.

Permission is hereby granted, free of charge, to any person obtaining a copy of
the Font Software, to use, study, copy, merge, embed, modify, redistribute, and
sell modified and unmodified copies of the Font Software, subject to the
following conditions:

1) Neither the Font Software nor any of its individual components, in Original
or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy contains
the above copyright notice and this license. These can be included either as
stand-alone text files, human-readable headers or in the appropriate
machine-readable metadata fields within text or binary files as long as those
fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font Name(s)
unless explicit written permission is granted by the corresponding Copyright
Holder. This restriction only applies to the primary font name as presented to
the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font Software
shall not be used to promote, endorse or advertise any Modified Version, except
to acknowledge the contribution(s) of the Copyright Holder(s) and the Author(s)
or with their explicit written permission.

5) The Font Software, modified or unmodified, in part or in whole, must be
distributed entirely under this license, and must not be distributed under any
other license. The requirement for fonts to remain under this license does not
apply to any document created using the Font Software.

THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF COPYRIGHT, PATENT,
TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE COPYRIGHT HOLDER BE LIABLE FOR
ANY CLAIM, DAMAGES OR OTHER LIABILITY, INCLUDING ANY GENERAL, SPECIAL, INDIRECT,
INCIDENTAL, OR CONSEQUENTIAL DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF THE USE OF THE FONT SOFTWARE OR FROM OTHER
DEALINGS IN THE FONT SOFTWARE.
```

## emuforge's own code that it reuses

| What | From | License | Used for |
|---|---|---|---|
| [forge](https://github.com/emuforge/forge) (`forge-sh4`, `forge-sh4-jit`, `forge-arm7tdmi`, `forge-app`, `forge-c`, `forge-libretro`, `forge-disc`, `forge-state`, `forge-firmware`, `forge-jit-memory`, `forge-lab`, `forge-sweep`) | emuforge | MPL-2.0 | Shared SH-4 CPU and `x86_64`/`aarch64` JITs, ARM7DI sound CPU and `x86_64`/`aarch64` JITs, standalone app, `forge-c` v0.2/v0.5 C API, libretro `Pace::Own` adapter, GD-ROM/CD-ROM disc readers, versioned savestates, opt-in firmware boundary watch, JIT memory, and compatibility lab |

## Crates that it is built with

`cargo deny check` verifies that every dependency crate's license is compatible with MPL-2.0
(`deny.toml`).

This software is based in part on the work of the Independent JPEG Group (through the `jpeg-encoder`
crate, which writes screenshots and lab frame captures).
