# Sega Dreamcast games, with a BIOS of our own

dcemu emulates the Sega Dreamcast from disc images (Redump `.cue`, `.gdi`, `.cdi`, `.chd`, `.iso`,
`.zip`) and standalone executables (`.elf`, `.bin`). It is a work in progress and is not considered
stable yet: [Status](status.md) says what is implemented and what is still in progress.

**There is no console BIOS to supply.** Most emulators of this console ask the player for a Sega
Dreamcast BIOS and FlashROM dump. dcemu includes its own MPL-2.0 replacement, `dc-bios`, built
from public documentation and boundary observations, so your own game is the only file it needs.

## Where it comes from

dcemu is our own implementation, written from scratch in Rust from public documentation and tests.
**It has no base: it is not a port of any other Dreamcast emulator.** Our code is MPL-2.0. It is
not called a clean room: AI agents write it with a person, and what they learned in their training
cannot be ruled out. [Attribution](../ATTRIBUTION.md) lists every document, test, and license with
its caveats, and [How it was made](how-it-was-made.md) records owner decisions and how each
milestone was built and verified.

It rests on public hardware documentation from Hitachi / Renesas (SH-4), ARM Limited (ARM7DI),
Marcus Comstedt (`mc.pp.se/dc`), KallistiOS (Modified BSD hardware notes, facts only),
Dreamcast.wiki (facts only), ANSI ATA/ATAPI-4, ECMA-119/130, public TBDR patents, external
`SingleStepTests/sh4` vectors (MIT, with hardware-manual precedence), and emuforge's shared MPL-2.0
crates in `forge` (`forge-sh4`, `forge-sh4-jit`, `forge-arm7tdmi`, `forge-disc`, `forge-app`,
`forge-c`, `forge-libretro`, `forge-state`, `forge-firmware`, `forge-jit-memory`, `forge-lab`, and
`forge-sweep`).

If somebody is missing or something is wrong, please say so: that comes first.

## What we added

- **Shared SH-4 CPU and pure-Rust x86-64 SSE2 JIT (`forge-sh4`, `forge-sh4-jit`):** a reusable
  MPL-2.0 Hitachi SH-4 interpreter and dynamic recompiler in `forge` designed for Dreamcast and
  future NAOMI and Atomiswave cores, verified against 228/228 `SingleStepTests/sh4` instruction
  groups and reaching up to 7.17x interpreter throughput on integer/RAM/branch loops
  ([Performance](performance.md), [Architecture](architecture.md)).
- **Vulkan 1.1 OIT and 1x software PowerVR2 CLX2 renderers:** `dc-pvr-vk` implements per-pixel
  order-independent translucency sorting, `1x..=8x` internal resolution, FXAA, anisotropic
  filtering, and zero-copy DMA-BUF / external-memory presentation alongside the exact 1x software
  reference renderer in `dc-pvr` ([PowerVR2 CLX2](hw/pvr2.md)).
- **Built-in HLE BIOS, AICA, Maple, and GD-ROM:** complete `dc-bios` direct disc boot (including
  MIL-CD descrambling, FlashROM `0x0005` system settings, and virtual-address-aware GDC streaming
  syscalls), Yamaha AICA 64-channel audio + 128-step DSP + `forge-arm7tdmi` ARM7DI sound CPU,
  4-port Maple Bus with persistent 128 KiB VMU flash separated from savestates, and `forge-disc`
  GD-ROM readers ([The hardware](hw/README.md)).
- **One live core across all front ends, plus zero-cost extras:** one `Pace::Own` core powering
  standalone (`apps/dcemu`), `forge-c` (`apps/dcemu-core`), dual-export libretro
  (`apps/dcemu-libretro`), developer CLI (`apps/dcemu-dev`), and unattended lab (`apps/dcemu-lab`),
  with four default-built extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`)
  that default to Off with zero overhead ([Features](features.md)).
