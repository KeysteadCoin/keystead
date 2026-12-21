# 0072 — Headers-first presync, bans for failed proofs, minimum chain work

Date: 2026-10-22 · Status: **decided** (owner, answering the open question on the P5-4e review's H1: "A. Build headers-first presync as its own task and add it to the pre-testnet gate, with ADR 0061's bounded-rebuilds test. Also now, separately: ban (not just disconnect) a peer that sends a block whose proof of work fails, for 24h, with a test that an honest heavier reorg still works; and add a per-release minimum-chain-work parameter that header sync enforces.")

## The problem

A peer can make a node build a 256 MB RandomX cache (about 1 s of CPU) per junk block: a block off any known parent with correct bits, a well-formed Monero proof with junk work, and a fresh invented merged seed passes the seed rule against its own parent, so the cache is built before the work is found to fail. It widens the KNOWN GAP in `Chain::accept_block`; `multi-algo.md` §2 and §8.2 rely on headers presync, which wasn't built.

## Decision

1. **Headers-first presync is built as its own task before the public testnet** (pre-testnet gate): a node takes a branch's headers first, totals their claimed work from `bits`, and checks proofs and fetches blocks only for a branch whose claimed work would beat its tip. ADR 0061's bounded-rebuilds test ships with it. It closes the whole KNOWN GAP.
2. **Now: a peer that sends a block whose proof of work fails is banned for 24 hours**, not only disconnected. "Fails" means the proof itself: work short of the target, a wrong KawPow mix, a bad AuxPoW or Monero proof, a nonzero nonce on a merged block, or a proof kind the algorithm can't use. Cheaper refusals (a bad seed, a wrong parent, a time out of range) still only end the connection; a local engine failure is never the peer's fault. Bans are by IP address (address group) for inbound peers and by the dialled address for outbound ones, so a ban on one inbound host never blocks a node we chose to dial. Bans live in memory and end on restart. A test shows an honest heavier branch is still taken after a liar is banned.
3. **Now: a minimum chain work per release** (`Params::min_chain_work`), the work of a recent block on the real chain, set at each release like the assumed checkpoint. Header sync enforces it: a light client doesn't treat a chain with less work as the network's (it keeps syncing and says the chain is too short to trust), and presync will refuse lower-work header chains outright. The node reports whether its own chain has reached it. Regtest and testnet use 0 until a release sets them; mainnet's is set before launch.

## Effects

- Pre-testnet gate: presync and its bounded-rebuilds test.
- No consensus change: bans and the minimum work are node and light-client policy.
