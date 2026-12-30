# PowerVR2 (CLX2 / HOLLY) Graphics Core

PowerVR2 CLX2 is the Sega Dreamcast's `100 MHz` Tile-Based Deferred Renderer (TBDR), integrated
alongside the HOLLY system ASIC with 8 MiB of dual-path SDRAM. In `dcemu`, PowerVR2 is split into
two crates:

- **`dc-pvr`:** Register file, Sync Pulse Generator (SPG), dual-path 8 MiB VRAM with 4 KiB dirty
  tracking, Tile Accelerator (TA) packet parser, texture decoders, hardware YUV420/422 converter,
  and exact 1x software reference TBDR renderer.
- **`dc-pvr-vk`:** Vulkan 1.1 hardware renderer consuming `dc-pvr`'s `PvrScene`, `PvrRegs`,
  `TaParser`, and `TextureCache` directly (zero duplicated TA or texture parsing) with per-pixel
  Order-Independent Transparency (OIT), `1x..=8x` resolution scaling, FXAA, `1x..=16x`
  anisotropic filtering, 2-in-flight async frame submission, lazy VRAM writeback, MoltenVK on
  macOS, Android Vulkan support, and Unix DMA-BUF / external-memory zero-copy presentation.

## Step-by-step: From TA submission to display scanout

1. **List initialization and double-buffered TA scenes:** Software writes `TA_LIST_INIT`
   (`0x005F_8144`, bit 31 = 1) to begin a frame (or `TA_LIST_CONT` at `0x005F_8160` to append
   additional polygon lists). `TA_LIST_INIT`, `TA_LIST_CONT`, and `STARTRENDER` are write-only
   trigger strobes that always read back `0`. When double-buffered Kamui games switch
   `TA_ISP_BASE` or assert `SOFTRESET` bit 0 (TA reset) before `STARTRENDER`, completed scenes
   are stashed keyed by `TA_ISP_BASE` and looked up by `PARAM_BASE`; `SOFTRESET` bit 1
   (Core/ISP reset) resets only the rendering pipeline without discarding binned TA scenes.
2. **TA FIFO streaming (`0x1000_0000`):** 32-byte bursts (from SH-4 Store Queues `PREF @Rn`,
   Ch2 DMA, or Sort-DMA) enter `TaParser`. Ch2 DMA bursts triggered via `SB_C2DST = 1` execute
   immediately in strict FIFO order relative to Store Queue bursts, while `PVR_CH2_DMA_DONE`
   and any resulting TA End-of-List IRQs are delivered after `256 + min(byte_len / 2, 8192)` SH-4
   cycles (modeling the 100 MHz 32-bit HOLLY root bus and clamping CPU slices via
   `Bus::next_event_cycle`) so Kamui2 finishes post-`SB_C2DST` queue bookkeeping before IRL6
   preempts while queued CH2 chains finish well before later Store Queue TA writes. The first
   Global Parameter packet after `TA_LIST_INIT` or `EndOfList` latches the active list type
   (`0..=4`); 64-byte packets are reassembled across two consecutive 32-byte bursts. End-of-List
   (`ParaType = 0`) latches the corresponding `SB_ISTNRM` completion bit:
   - List 0: Opaque (`ISTNRM[7]`)
   - List 1: Opaque Modifier Volume (`ISTNRM[8]`)
   - List 2: Translucent (`ISTNRM[9]`)
   - List 3: Translucent Modifier Volume (`ISTNRM[10]`)
   - List 4: Punch-Through (`ISTNRM[21]`)
3. **Render trigger (`STARTRENDER`, `0x005F_8014`):** `Pvr` snapshots core registers, the
   128-entry Fog Table, and the `ISP_BACKGND_T` background vertex record from 32-bit linear VRAM
   (using `PARAM_BASE` + tag offset) into a backend-agnostic `PvrScene`. Render bounds are
   derived from `FB_X_CLIP` / `FB_Y_CLIP` clamped against `TA_GLOB_TILE_CLIP` and
   `FB_W_LINESTRIDE` so inclusive `640`/`480` clip writes cannot overflow adjacent VRAM textures.
   Non-finite vertex coordinates (`NaN`, `+/-inf`) are rejected prior to rasterization.
4. **Five-pass TBDR rasterization (`dc-pvr` or `dc-pvr-vk`):**
   1. Background plane (`ISP_BACKGND_T` / `ISP_BACKGND_D`, or `VO_BORDER_COL` fallback)
   2. Opaque pass (1/W depth buffer where larger = closer, all 8 ISP compare modes, culling,
      top-left edge fill rule, user tile clip)
   3. Punch-Through pass (`PT_ALPHA_REF` alpha test, resetting to `0xFF`)
   4. Opaque Modifier Volume pass (cheap shadow via `FPU_SHAD_SCALE` or two-volume shading)
   5. Translucent pass (per-pixel OIT autosort or pre-sorted order, all 8x8 blend factors,
      primary/secondary accumulation buffers, and Translucent Modifier Volumes)
5. **VRAM writeback and `END_OF_RENDER`:** Rendered pixels pack back into 32-bit VRAM at
   `FB_W_SOF1` (and `FB_W_SOF2` for interlaced fields) per `FB_W_CTRL` and `FB_W_LINESTRIDE`.
   `dc-pvr-vk` defers this 1x GPU-to-VRAM writeback lazily on steady display-only frames and
   flushes it automatically whenever a render-to-texture read, CPU VRAM read, or savestate occurs.
   Completion raises `ISTNRM` bits `0`, `1`, and `2` (`END_OF_RENDER_VIDEO`/`ISP`/`TSP`).
6. **SPG scanout and exact IRQ deadline clamping:** `Pvr::step_to` advances scanlines against
   the 200 MHz SH-4 clock, emitting `VBLANK_IN` (`ISTNRM[3]`), `VBLANK_OUT` (`ISTNRM[4]`), and
   `HBLANK_IN` (`ISTNRM[5]`, including `SPG_HBLANK_INT = 0` mode-0 line-0 interrupts).
   `Pvr::next_irq_cycle` computes the exact SH-4 cycle of the next SPG interrupt or deferred
   `STARTRENDER` completion so `Machine::run_frame` clamps CPU slices to exact SPG deadlines
   instead of delivering `VBLANK_IN` on a floating fixed-slice grid (preventing spinlock
   phase-locking attractors on `tas.b` loops). `ISP_BACKGND_D` latches only the top 28 bits
   (`val & 0xFFFF_FFF0`) matching hardware. Display scanout reads 32-bit VRAM at
   `FB_R_SOF1`/`FB_R_SOF2` per `FB_R_CTRL`, `FB_R_SIZE`, `VO_CONTROL`, and `VO_BORDER_COL`
   (supporting direct 2D CPU writes to `0x0500_0000` even when `STARTRENDER` is never called).

## Dual-path 8 MiB VRAM

Dreamcast VRAM consists of two 4 MiB 32-bit SDRAM banks exposed through two SH-4 Area 1 windows:

- **32-bit linear path (`0x0500_0000..=0x057F_FFFF`):** Bank 0 (`0..4 MiB`) followed by Bank 1
  (`4..8 MiB`). Used by `FB_R_SOF1/2`, `FB_W_SOF1/2`, `ISP_BACKGND_T` background strips, and Area
  4 TA Texture Path when `SB_LMMODE0/1 == 1`.
- **64-bit interleaved path (`0x0400_0000..=0x047F_FFFF`):** Alternates 32-bit words across Bank
  0 and Bank 1. Used by `TCW` textures, `PARAM_BASE`, `TA_YUV_TEX_BASE`, and Area 4 TA Texture
  Path when `SB_LMMODE0/1 == 0`.

`dc-pvr` stores the 8 MiB backing array in canonical 32-bit linear order and translates 64-bit
offsets via:

```text
off32 = ((off64 & 0x007F_FFF8) >> 1) | ((off64 & 0x0000_0004) << 20) | (off64 & 0x3)
off64 = ((off32 & 0x003F_FFFC) << 1) | ((off32 & 0x0040_0000) >> 20) | (off32 & 0x3)
```

`VramDirtyTracker` tracks 2,048 4 KiB pages across 8 MiB alongside 64 per-16-entry sub-palette
dirty hashes (`PAL_RAM_CTRL` + `0x005F_9000..=0x005F_9FFF`) so cached textures invalidate only
when their own backing pages or sub-palette slice changes.

## Register Map (`0x005F_8000..=0x005F_9FFF`)

| Offset | Register(s) | Purpose |
|---|---|---|
| `0x8000..=0x8008` | `ID` (`0x17FD_11DB`), `REVISION` (`0x11`), `SOFTRESET` | Chip identity and TA/CORE/SDRAM reset bits |
| `0x8014` | `STARTRENDER` | Triggers scene snapshot and render pass |
| `0x8020..=0x8030` | `PARAM_BASE`, `REGION_BASE`, `SPAN_SORT_CFG` | 64-bit VRAM ISP/TSP parameter & region bases |
| `0x8040..=0x806C` | `VO_BORDER_COL`, `FB_R_CTRL`, `FB_W_CTRL`, `FB_W_LINESTRIDE`, `FB_R_SOF1/2`, `FB_R_SIZE`, `FB_W_SOF1/2`, `FB_X_CLIP`, `FB_Y_CLIP` | Display scanout and render target formats/bounds |
| `0x8074..=0x8098` | `FPU_SHAD_SCALE`, `FPU_CULL_VAL`, `FPU_PARAM_CFG`, `HALF_OFFSET`, `FPU_PERP_VAL`, `ISP_BACKGND_D`, `ISP_BACKGND_T` | Shadow scale, culling, half-pixel offset, background plane |
| `0x80A8..=0x80BC` | `FOG_TABLE_COL`, `FOG_VERTEX_COL`, `FOG_DENSITY`, `FOG_CLAMP_MAX`, `FOG_CLAMP_MIN`, `PT_ALPHA_REF` | Fog colors/density and punch-through alpha threshold (reset `0xFF`) |
| `0x80C0..=0x810C` | `SPG_HBLANK_INT`, `SPG_VBLANK_INT`, `SPG_CONTROL`, `SPG_HBLANK`, `SPG_LOAD`, `SPG_VBLANK`, `SPG_WIDTH`, `TEXT_CONTROL`, `VO_CONTROL`, `VO_STARTX`, `VO_STARTY`, `SCALER_CTL`, `PAL_RAM_CTRL`, `SPG_STATUS` | Video sync timing, texture stride, scaler, palette format |
| `0x8124..=0x8164` | `TA_OL_BASE`, `TA_ISP_BASE`, `TA_OL_LIMIT`, `TA_ISP_LIMIT`, `TA_NEXT_OPB`, `TA_ITP_CURRENT`, `TA_GLOB_TILE_CLIP`, `TA_ALLOC_CTRL`, `TA_LIST_INIT`, `TA_YUV_TEX_BASE`, `TA_YUV_TEX_CTRL`, `TA_YUV_TEX_CNT`, `TA_LIST_CONT` | Tile Accelerator pointers, clip tiles, and YUV converter |
| `0x8200..=0x83FF` | `FOG_TABLE[0..128]` | 128-entry logarithmic fog table (`[15:8]` upper, `[7:0]` lower) |
| `0x9000..=0x9FFF` | `PALETTE_RAM[0..1024]` | 1024 x 32-bit palette (`ARGB1555`, `RGB565`, `ARGB4444`, `ARGB8888`) |

## Tile Accelerator Packets and Control Words

| `ParaType` (`PCW[31:29]`) | Size | Packet type |
|---|---|---|
| `0` | 32 B | End of List (flushes active list and raises `ISTNRM` list-done bit) |
| `1` | 32 B | User Tile Clip (`min_x`, `min_y`, `max_x`, `max_y` in 32x32 tiles) |
| `2` | 32 B | Object List Set |
| `4` | 32 B / 64 B | Global Parameter: Polygon or Modifier Volume (64 B for Intensity Mode 1 Offset / Two-Volume) |
| `5` | 32 B | Global Parameter: Sprite (`base_color`, `offset_color` in words 4..7) |
| `7` | 32 B / 64 B | Vertex Parameter (Types `0..=16`: packed/float ARGB, Intensity Mode 1/2, 32-bit/16-bit UV, Two-Volume, 4-corner Sprite, Modifier Volume triangle; `PCW[28]` = `EndOfStrip`) |

### Control word layouts

- **Parameter Control Word (`PCW`, word 0):** `[31:29]` `ParaType`, `[28]` `EndOfStrip`, `[26:24]`
  `ListType`, `[23]` `GroupEn`, `[19:18]` `StripLen`, `[17:16]` `UserClip`, `[7]` `Shadow`, `[6]`
  `Volume`, `[5:4]` `ColType` (`0` packed, `1` float, `2` Intensity 1, `3` Intensity 2), `[3]`
  `Texture`, `[2]` `Offset`, `[1]` `Gouraud`, `[0]` `16bitUV`.
- **ISP/TSP Instruction Word (word 1):** `[31:29]` `DepthMode` (`0..=7`), `[28:27]` `CullingMode`,
  `[26]` `ZWriteDisable`, `[25]` `Texture`, `[24]` `Offset`, `[23]` `Gouraud`, `[22]` `16bitUV`,
  `[21]` `CacheBypass`, `[20]` `DCalcCtrl`.
- **TSP Instruction Word (word 2):** `[31:29]` `SrcAlphaInstr`, `[28:26]` `DstAlphaInstr`, `[25]`
  `SrcSelect`, `[24]` `DstSelect`, `[23:22]` `FogControl`, `[21]` `ColorClamp`, `[20]` `UseAlpha`,
  `[19]` `IgnoreTexAlpha`, `[18:17]` `FlipUV`, `[16:15]` `ClampUV`, `[14:13]` `FilterMode`, `[12]`
  `SuperSample`, `[11:8]` `MipMapD`, `[7:6]` `ShadingInstr`, `[5:3]` `TexU` (`8 << u`), `[2:0]`
  `TexV` (`8 << v`).
- **Texture Control Word (`TCW`, word 3):** `[31]` `MipMapped`, `[30]` `VQCompressed`, `[29:27]`
  `PixelFormat` (`0` ARGB1555, `1` RGB565, `2` ARGB4444, `3` YUV422, `4` BumpMap, `5` Pal4, `6`
  Pal8), `[26]` `ScanOrder` (`0` twiddled, `1` non-twiddled), `[25]` `StrideSelect`, `[26:21]`
  sub-palette/bank selector for `Pal4`/`Pal8`, `[20:0]` 8-byte-aligned 64-bit VRAM address.

## Texture Formats and Hardware YUV Converter

- **Formats:** `ARGB1555`, `RGB565`, `ARGB4444`, `YUV422` (ITU-R BT.601), `BumpMap`, `Pal4`
  (6-bit sub-palette), and `Pal8` (2-bit bank).
- **Layouts:** Square and rectangular Morton twiddling (`Y` in even bits, `X` in odd bits),
  non-twiddled scanline with `TEXT_CONTROL` stride (`stride * 32` px), Vector Quantized (`VQ`,
  2048-byte 256-entry 2x2 codebook), and smallest-first mipmap pyramids (`1x1..1024x1024`).
- **YUV Converter (`0x1080_0000`, `dc-pvr/src/yuv.rs`):** Accepts YUV420 (384 B/MB) and YUV422
  (512 B/MB) macroblocks, packs interleaved `[U, Y0, V, Y1]` words into 64-bit VRAM starting at
  `TA_YUV_TEX_BASE`, updates `TA_YUV_TEX_CNT`, and raises `ISTNRM[6]` (`PVR_YUV_DONE`).

## Vulkan 1.1 Hardware Backend (`dc-pvr-vk`)

- **Per-pixel Order-Independent Transparency (OIT):** Renders opaque and punch-through geometry
  into color/depth attachments, captures translucent fragments into a GPU per-pixel linked-list
  A-buffer (`oit_capture.frag`), and sorts/blends per pixel in `oit_resolve.comp` matching
  PowerVR2 hardware autosorting, with a fast pre-sorted hardware-blended path when autosort is
  disabled.
- **2-in-flight async pipelining, lazy VRAM writeback & 2D-over-3D presentation:** Alternates
  two command-buffer/fence slots so SH-4 emulation overlaps GPU execution, skips 1x GPU-to-VRAM
  readback on steady display frames unless a game reads back VRAM or triggers a savestate, and
  tracks CPU 2D writes overlapping any VRAM buffer so double-buffered titles that draw 2D menus
  into a back buffer before flipping `FB_R_SOF1` switch cleanly from 3D surface presentation back
  to 2D VRAM scanout.
- **Cross-platform Vulkan presentation:**
  - **Linux:** Zero-copy `VK_EXT_external_memory_dma_buf` linear `ABGR8888` buffers with 256-byte
    row alignment (`DmabufRing`, 3 non-blocking slots) or opaque-FD Vulkan-to-OpenGL sharing
    (`SharedRing`), falling back automatically to CPU RGBA upload.
  - **macOS (`arm64`):** Dynamically resolves `libMoltenVK.dylib` from bundled
    `Contents/Frameworks/` (with `VK_KHR_portability_enumeration` / `VK_KHR_portability_subset`).
  - **Android (`arm64-v8a`):** Native Android Vulkan loader (`libvulkan.so`), verified on Tensor
    G3 Mali-G715.

## Savestates

`Pvr` serializes under section tag `PVR2` (version 4, backward-compatible with versions 1..3)
in `forge-state`, capturing 8 MiB VRAM, 1,024 palette entries, 128 core registers, 128 fog table
entries, SPG scanline/field/cycle counters, deferred render-done cycle, full `TaParser` active
global/strip state, the active binned `PvrScene`, `active_ta_isp_base`, double-buffered
`stashed_scenes`, and `YuvConverter` state. Before saving, `dc-pvr-vk` flushes any pending lazy
GPU-to-VRAM writeback so the saved VRAM matches rendered state identically, and on load resyncs
its TA/scene state from the restored `PvrTaSnapshot`.

## Sources

| Fact | Source |
|---|---|
| PowerVR2 register offsets, TA packet formats, PCW/ISP/TSP/TCW bitfields, VRAM 32/64-bit interleaving, Morton twiddling, VQ codebook, mipmap offsets, fog table, and SPG timing | Marcus Comstedt (`mc.pp.se/dc/memory.html`, `pvr.html`); KallistiOS `dc/pvr.h`, `dc/video.h` (facts only); `dreamcast.wiki` |
| Tile-Based Deferred Rendering (TBDR), per-pixel autosorting, and modifier volume concepts | Public PowerVR TBDR patents |
| YUV420 / YUV422 to RGB color conversion matrix | ITU-R BT.601 public standard |

## What is verified vs. what is still a guess

- **Verified:**
  - Dual-path 32/64-bit VRAM translation, Morton twiddling, VQ/paletted/YUV422/mipmap texture
    decoding, YUV420/422 macroblock conversion, TA packet parsing (Vertex Types `0..=16`),
    top-left fill rule, `FB_X_CLIP`/`TA_GLOB_TILE_CLIP` clamping, `PT_ALPHA_REF=0xFF`,
    28-bit `ISP_BACKGND_D`, `SPG_HBLANK_INT=0`, double-buffered `TA_ISP_BASE` / `SOFTRESET` bit 1
    preservation, write-only trigger strobe readback (`0`), exact `Pvr::next_irq_cycle` SPG
    deadline clamping, `PVR2` v4 TA/scene/stash savestate roundtrip, and `dc-pvr-vk` OIT /
    2D-over-3D presentation / DMA-BUF / MoltenVK / Mali-G715 pipelines are verified by 32
    `dc-pvr` unit tests, 9 `dc-pvr-vk` Vulkan tests (with Khronos validation layers), and live
    cross-platform rendering.
- **Estimates and unmodeled details:**
  - **Two-volume modifier shading and normal bump maps:** Cheap-shadow modifier volumes are
    implemented; full two-volume inside/outside alternate-TSP shading and bump-map specular
    lighting remain simplified.
  - **Trilinear mipmap interpolation & anisotropic MIP bias:** `dc-pvr` samples base/nearest mip
    levels; `dc-pvr-vk` applies hardware anisotropy (`1x..=16x`) on decoded surfaces rather than
    uploading full PowerVR2 native mipmap pyramids.
  - **SPG scanline timing:** Uses standard NTSC (`524`/`262` lines) and PAL (`624`/`312` lines)
    SPG defaults rather than modeling arbitrary non-standard CRT register reprogramming down to
    individual pixel clocks.
  - **OIT A-buffer overflow:** Under extreme overdraw exceeding the fixed per-frame node pool in
    `dc-pvr-vk`, excess translucent fragments drop gracefully rather than halting rendering.
