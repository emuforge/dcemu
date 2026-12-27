//! Sega Dreamcast HOLLY ASIC: system bus control, interrupt priority matrix
//! (`ISTNRM`/`ISTEXT`/`ISTERR` -> `IML6`/`IML4`/`IML2` -> SH-4 `IRL`), G1/G2/
//! PVR/Maple DMA register files, and 128 KiB FlashROM.
#![forbid(unsafe_code)]

use dc_bus::irq::{IrqController, IrqLevel, istnrm};
use dc_bus::map::FLASH_SIZE;
use forge_state::{StateIo, Stateful};

/// HOLLY interrupt controller (`0x005F_6900..=0x005F_693C`).
#[derive(Clone, Debug, Default)]
pub struct HollyIrq {
    /// Normal interrupt status (`SB_ISTNRM`, `0x005F_6900`).
    pub istnrm: u32,
    /// External interrupt status (`SB_ISTEXT`, `0x005F_6904`, read-only status lines).
    pub istext: u32,
    /// Error interrupt status (`SB_ISTERR`, `0x005F_6908`).
    pub isterr: u32,
    /// Level 2 normal mask (`SB_IML2NRM`, `0x005F_6910`).
    pub iml2nrm: u32,
    /// Level 2 external mask (`SB_IML2EXT`, `0x005F_6914`).
    pub iml2ext: u32,
    /// Level 2 error mask (`SB_IML2ERR`, `0x005F_6918`).
    pub iml2err: u32,
    /// Level 4 normal mask (`SB_IML4NRM`, `0x005F_6920`).
    pub iml4nrm: u32,
    /// Level 4 external mask (`SB_IML4EXT`, `0x005F_6924`).
    pub iml4ext: u32,
    /// Level 4 error mask (`SB_IML4ERR`, `0x005F_6928`).
    pub iml4err: u32,
    /// Level 6 normal mask (`SB_IML6NRM`, `0x005F_6930`).
    pub iml6nrm: u32,
    /// Level 6 external mask (`SB_IML6EXT`, `0x005F_6934`).
    pub iml6ext: u32,
    /// Level 6 error mask (`SB_IML6ERR`, `0x005F_6938`).
    pub iml6err: u32,
}

impl HollyIrq {
    /// Reads `SB_ISTNRM` including computed summary bits 30 (`EXT`) and 31 (`ERR`).
    #[must_use]
    pub const fn read_istnrm(&self) -> u32 {
        let mut v = self.istnrm & !(istnrm::EXT_SUMMARY | istnrm::ERR_SUMMARY);
        if self.istext != 0 {
            v |= istnrm::EXT_SUMMARY;
        }
        if self.isterr != 0 {
            v |= istnrm::ERR_SUMMARY;
        }
        v
    }

    /// Writes `SB_ISTNRM` (write-1-to-clear latched bits).
    pub fn write_istnrm(&mut self, val: u32) {
        self.istnrm &= !(val & !(istnrm::EXT_SUMMARY | istnrm::ERR_SUMMARY));
    }

    /// Writes `SB_ISTERR` (write-1-to-clear latched bits).
    pub fn write_isterr(&mut self, val: u32) {
        self.isterr &= !val;
    }

    /// Resets all status and mask registers.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

impl IrqController for HollyIrq {
    fn raise_normal(&mut self, bits: u32) {
        self.istnrm |= bits & !(istnrm::EXT_SUMMARY | istnrm::ERR_SUMMARY);
    }

    fn set_external(&mut self, bits: u32, asserted: bool) {
        if asserted {
            self.istext |= bits;
        } else {
            self.istext &= !bits;
        }
    }

    fn raise_error(&mut self, bits: u32) {
        self.isterr |= bits;
    }

    fn sh4_irl(&self) -> u8 {
        if (self.istnrm & self.iml6nrm) != 0
            || (self.istext & self.iml6ext) != 0
            || (self.isterr & self.iml6err) != 0
        {
            return IrqLevel::Level6.sh4_irl();
        }
        if (self.istnrm & self.iml4nrm) != 0
            || (self.istext & self.iml4ext) != 0
            || (self.isterr & self.iml4err) != 0
        {
            return IrqLevel::Level4.sh4_irl();
        }
        if (self.istnrm & self.iml2nrm) != 0
            || (self.istext & self.iml2ext) != 0
            || (self.isterr & self.iml2err) != 0
        {
            return IrqLevel::Level2.sh4_irl();
        }
        15
    }
}

/// Complete HOLLY ASIC state including IRQs, DMA registers, and 128 KiB FlashROM.
#[derive(Clone, Debug)]
pub struct Holly {
    /// Interrupt status and level-2/4/6 mask registers.
    pub irq: HollyIrq,
    /// System bus control register (`SB_C2DSTAT`, `SB_SDST`, etc., raw storage for scaffold).
    pub sb_ffst: u32,
    /// Maple DMA start address (`SB_MDSTAR`, `0x005F_6C04`).
    pub sb_mdstar: u32,
    /// Maple DMA trigger select (`SB_MDTSEL`, `0x005F_6C10`).
    pub sb_mdtsel: u32,
    /// Maple DMA enable (`SB_MDEN`, `0x005F_6C14`).
    pub sb_mden: u32,
    /// Maple DMA start (`SB_MDST`, `0x005F_6C18`).
    pub sb_mdst: u32,
    /// G1 GD-DMA start address (`SB_GDSTAR`, `0x005F_7404`).
    pub sb_gdstar: u32,
    /// G1 GD-DMA length (`SB_GDLEN`, `0x005F_7408`).
    pub sb_gdlen: u32,
    /// G1 GD-DMA direction (`SB_GDDIR`, `0x005F_740C`).
    pub sb_gddir: u32,
    /// G1 GD-DMA enable (`SB_GDEN`, `0x005F_7414`).
    pub sb_gden: u32,
    /// G1 GD-DMA start (`SB_GDST`, `0x005F_7418`).
    pub sb_gdst: u32,
    /// 128 KiB system FlashROM (`0x0020_0000..=0x0021_FFFF`).
    pub flash: Vec<u8>,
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
            sb_ffst: 0,
            sb_mdstar: 0,
            sb_mdtsel: 0,
            sb_mden: 0,
            sb_mdst: 0,
            sb_gdstar: 0,
            sb_gdlen: 0,
            sb_gddir: 0,
            sb_gden: 0,
            sb_gdst: 0,
            flash: vec![0xFF; FLASH_SIZE],
        }
    }

    /// Resets HOLLY control and interrupt registers (preserving FlashROM contents).
    pub fn reset(&mut self) {
        self.irq.reset();
        self.sb_ffst = 0;
        self.sb_mdstar = 0;
        self.sb_mdtsel = 0;
        self.sb_mden = 0;
        self.sb_mdst = 0;
        self.sb_gdstar = 0;
        self.sb_gdlen = 0;
        self.sb_gddir = 0;
        self.sb_gden = 0;
        self.sb_gdst = 0;
    }

    /// Reads a 32-bit HOLLY register at physical address `addr`.
    #[must_use]
    pub fn read_u32(&self, addr: u32) -> u32 {
        match addr {
            0x005F_688C => self.sb_ffst,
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
            0x005F_6C04 => self.sb_mdstar,
            0x005F_6C10 => self.sb_mdtsel,
            0x005F_6C14 => self.sb_mden,
            0x005F_6C18 => self.sb_mdst,
            0x005F_7404 => self.sb_gdstar,
            0x005F_7408 => self.sb_gdlen,
            0x005F_740C => self.sb_gddir,
            0x005F_7414 => self.sb_gden,
            0x005F_7418 => self.sb_gdst,
            _ => 0,
        }
    }

    /// Writes a 32-bit HOLLY register at physical address `addr`.
    pub fn write_u32(&mut self, addr: u32, val: u32) {
        match addr {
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
            0x005F_6C04 => self.sb_mdstar = val & 0x1FFF_FFE0,
            0x005F_6C10 => self.sb_mdtsel = val & 1,
            0x005F_6C14 => self.sb_mden = val & 1,
            0x005F_6C18 => self.sb_mdst = val & 1,
            0x005F_7404 => self.sb_gdstar = val & 0x1FFF_FFE0,
            0x005F_7408 => self.sb_gdlen = val & 0x01FF_FFFF,
            0x005F_740C => self.sb_gddir = val & 1,
            0x005F_7414 => self.sb_gden = val & 1,
            0x005F_7418 => self.sb_gdst = val & 1,
            _ => {}
        }
    }
}

impl Stateful for Holly {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"HLLY", 1, |io, _v| {
            self.irq.istnrm.state(io);
            self.irq.istext.state(io);
            self.irq.isterr.state(io);
            self.irq.iml2nrm.state(io);
            self.irq.iml2ext.state(io);
            self.irq.iml2err.state(io);
            self.irq.iml4nrm.state(io);
            self.irq.iml4ext.state(io);
            self.irq.iml4err.state(io);
            self.irq.iml6nrm.state(io);
            self.irq.iml6ext.state(io);
            self.irq.iml6err.state(io);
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
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::irq::istext;

    #[test]
    fn irq_priority_routing() {
        let mut holly = Holly::new();
        assert_eq!(holly.irq.sh4_irl(), 15);
        holly.irq.iml2nrm = istnrm::VBLANK_IN;
        holly.irq.iml6ext = istext::GDROM;

        holly.irq.raise_normal(istnrm::VBLANK_IN);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level2.sh4_irl());

        holly.irq.set_external(istext::GDROM, true);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level6.sh4_irl());

        holly.irq.set_external(istext::GDROM, false);
        assert_eq!(holly.irq.sh4_irl(), IrqLevel::Level2.sh4_irl());

        holly.irq.write_istnrm(istnrm::VBLANK_IN);
        assert_eq!(holly.irq.sh4_irl(), 15);
    }
}
