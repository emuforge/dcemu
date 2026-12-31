# Releasing

What the repository's workflows build, what artifacts are published across desktop, mobile, and
WebAssembly channels, and how to build release packages locally.

## Pre-releases and stable releases

A push to `main` runs checks and release builds via `.github/workflows/ci.yml`, which delegates to
`emuforge/forge`'s shared `emulator.yml` and `emulator-release.yml` workflows. When every job
passes on `main`, it publishes a GitHub pre-release named by the commit's short hash (prefix
`dcemu-<commit>`). Pushing a version tag (such as `0.1.0` or `v0.1.0`) publishes a stable release
with clean filenames (prefix `dcemu`) so `/releases/latest/download/...` stays constant.

Release notes come from the annotated tag message on version tags (populated from
[Releases](releases.md) by `./harness release`), or the commit message on `main` pre-releases,
followed by the CI report. Published files (shown with `<prefix>` = `dcemu-<commit>` on `main` or
`dcemu` on a stable tag):

| File | What |
|---|---|
| `<prefix>-x86_64-linux-glibc.AppImage`, `.tar.gz` | standalone Linux x86-64 app (glibc 2.28+) |
| `<prefix>-x86_64-linux-lab.tar.gz` | compatibility lab (`dcemu-lab`) for Linux x86-64 (glibc 2.28+) |
| `<prefix>-x86_64-linux-libretro.zip` | dual-export libretro + `forge-c` core (`dcemu_libretro.so` and `.info`) for Linux x86-64 glibc |
| `<prefix>-aarch64-linux-glibc.AppImage`, `.tar.gz` | standalone Linux arm64 app (glibc 2.28+) |
| `<prefix>-aarch64-linux-lab.tar.gz` | compatibility lab (`dcemu-lab`) for Linux arm64 (glibc 2.28+) |
| `<prefix>-aarch64-linux-libretro.zip` | dual-export libretro + `forge-c` core (`dcemu_libretro.so` and `.info`) for Linux arm64 glibc |
| `<prefix>-x86_64-linux-musl.AppImage`, `.tar.gz` | standalone Linux x86-64 app (musl / Alpine) |
| `<prefix>-x86_64-linux-musl-lab.tar.gz` | compatibility lab (`dcemu-lab`) for Linux x86-64 (musl) |
| `<prefix>-x86_64-linux-musl-libretro.zip` | dual-export libretro + `forge-c` core (`dcemu_libretro.so` and `.info`) for Linux x86-64 musl |
| `<prefix>-aarch64-linux-musl.AppImage`, `.tar.gz` | standalone Linux arm64 app (musl / Alpine) |
| `<prefix>-aarch64-linux-musl-lab.tar.gz` | compatibility lab (`dcemu-lab`) for Linux arm64 (musl) |
| `<prefix>-aarch64-linux-musl-libretro.zip` | dual-export libretro + `forge-c` core (`dcemu_libretro.so` and `.info`) for Linux arm64 musl |
| `<prefix>-arm64-macos.zip` | macOS Apple Silicon app (`arm64`, macOS 12+) with bundled `libMoltenVK.dylib`: unpack `dcemu.app` |
| `<prefix>-arm64-macos-libretro.zip` | macOS Apple Silicon libretro + `forge-c` core (`dcemu_libretro.dylib` and `.info`) |
| `<prefix>-arm64-ios.ipa` | unsigned/ad-hoc iOS arm64 app with bundled `MoltenVK.framework` for sideloading |
| `<prefix>-arm64-ios-core.zip` | `forge-c` core framework (`dcemu_core.framework`) for iOS arm64 |
| `<prefix>-x86_64-windows.zip` | portable Windows x86-64 app (`dcemu.exe` with static MSVC CRT and companion libretro DLL) |
| `<prefix>-x86_64-windows-libretro.zip` | standalone Windows x86-64 libretro + `forge-c` core (`dcemu_libretro.dll`, `.info`, and install script) |
| `<prefix>-arm64-android.apk` | signed Android app for arm64 devices |
| `<prefix>-arm64-android-libretro.zip` | Android arm64 libretro + `forge-c` core (`dcemu_libretro_android.so` and `.info`) |
| `<prefix>-wasm32.zip` | zero-import WebAssembly bundle (`dcemu.wasm`, `dcemu.json`, `emuforge-wasm.mjs`, `emuforge-wasm.d.ts`, `emuforge-gpu.mjs`, `emuforge-gpu.d.ts`, `emuforge-worker.mjs`, `dcemu-gpu.mjs`) |
| `SHA256SUMS` | SHA-256 checksums of all release artifacts above |
| `ci-report.json` | CI job summary and timings (added after publish; not in `SHA256SUMS` and not attested) |

Each artifact carries a GitHub build provenance attestation:

```sh
gh attestation verify <file> --repo emuforge/dcemu --signer-repo emuforge/forge
```

`dcemu --version` prints the version or commit the binary was built from.

## Downstream ecosystem distribution

After `.github/workflows/ci.yml` succeeds on a push to `main` or a version tag,
`.github/workflows/report.yml` runs `emuforge/forge`'s `build-report.yml` to attach
`ci-report.json`, post a build notice to Discord, and dispatch downstream publishes across the
emuforge ecosystem:

- **`emuforge/hub`:** Updates `manifest.json` with the new SHA-256-verified `forge-c` core
  artifacts so the [emuforge frontend](https://emuforge.org/frontend/) and
  [emuserver](https://emuforge.org/server/) can install or update `dcemu` on demand.
- **`emuforge/wasmemu`:** Publishes `<prefix>-wasm32.zip` (alongside `wasmemu-ui.wasm` and
  `emuforge-worker.mjs`) to `wasmemu.emuforge.org`'s `stable` channel on version tags and
  `nightly` channel on `main` pushes ([wasmemu](https://emuforge.org/web/)).
- **`emuforge/emuforge.github.io`:** Rebuilds the site, release download links, and `docs/` pages
  at `emuforge.org/emulators/dcemu/`.

## Local checks and release builds

Run the full check suite (`format`, `clippy`, `tests`, `bins`, `licenses`, `markdown`) and verify
the WebAssembly target before preparing any release:

```sh
./tools/check.sh
cargo check --target wasm32-unknown-unknown -p dcemu-wasm --locked
```

Build native release targets locally from `repos/dcemu`:

```sh
cargo build --release -p dcemu -p dcemu-core -p dcemu-libretro -p dcemu-dev -p dcemu-lab
```

With Docker/Podman and a sibling checkout of `emuforge/forge`, platform release scripts match CI:

- **Linux (`glibc` and `musl`, `x86_64` and `aarch64`):**
  - `../forge/release/build-linux.sh .` (inside `manylinux_2_28`, glibc 2.28+)
  - `LIBC=musl ../forge/release/build-linux.sh .` (inside Alpine 3.21, dynamic musl)
- **macOS (`arm64` with MoltenVK):** `ARCHS=arm64 MOLTENVK=brew ../forge/release/build-macos.sh .`
- **iOS (`arm64` with MoltenVK):** `../forge/release/build-ios.sh .`
- **Windows (`x86_64` `+crt-static`):** `../forge/release/build-windows.sh .`
- **Android (`arm64`):** `../forge/release/build-android.sh .`
- **WebAssembly (`wasm32` `+simd128`):** `../forge/release/build-wasm.sh .`

## Workflows

| Workflow | Runs on | Does |
|---|---|---|
| `ci.yml` | pull requests, pushes to `main`, version tags (`[0-9].*`, `v[0-9].*`) | calls `emuforge/forge`'s `emulator.yml` (`format`, `clippy`, `tests`, `bins`, `licenses`, `markdown`) and `emulator-release.yml` (Linux x86-64/arm64 glibc + musl, macOS arm64 with MoltenVK, iOS arm64 with MoltenVK, Windows x86-64, Android arm64, WebAssembly, and GitHub release publishing) |
| `report.yml` | completion of `ci.yml` | calls `emuforge/forge`'s `build-report.yml` to attach `ci-report.json`, post a Discord notification, and dispatch `publish.yml` to `emuforge/hub`, `emuforge/wasmemu`, and `emuforge/emuforge.github.io` |

CI has no game files, external test archives, or Vulkan GPU attached; tests requiring external
test data or a Vulkan device print a skip notice and pass.
