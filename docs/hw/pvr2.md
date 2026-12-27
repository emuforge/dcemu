# PowerVR2 (CLX2 / HOLLY) Graphics Core

`dc-pvr` implements the Sega Dreamcast PowerVR2 CLX2 graphics core, Tile Accelerator (TA), dual-path
8 MiB Video RAM, Sync Pulse Generator (SPG), texture decoder, and exact 1x software reference TBDR
renderer.

All code in `dc-pvr` is written from scratch under MPL-2.0 using public non-GPL hardware
documentation (Marcus Comstedt's *Dreamcast Programming*, KallistiOS Modified BSD register facts,
`dreamcast.wiki`, and public TBDR patents).

## Architecture and Render Pipeline

PowerVR2 is a 100 MHz Tile-Based Deferred Renderer (TBDR) operating on 32x32 pixel tiles:

1. **Tile Accelerator (TA) Submission (`0x1000_0000`):**
   - Software writes `TA_LIST_INIT` (`0x005F_8144`, bit 31 = 1) to start a new frame (or
     `TA_LIST_CONT` at `0x005F_8160` to append additional lists).
   - 32-byte bursts (from SH-4 Store Queues, CH2 DMA, or Sort-DMA) stream into `TaParser`, which
     reassembles 64-byte packets and builds a backend-agnostic `PvrScene` across all 5 lists:
     - List 0: Opaque (`ISTNRM` bit 7 on End-of-List)
     - List 1: Opaque Modifier Volume (`ISTNRM` bit 8)
     - List 2: Translucent (`ISTNRM` bit 9)
     - List 3: Translucent Modifier Volume (`ISTNRM` bit 10)
     - List 4: Punch-Through (`ISTNRM` bit 21)
2. **Rendering (`STARTRENDER`, `0x005F_8014`):**
   - `Pvr` snapshots core registers, the 128-entry Fog Table, and the `ISP_BACKGND_T` background
     plane from 64-bit VRAM into `PvrScene`.
   - `SoftwarePvrBackend` (or `dc-pvr-vk`) renders all 5 passes:
     1. Background plane (`ISP_BACKGND_T` / `ISP_BACKGND_D`, or `VO_BORDER_COL` fallback)
     2. Opaque pass (1/W depth buffer, larger = closer, all 8 ISP compare modes, culling, user tile clip)
     3. Punch-Through pass (`PT_ALPHA_REF` alpha test)
     4. Opaque Modifier Volume pass (cheap shadow via `FPU_SHAD_SCALE` or two-volume shading)
     5. Translucent pass (per-pixel OIT autosort or pre-sorted order, all 8x8 blend factors,
        primary/secondary accumulation buffers, and Translucent Modifier Volumes)
   - Rendered pixels pack back into 32-bit VRAM at `FB_W_SOF1` (and `FB_W_SOF2` when interlaced)
     per `FB_W_CTRL` and `FB_W_LINESTRIDE`, enabling render-to-texture and CPU framebuffer readback.
   - Completion raises `ISTNRM` bits 0, 1, and 2 (`END_OF_RENDER_VIDEO` / `ISP` / `TSP`).
3. **Display Scanout and SPG:**
   - `scanout_display_rgba` reads directly from 32-bit VRAM at `FB_R_SOF1`/`FB_R_SOF2` per
     `FB_R_CTRL`, `FB_R_SIZE`, `VO_CONTROL`, and `VO_BORDER_COL`. Direct 2D CPU writes to
     `0x0500_0000` display accurately even when `STARTRENDER` is never called.
   - `Pvr::step_to` advances SPG scanlines on the SH-4 200 MHz master clock and emits `VBLANK_IN`
     (`ISTNRM` bit 3), `VBLANK_OUT` (`ISTNRM` bit 4), and `HBLANK_IN` (`ISTNRM` bit 5).

## Dual-Path 8 MiB VRAM

Dreamcast VRAM consists of two 4 MiB 32-bit SDRAM banks:

- **32-bit linear view (`0x0500_0000..=0x057F_FFFF`):** Bank 0 (`0..4 MiB`) followed by Bank 1
  (`4..8 MiB`). Used by `FB_R_SOF1/2`, `FB_W_SOF1/2`, and Area 4 TA Texture Path when `LMMODE = 1`.
- **64-bit interleaved view (`0x0400_0000..=0x047F_FFFF`):** Alternates 32-bit words across Bank 0
  and Bank 1. Used by `TCW` textures, `PARAM_BASE` / `ISP_BACKGND_T`, `TA_YUV_TEX_BASE`, and Area 4
  TA Texture Path when `LMMODE = 0`.

`dc-pvr` stores the 8 MiB backing array in canonical 32-bit linear order and translates 64-bit path
offsets via:

```text
off32 = ((off64 & 0x007F_FFF8) >> 1) | ((off64 & 0x0000_0004) << 20) | (off64 & 0x3)
off64 = ((off32 & 0x003F_FFFC) << 1) | ((off32 & 0x0040_0000) >> 20) | (off32 & 0x3)
```

A 4 KiB page-level `VramDirtyTracker` (2048 pages across 8 MiB) plus a palette generation counter
invalidates cached decoded textures automatically on CPU, DMA, YUV, or `STARTRENDER` writes.

## Register Map (`0x005F_8000..=0x005F_9FFF`)

- `0x005F_8000..=0x005F_81FF`: Core ISP/TSP, framebuffer, fog, SPG, scaler, palette control, TA list
  control, and YUV converter registers (`ID = 0x17FD_11DB`, `REVISION = 0x0000_0011`).
- `0x005F_8200..=0x005F_83FF`: 128-entry logarithmic Fog Table (each 32-bit word packs `[15:8]`
  upper bound and `[7:0]` lower bound; index 0 is farthest at `inv_w * fog_density <= 1.0`, index
  127 is nearest at `inv_w * fog_density >= 256.0`).
- `0x005F_9000..=0x005F_9FFF`: 1024-entry 32-bit Palette RAM formatted per `PAL_RAM_CTRL`
  (`ARGB1555`, `RGB565`, `ARGB4444`, or `ARGB8888`).

## Tile Accelerator Packets

`ta.rs` decodes all TA control, global, and vertex formats:

- Control packets: End of List (`ParaType=0`), User Tile Clip (`ParaType=1`), Object List Set
  (`ParaType=2`).
- Global packets: Polygon / Modifier Volume (`ParaType=4`, both 32-byte and 64-byte Intensity Mode 1
  Offset / Two-Volume layouts) and Sprite (`ParaType=5`).
- Vertex packets (`ParaType=7`): all Vertex Types 0 through 16 (32-byte and 64-byte, packed ARGB,
  floating-point ARGB, Intensity Mode 1 and 2, 32-bit and 16-bit floating-point UV, two-volume
  attributes, 4-corner sprites with computed `D` depth and UV, modifier volume triangles, and
  triangle strip continuation with `EndOfStrip`).

## Texture Formats and YUV Converter

`texture.rs` decodes all PowerVR2 texture layouts into cached RGBA8888 surfaces:

- Formats: `ARGB1555`, `RGB565`, `ARGB4444`, `YUV422` (ITU-R BT.601), `BumpMap`, `Pal4` (6-bit
  sub-palette select), and `Pal8` (2-bit bank select).
- Layouts: square and rectangular Morton twiddling (`Y` in even bits, `X` in odd bits), non-twiddled
  scanline with `TEXT_CONTROL` stride (`stride * 32` px), Vector Quantized (`VQ`, 2048-byte
  256-entry 2x2 codebook), and smallest-first mipmap pyramids (`1x1..1024x1024` for 16-bit, 8bpp,
  4bpp, and VQ).
- `yuv.rs` implements the hardware YUV420 (384B/MB) and YUV422 (512B/MB) macroblock converter on
  `0x1080_0000`, writing interleaved `[U, Y0, V, Y1]` words into 64-bit VRAM and raising
  `END_OF_TRANSFER_YUV` (`ISTNRM` bit 6).

## Shared Interface for `dc-pvr-vk`

`dc-pvr` publicly exports `PvrScene`, `SceneVertex`, `SceneDrawGroup`, `PolygonParams`,
`ModifierVolumeDraw`, `BackgroundPlane`, `PvrRegs`, `TaParser`, `TextureCache`, `DecodedTexture`,
`decode_texture`, and `VramDirtyTracker` so `dc-pvr-vk` can consume identical TA geometry, fog
state, and texture decoding without duplicating hardware parsing logic.

## Savestates

`Pvr` serializes under the `PVR2` `forge-state` section (version 2), capturing 8 MiB VRAM, 1024
palette entries, 128 core registers, 128 fog table entries, SPG scanline/field/cycle counters,
`TaParser` state, and `YuvConverter` state, and invalidating decoded texture caches upon restore.
