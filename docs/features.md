# Features

`dcemu` implements emuforge's Base feature set in its core and ships four owner-approved optional
extras behind default-on Cargo features of `apps/dcemu` (and `apps/dcemu-libretro`; `apps/dcemu-wasm`
enables `widescreen`, `vmu_overlay`, and `texupscale`).

## Base features

- **No proprietary BIOS required:** built-in MPL-2.0 HLE BIOS (`dc-bios`) handles `IP.BIN` parsing,
  `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, FlashROM partition,
  `0x0005` `SYSCONFIG`, and Partition 3 PlayLog initialization, syscall vectors
  (`0x8C00_00B0..=0x8C00_00E0`) with MMU virtual-address translation and streaming GDC transfers,
  and a reproducible SIL OFL-1.1 12x24 + 24x24 JIS X 0208 ROMFONT (`tools/gen_romfont.py`).
- **Streaming media formats & multi-disc swap:** Redump `.cue`, `.gdi`, `.cdi`, `.chd` (CD and
  `CHGD`, `CHGT`, and Redump `CHT2` GD-ROM), `.iso`, `.zip`, `.m3u`, and standalone SH-4
  executables (`.elf`, `.bin`), streamed via `forge-disc`'s `opened` / `open_with` APIs
  (supporting local paths, Android SAF grants, HTTP Range browser streaming, and `emuserver`
  virtual streams without loading whole discs into RAM) plus live 2-second lid-open multi-disc
  swapping.
- **3D and 2D rendering:** selectable `Automatic`, `Vulkan` (`dc-pvr-vk` Vulkan 1.1 hardware
  renderer with per-pixel OIT translucency sorting, `1x..=8x` internal resolution, FXAA,
  `2x..=16x` anisotropic filtering, 2-in-flight async frame submission, lazy VRAM writeback,
  Linux DMA-BUF / external-memory zero-copy presentation, zero-copy `forge-gpu-picture` on Android
  and macOS, MoltenVK on macOS/iOS, and Windows Vulkan), or `Software` (exact 1x reference TBDR
  renderer in `dc-pvr`), plus `dc-pvr-packet` (`"PVR2"`) + `dcemu-gpu.mjs` WebGPU/WebGL2 hardware
  rendering on WebAssembly.
- **Video options:** selectable cable type (`Auto`, `VGA (480p)`, `RGB`, `Composite`), broadcast
  standard (`Auto`, `NTSC`, `PAL`, `PAL60`), region (`Auto`, `Japan`, `USA`, `Europe`), system
  language (`Japanese`, `English`, `German`, `French`, `Spanish`, `Italian`), texture filtering
  (`Native`, `Bilinear`, `Nearest`), and deinterlacing (`Bob`, `Blend`, `Weave`).
- **CPU and drive:** selectable `Automatic`, `JIT` (pure-Rust `x86_64` SSE2 and `aarch64` NEON
  `forge-sh4-jit` with native MMU inline soft-TLB and idle spin-skip across Linux, Windows MSVC
  x64, macOS Apple Silicon, iOS, and Android ARM64), or `Interpreter` (`forge-sh4`) SH-4 execution,
  and `Console` or `Fast` GD-ROM speed.
- **Audio:** Yamaha AICA 64-channel 16-bit/8-bit PCM and 4-bit ADPCM synthesizer, ADSR envelope
  generator, LFO, 128-step DSP, `forge-arm7tdmi` ARM7DI sound CPU with native `x86_64` and 1:1
  `aarch64` ARMv3 JIT backends, and CD-DA mixing at 44.1 kHz.
- **Controllers, Light Gun, Keyboard/Mouse, and persistent VMU saves:** 4-port standard Dreamcast
  controllers (analog thumbstick and L/R triggers), live-switchable per-port peripherals on Ports
  A and B (`Controller`, `Light Gun` with desktop mouse and mobile touch tap-to-shoot + off-screen
  reload, `Keyboard` 6-key rollover HID passthrough, and `Mouse` relative delta passthrough),
  Puru Puru rumble pack support, Dreamcast mobile touch controls, and 128 KiB VMU flash images
  persisted outside savestates so loading a savestate never overwrites player saves.
- **Shared pause menu, versioned savestates, and full emuforge ecosystem:**
  - Standalone app (`dcemu` on Linux x86_64/aarch64 glibc & musl, macOS arm64, iOS arm64, Windows
    x86_64 `+crt-static`, Android arm64 APK) with `forge-app`'s shared mini-frontend in-game pause
    menu (16 languages with OS locale detection, DPI-aware landscape/portrait layout, savestate
    slot cards with thumbnails, and mouse/keyboard/gamepad/touch navigation).
  - Portable `forge-state` `DCEM` v6 savestates across 10 slots shared across standalone,
    [emuforge frontend](https://emuforge.org/frontend/), [emuserver](https://emuforge.org/server/),
    and [wasmemu](https://emuforge.org/web/).
  - `forge-c` shared library (`dcemu-core`) downloaded on demand by the `emuforge` frontend and
    `emuserver` (with Linux DMA-BUF zero-copy server streaming and cross-device save sync).
  - WebAssembly browser core (`dcemu-wasm` with zero host imports, `forge`'s `emuforge-worker.mjs`
    and `wasmemu-ui.wasm` overlay, HTTP Range disc streaming, persistent Port A/B VMU cards, and
    WebGPU/WebGL2 `"PVR2"` hardware rendering including `1x..=8x` scale, FXAA, AF, OIT, and crisp
    VMU LCD overlay compositing), published to `wasmemu.emuforge.org`'s `stable` and `nightly`
    channels.
  - Dual-export libretro core (`dcemu-libretro` with `dcemu_libretro.info`), developer CLI
    (`dcemu-dev`), WASM visual compare lab (`dcemu-wasm-compare`), and unattended lab (`dcemu-lab`).

## Optional extras (zero-cost when Off)

All four extras live in `extras/`, depend only on `dc-bus`, are never imported by `crates/`,
default to `Off` at runtime, and impose zero measurable overhead while disabled:

| Extra | Crate | Cargo feature | Setting (`name`) | Choices |
|---|---|---|---|---|
| Widescreen (`16:9` / `21:9`) | `extras/dc-widescreen` | `widescreen` | `widescreen` | `Off`, `16:9`, `21:9` |
| VMU LCD overlay (48x32) | `extras/dc-vmu-overlay` | `vmu_overlay` | `vmu_overlay` | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` |
| Runtime texture upscaling (EPX) | `extras/dc-texupscale` | `texupscale` | `tex_upscale` | `Off`, `2x`, `4x` |
| HD texture packs (PNG/BMP/RGBA, native) | `extras/dc-hdpacks` | `hdpacks` | `hd_textures` | `Off`, `On` |

## Planned features

See [Roadmap](../ROADMAP.md) for upcoming milestones, including:

- **Full PowerVR2 two-volume modifier volumes, bump mapping, and trilinear mipmaps.**
- **AICA filter and DSP microcode edge-case refinement.**
