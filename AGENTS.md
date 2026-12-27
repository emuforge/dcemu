# dcemu: repository guide for agents

`dcemu` is a from-scratch, MPL-2.0 Sega Dreamcast emulator in Rust.

## Hard rules

1. **From-scratch MPL-2.0 only:** Never read, open, copy from, or port any GPL emulator source code
   (Flycast, Reicast, nullDC, WashingtonDC, lxdream, etc.) or leaked Sega SDK documents.
2. **Approved sources:** Public hardware manuals (Hitachi SH-4 / SH7750, ARM7DI, ATA/ATAPI-4,
   ECMA-119/130), public non-GPL documentation (`mc.pp.se/dc`, KallistiOS Modified BSD docs for
   facts only), public TBDR patents, and existing MPL-2.0 `emuforge` crates (`forge`, `ps2emu`,
   `ps1emu`).
3. **Writing style:** Never use em dashes (U+2014) in any file, comment, doc, or commit message.
4. **Git hygiene:** Never add `Co-authored-by:` or AI attribution lines to commits. Keep changes
   local unless explicitly instructed to push.
5. **Isolated forge:** All `forge-*` dependencies point to `../dcemu-forge/crates/...`. Never edit
   `../forge`.

## Crate boundaries (acyclic)

- `../dcemu-forge/crates/forge-sh4`: Reusable Hitachi SH-4 CPU core (FPU, MMU, SQ, OCRAM, on-chip).
- `crates/dc-bus`: Frozen contracts (memory map, clocks, IRQs, DMA, traits, config, extra hooks).
- `crates/dc-holly`: HOLLY ASIC, bus routing, IRQ matrix, G1/G2/PVR/Maple DMA, 128 KiB FlashROM.
- `crates/dc-pvr`: PowerVR2 CLX2 registers, SPG, TA parser, VRAM 64/32-bit paths, software TBDR.
- `crates/dc-pvr-vk`: Vulkan 1.1 hardware renderer (per-pixel OIT, render scale, FXAA, AF, dmabuf).
- `crates/dc-aica`: Yamaha AICA 64-ch PCM/ADPCM, 128-step DSP, RTC, ARM7DI sound CPU.
- `crates/dc-maple`: Maple Bus, controller, VMU (128 KiB flash + 48x32 LCD), Puru Puru, light gun.
- `crates/dc-gdrom`: GD-ROM G1 ATA/SPI drive, GD-DMA, GDI/CDI/CHD/CUE/ISO/ELF/BIN loaders.
- `crates/dc-bios`: Built-in HLE BIOS/IPL, IP.BIN/1ST_READ.BIN descrambler, syscall vectors, font.
- `crates/dc-core`: Full `Machine`, savestates, canonical identification, extra plug points.
- `extras/*`: 4 optional extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`),
  never imported by `crates/*`, wired only into `apps/dcemu` (and `apps/dcemu-libretro`) behind
  default-on Cargo features, disabled at runtime by default (zero-cost guarantee).
- `apps/*`: `dcemu` (standalone + `Pace::Own` core), `dcemu-core` (`forge-c` v0.2), `dcemu-libretro`
  (`forge-libretro` + `forge-c`), `dcemu-dev` (CLI + opt-in `firmware` feature), `dcemu-lab` (sweep).

## Verification

Run `./tools/check.sh` (or `cargo check --workspace` / `cargo test --workspace`).
