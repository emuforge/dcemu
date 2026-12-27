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
| `forge-sh4` MMU fast path | Delegating MMU-enabled execution (`MMUCR.AT == 1`) in `Sh4Jit::run` to `forge_sh4::Sh4::run` block-cached execution instead of single-instruction stepping, with speculative decode lookahead guarded against mutating MMU fault state | Exact same UTLB/ITLB translation, fault codes, and cross-page delay-slot `SPC` rules as single-stepping; verified by `mmu_cross_page_delay_slot_itlb_miss_saves_branch_spc` |
| `forge-sh4-jit` (`x86_64` SSE2) | Pure-Rust x86-64 SSE2 basic-block emitter using `forge-jit-memory` for integer, branch, load/store, and packed-float (`FIPR`/`FTRV`/`FSCA`) sequences with inline Main RAM fast paths and SMC/DMA page invalidation | Verified instruction-for-instruction against 228/228 external `SingleStepTests/sh4` groups (`cargo test -p forge-sh4-jit -- --ignored`) and `dcemu-dev reload` state equivalence |
| `dc-pvr-vk` zero-copy presentation | Unix DMA-BUF (`Screen::dmabuf_push`) and external-memory (`Screen::share`) direct GPU texture handoff for both 3D renders and 2D VRAM scanout frames | Eliminates per-frame GPU-to-CPU readback and CPU-to-GPU re-upload in standalone `dcemu`; falls back automatically to CPU RGBA readback for libretro or when sharing is unavailable |
| `dc-pvr` / `dc-pvr-vk` VRAM dirty tracking | Page-granularity VRAM dirty flags for both 64-bit (`0x0400_0000`) and 32-bit (`0x0500_0000`) apertures | Avoids re-decoding and re-uploading unchanged textures while guaranteeing immediate invalidation whenever CPU, CH2 DMA, or PVR-DMA writes to VRAM |

## Measured benchmarks

Measured locally on an **AMD Ryzen 9 5950X 16-Core Processor** (Linux `x86_64`, release builds,
`dcemu-forge` commit `306243b` and `dcemu` commit `6023625` plus MMU block-cache follow-up):

### SH-4 CPU microbenchmarks (`forge-sh4` interpreter vs `forge-sh4-jit`)

| Benchmark workload | `forge-sh4` interpreter | `forge-sh4-jit` (x86-64 SSE2) | Speedup |
|---|---|---|---|
| Integer + Main RAM + Branch loop | `447` MIPS | `3,202` MIPS | **7.17x** |
| Dense vector FPU (`FTRV` / `FIPR` / `FSCA`) | `162` MIPS | `282` MIPS | **1.74x** |

### MMU-enabled SH-4 workloads (`MMUCR.AT == 1`)

Upgrading `Sh4Jit::run`'s MMU fallback from single-instruction stepping to `forge-sh4`'s
block-cached `cpu.run` loop produced:

- **6.25x** wall-clock speedup on Katana titles running with `MMUCR.AT == 1` enabled.
- **6.1x** wall-clock speedup on Windows CE (`0WINCEOS.BIN`) titles running under virtual memory.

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
