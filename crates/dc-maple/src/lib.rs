//! Sega Dreamcast Maple Bus host controller and peripherals:
//! - Standard Dreamcast Controller (4 ports, A..D)
//! - Visual Memory Unit (VMU): 128 KiB Flash (256 x 512-byte blocks) + 48x32 LCD
//! - Puru Puru / Jump Pack vibration motor
//! - Light gun, keyboard, and mouse peripheral types
#![forbid(unsafe_code)]

use dc_bus::irq::{IrqController, istnrm};
use dc_bus::traits::{
    ControllerInput, MapleBusInterface, MaplePort, RumbleState, VMU_FLASH_SIZE, VmuLcdFrame,
};
use forge_state::{StateIo, Stateful};

/// Peripheral device kind attached to a Maple main port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortDeviceKind {
    /// No device connected.
    None,
    /// Standard Dreamcast controller (D-pad, A/B/X/Y, Start, Stick, L/R triggers).
    #[default]
    Controller,
    /// Dreamcast Light Gun.
    LightGun,
    /// Dreamcast Keyboard.
    Keyboard,
    /// Dreamcast Mouse.
    Mouse,
}

/// Visual Memory Unit (VMU) state: 128 KiB flash + 48x32 monochrome LCD.
#[derive(Clone, Debug)]
pub struct Vmu {
    /// Whether this VMU is physically inserted in its expansion slot.
    pub present: bool,
    /// 128 KiB flash storage (`256` blocks x `512` bytes), persisted outside savestates.
    pub flash: Vec<u8>,
    /// Dirty flag set on flash writes so `apps/dcemu` can debounce saves to disk.
    pub flash_dirty: bool,
    /// Latest 48x32 1-bit LCD bitmap written by the game.
    pub lcd: VmuLcdFrame,
}

impl Vmu {
    /// Creates a new VMU initialized with clean formatted 128 KiB flash.
    #[must_use]
    pub fn new(present: bool) -> Self {
        Self {
            present,
            flash: vec![0; VMU_FLASH_SIZE],
            flash_dirty: false,
            lcd: VmuLcdFrame::default(),
        }
    }

    /// Replaces the VMU flash image (used when loading persistent saves from disk).
    pub fn load_flash(&mut self, data: &[u8]) {
        let len = data.len().min(VMU_FLASH_SIZE);
        self.flash[..len].copy_from_slice(&data[..len]);
        if len < VMU_FLASH_SIZE {
            self.flash[len..].fill(0);
        }
        self.flash_dirty = false;
    }
}

/// One physical Dreamcast controller port (`A..D`) and its sub-peripherals.
#[derive(Clone, Debug)]
pub struct PortState {
    /// Main device connected to this port.
    pub device: PortDeviceKind,
    /// Current controller input.
    pub input: ControllerInput,
    /// Expansion slot 1 VMU.
    pub vmu: Vmu,
    /// Expansion slot 2 Puru Puru / Jump Pack presence.
    pub rumble_present: bool,
    /// Active Puru Puru motor rumble state.
    pub rumble: RumbleState,
}

impl PortState {
    /// Creates a new port state.
    #[must_use]
    pub fn new(connected: bool, vmu_present: bool, rumble_present: bool) -> Self {
        Self {
            device: if connected { PortDeviceKind::Controller } else { PortDeviceKind::None },
            input: ControllerInput::default(),
            vmu: Vmu::new(vmu_present),
            rumble_present,
            rumble: RumbleState::default(),
        }
    }
}

/// Complete Maple Bus host state across all 4 Dreamcast controller ports.
#[derive(Clone, Debug)]
pub struct MapleBus {
    /// Ports A, B, C, D.
    pub ports: [PortState; 4],
}

impl Default for MapleBus {
    fn default() -> Self {
        Self::new(true, false, true)
    }
}

impl MapleBus {
    /// Creates a new Maple Bus with Port A connected by default.
    #[must_use]
    pub fn new(port_a_vmu: bool, port_b_vmu: bool, rumble_pack: bool) -> Self {
        Self {
            ports: [
                PortState::new(true, port_a_vmu, rumble_pack),
                PortState::new(false, port_b_vmu, rumble_pack),
                PortState::new(false, false, rumble_pack),
                PortState::new(false, false, rumble_pack),
            ],
        }
    }

    /// Resets transient rumble and LCD states while preserving persistent VMU flash.
    pub fn reset(&mut self) {
        for port in &mut self.ports {
            port.rumble = RumbleState::default();
            port.vmu.lcd = VmuLcdFrame::default();
        }
    }

    /// Connects or disconnects a controller on `port`.
    pub fn set_plugged(&mut self, port: MaplePort, plugged: bool) {
        self.ports[port as usize].device =
            if plugged { PortDeviceKind::Controller } else { PortDeviceKind::None };
    }

    /// Collects active VMU LCD frames across all ports that have a VMU inserted.
    #[must_use]
    pub fn active_vmu_lcds(&self) -> Vec<(MaplePort, VmuLcdFrame)> {
        let ports = [MaplePort::A, MaplePort::B, MaplePort::C, MaplePort::D];
        ports
            .into_iter()
            .filter_map(|p| {
                let vmu = &self.ports[p as usize].vmu;
                vmu.present.then_some((p, vmu.lcd))
            })
            .collect()
    }
}

impl MapleBusInterface for MapleBus {
    fn process_dma(&mut self, _mdstar: u32, _ram: &mut [u8], irqs: &mut dyn IrqController) {
        // Milestone 1 scaffold: signal Maple DMA completion immediately.
        irqs.raise_normal(istnrm::MAPLE_DMA_DONE);
    }

    fn set_controller(&mut self, port: MaplePort, input: ControllerInput) {
        self.ports[port as usize].input = input;
    }

    fn rumble(&self, port: MaplePort) -> RumbleState {
        let p = &self.ports[port as usize];
        if p.rumble_present { p.rumble } else { RumbleState::default() }
    }

    fn vmu_lcd(&self, port: MaplePort) -> Option<&VmuLcdFrame> {
        let vmu = &self.ports[port as usize].vmu;
        vmu.present.then_some(&vmu.lcd)
    }

    fn vmu_flash(&self, port: MaplePort) -> Option<&[u8]> {
        let vmu = &self.ports[port as usize].vmu;
        vmu.present.then_some(vmu.flash.as_slice())
    }

    fn load_vmu_flash(&mut self, port: MaplePort, data: &[u8]) {
        self.ports[port as usize].vmu.load_flash(data);
    }
}

impl Stateful for MapleBus {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"MAPL", 1, |io, _v| {
            // Note: persistent 128 KiB VMU flash is intentionally NOT serialized inside
            // savestates so loading a state never overwrites player saves (Commandment 6).
            for port in &mut self.ports {
                port.input.state(io);
                port.vmu.lcd.pixels.state(io);
                port.vmu.lcd.revision.state(io);
                port.rumble.low.state(io);
                port.rumble.high.state(io);
            }
        });
    }
}
