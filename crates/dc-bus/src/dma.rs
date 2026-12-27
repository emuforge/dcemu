//! HOLLY DMA channel descriptors and memory transfer contract.

/// HOLLY ASIC DMA channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HollyDmaChannel {
    /// G1 Bus GD-ROM DMA (`SB_GD*`).
    G1Gdrom,
    /// G2 Bus AICA Wave RAM DMA (`SB_AD*`).
    G2Aica,
    /// G2 Bus External Device 1 DMA (`SB_E1*`).
    G2Ext1,
    /// G2 Bus External Device 2 DMA (`SB_E2*`).
    G2Ext2,
    /// G2 Bus Development / Expansion DMA (`SB_DD*`).
    G2Dev,
    /// PowerVR2 Ch2 DMA (`SB_PD*`, paired with SH-4 DMAC Ch2 DDT).
    PvrCh2,
    /// Maple Bus packet list DMA (`SB_MD*`).
    Maple,
    /// PowerVR2 Sort DMA (`SB_SD*`).
    Sort,
}

/// Direction of a HOLLY DMA transfer relative to main SDRAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaDirection {
    /// From Main SDRAM to device / target memory.
    RamToDevice,
    /// From device / target memory to Main SDRAM.
    DeviceToRam,
}

/// Descriptor for a single HOLLY DMA request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaRequest {
    /// Originating HOLLY DMA channel.
    pub channel: HollyDmaChannel,
    /// Source physical address (29-bit).
    pub src: u32,
    /// Destination physical address (29-bit).
    pub dst: u32,
    /// Transfer byte length.
    pub len: u32,
    /// Transfer direction.
    pub dir: DmaDirection,
}

/// Memory read/write view exposed to DMA engines.
pub trait DmaMemory {
    /// Reads `buf.len()` bytes starting at physical address `addr`.
    fn dma_read(&mut self, addr: u32, buf: &mut [u8]);
    /// Writes `data` starting at physical address `addr`.
    fn dma_write(&mut self, addr: u32, data: &[u8]);
}
