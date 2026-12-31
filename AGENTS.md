# dcemu: rules for agents and humans

`dcemu` is a from-scratch, MPL-2.0 Sega Dreamcast emulator in Rust, part of
[emuforge](https://emuforge.org). Start from the
[harness](https://github.com/emuforge/harness): it has
[the ten commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md)
that every core keeps, the
[spec](https://github.com/emuforge/harness/blob/main/guides/spec.md) every emulator meets, the
[rules](https://github.com/emuforge/harness/blob/main/guides/rules.md), how an emulator is
[written from scratch](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md), how
a console's own program is
[replaced](https://github.com/emuforge/harness/blob/main/guides/firmware.md), and how
[cores and front ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md) work
together. They all hold here. MUST, SHOULD, and MAY are used as in RFC 2119.

## Hard rules

1. **From-scratch MPL-2.0 only:** Never read, open, copy from, or port any GPL emulator source
   code (Flycast, Reicast, nullDC, WashingtonDC, lxdream, etc.) or leaked Sega SDK documents.
2. **Approved sources:** Public hardware manuals (Hitachi SH-4 / SH7750, ARM7DI, ATA/ATAPI-4,
   ECMA-119/130), public non-GPL documentation (`mc.pp.se/dc`, KallistiOS Modified BSD docs for
   facts only, `dreamcast.wiki` for facts only), public TBDR patents, external `SingleStepTests/sh4`
   vectors (MIT, with hardware-manual precedence), and existing MPL-2.0 `emuforge` crates (`forge`,
   `ps2emu`, `ps1emu`). Credit every source in `ATTRIBUTION.md`.
3. **Writing style:** Never use em dashes (U+2014) in any file, comment, doc, or commit message.
4. **Git hygiene:** Never add `Co-authored-by:` or AI attribution lines to commits. Keep changes
   local unless explicitly instructed to push. No comparison with another project.
5. **Upstream `emuforge/forge` pins:** All `forge-*` workspace dependencies in `Cargo.toml` are
   pinned to one commit of `https://github.com/emuforge/forge`. Shared work that knows no console
   and that the next emulator needs belongs in `emuforge/forge` or `emuforge/harness`, not
   duplicated here.
6. **Built-in BIOS only:** No Sega Dreamcast BIOS or FlashROM dump is needed, shipped, or used in
   tests; `crates/dc-bios` is part of the core. A dump of a developer's own console may only be
   watched at the boundary via `dcemu-dev --features firmware` (`forge-firmware`), never
   disassembled or committed, and the `firmware` feature MUST NEVER be enabled in standard builds,
   CI artifacts, or releases.
7. **Documentation sync:** `docs/status.md` says what works, `docs/features.md` which features
   there are, `docs/using.md` how to run and configure it, `docs/releasing.md` what CI builds,
   `docs/savestates.md` the savestate layout, `docs/releases.md` the release notes for every
   version tag, and `ROADMAP.md` what comes next. Keep all of `docs/` (including `architecture.md`,
   `performance.md`, and `hw/*.md`) in sync with code changes in the same piece of work (no HTML,
   no em dashes, no per-game compatibility counts or game test outcomes, verified with
   `forge-docs check .`), and update `docs/releases.md` on `main` before cutting any version tag
   ([documentation](https://github.com/emuforge/harness/blob/main/guides/documentation.md)).

## Crate boundaries (acyclic) and `unsafe` policy

Every crate MUST have `#![forbid(unsafe_code)]`, with only these explicit exceptions (each `unsafe`
block MUST explain why it is sound; `undocumented_unsafe_blocks = "deny"` is enforced workspace-wide):

- `crates/dc-pvr-vk`: `#![deny(unsafe_code)]` for Vulkan 1.1 FFI via `ash` and external-memory /
  DMA-BUF / `forge-gpu-picture` interop.
- `apps/dcemu`: `#![forbid(unsafe_code)]` on Linux/Windows/WASM; `#![deny(unsafe_code)]` on macOS
  (IOSurface / MoltenVK interop) and Android with the `activity` feature (`android_main` export).
- `apps/dcemu-core`, `apps/dcemu-libretro`, `apps/dcemu-wasm`: thin C / libretro / Wasm ABI
  adapters delegating exports to `forge-c`, `forge-libretro`, and `forge-wasm`.
- `apps/dcemu-wasm-compare`: headless visual compare lab using `wgpu` and Linux EGL/GLES3 bindings.

Crate and app layout:

- `emuforge/forge` (pinned in `Cargo.toml`): `forge-sh4` (reusable Hitachi SH-4 CPU interpreter:
  FPU, MMU, SQ, OCRAM, on-chip), `forge-sh4-jit` (`x86_64` SSE2 + `aarch64` NEON dynamic
  recompiler), `forge-arm7tdmi` (ARM7DI interpreter + `x86_64` / `aarch64` JITs), `forge-disc`,
  `forge-app`, `forge-c`, `forge-libretro`, `forge-wasm`, `forge-wasm-compare`, `forge-state`,
  `forge-firmware`, `forge-gpu-picture`, `forge-lab`.
- `crates/dc-bus`: Frozen contracts (memory map, clocks, IRQs, DMA, traits, config, extra hooks).
- `crates/dc-holly`: HOLLY ASIC, bus routing, IRQ matrix, G1/G2/PVR/Maple DMA, 128 KiB FlashROM.
- `crates/dc-pvr`: PowerVR2 CLX2 registers, SPG, TA parser, VRAM 64/32-bit paths, software TBDR.
- `crates/dc-pvr-packet`: Zero-import `"PVR2"` binary GPU command-packet PowerVR2 backend
  (`#![forbid(unsafe_code)]`) for WebAssembly WebGPU/WebGL2 hosts.
- `crates/dc-pvr-vk`: Vulkan 1.1 hardware renderer (per-pixel OIT, render scale, FXAA, AF,
  2-in-flight async, lazy VRAM writeback, DMA-BUF / `forge-gpu-picture`).
- `crates/dc-aica`: Yamaha AICA 64-ch PCM/ADPCM, 128-step DSP, RTC, ARM7DI sound CPU.
- `crates/dc-maple`: Maple Bus, controller, VMU (128 KiB flash + 48x32 LCD), Puru Puru, light gun,
  keyboard, mouse.
- `crates/dc-gdrom`: GD-ROM G1 ATA/SPI drive, GD-DMA, GDI/CDI/CHD/CUE/ISO/ZIP/M3U/ELF/BIN loaders,
  live multi-disc swap.
- `crates/dc-bios`: Built-in HLE BIOS/IPL, IP.BIN/1ST_READ.BIN descrambler, syscall vectors,
  SIL OFL-1.1 24x24 JIS X 0208 ROMFONT.
- `crates/dc-core`: Full `Machine`, savestates (`DCEM`), canonical identification, extra plug points.
- `extras/*`: 4 optional extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`),
  never imported by `crates/*`, wired only into `apps/dcemu` (and `apps/dcemu-libretro`, with
  `widescreen`/`vmu_overlay`/`texupscale` in `apps/dcemu-wasm`) behind default-on Cargo features,
  disabled at runtime by default (zero-cost guarantee).
- `apps/*`:
  - `apps/dcemu`: standalone app + `Pace::Own` (`wasm32`: `Pace::Steps`) core adapter.
  - `apps/dcemu-core`: `forge-c` shared library (`emuforge_*`).
  - `apps/dcemu-libretro`: dual-export `forge-libretro` (`retro_*`) + `forge-c` (`emuforge_*`).
  - `apps/dcemu-wasm`: zero-import `wasm32-unknown-unknown` core (`dcemu.wasm`) + WebGPU/WebGL2
    renderer (`dcemu-gpu.mjs`).
  - `apps/dcemu-wasm-compare`: headless visual/perf compare lab (`VulkanPvrBackend` vs `"PVR2"` +
    `dcemu-gpu.mjs` shaders).
  - `apps/dcemu-dev`: developer CLI (`info`, `run`, `reload`) + opt-in `firmware` feature.
  - `apps/dcemu-lab`: unattended compatibility sweep lab (pure core with zero extras).

## Code and tests

- Emulate the hardware. Never recognize a game to treat it specially.
- Keep `crates/dc-core` pure and deterministic: no frontend/libretro code, no wall clock, no random
  source, no environment variables.
- Savestates use `forge-state` with versioned sections and backwards-compatible loaders. Persistent
  128 KiB VMU flash images stay outside savestates (Commandment 6).
- `//!` on every module and `///` on every public item. Comments state what is true now, without
  diaries.
- Tests are named as a sentence that must be true. A fix includes a test that fails without it.
  Tests requiring a person's own game or external test suite print a skip notice and pass when
  absent.

## Verification

`./tools/check.sh` (`format`, `clippy`, `tests`, `bins`, `licenses`, `markdown`) MUST pass before
every push, along with the WebAssembly target check:

```sh
./tools/check.sh
cargo check --target wasm32-unknown-unknown -p dcemu-wasm --locked
```

Say which checks ran and which did not.
