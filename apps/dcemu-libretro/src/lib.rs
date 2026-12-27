//! Sega Dreamcast dual-export core library: `forge-libretro` (`retro_*`) and
//! `forge-c` (`emuforge_*`).
//!
//! `forge-libretro` natively supports live (`Pace::Own`) cores via a bounded
//! stereo `SoundFeed` ring buffer and per-frame `retro_run` drainage.

forge_libretro::export!(dcemu::CORE);
forge_c::export!(dcemu::CORE, dcemu::ASSETS);
