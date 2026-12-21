# 0071 — Monero merged mining: how P5-4e is built

Date: 2026-10-22 · Status: **decided** (owner: "go with your recommendations, start e1"). Builds `docs/spec/multi-algo.md` §8.2–§8.4 (adopted, ADR 0068) with ADR 0061's seed values.

## Decision

1. **Keccak-256 from RustCrypto's `sha3` crate** (its `Keccak256`, Monero's `cn_fast_hash`). Widely used, the same family as the `sha2` and `scrypt` crates already in the tree. Monero's cryptography is never written here.
2. **The parent coinbase cap is 100,000 bytes**, as `multi-algo.md` §2 proposed (room for P2Pool coinbases, one output per miner). The whole proof stays at 101,000, measured on KSTD's encoding as a validity rule, as for AuxPoW.
3. **P2Pool's merge-mining RPC is built in the node now** (`merge_mining_get_chain_id`, `merge_mining_get_aux_block`, `merge_mining_submit_solution`): three small methods, and the only way to test against real P2Pool. `kstd-mm-proxy` (XMRig and solo monerod) stays after the core RandomX miner (ADR 0016).
4. **Vectors:** real Monero blocks for the hashing chain, and real P2Pool merge-mined blocks. If no real block with more than one aux chain can be found, multi-chain trees are synthetic, checked by a separate Python implementation, and the vectors' notes say so.
5. **A live run** against a local monerod (stagenet) and P2Pool is a manual pre-testnet gate item, not a CI test.

## Order of work

e1 Monero primitives (Keccak, varints, the miner-transaction parser on a pinned format table, transaction hash, tree hash, hashing blob); e2 the proof (`PowProof::Monero`, 0x02) with the tag, slot and aux tree; e3 the merged-seed rules; e4 node and light-client wiring (light: one cache, batches grouped by seed); e5 the P2Pool RPC, vectors, spec text, separate review.

## Built choices, confirmed (owner, 2026-10-22: "keep both")

6. **Which seed a P2Pool template names.** A KSTD header commits to its RandomX seed, but P2Pool asks for a template before saying which Monero seed it mines with (it sends the seed only with a solution). The node learns Monero's seed per Monero seed epoch from the solutions it receives (the coinbase holds the Monero height); a template names the seed learned for the Monero height P2Pool asks with, else the merged seed the chain used last, else the native seed. A solution under another seed is refused and teaches the right one, so at most one solution is lost per node at each Monero seed change (about every 68 hours). Not chosen: asking a monerod for the seed (a new outside dependency for the node).
7. **P2Pool's calls are served on a separate listener with no token** (`kstd-node --merge-mining-rpc <addr>`, off unless given, intended for 127.0.0.1). P2Pool can't send the RPC token. The listener answers only the three merge-mining calls; it reveals nothing secret and only hands out templates and takes blocks, which anyone can do over P2P. The same HTTP limits apply as on the main RPC. *(2026-11-21, KSTD-01: a non-loopback address is refused at start unless `--merge-mining-insecure` is given, which prints a warning at every start. No token was added: P2Pool can't send one.)*
