# Roadmap

This roadmap tracks the from-scratch MPL-2.0 bring-up and stabilization of `dcemu`.

## Milestone 1: Isolated Workspace and Contracts (Complete)

- Isolated local `forge` copy (`../dcemu-forge`) with shared `forge-sh4` and `forge-sh4-jit` crates
  designed for reuse by future Dreamcast, NAOMI, and Atomiswave cores.
- Acyclic workspace (`dc-bus`, `dc-holly`, `dc-pvr`, `dc-pvr-vk`, `dc-aica`, `dc-maple`,
  `dc-gdrom`, `dc-bios`, `dc-core`), four owner-approved optional extras (`dc-widescreen`,
  `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`), and five apps (`dcemu`, `dcemu-core`,
  `dcemu-libretro`, `dcemu-dev`, `dcemu-lab`).
- MPL-2.0 licensing (`COPYING`, `deny.toml`, `ATTRIBUTION.md`) and documentation suite in `docs/`.

## Milestone 2: SH-4 Core, HOLLY ASIC, and Built-In HLE BIOS (Complete)

- Complete Hitachi SH-4 interpreter in `forge-sh4` (integer ISA, single/double FPU with
  `FIPR`/`FTRV`/`FSCA`/`FSRRA`, 64-entry UTLB / 4-entry ITLB MMU, Store Queues, 8 KiB OCRAM, TMU,
  DMAC, INTC, SCIF).
- HOLLY system bus, IRQ priority matrix (`ISTNRM`/`ISTEXT`/`ISTERR` -> SH-4 IRL), G1/G2/PVR/Maple/
  Sort-DMA engines, and 128 KiB FlashROM.
- Built-in HLE BIOS (`dc-bios`): `IP.BIN` parser, `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct
  boot, Marcus Comstedt MIL-CD descrambler, FlashROM partition and `0x0005` SYSCONFIG initializer,
  syscall vectors (`0x8C00_00B0..=0x8C00_00E0`) with virtual-address translation and streaming
  `DMAREAD_STREAM`/`PIOREAD_STREAM` support, and clean-room 12x24 bitmap font.
- External `SingleStepTests/sh4` verification (228/228 instruction groups verified on both
  interpreter and JIT).

## Milestone 3: GD-ROM, Maple Bus, AICA, and Software PowerVR2 (Complete)

- GD-ROM G1 ATA/SPI packet drive (`dc-gdrom`) and `forge-disc` supporting Redump `.cue`, `.gdi`,
  `.cdi`, `.chd` (CD and `CHGD`/`CHGT` GD-ROM), `.iso`, and `.zip`, plus GD-DMA and CD-DA audio.
- Maple Bus (`dc-maple`) supporting 4-port standard controllers, 128 KiB VMU flash + 48x32 LCD
  persisted outside savestates, Puru Puru rumble pack, keyboard, mouse, and light gun protocol
  primitives.
- Yamaha AICA (`dc-aica`) 64-channel 16-bit/8-bit PCM and 4-bit ADPCM engine, ADSR envelope
  generator, LFO, 128-step DSP, 32-bit RTC, and `forge-arm7tdmi` ARM7DI sound CPU with FIQ support.
- PowerVR2 CLX2 (`dc-pvr`) TA polygon/modifier/sprite parser, YUV420->YUV422 macroblock converter,
  texture decoders (twiddled, VQ, 4bpp/8bpp paletted, YUV422, stride, mipmaps), SPG timing, and
  exact 1x software TBDR reference renderer.

## Milestone 4: Vulkan Hardware Renderer, SH-4 JIT, and Optional Extras (Complete)

- `dc-pvr-vk`: Vulkan 1.1 hardware renderer with per-pixel OIT translucency sorting, `1x..=8x`
  internal resolution, FXAA, anisotropic filtering (`2x..=16x`), and Unix DMA-BUF / external-memory
  zero-copy presentation (for both 3D renders and 2D VRAM scanout) with automatic CPU fallback.
- `forge-sh4-jit`: pure-Rust `x86_64` SSE2 SH-4 dynamic recompiler backed by `forge-jit-memory`
  with fast RAM/VRAM dispatch, SMC/DMA page invalidation, and MMU block-cache fast path.
- Four default-built optional extras (`dc-widescreen` 16:9 / 21:9, `dc-vmu-overlay`,
  `dc-texupscale` EPX 2x/4x, `dc-hdpacks` PNG/BMP/RGBA replacement and dumping) that default to Off
  with zero overhead.

## Milestone 5: Hardening, Playtesting, Peripherals, and Release (Current)

- **Dreamcast Maple Light Gun mouse and touch input:** wire desktop mouse and mobile touch pointer
  aiming, trigger, and offscreen reload into the Maple Bus light gun peripheral (matching `cabemu`'s
  pointer aiming/trigger/offscreen reload pattern for desktop and mobile front ends).
- **Dreamcast Maple Keyboard and Mouse host passthrough:** wire host keyboard and mouse capture in
  `apps/dcemu` into `dc-maple`'s existing Maple Keyboard and Maple Mouse wire protocol (for titles
  such as *The Typing of the Dead*, *Quake III Arena*, and *Phantasy Star Online*).
- **AArch64 SH-4 JIT backend:** extend `forge-sh4-jit` with an ARM64 code emitter alongside the
  existing `x86_64` SSE2 backend for Apple Silicon and Android devices.
- **PowerVR2 modifier volumes and bump mapping:** full two-volume modifier shadow/highlight volumes,
  normal bump-map lighting, and trilinear mipmap filtering in `dc-pvr` and `dc-pvr-vk`.
- **AICA DSP refinement and timing:** refine DSP microcode edge cases, filter resonance, and audio
  mixing accuracy across diverse sound drivers.
- **`forge-firmware` boundary checks and CI packaging:** run boundary comparisons via
  `dcemu-dev --features firmware` against owners' own local Dreamcast dumps, merge shared `forge`
  crates upstream, wire GitHub Actions CI (`ci.yml`, `report.yml`), and cut the `0.1.0` alpha
  release.
