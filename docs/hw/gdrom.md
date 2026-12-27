# GD-ROM Optical Drive and Disc Image Formats

`dc-gdrom` emulates the Sega Dreamcast G1 Bus GD-ROM drive (`0x005F_7000..=0x005F_709F`), its
ATA/ATAPI-4 Sega Packet Interface (SPI), GD-DMA streaming, 44.1 kHz CD-DA audio playback, and
ECMA-119 (ISO 9660) / `IP.BIN` inspection. Optical disc containers are parsed by `forge-disc`.

## Disc formats (`forge-disc`)

`forge-disc` supports all common Dreamcast media containers directly and inside `.zip` archives
(using random-access Deflate checkpointing without unpacking the archive to disk):

| Format | Notes |
|---|---|
| Redump `.cue` + `.bin` | Recognizes `REM SINGLE-DENSITY AREA` and `REM HIGH-DENSITY AREA`, anchoring Track 3+ at `LBA 45,000` (`FAD 45,150`) and supporting multi-track audio/data pregaps (e.g., 6-track and 20-track GD-ROM layouts up to `LBA 549,150` / `FAD 549,300`). |
| `.gdi` | Standard Dreamcast GD-ROM descriptor sheet supporting 2048/2336/2352-byte tracks, quoted filenames, per-file byte offsets, and Single-Density / High-Density sessions. |
| `.chd` | MAME CHD v5 with `CHGD` and `CHGT` GD-ROM track metadata (anchoring Track 3 at `LBA 45,000` while reading contiguous 4-sector-padded CHD hunks without shifting across the unstored session gap), plus standard CD `CHTR`/`CHT2` CHDs. |
| `.cdi` | Padus DiscJuggler v2.0 (`0x80000004`), v3.0 (`0x80000005`), and v3.5 (`0x80000006`) multi-session MIL-CD images with 2048, 2336 (`Mode2_2336`), 2352, and 2448-byte sectors. |
| `.iso` | Raw 2048-byte data image. |

## G1 Bus ATA/SPI Registers (`0x005F_7018..=0x005F_709C`)

- `0x005F_7018`: Read `ALT_STATUS` (does not clear `ISTEXT[0]`); write `DEV_CTRL` (`SRST`, `nIEN`).
- `0x005F_7080`: 16-bit `DATA` FIFO for 12-byte SPI command packets and PIO transfers.
- `0x005F_7084`: Read `ERROR` (`[7:4]` sense key, `ABRT`); write `FEATURES` (`bit 0` = GD-DMA).
- `0x005F_7088`: Read `INT_REASON` (`CoD`, `IO`); write `SECT_CNT`.
- `0x005F_708C`: Read `SECT_NUM` (`[7:4]` disc format nibble: `0x8` GD-ROM, `0x2` CD-XA/MIL-CD, `0x0` CD-DA; `[3:0]` drive state `0..=9`).
- `0x005F_7090` / `0x005F_7094`: `BYTE_CNT_LO` / `BYTE_CNT_HI`.
- `0x005F_7098`: `DEV_SELECT`.
- `0x005F_709C`: Read `STATUS` (acknowledges `ISTEXT[0]`); write `COMMAND` (`0x00` NOP, `0x08` Soft Reset, `0xA0` Packet, `0xA1` Identify Packet, `0xEF` Set Features).

## Sega Packet Interface (SPI) Commands

Implemented 12-byte packet commands:

- `0x00` `TEST_UNIT`, `0x10` `REQ_STAT`, `0x11` `REQ_MODE`, `0x12` `SET_MODE`, `0x13` `REQ_ERROR`
- `0x14` `GET_TOC`: 408-byte big-endian Dreamcast TOC (99 tracks + start/end/lead-out) for both Single-Density (`area = 0`) and High-Density (`area = 1`).
- `0x15` `REQ_SES`: 6-byte session summary (total sessions / lead-out or per-session start track and FAD).
- `0x20` `CD_PLAY`, `0x21` `CD_SEEK`, `0x22` `CD_SCAN`: CD-DA audio playback (588 stereo 16-bit PCM frames per sector at 44.1 kHz, loop repeat, seek/pause/stop).
- `0x30` `CD_READ`: PIO and GD-DMA sector transfers supporting FAD/MSF addressing, `ExpectedSecType` (CD-DA, Mode 1, Mode 2 Form 1/2), and `DataSelect` bitmask (`Sync`, `Header`, `Subheader`, `UserData`).
- `0x40` `GET_SCD`: Subcode reporting (raw 100-byte, Q-subchannel 14-byte, MCN/ISRC 24-byte).
- `0x70` `CHK_SECU` / `0x71` `READ_SECU`: Clean security command handling.

## Speed Modes and Savestates

- `DiscSpeed::Console` models 12x CAV sector transfer and seek latencies against the 200 MHz SH-4 clock; `DiscSpeed::Fast` completes reads immediately for rapid loading.
- Savestates serialize all ATA/SPI, PIO/DMA cursor, sense, mode-table, and CD-DA playback state into section `GDRM` version 1 via `forge-state` without saving open disc file handles.
