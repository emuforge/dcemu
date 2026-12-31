# Releases

Versioned release notes for `dcemu`. Live per-game compatibility test results and screenshots are
maintained separately in the
[compatibility database](https://emuforge.org/emulators/dcemu/compatibility/).

## 0.1.0 - Alpha baseline

First `0.1.0` alpha baseline release of `dcemu`, a from-scratch, MPL-2.0 Sega Dreamcast emulator
written in Rust as part of [emuforge](https://emuforge.org). `dcemu` includes its own clean-room
HLE BIOS (`dc-bios`) and reproducible SIL OFL-1.1 JIS X 0208 ROMFONT so no Sega Dreamcast BIOS or
FlashROM dump is required: your own game disc or executable is the only file needed.

### Supported console, formats, and peripherals

- **Console:** Sega Dreamcast (`200 MHz` Hitachi SH-4, `100 MHz` HOLLY / PowerVR2 CLX2, `16 MiB`
  Main RAM, `8 MiB` VRAM, `2 MiB` AICA Wave RAM, `128 KiB` FlashROM), with auto-detected region
  (`Auto`, `Japan`, `USA`, `Europe`), broadcast standard (`Auto`, `NTSC`, `PAL`, `PAL60`), and
  video cable (`Auto`, `VGA (480p)`, `RGB`, `Composite`).
- **Media formats:** Streaming on-demand `forge-disc` readers (local paths, Android SAF, HTTP
  Range, and `emuserver` streams) for `.chd` (`CHGD`, `CHGT`, and Redump `CHT2`), Redump `.cue`,
  `.gdi`, `.cdi` (multi-session MIL-CD), `.iso`, `.zip`, and `.m3u` playlists, plus standalone
  SH-4 executables (`.elf`, `.bin`) and live 2-second lid-open multi-disc swapping.
- **Controllers and VMU saves:** Four standard Dreamcast controller ports (analog stick and L/R
  triggers), live per-port peripheral switching on Ports A and B (`Controller`, `Light Gun` with
  desktop mouse and mobile touch tap-to-shoot + off-screen reload, `Keyboard` 82-key HID 6-key
  rollover passthrough, and `Mouse` relative motion passthrough), Puru Puru rumble pack support,
  and persistent 128 KiB VMU flash cards stored outside savestates (Commandment 6) alongside
  48x32 VMU LCD screens.

### Built-in clean-room BIOS and hardware subsystems

- **Built-in HLE BIOS (`crates/dc-bios`):** Clean-room MPL-2.0 direct boot handling `IP.BIN`
  parsing, `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` loading, MIL-CD slice-shuffle descrambling,
  FlashROM `0x0005` `SYSCONFIG` and Partition 3 PlayLog initialization, documented `SYSINFO`,
  `ROMFONT`, `FLASHROM`, `GDROM`/`GDC` (with MMU virtual-address translation and streaming
  DMA/PIO callbacks), `MISC`, and `MENU` syscalls, and a reproducible 12x24 + 24x24 JIS X 0208
  SIL OFL-1.1 ROMFONT (`tools/gen_romfont.py`). No proprietary Sega BIOS or FlashROM dump is
  required.
- **Hitachi SH-4 CPU and native JITs (`forge-sh4`, `forge-sh4-jit`):** Full SH-4 interpreter
  (integer ISA, single/double FPU, 64-entry UTLB / 4-entry ITLB MMU, Store Queues, 8 KiB OCRAM,
  TMU, DMAC, INTC, SCIF) paired with pure-Rust `x86_64` SSE2 and `aarch64` NEON dynamic
  recompilers featuring native `MMUCR.AT == 1` execution, inline 4 KiB soft-TLB, inline OCRAM,
  L1+L2 self-modifying-code invalidation, and exact idle spin-skip. Verified against 228/228
  external `SingleStepTests/sh4` instruction groups (`110,470` cases) on both `x86_64` and
  `aarch64`.
- **HOLLY ASIC and GD-ROM (`crates/dc-holly`, `crates/dc-gdrom`):** Full `ISTNRM`/`ISTEXT`/
  `ISTERR` -> `IML2`/`IML4`/`IML6` -> SH-4 IRL priority matrix, Ch2/Sort/Maple/G1/G2/PVR DMA
  engines, 128 KiB FlashROM, and G1 ATA/SPI GD-ROM drive with GD-DMA and 44.1 kHz CD-DA audio.
- **PowerVR2 CLX2 renderers (`crates/dc-pvr`, `crates/dc-pvr-vk`, `crates/dc-pvr-packet`):**
  - `dc-pvr`: exact 1x software TBDR reference renderer, 8 MiB dual-path 64/32-bit VRAM, SPG
    scanline timing, Tile Accelerator parser, hardware YUV420/422 converter, and twiddled/VQ/
    paletted/YUV422/stride texture decoders.
  - `dc-pvr-vk`: Vulkan 1.1 hardware renderer with per-pixel Order-Independent Transparency (OIT),
    `1x..=8x` internal resolution, FXAA, `2x..=16x` anisotropic filtering, 2-in-flight async
    frame submission, lazy VRAM writeback, Linux DMA-BUF / external-memory zero-copy presentation,
    `forge-gpu-picture` zero-copy frames on Android (`AHardwareBuffer`) and macOS (`IOSurface`),
    and MoltenVK support on macOS and iOS.
  - `dc-pvr-packet` + `apps/dcemu-wasm/dcemu-gpu.mjs`: zero-import `"PVR2"` binary command stream
    powering WebGPU (primary, with per-pixel OIT, `depth32float-stencil8`, hardware stencil
    modifier volumes, `1x..=8x` scale, FXAA, AF, and crisp VMU LCD overlay) and WebGL2 (fallback,
    with `EXT_clip_control` `[0, 1]` depth precision, painter-sorted translucency, and VMU LCD
    overlay) browser rendering.
- **Yamaha AICA audio and ARM7DI JITs (`crates/dc-aica`, `forge-arm7tdmi`):** 64-channel PCM/
  ADPCM synthesizer, ADSR envelope generator, LFO, 128-step DSP, 2 MiB Wave RAM, 32-bit RTC,
  and embedded ARM7DI sound CPU with FIQ support and native `x86_64` + 1:1 `aarch64` ARMv3 JITs.
- **Maple Bus (`crates/dc-maple`):** 4-port serial DMA controller supporting standard controllers,
  VMU flash and 48x32 LCD, Puru Puru rumble, light gun, keyboard, and mouse peripherals.

### Shared pause menu, cross-platform savestates, ecosystem, and extras

- **Standalone pause menu (`forge-app`):** Shared mini-frontend in-game pause menu translated
  across 16 languages with automatic OS locale detection, DPI-aware landscape and portrait
  layouts, 10 savestate slot cards with thumbnails, live disc swap, and mouse, keyboard, gamepad,
  and touch navigation.
- **Cross-platform savestates (`forge-state`):** Versioned `DCEM` v6 savestates (`SH4\0` v3,
  `HLLY` v2, `PVR2` v4, `AICA` v4, `MAPL` v2, `GDRM` v1, `BIOS` v4) portable across desktop,
  mobile, and WebAssembly builds without touching persistent VMU flash files.
- **Full emuforge ecosystem integration:**
  - **[emuforge frontend](https://emuforge.org/frontend/):** Downloads SHA-256-verified `forge-c`
    `dcemu` cores on demand and shares VMU saves and savestates with standalone builds.
  - **[emuserver](https://emuforge.org/server/):** Self-hosted library server with browser play,
    Linux DMA-BUF zero-copy server streaming, on-demand disc streaming, paired `emuforge` app
    native playback, and cross-device save/savestate sync.
  - **[wasmemu](https://emuforge.org/web/):** Browser play via `apps/dcemu-wasm` (`dcemu.wasm` +
    `dcemu-gpu.mjs`), `forge`'s shared `emuforge-worker.mjs` runtime and `wasmemu-ui.wasm`
    overlay, HTTP Range disc streaming, and automatic publishing to `wasmemu.emuforge.org`'s
    `stable` and `nightly` channels.
  - **libretro:** Dual-export `dcemu_libretro` shared library (`retro_*` + `emuforge_*`) with
    `dcemu_libretro.info` and `LiveFrameGate` pacing (`dcemu --install-libretro DIR`).
- **Default-built optional extras (all `Off` by default with zero runtime overhead):**
  - `extras/dc-widescreen`: `16:9` and `21:9` 3D horizontal projection expansion preserving 2D HUDs.
  - `extras/dc-vmu-overlay`: corner 48x32 VMU LCD screen overlay.
  - `extras/dc-texupscale`: pure-Rust `2x` / `4x` EPX/Scale2x runtime texture upscaling.
  - `extras/dc-hdpacks` (native builds): FNV-1a content-hashed PNG/BMP/RGBA HD texture replacement
    packs with a 64 MiB LRU cache.

### Published platforms and packaging

Built and attested by CI (see [Releasing](releasing.md) for exact filenames and verification):

- **Linux (`x86_64` and `aarch64`, glibc 2.28+ and Alpine musl):** standalone `.AppImage` and
  `.tar.gz`, `dcemu-lab` tarball, and dual-export libretro/`forge-c` core zip.
- **macOS (`arm64`, Apple Silicon, macOS 12+):** `dcemu.app` zip with bundled `libMoltenVK.dylib`
  and arm64 libretro/`forge-c` core zip.
- **iOS (`arm64`):** unsigned/ad-hoc `.ipa` with bundled `MoltenVK.framework` for sideloading and
  `dcemu_core.framework` (`forge-c`) zip.
- **Windows (`x86_64`):** portable `.zip` with static MSVC CRT (`dcemu.exe` + companion libretro
  DLL) and standalone libretro/`forge-c` core zip.
- **Android (`arm64`):** signed `.apk` and libretro/`forge-c` core zip.
- **WebAssembly (`wasm32` `+simd128`):** zero-import browser bundle (`dcemu.wasm`, `dcemu.json`,
  `emuforge-wasm.mjs`, `emuforge-wasm.d.ts`, `emuforge-gpu.mjs`, `emuforge-gpu.d.ts`,
  `emuforge-worker.mjs`, `dcemu-gpu.mjs`).

### Known limitations

- **PowerVR2 shading and modifiers:** Two-volume modifier volume shading, normal bump-map lighting,
  and trilinear mipmap interpolation remain simplified or unimplemented.
- **DMA timing:** G1 GD-DMA, PVR-DMA, and Sort-DMA complete immediately on trigger without
  bus-contention stalls (CH2, Maple, and G2 DMAs defer completion IRQs).
- **AICA audio:** Channel attenuation curves, filter resonance, and uncommon DSP microcode flags
  are under ongoing refinement.
- **Clean-room HLE BIOS scope:** Obscure undocumented Boot ROM internal entry points, direct Boot
  ROM menu navigation, and unlicensed custom decryptors that derive XOR keys directly from retail
  Boot ROM bytes are outside clean-room HLE BIOS scope.
- **WebAssembly execution:** `dcemu-wasm` runs on the portable `forge-sh4` and `forge-arm7tdmi`
  interpreters (`+simd128`) rather than native JITs; HD texture packs (`dc-hdpacks`) are native
  only.
- **Savestate Vulkan cache rebuild:** `dc-pvr-vk` rebuilds GPU textures lazily from restored 8 MiB
  VRAM after a savestate load until the next `STARTRENDER`.

### Links

- [Using dcemu](using.md) | [Status](status.md) | [Features](features.md) |
  [Architecture](architecture.md) | [Performance](performance.md) | [Savestates](savestates.md) |
  [Releasing](releasing.md) | [Attribution](../ATTRIBUTION.md)
- [Compatibility database](https://emuforge.org/emulators/dcemu/compatibility/)
