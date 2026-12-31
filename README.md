<p align="center">
  <img src="assets/logo/dcemu-text.svg" alt="dcemu" width="420">
</p>

A Sega Dreamcast emulator in Rust, written from scratch as part of
[emuforge](https://emuforge.org).

`dcemu` is licensed under MPL-2.0 (`COPYING`) with its own built-in clean-room HLE BIOS (`dc-bios`)
and JIS X 0208 ROMFONT (no Sega Dreamcast BIOS or FlashROM dump required), shared `forge-sh4` /
`forge-sh4-jit` SH-4 CPU (`x86_64` SSE2 + `aarch64` NEON) and `forge-arm7tdmi` ARM7DI sound CPU
crates, PowerVR2 CLX2 Vulkan 1.1 OIT, WebGPU/WebGL2 (`dc-pvr-packet`), and 1x software reference
renderers, Yamaha AICA audio, Maple Bus peripherals (controllers, persistent 128 KiB VMU flash +
48x32 LCD, Puru Puru rumble, light gun, keyboard, mouse), GD-ROM streaming with live multi-disc
swap, and four default-built zero-cost optional extras.

## Where to play dcemu

- **Standalone app (`dcemu`):** Native packages for Linux (`x86_64` and `aarch64`, glibc and musl),
  macOS (`arm64` with bundled MoltenVK), iOS (`arm64` with bundled MoltenVK), Windows (`x86_64`),
  and Android (`arm64`), using `forge-app`'s shared mini-frontend in-game pause menu (16 languages
  with automatic OS locale detection, DPI-aware landscape and portrait layouts, savestate slot cards
  with thumbnails, and mouse, keyboard, gamepad, and touch navigation).
- **[emuforge frontend](https://emuforge.org/frontend/):** Multi-system desktop and mobile app that
  downloads SHA-256-verified `forge-c` cores on demand and shares saves and savestates with
  standalone builds.
- **[emuserver](https://emuforge.org/server/):** Self-hosted library server with browser play,
  DMA-BUF zero-copy server streaming, on-demand disc streaming, paired `emuforge` app native
  playback, and cross-device save and savestate sync.
- **[wasmemu](https://emuforge.org/web/):** Play directly in a desktop or mobile browser via
  `apps/dcemu-wasm` (`dcemu.wasm` + WebGPU/WebGL2 PVR2 renderer `dcemu-gpu.mjs`), `forge`'s shared
  `emuforge-worker.mjs` runtime and `wasmemu-ui.wasm` overlay, HTTP Range disc streaming, and
  automatic publishing to `wasmemu.emuforge.org`'s `stable` and `nightly` channels.
- **libretro:** Dual-export `dcemu_libretro` shared library (`retro_*` and `emuforge_*`) with
  companion `.info` metadata for libretro front ends.

[docs/status.md](docs/status.md) says what is implemented today and what is still in progress.

- **Documentation:** <https://emuforge.org/emulators/dcemu/docs/>
- **What games do on it:** <https://emuforge.org/emulators/dcemu/compatibility/>
- **To help,** with an agent or without, start from the
  [harness](https://github.com/emuforge/harness).

`dcemu` rests on public hardware documentation and external tests, which
[ATTRIBUTION.md](ATTRIBUTION.md) credits in full. You need your own games. None are here, and
please do not ask for any.

MPL-2.0 (`COPYING`).
