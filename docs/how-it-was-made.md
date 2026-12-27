# How it was made

`dcemu` is our own MPL-2.0 implementation of the Sega Dreamcast written from public documentation
and tests. See [from-scratch rules](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md)
and [Attribution](../ATTRIBUTION.md).

## Owner decisions vs agent work

| Decision or task | Who | Summary |
|---|---|---|
| License and clean-room / from-scratch policy | Owner | MPL-2.0 from scratch; no GPL Dreamcast emulator sources and no leaked Sega SDK documents |
| Shared SH-4 crate placement | Owner | Place `forge-sh4` in isolated `dcemu-forge` so NAOMI and Atomiswave cores can reuse it later |
| Base settings and 4 optional extras | Owner | Flat Base settings list plus 4 default-built zero-cost extras (`dc-widescreen`, `dc-vmu-overlay`, `dc-texupscale`, `dc-hdpacks`) |
| Milestone 1 workspace, contracts, and docs | Agent (`architect`) | Created `dcemu-forge`, `forge-sh4`, acyclic `crates/*`, `extras/*`, `apps/*`, and initial `docs/` |

## Build order

1. **Milestone 1 (complete):** Isolated `dcemu-forge` with `forge-sh4`, frozen `dc-bus` trait
   contracts, subsystem crate scaffolds, zero-cost extra plug points, live (`Pace::Own`) app +
   `forge-c` + `forge-libretro` + `dcemu-dev` + `dcemu-lab` wiring.
2. **Milestone 2 (planned):** Full SH-4 interpreter, HOLLY bus/DMA/FlashROM, and built-in HLE BIOS.
3. **Milestone 3 (planned):** GD-ROM drive, Maple Bus + VMU, Yamaha AICA + ARM7DI, and 1x software
   PowerVR2 CLX2 renderer.
4. **Milestone 4 (planned):** Vulkan 1.1 OIT hardware renderer (`dc-pvr-vk`) and SH-4 JIT.
5. **Milestone 5 (planned):** `forge-firmware` boundary checks, unattended sweeps, and playtesting.

## What this can and cannot show

Because AI agents write code with human guidance, what models saw during training cannot be ruled
out; therefore `dcemu` is described as our own implementation from public documentation and tests,
not as a legal clean-room. Every hardware rule must be backed by a public document, a hardware test,
or observed game behavior, and any guess is explicitly marked in code and `docs/status.md`.
