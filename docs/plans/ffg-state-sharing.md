# Plan: no full finality-state clone per block — needs the owner's sign-off

Status: **done.** Option 1 built 2026-11-05 and option 2 built 2026-11-06 with `imbl` (ADR 0109 #72). The rest of this page is the plan as it was. Originally: **plan only** (2026-11-04, before mainnet). Nothing committed changes under any option below (the state's commitment, §14, is computed from its contents, which stay the same), but the fix that matters is a change of representation inside consensus code (`crates/consensus/src/ffg_state.rs`) with a dependency choice, so it waits for you. The benchmark that measures it is committed.

## What happens today

- `Chain::ffg_step` (`crates/node/src/chain.rs`) starts each block's finality steps from `parent.state.clone()`: a deep copy of the whole `FfgState` (validators, stakes, unbonding, proven keys, banned keys, the key index).
- Each block's result is kept, as an `Arc<FfgAfter>`, in two caches of **128 states each** (`FfgCache::STATES`; `ffg_cache` and `estimates`), and in a plan's staged states while a branch is checked.
- The light client's derivation (`crates/light/src/derive.rs`) clones it the same way per block.

## Measured (`ffg_state::tests::measure_state_clone`, release, this PC)

| Validators and stakes | One clone | Encoded state | 256 cached states (rough, in memory ≥ encoded) |
|---|---|---|---|
| 1,000 | 0.25 ms | 0.27 MB | ≥ 70 MB |
| 10,000 | 2.2 ms | 2.7 MB | ≥ 0.7 GB |
| 100,000 | 27 ms | 26.8 MB | ≥ 6.9 GB |

At mainnet's 10 KSTD minimum, 100,000 stakes is 1,000,000 KSTD staked: plausible within a few years. Two costs follow:
- **CPU:** 27 ms per block is small at the tip (60 s blocks), but a fresh node syncing millions of blocks pays it per block: about 15 hours per 2,000,000 blocks on clones alone.
- **Memory:** the caches hold whole copies. At 10,000 stakes they already approach a gigabyte if full, which matters on the 2–4 GB seed servers and in the desktop wallet's embedded node. **This is the more urgent half.**

## Options

1. **Bound the caches by size, not count (node only, no consensus code).** Weigh each cached state by its number of validators plus stakes and keep the total under a budget (say 2,000,000 entries, about 0.5 GB at the measured density), always keeping the tip's. Per-epoch states stay in the store as now, so a state that was evicted is rebuilt by replaying at most 19 blocks from its epoch state.
   - Cost: deeper side branches and fork-choice estimates replay more often, and each replayed block still clones. Doesn't fix the CPU half.
2. **Share unchanged parts between states (consensus code, representation only).** Wrap the large fields so a clone copies pointers and a change copies only what it touches:
   - `validators` (append-only, indexed; attestations change flags all over it each block): a chunked list, `Vec<Arc<[Validator; 1024]>>`-style, copying one chunk per changed run. The runs match ADR 0082's 1,024-item commitment chunks, so chunk hashes could later be cached and the §14 commitment made incremental.
   - `stakes`, `unbonding`, `proven`, `banned`, `index` (sorted maps changed by a block's stake transactions): a persistent ordered map with shared nodes. Either a dependency (`imbl`, the maintained fork of `im`, which iterates in key order like `BTreeMap`; licence MPL-2.0, which `deny.toml` would need to allow) or about 300 lines of our own Arc-node B-tree with property tests against `BTreeMap`.
   - Proof that nothing changed: every existing consensus, node and light test, the Python vectors for the commitment, plus a property test that random event sequences give byte-identical encodings and commitments under both representations.
   - A cheap first step inside this option: `Arc`-wrap only the maps (`Arc::make_mut` at each change). It's never worse than today, but at mainnet scale most blocks change `stakes`, so it gains little on its own.
3. **Do nothing before mainnet** and revisit when the registry passes about 10,000 stakes. Not recommended: the memory risk arrives on the seeds and in wallets with no warning, and changing consensus internals on a live network is harder than before launch.

## Recommendation

**Option 1 now** (small, node-only, separately reviewable), and **option 2 before mainnet**, with our own chunked list for `validators` and a decision on `imbl` against our own persistent map for the sorted maps. Option 2 is consensus code: an independent review, determinism checks (iteration order, no hash maps) and the property test above.

**Decision for you (since made, ADR 0109 #72):** approve option 1, and choose `imbl` (adds a dependency and an MPL-2.0 licence exception) or our own map for option 2.
