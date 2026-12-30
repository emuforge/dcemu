# Performance

`dcemu` separates CPU execution (`forge-sh4` interpreter and `forge-sh4-jit` pure-Rust `x86_64`
SSE2 + `aarch64` NEON dynamic recompilers, plus `forge-arm7tdmi` `x86_64` + 1:1 `aarch64` ARMv3
JITs for the AICA sound CPU) from PowerVR2 rendering (`dc-pvr` 1x software reference and
`dc-pvr-vk` Vulkan 1.1 hardware renderer with 2-in-flight async frame submission, lazy VRAM
writeback, MoltenVK on macOS, Android Vulkan, and Unix zero-copy DMA-BUF / external-memory
presentation). All optional extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`,
`dc-hdpacks`) default to `Off` and bypass their hooks completely when disabled.

## Optimizations and equivalence

| Area | Optimization | Why output stays identical |
|---|---|---|
| `forge-sh4` interpreter | Pre-decoded physical block cache with fast P1/P2 MMU bypass (`MMUCR.AT == 1 && SR.MD == 1`), 64 MiB Area 3 Main RAM mirror fast path, hoisted `RamFast` window across slices, L1 4 KiB SMC invalidation, self-loop re-entry, range-checked DMA code invalidation (`invalidate_code_range`), inline Store Queue fast paths, `dn == false` / `wasm32` `simd128` `FTRV`/`FIPR` paths, and compact WASM-friendly slow-path outlining | Every cached basic block decodes the exact SH-4 opcode stream, invalidates on Main RAM writes or overlapping code-page DMA while preserving cached blocks across data-only DMA (such as Maple controller polling), and preserves cycle counts and delay-slot exception `SPC` semantics; verified bit-identical on packet, audio, and savestate SHA-256 across 180-frame WASM gameplay and FMV workloads |
| `dc-pvr` / `dc-aica` / `dc-pvr-packet` CPU & FMV paths | 16.16 fixed-point BT.601 YUV422 LUT decoding (`yuv_to_rgba_pair` with 64-bit VRAM row reads), in-place `TextureCache` RGBA buffer reuse and 8-byte fast content hashing when extras are disabled, recycled upload buffers in `PacketPvrBackend`, `i32` AICA DSP MAC accumulation, and cached single-deadline deferred IRQ scheduling in `SystemBus` | Matches the reference floating-point YUV422 decoder, `fnv1a_hash64` HD-pack path (preserved whenever extras are enabled), AICA DSP saturation, and CH2/PVR/AICA IRQ cycle ordering bit-for-bit across 180-frame Sofdec FMV and 3D gameplay tests |
| `forge-sh4` MMU native JIT | Native x86-64 JIT execution under `MMUCR.AT == 1`: P1/P2 kernel code and data stay on the 1-cycle fast RAM path, P0/P3 virtual blocks are 1 KiB page-bounded with `(AT, SV, ASID)` in `jit_mode`, and `MmuState` performs O(page) selective P0/P3 eviction on `LDTLB` | Exact same UTLB/ITLB translation, fault codes, and kernel-to-user `RTE` delay-slot semantics as the interpreter; verified by `lockstep_tmu_irq_and_mmu_native` and `rte_kernel_to_user_delay_slot_step_matches_run` |
| `forge-sh4-jit` (`x86_64` SSE2 & `aarch64` NEON) | Pure-Rust `x86_64` SSE2 and `aarch64` NEON basic-block emitters using `forge-jit-memory` for integer, branch, load/store, packed-float (`FIPR`/`FTRV`/`FSCA`), inline `FRCHG`/`FPSCR`/`FSCHG`/`LDC SR`/`TAS.B`, inline 4 KiB soft-TLB, inline 8 KiB OCRAM, L1+L2 SMC invalidation, static block chaining, and exact idle spin-skip | Verified instruction-for-instruction against 228/228 external `SingleStepTests/sh4` groups (`110,470 / 110,470` cases) on both `x86_64` and `aarch64` Apple Silicon M2, lockstep `run_checked` tests, and `dcemu-dev reload` state equivalence |
| `forge-arm7tdmi` ARMv3 JIT (`x86_64` & `aarch64`) | Pure-Rust `x86_64` and 1:1 `aarch64` (native `NZCV` flags + shifted operands) dynamic recompilers for the AICA 2.82 MHz ARM7DI sound CPU, plus active-channel and DSP bypasses | Exact register, CPSR/SPSR, cycle, and SMC bitmap equivalence against the ARMv3 interpreter verified by lockstep unit tests on both `x86_64` and `aarch64` |
| `dc-pvr-vk` async submission & zero-copy presentation | 2-in-flight asynchronous Vulkan command buffers, lazy 1x GPU-to-VRAM writeback (flushed only on RTT, CPU VRAM reads, or savestates), and Unix DMA-BUF (`Screen::dmabuf_push`) / external-memory (`Screen::share`) direct GPU handoff with 3-slot non-blocking rings | Eliminates per-frame GPU pipeline stalls and display-only readbacks while preserving exact VRAM visibility whenever a game reads back render targets or saves state |
| `dc-pvr` / `dc-pvr-vk` dirty tracking & batching | Page-granularity VRAM dirty flags (64-bit and 32-bit apertures), per-16-entry sub-palette dirty generations, in-place `VkImage` reuse, single-command-buffer batched texture staging (1024-entry cache), and stable viewport bounds across animated scissor wipes | Avoids re-decoding unrelated paletted textures and eliminates `vkDeviceWaitIdle` spikes during stage transitions while guaranteeing exact invalidation on any VRAM or Palette RAM write |

## Measured benchmarks

### 1. CPU JIT microbenchmarks (`x86_64` Linux & `aarch64` Apple Silicon M2)

Measured on **AMD Ryzen 9 5950X** (Linux `x86_64`) and **Apple Silicon M2** (macOS `arm64`,
`MAP_JIT`) in release builds:

| Benchmark workload | Host | Interpreter | Native JIT | Speedup |
|---|---|---:|---:|---:|
| SH-4 Integer + Main RAM + Branch loop | Ryzen 9 5950X (`x86_64` SSE2) | `447` MIPS | `3,202` MIPS | **7.17x** |
| SH-4 Dense vector FPU (`FTRV` / `FIPR` / `FSCA`) | Ryzen 9 5950X (`x86_64` SSE2) | `162` MIPS | `282` MIPS | **1.74x** |
| SH-4 Integer + Main RAM + Branch loop | Apple M2 (`aarch64` NEON) | `284` MIPS | `1,367` MIPS | **4.81x** |
| SH-4 Dense vector FPU (`FTRV` / `FIPR` / `FSCA`) | Apple M2 (`aarch64` NEON) | `91` MIPS | `117` MIPS | **1.29x** |
| AICA ARM7DI ARMv3 200k-cycle loop | Ryzen 9 5950X (`x86_64`) | `1.97` ms | `0.12` ms | **16.32x** |
| AICA ARM7DI ARMv3 200k-cycle loop | Apple M2 (`aarch64` 1:1) | `2.92` ms | `0.19` ms | **15.28x** |

### 2. Cross-platform headless Vulkan workloads (`dcemu-dev --cpu jit --gpu vk`, 640x480 1x)

Measured with both native SH-4 and ARM7DI JITs, inline soft-TLB, spin-skip, lazy VRAM writeback,
and 2-in-flight async Vulkan submission across three platforms:

- **Linux `x86_64` (Ryzen 9 5950X + NVIDIA RTX 3060, native Vulkan):**
  - 3D sports title (600f): **`737` fps**
  - 3D fighting title (600f): **`666` fps**
  - Katana MMU vertical shooter (600f / 2,400f Stage 1 combat): **`406` fps** (600f) / **`279.1` fps** (2,400f)
  - Windows CE (`0WINCEOS.BIN`, `AT=1`) title (600f): **`210` fps**
- **macOS `arm64` (Apple Silicon M2 MacBook Air, 8 GB RAM, MoltenVK / Metal):**
  - Katana MMU vertical shooter (2,400f into Stage 1 combat): **`310.7` fps** overall; **`316.5` fps** pure Stage 1 combat delta (frames 1,400..2,400, **5.28x real-time**).
  - Foreground 60 Hz `dcemu.app` (2,200f into Stage 1 combat): **0 late frames**, `42.7-49.2%` of 1 core (`~5.3-6.1%` total 8-core CPU), `256 MB` RAM.
- **Android `arm64` (Google Pixel 8 Pro, Tensor G3 + Mali-G715 Vulkan, Android 16):**
  - Katana MMU vertical shooter (2,400f into Stage 1 combat): **`211.3` fps** overall (`198.0` fps over 3,000f); **`178.8` fps** pure Stage 1 combat delta (frames 1,800..3,000, **~3.0x real-time**).

### 3. WebAssembly (`wasm32-unknown-unknown +simd128`, SH-4 interpreter)

Measured on **AMD Ryzen 9 5950X** running the production `build-wasm.sh` (`-C target-feature=+simd128`,
fat LTO, `wasm-opt -O3 --enable-simd`) `dcemu.wasm` module (`1,802.5 KiB`, `0` imports) under
Node.js v24.13.0 (default V8 TurboFan tiering, 180 frames per workload):

| Workload (180 frames, `dcemu.wasm`) | Before | After | Speedup |
|---|---:|---:|---:|
| MMU (`AT=1`) 3D rhythm shooter gameplay (Area 01) | `18.12 ms/f` (`55.2 fps`, `p95=29.37 ms`) | `13.26 ms/f` (`75.4 fps`, `p95=21.78 ms`) | **+36.6%** |
| Opening Sofdec YUV422 FMV (CPU software decode) | `22.62 ms/f` (`44.2 fps`, `p95=25.56 ms`) | `14.46 ms/f` (`69.2 fps`, `p95=15.64 ms`) | **+56.4%** |

### 4. Android and macOS

- **Pictures:** the renderer copies a finished picture on the GPU into one of four shared images
  (`forge-gpu-picture`: `AHardwareBuffer` on Android, `IOSurface` on macOS), and the window or a
  front end shows it from there. No picture goes through the CPU.
- **Performance hints on Android:** the emulation thread's work of each frame, without its waits,
  is reported to the system (`forge_app::android_perf`), which chooses the cores and their speed.
  No thread is bound to a core.
- **Frames on Android** are shown as soon as they are ready, so that a slow frame can be made up for.

What these gain in dcemu was not measured.

### Verification

- **SH-4 ISA equivalence:** 228/228 external `SingleStepTests/sh4` instruction groups (`110,470`
  cases) pass on `forge-sh4` and `forge-sh4-jit` on both `x86_64` and `aarch64` (Apple M2).
- **Cross-architecture determinism:** at frame 2,400 of live Stage 1 gameplay, Apple M2 `aarch64`
  matched Linux `x86_64` bit-for-bit on SH-4 `PC`, `SR`, `PR`, `SP`, cycle count, TA packet count,
  and render count.
- **Vulkan validation:** `VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation cargo test -p dc-pvr -p dc-pvr-vk -- --test-threads=1` passes with zero validation errors.
- **Savestate reload equivalence:** verified via `dcemu-dev reload` across JIT and interpreter
  modes.

## Reproducing locally

```
# Run SH-4 interpreter and JIT benchmarks / tests in ../forge
cargo test --release --manifest-path ../forge/Cargo.toml -p forge-sh4 -p forge-sh4-jit

# Compare headless JIT vs Interpreter speed on your own disc image
cargo run --release -p dcemu-dev -- run path/to/game.cue --frames 240 --cpu interp --gpu vk
cargo run --release -p dcemu-dev -- run path/to/game.cue --frames 240 --cpu jit --gpu vk
```

## What these numbers do not show

- Microbenchmark MIPS reflect tight in-cache SH-4 loops without PowerVR2 triangle rasterization,
  AICA 64-channel DSP mixing, or heavy DMA bursts.
- Real-time frame pacing on actual games depends strongly on GPU fill rate (`1x..=8x` scale and
  OIT fragment depth in `dc-pvr-vk`), MMU TLB miss frequency, and host driver Vulkan DMA-BUF
  support.
- Hosts other than `x86_64` and `aarch64` fall back automatically to the `forge-sh4` and
  `forge-arm7tdmi` interpreters.
