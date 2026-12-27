# Features

`dcemu` implements emuforge's Base feature set in its core and ships four owner-approved optional
extras behind default-on Cargo features of `apps/dcemu` (and `apps/dcemu-libretro`).

## Base features

- **No proprietary BIOS required:** built-in MPL-2.0 HLE BIOS (`dc-bios`) handles IP.BIN parsing,
  `1ST_READ.BIN` descrambling, FlashROM partition setup, syscall vectors, and bitmap font access.
- **Media formats:** `.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`, `.elf`, and `.bin`.
- **3D rendering:** selectable `Automatic`, `Vulkan` (`dc-pvr-vk` with per-pixel OIT, `1x..=8x`
  internal resolution, FXAA, `2x..=16x` anisotropic filtering, and zero-copy DMA-BUF presentation),
  or `Software` (exact 1x reference TBDR renderer in `dc-pvr`).
- **Video options:** selectable cable type (`VGA (480p)`, `RGB`, `Composite`), broadcast standard
  (`Auto`, `NTSC`, `PAL`, `PAL60`), texture filtering (`Native`, `Bilinear`, `Nearest`), and
  deinterlacing (`Bob`, `Blend`, `Weave`).
- **Controllers and saves:** standard Dreamcast controller mapping on ports A through D, analog
  thumbstick and L/R triggers, Puru Puru rumble motors, and 128 KiB VMU flash images persisted
  outside savestates so loading a savestate never overwrites player saves.
- **CPU and drive:** selectable `Automatic`, `JIT`, or `Interpreter` SH-4 execution, and `Console`
  or `Fast` GD-ROM speed.
- **Versioned savestates:** `forge-state` sectioned states across 10 slots.

## Optional extras (zero-cost when Off)

All four extras live in `extras/`, are never imported by `crates/`, default to `Off` at runtime,
and impose zero measurable overhead while disabled:

| Extra | Crate | Cargo feature | Setting |
|---|---|---|---|
| Widescreen (16:9) | `extras/dc-widescreen` | `widescreen` | `Off`, `16:9` |
| VMU LCD overlay (48x32) | `extras/dc-vmu-overlay` | `vmu_overlay` | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` |
| Runtime texture upscaling | `extras/dc-texupscale` | `texupscale` | `Off`, `2x`, `4x` |
| HD texture packs | `extras/dc-hdpacks` | `hdpacks` | `Off`, `On` |
