# Standalone miner (`kstd-miner`)

Merged from the `SERVICE_NODES.md` addendum (Part 2) on 2026-10-14. Decisions: ADRs 0003 and 0006. Open questions: Open Decision #10.

Built so far (ADR 0006, ADR 0026): `bench`, `solo` and `init`, on the shared `crates/miner` core; the read-only status API with token-gated pause/resume; a clean stop on Ctrl-C; and the wallet's export of a `kstd-miner` config. RandomX (CPU) and KawPow (GPU, `--gpu`) are built (P5-4f, ADR 0067). **Pool mode (2026-12-15, item 4):** `kstd-miner pool --address <addr> --network testnet [--worker name] [--gpu N]` mines for the official pool only, over stratum TLS pinned to the certificate the release names (ADR 0118; `crates/miner/src/official_pool.rs`, shared with the wallet so the two can't pin different keys). There is no plain-text pool mode and no other pool for now: a plain connection's payout address can be rewritten on the way. One connection per lane; it exits with code 3 if any lane gets no work from the pool within 25 s (unreachable, or the address or worker refused), then reconnects with backoff while running; the status line adds each lane's accepted and rejected shares. On mainnet it mines for the official mainnet pool (`mainnet-pool.keysteadcoin.com:3443`, pinned; set 2026-12-20, ADR 0105's addendum). Failover across several pool URLs, and other pools with their own pin, are later.


## Status: CONFIRMED design · built (see above); failover and the TUI later

## Summary
A headless command-line miner for experienced miners and rig operators. It is a **separate binary** built on the **same `crates/miner` library** the wallet's miner tab uses. The two must never drift into separate implementations: the wallet tab and `kstd-miner` are two front ends on one mining core.

## Scope
| Algo | Covered by `kstd-miner`? | Notes |
|---|---|---|
| RandomX (CPU) | **Yes** | Primary target |
| KawPow (GPU) | **Yes** | OpenCL first (AMD + NVIDIA), CUDA backend later |
| SHA-256 (AuxPoW) | No | ASICs run their own firmware. Publish stratum endpoints and merge-mining docs for pool operators instead. |
| Scrypt (AuxPoW) | No | Same as SHA-256 |

## Repo placement
```
apps/
  kstd-miner/        # thin CLI binary: arg parsing, config, TUI/log output, API server
crates/
  miner/             # shared mining core (already used by the wallet): all hashing, device mgmt, stratum
```
`apps/kstd-miner` contains **no hashing or stratum logic**. Anything it needs that isn't in `crates/miner` gets added there, so the wallet benefits too.

## Features
**Modes**
- **Pool:** stratum v1 client with failover across multiple pool URLs, in priority order. Stratum v2 is a later task.
- **Solo:** mines against a local or remote `node` via RPC (`getblocktemplate` equivalent and `submitblock`). Requires RPC user/password or cookie auth.
- **Benchmark:** `kstd-miner bench` reports hashrate per device and algo without connecting anywhere.
- **Merged XMR + KSTD (CPU):** mines Monero and KSTD with the same RandomX hashes. Connects to a Monero pool/P2Pool or a local monerod alongside a KSTD node. See Part 3.

**Devices**
- CPU: thread count, CPU affinity, huge pages (with a clear per-OS message on enabling them), RandomX fast/light mode.
- GPU: enumerate devices, select by index (`--devices 0,2,3`), set intensity/work size per device.
- Safety: per-device temperature limit with throttle then pause, and auto-resume when cooled. Fan control is out of scope; leave it to the OS or rig software.

**Config**
- Priority order: TOML config file, then environment variables, then CLI flags (flags win).
- `kstd-miner init` writes a commented example config.
- The payout address is required and checksum-validated at startup. The miner refuses to start if it's invalid.
- **No private keys, ever.** The miner only needs a payout address. It must not read wallet files or seeds.

**Monitoring**
- Readable log output by default; JSON logs via `--log-format json`.
- Optional live TUI (`--tui`): per-device hashrate, temperature, accepted/rejected shares, pool latency.
- Optional HTTP API (`--api 127.0.0.1:4068`), **read-only and bound to localhost by default**. Binding to a non-local address prints a warning and requires `--api-allow-remote`. Endpoints: summary, per-device stats, pool status. Control endpoints (pause/resume) are disabled unless `--api-token` is set.
- Documented exit codes, so rig watchdog scripts can restart the miner on failure.

**Platforms & distribution**
- Linux x86_64 (primary for rigs), Windows x86_64, macOS (CPU only).
- Static or self-contained binaries; no installer.
- Package for **HiveOS** and **mmpOS** custom-miner formats, since that's where rig operators look for miners.
- Reproducible builds, signed releases, published SHA-256 checksums.
- Antivirus will flag mining binaries. Code-sign the Windows build and add a README section explaining false positives and how to verify the checksum.

## Two lanes on one machine (ADR 0067)
The GPU miner ships in P5-4f with the RandomX CPU miner, before the public testnet. One machine mines both at once: RandomX on the CPU and KawPow on the GPU, as separate lanes in `crates/miner`, so one failing never stops the other.
- **Simple mode:** one Start/Stop button runs every lane the hardware supports; the status says "CPU mining · GPU mining".
- **Advanced mode and `kstd-miner` flags:** each lane on or off, CPU threads, GPU device and intensity, pool URL and worker name per lane.
- **Defaults:** one CPU core stays free while the GPU lane runs; RandomX fast mode only with about 2.3 GB free, else light mode with a plain note.
- **Safety:** battery and temperature checked per device; a hot GPU pauses only the GPU lane. Opt-in, never automatic, each lane visibly on or off.
- This is not "GPU dual mining" (open question 4, two coins on one GPU), which stays deferred.

## Fees
- **SETTLED: `kstd-miner` has no dev fee, ever.** The dev fund and liquidity pool are already funded through the consensus block split and the 1% pool fee. Do not add any fee, donation default, or time-slice mining to another address. "0% miner fee" can be stated in the README and release notes as a selling point.

## Testing
- Hash correctness: known-answer test vectors for RandomX and KawPow on every backend (CPU, OpenCL, CUDA). A GPU result that differs from the CPU reference is a release blocker.
- Stratum: integration tests against a mock pool covering failover, reconnect, stale shares, and difficulty changes.
- Solo: a regtest test that mines and submits a valid block.
- Config: an invalid address, missing pool, or bad device index each produce a clear error, never a panic.

## Open questions (ask before implementing)
1. Stratum v2 in v1, or later?
2. ~~Does CUDA ship at launch, or after OpenCL?~~ Settled: OpenCL first, CUDA later (ADR 0016, Open Decision #10); the OpenCL GPU miner ships in P5-4f (ADR 0067).
3. Should the wallet's miner tab offer "export my settings to a kstd-miner config" for users who outgrow the GUI?
4. **GPU dual mining (deferred, post-launch).** KawPow can't be merge-mined: Ravencoin and the other KawPow chains don't support it. Claymore-style dual mining (running a second, compute-bound algo on idle GPU cores) works poorly on KawPow, because ProgPoW keeps both memory and compute busy, so the second coin costs real KSTD hashrate. Revisit only if rig operators ask for it. Don't build it speculatively.
