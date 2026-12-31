# Architecture

`dcemu` uses a strictly acyclic crate graph so every Dreamcast hardware subsystem can be built,
tested, and verified independently while sharing one master SH-4 clock (`200 MHz`), one `dc-bus`
contract layer, and one versioned `forge-state` savestate format.

## Crates and apps

| Crate / App | Role | Dependencies |
|---|---|---|
| `forge-sh4` (`emuforge/forge`) | Reusable Hitachi SH-4 CPU interpreter (integer ISA, FPU, MMU UTLB/ITLB, Store Queues, 8 KiB OCRAM, TMU, DMAC, INTC, SCIF) | `forge-state` |
| `forge-sh4-jit` (`emuforge/forge`) | Pure-Rust `x86_64` SSE2 and `aarch64` NEON SH-4 dynamic recompiler with native MMU inline 4 KiB soft-TLB, inline OCRAM, L1+L2 SMC invalidation, and exact idle spin-skip | `forge-sh4`, `forge-jit-memory` |
| `forge-arm7tdmi` (`emuforge/forge`) | Reusable ARM7DI (ARMv3) sound CPU with FIQ support and native `x86_64` + 1:1 `aarch64` ARMv3 JIT backends for Yamaha AICA | `forge-state`, `forge-jit-memory` |
| `forge-disc` (`emuforge/forge`) | Shared streaming CD-ROM / GD-ROM image readers (`opened`/`open_with`, Redump `.cue`, `.gdi`, `.cdi`, `.chd` `CHGD`/`CHGT`/`CHT2`, `.iso`, `.zip`, `.m3u`) | `chd`, `forge-zip` |
| `crates/dc-bus` | Frozen hardware contracts: memory map, clocks, IRQs, DMA, traits, config, extra plug points | `forge-state` |
| `crates/dc-holly` | HOLLY ASIC, IRQ priority matrix, Maple/G1/G2/PVR/Sort-DMA registers, 128 KiB FlashROM | `dc-bus`, `forge-state` |
| `crates/dc-pvr` | PowerVR2 CLX2 registers, 8 MiB VRAM (64/32-bit), YUV converter, SPG timing, TA parser, texture decoders, 1x software TBDR | `dc-bus`, `forge-state` |
| `crates/dc-pvr-packet` | Zero-import `"PVR2"` binary GPU command-packet PowerVR2 backend (`#![forbid(unsafe_code)]`) for WebAssembly WebGPU / WebGL2 hosts | `dc-bus`, `dc-pvr` |
| `crates/dc-pvr-vk` | Vulkan 1.1 hardware PowerVR2 backend (per-pixel OIT, `1x..=8x` scale, FXAA, AF, 2-in-flight async, lazy VRAM writeback, Linux DMA-BUF / external memory, pictures that Android and macOS show from where they are, by `forge-gpu-picture`) | `dc-bus`, `dc-pvr`, `ash` |
| `crates/dc-aica` | Yamaha AICA 64-ch PCM/ADPCM, ADSR EG, LFO, 128-step DSP, 2 MiB Wave RAM, RTC, ARM7DI | `dc-bus`, `forge-arm7tdmi`, `forge-state` |
| `crates/dc-maple` | Maple Bus host, 4-port controllers, VMU (128 KiB flash + 48x32 LCD), Puru Puru rumble, Light Gun, Keyboard, Mouse | `dc-bus`, `forge-state` |
| `crates/dc-gdrom` | G1 GD-ROM ATA/SPI packet drive, GD-DMA, CD-DA audio, streaming `opened`/`open_with` mounts, multi-disc swap, canonical ID | `dc-bus`, `forge-disc`, `forge-state`, `sha1` |
| `crates/dc-bios` | Built-in MPL-2.0 HLE BIOS/IPL, `IP.BIN` parser, `1ST_READ.BIN` descrambler, ELF32 loader, FlashROM init, syscalls, SIL OFL-1.1 24x24 JIS X 0208 ROMFONT | `dc-bus`, `forge-state` |
| `crates/dc-core` | Full `Machine`, bus dispatch, DMA execution, SH-4 JIT integration, savestates, canonical ID, extra plug points | `dc-*`, `forge-sh4`, `forge-sh4-jit`, `forge-disc`, `forge-state`, `sha1` |
| `extras/dc-*` | Four optional zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) | `dc-bus` only |
| `apps/dcemu` | Standalone app and `Pace::Own` `forge-app` live core adapter | `dc-*`, `forge-app`, `forge-c`, optional `extras/*` |
| `apps/dcemu-core` | `forge-c` v0.2/v0.5 shared library (`emuforge_*`) with embedded controller SVG, layout TOML, and icon PNG | `dcemu`, `forge-c` |
| `apps/dcemu-libretro` | Dual-export `forge-libretro` (`retro_*`) + `forge-c` (`emuforge_*`) live core with `LiveFrameGate` pacing | `dcemu`, `forge-libretro`, `forge-c` |
| `apps/dcemu-dev` | Headless developer CLI (`info`, `run`, `reload`) + opt-in `firmware` feature (`forge-firmware`) | `dc-core`, `dc-pvr-vk`, `extras/*`, optional `forge-firmware` |
| `apps/dcemu-lab` | Unattended compatibility sweep and identification CLI (runs pure core with zero extras) | `dc-core`, `dc-pvr`, `dc-pvr-vk`, `forge-lab` |
| `apps/dcemu-wasm` | Zero-import `wasm32-unknown-unknown` (`+simd128`) core (`dcemu.wasm`) and WebGPU / WebGL2 `"PVR2"` hardware renderer (`dcemu-gpu.mjs`) | `dcemu`, `forge-wasm` |
| `apps/dcemu-wasm-compare` | Headless programmatic WASM-path visual & performance compare lab (`VulkanPvrBackend` vs `"PVR2"` + literal `dcemu-gpu.mjs` WGSL shaders on `wgpu`) | `dc-core`, `dc-pvr-vk`, `dc-pvr-packet`, `forge-wasm-compare`, `wgpu` |

## Clocks and timing

| Domain | Frequency | Notes |
|---|---|---|
| SH-4 CPU | `200_000_000` Hz | Master cycle counter (`dc_bus::Cycle`) |
| HOLLY / System Bus | `100_000_000` Hz | 1:2 ratio with SH-4 |
| PowerVR2 CLX2 Core | `100_000_000` Hz | SPG drives `VBLANK_IN`, `VBLANK_OUT`, `HBLANK_IN` (`525` lines NTSC / `625` lines PAL) |
| Yamaha AICA Audio | `45_158_400` Hz crystal / `44_100` Hz PCM | Integer cycle accumulator (`SH-4 cycles -> 44.1 kHz` sample frames) |
| AICA ARM7DI CPU | `22_579_200` Hz (approx. 1/8 SH-4) | Stepped per scanline slice alongside AICA DSP/timers |

## Frame execution order

Each call to `Machine::run_frame` advances one display field/frame line by line through the SPG
scanline loop:

1. **SH-4 execution slice:** Runs SH-4 cycles for the current scanline via `Sh4Jit` (native
   `x86_64` SSE2 or `aarch64` NEON, including native `MMUCR.AT == 1` inline 4 KiB soft-TLB
   execution) or `forge_sh4::Sh4::run` interpreter. Before each slice, HOLLY's `IRL[3:0]` output
   is latched into the SH-4 interrupt controller.
2. **Syscall interception and MMU retry:** When executing under the built-in HLE BIOS, `on_pc_hook`
   intercepts `0x8C00_00B0..=0x8C00_00E0` vectors and their `0x8C00_1000..=0x8C00_10F0` trampoline
   stubs. Guest memory operands pass through `translate_va` so virtual pointers (such as Windows CE
   P0 addresses) translate page-by-page and atomically abort and raise SH-4 TLB misses on unmapped
   pages without corrupting BIOS state.
3. **DMAs and Store Queues:** SH-4 Store Queue `PREF` bursts to `0x1000_0000` (TA Polygon FIFO)
   and `0x1080_0000` (TA YUV FIFO) plus SH-4 CH2 DMA, HOLLY PVR-DMA, Sort-DMA, Maple DMA, G1 GD-DMA,
   and G2 AICA DMA transfer data immediately when triggered, invalidate overlapping SH-4 JIT/block
   cache pages in Main RAM, and raise their corresponding HOLLY `ISTNRM` completion bits.
4. **PowerVR2 `STARTRENDER`:** Writing `STARTRENDER` (`0x005F_8014`) dispatches the accumulated TA
   scene lists (`Opaque`, `OpaqueModifier`, `Translucent`, `TranslucentModifier`, `PunchThrough`) to
   the active `PvrBackend` (`VulkanPvrBackend` or `SoftwarePvrBackend`), applying any active extra
   hooks (`dc-widescreen`, `dc-texupscale`, `dc-hdpacks`), and raises `END_OF_RENDER_TSP`,
   `END_OF_RENDER_ISP`, and `END_OF_RENDER_VIDEO`.
5. **SPG events and AICA audio:** At each scanline boundary, SPG updates `SPG_STATUS` and raises
   `HBLANK_IN`, `VBLANK_IN`, and `VBLANK_OUT` IRQs; AICA steps its embedded ARM7DI CPU, timers A/B/C,
   64 channels, and 128-step DSP, mixing CD-DA audio into stereo 44.1 kHz PCM.

## Subsystem boundaries

| Pair | Interface |
|---|---|
| SH-4 <-> HOLLY / Bus | 29-bit physical `forge_sh4::Bus` reads/writes, 32-byte Store Queue `PREF` bursts, SH-4 CH2 DMA, and `IRL[3:0]` priority (`9`, `11`, `13`, `15`) |
| SH-4 <-> PowerVR2 | `0x005F_8000` regs, `0x005F_9000` palette, `0x0400_0000` (64-bit) / `0x0500_0000` (32-bit) VRAM, `0x1000_0000` TA FIFO, `0x1080_0000` YUV FIFO |
| HOLLY <-> Maple Bus | `SB_MDSTAR` / `SB_MDEN` / `SB_MDST` DMA frame lists in Main RAM -> `ISTNRM::MAPLE_DMA_DONE`; Pattern 2 Light Gun descriptors latch `SPG_TRIGGER_POS` (`0x005F_80C4`) |
| HOLLY <-> GD-ROM | `0x005F_7000` ATA/SPI task file + `SB_GD*` G1 GD-DMA -> `ISTEXT::GDROM` / `ISTNRM::GDROM_DMA_DONE` |
| SH-4 <-> AICA | `0x0070_0000` regs, `0x0071_0000` RTC, `0x0080_0000` 2 MiB Wave RAM + G2 AICA DMA -> `ISTEXT::AICA` |
| SH-4 <-> `dc-bios` | `on_pc_hook` interception on `0x8C00_00B0..=0x8C00_00E0` syscall vectors, `0x8C00_1000..=0x8C00_10F0` stubs, and 2 MiB BIOS ROM |
| `apps/dcemu` <-> `dc-pvr-vk` | `PvrBackend::as_any_mut` downcast for Linux DMA-BUF (`Screen::dmabuf_push`) / external-memory (`Screen::share`) and for Android and macOS pictures (`present_picture`, shown by `forge_app::gpu_picture`), with direct `read_frame_rgba_into` CPU fallback |
| `apps/dcemu` (`wasm32`) <-> `dc-pvr-packet` | Synchronous `Pace::Steps` console emitting `"PVR2"` GPU command packets (`Screen::gpu_packet`, plus optional VMU LCD overlay payloads and `gpu_feedback` full-sync) consumed by `apps/dcemu-wasm/dcemu-gpu.mjs` |

## Live core (`Pace::Own`) and libretro pacing

`apps/dcemu` runs `Machine` on a dedicated worker thread using `forge-app`'s `Pace::Own` live
console contract. The worker thread owns the Vulkan context and SH-4 JIT state, wakes the host via
`Waker` whenever a new picture is presented, and streams 44.1 kHz audio into the host ring buffer.

- In **standalone `dcemu`**, `DcConsole::spawn` starts running immediately (`running: true`) and
  presents zero-copy GPU frames (via DMA-BUF / external memory) or CPU RGBA frames directly to the
  display window, guarding against zero-sized frames before the first valid scanout.
- In **`apps/dcemu-libretro`**, `forge-libretro`'s `LiveFrameGate` (`Mutex` + `Condvar` wired into
  `Start::with_waker`) synchronizes `retro_run()` with the live worker thread so tight or paced
  front-end loops wait up to one bounded frame slice for a fresh picture instead of spinning on
  empty duplicate callbacks.

## Savestate sections

See [Savestates](savestates.md) for the exact ordered `DCEM` v6 container, section tags, versions
(`SH4\0` v3, `HLLY` v2, `PVR2` v4, `AICA` v4, `MAPL` v2, `GDRM` v1, `BIOS` v4), and Commandment 6
VMU flash separation rules.
