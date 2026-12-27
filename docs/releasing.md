# Releasing

`dcemu` is currently in local bring-up ahead of its first `0.1.0` alpha release and does not yet
have GitHub Actions release workflows (`.github/workflows/ci.yml`, `report.yml`) enabled.

## Local release builds

Build all five release targets locally from `repos/dcemu`:

```
cargo build --release -p dcemu -p dcemu-core -p dcemu-libretro -p dcemu-dev -p dcemu-lab
```

Produced artifacts in `target/release/`:

- `dcemu` (standalone desktop app)
- `libdcemu_core.so` (Linux `forge-c` v0.2/v0.5 shared library)
- `libdcemu_libretro.so` + `packaging/libretro/dcemu_libretro.info` (dual-export libretro core)
- `dcemu-dev` (headless developer CLI; built without `--features firmware`)
- `dcemu-lab` (unattended compatibility lab runner; pure core with zero extras)

Run `./tools/check.sh` (`format`, `clippy`, `tests`, `licenses`, `markdown`) before preparing any
release candidate.

## Planned CI release targets

Once the sibling `../dcemu-forge` crates merge upstream into `emuforge/forge` and CI workflows are
added, releases cut through `./harness release` will publish:

- Standalone packages (`dcemu`) for Linux (`x86_64`), macOS (`aarch64`), and Windows (`x86_64`),
  plus Android builds when `AArch64` support is ready.
- `forge-c` shared libraries (`dcemu-core`) and dual-export libretro cores (`dcemu-libretro` with
  `dcemu_libretro.info`).
- GitHub Actions build provenance attestation verified with
  `gh attestation verify --signer-repo emuforge/forge` and release notes sourced directly from
  [Releases](releases.md).
