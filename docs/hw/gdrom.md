# GD-ROM Optical Drive and Disc Image Formats

`dc-gdrom` emulates the Sega Dreamcast G1 Bus GD-ROM drive (`0x005F_7000..=0x005F_709F`), its
ATA/ATAPI-4 Sega Packet Interface (SPI), GD-DMA streaming, 44.1 kHz CD-DA audio playback, and
ECMA-119 (ISO 9660) / `IP.BIN` inspection. Optical disc containers are parsed by the shared
`forge-disc` crate (`../forge/crates/forge-disc`).

## GD-ROM Dual-Density Disc Geometry

A Sega GD-ROM contains two concentric areas on a single disc, addressed by Frame Address
(`FAD = LBA + 150`, where `150` is the standard 2-second CD lead-in pregap):

| Area | Typical tracks | Address range | Purpose |
|---|---|---|---|
| Single-Density Area (Low Density, `area = 0`) | Tracks `1..=2` | `LBA 0..~6,000` (`FAD 150..`) | Standard CD-ROM warning audio and PC-readable data track (or MIL-CD multi-session discs) |
| High-Density Area (`area = 1`) | Tracks `3..=N` | Anchored at **`LBA 45,000` (`FAD 45,150`)** up to **`LBA 549,150` (`FAD 549,300`)** | ~1.0 GiB GD-ROM game data (`IP.BIN` at `FAD 45,150..45,165` + ISO 9660 + CD-DA tracks) |

## Disc formats (`forge-disc`)

`forge-disc` supports all common Dreamcast media containers directly and inside `.zip` archives
(using random-access Deflate checkpointing without unpacking the archive to disk, and routing
Android SAF grants seamlessly via `forge_disc::opened`):

| Format | Details |
|---|---|
| Redump `.cue` + `.bin` | Recognizes `REM SINGLE-DENSITY AREA` and `REM HIGH-DENSITY AREA`, anchoring Track 3+ at `LBA 45,000` (`FAD 45,150`) and supporting multi-track audio/data pregaps up to `LBA 549,150`. |
| `.gdi` | Standard Dreamcast GD-ROM descriptor sheet supporting 2048/2336/2352-byte tracks, quoted filenames, per-file byte offsets, and Single-Density / High-Density sessions. |
| `.chd` | MAME CHD v5 with `CHGD` and `CHGT` GD-ROM track metadata (anchoring Track 3 at `LBA 45,000` while reading contiguous 4-sector-padded CHD hunks without shifting across the unstored session gap), plus standard CD `CHTR`/`CHT2` CHDs. For both Audio/Data and Data/Data multi-session MIL-CD `CHT2` CHDs where `chdman createcd` omits the 11,400-sector Orange Book Session 1->2 gap, `ForgeDiscSource` inspects Session 2 `IP.BIN` + ISO 9660 PVD + root `.` self-entry to restore the exact physical FAD shift. |
| `.cdi` | Padus DiscJuggler v2.0 (`0x80000004`), v3.0 (`0x80000005`), and v3.5 (`0x80000006`) multi-session MIL-CD images with 2048, 2336 (`Mode2_2336`), 2352, and 2448-byte sectors. |
| `.iso` | Raw 2048-byte data image. |

## G1 Bus ATA/SPI Registers (`0x005F_7018..=0x005F_709C`)

| Address | Read register | Write register | Key bitfields |
|---|---|---|---|
| `0x005F_7018` | `ALT_STATUS` | `DEV_CTRL` | Read mirrors `STATUS` without clearing `ISTEXT[0]`; write bit 2 `SRST`, bit 1 `nIEN` |
| `0x005F_7080` | `DATA` (16-bit) | `DATA` (16-bit) | 16-bit FIFO for 12-byte SPI command packets and PIO data transfers |
| `0x005F_7084` | `ERROR` | `FEATURES` | Read `[7:4]` sense key, bit 2 `ABRT`; write bit 0 = `GD-DMA` enable |
| `0x005F_7088` | `INT_REASON` | `SECT_CNT` | Read bit 0 `CoD` (1=command, 0=data), bit 1 `IO` (1=to host, 0=to drive) |
| `0x005F_708C` | `SECT_NUM` | `SECT_NUM` | Read `[7:4]` disc format (`0x8` GD-ROM, `0x2` CD-XA/MIL-CD, `0x0` CD-DA), `[3:0]` drive state (`0` Busy .. `6` Standby, `8` NoDisc) |
| `0x005F_7090` | `BYTE_CNT_LO` | `BYTE_CNT_LO` | Low byte of current PIO transfer chunk size |
| `0x005F_7094` | `BYTE_CNT_HI` | `BYTE_CNT_HI` | High byte of current PIO transfer chunk size |
| `0x005F_7098` | `DEV_SELECT` | `DEV_SELECT` | ATA drive select |
| `0x005F_709C` | `STATUS` | `COMMAND` | Read acknowledges `ISTEXT[0]` (`BSY` b7, `DRDY` b6, `DRQ` b3, `CHK` b0); write `0x00` NOP, `0x08` Soft Reset, `0xA0` Packet, `0xA1` Identify, `0xEF` Set Features |

## Sega Packet Interface (SPI) Commands

| Opcode | Name | Packet layout & behavior |
|---|---|---|
| `0x00` | `TEST_UNIT` | Reports ready status / unit attention sense |
| `0x10` | `REQ_STAT` | Returns 10-byte drive status (`state`, `disc_format`, `repeat`, `subcode`, current `FAD`) |
| `0x11` / `0x12` | `REQ_MODE` / `SET_MODE` | Reads/writes drive mode table (sector format, sector size, retry count) |
| `0x13` | `REQ_ERROR` | Returns 10-byte sense key, ASC, and ASCQ |
| `0x14` | `GET_TOC` | Byte 1 bit 0 selects `area` (`0` SD, `1` HD); returns 408-byte big-endian Dreamcast TOC (99 track entries + start/end/lead-out) |
| `0x15` | `REQ_SES` | Byte 1 selects session (`0` = total sessions + lead-out; `1..N` = session start track & FAD); returns 6 bytes |
| `0x20` / `0x21` / `0x22` | `CD_PLAY` / `CD_SEEK` / `CD_SCAN` | Plays/seeks/scans CD-DA audio tracks (588 stereo 16-bit PCM frames/sector at 44.1 kHz, loop repeat count) |
| `0x30` | `CD_READ` | Byte 1 `[7:4]` `DataSelect` (`0x8` Header, `0x4` Subheader, `0x2` User Data `CDROM_READ_DATA_AREA`, `0x1` Whole 2352B raw `CDROM_READ_WHOLE_SECTOR`), `[3:1]` `ExpectedSecType`, `[0]` `FAD/MSF`; bytes `2..4` start FAD; bytes `8..10` sector count. Transfers via PIO or G1 GD-DMA |
| `0x40` | `GET_SCD` | Subcode readout: raw 100-byte, Q-subchannel 14-byte, or MCN/ISRC 24-byte |
| `0x70` / `0x71` | `CHK_SECU` / `READ_SECU` | Clean security handshake |

## Step-by-step: A sector's path from disc to Main RAM (G1 GD-DMA)

1. Software (or HLE `dc-bios` `GDC` syscall) writes `FEATURES = 0x01` (DMA enable) at
   `0x005F_7084` and `COMMAND = 0xA0` (`PACKET`) at `0x005F_709C`.
2. `dc-gdrom` sets `DRQ = 1`, `CoD = 1`, `IO = 0`. Software writes six 16-bit words (12-byte
   `CD_READ 0x30` packet with start `FAD` and sector count) to `DATA` (`0x005F_7080`).
3. Software programs HOLLY G1 DMA: `SB_GDSTAR` (Main RAM physical destination), `SB_GDLEN` (byte
   count), `SB_GDDIR = 1` (device -> RAM), `SB_GDEN = 1`, and writes `SB_GDST = 1`.
4. `dc-core` drains `HollyEvent::G1GdromDma`, pulls requested sectors from `dc-gdrom` (which
   reads raw sectors from `forge-disc` and extracts the requested `DataSelect` fields, typically
   2,048-byte Mode 1 user data), copies them into physical Main RAM, 64/32-bit VRAM, or AICA
   Wave RAM, and invalidates any overlapping SH-4 decoded/JIT code pages.
5. `dc-holly` updates `SB_GDSTARD`/`SB_GDLEND`, clears `SB_GDST`, and latches
   `ISTNRM::GDROM_DMA_DONE` (bit 14), while `dc-gdrom` asserts `ISTEXT[0]` (`GDROM`) until
   software reads `STATUS` (`0x005F_709C`).

## Speed Modes and Savestates

- `DiscSpeed::Console` models 12x CAV sector transfer and seek latencies against the 200 MHz SH-4
  clock; `DiscSpeed::Fast` completes reads immediately for rapid loading.
- Savestates serialize all ATA/SPI state, PIO/DMA cursors, sense/mode tables, and CD-DA playback
  position into section `GDRM` (version 1) via `forge-state` without saving open host file
  handles.

## Sources

| Fact | Source |
|---|---|
| ATA/ATAPI-4 task file registers (`DATA`, `ERROR`/`FEATURES`, `INT_REASON`, `STATUS`/`COMMAND`, `ALT_STATUS`/`DEV_CTRL`) and packet protocol | ANSI NCITS 317-1998 (ATA/ATAPI-4) |
| Dreamcast G1 register offsets (`0x005F_7018`, `0x005F_7080..0x005F_709C`), SPI opcodes (`0x10..0x71`), 408-byte TOC, `FAD 45,150` High-Density anchor | Marcus Comstedt (`mc.pp.se/dc/gdrom.html`, `cdr.html`); KallistiOS `dc/g1ata.h`, `dc/cdrom.h` (facts only); `dreamcast.wiki` |
| ISO 9660 directory/PVD structure and CD-ROM 2352-byte sector sync/header/Mode 1/Mode 2 layouts | ECMA-119 (ISO 9660) and ECMA-130 |
| CHD v5 `CHGD`/`CHGT` and CDI v2/v3/v3.5 container formats | Public container format specifications implemented in `forge-disc` |

## What is verified vs. what is still a guess

- **Verified:**
  - Redump `.cue`/`.bin`, `.gdi`, `.chd` (`CHGD`/`CHGT`), `.cdi` (v2/v3/v3.5), `.iso`, and
    random-access `.zip` disc containers, 408-byte `GET_TOC`, `REQ_SES`, `CD_READ` PIO & GD-DMA,
    ISO 9660 file lookup, and CD-DA 44.1 kHz playback into AICA `EXTS` are verified by `dc-gdrom`
    and `forge-disc` unit tests and live disc boots across Katana, MIL-CD, and Windows CE discs.
- **Estimates and unmodeled details:**
  - **12x CAV seek curve (`DiscSpeed::Console`):** Uses an approximate linear seek + rotational
    latency estimate rather than a physical radial track-seek curve measured on a Sega GD-ROM
    mechanism.
  - **Raw subchannel R-W data (`GET_SCD`):** Q-subchannel position/track/index/FAD fields are
    synthesized cleanly from the active TOC; arbitrary raw R-W CD+G subchannel data is not
    modeled.
  - **Hardware copy-protection sector wobble (`0x70`/`0x71`):** Handled cleanly as ready without
    modeling physical GD-ROM security ring geometry.
