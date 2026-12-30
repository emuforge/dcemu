# Status

`dcemu` is under active development in Milestone 5 (hardening, visual/audio polish, and release
preparation). Core hardware subsystems, the built-in HLE BIOS with full JIS X 0208 ROMFONT, the
Vulkan 1.1 OIT renderer (Linux, Windows, macOS MoltenVK, and Android), both
`x86_64` and `aarch64` dynamic recompilers for SH-4 and ARM7DI, Maple Light Gun / Keyboard /
Mouse / VMU / Puru Puru input, multi-disc swap, and all five app modes are implemented and
functional; accuracy refinements and automated compatibility database publication are still in
progress.

## The console

| Subsystem | Crate | Status |
|---|---|---|
| Hitachi SH-4 CPU (integer ISA, FPU, MMU UTLB/ITLB, SQ, OCRAM, TMU, DMAC, INTC, SCIF) | `forge-sh4` | Implemented; verified against 228/228 external `SingleStepTests/sh4` instruction groups, including cross-page delay-slot ITLB miss handling and block-cache MMU execution |
| Hitachi SH-4 dynamic recompiler (x86-64 SSE2 & AArch64+NEON) | `forge-sh4-jit` | Implemented on both `x86_64` (SSE2) and `aarch64` (NEON) with native MMU (`MMUCR.AT == 1`), inline 4 KiB soft-TLB, inline 8 KiB OCRAM, L1+L2 SMC invalidation, and exact idle spin-skip; verified against 228/228 external `SingleStepTests/sh4` groups on both architectures |
| HOLLY ASIC (bus, IRQ priority matrix, Maple/G1/G2/PVR/Sort-DMA, 128 KiB FlashROM) | `dc-holly` | Implemented; full `ISTNRM`/`ISTEXT`/`ISTERR` -> `IML2`/`IML4`/`IML6` -> SH-4 IRL matrix and DMA engines wired |
| PowerVR2 CLX2 (8 MiB 64/32-bit VRAM, YUV converter, SPG, TA parser, 1x software TBDR) | `dc-pvr` | Implemented; supports Opaque, Translucent, and PunchThrough lists, twiddled/VQ/paletted/YUV422/stride textures, `TA_GLOB_TILE_CLIP` + stride clip bounds, and 2D/3D framebuffer scanout. Two-volume modifier shadows and normal bump maps remain simplified |
| PowerVR2 Vulkan 1.1 hardware renderer | `dc-pvr-vk` | Implemented; per-pixel OIT translucency sorting, `1x..=8x` resolution scaling, FXAA, `2x..=16x` anisotropy, 2-in-flight async frame submission, lazy VRAM writeback, Linux DMA-BUF / external-memory zero-copy presentation, pictures shown from where they are on Android (`AHardwareBuffer`) and macOS (`IOSurface`), Windows Vulkan, and Android Vulkan |
| Yamaha AICA (64-ch PCM/ADPCM, ADSR EG, LFO, 128-step DSP, RTC, ARM7DI) | `dc-aica`, `forge-arm7tdmi` | Implemented; 2 MiB Wave RAM, 32-bit RTC, ARM7DI with FIQ support and native `x86_64` + 1:1 `aarch64` ARMv3 JIT backends, 64 channels, and 128-step DSP running at 44.1 kHz. Mix level curves and DSP edge cases are under ongoing tuning |
| Maple Bus (4-port controller, 128 KiB VMU flash + 48x32 LCD, Puru Puru, keyboard, mouse, light gun) | `dc-maple` | Implemented and wired to `dc-core` and `apps/dcemu`: standard controllers, VMU flash/LCD, Puru Puru rumble, desktop mouse + mobile touch Light Gun (`SPG_TRIGGER_POS` latch & off-screen reload), 82-key HID Keyboard passthrough, and relative Mouse passthrough |
| GD-ROM G1 ATA/SPI drive and disc formats | `dc-gdrom`, `forge-disc` | Implemented; streaming `opened`/`open_with` readers for Redump `.cue`, `.gdi`, `.cdi`, `.chd` (`CHGD` and Redump `CHT2`), `.iso`, `.zip`, `.m3u`, live multi-disc swap, GD-DMA, and CD-DA playback |
| Built-in HLE BIOS / IPL | `dc-bios` | Implemented; `IP.BIN` parser, `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, `Region::Auto`/`Broadcast::Auto` resolution, FlashROM P0/P2 `0x0005` `SYSCONFIG` init (with valid RTC timestamp), `Menu(r4=2)` multi-disc IP check, syscalls with UTLB-resumable virtual-address translation and `READ 0x1C`/`DMAREAD_STREAM`/`PIOREAD_STREAM`/`PIOREAD_STREAM_EX` + `G1_DMA_END` callbacks, boundary-verified against Dreamcast BIOS v1.01d via `forge-firmware`, and full 12x24 + 24x24 JIS X 0208 SIL OFL-1.1 ROMFONT generated via `tools/gen_romfont.py` |

## The app

- **Standalone (`apps/dcemu`):** `forge-app` `Pace::Own` live core with flat 20-setting list,
  per-port Controller / Light Gun / Keyboard / Mouse switching, live multi-disc swap, 4
  default-built zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`,
  `dc-hdpacks`), persistent VMU cards outside savestates, and Vulkan zero-copy presentation
  (Linux DMA-BUF / external memory and `forge-gpu-picture` on Android and macOS) with automatic CPU
  fallback. Verified on Linux (`x86_64`), Windows 11 MSVC (`x86_64` `+crt-static`), macOS Apple
  Silicon (`arm64` `.app`), and Android (`arm64-v8a` APK).
- **`forge-c` (`apps/dcemu-core`):** shared library exporting all 38 `emuforge_*` v0.2/v0.5
  symbols, embedded brand-free Dreamcast controller SVG, layout TOML, icon PNG, and canonical
  `emuforge_identify`.
- **libretro (`apps/dcemu-libretro`):** dual-export (`retro_*` + `emuforge_*`) live core with
  companion `packaging/libretro/dcemu_libretro.info` and `LiveFrameGate` pacing in `forge-libretro`.
- **Developer CLI (`apps/dcemu-dev`):** `info`, `run` (with `--cpu`, `--gpu`, `--scale`, `--fxaa`,
  `--af`, extras flags, `--tap`, `--screenshot-at`, `--trace-syscalls`, `--firmware`), `reload`,
  and opt-in `--features firmware` (`firmware` subcommand via `forge-firmware`).
- **Lab (`apps/dcemu-lab`):** `identify`, `list`, `sweep`, `summary`, `vouch`, `pack`, `serve`,
  `ask`, and `reload` running the pure base hardware with zero optional extras enabled
  (Commandment 8). Filters retail releases via `games.tsv`, measures directional and button
  control responsiveness (`control.jpg`), emits `titles.json` alongside publishable batches,
  defaults to `--gpu software` for portable CI safety, and supports `--gpu vulkan` for
  hardware-accelerated local sweeps.

## Full-library unattended sweep (`dcemu-lab`)

Measured on a full local Dreamcast library (`1,583` CHD images / `1,456` unique releases, 20 s
per title, `--jobs 16 --gpu vulkan`, 11m20s wall time on an NVIDIA RTX 3060) comparing baseline
`dcemu` `791af2c` against `dcemu` `2b0083f` (`forge` `afdc5eb`):

| Metric | Baseline (`791af2c`) | Current (`2b0083f`) | Delta |
|---|---:|---:|---:|
| ROM files / Unique releases | 1,583 / 1,456 | 1,583 / 1,456 | 0 |
| **Picture** | **1,390 (95.47%)** | **1,453 (99.79%)** | **+63 (+4.32 pp)** |
| **Nothing (no picture)** | **66 (4.53%)** | **3 (0.21%)** | **-63** |
| Crashed / Hung / Fatal / Boot-error | 0 / 0 / 0 / 6 | **0 / 0 / 0 / 0** | **-6 boot-errors** |
| **Windows CE (`0WINCEOS.BIN`)** | **107 / 128 (83.59%)** | **128 / 128 (100.00%)** | **+21 (100% WinCE)** |
| `zero_renders` (running) | 53 | 14 | -39 |
| `went_black` (early `lp < 15s` subset) | 135 (29 early) | 145 (21 early) | +10 (-8 early) |
| Audio (audible / silent) | 1,194 / 256 | **1,276 / 180** | **+82 audible / -76 silent** |
| Speed (`avg_fps` median / mean) | 206.7 / 254.7 | **207.1 / 256.5** | **+0.4 / +1.8 fps** |

Zero picture regressions occurred across all 1,456 unique releases. The only 3 releases without
a picture inside the 20 s sweep window are:

1. **`Project Berkley` (`VF3tb+1`, Japan):** Runs cleanly with active YUV video decoding and
   audio (`588` renders, `2,324,520` YUV packets, audible); its opening Sofdec `.sfd` stream
   plays ~30 s of encoded black frames before displaying video (`54%` non-black past 30 s).
2. **`Ghost Blade` (Unlicensed, `09.DAT`):** Custom `IP.BIN` Bootstrap 1/2 decryptor derives its
   XOR payload key from proprietary retail Dreamcast Boot ROM bytes (anti-HLE DRM; cannot be
   satisfied by a clean-room MPL-2.0 HLE BIOS and requires an owner's Boot ROM dump).
3. **`Pier Solar and the Great Architects` (Unlicensed, `17.DAT`):** Uses the same retail Boot
   ROM XOR DRM scheme as `Ghost Blade`.

Excluding those two retail-BIOS-ROM XOR DRM titles, **1,453 / 1,454 (99.93%)** of unique
Dreamcast releases produce a picture within 20 seconds (and 100% of tested commercial titles
produce a picture once `Project Berkley`'s 30 s opening finishes).
- **WebAssembly (`apps/dcemu-wasm`):** intentionally omitted. Because `dcemu` is a live
  (`Pace::Own`) core relying on native JIT compilation and Vulkan 1.1 hardware rendering, it is
  distributed as native desktop and mobile targets rather than a browser Wasm build.

## Commandments not kept yet

1. **Commandment 2 (one binary per platform):** standalone binary (`dcemu`) and shared libraries
   (`dcemu-core`, `dcemu-libretro`) are built as separate workspace targets; CI workflows for
   Linux (`x86_64`/`aarch64`/`musl`), macOS (`arm64` MoltenVK), Windows, and Android (`arm64`)
   are wired in `.github/workflows/ci.yml` and ready for first public release.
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
  defaults with exact `Pvr::next_irq_cycle` CPU-slice clamping; HOLLY CH2 DMA (`256 + min(len / 2,
  8192)` cycles), Maple DMA (`100,000` cycles), and G2 4-channel DMA (`max(len * 10, 2048)`
  cycles) defer status clear and completion IRQs via `Bus::next_event_cycle`, while G1 GD-DMA,
  PVR-DMA, and Sort-DMA still complete immediately on trigger without bus-contention stalls.
- **Savestate reload:** `PVR2` v4 serializes the full Tile Accelerator parser, active `PvrScene`,
  `active_ta_isp_base`, and double-buffered `stashed_scenes`, and `DCEM` v6 / `BIOS` v4 preserve
  all deferred DMA and queued GDC read state for frame-exact reload determinism across non-MMU
  and MMU titles. On MMU-enabled titles, reloading clears the interpreter decoded-block cache,
  which can shift internal ITLB refill slot indices (`SH4\0` metadata) without altering guest
  execution, RAM, video, or audio.
- **AICA audio mixing and DSP:** Channel attenuation curves, filter resonance, and uncommon DSP
  microcode flags are under ongoing refinement against hardware documentation and audio listening
  tests.
- **HLE BIOS coverage:** Built-in `dc-bios` implements the documented `SYSINFO`, `ROMFONT`,
  `FLASHROM`, `GDROM`/`GDC` (including streaming `REQ_DMA_TRANS`/`REQ_PIO_TRANS`), `MISC`, and
  `MENU` syscalls; obscure undocumented Boot ROM internal entry points or direct Boot ROM menu
  navigation are not emulated.
- **SH-4 and ARM7DI JIT architecture coverage:** `forge-sh4-jit` and `forge-arm7tdmi` emit native
  code for both `x86_64` (Linux and Windows MSVC) and `aarch64` (macOS Apple Silicon and Android
  ARM64); other host CPU architectures automatically fall back to the interpreters.
