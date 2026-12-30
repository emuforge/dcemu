//! Sega Dreamcast G1 Bus GD-ROM optical drive (`0x005F_7000..=0x005F_709F`),
//! ATA/ATAPI-4 SPI packet state machine, GD-DMA data streaming, CD-DA 44.1 kHz
//! stereo audio playback, ISO 9660 file system reader, and `.gdi`/`.cdi`/`.chd`/
//! `.cue`/`.iso`/`.zip` disc image loading via `forge-disc`.
#![forbid(unsafe_code)]

pub mod iso9660;
pub mod spi;

use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use dc_bus::clock::{AUDIO_HZ, Cycle, SH4_HZ};
use dc_bus::config::DiscSpeed;
use dc_bus::irq::{IrqController, istext, istnrm};
use dc_bus::traits::{DiscFormat, DiscIdentity, DiscKind, DiscSource, GdromDrive, TrackEntry};
use forge_disc::{Disc, GD_HD_START_LBA, Session, Source, TrackKind, opened};
use forge_state::{StateIo, Stateful};

use crate::iso9660::{Iso9660Volume, identify_disc, sha1_hex};
use crate::spi::{
    SenseError, ata_cmd, be24, build_identify_packet, build_session_info, build_subcode, build_toc,
    default_mode_table, disc_format_nibble, drive_state, extract_sector_fields, int_reason,
    msf_to_fad, sector_transfer_size, sense, spi_cmd, status, track_ctrl_adr,
};

/// Stereo PCM frames contained in one raw 2,352-byte CD-DA sector (`2352 / 4 = 588`).
const CDDA_FRAMES_PER_SECTOR: usize = 588;

/// Approximate SH-4 cycles per sector at 12x CAV GD-ROM read speed (`~1.8 MiB/s`).
const CONSOLE_CYCLES_PER_SECTOR: u64 = 220_000;

/// Approximate SH-4 cycles per 1,000-sector seek on console hardware.
const CONSOLE_CYCLES_PER_KSECTOR_SEEK: u64 = 40_000;

/// Adapter wrapping a `forge-disc` image (`.gdi`, `.cdi`, `.chd`, Redump `.cue`,
/// `.iso`, or `.zip`) as a Dreamcast [`DiscSource`].
pub struct ForgeDiscSource {
    disc: Disc,
    tracks: Vec<TrackEntry>,
    sessions: Vec<Session>,
    /// Optional multi-session MIL-CD LBA shift restored when a Redump `CHT2` CHD
    /// omits the Orange Book Session 1->2 lead-out/lead-in gap (`(shifted_start_lba, gap)`).
    milcd_session2_shift: Option<(u32, u32)>,
}

impl ForgeDiscSource {
    /// Opens a disc image from `path` (`.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`, `.zip`, `.m3u`)
    /// via `forge_disc::opened` streaming (supporting local files, Android SAF `provide`/`provide_folder`,
    /// and remote `provide_sources` without loading whole discs into memory).
    ///
    /// # Errors
    /// Returns a player-facing error string if the image cannot be opened or validated.
    pub fn open(path: &Path) -> Result<Self, String> {
        let disc = Disc::open(path)?;
        Ok(Self::new(disc))
    }

    /// Opens a disc image through `forge_disc::opened` streaming (alias of [`Self::open`]).
    ///
    /// # Errors
    /// Returns a player-facing error string if the image cannot be opened or validated.
    pub fn open_opened(path: &Path) -> Result<Self, String> {
        Self::open(path)
    }

    /// Opens a disc image for quick header/TOC inspection through `forge_disc::opened` without
    /// unpacking an entire `.zip`.
    ///
    /// # Errors
    /// Returns a player-facing error string if the image header cannot be read.
    pub fn open_start(path: &Path) -> Result<Self, String> {
        let disc = Disc::open_start(path)?;
        Ok(Self::new(disc))
    }

    /// Opens a disc image for header/TOC inspection through `forge_disc::opened` (alias of
    /// [`Self::open_start`]).
    ///
    /// # Errors
    /// Returns a player-facing error string if the image header cannot be read.
    pub fn open_start_opened(path: &Path) -> Result<Self, String> {
        Self::open_start(path)
    }

    /// Opens a single-file streaming disc image (`.chd`, `.cdi`, or `.iso`) directly from an
    /// already-opened [`forge_disc::Source`], using `path`'s extension to select the container.
    ///
    /// # Errors
    /// Returns an error if the container format is unsupported or the image is invalid.
    pub fn open_source(path: &Path, source: Box<dyn Source>) -> Result<Self, String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let buffered: Box<dyn Source> = Box::new(BufReader::new(source));
        let disc = match ext.as_str() {
            "chd" => Disc::from_chd(buffered)?,
            "cdi" => Disc::from_cdi(buffered)?,
            "iso" => Disc::from_iso(buffered)?,
            _ => {
                return Err(format!(
                    "{}: single-stream open supports .chd, .cdi, or .iso (use open_with for .gdi/.cue)",
                    path.display()
                ));
            }
        };
        Ok(Self::new(disc))
    }

    /// Opens a disc image (`.gdi`, `.cue`, `.chd`, `.cdi`, or `.iso`) using a caller-supplied
    /// stream opener callback (given the descriptor or sibling track filename with no directory
    /// prefix), without touching the local filesystem or global `forge_disc::opened` registry.
    ///
    /// # Errors
    /// Returns an error if the descriptor/image cannot be opened or validated.
    pub fn open_with<F>(path: &Path, mut opener: F) -> Result<Self, String>
    where
        F: FnMut(&str) -> io::Result<Box<dyn Source>>,
    {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{}: missing filename", path.display()))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let disc = match ext.as_str() {
            "gdi" => {
                let mut sheet = Vec::new();
                opener(file_name)
                    .and_then(|src| src.take(1 << 20).read_to_end(&mut sheet))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Disc::from_gdi(&String::from_utf8_lossy(&sheet), |name| {
                    Ok(Box::new(BufReader::new(opener(name)?)) as Box<dyn Source>)
                })?
            }
            "cue" => {
                let mut sheet = Vec::new();
                opener(file_name)
                    .and_then(|src| src.take(1 << 20).read_to_end(&mut sheet))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Disc::from_cue(&String::from_utf8_lossy(&sheet), |name| {
                    Ok(Box::new(BufReader::new(opener(name)?)) as Box<dyn Source>)
                })?
            }
            "chd" | "cdi" | "iso" => {
                let src = opener(file_name).map_err(|e| format!("{}: {e}", path.display()))?;
                return Self::open_source(path, src);
            }
            _ => {
                return Err(format!(
                    "{}: unsupported streaming disc format (expected .gdi, .cue, .chd, .cdi, or .iso)",
                    path.display()
                ));
            }
        };
        Ok(Self::new(disc))
    }

    /// Wraps an opened [`forge_disc::Disc`] and converts its TOC into [`TrackEntry`] records.
    ///
    /// For multi-session MIL-CD images packed as `CHT2` CHDs (where `chdman createcd` omits the
    /// Orange Book Session 1->2 gap), inspects the Session 2 `IP.BIN` + ISO 9660 PVD root
    /// directory self-entry (`.`) to restore the exact physical Session 2 FAD shift.
    #[must_use]
    pub fn new(mut disc: Disc) -> Self {
        let is_gd = disc.is_gdrom();
        let mut tracks: Vec<TrackEntry> = disc
            .tracks()
            .iter()
            .map(|t| TrackEntry {
                number: t.number,
                start_fad: t.start.saturating_add(150),
                end_fad: t.end.saturating_add(150),
                is_data: t.kind == TrackKind::Data,
                high_density: is_gd && t.start >= GD_HD_START_LBA,
            })
            .collect();
        let mut sessions = disc.sessions().to_vec();
        let mut milcd_session2_shift = None;

        if !is_gd
            && tracks.len() >= 2
            && let Some(last) = tracks.last().copied()
            && let Some(prev) = tracks.get(tracks.len() - 2).copied()
            && last.is_data
            && last.start_fad.saturating_sub(prev.end_fad) < 1000
            && let Some(raw_lba) = last.start_fad.checked_sub(150)
            && let Some(gap) = detect_milcd_session_gap(&mut disc, raw_lba)
        {
            let shifted_start_lba = raw_lba.saturating_add(gap);
            if let Some(t) = tracks.last_mut() {
                t.start_fad = t.start_fad.saturating_add(gap);
                t.end_fad = t.end_fad.saturating_add(gap);
            }
            milcd_session2_shift = Some((shifted_start_lba, gap));
            // Reflect the two MIL-CD sessions in metadata as well.
            if sessions.len() <= 1 {
                sessions = vec![
                    Session {
                        number: 1,
                        first_track: tracks[0].number,
                        last_track: prev.number,
                        start: tracks[0].start_fad.saturating_sub(150),
                        end: prev.end_fad.saturating_sub(150),
                    },
                    Session {
                        number: 2,
                        first_track: last.number,
                        last_track: last.number,
                        start: shifted_start_lba,
                        end: last.end_fad.saturating_add(gap).saturating_sub(150),
                    },
                ];
            }
        }

        Self { disc, tracks, sessions, milcd_session2_shift }
    }

    /// Returns the underlying `forge-disc` session descriptors.
    #[must_use]
    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }
}

impl DiscSource for ForgeDiscSource {
    fn kind(&self) -> DiscKind {
        if self.disc.is_gdrom() || self.tracks.iter().any(|t| t.high_density) {
            DiscKind::GdRom
        } else if self.tracks.iter().any(|t| t.is_data) {
            DiscKind::CdRom
        } else if !self.tracks.is_empty() {
            DiscKind::CdDa
        } else {
            DiscKind::None
        }
    }

    fn tracks(&self) -> &[TrackEntry] {
        &self.tracks
    }

    fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String> {
        let mut lba = fad.checked_sub(150).ok_or_else(|| format!("FAD {fad} before lead-in"))?;
        if let Some((start_lba, gap)) = self.milcd_session2_shift
            && lba >= start_lba
        {
            lba -= gap;
        }
        self.disc.read(lba, out).map_err(|e| format!("sector read failed at FAD {fad}: {e}"))
    }

    fn read_sector_data(&mut self, fad: u32, out: &mut [u8; 2048]) -> Result<(), String> {
        let mut lba = fad.checked_sub(150).ok_or_else(|| format!("FAD {fad} before lead-in"))?;
        if let Some((start_lba, gap)) = self.milcd_session2_shift
            && lba >= start_lba
        {
            lba -= gap;
        }
        self.disc
            .read_user_sector(lba, out)
            .map_err(|e| format!("data sector read failed at FAD {fad}: {e}"))
    }
}

/// Detects an omitted Orange Book MIL-CD multi-session gap in a `CHT2` CHD by
/// verifying `SEGA SEGAKATANA` at `raw_lba`, reading `root_lba` from the ISO 9660
/// PVD at `raw_lba + 16`, and locating the root directory's `.` self-entry
/// (`extent_lba == root_lba`) inside `raw_lba + 17..raw_lba + 128`.
fn detect_milcd_session_gap(disc: &mut Disc, raw_lba: u32) -> Option<u32> {
    let mut ip = [0u8; 2048];
    disc.read_user_sector(raw_lba, &mut ip).ok()?;
    if !ip.starts_with(b"SEGA SEGAKATANA") {
        return None;
    }
    let mut pvd = [0u8; 2048];
    disc.read_user_sector(raw_lba.checked_add(16)?, &mut pvd).ok()?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return None;
    }
    let root_lba = u32::from_le_bytes([pvd[158], pvd[159], pvd[160], pvd[161]]);
    if root_lba <= raw_lba.saturating_add(1000) {
        return None;
    }
    let mut sec = [0u8; 2048];
    for delta in 17..128u32 {
        let candidate_raw = raw_lba.checked_add(delta)?;
        if disc.read_user_sector(candidate_raw, &mut sec).is_err() {
            break;
        }
        // ISO 9660 root directory always starts with the `.` self-entry:
        // rec_len >= 34, flags bit 1 (directory) set, name_len == 1, name == 0x00,
        // and extent_lba == root_lba.
        let rec_len = sec[0];
        let flags = sec[25];
        let name_len = sec[32];
        let name0 = sec[33];
        let ext_lba = u32::from_le_bytes([sec[2], sec[3], sec[4], sec[5]]);
        if rec_len >= 34
            && (flags & 0x02) != 0
            && name_len == 1
            && name0 == 0
            && ext_lba == root_lba
        {
            return root_lba.checked_sub(candidate_raw);
        }
    }
    None
}

/// Cloneable shared [`DiscSource`] backed by `Arc<Mutex<...>>` so developer
/// boundary-comparison tools can clone a machine state without re-opening the disc.
#[derive(Clone)]
pub struct SharedDiscSource {
    inner: Arc<Mutex<Box<dyn DiscSource>>>,
    kind: DiscKind,
    tracks: Vec<TrackEntry>,
}

impl SharedDiscSource {
    /// Wraps `disc` into a cloneable shared handle, caching immutable TOC metadata.
    #[must_use]
    pub fn new(disc: Box<dyn DiscSource>) -> Self {
        let kind = disc.kind();
        let tracks = disc.tracks().to_vec();
        Self { inner: Arc::new(Mutex::new(disc)), kind, tracks }
    }
}

impl DiscSource for SharedDiscSource {
    fn kind(&self) -> DiscKind {
        self.kind
    }

    fn tracks(&self) -> &[TrackEntry] {
        &self.tracks
    }

    fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.read_sector_raw(fad, out)
    }

    fn read_sector_data(&mut self, fad: u32, out: &mut [u8; 2048]) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.read_sector_data(fad, out)
    }
}

/// Detects the Dreamcast media container format from a file path's extension.
#[must_use]
pub fn detect_format(path: &Path) -> Option<DiscFormat> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("gdi") {
        Some(DiscFormat::Gdi)
    } else if ext.eq_ignore_ascii_case("cdi") {
        Some(DiscFormat::Cdi)
    } else if ext.eq_ignore_ascii_case("chd") {
        Some(DiscFormat::Chd)
    } else if ext.eq_ignore_ascii_case("cue") {
        Some(DiscFormat::Cue)
    } else if ext.eq_ignore_ascii_case("iso") {
        Some(DiscFormat::Iso)
    } else if ext.eq_ignore_ascii_case("elf") {
        Some(DiscFormat::Elf)
    } else if ext.eq_ignore_ascii_case("bin") {
        Some(DiscFormat::Bin)
    } else {
        None
    }
}

/// Reads a standalone file (such as an `.elf` or `.bin` executable) through
/// `forge_disc::opened::open_source`, supporting local files, Android SAF, and remote streams.
///
/// # Errors
/// Returns an error if the file cannot be read or exceeds `max_bytes`.
pub fn read_opened_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let file =
        opened::open_source(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if bytes.len() > max_bytes {
        return Err(format!("{}: file exceeds {max_bytes} bytes", path.display()));
    }
    Ok(bytes)
}

/// Identifies a Dreamcast disc image (`.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`, `.zip`, `.m3u`) or
/// standalone executable (`.elf`, `.bin`) via `forge_disc::opened` streaming without loading
/// whole disc images into memory.
///
/// # Errors
/// Returns an error if `path` cannot be opened or has an unsupported format.
pub fn identify_opened(path: &Path) -> Result<DiscIdentity, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is_zip_or_m3u = ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("m3u");
    let format = detect_format(path)
        .or_else(|| is_zip_or_m3u.then_some(DiscFormat::Cue))
        .ok_or_else(|| format!("unsupported Dreamcast media file: {}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Dreamcast").to_owned();
    match format {
        DiscFormat::Elf | DiscFormat::Bin => {
            // Standalone Dreamcast executables fit inside 16 MiB Main RAM (+ ELF headers).
            let data = read_opened_bytes(path, 32 * 1024 * 1024)?;
            Ok(DiscIdentity {
                id: sha1_hex(&data),
                title: stem,
                format: Some(format),
                ..DiscIdentity::default()
            })
        }
        DiscFormat::Gdi | DiscFormat::Cdi | DiscFormat::Chd | DiscFormat::Cue | DiscFormat::Iso => {
            let mut disc = ForgeDiscSource::open_start_opened(path)?;
            let mut id = identify_disc(&mut disc, Some(format))?;
            if id.title.is_empty() {
                id.title = stem;
            }
            if id.id.is_empty() {
                id.id = sha1_hex(id.title.as_bytes());
            }
            Ok(id)
        }
    }
}

/// Internal transfer phase of the ATA/SPI state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum TransferPhase {
    /// Idle, ready for an ATA command.
    Idle = 0,
    /// Waiting for 6 x 16-bit writes of a 12-byte SPI command packet.
    WaitPacket = 1,
    /// Host is reading PIO response or sector bytes from `DATA` (`0x005F_7080`).
    PioRead = 2,
    /// Host is writing PIO parameter bytes to `DATA` (`0x005F_7080`, e.g., `SET_MODE`).
    PioWrite = 3,
    /// `CD_READ` in GD-DMA mode awaiting `dma_read_chunk` / `SB_GDST`.
    DmaRead = 4,
    /// Command is waiting for a console-speed seek/read deadline before presenting data/IRQ.
    WaitDelay = 5,
}

impl TransferPhase {
    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Idle),
            1 => Some(Self::WaitPacket),
            2 => Some(Self::PioRead),
            3 => Some(Self::PioWrite),
            4 => Some(Self::DmaRead),
            5 => Some(Self::WaitDelay),
            _ => None,
        }
    }
}

/// G1 Bus GD-ROM optical drive controller state.
pub struct Gdrom {
    /// Mounted optical disc source, if any.
    disc: Option<Box<dyn DiscSource>>,
    /// Parsed canonical identity of the mounted disc.
    identity: Option<DiscIdentity>,
    /// Current drive speed (`Console` vs `Fast`).
    speed: DiscSpeed,

    // ATA task file registers (`0x005F_7018..=0x005F_709C`).
    status: u8,
    error: u8,
    features: u8,
    int_reason: u8,
    sect_cnt: u8,
    byte_count: u16,
    dev_select: u8,
    dev_ctrl: u8,

    // Drive mechanical & sense state.
    drive_state: u8,
    sense_key: u8,
    sense_asc: u8,
    sense_ascq: u8,
    current_fad: u32,
    lid_open_cycles: u64,
    mode_table: [u8; 128],

    // SPI packet assembly and transfer phase.
    phase: TransferPhase,
    delayed_next_phase: TransferPhase,
    packet: [u8; 12],
    packet_pos: u8,

    // PIO buffer & multi-sector PIO `CD_READ` streaming cursor.
    pio_buf: Vec<u8>,
    pio_pos: usize,
    pio_write_offset: u8,
    pio_write_len: u8,
    pio_read_fad: u32,
    pio_read_sectors_left: u32,
    pio_read_sec_type: u8,
    pio_read_data_select: u8,
    pio_chunk_limit: usize,

    // GD-DMA streaming state (`CD_READ` with `FEATURES[0] = 1`).
    dma_fad: u32,
    dma_sectors_left: u32,
    dma_sec_type: u8,
    dma_data_select: u8,
    dma_sector_buf: Vec<u8>,
    dma_sector_pos: usize,
    dma_total_transferred: u32,
    dma_done_irq_pending: bool,

    // CD-DA 44.1 kHz stereo audio playback state.
    cdda_playing: bool,
    cdda_start_fad: u32,
    cdda_end_fad: u32,
    cdda_repeat: u8,
    cdda_sector_frame: u16,
    cdda_cycle_accum: u64,
    cdda_sector_pcm: [i16; CDDA_FRAMES_PER_SECTOR * 2],
    cdda_sector_loaded: bool,
    cdda_audio_out: Vec<i16>,

    // Timing & IRQ tracking.
    last_cycle: Cycle,
    event_deadline: Cycle,
    irq_asserted: bool,
    irq_ack_pending: bool,
}

impl Default for Gdrom {
    fn default() -> Self {
        Self::new()
    }
}

impl Gdrom {
    /// Creates an empty GD-ROM drive in its power-on state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            disc: None,
            identity: None,
            speed: DiscSpeed::Console,
            status: status::DRDY | status::DSC,
            error: 0,
            features: 0,
            int_reason: int_reason::COMPLETE,
            sect_cnt: 0,
            byte_count: 0,
            dev_select: 0xA0,
            dev_ctrl: 0,
            drive_state: drive_state::NO_DISC,
            sense_key: sense::NO_SENSE,
            sense_asc: 0,
            sense_ascq: 0,
            current_fad: 150,
            lid_open_cycles: 0,
            mode_table: default_mode_table(),
            phase: TransferPhase::Idle,
            delayed_next_phase: TransferPhase::Idle,
            packet: [0; 12],
            packet_pos: 0,
            pio_buf: Vec::new(),
            pio_pos: 0,
            pio_write_offset: 0,
            pio_write_len: 0,
            pio_read_fad: 0,
            pio_read_sectors_left: 0,
            pio_read_sec_type: 0,
            pio_read_data_select: 0,
            pio_chunk_limit: 0,
            dma_fad: 0,
            dma_sectors_left: 0,
            dma_sec_type: 0,
            dma_data_select: 0,
            dma_sector_buf: Vec::new(),
            dma_sector_pos: 0,
            dma_total_transferred: 0,
            dma_done_irq_pending: false,
            cdda_playing: false,
            cdda_start_fad: 150,
            cdda_end_fad: 150,
            cdda_repeat: 0,
            cdda_sector_frame: 0,
            cdda_cycle_accum: 0,
            cdda_sector_pcm: [0; CDDA_FRAMES_PER_SECTOR * 2],
            cdda_sector_loaded: false,
            cdda_audio_out: Vec::new(),
            last_cycle: 0,
            event_deadline: 0,
            irq_asserted: false,
            irq_ack_pending: false,
        }
    }

    /// Resets the GD-ROM ATA/SPI controller (keeping any mounted disc and identity).
    pub fn reset(&mut self) {
        self.soft_reset_regs();
        self.mode_table = default_mode_table();
        self.lid_open_cycles = 0;
        self.last_cycle = 0;
        self.event_deadline = 0;
        self.cdda_audio_out.clear();
    }

    fn soft_reset_regs(&mut self) {
        self.status = status::DRDY | status::DSC;
        self.error = 0;
        self.features = 0;
        self.int_reason = int_reason::COMPLETE;
        self.sect_cnt = 0;
        self.byte_count = 0;
        self.dev_select = 0xA0;
        self.sense_key = sense::NO_SENSE;
        self.sense_asc = 0;
        self.sense_ascq = 0;
        self.drive_state = if self.lid_open_cycles > 0 {
            drive_state::OPEN
        } else if self.disc.is_some() {
            drive_state::PAUSE
        } else {
            drive_state::NO_DISC
        };
        self.current_fad = 150;
        self.phase = TransferPhase::Idle;
        self.delayed_next_phase = TransferPhase::Idle;
        self.packet = [0; 12];
        self.packet_pos = 0;
        self.pio_buf.clear();
        self.pio_pos = 0;
        self.pio_read_sectors_left = 0;
        self.dma_sectors_left = 0;
        self.dma_sector_buf.clear();
        self.dma_sector_pos = 0;
        self.dma_total_transferred = 0;
        self.dma_done_irq_pending = false;
        self.cdda_playing = false;
        self.cdda_sector_frame = 0;
        self.cdda_sector_loaded = false;
        self.cdda_sector_frame = 0;
        self.cdda_cycle_accum = 0;
        self.irq_asserted = false;
        self.irq_ack_pending = false;
    }

    /// Mounts a disc image and its canonical identity into the drive.
    pub fn mount(&mut self, disc: Box<dyn DiscSource>, identity: DiscIdentity) {
        self.disc = Some(disc);
        self.identity = Some(identity);
        self.lid_open_cycles = 0;
        self.drive_state = drive_state::PAUSE;
        self.current_fad = 150;
    }

    /// Clones all GD-ROM controller registers and streaming state, attaching
    /// `disc` as the clone's backing [`DiscSource`].
    #[must_use]
    pub fn clone_with_disc(&self, disc: Option<Box<dyn DiscSource>>) -> Self {
        Self {
            disc,
            identity: self.identity.clone(),
            speed: self.speed,
            status: self.status,
            error: self.error,
            features: self.features,
            int_reason: self.int_reason,
            sect_cnt: self.sect_cnt,
            byte_count: self.byte_count,
            dev_select: self.dev_select,
            dev_ctrl: self.dev_ctrl,
            drive_state: self.drive_state,
            sense_key: self.sense_key,
            sense_asc: self.sense_asc,
            sense_ascq: self.sense_ascq,
            current_fad: self.current_fad,
            lid_open_cycles: self.lid_open_cycles,
            mode_table: self.mode_table,
            phase: self.phase,
            delayed_next_phase: self.delayed_next_phase,
            packet: self.packet,
            packet_pos: self.packet_pos,
            pio_buf: self.pio_buf.clone(),
            pio_pos: self.pio_pos,
            pio_write_offset: self.pio_write_offset,
            pio_write_len: self.pio_write_len,
            pio_read_fad: self.pio_read_fad,
            pio_read_sectors_left: self.pio_read_sectors_left,
            pio_read_sec_type: self.pio_read_sec_type,
            pio_read_data_select: self.pio_read_data_select,
            pio_chunk_limit: self.pio_chunk_limit,
            dma_fad: self.dma_fad,
            dma_sectors_left: self.dma_sectors_left,
            dma_sec_type: self.dma_sec_type,
            dma_data_select: self.dma_data_select,
            dma_sector_buf: self.dma_sector_buf.clone(),
            dma_sector_pos: self.dma_sector_pos,
            dma_total_transferred: self.dma_total_transferred,
            dma_done_irq_pending: self.dma_done_irq_pending,
            cdda_playing: self.cdda_playing,
            cdda_start_fad: self.cdda_start_fad,
            cdda_end_fad: self.cdda_end_fad,
            cdda_repeat: self.cdda_repeat,
            cdda_sector_frame: self.cdda_sector_frame,
            cdda_cycle_accum: self.cdda_cycle_accum,
            cdda_sector_pcm: self.cdda_sector_pcm,
            cdda_sector_loaded: self.cdda_sector_loaded,
            cdda_audio_out: self.cdda_audio_out.clone(),
            last_cycle: self.last_cycle,
            event_deadline: self.event_deadline,
            irq_asserted: self.irq_asserted,
            irq_ack_pending: self.irq_ack_pending,
        }
    }

    /// Opens a disc image at `path` via `forge-disc` (`forge_disc::opened` streaming), extracts
    /// canonical `IP.BIN` identity (falling back to filename stem for audio/non-IP.BIN discs),
    /// and mounts it into the drive.
    ///
    /// # Errors
    /// Returns an error if the image cannot be opened.
    pub fn mount_path(&mut self, path: &Path) -> Result<DiscIdentity, String> {
        let mut source = ForgeDiscSource::open_opened(path)?;
        let format = detect_format(path);
        let identity = identify_disc(&mut source, format).unwrap_or_else(|_| DiscIdentity {
            id: String::new(),
            title: path.file_stem().and_then(|s| s.to_str()).unwrap_or("Dreamcast").to_owned(),
            format,
            ..DiscIdentity::default()
        });
        self.mount(Box::new(source), identity.clone());
        Ok(identity)
    }

    /// Opens and mounts a disc image through `forge_disc::opened` streaming (alias of
    /// [`Self::mount_path`]).
    ///
    /// # Errors
    /// Returns an error if the image cannot be opened.
    pub fn mount_opened(&mut self, path: &Path) -> Result<DiscIdentity, String> {
        self.mount_path(path)
    }

    /// Opens and mounts a disc image using a caller-supplied stream opener callback (zero local
    /// filesystem access required).
    ///
    /// # Errors
    /// Returns an error if the image cannot be opened.
    pub fn mount_with<F>(&mut self, path: &Path, opener: F) -> Result<DiscIdentity, String>
    where
        F: FnMut(&str) -> io::Result<Box<dyn Source>>,
    {
        let mut source = ForgeDiscSource::open_with(path, opener)?;
        let format = detect_format(path);
        let identity = identify_disc(&mut source, format).unwrap_or_else(|_| DiscIdentity {
            id: String::new(),
            title: path.file_stem().and_then(|s| s.to_str()).unwrap_or("Dreamcast").to_owned(),
            format,
            ..DiscIdentity::default()
        });
        self.mount(Box::new(source), identity.clone());
        Ok(identity)
    }

    /// Simulates opening the GD-ROM lid for `duration_cycles` SH-4 cycles (e.g., multi-disc swap),
    /// raising Unit Attention once closed.
    pub fn swap_disc(
        &mut self,
        new_disc: Box<dyn DiscSource>,
        identity: DiscIdentity,
        lid_open_cycles: u64,
    ) {
        self.disc = Some(new_disc);
        self.identity = Some(identity);
        self.cdda_playing = false;
        self.cdda_sector_frame = 0;
        self.cdda_sector_loaded = false;
        self.lid_open_cycles = lid_open_cycles;
        if lid_open_cycles > 0 {
            self.drive_state = drive_state::OPEN;
        } else {
            self.drive_state = drive_state::PAUSE;
            self.sense_key = sense::UNIT_ATTENTION;
            self.sense_asc = 0x28;
            self.sense_ascq = 0x00;
        }
    }

    /// Sets canonical identity for standalone ELF/BIN sideloads without a disc.
    pub fn set_identity(&mut self, identity: DiscIdentity) {
        self.identity = Some(identity);
    }

    /// Returns whether a disc is currently mounted.
    #[must_use]
    pub fn has_disc(&self) -> bool {
        self.disc.is_some()
    }

    /// Returns a mutable reference to the mounted [`DiscSource`], if any.
    pub fn disc_mut(&mut self) -> Option<&mut (dyn DiscSource + 'static)> {
        self.disc.as_deref_mut()
    }

    /// Opens the ISO 9660 volume of the mounted disc's boot data session.
    ///
    /// # Errors
    /// Returns an error if no disc is mounted or no ISO 9660 PVD is found.
    pub fn open_iso9660(&mut self) -> Result<Iso9660Volume, String> {
        let disc = self.disc.as_deref_mut().ok_or_else(|| "no disc mounted".to_owned())?;
        Iso9660Volume::open_boot_session(disc)
    }

    /// Returns the current `SECT_NUM` value (`[7:4]` disc format, `[3:0]` drive status).
    #[must_use]
    pub fn sect_num(&self) -> u8 {
        let format = if self.lid_open_cycles > 0 {
            0x0
        } else {
            self.disc.as_deref().map_or(0x0, |d| disc_format_nibble(d.kind()))
        };
        (format << 4) | (self.drive_state & 0x0F)
    }

    /// Returns whether the GD-ROM `ISTEXT[0]` interrupt line is currently asserted.
    #[must_use]
    pub const fn irq_asserted(&self) -> bool {
        self.irq_asserted
    }

    /// Synchronizes any pending `STATUS` read IRQ acknowledgement to `irqs`.
    pub fn sync_irq(&mut self, irqs: &mut dyn IrqController) {
        if self.irq_ack_pending {
            self.irq_ack_pending = false;
            self.irq_asserted = false;
            irqs.set_external(istext::GDROM, false);
        } else if self.irq_asserted && (self.dev_ctrl & 0x02) == 0 {
            irqs.set_external(istext::GDROM, true);
        }
    }

    /// Returns whether a GD-DMA `CD_READ` transfer currently has bytes ready to stream.
    #[must_use]
    pub fn dma_active(&self) -> bool {
        self.phase == TransferPhase::DmaRead
            && (self.dma_sectors_left > 0 || self.dma_sector_pos < self.dma_sector_buf.len())
    }

    /// Returns the total bytes transferred by the most recent GD-DMA operation (`SB_GDLEND`).
    #[must_use]
    pub const fn dma_transferred(&self) -> u32 {
        self.dma_total_transferred
    }

    /// Executes a HOLLY G1 GD-DMA transfer (`SB_GDSTAR`, `SB_GDLEN`) into Dreamcast
    /// Executes a HOLLY G1 GD-DMA transfer (`SB_GDST = 1`) into Main RAM,
    /// raising `ISTNRM[14]` (`GDROM_DMA_DONE`) and `ISTEXT[0]` upon completion.
    ///
    /// Returns the actual number of bytes written (`SB_GDLEND`).
    pub fn run_g1_dma(
        &mut self,
        sb_gdstar: u32,
        sb_gdlen: u32,
        ram: &mut [u8],
        irqs: &mut dyn IrqController,
    ) -> u32 {
        let ram_mask = ram.len().saturating_sub(1);
        self.run_g1_dma_with(sb_gdstar, sb_gdlen, irqs, |phys, chunk| {
            if ram.is_empty() {
                return;
            }
            let mut dst_off = (phys as usize) & ram_mask;
            for &b in chunk {
                ram[dst_off & ram_mask] = b;
                dst_off = dst_off.wrapping_add(1);
            }
        })
    }

    /// Executes a HOLLY G1 GD-DMA transfer (`SB_GDST = 1`) forwarding each
    /// physical chunk `(phys_addr, bytes)` to `write_chunk` (supporting Main
    /// RAM, 64-bit/32-bit VRAM, and AICA Wave RAM targets).
    pub fn run_g1_dma_with<F>(
        &mut self,
        sb_gdstar: u32,
        sb_gdlen: u32,
        irqs: &mut dyn IrqController,
        mut write_chunk: F,
    ) -> u32
    where
        F: FnMut(u32, &[u8]),
    {
        let mut remaining = sb_gdlen as usize;
        let mut cur_phys = sb_gdstar & 0x1FFF_FFFF;
        let mut total = 0usize;
        let mut scratch = [0u8; 2352];

        while remaining > 0 {
            let want = remaining.min(scratch.len());
            let got = self.dma_read_chunk(&mut scratch[..want]);
            if got == 0 {
                break;
            }
            write_chunk(cur_phys, &scratch[..got]);
            cur_phys = cur_phys.wrapping_add(got as u32);
            total += got;
            remaining -= got;
        }

        self.dma_total_transferred = total as u32;
        irqs.raise_normal(istnrm::GDROM_DMA_DONE);
        if self.dma_done_irq_pending {
            self.dma_done_irq_pending = false;
            self.raise_gd_irq(irqs);
        }
        total as u32
    }

    /// Drains any generated 44.1 kHz interleaved stereo CD-DA PCM samples into `out`.
    pub fn drain_cdda_audio(&mut self, out: &mut Vec<i16>) {
        out.extend_from_slice(&self.cdda_audio_out);
        self.cdda_audio_out.clear();
    }

    /// Returns `true` when CD-DA audio playback is active.
    #[must_use]
    pub const fn is_cdda_playing(&self) -> bool {
        self.cdda_playing
    }

    /// Starts hardware CD-DA playback over `[start_fad, end_fad)` with the given
    /// Dreamcast GD-ROM repeat count (`0x0F` = loop forever). Used by HLE BIOS
    /// `GDC PLAY` / `PLAY2` syscalls to drive the same 44.1 kHz CD-DA pipeline
    /// as direct SPI `CD_PLAY` packets.
    pub fn start_cdda(&mut self, start_fad: u32, end_fad: u32, repeat: u8) {
        if end_fad <= start_fad {
            self.stop_cdda();
            return;
        }
        self.cdda_start_fad = start_fad;
        self.cdda_end_fad = end_fad;
        self.cdda_repeat = repeat & 0x0F;
        self.current_fad = start_fad;
        self.cdda_sector_frame = 0;
        self.cdda_sector_loaded = false;
        self.cdda_playing = true;
    }

    /// Pauses active CD-DA playback without losing the current FAD position.
    pub fn pause_cdda(&mut self) {
        self.cdda_playing = false;
    }

    /// Resumes paused CD-DA playback from the current FAD position.
    pub fn resume_cdda(&mut self) {
        if self.cdda_end_fad > self.cdda_start_fad && self.current_fad < self.cdda_end_fad {
            self.cdda_playing = true;
        }
    }

    /// Stops CD-DA playback and clears buffered sector state.
    pub fn stop_cdda(&mut self) {
        self.cdda_playing = false;
        self.cdda_sector_frame = 0;
        self.cdda_sector_loaded = false;
        self.cdda_sector_frame = 0;
        self.cdda_audio_out.clear();
    }

    /// Returns the drive's current Frame Address Data (`FAD = LBA + 150`).
    #[must_use]
    pub const fn current_fad(&self) -> u32 {
        self.current_fad
    }

    fn raise_gd_irq(&mut self, irqs: &mut dyn IrqController) {
        self.irq_ack_pending = false;
        if (self.dev_ctrl & 0x02) == 0 {
            self.irq_asserted = true;
            irqs.set_external(istext::GDROM, true);
        }
    }

    fn complete_ok(&mut self, irqs: &mut dyn IrqController) {
        self.phase = TransferPhase::Idle;
        self.status = status::DRDY | status::DSC;
        self.error = 0;
        self.int_reason = int_reason::COMPLETE;
        self.byte_count = 0;
        self.raise_gd_irq(irqs);
    }

    fn complete_error(&mut self, err: SenseError, irqs: &mut dyn IrqController) {
        self.phase = TransferPhase::Idle;
        self.sense_key = err.key & 0x0F;
        self.sense_asc = err.asc;
        self.sense_ascq = err.ascq;
        self.error = (self.sense_key << 4) | 0x04; // sense key + ABRT
        self.status = status::DRDY | status::DSC | status::CHECK;
        self.int_reason = int_reason::COMPLETE;
        self.byte_count = 0;
        self.raise_gd_irq(irqs);
    }

    fn start_pio_read(&mut self, data: Vec<u8>, irqs: &mut dyn IrqController) {
        let len = data.len().min(0xFFFE);
        self.pio_buf = data;
        self.pio_pos = 0;
        self.phase = TransferPhase::PioRead;
        self.byte_count = len as u16;
        self.status = status::DRDY | status::DSC | status::DRQ;
        self.int_reason = int_reason::PIO_READ;
        self.error = 0;
        self.raise_gd_irq(irqs);
    }

    fn check_disc_ready(&mut self) -> Result<(), SenseError> {
        if self.lid_open_cycles > 0 {
            self.drive_state = drive_state::OPEN;
            return Err(SenseError::new(sense::NOT_READY, 0x3A, 0x00));
        }
        if self.disc.is_none() {
            self.drive_state = drive_state::NO_DISC;
            return Err(SenseError::new(sense::NOT_READY, 0x3A, 0x00));
        }
        if self.sense_key == sense::UNIT_ATTENTION {
            let err = SenseError::new(self.sense_key, self.sense_asc, self.sense_ascq);
            self.sense_key = sense::NO_SENSE;
            self.sense_asc = 0;
            self.sense_ascq = 0;
            return Err(err);
        }
        Ok(())
    }

    fn compute_read_delay(&self, target_fad: u32, sectors: u32) -> u64 {
        match self.speed {
            DiscSpeed::Fast => 0,
            DiscSpeed::Console => {
                let dist = u64::from(target_fad.abs_diff(self.current_fad));
                let seek = (dist / 1000).saturating_mul(CONSOLE_CYCLES_PER_KSECTOR_SEEK);
                let xfer = u64::from(sectors.min(4)).saturating_mul(CONSOLE_CYCLES_PER_SECTOR);
                seek.saturating_add(xfer)
            }
        }
    }

    fn execute_ata_command(&mut self, cmd: u8, at: Cycle, irqs: &mut dyn IrqController) {
        self.last_cycle = at;
        match cmd {
            ata_cmd::NOP => {
                self.complete_ok(irqs);
            }
            ata_cmd::SOFT_RESET => {
                self.soft_reset_regs();
                irqs.set_external(istext::GDROM, false);
            }
            ata_cmd::PACKET => {
                self.phase = TransferPhase::WaitPacket;
                self.packet = [0; 12];
                self.packet_pos = 0;
                self.status = status::DRDY | status::DSC | status::DRQ;
                self.int_reason = int_reason::PACKET_WAIT;
                self.error = 0;
                // ATA_PACKET does not raise IRQ before receiving the 12-byte command.
            }
            ata_cmd::IDENTIFY_PACKET => {
                let id = build_identify_packet();
                self.start_pio_read(id.to_vec(), irqs);
            }
            ata_cmd::SET_FEATURES => {
                // Features 0x03 (set transfer mode, e.g. 0x22 MWDMA2) succeeds cleanly.
                self.complete_ok(irqs);
            }
            _ => {
                self.complete_error(SenseError::new(sense::ILLEGAL_REQUEST, 0x20, 0x00), irqs);
            }
        }
    }

    fn execute_spi_packet(&mut self, at: Cycle, irqs: &mut dyn IrqController) {
        let pkt = self.packet;
        self.last_cycle = at;
        match pkt[0] {
            spi_cmd::TEST_UNIT => match self.check_disc_ready() {
                Ok(()) => self.complete_ok(irqs),
                Err(e) => self.complete_error(e, irqs),
            },
            spi_cmd::REQ_STAT => {
                let offset = usize::from(pkt[2]);
                let alloc_len = usize::from(pkt[4]);
                let stat = self.build_req_stat();
                let end = offset.saturating_add(alloc_len).min(stat.len());
                let slice = if offset < end { stat[offset..end].to_vec() } else { Vec::new() };
                if slice.is_empty() {
                    self.complete_ok(irqs);
                } else {
                    self.start_pio_read(slice, irqs);
                }
            }
            spi_cmd::REQ_MODE => {
                let start = usize::from(pkt[2]);
                let len = usize::from(pkt[4]);
                let end = start.saturating_add(len).min(self.mode_table.len());
                let data =
                    if start < end { self.mode_table[start..end].to_vec() } else { Vec::new() };
                if data.is_empty() {
                    self.complete_ok(irqs);
                } else {
                    self.start_pio_read(data, irqs);
                }
            }
            spi_cmd::SET_MODE => {
                let start = pkt[2];
                let len = pkt[4];
                if len == 0 {
                    self.complete_ok(irqs);
                } else {
                    self.pio_write_offset = start;
                    self.pio_write_len = len;
                    self.pio_buf.clear();
                    self.pio_pos = 0;
                    self.phase = TransferPhase::PioWrite;
                    self.byte_count = u16::from(len);
                    self.status = status::DRDY | status::DSC | status::DRQ;
                    self.int_reason = int_reason::PIO_WRITE;
                    self.error = 0;
                    self.raise_gd_irq(irqs);
                }
            }
            spi_cmd::REQ_ERROR => {
                let alloc_len = usize::from(pkt[4]).min(10);
                let err_block = [
                    0xF0,
                    0x00,
                    self.sense_key & 0x0F,
                    0x00,
                    0x00,
                    0x00,
                    0x00,
                    0x00,
                    self.sense_asc,
                    self.sense_ascq,
                ];
                self.sense_key = sense::NO_SENSE;
                self.sense_asc = 0;
                self.sense_ascq = 0;
                if alloc_len == 0 {
                    self.complete_ok(irqs);
                } else {
                    self.start_pio_read(err_block[..alloc_len].to_vec(), irqs);
                }
            }
            spi_cmd::GET_TOC => {
                if let Err(e) = self.check_disc_ready() {
                    self.complete_error(e, irqs);
                    return;
                }
                let area = pkt[1] & 1;
                let alloc_len = usize::from(u16::from_be_bytes([pkt[3], pkt[4]])).min(408);
                let Some(disc) = self.disc.as_deref() else {
                    self.complete_error(SenseError::new(sense::NOT_READY, 0x3A, 0x00), irqs);
                    return;
                };
                match build_toc(disc, area) {
                    Ok(toc) => {
                        if alloc_len == 0 {
                            self.complete_ok(irqs);
                        } else {
                            self.start_pio_read(toc[..alloc_len].to_vec(), irqs);
                        }
                    }
                    Err(e) => self.complete_error(e, irqs),
                }
            }
            spi_cmd::REQ_SES => {
                if let Err(e) = self.check_disc_ready() {
                    self.complete_error(e, irqs);
                    return;
                }
                let session = pkt[2];
                let alloc_len = usize::from(pkt[4]).min(6);
                let Some(disc) = self.disc.as_deref() else {
                    self.complete_error(SenseError::new(sense::NOT_READY, 0x3A, 0x00), irqs);
                    return;
                };
                match build_session_info(disc, session, self.drive_state) {
                    Ok(info) => {
                        if alloc_len == 0 {
                            self.complete_ok(irqs);
                        } else {
                            self.start_pio_read(info[..alloc_len].to_vec(), irqs);
                        }
                    }
                    Err(e) => self.complete_error(e, irqs),
                }
            }
            spi_cmd::CD_PLAY => {
                if let Err(e) = self.check_disc_ready() {
                    self.complete_error(e, irqs);
                    return;
                }
                let param_type = pkt[1] & 0x07;
                match param_type {
                    1 => {
                        self.cdda_start_fad = be24(pkt[2], pkt[3], pkt[4]);
                        self.cdda_end_fad = be24(pkt[8], pkt[9], pkt[10]);
                        self.cdda_repeat = pkt[6] & 0x0F;
                        self.current_fad = self.cdda_start_fad;
                        self.cdda_sector_frame = 0;
                        self.cdda_sector_loaded = false;
                        self.cdda_playing = true;
                        self.drive_state = drive_state::PLAY;
                    }
                    2 => {
                        self.cdda_start_fad = msf_to_fad(pkt[2], pkt[3], pkt[4]);
                        self.cdda_end_fad = msf_to_fad(pkt[8], pkt[9], pkt[10]);
                        self.cdda_repeat = pkt[6] & 0x0F;
                        self.current_fad = self.cdda_start_fad;
                        self.cdda_sector_frame = 0;
                        self.cdda_sector_loaded = false;
                        self.cdda_playing = true;
                        self.drive_state = drive_state::PLAY;
                    }
                    7 => {
                        // Resume from paused position.
                        self.cdda_playing = true;
                        self.drive_state = drive_state::PLAY;
                    }
                    _ => {
                        self.complete_error(
                            SenseError::new(sense::ILLEGAL_REQUEST, 0x24, 0x00),
                            irqs,
                        );
                        return;
                    }
                }
                self.complete_ok(irqs);
            }
            spi_cmd::CD_SEEK => {
                if let Err(e) = self.check_disc_ready() {
                    self.complete_error(e, irqs);
                    return;
                }
                let param_type = pkt[1] & 0x07;
                match param_type {
                    1 => {
                        self.current_fad = be24(pkt[2], pkt[3], pkt[4]);
                        self.cdda_playing = false;
                        self.cdda_sector_frame = 0;
                        self.cdda_sector_loaded = false;
                        self.drive_state = drive_state::PAUSE;
                    }
                    2 => {
                        self.current_fad = msf_to_fad(pkt[2], pkt[3], pkt[4]);
                        self.cdda_playing = false;
                        self.cdda_sector_frame = 0;
                        self.cdda_sector_loaded = false;
                        self.drive_state = drive_state::PAUSE;
                    }
                    3 => {
                        self.cdda_playing = false;
                        self.cdda_sector_frame = 0;
                        self.cdda_sector_loaded = false;
                        self.drive_state = drive_state::STANDBY;
                    }
                    4 => {
                        self.cdda_playing = false;
                        self.drive_state = drive_state::PAUSE;
                    }
                    _ => {
                        self.complete_error(
                            SenseError::new(sense::ILLEGAL_REQUEST, 0x24, 0x00),
                            irqs,
                        );
                        return;
                    }
                }
                self.complete_ok(irqs);
            }
            spi_cmd::CD_SCAN => {
                if let Err(e) = self.check_disc_ready() {
                    self.complete_error(e, irqs);
                    return;
                }
                let param_type = pkt[1] & 0x07;
                if param_type == 1 {
                    self.current_fad = be24(pkt[2], pkt[3], pkt[4]);
                } else if param_type == 2 {
                    self.current_fad = msf_to_fad(pkt[2], pkt[3], pkt[4]);
                }
                self.cdda_playing = false;
                self.drive_state = drive_state::SCAN;
                self.complete_ok(irqs);
            }
            spi_cmd::CD_READ => {
                self.handle_cd_read(pkt, at, irqs);
            }
            spi_cmd::GET_SCD => {
                let fmt = pkt[1] & 0x0F;
                let alloc_len = usize::from(u16::from_be_bytes([pkt[3], pkt[4]]));
                let audio_status = match self.drive_state {
                    drive_state::PLAY => 0x11,
                    drive_state::PAUSE => 0x12,
                    drive_state::STANDBY => 0x15,
                    _ => 0x15,
                };
                let mut scd =
                    build_subcode(self.disc.as_deref(), fmt, self.current_fad, audio_status);
                if alloc_len < scd.len() {
                    scd.truncate(alloc_len);
                }
                if scd.is_empty() {
                    self.complete_ok(irqs);
                } else {
                    self.start_pio_read(scd, irqs);
                }
            }
            spi_cmd::CHK_SECU => {
                self.complete_ok(irqs);
            }
            spi_cmd::READ_SECU => {
                let alloc_len = usize::from(u16::from_be_bytes([pkt[3], pkt[4]])).min(4096);
                if alloc_len == 0 {
                    self.complete_ok(irqs);
                } else {
                    self.start_pio_read(vec![0u8; alloc_len], irqs);
                }
            }
            _ => {
                self.complete_error(SenseError::new(sense::ILLEGAL_REQUEST, 0x20, 0x00), irqs);
            }
        }
    }

    fn handle_cd_read(&mut self, pkt: [u8; 12], at: Cycle, irqs: &mut dyn IrqController) {
        if let Err(e) = self.check_disc_ready() {
            self.complete_error(e, irqs);
            return;
        }
        let is_msf = (pkt[1] & 0x01) != 0;
        let expected_sec_type = (pkt[1] >> 1) & 0x07;
        let data_select = (pkt[1] >> 4) & 0x0F;
        let start_fad =
            if is_msf { msf_to_fad(pkt[2], pkt[3], pkt[4]) } else { be24(pkt[2], pkt[3], pkt[4]) };
        let sector_count = be24(pkt[8], pkt[9], pkt[10]);

        self.cdda_playing = false;
        self.cdda_sector_frame = 0;
        self.cdda_sector_loaded = false;
        if sector_count == 0 {
            self.current_fad = start_fad;
            self.drive_state = drive_state::PAUSE;
            self.complete_ok(irqs);
            return;
        }

        let delay = self.compute_read_delay(start_fad, sector_count);
        let use_dma = (self.features & 0x01) != 0;

        if use_dma {
            self.dma_fad = start_fad;
            self.dma_sectors_left = sector_count;
            self.dma_sec_type = expected_sec_type;
            self.dma_data_select = data_select;
            self.dma_sector_buf.clear();
            self.dma_sector_pos = 0;
            self.dma_total_transferred = 0;
            self.dma_done_irq_pending = false;
            self.current_fad = start_fad;
            if delay > 0 {
                self.phase = TransferPhase::WaitDelay;
                self.delayed_next_phase = TransferPhase::DmaRead;
                self.event_deadline = at.saturating_add(delay);
                self.drive_state = drive_state::BUSY;
                self.status = status::BSY | status::DRDY;
                self.int_reason = int_reason::PIO_READ;
            } else {
                self.activate_dma_phase();
            }
        } else {
            let requested_chunk = usize::from(self.byte_count);
            let sec_sz = sector_transfer_size(expected_sec_type, data_select);
            self.pio_chunk_limit =
                if requested_chunk >= sec_sz { requested_chunk.min(0xFFFE) } else { 0xFFFE };
            self.pio_read_fad = start_fad;
            self.pio_read_sectors_left = sector_count;
            self.pio_read_sec_type = expected_sec_type;
            self.pio_read_data_select = data_select;
            self.current_fad = start_fad;
            if delay > 0 {
                self.phase = TransferPhase::WaitDelay;
                self.delayed_next_phase = TransferPhase::PioRead;
                self.event_deadline = at.saturating_add(delay);
                self.drive_state = drive_state::BUSY;
                self.status = status::BSY | status::DRDY;
                self.int_reason = int_reason::PIO_READ;
            } else {
                self.load_next_pio_chunk(irqs);
            }
        }
    }

    fn activate_dma_phase(&mut self) {
        self.phase = TransferPhase::DmaRead;
        self.drive_state = drive_state::PAUSE;
        self.status = status::DRDY | status::DSC | status::DRQ;
        self.int_reason = int_reason::PIO_READ;
        self.error = 0;
    }

    fn load_next_pio_chunk(&mut self, irqs: &mut dyn IrqController) {
        if self.pio_read_sectors_left == 0 {
            self.drive_state = drive_state::PAUSE;
            self.complete_ok(irqs);
            return;
        }
        let sec_sz = sector_transfer_size(self.pio_read_sec_type, self.pio_read_data_select);
        let max_sectors = (self.pio_chunk_limit / sec_sz.max(1)).max(1) as u32;
        let to_read = self.pio_read_sectors_left.min(max_sectors);

        let mut chunk = Vec::with_capacity(to_read as usize * sec_sz);
        let mut raw = [0u8; 2352];
        for _ in 0..to_read {
            let read_res = match self.disc.as_deref_mut() {
                Some(disc) => disc.read_sector_raw(self.pio_read_fad, &mut raw),
                None => Err("no disc".into()),
            };
            if read_res.is_err() {
                self.pio_read_sectors_left = 0;
                self.drive_state = drive_state::ERROR;
                self.complete_error(SenseError::new(sense::MEDIUM_ERROR, 0x11, 0x00), irqs);
                return;
            }
            extract_sector_fields(
                &raw,
                self.pio_read_sec_type,
                self.pio_read_data_select,
                &mut chunk,
            );
            self.pio_read_fad = self.pio_read_fad.saturating_add(1);
            self.current_fad = self.pio_read_fad;
            self.pio_read_sectors_left -= 1;
        }

        self.drive_state = drive_state::PAUSE;
        self.start_pio_read(chunk, irqs);
    }

    fn build_req_stat(&self) -> [u8; 10] {
        let disc_fmt = self.disc.as_deref().map_or(0x0, |d| disc_format_nibble(d.kind()));
        let track = self.disc.as_deref().and_then(|d| {
            d.tracks()
                .iter()
                .find(|t| self.current_fad >= t.start_fad && self.current_fad < t.end_fad)
                .copied()
        });
        let ctrl_adr = track.as_ref().map_or(0x41, track_ctrl_adr);
        let track_num = track.map_or(1, |t| t.number);
        let fad = self.current_fad;
        [
            self.drive_state,
            (disc_fmt << 4) | (self.cdda_repeat & 0x0F),
            ctrl_adr,
            track_num,
            ((fad >> 16) & 0xFF) as u8,
            ((fad >> 8) & 0xFF) as u8,
            (fad & 0xFF) as u8,
            0x01,
            0x00,
            0x00,
        ]
    }

    fn read_pio_word(&mut self) -> u16 {
        if self.phase != TransferPhase::PioRead {
            return 0;
        }
        let lo = self.pio_buf.get(self.pio_pos).copied().unwrap_or(0);
        let hi = self.pio_buf.get(self.pio_pos + 1).copied().unwrap_or(0);
        self.pio_pos = (self.pio_pos + 2).min(self.pio_buf.len());
        if self.pio_pos >= self.pio_buf.len() {
            // Current PIO chunk drained; if more PIO sectors remain, load them on step_to or now.
            if self.pio_read_sectors_left == 0 {
                self.phase = TransferPhase::Idle;
                self.status = status::DRDY | status::DSC;
                self.int_reason = int_reason::COMPLETE;
                self.byte_count = 0;
                self.irq_asserted = true;
            } else {
                // Stage next chunk immediately without needing an extra bus cycle.
                let sec_sz =
                    sector_transfer_size(self.pio_read_sec_type, self.pio_read_data_select);
                let max_sectors = (self.pio_chunk_limit / sec_sz.max(1)).max(1) as u32;
                let to_read = self.pio_read_sectors_left.min(max_sectors);
                self.pio_buf.clear();
                self.pio_pos = 0;
                let mut raw = [0u8; 2352];
                for _ in 0..to_read {
                    if let Some(disc) = self.disc.as_deref_mut()
                        && disc.read_sector_raw(self.pio_read_fad, &mut raw).is_ok()
                    {
                        extract_sector_fields(
                            &raw,
                            self.pio_read_sec_type,
                            self.pio_read_data_select,
                            &mut self.pio_buf,
                        );
                        self.pio_read_fad = self.pio_read_fad.saturating_add(1);
                        self.current_fad = self.pio_read_fad;
                        self.pio_read_sectors_left -= 1;
                    } else {
                        self.pio_read_sectors_left = 0;
                        break;
                    }
                }
                if self.pio_buf.is_empty() {
                    self.phase = TransferPhase::Idle;
                    self.status = status::DRDY | status::DSC;
                    self.int_reason = int_reason::COMPLETE;
                    self.byte_count = 0;
                } else {
                    self.byte_count = self.pio_buf.len().min(0xFFFE) as u16;
                    self.status = status::DRDY | status::DSC | status::DRQ;
                    self.int_reason = int_reason::PIO_READ;
                }
                self.irq_asserted = true;
            }
        }
        u16::from_le_bytes([lo, hi])
    }

    fn write_data_word(&mut self, val: u16, at: Cycle, irqs: &mut dyn IrqController) {
        let bytes = val.to_le_bytes();
        match self.phase {
            TransferPhase::WaitPacket => {
                let pos = usize::from(self.packet_pos);
                if pos + 2 <= 12 {
                    self.packet[pos] = bytes[0];
                    self.packet[pos + 1] = bytes[1];
                    self.packet_pos += 2;
                }
                if self.packet_pos >= 12 {
                    self.packet_pos = 0;
                    self.execute_spi_packet(at, irqs);
                }
            }
            TransferPhase::PioWrite => {
                self.pio_buf.extend_from_slice(&bytes);
                if self.pio_buf.len() >= usize::from(self.pio_write_len) {
                    let start = usize::from(self.pio_write_offset);
                    let len = usize::from(self.pio_write_len);
                    for i in 0..len {
                        let dst = start + i;
                        if dst < self.mode_table.len() {
                            self.mode_table[dst] = self.pio_buf[i];
                        }
                    }
                    self.pio_buf.clear();
                    self.complete_ok(irqs);
                }
            }
            _ => {}
        }
    }

    fn advance_cdda(&mut self, elapsed_cycles: u64) {
        if !self.cdda_playing || self.disc.is_none() {
            return;
        }
        let numerator =
            u128::from(self.cdda_cycle_accum) + u128::from(elapsed_cycles) * u128::from(AUDIO_HZ);
        let frames = (numerator / u128::from(SH4_HZ)) as usize;
        self.cdda_cycle_accum = (numerator % u128::from(SH4_HZ)) as u64;

        for _ in 0..frames {
            if !self.cdda_playing {
                break;
            }
            if !self.cdda_sector_loaded {
                if self.current_fad >= self.cdda_end_fad {
                    if self.cdda_repeat == 0x0F {
                        self.current_fad = self.cdda_start_fad;
                    } else if self.cdda_repeat > 0 {
                        self.cdda_repeat -= 1;
                        self.current_fad = self.cdda_start_fad;
                    } else {
                        self.cdda_playing = false;
                        self.drive_state = drive_state::PAUSE;
                        break;
                    }
                }
                let mut raw = [0u8; 2352];
                let ok = self
                    .disc
                    .as_deref_mut()
                    .is_some_and(|d| d.read_sector_raw(self.current_fad, &mut raw).is_ok());
                if !ok {
                    self.cdda_playing = false;
                    self.drive_state = drive_state::PAUSE;
                    break;
                }
                for (i, sample) in raw.as_chunks::<2>().0.iter().enumerate() {
                    self.cdda_sector_pcm[i] = i16::from_le_bytes(*sample);
                }
                if usize::from(self.cdda_sector_frame) >= CDDA_FRAMES_PER_SECTOR {
                    self.cdda_sector_frame = 0;
                }
                self.cdda_sector_loaded = true;
            }

            let idx = usize::from(self.cdda_sector_frame) * 2;
            self.cdda_audio_out.push(self.cdda_sector_pcm[idx]);
            self.cdda_audio_out.push(self.cdda_sector_pcm[idx + 1]);
            self.cdda_sector_frame += 1;
            if usize::from(self.cdda_sector_frame) >= CDDA_FRAMES_PER_SECTOR {
                self.cdda_sector_frame = 0;
                self.cdda_sector_loaded = false;
                self.current_fad = self.current_fad.saturating_add(1);
            }
        }
    }
}

impl GdromDrive for Gdrom {
    fn read_reg(&mut self, offset: u32, _size: u32, _at: Cycle) -> u32 {
        match offset {
            0x18 => u32::from(self.status), // ALT_STATUS (does not clear IRQ)
            0x80 => u32::from(self.read_pio_word()),
            0x84 => u32::from(self.error),
            0x88 => u32::from(self.int_reason),
            0x8C => u32::from(self.sect_num()),
            0x90 => u32::from(self.byte_count & 0xFF),
            0x94 => u32::from(self.byte_count >> 8),
            0x98 => u32::from(self.dev_select),
            0x9C => {
                // Reading STATUS acknowledges / clears GD-ROM ISTEXT[0].
                self.irq_asserted = false;
                self.irq_ack_pending = true;
                u32::from(self.status)
            }
            _ => 0,
        }
    }

    fn write_reg(
        &mut self,
        offset: u32,
        _size: u32,
        val: u32,
        at: Cycle,
        irqs: &mut dyn IrqController,
    ) {
        self.sync_irq(irqs);
        match offset {
            0x18 => {
                let prev_srst = (self.dev_ctrl & 0x04) != 0;
                self.dev_ctrl = val as u8;
                let cur_srst = (self.dev_ctrl & 0x04) != 0;
                if prev_srst && !cur_srst {
                    self.soft_reset_regs();
                    irqs.set_external(istext::GDROM, false);
                } else if (self.dev_ctrl & 0x02) != 0 {
                    irqs.set_external(istext::GDROM, false);
                }
            }
            0x80 => self.write_data_word(val as u16, at, irqs),
            0x84 => self.features = val as u8,
            0x88 => self.sect_cnt = val as u8,
            0x8C => {}
            0x90 => self.byte_count = (self.byte_count & 0xFF00) | (val as u16 & 0xFF),
            0x94 => self.byte_count = (self.byte_count & 0x00FF) | ((val as u16 & 0xFF) << 8),
            0x98 => self.dev_select = val as u8,
            0x9C => self.execute_ata_command(val as u8, at, irqs),
            _ => {}
        }
    }

    fn set_speed(&mut self, speed: DiscSpeed) {
        self.speed = speed;
    }

    fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController) {
        self.sync_irq(irqs);
        let elapsed = now.saturating_sub(self.last_cycle);
        self.last_cycle = now;

        if self.lid_open_cycles > 0 {
            if elapsed >= self.lid_open_cycles {
                self.lid_open_cycles = 0;
                self.drive_state =
                    if self.disc.is_some() { drive_state::PAUSE } else { drive_state::NO_DISC };
                self.sense_key = sense::UNIT_ATTENTION;
                self.sense_asc = 0x28;
                self.sense_ascq = 0x00;
            } else {
                self.lid_open_cycles -= elapsed;
            }
        }

        if self.phase == TransferPhase::WaitDelay && now >= self.event_deadline {
            let next = self.delayed_next_phase;
            self.delayed_next_phase = TransferPhase::Idle;
            match next {
                TransferPhase::DmaRead => self.activate_dma_phase(),
                TransferPhase::PioRead => self.load_next_pio_chunk(irqs),
                _ => self.complete_ok(irqs),
            }
        }

        if self.dma_done_irq_pending {
            self.dma_done_irq_pending = false;
            irqs.raise_normal(istnrm::GDROM_DMA_DONE);
            self.raise_gd_irq(irqs);
        }

        if elapsed > 0 && self.cdda_playing {
            self.advance_cdda(elapsed);
        }
    }

    fn dma_read_chunk(&mut self, dst: &mut [u8]) -> usize {
        if self.phase == TransferPhase::WaitDelay
            && self.delayed_next_phase == TransferPhase::DmaRead
        {
            self.activate_dma_phase();
        }
        if self.phase != TransferPhase::DmaRead {
            return 0;
        }
        let mut written = 0usize;
        let mut raw = [0u8; 2352];
        while written < dst.len() {
            if self.dma_sector_pos >= self.dma_sector_buf.len() {
                if self.dma_sectors_left == 0 {
                    break;
                }
                let ok = self
                    .disc
                    .as_deref_mut()
                    .is_some_and(|d| d.read_sector_raw(self.dma_fad, &mut raw).is_ok());
                if !ok {
                    self.dma_sectors_left = 0;
                    self.phase = TransferPhase::Idle;
                    self.drive_state = drive_state::ERROR;
                    self.sense_key = sense::MEDIUM_ERROR;
                    self.sense_asc = 0x11;
                    self.sense_ascq = 0x00;
                    self.status = status::DRDY | status::DSC | status::CHECK;
                    self.int_reason = int_reason::COMPLETE;
                    self.dma_done_irq_pending = true;
                    break;
                }
                self.dma_sector_buf.clear();
                self.dma_sector_pos = 0;
                extract_sector_fields(
                    &raw,
                    self.dma_sec_type,
                    self.dma_data_select,
                    &mut self.dma_sector_buf,
                );
                self.dma_fad = self.dma_fad.saturating_add(1);
                self.current_fad = self.dma_fad;
                self.dma_sectors_left -= 1;
            }

            let avail = self.dma_sector_buf.len() - self.dma_sector_pos;
            let take = (dst.len() - written).min(avail);
            dst[written..written + take].copy_from_slice(
                &self.dma_sector_buf[self.dma_sector_pos..self.dma_sector_pos + take],
            );
            self.dma_sector_pos += take;
            written += take;
        }

        self.dma_total_transferred = self.dma_total_transferred.saturating_add(written as u32);
        if self.phase == TransferPhase::DmaRead
            && self.dma_sectors_left == 0
            && self.dma_sector_pos >= self.dma_sector_buf.len()
        {
            self.phase = TransferPhase::Idle;
            self.drive_state = drive_state::PAUSE;
            self.status = status::DRDY | status::DSC;
            self.int_reason = int_reason::COMPLETE;
            self.dma_done_irq_pending = true;
        }
        written
    }

    fn identity(&self) -> Option<&DiscIdentity> {
        self.identity.as_ref()
    }
}

impl Stateful for Gdrom {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"GDRM", 1, |io, _v| {
            self.status.state(io);
            self.error.state(io);
            self.features.state(io);
            self.int_reason.state(io);
            self.sect_cnt.state(io);
            self.byte_count.state(io);
            self.dev_select.state(io);
            self.dev_ctrl.state(io);
            self.drive_state.state(io);
            self.sense_key.state(io);
            self.sense_asc.state(io);
            self.sense_ascq.state(io);
            self.current_fad.state(io);
            self.lid_open_cycles.state(io);
            self.mode_table.state(io);

            let mut phase = self.phase as u8;
            phase.state(io);
            let mut delayed = self.delayed_next_phase as u8;
            delayed.state(io);
            if io.loading() {
                match (TransferPhase::from_u8(phase), TransferPhase::from_u8(delayed)) {
                    (Some(p), Some(d)) => {
                        self.phase = p;
                        self.delayed_next_phase = d;
                    }
                    _ => {
                        io.fail("invalid GD-ROM transfer phase");
                        return;
                    }
                }
            }

            self.packet.state(io);
            self.packet_pos.state(io);
            self.pio_buf.state(io);
            let mut pio_pos = self.pio_pos as u32;
            pio_pos.state(io);
            self.pio_pos = pio_pos as usize;
            self.pio_write_offset.state(io);
            self.pio_write_len.state(io);
            self.pio_read_fad.state(io);
            self.pio_read_sectors_left.state(io);
            self.pio_read_sec_type.state(io);
            self.pio_read_data_select.state(io);
            let mut pio_limit = self.pio_chunk_limit as u32;
            pio_limit.state(io);
            self.pio_chunk_limit = pio_limit as usize;

            self.dma_fad.state(io);
            self.dma_sectors_left.state(io);
            self.dma_sec_type.state(io);
            self.dma_data_select.state(io);
            self.dma_sector_buf.state(io);
            let mut dma_pos = self.dma_sector_pos as u32;
            dma_pos.state(io);
            self.dma_sector_pos = dma_pos as usize;
            self.dma_total_transferred.state(io);
            self.dma_done_irq_pending.state(io);

            self.cdda_playing.state(io);
            self.cdda_start_fad.state(io);
            self.cdda_end_fad.state(io);
            self.cdda_repeat.state(io);
            self.cdda_sector_frame.state(io);
            self.cdda_cycle_accum.state(io);
            self.cdda_sector_loaded.state(io);
            self.last_cycle.state(io);
            self.event_deadline.state(io);
            self.irq_asserted.state(io);
            self.irq_ack_pending.state(io);

            if io.loading() {
                self.cdda_sector_loaded = false;
                self.cdda_audio_out.clear();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct TestIrqs {
        normal: u32,
        external: u32,
        error: u32,
    }

    impl IrqController for TestIrqs {
        fn raise_normal(&mut self, bits: u32) {
            self.normal |= bits;
        }
        fn set_external(&mut self, bits: u32, asserted: bool) {
            if asserted {
                self.external |= bits;
            } else {
                self.external &= !bits;
            }
        }
        fn raise_error(&mut self, bits: u32) {
            self.error |= bits;
        }
        fn sh4_irl(&self) -> u8 {
            if self.normal != 0 || self.external != 0 || self.error != 0 { 9 } else { 15 }
        }
    }

    struct MemDisc {
        kind: DiscKind,
        tracks: Vec<TrackEntry>,
        sectors: HashMap<u32, [u8; 2352]>,
    }

    impl MemDisc {
        fn make_mode1_sector(fad: u32, user: &[u8; 2048]) -> [u8; 2352] {
            let mut raw = [0u8; 2352];
            raw[1..11].fill(0xFF);
            raw[15] = 1;
            let _ = fad;
            raw[16..16 + 2048].copy_from_slice(user);
            raw
        }

        fn synthetic_gdrom(boot_filename: &str, boot_data: &[u8], wince: bool) -> Self {
            let mut sectors = HashMap::new();
            // Track 1 (SD data, FAD 150..200), Track 2 (SD audio, FAD 200..210),
            // Track 3 (HD data, FAD 45150..45300), Track 4 (HD audio, FAD 45300..45304).
            let tracks = vec![
                TrackEntry {
                    number: 1,
                    start_fad: 150,
                    end_fad: 200,
                    is_data: true,
                    high_density: false,
                },
                TrackEntry {
                    number: 2,
                    start_fad: 200,
                    end_fad: 210,
                    is_data: false,
                    high_density: false,
                },
                TrackEntry {
                    number: 3,
                    start_fad: 45_150,
                    end_fad: 45_300,
                    is_data: true,
                    high_density: true,
                },
                TrackEntry {
                    number: 4,
                    start_fad: 45_300,
                    end_fad: 45_304,
                    is_data: false,
                    high_density: true,
                },
            ];

            // IP.BIN at FAD 45150.
            let mut ip = [b' '; 2048];
            ip[0x00..0x0F].copy_from_slice(b"SEGA SEGAKATANA");
            ip[0x30..0x33].copy_from_slice(b"JUE");
            ip[0x38..0x3F].copy_from_slice(if wince { b"0799A11" } else { b"0799A10" });
            ip[0x40..0x48].copy_from_slice(b"MK-51000");
            ip[0x4A..0x50].copy_from_slice(b"V1.004");
            ip[0x50..0x58].copy_from_slice(b"19991231");
            ip[0x60..0x60 + boot_filename.len()].copy_from_slice(boot_filename.as_bytes());
            ip[0x80..0x8A].copy_from_slice(b"TEST DREAM");
            sectors.insert(45_150, Self::make_mode1_sector(45_150, &ip));

            // ISO 9660 PVD at FAD 45166 (LBA 45016).
            let mut pvd = [0u8; 2048];
            pvd[0] = 0x01;
            pvd[1..6].copy_from_slice(b"CD001");
            pvd[6] = 0x01;
            pvd[40..48].copy_from_slice(b"DC_TEST ");
            pvd[80..84].copy_from_slice(&504_150u32.to_le_bytes());
            pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
            // Root dir record at byte 156: LBA 45020, size 2048.
            pvd[156] = 34;
            pvd[158..162].copy_from_slice(&45_020u32.to_le_bytes());
            pvd[166..170].copy_from_slice(&2048u32.to_le_bytes());
            pvd[181] = 0x02;
            sectors.insert(45_166, Self::make_mode1_sector(45_166, &pvd));

            // Root directory at FAD 45170 (LBA 45020).
            let mut dir = [0u8; 2048];
            let iso_name = format!("{boot_filename};1");
            let rec_len = (33 + iso_name.len() + 1) & !1;
            dir[0] = rec_len as u8;
            dir[2..6].copy_from_slice(&45_030u32.to_le_bytes());
            dir[10..14].copy_from_slice(&(boot_data.len() as u32).to_le_bytes());
            dir[25] = 0x00;
            dir[32] = iso_name.len() as u8;
            dir[33..33 + iso_name.len()].copy_from_slice(iso_name.as_bytes());
            sectors.insert(45_170, Self::make_mode1_sector(45_170, &dir));

            // Boot binary at LBA 45030 (FAD 45180).
            for (i, chunk) in boot_data.chunks(2048).enumerate() {
                let mut sec = [0u8; 2048];
                sec[..chunk.len()].copy_from_slice(chunk);
                let fad = 45_180 + i as u32;
                sectors.insert(fad, Self::make_mode1_sector(fad, &sec));
            }

            // CD-DA audio sectors at Track 4 (FAD 45300..45304): recognizable ramp samples.
            for s in 0..4u32 {
                let mut audio = [0u8; 2352];
                for frame in 0..CDDA_FRAMES_PER_SECTOR {
                    let l = ((s as i16) * 1000).wrapping_add(frame as i16);
                    let r = -l;
                    audio[frame * 4..frame * 4 + 2].copy_from_slice(&l.to_le_bytes());
                    audio[frame * 4 + 2..frame * 4 + 4].copy_from_slice(&r.to_le_bytes());
                }
                sectors.insert(45_300 + s, audio);
            }

            Self { kind: DiscKind::GdRom, tracks, sectors }
        }
    }

    impl DiscSource for MemDisc {
        fn kind(&self) -> DiscKind {
            self.kind
        }
        fn tracks(&self) -> &[TrackEntry] {
            &self.tracks
        }
        fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String> {
            if let Some(sec) = self.sectors.get(&fad) {
                *out = *sec;
                Ok(())
            } else {
                Err(format!("missing test sector at FAD {fad}"))
            }
        }
    }

    fn send_packet(gd: &mut Gdrom, pkt: [u8; 12], dma: bool, at: Cycle, irqs: &mut TestIrqs) {
        gd.write_reg(0x84, 1, u32::from(dma), at, irqs);
        gd.write_reg(0x9C, 1, u32::from(ata_cmd::PACKET), at, irqs);
        assert_eq!(gd.read_reg(0x88, 1, at) as u8, int_reason::PACKET_WAIT);
        for chunk in pkt.as_chunks::<2>().0 {
            let word = u16::from_le_bytes(*chunk);
            gd.write_reg(0x80, 2, u32::from(word), at, irqs);
        }
    }

    fn read_pio_all(gd: &mut Gdrom, at: Cycle) -> Vec<u8> {
        let len = (gd.read_reg(0x90, 1, at) | (gd.read_reg(0x94, 1, at) << 8)) as usize;
        let mut out = Vec::with_capacity(len);
        let words = len.div_ceil(2);
        for _ in 0..words {
            let w = gd.read_reg(0x80, 2, at) as u16;
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    #[test]
    fn spi_commands_toc_sessions_mode_and_security() {
        let mut gd = Gdrom::new();
        gd.set_speed(DiscSpeed::Fast);
        let mut disc = MemDisc::synthetic_gdrom("1ST_READ.BIN", &[0x5A; 3000], false);
        let id = identify_disc(&mut disc, Some(DiscFormat::Gdi)).unwrap();
        assert_eq!(id.product_number, "MK-51000");
        assert_eq!(id.boot_filename, "1ST_READ.BIN");
        assert_eq!(id.id.len(), 40);
        gd.mount(Box::new(disc), id);

        let mut irqs = TestIrqs::default();
        // SECT_NUM reports GD-ROM (0x8) + PAUSE (0x1).
        assert_eq!(gd.read_reg(0x8C, 1, 0) as u8, 0x81);

        // TEST_UNIT
        send_packet(
            &mut gd,
            [spi_cmd::TEST_UNIT, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            false,
            0,
            &mut irqs,
        );
        assert_eq!(irqs.external & istext::GDROM, istext::GDROM);
        assert_eq!(gd.read_reg(0x9C, 1, 0) as u8 & status::CHECK, 0);

        // GET_TOC High-Density (area=1, 408 bytes)
        send_packet(
            &mut gd,
            [spi_cmd::GET_TOC, 0x01, 0, 0x01, 0x98, 0, 0, 0, 0, 0, 0, 0],
            false,
            10,
            &mut irqs,
        );
        let toc = read_pio_all(&mut gd, 10);
        assert_eq!(toc.len(), 408);
        // Track 3 slot (index 2): ctrl_adr=0x41, FAD=45150 (0x00B05E)
        assert_eq!(&toc[8..12], &[0x41, 0x00, 0xB0, 0x5E]);
        // Start track = 3, End track = 4, Lead-out = 549300 (0x0861B4)
        assert_eq!(toc[397], 3);
        assert_eq!(toc[401], 4);
        assert_eq!(&toc[405..408], &[0x08, 0x61, 0xB4]);

        // REQ_SES session 0 (2 sessions) and session 2 (track 3 @ FAD 45150)
        send_packet(
            &mut gd,
            [spi_cmd::REQ_SES, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0],
            false,
            20,
            &mut irqs,
        );
        let ses0 = read_pio_all(&mut gd, 20);
        assert_eq!(ses0[2], 2);
        send_packet(
            &mut gd,
            [spi_cmd::REQ_SES, 0, 2, 0, 6, 0, 0, 0, 0, 0, 0, 0],
            false,
            30,
            &mut irqs,
        );
        let ses2 = read_pio_all(&mut gd, 30);
        assert_eq!(ses2[2], 3);
        assert_eq!(&ses2[3..6], &[0x00, 0xB0, 0x5E]);

        // SET_MODE + REQ_MODE roundtrip
        send_packet(
            &mut gd,
            [spi_cmd::SET_MODE, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0],
            false,
            40,
            &mut irqs,
        );
        gd.write_reg(0x80, 2, 0x3412, 40, &mut irqs);
        gd.write_reg(0x80, 2, 0x7856, 40, &mut irqs);
        send_packet(
            &mut gd,
            [spi_cmd::REQ_MODE, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0],
            false,
            50,
            &mut irqs,
        );
        assert_eq!(read_pio_all(&mut gd, 50), vec![0x12, 0x34, 0x56, 0x78]);

        // Security 0x70 / 0x71
        send_packet(
            &mut gd,
            [spi_cmd::CHK_SECU, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            false,
            60,
            &mut irqs,
        );
        assert_eq!(gd.read_reg(0x9C, 1, 60) as u8 & status::CHECK, 0);
        send_packet(
            &mut gd,
            [spi_cmd::READ_SECU, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0],
            false,
            70,
            &mut irqs,
        );
        assert_eq!(read_pio_all(&mut gd, 70).len(), 16);
    }

    #[test]
    fn cd_read_pio_and_g1_dma_and_iso9660_boot_binary() {
        let payload: Vec<u8> = (0..5000u32).map(|i| (i * 13 + 7) as u8).collect();
        let mut gd = Gdrom::new();
        gd.set_speed(DiscSpeed::Fast);
        let mut disc = MemDisc::synthetic_gdrom("0WINCEOS.BIN", &payload, true);
        let id = identify_disc(&mut disc, Some(DiscFormat::Cue)).unwrap();
        assert_eq!(id.boot_filename, "0WINCEOS.BIN");
        gd.mount(Box::new(disc), id);

        // Verify ISO 9660 reads exact boot binary.
        let vol = gd.open_iso9660().unwrap();
        let boot_bytes = vol.read_file(gd.disc_mut().unwrap(), "0WINCEOS.BIN").unwrap();
        assert_eq!(boot_bytes, payload);

        let mut irqs = TestIrqs::default();
        // PIO CD_READ 2048B user data at FAD 45180 (3 sectors = 6144 bytes; pkt[1]=0x24 = Data + Mode 1).
        send_packet(
            &mut gd,
            [spi_cmd::CD_READ, 0x24, 0x00, 0xB0, 0x7C, 0, 0, 0, 0, 0, 3, 0],
            false,
            0,
            &mut irqs,
        );
        let pio_data = read_pio_all(&mut gd, 0);
        assert_eq!(pio_data.len(), 6144);
        assert_eq!(&pio_data[..5000], &payload[..]);

        // PIO CD_READ whole raw 2352B sector (pkt[1]=0x10 = CDROM_READ_WHOLE_SECTOR).
        send_packet(
            &mut gd,
            [spi_cmd::CD_READ, 0x10, 0x00, 0xB0, 0x7C, 0, 0, 0, 0, 0, 1, 0],
            false,
            50,
            &mut irqs,
        );
        let raw_whole = read_pio_all(&mut gd, 50);
        assert_eq!(raw_whole.len(), 2352);
        assert_eq!(&raw_whole[16..16 + 2048], &payload[..2048]);

        // GD-DMA CD_READ 2048B user data at FAD 45180 (3 sectors) into Main RAM.
        irqs.normal = 0;
        send_packet(
            &mut gd,
            [spi_cmd::CD_READ, 0x24, 0x00, 0xB0, 0x7C, 0, 0, 0, 0, 0, 3, 0],
            true,
            100,
            &mut irqs,
        );
        assert!(gd.dma_active());
        let mut ram = vec![0u8; 65536];
        let xfer = gd.run_g1_dma(0x0000_1000, 6144, &mut ram, &mut irqs);
        assert_eq!(xfer, 6144);
        assert_eq!(&ram[0x1000..0x1000 + 5000], &payload[..]);
        assert_ne!(irqs.normal & istnrm::GDROM_DMA_DONE, 0);
    }

    #[test]
    fn cdda_playback_console_timing_and_savestate_roundtrip() {
        let mut gd = Gdrom::new();
        gd.set_speed(DiscSpeed::Console);
        let disc = MemDisc::synthetic_gdrom("1ST_READ.BIN", &[1, 2, 3, 4], false);
        gd.mount(Box::new(disc), DiscIdentity::default());

        let mut irqs = TestIrqs::default();
        // Start CD_PLAY from FAD 45300 to 45302 with repeat = 1.
        send_packet(
            &mut gd,
            [spi_cmd::CD_PLAY, 0x01, 0x00, 0xB0, 0xF4, 0, 0x01, 0, 0x00, 0xB0, 0xF6, 0],
            false,
            0,
            &mut irqs,
        );
        assert!(gd.is_cdda_playing());

        // Advance 1/75th of a second (rounded up: 2,666,667 SH-4 cycles) -> 588 stereo frames (1176 i16s).
        gd.step_to(SH4_HZ.div_ceil(75), &mut irqs);
        let mut pcm = Vec::new();
        gd.drain_cdda_audio(&mut pcm);
        assert_eq!(pcm.len(), CDDA_FRAMES_PER_SECTOR * 2);
        assert_eq!(pcm[0], 0);
        assert_eq!(pcm[2], 1);
        assert_eq!(pcm[3], -1);

        // Save state, advance further, then reload and verify state restored.
        let mut save_io = StateIo::save();
        gd.state(&mut save_io);
        let bytes = save_io.into_bytes();
        let saved_fad = gd.current_fad();

        gd.step_to(SH4_HZ / 15, &mut irqs);
        assert_ne!(gd.current_fad(), saved_fad);

        let mut load_io = StateIo::load(bytes);
        gd.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(gd.current_fad(), saved_fad);
        assert!(gd.is_cdda_playing());
    }

    #[test]
    fn ata_commands_get_scd_seek_scan_errors_console_delay_and_lid_swap() {
        let mut gd = Gdrom::new();
        let mut irqs = TestIrqs::default();

        // No disc: TEST_UNIT fails with NOT_READY + REQ_ERROR reads and clears sense.
        send_packet(
            &mut gd,
            [spi_cmd::TEST_UNIT, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            false,
            0,
            &mut irqs,
        );
        assert_ne!(gd.read_reg(0x9C, 1, 0) as u8 & status::CHECK, 0);
        send_packet(
            &mut gd,
            [spi_cmd::REQ_ERROR, 0, 0, 0, 10, 0, 0, 0, 0, 0, 0, 0],
            false,
            10,
            &mut irqs,
        );
        let err = read_pio_all(&mut gd, 10);
        assert_eq!(err.len(), 10);
        assert_eq!(err[0], 0xF0);
        assert_eq!(err[2], sense::NOT_READY);

        // ATA_IDENTIFY_PACKET returns 512 bytes.
        gd.write_reg(0x9C, 1, u32::from(ata_cmd::IDENTIFY_PACKET), 20, &mut irqs);
        let ident = read_pio_all(&mut gd, 20);
        assert_eq!(ident.len(), 512);
        assert_eq!(u16::from_le_bytes([ident[0], ident[1]]), 0x8580);

        // ATA_SET_FEATURES (MWDMA mode 2) and ATA_SOFT_RESET.
        gd.write_reg(0x84, 1, 0x03, 30, &mut irqs);
        gd.write_reg(0x88, 1, 0x22, 30, &mut irqs);
        gd.write_reg(0x9C, 1, u32::from(ata_cmd::SET_FEATURES), 30, &mut irqs);
        assert_eq!(gd.read_reg(0x9C, 1, 30) as u8 & status::CHECK, 0);
        gd.write_reg(0x9C, 1, u32::from(ata_cmd::SOFT_RESET), 40, &mut irqs);
        assert_eq!(irqs.external & istext::GDROM, 0);

        // Mount disc with Console speed and verify read delay defers DRQ until step_to deadline.
        let disc = MemDisc::synthetic_gdrom("0.BIN", &[0xAB; 2048], false);
        gd.set_speed(DiscSpeed::Console);
        gd.mount(Box::new(disc), DiscIdentity::default());

        // CD_SEEK and CD_SCAN and GET_SCD (Q-subchannel format 1 = 14 bytes).
        send_packet(
            &mut gd,
            [spi_cmd::CD_SEEK, 0x01, 0x00, 0xB0, 0x5E, 0, 0, 0, 0, 0, 0, 0],
            false,
            50,
            &mut irqs,
        );
        assert_eq!(gd.current_fad(), 45_150);
        send_packet(
            &mut gd,
            [spi_cmd::GET_SCD, 0x01, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0],
            false,
            60,
            &mut irqs,
        );
        let scd = read_pio_all(&mut gd, 60);
        assert_eq!(scd.len(), 14);
        assert_eq!(scd[4], 0x41); // data track
        assert_eq!(scd[5], 3); // track 3

        send_packet(
            &mut gd,
            [spi_cmd::CD_SCAN, 0x01, 0x00, 0xB0, 0x60, 0, 0, 0, 0, 0, 0, 0],
            false,
            70,
            &mut irqs,
        );
        assert_eq!(gd.read_reg(0x8C, 1, 70) as u8 & 0x0F, drive_state::SCAN);

        // Console-speed PIO CD_READ raw 2352B (data_select=0xF) is initially BSY until step_to.
        send_packet(
            &mut gd,
            [spi_cmd::CD_READ, 0xF0, 0x00, 0xB0, 0x7C, 0, 0, 0, 0, 0, 1, 0],
            false,
            100,
            &mut irqs,
        );
        assert_ne!(gd.read_reg(0x18, 1, 100) as u8 & status::BSY, 0);
        gd.step_to(1_000_000, &mut irqs);
        assert_eq!(gd.read_reg(0x18, 1, 1_000_000) as u8 & status::BSY, 0);
        assert_ne!(gd.read_reg(0x18, 1, 1_000_000) as u8 & status::DRQ, 0);
        let raw_sec = read_pio_all(&mut gd, 1_000_000);
        assert_eq!(raw_sec.len(), 2352);
        assert_eq!(raw_sec[15], 1);
        assert_eq!(raw_sec[16], 0xAB);

        // Lid swap raises OPEN during lid_open_cycles, then UNIT_ATTENTION once closed.
        let disc2 = MemDisc::synthetic_gdrom("1ST_READ.BIN", &[0xCD; 2048], false);
        gd.swap_disc(Box::new(disc2), DiscIdentity::default(), 500);
        assert_eq!(gd.read_reg(0x8C, 1, 1_000_000) as u8 & 0x0F, drive_state::OPEN);
        gd.step_to(1_001_000, &mut irqs);
        send_packet(
            &mut gd,
            [spi_cmd::TEST_UNIT, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            false,
            1_001_000,
            &mut irqs,
        );
        assert_ne!(gd.read_reg(0x9C, 1, 1_001_000) as u8 & status::CHECK, 0);
        assert_eq!((gd.read_reg(0x84, 1, 1_001_000) as u8) >> 4, sense::UNIT_ATTENTION);
    }

    /// Optional local library verification test (run with `DCEMU_TEST_ROMS_DIR=<dir>
    /// cargo test -p dc-gdrom -- --ignored --nocapture`). Strictly read-only.
    #[test]
    #[ignore = "requires local DCEMU_TEST_ROMS_DIR environment variable"]
    fn verify_local_rom_library_read_only() {
        let dir = std::env::var("DCEMU_TEST_ROMS_DIR")
            .expect("set DCEMU_TEST_ROMS_DIR to a Dreamcast ROM directory");
        let root = std::path::Path::new(&dir);
        let mut entries: Vec<_> = std::fs::read_dir(root)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        entries.sort();

        let mut cue_ok = 0usize;
        let mut zip_ok = 0usize;
        for path in &entries {
            if path.is_dir() {
                let cue_path = std::fs::read_dir(path)
                    .expect("read game dir")
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")));
                let Some(cue_path) = cue_path else { continue };
                let mut src = ForgeDiscSource::open(&cue_path)
                    .unwrap_or_else(|e| panic!("open {}: {e}", cue_path.display()));
                assert_eq!(src.kind(), DiscKind::GdRom);
                let id = identify_disc(&mut src, Some(DiscFormat::Cue))
                    .unwrap_or_else(|e| panic!("identify {}: {e}", cue_path.display()));
                let vol = Iso9660Volume::open_boot_session(&mut src)
                    .unwrap_or_else(|e| panic!("iso9660 {}: {e}", cue_path.display()));
                let entry = vol.find_entry(&mut src, &id.boot_filename).unwrap_or_else(|e| {
                    panic!("find {} in {}: {e}", id.boot_filename, cue_path.display())
                });
                assert!(entry.size > 0, "empty boot binary in {}", cue_path.display());
                // Read first sector of boot binary to confirm data readability.
                let mut first_boot_sec = [0u8; 2048];
                src.read_sector_data(entry.lba + 150, &mut first_boot_sec).unwrap();
                // Also verify GET_TOC HD + REQ_SES work cleanly.
                let toc = build_toc(&src, 1).unwrap();
                assert_eq!(toc[397], 3);
                let ses = build_session_info(&src, 0, drive_state::PAUSE).unwrap();
                assert_eq!(ses[2], 2);
                println!(
                    "CUE OK: {} | prod={} | boot={} ({}B @ LBA {}) | tracks={} | sha1={}",
                    id.title,
                    id.product_number,
                    id.boot_filename,
                    entry.size,
                    entry.lba,
                    src.tracks().len(),
                    &id.id[..12],
                );
                cue_ok += 1;
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) && zip_ok < 3
            {
                let mut src = ForgeDiscSource::open_start(path)
                    .unwrap_or_else(|e| panic!("open_start zip {}: {e}", path.display()));
                assert_eq!(src.kind(), DiscKind::GdRom);
                let id = identify_disc(&mut src, Some(DiscFormat::Cue))
                    .unwrap_or_else(|e| panic!("identify zip {}: {e}", path.display()));
                let vol = Iso9660Volume::open_boot_session(&mut src)
                    .unwrap_or_else(|e| panic!("iso9660 zip {}: {e}", path.display()));
                let entry = vol.find_entry(&mut src, &id.boot_filename).unwrap_or_else(|e| {
                    panic!("find {} in zip {}: {e}", id.boot_filename, path.display())
                });
                assert!(entry.size > 0);
                println!(
                    "ZIP OK (open_start): {} | prod={} | boot={} ({}B @ LBA {})",
                    id.title, id.product_number, id.boot_filename, entry.size, entry.lba
                );
                zip_ok += 1;
            }
        }
        println!("VERIFIED: {cue_ok} Redump .cue discs + {zip_ok} .zip archives!");
        assert!(cue_ok > 0);
    }

    #[test]
    fn streaming_opened_and_open_with_virtual_gdi_and_elf() {
        use std::collections::HashMap;
        use std::io::Cursor;
        use std::sync::Arc;

        struct MemReadAt(Vec<u8>);
        impl opened::ReadAt for MemReadAt {
            fn size(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
                let start = usize::try_from(offset).map_err(io::Error::other)?;
                let slice =
                    self.0.get(start..start + bytes.len()).ok_or(io::ErrorKind::UnexpectedEof)?;
                bytes.copy_from_slice(slice);
                Ok(())
            }
        }

        // Build a minimal 3-track virtual GD-ROM .gdi (2048-byte Track 1/3, 2352-byte Track 2)
        // with a valid IP.BIN header in Track 3 (LBA 45,000).
        let mut t1 = vec![0u8; 4 * 2048];
        t1[..15].copy_from_slice(b"SEGA SEGAKATANA");
        let t2 = vec![0u8; 4 * 2352];
        let mut t3 = vec![0u8; 18 * 2048];
        t3[..256].fill(b' ');
        t3[0x00..0x0F].copy_from_slice(b"SEGA SEGAKATANA");
        t3[0x30..0x31].copy_from_slice(b"U");
        t3[0x40..0x48].copy_from_slice(b"MK-51000");
        t3[0x4A..0x50].copy_from_slice(b"V1.000");
        t3[0x60..0x6C].copy_from_slice(b"1ST_READ.BIN");
        t3[0x80..0x8B].copy_from_slice(b"STREAM TEST");
        let gdi_sheet = b"3\n1 0 4 2048 track01.iso 0\n2 450 0 2352 track02.raw 0\n3 45000 4 2048 track03.iso 0\n".to_vec();
        let elf_bytes = b"\x7fELFvirtual-stream-test".to_vec();

        let mut map: HashMap<String, Vec<u8>> = HashMap::new();
        map.insert("game.gdi".into(), gdi_sheet);
        map.insert("track01.iso".into(), t1);
        map.insert("track02.raw".into(), t2);
        map.insert("track03.iso".into(), t3);
        map.insert("brew.elf".into(), elf_bytes.clone());
        let map = Arc::new(map);

        // 1. Test ForgeDiscSource::open_with + Gdrom::mount_with (zero filesystem, no registry).
        let map_with = Arc::clone(&map);
        let mut gdrom_with = Gdrom::new();
        let id_with = gdrom_with
            .mount_with(Path::new("game.gdi"), move |name| {
                let data = map_with.get(name).cloned().ok_or(io::ErrorKind::NotFound)?;
                Ok(Box::new(Cursor::new(data)) as Box<dyn Source>)
            })
            .expect("mount_with virtual gdi");
        assert_eq!(id_with.title, "STREAM TEST");
        assert_eq!(id_with.product_number, "MK-51000");
        assert_eq!(id_with.format, Some(DiscFormat::Gdi));
        assert!(gdrom_with.has_disc());

        // 2. Test forge_disc::opened::provide_sources + identify_opened + mount_opened.
        let root = Path::new("/virtual-dc-stream");
        let map_src = Arc::clone(&map);
        let opener: opened::SourceOpener = Arc::new(move |path: &Path| {
            let name = path.file_name().and_then(|n| n.to_str()).ok_or(io::ErrorKind::NotFound)?;
            let data = map_src.get(name).cloned().ok_or(io::ErrorKind::NotFound)?;
            Ok(Arc::new(MemReadAt(data)) as Arc<dyn opened::ReadAt>)
        });
        opened::provide_sources(root, Arc::clone(&opener));

        let gdi_path = root.join("game.gdi");
        let id_opened = identify_opened(&gdi_path).expect("identify_opened virtual gdi");
        assert_eq!(id_opened.id, id_with.id);
        assert_eq!(id_opened.title, "STREAM TEST");

        let mut gdrom_opened = Gdrom::new();
        let mounted = gdrom_opened.mount_opened(&gdi_path).expect("mount_opened virtual gdi");
        assert_eq!(mounted.id, id_with.id);

        let elf_path = root.join("brew.elf");
        let elf_id = identify_opened(&elf_path).expect("identify_opened virtual elf");
        assert_eq!(elf_id.format, Some(DiscFormat::Elf));
        assert_eq!(elf_id.id, sha1_hex(&elf_bytes));
        assert_eq!(read_opened_bytes(&elf_path, 1024).expect("read_opened_bytes"), elf_bytes);

        opened::withdraw_sources(root, &opener);
    }

    #[test]
    fn cdda_savestate_preserves_mid_sector_frame_position() {
        struct RampAudioDisc;
        impl DiscSource for RampAudioDisc {
            fn kind(&self) -> DiscKind {
                DiscKind::CdDa
            }
            fn tracks(&self) -> &[TrackEntry] {
                &[TrackEntry {
                    number: 1,
                    start_fad: 150,
                    end_fad: 160,
                    is_data: false,
                    high_density: false,
                }]
            }
            fn read_sector_raw(&mut self, fad: u32, out: &mut [u8; 2352]) -> Result<(), String> {
                for frame in 0..CDDA_FRAMES_PER_SECTOR {
                    let l = ((fad * 1000 + frame as u32) & 0x7FFF) as i16;
                    let r = -l;
                    let off = frame * 4;
                    out[off..off + 2].copy_from_slice(&l.to_le_bytes());
                    out[off + 2..off + 4].copy_from_slice(&r.to_le_bytes());
                }
                Ok(())
            }
        }

        let mut a = Gdrom::new();
        a.mount(Box::new(RampAudioDisc), DiscIdentity::default());
        a.start_cdda(150, 155, 0);
        let mut irqs_a = TestIrqs::default();
        // Step ~250 audio frames (mid-sector inside FAD 150).
        let mid_cycle = (250 * SH4_HZ) / u64::from(AUDIO_HZ);
        a.step_to(mid_cycle, &mut irqs_a);
        assert!(a.cdda_sector_frame > 100 && a.cdda_sector_frame < 500);
        let mut tmp = Vec::new();
        a.drain_cdda_audio(&mut tmp);

        let saved = dc_bus::state::save_bytes(&mut a);
        let mut b = Gdrom::new();
        b.mount(Box::new(RampAudioDisc), DiscIdentity::default());
        dc_bus::state::load_bytes(&mut b, saved).expect("load gdrom state");
        assert_eq!(b.cdda_sector_frame, a.cdda_sector_frame);

        let mut irqs_b = TestIrqs::default();
        let end_cycle = mid_cycle + (700 * SH4_HZ) / u64::from(AUDIO_HZ);
        a.step_to(end_cycle, &mut irqs_a);
        b.step_to(end_cycle, &mut irqs_b);

        let mut pcm_a = Vec::new();
        let mut pcm_b = Vec::new();
        a.drain_cdda_audio(&mut pcm_a);
        b.drain_cdda_audio(&mut pcm_b);
        assert_eq!(pcm_a, pcm_b, "mid-sector CD-DA audio must match identically after reload");
        assert_eq!(a.current_fad, b.current_fad);
        assert_eq!(a.cdda_sector_frame, b.cdda_sector_frame);
    }

    #[test]
    fn data_data_multisession_milcd_restores_omitted_session_gap() {
        use std::io::Cursor;

        // Build a 2-track Data/Data CUE image (no Orange Book 11400-sector gap
        // between Session 1 Track 1 and Session 2 Track 2, matching CHT2 CHDs
        // of unlicensed FCD MIL-CD discs).
        const GAP: u32 = 11_400;
        const T1_SECTORS: usize = 100;
        const T2_RAW_LBA: u32 = T1_SECTORS as u32;
        const ROOT_DELTA: u32 = 23;
        const ROOT_LBA: u32 = T2_RAW_LBA + GAP + ROOT_DELTA;

        let t1 = vec![0u8; T1_SECTORS * 2048];
        let mut t2 = vec![0u8; 32 * 2048];
        // Track 2 +0: IP.BIN header
        t2[0..15].copy_from_slice(b"SEGA SEGAKATANA");
        // Track 2 +16: ISO 9660 PVD pointing root_lba to T2_RAW_LBA + GAP + 23
        let pvd = &mut t2[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[158..162].copy_from_slice(&ROOT_LBA.to_le_bytes());
        pvd[162..166].copy_from_slice(&ROOT_LBA.to_be_bytes());
        // Track 2 +23: Root directory sector with '.' self-entry pointing at ROOT_LBA
        let root = &mut t2[(ROOT_DELTA as usize) * 2048..(ROOT_DELTA as usize + 1) * 2048];
        root[0] = 34;
        root[2..6].copy_from_slice(&ROOT_LBA.to_le_bytes());
        root[6..10].copy_from_slice(&ROOT_LBA.to_be_bytes());
        root[25] = 0x02; // directory
        root[32] = 1;
        root[33] = 0x00; // '.' self-entry
        // Track 2 +24: Boot payload sentinel
        t2[24 * 2048..24 * 2048 + 8].copy_from_slice(b"FCD_BOOT");

        let cue = "\
FILE \"track01.bin\" BINARY
  TRACK 01 MODE1/2048
    INDEX 01 00:00:00
FILE \"track02.bin\" BINARY
  TRACK 02 MODE1/2048
    INDEX 01 00:00:00
";
        let disc = Disc::from_cue(cue, |name| match name {
            "track01.bin" => Ok(Box::new(Cursor::new(t1.clone())) as Box<dyn Source>),
            "track02.bin" => Ok(Box::new(Cursor::new(t2.clone())) as Box<dyn Source>),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        })
        .expect("parse data/data cue");

        let mut src = ForgeDiscSource::new(disc);
        assert_eq!(src.tracks().len(), 2);
        assert!(src.tracks()[0].is_data);
        assert!(src.tracks()[1].is_data);
        assert_eq!(src.tracks()[1].start_fad, T2_RAW_LBA + GAP + 150);
        assert_eq!(src.sessions().len(), 2);
        assert_eq!(src.sessions()[1].start, T2_RAW_LBA + GAP);

        let mut sec = [0u8; 2048];
        src.read_sector_data(ROOT_LBA + 150, &mut sec).expect("read shifted root dir");
        assert_eq!(sec[0], 34);
        assert_eq!(u32::from_le_bytes([sec[2], sec[3], sec[4], sec[5]]), ROOT_LBA);

        src.read_sector_data(ROOT_LBA + 1 + 150, &mut sec).expect("read shifted boot file");
        assert_eq!(&sec[0..8], b"FCD_BOOT");
    }
}
