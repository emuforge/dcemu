# Sega Dreamcast games, with a BIOS of our own

dcemu emulates the Sega Dreamcast from disc images (Redump `.cue`, `.gdi`, `.cdi`, `.chd`, `.iso`,
`.zip`, `.m3u`) and standalone executables (`.elf`, `.bin`). [Status](status.md) says what is
implemented and what is still in progress.

**There is no console BIOS to supply.** Most emulators of this console ask the player for a Sega
Dreamcast BIOS and FlashROM dump. dcemu includes its own MPL-2.0 replacement, `dc-bios`, built
from public documentation and boundary observations, so your own game is the only file it needs.

## Where it comes from

dcemu is our own MPL-2.0 implementation of the Sega Dreamcast, written from scratch in Rust from
public chip datasheets, public hardware documentation, open standards, and external test suites.
**It has no Dreamcast emulator base.** [Attribution](../ATTRIBUTION.md) lists every document, test,
and license, and [How it was made](how-it-was-made.md) records the engineering milestones and
verification suite.

It rests on public hardware documentation from Hitachi / Renesas (SH-4), ARM Limited (ARM7DI),
Marcus Comstedt (`mc.pp.se/dc`), KallistiOS (Modified BSD hardware notes, facts only),
Dreamcast.wiki (facts only), ANSI ATA/ATAPI-4, ECMA-119/130, public TBDR patents, external
`SingleStepTests/sh4` vectors (MIT, with hardware-manual precedence), and emuforge's shared MPL-2.0
crates in `forge` (`forge-sh4`, `forge-sh4-jit`, `forge-arm7tdmi`, `forge-disc`, `forge-app`,
`forge-c`, `forge-libretro`, `forge-wasm`, `forge-wasm-compare`, `forge-state`, `forge-firmware`,
`forge-gpu-picture`, `forge-jit-memory`, and `forge-lab`).

If somebody is missing or something is wrong, please say so: that comes first.

## What we added

- **Shared SH-4 CPU and pure-Rust `x86_64` SSE2 + `aarch64` NEON JITs (`forge-sh4`,
  `forge-sh4-jit`):** a reusable MPL-2.0 Hitachi SH-4 interpreter and dynamic recompiler in `forge`
  with native MMU (`MMUCR.AT == 1`), inline soft-TLB, and idle spin-skip designed for Dreamcast and
  future NAOMI and Atomiswave cores, verified against 228/228 `SingleStepTests/sh4` instruction
  groups (`110,470` cases) on both `x86_64` and Apple Silicon `aarch64`
  ([Performance](performance.md), [Architecture](architecture.md)).
- **Vulkan 1.1 OIT, WebGPU/WebGL2 browser, and 1x software PowerVR2 CLX2 renderers:** `dc-pvr-vk`
  implements per-pixel order-independent translucency sorting, `1x..=8x` internal resolution, FXAA,
  anisotropic filtering, 2-in-flight async frame submission, lazy VRAM writeback, MoltenVK on macOS
  and iOS, Android Vulkan, and zero-copy DMA-BUF / `forge-gpu-picture` presentation; `dc-pvr-packet`
  and `apps/dcemu-wasm/dcemu-gpu.mjs` bring hardware-accelerated WebGPU/WebGL2 PVR2 rendering to
  browsers; and `dc-pvr` provides the exact 1x software reference renderer
  ([PowerVR2 CLX2](hw/pvr2.md)).
- **Built-in HLE BIOS, JIS X 0208 ROMFONT, AICA with ARMv3 JIT, Maple, and GD-ROM:** complete
  `dc-bios` direct disc boot (MIL-CD descrambling, FlashROM `0x0005` system settings,
  virtual-address-aware GDC streaming syscalls, and a reproducible SIL OFL-1.1 24x24 JIS X 0208
  ROMFONT), Yamaha AICA 64-channel audio + 128-step DSP + `forge-arm7tdmi` ARM7DI with `x86_64`
  and 1:1 `aarch64` JITs, 4-port Maple Bus with persistent 128 KiB VMU flash separated from
  savestates, and `forge-disc` GD-ROM streaming with live multi-disc swap
  ([The hardware](hw/README.md)).
- **One core across standalone, emuforge ecosystem, browser, and libretro, plus zero-cost extras:**
  one core powering standalone (`apps/dcemu`, using `forge-app`'s 16-language mini-frontend menu),
  `forge-c` (`apps/dcemu-core`, downloaded on demand by the
  [emuforge frontend](https://emuforge.org/frontend/) and [emuserver](https://emuforge.org/server/)),
  dual-export libretro (`apps/dcemu-libretro`), WebAssembly (`apps/dcemu-wasm`, published to
  [wasmemu](https://emuforge.org/web/)), developer CLI (`apps/dcemu-dev`), and unattended lab
  (`apps/dcemu-lab`), with four default-built extras (`dc-widescreen`, `dc-vmu-overlay`,
  `dc-texupscale`, `dc-hdpacks`) that default to Off with zero overhead ([Features](features.md)).
