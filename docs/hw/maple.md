# Maple Bus and Peripherals

The Dreamcast Maple Bus is a high-speed serial peripheral bus controlled by HOLLY's Maple DMA
engine (`0x005F_6C04` `SB_MDSTAR`, `SB_MDEN`, `SB_MDST`), implemented in `crates/dc-maple`.

## DMA Descriptor Chain and Packet Framing

When Maple DMA starts, `MapleBus::process_dma` walks little-endian transfer descriptors in Main
RAM starting at `SB_MDSTAR`:

1. **Descriptor Control Word:** bit 31 = `EndOfList`, bits `17:16` = Port (`0..3` for A..D), bits
   `10:8` = Pattern (`0` Normal, `2` Light Gun, `3` Reset, `4` Gun Return, `7` NOP), bits `7:0` =
   `Length` (additional 32-bit payload words after the packet header).
2. **Receive Address Word:** 32-byte-aligned Main RAM address where the peripheral's response
   packet is written (or `0xFFFF_FFFF` when no device responds).
3. **Transmit Packet Header:** `[31:24]` data words, `[23:16]` sender (`port << 6`), `[15:8]`
   recipient (`(port << 6) | 0x20` for main device, `0x01..0x10` for sub-slots 1..5), `[7:0]`
   command code (`0x01` `DEVINFO`, `0x02` `ALLINFO`, `0x03` `RESET`, `0x04` `SHUTDOWN`, `0x09`
   `GETCOND`, `0x0A` `GETMINFO`, `0x0B` `BREAD`, `0x0C` `BWRITE`, `0x0D` `BSYNC`, `0x0E` `SETCOND`).

On completion of the `EndOfList` descriptor, HOLLY raises `ISTNRM::MAPLE_DMA_DONE` (bit 12).

## Implemented Peripherals

- **Main Port Devices (Ports A through D):** Standard Dreamcast Controller (active-low digital
  buttons, L/R analog triggers `0..255`, analog stick X/Y `0..255`), plus Arcade Stick, Twin Stick,
  Steering Wheel, Light Gun, Keyboard, and Mouse descriptors and `GETCOND` payloads. When replying,
  the main device sets bits `4:0` of its `SenderAddr` to report populated expansion sub-slots.
- **Visual Memory Unit (Sub-Slot 1, `0x01`):**
  - Exposes Clock (`0x08`), LCD (`0x04`), and Memory Card (`0x02`) functions with `function_data`
    ordered MSB-to-LSB of big-endian function bits.
  - Auto-formats clean 128 KiB flash images with a valid Dreamcast VMS filesystem (Root block 255
    with `0x55` signature, FAT block 254, Directory chain blocks `253..241`, and 200 user blocks)
    so games can save immediately.
  - Persistent 128 KiB VMU flash is stored outside `forge-state` savestates (`MAPL` section) so
    loading a savestate never overwrites player saves (Commandment 6).
  - Handles 4-phase 128-byte `BWRITE` + `BSYNC` commits, 512-byte `BREAD`, and 192-byte 48x32
    monochrome LCD `BWRITE` updates exposed to `dc-vmu-overlay`.
- **Puru Puru / Jump Pack (Sub-Slot 2, `0x02`):** Decodes `SETCOND` vibration packets (motor
  control, intensity `0..7`, frequency `0x00..0x3B`, duration/continuous flag) into normalized
  `[low, high]` rumble intensities with automatic per-frame decay.

## Sources

- Marcus Comstedt, *Sega Dreamcast Programming* (`mc.pp.se/dc/maplebus.html`, `mc.pp.se/dc/vms/`)
- KallistiOS (Modified BSD) `dc/maple.h`, `dc/maple/controller.h`, `dc/maple/vmu.h`,
  `dc/maple/purupuru.h` (facts only)
