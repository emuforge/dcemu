# Savestates

`dcemu` serializes its machine state using `forge-state` versioned sections. Loading a savestate
validates the complete byte stream before mutating live state, invalidates all cached SH-4
interpreter and JIT blocks after reload, and **never overwrites persistent 128 KiB VMU flash
storage** (Commandment 6).

## Section layout

Top-level container tag: `DCEM` (version `6`, backwards-compatible load for `v1`..`v5`), containing the following ordered child sections:

| Tag | Version | Owning crate | Contents |
|---|---|---|---|
| `SH4\0` | `3` | `forge-sh4` | General/banked registers, FPU `FR`/`XF`/`FPSCR`/`FPUL`, MMU UTLB/ITLB, Store Queues, 8 KiB OCRAM, on-chip peripherals (CCN/BSC/DMAC/INTC/TMU/SCIF), cycles, halt flag, `rte_delay_slot` (`v3`) |
| (raw `Vec<u8>`) | `1` | `dc-core` | 16 MiB Main System SDRAM |
| `HLLY` | `2` | `dc-holly` | HOLLY `ISTNRM`/`ISTEXT`/`ISTERR`, `IML2`/`IML4`/`IML6` masks, Maple/G1/G2/PVR/Sort-DMA registers, 128 KiB FlashROM |
| `PVR2` | `4` | `dc-pvr` | 8 MiB VRAM (canonical 32-bit layout), 1024-entry Palette RAM, core registers, SPG scanline timing, YUV converter state, TA parser active global & strip state, binned `PvrScene`, `active_ta_isp_base`, and double-buffered `stashed_scenes` (`v4`) |
| `AICA` | `4` | `dc-aica` | 2 MiB AICA Wave RAM, embedded ARM7DI (`forge-arm7tdmi`), 64 channel slots and latched `keyed_on` states (`v2`), common/timer registers, 128-step DSP RAM/registers, reset latch, `VREG` (`0x2C00[9:8]`, `v4`), RTC, audio cycle accumulator, queued CD-DA stereo samples (`v3`) |
| `MAPL` | `2` | `dc-maple` | Transient controller/mouse/lightgun/keyboard inputs, 48x32 VMU LCD bitmaps and multi-phase `BWRITE` staging buffer, Puru Puru rumble state and decay timers, light gun latch (explicitly excludes persistent 128 KiB VMU flash) |
| `GDRM` | `1` | `dc-gdrom` | ATA/SPI status, error, byte count, packet transfer state, lid-open timer, CD-DA playback cursor |
| `BIOS` | `4` | `dc-bios` | Font lock flag, HLE syscall counter, GDC command server, streaming transfer cursor (`v3`), queued `PIOREAD`/`DMAREAD` command (`v4`, backwards-compatible load for `v2`..`v3`), menu/reboot flags |
| (`u64` + tail) | `6` | `dc-core` | `frame_count`, deferred CH2 DMA IRQs (`v2`), direct TA word staging buffer, DMAC2 shadow state, resolved `broadcast` mode (`v3`), resolved `cable` type (`v4`), deferred Maple DMA completion (`v5`), deferred G2 DMA completions (`v6`) |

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
- **Format stability:** `dcemu` is in `0.1.x` alpha; savestate section versions may continue to
  evolve while retaining backwards-compatible decoders for earlier section versions.
