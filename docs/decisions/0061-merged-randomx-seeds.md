# 0061 — Merged RandomX seeds: values, eviction, and cache misses

Date: 2026-10-21 · Status: **decided, not built** (owner: "4b yes once the review agent checks the values against Monero's RandomX seed schedule, with test vectors", then "confirm a cache miss recomputes rather than rejecting the block, then G = 128 is fine"). Replaces ADR 0017's merged-seed values (Open Decision #9, Monero merge-mining parameters) and settles `multi-algo.md` §12 question 3. Spec: `docs/spec/multi-algo.md` §8.2 (draft; built with multi-algo in P5-4). Vectors: `tests/vectors/merged_seeds.py` and `.json`.

## Decision

1. **Values:** `K = 6,144`, `U = 360`, `S = 3`, `G = 128`, replacing ADR 0017's `K = 12,288, S = 2`.
2. **A full set of slots evicts, it doesn't refuse.** When `S` merged seeds are live, introducing a new one evicts the live seed whose most recent use is oldest.
3. **The rule's text, made exact:**
   - a seed's `f` is its **latest** introduction;
   - "another seed introduced within `G`" means `h − i ≤ G`, and a seed's own earlier introduction doesn't count;
   - blocks cancelled by stakers count as uses (the rule reads headers only).
4. **A cache miss never makes a block invalid.** Which seeds may be used is decided by the rule from headers alone. A node that doesn't hold a valid seed's RandomX cache builds it (about 0.5–1 s) and verifies. It never refuses the block for that, because refusing would make validity depend on each node's history.

## Why (the independent check, 2026-10-21)

**Monero's schedule, from its source** (`src/crypto/rx-slow-hash.c`):
- the seed height is `(h − 64 − 1) & ~2047` (0 up to height 2,112);
- one seed is in use for 2,048 Monero blocks, about 68.3 hours at Monero's 120 s.

At KSTD's 60 s overall spacing that is about 4,096 KSTD blocks, so:
- **`K = 6,144`** covers a seed's life with 50% margin;
- **`U` and `S`** let the old and new seeds overlap at each change, with a spare slot for a deep Monero reorganisation;
- simulated honest refusals were about 0% for Monero block times of 120–240 s;
- ADR 0017's values refused about 60% of honest merged blocks.

**The first draft could be squatted cheaply.** KSTD can't tell a real Monero seed from an invented one, and a block that squats a slot is paid like any other. In simulation:
- a miner with 1% of RandomX blocks used `G = 512` to deny about 4.7% of honest merged blocks;
- with 10%, refusing introductions while the slots were full let it deny about 38%.

**Eviction fixes it.** A seed that honest miners use is never the least recently used, so made-up seeds evict each other. With eviction and `G = 128`, a 10% squatter denied about 1.9%. `G` only needs to limit cache rebuilds, about a second each.

**Not chosen:** making a made-up seed cost real work (a RandomX work floor on the seed's Monero block). Much more complex, and eviction already bounds the harm.

## Effects

- Open Decision #9's settled values change to these.
- Up to 2 native and 3 merged RandomX caches, about 1.3 GB at worst (`multi-algo.md` §11). Each is built on demand and dropped when unused.

## Tests (with P5-4)

- **Vectors** (`merged_seeds.json`, from a separate implementation):
  - Monero seed heights at epoch boundaries;
  - the `U`, `K` and `G` boundaries;
  - a seed's own reintroduction;
  - eviction of the least recently used seed, and an evicted seed coming back;
  - a seed in steady use surviving squatting.
- **A cache-miss test:** a node restarted with no caches, and one checking a side branch, both accept a valid merged block after building the cache.
- **Bounded rebuilds:** a peer can't make a node build caches for a branch that couldn't become the most-work chain (the check order in `multi-algo.md` §2).
