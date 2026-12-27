# Development

## Building and checks

During local bring-up, `dcemu` points its `forge-*` workspace dependencies at the isolated sibling
checkout `../dcemu-forge`. Run the full workspace check suite with:

```
./tools/check.sh
```

`tools/check.sh` accepts individual step names (`format`, `clippy`, `tests`, `licenses`,
`markdown`) and runs:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo deny check`
- `forge-docs check .`

To build release binaries for standalone, `forge-c`, libretro, dev, and lab targets:

```
cargo build --release -p dcemu -p dcemu-core -p dcemu-libretro -p dcemu-dev -p dcemu-lab
```

To build Rust API documentation locally (not published on `emuforge.org`):

```
cargo doc --workspace --no-deps
```

## Headless developer CLI (`dcemu-dev`)

`dcemu-dev` provides headless inspection, frame stepping, screenshots, savestate reload checks,
and extra/renderer overrides:

```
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
- `--firmware PATH` (loads an owner's local 2 MiB Boot ROM dump for local comparison only)

### Opt-in `firmware` feature (developer-only)

> **Warning:** `--features firmware` and `--firmware PATH` are strictly for local developer
> boundary comparison using a dump of the developer's own console. The `firmware` feature is
> never enabled in standard builds, CI artifacts, releases, or published compatibility results.

```
cargo run -p dcemu-dev --features firmware -- firmware /path/to/local/dump.bin
```

## Unattended compatibility lab (`dcemu-lab`)

`dcemu-lab` always runs the pure software core with zero optional extras enabled (Commandment 8)
and opens game files strictly read-only:

```
cargo run --release -p dcemu-lab -- identify path/to/game.cue
cargo run --release -p dcemu-lab -- sweep path/to/game.cue --frames 60
```

## Verifying `dcemu-libretro` with `forge-libretro-check`

Because `dcemu` is a live (`Pace::Own`) core, pass `--live` to `forge-libretro-check` (built from
`../dcemu-forge`) with `dcemu_libretro.so` and `packaging/libretro/dcemu_libretro.info` staged
together:

```
forge-libretro-check /path/to/staged/dcemu_libretro.so path/to/game.cue \
  --frames 240 --picture /tmp/libretro.png --live
```

## External SH-4 instruction tests (`SingleStepTests/sh4`)

`forge-sh4` and `forge-sh4-jit` include ignored integration tests that run external
`SingleStepTests/sh4` JSON/gzip vectors (MIT license; kept outside the repository):

```
SH4_TESTS=/path/to/SingleStepTests/sh4/v1 \
  cargo test --manifest-path ../dcemu-forge/Cargo.toml -p forge-sh4 -- --ignored

SH4_TESTS=/path/to/SingleStepTests/sh4/v1 \
  cargo test --manifest-path ../dcemu-forge/Cargo.toml -p forge-sh4-jit -- --ignored
```

## Vulkan validation layers

To run `dc-pvr` and `dc-pvr-vk` tests with Khronos Vulkan validation enabled:

```
VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
  cargo test -p dc-pvr -p dc-pvr-vk -- --test-threads=1
```
