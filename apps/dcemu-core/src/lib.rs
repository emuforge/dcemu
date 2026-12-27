//! Sega Dreamcast emulator shared library exporting emuforge's C API (`forge-c` v0.2).
//!
//! Exports `emuforge_*` symbols via [`forge_c::export!`] with embedded Dreamcast
//! controller assets and canonical title identification.

forge_c::export!(dcemu::CORE, dcemu::ASSETS);
