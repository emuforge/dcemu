# Features

`dcemu` implements emuforge's Base feature set in its core and ships four owner-approved optional
extras behind default-on Cargo features of `apps/dcemu` (and `apps/dcemu-libretro`).

## Base features

- **No proprietary BIOS required:** built-in MPL-2.0 HLE BIOS (`dc-bios`) handles `IP.BIN` parsing,
  `1ST_READ.BIN` / `0.BIN` / `0WINCEOS.BIN` direct boot, MIL-CD descrambling, FlashROM partition
  and `0x0005` `SYSCONFIG` initialization, syscall vectors (`0x8C00_00B0..=0x8C00_00E0`) with MMU
  virtual-address translation and streaming GDC transfers, and a clean-room 12x24 bitmap font.
- **Media formats:** Redump `.cue`, `.gdi`, `.cdi`, `.chd` (CD and `CHGD`/`CHGT` GD-ROM), `.iso`,
  `.zip`, and standalone SH-4 executables (`.elf`, `.bin`).
- **3D and 2D rendering:** selectable `Automatic`, `Vulkan` (`dc-pvr-vk` Vulkan 1.1 hardware
  renderer with per-pixel OIT translucency sorting, `1x..=8x` internal resolution, FXAA,
  `2x..=16x` anisotropic filtering, and zero-copy DMA-BUF / external-memory presentation for both
  3D renders and 2D VRAM scanout), or `Software` (exact 1x reference TBDR renderer in `dc-pvr`).
- **Video options:** selectable cable type (`VGA (480p)`, `RGB`, `Composite`), broadcast standard
  (`Auto`, `NTSC`, `PAL`, `PAL60`), region (`Auto`, `Japan`, `USA`, `Europe`), system language
  (`Japanese`, `English`, `German`, `French`, `Spanish`, `Italian`), texture filtering (`Native`,
  `Bilinear`, `Nearest`), and deinterlacing (`Bob`, `Blend`, `Weave`).
- **CPU and drive:** selectable `Automatic`, `JIT` (pure-Rust `x86_64` SSE2 `forge-sh4-jit`), or
  `Interpreter` (`forge-sh4`) SH-4 execution, and `Console` or `Fast` GD-ROM speed.
- **Audio:** Yamaha AICA 64-channel 16-bit/8-bit PCM and 4-bit ADPCM synthesizer, ADSR envelope
  generator, LFO, 128-step DSP, `forge-arm7tdmi` ARM7DI sound CPU, and CD-DA mixing at 44.1 kHz.
- **Controllers and persistent VMU saves:** 4-port standard Dreamcast controllers with analog
  thumbstick and L/R triggers, Puru Puru rumble pack support, and 128 KiB VMU flash images
  persisted outside savestates so loading a savestate never overwrites player saves.
- **Versioned savestates and front ends:** `forge-state` sectioned states across 10 slots,
  standalone app (`dcemu`), `forge-c` v0.2/v0.5 shared library (`dcemu-core`), dual-export libretro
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

- **Dreamcast Maple Light Gun mouse and touch input:** desktop mouse and mobile touch pointer
  aiming, trigger, and offscreen reload wired into `dc-maple`'s light gun peripheral (following
  `cabemu`'s pointer aiming/trigger/offscreen reload pattern for desktop and mobile front ends).
- **Dreamcast Maple Keyboard and Mouse host passthrough:** host keyboard and mouse capture in
  `apps/dcemu` connected to `dc-maple`'s existing Maple Keyboard and Maple Mouse protocol (for
  titles such as *The Typing of the Dead*, *Quake III Arena*, and *Phantasy Star Online*).
- **AArch64 SH-4 JIT backend** in `forge-sh4-jit` for Apple Silicon and Android hosts.
- **Full PowerVR2 two-volume modifier volumes, bump mapping, and trilinear mipmaps.**
