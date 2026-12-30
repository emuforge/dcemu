//! Sega Dreamcast HOLLY ASIC (`0x005F_6800..=0x005F_7C9F`):
//! - System control registers (`SB_LMMODE0/1`, `SB_FFST`, `SB_SBREV`, `SB_SFRES`, `SB_RBSPLT`)
//! - ASIC interrupt priority matrix (`ISTNRM`/`ISTEXT`/`ISTERR` -> `IML2`/`IML4`/`IML6` -> SH-4 IRL)
//! - CH2 DMA, Sort-DMA, Maple DMA, G1 GD-DMA, G2 4-channel DMA, and PVR Texture DMA registers
//! - 128 KiB Macronix MX29LV002 FlashROM with non-sequential partitions and inverted CRC-16-CCITT
#![forbid(unsafe_code)]

pub mod dma;
pub mod flash;
pub mod irq;

pub use dma::{G2DmaChannel, HollyEvent, PvrDmaRegs, SortDmaRegs};
pub use flash::{
    FLASH_DEVICE_ID, FLASH_MANUFACTURER_ID, FLASH_PARTITIONS, FlashCmdState, FlashController,
    KATANA_FLASH_MAGIC, flash_crc16, partition_bounds, sector_for_offset,
};
pub use irq::HollyIrq;

use dc_bus::dma::{DmaDirection, DmaRequest, HollyDmaChannel};
use dc_bus::map::FLASH_SIZE;
use forge_state::{StateIo, Stateful};

/// Retail HOLLY System Bus revision (`SB_SBREV`, `0x005F_689C`).
pub const HOLLY_SB_REV: u32 = 0x0000_000B;
/// Retail G2 Bus ID (`SB_G2ID`, `0x005F_7880`).
pub const HOLLY_G2_ID: u32 = 0x0000_0012;
/// Soft reset magic value written to `SB_SFRES` (`0x005F_6890`).
pub const HOLLY_SFRES_MAGIC: u32 = 0x0000_7611;

/// Complete HOLLY ASIC state including IRQs, all System Block DMA register
/// files, and the 128 KiB FlashROM.
#[derive(Clone, Debug)]
pub struct Holly {
    /// Interrupt status and level-2/4/6 mask registers (`0x005F_6900..=0x005F_6938`).
    pub irq: HollyIrq,

    // CH2 DMA (0x005F_6800..=0x005F_6808)
    /// SH-4 DMAC Ch2 destination address (`SB_C2DSTAT`, `0x005F_6800`).
    pub sb_c2dstat: u32,
    /// SH-4 DMAC Ch2 transfer length (`SB_C2DLEN`, `0x005F_6804`).
    pub sb_c2dlen: u32,
    /// SH-4 DMAC Ch2 start/busy (`SB_C2DST`, `0x005F_6808`).
    pub sb_c2dst: u32,

    // Sort-DMA (0x005F_6810..=0x005F_6820)
    /// PowerVR2 Sort-DMA registers.
    pub sort_dma: SortDmaRegs,

    // System Bus control (0x005F_6840..=0x005F_68A0)
    /// SH-4 DREQ mask (`SB_DBREQM`, `0x005F_6840`).
    pub sb_dbreqm: u32,
    /// BAVL wait count (`SB_BAVLWC`, `0x005F_6844`).
    pub sb_bavlwc: u32,
    /// DMA priority count (`SB_C2DPRYC`, `0x005F_6848`).
    pub sb_c2dpryc: u32,
    /// Ch2 DMA max burst length (`SB_C2DMAXL`, `0x005F_684C`).
    pub sb_c2dmaxl: u32,
    /// Area 4 `0x1100_0000` VRAM path mode (`SB_LMMODE0`: `0`=64-bit, `1`=32-bit).
    pub sb_lmmode0: u32,
    /// Area 4 `0x1180_0000` VRAM path mode (`SB_LMMODE1`: `0`=64-bit, `1`=32-bit).
    pub sb_lmmode1: u32,
    /// FIFO status (`SB_FFST`, `0x005F_688C`: `0` = all FIFOs ready).
    pub sb_ffst: u32,
    /// Root bus split enable (`SB_RBSPLT`, `0x005F_68A0`).
    pub sb_rbsplt: u32,

    // Maple DMA (0x005F_6C00..=0x005F_6CE8)
    /// Maple DMA start address (`SB_MDSTAR`, `0x005F_6C04`).
    pub sb_mdstar: u32,
    /// Maple DMA trigger select (`SB_MDTSEL`, `0x005F_6C10`).
    pub sb_mdtsel: u32,
    /// Maple DMA enable (`SB_MDEN`, `0x005F_6C14`).
    pub sb_mden: u32,
    /// Maple DMA start/busy (`SB_MDST`, `0x005F_6C18`).
    pub sb_mdst: u32,
    /// Maple system/timeout register (`SB_MSYS`, `0x005F_6C80`).
    pub sb_msys: u32,
    /// Maple DMA address protection (`SB_MDAPRO`, `0x005F_6C8C`).
    pub sb_mdapro: u32,
    /// Maple MSB select (`SB_MMSEL`, `0x005F_6CE8`).
    pub sb_mmsel: u32,

    // G1 Bus & GD-DMA (0x005F_7400..=0x005F_74F8)
    /// G1 GD-DMA start address (`SB_GDSTAR`, `0x005F_7404`).
    pub sb_gdstar: u32,
    /// G1 GD-DMA length (`SB_GDLEN`, `0x005F_7408`).
    pub sb_gdlen: u32,
    /// G1 GD-DMA direction (`SB_GDDIR`, `0x005F_740C`).
    pub sb_gddir: u32,
    /// G1 GD-DMA enable (`SB_GDEN`, `0x005F_7414`).
    pub sb_gden: u32,
    /// G1 GD-DMA start/busy (`SB_GDST`, `0x005F_7418`).
    pub sb_gdst: u32,
    /// G1 timing registers (`0x005F_7480..=0x005F_74A4`, 10 x `u32`).
    pub sb_g1_timing: [u32; 10],
    /// G1 system mode (`SB_G1SYSM`, `0x005F_74B0`).
    pub sb_g1sysm: u32,
    /// G1 IORDY control (`SB_G1CRDYC`, `0x005F_74B4`).
    pub sb_g1crdyc: u32,
    /// GD-DMA address protection (`SB_GDAPRO`, `0x005F_74B8`).
    pub sb_gdapro: u32,
    /// G1 bus security unlock (`SB_G1_BUS_PROT`, `0x005F_74E4`).
    pub sb_g1_bus_prot: u32,
    /// G1 GD-DMA progress address (`SB_GDSTARD`, `0x005F_74F4`).
    pub sb_gdstard: u32,
    /// G1 GD-DMA transferred byte count (`SB_GDLEND`, `0x005F_74F8`).
    pub sb_gdlend: u32,

    // G2 Bus & 4-channel DMA (0x005F_7800..=0x005F_78FC)
    /// G2 DMA channels: `[0]=AICA, [1]=Ext1, [2]=Ext2, [3]=Dev`.
    pub g2_dma: [G2DmaChannel; 4],
    /// G2 DMA timeout (`SB_G2DSTO`, `0x005F_7890`).
    pub sb_g2dsto: u32,
    /// G2 transfer timeout (`SB_G2TRTO`, `0x005F_7894`).
    pub sb_g2trto: u32,
    /// G2 modem timeout (`SB_G2MDMTO`, `0x005F_7898`).
    pub sb_g2mdmto: u32,
    /// G2 modem wait (`SB_G2MDMW`, `0x005F_789C`).
    pub sb_g2mdmw: u32,
    /// G2 DMA protection (`SB_G2APRO`, `0x005F_78BC`).
    pub sb_g2apro: u32,

    // PVR DMA (0x005F_7C00..=0x005F_7C98)
    /// PowerVR2 Texture DMA registers.
    pub pvr_dma: PvrDmaRegs,

    // FlashROM (128 KiB)
    /// 128 KiB system FlashROM (`0x0020_0000..=0x0021_FFFF`).
    pub flash: Vec<u8>,
    /// Macronix MX29LV002 command state machine for writes to FlashROM.
    pub flash_ctrl: FlashController,

    /// Pending DMA / soft-reset events generated by register writes.
    pending_events: Vec<HollyEvent>,
}

impl Default for Holly {
    fn default() -> Self {
        Self::new()
    }
}

impl Holly {
    /// Creates a new HOLLY ASIC instance with blank (`0xFF`) 128 KiB FlashROM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            irq: HollyIrq::default(),
            sb_c2dstat: 0,
            sb_c2dlen: 0,
            sb_c2dst: 0,
            sort_dma: SortDmaRegs::default(),
            sb_dbreqm: 0,
            sb_bavlwc: 0,
            sb_c2dpryc: 0,
            sb_c2dmaxl: 0,
            sb_lmmode0: 0,
            sb_lmmode1: 0,
            sb_ffst: 0,
            sb_rbsplt: 0,
            sb_mdstar: 0,
            sb_mdtsel: 0,
            sb_mden: 0,
            sb_mdst: 0,
            sb_msys: 0x0000_0000,
            sb_mdapro: 0,
            sb_mmsel: 0,
            sb_gdstar: 0,
            sb_gdlen: 0,
            sb_gddir: 0,
            sb_gden: 0,
            sb_gdst: 0,
            sb_g1_timing: [0; 10],
            sb_g1sysm: 0x0000_0000,
            sb_g1crdyc: 0,
            sb_gdapro: 0,
            sb_g1_bus_prot: 0x001F_FFFF,
            sb_gdstard: 0,
            sb_gdlend: 0,
            g2_dma: [G2DmaChannel::default(); 4],
            sb_g2dsto: 0,
            sb_g2trto: 0,
            sb_g2mdmto: 0,
            sb_g2mdmw: 0,
            sb_g2apro: 0,
            pvr_dma: PvrDmaRegs::default(),
            flash: vec![0xFF; FLASH_SIZE],
            flash_ctrl: FlashController::default(),
            pending_events: Vec::new(),
        }
    }

    /// Resets HOLLY control, DMA, and interrupt registers (preserving FlashROM contents).
    pub fn reset(&mut self) {
        self.irq.reset();
        self.sb_c2dstat = 0;
        self.sb_c2dlen = 0;
        self.sb_c2dst = 0;
        self.sort_dma = SortDmaRegs::default();
        self.sb_dbreqm = 0;
        self.sb_bavlwc = 0;
        self.sb_c2dpryc = 0;
        self.sb_c2dmaxl = 0;
        self.sb_lmmode0 = 0;
        self.sb_lmmode1 = 0;
        self.sb_ffst = 0;
        self.sb_rbsplt = 0;
        self.sb_mdstar = 0;
        self.sb_mdtsel = 0;
        self.sb_mden = 0;
        self.sb_mdst = 0;
        self.sb_msys = 0;
        self.sb_mdapro = 0;
        self.sb_mmsel = 0;
        self.sb_gdstar = 0;
        self.sb_gdlen = 0;
        self.sb_gddir = 0;
        self.sb_gden = 0;
        self.sb_gdst = 0;
        self.sb_g1_timing = [0; 10];
        self.sb_g1crdyc = 0;
        self.sb_gdapro = 0;
        self.sb_g1_bus_prot = 0x001F_FFFF;
        self.sb_gdstard = 0;
        self.sb_gdlend = 0;
        self.g2_dma = [G2DmaChannel::default(); 4];
        self.sb_g2dsto = 0;
        self.sb_g2trto = 0;
        self.sb_g2mdmto = 0;
        self.sb_g2mdmw = 0;
        self.sb_g2apro = 0;
        self.pvr_dma = PvrDmaRegs::default();
        self.flash_ctrl.reset();
        self.pending_events.clear();
    }

    /// Drains any DMA or reset events queued by register writes since the last drain.
    pub fn drain_events(&mut self, out: &mut Vec<HollyEvent>) {
        out.append(&mut self.pending_events);
    }

    /// Reads 1 byte from FlashROM (`offset` relative to `0x0020_0000`).
    #[inline]
    #[must_use]
    pub fn read_flash_u8(&self, offset: u32) -> u8 {
        self.flash_ctrl.read_u8(&self.flash, offset)
    }

    /// Reads 2 little-endian bytes from FlashROM (`offset` relative to `0x0020_0000`).
    #[inline]
    #[must_use]
    pub fn read_flash_u16(&self, offset: u32) -> u16 {
        let b0 = self.read_flash_u8(offset);
        let b1 = self.read_flash_u8(offset.wrapping_add(1));
        u16::from_le_bytes([b0, b1])
    }

    /// Reads 4 little-endian bytes from FlashROM (`offset` relative to `0x0020_0000`).
    #[inline]
    #[must_use]
    pub fn read_flash_u32(&self, offset: u32) -> u32 {
        let b0 = self.read_flash_u8(offset);
        let b1 = self.read_flash_u8(offset.wrapping_add(1));
        let b2 = self.read_flash_u8(offset.wrapping_add(2));
        let b3 = self.read_flash_u8(offset.wrapping_add(3));
        u32::from_le_bytes([b0, b1, b2, b3])
    }

    /// Processes a byte write to FlashROM (`offset` relative to `0x0020_0000`)
    /// through the Macronix MX29LV002 command state machine.
    #[inline]
    pub fn write_flash_u8(&mut self, offset: u32, val: u8) {
        self.flash_ctrl.write_u8(&mut self.flash, offset, val);
    }

    /// Marks G1 GD-DMA complete and updates progress readback registers.
    pub fn finish_g1_dma(&mut self, bytes_done: u32) {
        self.sb_gdstard = self.sb_gdstar.wrapping_add(bytes_done);
        self.sb_gdlend = bytes_done;
        self.sb_gdst = 0;
    }

    /// Reads a 32-bit HOLLY System Block register at physical address `addr`.
    #[must_use]
    pub fn read_u32(&self, addr: u32) -> u32 {
        match addr {
            // CH2 DMA & Sort-DMA & System Control
            0x005F_6800 => self.sb_c2dstat,
            0x005F_6804 => self.sb_c2dlen,
            0x005F_6808 => self.sb_c2dst,
            0x005F_6810 => self.sort_dma.staw,
            0x005F_6814 => self.sort_dma.baaw,
            0x005F_6818 => self.sort_dma.wlt,
            0x005F_681C => self.sort_dma.las,
            0x005F_6820 => self.sort_dma.st,
            0x005F_6840 => self.sb_dbreqm,
            0x005F_6844 => self.sb_bavlwc,
            0x005F_6848 => self.sb_c2dpryc,
            0x005F_684C => self.sb_c2dmaxl,
            0x005F_6880 => 0x0000_0020, // SB_TFREM: TA FIFO space available
            0x005F_6884 => self.sb_lmmode0,
            0x005F_6888 => self.sb_lmmode1,
            0x005F_688C => self.sb_ffst,
            0x005F_689C => HOLLY_SB_REV,
            0x005F_68A0 => self.sb_rbsplt,

            // ASIC IRQ matrix
            0x005F_6900 => self.irq.read_istnrm(),
            0x005F_6904 => self.irq.istext,
            0x005F_6908 => self.irq.isterr,
            0x005F_6910 => self.irq.iml2nrm,
            0x005F_6914 => self.irq.iml2ext,
            0x005F_6918 => self.irq.iml2err,
            0x005F_6920 => self.irq.iml4nrm,
            0x005F_6924 => self.irq.iml4ext,
            0x005F_6928 => self.irq.iml4err,
            0x005F_6930 => self.irq.iml6nrm,
            0x005F_6934 => self.irq.iml6ext,
            0x005F_6938 => self.irq.iml6err,

            // Maple DMA
            0x005F_6C04 => self.sb_mdstar,
            0x005F_6C10 => self.sb_mdtsel,
            0x005F_6C14 => self.sb_mden,
            0x005F_6C18 => self.sb_mdst,
            0x005F_6C80 => self.sb_msys,
            0x005F_6C84 => 0, // SB_MST: idle
            0x005F_6CE8 => self.sb_mmsel,

            // G1 Bus & GD-DMA
            0x005F_7404 => self.sb_gdstar,
            0x005F_7408 => self.sb_gdlen,
            0x005F_740C => self.sb_gddir,
            0x005F_7414 => self.sb_gden,
            0x005F_7418 => self.sb_gdst,
            0x005F_7480..=0x005F_74A4 => {
                let idx = ((addr - 0x005F_7480) >> 2) as usize;
                self.sb_g1_timing.get(idx).copied().unwrap_or(0)
            }
            0x005F_74B0 => self.sb_g1sysm,
            0x005F_74B4 => self.sb_g1crdyc,
            0x005F_74EC => 0x0000_0003, // SB_G1_BUS_PROT_ST: passed / unlocked
            0x005F_74F4 => self.sb_gdstard,
            0x005F_74F8 => self.sb_gdlend,

            // G2 4-channel DMA
            0x005F_7800..=0x005F_787C => {
                let ch = ((addr - 0x005F_7800) >> 5) as usize;
                let reg = (addr - 0x005F_7800) & 0x1F;
                let c = &self.g2_dma[ch];
                match reg {
                    0x00 => c.stag,
                    0x04 => c.star,
                    0x08 => c.len,
                    0x0C => c.dir,
                    0x10 => c.tsel,
                    0x14 => c.en,
                    0x18 => c.st,
                    0x1C => c.susp,
                    _ => 0,
                }
            }
            0x005F_7880 => HOLLY_G2_ID,
            0x005F_7890 => self.sb_g2dsto,
            0x005F_7894 => self.sb_g2trto,
            0x005F_7898 => self.sb_g2mdmto,
            0x005F_789C => self.sb_g2mdmw,
            0x005F_78C0..=0x005F_78FC => {
                let ch = ((addr - 0x005F_78C0) >> 4) as usize;
                let reg = (addr - 0x005F_78C0) & 0x0F;
                let c = &self.g2_dma[ch];
                match reg {
                    0x00 => c.stagd,
                    0x04 => c.stard,
                    0x08 => c.lend,
                    0x0C => c.susp,
                    _ => 0,
                }
            }

            // PVR DMA
            0x005F_7C00 => self.pvr_dma.st_pvr,
            0x005F_7C04 => self.pvr_dma.st_ram,
            0x005F_7C08 => self.pvr_dma.len,
            0x005F_7C0C => self.pvr_dma.dir,
            0x005F_7C10 => self.pvr_dma.tsel,
            0x005F_7C14 => self.pvr_dma.en,
            0x005F_7C18 => self.pvr_dma.st,
            0x005F_7C90 => self.pvr_dma.st_pvr_d,
            0x005F_7C94 => self.pvr_dma.st_ram_d,
            0x005F_7C98 => self.pvr_dma.len_d,

            _ => 0,
        }
    }

    /// Writes a 32-bit HOLLY System Block register at physical address `addr`.
    /// Any triggered DMA or soft-reset event is queued and retrievable via
    /// [`Holly::drain_events`].
    pub fn write_u32(&mut self, addr: u32, val: u32) {
        match addr {
            // CH2 DMA & Sort-DMA & System Control
            0x005F_6800 => self.sb_c2dstat = val & 0x1FFF_FFE0,
            0x005F_6804 => self.sb_c2dlen = val & 0x00FF_FFE0,
            0x005F_6808 => {
                self.sb_c2dst = val & 1;
                if self.sb_c2dst != 0 {
                    self.pending_events
                        .push(HollyEvent::Ch2Dma { dst: self.sb_c2dstat, len: self.sb_c2dlen });
                }
            }
            0x005F_6810 => self.sort_dma.staw = val & 0x07FF_FFE0,
            0x005F_6814 => self.sort_dma.baaw = val & 0x07FF_FFE0,
            0x005F_6818 => self.sort_dma.wlt = val & 1,
            0x005F_681C => self.sort_dma.las = val & 1,
            0x005F_6820 => {
                self.sort_dma.st = val & 1;
                if self.sort_dma.st != 0 {
                    self.pending_events.push(HollyEvent::SortDma);
                }
            }
            0x005F_6840 => self.sb_dbreqm = val & 1,
            0x005F_6844 => self.sb_bavlwc = val & 0x1F,
            0x005F_6848 => self.sb_c2dpryc = val & 0xF,
            0x005F_684C => self.sb_c2dmaxl = val & 3,
            0x005F_6884 => self.sb_lmmode0 = val & 1,
            0x005F_6888 => self.sb_lmmode1 = val & 1,
            0x005F_6890 => {
                if val == HOLLY_SFRES_MAGIC {
                    self.pending_events.push(HollyEvent::SoftReset);
                }
            }
            0x005F_68A0 => self.sb_rbsplt = val & 0x8000_0000,

            // ASIC IRQ matrix
            0x005F_6900 => self.irq.write_istnrm(val),
            0x005F_6908 => self.irq.write_isterr(val),
            0x005F_6910 => self.irq.iml2nrm = val,
            0x005F_6914 => self.irq.iml2ext = val,
            0x005F_6918 => self.irq.iml2err = val,
            0x005F_6920 => self.irq.iml4nrm = val,
            0x005F_6924 => self.irq.iml4ext = val,
            0x005F_6928 => self.irq.iml4err = val,
            0x005F_6930 => self.irq.iml6nrm = val,
            0x005F_6934 => self.irq.iml6ext = val,
            0x005F_6938 => self.irq.iml6err = val,

            // Maple DMA
            0x005F_6C04 => self.sb_mdstar = val & 0x1FFF_FFE0,
            0x005F_6C10 => self.sb_mdtsel = val & 1,
            0x005F_6C14 => self.sb_mden = val & 1,
            0x005F_6C18 => {
                self.sb_mdst = val & 1;
                if self.sb_mdst != 0 && self.sb_mden != 0 {
                    self.pending_events.push(HollyEvent::MapleDma { mdstar: self.sb_mdstar });
                }
            }
            0x005F_6C80 => self.sb_msys = val,
            0x005F_6C88 => {
                // SB_MSHTCL: hard trigger clear
                self.sb_mdst = 0;
            }
            0x005F_6C8C => {
                if (val >> 16) == 0x6155 {
                    self.sb_mdapro = val & 0xFFFF;
                }
            }
            0x005F_6CE8 => self.sb_mmsel = val & 1,

            // G1 Bus & GD-DMA
            0x005F_7404 => self.sb_gdstar = val & 0x1FFF_FFE0,
            0x005F_7408 => self.sb_gdlen = val & 0x01FF_FFFF,
            0x005F_740C => self.sb_gddir = val & 1,
            0x005F_7414 => self.sb_gden = val & 1,
            0x005F_7418 => {
                self.sb_gdst = val & 1;
                if self.sb_gdst != 0 && self.sb_gden != 0 {
                    let dir = if self.sb_gddir != 0 {
                        DmaDirection::DeviceToRam
                    } else {
                        DmaDirection::RamToDevice
                    };
                    self.pending_events.push(HollyEvent::G1GdromDma(DmaRequest {
                        channel: HollyDmaChannel::G1Gdrom,
                        src: 0,
                        dst: self.sb_gdstar,
                        len: self.sb_gdlen,
                        dir,
                    }));
                }
            }
            0x005F_7480..=0x005F_74A4 => {
                let idx = ((addr - 0x005F_7480) >> 2) as usize;
                if let Some(slot) = self.sb_g1_timing.get_mut(idx) {
                    *slot = val;
                }
            }
            0x005F_74B4 => self.sb_g1crdyc = val,
            0x005F_74B8 => {
                if (val >> 16) == 0x8843 {
                    self.sb_gdapro = val & 0xFFFF;
                }
            }
            0x005F_74E4 => self.sb_g1_bus_prot = val,

            // G2 4-channel DMA
            0x005F_7800..=0x005F_787C => {
                let ch = ((addr - 0x005F_7800) >> 5) as usize;
                let reg = (addr - 0x005F_7800) & 0x1F;
                let c = &mut self.g2_dma[ch];
                match reg {
                    0x00 => c.stag = val & 0x1FFF_FFE0,
                    0x04 => c.star = val & 0x1FFF_FFE0,
                    0x08 => c.len = val & 0x81FF_FFE0,
                    0x0C => c.dir = val & 1,
                    0x10 => c.tsel = val & 7,
                    0x14 => c.en = val & 1,
                    0x18 => {
                        c.st = val & 1;
                        if c.st != 0 && c.en != 0 {
                            let chan = match ch {
                                0 => HollyDmaChannel::G2Aica,
                                1 => HollyDmaChannel::G2Ext1,
                                2 => HollyDmaChannel::G2Ext2,
                                _ => HollyDmaChannel::G2Dev,
                            };
                            let req = c.request(chan);
                            self.pending_events.push(HollyEvent::G2Dma(req));
                        }
                    }
                    0x1C => c.susp = val & 1,
                    _ => {}
                }
            }
            0x005F_7890 => self.sb_g2dsto = val,
            0x005F_7894 => self.sb_g2trto = val,
            0x005F_7898 => self.sb_g2mdmto = val,
            0x005F_789C => self.sb_g2mdmw = val,
            0x005F_78BC => {
                if (val >> 16) == 0x4659 {
                    self.sb_g2apro = val & 0xFFFF;
                }
            }

            // PVR DMA
            0x005F_7C00 => self.pvr_dma.st_pvr = val & 0x1FFF_FFE0,
            0x005F_7C04 => self.pvr_dma.st_ram = val & 0x1FFF_FFE0,
            0x005F_7C08 => self.pvr_dma.len = val & 0x01FF_FFE0,
            0x005F_7C0C => self.pvr_dma.dir = val & 1,
            0x005F_7C10 => self.pvr_dma.tsel = val & 1,
            0x005F_7C14 => self.pvr_dma.en = val & 1,
            0x005F_7C18 => {
                self.pvr_dma.st = val & 1;
                if self.pvr_dma.st != 0 && self.pvr_dma.en != 0 {
                    self.pending_events.push(HollyEvent::PvrDma(self.pvr_dma.request()));
                }
            }
            0x005F_7C80 if (val >> 16) == 0x6702 => {
                self.pvr_dma.apro = val & 0xFFFF;
            }

            _ => {}
        }
    }
}

impl Stateful for Holly {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"HLLY", 2, |io, v| {
            self.irq.state(io);
            if v >= 2 {
                self.sb_c2dstat.state(io);
                self.sb_c2dlen.state(io);
                self.sb_c2dst.state(io);
                self.sort_dma.state(io);
                self.sb_dbreqm.state(io);
                self.sb_bavlwc.state(io);
                self.sb_c2dpryc.state(io);
                self.sb_c2dmaxl.state(io);
                self.sb_lmmode0.state(io);
                self.sb_lmmode1.state(io);
                self.sb_rbsplt.state(io);
                self.sb_msys.state(io);
                self.sb_mdapro.state(io);
                self.sb_mmsel.state(io);
                self.sb_g1_timing.state(io);
                self.sb_g1sysm.state(io);
                self.sb_g1crdyc.state(io);
                self.sb_gdapro.state(io);
                self.sb_g1_bus_prot.state(io);
                self.sb_gdstard.state(io);
                self.sb_gdlend.state(io);
                for ch in &mut self.g2_dma {
                    ch.state(io);
                }
                self.sb_g2dsto.state(io);
                self.sb_g2trto.state(io);
                self.sb_g2mdmto.state(io);
                self.sb_g2mdmw.state(io);
                self.sb_g2apro.state(io);
                self.pvr_dma.state(io);
                self.flash_ctrl.state(io);
            }
            self.sb_mdstar.state(io);
            self.sb_mdtsel.state(io);
            self.sb_mden.state(io);
            self.sb_mdst.state(io);
            self.sb_gdstar.state(io);
            self.sb_gdlen.state(io);
            self.sb_gddir.state(io);
            self.sb_gden.state(io);
            self.sb_gdst.state(io);
            self.flash.state(io);
            if io.loading() {
                self.pending_events.clear();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::irq::{IrqController, IrqLevel, isterr, istext, istnrm};

    #[test]
    fn irq_priority_and_summary_bits() {
        let mut holly = Holly::new();
        assert_eq!(holly.irq.sh4_irl(), 15);
        assert_eq!(holly.read_u32(0x005F_6900), 0);

        holly.write_u32(0x005F_6910, istnrm::VBLANK_IN); // IML2NRM
        holly.write_u32(0x005F_6924, istext::AICA); // IML4EXT
        holly.write_u32(0x005F_6938, isterr::TA_FIFO_OVERFLOW); // IML6ERR

        holly.irq.raise_normal(istnrm::VBLANK_IN);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level2.sh4_irl());

        holly.irq.set_external(istext::AICA, true);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level4.sh4_irl());
        assert_ne!(holly.read_u32(0x005F_6900) & istnrm::EXT_SUMMARY, 0);

        // Summary bits 30-31 are read-only and ignore W1C writes to SB_ISTNRM.
        holly.write_u32(0x005F_6900, istnrm::EXT_SUMMARY | istnrm::ERR_SUMMARY);
        assert_ne!(holly.read_u32(0x005F_6900) & istnrm::EXT_SUMMARY, 0);

        holly.irq.raise_error(isterr::TA_FIFO_OVERFLOW);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level6.sh4_irl());
        assert_ne!(holly.read_u32(0x005F_6900) & istnrm::ERR_SUMMARY, 0);

        holly.write_u32(0x005F_6908, isterr::TA_FIFO_OVERFLOW);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level4.sh4_irl());

        holly.irq.set_external(istext::AICA, false);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level2.sh4_irl());

        holly.write_u32(0x005F_6900, istnrm::VBLANK_IN);
        assert_eq!(holly.irq.sh4_irl(), 15);
    }

    #[test]
    fn flash_program_erase_ro_and_crc() {
        let mut holly = Holly::new();
        // AutoSelect silicon ID check
        holly.write_flash_u8(0x5555, 0xAA);
        holly.write_flash_u8(0x2AAA, 0x55);
        holly.write_flash_u8(0x5555, 0x90);
        assert_eq!(holly.read_flash_u8(0x0000), FLASH_MANUFACTURER_ID);
        assert_eq!(holly.read_flash_u8(0x0001), FLASH_DEVICE_ID);
        assert_eq!(holly.read_flash_u8(0x1A002), 1); // P0 protected
        holly.write_flash_u8(0x0000, 0xF0);

        // Byte program in writable P2 (0x1C000)
        holly.write_flash_u8(0x5555, 0xAA);
        holly.write_flash_u8(0x2AAA, 0x55);
        holly.write_flash_u8(0x5555, 0xA0);
        holly.write_flash_u8(0x1C000, 0x5A);
        assert_eq!(holly.read_flash_u8(0x1C000), 0x5A);

        // P0 factory partition (0x1A000) refuses programming
        holly.flash[0x1A000] = 0x31;
        holly.write_flash_u8(0x5555, 0xAA);
        holly.write_flash_u8(0x2AAA, 0x55);
        holly.write_flash_u8(0x5555, 0xA0);
        holly.write_flash_u8(0x1A000, 0x00);
        assert_eq!(holly.read_flash_u8(0x1A000), 0x31);

        // Sector erase restores P2 to 0xFF
        holly.write_flash_u8(0x5555, 0xAA);
        holly.write_flash_u8(0x2AAA, 0x55);
        holly.write_flash_u8(0x5555, 0x80);
        holly.write_flash_u8(0x5555, 0xAA);
        holly.write_flash_u8(0x2AAA, 0x55);
        holly.write_flash_u8(0x1C000, 0x30);
        assert_eq!(holly.read_flash_u8(0x1C000), 0xFF);
        assert_eq!(holly.read_flash_u8(0x1A000), 0x31);

        // Inverted CRC-16-CCITT verification on known 62-byte zero block
        let zeros = [0u8; 62];
        let crc = flash_crc16(&zeros);
        assert_ne!(crc, 0);
        assert_ne!(crc, 0xFFFF);
    }

    #[test]
    fn dma_triggers_and_sort_dma_walker() {
        let mut holly = Holly::new();
        let mut events = Vec::new();

        // Trigger CH2 DMA
        holly.write_u32(0x005F_6800, 0x1000_0000);
        holly.write_u32(0x005F_6804, 0x200);
        holly.write_u32(0x005F_6808, 1);
        // Trigger G2 AICA DMA with bit 31 auto-disable
        holly.write_u32(0x005F_7800, 0x0080_0000);
        holly.write_u32(0x005F_7804, 0x0C10_0000);
        holly.write_u32(0x005F_7808, 0x8000_0400);
        holly.write_u32(0x005F_780C, 0);
        holly.write_u32(0x005F_7814, 1);
        holly.write_u32(0x005F_7818, 1);
        // Trigger PVR DMA
        holly.write_u32(0x005F_7C00, 0x0400_0000);
        holly.write_u32(0x005F_7C04, 0x0C20_0000);
        holly.write_u32(0x005F_7C08, 0x0000_1000);
        holly.write_u32(0x005F_7C14, 1);
        holly.write_u32(0x005F_7C18, 1);

        holly.drain_events(&mut events);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], HollyEvent::Ch2Dma { dst: 0x1000_0000, len: 0x200 });
        assert!(
            matches!(events[1], HollyEvent::G2Dma(r) if r.channel == HollyDmaChannel::G2Aica && r.len == 0x400)
        );
        assert!(matches!(events[2], HollyEvent::PvrDma(r) if r.len == 0x1000));

        // Finish AICA DMA -> bit 31 auto-disables EN
        holly.g2_dma[0].finish(0x400);
        assert_eq!(holly.read_u32(0x005F_7814), 0);
        assert_eq!(holly.read_u32(0x005F_78C8), 0x400);

        // Sort-DMA linked list walk (32-bit entries, byte-offset SDLAS=0, matching WinCE Direct3D)
        let mut ram = vec![0u8; 4096];
        // Link table at 0x0000: [0x0140, 1 (skip), 0x0200, 2 (end)]
        ram[0..4].copy_from_slice(&0x0040u32.to_le_bytes()); // base 0x0100 + 0x0040 = 0x0140
        ram[4..8].copy_from_slice(&1u32.to_le_bytes()); // empty bucket
        ram[8..12].copy_from_slice(&0x0100u32.to_le_bytes()); // base 0x0100 + 0x0100 = 0x0200
        ram[12..16].copy_from_slice(&2u32.to_le_bytes()); // end of Sort-DMA

        // Bucket 0 node 0 at 0x0140: 2 packets (0xAA, 0xBB), chained to offset 0x0080 (0x0180)
        ram[0x0140] = 0xAA;
        ram[0x0140 + 0x18..0x0140 + 0x1C].copy_from_slice(&2u32.to_le_bytes());
        ram[0x0140 + 0x1C..0x0140 + 0x20].copy_from_slice(&0x0080u32.to_le_bytes());
        ram[0x0160] = 0xBB;
        // Bucket 0 node 1 at 0x0180: 1 packet (0xCC), next = 1 (end of bucket)
        ram[0x0180] = 0xCC;
        ram[0x0180 + 0x18..0x0180 + 0x1C].copy_from_slice(&1u32.to_le_bytes());
        ram[0x0180 + 0x1C..0x0180 + 0x20].copy_from_slice(&1u32.to_le_bytes());
        // Bucket 2 node 0 at 0x0200: 1 packet (0xDD), next = 1
        ram[0x0200] = 0xDD;
        ram[0x0200 + 0x18..0x0200 + 0x1C].copy_from_slice(&1u32.to_le_bytes());
        ram[0x0200 + 0x1C..0x0200 + 0x20].copy_from_slice(&1u32.to_le_bytes());

        holly.write_u32(0x005F_6810, 0x0000); // SB_SDSTAW
        holly.write_u32(0x005F_6814, 0x0100); // SB_SDBAAW
        holly.write_u32(0x005F_6818, 1); // SB_SDWLT = 32-bit
        holly.write_u32(0x005F_681C, 0); // SB_SDLAS = byte offset (<< 0)
        holly.write_u32(0x005F_6820, 1);

        let mut seen = Vec::new();
        let count = holly.sort_dma.execute(&ram, |pkt| seen.push(pkt[0]));
        assert_eq!(count, 4);
        assert_eq!(seen, vec![0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(holly.read_u32(0x005F_6820), 0);

        // Also verify 16-bit entries with 32-byte shift (SB_SDWLT=0, SB_SDLAS=1)
        let mut ram16 = vec![0u8; 4096];
        ram16[0..2].copy_from_slice(&3u16.to_le_bytes()); // 0x0100 + (3 << 5) = 0x0160
        ram16[2..4].copy_from_slice(&2u16.to_le_bytes()); // end
        ram16[0x0160] = 0xEE;
        ram16[0x0160 + 0x18..0x0160 + 0x1C].copy_from_slice(&1u32.to_le_bytes());
        ram16[0x0160 + 0x1C..0x0160 + 0x20].copy_from_slice(&1u32.to_le_bytes());
        holly.write_u32(0x005F_6810, 0x0000);
        holly.write_u32(0x005F_6814, 0x0100);
        holly.write_u32(0x005F_6818, 0);
        holly.write_u32(0x005F_681C, 1);
        holly.write_u32(0x005F_6820, 1);
        seen.clear();
        let count16 = holly.sort_dma.execute(&ram16, |pkt| seen.push(pkt[0]));
        assert_eq!(count16, 1);
        assert_eq!(seen, vec![0xEE]);
    }

    #[test]
    fn savestate_roundtrip() {
        let mut holly = Holly::new();
        holly.write_u32(0x005F_6884, 1); // LMMODE0
        holly.write_u32(0x005F_6930, istnrm::VBLANK_IN);
        holly.flash[0x1C000] = 0x42;

        let bytes = dc_bus::state::save_bytes(&mut holly);
        let mut restored = Holly::new();
        dc_bus::state::load_bytes(&mut restored, bytes).expect("load");
        assert_eq!(restored.read_u32(0x005F_6884), 1);
        assert_eq!(restored.read_u32(0x005F_6930), istnrm::VBLANK_IN);
        assert_eq!(restored.flash[0x1C000], 0x42);
    }
}
