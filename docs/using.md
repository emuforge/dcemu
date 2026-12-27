# Using dcemu

## Running a game

Start `dcemu` directly with a Sega Dreamcast disc image (`.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`)
or standalone executable (`.elf`, `.bin`):

```
dcemu game.gdi
```

No Sega Dreamcast BIOS or FlashROM dump is required. Standard `forge-app` flags (`--fullscreen`,
`--state`, `--data-dir`, `--log`, `--frames`, `--screenshot-at`, `--screenshot-dir`, `--control`,
`--core`, `--version`, `--help`) are supported.

## Default controls

| Dreamcast control | Standard gamepad | Default keyboard |
|---|---|---|
| D-Pad | D-Pad | Arrow keys |
| Analog Stick | Left stick | W / A / S / D |
| A / B / X / Y | South / East / West / North | Z / X / C / V |
| L / R analog triggers | L2 / R2 | Q / E |
| Start | Start | Enter |

Standard hotkeys: `F1` / `Escape` / `Guide` opens the menu, `F2` / `F4` save and load states,
`F6` / `F7` cycle slots, `F9` resets, `F11` / `Alt+Enter` toggles fullscreen, and `F12` saves a
screenshot.

## Settings

All core settings are presented as one flat list:

| Setting | Choices | Default | Applies |
|---|---|---|---|
| Renderer (`gpu`) | `Automatic`, `Vulkan`, `Software` | `Automatic` | On reset |
| Internal resolution (`render_scale`) | `1x`, `2x`, `3x`, `4x`, `6x`, `8x` | `1x` | Live |
| FXAA anti-aliasing (`fxaa`) | `Off`, `On` | `Off` | Live |
| Anisotropic filtering (`anisotropy`) | `Off`, `2x`, `4x`, `8x`, `16x` | `Off` | Live |
| Texture filtering (`texture_filter`) | `Native`, `Bilinear`, `Nearest` | `Native` | Live |
| Deinterlacing (`deinterlace`) | `Bob`, `Blend`, `Weave` | `Bob` | Live |
| Video cable (`cable`) | `VGA (480p)`, `RGB`, `Composite` | `VGA (480p)` | On reset |
| Broadcast (`broadcast`) | `Auto`, `NTSC`, `PAL`, `PAL60` | `Auto` | On reset |
| Region (`region`) | `Auto`, `Japan`, `USA`, `Europe` | `Auto` | On reset |
| Language (`language`) | `Japanese`..`Italian` | `English` | On reset |
| Disc speed (`disc_speed`) | `Console`, `Fast` | `Console` | Live |
| CPU (`cpu`) | `Automatic`, `JIT`, `Interpreter` | `Automatic` | On reset |
| Port A / B VMU (`port_a_vmu`, `port_b_vmu`) | `Off`, `On` | Port A `On`, Port B `Off` | On reset |
| Widescreen (`widescreen`) | `Off`, `16:9` | `Off` | Live |
| VMU LCD overlay (`vmu_overlay`) | `Off`, `Top-Left`, `Top-Right`, `Bottom-Left`, `Bottom-Right` | `Off` | Live |
| Texture upscaling (`tex_upscale`) | `Off`, `2x`, `4x` | `Off` | Live |
| HD texture packs (`hd_textures`) | `Off`, `On` | `Off` | Live |

## libretro and `forge-c`

- `dcemu-core` exports the `forge-c` v0.2 C API (`emuforge_*`) with embedded Dreamcast controller
  SVG, layout TOML, icon PNG, and canonical `emuforge_identify`.
- `dcemu-libretro` exports both `retro_*` (via `forge-libretro`'s native `Pace::Own` ring adapter)
  and `emuforge_*`.
