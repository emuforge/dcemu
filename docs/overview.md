# Sega Dreamcast games, with a BIOS of our own

dcemu emulates the Sega Dreamcast from disc images (`.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`) and
standalone executables (`.elf`, `.bin`). It is a work in progress and is not considered stable yet:
[Status](status.md) says what is implemented and what is still in progress.

**There is no console BIOS to supply.** Most emulators of this console ask the player for a Sega
Dreamcast BIOS and FlashROM dump. dcemu includes its own MPL-2.0 replacement, `dc-bios`, built
from public documentation and boundary observations, so your own game is the only file it needs.

## Where it comes from

dcemu is our own implementation, written from scratch in Rust from public documentation and tests.
**It has no base: it is not a port of any other Dreamcast emulator.** Our code is MPL-2.0. It is
not called a clean room: AI agents write it with a person, and what they learned in their training
cannot be ruled out. [Attribution](../ATTRIBUTION.md) lists every document, test, and license with
its caveats, and [How it was made](how-it-was-made.md) records owner decisions and how each
milestone is built and checked.

It rests on public hardware documentation from Hitachi / Renesas (SH-4), ARM Limited (ARM7DI),
Marcus Comstedt (`mc.pp.se/dc`), KallistiOS (Modified BSD hardware notes, facts only), ANSI
ATA/ATAPI-4, ECMA-119/130, public TBDR patents, and emuforge's shared MPL-2.0 crates in `forge`
(including `forge-sh4`, `forge-arm7tdmi`, `forge-app`, `forge-c`, `forge-libretro`, `forge-disc`,
`forge-state`, `forge-firmware`, `forge-jit-memory`, `forge-lab`, and `forge-sweep`).

If somebody is missing or something is wrong, please say so: that comes first.

## What we added

- **Reusable SH-4 CPU core (`forge-sh4`):** a shared MPL-2.0 Hitachi SH-4 processor crate in
  `forge` designed to power Dreamcast as well as future NAOMI and Atomiswave cores
  ([Architecture](architecture.md)).
- **Modular hardware architecture and built-in HLE BIOS:** cleanly separated crates for HOLLY,
  PowerVR2 CLX2 (exact 1x software reference + Vulkan 1.1 hardware renderer with per-pixel OIT and
  DMA-BUF zero-copy presentation), Yamaha AICA, Maple Bus (controller, VMU 128 KiB flash + 48x32
  LCD, Puru Puru rumble), GD-ROM, and built-in `dc-bios` ([The hardware](hw/README.md)).
- **Standalone, `forge-c` v0.2, libretro, and zero-cost extras:** one live (`Pace::Own`) core
  serving standalone (`apps/dcemu`), `forge-c` v0.2 (`apps/dcemu-core`), dual-export libretro
  (`apps/dcemu-libretro`), developer CLI (`apps/dcemu-dev`), and unattended lab (`apps/dcemu-lab`),
  with four optional default-built extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`,
  `dc-hdpacks`) that default to Off with zero overhead ([Features](features.md)).
