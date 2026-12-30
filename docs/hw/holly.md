# HOLLY ASIC and FlashROM

The HOLLY ASIC (`100 MHz` bus clock) bridges the Hitachi SH-4 CPU (`200 MHz`) to the PowerVR2
graphics core, G1 bus (Boot ROM, FlashROM, GD-ROM), G2 bus (Yamaha AICA, Modem, External
Expansion), and the Maple peripheral bus. Its System Block (`SB_*`) register file lives at
physical addresses `0x005F_6800..=0x005F_7CFF`, implemented in `crates/dc-holly`.

## Interrupt Priority Matrix (`0x005F_6900..=0x005F_6938`)

HOLLY collects interrupts into three 32-bit status registers and routes them through three priority
mask sets onto the SH-4's encoded `IRL[3:0]` pins:

| Register | Address | Access | Notes |
|---|---|---|---|
| `SB_ISTNRM` | `0x005F_6900` | R/W1C | Latched normal events (bits `0..=21`); bits `30` (`ISTEXT`) and `31` (`ISTERR`) are read-only OR summaries |
| `SB_ISTEXT` | `0x005F_6904` | RO | External level lines: bit 0 GD-ROM, bit 1 AICA, bit 2 Modem, bit 3 Expansion |
| `SB_ISTERR` | `0x005F_6908` | R/W1C | Latched TA / ISP / bus / DMA error events |
| `SB_IML2NRM` / `EXT` / `ERR` | `0x005F_6910..=0x005F_6918` | R/W | Routes unmasked events to SH-4 `IRL = 13` (priority 2, `INTEVT = 0x3A0`) |
| `SB_IML4NRM` / `EXT` / `ERR` | `0x005F_6920..=0x005F_6928` | R/W | Routes unmasked events to SH-4 `IRL = 11` (priority 4, `INTEVT = 0x360`) |
| `SB_IML6NRM` / `EXT` / `ERR` | `0x005F_6930..=0x005F_6938` | R/W | Routes unmasked events to SH-4 `IRL = 9` (priority 6, `INTEVT = 0x320`) |

When multiple priority groups are active simultaneously, HOLLY presents the highest priority
(`IML6` > `IML4` > `IML2`) to SH-4 `IRL[3:0]`, or `15` when idle. Bits 30 and 31 of `SB_ISTNRM`
are computed dynamically on read from whether any `ISTEXT` or `ISTERR` bit is pending (writes to
bits 30/31 are ignored; software clears external sources at the peripheral and error sources via
`SB_ISTERR` W1C).

### `SB_ISTNRM` bit assignments (`dc-bus/src/irq.rs`)

| Bit | Name | Source |
|---|---|---|
| `0..=2` | `END_OF_RENDER_VIDEO` / `ISP` / `TSP` | PowerVR2 `STARTRENDER` complete (`PVR_RENDER_DONE`) |
| `3` | `VBLANK_IN` | PowerVR2 SPG vertical blank start |
| `4` | `VBLANK_OUT` | PowerVR2 SPG vertical blank end |
| `5` | `HBLANK_IN` | PowerVR2 SPG horizontal blank match |
| `6` | `PVR_YUV_DONE` | PowerVR2 YUV420/422 converter transfer complete |
| `7` | `TA_OPAQUE_DONE` | TA List 0 (Opaque) End-of-List |
| `8` | `TA_OPAQUE_MOD_DONE` | TA List 1 (Opaque Modifier Volume) End-of-List |
| `9` | `TA_TRANS_DONE` | TA List 2 (Translucent) End-of-List |
| `10` | `TA_TRANS_MOD_DONE` | TA List 3 (Translucent Modifier Volume) End-of-List |
| `11` | `PVR_DMA_DONE` | PVR Texture DMA (`SB_PD*`) complete |
| `12` | `MAPLE_DMA_DONE` | Maple Bus DMA (`SB_MD*`) complete |
| `13` | `MAPLE_VBLANK_OVER` | Maple VBlank-triggered DMA overrun / complete |
| `14` | `GDROM_DMA_DONE` | G1 GD-ROM DMA (`SB_GD*`) complete |
| `15` | `AICA_DMA_DONE` | G2 Channel 0 (AICA) DMA complete |
| `16` | `EXT1_DMA_DONE` | G2 Channel 1 (External 1) DMA complete |
| `17` | `EXT2_DMA_DONE` | G2 Channel 2 (External 2) DMA complete |
| `18` | `DEV_DMA_DONE` | G2 Channel 3 (Dev / BBA) DMA complete |
| `19` | `PVR_CH2_DMA_DONE` | SH-4 Ch2 -> HOLLY DMA (`SB_C2D*`) complete |
| `20` | `SORT_DMA_DONE` | Sort-DMA (`SB_SD*`) complete |
| `21` | `TA_PUNCH_THROUGH_DONE` | TA List 4 (Punch-Through) End-of-List |
| `30` | `EXT_SUMMARY` | Read-only OR of `SB_ISTEXT` |
| `31` | `ERR_SUMMARY` | Read-only OR of `SB_ISTERR` |

## System Block Register Map and DMA Engines

Writes to DMA start registers emit typed `HollyEvent` values drained by `dc-core`:

| Block | Address range | Key registers | Completion IRQ |
|---|---|---|---|
| Ch2 -> HOLLY DMA | `0x005F_6800..=0x005F_6808` | `SB_C2DSTAT`, `SB_C2DLEN`, `SB_C2DST` | `ISTNRM[19]` |
| Sort-DMA | `0x005F_6810..=0x005F_6820` | `SB_SDSTAW`, `SB_SDBAAW`, `SB_SDWLT`, `SB_SDLAS`, `SB_SDST` | `ISTNRM[20]` |
| System / Bus Control | `0x005F_6880..=0x005F_68A4` | `SB_LMMODE0` (`0x6884`), `SB_LMMODE1` (`0x6888`), `SB_FFST` (`0x688C`), `SB_SFRES` (`0x6890`, reset on `0x7611`), `SB_SBREV` (`0x689C` = `0x0B`), `SB_RBSPLT` (`0x68A0`) | None |
| Maple DMA | `0x005F_6C04..=0x005F_6CE8` | `SB_MDSTAR`, `SB_MDTSEL`, `SB_MDEN`, `SB_MDST`, `SB_MSYS`, `SB_MSHTCL`, `SB_MDAPRO` (key `0x6155`), `SB_MMSEL` | `ISTNRM[12]` |
| G1 GD-DMA | `0x005F_7404..=0x005F_74F8` | `SB_GDSTAR`, `SB_GDLEN`, `SB_GDDIR`, `SB_GDEN`, `SB_GDST`, `SB_GDSTARD`, `SB_GDLEND`, `SB_GDAPRO` (key `0x8843`), `SB_G1_BUS_PROT`, `SB_G1_BUS_PROT_ST` (`0x03`) | `ISTNRM[14]` |
| G2 4-Ch DMA | `0x005F_7800..=0x005F_78FC` | `SB_AD*` (AICA), `SB_E1*`, `SB_E2*`, `SB_DD*` (`STAG`, `STAR`, `LEN` bit 31 auto-disable, `DIR`, `TSEL`, `EN`, `ST`, `STAGD`/`STARD`/`LEND`), `SB_G2ID` (`0x12`) | `ISTNRM[15..=18]` |
| PVR Texture DMA | `0x005F_7C00..=0x005F_7C98` | `SB_PDSTAP`, `SB_PDSTAR`, `SB_PDLEN`, `SB_PDDIR`, `SB_PDTSEL`, `SB_PDEN`, `SB_PDST`, `SB_PDAPRO` (key `0x6702`) | `ISTNRM[11]` |

### Step-by-step: Sort-DMA linked packet transfer (`0x005F_6810..=0x005F_6820`)

Used by Windows CE and Katana sorting pipelines to stream pre-sorted TA polygon packets directly
from Main RAM into the Tile Accelerator FIFO (`0x1000_0000`) without CPU Store Queue copies:

1. Software writes the link-table base address (`SB_SDSTAW`), packet-buffer base address
   (`SB_SDBAAW`), link width (`SB_SDWLT`: `0` = 16-bit entries, `1` = 32-bit entries), address
   shift (`SB_SDLAS`: `0` = shift by 5 / 32-byte packets, `1` = shift by 4 / 16-byte packets),
   and starts transfer by writing `1` to `SB_SDST`.
2. HOLLY reads the initial `next_index` from the link table at `SB_SDSTAW` (a single 16-bit or
   32-bit word per link entry).
3. While `next_index != 1` (terminator; `0` ends an empty chain and `2` advances to the next link
   table entry):
   - Computes packet address `addr = SB_SDBAAW + (next_index << shift)`.
   - Streams the 32-byte packet into `TA_FIFO_POLY` (`0x1000_0000`).
   - Reads the embedded continuation link in `word[6]` / `word[7]` of the packet (or advances the
     link-table cursor when the packet marks end-of-sublist) to find the next index.
4. On termination, HOLLY clears `SB_SDST`, updates `SB_SDSTAW`, and latches
   `ISTNRM::SORT_DMA_DONE` (bit 20).

## 128 KiB FlashROM (`0x0020_0000..=0x0021_FFFF`)

Dreamcast's 128 KiB Macronix MX29LV002 FlashROM is divided into five non-sequential physical
partitions (mirrored across `0x0020_0000..=0x0023_FFFF`):

| Partition | Physical offset | Size | Access | Purpose |
|---|---|---|---|---|
| 4 | `0x00000` | 64 KiB | RW | System-local / ISP block-allocated storage |
| 3 | `0x10000` | 32 KiB | RW | Game / ISP backup block-allocated storage |
| 1 | `0x18000` | 8 KiB | RW | Reserved (zeroed) |
| 0 | `0x1A000` | 8 KiB | RO | Factory settings and console ID (write-protected) |
| 2 | `0x1C000` | 16 KiB | RW | User / system configuration block-allocated storage |

### Partition 0 and Partition 2 logical layout

- **Partition 0 (`0x1A000`, factory RO):** Stores the 8-byte factory hardware ID and ASCII region,
  language, and broadcast codes at `0x1A000..=0x1A00F` (`dc-bios` mirrors these into Main RAM
  `0x8C00_0068..=0x8C00_007F`). Bytes `0x1A05E..0x1A060` remain erased (`0xFF, 0xFF`).
- **Partitions 2, 3, and 4 (block-allocated):** Each partition begins with a 64-byte
  `"KATANA_FLASH____"` header block followed by a 64-byte allocation bitmap and 64-byte logical
  blocks (`u16 block_id`, 60-byte payload, `u16 crc`). Logical block `0x0005` (`SYSCONFIG`) in
  Partition 2 stores:
  - Bytes `0..2`: `0x0005` (block ID)
  - Bytes `2..7`: timestamp / reserved fields
  - Byte `7` (`payload + 5`): System language (`0` Japanese .. `5` Italian, mirrored at `0x8C00_007D`)
  - Byte `8` (`payload + 6`): Audio mode (`0` Stereo, `1` Mono)
  - Byte `9` (`payload + 7`): Autostart flag
  - Bytes `62..64`: Inverted CRC-16-CCITT (`poly = 0x1021`, `(!crc) & 0xFFFF`) over bytes `0..62`.

### Flash command state machine

`FlashController` implements the standard AMD/Macronix command sequences:

- Unlock sequence: `0x5555 <- 0xAA`, `0x2AAA <- 0x55`
- AutoSelect (`0x90`): returns manufacturer `0xC2` (Macronix) and device `0xB0`
- Byte program (`0xA0`): clears `1` bits to `0` (`mem[addr] &= val`) on writable partitions only
  (writes to Partition 0 are ignored)
- Sector / chip erase (`0x80` -> `0x30` / `0x10`): resets writable sector bytes to `0xFF`

## Savestates

`Holly` serializes under section tag `HLLY` (version 2, backward-compatible with version 1) in
`forge-state`, capturing all `SB_*` registers, IRQ status/mask registers, DMA state, and the
128 KiB FlashROM image + command state.

## Sources

| Fact | Source |
|---|---|
| `SB_*` register offsets, `ISTNRM`/`ISTEXT`/`ISTERR` bits, `IML2`/`IML4`/`IML6` routing, and DMA registers | Marcus Comstedt (`mc.pp.se/dc/memory.html`); KallistiOS `dc/asic.h`, `dc/g2bus.h`, `dc/g1ata.h` (facts only) |
| FlashROM partition map (`P0..P4`), `"KATANA_FLASH____"` block format, `0x0005` `SYSCONFIG`, and inverted CRC-16-CCITT | Marcus Comstedt (`mc.pp.se/dc/flashrom.html`); KallistiOS `dc/flashrom.h` (facts only) |
| MX29LV002 AutoSelect (`0xC2`/`0xB0`), byte program, and erase state machine | Public Macronix MX29LV002 flash memory datasheet |
| Sort-DMA link-table and embedded packet continuation behavior | Public Dreamcast programming notes (`dreamcast.wiki`) + live Windows CE & Katana verification |

## What is verified vs. what is still a guess

- **Verified:**
  - `ISTNRM`/`ISTEXT`/`ISTERR` W1C and summary bit semantics, `IML6 > IML4 > IML2` priority
    encoding onto SH-4 `IRL 9/11/13`, Ch2/Sort/Maple/G1/G2/PVR DMA triggers, and FlashROM
    Partition 0/2 `SYSCONFIG` offsets and CRC-16-CCITT checksums are verified by unit tests in
    `dc-holly` and `dc-bios` and live Katana / Windows CE software boots.
- **Estimates and unmodeled details:**
  - **DMA transfer timing and bus contention:** Ch2 (`256 + min(len / 2, 8192)` cycles), Maple
    (`100,000` cycles), and G2 4-channel DMAs (`max(len * 10, 2048)` cycles, modeling ~20 MB/s G2
    throughput and preserving in-flight transfers when `SB_ADEN` is cleared to `0` while ignoring
    `SB_ADST = 1` when `SB_ADEN == 0`) defer `ST` clear and completion IRQs via
    `Bus::next_event_cycle`. Sort-DMA, G1, and PVR Texture DMAs still complete immediately without
    stalling SH-4 bus accesses (`SB_FFST` always reads `0` ready).
  - **DMA address protection (`SB_*APRO`):** Protection key writes (`0x6155`, `0x8843`, `0x6702`)
    are stored and readable, but out-of-range DMA bounds checks do not yet raise `SB_ISTERR`
    protection faults.
  - **G2 Modem and External Expansion (`0x0060_0000`):** Unpopulated; reads return open-bus/zero
    and `ISTEXT[2..=3]` stay deasserted.
