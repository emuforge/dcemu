# Built-In HLE BIOS and IPL Replacement

`dc-bios` is `dcemu`'s MPL-2.0 replacement for the Sega Dreamcast Boot ROM (`2 MiB`) and
FlashROM bootstrap layer. It contains zero bytes from any Sega Boot ROM or FlashROM dump.

## Direct Boot Flow

1. **FlashROM Initialization (`init_clean_flash` & `seed_playlog_entry`):** Populates all five
   non-sequential physical partitions (`P4 = 0x00000`, `P3 = 0x10000`, `P1 = 0x18000`,
   `P0 = 0x1A000`, `P2 = 0x1C000`) from `PowerOn` settings (`Region`, `Broadcast`, `Language`;
   `Region::Auto` and `Broadcast::Auto` resolve from the mounted disc's `IP.BIN` area symbols,
   and `CableType::Auto` selects `Composite` (`PDTRA[9:8] = 0b11`) for PAL or non-VGA discs and
   `Vga` (`0b00`) otherwise, avoiding real-hardware USA bugs where `RGB SCART` skips display mode
   setup), writes `"KATANA_FLASH____"` headers, keeps Partition 0 bytes `0x1A05E..0x1A060` erased
   (`0xFF, 0xFF`), writes a valid Partition 2 block `0x0005` (`SYSCONFIG` with a valid RTC
   timestamp `1_543_276_800` at bytes `2..6`, `language` at byte `7`, `audio` at byte `8`,
   `autostart` at byte `9`, and inverted CRC-16-CCITT at bytes `62..64`), and seeds a valid
   Partition 3 PlayLog entry (logical blocks `24..27` with product serial and inverted CRC-16)
   on HLE disc boot so Katana games validating Partition 3 records proceed cleanly.
2. **Disc Session Selection and `IP.BIN` (`0x8C00_8000`):** `boot_disc` selects the GD-ROM
   High-Density data track (`FAD 45,150`, unscrambled) or the last Single-Density / MIL-CD data
   track (descrambled), reads 16 sectors (32 KiB) of `IP.BIN` into Main RAM `0x8C00_8000`, and
   parses the 256-byte header:
   - `0x00..0x10`: Hardware ID (`"SEGA SEGAKATANA "`)
   - `0x30..0x38`: Area symbols (`J`, `U`, `E`)
   - `0x38..0x40`: Peripherals bitmask (bit 0 = Windows CE `0WINCEOS.BIN` flag)
   - `0x40..0x50`: Product number & version
   - `0x60..0x70`: Boot filename (`1ST_READ.BIN`, `0.BIN`, `0WINCEOS.BIN`, etc.)
   - `0x80..0x100`: Game title
3. **ISO 9660 Boot Binary Load (`0x8C01_0000`):**
   - Locates the boot executable in the ISO 9660 root directory (case-insensitive, stripping `;1`),
     preferring ECMA-119 big-endian extent and length fields (`+6..+10`, `+14..+18`) with
     little-endian fallback when zero so Datel discs with little-endian PC decoy files load their
     real SH-4 executable.
   - For Single-Density / MIL-CD sessions, applies Marcus Comstedt's documented slice-shuffle
     descrambling algorithm (shuffling `2 MiB`, `256 KiB`, `32 KiB`, and `2 KiB` slices via the
     `seed = (seed * 2109 + 9273) & 0xFFFF` LCG) before writing to `0x8C01_0000`.
   - For Windows CE (`0WINCEOS.BIN`), strips the prepended 2,048-byte loader header into
     `0x8C01_0000`, stages that 2,048-byte header at `0x8CE0_1000` (`*(0x8CE0_1010) = sec_count`),
     initializes HOLLY `SB_GDSTARD` (`0x005F_74F4`) to the post-DMA end address verified by `IP.BIN`
     Bootstrap 2 (`0x8C00_DAD4`), and boots via `IP.BIN` Bootstrap 1 (`0x8C00_B800`) with
     `SP = 0x8C00_8000` and `VBR = 0x8C00_0000` placed below `IP.BIN` so Bootstrap 1 stack frames
     never overwrite Bootstrap 2.
   - Non-WinCE discs with a custom `IP.BIN` Bootstrap 1 (deviating from the standard Sega/KOS
     trampoline to `0x8C00_D820`, detected by `has_custom_ip_bootstrap`) also enter at
     `0x8C00_B800` with `SP = 0x8C00_8000` / `VBR = 0x8C00_0000` without clearing
     `0x8C00_F400..0x8C00_FFFF`. (Note: unlicensed titles whose custom decryptors derive their
     XOR key from proprietary retail Boot ROM bytes cannot decrypt under clean-room HLE BIOS.)
   - Standalone little-endian SH-4 ELF32 (`e_machine = 42`) and raw `.bin` executables are
     supported directly via `load_elf` / `load_binary`.
4. **HLE Syscall Trampolines and Post-IPL Hardware Defaults (`install_hle_ram_vectors` & `Machine::reset`):**
   - For direct non-WinCE boot, sets initial `SP = 0x8C00_F400` and `VBR = 0x8C00_F400` (matching
     Dreamcast `IP.BIN` Bootstrap 2 so exception handlers never overwrite the low-RAM vector
     pointers), clears `0x8C00_F400..0x8C00_FFFF`, and initializes the boot status word at
     `0x8C00_0048` to `0` (early Windows CE `IP.BIN` Bootstrap 1 aborts to `Menu(1)` if
     `0x8C00_0048` is `6`, `7`, or `9`).
   - Initializes post-IPL hardware defaults assumed by direct-booted titles: SH-4 `TMU0`
     free-running `Pphi / 64` countdown (`TSTR = 0x01`, `TCR0 = 0x0002`, non-WinCE),
     `DMAOR = 0x8201` (`DDT=1, PR=10, DME=1`), `PCTRA = 0x000A_0000` (non-zero BSC Port A config
     for WinCE `ddi.dll`), AICA `0x2C00` `VREG` bits `[9:8]`, and PowerVR2 post-IPL 640x480
     `RGB0888` scanout at `VRAM 0x0020_0000` (`FB_R_SOF1/2 = 0x0020_0000`, `FB_R_CTRL = 0x000D`,
     `FB_R_SIZE = (1 << 20) | (479 << 10) | 639`) for FB-direct titles.
   - Keeps HLE BIOS ROM `0x0000_0000..0x0000_0400` and `0x0000_1000..0x0010_0000` zeroed (so
     NULL-struct pointer reads safely return `NULL` without creating `dlmalloc` self-loops) while
     filling `0x0000_0400..0x0000_1000` with clean-room SH-4 `NOP` opcodes (`0x0009` LE,
     `0x0009_0009` per `u32`, bit 0 == 1).
   - Writes the indirect function pointers at `0x8C00_00B0..=0x8C00_00E0` targeting SH-4
     `RTS; NOP` trap stubs at `0x8C00_1000..=0x8C00_1050` (with `GDROM_MISC` at `0x8C00_10F0`).
   - Copies factory sysinfo bytes and the `SYSCONFIG` cache (`0x8C00_0068..0x8C00_0080`,
     including `language` at `0x8C00_007D`) into Main RAM.

## Implemented HLE Syscall Vectors

When SH-4 execution reaches a stub PC (`0x8C00_1000..=0x8C00_1050`), `dc-core` dispatches to
`dc-bios` before executing `RTS; NOP`. When `MMUCR.AT == 1` (Windows CE or Katana MMU), `dc-bios`
translates guest `P0`/`P3` pointer arguments through `forge-sh4`'s UTLB (`translate_va`),
raising a clean SH-4 TLB miss exception so the guest OS can fault in the target page and retry
the syscall transparently.

| Indirect pointer | Stub PC | Selector | Functions implemented |
|---|---|---|---|
| `0x8C00_00B0` | `0x8C00_1000` | `R7` | `SYSINFO`: `0` `Init` (copies FlashROM P0 + P2 `SYSCONFIG` to `0x8C00_0068..0x8C00_0080`), `2` `Icon` (704-byte VMU icon), `3` `Id` (returns `0x8C00_0068`) |
| `0x8C00_00B4` | `0x8C00_1010` | **`R1`** | `ROMFONT`: `0` `Address` (returns `0xA010_0020`), `1` `Lock` (returns `0`), `2` `Unlock` |
| `0x8C00_00B8` | `0x8C00_1020` | `R7` | `FLASHROM`: `0` `Info` (writes `[start, size]` for partition `R4`), `1` `Read` (returns `0` on success), `2` `Write` (refuses RO P0), `3` `Delete` |
| `0x8C00_00BC` | `0x8C00_10F0` | `R6` + `R7` | `GDC` (`R6 = 0`): `0` `SEND_CMD`, `1` `CHECK_CMD`, `2` `MAINLOOP` (executes queued `PIOREAD`/`DMAREAD` transfers and dispatches pending PIO callbacks), `3` `INIT`, `4` `CHECK_DRIVE` (`drive_state = 1` Pause, `disc_type = 0x80` GD-ROM / `0x20` CD-ROM XA / `0x00` CD-DA), `5` `G1_DMA_END` (acknowledges `ISTNRM.GDROM_DMA_DONE` and invokes `r4(r5)` when non-null), `6` `REQ_DMA_TRANS` (raises `GDROM_DMA_DONE`), `7` `CHECK_DMA_TRANS` (writes ready stream bytes to `*r5`), `8` `ABORT_CMD`, `9` `RESET`, `10` `SECTOR_MODE`, `11` `SET_PIO_CALLBACK`, `12` `REQ_PIO_TRANS`, `13` `CHECK_PIO_TRANS`; `MISC` (`R6 = -1`): `0` `MISC_INIT`, `1` `MISC_ROUTESET` |
| `0x8C00_00C0` / `0x8C00_00E0` | `0x8C00_1040` / `0x1050` | `R4` / `R7` | `MENU` / `SYSTEM_RESET`: `r4 = 0` requests reboot, `r4 = 1` or `-1` (`0xFFFF_FFFF`) requests menu exit (including in-game A+B+X+Y+Start soft reset), and `r4 = 2` (`syBtCheckBoot`) copies the mounted disc's 256-byte `IP.BIN` header to `0x8C00_8100` for multi-disc verification |

### Supported `GDC` commands (`R6 = 0`, `R7 = 0` `SEND_CMD`)

| Command ID | Name | Behavior |
|---|---|---|
| `16` (`0x10`) | `PIOREAD` | Queued as `BUSY` (`1`) in `SEND_CMD` without touching guest RAM; sector copy executes on `MAINLOOP` (`r7 = 2`, UTLB-resumable across MMU faults) so titles writing post-enqueue sector sentinels work cleanly |
| `17` (`0x11`) | `DMAREAD` | Queued as `BUSY` (`1`) in `SEND_CMD` and executed on `MAINLOOP` (`r7 = 2`) into Main RAM, VRAM, or AICA RAM (with immediate JIT SMC invalidation via `Bus::needs_jit_invalidation`) |
| `18` / `19` (`0x12` / `0x13`) | `GETTOC` / `GETTOC2` | Reads 408-byte big-endian TOC for Single-Density (`0`) or High-Density (`1`) |
| `20` / `21` / `22` / `23` / `27` / `33` | `PLAY` / `PLAY2` / `PAUSE` / `RELEASE` / `SEEK` / `STOP` | CD-DA audio playback control forwarded to `dc-gdrom` |
| `24` (`0x18`) | `INIT` | Initializes GDC drive state |
| `28` (`0x1C`) | `READ` | Opens streaming DMA read (`params = [fad, count]`, status `3`) drained via `CHECK_DMA_TRANS` / `REQ_DMA_TRANS` |
| `34` (`0x22`) | `GETSCD` | Reads subcode / Q-subchannel packet |
| `35` (`0x23`) | `GETSES` | 3-parameter session query (`[session, out_count_or_track, out_fad]`) |
| `36` (`0x24`) | `REQSTAT` | Writes 4 individual `u32` status words to `params[0..4]` |
| `37` / `39` (`0x25` / `0x27`) | `PIOREAD_STREAM` / `PIOREAD_STREAM_EX` | Opens streaming PIO transfer served by `CHECK_PIO_TRANS` (`r7 = 13`) / `REQ_PIO_TRANS` (`r7 = 12`) and `SET_PIO_CALLBACK` (`r7 = 11`) |
| `38` (`0x26`) | `DMAREAD_STREAM` | Opens streaming DMA transfer (used by Windows CE) served by `CHECK_DMA_TRANS` (`r7 = 7`) / `REQ_DMA_TRANS` (`r7 = 6`, raising `ISTNRM::GDROM_DMA_DONE`) |
| `40` (`0x28`) | `GET_VERS` | Writes GDC firmware version string |

## Built-In SIL OFL-1.1 ROMFONT (`0xA010_0020`, `dc-bios/src/font.rs`)

The Dreamcast Boot ROM places a `519,984`-byte (`0x7EF30`) 1bpp monochrome bitmap font at ROM
offset `0x0010_0020` (`0xA010_0020` in P2), returned by `ROMFONT(R1 = 0)`. To ensure both Western
and Japanese titles render crisp text with zero Sega bytes, `tools/gen_romfont.py` reproducibly
rasterizes **Google Noto Sans CJK JP Regular** (SIL Open Font License 1.1; full license text in
[Attribution](../../ATTRIBUTION.md)) into `crates/dc-bios/src/romfont_ofl.lzss` (`313,129` bytes),
decoded lazily on first access by a pure-Rust `#![forbid(unsafe_code)]` LZSS decoder:

| Offset from `0x0010_0020` | Physical ROM range | Count x Bytes | Content |
|---|---|---|---|
| `0x00000` | `0x0010_0020..0x0010_0DA0` | `96 x 36 B` (12x24) | ASCII (`0x20..=0x7E`; Yen at index 95) |
| `0x00D80` | `0x0010_0DA0..0x0010_1B20` | `96 x 36 B` (12x24) | ISO-8859-1 Latin-1 Supplement (`0xA0..=0xFF`) |
| `0x01B00` | `0x0010_1B20..0x0010_28A0` | `96 x 36 B` (12x24) | Half-width Katakana (`JIS X 0201`) |
| `0x02880` | `0x0010_28A0..0x0010_E1B0` | `658 x 72 B` (24x24) | JIS X 0208 Non-Kanji (Ku `1..=7`) |
| `0x0E190` | `0x0010_E1B0..0x0014_2FB0` | `3,008 x 72 B` (24x24) | JIS X 0208 Level 1 Kanji (Ku `16..=47`) |
| `0x42F90` | `0x0014_2FB0..0x0017_E920` | `3,390 x 72 B` (24x24) | JIS X 0208 Level 2 Kanji (Ku `48..=84`, Ten `6`) |
| `0x7E900` | `0x0017_E920..0x0017_EF50` | `22 x 72 B` (24x24) | Clean-room Dreamcast controller & VMU button icons |

## Developer Boundary Watch (`forge-firmware`)

Core crates have zero `firmware` feature and never load proprietary ROMs. Only the opt-in
developer CLI build (`cargo run -p dcemu-dev --features firmware`) enables boundary-only
observation against an owner's own local Boot ROM dump:

- `Bios::record_boundary_events` appends a `SyscallBoundaryEvent` (`syscall`, `pc`, `pr`,
  `r4..r7`, `r0`) at each intercepted HLE call so register inputs/outputs can be compared at the
  public boundary without disassembling or copying Boot ROM code.

## Savestates

`Bios` serializes active `GDC` request queues, streaming cursors, queued `PIOREAD`/`DMAREAD`
commands, callback addresses, sector mode, and boot metadata under section tag `BIOS` (version 4,
backward-compatible with versions 1 through 3) in `forge-state`. The immutable `ROMFONT` bitmap
is never duplicated into savestate files.

## Sources

| Fact | Source |
|---|---|
| Syscall indirect pointer table (`0x8C00_00B0..0x8C00_00E0`), `R1`/`R6`/`R7` register conventions, `GDC`/`FLASHROM`/`SYSINFO`/`ROMFONT`/`MISC` commands, and MIL-CD descrambling | Marcus Comstedt (`mc.pp.se/dc/syscalls.html`, `flashrom.html`, `cdr.html`, `files/scramble.c`); KallistiOS `dc/syscalls.h`, `dc/flashrom.h`, `dc/cdrom.h` (facts only) |
| `ROMFONT` `0x0010_0020` table offsets and JIS X 0208 Ku/Ten region sizes | Marcus Comstedt (`mc.pp.se/dc/syscalls.html`); KallistiOS `dc/biosfont.h` (facts only) |
| `ROMFONT` glyph shapes | Google *Noto Sans CJK JP Regular* (SIL OFL-1.1), generated by `tools/gen_romfont.py` |
| ISO 9660 directory parsing and ELF32 loader | ECMA-119 and TIS ELF32 specification |

## What is verified vs. what is still a guess

- **Verified:**
  - 25 `dc-bios` unit tests verify FlashROM Partition 0/2 `SYSCONFIG` offsets, Partition 3
    PlayLog seeding, timestamp, and `0x8C00_0078..80` cache, CRC-16-CCITT, MIL-CD descrambling,
    `IP.BIN` parsing and custom Bootstrap 1 detection, ECMA-119 big-endian directory records,
    narrowed `0x0000_0400..0x0000_1000` SH-4 NOP ROM fill, ELF32 loading, `Menu(r4 = 2)`
    multi-disc IP header copy, deferred `GDC` `PIOREAD`/`DMAREAD` execution on `EXEC_SERVER`,
    streaming syscalls (`READ 0x1C`, `DMAREAD_STREAM`, `PIOREAD_STREAM`, `PIOREAD_STREAM_EX`,
    `GETSES`, `REQSTAT`, `CHECK_DMA_TRANS`, `CHECK_PIO_TRANS`), savestate v2..v4 compatibility,
    and the full 519,984-byte SIL OFL-1.1 `ROMFONT` decoder (all 96 ASCII, 96 Latin-1, 96
    half-width Katakana, 6,847+ JIS X 0208 glyphs, and 22 icons).
  - Boundary-only `forge-firmware` comparison (`dcemu-dev --features firmware compare`) against
    the developer's own Dreamcast BIOS v1.01d across GD-ROM and MIL-CD titles verified zero
    visible register/RAM diffs and zero post-call divergence for `SYSINFO_INIT` (`00B00000`),
    `SYSINFO_ID` (`00B00003`), `FLASHROM_READ` (`00B80001`, returning `r0 = 0`), `GDC_INIT_SYSTEM`
    (`00BC0300`), and `GDC_GET_DRV_STAT` (`00BC0400`, reporting `drive_state = 1` Pause and
    `disc_type = 0x80` for GD-ROM / `0x20` for CD-ROM XA MIL-CD).
- **Estimates and unmodeled details:**
  - **Interactive BIOS main menu / VMU manager / CD player:** Direct boot goes straight from
    `IP.BIN` to the disc executable; booting into an interactive Boot ROM dashboard without a
    disc is not implemented.
  - **Undocumented internal Boot ROM entry points:** Software jumping directly into private
    internal addresses inside `0xA000_0000..0xA01F_FFFF` (outside the documented
    `0x8C00_00B0..=0x8C00_00E0` indirect vectors and `0xA010_0020` `ROMFONT`) is not emulated.
  - **`SYSINFO` `Icon` (704 B):** Returns a clean-room monochrome icon stub rather than Sega's
    proprietary Boot ROM icon graphic.
