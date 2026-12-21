# 0073 — The KawPow GPU kernel is our own; RandomX tuning before launch

Date: 2026-10-22 · Status: **decided** (owner, answering the open questions for P5-4f). Builds ADR 0067's GPU lane.

## Decision

1. **Our own OpenCL kernel generator**, written from the public KawPow/ProgPoW specification (EIP-1057 and Ravencoin's parameters) and the vendored Apache-2.0 CPU reference. kawpowminer's GPL-3.0 kernel is not used, so the miner binaries (and the wallet) stay MIT.
2. **Every GPU result is checked against the CPU reference** (`CpuKawPow`): known-answer vectors on every backend, and a GPU result that differs from the reference is a **release blocker**. The node verifies every block with the reference anyway, so a wrong GPU answer can never get a bad block accepted; the check is about miners wasting work.
3. **Hardware:** tested on the AMD RX 5700 XT now, and on an NVIDIA card before release.
4. **Correctness over speed:** about half of kawpowminer's speed is acceptable for the built-in miner.
5. **`opencl3` with runtime loading:** builds need no OpenCL SDK, and the wallet runs (CPU lane only) on a machine without OpenCL.
6. **Fallback:** if the OpenCL backend isn't done when the public testnet starts, the founder's KawPow lane runs on the CPU reference device.
7. **RandomX before launch (founder lane):** large pages and one mining thread per physical core. On the pre-testnet list.
