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

/// Bitflags for a pre-decoded Yamaha AICA DSP microcode step.
mod step_flags {
    pub const TWT: u16 = 1 << 0;
    pub const XSEL: u16 = 1 << 1;
    pub const IWT: u16 = 1 << 2;
    pub const TABLE: u16 = 1 << 3;
    pub const MWT: u16 = 1 << 4;
    pub const MRD: u16 = 1 << 5;
    pub const EWT: u16 = 1 << 6;
    pub const ADRL: u16 = 1 << 7;
    pub const FRCL: u16 = 1 << 8;
    pub const YRL: u16 = 1 << 9;
    pub const NEGB: u16 = 1 << 10;
    pub const ZERO: u16 = 1 << 11;
    pub const BSEL: u16 = 1 << 12;
    pub const NOFL: u16 = 1 << 13;
    pub const ADREB: u16 = 1 << 14;
    pub const NXADR: u16 = 1 << 15;
}

/// Pre-decoded fields of one non-NOP DSP microcode step.
#[derive(Clone, Copy, Debug, Default)]
struct DecodedStep {
    step_idx: u8,
    tra: u8,
    twa: u8,
    ira: u8,
    iwa: u8,
    ewa: u8,
    masa: u8,
    ysel: u8,
    shift_mode: u8,
    flags: u16,
}

/// Compact pre-compiled DSP operation (either a run of NOPs or one decoded step).
#[derive(Clone, Copy, Debug)]
enum CompiledDspOp {
    SkipNops(u8),
    Step(DecodedStep),
}

impl Default for CompiledDspOp {
    fn default() -> Self {
        Self::SkipNops(0)
    }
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
    /// True whenever `mpro` was modified and `compiled` needs rebuilding.
    mpro_dirty: bool,
    /// Pre-decoded and NOP-compacted microcode ops up to the last non-zero step.
    compiled: [CompiledDspOp; 128],
    /// Number of valid entries in `compiled`.
    compiled_len: u8,
    /// Consecutive samples with zero inputs (`MIXS == 0`, `EXTS == 0`) and zero
    /// DSP state/output; once this exceeds one full ring-buffer revolution, the
    /// linear DSP is provably silent until any input or register write arrives.
    quiet_samples: u32,
    /// True if any non-zero sample was accumulated into `MIXS` for the current tick.
    mixs_nonzero: bool,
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
            mpro_dirty: false,
            compiled: [CompiledDspOp::SkipNops(0); 128],
            compiled_len: 0,
            quiet_samples: 0,
            mixs_nonzero: false,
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
        self.mpro_dirty = false;
        self.compiled_len = 0;
        self.quiet_samples = 0;
        self.mixs_nonzero = false;
    }

    /// Accumulates a channel's DSP send into `MIXS[isel]` with 20-bit signed saturation.
    #[inline]
    pub fn add_mixs(&mut self, isel: usize, sample: i32) {
        let idx = isel & 0xF;
        self.mixs[idx] = self.mixs[idx].saturating_add(sample).clamp(-0x0008_0000, 0x0007_FFFF);
        if sample != 0 {
            self.mixs_nonzero = true;
            self.quiet_samples = 0;
        }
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
        self.quiet_samples = 0;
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
                let step = word >> 2;
                let sub = word & 3;
                if self.mpro[step][sub] != val {
                    self.mpro[step][sub] = val;
                    self.mpro_dirty = true;
                    if val != 0 {
                        self.has_program = true;
                    }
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
                if self.mixs[idx] != 0 {
                    self.mixs_nonzero = true;
                }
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

    /// Pre-decodes `mpro[0..128]` into compacted active ops, truncating trailing NOPs
    /// and collapsing interior NOP runs while preserving exact 1-step `SHIFTED` and
    /// 2-step `MRD -> IWT` pipeline latencies.
    fn compile_program(&mut self) {
        self.mpro_dirty = false;
        let Some(last_active) = self.mpro.iter().rposition(|step| *step != [0; 4]) else {
            self.has_program = false;
            self.compiled_len = 0;
            return;
        };
        self.has_program = true;
        let mut out_len = 0usize;
        let mut s = 0usize;
        while s <= last_active {
            let [w0, w1, w2, w3] = self.mpro[s];
            if (w0 | w1 | w2 | w3) == 0 {
                let mut run = 1u8;
                s += 1;
                while s <= last_active && self.mpro[s] == [0; 4] {
                    run += 1;
                    s += 1;
                }
                self.compiled[out_len] = CompiledDspOp::SkipNops(run);
                out_len += 1;
                continue;
            }

            let mut flags = 0u16;
            if (w0 & (1 << 8)) != 0 {
                flags |= step_flags::TWT;
            }
            if (w1 & (1 << 15)) != 0 {
                flags |= step_flags::XSEL;
            }
            if (w1 & (1 << 6)) != 0 {
                flags |= step_flags::IWT;
            }
            if (w2 & (1 << 15)) != 0 {
                flags |= step_flags::TABLE;
            }
            if (w2 & (1 << 14)) != 0 {
                flags |= step_flags::MWT;
            }
            if (w2 & (1 << 13)) != 0 {
                flags |= step_flags::MRD;
            }
            if (w2 & (1 << 12)) != 0 {
                flags |= step_flags::EWT;
            }
            if (w2 & (1 << 7)) != 0 {
                flags |= step_flags::ADRL;
            }
            if (w2 & (1 << 6)) != 0 {
                flags |= step_flags::FRCL;
            }
            if (w2 & (1 << 3)) != 0 {
                flags |= step_flags::YRL;
            }
            if (w2 & (1 << 2)) != 0 {
                flags |= step_flags::NEGB;
            }
            if (w2 & (1 << 1)) != 0 {
                flags |= step_flags::ZERO;
            }
            if (w2 & 1) != 0 {
                flags |= step_flags::BSEL;
            }
            if (w3 & (1 << 15)) != 0 {
                flags |= step_flags::NOFL;
            }
            if (w3 & (1 << 8)) != 0 {
                flags |= step_flags::ADREB;
            }
            if (w3 & (1 << 7)) != 0 {
                flags |= step_flags::NXADR;
            }

            self.compiled[out_len] = CompiledDspOp::Step(DecodedStep {
                step_idx: s as u8,
                tra: ((w0 >> 9) & 0x7F) as u8,
                twa: ((w0 >> 1) & 0x7F) as u8,
                ira: ((w1 >> 7) & 0x3F) as u8,
                iwa: ((w1 >> 1) & 0x1F) as u8,
                ewa: ((w2 >> 8) & 0xF) as u8,
                masa: ((w3 >> 9) & 0x3F) as u8,
                ysel: ((w1 >> 13) & 3) as u8,
                shift_mode: ((w2 >> 4) & 3) as u8,
                flags,
            });
            out_len += 1;
            s += 1;
        }
        self.compiled_len = out_len as u8;
    }

    /// Executes one full 128-step DSP sample cycle at 44.1 kHz against `wave_ram`,
    /// then clears `MIXS` for the next sample.
    pub fn step(&mut self, wave_ram: &mut [u8]) {
        if self.mpro_dirty {
            self.compile_program();
        }
        if !self.has_program {
            self.mdec_ct = self.mdec_ct.wrapping_sub(1);
            if self.mixs_nonzero {
                self.mixs.fill(0);
                self.mixs_nonzero = false;
            }
            return;
        }

        let rbl_len: u32 = 8192u32 << (self.rbl & 3); // 8K, 16K, 32K, 64K 16-bit words
        let has_input = self.mixs_nonzero || (self.exts[0] | self.exts[1]) != 0;
        if has_input {
            self.quiet_samples = 0;
        } else if self.quiet_samples > rbl_len + 128 {
            // An entire ring-buffer revolution ran with zero inputs, zero Wave RAM reads,
            // and zero non-zero outputs; the strictly linear DSP stays identically zero.
            self.mdec_ct = self.mdec_ct.wrapping_sub(1);
            return;
        }

        let rbl_mask: u32 = rbl_len - 1;
        let rbp_base: u32 = (u32::from(self.rbp) & 0x0FFF) << 11;
        let ram_mask = AICA_RAM_SIZE - 1;
        let mdec = self.mdec_ct as usize;

        let mut acc: i32 = 0;
        let mut shifted: i32 = 0;
        let mut y_reg: i32 = 0;
        let mut frc_reg: i32 = 0;
        let mut adrs_reg: i32 = 0;
        let mut activity: i32 = 0;

        // 2-step pipelined Wave RAM read shift register (`MRD` at step s feeds `IWT` at step s+2).
        let mut mem_rd_pipe: [i32; 2] = [0; 2];

        let Some(ram): Option<&mut [u8; AICA_RAM_SIZE]> =
            wave_ram.get_mut(..AICA_RAM_SIZE).and_then(|s| s.try_into().ok())
        else {
            self.mdec_ct = self.mdec_ct.wrapping_sub(1);
            if self.mixs_nonzero {
                self.mixs.fill(0);
                self.mixs_nonzero = false;
            }
            return;
        };

        let compiled_len = usize::from(self.compiled_len).min(128);
        for &op in &self.compiled[..compiled_len] {
            let d = match op {
                CompiledDspOp::SkipNops(n) => {
                    if n >= 2 {
                        mem_rd_pipe = [0, 0];
                    } else if n == 1 {
                        mem_rd_pipe[1] = mem_rd_pipe[0];
                        mem_rd_pipe[0] = 0;
                    }
                    shifted = 0;
                    continue;
                }
                CompiledDspOp::Step(d) => d,
            };

            let flags = d.flags;

            // Value ready for `IWT` this step (from `MRD` issued 2 steps ago).
            let mem_rd_ready = mem_rd_pipe[1];
            mem_rd_pipe[1] = mem_rd_pipe[0];
            mem_rd_pipe[0] = 0;

            // `TWT`, `EWT`, and `MWT` write the `shifted` value computed on the previous step.
            let prev_shifted = shifted;

            // 1. Read INPUTS (`IRA`): 0x00..=0x1F = MEMS, 0x20..=0x2F = MIXS<<4, 0x30..=0x31 = EXTS<<8
            let ira = usize::from(d.ira);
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
            if (flags & step_flags::IWT) != 0 {
                self.mems[usize::from(d.iwa) & 0x1F] = mem_rd_ready;
                activity |= mem_rd_ready;
            }

            // 3. Read `TEMP[(TRA + mdec_ct) & 0x7F]` before `TWT` updates `TEMP`.
            let temp_read_idx = (usize::from(d.tra).wrapping_add(mdec)) & 0x7F;
            let temp_val = self.temp[temp_read_idx];

            // 4. Write `TEMP` and `EFREG` using the pipelined `prev_shifted` result.
            if (flags & step_flags::TWT) != 0 {
                let temp_write_idx = (usize::from(d.twa).wrapping_add(mdec)) & 0x7F;
                self.temp[temp_write_idx] = prev_shifted;
                activity |= prev_shifted;
            }
            if (flags & step_flags::EWT) != 0 {
                let ef = (prev_shifted >> 8).clamp(-32_768, 32_767) as i16;
                self.efreg[usize::from(d.ewa) & 0xF] = ef;
                activity |= i32::from(ef);
            }

            // 5. Select MAC operands X (24-bit), Y (13-bit signed), B (24-bit)
            let x_op: i32 = if (flags & step_flags::XSEL) != 0 { inputs } else { temp_val };
            let y_raw: i32 = match d.ysel {
                0 => (frc_reg << 19) >> 19,
                1 => (self.coef[usize::from(d.step_idx) & 0x7F] as i16 as i32) >> 3,
                2 => (y_reg >> 11) & 0x1FFF,
                _ => (y_reg >> 4) & 0x0FFF,
            };
            let y_op: i32 = (y_raw << 19) >> 19;

            let mut b_op: i32 = if (flags & step_flags::ZERO) != 0 {
                0
            } else if (flags & step_flags::BSEL) != 0 {
                acc
            } else {
                temp_val
            };
            if (flags & step_flags::NEGB) != 0 {
                b_op = b_op.wrapping_neg();
            }

            // 6. Latch `Y_REG` / `ADRS_REG` / `FRC_REG` for subsequent steps.
            if (flags & step_flags::YRL) != 0 {
                y_reg = inputs;
            }
            if (flags & step_flags::ADRL) != 0 {
                if d.shift_mode == 3 {
                    adrs_reg = (prev_shifted >> 12) & 0xFFF;
                } else {
                    adrs_reg = (inputs >> 16) & 0xFFF;
                }
            }
            if (flags & step_flags::FRCL) != 0 {
                if d.shift_mode == 3 {
                    frc_reg = prev_shifted & 0x0FFF;
                } else {
                    frc_reg = (prev_shifted >> 11) & 0x1FFF;
                }
            }

            // 7. Multiply-Accumulate: `acc = ((x * y) >> 12) + b`
            let prod = ((i64::from(x_op) * i64::from(y_op)) >> 12) as i32;
            acc = prod.wrapping_add(b_op);

            // 8. Barrel shifter + 24-bit saturation (`SHIFT`) latched for next step's `TWT`/`EWT`/`MWT`.
            shifted = match d.shift_mode {
                0 => acc.clamp(-0x0080_0000, 0x007F_FFFF),
                1 => (acc.wrapping_shl(1)).clamp(-0x0080_0000, 0x007F_FFFF),
                2 => sext24(acc.wrapping_shl(1)),
                _ => sext24(acc),
            };
            activity |= shifted;

            // 9. Wave RAM ring-buffer memory read/write (`MRD` / `MWT`)
            if (flags & (step_flags::MRD | step_flags::MWT)) != 0 {
                let mut addr = u32::from(self.madrs[usize::from(d.masa) & 0x3F]);
                if (flags & step_flags::ADREB) != 0 {
                    addr = addr.wrapping_add((adrs_reg & 0x0FFF) as u32);
                }
                if (flags & step_flags::NXADR) != 0 {
                    addr = addr.wrapping_add(1);
                }
                if (flags & step_flags::TABLE) == 0 {
                    addr = addr.wrapping_add(self.mdec_ct);
                    addr &= rbl_mask;
                } else {
                    addr &= 0xFFFF;
                }
                // `addr << 1` is always even, so `byte_addr + 1` never crosses `ram_mask`.
                let byte_addr = (rbp_base.wrapping_add(addr << 1) as usize) & (ram_mask & !1);
                let nofl = (flags & step_flags::NOFL) != 0;

                if (flags & step_flags::MRD) != 0 {
                    let raw16 = u16::from_le_bytes([ram[byte_addr], ram[byte_addr + 1]]);
                    let unpacked =
                        if nofl { i32::from(raw16 as i16) << 8 } else { dsp_unpack_float16(raw16) };
                    mem_rd_pipe[0] = unpacked;
                    activity |= unpacked;
                }
                if (flags & step_flags::MWT) != 0 {
                    let out16 = if nofl {
                        ((prev_shifted >> 8).clamp(-32_768, 32_767) as i16) as u16
                    } else {
                        dsp_pack_float16(prev_shifted)
                    };
                    let bytes = out16.to_le_bytes();
                    ram[byte_addr] = bytes[0];
                    ram[byte_addr + 1] = bytes[1];
                }
            }
        }

        if activity == 0 && !has_input {
            self.quiet_samples = self.quiet_samples.saturating_add(1);
        } else {
            self.quiet_samples = 0;
        }
        self.mdec_ct = self.mdec_ct.wrapping_sub(1);
        if self.mixs_nonzero {
            self.mixs.fill(0);
            self.mixs_nonzero = false;
        }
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
            self.mpro_dirty = true;
            self.quiet_samples = 0;
            self.mixs_nonzero = self.mixs.iter().any(|&v| v != 0);
            self.compile_program();
        }
    }
}
