# Performance

`dcemu` separates CPU execution (`forge-sh4` interpreter and `forge-sh4-jit` pure-Rust x86-64 SSE2
dynamic recompiler) from PowerVR2 rendering (`dc-pvr` 1x software reference and `dc-pvr-vk`
Vulkan 1.1 hardware renderer with zero-copy DMA-BUF / external-memory presentation). All optional
extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) default to `Off` and
bypass their hooks completely when disabled.

## Optimizations and equivalence

| Area | Optimization | Why output stays identical |
|---|---|---|
| `forge-sh4` interpreter | Pre-decoded physical block cache with fast RAM/VRAM pointer dispatch and compact hot-opcode paths | Every cached basic block decodes the exact SH-4 opcode stream, invalidates on Main RAM writes or DMA overlap, and preserves cycle counts and delay-slot exception `SPC` semantics |
| `forge-sh4` MMU native JIT | Native x86-64 JIT execution under `MMUCR.AT == 1`: P1/P2 kernel code and data stay on the 1-cycle fast RAM path, P0/P3 virtual blocks are 1 KiB page-bounded with `(AT, SV, ASID)` in `jit_mode`, and `MmuState` performs O(page) selective P0/P3 eviction on `LDTLB` | Exact same UTLB/ITLB translation, fault codes, and kernel-to-user `RTE` delay-slot semantics as the interpreter; verified by `lockstep_tmu_irq_and_mmu_native` and `rte_kernel_to_user_delay_slot_step_matches_run` |
| `forge-sh4-jit` (`x86_64` SSE2) | Pure-Rust x86-64 SSE2 basic-block emitter using `forge-jit-memory` for integer, branch, load/store, packed-float (`FIPR`/`FTRV`/`FSCA`), inline `FRCHG`/`FPSCR`/`FSCHG`/`LDC SR`/`TAS.B`, inline Level-2 `halfword_bitmap` SMC check, and exact IRQ-mask-aware `IO_EXIT` pruning | Verified instruction-for-instruction against 228/228 external `SingleStepTests/sh4` groups (`cargo test -p forge-sh4-jit -- --ignored`), lockstep `run_checked` tests, and `dcemu-dev reload` state equivalence |
| `dc-pvr-vk` zero-copy presentation | Unix DMA-BUF (`Screen::dmabuf_push`) and external-memory (`Screen::share`) direct GPU texture handoff with 3-state non-blocking ring slots and bounded fence timeouts | Eliminates per-frame GPU-to-CPU readback and CPU-to-GPU re-upload in standalone `dcemu`; falls back automatically to CPU RGBA readback for libretro or when sharing is unavailable |
| `dc-pvr` / `dc-pvr-vk` dirty tracking & batching | Page-granularity VRAM dirty flags (64-bit and 32-bit apertures), per-16-entry sub-palette dirty generations, in-place `VkImage` reuse, single-command-buffer batched texture staging (1024-entry cache), and stable viewport bounds across animated scissor wipes | Avoids re-decoding unrelated paletted textures and eliminates `vkDeviceWaitIdle` spikes during stage transitions while guaranteeing exact invalidation on any VRAM or Palette RAM write |

## Measured benchmarks

Measured locally on an **AMD Ryzen 9 5950X 16-Core Processor** and **NVIDIA GeForce RTX 3060**
(Linux `x86_64`, release builds, `dcemu-dev --cpu jit --gpu vk` at 640x480 1x native scale):

### SH-4 CPU microbenchmarks (`forge-sh4` interpreter vs `forge-sh4-jit`)

| Benchmark workload | `forge-sh4` interpreter | `forge-sh4-jit` (x86-64 SSE2) | Speedup |
|---|---|---|---|
| Integer + Main RAM + Branch loop | `447` MIPS | `3,202` MIPS | **7.17x** |
| Dense vector FPU (`FTRV` / `FIPR` / `FSCA`) | `162` MIPS | `282` MIPS | **1.74x** |

### Headless Vulkan game workloads (`dcemu-dev --cpu jit --gpu vk`, 640x480 1x)

Upgrading `forge-sh4-jit` with native MMU (`MMUCR.AT == 1`) execution, inline L2 SMC filtering,
and native `FRCHG`/`FPSCR`/`LDC SR` lowering alongside `dc-pvr-vk` per-sub-palette dirty tracking
and batched in-place texture uploads produced:

| Workload | MMU (`AT=1`) | Before | After | Speedup |
|---|---:|---:|---:|---:|
| 3D fighter live combat (2,400 frames) | No | `139.8` fps (CPU `5.54` ms/f) | **`260.5` fps** (CPU `2.60` ms/f, GPU `3.1-4.5` ms/f) | **1.86x** |
| 2D arcade fighter (300 frames) | No | `62.5` fps | **`126.2` fps** | **2.02x** |
| Katana MMU shooter (300 / 1,200 frames) | Yes | `53.0` fps | **`261.2` fps** (300f) / **`250.0` fps** (1,200f) | **4.93x** |
| Katana MMU rail shooter (300 frames) | Yes | `56.0` fps | **`238.5` fps** | **4.26x** |
| Windows CE (`0WINCEOS.BIN`) title (300 frames) | Yes | `33.7` fps | **`64.7` fps** | **1.92x** |

On the 2,600-frame live 3D combat GPU profile, frames exceeding 16 ms dropped from **27 to 4**
(-85%), character-select palette cycling dropped from **12.1-21.8 ms/frame to 0.18 ms/frame**, and
worst-case texture upload spikes dropped from **68.1 ms to 29.1 ms** (-57%).

### Verification

- **SH-4 ISA equivalence:** 228/228 external `SingleStepTests/sh4` instruction groups pass on both
  `forge-sh4` and `forge-sh4-jit` (including FPU, MMU, and delay-slot corner cases).
- **Vulkan validation:** `VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation cargo test -p dc-pvr -p dc-pvr-vk -- --test-threads=1` passes with zero validation errors.
- **Savestate reload equivalence:** verified via `dcemu-dev reload` across JIT and interpreter
  modes.

## Reproducing locally

```
# Run SH-4 interpreter and JIT benchmarks / tests in ../dcemu-forge
cargo test --release --manifest-path ../dcemu-forge/Cargo.toml -p forge-sh4 -p forge-sh4-jit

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
- `AArch64` hosts currently run the `forge-sh4` interpreter until the ARM64 JIT backend lands.
