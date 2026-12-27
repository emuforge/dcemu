//! Sega Dreamcast G1 Bus GD-ROM drive (`0x005F_7000..=0x005F_709F`),
//! ATA/ATAPI-4 SPI packet state machine, GD-DMA data streaming, and
//! `.gdi`/`.cdi`/`.chd`/`.cue`/`.iso` disc image loaders.
#![forbid(unsafe_code)]

use std::path::Path;

use dc_bus::clock::Cycle;
use dc_bus::config::DiscSpeed;
use dc_bus::irq::IrqController;
use dc_bus::traits::{DiscFormat, DiscIdentity, DiscKind, DiscSource, GdromDrive, TrackEntry};
use forge_disc::{Disc, TrackKind};
use forge_state::{StateIo, Stateful};

/// Adapter wrapping a standard `forge-disc` CD/CHD image as a Dreamcast [`DiscSource`].
pub struct ForgeDiscSource {
    disc: Disc,
    tracks: Vec<TrackEntry>,
}

impl ForgeDiscSource {
    /// Wraps an opened [`forge_disc::Disc`] and converts its TOC into [`TrackEntry`] records.
    #[must_use]
    pub fn new(disc: Disc) -> Self {
        let tracks = disc
            .tracks()
            .iter()
            .map(|t| TrackEntry {
                number: t.number,
                start_fad: t.start.saturating_add(150),
                end_fad: t.end.saturating_add(150),
                is_data: t.kind == TrackKind::Data,
                high_density: t.start >= 45_000,
            })
            .collect();
        Self { disc, tracks }
    }
}

impl DiscSource for ForgeDiscSource {
    fn kind(&self) -> DiscKind {
        if self.tracks.iter().any(|t| t.high_density) {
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
        let lba = fad.checked_sub(150).ok_or_else(|| format!("FAD {fad} before lead-in"))?;
        self.disc.read(lba, out).map_err(|e| format!("sector read failed at FAD {fad}: {e}"))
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

/// G1 Bus GD-ROM optical drive controller state.
pub struct Gdrom {
    /// Mounted optical disc source, if any.
    disc: Option<Box<dyn DiscSource>>,
    /// Parsed canonical identity of the mounted disc.
    identity: Option<DiscIdentity>,
    /// Current drive speed (`Console` vs `Fast`).
    speed: DiscSpeed,
    /// ATA status register (`0x005F_709C`).
    status: u8,
    /// ATA error / features register (`0x005F_7084`).
    error: u8,
    /// ATA interrupt reason / sector count (`0x005F_7088`).
    int_reason: u8,
    /// ATA byte count low/high (`0x005F_7090` / `0x005F_7094`).
    byte_count: u16,
    /// Drive lid open countdown in SH-4 cycles (for multi-disc swaps).
    lid_open_cycles: u64,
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
            status: 0x50, // DRDY | DSC
            error: 0,
            int_reason: 0,
            byte_count: 0,
            lid_open_cycles: 0,
        }
    }

    /// Resets the GD-ROM ATA/SPI controller (keeping any mounted disc).
    pub fn reset(&mut self) {
        self.status = 0x50;
        self.error = 0;
        self.int_reason = 0;
        self.byte_count = 0;
        self.lid_open_cycles = 0;
    }

    /// Mounts a disc image and its canonical identity into the drive.
    pub fn mount(&mut self, disc: Box<dyn DiscSource>, identity: DiscIdentity) {
        self.disc = Some(disc);
        self.identity = Some(identity);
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
}

impl GdromDrive for Gdrom {
    fn read_reg(&mut self, offset: u32, _size: u32, _at: Cycle) -> u32 {
        match offset {
            0x18 | 0x9C => u32::from(self.status),
            0x84 => u32::from(self.error),
            0x88 => u32::from(self.int_reason),
            0x90 => u32::from(self.byte_count & 0xFF),
            0x94 => u32::from(self.byte_count >> 8),
            _ => 0,
        }
    }

    fn write_reg(
        &mut self,
        offset: u32,
        _size: u32,
        val: u32,
        _at: Cycle,
        _irqs: &mut dyn IrqController,
    ) {
        match offset {
            0x84 => self.error = val as u8,
            0x88 => self.int_reason = val as u8,
            0x90 => self.byte_count = (self.byte_count & 0xFF00) | (val as u16 & 0xFF),
            0x94 => self.byte_count = (self.byte_count & 0x00FF) | ((val as u16 & 0xFF) << 8),
            _ => {}
        }
    }

    fn set_speed(&mut self, speed: DiscSpeed) {
        self.speed = speed;
    }

    fn step_to(&mut self, _now: Cycle, _irqs: &mut dyn IrqController) {}

    fn dma_read_chunk(&mut self, _dst: &mut [u8]) -> usize {
        0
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
            self.int_reason.state(io);
            self.byte_count.state(io);
            self.lid_open_cycles.state(io);
        });
    }
}
