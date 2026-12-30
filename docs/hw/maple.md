# Maple Bus and Peripherals

The Dreamcast Maple Bus is a 2 Mbps serial peripheral bus controlled by HOLLY's Maple DMA engine
(`0x005F_6C04..=0x005F_6CE8`), supporting four main controller ports (`A..D`) and up to five
expansion sub-slots per port. Implemented in `crates/dc-maple`.

## DMA Descriptor Chain and Packet Framing

When software writes `1` to `SB_MDST` (`0x005F_6C18`) with `SB_MDEN` (`0x005F_6C14`) enabled,
`MapleBus::process_dma` walks little-endian transfer descriptors in Main RAM starting at
`SB_MDSTAR` (`0x005F_6C04`):

### Transfer descriptor layout (2 words + transmit packet)

| Word | Bits | Meaning |
|---|---|---|
| Word 0 (Control) | `[31]` | `EndOfList` (`1` = last descriptor in DMA chain) |
| Word 0 (Control) | `[17:16]` | Port number (`0` = A, `1` = B, `2` = C, `3` = D) |
| Word 0 (Control) | `[10:8]` | Transfer pattern (`0` Normal, `2` Light Gun, `3` Reset, `4` Gun Return, `7` NOP) |
| Word 0 (Control) | `[7:0]` | `Length` (number of additional 32-bit payload words after transmit header) |
| Word 1 (Receive) | `[31:0]` | 32-byte-aligned Main RAM address where the peripheral response is written (`0xFFFF_FFFF` if no device responds) |
| Word 2 (TX Header) | `[31:24]` | Payload word count (`0..=255`) |
| Word 2 (TX Header) | `[23:16]` | Sender address (`port << 6`, host = bits `[5:0] == 0`) |
| Word 2 (TX Header) | `[15:8]` | Recipient address (`(port << 6) | 0x20` for main device; `0x01`, `0x02`, `0x04`, `0x08`, `0x10` for sub-slots `1..5`) |
| Word 2 (TX Header) | `[7:0]` | Command code |

### Maple command codes

| Code | Name | Direction | Purpose |
|---|---|---|---|
| `0x01` | `DEVINFO` | Host -> Dev | Request 112-byte device descriptor (`function_code`, `function_data[3]`, region, name, license, standby/max power) |
| `0x02` | `ALLINFO` | Host -> Dev | Request extended 192-byte device descriptor |
| `0x03` | `RESET` | Host -> Dev | Reset peripheral |
| `0x04` | `SHUTDOWN` | Host -> Dev | Shut down peripheral |
| `0x05` | `DEVINFO_RESP` | Dev -> Host | Standard device info response |
| `0x07` | `CMD_OK` | Dev -> Host | Command acknowledged (no payload) |
| `0x08` | `DATA_TRANSFER` | Dev -> Host | Payload response to `GETCOND`, `GETMINFO`, `BREAD` |
| `0x09` | `GETCOND` | Host -> Dev | Read live input state (controller buttons/sticks/triggers, keyboard, mouse, light gun) |
| `0x0A` | `GETMINFO` | Host -> Dev | Read VMU partition geometry (total blocks, partition, root/FAT/dir/icon blocks) |
| `0x0B` | `BREAD` | Host -> Dev | Read 512-byte VMU flash block |
| `0x0C` | `BWRITE` | Host -> Dev | Write 128-byte phase (`0..3`) of a VMU flash block, or 192-byte 48x32 monochrome LCD bitmap |
| `0x0D` | `BSYNC` | Host -> Dev | Commit 4-phase VMU block write and verify completion |
| `0x0E` | `SETCOND` | Host -> Dev | Set output state (Puru Puru vibration packet or VMU clock/buzzer) |

### Function code bitmasks (big-endian on wire)

| Bitmask (BE) | Function |
|---|---|
| `0x0000_0001` | Controller (`Controller`, Arcade Stick, Twin Stick, Steering Wheel) |
| `0x0000_0002` | Memory Card (VMU 128 KiB Flash) |
| `0x0000_0004` | LCD Screen (VMU 48x32 monochrome) |
| `0x0000_0008` | Clock / Buzzer (VMU) |
| `0x0000_0010` | Microphone |
| `0x0000_0040` | Keyboard |
| `0x0000_0080` | Light Gun |
| `0x0000_0100` | Puru Puru / Jump Pack (Vibration) |
| `0x0000_0200` | Mouse |

## Step-by-step: One Maple DMA poll cycle

1. Game builds a descriptor list in Main RAM querying Port A main controller (`0x20`, `GETCOND`),
   Port A sub-slot 1 VMU (`0x01`, `DEVINFO` or `BREAD`), and Port A sub-slot 2 Puru Puru (`0x02`,
   `SETCOND`), marking the final descriptor with bit 31 (`EndOfList`).
2. Game writes the list's physical address to `SB_MDSTAR` (`0x005F_6C04`), sets `SB_MDEN = 1`,
   and triggers `SB_MDST = 1`.
3. `dc-core` drains `HollyEvent::MapleDmaStart` and invokes `MapleBus::process_dma`.
4. For each descriptor, `dc-maple` decodes `(port, recipient, cmd, payload)`. When replying from
   a main device (`0x20`), the response's `SenderAddr` sets bits `[4:0]` to advertise every
   populated expansion sub-slot (e.g. `0x23` when both VMU sub-slot 1 and Puru Puru sub-slot 2
   are present). Unpopulated addresses receive `0xFFFF_FFFF` at the receive buffer address.
5. `dc-core` keeps `SB_MDST = 1` busy and defers `SB_MDST = 0` + `ISTNRM::MAPLE_DMA_DONE`
   (bit 12) by `100,000` SH-4 cycles (~0.5 ms at 2 Mbps serial bus speed, scheduled via
   `Bus::next_event_cycle` and persisted in `DCEM` savestate v5) so Shinobi's `mdStartMapleDma`
   always finishes its post-`SB_MDST` epilogue before the completion ISR fires and games polling
   Maple cannot trigger tight DMA storms.

## Implemented Peripherals

- **Main Port Devices (Ports A through D):** Standard Dreamcast Controller (active-low digital
  buttons, L/R analog triggers `0..=255`, analog thumbstick X/Y `0..=255`), plus Arcade Stick,
  Twin Stick, Steering Wheel, Light Gun, Keyboard, and Mouse descriptors and `GETCOND` payloads.
- **Visual Memory Unit (Sub-Slot 1, `0x01`):**
  - Exposes Clock (`0x08`), LCD (`0x04`), and Memory Card (`0x02`) functions. Per Maple wire
    order, `function_data[0..3]` is ordered from highest set function bit to lowest (Clock, LCD,
    MemCard) in big-endian word layout so game Maple drivers parse capacity and block counts
    accurately.
  - Auto-formats clean 128 KiB flash images with a valid Dreamcast VMS filesystem:
    - Root block `255` (`0x55` signature in bytes `0..16`, FAT block `254`, Dir block `253`,
      size `13` blocks, user blocks `200`).
    - FAT block `254` (`0xFFFA` for system/FAT, `0xFFFC` unused, directory chain `253 -> 241`).
    - Directory blocks `253..=241` and 200 user save blocks (`0..=199`).
  - Handles `GETMINFO` for LCD (`0x04`) returning the standard `0x0210_1F2F` 48x32 monochrome
    descriptor (48-dot width, 32-dot height, 1-bit pixel depth, 192-byte frame), 4-phase 128-byte
    `BWRITE` + `BSYNC` commits, 512-byte `BREAD`, and 192-byte 48x32 monochrome LCD `BWRITE`
    updates exposed to `dc-vmu-overlay`.
  - Persistent 128 KiB VMU flash is stored outside `forge-state` savestates (`MAPL` section) so
    loading a savestate never overwrites player saves (Commandment 6).
- **Puru Puru / Jump Pack (Sub-Slot 2, `0x02`):** Decodes `SETCOND` vibration packets (motor
  control, intensity `0..=7`, frequency `0x00..=0x3B`, duration/continuous flag) into normalized
  `[low, high]` rumble intensities with automatic per-frame decay.

## Savestates

`MapleBus` serializes transient device configuration, LCD framebuffers, active rumble state,
light gun latch, and in-progress `BWRITE` phase buffers under section tag `MAPL` (version 2,
backward-compatible with version 1) in `forge-state`, explicitly excluding the 128 KiB
persistent VMU flash images.

## Sources

| Fact | Source |
|---|---|
| Maple DMA registers, descriptor words, packet headers, command codes (`0x01..0x0E`), function bitmasks, and `DEVINFO` big-endian `function_data` ordering | Marcus Comstedt (`mc.pp.se/dc/maplebus.html`); KallistiOS `dc/maple.h` (facts only) |
| Controller `GETCOND` payload, VMS filesystem geometry (root/FAT/dir/200 user blocks), 4-phase `BWRITE`/`BSYNC`, 48x32 LCD format, and Puru Puru `SETCOND` vibration fields | Marcus Comstedt (`mc.pp.se/dc/vms/`); KallistiOS `dc/maple/controller.h`, `vmu.h`, `purupuru.h`, `keyboard.h`, `mouse.h` (facts only) |

## What is verified vs. what is still a guess

- **Verified:**
  - Descriptor walking, `DEVINFO` big-endian `function_data` ordering, standard controller
    digital/analog polling, VMS filesystem auto-format + 4-phase `BWRITE`/`BSYNC`/`BREAD` save
    persistence, 48x32 LCD updates (`dc-vmu-overlay`), and Puru Puru rumble decoding are verified
    by 3 `dc-maple` unit tests and live games saving/loading to Port A VMU.
- **Estimates and unmodeled details:**
  - **VBlank-triggered Maple DMA (`SB_MDTSEL = 1`) and `SB_MDAPRO` bounds faults:** Software-
    triggered Maple DMA (`SB_MDTSEL = 0`) is wired; automatic hardware-scheduled VBlank Maple DMA
    and `SB_MDAPRO` out-of-range fault interrupts remain simplified.
  - **Light gun / Keyboard / Mouse host input wiring:** Protocol descriptors and `GETCOND`
    responses are implemented in `dc-maple`, while desktop mouse / mobile touch light gun aiming
    and host keyboard/mouse passthrough into `apps/dcemu` are tracked on the roadmap.
  - **Maple serial timing:** Software-triggered Maple DMA defers `SB_MDST` clear and
    `MAPLE_DMA_DONE` by a fixed 100,000-cycle (~0.5 ms) 2 Mbps bus latency without modeling
    per-frame bit-level wire framing or `SB_MSYS` timeout errors.
