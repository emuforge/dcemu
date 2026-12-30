//! Dreamcast 128 KiB FlashROM clean factory and user settings initializer.
//!
//! Populates all five non-sequential physical partitions (`P4`=`0x00000`,
//! `P3`=`0x10000`, `P1`=`0x18000`, `P0`=`0x1A000`, `P2`=`0x1C000`) with
//! valid `"KATANA_FLASH____"` headers, factory region/language/broadcast
//! bytes, and a valid `0x0005` System Configuration block carrying an
//! inverted CRC-16-CCITT checksum.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/flashrom.html`, facts only).

use dc_bus::config::{Broadcast, CableType, Language, Region};
use dc_bus::map::FLASH_SIZE;

/// Non-sequential physical `(start, size)` bounds for FlashROM partitions `0..=4`.
pub const FLASH_PARTITIONS: [(u32, u32); 5] = [
    (0x0001_A000, 0x0000_2000), // P0: 8 KiB factory RO
    (0x0001_8000, 0x0000_2000), // P1: 8 KiB reserved
    (0x0001_C000, 0x0000_4000), // P2: 16 KiB system settings (RW)
    (0x0001_0000, 0x0000_8000), // P3: 32 KiB game/ISP backup (RW)
    (0x0000_0000, 0x0001_0000), // P4: 64 KiB system-local/ISP (RW)
];

/// Magic header string for logical block 0 of block-allocated FlashROM partitions.
pub const KATANA_FLASH_MAGIC: &[u8; 16] = b"KATANA_FLASH____";

/// Computes Dreamcast FlashROM inverted CRC-16-CCITT (`poly = 0x1021`,
/// `init = 0xFFFF`, output bitwise inverted `(!n) & 0xFFFF`).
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

/// Initializes a 128 KiB FlashROM buffer with clean, valid Dreamcast factory
/// and user system settings partitions. Zero Sega ROM bytes are used.
pub fn init_clean_flash(
    flash: &mut [u8],
    region: Region,
    broadcast: Broadcast,
    _cable: CableType,
    language: Language,
) {
    if flash.len() < FLASH_SIZE {
        return;
    }
    flash[..FLASH_SIZE].fill(0xFF);

    // Partition 1 (0x18000, 8 KiB): reserved zeroed region.
    flash[0x18000..0x1A000].fill(0x00);

    // Partition 0 (0x1A000, 8 KiB): factory read-only settings.
    let region_ascii = match region {
        Region::Japan => b'0',
        Region::Auto | Region::Usa => b'1',
        Region::Europe => b'2',
    };
    let lang_ascii = b'0' + (language as u8);
    let broadcast_ascii = match (broadcast, region) {
        (Broadcast::Ntsc, _) | (Broadcast::Auto, Region::Japan | Region::Usa | Region::Auto) => {
            b'0'
        }
        (Broadcast::Pal, _) | (Broadcast::Auto, Region::Europe) => b'1',
        (Broadcast::Pal60, _) => b'2',
    };

    let p0 = 0x1A000usize;
    flash[p0..p0 + 5].copy_from_slice(&[b'0', b'0', region_ascii, lang_ascii, broadcast_ascii]);
    // Clean deterministic 8-byte console ID at P0 + 0x56 (used by SYSINFO_INIT).
    // Leave P0 + 0x5E..0x60 erased (`0xFF, 0xFF`) like retail FlashROM: Katana
    // `sySysInfoInit` treats non-`0xFFFF` bytes here as an override for `0x8C00_0070..0x72`.
    flash[p0 + 0x56..p0 + 0x5E].copy_from_slice(&[0x00, 0x00, 0x44, 0x43, 0x45, 0x4D, 0x55, 0x01]);
    // Secondary factory copy at P0 + 0xA0.
    flash[p0 + 0xA0..p0 + 0xA5].copy_from_slice(&[
        b'0',
        b'0',
        region_ascii,
        lang_ascii,
        broadcast_ascii,
    ]);

    // Initialize block-allocated partitions P2, P3, P4 with header block 0.
    for &(part_num, (start, size)) in
        &[(2u8, FLASH_PARTITIONS[2]), (3u8, FLASH_PARTITIONS[3]), (4u8, FLASH_PARTITIONS[4])]
    {
        let base = start as usize;
        flash[base..base + 16].copy_from_slice(KATANA_FLASH_MAGIC);
        flash[base + 16] = part_num;
        flash[base + 17] = 0x00; // version
        // Allocation bitmap sits in the final blocks of the partition (all 0xFF = free).
        let _ = size;
    }

    // Partition 2 (0x1C000, 16 KiB = 256 logical blocks of 64 bytes):
    // Write logical block 1 (offset 0x1C040): System Configuration (block_id = 0x0005).
    // The 60-byte payload starts at blk[2..62]; its first 8 bytes (blk[2..10])
    // are cached by the Boot ROM and Katana `syCfg` at `0x8C00_0078..0x8C00_0080`:
    //   blk[2..6] (payload +0..4, 0x8C00_0078..7C): time offset (0)
    //   blk[6]    (payload +4,    0x8C00_007C):    reserved / time flag (0)
    //   blk[7]    (payload +5,    0x8C00_007D):    language (0=JP, 1=EN, 2=DE, 3=FR, 4=ES, 5=IT)
    //   blk[8]    (payload +6,    0x8C00_007E):    audio mode (0=Stereo, 1=Mono)
    //   blk[9]    (payload +7,    0x8C00_007F):    auto-start (0=On, 1=Off)
    let p2_blk1 = 0x1C000 + 64;
    let mut blk = [0u8; 64];
    blk[0..2].copy_from_slice(&0x0005u16.to_le_bytes()); // block_id = SYSCONFIG
    blk[2..6].copy_from_slice(&1_543_276_800u32.to_le_bytes()); // valid saved timestamp (1998-11-27)
    blk[7] = language as u8;
    blk[8] = 0; // Stereo
    blk[9] = 0; // Auto-start On
    let crc = flash_crc16(&blk[0..62]);
    blk[62..64].copy_from_slice(&crc.to_le_bytes());
    flash[p2_blk1..p2_blk1 + 64].copy_from_slice(&blk);

    // Mark logical block 1 (bitmap index 0) as allocated (MSB bit 7 = 0, i.e., 0x7F)
    // in P2's allocation bitmap at the last 64-byte block of P2 (0x1FFC0).
    let p2_bitmap = 0x1C000 + 0x4000 - 64;
    flash[p2_bitmap] = 0x7F;
}

/// Seeds a clean 4-block PlayLog entry in FlashROM Partition 3 (`0x10000`,
/// physical blocks `1..=4`, `block_id = 24..=27`) for `product_code_10`
/// (`IP.BIN` bytes `0x40..0x4A`, space-padded to 10 ASCII bytes), matching
/// what the Dreamcast Boot ROM writes before launching `1ST_READ.BIN`.
///
/// Titles using Sega's PlayLog library (such as *Cardcaptor Sakura: Tomoyo no
/// Video Daisakusen*) scan Partition 3 for their own product code and verify
/// both the combined payload CRC-16-CCITT (`combined[2..112]` at `[112..114]`)
/// and each 64-byte logical block's CRC-16-CCITT (`blk[0..62]` at `[62..64]`).
pub fn seed_playlog_entry(flash: &mut [u8], product_code_10: &[u8]) {
    if flash.len() < FLASH_SIZE {
        return;
    }
    let mut combined = [0u8; 240];
    combined[2..12].fill(b' ');
    let copy_len = product_code_10.len().min(10);
    combined[2..2 + copy_len].copy_from_slice(&product_code_10[..copy_len]);
    let payload_crc = flash_crc16(&combined[2..112]);
    combined[112..114].copy_from_slice(&payload_crc.to_le_bytes());

    let p3_base = FLASH_PARTITIONS[3].0 as usize; // 0x10000
    for i in 0..4usize {
        let mut blk = [0u8; 64];
        blk[0..2].copy_from_slice(&(24u16 + i as u16).to_le_bytes());
        blk[2..62].copy_from_slice(&combined[i * 60..(i + 1) * 60]);
        let blk_crc = flash_crc16(&blk[0..62]);
        blk[62..64].copy_from_slice(&blk_crc.to_le_bytes());
        let dst = p3_base + (i + 1) * 64;
        flash[dst..dst + 64].copy_from_slice(&blk);
    }

    // Mark physical blocks 1..=4 (bitmap indices 0..=3, MSB-first) as allocated
    // in Partition 3's allocation bitmap at the final 64-byte block (0x17FC0).
    let p3_bitmap = p3_base + FLASH_PARTITIONS[3].1 as usize - 64;
    flash[p3_bitmap] = 0x0F;
}
