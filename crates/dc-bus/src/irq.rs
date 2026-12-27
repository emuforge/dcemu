//! HOLLY ASIC interrupt status and mask bit definitions (`ISTNRM`, `ISTEXT`,
//! `ISTERR`) and SH-4 `IRL` priority routing.
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc`) and KallistiOS `asic.h` bit
//! definitions (public non-GPL documentation, facts only).

/// Normal interrupt status register (`SB_ISTNRM`, `0x005F_6900`) bit masks.
pub mod istnrm {
    /// PowerVR2 render complete (`HBLANK` / ISP/TSP end of render).
    pub const PVR_RENDER_DONE: u32 = 1 << 2;
    /// SPG vertical blank-in interrupt (`VBLANK_IN`).
    pub const VBLANK_IN: u32 = 1 << 3;
    /// SPG vertical blank-out interrupt (`VBLANK_OUT`).
    pub const VBLANK_OUT: u32 = 1 << 4;
    /// SPG horizontal blank-in interrupt (`HBLANK_IN`).
    pub const HBLANK_IN: u32 = 1 << 5;
    /// PowerVR2 YUV420 converter end-of-transfer.
    pub const PVR_YUV_DONE: u32 = 1 << 6;
    /// PowerVR2 Tile Accelerator opaque polygon list complete.
    pub const TA_OPAQUE_DONE: u32 = 1 << 7;
    /// PowerVR2 Tile Accelerator opaque modifier volume list complete.
    pub const TA_OPAQUE_MOD_DONE: u32 = 1 << 8;
    /// PowerVR2 Tile Accelerator translucent polygon list complete.
    pub const TA_TRANS_DONE: u32 = 1 << 9;
    /// PowerVR2 Tile Accelerator translucent modifier volume list complete.
    pub const TA_TRANS_MOD_DONE: u32 = 1 << 10;
    /// Maple Bus DMA transfer complete.
    pub const MAPLE_DMA_DONE: u32 = 1 << 12;
    /// Maple Bus VBlank-triggered DMA complete.
    pub const MAPLE_VBLANK_OVER: u32 = 1 << 13;
    /// G1 GD-ROM DMA transfer complete.
    pub const GDROM_DMA_DONE: u32 = 1 << 14;
    /// G2 AICA DMA transfer complete.
    pub const AICA_DMA_DONE: u32 = 1 << 15;
    /// G2 External 1 DMA transfer complete.
    pub const EXT1_DMA_DONE: u32 = 1 << 16;
    /// G2 External 2 DMA transfer complete.
    pub const EXT2_DMA_DONE: u32 = 1 << 17;
    /// G2 Development / Ext DMA transfer complete.
    pub const DEV_DMA_DONE: u32 = 1 << 18;
    /// PowerVR2 Ch2 DMA transfer complete.
    pub const PVR_CH2_DMA_DONE: u32 = 1 << 19;
    /// Sort DMA transfer complete.
    pub const SORT_DMA_DONE: u32 = 1 << 20;
    /// PowerVR2 Tile Accelerator punch-through polygon list complete.
    pub const TA_PUNCH_THROUGH_DONE: u32 = 1 << 21;
    /// Read-only summary bit: any unmasked `ISTEXT` bit is pending (bit 30).
    pub const EXT_SUMMARY: u32 = 1 << 30;
    /// Read-only summary bit: any unmasked `ISTERR` bit is pending (bit 31).
    pub const ERR_SUMMARY: u32 = 1 << 31;
}

/// External interrupt status register (`SB_ISTEXT`, `0x005F_6904`) bit masks.
pub mod istext {
    /// GD-ROM drive interrupt (`G1` external IRQ).
    pub const GDROM: u32 = 1 << 0;
    /// Yamaha AICA sound CPU/timer interrupt (`G2` external IRQ).
    pub const AICA: u32 = 1 << 1;
    /// Modem interrupt.
    pub const MODEM: u32 = 1 << 2;
    /// External expansion / Broadband Adapter interrupt.
    pub const EXPANSION: u32 = 1 << 3;
}

/// Error interrupt status register (`SB_ISTERR`, `0x005F_6908`) bit masks.
pub mod isterr {
    /// PowerVR2 ISP/TSP out of memory.
    pub const PVR_ISP_OOM: u32 = 1 << 0;
    /// PowerVR2 TA object pointer buffer overflow.
    pub const TA_OBJ_OVERFLOW: u32 = 1 << 2;
    /// PowerVR2 TA parameter buffer overflow.
    pub const TA_PARAM_OVERFLOW: u32 = 1 << 3;
    /// PowerVR2 TA illegal parameter.
    pub const TA_ILLEGAL_PARAM: u32 = 1 << 4;
    /// PowerVR2 TA FIFO overflow.
    pub const TA_FIFO_OVERFLOW: u32 = 1 << 5;
    /// G1 illegal address set.
    pub const G1_ILLEGAL_ADDR: u32 = 1 << 14;
    /// G2 AICA DMA overrun.
    pub const G2_AICA_OVERRUN: u32 = 1 << 16;
    /// G2 SH-4 FIFO timeout.
    pub const G2_TIMEOUT: u32 = 1 << 27;
    /// SH-4 illegal address access to HOLLY.
    pub const SH4_ILLEGAL_ADDR: u32 = 1 << 28;
}

/// HOLLY interrupt priority levels wired to SH-4 `IRL[3:0]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrqLevel {
    /// Level 6 (`SB_IML6*`) -> SH-4 encoded `IRL = 9` (`INTEVT = 0x320`, priority 6).
    Level6,
    /// Level 4 (`SB_IML4*`) -> SH-4 encoded `IRL = 11` (`INTEVT = 0x360`, priority 4).
    Level4,
    /// Level 2 (`SB_IML2*`) -> SH-4 encoded `IRL = 13` (`INTEVT = 0x3A0`, priority 2).
    Level2,
}

impl IrqLevel {
    /// Returns the SH-4 `IRL[3:0]` pin encoding for this HOLLY interrupt level.
    #[inline]
    #[must_use]
    pub const fn sh4_irl(self) -> u8 {
        match self {
            Self::Level6 => 9,
            Self::Level4 => 11,
            Self::Level2 => 13,
        }
    }
}

/// Interrupt controller sink used by Dreamcast subsystems to signal HOLLY.
pub trait IrqController {
    /// Latches one or more bits in `SB_ISTNRM`.
    fn raise_normal(&mut self, bits: u32);
    /// Sets or clears a level-triggered external interrupt line in `SB_ISTEXT`.
    fn set_external(&mut self, bits: u32, asserted: bool);
    /// Latches one or more bits in `SB_ISTERR`.
    fn raise_error(&mut self, bits: u32);
    /// Computes the current SH-4 `IRL[3:0]` encoded level (`9`, `11`, `13`, or `15` for none).
    fn sh4_irl(&self) -> u8;
}
