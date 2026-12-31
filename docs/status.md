# Status

`dcemu` is at its `0.1.0` alpha baseline. Core Sega Dreamcast hardware subsystems, the built-in
clean-room HLE BIOS with full JIS X 0208 ROMFONT, the Vulkan 1.1 OIT renderer (Linux, Windows,
macOS/iOS MoltenVK, and Android), the WebAssembly WebGPU/WebGL2 renderer (`dcemu-wasm`), both
`x86_64` and `aarch64` dynamic recompilers for SH-4 and ARM7DI, Maple Light Gun / Keyboard /
Mouse / VMU / Puru Puru input, live multi-disc swap, and all app and front-end targets are
implemented; accuracy refinements and ongoing compatibility testing continue.

Per-game test results and screenshots live in the
[compatibility database](https://emuforge.org/emulators/dcemu/compatibility/), never in these pages.

## The console

| Subsystem | Crate | Status |
|---|---|---|
| Hitachi SH-4 CPU (integer ISA, FPU, MMU UTLB/ITLB, SQ, OCRAM, TMU, DMAC, INTC, SCIF) | `forge-sh4` | Implemented; verified against 228/228 external `SingleStepTests/sh4` instruction groups, including cross-page delay-slot ITLB miss handling and block-cache MMU execution |
| Hitachi SH-4 dynamic recompiler (x86-64 SSE2 & AArch64+NEON) | `forge-sh4-jit` | Implemented on both `x86_64` (SSE2) and `aarch64` (NEON) with native MMU (`MMUCR.AT == 1`), inline 4 KiB soft-TLB, inline 8 KiB OCRAM, L1+L2 SMC invalidation, and exact idle spin-skip; verified against 228/228 external `SingleStepTests/sh4` groups on both architectures |
| HOLLY ASIC (bus, IRQ priority matrix, Maple/G1/G2/PVR/Sort-DMA, 128 KiB FlashROM) | `dc-holly` | Implemented; full `ISTNRM`/`ISTEXT`/`ISTERR` -> `IML2`/`IML4`/`IML6` -> SH-4 IRL matrix and DMA engines wired |
| PowerVR2 CLX2 (8 MiB 64/32-bit VRAM, YUV converter, SPG, TA parser, 1x software TBDR) | `dc-pvr` | Implemented; supports Opaque, Translucent, and PunchThrough lists, twiddled/VQ/paletted/YUV422/stride textures, `TA_GLOB_TILE_CLIP` + stride clip bounds, and 2D/3D framebuffer scanout. Two-volume modifier shadows and normal bump maps remain simplified |
| PowerVR2 Vulkan 1.1 hardware renderer | `dc-pvr-vk` | Implemented; per-pixel OIT translucency sorting, `1x..=8x` resolution scaling, FXAA, `2x..=16x` anisotropy, 2-in-flight async frame submission, lazy VRAM writeback, Linux DMA-BUF / external-memory zero-copy presentation, zero-copy `forge-gpu-picture` on Android (`AHardwareBuffer`) and macOS (`IOSurface`), Windows Vulkan, and MoltenVK on macOS/iOS |
| PowerVR2 GPU packet backend (WebGPU / WebGL2) | `dc-pvr-packet`, `apps/dcemu-wasm/dcemu-gpu.mjs` | Implemented; zero-import `"PVR2"` binary command stream with WebGPU primary backend (per-pixel OIT, `depth32float-stencil8`, hardware stencil modifier volumes, `1x..=8x` scale, FXAA, AF, VMU LCD overlay) and WebGL2 fallback (`EXT_clip_control` `[0, 1]` depth precision, painter-sorted translucency, VMU LCD overlay) |
| Yamaha AICA (64-ch PCM/ADPCM, ADSR EG, LFO, 128-step DSP, RTC, ARM7DI) | `dc-aica`, `forge-arm7tdmi` | Implemented; 2 MiB Wave RAM, 32-bit RTC, ARM7DI with FIQ support and native `x86_64` + 1:1 `aarch64` ARMv3 JIT backends, 64 channels, and 128-step DSP running at 44.1 kHz. Mix level curves and DSP edge cases are under ongoing tuning |
| Maple Bus (4-port controller, 128 KiB VMU flash + 48x32 LCD, Puru Puru, keyboard, mouse, light gun) | `dc-maple` | Implemented and wired to `dc-core` and `apps/dcemu`: standard controllers, VMU flash/LCD, Puru Puru rumble, desktop mouse + mobile touch Light Gun (`SPG_TRIGGER_POS` latch & off-screen reload), 82-key HID Keyboard passthrough, and relative Mouse passthrough |
| GD-ROM G1 ATA/SPI drive and disc formats | `dc-gdrom`, `forge-disc` | Implemented; streaming `opened`/`open_with` readers for Redump `.cue`, `.gdi`, `.cdi`, `.chd` (`CHGD`, `CHGT`, and Redump `CHT2`), `.iso`, `.zip`, `.m3u`, live multi-disc swap, GD-DMA, and CD-DA playback |
| Built-in HLE BIOS / IPL | `dc-bios` | Implemented; `IP.BIN` parser, `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, `Region::Auto`/`Broadcast::Auto`/`CableType::Auto` resolution, FlashROM P0/P2 `0x0005` `SYSCONFIG` init (with valid RTC timestamp) and P3 PlayLog seeding, `Menu(r4=2)` multi-disc IP check, syscalls with UTLB-resumable virtual-address translation and `READ 0x1C`/`DMAREAD_STREAM`/`PIOREAD_STREAM`/`PIOREAD_STREAM_EX` + `G1_DMA_END` callbacks, boundary-verified via `forge-firmware`, and full 12x24 + 24x24 JIS X 0208 SIL OFL-1.1 ROMFONT generated via `tools/gen_romfont.py` |

## The app

- **Standalone (`apps/dcemu`):** `forge-app` `Pace::Own` live core with `forge-app`'s shared
  16-language mini-frontend pause menu, flat 20-setting list, per-port Controller / Light Gun /
  Keyboard / Mouse switching, live multi-disc swap, 4 default-built zero-cost extras
  (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`), persistent VMU cards outside
  savestates, and Vulkan zero-copy presentation (Linux DMA-BUF / external memory and
  `forge-gpu-picture` on Android and macOS) with automatic CPU fallback. Packaged for Linux
  (`x86_64` and `aarch64`, glibc and musl), macOS (`arm64` `.app` with MoltenVK), iOS (`arm64`
  `.ipa` with MoltenVK), Windows (`x86_64` `+crt-static`), and Android (`arm64-v8a` APK).
- **`forge-c` (`apps/dcemu-core`):** shared library exporting `emuforge_*` C API symbols, embedded
  brand-free Dreamcast controller SVG, layout TOML, icon PNG, and canonical `emuforge_identify`
  for the [emuforge frontend](https://emuforge.org/frontend/) and
  [emuserver](https://emuforge.org/server/).
- **libretro (`apps/dcemu-libretro`):** dual-export (`retro_*` + `emuforge_*`) live core with
  companion `packaging/libretro/dcemu_libretro.info` and `LiveFrameGate` pacing in
  `forge-libretro`.
- **WebAssembly (`apps/dcemu-wasm`):** zero-import `wasm32-unknown-unknown` (`+simd128`) core
  (`dcemu.wasm` + `dcemu-gpu.mjs`) running inside `forge`'s `emuforge-worker.mjs` with
  `wasmemu-ui.wasm` overlay, HTTP Range disc streaming, WebGPU/WebGL2 PVR2 hardware rendering,
  portable `DCEM` savestates, and persistent Port A/B VMU flash cards. Published automatically to
  [wasmemu](https://emuforge.org/web/) (`stable` and `nightly` channels).
- **WASM visual compare lab (`apps/dcemu-wasm-compare`):** headless harness comparing desktop
  `VulkanPvrBackend` against `PacketPvrBackend` (`"PVR2"`) and the literal WebGPU (`WGSL_*`) /
  WebGL2 (`GLSL_*`) shaders from `dcemu-gpu.mjs` via `forge-wasm-compare`.
- **Developer CLI (`apps/dcemu-dev`):** `info`, `run` (with `--cpu`, `--gpu`, `--scale`, `--fxaa`,
  `--af`, extras flags, `--tap`, `--screenshot-at`, `--trace-syscalls`, `--dump-wav`,
  `--load-state`, `--save-state`), `reload`, and opt-in `--features firmware` (`firmware` and
  `compare` subcommands via `forge-firmware`).
- **Lab (`apps/dcemu-lab`):** `identify`, `list`, `sweep`, `summary`, `vouch`, `pack`, `serve`,
  `ask`, and `reload` running the pure base hardware with zero optional extras enabled
  (Commandment 8). Filters retail releases via `games.tsv`, measures directional and button
  control responsiveness (`control.jpg`), emits `titles.json` alongside publishable batches,
  defaults to `--gpu software` for portable CI safety, and supports `--gpu vulkan` for
  hardware-accelerated local sweeps.

## Commandments not kept yet

1. **Commandment 2 (one binary per platform):** standalone binary (`dcemu`) and shared libraries
   (`dcemu-core`, `dcemu-libretro`) are built as separate workspace targets while sharing one
   implementation crate (`apps/dcemu`); CI workflows in `.github/workflows/ci.yml` package all
   desktop, mobile, and WebAssembly targets automatically.
2. **Commandment 8 (automatic speed standard):** automated CI benchmark regression tracking is not
   yet wired; local CPU, headless Vulkan, and WebAssembly baselines are recorded in
   [Performance](performance.md).
3. **Commandment 9 (proves what it says):** automated unit, `SingleStepTests/sh4`, Vulkan
   validation, `bins`, and `forge-libretro-check --live` checks pass; full compatibility database
   results continue to be expanded and published on `emuforge.org`.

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
  `MENU` syscalls; obscure undocumented Boot ROM internal entry points, direct Boot ROM menu
  navigation, and unlicensed custom decryptors that derive XOR keys directly from retail Boot ROM
  bytes cannot be satisfied by a clean-room HLE BIOS.
- **SH-4 and ARM7DI JIT architecture coverage:** `forge-sh4-jit` and `forge-arm7tdmi` emit native
  code for both `x86_64` (Linux and Windows MSVC) and `aarch64` (macOS Apple Silicon, iOS, and
  Android ARM64); WebAssembly (`wasm32` `+simd128`) and other host CPU architectures automatically
  use the portable `forge-sh4` and `forge-arm7tdmi` interpreters.
