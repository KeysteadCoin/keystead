# 0006 — Miner: scope, safety, and the standalone tool

Date: 2026-10-13 · Status: accepted (owner chose "CPU miner now, GPU in phase 5" and "allow mainnet")

## Decisions

1. **One mining core, `crates/miner`**, used by both the wallet's miner tab and `kstd-miner`. The front ends contain no hashing or work-fetching logic.
2. **Phase 3 mines SHA-256d on CPU**, because that is the chain's only algorithm until multi-algo consensus (phase 5). RandomX replaces it as the CPU algorithm then; the KawPow GPU backend is added then. No GPU code was written now, since a SHA-256d GPU kernel would be discarded.
3. **Work comes through a `WorkSource` interface** with two implementations: the in-process node (wallet) and a node over RPC (`kstd-miner solo`). A pool will be a third, in phase 6.
4. **Solo-mining RPC:** the node gained `getblocktemplate <address>` and `submitblock <hex>`.
5. **Defaults:** half the processor's threads. Mining pauses on battery power and above 85 C, resuming below 75 C. Where the system exposes no temperature sensor (common on Windows) the heat check cannot act; Advanced mode says so.
6. **Mining is opt-in everywhere.** Nothing starts it but the Start button or the `solo` command. Locking the wallet stops it, so it never runs with its state off screen.
7. **Rewards go to the wallet's receive address as it was when Start was pressed.**
8. **Regtest throttle:** on a network without difficulty adjustment the miner waits 5 seconds between blocks, because every try wins there.
9. **`kstd-miner` has no developer fee** and never reads keys or wallet files. It validates the payout address (checksum and network) before doing any work.
10. **Mining is allowed on all networks, including mainnet** (owner's choice). ⚠ Until launch this means anyone with a build can produce mainnet blocks, which is at odds with the fair-launch promise. The mainnet genesis block must be re-mined at launch regardless, which discards any such blocks.

## `kstd-miner` today

- `solo`, `bench`, `init`; settings from a TOML file, then `KSTD_*` environment variables, then flags.
- Text or JSON status lines every 10 seconds.
- Exit codes: 0 normal, 2 bad settings, 3 node unreachable or on another network.

## Not done

- Pool mining and stratum (phase 6), merged XMR mining (phase 5).
- GPU devices, CPU affinity, huge pages (meaningful with RandomX).
- The live TUI, the HTTP status API, HiveOS/mmpOS packaging, signed release builds.
- Graceful shutdown on Ctrl-C (there is no state to save; the process just ends).

## Effect on existing chain data

None. No consensus rule changed.