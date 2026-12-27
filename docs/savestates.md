# Savestates

`dcemu` serializes its machine state using `forge-state` versioned sections. Loading a savestate
validates the complete byte stream before mutating live state, invalidates all cached SH-4
interpreter and JIT blocks after reload, and **never overwrites persistent 128 KiB VMU flash
storage** (Commandment 6).

## Section layout

Top-level container tag: `DCEM` (version `1`), containing the following ordered child sections:

| Tag | Version | Owning crate | Contents |
|---|---|---|---|
| `SH4\0` | `2` | `forge-sh4` | General/banked registers, FPU `FR`/`XF`/`FPSCR`/`FPUL`, MMU UTLB/ITLB, Store Queues, 8 KiB OCRAM, on-chip peripherals (CCN/BSC/DMAC/INTC/TMU/SCIF), cycles, halt flag |
| (raw `Vec<u8>`) | `1` | `dc-core` | 16 MiB Main System SDRAM |
| `HLLY` | `2` | `dc-holly` | HOLLY `ISTNRM`/`ISTEXT`/`ISTERR`, `IML2`/`IML4`/`IML6` masks, Maple/G1/G2/PVR/Sort-DMA registers, 128 KiB FlashROM |
| `PVR2` | `2` | `dc-pvr` | 8 MiB VRAM (canonical 32-bit layout), 1024-entry Palette RAM, core registers, SPG scanline timing, YUV converter state, TA list/vertex accumulator state |
| `AICA` | `2` | `dc-aica` | 2 MiB AICA Wave RAM, embedded ARM7DI (`forge-arm7tdmi`), 64 channel slots and latched `keyed_on` states (`v2`, backwards-compatible load for `v1`), common/timer registers, 128-step DSP RAM/registers, reset latch, RTC, audio cycle accumulator |
| `MAPL` | `1` | `dc-maple` | Transient controller inputs, 48x32 VMU LCD bitmaps, Puru Puru rumble state (explicitly excludes persistent 128 KiB VMU flash) |
| `GDRM` | `1` | `dc-gdrom` | ATA/SPI status, error, byte count, packet transfer state, lid-open timer |
| `BIOS` | `3` | `dc-bios` | Font lock flag, HLE syscall counter, GDC command server and streaming transfer cursor (`v3`, backwards-compatible load for `v2`), menu/reboot flags |
| (`u64`) | `1` | `dc-core` | `frame_count` |

## Commandment 6: VMU flash separation

Dreamcast Visual Memory Unit (VMU) 128 KiB flash images live in separate card files managed by the
host front end (`apps/dcemu`, `apps/dcemu-core`, `apps/dcemu-libretro`), outside the `DCEM`
savestate stream. Loading a savestate restores volatile RAM, CPU/GPU/audio registers, and transient
VMU 48x32 LCD bitmaps without touching or rolling back saved game data on Port A or Port B VMU
cards.

## Versioning and reload verification

Every section carries a 4-byte ASCII tag and an explicit `u32` version number. When a subsystem
adds persistent fields, its section version increments and its decoder retains a legacy branch so
older savestates load cleanly (for example, `BIOS` `v3` still decodes `v2` streams cleanly).

Reload determinism can be checked locally with:

```
cargo run --release -p dcemu-dev -- reload path/to/game.cue --frames 60 --cpu jit --gpu sw
```

## Known limitations

- **Vulkan GPU texture cache:** `dc-pvr-vk` rebuilds GPU textures lazily from the restored 8 MiB
  VRAM after a savestate load; if a game expects the previous rendered 3D framebuffer before its
  next `STARTRENDER`, the restored 2D VRAM scanout displays until the next scene submission.
- **Format stability:** `dcemu` is pre-`0.1.0`; savestate section versions may continue to evolve
  during alpha development.
