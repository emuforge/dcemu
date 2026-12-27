# Status

`dcemu` is under active development in Milestone 5 (hardening, visual/audio polish, and release
preparation). Core hardware subsystems, the built-in HLE BIOS, the Vulkan 1.1 OIT renderer, the
x86-64 SH-4 dynamic recompiler, and all five app modes are implemented and functional; accuracy
refinements and multi-platform CI packaging are still in progress.

## The console

| Subsystem | Crate | Status |
|---|---|---|
| Hitachi SH-4 CPU (integer ISA, FPU, MMU UTLB/ITLB, SQ, OCRAM, TMU, DMAC, INTC, SCIF) | `forge-sh4` | Implemented; verified against 228/228 external `SingleStepTests/sh4` instruction groups, including cross-page delay-slot ITLB miss handling and block-cache MMU execution |
| Hitachi SH-4 x86-64 SSE2 dynamic recompiler | `forge-sh4-jit` | Implemented on `x86_64` with fast RAM/VRAM dispatch, SMC/DMA invalidation, and MMU block-cache fallback; verified against 228/228 `SingleStepTests/sh4` groups. `AArch64` backend pending |
| HOLLY ASIC (bus, IRQ priority matrix, Maple/G1/G2/PVR/Sort-DMA, 128 KiB FlashROM) | `dc-holly` | Implemented; full `ISTNRM`/`ISTEXT`/`ISTERR` -> `IML2`/`IML4`/`IML6` -> SH-4 IRL matrix and DMA engines wired |
| PowerVR2 CLX2 (8 MiB 64/32-bit VRAM, YUV converter, SPG, TA parser, 1x software TBDR) | `dc-pvr` | Implemented; supports Opaque, Translucent, and PunchThrough lists, twiddled/VQ/paletted/YUV422/stride textures, `TA_GLOB_TILE_CLIP` + stride clip bounds, and 2D/3D framebuffer scanout. Two-volume modifier shadows and normal bump maps remain simplified |
| PowerVR2 Vulkan 1.1 hardware renderer | `dc-pvr-vk` | Implemented; per-pixel OIT translucency sorting, `1x..=8x` resolution scaling, FXAA, `2x..=16x` anisotropy, and Unix DMA-BUF / external-memory zero-copy presentation for 3D and 2D frames |
| Yamaha AICA (64-ch PCM/ADPCM, ADSR EG, LFO, 128-step DSP, RTC, ARM7DI) | `dc-aica`, `forge-arm7tdmi` | Implemented; 2 MiB Wave RAM, 32-bit RTC, ARM7DI with FIQ support, 64 channels, and 128-step DSP running at 44.1 kHz. Mix level curves and DSP edge cases are under ongoing tuning |
| Maple Bus (4-port controller, 128 KiB VMU flash + 48x32 LCD, Puru Puru, keyboard, mouse, light gun) | `dc-maple` | Implemented at protocol level; standard controllers, VMU flash/LCD, and Puru Puru rumble wired to apps. Desktop mouse and mobile touch light gun aiming is planned on the roadmap |
| GD-ROM G1 ATA/SPI drive and disc formats | `dc-gdrom`, `forge-disc` | Implemented; Redump `.cue`, `.gdi`, `.cdi`, `.chd` (`CHGD`/`CHGT`), `.iso`, `.zip`, GD-DMA, and CD-DA playback |
| Built-in HLE BIOS / IPL | `dc-bios` | Implemented; `IP.BIN` parser, `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, FlashROM P0/P2 `0x0005` `SYSCONFIG` init, syscalls with virtual-address translation and `DMAREAD_STREAM`/`PIOREAD_STREAM`, and clean-room 12x24 font |

## The app

- **Standalone (`apps/dcemu`):** `forge-app` `Pace::Own` live core with flat 18-setting list,
  4 default-built zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`,
  `dc-hdpacks`), persistent VMU cards outside savestates, and Vulkan zero-copy presentation with
  automatic CPU fallback.
- **`forge-c` (`apps/dcemu-core`):** shared library exporting all 38 `emuforge_*` v0.2/v0.5
  symbols, embedded brand-free Dreamcast controller SVG, layout TOML, icon PNG, and canonical
  `emuforge_identify`.
- **libretro (`apps/dcemu-libretro`):** dual-export (`retro_*` + `emuforge_*`) live core with
  companion `packaging/libretro/dcemu_libretro.info` and `LiveFrameGate` pacing in `forge-libretro`.
- **Developer CLI (`apps/dcemu-dev`):** `info`, `run` (with `--cpu`, `--gpu`, `--scale`, `--fxaa`,
  `--af`, extras flags, `--tap`, `--screenshot-at`, `--trace-syscalls`, `--firmware`), `reload`,
  and opt-in `--features firmware` (`firmware` subcommand via `forge-firmware`).
- **Lab (`apps/dcemu-lab`):** `identify` and `sweep` running the pure software core with zero
  optional extras enabled (Commandment 8).

## Commandments not kept yet

1. **Commandment 2 (one binary per platform):** standalone binary (`dcemu`) and shared libraries
   (`dcemu-core`, `dcemu-libretro`) are built as separate workspace targets, and CI release
   workflows for macOS, Windows, and Android are not yet wired.
2. **Commandment 8 (automatic speed standard):** automated CI benchmark regression tracking is not
   yet wired; local CPU and headless baselines are recorded in [Performance](performance.md).
3. **Commandment 9 (proves what it says):** automated unit, `SingleStepTests/sh4`, Vulkan
   validation, and `forge-libretro-check --live` checks pass locally; full `forge-firmware`
   boundary comparison runs and unattended compatibility database sweeps remain to be published.

## Known gaps and guesses

- **PowerVR2 shading and modifiers:** Two-volume modifier volume shading (`ModifierVolume` shadow/
  highlight regions), normal bump-map lighting, and trilinear mipmap interpolation are simplified
  or unimplemented.
- **PowerVR2 SPG and DMA timing:** Scanline `VBLANK`/`HBLANK` windows follow public NTSC/PAL SPG
  defaults, and HOLLY DMAs (Maple, G1 GD-DMA, G2 AICA, PVR-DMA, Sort-DMA) complete immediately on
  trigger rather than modeling bus-contention stall cycles.
- **AICA audio mixing and DSP:** Channel attenuation curves, filter resonance, and uncommon DSP
  microcode flags are under ongoing refinement against hardware documentation and audio listening
  tests.
- **HLE BIOS coverage:** Built-in `dc-bios` implements the documented `SYSINFO`, `ROMFONT`,
  `FLASHROM`, `GDROM`/`GDC` (including streaming `REQ_DMA_TRANS`/`REQ_PIO_TRANS`), `MISC`, and
  `MENU` syscalls; obscure undocumented Boot ROM internal entry points or direct Boot ROM menu
  navigation are not emulated.
- **SH-4 JIT architecture coverage:** `forge-sh4-jit` currently emits native code for `x86_64`
  (SSE2); non-`x86_64` hosts automatically fall back to the `forge-sh4` interpreter until the
  `AArch64` emitter lands.
- **Light gun front-end input:** `dc-maple` implements the Maple light gun protocol, but desktop
  mouse and mobile touch pointer aiming/trigger/offscreen reload wiring is not connected in
  `apps/dcemu` yet (tracked in [Roadmap](../ROADMAP.md)).
