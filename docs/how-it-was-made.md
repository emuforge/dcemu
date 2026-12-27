# How it was made

`dcemu` is our own MPL-2.0 implementation of the Sega Dreamcast written from public documentation
and tests. See [from-scratch rules](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md)
and [Attribution](../ATTRIBUTION.md).

## Owner decisions vs agent work

| Decision or task | Who | Summary |
|---|---|---|
| License and from-scratch policy | Owner | MPL-2.0 written from scratch; zero GPL/LGPL/proprietary Dreamcast emulator source code and zero leaked Sega SDK documents |
| Shared `forge` crate architecture | Owner | Place `forge-sh4`, `forge-sh4-jit`, `forge-arm7tdmi` ARMv3/FIQ, and `forge-disc` GD-ROM support in isolated `../dcemu-forge` so future NAOMI and Atomiswave cores can reuse them |
| Base settings and 4 default-built extras | Owner | Flat Base settings list plus 4 default-built zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) that default to `Off` |
| Clean-room hardware specs and `dc-bios` | Agents (`hw-researcher`, `architect`) | Authored subsystem hardware specs from public chip manuals, Marcus Comstedt (`mc.pp.se/dc`), KallistiOS (Modified BSD facts only), and standards; built `dc-bios` HLE boot loader, FlashROM init, clean-room font, and syscalls |
| SH-4 CPU, x86-64 JIT, and `SingleStepTests/sh4` | Agents (`sh4-cpu`, `architect`) | Implemented `forge-sh4` and pure-Rust `x86_64` SSE2 `forge-sh4-jit`, verified against 228/228 external `SingleStepTests/sh4` groups |
| PowerVR2 software and Vulkan 1.1 OIT renderers | Agents (`pvr-gpu`, `architect`) | Implemented `dc-pvr` TBDR software reference and `dc-pvr-vk` Vulkan 1.1 OIT hardware backend with DMA-BUF zero-copy sharing |
| HOLLY, AICA, Maple, GD-ROM, apps, and extras | Agents (`architect`, `hw-researcher`, `disc-scout`) | Implemented `dc-holly`, `dc-aica`, `dc-maple`, `dc-gdrom`, `dc-core`, all 4 extras, standalone/`forge-c`/libretro/dev/lab apps, and `forge-libretro` `LiveFrameGate` pacing |
| Interactive playtesting and visual/audio feedback | Owner | Played release builds directly on desktop hardware and reported concrete graphics, audio, and UI findings for targeted fixes |

## Build order and real bugs caught along the way

1. **Workspace and frozen contracts:** Established the isolated `../dcemu-forge` sibling checkout
   and acyclic `dc-bus` trait boundaries so CPU, GPU, audio, disc, Maple, BIOS, and extras could
   develop in parallel without circular dependencies.
2. **SH-4 CPU and JIT (`forge-sh4`, `forge-sh4-jit`):** Built the full Hitachi SH-4 interpreter
   and x86-64 SSE2 recompiler from the Hitachi *SH-4 CPU Core Architecture* and *SH7750* manuals,
   then ran external `SingleStepTests/sh4` vectors (MIT) to verify 228/228 instruction groups.
   Testing Windows CE virtual memory uncovered a subtle cross-page delay-slot ITLB miss bug where
   a branch at the end of a mapped page (`0x...._EFFE`) with its delay slot on an unmapped next
   page must save `SPC` at the branch PC rather than the delay-slot PC (SH7750 section 5.4).
3. **HOLLY, GD-ROM, Maple, AICA, and built-in `dc-bios`:** Implemented the full bus, IRQ matrix,
   DMAs, Redump CUE/GDI/CHD/CDI readers in `forge-disc`, 4-port Maple Bus + persistent VMU flash,
   64-channel AICA + 128-step DSP + `forge-arm7tdmi` ARM7DI FIQ mode, and HLE BIOS. Testing real
   boot flows caught several concrete hardware contracts:
   - Maple VMU `DEVINFO` requires `function_data` words in the exact descending order expected by
     game SDKs.
   - Initial `SP` and `VBR` at direct boot must sit at `0x8C00_F400` (matching Dreamcast `IP.BIN`
     Bootstrap 2) so interrupt vector installation does not overwrite `0x8C00_0000` trampolines.
   - FlashROM Partition 2 block `0x0005` (`SYSCONFIG`) places `language` at byte offset `7`
     (`payload + 5`, cached at `0x8C00_007D`), `audio` at byte `8`, and `autostart` at byte `9`,
     while Partition 0 `0x1A05E..0x1A060` must stay erased (`0xFF, 0xFF`).
   - Windows CE `0WINCEOS.BIN` prepends a 2048-byte loader header before the SH-4 entry stub,
     invokes BIOS syscalls with P0 virtual pointers requiring page-aware TLB-fault retry, and
     streams large executables through `DMAREAD_STREAM` (`38`) + `REQ_DMA_TRANS` (`r7 = 6`)
     followed by `ISTNRM::GDROM_DMA_DONE`.
4. **PowerVR2 CLX2 (`dc-pvr` and `dc-pvr-vk`):** Built the TA parser, texture decoders, YUV
   converter, 1x software TBDR reference, and Vulkan 1.1 per-pixel OIT backend. Visual comparison
   and hands-on testing caught off-by-one `FB_X_CLIP`/`FB_Y_CLIP` overflow past `TA_GLOB_TILE_CLIP`
   and `FB_W_LINESTRIDE` (which overwrote adjacent VRAM textures when software programmed
   inclusive `640`/`480` clip coordinates), 32-bit vs 64-bit VRAM dirty tracking, and top-left
   rasterization fill rules.
5. **Front-end modes and `forge` improvements:** Mode audits across standalone `dcemu`,
   `dcemu-core`, `dcemu-libretro`, and `dcemu-lab` caught `DcConsole::spawn` starting paused under
   `Pace::Own`, zero-sized frame presentation before first scanout, and tight-loop `retro_run()`
   pacing in `forge-libretro` (fixed upstream in `forge-libretro` via `LiveFrameGate` and
   `forge-libretro-check --live`).

## What this can and cannot show

Because AI agents write code with human guidance, what models saw during training cannot be ruled
out; therefore `dcemu` is described as our own implementation from public documentation and tests,
not as a legal clean-room. Every hardware rule must be backed by a public document, a hardware
test, or observed game behavior, and any guess is explicitly marked in code and
[Status](status.md). Automated unit tests, `SingleStepTests/sh4`, and Vulkan validation layers
verify subsystem invariants, while full-game playability is only ever claimed in the
compatibility database after real playtesting or recorded runs.
