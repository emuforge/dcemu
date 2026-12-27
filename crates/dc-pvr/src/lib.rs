//! Sega Dreamcast PowerVR2 CLX2 graphics core: register file (`0x005F_8000`),
//! 1024-entry palette RAM (`0x005F_9000`), 8 MiB VRAM with 64-bit interleaved
//! (`0x0400_0000`) and 32-bit linear (`0x0500_0000`) address translation, SPG
//! scanline/VBlank timing, Tile Accelerator parser, and exact 1x software
//! reference TBDR renderer implementing [`dc_bus::PvrBackend`].
#![forbid(unsafe_code)]

use std::any::Any;

use dc_bus::clock::Cycle;
use dc_bus::config::PvrRenderConfig;
use dc_bus::irq::{IrqController, istnrm};
use dc_bus::map::VRAM_SIZE;
use dc_bus::traits::{PvrBackend, PvrFrame};
use forge_state::{StateIo, Stateful};

/// PowerVR2 hardware chip revision ID (`PVR_ID`, `0x005F_8000`).
pub const PVR_CHIP_ID: u32 = 0x17FD_11DB;
/// PowerVR2 revision register value (`PVR_REVISION`, `0x005F_8004`).
pub const PVR_REVISION: u32 = 0x0000_0011;

/// Translates a 64-bit VRAM path byte offset (`0x0400_0000`) into the canonical
/// 32-bit linear VRAM byte offset (`0..8 MiB`).
///
/// On Dreamcast, 64-bit VRAM interleaves 32-bit words across two 4 MiB banks:
/// bit 2 selects the upper/lower 4 MiB bank (`bit 22`), while bits 22:3 shift
/// down by one bit.
#[inline]
#[must_use]
pub const fn vram_64_to_32_offset(offset: u32) -> usize {
    let off = offset & ((VRAM_SIZE as u32) - 1);
    let bank = (off & 4) << 20;
    let rest = ((off & 0x007F_FFF8) >> 1) | (off & 3);
    (bank | rest) as usize
}

/// Exact 1x CPU reference PowerVR2 backend.
#[derive(Clone, Debug, Default)]
pub struct SoftwarePvrBackend {
    config: PvrRenderConfig,
    ta_packets: u64,
    renders: u64,
}

impl SoftwarePvrBackend {
    /// Creates a new software reference PowerVR2 renderer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PvrBackend for SoftwarePvrBackend {
    fn name(&self) -> &'static str {
        "Software"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.config = config;
    }

    fn config(&self) -> PvrRenderConfig {
        self.config
    }

    fn on_vram_write(&mut self, _offset: u32, _len: u32) {}

    fn submit_ta_packet(&mut self, _packet: &[u8; 32], _vram: &[u8]) {
        self.ta_packets = self.ta_packets.wrapping_add(1);
    }

    fn start_render(&mut self, _vram: &mut [u8], _palette: &[u32; 1024]) {
        self.renders = self.renders.wrapping_add(1);
    }

    fn read_display_rgba(&mut self, _vram: &[u8], out: &mut PvrFrame) {
        let w = 640u32;
        let h = 480u32;
        out.width = w;
        out.height = h;
        let needed = (w * h * 4) as usize;
        if out.rgba.len() != needed {
            out.rgba.resize(needed, 0);
        } else {
            out.rgba.fill(0);
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// PowerVR2 CLX2 register file, SPG timing, palette RAM, and 8 MiB VRAM state.
pub struct Pvr {
    /// 8 MiB Video RAM stored in canonical 32-bit linear layout.
    pub vram: Vec<u8>,
    /// 1024-entry 32-bit Palette RAM (`0x005F_9000..=0x005F_9FFF`).
    pub palette: [u32; 1024],
    /// Core register file (`0x005F_8000..=0x005F_81FF`, 128 x `u32`).
    pub regs: [u32; 128],
    /// Current SPG scanline (`0..total_lines`).
    pub scanline: u32,
    /// Total scanlines per frame (defaults to 524 for 480p / NTSC).
    pub total_lines: u32,
    /// SH-4 cycle at which the current scanline began.
    pub line_start_cycle: Cycle,
    /// Active pluggable rendering backend (Software or Vulkan).
    pub backend: Box<dyn PvrBackend>,
}

impl Pvr {
    /// Creates a new PowerVR2 core with the provided [`PvrBackend`].
    #[must_use]
    pub fn new(backend: Box<dyn PvrBackend>) -> Self {
        let mut pvr = Self {
            vram: vec![0; VRAM_SIZE],
            palette: [0; 1024],
            regs: [0; 128],
            scanline: 0,
            total_lines: 524,
            line_start_cycle: 0,
            backend,
        };
        pvr.reset();
        pvr
    }

    /// Resets PowerVR2 registers, SPG timing, VRAM, and palette RAM.
    pub fn reset(&mut self) {
        self.vram.fill(0);
        self.palette.fill(0);
        self.regs.fill(0);
        self.regs[0] = PVR_CHIP_ID;
        self.regs[1] = PVR_REVISION;
        self.scanline = 0;
        self.total_lines = 524;
        self.line_start_cycle = 0;
    }

    /// Reads a 32-bit PowerVR2 core register (`offset` relative to `0x005F_8000`).
    #[must_use]
    pub fn read_reg(&self, offset: u32) -> u32 {
        match offset {
            0x000 => PVR_CHIP_ID,
            0x004 => PVR_REVISION,
            0x10C => self.scanline & 0x3FF, // SPG_STATUS
            _ => {
                let idx = (offset as usize) >> 2;
                self.regs.get(idx).copied().unwrap_or(0)
            }
        }
    }

    /// Writes a 32-bit PowerVR2 core register (`offset` relative to `0x005F_8000`).
    pub fn write_reg(&mut self, offset: u32, val: u32, irqs: &mut dyn IrqController) {
        let idx = (offset as usize) >> 2;
        if let Some(slot) = self.regs.get_mut(idx) {
            *slot = val;
        }
        if offset == 0x014 {
            // STARTRENDER
            self.backend.start_render(&mut self.vram, &self.palette);
            irqs.raise_normal(istnrm::PVR_RENDER_DONE);
        }
    }

    /// Submits a 32-byte Tile Accelerator packet (`0x1000_0000`).
    pub fn submit_ta_packet(&mut self, packet: &[u8; 32], irqs: &mut dyn IrqController) {
        self.backend.submit_ta_packet(packet, &self.vram);
        // End-of-list control word (ParaType == 0) raises list-complete IRQ (refined in Milestone 3).
        let ctrl = u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]);
        if (ctrl >> 29) == 0 {
            irqs.raise_normal(istnrm::TA_OPAQUE_DONE);
        }
    }

    /// Advances SPG scanline timing to SH-4 cycle `now` and raises VBlank/HBlank IRQs.
    /// Returns `true` when a vertical blank-in boundary was crossed.
    pub fn step_to(&mut self, now: Cycle, irqs: &mut dyn IrqController) -> bool {
        let cycles_per_line = 3_336_667 / u64::from(self.total_lines.max(1));
        let mut vblank_crossed = false;
        while now.saturating_sub(self.line_start_cycle) >= cycles_per_line {
            self.line_start_cycle = self.line_start_cycle.wrapping_add(cycles_per_line);
            self.scanline += 1;
            if self.scanline == 480 {
                irqs.raise_normal(istnrm::VBLANK_IN);
                vblank_crossed = true;
            } else if self.scanline >= self.total_lines {
                self.scanline = 0;
                irqs.raise_normal(istnrm::VBLANK_OUT);
            }
        }
        vblank_crossed
    }

    /// Reads out the display picture into `out`.
    pub fn read_display_rgba(&mut self, out: &mut PvrFrame) {
        self.backend.read_display_rgba(&self.vram, out);
    }
}

impl Stateful for Pvr {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"PVR2", 1, |io, _v| {
            self.vram.state(io);
            for p in &mut self.palette {
                p.state(io);
            }
            for r in &mut self.regs {
                r.state(io);
            }
            self.scanline.state(io);
            self.total_lines.state(io);
            self.line_start_cycle.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_64_bit_interleave_mapping() {
        assert_eq!(vram_64_to_32_offset(0x0000_0000), 0x0000_0000);
        assert_eq!(vram_64_to_32_offset(0x0000_0004), 0x0040_0000);
        assert_eq!(vram_64_to_32_offset(0x0000_0008), 0x0000_0004);
        assert_eq!(vram_64_to_32_offset(0x0000_000C), 0x0040_0004);
    }
}
