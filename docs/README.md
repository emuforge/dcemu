# dcemu

`dcemu` is a from-scratch, MPL-2.0 Sega Dreamcast emulator written in Rust as part of
[emuforge](https://emuforge.org).

## Documentation index

- **Using and building:** [Using dcemu](using.md), [Status](status.md), [Features](features.md),
  [Development](development.md), [Releasing](releasing.md), [Releases](releases.md).
- **Design:** [Architecture](architecture.md), [Performance](performance.md),
  [Savestates](savestates.md), [How it was made](how-it-was-made.md).
- **Hardware and formats:** [The hardware](hw/README.md), covering the
  [Hitachi SH-4 CPU](hw/sh4.md), [HOLLY ASIC and FlashROM](hw/holly.md),
  [PowerVR2 CLX2](hw/pvr2.md), [Yamaha AICA and ARM7DI](hw/aica.md),
  [Maple Bus and Peripherals](hw/maple.md), [GD-ROM Drive and Formats](hw/gdrom.md), and the
  [Built-In HLE BIOS](hw/bios.md).

## License and attribution

`dcemu` is licensed under the Mozilla Public License 2.0 ([COPYING](../COPYING)). See
[Attribution](../ATTRIBUTION.md) for all public hardware manuals, standards, caveats, and reused
`forge` crates.
