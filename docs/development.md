# Development

## Building and checks

`dcemu` points its `forge-*` dependencies at the isolated sibling checkout `../dcemu-forge` during
initial bring-up. Run the full workspace check suite with:

```
./tools/check.sh
```

Individual checks:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo deny check`
- `forge-docs check .`

## Headless developer CLI (`dcemu-dev`)

```
cargo run -p dcemu-dev -- info path/to/game.gdi
cargo run -p dcemu-dev -- run path/to/game.bin --frames 60
cargo run -p dcemu-dev -- reload path/to/game.bin --frames 20
```

To run local BIOS syscall boundary inspection against an owner's own local console dump (never
enabled in standard builds, CI, or releases):

```
cargo run -p dcemu-dev --features firmware -- firmware /path/to/local/dump.bin
```

## Unattended compatibility lab (`dcemu-lab`)

```
cargo run -p dcemu-lab -- identify path/to/game.gdi
cargo run -p dcemu-lab -- sweep path/to/game.gdi
```
