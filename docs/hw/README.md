# The hardware

This section documents the Sega Dreamcast hardware subsystems, memory maps, clocks, and formats
implemented by `dcemu`.

## Subsystems

Dedicated per-subsystem pages (`hw/sh4.md`, `hw/holly.md`, `hw/pvr2.md`, `hw/pvr2-vk.md`,
`hw/aica.md`, `hw/maple.md`, `hw/gdrom.md`, `hw/bios.md`) are added as each subsystem moves from
Milestone 1 contracts into full implementation.

## Approved public sources

- Hitachi / Renesas *SH-4 CPU Core Architecture* and *SH7750 Series Hardware Manual*
- ARM Limited *ARM7DI Data Sheet* and *ARM Architecture Reference Manual*
- Marcus Comstedt, *Sega Dreamcast Programming* (`mc.pp.se/dc`)
- KallistiOS (Modified BSD) public hardware register notes (facts only)
- ANSI NCITS 317-1998 (ATA/ATAPI-4) and ECMA-119 / ECMA-130
- Public Tile-Based Deferred Rendering (TBDR) patents
