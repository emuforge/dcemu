//! HOLLY System Block DMA channel register files:
//! - SH-4 Ch2 -> HOLLY DMA (`SB_C2D*`)
//! - Sort-DMA (`SB_SD*`) + linked-list walker
//! - Maple DMA (`SB_MD*`)
//! - G1 Bus & GD-DMA (`SB_GD*`, `SB_G1*`)
//! - G2 4-channel DMA (`AD*`, `E1*`, `E2*`, `DD*`)
//! - PVR Texture DMA (`SB_PD*`)

use dc_bus::dma::{DmaDirection, DmaRequest, HollyDmaChannel};
use dc_bus::map::MAIN_RAM_SIZE;
use forge_state::{StateIo, Stateful};

/// Event emitted when an SH-4 write triggers a HOLLY DMA or system reset so
/// `dc-core` can execute the corresponding bus transfer cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HollyEvent {
    /// SH-4 DMAC Ch2 -> HOLLY burst DMA (`SB_C2DST = 1`).
    Ch2Dma {
        /// Destination physical address (`SB_C2DSTAT`: TA FIFO, YUV FIFO, or Area 4 VRAM).
        dst: u32,
        /// Byte length (`SB_C2DLEN`).
        len: u32,
    },
    /// PowerVR2 Sort-DMA (`SB_SDST = 1`).
    SortDma,
    /// Maple Bus packet list DMA (`SB_MDST = 1`).
    MapleDma {
        /// Command descriptor table physical address (`SB_MDSTAR`).
        mdstar: u32,
    },
    /// G1 GD-ROM DMA (`SB_GDST = 1`).
    G1GdromDma(DmaRequest),
    /// G2 DMA on channel 0..4 (`AICA`, `Ext1`, `Ext2`, `Dev`).
    G2Dma(DmaRequest),
    /// PVR Texture DMA (`SB_PDST = 1`).
    PvrDma(DmaRequest),
    /// System soft reset (`SB_SFRES = 0x7611`).
    SoftReset,
}

/// One G2 DMA channel register block (`AD`, `E1`, `E2`, or `DD`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct G2DmaChannel {
    /// G2-side start address (`STAG`).
    pub stag: u32,
    /// Main RAM start address (`STAR`, 32-byte aligned).
    pub star: u32,
    /// Length register (`LEN`: bits `[24:5]` byte count, bit 31 = auto-disable `EN`).
    pub len: u32,
    /// Direction (`0` = RAM -> G2, `1` = G2 -> RAM).
    pub dir: u32,
    /// Trigger select (`0` = CPU start, `1` = hardware, `2` = suspend/resume).
    pub tsel: u32,
    /// Channel enable (`bit 0`).
    pub en: u32,
    /// Start/busy flag (`bit 0`).
    pub st: u32,
    /// Suspend register (`bit 0`).
    pub susp: u32,
    /// Progress readback: current G2 address (`STAGD`).
    pub stagd: u32,
    /// Progress readback: current Main RAM address (`STARD`).
    pub stard: u32,
    /// Progress readback: transferred byte count (`LEND`).
    pub lend: u32,
}

impl G2DmaChannel {
    /// Returns the masked transfer byte length (`LEN & 0x01FF_FFE0`).
    #[inline]
    #[must_use]
    pub const fn byte_len(&self) -> u32 {
        self.len & 0x01FF_FFE0
    }

    /// Marks the channel transfer complete, updating progress registers and
    /// honoring bit 31 auto-disable of `EN`.
    pub fn finish(&mut self, bytes_done: u32) {
        self.stagd = self.stag.wrapping_add(bytes_done);
        self.stard = self.star.wrapping_add(bytes_done);
        self.lend = bytes_done;
        self.st = 0;
        if (self.len & 0x8000_0000) != 0 {
            self.en = 0;
        }
    }

    /// Builds a [`DmaRequest`] for this channel.
    #[must_use]
    pub const fn request(&self, channel: HollyDmaChannel) -> DmaRequest {
        if (self.dir & 1) == 0 {
            DmaRequest {
                channel,
                src: self.star,
                dst: self.stag,
                len: self.byte_len(),
                dir: DmaDirection::RamToDevice,
            }
        } else {
            DmaRequest {
                channel,
                src: self.stag,
                dst: self.star,
                len: self.byte_len(),
                dir: DmaDirection::DeviceToRam,
            }
        }
    }
}

impl Stateful for G2DmaChannel {
    fn state(&mut self, io: &mut StateIo) {
        self.stag.state(io);
        self.star.state(io);
        self.len.state(io);
        self.dir.state(io);
        self.tsel.state(io);
        self.en.state(io);
        self.st.state(io);
        self.susp.state(io);
        self.stagd.state(io);
        self.stard.state(io);
        self.lend.state(io);
    }
}

/// PVR Texture DMA register block (`0x005F_7C00..=0x005F_7C98`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PvrDmaRegs {
    /// PVR-side start address (`SB_PDSTAP`, `0x005F_7C00`).
    pub st_pvr: u32,
    /// Main RAM start address (`SB_PDSTAR`, `0x005F_7C04`).
    pub st_ram: u32,
    /// Transfer length in bytes (`SB_PDLEN`, `0x005F_7C08`).
    pub len: u32,
    /// Direction (`SB_PDDIR`, `0x005F_7C0C`: `0` = RAM->PVR, `1` = PVR->RAM).
    pub dir: u32,
    /// Trigger select (`SB_PDTSEL`, `0x005F_7C10`).
    pub tsel: u32,
    /// Enable (`SB_PDEN`, `0x005F_7C14`).
    pub en: u32,
    /// Start/busy (`SB_PDST`, `0x005F_7C18`).
    pub st: u32,
    /// Address protection (`SB_PDAPRO`, `0x005F_7C80`).
    pub apro: u32,
    /// Progress readback: current PVR address (`SB_PDSTAPD`, `0x005F_7C90`).
    pub st_pvr_d: u32,
    /// Progress readback: current RAM address (`SB_PDSTARD`, `0x005F_7C94`).
    pub st_ram_d: u32,
    /// Progress readback: transferred length (`SB_PDLEND`, `0x005F_7C98`).
    pub len_d: u32,
}

impl PvrDmaRegs {
    /// Marks the PVR DMA complete and updates progress readbacks.
    pub fn finish(&mut self, bytes_done: u32) {
        self.st_pvr_d = self.st_pvr.wrapping_add(bytes_done);
        self.st_ram_d = self.st_ram.wrapping_add(bytes_done);
        self.len_d = bytes_done;
        self.st = 0;
    }

    /// Builds a [`DmaRequest`] for PVR DMA.
    #[must_use]
    pub const fn request(&self) -> DmaRequest {
        let len = self.len & 0x01FF_FFE0;
        if (self.dir & 1) == 0 {
            DmaRequest {
                channel: HollyDmaChannel::PvrCh2,
                src: self.st_ram,
                dst: self.st_pvr,
                len,
                dir: DmaDirection::RamToDevice,
            }
        } else {
            DmaRequest {
                channel: HollyDmaChannel::PvrCh2,
                src: self.st_pvr,
                dst: self.st_ram,
                len,
                dir: DmaDirection::DeviceToRam,
            }
        }
    }
}

impl Stateful for PvrDmaRegs {
    fn state(&mut self, io: &mut StateIo) {
        self.st_pvr.state(io);
        self.st_ram.state(io);
        self.len.state(io);
        self.dir.state(io);
        self.tsel.state(io);
        self.en.state(io);
        self.st.state(io);
        self.apro.state(io);
        self.st_pvr_d.state(io);
        self.st_ram_d.state(io);
        self.len_d.state(io);
    }
}

/// Sort-DMA register block (`0x005F_6810..=0x005F_6820`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortDmaRegs {
    /// Link table start address in Main RAM (`SB_SDSTAW`, `0x005F_6810`).
    pub staw: u32,
    /// Link base address in Main RAM (`SB_SDBAAW`, `0x005F_6814`).
    pub baaw: u32,
    /// Link entry width (`SB_SDWLT`, `0x005F_6818`: `0` = 16-bit, `1` = 32-bit).
    pub wlt: u32,
    /// Link address shift (`SB_SDLAS`, `0x005F_681C`: `0` = byte offset `<<0`, `1` = 32B unit `<<5`).
    pub las: u32,
    /// Start/busy (`SB_SDST`, `0x005F_6820`).
    pub st: u32,
}

impl SortDmaRegs {
    /// Walks the HOLLY Sort-DMA link table and per-bucket packet chains in `ram`,
    /// invoking `emit` for every 32-byte TA packet referenced and returning the
    /// total packet count emitted.
    ///
    /// Hardware format (observed on Dreamcast Windows CE Direct3D Sort-DMA):
    /// - `SB_SDSTAW` points to an array of single link entries (`u16` when
    ///   `SB_SDWLT == 0`, `u32` when `SB_SDWLT == 1`).
    /// - Entry value `2` terminates Sort-DMA; `1` (or `0`) skips an empty bucket.
    /// - Otherwise, the bucket chain starts at `addr = (SDBAAW + (link << shift))`
    ///   where `shift = 0` (`SDLAS == 0`) or `5` (`SDLAS == 1`).
    /// - Each block header at `addr` stores its contiguous 32-byte TA packet count
    ///   in `word[6]` (`+0x18`) and the next link offset in `word[7]` (`+0x1C`,
    ///   with `1` ending the bucket chain and `2` terminating Sort-DMA).
    pub fn execute(&mut self, ram: &[u8], mut emit: impl FnMut(&[u8; 32])) -> usize {
        const MAX_TABLE_ENTRIES: usize = 65_536;
        const MAX_CHAIN_NODES: usize = 65_536;
        const MAX_BLOCK_PKTS: u32 = 4096;

        if ram.len() < 32 {
            self.st = 0;
            return 0;
        }
        let mask = MAIN_RAM_SIZE - 1;
        let mut table_addr = (self.staw as usize) & mask;
        let base_addr = (self.baaw as usize) & mask;
        let shift = if (self.las & 1) == 0 { 0usize } else { 5usize };
        let wide = (self.wlt & 1) != 0;
        let mut packets = 0usize;

        'outer: for _ in 0..MAX_TABLE_ENTRIES {
            let link = if wide {
                if table_addr + 4 > ram.len() {
                    break;
                }
                let v = u32::from_le_bytes([
                    ram[table_addr],
                    ram[table_addr + 1],
                    ram[table_addr + 2],
                    ram[table_addr + 3],
                ]);
                table_addr = (table_addr + 4) & mask;
                v
            } else {
                if table_addr + 2 > ram.len() {
                    break;
                }
                let v = u32::from(u16::from_le_bytes([ram[table_addr], ram[table_addr + 1]]));
                table_addr = (table_addr + 2) & mask;
                v
            };

            if link == 2 {
                break;
            }
            if link <= 1 {
                continue;
            }

            let mut cur = link;
            for _ in 0..MAX_CHAIN_NODES {
                if cur == 2 {
                    break 'outer;
                }
                if cur <= 1 {
                    break;
                }
                let addr = (base_addr.wrapping_add((cur as usize) << shift) & !0x1F) & mask;
                if addr + 32 > ram.len() {
                    break;
                }
                let count = u32::from_le_bytes([
                    ram[addr + 0x18],
                    ram[addr + 0x19],
                    ram[addr + 0x1A],
                    ram[addr + 0x1B],
                ]);
                let next = u32::from_le_bytes([
                    ram[addr + 0x1C],
                    ram[addr + 0x1D],
                    ram[addr + 0x1E],
                    ram[addr + 0x1F],
                ]);

                let n = count.min(MAX_BLOCK_PKTS);
                let mut pkt_addr = addr;
                for _ in 0..n {
                    if pkt_addr + 32 <= ram.len() {
                        let mut pkt = [0u8; 32];
                        pkt.copy_from_slice(&ram[pkt_addr..pkt_addr + 32]);
                        emit(&pkt);
                        packets += 1;
                    }
                    pkt_addr = (pkt_addr + 32) & mask;
                }

                cur = if wide { next } else { next & 0xFFFF };
            }
        }
        self.st = 0;
        packets
    }
}

impl Stateful for SortDmaRegs {
    fn state(&mut self, io: &mut StateIo) {
        self.staw.state(io);
        self.baaw.state(io);
        self.wlt.state(io);
        self.las.state(io);
        self.st.state(io);
    }
}
