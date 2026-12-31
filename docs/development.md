# Development

## Building and checks

`dcemu` pins its shared `forge-*` workspace dependencies to a single commit of
`https://github.com/emuforge/forge` in `Cargo.toml`. Run the full workspace check suite with:

```sh
./tools/check.sh
```

`tools/check.sh` accepts individual step names (`format`, `clippy`, `tests`, `bins`, `licenses`,
`markdown`) and runs:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --locked`
- `cargo build --workspace --locked` followed by CLI smoke checks (`--version`, `--help`, and
  `--install-libretro` for `dcemu`; `--help` for `dcemu-dev`; `help` / `--help` for `dcemu-lab`;
  `--version` / `--help` for `dcemu-wasm-compare`)
- `cargo deny check`
- `forge-docs check .`

To verify the WebAssembly core target as well:

```sh
cargo check --target wasm32-unknown-unknown -p dcemu-wasm --locked
```

To build release binaries for standalone, `forge-c`, libretro, dev, lab, and WASM compare targets:

```sh
cargo build --release -p dcemu -p dcemu-core -p dcemu-libretro -p dcemu-dev -p dcemu-lab -p dcemu-wasm-compare
```

To build Rust API documentation locally (not published on `emuforge.org`):

```sh
cargo doc --workspace --no-deps
```

## Headless developer CLI (`dcemu-dev`)

`dcemu-dev` provides headless inspection, frame stepping, screenshots, savestate reload checks,
and extra/renderer overrides:

```sh
# Print canonical SHA-1 game ID and IP.BIN header fields
cargo run --release -p dcemu-dev -- info path/to/game.cue

# Run headlessly with JIT + Vulkan (or --cpu interp, --gpu sw) and save screenshots
cargo run --release -p dcemu-dev -- run path/to/game.cue \
  --frames 240 --cpu jit --gpu vk --scale 2 --fxaa --af 8 \
  --screenshot-at 120,240 --screenshot-dir /tmp/dcemu-shots

# Exercise optional extras or dump texture hashes for HD pack authoring
cargo run --release -p dcemu-dev -- run path/to/game.cue \
  --frames 180 --widescreen 16:9 --vmu-overlay top-right \
  --texupscale 2x --hdpacks /path/to/pack --dump-textures /tmp/dc-texdump

# Script simple button taps (START, A, B, X, Y, UP, DOWN, LEFT, RIGHT)
cargo run --release -p dcemu-dev -- run path/to/game.cue \
  --frames 300 --tap START:120,A:200

# Trace HLE BIOS syscalls at the boundary
cargo run --release -p dcemu-dev -- run path/to/game.cue --frames 120 --trace-syscalls

# Verify savestate save/load equivalence at the midpoint frame
cargo run --release -p dcemu-dev -- reload path/to/game.cue --frames 60 --cpu jit --gpu sw
```

Supported `dcemu-dev run` flags:

- `--frames N` (default `60`)
- `--cpu auto|jit|interp`
- `--gpu auto|vk|sw`
- `--scale 1|2|3|4|6|8`
- `--fxaa`
- `--af 1|2|4|8|16`
- `--widescreen off|16:9|21:9`
- `--vmu-overlay off|top-right|bottom-right|top-left|bottom-left`
- `--texupscale off|2x|4x`
- `--hdpacks DIR`
- `--dump-textures DIR`
- `--tap BTN:FRAME[,BTN:FRAME...]`
- `--screenshot-at F[,F...]`
- `--screenshot-dir DIR`
- `--dump-wav PATH`
- `--trace-audio`
- `--trace-syscalls`
- `--trace-pvr`
- `--load-state PATH` (loads an `EMUFORG` `.state` file or raw `DCEM` savestate before stepping)
- `--save-state PATH` (writes a raw `DCEM` savestate after running `--frames N`)
- `--firmware PATH` (only when built with `--features firmware`; loads an owner's local 2 MiB Boot ROM dump for local comparison)

## Troubleshooting tools (`tools/`)

Zero-dependency Python 3 utilities live in `tools/` for offline triage, large-library sweep
bucketing, and regression checks:

- `tools/bucket_sweep.py`: cluster `dcemu-lab sweep` results (`<id>-<release>/sweep.json`) by
  telemetry signature (WinCE pre-MMU / MMU-idle / rendered-black, Kamui2/PVR2/TA, GD-ROM/BIOS,
  `boot-error`, early vs late-fade `went_black`, silent patterns, and regional sibling splits),
  diff against a baseline sweep (`--compare`), print a Markdown summary table + regression list,
  and optionally emit structured JSON (`--out`):

  ```sh
  PYTHONDONTWRITEBYTECODE=1 python3 -B tools/bucket_sweep.py \
    /tmp/dcemu-sweep/v2 --compare /tmp/dcemu-sweep/v1 --out /tmp/dcemu-sweep/v2/buckets.json
  ```

- `tools/inspect_state.py`: inspect an `EMUFORG` `.state` file or raw `DCEM` savestate without
  needing a disc image. Verifies the FNV-1a checksum, lists every `forge-state` section, decodes
  SH-4 CPU/MMU state, PVR2 registers, AICA active channels and ARM7 state, GD-ROM status, and HLE
  BIOS/GDC fields, and can extract RAM/VRAM/Wave RAM blobs (`--dump-ram`, `--dump-vram`,
  `--dump-wave-ram`, `--json`):

  ```sh
  python3 tools/inspect_state.py path/to/slot0.state --regs
  ```

- `tools/compare_backends.py`: run `dcemu-dev` across `--gpu sw` vs `--gpu vk` (`--mode gpu`),
  `--cpu interp` vs `--cpu jit` (`--mode cpu`), or custom flags (`--mode custom`), comparing
  telemetry and captured PNG screenshots (SHA-256, non-black %, changed pixel %, max/mean RGB
  diff, PSNR, and optional `--diff-dir` heatmaps):

  ```sh
  python3 tools/compare_backends.py path/to/game.cue \
    --mode gpu --frames 180 --screenshot-at 60,120,180 --diff-dir /tmp/dcemu-diff
  ```

- `tools/diff_audio.py`: inspect a single 16-bit PCM WAV dump from `dcemu-dev --dump-wav` (RMS
  dBFS, peak, clipping, DC offset, max sample jump, silence gaps) or compare two WAV dumps
  sample-by-sample with windowed RMS deltas:

  ```sh
  python3 tools/diff_audio.py /tmp/a.wav /tmp/b.wav --window-ms 500
  ```

### Opt-in `firmware` feature (developer-only)

> **Warning:** `--features firmware` and `--firmware PATH` are strictly for local developer
> boundary comparison using a dump of the developer's own console. The `firmware` feature is
> never enabled in standard builds, CI artifacts, releases, or published compatibility results.

```sh
cargo run -p dcemu-dev --features firmware -- firmware /path/to/local/dump.bin
cargo run --release --target-dir target/firmware -p dcemu-dev --features firmware -- \
  compare path/to/game.chd --firmware /path/to/local/dump.bin --frames 120 --detail 4
```

## Unattended compatibility lab (`dcemu-lab`)

`dcemu-lab` runs base hardware settings with zero optional extras enabled (Commandment 8),
defaults to `--cpu auto --gpu software` for portable CI safety, supports `--gpu vulkan` for
hardware-accelerated local sweeps, and opens all game files strictly read-only:

```sh
cargo run --release -p dcemu-lab -- identify path/to/games/ [--count 40]
cargo run --release -p dcemu-lab -- sweep path/to/games/ --jobs 16 --seconds 20 --gpu vulkan --out /tmp/dcemu-sweep
cargo run --release -p dcemu-lab -- summary --out /tmp/dcemu-sweep
cargo run --release -p dcemu-lab -- reload path/to/game.chd --frames 240
cargo run --release -p dcemu-lab -- pack /tmp/dcemu-pack --database ../dcemu-compatibility --out /tmp/dcemu-sweep
```

### High-lane Vulkan sweeping and regression workflow

When sweeping a large Dreamcast library locally on a discrete GPU, benchmark lane counts (`--jobs`)
against VRAM and GPU saturation first rather than assuming the default lane count is optimal.

After a sweep finishes, run `tools/bucket_sweep.py` to cluster failures by telemetry signature
(MMU state, stuck PC, renders, DMA/syscall counts, early `went_black` vs late fades) so one root
cause can fix an entire bucket, and re-run a verification sweep with `--compare` after core timing,
DMA, HLE BIOS, or JIT changes to catch rare cross-title regressions (such as intra-slice JIT
overlay invalidation or G2 DMA register edge cases) that targeted spot checks miss.

## Verifying `dcemu-libretro` with `forge-libretro-check`

Because `dcemu` is a live (`Pace::Own`) core, pass `--live` to `forge-libretro-check` (built from
a sibling checkout of `emuforge/forge`) with `dcemu_libretro.so` and
`packaging/libretro/dcemu_libretro.info` staged together:

```sh
forge-libretro-check /path/to/staged/dcemu_libretro.so path/to/game.cue \
  --frames 240 --picture /tmp/libretro.png --live
```

## WebAssembly build and compare lab (`dcemu-wasm` / `dcemu-wasm-compare`)

Build and smoke-test the zero-import `wasm32-unknown-unknown` (`+simd128`) core and `dcemu-gpu.mjs`
WebGPU/WebGL2 renderer bundle (requires a sibling checkout of `emuforge/forge`):

```sh
../forge/release/build-wasm.sh .
```

To drive the staged browser build locally over HTTP:

```sh
../forge/tools/wasm-gpu-demo.sh . 8088
```

To compare the `"PVR2"` packet backend and literal WebGPU (`WGSL_*`) and WebGL2 (`GLSL_*` ES 3.00)
shaders from `apps/dcemu-wasm/dcemu-gpu.mjs` programmatically against desktop `VulkanPvrBackend`
(using the 3x3 edge-jitter-filtered interior-pixel oracle from `forge-wasm-compare`, optional
`O(log2(N))` draw-op bisection, parallel multi-disc directory sweeps, and 3-panel diff triptychs):

```sh
cargo run --release -p dcemu-wasm-compare -- \
  --backend both --bisect --dedupe-region --limit 80 --threads 6 \
  --frames 720 --sample-from 240 --sample-every 120 path/to/games/
```

## External SH-4 instruction tests (`SingleStepTests/sh4`)

`forge-sh4` and `forge-sh4-jit` include ignored integration tests that run external
`SingleStepTests/sh4` JSON/gzip vectors (MIT license; kept outside the repository; run from a
sibling checkout of `emuforge/forge`):

```sh
SH4_TESTS=/path/to/SingleStepTests/sh4/v1 \
  cargo test --manifest-path ../forge/Cargo.toml -p forge-sh4 -- --ignored

SH4_TESTS=/path/to/SingleStepTests/sh4/v1 \
  cargo test --manifest-path ../forge/Cargo.toml -p forge-sh4-jit -- --ignored
```

## Vulkan validation layers

To run `dc-pvr` and `dc-pvr-vk` tests with Khronos Vulkan validation enabled:

```sh
VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
  cargo test -p dc-pvr -p dc-pvr-vk -- --test-threads=1
```
