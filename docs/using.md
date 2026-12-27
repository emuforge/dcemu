# Using dcemu

## Running a game

Start `dcemu` with a Sega Dreamcast disc image (Redump `.cue`, `.gdi`, `.cdi`, `.chd`, `.iso`,
`.zip`) or standalone SH-4 executable (`.elf`, `.bin`):

```
dcemu game.gdi
```

Starting `dcemu` with no arguments opens the built-in file picker.

**No Sega Dreamcast BIOS or FlashROM dump is required.** `dcemu` includes its own built-in MPL-2.0
HLE BIOS (`dc-bios`), so your own game file is all it needs.

Standard `forge-app` flags (`--fullscreen`, `--state`, `--data-dir`, `--log`, `--frames`,
`--screenshot-at`, `--screenshot-dir`, `--control`, `--core`, `--version`, `--help`) are supported.

## Default controls

| Dreamcast control | Standard gamepad | Default keyboard |
|---|---|---|
| D-Pad | D-Pad | Arrow keys |
| Analog Stick | Left stick | W / A / S / D |
| A / B / X / Y | South / East / West / North | Z / X / C / V |
| L / R analog triggers | L2 / R2 | Q / E |
| Start | Start | Enter |

Standard hotkeys:

- `F1` / `Escape` / `Guide`: open or close the menu
- `F2` / `F4`: save and load the current savestate slot
- `F6` / `F7`: cycle savestate slots (0 through 9)
- `F9`: reset the console
- `F11` / `Alt+Enter`: toggle fullscreen
- `F12`: save a screenshot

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
| Video cable | `cable` | `VGA (480p)`, `RGB`, `Composite` | `VGA (480p)` | On reset |
| Broadcast | `broadcast` | `Auto`, `NTSC`, `PAL`, `PAL60` | `Auto` | On reset |
| Region | `region` | `Auto`, `Japan`, `USA`, `Europe` | `Auto` | On reset |
| Language | `language` | `Japanese`, `English`, `German`, `French`, `Spanish`, `Italian` | `English` | On reset |
| Disc speed | `disc_speed` | `Console`, `Fast` | `Console` | Live |
| CPU | `cpu` | `Automatic`, `JIT`, `Interpreter` | `Automatic` | On reset |
| Port A VMU | `port_a_vmu` | `Off`, `On` | `On` | On reset |
| Port B VMU | `port_b_vmu` | `Off`, `On` | `Off` | On reset |
| Widescreen (16:9) | `widescreen` | `Off`, `16:9`, `21:9` | `Off` | Live |
| VMU LCD overlay | `vmu_overlay` | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` | `Off` | Live |
| Texture upscaling | `tex_upscale` | `Off`, `2x`, `4x` | `Off` | Live |
| HD texture packs | `hd_textures` | `Off`, `On` | `Off` | Live |

`Automatic` selects Vulkan when a compatible Vulkan 1.1 device is present (falling back to the 1x
software renderer otherwise) and selects the `x86_64` SH-4 JIT when running on `x86_64` (falling
back to the interpreter on other architectures).

## VMU persistent saves and data directory

`dcemu` stores per-player files inside its data directory (override with `--data-dir`):

- **VMU flash cards:** 128 KiB Visual Memory Unit flash images are stored as persistent card files
  managed separately from savestates. Loading a savestate never overwrites your VMU saves
  (Commandment 6).
- **Savestates:** Stored per game ID across 10 numbered slots.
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
- **HD texture packs (`hd_textures`):** Loads player-supplied replacement textures from
  `<data-dir>/hdpacks/<game_id>/` keyed by 64-bit FNV-1a RGBA content hash:
  - `<hash16>.png` (standard RGBA/RGB/indexed PNG)
  - `<hash16>.bmp` (uncompressed 24-bit or 32-bit BMP)
  - `<hash16>.rgba` (`"DCHD"` 4-byte magic + little-endian `u32` width + `u32` height + raw RGBA8888)
  - Replacement textures up to 4096x4096 are accepted and cached in a 64 MiB LRU cache. No
    executable code is ever loaded from texture packs.

## libretro and `forge-c`

- **`dcemu-core`:** Shared library exporting the `forge-c` v0.2/v0.5 C API (`emuforge_*`) with
  embedded Dreamcast controller SVG, layout TOML, icon PNG, and canonical `emuforge_identify`.
- **`dcemu-libretro`:** Dual-export shared library exporting both `retro_*` (with companion
  `packaging/libretro/dcemu_libretro.info`) and `emuforge_*`.
