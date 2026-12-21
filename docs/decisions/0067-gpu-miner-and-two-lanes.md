# 0067 — The GPU miner moves up; CPU and GPU lanes at once

Date: 2026-10-22 · Status: accepted (owner: "GPU mining moves up ... no longer deferred"; "CPU and GPU together on one machine"). Changes ADR 0006 ("GPU in phase 5", left open) and the roadmap (phase 3, P5-4f). Design: `docs/design/kstd-miner.md`. Builds in P5-4f, after P5-4b's hash functions; no code yet.

## Decision

1. **The KawPow GPU miner ships in P5-4f, before the public testnet**, alongside the RandomX CPU miner: OpenCL first (AMD and NVIDIA), CUDA later (Open Decision #10). It lives in `crates/miner`, shared by the wallet's Mine tab and `kstd-miner`, which keep no hashing or stratum logic of their own.
2. **One machine mines both lanes at once:** RandomX on the CPU and KawPow on the GPU, each a separate lane in the miner core, so one lane failing never stops the other.
3. **Simple mode:** the single Start/Stop button detects the hardware and runs every lane the machine supports. The status names each lane in plain words: "CPU mining · GPU mining" (or just one).
4. **Advanced mode:** each lane has its own on/off switch and settings: CPU threads; GPU device and intensity; pool URL and worker name per lane.
5. **Defaults:**
   - with the GPU lane on, one CPU core stays free for it (it needs a core to feed the GPU);
   - before RandomX fast mode (about 2.3 GB), check free memory; if it's short, use light mode and say so plainly ("Using the low-memory mode: slower, but this computer doesn't have 2.3 GB free").
6. **Safety, per device:** pause on battery, and on high temperature measured separately for the CPU and each GPU; a hot GPU pauses only the GPU lane. Mining stays opt-in: it never starts on its own, never runs hidden, and each lane is always visibly on or off (`docs/design/engineering-rules.md`, Mining is always opt-in).
7. **Tests:** both lanes mining at once on regtest with real hashes (each lane finds blocks the node accepts); one lane failing (for example, the GPU device lost) while the other keeps mining; a thermal pause on one device that leaves the other lane running; known-answer vectors on every backend, a GPU result that differs from the CPU reference being a release blocker (`kstd-miner.md`).

## Why

- ADR 0066 needs a KawPow lane mined from genesis, and home GPU miners are what keep it mined after the founder's rig; a GPU miner that arrives after the public testnet leaves the lane to the founder alone.
- Running both lanes on one machine is the cheapest way for a home miner to cover two of the four algorithms.

## Consequences

- P5-4f grows: an OpenCL KawPow kernel checked against Ravencoin's vectors (the reference bindings come with P5-4b), device enumeration, per-device temperature reading, and the two-lane scheduler.
- **Antivirus and trust:** a GPU miner in a wallet raises the same cryptojacking flags as the CPU miner; code signing and the visible on/off state matter more.
- GPU temperature reading differs by vendor and platform; where it can't be read, the GPU lane says so and stays off by default in Simple mode rather than mining blind.
