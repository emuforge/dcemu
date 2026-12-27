//! Standalone Sega Dreamcast emulator binary.
//!
//! Registers desktop metadata ([`dcemu::DESKTOP`]) and launches `forge-app`'s
//! standalone mode using [`dcemu::EMULATOR`] and [`dcemu::load_path`].
#![forbid(unsafe_code)]

#[cfg(not(target_os = "android"))]
fn main() -> std::process::ExitCode {
    forge_app::desktop::set(dcemu::DESKTOP);
    forge_app::standalone::main_with_paths(&dcemu::EMULATOR, dcemu::load_path)
}

/// Android starts the library (`android_main`), not a desktop binary.
#[cfg(target_os = "android")]
fn main() {}
