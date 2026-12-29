//! Sega Packet Interface (SPI) 12-byte command definitions, Dreamcast 408-byte
//! TOC encoding, session descriptor formatting, sector mask extraction, and
//! subcode builders.
//!
//! Reference: Public ATA/ATAPI-4 (ANSI NCITS 317-1998), ECMA-130, and public
//! Dreamcast GD-ROM command documentation (`mc.pp.se/dc/`, `dreamcast.wiki`,
//! KallistiOS `dc/cdrom.h` hardware facts only).

use dc_bus::traits::{DiscKind, DiscSource, TrackEntry};

/// ATA Status register bit flags (`0x005F_7018` / `0x005F_709C`).
pub mod status {
    /// Controller is busy executing a command.
    pub const BSY: u8 = 1 << 7;
    /// Drive is ready to accept commands.
    pub const DRDY: u8 = 1 << 6;
    /// Drive fault.
    pub const DF: u8 = 1 << 5;
    /// Drive seek complete.
    pub const DSC: u8 = 1 << 4;
    /// Data request: PIO / packet FIFO ready for transfer.
    pub const DRQ: u8 = 1 << 3;
    /// Corrected data.
    pub const CORR: u8 = 1 << 2;
    /// Index pulse.
    pub const IDX: u8 = 1 << 1;
    /// Error / check condition occurred.
    pub const CHECK: u8 = 1 << 0;
}

/// ATA Interrupt Reason register bit flags (`0x005F_7088`).
pub mod int_reason {
    /// Command/Data bit (`1` = Command/Status, `0` = Data).
    pub const COD: u8 = 1 << 0;
    /// Input/Output direction (`1` = Device -> Host, `0` = Host -> Device).
    pub const IO: u8 = 1 << 1;
    /// Ready to receive a 12-byte SPI command packet (`CoD=1, IO=0`).
    pub const PACKET_WAIT: u8 = COD;
    /// Ready for PIO data read from drive (`CoD=0, IO=1`).
    pub const PIO_READ: u8 = IO;
    /// Ready for PIO data write to drive (`CoD=0, IO=0`).
    pub const PIO_WRITE: u8 = 0;
    /// Command completed (`CoD=1, IO=1`).
    pub const COMPLETE: u8 = COD | IO;
}

/// GD-ROM drive states reported in `SECT_NUM[3:0]` and `REQ_STAT[0]`.
pub mod drive_state {
    /// Drive is busy executing a seek/read/spin-up.
    pub const BUSY: u8 = 0x00;
    /// Drive is paused on a sector.
    pub const PAUSE: u8 = 0x01;
    /// Drive is in standby (disc stopped).
    pub const STANDBY: u8 = 0x02;
    /// Drive is playing CD-DA audio.
    pub const PLAY: u8 = 0x03;
    /// Drive is seeking.
    pub const SEEK: u8 = 0x04;
    /// Drive is scanning audio.
    pub const SCAN: u8 = 0x05;
    /// Disc tray / lid is open.
    pub const OPEN: u8 = 0x06;
    /// No disc is inserted.
    pub const NO_DISC: u8 = 0x07;
    /// Drive is retrying a read.
    pub const RETRY: u8 = 0x08;
    /// Drive error state.
    pub const ERROR: u8 = 0x09;
}

/// ATA command bytes written to `0x005F_709C`.
pub mod ata_cmd {
    /// No operation.
    pub const NOP: u8 = 0x00;
    /// Device soft reset.
    pub const SOFT_RESET: u8 = 0x08;
    /// Execute a 12-byte SPI packet command.
    pub const PACKET: u8 = 0xA0;
    /// Identify packet device (returns 512 bytes).
    pub const IDENTIFY_PACKET: u8 = 0xA1;
    /// Set transfer features (e.g., MWDMA mode 2).
    pub const SET_FEATURES: u8 = 0xEF;
}

/// Sega Packet Interface (SPI) 12-byte command opcodes.
pub mod spi_cmd {
    /// Test unit ready.
    pub const TEST_UNIT: u8 = 0x00;
    /// Request drive status (10 bytes).
    pub const REQ_STAT: u8 = 0x10;
    /// Request drive mode / firmware info.
    pub const REQ_MODE: u8 = 0x11;
    /// Set drive mode / sector parameters.
    pub const SET_MODE: u8 = 0x12;
    /// Request sense / error block (10 bytes).
    pub const REQ_ERROR: u8 = 0x13;
    /// Read 408-byte Table of Contents (SD or HD area).
    pub const GET_TOC: u8 = 0x14;
    /// Request session info (6 bytes).
    pub const REQ_SES: u8 = 0x15;
    /// Start CD-DA audio playback.
    pub const CD_PLAY: u8 = 0x20;
    /// Seek / pause / stop drive.
    pub const CD_SEEK: u8 = 0x21;
    /// Fast-forward / rewind audio scan.
    pub const CD_SCAN: u8 = 0x22;
    /// Read disc sectors (PIO or GD-DMA).
    pub const CD_READ: u8 = 0x30;
    /// Alternate read / subcode read (`GET_SCD` at `0x40`).
    pub const GET_SCD: u8 = 0x40;
    /// Security handshake check (`CHK_SECU`).
    pub const CHK_SECU: u8 = 0x70;
    /// Security ring / TOC auth read (`READ_SECU`).
    pub const READ_SECU: u8 = 0x71;
}

/// Sense error keys returned in `ERROR[7:4]` and `REQ_ERROR`.
pub mod sense {
    /// No error.
    pub const NO_SENSE: u8 = 0x00;
    /// Drive not ready (no disc / lid open).
    pub const NOT_READY: u8 = 0x02;
    /// Medium read error.
    pub const MEDIUM_ERROR: u8 = 0x03;
    /// Illegal command or parameter.
    pub const ILLEGAL_REQUEST: u8 = 0x05;
    /// Unit attention (disc changed / lid closed).
    pub const UNIT_ATTENTION: u8 = 0x06;
}

/// Structured sense error produced by an SPI command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenseError {
    /// 4-bit SCSI/SPI Sense Key (`0x00..=0x0F`).
    pub key: u8,
    /// Additional Sense Code (`ASC`).
    pub asc: u8,
    /// Additional Sense Code Qualifier (`ASCQ`).
    pub ascq: u8,
}

impl SenseError {
    /// Creates a new sense error tuple.
    #[must_use]
    pub const fn new(key: u8, asc: u8, ascq: u8) -> Self {
        Self { key, asc, ascq }
    }
}

/// Reads a 24-bit big-endian integer from three packet bytes.
#[inline]
#[must_use]
pub const fn be24(b0: u8, b1: u8, b2: u8) -> u32 {
    ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32)
}

/// Converts binary (minutes, seconds, frames) into a Frame Address Data (`FAD`).
#[inline]
#[must_use]
pub const fn msf_to_fad(m: u8, s: u8, f: u8) -> u32 {
    ((m as u32) * 60 + (s as u32)) * 75 + (f as u32)
}

/// Converts a [`DiscKind`] to the 4-bit disc format nibble reported in `SECT_NUM[7:4]`
/// and `REQ_STAT[1][7:4]`.
#[must_use]
pub const fn disc_format_nibble(kind: DiscKind) -> u8 {
    match kind {
        DiscKind::CdDa | DiscKind::None => 0x0,
        DiscKind::CdRom => 0x2, // CD-ROM XA / MIL-CD
        DiscKind::GdRom => 0x8, // GD-ROM
    }
}

/// Returns the `(ctrl << 4) | adr` byte for a track (`0x41` data, `0x01` audio).
#[inline]
#[must_use]
pub const fn track_ctrl_adr(track: &TrackEntry) -> u8 {
    if track.is_data { 0x41 } else { 0x01 }
}

/// Builds the 408-byte big-endian Dreamcast TOC for `area` (`0` = Single-Density / CD,
/// `1` = High-Density GD-ROM).
///
/// Layout (102 x 4-byte entries):
/// - Entries `0..99`: Track 1..=99 (`[ctrl_adr, fad_hi, fad_mid, fad_lo]` or `0xFFFF_FFFF`)
/// - Entry `99`: Start Track (`[ctrl_adr, first_track, 0, 0]`)
/// - Entry `100`: End Track (`[ctrl_adr, last_track, 0, 0]`)
/// - Entry `101`: Lead-Out (`[ctrl_adr, leadout_hi, leadout_mid, leadout_lo]`)
///
/// # Errors
/// Returns `SenseError` (`ILLEGAL_REQUEST`) if `area == 1` is requested on a non-GD-ROM
/// disc or if the requested area contains no tracks.
pub fn build_toc(disc: &dyn DiscSource, area: u8) -> Result<[u8; 408], SenseError> {
    let want_hd = (area & 1) != 0;
    if want_hd && disc.kind() != DiscKind::GdRom {
        return Err(SenseError::new(sense::ILLEGAL_REQUEST, 0x24, 0x00));
    }

    let area_tracks: Vec<TrackEntry> =
        disc.tracks().iter().copied().filter(|t| t.high_density == want_hd).collect();
    let (Some(first), Some(last)) = (area_tracks.first(), area_tracks.last()) else {
        return Err(SenseError::new(sense::ILLEGAL_REQUEST, 0x24, 0x00));
    };

    let mut toc = [0xFFu8; 408];
    for t in &area_tracks {
        if (1..=99).contains(&t.number) {
            let slot = usize::from(t.number - 1) * 4;
            let fad = t.start_fad;
            toc[slot] = track_ctrl_adr(t);
            toc[slot + 1] = ((fad >> 16) & 0xFF) as u8;
            toc[slot + 2] = ((fad >> 8) & 0xFF) as u8;
            toc[slot + 3] = (fad & 0xFF) as u8;
        }
    }

    // Entry 99: Start track
    toc[396] = track_ctrl_adr(first);
    toc[397] = first.number;
    toc[398] = 0;
    toc[399] = 0;

    // Entry 100: End track
    toc[400] = track_ctrl_adr(last);
    toc[401] = last.number;
    toc[402] = 0;
    toc[403] = 0;

    // Entry 101: Lead-out FAD
    let leadout = if want_hd { last.end_fad.max(549_300) } else { last.end_fad };
    toc[404] = track_ctrl_adr(last);
    toc[405] = ((leadout >> 16) & 0xFF) as u8;
    toc[406] = ((leadout >> 8) & 0xFF) as u8;
    toc[407] = (leadout & 0xFF) as u8;

    Ok(toc)
}

/// Builds the 6-byte `REQ_SES` (`0x15`) response for `session`.
///
/// - `session == 0`: total session count and total disc lead-out FAD.
/// - `session == 1..=N`: first track and start FAD of that session.
///
/// # Errors
/// Returns `SenseError` (`ILLEGAL_REQUEST`) when `session` exceeds the disc's session count.
pub fn build_session_info(
    disc: &dyn DiscSource,
    session: u8,
    state: u8,
) -> Result<[u8; 6], SenseError> {
    let tracks = disc.tracks();
    if tracks.is_empty() {
        return Err(SenseError::new(sense::NOT_READY, 0x3A, 0x00));
    }

    // Partition tracks into sessions:
    // - GD-ROM: Session 1 = SD tracks, Session 2 = HD tracks.
    // - Multi-session CD/MIL-CD: split whenever a gap > 1000 sectors exists between tracks.
    let mut sessions: Vec<(u8, u32, u32)> = Vec::new();
    let mut cur_first = tracks[0].number;
    let mut cur_start = tracks[0].start_fad;
    let mut prev_end = tracks[0].end_fad;
    let mut prev_hd = tracks[0].high_density;

    for t in &tracks[1..] {
        let new_session = t.high_density != prev_hd || t.start_fad.saturating_sub(prev_end) > 1000;
        if new_session {
            sessions.push((cur_first, cur_start, prev_end));
            cur_first = t.number;
            cur_start = t.start_fad;
        }
        prev_end = t.end_fad;
        prev_hd = t.high_density;
    }
    sessions.push((cur_first, cur_start, prev_end));

    let (track_or_count, fad) = if session == 0 {
        let leadout = sessions.last().map_or(150, |s| s.2);
        let leadout = if disc.kind() == DiscKind::GdRom { leadout.max(549_300) } else { leadout };
        (sessions.len() as u8, leadout)
    } else {
        let idx = usize::from(session - 1);
        let Some(&(first_track, start_fad, _)) = sessions.get(idx) else {
            return Err(SenseError::new(sense::ILLEGAL_REQUEST, 0x24, 0x00));
        };
        (first_track, start_fad)
    };

    Ok([
        state,
        0x00,
        track_or_count,
        ((fad >> 16) & 0xFF) as u8,
        ((fad >> 8) & 0xFF) as u8,
        (fad & 0xFF) as u8,
    ])
}

/// Extracts the requested byte fields of a raw 2,352-byte sector according to `CD_READ`
/// `expected_sec_type` (`pkt[1][3:1]`) and `data_select` (`pkt[1][7:4]`).
///
/// Bit layout of `data_select` (`pkt[1][7:4]`, matching Sega GD-ROM SPI and
/// `cd_read_sec_part_t >> 12`):
/// - `bit 3` (`0x8`, `pkt[1] & 0x80`): Header (4 bytes: M, S, F, Mode)
/// - `bit 2` (`0x4`, `pkt[1] & 0x40`): Mode 2 Subheader (8 bytes)
/// - `bit 1` (`0x2`, `pkt[1] & 0x20`): User data (`CDROM_READ_DATA_AREA`: 2048B Mode 1 /
///   Mode 2 Form 1, or 2324B Mode 2 Form 2)
/// - `bit 0` (`0x1`, `pkt[1] & 0x10`): Other / whole raw sector (`CDROM_READ_WHOLE_SECTOR`:
///   full 2,352-byte sector including sync and EDC/ECC)
///
/// Full raw CD-DA (`expected_sec_type == 1`), `data_select == 0xF`, or `data_select & 0x1`
/// appends all 2,352 bytes.
pub fn extract_sector_fields(
    raw: &[u8; 2352],
    expected_sec_type: u8,
    data_select: u8,
    out: &mut Vec<u8>,
) {
    // CD-DA or whole raw sector (0x10 / 0xF0: sync + header + subheader + data + EDC/ECC).
    if expected_sec_type == 1 || (data_select & 0x01) != 0 {
        out.extend_from_slice(raw);
        return;
    }

    let sel = if data_select == 0 { 0x02 } else { data_select };
    let mode = raw[15];
    let is_mode2 = matches!(expected_sec_type, 3..=5) || (expected_sec_type == 0 && mode == 2);
    let is_form2 = expected_sec_type == 5 || (is_mode2 && (raw[18] & 0x20) != 0);

    if (sel & 0x08) != 0 {
        out.extend_from_slice(&raw[12..16]);
    }
    if (sel & 0x04) != 0 && is_mode2 {
        out.extend_from_slice(&raw[16..24]);
    }
    if (sel & 0x02) != 0 {
        if is_mode2 {
            if is_form2 {
                out.extend_from_slice(&raw[24..24 + 2324]);
            } else {
                out.extend_from_slice(&raw[24..24 + 2048]);
            }
        } else {
            out.extend_from_slice(&raw[16..16 + 2048]);
        }
    }
}

/// Returns the expected byte size per sector for a `CD_READ` transfer.
#[must_use]
pub const fn sector_transfer_size(expected_sec_type: u8, data_select: u8) -> usize {
    if expected_sec_type == 1 || (data_select & 0x01) != 0 {
        return 2352;
    }
    let sel = if data_select == 0 { 0x02 } else { data_select };
    let is_mode2 = matches!(expected_sec_type, 3..=5);
    let mut size = 0usize;
    if (sel & 0x08) != 0 {
        size += 4;
    }
    if (sel & 0x04) != 0 && is_mode2 {
        size += 8;
    }
    if (sel & 0x02) != 0 {
        size += if expected_sec_type == 5 { 2324 } else { 2048 };
    }
    if size == 0 { 2048 } else { size }
}

/// Builds the `GET_SCD` (`0x40`) subcode response for the requested format (`0..=3`).
#[must_use]
pub fn build_subcode(
    disc: Option<&dyn DiscSource>,
    format: u8,
    current_fad: u32,
    audio_status: u8,
) -> Vec<u8> {
    let track = disc.and_then(|d| {
        d.tracks().iter().find(|t| current_fad >= t.start_fad && current_fad < t.end_fad).copied()
    });
    let ctrl_adr = track.as_ref().map_or(0x41, track_ctrl_adr);
    let track_num = track.map_or(1, |t| t.number);
    let rel_fad = track.map_or(0, |t| current_fad.saturating_sub(t.start_fad));

    match format & 0x0F {
        0 => {
            // Raw subcode: 4-byte header + 96-byte P-W subcode block = 100 bytes.
            let mut out = vec![0u8; 100];
            out[1] = audio_status;
            out[2] = 0x00;
            out[3] = 100;
            out
        }
        1 => {
            // Q-Subchannel: 4-byte header + 10-byte Q payload = 14 bytes.
            vec![
                0x00,
                audio_status,
                0x00,
                14,
                ctrl_adr,
                track_num,
                0x01, // index 1
                0x00,
                ((rel_fad >> 16) & 0xFF) as u8,
                ((rel_fad >> 8) & 0xFF) as u8,
                (rel_fad & 0xFF) as u8,
                ((current_fad >> 16) & 0xFF) as u8,
                ((current_fad >> 8) & 0xFF) as u8,
                (current_fad & 0xFF) as u8,
            ]
        }
        2 | 3 => {
            // Media Catalog Number (2) or ISRC (3): 24 bytes.
            let mut out = vec![0u8; 24];
            out[1] = audio_status;
            out[2] = 0x00;
            out[3] = 24;
            out
        }
        _ => vec![0x00, audio_status, 0x00, 0x04],
    }
}

/// Builds the 512-byte response for `ATA_IDENTIFY_PACKET` (`0xA1`).
#[must_use]
pub fn build_identify_packet() -> [u8; 512] {
    let mut id = [0u8; 512];
    // Word 0: ATAPI packet device (bits 15:14=10, CD-ROM 0x05 in bits 12:8, removable bit 7).
    let w0: u16 = 0x8580;
    id[0..2].copy_from_slice(&w0.to_le_bytes());

    // Helper: ATA identify strings are byte-swapped per 16-bit word.
    let write_ata_str = |buf: &mut [u8], word_offset: usize, text: &[u8]| {
        let base = word_offset * 2;
        for (i, pair) in text.chunks(2).enumerate() {
            let b0 = pair[0];
            let b1 = pair.get(1).copied().unwrap_or(b' ');
            buf[base + i * 2] = b1;
            buf[base + i * 2 + 1] = b0;
        }
    };
    write_ata_str(&mut id, 23, b"6.42    ");
    write_ata_str(&mut id, 27, b"SEGA GD-ROM DRIVE                       ");
    // Word 49: DMA supported (bit 8).
    let w49: u16 = 0x0100;
    id[98..100].copy_from_slice(&w49.to_le_bytes());
    // Word 63: Multiword DMA mode 2 supported & active.
    let w63: u16 = 0x0407;
    id[126..128].copy_from_slice(&w63.to_le_bytes());
    id
}

/// Default 128-byte drive mode/firmware table returned by `REQ_MODE` (`0x11`).
#[must_use]
pub fn default_mode_table() -> [u8; 128] {
    let mut table = [0u8; 128];
    // Default sector size 2048 (0x0800) and standard retry parameters.
    table[0x00] = 0x00;
    table[0x05] = 0xB4;
    table[0x06] = 0x19;
    table[0x08] = 0x00;
    table[0x09] = 0x08;
    table[0x0A] = 0x00;
    table[0x0B] = 0x05;
    table[0x10..0x20].copy_from_slice(b"SEGA SEGAKATANA ");
    table[0x20..0x38].copy_from_slice(b"GD-ROM DRIVE    6.42    ");
    table
}
