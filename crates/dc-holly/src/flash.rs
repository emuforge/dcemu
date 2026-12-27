//! Sega Dreamcast 128 KiB FlashROM (Macronix MX29LV002 / AMD-compatible flash
//! command state machine, non-sequential physical partitions, and inverted
//! CRC-16-CCITT).
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/flashrom.html`) and Macronix
//! MX29LV002 public flash command sequence (facts only).

use dc_bus::map::FLASH_SIZE;
use forge_state::{StateIo, Stateful};

/// Macronix manufacturer ID returned in AutoSelect mode (`offset & 0xFF == 0`).
pub const FLASH_MANUFACTURER_ID: u8 = 0xC2;
/// Macronix MX29LV002 device ID returned in AutoSelect mode (`offset & 0xFF == 1`).
pub const FLASH_DEVICE_ID: u8 = 0xB0;

/// Non-sequential physical `(offset, size)` layout of the 5 Dreamcast FlashROM
/// partitions (`0..=4`), matching `FLASHROM_INFO(part)`.
pub const FLASH_PARTITIONS: [(u32, u32); 5] = [
    (0x0001_A000, 0x0000_2000), // Partition 0: 8 KiB factory RO
    (0x0001_8000, 0x0000_2000), // Partition 1: 8 KiB reserved
    (0x0001_C000, 0x0000_4000), // Partition 2: 16 KiB system settings (RW)
    (0x0001_0000, 0x0000_8000), // Partition 3: 32 KiB game/ISP backup (RW)
    (0x0000_0000, 0x0001_0000), // Partition 4: 64 KiB system-local/ISP (RW)
];

/// Magic 16-byte header at the start of logical block 0 in partitions 2, 3, 4.
pub const KATANA_FLASH_MAGIC: &[u8; 16] = b"KATANA_FLASH____";

/// Computes Dreamcast FlashROM inverted CRC-16-CCITT (`poly = 0x1021`,
/// `init = 0xFFFF`, output bitwise-inverted `(!n) & 0xFFFF`) over `data`
/// (typically the first 62 bytes of a 64-byte logical FlashROM block).
#[must_use]
pub fn flash_crc16(data: &[u8]) -> u16 {
    let mut n: u32 = 0xFFFF;
    for &byte in data {
        n ^= u32::from(byte) << 8;
        for _ in 0..8 {
            if (n & 0x8000) != 0 {
                n = (n << 1) ^ 0x1021;
            } else {
                n <<= 1;
            }
        }
    }
    (!n & 0xFFFF) as u16
}

/// Returns `(start_offset, byte_size)` for FlashROM partition `part` (`0..=4`).
#[must_use]
pub const fn partition_bounds(part: u32) -> Option<(u32, u32)> {
    if (part as usize) < FLASH_PARTITIONS.len() {
        Some(FLASH_PARTITIONS[part as usize])
    } else {
        None
    }
}

/// Returns the `(start, size)` of the physical erase sector containing `offset`
/// (`0..FLASH_SIZE`). Partition 0 (`0x1A000..0x1C000`) is factory read-only.
#[must_use]
pub const fn sector_for_offset(offset: u32) -> Option<(u32, u32, bool)> {
    let off = offset & ((FLASH_SIZE as u32) - 1);
    if off < 0x10000 {
        Some((0x00000, 0x10000, true)) // P4
    } else if off < 0x18000 {
        Some((0x10000, 0x08000, true)) // P3
    } else if off < 0x1A000 {
        Some((0x18000, 0x02000, true)) // P1
    } else if off < 0x1C000 {
        Some((0x1A000, 0x02000, false)) // P0 (factory RO)
    } else {
        Some((0x1C000, 0x04000, true)) // P2
    }
}

/// AMD / Macronix MX29LV002 byte-programming & sector-erase state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FlashCmdState {
    /// Normal array read mode.
    #[default]
    Read = 0,
    /// Received `0xAA` at `0x5555`.
    Unlock1 = 1,
    /// Received `0x55` at `0x2AAA`.
    Unlock2 = 2,
    /// Waiting for single byte program data (`0xA0`).
    ProgramByte = 3,
    /// Received erase setup (`0x80`), awaiting second unlock cycle.
    EraseSetup = 4,
    /// Received `0xAA` at `0x5555` during erase sequence.
    EraseUnlock1 = 5,
    /// Received `0x55` at `0x2AAA` during erase sequence.
    EraseUnlock2 = 6,
    /// Silicon ID / AutoSelect read mode (`0x90`).
    AutoSelect = 7,
}

impl FlashCmdState {
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Unlock1,
            2 => Self::Unlock2,
            3 => Self::ProgramByte,
            4 => Self::EraseSetup,
            5 => Self::EraseUnlock1,
            6 => Self::EraseUnlock2,
            7 => Self::AutoSelect,
            _ => Self::Read,
        }
    }
}

/// State machine wrapper controlling reads and writes to the 128 KiB FlashROM
/// backing buffer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlashController {
    /// Current AMD/Macronix command state.
    pub state: FlashCmdState,
}

impl FlashController {
    /// Resets the command state machine back to normal Read mode.
    pub fn reset(&mut self) {
        self.state = FlashCmdState::Read;
    }

    /// Reads 1 byte from FlashROM at `offset` (`0..FLASH_SIZE`).
    #[must_use]
    pub fn read_u8(&self, flash: &[u8], offset: u32) -> u8 {
        let off = (offset as usize) & (FLASH_SIZE - 1);
        match self.state {
            FlashCmdState::AutoSelect => match off & 0xFF {
                0x00 => FLASH_MANUFACTURER_ID,
                0x01 => FLASH_DEVICE_ID,
                0x02 => {
                    // Sector protect verify: P0 (0x1A000..0x1C000) is write-protected.
                    u8::from((0x1A000..0x1C000).contains(&off))
                }
                _ => 0x00,
            },
            _ => flash.get(off).copied().unwrap_or(0xFF),
        }
    }

    /// Processes a byte write to FlashROM at `offset` (`0..FLASH_SIZE`).
    pub fn write_u8(&mut self, flash: &mut [u8], offset: u32, val: u8) {
        let off = offset & ((FLASH_SIZE as u32) - 1);
        let cmd_addr = off & 0x7FFF;
        match self.state {
            FlashCmdState::Read => {
                if cmd_addr == 0x5555 && val == 0xAA {
                    self.state = FlashCmdState::Unlock1;
                }
            }
            FlashCmdState::Unlock1 => {
                if cmd_addr == 0x2AAA && val == 0x55 {
                    self.state = FlashCmdState::Unlock2;
                } else {
                    self.state = FlashCmdState::Read;
                }
            }
            FlashCmdState::Unlock2 => {
                if cmd_addr == 0x5555 {
                    match val {
                        0xA0 => self.state = FlashCmdState::ProgramByte,
                        0x80 => self.state = FlashCmdState::EraseSetup,
                        0x90 => self.state = FlashCmdState::AutoSelect,
                        _ => self.state = FlashCmdState::Read,
                    }
                } else {
                    self.state = FlashCmdState::Read;
                }
            }
            FlashCmdState::ProgramByte => {
                // Flash programming can only clear bits (1 -> 0); P0 is factory RO.
                if let Some((_, _, writable)) = sector_for_offset(off)
                    && writable
                    && let Some(slot) = flash.get_mut(off as usize)
                {
                    *slot &= val;
                }
                self.state = FlashCmdState::Read;
            }
            FlashCmdState::EraseSetup => {
                if cmd_addr == 0x5555 && val == 0xAA {
                    self.state = FlashCmdState::EraseUnlock1;
                } else {
                    self.state = FlashCmdState::Read;
                }
            }
            FlashCmdState::EraseUnlock1 => {
                if cmd_addr == 0x2AAA && val == 0x55 {
                    self.state = FlashCmdState::EraseUnlock2;
                } else {
                    self.state = FlashCmdState::Read;
                }
            }
            FlashCmdState::EraseUnlock2 => {
                if cmd_addr == 0x5555 && val == 0x10 {
                    // Chip erase: erase all writable sectors (preserve P0 factory RO).
                    for &(start, size) in &FLASH_PARTITIONS {
                        if start != 0x1A000 {
                            let s = start as usize;
                            let e = (s + size as usize).min(flash.len());
                            flash[s..e].fill(0xFF);
                        }
                    }
                } else if val == 0x30 {
                    // Sector erase containing `off`.
                    if let Some((start, size, writable)) = sector_for_offset(off)
                        && writable
                    {
                        let s = start as usize;
                        let e = (s + size as usize).min(flash.len());
                        flash[s..e].fill(0xFF);
                    }
                }
                self.state = FlashCmdState::Read;
            }
            FlashCmdState::AutoSelect => {
                if val == 0xF0 {
                    self.state = FlashCmdState::Read;
                }
            }
        }
    }
}

impl Stateful for FlashController {
    fn state(&mut self, io: &mut StateIo) {
        let mut raw = self.state as u8;
        raw.state(io);
        self.state = FlashCmdState::from_u8(raw);
    }
}
