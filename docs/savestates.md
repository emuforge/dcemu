# Savestates

`dcemu` serializes its machine state using `forge-state` versioned sections. Loading a savestate
validates the complete byte stream before mutating live state, and **never overwrites persistent
128 KiB VMU flash storage** (Commandment 6).

## Section layout

Top-level container tag: `DCEM` (version 1), containing the following ordered child sections:

| Tag | Version | Owning crate | Contents |
|---|---|---|---|
| `SH4\0` | 1 | `forge-sh4` | General/banked registers, FPU `FR`/`XF`/`FPSCR`/`FPUL`, MMU UTLB/ITLB, Store Queues, 8 KiB OCRAM, on-chip peripherals (CCN/BSC/DMAC/INTC/TMU/SCIF), cycles, halt flag |
| (raw `Vec<u8>`) | 1 | `dc-core` | 16 MiB Main System SDRAM |
| `HLLY` | 1 | `dc-holly` | HOLLY `ISTNRM`/`ISTEXT`/`ISTERR`, `IML2`/`IML4`/`IML6` masks, Maple/G1 DMA registers, 128 KiB FlashROM |
| `PVR2` | 1 | `dc-pvr` | 8 MiB VRAM (canonical 32-bit layout), 1024-entry Palette RAM, core registers, SPG scanline timing |
| `AICA` | 1 | `dc-aica` | 2 MiB AICA Wave RAM, embedded ARM7DI (`forge-arm7tdmi`), reset latch, RTC, audio cycle accumulator |
| `MAPL` | 1 | `dc-maple` | Transient controller inputs, 48x32 VMU LCD bitmaps, Puru Puru rumble state (excludes persistent 128 KiB VMU flash) |
| `GDRM` | 1 | `dc-gdrom` | ATA/SPI status, error, byte count, lid-open timer |
| `BIOS` | 1 | `dc-bios` | Font lock flag and HLE syscall counter |
| (`u64`) | 1 | `dc-core` | `frame_count` |

## Versioning rules

Every section carries a 4-byte tag and explicit `u32` version number. Future format changes bump
the affected section's version while keeping legacy decoders able to read older versions.
