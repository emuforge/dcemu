//! Sega Dreamcast 29-bit physical memory map constants.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/memory.html`) and KallistiOS
//! hardware address definitions (public non-GPL documentation, facts only).

/// Mask converting any SH-4 P0/P1/P2 address to a 29-bit physical address.
pub const PHYS_MASK: u32 = 0x1FFF_FFFF;

// Area 0: Boot ROM, FlashROM, HOLLY, GD-ROM, PVR2, AICA (0x0000_0000..=0x03FF_FFFF)

/// Boot ROM (BIOS) physical base address (2 MiB).
pub const BIOS_BASE: u32 = 0x0000_0000;
/// Boot ROM size in bytes (2 MiB).
pub const BIOS_SIZE: usize = 2 * 1024 * 1024;

/// FlashROM physical base address (128 KiB mirrored across 256 KiB window).
pub const FLASH_BASE: u32 = 0x0020_0000;
/// FlashROM physical size in bytes (128 KiB).
pub const FLASH_SIZE: usize = 128 * 1024;
/// FlashROM mirror window end (inclusive).
pub const FLASH_END: u32 = 0x0023_FFFF;

/// HOLLY System Control & Interrupt registers base (`SB_*`).
pub const HOLLY_BASE: u32 = 0x005F_6800;
/// HOLLY System Control registers end (inclusive).
pub const HOLLY_END: u32 = 0x005F_69FF;

/// Maple Bus DMA controller registers base (`SB_MD*`).
pub const MAPLE_BASE: u32 = 0x005F_6C00;
/// Maple Bus DMA controller registers end (inclusive).
pub const MAPLE_END: u32 = 0x005F_6CFF;

/// G1 Bus GD-ROM ATA/SPI task file registers base.
pub const GDROM_BASE: u32 = 0x005F_7000;
/// G1 Bus GD-ROM registers end (inclusive).
pub const GDROM_END: u32 = 0x005F_70FF;

/// G1 Bus Control & GD-DMA registers base (`SB_GD*`, `SB_G1*`).
pub const G1_DMA_BASE: u32 = 0x005F_7400;
/// G1 Bus Control & GD-DMA registers end (inclusive).
pub const G1_DMA_END: u32 = 0x005F_74FF;

/// G2 Bus Control & AICA/EXT/Dev DMA registers base (`SB_AD*`, `SB_E1*`, `SB_E2*`, `SB_DD*`, `SB_G2*`).
pub const G2_DMA_BASE: u32 = 0x005F_7800;
/// G2 Bus Control & DMA registers end (inclusive).
pub const G2_DMA_END: u32 = 0x005F_78FF;

/// PVR2 Ch2 DMA interface registers base (`SB_PD*`).
pub const PVR_DMA_BASE: u32 = 0x005F_7C00;
/// PVR2 Ch2 DMA interface registers end (inclusive).
pub const PVR_DMA_END: u32 = 0x005F_7CFF;

/// PowerVR2 CLX2 core / TA / SPG / Video registers base.
pub const PVR_REG_BASE: u32 = 0x005F_8000;
/// PowerVR2 CLX2 core registers end (inclusive).
pub const PVR_REG_END: u32 = 0x005F_8FFF;

/// PowerVR2 1024-entry Palette RAM base (`0x005F_9000..=0x005F_9FFF`).
pub const PVR_PALETTE_BASE: u32 = 0x005F_9000;
/// PowerVR2 Palette RAM end (inclusive).
pub const PVR_PALETTE_END: u32 = 0x005F_9FFF;

/// Modem / G2 External device registers base.
pub const MODEM_BASE: u32 = 0x0060_0000;
/// Modem registers end (inclusive).
pub const MODEM_END: u32 = 0x0060_07FF;

/// Yamaha AICA sound engine registers base.
pub const AICA_REG_BASE: u32 = 0x0070_0000;
/// Yamaha AICA sound engine registers end (inclusive).
pub const AICA_REG_END: u32 = 0x0070_7FFF;

/// Yamaha AICA Real-Time Clock registers base (32-bit seconds since 1950-01-01).
pub const AICA_RTC_BASE: u32 = 0x0071_0000;
/// Yamaha AICA RTC registers end (inclusive).
pub const AICA_RTC_END: u32 = 0x0071_000F;

/// Yamaha AICA Wave RAM physical base (2 MiB).
pub const AICA_RAM_BASE: u32 = 0x0080_0000;
/// Yamaha AICA Wave RAM size in bytes (2 MiB).
pub const AICA_RAM_SIZE: usize = 2 * 1024 * 1024;
/// Yamaha AICA Wave RAM end (inclusive).
pub const AICA_RAM_END: u32 = 0x009F_FFFF;

// Area 1: PowerVR2 Video RAM (0x0400_0000..=0x07FF_FFFF)

/// PowerVR2 VRAM size in bytes (8 MiB).
pub const VRAM_SIZE: usize = 8 * 1024 * 1024;
/// PowerVR2 VRAM 64-bit interleaved path base (`0x0400_0000..=0x04FF_FFFF`).
pub const VRAM_64_BASE: u32 = 0x0400_0000;
/// PowerVR2 VRAM 64-bit path end (inclusive).
pub const VRAM_64_END: u32 = 0x04FF_FFFF;
/// PowerVR2 VRAM 32-bit linear path base (`0x0500_0000..=0x05FF_FFFF`).
pub const VRAM_32_BASE: u32 = 0x0500_0000;
/// PowerVR2 VRAM 32-bit path end (inclusive).
pub const VRAM_32_END: u32 = 0x05FF_FFFF;

// Area 3: Main System RAM (0x0C00_0000..=0x0FFF_FFFF)

/// Main System SDRAM physical base (16 MiB, mirrored across Area 3).
pub const MAIN_RAM_BASE: u32 = 0x0C00_0000;
/// Main System SDRAM size in bytes (16 MiB).
pub const MAIN_RAM_SIZE: usize = 16 * 1024 * 1024;
/// Main System SDRAM Area 3 end (inclusive).
pub const MAIN_RAM_AREA_END: u32 = 0x0FFF_FFFF;

// Area 4: PowerVR2 Tile Accelerator & YUV Converter FIFOs (0x1000_0000..=0x13FF_FFFF)

/// Tile Accelerator Polygon Command FIFO (`TA_FIFO_POLY`).
pub const TA_POLY_FIFO_BASE: u32 = 0x1000_0000;
/// Tile Accelerator Polygon Command FIFO end (inclusive).
pub const TA_POLY_FIFO_END: u32 = 0x107F_FFFF;

/// PowerVR2 YUV420-to-YUV422 Hardware Converter FIFO (`TA_YUV_FIFO`).
pub const TA_YUV_FIFO_BASE: u32 = 0x1080_0000;
/// PowerVR2 YUV Converter FIFO end (inclusive).
pub const TA_YUV_FIFO_END: u32 = 0x10FF_FFFF;

/// Tile Accelerator Texture Memory 64-bit write path (`0x1100_0000..=0x11FF_FFFF`).
pub const TA_TEX_BASE: u32 = 0x1100_0000;
/// Tile Accelerator Texture Memory path end (inclusive).
pub const TA_TEX_END: u32 = 0x11FF_FFFF;

// Area 5: G2 External / Broadband Adapter Expansion (0x1400_0000..=0x17FF_FFFF)

/// External G2 expansion space base.
pub const EXT_G2_BASE: u32 = 0x1400_0000;
/// External G2 expansion space end (inclusive).
pub const EXT_G2_END: u32 = 0x17FF_FFFF;
