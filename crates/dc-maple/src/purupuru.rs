//! Dreamcast Puru Puru / Jump Pack vibration peripheral (`func::PURUPURU`).
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/maplebus.html`) and KallistiOS
//! `dc/maple/purupuru.h` (public non-GPL documentation, facts only).

use dc_bus::traits::RumbleState;

use crate::proto::{DeviceInfo, cmd, func};

/// Puru Puru / Jump Pack state on expansion slot 2.
#[derive(Clone, Copy, Debug, Default)]
pub struct PuruPuru {
    /// Whether the Jump Pack is inserted.
    pub present: bool,
    /// Last vibration parameter word written by `SETCOND`.
    pub last_param: u32,
    /// Current normalized rumble intensity (`low`, `high`).
    pub rumble: RumbleState,
    /// Remaining duration ticks (frames) before auto-stop decay.
    pub remaining_ticks: u16,
}

impl PuruPuru {
    /// Creates a new Puru Puru peripheral.
    #[must_use]
    pub const fn new(present: bool) -> Self {
        Self {
            present,
            last_param: 0,
            rumble: RumbleState { low: 0.0, high: 0.0 },
            remaining_ticks: 0,
        }
    }

    /// Resets transient motor rumble state.
    pub fn reset(&mut self) {
        self.last_param = 0;
        self.rumble = RumbleState::default();
        self.remaining_ticks = 0;
    }

    /// Returns the Maple `DEVINFO` descriptor for Puru Puru / Jump Pack.
    #[must_use]
    pub const fn device_info() -> DeviceInfo {
        DeviceInfo {
            functions: func::PURUPURU,
            function_data: [0x0101_0000u32.to_be(), 0, 0],
            area_code: 0xFF,
            connector_direction: 0,
            product_name: "Puru Puru Pack",
            product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
            standby_power: 0x00C8,
            max_power: 0x0640,
        }
    }

    /// Advances the motor auto-stop timer by one video frame.
    pub fn tick_frame(&mut self) {
        if self.remaining_ticks > 0 {
            self.remaining_ticks -= 1;
            if self.remaining_ticks == 0 {
                self.rumble = RumbleState::default();
            }
        }
    }

    /// Handles a Maple command packet addressed to this Puru Puru pack.
    pub fn handle_command(&mut self, command: u8, params: &[u32], reply: &mut Vec<u32>) -> u8 {
        match command {
            cmd::DEVINFO => {
                Self::device_info().write_words(reply);
                cmd::DEVINFO_RESP
            }
            cmd::ALLINFO => {
                Self::device_info().write_words(reply);
                cmd::ALLINFO_RESP
            }
            cmd::RESET | cmd::SHUTDOWN => {
                self.reset();
                cmd::ACK
            }
            cmd::GETMINFO => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::PURUPURU {
                    reply.push(func::PURUPURU);
                    // Vibration source info: 1 motor, variable intensity, freq 0x07..0x3B.
                    reply.push(0x003B_0710);
                    cmd::DATA_TRANSFER
                } else {
                    cmd::BAD_FUNC
                }
            }
            cmd::GETCOND => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func == func::PURUPURU {
                    reply.push(func::PURUPURU);
                    reply.push(self.last_param);
                    cmd::DATA_TRANSFER
                } else {
                    cmd::BAD_FUNC
                }
            }
            cmd::SETCOND => {
                let req_func = params.first().copied().unwrap_or(0);
                if req_func != func::PURUPURU {
                    return cmd::BAD_FUNC;
                }
                let raw = params.get(1).copied().unwrap_or(0);
                self.last_param = raw;
                // Dreamcast Puru Puru effect word layout (KOS `purupuru_effect_t`):
                // byte 0: control (bit 0 = continuous, bits 7:4 = motor select)
                // byte 1: power (bits 6:4 = intensity 0..7, bits 2:0 = divergence/convergence)
                // byte 2: freq (frequency 0x00..0x3B)
                // byte 3: inc (duration/decay period)
                let ctrl = (raw & 0xFF) as u8;
                let power_byte = ((raw >> 8) & 0xFF) as u8;
                let freq = ((raw >> 16) & 0xFF) as u8;
                let inc = ((raw >> 24) & 0xFF) as u8;

                let intensity = ((power_byte >> 4) & 0x07).max(power_byte & 0x07);
                if intensity == 0 {
                    self.rumble = RumbleState::default();
                    self.remaining_ticks = 0;
                } else {
                    let norm = (f32::from(intensity) / 7.0).clamp(0.0, 1.0);
                    // Low frequency -> strong low motor; higher frequency -> weak high motor.
                    let high_ratio = (f32::from(freq) / 59.0).clamp(0.0, 1.0);
                    self.rumble = RumbleState {
                        low: norm * (1.0 - 0.5 * high_ratio),
                        high: norm * (0.35 + 0.65 * high_ratio),
                    };
                    self.remaining_ticks = if (ctrl & 0x01) != 0 {
                        300 // Continuous until explicitly cleared (bounded safety cap 5s)
                    } else {
                        u16::from(inc).saturating_mul(2).max(12)
                    };
                }
                cmd::ACK
            }
            _ => cmd::BAD_CMD,
        }
    }
}
