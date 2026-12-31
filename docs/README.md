# dcemu

`dcemu` is a from-scratch, MPL-2.0 Sega Dreamcast emulator written in Rust with its own built-in
HLE BIOS and JIS X 0208 ROMFONT, part of [emuforge](https://emuforge.org). No other emulator's code
is in it, and no Sega Dreamcast BIOS or FlashROM dump is required to play games.

These pages are built from the `docs/` folder of
[the repository](https://github.com/emuforge/dcemu) at `main`. Per-game test results live in the
[compatibility database](https://emuforge.org/emulators/dcemu/compatibility/), never in these pages.

## Ways to run dcemu

- **Standalone app (`dcemu`):** Desktop and mobile packages using `forge-app`'s shared
  mini-frontend in-game pause menu (16 languages with OS locale detection, DPI-aware
  landscape/portrait layouts, savestate slot cards with thumbnails, and mouse, keyboard, gamepad,
  and touch navigation).
- **[emuforge frontend](https://emuforge.org/frontend/):** Multi-system desktop and mobile app
  downloading SHA-256-verified `forge-c` cores on demand and sharing saves and savestates with
  standalone builds.
- **[emuserver](https://emuforge.org/server/):** Self-hosted library server offering browser play,
  DMA-BUF zero-copy server streaming, on-demand disc streaming, paired `emuforge` app native
  playback, and cross-device save and savestate sync.
- **[wasmemu](https://emuforge.org/web/):** Browser play powered by `apps/dcemu-wasm` with
  WebGPU/WebGL2 PowerVR2 rendering (`dcemu-gpu.mjs`), `forge`'s shared `emuforge-worker.mjs`
  runtime and `wasmemu-ui.wasm` overlay, HTTP Range disc streaming, and automatic publishing to
  `wasmemu.emuforge.org`'s `stable` and `nightly` channels.
- **libretro:** Dual-export `dcemu_libretro` shared library (`retro_*` + `emuforge_*`) for libretro
  front ends.

## Documentation index

- **Using and building:** [Using dcemu](using.md), [Status](status.md), [Features](features.md),
  [Development](development.md), [Releasing](releasing.md), [Releases](releases.md).
- **Design:** [Architecture](architecture.md), [Performance](performance.md),
  [Savestates](savestates.md), [How it was made](how-it-was-made.md).
- **Hardware and formats:** [The hardware](hw/README.md), covering the
  [Hitachi SH-4 CPU](hw/sh4.md), [HOLLY ASIC and FlashROM](hw/holly.md),
  [PowerVR2 CLX2](hw/pvr2.md), [Yamaha AICA and ARM7DI](hw/aica.md),
  [Maple Bus and Peripherals](hw/maple.md), [GD-ROM Drive and Formats](hw/gdrom.md), and the
  [Built-In HLE BIOS](hw/bios.md).

## License and attribution

`dcemu` is licensed under the Mozilla Public License 2.0 ([COPYING](../COPYING)). See
[Attribution](../ATTRIBUTION.md) for all public hardware manuals, standards, caveats, and reused
`forge` crates. No game or proprietary console ROM data is included.
