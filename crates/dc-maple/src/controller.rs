//! Maple Bus main peripheral implementations: Standard Dreamcast Controller,
//! Arcade Stick, Twin Stick, Steering Wheel, Light Gun, Keyboard, and Mouse.

use dc_bus::traits::ControllerInput;

use crate::proto::{DeviceInfo, cmd, func};

/// Peripheral device kind attached to a Maple main port (`A..D`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortDeviceKind {
    /// No device connected.
    None,
    /// Standard Dreamcast controller (D-pad, A/B/X/Y, Start, Analog Stick, L/R triggers).
    #[default]
    Controller,
    /// Dreamcast 6-button Arcade Stick (adds C and Z buttons).
    ArcadeStick,
    /// Dreamcast Twin Stick (dual D-pads).
    TwinStick,
    /// Dreamcast Steering Wheel.
    SteeringWheel,
    /// Dreamcast Light Gun.
    LightGun,
    /// Dreamcast Keyboard.
    Keyboard,
    /// Dreamcast Mouse.
    Mouse,
}

/// Dreamcast Maple Mouse active-high button bitmasks (inverted to active-low on wire).
pub mod mouse_buttons {
    /// Button C / Thumb button (wire bit 0).
    pub const THUMB: u8 = 1 << 0;
    /// Right mouse button (wire bit 1).
    pub const RIGHT: u8 = 1 << 1;
    /// Left mouse button (wire bit 2).
    pub const LEFT: u8 = 1 << 2;
    /// Side / Middle mouse button (wire bit 3).
    pub const MIDDLE: u8 = 1 << 3;
}

/// Aimed screen coordinates and trigger/reload state for Dreamcast Light Gun mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightGunInput {
    /// Normalized horizontal aim in `[0.0, 1.0]` (`0.0` = left edge, `1.0` = right edge).
    pub x: f32,
    /// Normalized vertical aim in `[0.0, 1.0]` (`0.0` = top edge, `1.0` = bottom edge).
    pub y: f32,
    /// True when aimed inside the active picture; `false` triggers off-screen reload.
    pub on_screen: bool,
    /// True when the main trigger (button A) is pressed.
    pub trigger: bool,
    /// True when the off-screen reload button (right-click / touch RELOAD) is pressed.
    pub reload: bool,
}

impl Default for LightGunInput {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5, on_screen: false, trigger: false, reload: false }
    }
}

/// Keyboard state for Maple Keyboard peripheral mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardInput {
    /// Modifier key bitmask (Ctrl, Shift, Alt, GUI).
    pub modifiers: u8,
    /// Active LED state.
    pub leds: u8,
    /// Up to 6 simultaneous USB/Dreamcast HID scancodes.
    pub keys: [u8; 6],
}

/// Mouse state for Maple Mouse peripheral mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseInput {
    /// Active-high button bits (Left, Right, Middle).
    pub buttons: u8,
    /// Relative X delta since last poll (`-511..=511`).
    pub dx: i16,
    /// Relative Y delta since last poll (`-511..=511`).
    pub dy: i16,
    /// Relative scroll wheel delta (`-511..=511`).
    pub dz: i16,
}

impl PortDeviceKind {
    /// Returns the Maple `DEVINFO` descriptor for this main peripheral.
    #[must_use]
    pub const fn device_info(self) -> Option<DeviceInfo> {
        match self {
            Self::None => None,
            Self::Controller => Some(DeviceInfo {
                functions: func::CONTROLLER,
                // Standard controller capabilities: A/B/X/Y/Start/D-Pad/L/R/JoyX/JoyY.
                function_data: [0xFE06_0F00, 0, 0],
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Dreamcast Controller",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::ArcadeStick => Some(DeviceInfo {
                functions: func::CONTROLLER,
                function_data: [0xFF07_0000, 0, 0],
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Arcade Stick",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::TwinStick => Some(DeviceInfo {
                functions: func::CONTROLLER,
                function_data: [0xFEFF_0000, 0, 0],
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Twin Stick",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::SteeringWheel => Some(DeviceInfo {
                functions: func::CONTROLLER,
                function_data: [0xFE06_0F00, 0, 0],
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Race Controller",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::LightGun => Some(DeviceInfo {
                functions: func::CONTROLLER | func::LIGHTGUN,
                // Highest BE bit is LIGHTGUN (0x80), then CONTROLLER (0x01).
                function_data: [0x0000_0000, 0xFE00_0000, 0],
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Dreamcast Gun",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::Keyboard => Some(DeviceInfo {
                functions: func::KEYBOARD,
                function_data: [0x0000_0201, 0, 0], // US layout, 104 keys
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Dreamcast Keyboard",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
            Self::Mouse => Some(DeviceInfo {
                functions: func::MOUSE,
                function_data: [0x000E_0700, 0, 0], // 3 buttons, 3 axes (X/Y/Wheel)
                area_code: 0xFF,
                connector_direction: 0,
                product_name: "Dreamcast Mouse",
                product_license: "Produced By or Under License From SEGA ENTERPRISES,LTD.",
                standby_power: 0x01AE,
                max_power: 0x01F4,
            }),
        }
    }
}

/// Processes a Maple command targeted at a main peripheral (`recipient & 0x20 != 0`).
#[allow(clippy::too_many_arguments)]
pub fn handle_main_command(
    kind: PortDeviceKind,
    input: &ControllerInput,
    lightgun: &LightGunInput,
    keyboard: &KeyboardInput,
    mouse: &mut MouseInput,
    command: u8,
    params: &[u32],
    reply: &mut Vec<u32>,
) -> Option<u8> {
    let info = kind.device_info()?;
    match command {
        cmd::DEVINFO => {
            info.write_words(reply);
            Some(cmd::DEVINFO_RESP)
        }
        cmd::ALLINFO => {
            info.write_words(reply);
            Some(cmd::ALLINFO_RESP)
        }
        cmd::RESET | cmd::SHUTDOWN => Some(cmd::ACK),
        cmd::GETCOND => {
            let req_func = params.first().copied().unwrap_or(0);
            if req_func == func::CONTROLLER && (info.functions & func::CONTROLLER) != 0 {
                // Buttons are active-low on the Maple wire (0 = pressed, 1 = released).
                // In Light Gun mode, both main trigger and off-screen reload fire button A.
                let mut buttons = input.buttons;
                if kind == PortDeviceKind::LightGun && (lightgun.trigger || lightgun.reload) {
                    buttons |= dc_bus::traits::controller_buttons::A;
                }
                let active_low_buttons = !buttons;
                let word1 = u32::from(active_low_buttons)
                    | (u32::from(input.r_trigger) << 16)
                    | (u32::from(input.l_trigger) << 24);
                let word2 = u32::from(input.stick_x)
                    | (u32::from(input.stick_y) << 8)
                    | (u32::from(input.stick2_x) << 16)
                    | (u32::from(input.stick2_y) << 24);
                reply.push(func::CONTROLLER);
                reply.push(word1);
                reply.push(word2);
                Some(cmd::DATA_TRANSFER)
            } else if req_func == func::KEYBOARD && kind == PortDeviceKind::Keyboard {
                let w1 = u32::from_le_bytes([
                    keyboard.modifiers,
                    keyboard.leds,
                    keyboard.keys[0],
                    keyboard.keys[1],
                ]);
                let w2 = u32::from_le_bytes([
                    keyboard.keys[2],
                    keyboard.keys[3],
                    keyboard.keys[4],
                    keyboard.keys[5],
                ]);
                reply.push(func::KEYBOARD);
                reply.push(w1);
                reply.push(w2);
                Some(cmd::DATA_TRANSFER)
            } else if req_func == func::MOUSE && kind == PortDeviceKind::Mouse {
                // Dreamcast mouse buttons are active-low in bits 0..3; axes are biased by 0x200.
                let btns = u32::from(!mouse.buttons) | 0xFFFF_FFF0;
                let ax = (i32::from(mouse.dx) + 0x200).clamp(0, 0x3FF) as u16;
                let ay = (i32::from(mouse.dy) + 0x200).clamp(0, 0x3FF) as u16;
                let az = (i32::from(mouse.dz) + 0x200).clamp(0, 0x3FF) as u16;
                mouse.dx = 0;
                mouse.dy = 0;
                mouse.dz = 0;
                reply.push(func::MOUSE);
                reply.push(btns);
                reply.push(u32::from(ax) | (u32::from(ay) << 16));
                reply.push(u32::from(az) | (0x0200u32 << 16));
                Some(cmd::DATA_TRANSFER)
            } else {
                Some(cmd::BAD_FUNC)
            }
        }
        _ => Some(cmd::BAD_CMD),
    }
}
