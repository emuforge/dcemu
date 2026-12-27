# The hardware

This section documents the Sega Dreamcast hardware subsystems, physical memory map, clock
domains, register layouts, protocols, and built-in HLE BIOS implemented by `dcemu`. Each page
records the exact public sources behind its facts alongside an explicit list of what is verified
versus what remains an estimate or unimplemented.

## Subsystem pages

- [Hitachi SH-4 CPU (`forge-sh4`, `forge-sh4-jit`)](sh4.md) - 200 MHz SH7091 core, FPU, 64-entry
  UTLB/4-entry ITLB MMU, Store Queues, OCRAM, on-chip peripherals, and x86-64/AArch64 JITs.
- [HOLLY ASIC and FlashROM (`dc-holly`)](holly.md) - System Block (`SB_*`) registers, IRQ priority
  matrix, Ch2/Sort/Maple/G1/G2/PVR DMAs, and 128 KiB Macronix FlashROM.
- [PowerVR2 CLX2 Graphics (`dc-pvr`, `dc-pvr-vk`)](pvr2.md) - 100 MHz TBDR core, Tile Accelerator
  packets, dual-path 8 MiB VRAM, texture/YUV decoders, SPG, 1x software reference, and Vulkan 1.1
  OIT hardware renderer.
- [Yamaha AICA Sound and RTC (`dc-aica`, `forge-arm7tdmi`)](aica.md) - 64-channel PCM/ADPCM
  synthesizer, 128-step DSP, 2 MiB Wave RAM, ARM7DI (ARMv3) sound CPU + JITs, timers, and RTC.
- [Maple Bus and Peripherals (`dc-maple`)](maple.md) - 4-port serial DMA protocol, controllers,
  128 KiB VMU flash + 48x32 LCD, Puru Puru rumble, keyboard, mouse, and light gun.
- [GD-ROM Drive and Disc Formats (`dc-gdrom`, `forge-disc`)](gdrom.md) - G1 ATA/SPI task file,
  Sega Packet Interface commands, GD-DMA, CD-DA, and Redump CUE/GDI/CHD/CDI/ISO/ZIP containers.
- [Built-In HLE BIOS and IPL (`dc-bios`)](bios.md) - Direct boot, `IP.BIN`, MIL-CD descrambling,
  Windows CE loader support, FlashROM init, HLE syscalls, SIL OFL-1.1 24x24 JIS X 0208 ROMFONT,
  and `forge-firmware` boundary watch.

## Dreamcast 29-bit physical memory map (`dc-bus/src/map.rs`)

SH-4 `P0`/`P1`/`P2` unmapped addresses mask to 29 bits (`addr & 0x1FFF_FFFF`), dividing the
physical space into eight 64 MiB areas (`Area 0..7`):

| Area | Physical range | Size | Subsystem | Notes |
|---|---|---|---|---|
| 0 | `0x0000_0000..=0x001F_FFFF` | 2 MiB | Boot ROM (`dc-bios`) | `ROMFONT` mapped at `0x0010_0020` (`0xA010_0020`) |
| 0 | `0x0020_0000..=0x0023_FFFF` | 128 KiB | FlashROM (`dc-holly`) | Mirrored across 256 KiB window; 5 partitions |
| 0 | `0x005F_6800..=0x005F_69FF` | 512 B | HOLLY `SB_*` control & IRQs | Ch2/Sort-DMA, `ISTNRM`/`ISTEXT`/`ISTERR`, `IML2/4/6` |
| 0 | `0x005F_6C00..=0x005F_6CFF` | 256 B | Maple DMA (`SB_MD*`) | 4-port peripheral DMA controller |
| 0 | `0x005F_7000..=0x005F_70FF` | 256 B | GD-ROM ATA/SPI (`dc-gdrom`) | G1 bus task file (`0x7018`, `0x7080..=0x709C`) |
| 0 | `0x005F_7400..=0x005F_74FF` | 256 B | G1 DMA & bus control (`SB_GD*`) | GD-DMA and Boot/Flash/GD protection |
| 0 | `0x005F_7800..=0x005F_78FF` | 256 B | G2 4-channel DMA (`SB_AD*`..`SB_DD*`) | AICA, Ext1, Ext2, Dev DMA + `SB_G2ID` (`0x12`) |
| 0 | `0x005F_7C00..=0x005F_7CFF` | 256 B | PVR2 Texture DMA (`SB_PD*`) | Texture/VRAM DMA controller |
| 0 | `0x005F_8000..=0x005F_8FFF` | 4 KiB | PowerVR2 CLX2 registers (`dc-pvr`) | Core, SPG, TA, YUV, and 128-entry Fog Table (`0x8200`) |
| 0 | `0x005F_9000..=0x005F_9FFF` | 4 KiB | PowerVR2 Palette RAM | 1024 x 32-bit palette entries |
| 0 | `0x0060_0000..=0x0060_07FF` | 2 KiB | Modem / G2 External | Stubbed (no modem present) |
| 0 | `0x0070_0000..=0x0070_7FFF` | 32 KiB | Yamaha AICA registers (`dc-aica`) | 64 channels, common/timers/IRQs, 128-step DSP |
| 0 | `0x0071_0000..=0x0071_000F` | 16 B | AICA Real-Time Clock | 32-bit seconds since `1950-01-01 00:00:00` |
| 0 | `0x0080_0000..=0x009F_FFFF` | 2 MiB | AICA Wave RAM | Shared with ARM7DI at `0x0000_0000` |
| 1 | `0x0400_0000..=0x04FF_FFFF` | 8 MiB | PowerVR2 VRAM (64-bit path) | Interleaved 32-bit words across Bank 0 and Bank 1 |
| 1 | `0x0500_0000..=0x05FF_FFFF` | 8 MiB | PowerVR2 VRAM (32-bit path) | Linear Bank 0 (`0..4 MiB`) + Bank 1 (`4..8 MiB`) |
| 3 | `0x0C00_0000..=0x0FFF_FFFF` | 16 MiB | Main System SDRAM | 16 MiB mirrored 4x across Area 3 (`0x8C00_0000` P1) |
| 4 | `0x1000_0000..=0x107F_FFFF` | 8 MiB | TA Polygon Command FIFO | 32-byte burst destination (Store Queues / Ch2 / Sort-DMA) |
| 4 | `0x1080_0000..=0x10FF_FFFF` | 8 MiB | TA YUV Converter FIFO | Hardware YUV420/YUV422 macroblock upload |
| 4 | `0x1100_0000..=0x11FF_FFFF` | 16 MiB | TA Texture Memory path | Routed to 64-bit (`LMMODE=0`) or 32-bit (`LMMODE=1`) VRAM |
| 7 | `0x1F00_0000..=0x1FFF_FFFF` | 16 MiB | SH-4 On-Chip Registers | Alias of P4 `0xFF00_0000..=0xFFFF_FFFF` |

## Clock domains

| Clock domain | Frequency | Relationship to master clock |
|---|---|---|
| SH-4 CPU (`ICLK`, master time base) | `200.000 MHz` | `1:1` (200,000,000 cycles/sec) |
| HOLLY / PowerVR2 / System Bus (`BCLK`) | `100.000 MHz` | `ICLK / 2` |
| SH-4 Peripheral Clock (`PCLK`, TMU/SCIF) | `50.000 MHz` | `ICLK / 4` (from `FRQCR = 0x0E1A`) |
| AICA Crystal | `45.1584 MHz` | `44,100 Hz * 1024` |
| AICA ARM7DI Sound CPU | `22.5792 MHz` | `512` ARM7 cycles per 44.1 kHz audio sample |
| AICA PCM / DSP Output | `44,100 Hz` | Exact rational accumulation against `200 MHz` SH-4 clock |
| Video pixel clock (VGA / NTSC) | `27.000 MHz` / `13.500 MHz` | SPG scanline counters stepped against `200 MHz` SH-4 clock |

## Approved public sources

- Hitachi / Renesas *SH-4 CPU Core Architecture* and *SH7750 / SH7750S / SH7750R Series Hardware Manual*
- ARM Limited *ARM7DI Data Sheet* and *ARM Architecture Reference Manual* (ARMv3)
- Marcus Comstedt, *Sega Dreamcast Programming* (`mc.pp.se/dc`)
- KallistiOS (Modified BSD) public hardware register definitions (facts only)
- `dreamcast.wiki` public hardware reference articles (facts only)
- Macronix MX29LV002 Flash Memory public datasheet
- ANSI NCITS 317-1998 (ATA/ATAPI-4), ECMA-119 (ISO 9660), ECMA-130, TIS ELF32, ITU-R BT.601
- Public Tile-Based Deferred Rendering (TBDR) patents
- Google *Noto Sans CJK JP Regular* (SIL OFL-1.1) for the built-in 24x24 JIS X 0208 ROMFONT
