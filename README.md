<p align="center">
  <img src="assets/logo/dcemu-text.svg" alt="dcemu" width="420">
</p>

A Sega Dreamcast emulator in Rust, part of [emuforge](https://emuforge.org).

> **Work in progress:** `dcemu` is under active development and is **not considered stable yet**.
> Features, performance, savestate formats, and compatibility are still changing rapidly.

`dcemu` is written from scratch in Rust under MPL-2.0 (`COPYING`) with its own built-in HLE BIOS
(`dc-bios`), shared `forge-sh4` / `forge-sh4-jit` SH-4 CPU and `forge-arm7tdmi` ARM7DI sound CPU
crates, PowerVR2 CLX2 Vulkan 1.1 OIT and 1x software reference renderers, Yamaha AICA audio, Maple
Bus peripherals (controllers, 128 KiB VMU flash + 48x32 LCD, Puru Puru rumble), and GD-ROM drive
emulation.

[docs/status.md](docs/status.md) says what is implemented today and what is still in progress.

- **Documentation:** <https://emuforge.org/emulators/dcemu/docs/>
- **What games do on it:** <https://emuforge.org/emulators/dcemu/compatibility/>
- **To help,** with an agent or without, start from the
  [harness](https://github.com/emuforge/harness).

`dcemu` rests on public hardware documentation and external tests, which
[ATTRIBUTION.md](ATTRIBUTION.md) credits in full. You need your own games. None are here, and
please do not ask for any.

MPL-2.0 (`COPYING`).
