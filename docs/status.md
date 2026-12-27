# Status

`dcemu` is in early Milestone 1 bring-up (workspace scaffold and frozen hardware contracts).

## The console

| Subsystem | Crate | Status |
|---|---|---|
| Hitachi SH-4 CPU (FPU, MMU, SQ, OCRAM, TMU, DMAC, INTC, SCIF) | `forge-sh4` | Contracts, state, bank swapping, and `forge-state` wired; ISA decoder and JIT pending (Milestone 2 / 4) |
| HOLLY ASIC (bus, IRQ matrix, DMA, 128 KiB FlashROM) | `dc-holly` | IRQ priority matrix (`ISTNRM`/`ISTEXT`/`ISTERR` -> SH-4 IRL) and DMA/FlashROM scaffold wired |
| PowerVR2 CLX2 (VRAM 64/32-bit, SPG, TA, 1x software TBDR) | `dc-pvr` | 64/32-bit VRAM translation, SPG scanline scaffold, `PvrBackend` contract, and `SoftwarePvrBackend` stub |
| PowerVR2 Vulkan 1.1 hardware renderer | `dc-pvr-vk` | `PvrBackend` and Unix DMA-BUF / external-memory sharing contracts wired; OIT shaders pending (Milestone 4) |
| Yamaha AICA (64-ch PCM/ADPCM, DSP, RTC, ARM7DI) | `dc-aica` | 2 MiB Wave RAM, 32-bit RTC, `forge-arm7tdmi` hook, and 44.1 kHz sample pacing scaffold |
| Maple Bus (controller, VMU 128 KiB + 48x32 LCD, Puru Puru) | `dc-maple` | 4-port state, VMU flash/LCD storage, Puru Puru rumble state, and DMA stub |
| GD-ROM G1 ATA/SPI drive | `dc-gdrom` | Format detection, ATA register scaffold, and `DiscSource` / `GdromDrive` contracts |
| Built-in HLE BIOS / IPL | `dc-bios` | IP.BIN parser, `1ST_READ.BIN` descrambler, FlashROM initializer, syscall vectors, and boundary watch hooks |

## The app

- **Standalone (`apps/dcemu`):** `forge-app` `Pace::Own` live core with flat Base settings list,
  4 default-built zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`,
  `dc-hdpacks`), VMU card persistence outside savestates, and Vulkan sharing negotiation.
- **`forge-c` v0.2 (`apps/dcemu-core`):** shared library exporting `emuforge_*` symbols and
  embedded Dreamcast controller assets.
- **libretro (`apps/dcemu-libretro`):** dual-export (`forge-libretro` + `forge-c`) live core using
  `forge-libretro`'s `Pace::Own` ring adapter.
- **Developer CLI (`apps/dcemu-dev`):** `info`, `run`, `reload`, and opt-in `--features firmware`
  hook via `forge-firmware`.
- **Lab (`apps/dcemu-lab`):** `identify` and `sweep` scaffold integrated with `forge-lab` and
  `forge-sweep`.

## Commandments not kept yet

1. **Commandment 2 (one binary per platform):** standalone binary and cdylibs are built as separate
   workspace targets (`dcemu`, `dcemu-core`, `dcemu-libretro`), matching current `forge` packaging.
2. **Commandment 8 (automatic speed standard):** no benchmark baseline has been recorded yet.
3. **Commandment 9 (proves what it says):** full SH-4, hardware subsystem, and playtest verification
   are scheduled for Milestones 2 through 5.

## Known gaps and guesses

- Milestone 1 contains frozen interfaces and minimal execution stubs so subsystem workers can
  implement SH-4, HOLLY, PowerVR2, AICA, Maple, GD-ROM, and BIOS in parallel.
- Exact SPG horizontal/vertical blank timing tables, GD-ROM seek/transfer curves, and AICA DSP
  microcode timing will be refined and documented in `docs/hw/*.md` as each subsystem lands.
