# Features

`dcemu` implements emuforge's Base feature set in its core and ships four owner-approved optional
extras behind default-on Cargo features of `apps/dcemu` (and `apps/dcemu-libretro`).

## Base features

- **No proprietary BIOS required:** built-in MPL-2.0 HLE BIOS (`dc-bios`) handles `IP.BIN` parsing,
  `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, FlashROM partition
  and `0x0005` `SYSCONFIG` initialization, syscall vectors (`0x8C00_00B0..=0x8C00_00E0`) with MMU
  virtual-address translation and streaming GDC transfers, and a reproducible SIL OFL-1.1 12x24 +
  24x24 JIS X 0208 ROMFONT (`tools/gen_romfont.py`).
- **Streaming media formats & multi-disc swap:** Redump `.cue`, `.gdi`, `.cdi`, `.chd` (CD and
  both `CHGD` and Redump `CHT2` GD-ROM), `.iso`, `.zip`, `.m3u`, and standalone SH-4 executables
  (`.elf`, `.bin`), streamed via `forge-disc`'s `opened` / `open_with` APIs (supporting local
  paths, Android SAF grants, and `emuserver` virtual streams without loading whole discs into RAM)
  plus live 2-second lid-open multi-disc swapping.
- **3D and 2D rendering:** selectable `Automatic`, `Vulkan` (`dc-pvr-vk` Vulkan 1.1 hardware
  renderer with per-pixel OIT translucency sorting, `1x..=8x` internal resolution, FXAA,
  `2x..=16x` anisotropic filtering, 2-in-flight async frame submission, lazy VRAM writeback,
  Linux DMA-BUF / external-memory zero-copy presentation, pictures shown from where they are
  on Android and macOS (`forge-gpu-picture`), and Windows Vulkan), or
  `Software` (exact 1x reference TBDR renderer in `dc-pvr`).
- **Video options:** selectable cable type (`VGA (480p)`, `RGB`, `Composite`), broadcast standard
  (`Auto`, `NTSC`, `PAL`, `PAL60`), region (`Auto`, `Japan`, `USA`, `Europe`), system language
  (`Japanese`, `English`, `German`, `French`, `Spanish`, `Italian`), texture filtering (`Native`,
  `Bilinear`, `Nearest`), and deinterlacing (`Bob`, `Blend`, `Weave`).
- **CPU and drive:** selectable `Automatic`, `JIT` (pure-Rust `x86_64` SSE2 and `aarch64` NEON
  `forge-sh4-jit` with native MMU inline soft-TLB and idle spin-skip across Linux, Windows MSVC
  x64, macOS Apple Silicon, and Android ARM64), or `Interpreter` (`forge-sh4`) SH-4 execution,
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
- **Versioned savestates and front ends:** `forge-state` sectioned states across 10 slots
  (portable between native and WebAssembly builds), standalone app (`dcemu` on Linux, Windows
  MSVC `+crt-static`, macOS `.app`, Android APK), WebAssembly browser core (`dcemu-wasm` with
  zero host imports, streaming `openFiles()`, persistent Port A/B VMU cards, and WebGPU/WebGL2
  `"PVR2"` hardware rendering including `1x..=8x` scale, FXAA, AF, OIT, and crisp VMU LCD
  overlay compositing), `forge-c` v0.2/v0.5 shared library (`dcemu-core`), dual-export libretro
  core (`dcemu-libretro` with `dcemu_libretro.info`), developer CLI (`dcemu-dev`), and unattended
  lab (`dcemu-lab`).

## Optional extras (zero-cost when Off)

All four extras live in `extras/`, depend only on `dc-bus`, are never imported by `crates/`,
default to `Off` at runtime, and impose zero measurable overhead while disabled:

| Extra | Crate | Cargo feature | Setting (`name`) | Choices |
|---|---|---|---|---|
| Widescreen (`16:9` / `21:9`) | `extras/dc-widescreen` | `widescreen` | `widescreen` | `Off`, `16:9`, `21:9` |
| VMU LCD overlay (48x32) | `extras/dc-vmu-overlay` | `vmu_overlay` | `vmu_overlay` | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` |
| Runtime texture upscaling (EPX) | `extras/dc-texupscale` | `texupscale` | `tex_upscale` | `Off`, `2x`, `4x` |
| HD texture packs (PNG/BMP/RGBA) | `extras/dc-hdpacks` | `hdpacks` | `hd_textures` | `Off`, `On` |

## Planned features

See [Roadmap](../ROADMAP.md) for upcoming milestones, including:

- **Full PowerVR2 two-volume modifier volumes, bump mapping, and trilinear mipmaps.**
- **AICA filter and DSP microcode edge-case refinement.**
