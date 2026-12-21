# Keystead consensus: service nodes and vote delegation (P5-5)

> **Status: revision 3, approved by the owner** ("go ahead", 2026-10-23); built as P5-5 d2 to d5. Folded into `consensus.md` (§3.5, §4.1, §4.6, §4.7, §4.10, §7, §10.3), 2026-10-24, by reference for the record formats and state rules here. Builds `consensus.md` §10.3 and ADR 0017 decision 13; decisions in ADR 0075.
>
> **Owner decisions (2026-10-23):**
> - delegators are paid **per vote in the coinbase**, not by accrue-and-claim (replaces §10.3's accumulator and claim transactions);
> - a delegation and its revocation are signed by the **stake's vote key**;
> - the rules are **in force on regtest and testnet from the start**; mainnet's activation height is settled before launch (`// DECISION #13`);
> - **a node is degraded for an epoch when none of its votes was carried** in the epoch before (absence's rule), replacing ADR 0016's "6 of the last 10 seats, recovered after 3 in a row": the next block's miner chooses which votes to carry, and carrying a backup instead costs it nothing (ADR 0017 item 2), so a rival could otherwise degrade any node for free (review H2).
>
> **Why before the format freeze.** Today a vote is valid only under its stake's own `vote_key`. Accepting a service node's signature on a delegator's behalf widens that, which would be a hard fork after the freeze. So the rules ship with the testnet even where they are not yet switched on.
>
> **When adopted:**
> - §1 to §6 replace `consensus.md` §10.3 and its §10.6 item "Delegation records; service-node registration and claim transactions";
> - §4 changes `consensus.md` §4.6 (who signs a vote), §4.7 and §7 rules 5 and 6 (outputs per paid vote);
> - §5 changes `header-v4.md` §1 (the stake-change leaf, v2), §3 (the stake leaf and root, v2) and §4.4 (derivation), and `consensus.md` §4.10;
> - `consensus.md` §3.5 gains **transaction** extension types 2 and 3 (a namespace separate from block extension types), which nodes then relay;
> - the project's service-node summary (`docs/design/service-nodes.md`): "accrue-and-claim" becomes "paid per vote in the coinbase", and the degraded rule changes as above.
>
> **Revisions 2 and 3** answer the separate reviews of revisions 1 and 2 (§9).

## 1. Model

- **A delegated stake stays its own entry in the draw.** Nothing is pooled: the committee draw (§4.6) still picks individual stakes, weighted by their own amounts. A service node's weight is therefore its self-stake plus the stake delegated to it, with no new draw.
- **Delegation moves only who signs the stake's votes.** The stake's output is unchanged and stays in its owner's wallet. Its `vote_key` can never move coins (§3.4), and it is the key that delegates, so no record here can authorise a spend.
- **Each paid vote pays its own stake,** as today, with the node's commission split off it (§4). A block pays at most 5 votes, so at most 5 commission outputs: the case accrue-and-claim was meant to avoid (thousands of delegator outputs per block) cannot arise.
- **Changes take effect at an epoch boundary,** and reach votes through the next snapshot fixed after it (§3).
- **The snapshot leaf decides.** Who may sign a stake's vote, and what commission its paid votes carry, are read from the stake's leaf in the snapshot governing the voted block (§5), never from later state.

## 2. Records

Records are **transaction extensions** (§3.2 rule 1, ADR 0047) on non-coinbase version 3 transactions. A type 2 or 3 extension in a coinbase, or in any transaction below `delegation_height` (§6), makes it invalid.

```
Transaction extension type 2: NodeRecord
  NodeRecord  = action:u8 | node_key:33 | seq:u32 | expires:u32 | reward_lock:32
              | commission:u16 | services:u32 | address: list<u8> | sig:64
  action      = 0 register · 1 update · 2 retire

Transaction extension type 3: DelegationRecord
  DelegationRecord = entries: list<Entry>
  Entry            = stake:36 | target:33 | seq:u32 | expires:u32 | sig:64
                     target = a node key, or 33 zero bytes to revoke
```

**Against replay** (review H1), each signature commits to three things:
- the transaction's **first input** (`anchor`). An input is spent once, so a mined record can't be copied into another transaction;
- a **sequence number** `seq`, which must be exactly one more than the last one used for that stake (or node). So a signed record that was held back unmined can't be mined after a later one: its `seq` is spent;
- an **expiry** `expires`: valid only in a block at height `H` with `H <= expires <= H + epoch_length`. A signed record is usable for at most one epoch, which bounds a held record even where no `seq` is kept (a node that has left the registry).

If the transaction's block is cancelled or reorganised away, everything it did is undone, `seq` included, and it may be mined again before it expires. Records signed after it, with later `seq` values, wait until it is mined again; if its anchor has since been spent, it never can be, and the wallet signs again from the chain's current `seq` (wallet rule, not consensus).

```
node_msg  = Tagged("KSTD/sn-record/v1", magic:4 | anchor:36 | action:u8 | node_key:33 | seq:u32
                                          | expires:u32 | reward_lock:32 | commission:u16
                                          | services:u32 | address: list<u8>)
deleg_msg = Tagged("KSTD/delegate/v1",  magic:4 | anchor:36 | stake:36 | target:33 | seq:u32
                                          | expires:u32)
```

Signatures are compact low-S ECDSA, as votes are (§4.6).

### 2.1 Context-free rules
1. `action` is 0, 1 or 2; any other value is invalid (so a later action can only arrive with a new rule set, §7).
2. `node_key` and every non-zero `target` are valid compressed secp256k1 points.
3. `commission <= max_commission` (1,000: 10%, in basis points; ADR 0016).
4. `address` is at most 64 bytes. `services` and `address` are opaque to consensus.
5. A `DelegationRecord` has 1 to 7 entries, no stake twice. (An entry is 141 bytes, so 7 fit the extension limit of 1,024.)
6. For `retire`, `reward_lock`, `commission`, `services` and `address` are zero or empty.

### 2.2 Contextual rules
Records are checked and applied in block order (transaction position, then extension order, then entry order), each against the state left by everything before it, at block height `H`. Every record also needs its `seq` and `expires` to pass (above).

**NodeRecord**, signed by `node_key` over `node_msg`:
- **register:** `node_key` is not in the registry, and `seq` is 1, or one more than its tombstone's (§3). The node's **self-stake** (§3.1) at this point is at least `min_self_stake` of the current epoch. The node enters the registry at once, with these values and `new` set; it can receive delegations at once, but can be active only from the next boundary (§3.1).
- **update:** `node_key` is in the registry and not retiring. The record restates every field. A commission at or below the **current** one takes effect at the next epoch boundary; a higher one at the first boundary at least `max(7 × epoch_length, unbonding_delay)` blocks after the end of the current epoch (ADR 0057). An update replaces any pending update, including a pending increase. `reward_lock`, `services` and `address` take effect at the next boundary.
- **retire:** `node_key` is in the registry and not retiring. The node is marked retiring: it receives no new delegations, every snapshot fixed after this counts it as inactive (so its delegators vote under their own keys from the period after next), and at the next boundary it leaves the registry (§3).

**DelegationRecord**, each entry signed by the `vote_key` of the stake it names, over `deleg_msg`:
- `stake` is an unspent Stake output;
- a non-zero `target` is in the registry, not retiring, and is not the stake's own `vote_key`;
- **concentration cap** (ADR 0049; review M4; while no snapshot governs the block's period, its eligible total is 0, so the cap is 0 and nothing can be delegated: registration works from `delegation_height`, delegation from the first period with voters, about 2.3 epochs in on testnet): after the entry, the target's **claimed weight** is at most `cap = max(T × 5 / 100, T × 2 / max(1, A))` (floor each), where `T` is the **eligible** total (before absence) of the snapshot governing block `H`'s period, and `A` the number of nodes active in the current epoch. Claimed weight is the node's self-stake plus every unspent stake whose current or pending target is the node, at full amount;
- the entry sets the stake's pending target, replacing any earlier pending one; a zero `target` pends a revocation.

The cap binds **delegation records only.** A Stake output's `vote_key` can name anyone, today and after this change, so stakes created under a node's key count as its self-stake uncapped; and the cap is checked when a record is mined, not again when totals later move. It limits the wallet-guided path, not a determined holder of many coins.

## 3. State and the epoch boundary

**The registry**, per node: `node_key`, `seq`, `reward_lock`, `commission`, `services`, `address`, a pending update of `reward_lock`, `services` and `address` (for the next boundary), a pending commission and the boundary it applies from, `new`, `retiring`, `active`, `met_min` and `grace_until` (§3.1), `inactive_epochs`, this epoch's seat count and carried count (§3.2), `degraded`, `degraded_epochs`.

**Tombstones:** each node removed at the last boundary keeps its `node_key` and `seq` until the next boundary, so a register record signed before the removal (valid at most one epoch) can't be replayed to bring it back (review N5). They are cleared at the next boundary.

**The delegation map**, per unspent stake that has ever had a record: `seq`, current target (or none), pending target (or none). An entry is removed when its stake is spent (and restored if that block is undone); a pending target for a spent stake goes with it. The map is bounded by the unspent stakes, the registry by §3.1's removal rule.

At the first block `E0` of epoch `e` (height a multiple of `epoch_length`), at the snapshot point (after `E0`'s votes on its parent, including any cancellation of `E0 − 1`; before `E0`'s own transactions; §4.6), in this order:
1. **Judge the epoch just ended** (§3.2) for every node, and reset its seat and carried counts.
2. **Remove** retiring nodes, and clear the previous boundary's tombstones; record a tombstone for each node removed here or in step 7. Delegations to a removed node are cleared.
3. **Revert** every delegation to a node whose `degraded_epochs` reached 3, pending ones included (so step 5 can't hand them straight back), then set its `degraded_epochs` to 0. (The node stays; delegators may delegate to it again.)
4. **Apply pending updates** whose height has come.
5. **Apply pending delegations and revocations**, in outpoint order of the stake. A pending target no longer in the registry is dropped (the entry keeps its `seq`).
6. Clear `new` for every node, so a node registered in epoch `e − 1` can be active in `e` (review N4).
7. **Decide activity** for epoch `e` (§3.1), from the self-stake left by steps 2 to 5 (review N3), every node's taken before any is removed here, and update `inactive_epochs`. A node whose `inactive_epochs` reaches 3 is removed now, with a tombstone, and its delegations are cleared; any self-stake this frees for another node counts from the next boundary.
8. Then the snapshot is fixed as §4.6 says, with §5's leaf, which reads the state left by these steps.

At every other period start `E`, the snapshot is fixed from the state at `E`'s snapshot point, as today. Records in a block are pending until the next boundary, so a change mined in epoch `e` governs votes from the period starting at `E0 + voter_period` of epoch `e + 1` (the snapshot is fixed a period early). **A revocation therefore reaches votes about an epoch and a period after it is mined** (review L6); the wallet says so.

### 3.1 Self-stake and activity
- **Self-stake** at a point: the sum of the amounts of every unspent stake whose `vote_key` is the node's key and whose **current** target is none.
- **Active for epoch `e`**, decided at `E0` (§3 step 7): in the registry, not retiring, and its self-stake, counting only stakes eligible at `E0`, is at least `min_self_stake(e) = clamp(minted(E0) × 5 / 10,000, 100 KSTD, 10,000 KSTD)`, with `minted(E0)` the chain's minted total at `E0`'s snapshot point, so excluding `E0`'s own coinbase (ADR 0049; committed in the root, §5). A node active by this rule gets `met_min = min_self_stake(e)` and its `grace_until` cleared, so a later rise gets a grace of its own (review N2).
- **Grace when the minimum rises** (ADR 0057; review M2): a node active in `e − 1` whose eligible self-stake is still at least `met_min` but below `min_self_stake(e)` stays active, with `grace_until = e + 2` set if not already set; it stays active through `grace_until` while its self-stake stays at least `met_min`. Any other node below the minimum is inactive. Grace never covers a node whose self-stake fell.
- `inactive_epochs` counts consecutive inactive epochs (0 when active). A node, never-active ones included, leaves the registry when it reaches 3.
- A stake whose target is a node not active in the epoch whose snapshot is being fixed votes under its own `vote_key` (§5); its delegation stays recorded.
- `A`, the active-node count for the cap, is the number of nodes active in the current epoch.

### 3.2 Degraded nodes (owner, 2026-10-23)
- A **seat** of node `n` is a committee rank (0 to 4) of a block `M` in force whose stake's leaf names `n.node_key` as voter key (§5). It is **carried** if `M`'s child carries that stake's vote, at its rank. (Backups are other stakes; their votes are not the node's seat.)
- At the boundary, the epoch just ended is judged on its blocks `M` from `E0 − epoch_length` to `E0 − 1`, each with the votes its child carried (the child of `E0 − 1` is `E0`, whose votes are applied before the boundary steps). Cancellation doesn't change seats or carried votes.
- `n` is **degraded** for epoch `e` when it had at least `degrade_min_seats` (4) seats in the epoch just ended and **none** was carried; `degraded_epochs` then grows by 1. An epoch with at least one carried vote clears `degraded` and sets `degraded_epochs` to 0. An epoch with fewer than 4 seats and none carried **leaves both unchanged**, so a small node that goes offline (a few seats an epoch, fewer still once absence sits its stakes out) is still caught, over more epochs (review N1).
- As with absence (§4.6), one miner can make a node miss a seat, but only every miner together can make it miss all of them.
- A degraded node's leaves carry commission 0 (§5), so it earns nothing on its delegators' votes. It is never taken out of the draw: its stakes keep their seats, which is how it shows it is back. Absence (§4.6) applies to its stakes as to any.
- After 3 consecutive degraded epochs, its delegations revert (§3 step 4).
- Not caught: a node that votes only now and then. Its delegators are still paid only for votes carried, so they lose its missed seats; the wallet shows each node's carried share.

## 4. Votes and rewards

**Vote.** A vote is valid when signed by the **voter key** in its stake's leaf (§5) instead of the stake's `vote_key`; everything else in §4.6 is unchanged, including the signed message.

**Reward (changes §4.7, and §7 rules 5 and 6).** For each paid committee vote, in vote order, with `net` as §4.7 computes it and the stake's leaf giving `commission` and `node_reward_lock`:

```
c = floor(net × commission / 10,000)
outputs: net − c to the stake's reward_lock, then c to node_reward_lock if c > 0
```

§7 rule 5 becomes: outputs 2 onward are, for each of the first `k` votes in order, the stake's output and then, if its `c > 0`, the commission output; rule 6 applies to the outputs after those. The dev-fund and liquidity-pool amounts are unchanged (`fund_fee` per paid vote, outputs 0 and 1), so the commission is taken after the 0.5% / 0.5% (ADR 0016). `c ≤ net / 10`, so `net − c > 0` whenever `net > 0`. Supply accounting (§4.7) is unchanged: `paid = gross × votes paid`, as the commission is part of `net`. Nothing accrues outside the coinbase, so nothing unclaimed counts against the cap.

## 5. Commitments (changes `header-v4.md` §1, §3 and §4.4)

**Stake-change leaf v2.** `StakeChange = spent | created | records: list<txid>`, tagged `KSTD/stake-change/v2`. `records` lists, in block order, every transaction with a type 2 or 3 extension. It is a function of the block body alone, like the rest of the leaf, so a light client learns of every record, fetches those transactions, and applies them in this order.

**Stake leaf v2.**
```
leaf(s) = Tagged("KSTD/stake-leaf/v2", outpoint:36 | height:u32 | amount:u64 | lock:32
                                       | vote_key:33 | reward_lock:32
                                       | voter_key:33 | commission:u16 | node_reward_lock:32)
```
- If the stake's current target is a node **active** in the epoch the snapshot point is in: `voter_key` is the node's key, `node_reward_lock` its `reward_lock`, and `commission` its commission, or 0 if it is `degraded`.
- Otherwise: `voter_key = vote_key`, `commission = 0`, `node_reward_lock = 0^32`.
- Values are as left by the boundary steps when the point is an epoch's first block. (212 bytes, from 145.)

**Registry root.** The stake root's preimage gains `minted:u64 | registry:32 | registry_count:u32` (tag `KSTD/stake-root/v2`):
```
node_leaf = Tagged("KSTD/sn-node/v1", version:u8 (0) | node_key:33 | seq:u32 | reward_lock:32
              | commission:u16 | services:u32 | address: list<u8>
              | fields:u8 (0 none, 1 pending) [| reward_lock:32 | services:u32 | address: list<u8>]
              | rate:u8 (0 none, 1 pending) [| commission:u16 | from:u64]
              | new:u8 | retiring:u8 | active:u8 | met_min:u64
              | grace:u8 (0 none, 1 set) [| grace_until:u64]
              | inactive_epochs:u8 | seats:u32 | carried:u32 | degraded:u8 | degraded_epochs:u8)
nodes     = chunked("KSTD/sn-nodes/v1", hash(node_leaf) …)                           # node_key order
pending   = chunked("KSTD/sn-pending/v2", (stake:36 | seq:u32 | current:33 | flag:u8 | pending:33) …)
            # current: zero for none; flag 0 none (pending zero), 1 a node, 2 a revocation (pending zero)
                                                                     # every map entry, outpoint order
tombs     = chunked("KSTD/sn-tombs/v2", (node_key:33 | seq:u32) …)                   # node_key order
registry  = Tagged("KSTD/sn-registry/v2", nodes:32 | pending:32 | tombs:32
                                            | min_self_stake:u64 | active_count:u32)
```
`registry_count` is the number of nodes. The three lists are committed in runs of 1,024 items (`consensus.md` §4.10's `chunked`; ADR 0082, owner 2026-10-24), so a light client checks each `StakeSet` page as it arrives. (Before ADR 0082, `sn-registry/v1` held the node leaf hashes inline, and `pending` and `tombs` were flat `v1` lists.)
`min_self_stake` and `active_count` are the current epoch's (set at its first block, §3 step 7), so a client starting mid-epoch reads them here rather than from a boundary it never saw. `minted` is the chain's minted total at the snapshot point (before the block's own coinbase), so a light client starting from an assumed checkpoint can compute `min_self_stake` (review H3), and fetch and check the registry and map against the root as it does stakes (`header-v4.md` §4.1): `StakeSet` pages carry, after the stakes, the nodes, delegations and tombstones (each in key order), and the client rebuilds the whole root from them. (Since ADR 0082 the minted total and the epoch's figures come once, in the set's index, `header-v4.md` §5.) The release's assumed checkpoint also states the checkpoint block's own issuance, which the client adds at its next period (it can't compute it without the voters of the period before, which it never fetches). After that it tracks `minted` itself from each block's coinbase and votes, and the next root checks it. The Staking Reserve needs no commitment: it is the scheduled subsidy to date minus `minted` (`consensus.md` §6), which is how the client gets §4.7's `R` (review N7).

**Light clients (`header-v4.md` §4.4).** Each block's issuance is computed from its votes as a node computes it (§4.7, §7), with the reserve as above; a cancelled block's is never added. Derivation applies records as a full node does: each record's signature against the stake's `vote_key` (from its stake set) or the record's `node_key`; `seq` and `expires`; the cap against its own derived totals; and §3's boundary steps. Seats and carried votes come from the proven block tails it already fetches. A mismatch with the root is a mismatch as before.

## 6. Parameters

| Parameter | Mainnet | Testnet | Regtest |
|---|---|---|---|
| `delegation_height` | 20,160 (mainnet's `voting_start_height`, checklist 1.5) | 0 | 0 |
| `max_commission` | 1,000 bp (10%) | same | same |
| `min_self_stake` | ADR 0049 formula | same | same |
| `degrade_min_seats` | 4 | 4 | 4 |
| Degraded epochs before delegations revert | 3 | 3 | 3 |
| Grace when the minimum rises / inactive epochs before removal | 3 / 3 | same | same |
| Commission increase delay | `max(7 × epoch_length, unbonding_delay)` | same | same |
| Record expiry window | `epoch_length` | same | same |

## 7. Risks, limits and later changes

- **A leaked vote key now earns money** (review M5). Today it can only cast bad votes; with delegation its holder can register a node and delegate the victim's stake to it at 10% commission. The owner's remedy is a revocation (signed with the same key, so a race) or unstaking. The wallet alerts on any record naming the user's stakes and says unstaking is the sure way out.
- **The registry is consensus state committed by the root,** so changing what it holds after the freeze is a hard fork, as for the stake root (`header-v4.md` §1). New record actions are invalid now (§2.1). `node_leaf` starts with a version byte so a hard fork can change it cleanly.
- **Finality** (`finality.md`) added a finality key and deposit signature to the Stake output and to the stake leaf (v3), built (f1, f2). Service nodes never sign finality for their delegators: each stake signs with its own key (owner decision E1).
- **The cap is soft** (§2.2): self-stake under a node's key isn't capped.
- **A retiring node should keep voting** until the snapshot that drops it governs (about a period after its `retire` is mined); going offline sooner costs its delegators those seats and may mark them absent (review N9).

## 8. Tests and vectors required

- Records: every context-free and contextual rule, each with a failing case; a record in a coinbase; replay in another transaction; a held record mined after a later one (refused by `seq`); a record past `expires`, and one with `expires` too far ahead; a revoked delegation not restorable with its old signature; a cancelled block's records undone and re-mineable.
- Epoch boundary: the order of steps; pending changes apply exactly at the boundary and govern votes from the following period; a pending delegation to a node retiring or removed the same boundary is dropped; the commission increase delay to the block, and an update replacing a pending increase; grace only when the minimum rises, not when the node's self-stake falls, and again on a second rise later; activity counting delegations and revocations applied at the same boundary; a node registered in epoch `e − 1` active in `e`; a register record replayed after removal refused by the tombstone; a retiring node counted inactive from the next snapshot; removal after 3 inactive epochs, including a never-active node.
- Votes: a delegated stake's vote valid only under the node's key while the leaf says so, and only under its own key otherwise.
- Rewards: property tests that every path (PoW, fees, solo, delegated with commission 0 to 10%, degraded) pays exactly 0.5% / 0.5%, the commission is `floor(net × c / 10,000)`, the coinbase's output order, and supply equals the schedule.
- Degraded: an epoch with 4 seats and none carried degrades; one carried vote doesn't; a small offline node with fewer than 4 seats an epoch still reaches 3 degraded epochs; a miner swapping a node's committee vote for a backup on some seats doesn't degrade it; 3 degraded epochs revert delegations; the node's stakes keep their seats.
- Cap: refusal exactly above `cap`, both branches of the `max`; a pending delegation counted.
- Undo: a full node's reorg and a cancellation across an epoch boundary restore the registry, map, seat counts and `seq` exactly.
- Commitments: vectors for the v2 leaves and registry root from a separate implementation; a light client derives the same roots as a full node across registrations, delegations, revocations, retirements, degradation and a reorg, from genesis and from a non-genesis checkpoint.
- Multi-node regtest: a service node votes for a delegator who is offline; the delegator revokes and votes for itself from the period after the next boundary.

## 9. Review history

**Revision 1 → 2** (separate review, 2026-10-23: 3 high, 7 medium, 9 low). High: held records replayed out of order (H1: `seq` and `expires`); a miner degrading a node for free (H2: owner chose the "none carried in an epoch" rule); light clients unable to compute `min_self_stake` from a checkpoint (H3: `minted` in the root). Medium: pending delegations to removed nodes (M1: dropped, step order fixed); grace and removal to ADR 0057's wording, never-active nodes removed (M2); which state the leaf reads (M3: §1, §5); the cap's base and its limits (M4); a leaked vote key (M5: §7); later registry changes and finality's leaf (M6: §7); degraded judged at one instant (M7: now judged over the whole epoch). Low: registration effect (L1), coinbase records (L2), update semantics (L3), spent stakes in the map (L4), output order and degraded timing (L5), revocation lag (L6), current vs pending at registration (L7), transaction vs block extension types (L8), light-client order (L9).

**Revision 2 → 3** (second review: no high; 3 medium, 6 low). N1 a small offline node never reached 3 degraded epochs (an epoch under 4 seats now leaves the counter unchanged); N2 grace worked once per node (`grace_until` cleared when the minimum is met); N3 activity decided before the boundary's delegations applied (now step 7); N4 a new node waited two boundaries (`new` cleared before activity); N5 a held register replayed after removal (tombstones for one epoch); N6 records behind a cancelled one (wallet note); N7 the reserve from `minted`; N8 7 entries fit; N9 a retiring node counts as inactive from the next snapshot.
