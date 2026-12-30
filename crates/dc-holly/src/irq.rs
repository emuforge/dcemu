//! HOLLY ASIC interrupt controller (`0x005F_6900..=0x005F_6938`).
//!
//! Routes normal (`ISTNRM`), external (`ISTEXT`), and error (`ISTERR`)
//! interrupts through three programmable priority masks (`IML6`, `IML4`,
//! `IML2`) onto SH-4 encoded external pins `IRL[3:0]` (`9`, `11`, `13`, or
//! `15` for none).

use dc_bus::irq::{IrqController, IrqLevel, istnrm};
use forge_state::{StateIo, Stateful};

/// HOLLY ASIC interrupt status and mask registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HollyIrq {
    /// Normal interrupt status (`SB_ISTNRM`, `0x005F_6900`, write-1-to-clear bits 0..21).
    pub istnrm: u32,
    /// External interrupt status (`SB_ISTEXT`, `0x005F_6904`, read-only level lines).
    pub istext: u32,
    /// Error interrupt status (`SB_ISTERR`, `0x005F_6908`, write-1-to-clear).
    pub isterr: u32,
    /// Level 2 (SH-4 IRL13, priority 2) Normal mask (`SB_IML2NRM`, `0x005F_6910`).
    pub iml2nrm: u32,
    /// Level 2 External mask (`SB_IML2EXT`, `0x005F_6914`).
    pub iml2ext: u32,
    /// Level 2 Error mask (`SB_IML2ERR`, `0x005F_6918`).
    pub iml2err: u32,
    /// Level 4 (SH-4 IRL11, priority 4) Normal mask (`SB_IML4NRM`, `0x005F_6920`).
    pub iml4nrm: u32,
    /// Level 4 External mask (`SB_IML4EXT`, `0x005F_6924`).
    pub iml4ext: u32,
    /// Level 4 Error mask (`SB_IML4ERR`, `0x005F_6928`).
    pub iml4err: u32,
    /// Level 6 (SH-4 IRL9, priority 6) Normal mask (`SB_IML6NRM`, `0x005F_6930`).
    pub iml6nrm: u32,
    /// Level 6 External mask (`SB_IML6EXT`, `0x005F_6934`).
    pub iml6ext: u32,
    /// Level 6 Error mask (`SB_IML6ERR`, `0x005F_6938`).
    pub iml6err: u32,
}

impl HollyIrq {
    /// Writable/latchable mask for `SB_ISTNRM` (bits 0..=21; bits 30-31 are RO summaries).
    pub const ISTNRM_WRITABLE: u32 = 0x003F_FFFF;

    /// Reads `SB_ISTNRM` with read-only OR-summary bits 30 (`ISTEXT`) and 31 (`ISTERR`).
    #[inline]
    #[must_use]
    pub const fn read_istnrm(&self) -> u32 {
        let mut v = self.istnrm & Self::ISTNRM_WRITABLE;
        if self.istext != 0 {
            v |= istnrm::EXT_SUMMARY;
        }
        if self.isterr != 0 {
            v |= istnrm::ERR_SUMMARY;
        }
        v
    }

    /// Writes `SB_ISTNRM` (write-1-to-clear latched bits 0..=21).
    #[inline]
    pub fn write_istnrm(&mut self, val: u32) {
        self.istnrm &= !(val & Self::ISTNRM_WRITABLE);
    }

    /// Writes `SB_ISTERR` (write-1-to-clear latched error bits).
    #[inline]
    pub fn write_isterr(&mut self, val: u32) {
        self.isterr &= !val;
    }

    /// Resets all status and mask registers to zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Computes the SH-4 `IRL[3:0]` level as if `extra_nrm` and `extra_err`
    /// were already latched into `ISTNRM` / `ISTERR`.
    #[inline]
    #[must_use]
    pub fn sh4_irl_with(&self, extra_nrm: u32, extra_err: u32) -> u8 {
        let nrm = self.istnrm | (extra_nrm & Self::ISTNRM_WRITABLE);
        let err = self.isterr | extra_err;
        if (nrm & self.iml6nrm) != 0
            || (self.istext & self.iml6ext) != 0
            || (err & self.iml6err) != 0
        {
            return IrqLevel::Level6.sh4_irl();
        }
        if (nrm & self.iml4nrm) != 0
            || (self.istext & self.iml4ext) != 0
            || (err & self.iml4err) != 0
        {
            return IrqLevel::Level4.sh4_irl();
        }
        if (nrm & self.iml2nrm) != 0
            || (self.istext & self.iml2ext) != 0
            || (err & self.iml2err) != 0
        {
            return IrqLevel::Level2.sh4_irl();
        }
        15
    }
}

impl IrqController for HollyIrq {
    fn raise_normal(&mut self, bits: u32) {
        self.istnrm |= bits & Self::ISTNRM_WRITABLE;
    }

    fn set_external(&mut self, bits: u32, asserted: bool) {
        if asserted {
            self.istext |= bits & 0xF;
        } else {
            self.istext &= !(bits & 0xF);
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

impl Stateful for HollyIrq {
    fn state(&mut self, io: &mut StateIo) {
        self.istnrm.state(io);
        self.istext.state(io);
        self.isterr.state(io);
        self.iml2nrm.state(io);
        self.iml2ext.state(io);
        self.iml2err.state(io);
        self.iml4nrm.state(io);
        self.iml4ext.state(io);
        self.iml4err.state(io);
        self.iml6nrm.state(io);
        self.iml6ext.state(io);
        self.iml6err.state(io);
    }
}
