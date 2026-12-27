//! `forge-state` helpers shared across `dcemu` subsystems.

use forge_state::{StateIo, Stateful};

use crate::traits::ControllerInput;

/// Saves any [`Stateful`] value into a byte vector.
#[must_use]
pub fn save_bytes<T: Stateful>(value: &mut T) -> Vec<u8> {
    let mut io = StateIo::save();
    value.state(&mut io);
    io.into_bytes()
}

/// Loads bytes into a [`Stateful`] value, returning an error string if corrupted
/// or truncated.
///
/// # Errors
/// Returns the `forge-state` failure reason when the stream is invalid.
pub fn load_bytes<T: Stateful>(value: &mut T, bytes: Vec<u8>) -> Result<(), String> {
    let mut io = StateIo::load(bytes);
    value.state(&mut io);
    if let Some(err) = io.failed() {
        return Err(err.to_owned());
    }
    Ok(())
}

impl Stateful for ControllerInput {
    fn state(&mut self, io: &mut StateIo) {
        self.buttons.state(io);
        self.l_trigger.state(io);
        self.r_trigger.state(io);
        self.stick_x.state(io);
        self.stick_y.state(io);
        self.stick2_x.state(io);
        self.stick2_y.state(io);
    }
}
