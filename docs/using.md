# Using dcemu

## Running a game

Start `dcemu` with a Sega Dreamcast disc image (Redump `.cue`, `.gdi`, `.cdi`, `.chd`, `.iso`,
`.zip`, `.m3u`) or standalone SH-4 executable (`.elf`, `.bin`):

```sh
dcemu game.gdi
```

Starting `dcemu` with no arguments opens the system file picker (or the Android SAF / iOS document
picker on mobile). Discs stream on demand through `forge-disc` without unpacking archives or
loading whole discs into memory. Multi-disc games (opened via `.m3u` or swapped manually) can swap
discs live from the in-game menu, simulating a 2-second lid-open transition.

**No Sega Dreamcast BIOS or FlashROM dump is required.** `dcemu` includes its own built-in MPL-2.0
HLE BIOS (`dc-bios`) and JIS X 0208 ROMFONT, so your own game file is all it needs.

### Standalone pause menu (`forge-app`)

Press `F1`, `Escape`, or the gamepad Guide button (or tap the menu button on touch screens) to
open `forge-app`'s shared mini-frontend in-game pause menu:

- Translated across **16 languages** with automatic OS locale detection.
- **DPI-aware landscape and portrait layouts** that adapt cleanly from desktop monitors to phones
  and tablets.
- **Savestate slot cards with live thumbnails** across 10 per-game slots, plus quick save/load,
  disc swap, settings, and control remapping.
- Full **mouse, keyboard, gamepad, and touch** navigation.

### Command-line options

Standard `forge-app` flags are supported:

| Option | Effect |
|---|---|
| `--data-dir DIR` | Override the data folder (VMU cards, states, screenshots, settings, HD packs) |
| `--fullscreen` | Start in fullscreen and save the setting |
| `--volume N` | Set output volume (`0` to `100`) for this run |
| `--state N\|FILE` | Start directly from savestate slot `0`..`9` or a `.state` file |
| `--log LEVEL` | Log verbosity: `off`, `error`, `warn`, `info` (default), `debug`, `trace` |
| `--frames N` | Exit after `N` frames (for automated runs) |
| `--screenshot-at N` | Save a screenshot at frame `N` |
| `--screenshot-dir DIR` | Directory for screenshots |
| `--control[=PATH]` | Open a local control socket alongside the window |
| `--core` | Run headless-menu mode driven by JSON over stdin/stdout for a front end |
| `--install-desktop` | Install the Linux desktop entry and icon in `~/.local/share` |
| `--install-libretro DIR` | Copy the companion libretro core library and `.info` file into `DIR` |
| `--version`, `--help` | Print build version/commit or command-line help |

## Default controls

| Dreamcast control | Standard gamepad | Default keyboard |
|---|---|---|
| D-Pad | D-Pad | Arrow keys |
| Analog Stick | Left stick | W / A / S / D |
| A / B / X / Y | South / East / West / North | Z / X / C / V |
| L / R analog triggers | L2 / R2 | Q / E |
| Start | Start | Enter |

Standard hotkeys:

- `F1` / `Escape` / `Guide`: open or close the pause menu
- `F2` / `F4`: save and load the current savestate slot
- `F6` / `F7`: cycle savestate slots (0 through 9)
- `F9`: reset the console
- `F11` / `Alt+Enter`: toggle fullscreen
- `F12`: save a screenshot

### Light Gun, Keyboard, and Mouse peripherals

Port A and Port B can be switched live in the Controls / Settings menu (`Port A device` /
`Port B device`):

- **Light Gun:** Aim with the desktop mouse cursor or tap directly on the picture on mobile touch
  screens. Left-click / tap pulls the trigger (button `A`) at the aimed screen coordinates (latched
  into PowerVR2 `SPG_TRIGGER_POS`); right-click or the touch `RELOAD` button fires off-screen to
  reload.
- **Keyboard:** Forwards 82 host keyboard keys (6-key rollover USB HID scancodes plus Ctrl/Shift/
  Alt modifiers) directly to the Maple Keyboard peripheral while keeping `F1` and `Escape` reserved
  for the emulator menu.
- **Mouse:** Forwards relative mouse motion deltas and left/right button clicks directly to the
  Maple Mouse peripheral.

## Settings

All core settings are presented in one flat list (in menu order):

| Setting | Key | Choices | Default | Applies |
|---|---|---|---|---|
| Renderer | `gpu` | `Automatic`, `Vulkan`, `Software` | `Automatic` | On reset |
| Internal resolution | `render_scale` | `1x`, `2x`, `3x`, `4x`, `6x`, `8x` | `1x` | Live |
| FXAA anti-aliasing | `fxaa` | `Off`, `On` | `Off` | Live |
| Anisotropic filtering | `anisotropy` | `Off`, `2x`, `4x`, `8x`, `16x` | `Off` | Live |
| Texture filtering | `texture_filter` | `Native`, `Bilinear`, `Nearest` | `Native` | Live |
| Deinterlacing | `deinterlace` | `Bob`, `Blend`, `Weave` | `Bob` | Live |
| Video cable | `cable` | `Auto`, `VGA (480p)`, `RGB`, `Composite` | `Auto` | On reset |
| Broadcast | `broadcast` | `Auto`, `NTSC`, `PAL`, `PAL60` | `Auto` | On reset |
| Region | `region` | `Auto`, `Japan`, `USA`, `Europe` | `Auto` | On reset |
| Language | `language` | `Japanese`, `English`, `German`, `French`, `Spanish`, `Italian` | `English` | On reset |
| Disc speed | `disc_speed` | `Console`, `Fast` | `Console` | Live |
| CPU | `cpu` | `Automatic`, `JIT`, `Interpreter` | `Automatic` | On reset |
| Port A VMU | `port_a_vmu` | `Off`, `On` | `On` | On reset |
| Port B VMU | `port_b_vmu` | `Off`, `On` | `Off` | On reset |
| Port A device | `port_a_device` | `Controller`, `Light Gun`, `Keyboard`, `Mouse` | `Controller` | Live |
| Port B device | `port_b_device` | `Controller`, `Light Gun`, `Keyboard`, `Mouse` | `Controller` | Live |
| Widescreen (16:9) | `widescreen` | `Off`, `16:9`, `21:9` | `Off` | Live |
| VMU LCD overlay | `vmu_overlay` | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` | `Off` | Live |
| Texture upscaling | `tex_upscale` | `Off`, `2x`, `4x` | `Off` | Live |
| HD texture packs | `hd_textures` | `Off`, `On` | `Off` | Live |

`Automatic` selects Vulkan when a compatible Vulkan 1.1 device is present (falling back to the 1x
software renderer otherwise) and selects the native `forge-sh4-jit` dynamic recompiler on both
`x86_64` and `aarch64` hosts (falling back to the interpreter on other architectures).
`Video cable = Auto` selects Composite for PAL or non-VGA discs and VGA (480p) otherwise.

## VMU persistent saves and data directory

`dcemu` stores per-player files inside its data directory (override with `--data-dir`):

- **VMU flash cards:** 128 KiB Visual Memory Unit flash images are stored as persistent card files
  managed separately from savestates. Loading a savestate never overwrites your VMU saves
  (Commandment 6).
- **Savestates:** Stored per game ID across 10 numbered slots (`slot0.state`..`slot9.state` with
  thumbnail previews).
- **HD texture packs:** Placed under `<data-dir>/hdpacks/<game_id>/` (see below).

## Optional extras

All four optional extras are built in by default, start `Off` with zero runtime overhead, and can
be toggled live from the settings menu:

- **Widescreen (`widescreen`):** Expands 3D horizontal projection to `16:9` or `21:9` while
  keeping near-plane 2D HUD layers centered.
- **VMU LCD overlay (`vmu_overlay`):** Renders the active Port A through D 48x32 VMU LCD screen in
  any corner of the picture.
- **Texture upscaling (`tex_upscale`):** Runs pure-Rust edge-directed EPX/Scale2x (`2x` or `4x`)
  on decoded textures up to 512x512.
- **HD texture packs (`hd_textures`, native builds):** Loads player-supplied replacement textures
  from `<data-dir>/hdpacks/<game_id>/` keyed by 64-bit FNV-1a RGBA content hash:
  - `<hash16>.png` (standard RGBA/RGB/indexed PNG)
  - `<hash16>.bmp` (uncompressed 24-bit or 32-bit BMP)
  - `<hash16>.rgba` (`"DCHD"` 4-byte magic + little-endian `u32` width + `u32` height + raw RGBA8888)
  - Replacement textures up to 4096x4096 are accepted and cached in a 64 MiB LRU cache. No
    executable code is ever loaded from texture packs.

## The emuforge ecosystem

Beyond the standalone `dcemu` app, `dcemu` integrates across the full emuforge ecosystem using the
same core, VMU flash format, and portable `DCEM` savestates:

- **[emuforge frontend](https://emuforge.org/frontend/):** Multi-system desktop and mobile app
  that downloads SHA-256-verified `forge-c` `dcemu` cores on demand from the emuforge hub and
  shares VMU saves and savestates seamlessly with standalone `dcemu` builds.
- **[emuserver](https://emuforge.org/server/):** Self-hosted game library server supporting browser
  play, Linux DMA-BUF zero-copy server-side streaming (encoding straight from `dc-pvr-vk` without
  CPU readback), on-demand disc streaming over HTTP Range, native playback in a paired `emuforge`
  app, and cross-device VMU save and savestate sync.
- **[wasmemu](https://emuforge.org/web/):** Play Dreamcast games directly in a desktop or mobile
  browser at `wasmemu.emuforge.org` (updated automatically on both `stable` and `nightly` channels).
  `apps/dcemu-wasm` runs `dcemu.wasm` inside `forge`'s shared `emuforge-worker.mjs` Web Worker with
  the `wasmemu-ui.wasm` overlay, streams disc images on demand via HTTP Range or local `openFiles()`,
  and renders PowerVR2 scenes on the GPU through `dcemu-gpu.mjs` (WebGPU primary with per-pixel
  OIT, `depth32float-stencil8`, hardware stencil modifier volumes, `1x..=8x` scale, FXAA, AF, and
  crisp VMU LCD overlay; WebGL2 fallback with `EXT_clip_control` `[0, 1]` depth precision,
  painter-sorted translucency, and VMU LCD overlay).

## Platform notes

- **Linux (`x86_64` and `aarch64`, glibc and musl):** Published as `.AppImage` and `.tar.gz`
  standalone packages, `dcemu-lab` tarballs, and libretro/`forge-c` zips. Uses native Vulkan with
  DMA-BUF / external-memory zero-copy presentation and native SH-4 + ARMv3 JITs.
- **macOS (`arm64` Apple Silicon, macOS 12+):** Unpack `dcemu.app` from `dcemu-arm64-macos.zip`.
  Bundles `libMoltenVK.dylib`, native AArch64+NEON SH-4 + 1:1 ARMv3 JITs (`MAP_JIT`), and
  zero-copy GPU pictures (`IOSurface`).
- **iOS (`arm64`):** Published as an unsigned/ad-hoc `.ipa` with bundled `MoltenVK.framework` for
  sideloading, plus `dcemu_core.framework` (`forge-c`) for multi-system front ends.
- **Windows (`x86_64` MSVC):** Portable `.zip` with static-CRT (`+crt-static`) `dcemu.exe`,
  companion libretro DLL, native Win64 SH-4 + ARMv3 JITs, and Vulkan.
- **Android (`arm64-v8a`):** Signed NativeActivity `.apk` with Dreamcast touch controls (plus
  Light Gun touch overlay), SAF disc streaming, native AArch64+NEON SH-4 + 1:1 ARMv3 JITs, and
  zero-copy `AHardwareBuffer` Vulkan presentation.
- **WebAssembly (`wasm32`):** Zero-import browser bundle (`dcemu.wasm`, `dcemu.json`,
  `emuforge-wasm.mjs`, `emuforge-gpu.mjs`, `emuforge-worker.mjs`, `dcemu-gpu.mjs`) with WebGPU /
  WebGL2 PVR2 rendering, portable `DCEM` savestates, and persistent Port A/B VMU flash cards.

## libretro and `forge-c`

- **`dcemu-core`:** Shared library exporting the `forge-c` C API (`emuforge_*`) with embedded
  Dreamcast controller SVG, layout TOML, icon PNG, and canonical `emuforge_identify`.
- **`dcemu-libretro`:** Dual-export shared library exporting both `retro_*` (with companion
  `packaging/libretro/dcemu_libretro.info`) and `emuforge_*`.

To install the companion libretro library and `.info` file from a desktop package into RetroArch:

```sh
dcemu --install-libretro ~/.config/retroarch/cores
```
