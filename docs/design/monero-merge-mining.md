# Monero merge mining (RandomX)

Merged from the `SERVICE_NODES.md` addendum (Part 3) on 2026-10-14. The consensus rules (fixed chain-ID slot, seed window) are in `docs/spec/consensus.md` §10. Decisions: ADR 0003. Parameters: Open Decision #9. Proxy timing: Open Decision #10.

## Review notes (2026-10-14)

- The wallet now holds XMR in self-custody (`multi-asset-wallet.md`). The wallet-UX rule below is narrowed to match: **mining** never needs Monero keys, only a payout address, which defaults to the wallet's own XMR account.
- Merge-mining proofs are not covered by the block hash, so they are malleable. A block with a bad proof must never cause its hash to be marked invalid.
- How fork choice weighs work across the four algorithms belongs to the phase-5 header redesign (Open Decision #13).


## Status: CONFIRMED design · not yet implemented

## ⚠ Consensus change that affects existing code
This **changes the project's "Mining & chain security" algorithm table** (now `docs/spec/multi-algo.md`). The RandomX row becomes:
`RandomX | CPU | Built-in wallet miner / pool, plus merge-mined with Monero`.
Merging this addendum means updating that row, the spec, and any RandomX validation code that already exists.

## Summary
Monero also uses RandomX, so Monero miners can mine KSTD with the same work at no extra cost. Tari already merge-mines with Monero this way, so the pattern is proven. This lets KSTD recruit hashrate from the whole Monero CPU mining community without any change to Monero.

**Accepted tradeoff:** Monero hashrate will raise RandomX difficulty, so casual wallet users who mine solo on a laptop earn less KSTD than they would on an algo nobody else mines. The 25%-per-algo target and the 40%-of-last-100 cap keep this contained to the RandomX share of blocks.

## How it works
1. A **merge-mining tag** is placed in the extra field of the Monero coinbase transaction. The tag commits to the KSTD block template hash, and to a Merkle root if other chains are merge-mined at the same time. Follow the existing Monero merge-mining tag conventions used by Tari and P2Pool so standard Monero tooling recognizes it; don't invent a new format.
   - **Fixed slot (prevents one proof backing several KSTD blocks):** KSTD has a constant **chain ID** set at genesis. When the tag is a Merkle root over several chains, KSTD's leaf must sit at one **deterministic slot** computed from the chain ID, a nonce, and the tree size, as Namecoin-style AuxPoW does. Nodes recompute the slot and reject any proof where the KSTD hash is somewhere else. A miner therefore can't pack several competing KSTD block hashes into one tree and mine them all with one piece of work. If the convention being followed doesn't define a fixed slot, define one in the spec and record it as an ADR.
2. The miner hashes the Monero block as usual.
3. If the hash meets **Monero's** target, the Monero block gets submitted to Monero.
4. If the hash meets **KSTD's** RandomX target, a KSTD block is built containing a **Monero merge-mining proof**:
   - Monero block header
   - Monero coinbase transaction (containing the tag)
   - Merkle branch proving that coinbase is in the Monero block's tx tree
   - Monero RandomX seed hash used for this work

## Consensus validation (KSTD nodes)
- Recompute the Monero block hashing blob from the proof, and verify the coinbase Merkle branch.
- Verify the tag in the coinbase commits to **this** KSTD block's header hash.
- Verify the RandomX hash using the **Monero seed hash given in the proof**.
- **Seed rule, computed from the KSTD chain alone.** Validity must never depend on a node's own view of Monero. Nodes following different Monero chains would disagree about KSTD blocks, and the chain would split. KSTD nodes run **no Monero client**.
  - A merged seed hash is valid only for **[K] KSTD blocks after the first KSTD block that used it**. Proposed K = 12,288, about 8.5 days, roughly three Monero seed epochs.
  - At most **[2] merged seeds** may be valid at once. A new seed is accepted only when fewer than 2 are active. Each seed needs its own RandomX verification cache, so this cap stops seed spam from forcing nodes to hold many caches.
  - Track first-use height per seed in consensus state, and rebuild it deterministically on reorg.
  - Note: like all AuxPoW, the proof doesn't need the Monero block to be valid on Monero. The seed limit only bounds precomputation and verifier memory; it isn't what ties the work to Monero.
- **Native RandomX blocks remain valid.** They use KSTD's own seed schedule. Native and merge-mined RandomX blocks share one RandomX difficulty target and one 25% block-share target.
- A merge-mined block must still meet every other consensus rule: the coinbase dev/LP split, PoS committee votes (3 of 5), and per-algo caps. Merge mining changes only **how the PoW is proven**, nothing else.
- Proof-size caps: bound the coinbase transaction size and Merkle branch depth. Treat proofs as hostile input and fuzz the parser.

## Infrastructure
- **Merge-mining proxy (`kstd-mm-proxy`):** sits between standard Monero miners (XMRig) or P2Pool and monerod. It injects the KSTD tag into templates and submits KSTD blocks when a share meets KSTD's target. Existing Monero miners then only need to point at the proxy, with no miner changes.
- **P2Pool:** document and test merge mining with Monero P2Pool, since decentralized Monero miners use it.
  - Built: `kstd-node --merge-mining-rpc 127.0.0.1:<port>` serves P2Pool's three calls without a token (ADR 0071). Since it has no token, only a loopback address is accepted; any other (0.0.0.0 included) is refused at start unless `--merge-mining-insecure` is also given, and then a warning is printed at every start (KSTD-01). For P2Pool on another machine, prefer an SSH tunnel to a loopback listener. Callers from 127.0.0.1 and `::1` are treated as the local P2Pool: they keep their own per-caller limits but stand outside the limits shared by all other callers, so remote callers can't starve them (pentest F-4, F-5).
  - **Running a reverse proxy (nginx, Caddy, an SSH or TLS tunnel endpoint) on the node's host in front of the listener? Start the node with `--mm-local-exempt=false` (or `--no-mm-local-exempt`).** Every caller forwarded by the proxy arrives from 127.0.0.1, so with the exemption on (the default) they would all share the local P2Pool's exemption from the shared limits. With it off, loopback callers count like any other (ADR 0086 item 15).
- **`kstd-miner`:** native "Merged XMR + KSTD" mode (Part 2), using the shared `crates/miner` RandomX code.
- **Pool server (`crates/pool`):** support merged payouts. The 1% pool fee (0.5% dev / 0.5% LP) applies to the **KSTD** reward only; never take a fee from the Monero side.

## Wallet UX
- **Simple mode:** no change. The Start/Stop mining button mines KSTD only, with no Monero setup.
- **Advanced mode:** a "Also mine Monero (merged)" toggle that asks for a Monero payout address and a Monero pool or node. It explains in one line: "Same CPU work, two coins. No speed lost."
- Mining never needs Monero keys; it only takes a Monero payout address. That defaults to a fresh subaddress of the wallet's own XMR account, which the wallet holds in self-custody (`multi-asset-wallet.md`).

## Testing
- Test vectors: real Monero mainnet and testnet blocks with known coinbase/Merkle data, to validate proof parsing and hashing.
- Regtest: run a local monerod (regtest/stagenet) with `kstd-mm-proxy`, and mine blocks that meet KSTD's target but not Monero's, and blocks that meet both.
- Negative tests: wrong tag, tag committing to a different KSTD block, **KSTD hash in the wrong Merkle slot**, **two KSTD hashes in one tree**, a seed past its K-block window, a third concurrent seed, oversized coinbase, broken Merkle branch. Every one must reject cleanly.
- Reorg test: a reorg across a seed's first-use block recomputes seed windows identically on every node.
- Property test: native and merge-mined RandomX blocks together still respect the 25% target and the 40% cap.

## Open questions (ask before implementing)
1. Confirm the seed window K and the concurrent-seed limit.
2. Ship `kstd-mm-proxy` at launch or after the core RandomX miner?
