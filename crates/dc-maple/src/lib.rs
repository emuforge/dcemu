//! Sega Dreamcast Maple Bus host controller, DMA descriptor chain processor,
//! and peripherals:
//! - Standard Dreamcast Controller (plus Arcade Stick, Twin Stick, Steering Wheel,
//!   Light Gun, Keyboard, Mouse) across 4 ports (`A..D`)
//! - Visual Memory Unit (VMU) on sub-slot 1: 128 KiB FAT-formatted persistent flash
//!   (excluded from savestates per Commandment 6) + 48x32 monochrome LCD + Clock
//! - Puru Puru / Jump Pack vibration motor on sub-slot 2
#![forbid(unsafe_code)]

pub mod controller;
pub mod proto;
pub mod purupuru;
pub mod vmu;

pub use controller::{KeyboardInput, LightGunInput, MouseInput, PortDeviceKind, mouse_buttons};
pub use purupuru::PuruPuru;
pub use vmu::{Vmu, format_vmu_flash, is_vmu_formatted};

use dc_bus::irq::{IrqController, istnrm};
use dc_bus::map::MAIN_RAM_SIZE;
use dc_bus::traits::{ControllerInput, MapleBusInterface, MaplePort, RumbleState, VmuLcdFrame};
use forge_state::{StateIo, Stateful};

/// One physical Dreamcast controller port (`A..D`) and its sub-peripherals.
#[derive(Clone, Debug)]
pub struct PortState {
    /// Main device connected to this port.
    pub device: PortDeviceKind,
    /// Current controller input.
    pub input: ControllerInput,
    /// Optional light gun state (when `device == PortDeviceKind::LightGun`).
    pub lightgun: LightGunInput,
    /// Optional keyboard input (when `device == PortDeviceKind::Keyboard`).
    pub keyboard: KeyboardInput,
    /// Optional mouse input (when `device == PortDeviceKind::Mouse`).
    pub mouse: MouseInput,
    /// Expansion slot 1 (`0x01`): Visual Memory Unit (VMU).
    pub vmu: Vmu,
    /// Expansion slot 2 (`0x02`): Puru Puru / Jump Pack rumble motor.
    pub purupuru: PuruPuru,
    /// Back-compat alias flag reflecting whether Puru Puru is inserted.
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
            lightgun: LightGunInput::default(),
            keyboard: KeyboardInput::default(),
            mouse: MouseInput::default(),
            vmu: Vmu::new(vmu_present),
            purupuru: PuruPuru::new(rumble_present),
            rumble_present,
            rumble: RumbleState::default(),
        }
    }

    /// Returns the 5-bit sub-peripheral presence mask reported in `SenderAddr`
    /// when this port's main controller replies to Maple queries.
    #[must_use]
    pub const fn sub_slot_mask(&self) -> u8 {
        let mut mask = 0u8;
        if self.vmu.present {
            mask |= 0x01;
        }
        if self.purupuru.present {
            mask |= 0x02;
        }
        mask
    }
}

/// Complete Maple Bus host state across all 4 Dreamcast controller ports.
#[derive(Clone, Debug)]
pub struct MapleBus {
    /// Ports A, B, C, D.
    pub ports: [PortState; 4],
    /// Port index (`0..=3`) armed for a PowerVR2 `SPG_TRIGGER_POS` light gun latch
    /// during the most recent Maple DMA (pattern 2 descriptor).
    pending_gun_latch: Option<u8>,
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
            pending_gun_latch: None,
        }
    }

    /// Resets transient rumble and LCD states while preserving persistent VMU flash.
    pub fn reset(&mut self) {
        for port in &mut self.ports {
            port.purupuru.reset();
            port.rumble = RumbleState::default();
            port.vmu.lcd = VmuLcdFrame::default();
        }
    }

    /// Advances Puru Puru motor decay timers by one video frame.
    pub fn tick_frame(&mut self) {
        for port in &mut self.ports {
            port.purupuru.tick_frame();
            port.rumble = port.purupuru.rumble;
        }
    }

    /// Connects or disconnects a controller on `port` without overriding an
    /// explicit specialized peripheral (`LightGun`, `Keyboard`, `Mouse`) when plugging in.
    pub fn set_plugged(&mut self, port: MaplePort, plugged: bool) {
        let slot = &mut self.ports[port as usize];
        if plugged {
            if slot.device == PortDeviceKind::None {
                slot.device = PortDeviceKind::Controller;
            }
        } else {
            slot.device = PortDeviceKind::None;
        }
    }

    /// Sets the specific main peripheral device kind on `port`.
    pub fn set_device_kind(&mut self, port: MaplePort, kind: PortDeviceKind) {
        self.ports[port as usize].device = kind;
    }

    /// Returns the main peripheral device kind currently attached to `port`.
    #[must_use]
    pub const fn device_kind(&self, port: MaplePort) -> PortDeviceKind {
        self.ports[port as usize].device
    }

    /// Updates Dreamcast Light Gun aim and trigger/reload state on `port`.
    pub fn set_lightgun(&mut self, port: MaplePort, lightgun: LightGunInput) {
        self.ports[port as usize].lightgun = lightgun;
    }

    /// Updates Dreamcast Keyboard state on `port`.
    pub fn set_keyboard(&mut self, port: MaplePort, keyboard: KeyboardInput) {
        self.ports[port as usize].keyboard = keyboard;
    }

    /// Updates Dreamcast Mouse buttons and accumulates relative motion deltas on `port`.
    pub fn push_mouse_input(&mut self, port: MaplePort, buttons: u8, dx: i16, dy: i16, dz: i16) {
        let m = &mut self.ports[port as usize].mouse;
        m.buttons = buttons;
        m.dx = m.dx.saturating_add(dx).clamp(-511, 511);
        m.dy = m.dy.saturating_add(dy).clamp(-511, 511);
        m.dz = m.dz.saturating_add(dz).clamp(-511, 511);
    }

    /// Consumes a pending Maple Light Gun (pattern 2) port index to latch into
    /// PowerVR2 `SPG_TRIGGER_POS`.
    pub fn take_gun_latch(&mut self) -> Option<usize> {
        self.pending_gun_latch.take().map(usize::from)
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

    fn dispatch_packet(
        &mut self,
        port_idx: usize,
        recipient: u8,
        cmd: u8,
        params: &[u32],
        reply: &mut Vec<u32>,
    ) -> Option<(u8, u8)> {
        let port = self.ports.get_mut(port_idx)?;
        if port.device == PortDeviceKind::None {
            return None;
        }
        let port_bits = (port_idx as u8) << 6;
        if (recipient & 0x20) != 0 {
            // Addressed to the main peripheral on this port.
            let resp_cmd = controller::handle_main_command(
                port.device,
                &port.input,
                &port.lightgun,
                &port.keyboard,
                &mut port.mouse,
                cmd,
                params,
                reply,
            )?;
            let sender = port_bits | 0x20 | port.sub_slot_mask();
            Some((sender, resp_cmd))
        } else if (recipient & 0x01) != 0 && port.vmu.present {
            // Sub-slot 1: VMU.
            let resp_cmd = port.vmu.handle_command(cmd, params, reply);
            Some((port_bits | 0x01, resp_cmd))
        } else if (recipient & 0x02) != 0 && port.purupuru.present {
            // Sub-slot 2: Puru Puru Jump Pack.
            let resp_cmd = port.purupuru.handle_command(cmd, params, reply);
            port.rumble = port.purupuru.rumble;
            Some((port_bits | 0x02, resp_cmd))
        } else {
            None
        }
    }
}

#[inline]
fn read_ram_u32(ram: &[u8], off: usize) -> u32 {
    if off + 4 <= ram.len() {
        u32::from_le_bytes([ram[off], ram[off + 1], ram[off + 2], ram[off + 3]])
    } else {
        0
    }
}

#[inline]
fn write_ram_u32(ram: &mut [u8], off: usize, val: u32) {
    if off + 4 <= ram.len() {
        ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }
}

impl MapleBusInterface for MapleBus {
    fn process_dma(&mut self, mdstar: u32, ram: &mut [u8], irqs: &mut dyn IrqController) {
        const MAX_DESCRIPTORS: usize = 256;
        let ram_mask = if ram.len().is_power_of_two() && !ram.is_empty() {
            ram.len() - 1
        } else {
            MAIN_RAM_SIZE - 1
        };
        let mut cursor = (mdstar as usize) & ram_mask;
        let mut params = Vec::with_capacity(132);
        let mut reply = Vec::with_capacity(132);

        for _ in 0..MAX_DESCRIPTORS {
            let desc = read_ram_u32(ram, cursor);
            let end_of_list = (desc & 0x8000_0000) != 0;
            let port_idx = ((desc >> 16) & 0x03) as usize;
            let pattern = (desc >> 8) & 0x07;
            let extra_words = (desc & 0xFF) as usize;

            match pattern {
                0 => {
                    // Normal transmit + receive descriptor.
                    let recv_addr = (read_ram_u32(ram, (cursor + 4) & ram_mask) as usize)
                        & 0x1FFF_FFE0
                        & ram_mask;
                    let header = read_ram_u32(ram, (cursor + 8) & ram_mask);
                    let data_words = ((header >> 24) & 0xFF) as usize;
                    let host_sender = ((header >> 16) & 0xFF) as u8;
                    let recipient = ((header >> 8) & 0xFF) as u8;
                    let cmd = (header & 0xFF) as u8;

                    params.clear();
                    let payload_count = data_words.min(extra_words);
                    for i in 0..payload_count {
                        params.push(read_ram_u32(ram, (cursor + 12 + i * 4) & ram_mask));
                    }

                    reply.clear();
                    match self.dispatch_packet(port_idx, recipient, cmd, &params, &mut reply) {
                        Some((dev_sender, resp_cmd)) => {
                            let resp_len = reply.len().min(255) as u32;
                            let resp_header = (resp_len << 24)
                                | (u32::from(dev_sender) << 16)
                                | (u32::from(host_sender) << 8)
                                | u32::from(resp_cmd);
                            write_ram_u32(ram, recv_addr, resp_header);
                            for (i, &w) in reply.iter().take(255).enumerate() {
                                write_ram_u32(ram, (recv_addr + 4 + i * 4) & ram_mask, w);
                            }
                        }
                        None => {
                            // Timeout / no device present: 0xFFFF_FFFF in first word of recv buffer.
                            write_ram_u32(ram, recv_addr, 0xFFFF_FFFF);
                        }
                    }
                    cursor = (cursor + (extra_words + 3) * 4) & ram_mask;
                }
                2 => {
                    // Light Gun mode enable descriptor: arm SPG_TRIGGER_POS latch for `port_idx`.
                    if self
                        .ports
                        .get(port_idx)
                        .is_some_and(|p| p.device == PortDeviceKind::LightGun)
                    {
                        self.pending_gun_latch = Some(port_idx as u8);
                    }
                    cursor = (cursor + 4) & ram_mask;
                }
                7 | 3 | 4 => {
                    // NOP / Reset / Light Gun return single-word descriptor.
                    cursor = (cursor + 4) & ram_mask;
                }
                _ => {
                    cursor = (cursor + 4) & ram_mask;
                }
            }

            if end_of_list {
                break;
            }
        }

        irqs.raise_normal(istnrm::MAPLE_DMA_DONE);
    }

    fn set_controller(&mut self, port: MaplePort, input: ControllerInput) {
        self.ports[port as usize].input = input;
    }

    fn rumble(&self, port: MaplePort) -> RumbleState {
        let p = &self.ports[port as usize];
        if p.purupuru.present { p.rumble } else { RumbleState::default() }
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
        io.section(*b"MAPL", 2, |io, v| {
            // Note: persistent 128 KiB VMU flash is intentionally NOT serialized inside
            // savestates so loading a state never overwrites player saves (Commandment 6).
            for port in &mut self.ports {
                port.input.state(io);
                port.vmu.lcd.pixels.state(io);
                port.vmu.lcd.revision.state(io);
                port.rumble.low.state(io);
                port.rumble.high.state(io);
            }
            if v >= 2 {
                self.pending_gun_latch.state(io);
                for port in &mut self.ports {
                    port.purupuru.last_param.state(io);
                    port.purupuru.rumble.low.state(io);
                    port.purupuru.rumble.high.state(io);
                    port.purupuru.remaining_ticks.state(io);
                    port.vmu.state_write_buffer(io);
                    port.mouse.buttons.state(io);
                    port.mouse.dx.state(io);
                    port.mouse.dy.state(io);
                    port.mouse.dz.state(io);
                    let mut gx = port.lightgun.x.to_bits();
                    let mut gy = port.lightgun.y.to_bits();
                    gx.state(io);
                    gy.state(io);
                    if io.loading() {
                        port.lightgun.x = f32::from_bits(gx);
                        port.lightgun.y = f32::from_bits(gy);
                    }
                    port.lightgun.on_screen.state(io);
                    port.lightgun.trigger.state(io);
                    port.lightgun.reload.state(io);
                    port.keyboard.modifiers.state(io);
                    port.keyboard.leds.state(io);
                    port.keyboard.keys.state(io);
                }
            } else if io.loading() {
                self.pending_gun_latch = None;
                for port in &mut self.ports {
                    port.purupuru.last_param = 0;
                    port.purupuru.rumble = port.rumble;
                    port.purupuru.remaining_ticks = 0;
                    port.vmu.reset_write_buffer();
                    port.mouse = MouseInput::default();
                    port.lightgun = LightGunInput::default();
                    port.keyboard = KeyboardInput::default();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_bus::traits::controller_buttons;
    use proto::{cmd, func};

    #[derive(Default)]
    struct MockIrq(u32);
    impl IrqController for MockIrq {
        fn raise_normal(&mut self, bits: u32) {
            self.0 |= bits;
        }
        fn set_external(&mut self, _bits: u32, _asserted: bool) {}
        fn raise_error(&mut self, _bits: u32) {}
        fn sh4_irl(&self) -> u8 {
            15
        }
    }

    fn write_u32(ram: &mut [u8], off: usize, v: u32) {
        ram[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn read_u32(ram: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([ram[off], ram[off + 1], ram[off + 2], ram[off + 3]])
    }

    #[test]
    fn maple_dma_devinfo_and_controller_getcond() {
        let mut bus = MapleBus::new(true, false, true);
        bus.set_controller(
            MaplePort::A,
            ControllerInput {
                buttons: controller_buttons::A | controller_buttons::START,
                l_trigger: 0x80,
                r_trigger: 0xFF,
                stick_x: 0x20,
                stick_y: 0xE0,
                ..ControllerInput::default()
            },
        );
        let mut ram = vec![0u8; 4096];
        let mut irq = MockIrq::default();

        // Descriptor 0: DEVINFO to Port A main (0x20), recv at 0x0400
        write_u32(&mut ram, 0x000, 0x0000_0000); // port 0, pattern 0, len 0
        write_u32(&mut ram, 0x004, 0x0400);
        write_u32(&mut ram, 0x008, (0x20 << 8) | u32::from(cmd::DEVINFO));

        // Descriptor 1 (last): GETCOND(CONTROLLER) to Port A main (0x20), recv at 0x0600
        write_u32(&mut ram, 0x00C, 0x8000_0001); // end_of_list, port 0, len 1
        write_u32(&mut ram, 0x010, 0x0600);
        write_u32(&mut ram, 0x014, (1 << 24) | (0x20 << 8) | u32::from(cmd::GETCOND));
        write_u32(&mut ram, 0x018, func::CONTROLLER);

        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(irq.0, istnrm::MAPLE_DMA_DONE);

        // Verify DEVINFO response: 28 words, sender = 0x23 (main + slot1 VMU + slot2 PuruPuru)
        let hdr0 = read_u32(&ram, 0x400);
        assert_eq!(hdr0 & 0xFF, u32::from(cmd::DEVINFO_RESP));
        assert_eq!((hdr0 >> 16) & 0xFF, 0x23);
        assert_eq!(hdr0 >> 24, 28);
        assert_eq!(read_u32(&ram, 0x404), func::CONTROLLER);

        // Verify VMU sub-slot 1 DEVINFO wire bytes (BE function_data for Clock, LCD, Memcard).
        let vmu_info = vmu::Vmu::device_info();
        let mut vmu_words = Vec::new();
        vmu_info.write_words(&mut vmu_words);
        assert_eq!(vmu_words.len(), 28);
        assert_eq!(vmu_words[0].to_le_bytes(), [0x00, 0x00, 0x00, 0x0E]); // Clock|LCD|Memcard BE
        assert_eq!(vmu_words[1].to_le_bytes(), [0x7E, 0x7E, 0x00, 0x00]); // Clock BE
        assert_eq!(vmu_words[2].to_le_bytes(), [0x00, 0x05, 0x10, 0x00]); // LCD 192B BE
        assert_eq!(vmu_words[3].to_le_bytes(), [0x00, 0x0F, 0x41, 0x00]); // Memcard 512B/4W/1R BE

        // Verify GETCOND response: active-low A + START cleared
        let hdr1 = read_u32(&ram, 0x600);
        assert_eq!(hdr1 & 0xFF, u32::from(cmd::DATA_TRANSFER));
        assert_eq!(hdr1 >> 24, 3);
        assert_eq!(read_u32(&ram, 0x604), func::CONTROLLER);
        let w1 = read_u32(&ram, 0x608);
        let btns = (w1 & 0xFFFF) as u16;
        assert_eq!(btns, !(controller_buttons::A | controller_buttons::START));
        assert_eq!((w1 >> 16) & 0xFF, 0xFF); // R trigger
        assert_eq!((w1 >> 24) & 0xFF, 0x80); // L trigger
        let w2 = read_u32(&ram, 0x60C);
        assert_eq!(w2 & 0xFF, 0x20); // Stick X
        assert_eq!((w2 >> 8) & 0xFF, 0xE0); // Stick Y
    }

    #[test]
    fn vmu_fat_format_block_rw_lcd_and_purupuru() {
        let mut bus = MapleBus::new(true, false, true);
        let flash = bus.vmu_flash(MaplePort::A).expect("VMU present");
        assert!(is_vmu_formatted(flash));

        let mut ram = vec![0u8; 8192];
        let mut irq = MockIrq::default();

        // 1. Write 4 phases (128B each) to VMU block 5 via Maple DMA BWRITE + BSYNC
        let blk_be = u32::from(5u16.to_be()) << 16;
        for phase in 0u32..4 {
            let pt_word = blk_be | (phase << 8);
            write_u32(&mut ram, 0x000, 0x8000_0000 | 34); // 2 + 32 payload words
            write_u32(&mut ram, 0x004, 0x1000);
            write_u32(&mut ram, 0x008, (34 << 24) | (0x01 << 8) | u32::from(cmd::BWRITE));
            write_u32(&mut ram, 0x00C, func::MEMCARD);
            write_u32(&mut ram, 0x010, pt_word);
            for w in 0..32u32 {
                write_u32(&mut ram, 0x014 + (w as usize) * 4, 0xA500_0000 | (phase << 8) | w);
            }
            bus.process_dma(0x000, &mut ram, &mut irq);
            assert_eq!(read_u32(&ram, 0x1000) & 0xFF, u32::from(cmd::ACK));
        }

        // 2. Read block 5 back via BREAD
        write_u32(&mut ram, 0x000, 0x8000_0002);
        write_u32(&mut ram, 0x004, 0x1000);
        write_u32(&mut ram, 0x008, (2 << 24) | (0x01 << 8) | u32::from(cmd::BREAD));
        write_u32(&mut ram, 0x00C, func::MEMCARD);
        write_u32(&mut ram, 0x010, blk_be);
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(read_u32(&ram, 0x1000) & 0xFF, u32::from(cmd::DATA_TRANSFER));
        assert_eq!(read_u32(&ram, 0x100C), 0xA500_0000);
        assert_eq!(read_u32(&ram, 0x100C + 32 * 4), 0xA500_0100);

        // 3. Write 48x32 VMU LCD bitmap via BWRITE(LCD)
        write_u32(&mut ram, 0x000, 0x8000_0000 | 50);
        write_u32(&mut ram, 0x004, 0x1000);
        write_u32(&mut ram, 0x008, (50 << 24) | (0x01 << 8) | u32::from(cmd::BWRITE));
        write_u32(&mut ram, 0x00C, func::LCD);
        write_u32(&mut ram, 0x010, 0);
        write_u32(&mut ram, 0x014, 0xDEAD_BEEF);
        bus.process_dma(0x000, &mut ram, &mut irq);
        let lcd = bus.vmu_lcd(MaplePort::A).expect("VMU LCD");
        assert_eq!(lcd.revision, 1);
        assert_eq!(&lcd.pixels[0..4], &0xDEAD_BEEFu32.to_le_bytes());

        // 4. Trigger Puru Puru rumble on Port A slot 2 (0x02)
        write_u32(&mut ram, 0x000, 0x8000_0002);
        write_u32(&mut ram, 0x004, 0x1000);
        write_u32(&mut ram, 0x008, (2 << 24) | (0x02 << 8) | u32::from(cmd::SETCOND));
        write_u32(&mut ram, 0x00C, func::PURUPURU);
        write_u32(&mut ram, 0x010, 0x10_18_70_10); // intensity=7, freq=0x18, duration=0x10
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert!(bus.rumble(MaplePort::A).low > 0.5);
        assert!(bus.rumble(MaplePort::A).high > 0.5);
    }

    #[test]
    fn vmu_lcd_getminfo_returns_standard_descriptor() {
        let mut bus = MapleBus::new(true, false, false);
        let mut ram = vec![0u8; 4096];
        let mut irq = MockIrq::default();

        // Query GETMINFO(func::LCD) on Port A sub-slot 1 (recipient 0x01).
        write_u32(&mut ram, 0x000, 0x8000_0001); // end_of_list, port 0, 1 extra word
        write_u32(&mut ram, 0x004, 0x0400);
        write_u32(&mut ram, 0x008, (1 << 24) | (0x01 << 8) | u32::from(cmd::GETMINFO));
        write_u32(&mut ram, 0x00C, func::LCD);
        bus.process_dma(0x000, &mut ram, &mut irq);

        let hdr = read_u32(&ram, 0x0400);
        assert_eq!(hdr & 0xFF, u32::from(cmd::DATA_TRANSFER));
        assert_eq!(hdr >> 24, 2);
        assert_eq!(read_u32(&ram, 0x0404), func::LCD);
        assert_eq!(read_u32(&ram, 0x0408), 0x0210_1F2F);
    }

    #[test]
    fn disconnected_port_returns_timeout_and_keyboard_mouse_work() {
        let mut bus = MapleBus::new(false, false, false);
        let mut ram = vec![0u8; 4096];
        let mut irq = MockIrq::default();

        // Port B is disconnected -> response buffer gets 0xFFFF_FFFF
        write_u32(&mut ram, 0x000, 0x8001_0000); // end_of_list, port 1 (B)
        write_u32(&mut ram, 0x004, 0x0400);
        write_u32(&mut ram, 0x008, (0x60 << 8) | u32::from(cmd::DEVINFO));
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(read_u32(&ram, 0x400), 0xFFFF_FFFF);

        // Attach Keyboard on Port B and query GETCOND
        bus.set_device_kind(MaplePort::B, PortDeviceKind::Keyboard);
        bus.ports[1].keyboard.keys[0] = 0x04; // 'A' HID scancode
        write_u32(&mut ram, 0x000, 0x8001_0001); // end_of_list, port 1, len 1
        write_u32(&mut ram, 0x004, 0x0400);
        write_u32(&mut ram, 0x008, (1 << 24) | (0x60 << 8) | u32::from(cmd::GETCOND));
        write_u32(&mut ram, 0x00C, func::KEYBOARD);
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(read_u32(&ram, 0x400) & 0xFF, u32::from(cmd::DATA_TRANSFER));
        assert_eq!(read_u32(&ram, 0x404), func::KEYBOARD);
        assert_eq!((read_u32(&ram, 0x408) >> 16) & 0xFF, 0x04);
    }

    #[test]
    fn lightgun_pattern2_latch_trigger_and_mouse_delta_accumulation() {
        let mut bus = MapleBus::new(false, false, false);
        let mut ram = vec![0u8; 4096];
        let mut irq = MockIrq::default();

        // Configure Port A as LightGun and aim on-screen with trigger pulled.
        bus.set_device_kind(MaplePort::A, PortDeviceKind::LightGun);
        bus.set_lightgun(
            MaplePort::A,
            LightGunInput { x: 0.25, y: 0.75, on_screen: true, trigger: true, reload: false },
        );

        // Descriptor 0: Pattern 2 (Light Gun arm) on Port A
        // Descriptor 1: GETCOND(CONTROLLER) on Port A (end_of_list)
        write_u32(&mut ram, 0x000, 0x0000_0200); // port 0, pattern 2
        write_u32(&mut ram, 0x004, 0x8000_0001); // end_of_list, port 0, pattern 0, len 1
        write_u32(&mut ram, 0x008, 0x0400);
        write_u32(&mut ram, 0x00C, (1 << 24) | (0x20 << 8) | u32::from(cmd::GETCOND));
        write_u32(&mut ram, 0x010, func::CONTROLLER);
        bus.process_dma(0x000, &mut ram, &mut irq);

        assert_eq!(bus.take_gun_latch(), Some(0));
        assert_eq!(bus.take_gun_latch(), None);
        assert_eq!(read_u32(&ram, 0x400) & 0xFF, u32::from(cmd::DATA_TRANSFER));
        // Active-low buttons: A (bit 2) must be 0 (pressed).
        let buttons_lo = read_u32(&ram, 0x408) & 0xFFFF;
        assert_eq!(buttons_lo & u32::from(controller_buttons::A), 0);

        // Off-screen reload also pulls trigger (button A) for reload shots.
        bus.set_lightgun(
            MaplePort::A,
            LightGunInput { x: 0.5, y: 0.5, on_screen: false, trigger: false, reload: true },
        );
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(bus.take_gun_latch(), Some(0));
        let buttons_reload = read_u32(&ram, 0x408) & 0xFFFF;
        assert_eq!(buttons_reload & u32::from(controller_buttons::A), 0);

        // Configure Port B as Mouse and accumulate two motion deltas before poll.
        bus.set_device_kind(MaplePort::B, PortDeviceKind::Mouse);
        bus.push_mouse_input(MaplePort::B, mouse_buttons::LEFT, 10, -5, 0);
        bus.push_mouse_input(MaplePort::B, mouse_buttons::LEFT, 7, -3, 1);
        write_u32(&mut ram, 0x000, 0x8001_0001); // end_of_list, port 1, len 1
        write_u32(&mut ram, 0x004, 0x0500);
        write_u32(&mut ram, 0x008, (1 << 24) | (0x60 << 8) | u32::from(cmd::GETCOND));
        write_u32(&mut ram, 0x00C, func::MOUSE);
        bus.process_dma(0x000, &mut ram, &mut irq);

        assert_eq!(read_u32(&ram, 0x500) & 0xFF, u32::from(cmd::DATA_TRANSFER));
        assert_eq!(read_u32(&ram, 0x504), func::MOUSE);
        // Active-low mouse buttons: LEFT (bit 2) is 0, RIGHT (bit 1) is 1.
        let mbtns = read_u32(&ram, 0x508);
        assert_eq!(mbtns & u32::from(mouse_buttons::LEFT), 0);
        assert_ne!(mbtns & u32::from(mouse_buttons::RIGHT), 0);
        // Axes biased by 0x200: dx = +17 -> 0x211, dy = -8 -> 0x1F8, dz = +1 -> 0x201.
        let xy = read_u32(&ram, 0x50C);
        assert_eq!(xy & 0xFFFF, 0x200 + 17);
        assert_eq!((xy >> 16) & 0xFFFF, 0x200 - 8);
        assert_eq!(read_u32(&ram, 0x510) & 0xFFFF, 0x201);
        // Subsequent poll sees deltas reset to 0 (0x200).
        bus.process_dma(0x000, &mut ram, &mut irq);
        assert_eq!(read_u32(&ram, 0x50C), (0x200 << 16) | 0x200);
    }

    #[test]
    fn savestate_preserves_purupuru_rumble_ticks_and_gun_latch() {
        let mut bus = MapleBus::new(true, false, true);
        bus.ports[0].purupuru.last_param = 0x1020_3040;
        bus.ports[0].purupuru.rumble = RumbleState { low: 0.75, high: 0.25 };
        bus.ports[0].rumble = bus.ports[0].purupuru.rumble;
        bus.ports[0].purupuru.remaining_ticks = 3;
        bus.pending_gun_latch = Some(0);

        let saved = dc_bus::state::save_bytes(&mut bus);
        let mut restored = MapleBus::new(true, false, true);
        dc_bus::state::load_bytes(&mut restored, saved).expect("load maple state");

        assert_eq!(restored.take_gun_latch(), Some(0));
        assert_eq!(restored.ports[0].purupuru.last_param, 0x1020_3040);
        // After 1 tick_frame(), rumble must still be active (not overwritten to 0).
        restored.tick_frame();
        assert_eq!(restored.rumble(MaplePort::A), RumbleState { low: 0.75, high: 0.25 });
        assert_eq!(restored.ports[0].purupuru.remaining_ticks, 2);
    }
}
