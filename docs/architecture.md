# Architecture

`dcemu` uses a strictly acyclic crate graph so every Dreamcast hardware subsystem can be developed,
tested, and verified independently while sharing one master SH-4 clock (`200 MHz`) and one
versioned `forge-state` savestate format.

## Crates and apps

| Crate / App | Role | Dependencies |
|---|---|---|
| `../dcemu-forge/crates/forge-sh4` | Reusable Hitachi SH-4 CPU (FPU, MMU, SQ, OCRAM, on-chip) | `forge-state` |
| `crates/dc-bus` | Frozen hardware contracts: memory map, clocks, IRQs, DMA, traits, config, extra plug points | `forge-state` |
| `crates/dc-holly` | HOLLY ASIC, IRQ priority matrix, DMA registers, 128 KiB FlashROM | `dc-bus`, `forge-state` |
| `crates/dc-pvr` | PowerVR2 CLX2 registers, 8 MiB VRAM (64/32-bit), SPG timing, TA parser, 1x software TBDR | `dc-bus`, `forge-state` |
| `crates/dc-pvr-vk` | Vulkan 1.1 hardware PowerVR2 backend (OIT, 1x-8x scale, FXAA, AF, DMA-BUF sharing) | `dc-bus`, `dc-pvr`, `ash` |
| `crates/dc-aica` | Yamaha AICA 64-ch PCM/ADPCM, 128-step DSP, 2 MiB Wave RAM, RTC, ARM7DI | `dc-bus`, `forge-arm7tdmi`, `forge-state` |
| `crates/dc-maple` | Maple Bus host, controller, VMU (128 KiB flash + 48x32 LCD), Puru Puru, light gun | `dc-bus`, `forge-state` |
| `crates/dc-gdrom` | G1 GD-ROM ATA/SPI drive, GD-DMA, `.gdi`/`.cdi`/`.chd`/`.cue`/`.iso` readers | `dc-bus`, `forge-disc`, `forge-state`, `sha1` |
| `crates/dc-bios` | Built-in MPL-2.0 HLE BIOS/IPL, IP.BIN parser, `1ST_READ.BIN` descrambler, syscalls, font | `dc-bus`, `forge-state` |
| `crates/dc-core` | Full `Machine`, bus dispatch, savestates, canonical identification, extra plug points | `dc-*`, `forge-sh4`, `forge-disc`, `forge-state`, `sha1` |
| `extras/dc-*` | Four optional zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) | `dc-bus` only |
| `apps/dcemu` | Standalone app and `Pace::Own` `forge-app` live core adapter | `dc-*`, `forge-app`, `forge-c`, optional `extras/*` |
| `apps/dcemu-core` | `forge-c` v0.2 shared library (`emuforge_*`) | `dcemu`, `forge-c` |
| `apps/dcemu-libretro` | Dual-export `forge-libretro` (`retro_*`) + `forge-c` (`emuforge_*`) live core | `dcemu`, `forge-libretro`, `forge-c` |
| `apps/dcemu-dev` | Headless developer CLI + opt-in `firmware` feature (`forge-firmware`) | `dc-core`, `dc-pvr-vk`, optional `forge-firmware` |
| `apps/dcemu-lab` | Unattended compatibility sweep and screenshot runner | `dc-core`, `forge-lab`, `forge-sweep` |

## Clocks and timing

| Domain | Frequency | Notes |
|---|---|---|
| SH-4 CPU | `200_000_000` Hz | Master cycle counter (`dc_bus::Cycle`) |
| HOLLY / System Bus | `100_000_000` Hz | 1:2 ratio with SH-4 |
| PowerVR2 CLX2 Core | `100_000_000` Hz | SPG drives `VBLANK_IN`, `VBLANK_OUT`, `HBLANK_IN` |
| Yamaha AICA Audio | `45_158_400` Hz crystal / `44_100` Hz PCM | Integer ratio conversion from SH-4 cycles |

## Subsystem boundaries

| Pair | Interface |
|---|---|
| SH-4 <-> HOLLY / Bus | 29-bit physical `forge_sh4::Bus` reads/writes, 32-byte Store Queue `PREF` bursts, and `IRL[3:0]` encoded priority (`9`, `11`, `13`, `15`) |
| SH-4 <-> PowerVR2 | `0x005F_8000` regs, `0x005F_9000` palette, `0x0400_0000` (64-bit) / `0x0500_0000` (32-bit) VRAM, `0x1000_0000` TA FIFO bursts |
| HOLLY <-> Maple Bus | `SB_MDSTAR` / `SB_MDEN` / `SB_MDST` DMA frame lists in Main RAM -> `ISTNRM::MAPLE_DMA_DONE` |
| HOLLY <-> GD-ROM | `0x005F_7000` ATA/SPI task file + `SB_GD*` G1 GD-DMA -> `ISTEXT::GDROM` / `ISTNRM::GDROM_DMA_DONE` |
| SH-4 <-> AICA | `0x0070_0000` regs, `0x0071_0000` RTC, `0x0080_0000` 2 MiB Wave RAM + G2 AICA DMA -> `ISTEXT::AICA` |
| SH-4 <-> `dc-bios` | `on_pc_hook` interception on `0x8C00_00B0..=0x8C00_00E0` syscall vectors and read-only 2 MiB BIOS ROM |
| `apps/dcemu` <-> `dc-pvr-vk` | `PvrBackend::as_any_mut` downcast for Unix DMA-BUF (`Screen::dmabuf_push`) and external-memory (`Screen::share`) zero-copy streaming with automatic CPU RGBA fallback |
