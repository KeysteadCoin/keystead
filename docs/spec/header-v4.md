# Keystead consensus: header v4 and the stake root (phase 5, first half)

> **Status: revision 4, built** (P5-3 stage B, owner, 2026-10-21; the outside review comes before the public release). §1 to §3 (B2 to B4) are in `consensus.md`, with the stake leaf and root since extended by delegation (v2) and finality (v3); §4 and §5 (light clients) are built (B5, B6).
>
> **Scope.** Phase 5's first half, chosen by the owner on 2026-10-16 ("start the header and stake-root half"):
> - the header format with room for four algorithms;
> - the stake root;
> - fixing each voter snapshot one period earlier;
> - the light client checking stake votes for itself.
>
> **Multi-algorithm mining** was adopted later (`multi-algo.md` revision 3, ADR 0068): `algo` names one of four algorithms, and fork choice uses its work rule (`consensus.md` §4.4). This document's text from before that is kept as written.
>
> **When adopted:**
> - it replaces `consensus.md` §4 (header layout) and §4.3 rule 1;
> - it adds the stake-change leaf to §4.1, rewording §4.1's "a block without extensions has the same merkle root as before extensions existed" (true within v4, not across the v3 → v4 change);
> - it adds its tags (`stake-change`, `stake-leaf`, `stake-node`, `stake-rest`, `stake-root`) to §2's tag table;
> - it changes §4.6 (snapshot timing) and §8 (genesis, regtest's `unbonding_delay`, the light-client parameters);
> - its light-client rules become part of ADR 0034, whose `Votes` row gains the stake-change leaf and its branch;
> - `finality.md` §8's "burned outpoints go into the block filter" becomes "burned stakes are listed in block extension type 1" (§1). (Superseded: burns were built from the block's evidence, and type 1 is released, ADR 0081.)
>
> **Revision 3** (P5-3, 2026-10-20): takes in P5-1 (ADR 0053) and ADR 0036's start rule, and answers the second and third reviews (§9).
>
> **Revision 4** (2026-10-20), after the owner's decision "go with §4.7 and 1B + 2C":
> - the voting fixes are decided (ADR 0054), and the passages that were pending on them now cite it;
> - **the light client derives every stake root itself (§4.4)** instead of accepting one that is vouched for. Committee approval and `root_confirmations` are gone;
> - the root commits to **every unspent stake** with its full output (§3). Every block's stake changes are committed in its merkle tree (§1), and spends are checked against every rule a full node applies (§4.4). Every period commits its stakes, including periods where voting isn't possible yet;
> - a fourth independent review found the first draft of the derivation unsound on private branches, and a fifth found gaps in the fix; this text answers both (§9). The fix adds **a per-block stake-change list to the merkle tree (§1)**: a block-format addition for the owner to note.
>
> **Owner decisions (2026-10-21):**
> - regtest's `unbonding_delay` becomes 31 (§6);
> - `algo` and `extra` are kept in the header now (§1), so the header changes once and the chain resets once;
> - the staleness rule is adopted, with network groups meaning a different ASN or a different /16 (§4.5);
> - the stake-change leaf is adopted, with capped lists in a fixed sort order (§1);
> - the outside review comes before the public release, not before building: stage B goes ahead now, with §2's timing (B2) built together with the stake root (B3).

## 1. Header v4

> **Built (P5-3 step B4, 2026-10-21):** in `consensus.md` §4, §4.1, §4.2 rule 8 and §4.3 rules 1 and 9 (rule 6 when written), with new genesis blocks (§8 there), `CHAIN_FORMAT` 12, P2P protocol 11 and the light store format 4. Vectors: `tests/vectors/header_v4.json`.

```
Header = version:u32 | prev_hash:32 | merkle_root:32 | filter_root:32 | stake_root:32
       | reserved:32 | time:u64 | bits:u32 | algo:u8 | nonce:u64 | extra:32
                                                                    (217 bytes)
Block  = Header | txs: list<Tx> | votes: list<Vote> | extensions: list<BlockExtension>
```

`extensions` and its merkle leaf are exactly as `consensus.md` §4 and §4.1 define them (ADR 0053).

**The stake-change leaf.** Every block's merkle tree gains one leaf after the transaction leaves and before the extension leaf (if any) and the votes leaf. It is **computed from the block**, not carried in its encoding: `Block` above is unchanged, and the leaf exists only inside the merkle root.

```
StakeChange = spent: list<OutPoint> | created: list<OutPoint>
leaf        = Tagged(leaf, Tagged("KSTD/stake-change/v1", StakeChange))
```

- **`spent`** lists every input of every non-coinbase transaction that has at least one Unbonding output.
  - Under `consensus.md` §3.4 rules 2 and 3, a valid transaction spends stakes exactly when it has an Unbonding output, and then every input is a stake.
  - So `spent` is a function of the block's body alone, with no UTXO lookup, and §4.2 rule 2 (`merkle_root` matches) stays a context-free check.
  - A transaction that breaks rule 2 or 3 makes the block invalid by the contextual rules anyway.
- **`created`** lists every Stake output. Coinbase outputs are always Pay (§7), so they never appear.
- **Fixed sort order:** each list is sorted by outpoint, ascending (`txid` as 32 bytes, then `vout` as a number, as §2 defines), with no repeats. The order doesn't depend on where transactions sit in the block, so there is exactly one encoding.
- **Stakes removed without a spend** (finality's burns of provable double-signers, `finality.md` §8, or a later rule) can't go in this leaf.
  - The leaf is computed from the transactions, so old nodes would compute it without them. A soft fork that changed it would change the merkle root, and old nodes would refuse every new block: a hard fork.
  - Such removals instead arrive through the **block extension area** (ADR 0053). It is carried in the block and committed in the merkle root, and old nodes accept any content.
  - Finality's burns, built (f4, f7), need none of it: they follow from the block's evidence, which full nodes and light clients both apply. Extension type 1, once reserved here for them, is released (ADR 0081); a later kind of removal would take an extension type by its own soft fork.
  - A light client that doesn't implement that soft fork keeps the burned stakes. On a fully proven branch it then sees a root mismatch, stays pending with the upgrade warning (§4.4, ADR 0053), and never marks the honest chain invalid.
- Both lists may be empty, and the leaf is always present.
- **Capped length:** each list holds at most `MAX_STAKE_CHANGES` = 27,000 entries, a consensus constant. A 1,000,000-byte block can't hold more, and a reader checks the count before allocating.
- **Block rule:** it is §4.2 rule 2 itself. A block whose `merkle_root` wasn't computed with the right leaf doesn't match.
- The votes leaf stays last (ADR 0053), and the votes proof keeps its shape (its index is the leaf count less one).
- **Why it exists:** a light client gets every block's stake changes with an ordinary merkle branch. On a block the honest chain mined, they are then complete and committed by proof of work, whoever serves them, with no filters (§4.4).
- **Cost:** 36 bytes per changed stake, plus 8 bytes for the two counts. A block with no stake changes pays exactly 8.

## 2. When a snapshot is fixed (changes `consensus.md` §4.6)

> **Built (P5-3 step B2, 2026-10-21):** this section is now in `consensus.md` §4.6, with regtest's `unbonding_delay` at 31 and the parameter tests in `params.rs`.

**The snapshot for the period starting at `E + voter_period` is fixed at height `E`,** the first block of the period before it. (Today a period's snapshot is fixed at that period's own first block.)

**What it holds.** Every stake in the UTXO set **after applying `E`'s votes on its parent, and before applying `E`'s own transactions**, that is eligible at `E + voter_period` (§3.4: stake age counted to that height). These are left out:
- stakes absent in the period that ended at `E − 1`, judged as now (the votes on `E − 1` carried in `E` count). Absent stakes are left out in ADR 0054's order and within its two limits: at most a third of the eligible weight, and at least `min_voting_stakes` kept. A stake that doesn't fit stays in, and the walk continues. **No stake is left out when the target period isn't active** (below, and ADR 0054).

**Voting not yet possible** (ADR 0036). When `voting_possible(E + voter_period)` is false, the period is **not active**: no draws, no votes, no absence. The test is keyed to the **target** period's start, not to `E`. The root still commits the period's stakes (§3), so every period from genesis on can be checked (§4.4).

**When it is final.** The set is fixed when `E` is connected. If `E + 1`'s votes later cancel `E`'s transactions, nothing changes, because `E`'s transactions were never part of it.

**Epoch 0.** Every period whose start lies in epoch 0 is not active. This is a rule, not merely a consequence of `stake_age = epoch_length`. (With that equality, nothing is eligible in epoch 0 either, so its drawn set is also empty.)

**Outpoint order** (here and in §4.6's drawing order, which already uses it) compares `txid` as 32 bytes lexicographically, then `vout` as a number. Note that this is **not** the byte order of the 36-byte encoding once `vout ≥ 256`.

Everything else in `consensus.md` §4.6 and §4.7 is unchanged: who votes on a block, the drawing order, the vote rules, the outcome, rewards and the rate `S`. ADR 0054's changes to them (what "active" means, the absence cap, the rank cap, late blocks' work) apply as that ADR states.

**New parameter tests:**
- `stake_age > voter_period`. A stake eligible for a period then always existed when that period's snapshot was fixed, so **new stakes start voting at the same height as today**.
- `unbonding_delay ≥ 2 × voter_period + 1`. A stake spent just after `E` stays drawable, and gets paid, for up to two periods. Its coins must not be spendable before its last possible vote is paid.
- `stake_age − voter_period ≥ light_max_reorg` (§4.5). A stake that becomes eligible was created deeper than a light client will reorganise without asking, so a private branch can't make new stakes for its own snapshot (§4.4).

**Consequence.** Absence takes effect a period later. A stake that votes once and then goes offline keeps its seats for up to three periods, against two today. In a partial outage, recovery takes one period longer (about 6 more days while blocks wait out the timeout). In a near-total outage, ADR 0054 makes the chain crawl at one block an hour until stakers return, with or without this timing. The vote timeout and the no-work rule for late blocks apply throughout.

## 3. The stake root

> **Built (P5-3 steps B3 and B4, 2026-10-21):** computed and stored by full nodes, in `consensus.md` §4.10, and committed by every header (§4.3 rule 9 there).

The root commits to **every unspent Stake output** at the snapshot point, in two groups:
- **the drawn set:** the eligible stakes not left out for absence. Votes are drawn from it. It is a Merkle sum tree, so a draw's weights are committed;
- **the rest:** every other unspent stake. These are stakes not yet old enough to be eligible, and eligible stakes sitting out for absence. They are a flat list.

```
leaf(s)    = Tagged("KSTD/stake-leaf/v1", outpoint:36 | height:u32 | amount:u64 | lock:32
                                          | vote_key:33 | reward_lock:32)
node(L, R) = Tagged("KSTD/stake-node/v1", hash(L) | sum(L):u64 | hash(R) | sum(R):u64)
             sum(leaf) = amount;  sum(node) = sum(L) + sum(R)
rest(set)  = Tagged("KSTD/stake-rest/v1", count:u32 | hash(leaf) …)        # in outpoint order
root       = Tagged("KSTD/stake-root/v1", top | total:u64 | count:u32 | active:u8
                                          | rest:32 | rest_count:u32)
```

- **The leaf is the whole output.** `amount`, `lock`, `vote_key` and `reward_lock` are the Stake `TxOut`'s fields, and `height` is the block that created it.
  - With them, a light client can check a spend's signatures (`consensus.md` §3.3: the sighash commits to the spent `TxOut`) and any height-based policy condition (ADR 0050).
  - It can also work out eligibility from `height` alone.
- **`top`, `total` and `count`** describe the drawn set's tree. **Pairing** is as in §4.1: adjacent pairs, and an unpaired last node moves up unchanged.
- **`active`** is 1 when voting is active for the period (ADR 0054: decided by the eligible stakes **before** absence, and only when `voting_possible`), and 0 otherwise. `count` is taken after absence, so `active` can't be derived from it. With 20 eligible stakes and 5 absent, `count` is 15, yet voting is active.
- **When the period is not active,** no stake is left out for absence, so the drawn set is every eligible stake, and nothing is drawn from it.
- **`rest_count`** is the number of stakes in `rest`. It is in the preimage so a client downloading `rest` (§5) can stop at a committed count.
- **An empty set** has `top = 0^32`, `total = 0` and `count = 0`. `rest` over no stakes is `Tagged("KSTD/stake-rest/v1", 0:u32)`, with `rest_count = 0`.
- **Totals** are below the 21M cap (`< 2^51`).

**Header rule:** a block in period `p` (heights `E … E + voter_period − 1`) carries `stake_root = root(snapshot of period p + 1)`. That snapshot is fixed at `E` from `E`'s own state, and `E`'s body (committed by its `merkle_root`) determines it, so the definition is not circular.

**A branch for the leaf at `index`:**
- its shape is derived from `(index, count)` by §4.1's pairing. Each step gives the sibling's hash and sum, or nothing where the node moves up unpaired;
- checking it recomputes `top` with checked `u64` sums, and requires the computed sum to equal `total`;
- the stake's offset (the sum of every stake before it) is the sum of its left siblings;
- amounts are at least `min_stake`, so no range is empty.

**Size.** A leaf's preimage is 145 bytes (177 with its 32-byte hash, as a light client stores it). `rest` is a flat hash, so a node rehashes it once per period, in time linear in the number of stakes. A light client downloads it whole only at bootstrap (§4.1).

When service nodes add delegated weight (`consensus.md` §10.3), the leaf gets a new version.

## 4. Light clients (normative for light clients)

A light client **keeps every unspent stake and derives each period's stake root itself**, the way a full node does:
- it learns every block's stake changes from the block's own stake-change leaf (§1), whose outpoints point it to the transactions to fetch;
- it applies only spends whose transactions pass every rule it can check (all of them, since every input is a stake it tracks);
- it adds only stakes whose creating transaction is in the block;
- it accepts a header's `stake_root` only when its own derivation reaches the same value.

It then checks every block's votes against that snapshot, computing the draws itself. Nothing needs vouching. §4.6 states the one thing a light client can't check that a full node can.

### 4.1 Starting point

Every release ships an **assumed checkpoint** in the network parameters. It holds:
- the height `C` of the first block of a voter period (call it period `c`);
- that block's hash;
- `root_c`, the root governing votes on period `c`. It is taken from period `c − 1`'s headers; `C`'s own `stake_root` is `root_{c+1}`.

Until a release sets one, the checkpoint is genesis with the empty root.

**Bootstrap.** The client downloads, from any peer:
- period `c`'s drawn set, checked against `root_c` (its `top`, `total` and `count`; `rest` is checked only as a hash). These give period `c`'s draws, which decide absence for period `c + 2`;
- period `c + 1`'s drawn set and rest, checked against `C`'s `stake_root`. These are every unspent stake fixed at `C`, with its full output, and the base for deriving `c + 2`.
- Stakes created after `C` are proven as they appear (§4.4), so the client never needs blocks below `C`.
- Period `c − 1` isn't needed: a stake sitting out of period `c` has no seats in it, so it can't meet the absence bars.

A client may also start from genesis, where every set is empty, and derive everything. The checkpoint only saves time.

A light client never accepts a branch without the assumed checkpoint, and warns when its checkpoint is older than `checkpoint_max_age` (*proposed: 90 days*: "Update the app to keep your balance checked").

**What it holds.** For every period still within `light_max_reorg` of its tip, on each branch it is following or holding pending:
- every unspent stake (177 bytes each);
- which of them sit out;
- for the current period, each stake's seats and carried votes.

At 10,000 stakes that is about 1.8 MB per period; at 100,000, about 18 MB. About 9 periods lie within `light_max_reorg` on mainnet: about 160 MB at 100,000 stakes if nothing were shared. Periods share their unchanged leaves, so an implementation keeps one set plus each period's changes.

### 4.2 The per-block rule, checked by the light client

**Work, from headers alone** (ADR 0054, the full-node rule). Block `N+1` adds no work when `voting_possible(height(N))` and `time(N+1) − time(N) ≥ vote_timeout_secs`, whatever it carries. Otherwise it adds its full work.

**Votes,** for every block `N` whose period is active (its root's `active = 1`), with child `N+1`:
- if `time(N+1) − time(N) < vote_timeout_secs`, `N+1` must carry at least 3 votes on `N`;
- **every vote `N+1` carries is checked (§4.3), whatever the gap.** Late blocks' votes still pay voters and can still cancel `N`;
- a branch failing either is invalid.

When `N` is **not** in force, `N+1` must carry no votes (§4.6 block rule 1), or the branch is invalid.

A period whose root the client hasn't yet derived leaves its blocks **pending** (§4.4), not judged.

These are the rules a full node applies. A miner with hashrate but no stake can't make on-time blocks, and its late blocks add no work, so the light client sees the same work as a full node.

**Cancellation.** The client counts committee rejects itself (§4.6), on every block in force. A cancelled block's transactions don't count as spends or creations in §4.4. The client follows only blocks it has checked (§4.4, "Branches heavier than the client's checked tip"): every block it follows has its period's root derived and its carried votes checked, so it never needs a node's word on a cancellation. ADR 0034's "nodes' majority" fallback and "possibly cancelled" badge are retired for every block the client checks (owner, 2026-10-22; B6d review): a block whose period isn't derived yet, while catching up, isn't followed at all, and the wallet waits at its last checked block. **One exception, below the assumed checkpoint:** the release vouches for those blocks, and the client holds no stake state there, so it can't count their votes. For a block below the checkpoint (a wallet restored with older payments), the nodes' majority and the "possibly cancelled" badge still apply. With genesis as the checkpoint, as on every network today, there are none.

### 4.3 Checking a vote

The client holds the snapshot governing `B`'s period, so it computes `B`'s draw itself (§4.6: `Tagged("KSTD/vote-draw/v1", hash(B) ‖ i:u32)`, weighted, without replacement, in outpoint order). For each vote that `B`'s child carries, it checks:
- `vote.stake` is the stake drawn at some rank `i`, and the votes are in strictly ascending rank;
- `i` is admissible: `i < min(count, 5 + floor(min(g, vote_timeout_secs) / vote_step_secs))`, at most 125 ranks (ADR 0054);
- the signature is the 64-byte compact ECDSA form with **low S** (as `libsecp256k1` verifies it, and as full nodes check it), and verifies with the stake's `vote_key` over §4.6's message.

A block whose carried votes are **not all** valid is invalid, for light and full nodes alike (§4.6 rule 2).

The client also records, for each stake:
- its committee seats;
- its **seats on timed-out blocks**, meaning committee seats on blocks whose child carried fewer than 3 votes (ADR 0054; the gap doesn't decide this);
- its carried votes.

These feed the absence judgement in §4.4.

**Draw cost.** Up to 125 weighted draws per block over the drawn set. A naive walk over 100,000 stakes is about 12.5 million steps per block. Implementations keep the weights in a Fenwick tree (or walk the sum tree), for `O(log n)` per draw.

### 4.4 Deriving the next period's root

The root for period `q` is carried by every header of period `q − 1`, which starts at `E`. Every header of period `q − 1` on a branch must carry the same `stake_root`; a branch where they differ is invalid. The snapshot is fixed at `E` (§2), so the client derives it as soon as it holds `E` and the votes `E` carries.

It starts from `U`, the unspent stakes fixed at `E − voter_period` (the drawn set and the rest of period `q − 1`'s root). The **window** is blocks `E − voter_period … E − 1`. A block in it **took effect** unless it was cancelled; `E − 1`'s cancellation is known from the votes `E` carries. Blocks that didn't take effect are skipped.

For each block of the window that took effect, in order, the client takes the block's stake-change leaf (with its merkle branch, §5). It then fetches the transactions behind the leaf's outpoints (`StakeDiff`, §5): for a `created` entry, the transaction whose txid the outpoint names; for a `spent` entry, the transaction with that input. Within each block it first **adds every `created` stake, then removes every `spent` one**. The lists are sorted by outpoint, not by transaction, but the result is the same: a transaction can only spend outputs of earlier transactions, so any stake both created and spent in one block is created before it is spent. The transactions' claimed indices only shape their merkle branches.

1. **Spends.** Every outpoint in `spent` must be a stake the client tracks: one in `U`, or one created earlier in the window, including earlier in the same block. It is removed. The spending transaction must be in the block (its merkle branch), every one of its inputs must be in `spent`, and every `spent` entry must be accounted for by exactly one fetched transaction. It must also pass **every** rule a full node applies to it:
   - all of `consensus.md` §3.2: version, extensions, size, amounts, every witness's form, key points, threshold and key order, no repeated input, and the version a policy spend needs;
   - §3.3: `lock_time`, and every input's witness and signatures against the leaf's `TxOut`, including policy conditions, the `after` height, the outputs-keep-the-lock rule, and reserved witness versions, which are **accepted** as consensus accepts them (ADR 0050);
   - §3.4: every input a stake, every output Unbonding, and the fee cap.

   It can apply all of them because every input of a stake spend is a stake (§3.4 rule 2) and the client holds each one's whole output.
   - A transaction that is **present and fails** any rule makes the branch **invalid**. The block's own leaf names it, so it isn't a missing proof.
   - A `spent` entry naming an outpoint the client doesn't track also makes the branch invalid, once the client holds every transaction the window's leaves point to.
2. **Creations.** Every outpoint in `created` must be a Stake output of its transaction, which must be in the block. The output must have at least `min_stake` and a valid `vote_key`. Its leaf, with `height`, is read from the output itself. An outpoint the client already tracks makes the branch **invalid**: it can only be a replayed transaction.

   The client can't check the creating transaction's other inputs, which are ordinary coins it doesn't track. See "The one limit", below.

3. **Removals without a spend.** Finality's burns, which the client applies from each block's evidence (`finality.md` §14). Any other kind would come with a later soft fork through the extension area (§1, ADR 0081).

4. **Eligible.** The eligible stakes are those in the new `U` with `height ≤ E + voter_period − stake_age`.
5. **Active.** Voting is active for `q` when `voting_possible(E + voter_period)` and at least `min_voting_stakes` stakes are eligible (ADR 0054).
6. **Absence.** If voting was active for period `q − 2`, the period that ended at `E − 1`, **and** is active for `q`, judge absence from the seats and votes recorded in §4.3, exactly as ADR 0054 says: the bars, the order, both limits, and continuing past a stake that doesn't fit. Stakes that sat out period `q − 2` aren't judged. If `q` isn't active, nothing is left out.
7. **The root.** Build the drawn set (the eligible stakes not left out), its tree, `rest` over every other stake in `U`, and `root` (§3). **It must equal the header's `stake_root`.**

**Missing versus wrong.**
- **Missing.** A leaf entry with no transaction behind it yet is a **missing proof**. The branch stays **pending**, and the client asks another peer. A peer can delay a branch but never get it marked invalid by holding something back.
- **Wrong.** The branch is invalid only when a proof that is present fails a check, or when the client holds every transaction its leaves point to and they don't match the leaves.

**Why this matches a full node.**
- **Removals.** A stake leaves `U` only through a spend that passes every rule a full node applies, or through absence, which the client computes. So an attacker can't drop honest stakes without their keys.
- **Every change is found.** A block's stake changes come from its own leaf, committed by its `merkle_root` and its proof of work. On every block the honest chain mined, including the shared blocks below a fork, the list is complete: full nodes refuse a block whose leaf doesn't match. No spend can be hidden there and no creation left out, whoever serves the proof.
- **Additions.** A creation can only add a stake, from a block on the branch. It affects a drawn set only once it is `stake_age` old. A snapshot fixed at `E` draws only on stakes created at or below `E + voter_period − stake_age`, which is `stake_age − voter_period` blocks or more below `E`.

**The one limit: long private branches.**
- The client takes an attacker-mined block's stake-change leaf and creations on the attacker's word, apart from the creating transaction being in the block. It can't check that the transaction's ordinary-coin inputs are real, so a stake can be invented there. (Leaving a spend out of an attacker block's leaf is just not including the spend.)
- An invented stake can be drawn only by a snapshot fixed at least `stake_age − voter_period + 1` blocks after the fork: 1,297 on mainnet and testnet, 11 on regtest. Until then, every stake that branch can draw was created on the shared chain, whose stake changes are committed by honest blocks.
- So against a private branch shorter than that past its fork, **the light client sees exactly the snapshot a full node sees**.
- Against a longer one, a full node would refuse an invented stake, and the light client can't. To get there, the branch must stay heavier for more than 1,296 blocks after its fork, and every on-time block must carry votes from the real snapshot, at the grinding cost the options paper prices (§7.3).
- **The client asks before following such a branch.** A reorganisation also needs the user's action when the candidate tip is more than `stake_age − voter_period` blocks past the fork (§4.5), whatever the fork's depth below the client's tip.
  - §4.5's depth limit alone wouldn't do. It counts from the client's tip, and a branch forking 1,100 blocks below the tip could still run 1,297 past the fork if it holds more blocks than the client's chain does.
- Even then, the client compares only against what it sees. A client that lags the honest tip (up to the staleness bound, §4.5), or is eclipsed, may never see the honest chain. Eclipse is an assumption here, as it is for the staleness rule.
- A future UTXO-set commitment, the header's `reserved` field, would close this limit.

**What else a light client takes on trust.** As any light (SPV) client, it doesn't check a block's other transactions, the coinbase, or the ordinary UTXO set. Proof of work and the vote rules stand behind them. Everything about stakes, votes and the voter set it checks itself.

**When the roots don't match.** A client that holds all of a window's leaves and every transaction they point to derives the same root as a full node, under the rules it implements. So:
- **While anything is missing,** a mismatch means a missing proof. The branch waits as **pending** while other peers are asked.
- **With everything present,** a branch whose derived root differs from its headers' stays **pending and is never followed**. It is not marked invalid.
  - A full node would refuse it if the client's rules are current.
  - But after a soft fork the client doesn't implement, such as a new kind of stake removal in an unassigned extension type, the honest chain could look like this. Marking it invalid would then fork the client off for good, while pending only stops it following, and the upgrade warning (ADR 0053) tells the user why.
- A peer whose proof fails a check is banned.

**No proof-of-work-only state.**
- A root never needs vouching, and every period's root commits its stakes, active or not.
- An outage, a period with voting inactive, the periods before `voting_start_height`, or a testnet dip below 16 eligible stakes is derived like any other period (with `active = 0` where voting is off).
- A client starting from genesis derives everything from the empty set.
- ADR 0034's "proof of work only" warning remains only for a stale client (§4.5).

**Branches heavier than the client's checked tip.**
- The client follows the most-work branch whose blocks it has **fully checked**: every root derived, every carried vote checked.
- A heavier branch whose votes, proofs or roots aren't settled yet is kept **pending**. It is not followed, and it doesn't stall the client: the missing data is fetched from other peers. A branch proven wrong (a bad vote, a block that doesn't pass §4.2) is marked invalid, and its peer is banned.
- So a hashrate-only branch whose votes or roots can never be settled stays pending for ever, and the client keeps following the checked one. Advanced mode shows "a heavier branch is waiting for checks".
- The client never picks a lower-work branch over a heavier one that it has checked.

**Why there's no early signal.** Revision 3's §4.7 kept committee approval as an early "stake-verified" signal while the proofs downloaded. It is dropped. The proofs for period `q` are complete at `E`, a whole period before `q`'s votes need them, so there is nothing for an early signal to cover. And an early signal would reopen the gap derivation closes.

### 4.5 Depth, staleness and checkpoint age

Three bounds, each against a different threat, and all derived from `unbonding_delay`:

- **Reorganisation depth.** The client refuses, without the user's action, to reorganise more than `light_max_reorg` blocks below its checked tip, **or** onto a tip more than `stake_age − voter_period` blocks past the fork (§4.4, "The one limit"). `light_max_reorg = unbonding_delay − 2 × voter_period − 1`: mainnet and testnet 1,151, regtest 10 (with §6's change). Beyond that depth, the stakes that signed a block's votes may have unstaked, and **their keys can be bought** from owners who no longer lose anything by selling. (Still-locked stakes can also sign conflicting votes at no cost, since there is no slashing yet, §10.4. The bound limits only the key-buying route.) These limits apply only to leaving the followed chain: a branch that extends the checked tip is never limited by them, however far it reaches. Parameter tests require `light_max_reorg ≥ voter_period` and `stake_age − voter_period ≥ light_max_reorg` on every network. **Assumption:** the client isn't eclipsed (§4.4, "The one limit").
- **Staleness** (adopted, owner 2026-10-21).
  - **When it applies.** A client is stale when its checked tip's timestamp is more than `light_max_reorg × target_spacing / 2` behind its clock: about 9.6 hours on mainnet and testnet. The halving allows for blocks faster than the target. **Regtest has no staleness rule.** It would apply after 5 minutes and make tests flaky.
  - **The threat.** While the client was away, the stakes in its newest snapshot may have unstaked. Someone holding their old keys could build a branch from the client's tip whose votes, and whose root derivations, all check. And the branch may by then be past §4.4's limit.
  - **What it does.** A stale client syncs as usual, but accepts the new chain as stake-verified only if **at least 4 peers in distinct network groups**: a different autonomous system (ASN) each, or, where the client has no ASN map, a different /16 (IPv4) or /32 (IPv6) each, as Bitcoin Core groups peers serve the same best tip, or tips where one extends another by at most 6 blocks, to allow for propagation. Otherwise it marks the chain proof of work only until a release checkpoint covers it, with ADR 0034's warning.
  - **Honest limit.** This raises the cost of eclipsing the client; it doesn't prove anything. It only ever downgrades a label, so it can't make things worse. The Settings text says so.
- **Checkpoint age** (§4.1): 90 days, against an outdated release.

### 4.6 What this does and doesn't protect against

**What it gives.** A light client that isn't stale or eclipsed checks everything a full node checks about votes and the voter set, on any branch up to `stake_age − voter_period` blocks past its fork (§4.4, "The one limit"). With §4.5's second bound, that covers every branch it would switch to without asking. Against those, it is as safe as a full node, against hashrate without stake and against minority stake alike.

**Beyond that,** on a private branch that has stayed heavier than the honest chain for more than 1,296 blocks, a light client can be shown stakes no full node would accept.

**What it doesn't.** It is **not** safer than the chain itself. On a private branch, a minority of stake can grind block hashes so that committees favour it. The options paper's simulation (§7.3) prices that, as upper bounds on the cost:
- about a third of the governing snapshot with about 1.4× the honest hashrate;
- a quarter with about 2.3×;
- a fifth with about 3.7×.

That is a property of the voting design, affecting full nodes too, and outside this spec. Finality checkpoints (ADR 0018) are the planned answer.

## 5. Light-client protocol (P2P, not consensus)

- **`GetVotes` / `Votes`** as ADR 0034 defines them (at most 5 votes), plus **the block's stake changes** (both lists), **the block's leaf count**, and **one multiproof for the block's last leaves** (owner, 2026-10-21, in place of "the two adjacent leaves", which they aren't when the block has extensions):
  - The last leaves are the stake-change leaf and the votes leaf, or, when the block carries extensions, the stake-change leaf, the extension leaf and the votes leaf. `Votes` carries the extension leaf's hash when there is one, which says which shape applies. A wrong claim can't pass: the three leaves are hashed under different tags, so the proof fails.
  - **The multiproof:** the leaves sit at indices `L − k … L − 1` (`k` = 2 or 3, `L` the leaf count). Level by level from the leaves, for each known node in ascending position whose sibling exists and isn't known, the proof gives the sibling's hash, in that order; each level then pairs as §4.1 does, an unpaired last node moving up unchanged. It is checked by recomputing `merkle_root`, and a proof with any hash too many or too few is refused. A tail range needs at most one hash per level.
  - Vectors: `tests/vectors/tail_proof.json` (`tail_proof.py`).
  - **The leaf count is not pinned** (B5 review, 2026-10-21; replaces "the client binds the leaf count on first accept"). An unpaired node moves up unchanged, so one proof can fit a family of tree sizes (with `k` = 2: 4, 6, 10, 18, … leaves), and a transaction's branch can also verify under another index and size (in an 11-leaf block, the transaction at index 8 also proves as index 4 of 7). Binding the first count a peer gives would let a hostile first peer make every honest proof fail. So:
    - the client accepts a proof under the count it comes with, and never refuses a proof, or bans a peer, because its count differs from an earlier one for the same block;
    - **what a proof does establish is membership and position at the end:** the leaves it proves are leaves of that block (leaf and node hashes have separate tags, so nothing else can pose as a leaf), and the tail leaves are the block's last ones (each tail leaf has its own tag, so no transaction can pose as one, and a shifted tail fails at the root);
    - **an index establishes nothing,** and is used only to shape the branch and to order entries. Repeats are found by `txid`, never by index. Nothing in §4.4 depends on a transaction's position in its block (step 1 and 2's order within a block doesn't change the result), and the derived root is the backstop.
  - Each list is checked against its 27,000-entry cap before parsing.
  - No stake leaves or branches are sent with them, since the client computes draws itself.
  - The client asks for every block it follows, so it has every block's stake changes, and every block's votes where its period is active.
- **`GetStakeDiff(E_hash, page)` / `StakeDiff{E_hash, page, last, entries}`**: the transactions behind §4.4 steps 1 and 2 for the snapshot fixed at `E`, meaning every transaction in the window that spends or creates a stake, in blocks that took effect and in cancelled ones. The client skips entries in cancelled blocks.
  - **An entry** is a block height, the transaction with its witness, its index, and the merkle branch of its leaf.
    - The index and leaf count only shape the branch (see `Votes` above: neither is pinned). The leaf's tag keeps a transaction from posing as a votes, stake-change or extension leaf.
    - The client computes `txid` from the stripped encoding and `wtxid` from the full one, and refuses trailing bytes.
  - **Entries are in strictly ascending (height, index)** across all pages. A peer is banned for any of these:
    - an entry out of order by its own (height, index), or a transaction repeated in one block (the same `txid` twice at one height). The same `txid` at two heights is not a lie: a transaction in a cancelled block can be mined again in the same window;
    - an entry that its block's stake-change leaf doesn't name;
    - a page over the cap;
    - more pages than the window's blocks could hold.

    Pages are at most 1,000,000 bytes and are checked against the cap before parsing; a transaction is at most 100,000 bytes (§3.2).
  - **Serving.** A node builds the pages **once, when it connects `E`**, and keeps them as long as it keeps `E`'s undo data. Serving is a lookup, charged against the peer's budget by size. A client catching up further back than its peers keep, bootstraps again from a checkpoint.
  - **Not always served** (B5 review): a node prunes a period's `StakeSet` pages once the period leaves `light_max_reorg`, and doesn't rebuild them. After a reorganisation deeper than that, or onto a branch with more work but a lower tip, a recent root's set may be missing from that node. The client asks another peer, and failing that bootstraps again from a checkpoint. This is never a reason to ban the node.
  - **An entry left out** shows at once: the block's stake-change leaf points to it. The branch stays pending (§4.4, "Missing versus wrong") and the client asks another peer.
- **`GetStakeSetIndex(root)` / `StakeSetIndex{root, index}`** (ADR 0082, owner 2026-10-24; protocol 26): asked first, for bootstrap. The index is the root's preimage, the drawn set's tree nodes over each run of 1,024 leaves (`consensus.md` §4.10), each other list's count and chunk hashes (the rest, the registry's three lists, the finality state's five), the registry's epoch figures and the finality state's other fields. The client checks it against `root` before fetching any page: the preimage hashes to `root`, the nodes rebuild `top` and `total`, and every list's chunks rebuild its field. A finality state over what the client holds is known here, before any page, and is not a lie.
- **`GetStakeSet(root, page)` / `StakeSet{root, page, last, drawn, rest, registry, finality}`**: for bootstrap (§4.1).
  - Leaves in strictly ascending outpoint order within each group; the two groups are disjoint.
  - At most 1,000,000 bytes a page.
  - The lists come in order (the drawn set, the rest, the registry's nodes, delegations and tombstones, the finality state's five lists); a list begins only once the one before is whole.
  - Every run of 1,024 items is checked against its node or chunk hash from the index as soon as it is whole, so a lie shows within a chunk of where it is told, not after the last page. The client refuses anything past a committed count, and at the end rebuilds the whole root once more.
  - Served for the assumed checkpoint's two roots and for the roots of the last `light_max_reorg` blocks.
- **Light-client costs** (measured 2026-10-22 on regtest, P5-3 B7, with 74 stakes: one window spammed with 74 stakings, then 2 unstakes a period, 66 stakes left at the end; `measure_light_client_serving_sizes` in the node's voting tests). The figures are regtest's; the extrapolations below scale them linearly by stake count:
  - every block: the `Votes` reply (votes, the stake-change leaf and one multiproof) averaged 163 bytes, at most 2.8 KB; the stake-change leaf's preimage alone averaged 14 bytes. With the 217-byte header and the block filter (19 bytes on average), a block the wallet doesn't download costs about 400 bytes. That is about 86 MB a year of `Votes`, in inactive periods too, against about 114 MB a year of headers. The earlier estimate was about 1 KB a block;
  - per period: the stake transactions of the window, about 960 bytes per staking and 330 bytes per unstake. Typical churn is small. **Worst case for one block:** a block at the 27,000-entry stake-change cap, all stakings, is about 26 MB of `StakeDiff` (27,000 × about 960 bytes). The worst case for a whole window filled with stake transactions is still the estimate of about 144 MB;
  - bootstrap: about 150 bytes per stake on the wire (`StakeSet`): about 1.5 MB at 10,000 stakes and about 15 MB at 100,000;
  - memory: 152 bytes per unspent stake held (the earlier estimate was 177): about 1.5 MB at 10,000 stakes, about 15 MB at 100,000, and about 320 MB at the theoretical maximum of about 2.1 million stakes (21M KSTD at 10 KSTD each).
- **Filters** are not used for stakes. Stake changes come from the stake-change leaf, so there are no false positives to download and nothing for a miner to grind. The wallet's own filter scanning (ADR 0034) is unchanged: a committed filter that doesn't decode marks its block invalid, not "no match".
- The protocol version goes up. Every new parser gets a fuzz target.

## 6. Genesis and parameters

**New genesis blocks:**
- header v4, `version = 4`, `algo = 0`, `extra = 0`;
- `stake_root = root(empty)`;
- its merkle root computed with the stake-change leaf (both lists empty);
- the same time and body;
- re-mined, which changes the published genesis hashes.

The assumed checkpoint gains `root_c` (§4.1), which is the empty root at genesis.

**New parameters:**

| | mainnet | testnet | regtest |
|---|---|---|---|
| `checkpoint_max_age` | 90 days | 90 days | none |
| staleness (§4.5) | about 9.6 hours | about 9.6 hours | none |
| `light_max_reorg` (derived) | 1,151 | 1,151 | 10 |

**Parameter tests:**
- `stake_age > voter_period`;
- `unbonding_delay ≥ 2 × voter_period + 1`;
- `light_max_reorg ≥ voter_period`;
- `stake_age − voter_period ≥ light_max_reorg` (mainnet and testnet 1,296 ≥ 1,151; regtest 10 ≥ 10).

(Before B2) regtest failed the second and third (`unbonding_delay` 20; `voter_period` 10). **Its `unbonding_delay` becomes 31** (owner, 2026-10-21; about 11 more blocks in every test that waits out an unstake, and the inheritance plans' shortest wait on regtest goes from 40 to 62, ADR 0051). Revision 2 proposed 21, which left `light_max_reorg = 0`, so regtest light clients would have asked about every reorganisation.

## 7. Effect on existing data

- Regtest and testnet chains are set aside (renamed, not deleted). `CHAIN_FORMAT` goes up.
- Light-mode header stores are reset.
- Wallets rescan.
- There is no mainnet chain.
- The P2P protocol version goes up.
- Regtest's `unbonding_delay` changes from 20 to 31.
- ADR 0054's voting fixes ship in the same release, so chains reset once.

## 8. Tests and vectors required

- **Header:**
  - 217-byte encoding vectors, with and without signal bits;
  - the stake-change leaf: empty (8 bytes), spends only, creations only, a stake created and spent in the same block, a block whose leaf doesn't match refused, and `spent` computed from Unbonding outputs with no UTXO lookup;
  - the leaf order with an extension leaf present (transactions, stake-change, extension, votes), and the votes proof and multiproof with it;
  - a stake removed through a (test-only) rule on an unassigned extension type: an old light client stays pending with the upgrade warning, never marks the chain invalid;
  - each reserved value refused (`algo`, `extra`, the format byte); `reserved` takes any value (ADR 0081);
  - a deployment still locking in under format 4.
- **Genesis:** new hashes, reproduced by a separate calculation.
- **Stake root:**
  - roots for 0, 1, 2, 3, 5 and 8 stakes, reproduced by a separate implementation;
  - outpoint order with `vout` 1 against 256;
  - branches for every index;
  - a tampered sibling sum refused;
  - a branch of the wrong shape refused;
  - a wrong root preimage refused;
  - `active` set from the eligible count before absence: 20 eligible with 5 absent gives `count = 15, active = 1`;
  - `rest` for no stakes, maturing stakes only, sitting-out stakes only, and both;
  - a period where voting isn't possible commits its stakes with `active = 0`.
- **Snapshot timing:**
  - eligibility at the new time;
  - absence one period later, with ADR 0054's order and cap;
  - a stake unstaked after `E` stays drawable and paid, and its coins stay locked until paid;
  - `E` cancelled by `E + 1` doesn't change the snapshot;
  - the periods before `voting_start_height` commit their stakes with `active = 0`. A vector with 16 or more eligible stakes before `voting_start_height`: no votes, no draws, the full PoW subsidy;
  - a reorganisation across `E`;
  - the supply invariant throughout.
- **Light client, against in-process nodes:**
  - it ends exactly where a full-node wallet does, and derives every root a full node computes, across a run with stakes created, unstaked, absent and returning, from genesis and from a checkpoint;
  - **a majority-hashrate, zero-stake branch forked mid-period is refused or outweighed** (the revision 1 hole);
  - **a private branch with a bogus "spend" of honest stakes** (a transaction naming them as inputs without valid signatures) can't remove them: the spend fails §4.4 step 1, and the peer is banned;
  - **a stake created and spent in the same window** (and in the same block) is removed, and no honest peer is banned;
  - **a spend hidden from the client** is caught: the block's stake-change leaf names it;
  - **an honest creation omitted** from an attacker's diff, in shared blocks below the fork, is caught the same way;
  - a stake spend that fails any §3.2 rule (a repeated key index, an invalid key point) is refused; a reserved witness version is accepted;
  - a replayed creation of a tracked outpoint makes the branch invalid;
  - a stake created in a block later cancelled, its transaction included again in a later block and then spent;
  - a withheld `StakeDiff` entry leaves the branch pending, never invalid; a fully proven branch whose root differs stays pending and isn't followed;
  - the stake-change leaf in a period where voting isn't active;
  - a branch forking within `light_max_reorg` but reaching more than `stake_age − voter_period` past the fork needs the user;
  - `q − 2` active but `q` not: nothing is left out;
  - a forged root (stakes that don't exist) can't be derived: the branch stays pending, and the client keeps following the checked one;
  - a minority staker's private branch longer than a period is judged as a full node judges it, up to §4.4's limit;
  - a peer that withholds a creation: roots differ, and another peer's entries settle it;
  - a stake transaction in a cancelled block, mined again in the same window, is derived and no peer is banned;
  - a `StakeDiff` out of order, repeated in one block, unnamed by its block's leaf, or over its page count gets the peer banned;
  - outage, inactive voting, the first voting period, periods before `voting_start_height`, and a dip below 16 stakes: derived like any other period;
  - bootstrap from a checkpoint mid-chain, with stakes sitting out at `C` returning the period after, and stakes maturing across it;
  - low participation doesn't stall it: every block with 3 votes passes;
  - a block with one invalid carried vote is refused, even with 3 valid ones; so is a block carrying votes on a parent not in force;
  - a timed-out child carrying 3 committee rejects cancels its parent on the light client too;
  - a late block in a period where voting is possible but not active adds no work on light and full nodes alike;
  - a high-S signature is refused;
  - a reorganisation deeper than `light_max_reorg` needs the user;
  - staleness: one peer group gives proof of work only, and four agreeing groups give stake-verified;
  - withheld votes are fetched elsewhere, not treated as a failure;
  - draws computed by the client match the full node's for ranks 0–9 and a backup at rank 30.
- **Vectors shared by the full node and the light client:** a sequence of periods (creations, spends, cancellations, absence with the cap) with every eligible set, snapshot and root, computed by a separate implementation.
- **Fuzzing:** the `StakeDiff` and `StakeSet` parsers.
- **Measured before adoption is final**, on a regtest run with realistic churn and with a spammed window:
  - bootstrap size;
  - per-period `StakeDiff` size;
  - the stake-change leaf's size;
  - per-block light-client bandwidth;
  - memory.

## 9. Review history

**Revision 1, first independent review (2026-10-16).** Findings and how revision 2 answered them:

| Finding | Severity | Answer |
|---|---|---|
| The light client didn't apply the per-block vote rule, so hashrate alone could still double-spend within a "verified" period | critical | §4.2 applies the full-node rule to every block |
| One failed period stopped the client for good; honest low participation, inactive voting, a griefing miner (about 29% of blocks) or an abstaining 30% staker could cause it | critical | no period threshold; §4.4 accepts a root once a block passes the per-block rule, inactive voting falls back to proof of work only with a warning, and missing data is never a failure |
| A branch that merely looked unverified could lose to a lower-work branch | high | §4.4: missing data is fetched; never pick a lower-work branch for it |
| Threshold arithmetic wrong; about a third of stake plus cheap hashrate passes | high | the threshold is gone; §4.6 states the real bound, which is a property of the voting design, for finality (ADR 0018) |
| `pow_proof` outside the hash could poison honest blocks | high | removed (§1) |
| The depth limit was too loose; no bound on checkpoint age or time offline | medium | §4.5 formula; §4.1 age and offline bounds |
| Snapshot vs `E`'s cancellation; outpoint order undefined | medium | §2 |
| The `Votes` reply bound was wrong, and serving it was a DoS vector | medium | §5 |
| Bootstrap mid-period; proof-of-work-only exemption unclear | medium | §4.1 period start; §4.4 stated plainly |
| Small definitions | low | §4.3 |
| "New stakes vote a period later" was false | low | §2: they don't (`stake_age > voter_period`) |
| `reward_lock` missing from the leaf | low | added |
| The epoch-0 rule was implicit | low | stated |

**Revision 2, second independent review (2026-10-16).** Confirmed fixed: the `pow_proof` trap, the per-block rule on on-time blocks, the period threshold, the outpoint order, the snapshot point and its independence from `E`'s cancellation, the parameter bounds, and the seat check. Its open findings and how revision 3 answers them:

| Finding | Severity | Revision 3 |
|---|---|---|
| A heavier, vote-less branch stalls light clients | high | §4.4: follow the most-work fully checked branch; heavier unchecked branches stay pending |
| Timed-out blocks carrying ≥ 3 votes are mishandled; admissible ranks grow without bound after a timeout | high | 2B (no work for any late block) and 2A (ranks capped at 125), pending then, decided in ADR 0054; §4.2, §4.3, §5 |
| **Pre-existing, affects full nodes today:** absence can force voting inactive with hashrate alone | high | 1B (§2), pending then, decided in ADR 0054. The options paper's simulation (§7.1) finds the zero-stake form works only near the proof-of-work limit, and the few-stakes form amplifies a 5% staker to up to 68% today, against 7% under 1B |
| A forged root needs one period of minority stake against light clients, two against full nodes | high | revision 3: committee approval plus `root_confirmations`; revision 4: replaced by derivation (§4.4), which closes it |
| Proof-of-work-only mode after an inactive period lasts until a release checkpoint covers it | high | §4.4 says so plainly, and says when it happens |
| The depth, offline and checkpoint-age bounds don't fit together, and regtest 0 is unworkable | medium | §4.5 derives all three from `unbonding_delay`; staleness rule; regtest `unbonding_delay` 31 (§6) |
| Light and full validity must require **all** carried votes valid, with the signature form pinned and the root preimage checked | medium | §4.3 |
| Serving `Votes` is a DoS risk | medium | §5: built once at connect time, served by lookup, charged by size |
| Reject votes must not vouch for roots | medium | revision 3: §4.4; revision 4: nothing vouches |

**Revision 3, third independent review (2026-10-20).** Its findings, and what this revision does with each:

| Finding | Severity | Answer |
|---|---|---|
| Under 1A/1B, voting in force depends on the count before absence, but the root carries the count after it; light and full nodes disagree on which blocks need votes | high | `active` flag in the root preimage (§3, §4.2) |
| Miner confirmation adds no security on a private branch, and a forged root gives every later period free: light clients are weaker than full nodes beyond one period | high | revision 3: stated, §4.7 proposed; revision 4: §4.7 adopted as §4.4 |
| The grinding figures missed adaptive gaps (stamping the next block after seeing the draw) | high | simulated (`adaptive`); figures lowered here and in the options paper §7.3 |
| Votes on timed-out children skipped, yet they pay and cancel | medium | every carried vote checked, replies served for every block in force (§4.2, §5) |
| The no-work rule keyed on "in force" instead of the headers-only `voting_possible` | medium | the full-node rule verbatim (§4.2) |
| Rank cap off by one between documents | medium | `min(g, vote_timeout_secs)`, at most 125, matching 2A (§4.3) |
| 1B's ordering ambiguous | medium | pinned in the options paper: stop at the first stake that would pass the cap; the simulation follows it |
| The proof-of-work-only fallback is permanent and can be reached by the first voting period, a testnet dip or zero-cost griefing | medium | revision 4: no such state (§4.4) |
| Header rule 6 dropped "target ≤ limit" | low | removed; §4.3's rules apply (§1) |
| Variant A's range understated (16× under v4) | low | about 80× today and 40× under v4 (options paper §7.1) |
| 5% online figure | low | about 15% (§4.4) |
| Staleness: no tolerance; flaky on regtest | low | 6-block tolerance; none on regtest (§4.5) |
| Depth-bound rationale | low | key-buying only, stated (§4.5) |
| Root preimage needed before judging blocks | low | stated; pending until it arrives (§4.2) |
| Worst-case `Votes` reply size | low | about 150 KB stated; multiproof later (§5) |

Revision 3 also:
- takes in P5-1 (ADR 0053): `version & 0xff == 4` with signal bits, and the extension area in place of `checkpoint_sigs` (§1);
- adds ADR 0036's start rule, keyed to the target period (§2);
- records the AuxPoW chain-ID collision check in `multi-algo.md` §5.

**Revision 4 (2026-10-20).** The owner chose 1B + 2C (ADR 0054) and revision 3's §4.7. Changes:
- §4.4 is now the derivation, written in full:
  - the eligible set, active, absence and the root;
  - the proofs and why the root check makes them complete;
  - pending on a mismatch.
- Vouching, committee approval as a signal, `root_confirmations` and the proof-of-work-only fallback are gone.
- The client computes draws itself, so `Votes` replies carry no stake branches.
- A new parameter test: `stake_age − voter_period ≥ light_max_reorg`.

**Revision 4, fourth independent review (2026-10-20).** Its findings, and what the revision now does with each:

| Finding | Severity | Answer |
|---|---|---|
| The derivation is unsound on a private branch. The attacker writes the header and serves the proofs, so the root check proves nothing. Removals weren't authenticated (no `lock` in the leaf), spends could be withheld, and additions had no lower bound or unspent check | critical | the leaf is the whole output, and spends are checked down to their signatures; every spend is found through committed filters (superseded after the fifth review by the stake-change leaf); the root commits every unspent stake, so additions come only from creations on the branch. The one remaining limit, branches more than `stake_age − voter_period` past their fork, is stated (§4.4, §4.6) |
| Periods where voting isn't possible committed an empty root, so nothing checked the stakes until the first voting period | high | every root commits the stakes, `active = 0` where voting isn't possible (§2, §3); start from genesis or any checkpoint |
| Bootstrap lacked maturing stakes and cancellation data below `C` | high | the root commits every unspent stake, so bootstrap gets them all (§4.1) |
| A snapshot left with 1–2 stakes crawls a whole period | medium | ADR 0054: absence keeps at least `min_voting_stakes` |
| "Timed-out" meant two things after 2B | medium | pinned to the vote count (ADR 0054, §4.3) |
| `StakeDiff` could be made to cost unbounded work | medium | strict order, bans, page bound, retention (§5) |
| Stop-at-first let one large silent stake shield every other absentee | medium | ADR 0054: continue past it |
| Votes on a parent not in force weren't checked | low | §4.2 |
| `absent` ordering and disjointness | low | replaced by `rest`; order and disjointness checked (§5) |
| Index and leaf count, txid and wtxid | low | §5 |
| Draw cost | low | Fenwick tree noted (§4.3) |
| Inconsistencies (§2's 432 hours, a stale "Next", the genesis proof-of-work-only exception, wording) | low | fixed |

**Revision 4, fifth independent review (2026-10-20).** Its findings, and what the revision now does with each:

| Finding | Severity | Answer |
|---|---|---|
| A stake created and spent in the same window was never found, and honest peers were banned | high | spends of stakes created earlier in the window are accepted, in block and transaction order (§4.4) |
| Creations came only from peers. On the window straddling a fork, an attacker could leave honest creations out of both its diff and its root, so the stated limit was a period too generous and regtest failed it | high | **a stake-change leaf in every block** (§1): every block's spends and creations are committed and checked by full nodes. Shared blocks below a fork are then complete whoever serves them, filters are no longer needed for stakes, and the limit stands as stated (1,297 blocks past the fork, 11 on regtest) |
| Absence when `q − 2` is active but `q` isn't: two rules conflicted | medium | nothing is left out when `q` isn't active (§2, §3, §4.4; ADR 0054) |
| The spend checks listed only part of the rules | medium | every §3.2, §3.3 and §3.4 rule, reserved witnesses accepted; the SPV trust that remains is named (§4.4) |
| §8 still required an empty root before `voting_start_height`; old `voting_active()` callers could start voting early | medium | the test is corrected and a vector added; ADR 0054's build list names every caller |
| "Its tip must be ahead of the honest tip" was wrong | medium | ahead of the client's checked tip; eclipse is an assumption (§4.4, §4.5, §4.6) |
| A replayed creation | low | makes the branch invalid (§4.4) |
| `rest` count not committed | low | `rest_count` in the root (§3, §5) |
| Filters on attacker blocks; malformed filters; filter grinding | low | filters no longer used for stakes; a filter that doesn't decode marks its block invalid (§5) |
| Cancelled blocks in `StakeDiff` | low | served, and skipped by the client (§5) |
| Bootstrap fetched more than needed | low | period `c`'s drawn set only (§4.1) |
| Wording: epoch 0, "the first voting period", memory | low | fixed (§2, §4.1, §4.4) |

**Revision 4, sixth independent review (2026-10-20).** Its findings, and what the revision now does with each:

| Finding | Severity | Answer |
|---|---|---|
| A peer withholding one transaction could get the honest chain marked invalid | high | a missing proof leaves the branch pending; "invalid" only for a present proof that fails, or a complete set that doesn't match the leaves (§4.4 "Missing versus wrong"; §5; §8) |
| The leaf can't express stakes removed without a spend (finality's burns, a later soft fork), and a root mismatch then forked light clients off the honest chain | high | room reserved as **block extension type 1** (§1), not as a list in the leaf: the leaf is computed from the transactions, so filling a list in it later would be a hard fork, while the extension area is carried and old nodes accept it. A fully proven mismatch stays pending and is never followed, never invalid (§4.4). `finality.md` §8's filter sentence changes when adopted. The owner approved reserving room (format-freeze item, Open Decision #13); the form changed for this reason. (Released by ADR 0081: finality's burns were built from evidence instead.) |
| "Stake outpoint spent" needed the UTXO set, so the leaf check wasn't context-free | medium | `spent` = every input of a transaction with an Unbonding output; the leaf is computed, not carried (§1) |
| §4.6 overclaimed: the depth limit counts from the client's tip, the safety limit from the fork | medium | a second bound needs the user's action past `stake_age − voter_period` from the fork (§4.4, §4.5, §4.6) |
| Light-client bandwidth, worst cases and caps unstated | medium | a 27,000-entry cap checked before parsing, one multiproof for the two leaves, figures stated (§1, §5), and added to what must be measured (§8) |
| Leaf count unauthenticated; processing order from claimed indices | low | one leaf count bound per block; order from the leaf (§4.4, §5) |
| Wording ("the transactions it names"; "a few bytes") | low | fixed (§1, §4) |
| "When adopted" list incomplete | low | tags, §4.1's sentence, ADR 0034's `Votes`, and `finality.md` §8 added |
| §9 and §8 gaps | low | the fourth review's row is marked superseded; five tests added |

**Next:** the outside review, with ADR 0054, the options paper and `finality.md`. Then the outside review, with ADR 0054, the options paper and `finality.md`.
