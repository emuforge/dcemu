# Built-In HLE BIOS and IPL Replacement

`dc-bios` is `dcemu`'s MPL-2.0 replacement for the Sega Dreamcast Boot ROM and FlashROM bootstrap
layer. It contains zero bytes from any Sega BIOS or FlashROM dump.

## Direct Boot Flow

1. **FlashROM Initialization:** `init_clean_flash` populates all five non-sequential physical
   partitions (`P4`=`0x00000`, `P3`=`0x10000`, `P1`=`0x18000`, `P0`=`0x1A000`, `P2`=`0x1C000`)
   from `PowerOn` settings (Region, Broadcast, Language), writes `"KATANA_FLASH____"` headers,
   and creates a valid `0x0005` System Configuration block in Partition 2 with an inverted
   CRC-16-CCITT checksum.
2. **Disc Session Selection and `IP.BIN`:** `boot_disc` selects the GD-ROM high-density data track
   (`FAD 45150`, unscrambled) or the last single-density/MIL-CD data track (descrambled), reads 16
   sectors (32 KiB) of `IP.BIN` into Main RAM `0x8C00_8000`, and parses the 256-byte header
   including `peripherals` (detecting Windows CE titles) and `boot_filename` (`1ST_READ.BIN`,
   `0.BIN`, `0WINCEOS.BIN`, etc.).
3. **ISO 9660 Boot Binary Load:** Locates the exact boot executable in the ISO 9660 root directory
   (case-insensitive, stripping `;1`), applies Marcus Comstedt's documented slice-shuffle
   descrambling algorithm when booting from a single-density/MIL-CD session, and loads the binary
   into Main RAM at `0x8C01_0000`. Standalone SH-4 little-endian ELF32 (`e_machine = 42`) binaries
   are also supported via `load_elf`.
4. **HLE Syscall Trampolines:** `install_hle_ram_vectors` writes the indirect function pointers at
   `0x8C00_00B0..=0x8C00_00E0` pointing to SH-4 `RTS; NOP` stubs at `0x8C00_1000..=0x8C00_1050`
   and copies factory sysinfo ID to `0x8C00_0068`.

## Implemented Syscall Vectors

| Indirect Pointer | Stub Target | Selector | Functions |
|---|---|---|---|
| `0x8C00_00B0` | `0x8C00_1000` | `R7` | `SYSINFO`: `0` Init, `2` Icon (704B), `3` ID pointer (`0x8C00_0068`) |
| `0x8C00_00B4` | `0x8C00_1010` | **`R1`** | `ROMFONT`: `0` Address (`0xA010_0020`), `1` Lock, `2` Unlock |
| `0x8C00_00B8` | `0x8C00_1020` | `R7` | `FLASHROM`: `0` Info (`[start, size]`), `1` Read, `2` Write (blocks RO P0), `3` Delete |
| `0x8C00_00BC` | `0x8C00_1030` | `R6` + `R7` | `GDC` (`R6=0`): `SEND_CMD` (`PIOREAD`, `DMAREAD`, `GETTOC`/`GETTOC2`, `PLAY`/`PAUSE`/`STOP`/`SEEK`, `INIT`, `REQSTAT`, `GETSES`, `GETSCD`), `CHECK_CMD`, `MAINLOOP`, `INIT`, `CHECK_DRIVE`, `DMA_CALLBACK`, `REQ_DMA_TRANS`, `CHECK_DMA_TRANS`, `ABORT_CMD`, `RESET`, `SECTOR_MODE`, `SET_PIO_CALLBACK`; `MISC` (`R6=-1`): `MISC_INIT`, `MISC_ROUTESET` |
| `0x8C00_00C0` / `0x8C00_00E0` | `0x8C00_1040` / `0x1050` | `R7` | `MENU` / `SYSTEM_RESET` flags |

## Clean-Room Bitmap Font (`0xA010_0020`)

`dc-bios` embeds an algorithmically generated 12x24 1bpp bitmap font for ASCII (`0x20..=0x7E`) plus
fallback box glyphs at BIOS ROM offset `0x0010_0020` (`0xA010_0020`), ensuring games calling the
`ROMFONT` syscall render readable text without proprietary ROM data.

## Boundary Verification

When `Bios::record_boundary_events` is enabled (by `dcemu-dev --features firmware`), every
intercepted syscall appends a `SyscallBoundaryEvent` (`syscall`, `pc`, `pr`, `r4..r7`, `r0`) for
boundary-only comparison against an owner's own local console dump via `forge-firmware`.

## Sources

- Marcus Comstedt, *Sega Dreamcast Programming* (`mc.pp.se/dc/syscalls.html`, `flashrom.html`,
  `cdr.html`, `files/scramble.c`)
- KallistiOS (Modified BSD) `dc/syscalls.h`, `dc/flashrom.h`, `dc/cdrom.h` (facts only)
- ECMA-119 (ISO 9660) and TIS ELF32 specification (facts only)
