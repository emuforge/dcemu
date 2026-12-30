//! Dreamcast Visual Memory Unit (VMU) peripheral:
//! - 128 KiB FAT-formatted persistent flash (256 blocks x 512 bytes)
//! - 48x32 1-bit monochrome LCD display (`VmuLcdFrame`)
//! - Clock / Timer function
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/vms/`, `mc.pp.se/dc/maplebus.html`)
//! and KallistiOS `dc/maple/vmu.h` (public non-GPL documentation, facts only).

use dc_bus::traits::{VMU_FLASH_SIZE, VmuLcdFrame};
use forge_state::{StateIo, Stateful};

use crate::proto::{DeviceInfo, cmd, func};

/// VMU block size in bytes (`512`).
pub const VMU_BLOCK_SIZE: usize = 512;
/// Number of blocks in a standard 128 KiB VMU (`256`).
pub const VMU_TOTAL_BLOCKS: usize = VMU_FLASH_SIZE / VMU_BLOCK_SIZE;
/// Root block index (`255`).
pub const VMU_ROOT_BLOCK: u16 = 255;
/// FAT block index (`254`).
pub const VMU_FAT_BLOCK: u16 = 254;
/// First directory block index (`253`, grows downward across 13 blocks to `241`).
pub const VMU_DIR_BLOCK: u16 = 253;
/// Directory length in blocks (`13`).
pub const VMU_DIR_SIZE: u16 = 13;
/// Number of user-allocatable blocks (`200`, blocks `0..200`).
pub const VMU_USER_BLOCKS: u16 = 200;

/// Formats a 128 KiB VMU flash image with a clean, spec-compliant Dreamcast
/// VMS filesystem (Root block 255, FAT block 254, Directory blocks 253..241,
/// 200 free user blocks) so games can save and load immediately out of the box.
pub fn format_vmu_flash(flash: &mut [u8]) {
    if flash.len() < VMU_FLASH_SIZE {
        return;
    }
    flash[..VMU_FLASH_SIZE].fill(0);

    // Block 255 (0x1FE00): Root block
    let root = (VMU_ROOT_BLOCK as usize) * VMU_BLOCK_SIZE;
    flash[root..root + 16].fill(0x55); // Format signature
    flash[root + 0x10] = 0x00; // Custom VMU color disabled
    // BCD timestamp: 1999-09-09 00:00:00 (Thursday = 4)
    flash[root + 0x30..root + 0x38]
        .copy_from_slice(&[0x19, 0x99, 0x09, 0x09, 0x00, 0x00, 0x00, 0x04]);
    flash[root + 0x44..root + 0x46].copy_from_slice(&VMU_ROOT_BLOCK.to_le_bytes()); // Root block
    flash[root + 0x46..root + 0x48].copy_from_slice(&VMU_FAT_BLOCK.to_le_bytes()); // FAT start
    flash[root + 0x48..root + 0x4A].copy_from_slice(&1u16.to_le_bytes()); // FAT size (1 block)
    flash[root + 0x4A..root + 0x4C].copy_from_slice(&VMU_DIR_BLOCK.to_le_bytes()); // Dir start
    flash[root + 0x4C..root + 0x4E].copy_from_slice(&VMU_DIR_SIZE.to_le_bytes()); // Dir size (13)
    flash[root + 0x4E..root + 0x50].copy_from_slice(&0u16.to_le_bytes()); // Icon shape
    flash[root + 0x50..root + 0x52].copy_from_slice(&VMU_USER_BLOCKS.to_le_bytes()); // User blocks

    // Block 254 (0x1FC00): FAT (256 x u16 LE entries)
    let fat = (VMU_FAT_BLOCK as usize) * VMU_BLOCK_SIZE;
    for blk in 0..VMU_TOTAL_BLOCKS {
        let entry: u16 = if blk < 241 {
            0xFFFC // Unallocated
        } else if blk == 241 {
            0xFFFA // Last block of directory chain
        } else if blk <= 253 {
            (blk - 1) as u16 // Directory chain: 253 -> 252 -> ... -> 241
        } else {
            0xFFFA // FAT (254) and Root (255) allocated single blocks
        };
        let off = fat + blk * 2;
        flash[off..off + 2].copy_from_slice(&entry.to_le_bytes());
    }
}

/// Returns `true` if `flash` already carries a valid Dreamcast VMU root signature.
#[must_use]
pub fn is_vmu_formatted(flash: &[u8]) -> bool {
    if flash.len() < VMU_FLASH_SIZE {
        return false;
    }
    let root = (VMU_ROOT_BLOCK as usize) * VMU_BLOCK_SIZE;
    flash[root..root + 16].iter().all(|&b| b == 0x55)
}

/// Visual Memory Unit (VMU) state: 128 KiB flash + 48x32 monochrome LCD + Clock.
#[derive(Clone, Debug)]
pub struct Vmu {
    /// Whether this VMU is physically inserted in its expansion slot.
    pub present: bool,
    /// 128 KiB flash storage (`256` blocks x `512` bytes), persisted outside savestates.
    pub flash: Vec<u8>,
    /// Dirty flag set on flash writes so `apps/dcemu` can debounce saves to disk.
    pub flash_dirty: bool,
    /// Latest 48x32 1-bit LCD bitmap written by the game.
    pub lcd: VmuLcdFrame,
    /// Pending 512-byte block write staging buffer (4 phases x 128 bytes).
    write_buf: [u8; VMU_BLOCK_SIZE],
    /// Block index targeted by the in-progress multi-phase `BWRITE`.
    write_block: u16,
    /// Bitmask of received write phases (`0..4`).
    write_phase_mask: u8,
}

impl Vmu {
    /// Creates a new VMU initialized with a clean formatted 128 KiB VMS filesystem.
    #[must_use]
    pub fn new(present: bool) -> Self {
        let mut flash = vec![0u8; VMU_FLASH_SIZE];
        format_vmu_flash(&mut flash);
        Self {
            present,
            flash,
            flash_dirty: false,
            lcd: VmuLcdFrame::default(),
            write_buf: [0; VMU_BLOCK_SIZE],
            write_block: 0,
            write_phase_mask: 0,
        }
    }

    /// Resets the transient multi-phase `BWRITE` staging buffer without touching
    /// persistent 128 KiB VMU flash.
    pub fn reset_write_buffer(&mut self) {
        self.write_buf = [0; VMU_BLOCK_SIZE];
        self.write_block = 0;
        self.write_phase_mask = 0;
    }

    /// Serializes or restores the transient multi-phase `BWRITE` staging buffer
    /// (`MAPL` v2+; persistent 128 KiB flash stays outside savestates per Commandment 6).
    pub fn state_write_buffer(&mut self, io: &mut StateIo) {
        self.write_buf.state(io);
        self.write_block.state(io);
        self.write_phase_mask.state(io);
    }

    /// Replaces the VMU flash image (used when loading persistent saves from disk).
    /// Auto-formats blank images so games never encounter an unformatted card.
    pub fn load_flash(&mut self, data: &[u8]) {
        let len = data.len().min(VMU_FLASH_SIZE);
        self.flash[..len].copy_from_slice(&data[..len]);
        if len < VMU_FLASH_SIZE {
            self.flash[len..].fill(0);
        }
        if !is_vmu_formatted(&self.flash) {
            let all_blank = self.flash.iter().all(|&b| b == 0x00 || b == 0xFF);
            if all_blank {
                format_vmu_flash(&mut self.flash);
            }
        }
        self.flash_dirty = false;
    }

    /// Returns the Maple `DEVINFO` descriptor for this VMU.
    #[must_use]
    pub const fn device_info() -> DeviceInfo {
        // Functions: Clock (0x08) | LCD (0x04) | Memcard (0x02) = 0x0E BE.
        // `function_data` is ordered MSB-to-LSB of BE function bits, each stored as
        // a big-endian 32-bit word on the Maple wire (`.to_be()` converts BE value to LE u32):
        // [0] Clock:   0x7E7E_0000 BE
        // [1] LCD:     0x0005_1000 BE (PT=0, BB=5 -> 192B = 48x32/8, WA=1, RA=0)
        // [2] Memcard: 0x000F_4100 BE (PT=0, BB=15 -> 512B/block, WA=4, RA=1)
        DeviceInfo {
            functions: func::MEMCARD | func::LCD | func::CLOCK,
            function_data: [0x7E7E_0000u32.to_be(), 0x0005_1000u32.to_be(), 0x000F_4100u32.to_be()],
            area_code: 0xFF,
            connector_direction: 0,
            product_name: "Visual Memory",
            product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
            standby_power: 0x007C,
            max_power: 0x0082,
        }
    }

    /// Handles a Maple command packet addressed to this VMU.
    pub fn handle_command(&mut self, command: u8, params: &[u32], reply: &mut Vec<u32>) -> u8 {
        match command {
            cmd::DEVINFO => {
                Self::device_info().write_words(reply);
                cmd::DEVINFO_RESP
            }
            cmd::ALLINFO => {
                Self::device_info().write_words(reply);
                cmd::ALLINFO_RESP
            }
            cmd::RESET | cmd::SHUTDOWN => {
                self.write_phase_mask = 0;
                cmd::ACK
            }
            cmd::GETMINFO => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::MEMCARD {
                    // 24-byte memory info structure (6 LE words after function word):
                    // total_blocks=255 (max idx), partition=0, root=255, fat=254,
                    // fat_size=1, dir=253, dir_size=13, icon=0, data_size=200,
                    // game_size=0, reserved=0.
                    reply.push(func::MEMCARD);
                    reply.push(u32::from(255u16) | (u32::from(0u16) << 16));
                    reply.push(u32::from(VMU_ROOT_BLOCK) | (u32::from(VMU_FAT_BLOCK) << 16));
                    reply.push(u32::from(1u16) | (u32::from(VMU_DIR_BLOCK) << 16));
                    reply.push(u32::from(VMU_DIR_SIZE) | (u32::from(0u16) << 16));
                    reply.push(u32::from(VMU_USER_BLOCKS) | (u32::from(0u16) << 16));
                    reply.push(0x001F_0000);
                    cmd::DATA_TRANSFER
                } else if req_func == func::LCD {
                    // 48x32 (width-1=47, height-1=31), 1bpp monochrome, HV/contrast byte 0x02
                    // (standard 0x0210_1F2F descriptor expected by WinCE MAPLEDEV.dll).
                    reply.push(func::LCD);
                    reply.push(u32::from_le_bytes([47, 31, 0x10, 0x02]));
                    cmd::DATA_TRANSFER
                } else {
                    cmd::BAD_FUNC
                }
            }
            cmd::BREAD => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func != func::MEMCARD || params.len() < 2 {
                    return cmd::BAD_FUNC;
                }
                let pt_word = params[1];
                let block = u16::from_be((pt_word >> 16) as u16) as usize;
                if block >= VMU_TOTAL_BLOCKS {
                    return cmd::FILE_ERR;
                }
                let base = block * VMU_BLOCK_SIZE;
                reply.push(func::MEMCARD);
                reply.push(pt_word);
                for chunk in self.flash[base..base + VMU_BLOCK_SIZE].as_chunks::<4>().0 {
                    reply.push(u32::from_le_bytes(*chunk));
                }
                cmd::DATA_TRANSFER
            }
            cmd::BWRITE => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::MEMCARD {
                    if params.len() < 2 {
                        return cmd::BAD_FUNC;
                    }
                    let pt_word = params[1];
                    let phase = ((pt_word >> 8) & 0xFF) as usize;
                    let block = u16::from_be((pt_word >> 16) as u16);
                    if (block as usize) >= VMU_TOTAL_BLOCKS || phase >= 4 {
                        return cmd::FILE_ERR;
                    }
                    let data_words = &params[2..];
                    let phase_off = phase * 128;
                    if phase == 0 {
                        let base = (block as usize) * VMU_BLOCK_SIZE;
                        self.write_buf.copy_from_slice(&self.flash[base..base + VMU_BLOCK_SIZE]);
                        self.write_block = block;
                        self.write_phase_mask = 0;
                    }
                    for (i, &word) in data_words.iter().take(32).enumerate() {
                        let dst = phase_off + i * 4;
                        self.write_buf[dst..dst + 4].copy_from_slice(&word.to_le_bytes());
                    }
                    self.write_phase_mask |= 1 << phase;
                    // Commit directly to flash on phase 3 (or if 128-word full block sent).
                    if data_words.len() >= 128 {
                        let base = (block as usize) * VMU_BLOCK_SIZE;
                        for (i, &word) in data_words.iter().take(128).enumerate() {
                            let dst = base + i * 4;
                            self.flash[dst..dst + 4].copy_from_slice(&word.to_le_bytes());
                        }
                        self.flash_dirty = true;
                        self.write_phase_mask = 0;
                    } else if phase == 3 {
                        let base = (self.write_block as usize) * VMU_BLOCK_SIZE;
                        self.flash[base..base + VMU_BLOCK_SIZE].copy_from_slice(&self.write_buf);
                        self.flash_dirty = true;
                    }
                    cmd::ACK
                } else if req_func == func::LCD {
                    // 48x32 monochrome LCD write: word 1 = partition/phase/block,
                    // words 2..50 = 48 words (192 bytes) of 1bpp bitmap.
                    if params.len() >= 2 {
                        let pixels = &params[2..];
                        for (i, &word) in pixels.iter().take(48).enumerate() {
                            let dst = i * 4;
                            self.lcd.pixels[dst..dst + 4].copy_from_slice(&word.to_le_bytes());
                        }
                        self.lcd.revision = self.lcd.revision.wrapping_add(1);
                    }
                    cmd::ACK
                } else {
                    cmd::BAD_FUNC
                }
            }
            cmd::BSYNC => {
                // Commit staged block buffer if any phases were buffered.
                if self.write_phase_mask != 0 && (self.write_block as usize) < VMU_TOTAL_BLOCKS {
                    let base = (self.write_block as usize) * VMU_BLOCK_SIZE;
                    self.flash[base..base + VMU_BLOCK_SIZE].copy_from_slice(&self.write_buf);
                    self.flash_dirty = true;
                    self.write_phase_mask = 0;
                }
                cmd::ACK
            }
            cmd::GETCOND => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::CLOCK {
                    // Return valid clock/button condition word (no VMU buttons pressed).
                    reply.push(func::CLOCK);
                    reply.push(0xFFFF_FFFF);
                    cmd::DATA_TRANSFER
                } else if req_func == func::LCD {
                    reply.push(func::LCD);
                    reply.push(0);
                    cmd::DATA_TRANSFER
                } else {
                    cmd::BAD_FUNC
                }
            }
            cmd::SETCOND => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::CLOCK || req_func == func::LCD {
                    cmd::ACK
                } else {
                    cmd::BAD_FUNC
                }
            }
            _ => cmd::BAD_CMD,
        }
    }
}
