# Roadmap

This roadmap tracks the clean-room, from-scratch MPL-2.0 bring-up of `dcemu`.

## Milestone 1: Isolated Workspace and Contracts (Current)

- Isolated local `forge` copy (`repos/dcemu-forge`) with shared `forge-sh4` crate for Dreamcast,
  NAOMI, and Atomiswave.
- Complete acyclic workspace scaffold (`dc-bus`, `dc-holly`, `dc-pvr`, `dc-pvr-vk`, `dc-aica`,
  `dc-maple`, `dc-gdrom`, `dc-bios`, `dc-core`), 4 owner-approved optional extras (`dc-widescreen`,
  `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`), and 5 apps (`dcemu`, `dcemu-core`,
  `dcemu-libretro`, `dcemu-dev`, `dcemu-lab`).
- MPL-2.0 licensing (`COPYING`, `deny.toml`, `ATTRIBUTION.md`) and initial `docs/` structure.

## Milestone 2: SH-4 Core, HOLLY ASIC, and Built-In HLE BIOS

- Complete Hitachi SH-4 interpreter in `forge-sh4` (integer ISA, FPU with `FIPR`/`FTRV`/`FSCA`/
  `FSRRA`, MMU UTLB/ITLB, Store Queues, 8 KiB OCRAM, TMU, DMAC, INTC, SCIF).
- HOLLY system bus, IRQ priority matrix (`ISTNRM`/`ISTEXT`/`ISTERR` -> SH-4 IRL), G1/G2/PVR/Maple
  DMA engines, and 128 KiB FlashROM.
- Built-in HLE BIOS (`dc-bios`): IP.BIN parser, 1ST_READ.BIN descrambler, syscall vectors
  (`0x8C00_00B0..0x8C00_00E0`), and clean-room bitmap font.
- External `SingleStepTests/sh4` verification and homebrew ELF/BIN boot.

## Milestone 3: GD-ROM, Maple Bus, AICA, and Software PowerVR2

- GD-ROM G1 ATA/SPI packet drive (`dc-gdrom`) with `.gdi`, `.cdi`, `.chd`, `.cue`, `.iso` support
  and GD-DMA.
- Maple Bus (`dc-maple`) with standard controller, 128 KiB VMU flash + 48x32 LCD, Puru Puru rumble,
  light gun, keyboard, and mouse.
- Yamaha AICA (`dc-aica`) 64-channel PCM/ADPCM engine, 128-step DSP, RTC, and ARM7DI sound CPU.
- PowerVR2 CLX2 (`dc-pvr`) TA polygon/modifier/sprite parser, tile binner, texture decoders
  (twiddled, VQ, paletted, YUV422, mipmaps), SPG timing, and exact 1x software reference renderer.

## Milestone 4: Vulkan Hardware Renderer and Dynamic Recompiler

- `dc-pvr-vk`: Vulkan 1.1 hardware renderer with per-pixel OIT translucency sorting, `1x..=8x`
  internal resolution, FXAA, anisotropic filtering (`2x..=16x`), and Unix DMA-BUF / external-memory
  zero-copy presentation.
- Native `x86_64` and `AArch64` SH-4 dynamic recompiler backed by `forge-jit-memory`.
- Complete integration of the 4 owner-approved default-built extras (`dc-widescreen`,
  `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) with verified zero-cost default-off behavior.

## Milestone 5: Hardening, Playtesting, and Release

- `forge-firmware` boundary verification via `dcemu-dev --features firmware` against owners' own
  local Dreamcast dumps.
- Unattended library sweeps via `dcemu-lab` and interactive playtesting.
- Controller SVG/layout polish, full `docs/hw/*.md` subsystem pages, CI packaging (desktop,
  Android, libretro, `forge-c` v0.2), and `0.1.0` alpha release.
