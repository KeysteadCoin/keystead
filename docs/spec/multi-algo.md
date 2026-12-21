# Keystead consensus: header v4, four algorithms, merged mining, stake root

> **Status: revision 3, ADOPTED (owner, 2026-10-22, after the outside expert review passed; ADR 0068). Being built in P5-4c.** When built, it replaces `consensus.md` §4 (header and proof-of-work rules), §4.4 (the work term), §5 and §10.1–10.2; `consensus.md` is updated with the code. The owner answered §12's questions 6–11 on 2026-10-22.
>
> **Decisions taken:** the owner's "go" on the phase 5 plan (A–E):
> - the format starts at genesis;
> - each block's work is the geometric mean of the algorithms' work. **Revision 3 changes what is averaged** (for your sign-off): the geometric mean of all four algorithms' slow references, as a common scale for each block's difficulty relative to its own algorithm (§6.1);
> - SHA-256 and Scrypt may be mined natively or merged;
> - KawPow blocks are checked; the built-in GPU miner (OpenCL first) ships in P5-4f, before the public testnet (owner, 2026-10-22; ADR 0067);
> - the stake root is a Merkle sum tree over the voter snapshot (now `header-v4.md` §3).
>
> **Revision 3** (2026-10-22) replaces revision 2's cross-algorithm work rule, which its second review found broken in two critical ways (§14), with a rule chosen by simulation (`tools/multialgo-sim`, §6.3). It also states what no work rule can do (§6.4: an algorithm nobody mines honestly), answers the review's other open and underspecified items, and adds how mobile light clients check RandomX (§8.4). **The owner requires an outside expert review of §6 before any P5-4c code.** Open questions are collected in §12.

## 1. Overview

- Every block is mined with exactly one of four algorithms, named in the header:

  | id | Algorithm | Hardware | Proof |
  |---|---|---|---|
  | 0 | SHA-256d | BTC ASICs | native, or AuxPoW from a Bitcoin-format parent |
  | 1 | Scrypt | LTC/DOGE ASICs | native, or AuxPoW from a Litecoin-format parent |
  | 2 | RandomX | CPU | native, or a Monero merge-mining proof |
  | 3 | KawPow | GPU | native only |

- Each algorithm has its own difficulty and targets a quarter of all blocks.
- Fork choice counts each block's difficulty **relative to its own algorithm's recent history**, scaled to a level common to the branch: the geometric mean of all four algorithms' references, which fade when an algorithm stops (§6). No single algorithm, and no two, can rewrite history alone; what that costs is set out in §6.4–§6.5.
- An algorithm may not take more than 40% of the last 100 blocks while three algorithms are genuinely in use. A slow-block escape means this can never halt the chain (§7).
- Every header commits to a voter period's stake set (`header-v4.md` §2–§3). A light client derives every root and checks every vote itself (`header-v4.md` §4).
- **Consensus state is a function of headers and bodies only, never of which valid proof arrived** (§2).
- Nothing else changes: votes, rewards, the coinbase, emission, filters, finality.

## 2. Header v4 and the proof container

```
Header = version:u32 | prev_hash:32 | merkle_root:32 | filter_root:32 | stake_root:32
       | reserved:32 | time:u64 | bits:u32 | algo:u8 | nonce:u64 | extra:32
                                                                    (217 bytes)
Block  = Header | pow_proof: PowProof | txs: list<Tx> | votes: list<Vote>
       | extensions | attestations | evidence          (consensus.md §4)
PowProof = 0x00                          (native: the header's own work)
         | 0x01 | AuxPow                 (algos 0 and 1 only, §5)
         | 0x02 | MoneroProof            (algo 2 only, §8)
```

**Header fields:**
- `version == 4`. Earlier versions are not valid anywhere: the chain restarts at a new genesis (§11).
- `algo` is 0–3; anything else is invalid.
- `extra` depends on the algorithm:
  - **KawPow:** the mix hash;
  - **RandomX:** the seed hash the work was done with (§8);
  - **SHA-256d and Scrypt:** 32 zero bytes.
- `reserved` is still held for a UTXO-set commitment; it takes any value until a soft fork defines it (ADR 0081).
- `stake_root` is defined in `header-v4.md` §3.

**Identity:**
- `commitment(header) = SHA256d(Header)`, as before: what native SHA-256d work covers and what merged-mining proofs commit to. `pow_proof` is **not** covered by it. In a format-4 block it is also the block's id; from format 5, the block's id covers the proof as well (ADR 0114), so the two differ.
- **Everything consensus remembers about a block is determined by its header and body.** The proof only shows the header's work was done. Every input a proof could vary, such as the RandomX seed, is pinned in the header (`extra`). Two different valid proofs for one header therefore leave every node in the same state.
- A block rejected **only** because its `pow_proof` failed (bad proof, or oversize) must not have its hash marked invalid; the same header may come back with a valid proof. A node keeps the first valid proof it accepts.
- A peer that sends a failing proof is misbehaving.

**The proof is not part of the block's size.** `pow_proof` has its own caps, checked before allocating. It doesn't count toward the 1,000,000-byte block limit, so a block's validity never depends on which proof came with it (owner, 2026-10-21).
- **It does count in P2P limits:** every message that carries a block or header with its proof is capped at the block's own cap plus the proof's (101,000 bytes), and peers' bandwidth budgets charge for it.
- **A `Headers` message is capped at 4,000,000 bytes as well as 2,000 headers** (revision 3; the second review found 2,000 headers with proofs could reach about 200 MB). A node fills a reply up to whichever comes first; a client asks again from the last header it got. A reply over either cap gets the peer banned.
- **Light clients keep only a hash** of each proof they check, not the proof itself.

| Part | Cap |
|---|---|
| a parent coinbase transaction (AuxPow, Monero) | 100,000 bytes *(proposed: room for P2Pool coinbases)* |
| a Merkle branch | 32 hashes (AuxPoW chain branch: 30) |
| a Monero block header | 256 bytes |
| `tx_count` in a Monero proof | 2^20 |
| a whole `pow_proof` | 101,000 bytes |

**Order of checks for a header** (cheapest first; nothing expensive before the cheap checks pass):
1. linkage;
2. version, `algo`, and `extra` all zero where required;
3. `bits` equals the required target (§7);
4. time rules;
5. the cap (§7);
6. for RandomX, the seed rules (§8), checked **before any RandomX work**;
7. the proof.

Proofs are validated only for headers on branches that fork above the latest final checkpoint (or the assumed checkpoint), and only after the branch's claimed work (from its headers' `bits`, a cheap computation) would beat the node's active chain. Bitcoin calls this headers presync.

## 3. Proof of work per algorithm

Let `H` be the 217-byte header, `H₀` the same header with `nonce = 0` and `extra = 0`, and `h` the block's height. Height always comes from the chain (parent height + 1), never from the header. The target `T` comes from `bits` (`consensus.md` §5); each algorithm has its own limit (§10).

**Byte order is part of the rule.** "LE" means the 32-byte result is read as a little-endian integer (byte 31 most significant), "BE" as big-endian.

| algo | Native work check | Result read as |
|---|---|---|
| 0 SHA-256d | `SHA256d(H) ≤ T` | BE (as today) |
| 1 Scrypt | `scrypt(P = H, S = H, N = 1024, r = 1, p = 1, dkLen = 32) ≤ T` (Litecoin's parameters, Litecoin's header replaced by `H`) | LE (as Litecoin) |
| 2 RandomX | `RandomX(key = H.extra, input = H) ≤ T`, RandomX's reference configuration (Monero's, unchanged), and `H.extra == seed(h)` (§8.1) | LE (as Monero's `check_hash`) |
| 3 KawPow | Ravencoin's KawPow (ProgPoW 0.9.4 with Ravencoin's constants, `KAWPOW_EPOCH_LENGTH = 7500`) with `header_hash = SHA256d(H₀)` (the 32 bytes in the order produced, no reversal), `nonce = H.nonce`, `block_number = h`, giving `(mix, final)`; the rule is `mix == H.extra` and `final ≤ T` | BE (as Ravencoin's `uint256S(to_hex(final))`; **confirmed in P5-4b** against Ravencoin's reference and 4 real Ravencoin blocks: the final hash, read BE, meets each block's target and equals its block hash) |

KawPow's epoch counts **KSTD** heights from 0, so the DAG starts at its smallest size.

**Ravencoin passes its header hash to ProgPoW byte-reversed** (through `uint256::GetHex`), confirmed against real blocks in P5-4b. Keystead's `header_hash` is SHA256d(H₀) in the order produced, not reversed: a deliberate difference (§14), so Ravencoin pool software must compute Keystead's header hash, which stratum hands to miners anyway.

**A cheap pre-check before the full KawPow verification:** ProgPoW's final hash is computed from the header hash, nonce and claimed `mix` alone. Compare that against `T` first, and only then verify `mix` with the light DAG.

## 4. Which algorithms prove natively, which merged

| algo | `pow_proof` 0x00 | 0x01 AuxPow | 0x02 Monero |
|---|---|---|---|
| 0 | yes | yes (parent hashed with SHA256d) | no |
| 1 | yes | yes (parent hashed with scrypt) | no |
| 2 | yes | no | yes |
| 3 | yes | no | no |

- **Merged proofs:** `H.nonce` must be zero. For a merged RandomX block, `H.extra` is still the seed the work used (§8.2).
- Native and merged blocks of one algorithm share its difficulty and its quarter share.

## 5. AuxPoW (algos 0 and 1)

The Namecoin/Dogecoin format, so existing pool software merge-mines KSTD as it does Namecoin and Dogecoin:

```
AuxPow = parent_coinbase: Tx (Bitcoin serialization without witness data, ≤ cap)
       | parent_hash: 32                          (ignored by the check; zero in a format-5 block, ADR 0114)
       | coinbase_branch: list<32> | coinbase_index: u32
       | chain_branch: list<32>    | chain_index: u32
       | parent_header: 80 bytes (Bitcoin format)
```

Valid when, as in Namecoin's `CAuxPow::check`:

1. **The parent coinbase.** `parent_coinbase` has at least one input. `coinbase_index == 0`. `coinbase_branch` connects `SHA256d(parent_coinbase)` to `parent_header`'s merkle root, with Bitcoin's Merkle semantics (SHA256d of pairs, the index's bits choosing the side at each level). A serialization carrying the segwit marker is refused.
2. **The chain tree.** `chain_branch` has at most 30 entries, and `chain_index < 2^len(chain_branch)`. With the same Bitcoin Merkle semantics, it connects the leaf `commitment(header)` (§2; its 32 bytes in the order SHA256d produces) to the chain root `R`.
3. **The marker.** In `vin[0]`'s script:
   - find the **first** occurrence of `R` written in reverse byte order;
   - the 4 bytes immediately before it must be the marker `fa be 6d 6d`, and the marker must occur nowhere else in the script;
   - at least 8 bytes must follow `R`: `size:u32 LE` then `nonce:u32 LE`, with `size == 2^len(chain_branch)`.

   The legacy marker-less form is not accepted.
4. **The slot.** `chain_index` must equal Namecoin's slot for KSTD's chain ID:

   ```
   r = nonce * 1103515245 + 12345   (mod 2^32)
   r = r + chain_id                 (mod 2^32)
   r = r * 1103515245 + 12345       (mod 2^32)
   slot = r mod size
   ```

5. **The work.** `parent_header`'s work meets KSTD's target for the algorithm: SHA256d of the 80 bytes (algo 0) or scrypt of them (algo 1), **read LE**.
6. **The parent's own rules don't matter.** Its chain ID, version bits and validity on its own chain are never checked.

`chain_id = 0x4B53` ("KS"), on every network (**decided, ADR 0055**). The node's `getauxblock`-style RPC presents `commitment(header)` byte-reversed, as Namecoin's does, so pool software that reverses it lands on the leaf above.

**Collision check (P5-3, 2026-10-20; no chain-ID registry exists, so this is a search, not proof).**
- **Search:** no known merge-mined chain uses `0x4B53`. IDs found in their sources: Namecoin 1, Dogecoin 98, Pepecoin 63, Elastos 1,224, Syscoin 16 (testnet 8), Myriadcoin 90. Weaker sources: SHA256Coin 598, ESF 1175. Hathor uses its own scheme with no chain ID (ADR 0055).
- **The nonce can't separate two chains.** The slots of two chain IDs differ by `1103515245·(c1 − c2) mod size`, so two chains collide for every nonce exactly when `c1 ≡ c2 (mod size)`, and for none otherwise. A pool's only remedy is a larger tree.
- **For `0x4B53`:**
  - it shares a slot with Namecoin only in a tree of size 2;
  - it shares a slot with ESF in trees of size 2 and 4;
  - it shares one with Pepecoin (63) in trees of size 2 and 4 (Pepecoin is on KSTD's Scrypt lane, hence ADR 0055's minimum of 8);
  - it never shares one with the others above;
  - from size 4 upward, KSTD, NMC, DOGE and SYS all get distinct slots.
- **KSTD's slot by tree size** (nonce 0; the slot moves with the nonce, the collisions don't). Chains sharing it for **every** nonce, from ADR 0055's list (NMC 1, DOGE 98, SYS 16, MYR 90, PEP 63, ELA 1,224, BELLS 16, FB 0x2024):

  | Tree size | 1 | 2 | 4 | 8 | 16 | 32 | 64 |
  |---|---|---|---|---|---|---|---|
  | KSTD's slot at nonce 0 | 0 | 1 | 1 | 5 | 5 | 21 | 21 |
  | Shares it with | all | NMC, PEP | PEP | none | none | none | none |

  The full vector table (every chain, sizes 1–64, several nonces) goes into `tests/vectors/` with P5-4d.
- The aux-block RPC (`createauxblock`, `getauxblock`) returns a `chainid` field, so pools don't have to derive it.
- **Monero side (§8.3):** the slot is `SHA256(unique_id ‖ nonce ‖ 0x6D)`, as P2Pool's `get_aux_slot`, and P2Pool's nonce search separates the chains. `merge_mining_get_chain_id` must return exactly §8's `unique_id`. `0x4B53` plays no part there.

## 6. Work and fork choice (revision 3)

### 6.1 The rule (recommended; the choice is §6.5)

For any block `B`, let `F(B) = floor(2^256 / (target(B) + 1))` be its own figure (the work its target stands for, as Bitcoin counts it). For a block `X` of algorithm `a`, and each algorithm `b`:

```
age_b    = the number of blocks since the latest block of algorithm b among X and its ancestors
           (0 if X is one); undefined if there is none
M_b      = lower_median( F of the last ≤ 101 blocks of algorithm b among X and its ancestors,
                         at any depth, padded with REF0_b to 101 values )
decay_b  = 0 if age_b <= 25, else min(age_b - 25, 75)
R_b      = max( M_b - floor(M_b × decay_b / 75), REF0_b )      # REF0_b if b has no block at all
G        = isqrt( isqrt(R_0 × R_1) × isqrt(R_2 × R_3) )          # always all four, in id order
work(X)  = min( floor(G × F(X) / R_a), G )
```

- `REF0_b` is the work of algorithm `b`'s proof-of-work limit (§10). Scaling it a thousandfold either way changed no result except the lane attack, which every rule loses anyway (§6.3, §6.4).
- `isqrt(n)` is the largest integer whose square is at most `n`. Integer arithmetic only, rounding down at every step, the same on every platform. `G × F(X)` fits in 512 bits; a block's work is at most `G < 2^256`, so chain work fits in 320 bits.
- `R_a` for `X`'s own algorithm never decays (`age_a = 0`).
- Then the no-work rules apply as before: a block that waited out the vote timeout (`header-v4.md` §4.2) and a cap-escape block (§7) add **no** work. Fork choice is otherwise unchanged: most work, then most blocks, then first seen.
- Nodes compute `M_b` on demand by walking each algorithm's back-pointers (the height of the latest block of each algorithm at or below every block, which §7 already keeps), caching recent results; they don't store 4 × 101 figures per block. A reorganisation recomputes them.
- A light client that ever starts from a checkpoint without the headers below it needs each algorithm's last 101 figures and the LWMA samples shipped with that checkpoint. Today light clients sync every header (ADR 0034), so this doesn't arise yet.

### 6.2 Why this shape

- **The number of algorithms counted never changes** (review finding 1). `G` is always over all four. An algorithm a branch stops mining fades to its limit over 100 blocks, so letting algorithms go quiet shrinks the branch's work instead of switching it to one algorithm's raw work.
- **One block can't move a reference** (review finding 2). A median of 101 needs 51 blocks to shift, so one cheap block on a dormant algorithm changes nothing.
- **Skipping an algorithm costs the attacker** (review of revision 3, finding 1). Without the fade, an algorithm the attacker never mines keeps its honest reference in `G` for free; with it, skipping merged SHA-256 makes the attacker's `G` collapse within 100 blocks.
- **A block never counts more than `G`** (review of revision 3, finding 2). With revision 3's first clamp (4×), a burst of one algorithm counted up to 4 blocks' worth until its median caught up; at 1× raising one algorithm's difficulty buys nothing until its reference follows, and then only the fourth root.
- **Hashes, not timestamps, set the work.** Per-algorithm LWMA (§7) with monotonic times and the future limit absorbs the Verge-2018 pattern (§6.3: the `+warp` runs).

### 6.3 Simulation (`tools/multialgo-sim`)

Each cell: the smallest multiple of the honest hashrate on the attacked algorithms (powers of 2, up to 2^20) with which a private branch overtakes the honest chain in at least half of 3 runs within a day, once the honest chain is **60 blocks** (about an hour) past the fork; "-" if none. Mainnet parameters; stake voting left out (it gives a zero-stake branch no work at all, so this is the line behind it). Honest miners never take the cap's escape: a find the cap refuses isn't valid yet, so its miner keeps mining and the other algorithms carry on (an earlier version of the simulator had honest miners take it, which cost a three-algorithm honest chain about 29% of its blocks and understated the `nokawpow` column).
- Profiles: `equal` (four equal algorithms), `skewed` (SHA-256 1e6, Scrypt 1e4, RandomX 1e2, KawPow 1 hashes per second), `nokawpow` (skewed without KawPow miners), `launch` (RandomX only).
- Attacks: `inactive` (SHA-256 only), `dormant` (one KawPow block at the limit on the honest chain, then every honestly mined algorithm at m×), `weakest` (only the algorithm with the least honest hashrate), `subset2`/`subset3` (the 2 or 3 algorithms with the least honest hashrate, skipping the rest), `lane` (only an algorithm nobody mines honestly, at m× its reference rate), `spike` (§13), each also with Verge-2018 timestamps.
- Rules: `raw` (each block's own work, Bitcoin's rule), `rev2` (revision 2), `fixed4` (revision 2's figures always over four), `relative` (revision 3's first draft: §6.1 without the fade, clamped at 4×), **`recommended`** (§6.1).

| Rule | `inactive` equal / skewed / nokawpow | `dormant` nokawpow | `weakest` equal / skewed / nokawpow | `subset2` equal / skewed / nokawpow | `subset3` equal / skewed / nokawpow | `lane` nokawpow / launch |
|---|---|---|---|---|---|---|
| `raw` | 8 / 2 / 2 | 1 | 8 / - / 32,768 | 2 / 16,384 / 128 | 2 / 128 / 1 | - / 128 |
| `rev2` | 8 / **0.5** / **0.5** | **0.5** | 8 / 8,192 / 1,024 | 4 / 4 / 32 | 2 / 2 / 1 | 65,536 / 128 |
| `fixed4` | 1,024 / 1,024 / 256 | **0.5** | 1,024 / 1,024 / 512 | 4 / 4 / 4 | 2 / 2 / 1 | 128 / 1 |
| `relative` | 64 / 64 / 64 | 1 | 64 / 64 / 64 | 2 / 4 / 4 | 2 / 2 / 1 | 8 / 1 |
| **`recommended`** | **- / - / -** | 2 | **- / - / -** | 16 / 16 / 16,384 | 2 / 2 / 1 | 4 / 0.5 |

- **Verge-2018 timestamps (`+warp`)** never help the attacker under `recommended`; the few cells they change all go up: `dormant` 8, `subset2` 64 / 16 / 32,768, `subset3` 4 / 4 / 2.
- **Spike (§13):** only `raw` ever overtakes (1 run of 3, skewed); every other rule peaks below 0.41 of the honest work.
- **`REF0` 1,000× too high or too low:** `recommended` unchanged except `lane` (nokawpow: "-" either way; launch 0.5 / 1). The table's runs set `REF0` to each algorithm's settled figure; with `REF0` at the limit, as §6.1 specifies, `lane` is "-" / 1. `fixed4` falls to 0.5 on every profile but `launch` when it is too high.
- **At 6 blocks deep** every rule, `raw` included, loses to about 2× of one or two algorithms (up to 16× without KawPow miners), and to the spike in 2 of 3 runs: a shallow reorganisation is mostly luck, in any proof-of-work chain. Proof-of-work confirmations alone mean little at that depth; stake votes (from block 20,160) and finality are what make shallow history hard to rewrite. The wallet's "Confirmed" wording must not lean on proof of work alone before then (ADR 0034, `header-v4.md` §4.6).
- `launch` has no honest SHA-256 or Scrypt, so the attacks on them don't apply there.

### 6.4 What no work rule can do

**An algorithm nobody mines honestly is a free lane.** An attacker who mines it alone, on a private branch, counts against an honest chain that has nothing there (`lane`): 4× its reference rate when only KawPow is unmined, 0.5–1× at launch, when only RandomX is mined. For SHA-256 that is a trivial amount of rented hashrate. Making a new lane count less until it has a history doesn't help: the attacker builds that history on its own branch within hours (tested). **This is a property of multi-algorithm proof of work, not of any rule.**

**Three cheap lanes at about 2× win under every rule that treats algorithms equally** (`subset3`). Each algorithm's LWMA needs about 60 of its own blocks (4 hours) to follow a jump in hashrate; until then an attacker on three algorithms at 2× makes blocks about 1.5 times as fast as the honest chain. Merged SHA-256 hashrate doesn't help against it, because the attacker skips SHA-256.

Both are closed only from outside the work rule:
- **stake voting:** from block 20,160 (ADR 0036/0042), a branch without stake gets no work at all (`header-v4.md` §4.2, ADR 0054), so these attackers also need stake;
- **honest miners on every algorithm** before then, and finality afterwards.

**Decided (owner, 2026-10-22; ADR 0066): A.** How to cover the proof-of-work-only start; the options were:
- **A. Mine every algorithm from genesis** (chosen): the founder runs publicly labelled miners on all four (the official pool merge-mining SHA-256 and Scrypt, the built-in RandomX miner, one KawPow GPU rig), as founder service nodes are labelled, and ships release checkpoints often until block 20,160. An attacker then pays at least `subset3` against the founder's lanes rather than nothing. **Costs:** the founder's miners earn early emission, which bears on the fair-launch promise (publish their addresses and earnings, as for founder service nodes); and a founder lane that goes offline is hard to restart (§7, an idle algorithm stays hard).
- **B. Enable algorithms at scheduled heights** set in the genesis parameters (for example KawPow only once a GPU miner ships). A lane still opens at its height if nobody mines it then, and moving a height later is a hard fork.
- **C. Start stake voting earlier.** Reopens ADR 0036/0042 (why 20,160) and needs enough stake at once.

### 6.5 The choice behind the rule: whose hashrate secures the chain

The simulation measures multiples of each algorithm's own hashrate; what an attack costs depends on what that hashrate costs. Two families:

- **Count hashes (`raw`).** Fork choice follows whichever algorithm produces the most raw work, in practice merged SHA-256. Attacking it means renting about twice the honest merged SHA-256 hashrate, the most expensive resource there is. But the other three algorithms then count for almost nothing in fork choice, and **a large merge-mining pool can rewrite history alone**, which is exactly the threat the project names finality as the second layer against (ADR 0018).
- **Treat algorithms equally (`recommended`).** No single algorithm, merged SHA-256 included, can rewrite history alone, and neither can any two (`inactive`, `weakest`, `subset2`). The price is `subset3`: about twice the honest hashrate on the three algorithms other than the strongest, typically the cheapest ones.

**Decided (owner, 2026-10-22): treat algorithms equally, subject to the outside expert review**, because the threat model names a large merge-mining pool, and the residual (`subset3`) is the attacker that stake voting and finality are built to stop.

## 7. Difficulty per algorithm, the cap, and the escape (revised)

**LWMA per algorithm.** The required `bits` for a block `X` of algorithm `a` is `consensus.md` §5's LWMA, with these changes:
- the samples are the last `n + 1` blocks of algorithm `a` among `X`'s **ancestors** (not `X`), at any depth, genesis excluded;
- `T = 240` s, `N = 60`, timestamps made monotonic within that sequence;
- with fewer than **`start_hold`** such blocks (§10: **11 on mainnet; 2 on the test networks**, their rule from the start), the target is algorithm `a`'s **starting bits** (§10), or its limit if the starting bits would be easier (owner, 2026-12-18). The test networks start at their limits and use LWMA from a lane's third block, as before: their history is mined under that rule, and `tests/vectors/testnet_early_lanes.json` replays the running testnet's first 150 blocks against it. Mainnet's lanes start at about 25% of the hashrate expected at launch (§10), so the first blocks aren't mined at the limit, where a merge-mining pool would make hundreds of blocks in minutes. The starting bits change only the required bits: §6.1's references stay each algorithm's limit work (`REF0_b`).
- **Warm-up step limit (mainnet).** From a lane's 12th block (after its `start_hold`) through its 61st (while it has at most 60 earlier blocks, so fewer than a full window), the LWMA target is held within `warmup_step_limit` = **4** times the target of the lane's previous block, either way, and never easier than the limit: `clamp(LWMA, prev / 4, min(prev × 4, limit))`, with `prev / 4` at least 1, then encoded as `bits` (encoding rounds the target down, so a clamped target can be slightly harder than exactly 4×). The test networks have no limit (`warmup_step_limit` = 0), so their history is unchanged.
- **Why the hold and the limit** (owner, 2026-12-18, after two separate reviews):
  - With the starting bits held for only two blocks, a lane's third target was `start × solve / 240` from a single solve time: luck or one gamed timestamp made it up to 240× too hard.
  - With the hold alone, one block stamped up to 359 s ahead (inside the future limit) still made the next honest solves count as 1 s, since timestamps are made monotonic: the 12th target came out about 36× too hard.
  - The 4× limit bounds each step, and a start nearer the hashrate that turns up keeps the warm-up's solve times longer than the future limit.
- **Measured** (`tools/multialgo-sim/launch.py`, 5 seeds, the first 2,000 blocks; `launch_tail.py`, 400 launches of one lane):
  - With the expected hashrate (§10): about 105 blocks in the first hour against a target of 60, each lane within 2× of its settled difficulty after about 17 to 27 minutes. At the limits (the old rule): 380 in the first hour, about 50 minutes to 2 hours to settle. With 10× or 100× the expected outside hashrate: about 220 to 240 blocks in the first hour, settled in about 75 to 90 minutes.
  - The longest wait for a lane block in its first 12 hours, worst 1% of launches, at the expected hashrate: 39 minutes honest; 39 to 43 minutes with one block stamped 1 s after the one before or 359 s ahead, at the lane's 1st, 11th or 20th block. With the old two-block rule, 5.3 hours honest and the full 12 hours gamed.
  - The owner's hardware alone keeps each lane moving: one block every 2 to 18 minutes at the start; the slowest, Scrypt, waits at worst (1%) about 2.1 hours for a block. With nobody at all on a lane, the other three carry the chain (84 blocks in the first hour).
- **A lane whose miners don't come stays at its starting bits** until it finds a block: nothing eases a lane without blocks (below). A stepped drop for a lane without blocks (measured against the other lanes' time) was considered and not built before launch; adding it later loosens which work is valid, so it would be a hard fork.
- **An algorithm whose miners leave stays hard for a long time** (review of revision 3; no reset for now, owner 2026-10-22, revisit with testnet data). Its samples come from any depth and each solve time counts at most 6 × 240 s, so after a long gap each new block eases the target by only about 16%. A lane that loses 1,000× of its hashrate stays nearly dead for days or weeks, which leaves three lanes and makes the subset attack (§6.3) cheaper. A reset for a long-idle algorithm (for example, samples older than a day counting as one long solve time) was considered and deferred (§12 question 11).

Nodes keep, for every block, the height of the latest block of each algorithm at or below it.

**The cap.** Count `X` and its 99 ancestors, genesis excluded. Cancelled and timed-out blocks count like any other. The cap is **in force** for `X` when at least 3 algorithms each have at least 10 blocks among `X`'s 100 ancestors (`X` itself not counted) (**decided, ADR 0056**; replaces "at least 1 block in the last 1,000"). While it is in force, a block `X` of algorithm `a` is invalid if more than 40 of the 100 are algorithm `a`, **unless it takes the escape**.

**The escape.** A block whose timestamp is at least `cap_escape_secs` (600 s) after **its parent's timestamp** is exempt from the cap, and adds no work (**decided, ADR 0056**). It is measured between the two header timestamps, never against a node's clock.
- **The wording stays literal** (owner, 2026-10-22; ADR 0056 unchanged): every block stamped 600 s or more after its parent adds no work, whether or not it needed the escape. The owner's condition was that this cost honest miners under 0.5% of their work with three or more algorithms mined. Measured (`tools/multialgo-sim/escape_loss.py`, an honest chain only, 7 days × 3 runs, §6.1's rule; a find the cap refuses is not valid yet, so its miner keeps mining):

  | Algorithms mined | Honest blocks 600 s or more late | Honest work lost |
  |---|---|---|
  | 4 (equal or skewed) | 0.007% | 0.006% |
  | 3 (no KawPow, or 3 equal) | 0.10% | 0.10% |
  | 2 | 0.72% | 0.73% |
  | 1 | 8.1% | 8.3% |

  With two algorithms or fewer the literal wording costs real work; that is the regime ADR 0066's founder lanes keep the chain out of, and stake voting makes it matter less from block 20,160. The alternative reading (only a block that would break the cap must wait, and only it adds no work) was measured too: it would have lowered the defence slightly (`dormant` 8× to 4×, `subset2` 64 / 16 / 32,768× to 32 / 16 / 16,384×, `subset3` 4 / 4 / 2× to 2 / 2 / 2×, with fake timestamps).
- So the chain can never halt. If algorithms leave, blocks keep coming at least every 10 minutes until the window no longer shows three algorithms in use, about 60 blocks or 10 hours at worst. Then normal blocks resume.
- An escape block adds no work, so an attacker gains nothing by using the escape to dodge the cap on a private branch.

**Griefing is accepted (owner, 2026-10-22).** Holding the cap in force takes 10 of every 100 blocks on a third algorithm. That is real, paid participation, and that algorithm's LWMA difficulty rises with it. Raising the activation threshold would make the cap easier to switch off instead.

**Required tests (§13):**
- one algorithm for 5,000 blocks, then all four;
- four algorithms, then two leave;
- three algorithms, then all but one leave;
- fake timestamps (ADR 0056): 599 s against 600 s after the parent; a parent stamped far in the future; escape blocks ahead of real time adding no work.

In every case the chain never halts, the cap switches on and off exactly as defined, and no non-escape block after activation breaks it.

## 8. RandomX seeds and Monero merged mining (revised)

### 8.1 Native seed

```
s(h)    = 0                                  if h <= 2048 + 64
        = (h - 64 - 1) & ~(2048 - 1)         otherwise
seed(h) = hash of the KSTD block at height s(h)      (genesis hash when s(h) = 0)
```

This is Monero's schedule. A native RandomX block must have `H.extra == seed(h)`.

### 8.2 Merged seeds

A merged RandomX block names its seed in `H.extra`, so the seed is committed by the block's commitment and id (and by the merge-mining tag, which commits to that hash). The seed rules below depend only on headers.

- A seed equal to the native `seed(h)` is always allowed and is not a merged seed.
- **A merged seed is live at `h`** if all hold:
  - its **latest introduction** among `X`'s ancestors is at height `f`, with `h − f < K`;
  - its most recent use is at a height `u` with `h − u < U`;
  - it hasn't been evicted since `f` (below).
- Every block that names a merged seed counts as a use, **including blocks cancelled by stakers**: the rules read headers only.
- A merged block may use a live seed, or **introduce** one that isn't live. An introduction is allowed only if no **other** merged seed was introduced at a height `i` with `h − i ≤ G`, among `X`'s 1,000 ancestors. A seed's own earlier introduction doesn't count. An expired or evicted seed may be introduced again; it counts as new.
- **When `S` merged seeds are live, an introduction evicts one:** the live merged seed whose most recent use is oldest. (Each block names one seed, so no two seeds ever share a most-recent-use height.) The evicted seed stops being live from `h`. A seed that honest miners use often is never the least recently used, so a squatter's made-up seeds can't push it out. (Refusing the introduction instead let a miner with 10% of RandomX blocks deny about 38% of honest merged blocks, by keeping the slots full.)
- **Values** (decided 2026-10-21; they replace ADR 0017's K = 12,288 and S = 2; ADR 0061):

  | Parameter | Value |
  |---|---|
  | `K` | 6,144 (Monero's seed changes about every 4,096 KSTD blocks at 60 s per KSTD block and 120 s per Monero block, so this leaves 50% margin) |
  | `U` | 360 (a seed must keep being used) |
  | `S` | 3 |
  | `G` | 128 (about 2 hours; it only limits verifier cache rebuilds) |

- **What these buy:**
  - **Real Monero seeds aren't refused.** At most 2 are needed at once, and only for about 360 blocks around each change. The spare slot covers a deep Monero reorganisation at a boundary. Simulated honest refusals were about 0% for Monero block times of 120–240 s.
  - **Squatting is bounded by eviction, not by cost.** Every block that squats a slot is still paid. Simulated, a squatter with 10% of RandomX blocks denied about 1.9% of honest merged blocks, against 38% without eviction.
  - **Seed churn** is bounded to one new seed per 128 blocks, which bounds verifier cache rebuilds.
- **A cache miss never makes a block invalid.** Whether a seed may be used is decided by the rules above, from headers alone. A node that doesn't hold a valid seed's RandomX cache, because it dropped it, restarted, or is checking a side branch, **builds it and verifies**. It never refuses the block for that. Building takes about 0.5–1 s per seed (§11). Refusing on a cache miss would make validity depend on each node's history, so nodes would disagree.
  - The proof-of-work check order (§2) still runs the cheap checks first, and runs RandomX only for a branch that could become the most-work chain, which bounds what a peer can make a node rebuild.
- First-use and last-use heights are consensus state. They are kept per block and rebuilt by replaying on reorganisation.

### 8.3 Monero merge-mining proof

```
MoneroProof = monero_header: bytes (≤ 256, opaque)
            | coinbase: bytes (Monero miner transaction, ≤ cap)
            | tx_count: u64 (1 ≤ tx_count ≤ 2^20)
            | tx_branch: list<32>
            | aux_index: u32 | aux_count: u32 | aux_branch: list<32>
```

Valid when:

1. **The tag.** `coinbase` is parsed field by field as a Monero miner transaction:
   - only the transaction versions and output types listed in the implementation's Monero format table are accepted;
   - parsing is pinned to Monero's format, so a Monero hard fork that changes miner transactions needs a matching KSTD update, see §11;
   - its `tx_extra` is parsed as a sequence of fields, never scanned for bytes.

   Exactly one field must be the merge-mining tag, in P2Pool's format (`docs/MERGE_MINING.MD`):
   - the tag byte `3`;
   - a size byte equal to the length of what follows;
   - a varint holding the tree parameters:
     - bits 0–2 hold `N−1`, where `N` is the **minimal** bit width of `n_aux_chains − 1`;
     - the next `N` bits hold `n_aux_chains − 1`;
     - the next 32 bits hold `aux_nonce`;
     - higher bits are ignored, as P2Pool reads them;
   - a 32-byte root `M`.

   `1 ≤ n_aux_chains ≤ 256`, and `aux_count == n_aux_chains`.
2. **KSTD's slot.**

   ```
   aux_index = u32_le(SHA256(unique_id ‖ aux_nonce:u32 LE ‖ 0x6D)[0..4]) mod n_aux_chains   (0 if n_aux_chains = 1)
   unique_id = Tagged("KSTD/monero-chain/v1", magic)
   ```

   The branch's shape is **derived from `(aux_index, aux_count)`** in P2Pool's Keccak tree (padded to a power of two by combining from the end of the list). A prover-supplied path is never accepted. `aux_branch` connects the leaf `hash(block)` (its 32 bytes as produced) to `M`.
3. **The Monero block.**
   - The coinbase's transaction hash is Monero's (v2: the hash of the prefix hash, the base RCT hash and the empty prunable hash).
   - `tx_branch`, with its shape derived from `tx_count` and the coinbase at index 0 (Monero's `tree_hash`), gives the transaction tree root.
   - The hashing blob is `monero_header ‖ root ‖ varint(tx_count)`, as Monero's `get_block_hashing_blob` builds it.
4. **The work.** `RandomX(key = H.extra, input = hashing blob) ≤ T`, read LE.
5. **The seed.** `H.extra` obeys §8.2.

Every other rule applies unchanged: votes, the coinbase, the cap. Merging changes only how the work is proven.

### 8.4 How light clients check RandomX (owner's question, revision 3)

A light client checks every header's proof of work (`header-v4.md` §4). RandomX in light mode needs a 256 MB cache per seed (built in about 0.5–1 s on a desktop, several seconds on a phone), and up to five seeds can be live at once (two native around a boundary, three merged). Holding them all is about 1.3 GB; phones can't count on that. Options for mobile:

- **A. Check every RandomX header, one cache at a time (decided, owner 2026-10-22).** The client never holds more than one seed's cache. It verifies a batch of headers **grouped by seed** (all headers of one seed, then the next), so a branch that alternates seeds costs at most one rebuild per live seed per batch, not one per header. Peak memory is 256 MB; a day's RandomX headers (about 360) take seconds of CPU. Exactly what a full node checks, so fork choice matches.
- **B. Rely on the stake votes for RandomX blocks.** A client that skips the proof counts work nobody did, so its fork choice no longer matches a full node's (`header-v4.md` §4.2), and before block 20,160 there are no votes at all.
- **C. Check a sample** (revision 3's first draft recommended this; **withdrawn** after review). Unchecked RandomX proofs make block-hash grinding free. The committee draw was seeded by the block hash (since ADR 0114, by the block's work output, which this option would leave unchecked), so a few small stakes could grind their own committees in seconds on a GPU. Fake confirmations stacked on a checked block go unnoticed with high probability (5 unchecked: about 72%), and the client could follow a chain full nodes refuse.

KawPow's light verification needs a cache of about 16 MB per epoch (growing slowly); every client checks every KawPow header. Scrypt and SHA-256d are cheap everywhere.

## 9. The stake root

**Moved to `header-v4.md`** (adopted, built in P5-3): the snapshot one period earlier (§2), the stake root and its tree (§3), and how light clients derive and check every root and vote (§4). Revision 2's §9 (vouching by approve votes, the chain of custody) is replaced there by derivation, which needs no vouching.

## 10. Parameters

| | mainnet | testnet | regtest |
|---|---|---|---|
| PoW limit, algo 0 SHA-256d | `1d00ffff` | `1e00ffff` | `207fffff` |
| algo 1 Scrypt *(proposed)* | `1e0fffff` | `1e0fffff` | `207fffff` |
| algo 2 RandomX *(proposed)* | `1f00ffff` | `1f00ffff` | `207fffff` |
| algo 3 KawPow *(proposed)* | `1f00ffff` | `1f00ffff` | `207fffff` |
| Retargeting | per-algo LWMA | per-algo LWMA | none (limit) |
| Starting bits, a lane's first 11 blocks (§7) | SHA-256d `1a6a4796`, Scrypt `1c567089`, RandomX `1e29410c`, KawPow `1d01fd08`: about 25% of the hashrate expected at launch (owner, 2026-12-18: SHA-256d 1.3 + 10 TH/s, Scrypt 12 + 200 MH/s, RandomX 1.78 + 5 kH/s, KawPow 16 + 20 MH/s), that is 2.83 TH/s, 53 MH/s, 1.69 kH/s and 9 MH/s at 240 s | each limit | each limit (unused: no retargeting) |
| `start_hold`: blocks at the starting bits before LWMA (§7) | 11 | 2 | 2 (unused: no retargeting) |
| Warm-up step limit, a lane's 12th to 61st blocks (§7) | 4× a block | none | none |
| `algo_spacing` / LWMA `N` | 240 s / 60 | same | — |
| Work: reference window / clamp / grace / fade (§6.1) | 101 / 1× / 25 / 75 | same | same |
| `REF0_b` (§6.1) | each algorithm's limit work | same | same |
| Cap: limit / window / activation (ADR 0056) | 40 / 100 / 3 algos × 10 blocks | same | same |
| `cap_escape_secs`, from the parent's timestamp (ADR 0056) | 600 | 600 | 600 |
| RandomX seed epoch / lag | 2,048 / 64 | same | same |
| Merged seeds `K` / `U` / `S` / `G` (ADR 0061) | 6,144 / 360 / 3 / 128 | same | same |
| AuxPoW `chain_id` (decided, ADR 0055) | `0x4B53` | same | same |
| KawPow epoch length | 7,500 | 7,500 | 7,500 |

Parameter tests:
- `unbonding_delay ≥ 2 × voter_period`;
- `cap_escape_secs > max_future_secs`;
- `4,096 < K < 8,192`: longer than one Monero seed epoch in KSTD blocks, shorter than two, so at most two real seeds are live at once;
- every algorithm's limit target is below `2^256 / 2` (so `F` is at least 2 and the references are never zero).

Regtest checks every algorithm's real hash function (tests must exercise them); only difficulty stays at the limit.

## 11. Effect on existing chain data, and costs

- **A hard fork from genesis.** Each network gets a new genesis block: header v4, `algo = 0`, empty-snapshot `stake_root`, re-mined. The published genesis hashes change (owner sign-off: plan decision A).
- Regtest and testnet chain data are set aside (renamed, not deleted). Light-mode header stores are reset. Wallets just rescan.
- The P2P protocol version goes up. `Headers` messages carry each header's `pow_proof`, under a byte cap per message as well as the 2,000-header cap.
- **Monero format lock-in.** The proof parser accepts only the Monero miner-transaction formats it knows. A Monero hard fork that changes them (FCMP++/Carrot is planned) stops merged RandomX mining until KSTD updates. Native RandomX mining continues. The update then needs a KSTD hard fork.
- **Costs the implementation must budget**, measured in P5-4 and P5-5 and stated in the light-wallet ADR:

  | Item | Cost |
  |---|---|
  | RandomX light-mode cache | 256 MB per seed. Up to 2 native seeds (around a boundary or a reorganisation) plus 3 merged, about 1.3 GB worst case. Built on demand (about 0.5–1 s each) and dropped when unused. A light client holds the same. |
  | KawPow | a light cache per epoch, about 16 MB and growing |
  | Scrypt | about 128 KB per hash |
  | Proof storage | full nodes keep each block's first valid proof, so headers can be served with their proofs. Worst case 101,000 bytes per merged block (SHA-256 and Scrypt AuxPoW and RandomX Monero proofs share the cap; KawPow has none): about 40 GB a year if every such block carried a full-size proof (525,600 × 3/4 × 101,000 bytes). Proofs below the latest final checkpoint may be pruned. |
  | Header sync | merged blocks' proofs dominate. A light client syncing 2,000 headers may download up to about 150 MB in the worst case (§2 caps each message at 4,000,000 bytes, which spreads it over more requests but doesn't reduce it). |

## 12. Decisions for the owner (recommendation first)

1. **Fix the stake snapshot one period earlier (§9)?** **Decided: yes** (owner, with `header-v4.md`; built as B2 with the stake root). Without it the stake root gives a light client nothing against a hashrate majority. Costs:
   - ~~a new stake votes 144 blocks later~~ (corrected: it doesn't, see `header-v4.md` §2);
   - absence takes a period longer;
   - in a mass staker outage, worst-case recovery doubles from about 6 to about 12 days of hourly blocks.

   The alternative is to keep today's timing and drop the root, which leaves light mode as weak as ADR 0034 describes.
2. **Change the cap's activation and add an escape (§7)?** **Decided: yes** (ADR 0056, 2026-10-21).
   - Activation becomes "3 algorithms with at least 10 blocks each in the last 100", replacing the earlier rule's "at least 1 block each in the last 1,000".
   - Add a 10-minute escape whose block adds no work.

   As settled, the cap can halt the chain permanently if algorithms leave, and one cheap block can switch it on. This changes the project's settled mining and chain-security rule (ADR 0056).
3. **Change the merged-seed values (§8.2)?** **Decided** (owner, 2026-10-21; ADR 0061): `K = 6,144`, `U = 360`, `S = 3`, `G = 128`, with least-recently-used eviction and an explicit rule that a cache miss recomputes rather than rejecting (§8.2). The owner's condition was an independent check against Monero's seed schedule, with test vectors. That check found the first draft unsound:
   - **Sound:** `K = 6,144` (a seed lives about 4,096 KSTD blocks, so this leaves 50% margin), `U = 360` and `S = 3`. The old ADR 0017 values refused about 60% of honest merged blocks, not a third.
   - **Not sound:** `G = 512`, and refusing a new seed while `S` are live. KSTD can't tell a real Monero seed from an invented one, and every block that squats a slot is a paid block.
     - A miner with 1% of RandomX blocks used `G` to deny about 4.7% of honest merged blocks.
     - Through the full-slots rule, a miner with 10% denied about 38%.
   - **The fix, adopted:**
     - a new seed **evicts the live seed least recently used**, instead of being refused;
     - `G` becomes 128.

     Simulated, that brings a 10% squatter down to about 1.9% denied, with honest refusals about 0%.
   - **Text fixes, applied in §8.2:**
     - `f` is the seed's **latest** introduction, not its first use ever (as first written, an expired seed could never be live again);
     - "within the last `G`" is `≤`;
     - a seed's own earlier introduction doesn't trigger `G`;
     - cancelled blocks count as uses.
   - **Vectors:** `tests/vectors/merged_seeds.py` and `.json`, with `rx_seedheight` rows checked against Monero's `rx-slow-hash.c`.
4. **Proof size cap of 100,000 bytes, outside the block size (§2)?** **Decided: yes** (owner, 2026-10-21), counted in P2P limits; light clients keep only a hash (§2). P2Pool coinbases can be tens of KB.
5. **`chain_id = 0x4B53` and the per-algorithm limits (§10)?** The chain ID is **decided: `0x4B53`** (ADR 0055). The per-algorithm limits wait on P5-4/5 measuring hash rates.

6. **How to cover the proof-of-work-only start (§6.4)?** **Decided: A** (owner, 2026-10-22; ADR 0066). The founder runs all four algorithms from genesis: merged SHA-256 and Scrypt through the official pool, RandomX on the built-in miner, KawPow on a GPU rig. The founder miners' addresses and earnings are published, every founder lane runs until at least block 20,160, with a redundancy plan (UPS, a backup machine for RandomX and KawPow); release checkpoints ship often until then.
7. **The escape's wording (§7)?** **Decided: literal, ADR 0056 unchanged** (owner, 2026-10-22), after measuring under 0.5% honest work lost with three or more algorithms mined (0.10% with three, 0.006% with four).
8. **Light clients and RandomX on mobile (§8.4)?** **Decided: A** (owner, 2026-10-22): check every header, one RandomX cache at a time, grouped by seed.
9. **Whose hashrate secures the chain (§6.5)?** **Decided: treat algorithms equally, with §6.1's rule, subject to the outside expert review** (owner, 2026-10-22). No P5-4c code before that review.
10. **Cap griefing?** **Decided: accepted** (owner, 2026-10-22), stated in §7.
11. **A reset for an algorithm whose miners left (§7)?** **Decided: none for now** (owner, 2026-10-22); revisit with testnet data.

## 13. Test vectors and tests required before adoption

- **Hashes:**
  - one vector per algorithm on a fixed `H`, including KawPow's `mix` and a RandomX vector at a seed boundary;
  - **independent** vectors for each byte order: a Litecoin block (scrypt, LE), a Monero block (RandomX, LE), a Ravencoin block (KawPow final, BE, confirming §3's note), and a Namecoin-on-Bitcoin AuxPoW (LE).
- **AuxPoW:** real Namecoin-on-Bitcoin and Dogecoin-on-Litecoin blocks, checked by the KSTD checker set to their chain IDs. Negative cases:
  - the marker twice;
  - the root not first;
  - fewer than 8 bytes after the root;
  - the wrong slot;
  - the legacy form;
  - a branch too long;
  - `chain_index` out of range;
  - the coinbase not at index 0;
  - a segwit serialization;
  - no inputs.
- **Monero:** real P2Pool merge-mined blocks (with more than one aux chain) from mainnet and stagenet. Negative cases:
  - every case in `docs/design/monero-merge-mining.md`;
  - a tag found only by byte-scanning;
  - two tags;
  - a non-minimal `N`;
  - a prover-supplied path;
  - a second tagged transaction elsewhere in the tree;
  - a `tx_count` over the cap.

  Plus seed tests:
  - a seed past `K`;
  - a seed unused for `U`;
  - a fourth seed;
  - two introductions within `G`;
  - a reorganisation across a seed's first use.
- **One header, two proofs:** native and merged proofs for the same RandomX header, and two merged proofs with different blobs. Every node ends in identical state.
- **Work:**
  - §6.1 vectors: references with fewer than 101 blocks (padding), at 51 blocks (the median moves), the fade at ages 25, 26, 99 and 100, the floor at `REF0`, the 1× clamp, `G` rounding at each root, all computed by a separate implementation;
  - `tools/multialgo-sim` re-run against the implemented rule, every table in §6.3 unchanged or better;
  - **a spike-attack simulation:** on a private branch, an attacker pushes one algorithm 10,000× for a burst, then mines the other two needed algorithms with 1% of honest hashrate. Assert the branch never overtakes the honest chain.
  - All checked by a separate calculation.
- **Difficulty and cap:**
  - per-algorithm LWMA vectors;
  - a time-warp vector;
  - the three halting tests in §7;
  - a property test that the chain never halts while any one algorithm still mines (escape blocks included).
- **Stake root:**
  - roots for empty, one-stake and odd-count snapshots;
  - seat proofs for ranks 0–9;
  - a forged root on a hashrate-only branch, refused by the light client;
  - a period with voting inactive, where the light client says so.
- **Fuzzing:** `pow_proof` parsing (AuxPow and MoneroProof) gets fuzz targets in `fuzz/`.

## 14. Review history

**Revision 1, first independent review (2026-10-16).** Findings and how revision 2 answers them:

| Finding | Severity | Answer |
|---|---|---|
| The geometric mean was inflatable by one burst, and never-mined algorithms sat at their limit | critical | median clamp, fade, active algorithms only (§6) |
| The cap could halt the chain permanently, and one cheap block could switch it on | critical | stronger activation, escape (§7) |
| The seed lived only in the malleable proof, so nodes could split | critical | seed in `extra` (§2, §8) |
| `K = 12,288, S = 2` refused real Monero seeds | high | new values (§8.2) |
| Seed squatting | high | `U`, `G`, `S = 3` (§8.2) |
| Chain-of-custody gaps | high | §9.4 acceptance rule, assumed root, voter policy |
| Outage recovery doubling understated | high/medium | stated (§9.2) |
| DoS | medium | check order, presync, KawPow pre-check (§2, §3) |
| The proof counted in the block size | medium | its own cap (§2) |
| Monero format lock-in | medium | stated (§11) |
| Underspecified items | — | header size (217), per-algorithm byte order, AuxPoW details (first occurrence, inputs, 8 bytes, chain tree semantics, `parent_hash`, segwit), Monero details (field parse, minimal `N`, reserved bits ignored, derived branch shapes, v2 transaction hash, `tx_count` cap, blob), window and genesis rules, branch checks |

**Revision 2, second independent review (2026-10-16).**

Fixed by revision 2:
- the seed-malleability split;
- the halting cap;
- the burst inflation in its original form.

New or still open:

| Finding | Severity | Issue |
|---|---|---|
| Changing `k` changes what "work per block" means | critical | A private branch that lets three algorithms go inactive counts raw single-algorithm work (`k = 1`). One small SHA-256 pool's hashrate then outweighs the whole honest chain. The cap escape is what carries it there. |
| One cheap block can drag the honest chain's work down about 870× | critical | A single limit-difficulty block on a dormant algorithm (e.g. KawPow before any GPU miners) makes it active. A new honest algorithm's slow climb through the 4× median clamp does the same for about 16 hours. |
| The custody rule accepts any 3 admissible votes | high | Backups at large timestamp gaps count, so 3 × `min_stake` can vouch a forged root. Committee draws can be ground. Auto-restart after an unvouched period hands custody to a private branch. No weak-subjectivity bound against old keys. |
| Cap griefing remains cheap and is paid | high | Not fixed. |
| Seed refusal and squatting remain cheap and are paid | high | Not fixed. |

Smaller findings:
- the escape rule is ambiguous;
- the vote-timeout parameter test assumes 60 s blocks;
- worst-case outage recovery is 3 periods, not 2;
- §11 understates proof sizes (headers up to about 200 MB per 2,000; up to about 53 GB a year).

Underspecified:
- the Monero format table;
- the null prunable hash;
- minimal `N` with one aux chain;
- the AuxPoW encoding versus Namecoin's CompactSize;
- KawPow's deliberate header-hash divergence from Ravencoin (the final hash read BE is confirmed);
- whether native uses of a seed count;
- the assumed checkpoint must ship root `p`, not its header's `p + 1`.

**Status: revision 3 needed.** The cross-algorithm work rule and the light-client custody rule each need a different structure, not further patches (owner decision pending).

**Note (ADR 0036, 2026-10-16):** voting now cannot start before `voting_start_height` (`consensus.md` §4.6). Under the one-period-earlier timing, the rule must be keyed to the **target** period's start: the snapshot fixed at `E` for the period starting at `E + voter_period` is empty unless `voting_possible(E + voter_period)`. Otherwise the period just before the start would commit to a non-empty set. To be written in when this draft is revised.

**Revision 3 (2026-10-22, P5-4a).** Answers to revision 2's second review:

| Finding | Answer |
|---|---|
| Changing `k` changes what work means (critical) | §6.1: `G` always over four algorithms, fading references; simulated `inactive`: no multiple up to 2^20 wins, against `rev2`'s 0.5× |
| One cheap block drags the honest chain about 870× (critical) | References are medians of 101: one block moves nothing; simulated `dormant` 2× against `rev2`'s 0.5× |
| Custody rule accepts any 3 admissible votes (high) | Superseded: `header-v4.md` derives every root, nothing vouches |
| Cap griefing (high) | Recommended accepted, §12 question 10 |
| Seed refusal and squatting (high) | ADR 0061: least-recently-used eviction, `G = 128` |
| Escape ambiguous | §7, §12 question 7 |
| Vote-timeout parameter test assumes 60 s blocks | Kept: the overall target spacing stays 60 s (four algorithms at 240 s each) |
| Outage recovery is 3 periods, not 2 | Recorded in `header-v4.md` §2 |
| Proof sizes understated | §11 restated (about 40 GB a year, 150 MB per 2,000 headers, worst case); §2 caps a `Headers` message at 4,000,000 bytes |
| Monero format table, null prunable hash, minimal `N` with one aux chain | Pinned in P5-4e against real P2Pool blocks (mainnet and stagenet) and Monero's and P2Pool's source, with vectors; the format table becomes part of this spec then |
| AuxPoW encoding versus Namecoin's CompactSize | Recommended: encode `AuxPow`'s lists and transaction exactly as Namecoin does (Bitcoin CompactSize), so pool software's serialization is accepted unchanged; pinned with P5-4d's real-block vectors |
| KawPow's header hash differs from Ravencoin's | Deliberate (`H` is 217 bytes); stratum hands miners the header hash, so GPU miners are unaffected; pool software computes ours. Confirmed against a Ravencoin block in P5-4b |
| Whether native uses of a seed count | They don't: a native seed is never a merged seed (§8.2), so only merged blocks count as uses |
| The assumed checkpoint must ship root `p` | Settled in `header-v4.md` §4.1 (the checkpoint ships the root of `C − voter_period`) |
| ADR 0036's start-height note | Settled in `header-v4.md` §2–§3 (the `active` flag and `voting_possible` keyed to the target period) |

New in revision 3: §6.4 (a lane nobody mines honestly can't be protected by any work rule) and §8.4 (RandomX on mobile).

**Independent review of revision 3's first draft (2026-10-22).** Findings and answers:

| Finding | Severity | Answer |
|---|---|---|
| Mining a subset of the algorithms is the cheapest attack, and the simulation didn't try it: an algorithm the attacker skips kept its honest reference for free | high | `subset2`/`subset3` added; references now fade (§6.1), so skipping costs the attacker; `subset3` (about 2× on three algorithms) remains under every equal-algorithm rule and is stated (§6.4, §6.5) |
| The 60-block success threshold hid cheap shallow reorganisations, helped by the 4× clamp | high | Clamp now 1×; 6-block results stated (§6.3): shallow reorganisations are mostly luck under every rule, so proof-of-work confirmations alone mean little before stake voting |
| §8.4's sampled RandomX checks make committee grinding free and let a light client follow a chain full nodes refuse | high | Sampling withdrawn; recommended: check every header, one cache at a time, grouped by seed (§8.4) |
| §10 listed merged-seed `G` = 512 | medium | 128, per ADR 0061 |
| "The simulation's numbers hold either way" for the escape wording was false | medium | Corrected with the re-run's figures (§7) |
| An algorithm whose miners leave stays hard for days or weeks | medium | Stated (§7, §6.4 option A's costs); §12 question 11 |
| §11 understated proof storage and header sync | medium | Restated: about 40 GB a year, 150 MB per 2,000 headers, worst case |
| A single RandomX cache thrashes on a branch that alternates seeds | medium | Verify grouped by seed (§8.4) |
| `isqrt` undefined; the work accumulator's width; per-block storage of references; checkpoint bootstrap needs reference data | low | §6.1 |
| §5's collision text contradicted its table (Pepecoin) | low | Fixed |
| A duplicated §7 heading; "no rule loses to the spike" overlooked `raw` | low | Fixed |
| Option A's founder mining bears on the fair launch | low | Stated in §6.4 |

