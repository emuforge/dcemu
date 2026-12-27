//! Sega Dreamcast Maple Bus wire protocol constants and `deviceinfo` builder.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/maplebus.html`) and KallistiOS
//! `dc/maple.h` (public non-GPL documentation, facts only).

/// Maple command and response codes.
pub mod cmd {
    /// Request 112-byte device info (`DEVINFO`).
    pub const DEVINFO: u8 = 0x01;
    /// Request extended device info (`ALLINFO`).
    pub const ALLINFO: u8 = 0x02;
    /// Reset peripheral (`RESET`).
    pub const RESET: u8 = 0x03;
    /// Shutdown peripheral (`SHUTDOWN`).
    pub const SHUTDOWN: u8 = 0x04;
    /// Response to `DEVINFO` (28 words = 112 bytes).
    pub const DEVINFO_RESP: u8 = 0x05;
    /// Response to `ALLINFO`.
    pub const ALLINFO_RESP: u8 = 0x06;
    /// Command acknowledged (`ACK`).
    pub const ACK: u8 = 0x07;
    /// Data transfer response (`DATA_TRANSFER`).
    pub const DATA_TRANSFER: u8 = 0x08;
    /// Query peripheral condition (`GETCOND`).
    pub const GETCOND: u8 = 0x09;
    /// Query memory card partition info (`GETMINFO`).
    pub const GETMINFO: u8 = 0x0A;
    /// Read 512-byte memory block (`BREAD`).
    pub const BREAD: u8 = 0x0B;
    /// Write memory block phase or LCD bitmap (`BWRITE`).
    pub const BWRITE: u8 = 0x0C;
    /// Commit / sync block write (`BSYNC` / `GETLASTERROR`).
    pub const BSYNC: u8 = 0x0D;
    /// Set peripheral condition (`SETCOND`).
    pub const SETCOND: u8 = 0x0E;
    /// Unsupported command (`BAD_CMD`).
    pub const BAD_CMD: u8 = 0xFC;
    /// Unsupported function (`BAD_FUNC`).
    pub const BAD_FUNC: u8 = 0xFD;
    /// Resend request (`RESEND`).
    pub const RESEND: u8 = 0xFE;
    /// File error or no response (`FILE_ERR`).
    pub const FILE_ERR: u8 = 0xFF;
}

/// Maple function codes in little-endian SH-4 `u32` word representation
/// (equivalent to big-endian wire values `0x0000_0001`, `0x0000_0002`, etc.).
pub mod func {
    /// Standard Dreamcast Controller (`0x0000_0001` BE).
    pub const CONTROLLER: u32 = 0x0000_0001u32.to_be();
    /// VMU 128 KiB Memory Card (`0x0000_0002` BE).
    pub const MEMCARD: u32 = 0x0000_0002u32.to_be();
    /// VMU 48x32 Monochrome LCD (`0x0000_0004` BE).
    pub const LCD: u32 = 0x0000_0004u32.to_be();
    /// VMU Clock / Timer / Beep (`0x0000_0008` BE).
    pub const CLOCK: u32 = 0x0000_0008u32.to_be();
    /// Microphone (`0x0000_0010` BE).
    pub const MICROPHONE: u32 = 0x0000_0010u32.to_be();
    /// AR Gun (`0x0000_0020` BE).
    pub const AR_GUN: u32 = 0x0000_0020u32.to_be();
    /// Keyboard (`0x0000_0040` BE).
    pub const KEYBOARD: u32 = 0x0000_0040u32.to_be();
    /// Light Gun (`0x0000_0080` BE).
    pub const LIGHTGUN: u32 = 0x0000_0080u32.to_be();
    /// Puru Puru / Jump Pack vibration motor (`0x0000_0100` BE).
    pub const PURUPURU: u32 = 0x0000_0100u32.to_be();
    /// Mouse (`0x0000_0200` BE).
    pub const MOUSE: u32 = 0x0000_0200u32.to_be();
}

/// 112-byte (28-word) Maple `DEVINFO_RESP` descriptor.
#[derive(Clone, Copy, Debug)]
pub struct DeviceInfo {
    /// Supported function bitmask (LE wire word, e.g. `func::CONTROLLER`).
    pub functions: u32,
    /// Per-function capability words ordered from highest set bit in BE `functions`
    /// down to lowest set bit.
    pub function_data: [u32; 3],
    /// Region code (`0xFF` = worldwide).
    pub area_code: u8,
    /// Connector direction (`0` = top, `1` = bottom).
    pub connector_direction: u8,
    /// Product name (30 ASCII bytes, space-padded).
    pub product_name: &'static str,
    /// License string (60 ASCII bytes, space-padded).
    pub product_license: &'static str,
    /// Standby power consumption (in 0.1 mA units).
    pub standby_power: u16,
    /// Maximum power consumption (in 0.1 mA units).
    pub max_power: u16,
}

impl DeviceInfo {
    /// Appends the 28 little-endian `u32` words of this descriptor to `out`.
    pub fn write_words(&self, out: &mut Vec<u32>) {
        let mut raw = [0u8; 112];
        raw[0..4].copy_from_slice(&self.functions.to_le_bytes());
        raw[4..8].copy_from_slice(&self.function_data[0].to_le_bytes());
        raw[8..12].copy_from_slice(&self.function_data[1].to_le_bytes());
        raw[12..16].copy_from_slice(&self.function_data[2].to_le_bytes());
        raw[16] = self.area_code;
        raw[17] = self.connector_direction;

        raw[18..48].fill(b' ');
        let name_bytes = self.product_name.as_bytes();
        let nlen = name_bytes.len().min(30);
        raw[18..18 + nlen].copy_from_slice(&name_bytes[..nlen]);

        raw[48..108].fill(b' ');
        let lic_bytes = self.product_license.as_bytes();
        let llen = lic_bytes.len().min(60);
        raw[48..48 + llen].copy_from_slice(&lic_bytes[..llen]);

        raw[108..110].copy_from_slice(&self.standby_power.to_le_bytes());
        raw[110..112].copy_from_slice(&self.max_power.to_le_bytes());

        for chunk in raw.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes(*chunk));
        }
    }
}
