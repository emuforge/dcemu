//! Yamaha AICA 128-step Audio DSP (`0x0070_3000..=0x0070_45FF`).
//!
//! Clean-room 24-bit fixed-point MAC + Wave RAM delay-line DSP supporting:
//! - `COEF[128]` (`0x3000..=0x31FF`): 13-bit signed filter/gain coefficients (`bits [15:3]`)
//! - `MADRS[64]` (`0x3200..=0x32FF`): 16-bit Wave RAM ring-buffer offsets
//! - `MPRO[128]` (`0x3400..=0x3BFF`): 128 microcode steps (4 x 16-bit words per step)
//! - `TEMP[128]` (`0x4000..=0x43FF`): 24-bit ring-indexed temporary registers
//! - `MEMS[32]`  (`0x4400..=0x44FF`): 24-bit memory input registers
//! - `MIXS[16]`  (`0x4500..=0x457F`): 20-bit sound channel mix stack inputs
//! - `EFREG[16]` (`0x4580..=0x45BF`): 16-bit DSP output registers
//! - `EXTS[2]`   (`0x45C0..=0x45C7`): 16-bit external CDDA stereo inputs

use dc_bus::map::AICA_RAM_SIZE;
use forge_state::{StateIo, Stateful};

use crate::tables::{dsp_pack_float16, dsp_unpack_float16};

/// Sign-extends a 24-bit value stored in an `i32`.
#[inline]
const fn sext24(v: i32) -> i32 {
    (v << 8) >> 8
}

/// Sign-extends a 20-bit value stored in an `i32`.
#[inline]
const fn sext20(v: i32) -> i32 {
    (v << 12) >> 12
}

/// Complete state of the Yamaha AICA 128-step Audio DSP.
#[derive(Clone, Debug)]
pub struct Dsp {
    /// 128 x 13-bit signed filter/gain coefficients (stored left-aligned in bits `[15:3]`).
    pub coef: [u16; 128],
    /// 64 x 16-bit Wave RAM ring-buffer address offsets.
    pub madrs: [u16; 64],
    /// 128 x 64-bit microcode instructions (4 x 16-bit words per step).
    pub mpro: [[u16; 4]; 128],
    /// 128 x 24-bit signed temporary ring-buffered registers.
    pub temp: [i32; 128],
    /// 32 x 24-bit signed Wave RAM read buffers.
    pub mems: [i32; 32],
    /// 16 x 20-bit signed channel mix stack inputs (accumulated per sample, then cleared).
    pub mixs: [i32; 16],
    /// 16 x 16-bit signed DSP effect outputs.
    pub efreg: [i16; 16],
    /// 2 x 16-bit signed external stereo inputs (GD-ROM CDDA L/R).
    pub exts: [i16; 2],
    /// Ring Buffer Base Pointer (`0x2804[11:0]`, in 2048-byte units).
    pub rbp: u16,
    /// Ring Buffer Length select (`0x2804[14:13]`: `0`=8K, `1`=16K, `2`=32K, `3`=64K words).
    pub rbl: u8,
    /// Decrementing ring-buffer step counter (`MDEC_CT`).
    pub mdec_ct: u32,
    /// Cached flag indicating whether any `MPRO` step is non-zero (fast-skip when empty).
    pub has_program: bool,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    /// Creates a cleared AICA DSP state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            coef: [0; 128],
            madrs: [0; 64],
            mpro: [[0; 4]; 128],
            temp: [0; 128],
            mems: [0; 32],
            mixs: [0; 16],
            efreg: [0; 16],
            exts: [0; 2],
            rbp: 0,
            rbl: 0,
            mdec_ct: 0,
            has_program: false,
        }
    }

    /// Resets all DSP memories, microcode, and ring buffer state.
    pub fn reset(&mut self) {
        self.coef.fill(0);
        self.madrs.fill(0);
        self.mpro.fill([0; 4]);
        self.temp.fill(0);
        self.mems.fill(0);
        self.mixs.fill(0);
        self.efreg.fill(0);
        self.exts = [0; 2];
        self.rbp = 0;
        self.rbl = 0;
        self.mdec_ct = 0;
        self.has_program = false;
    }

    /// Accumulates a channel's DSP send into `MIXS[isel]` with 20-bit signed saturation.
    #[inline]
    pub fn add_mixs(&mut self, isel: usize, sample: i32) {
        let idx = isel & 0xF;
        self.mixs[idx] = self.mixs[idx].saturating_add(sample).clamp(-0x0008_0000, 0x0007_FFFF);
    }

    /// Reads a 16-bit register from the DSP memory window (`0x3000..=0x45FF`, 32-bit aligned).
    #[must_use]
    pub fn read_reg16(&self, offset: u32) -> u16 {
        match offset {
            0x3000..=0x31FC => {
                let idx = ((offset - 0x3000) >> 2) as usize;
                self.coef[idx]
            }
            0x3200..=0x32FC => {
                let idx = ((offset - 0x3200) >> 2) as usize;
                self.madrs[idx]
            }
            0x3400..=0x3BFC => {
                let word = ((offset - 0x3400) >> 2) as usize;
                self.mpro[word >> 2][word & 3]
            }
            0x4000..=0x43FC => {
                let word = ((offset - 0x4000) >> 2) as usize;
                let val = self.temp[word >> 1] as u32;
                if (word & 1) == 0 { (val & 0xFF) as u16 } else { ((val >> 8) & 0xFFFF) as u16 }
            }
            0x4400..=0x44FC => {
                let word = ((offset - 0x4400) >> 2) as usize;
                let val = self.mems[word >> 1] as u32;
                if (word & 1) == 0 { (val & 0xFF) as u16 } else { ((val >> 8) & 0xFFFF) as u16 }
            }
            0x4500..=0x457C => {
                let word = ((offset - 0x4500) >> 2) as usize;
                let val = self.mixs[word >> 1] as u32;
                if (word & 1) == 0 { (val & 0xF) as u16 } else { ((val >> 4) & 0xFFFF) as u16 }
            }
            0x4580..=0x45BC => {
                let idx = ((offset - 0x4580) >> 2) as usize;
                self.efreg[idx] as u16
            }
            0x45C0 => self.exts[0] as u16,
            0x45C4 => self.exts[1] as u16,
            _ => 0,
        }
    }

    /// Writes a 16-bit register in the DSP memory window (`0x3000..=0x45FF`, 32-bit aligned).
    pub fn write_reg16(&mut self, offset: u32, val: u16) {
        match offset {
            0x3000..=0x31FC => {
                let idx = ((offset - 0x3000) >> 2) as usize;
                self.coef[idx] = val & 0xFFF8;
            }
            0x3200..=0x32FC => {
                let idx = ((offset - 0x3200) >> 2) as usize;
                self.madrs[idx] = val;
            }
            0x3400..=0x3BFC => {
                let word = ((offset - 0x3400) >> 2) as usize;
                self.mpro[word >> 2][word & 3] = val;
                if val != 0 {
                    self.has_program = true;
                } else {
                    self.recompute_has_program();
                }
            }
            0x4000..=0x43FC => {
                let word = ((offset - 0x4000) >> 2) as usize;
                let idx = word >> 1;
                let cur = self.temp[idx] as u32;
                let next = if (word & 1) == 0 {
                    (cur & 0xFFFF_FF00) | u32::from(val & 0xFF)
                } else {
                    (cur & 0x0000_00FF) | (u32::from(val) << 8)
                };
                self.temp[idx] = sext24(next as i32);
            }
            0x4400..=0x44FC => {
                let word = ((offset - 0x4400) >> 2) as usize;
                let idx = word >> 1;
                let cur = self.mems[idx] as u32;
                let next = if (word & 1) == 0 {
                    (cur & 0xFFFF_FF00) | u32::from(val & 0xFF)
                } else {
                    (cur & 0x0000_00FF) | (u32::from(val) << 8)
                };
                self.mems[idx] = sext24(next as i32);
            }
            0x4500..=0x457C => {
                let word = ((offset - 0x4500) >> 2) as usize;
                let idx = word >> 1;
                let cur = self.mixs[idx] as u32;
                let next = if (word & 1) == 0 {
                    (cur & 0xFFFF_FFF0) | u32::from(val & 0xF)
                } else {
                    (cur & 0x0000_000F) | (u32::from(val) << 4)
                };
                self.mixs[idx] = sext20(next as i32);
            }
            0x4580..=0x45BC => {
                let idx = ((offset - 0x4580) >> 2) as usize;
                self.efreg[idx] = val as i16;
            }
            0x45C0 => self.exts[0] = val as i16,
            0x45C4 => self.exts[1] = val as i16,
            _ => {}
        }
    }

    fn recompute_has_program(&mut self) {
        self.has_program = self.mpro.iter().any(|step| *step != [0; 4]);
    }

    /// Executes one full 128-step DSP sample cycle at 44.1 kHz against `wave_ram`,
    /// then clears `MIXS` for the next sample.
    pub fn step(&mut self, wave_ram: &mut [u8]) {
        if !self.has_program {
            self.mdec_ct = self.mdec_ct.wrapping_sub(1);
            self.mixs.fill(0);
            return;
        }

        let rbl_len: u32 = 8192u32 << (self.rbl & 3); // 8K, 16K, 32K, 64K 16-bit words
        let rbl_mask: u32 = rbl_len - 1;
        let rbp_base: u32 = (u32::from(self.rbp) & 0x0FFF) << 11;
        let ram_mask = AICA_RAM_SIZE - 1;

        let mut acc: i64 = 0;
        let mut shifted: i32 = 0;
        let mut y_reg: i32 = 0;
        let mut frc_reg: i32 = 0;
        let mut adrs_reg: i32 = 0;

        // 2-step pipelined Wave RAM read shift register (`MRD` at step s feeds `IWT` at step s+2).
        let mut mem_rd_pipe: [i32; 2] = [0; 2];

        for step in 0..128usize {
            let w0 = u32::from(self.mpro[step][0]);
            let w1 = u32::from(self.mpro[step][1]);
            let w2 = u32::from(self.mpro[step][2]);
            let w3 = u32::from(self.mpro[step][3]);

            // Value ready for `IWT` this step (from `MRD` issued 2 steps ago).
            let mem_rd_ready = mem_rd_pipe[1];
            mem_rd_pipe[1] = mem_rd_pipe[0];
            mem_rd_pipe[0] = 0;

            // `TWT`, `EWT`, and `MWT` write the `shifted` value computed on the previous step.
            let prev_shifted = shifted;

            if (w0 | w1 | w2 | w3) == 0 {
                shifted = 0;
                continue;
            }

            // Decode Yamaha AICA 64-bit DSP microcode instruction fields:
            // Word 0: [15:9] TRA, [8] TWT, [7:1] TWA
            let tra = ((w0 >> 9) & 0x7F) as usize;
            let twt = (w0 & (1 << 8)) != 0;
            let twa = ((w0 >> 1) & 0x7F) as usize;

            // Word 1: [15] XSEL, [14:13] YSEL, [12:7] IRA, [6] IWT, [5:1] IWA
            let xsel = (w1 & (1 << 15)) != 0;
            let ysel = ((w1 >> 13) & 3) as u8;
            let ira = ((w1 >> 7) & 0x3F) as usize;
            let iwt = (w1 & (1 << 6)) != 0;
            let iwa = ((w1 >> 1) & 0x1F) as usize;

            // Word 2: [15] TABLE, [14] MWT, [13] MRD, [12] EWT, [11:8] EWA,
            //         [7] ADRL, [6] FRCL, [5:4] SHIFT, [3] YRL, [2] NEGB, [1] ZERO, [0] BSEL
            let table = (w2 & (1 << 15)) != 0;
            let mwt = (w2 & (1 << 14)) != 0;
            let mrd = (w2 & (1 << 13)) != 0;
            let ewt = (w2 & (1 << 12)) != 0;
            let ewa = ((w2 >> 8) & 0xF) as usize;
            let adrl = (w2 & (1 << 7)) != 0;
            let frcl = (w2 & (1 << 6)) != 0;
            let shift_mode = ((w2 >> 4) & 3) as u8;
            let yrl = (w2 & (1 << 3)) != 0;
            let negb = (w2 & (1 << 2)) != 0;
            let zero = (w2 & (1 << 1)) != 0;
            let bsel = (w2 & 1) != 0;

            // Word 3: [15] NOFL, [14:9] MASA, [8] ADREB, [7] NXADR
            let nofl = (w3 & (1 << 15)) != 0;
            let masa = ((w3 >> 9) & 0x3F) as usize;
            let adreb = (w3 & (1 << 8)) != 0;
            let nxadr = (w3 & (1 << 7)) != 0;

            // 1. Read INPUTS (`IRA`): 0x00..=0x1F = MEMS, 0x20..=0x2F = MIXS<<4, 0x30..=0x31 = EXTS<<8
            let inputs: i32 = if ira < 0x20 {
                self.mems[ira]
            } else if ira < 0x30 {
                sext24(self.mixs[ira - 0x20] << 4)
            } else if ira < 0x32 {
                i32::from(self.exts[ira - 0x30]) << 8
            } else {
                0
            };

            // 2. Writeback Wave RAM read from 2 steps ago into `MEMS[IWA]` when `IWT=1`.
            if iwt {
                self.mems[iwa] = mem_rd_ready;
            }

            // 3. Read `TEMP[(TRA + mdec_ct) & 0x7F]` before `TWT` updates `TEMP`.
            let temp_read_idx = (tra.wrapping_add(self.mdec_ct as usize)) & 0x7F;
            let temp_val = self.temp[temp_read_idx];

            // 4. Write `TEMP` and `EFREG` using the pipelined `prev_shifted` result.
            if twt {
                let temp_write_idx = (twa.wrapping_add(self.mdec_ct as usize)) & 0x7F;
                self.temp[temp_write_idx] = prev_shifted;
            }
            if ewt {
                self.efreg[ewa] = (prev_shifted >> 8).clamp(-32_768, 32_767) as i16;
            }

            // 5. Select MAC operands X (24-bit), Y (13-bit signed), B (24-bit)
            let x_op: i64 = i64::from(if xsel { inputs } else { temp_val });
            let y_raw: i32 = match ysel {
                0 => (frc_reg << 19) >> 19,
                1 => (self.coef[step] as i16 as i32) >> 3,
                2 => (y_reg >> 11) & 0x1FFF,
                _ => (y_reg >> 4) & 0x0FFF,
            };
            let y_op: i64 = i64::from((y_raw << 19) >> 19);

            let mut b_op: i64 = if zero {
                0
            } else if bsel {
                acc
            } else {
                i64::from(temp_val)
            };
            if negb {
                b_op = -b_op;
            }

            // 6. Latch `Y_REG` / `ADRS_REG` / `FRC_REG` for subsequent steps.
            if yrl {
                y_reg = inputs;
            }
            if adrl {
                if shift_mode == 3 {
                    adrs_reg = (prev_shifted >> 12) & 0xFFF;
                } else {
                    adrs_reg = (inputs >> 16) & 0xFFF;
                }
            }
            if frcl {
                if shift_mode == 3 {
                    frc_reg = prev_shifted & 0x0FFF;
                } else {
                    frc_reg = (prev_shifted >> 11) & 0x1FFF;
                }
            }

            // 7. Multiply-Accumulate: `acc = ((x * y) >> 12) + b`
            let prod = (x_op * y_op) >> 12;
            acc = prod + b_op;

            // 8. Barrel shifter + 24-bit saturation (`SHIFT`) latched for next step's `TWT`/`EWT`/`MWT`.
            shifted = match shift_mode {
                0 => acc.clamp(-0x0080_0000, 0x007F_FFFF) as i32,
                1 => (acc << 1).clamp(-0x0080_0000, 0x007F_FFFF) as i32,
                2 => sext24((acc << 1) as i32),
                _ => sext24(acc as i32),
            };

            // 9. Wave RAM ring-buffer memory read/write (`MRD` / `MWT`)
            if mrd || mwt {
                let mut addr = u32::from(self.madrs[masa]);
                if adreb {
                    addr = addr.wrapping_add((adrs_reg & 0x0FFF) as u32);
                }
                if nxadr {
                    addr = addr.wrapping_add(1);
                }
                if !table {
                    addr = addr.wrapping_add(self.mdec_ct);
                    addr &= rbl_mask;
                } else {
                    addr &= 0xFFFF;
                }
                let byte_addr = (rbp_base.wrapping_add(addr << 1) as usize) & ram_mask;

                if mrd {
                    let raw16 = u16::from_le_bytes([
                        wave_ram[byte_addr],
                        wave_ram[(byte_addr + 1) & ram_mask],
                    ]);
                    mem_rd_pipe[0] =
                        if nofl { i32::from(raw16 as i16) << 8 } else { dsp_unpack_float16(raw16) };
                }
                if mwt {
                    let out16 = if nofl {
                        ((prev_shifted >> 8).clamp(-32_768, 32_767) as i16) as u16
                    } else {
                        dsp_pack_float16(prev_shifted)
                    };
                    let bytes = out16.to_le_bytes();
                    wave_ram[byte_addr] = bytes[0];
                    wave_ram[(byte_addr + 1) & ram_mask] = bytes[1];
                }
            }
        }

        self.mdec_ct = self.mdec_ct.wrapping_sub(1);
        self.mixs.fill(0);
    }
}

impl Stateful for Dsp {
    fn state(&mut self, io: &mut StateIo) {
        for v in &mut self.coef {
            v.state(io);
        }
        for v in &mut self.madrs {
            v.state(io);
        }
        for step in &mut self.mpro {
            for w in step {
                w.state(io);
            }
        }
        for v in &mut self.temp {
            v.state(io);
        }
        for v in &mut self.mems {
            v.state(io);
        }
        for v in &mut self.mixs {
            v.state(io);
        }
        for v in &mut self.efreg {
            v.state(io);
        }
        for v in &mut self.exts {
            v.state(io);
        }
        self.rbp.state(io);
        self.rbl.state(io);
        self.mdec_ct.state(io);
        if io.loading() {
            self.recompute_has_program();
        }
    }
}
