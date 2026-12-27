# HOLLY ASIC and FlashROM

The HOLLY ASIC bridges the Hitachi SH-4 CPU (`200 MHz`) to the PowerVR2 graphics core, G1 bus
(Boot ROM, FlashROM, GD-ROM), G2 bus (Yamaha AICA, Modem, External Expansion), and the Maple
peripheral bus. Its System Block (`SB_*`) register file lives at physical addresses
`0x005F_6800..=0x005F_7C9F`, implemented in `crates/dc-holly`.

## Interrupt Priority Matrix (`0x005F_6900..=0x005F_6938`)

HOLLY collects interrupts into three 32-bit status registers and routes them through three priority
mask sets onto the SH-4's encoded `IRL[3:0]` pins:

| Register | Address | Access | Notes |
|---|---|---|---|
| `SB_ISTNRM` | `0x005F_6900` | R/W1C | Latched normal events (bits `0..=21`); bits `30` (`ISTEXT`) and `31` (`ISTERR`) are read-only OR summaries |
| `SB_ISTEXT` | `0x005F_6904` | RO | External level lines: bit 0 GD-ROM, bit 1 AICA, bit 2 Modem, bit 3 Expansion |
| `SB_ISTERR` | `0x005F_6908` | R/W1C | Latched TA / ISP / bus / DMA error events |
| `SB_IML2*` | `0x005F_6910..0x005F_6918` | R/W | Routes unmasked events to SH-4 `IRL = 13` (priority 2, `INTEVT = 0x3A0`) |
| `SB_IML4*` | `0x005F_6920..0x005F_6928` | R/W | Routes unmasked events to SH-4 `IRL = 11` (priority 4, `INTEVT = 0x360`) |
| `SB_IML6*` | `0x005F_6930..0x005F_6938` | R/W | Routes unmasked events to SH-4 `IRL = 9` (priority 6, `INTEVT = 0x320`) |

When multiple priority groups are active simultaneously, HOLLY presents the highest priority
(`IML6` > `IML4` > `IML2`) to SH-4 `IRL[3:0]`, or `15` when idle.

## System Block DMA Engines

Writes to start registers emit typed `HollyEvent` values drained by `dc-core`:

- **SH-4 Ch2 -> HOLLY DMA (`0x005F_6800..=0x005F_6808`):** `SB_C2DSTAT`, `SB_C2DLEN`, `SB_C2DST`;
  completes with `ISTNRM` bit 19.
- **Sort-DMA (`0x005F_6810..=0x005F_6820`):** `SB_SDSTAW`, `SB_SDBAAW`, `SB_SDWLT` (16/32-bit
  links), `SB_SDLAS` (32B/16B shift), `SB_SDST`; walks linked TA packet lists in Main RAM until
  `next_index == 1` and raises `ISTNRM` bit 20.
- **Maple DMA (`0x005F_6C04..=0x005F_6CE8`):** `SB_MDSTAR`, `SB_MDTSEL`, `SB_MDEN`, `SB_MDST`,
  `SB_MSYS`, `SB_MSHTCL`, `SB_MDAPRO` (key `0x6155`), `SB_MMSEL`; raises `ISTNRM` bit 12.
- **G1 GD-DMA (`0x005F_7404..=0x005F_74F8`):** `SB_GDSTAR`, `SB_GDLEN`, `SB_GDDIR`, `SB_GDEN`,
  `SB_GDST`, `SB_GDSTARD`, `SB_GDLEND`, `SB_GDAPRO` (key `0x8843`), `SB_G1_BUS_PROT`, and
  `SB_G1_BUS_PROT_ST` (`0x03` unlocked); raises `ISTNRM` bit 14.
- **G2 4-Channel DMA (`0x005F_7800..=0x005F_78FC`):** AICA (`AD*`, `ISTNRM` bit 15), Ext1 (`E1*`,
  bit 16), Ext2 (`E2*`, bit 17), Dev (`DD*`, bit 18), including `LEN` bit 31 auto-disable of `EN`,
  progress readbacks (`STAGD`/`STARD`/`LEND`), and `SB_G2ID` (`0x12`).
- **PVR Texture DMA (`0x005F_7C00..=0x005F_7C98`):** `SB_PDSTAP`, `SB_PDSTAR`, `SB_PDLEN`,
  `SB_PDDIR`, `SB_PDTSEL`, `SB_PDEN`, `SB_PDST`, `SB_PDAPRO` (key `0x6702`), and progress
  readbacks; raises `ISTNRM` bit 11.
- **System Bus Controls:** `SB_LMMODE0`/`SB_LMMODE1` (Area 4 `0x1100_0000`/`0x1180_0000` 64-bit vs
  32-bit VRAM routing), `SB_FFST` (FIFO status, ready = `0`), `SB_SBREV` (`0x0B`), `SB_SFRES`
  (soft reset on `0x7611`), and `SB_RBSPLT`.

## 128 KiB FlashROM (`0x0020_0000..=0x0021_FFFF`)

Dreamcast's 128 KiB Macronix MX29LV002 FlashROM is divided into five non-sequential physical
partitions:

| Partition | Physical Offset | Size | Purpose |
|---|---|---|---|
| 4 | `0x00000` | 64 KiB | System-local / ISP block-allocated storage (RW) |
| 3 | `0x10000` | 32 KiB | Game / ISP backup block-allocated storage (RW) |
| 1 | `0x18000` | 8 KiB | Reserved (zeroed) |
| 0 | `0x1A000` | 8 KiB | Factory settings and console ID (write-protected RO) |
| 2 | `0x1C000` | 16 KiB | User / system configuration block-allocated storage (RW) |

`FlashController` implements the standard AMD/Macronix unlock (`0x5555<-0xAA`, `0x2AAA<-0x55`),
AutoSelect (`0x90`, manufacturer `0xC2`, device `0xB0`), byte program (`0xA0`, clearing 1-bits to
0 only on writable sectors), and sector/chip erase (`0x80` -> `0x30`/`0x10`) sequences, plus the
inverted CRC-16-CCITT (`0x1021`, `(!n) & 0xFFFF`) helper used to validate 64-byte logical blocks.

## Sources

- Marcus Comstedt, *Sega Dreamcast Programming* (`mc.pp.se/dc/memory.html`, `flashrom.html`)
- KallistiOS (Modified BSD) `dc/asic.h`, `dc/g2bus.h`, `dc/g1ata.h` (facts only)
- Public Macronix MX29LV002 flash command datasheet (facts only)
