# Keystead finality (KSTD-FFG) — DRAFT for review

Status: **revision 8 (owner, 2026-10-23: revision 7 approved and built, with the precisions found while building it written in, §12e; ADRs 0077 and 0078; ADR 0080 for §8's relays and partition bound and testnet's `churn_min`), being built for the public testnet** (owner, 2026-10-23: "testnet should have finality so we can make sure the system works before mainnet goes live"; "build now, review before mainnet"). Three independent internal reviews; owner decisions B1, D1–D3, N4(b), E1, E2 and F1–F3 applied; the third review's agreed fixes written in (§12b), and the reviews of revisions 5 and 6 answered (§12c, §12d). **The outside proof-of-stake expert review comes after launch, under post-launch trigger 1** (owner, 2026-10-24, ADR 0085, replacing "review before mainnet"); if it changes the format before mainnet, the testnet resets once, and after mainnet a format change is a hard fork. Adopted into `consensus.md` by reference (§4.8; its encodings in §2, §3 and §4), 2026-10-24. Decision record: ADR 0018 (and its 2026-10-23 addendum). It replaces the one-round draft once in `consensus.md` §4.8, which reviews found unsafe.

**Amended 2026-11-05 (owner, ADR 0109, burn rule (ii)): burns wait for finality.** Evidence burns only votes finality could have counted: none while finality has never switched on, and none for votes targeting an epoch before `first_on − 1` (§8). The state records `first_on`, the epoch finality first switched on (§2, §14). A chain on which it never has encodes exactly as before, so no genesis block changes. Not merged until the owner has reviewed it.

**Purpose.** On top of proof of work and per-block stake votes (`consensus.md` §4.6), make blocks **final**: no chain that honest nodes accept reverts them unless validators holding at least a third of the finality weight provably break §8. Those validators then lose their stake (owner decision D1).

**Terms (revision 6, review M3).** In this document an **epoch** is a finality epoch of `L = checkpoint_interval` blocks (`ffg_epoch` in code). `consensus.md`'s 1,440-block epoch is called a **staking epoch** here, and its 144-block voter period keeps its name.

**Basis.** This is Casper FFG as used in Ethereum's Gasper. The structures follow the Ethereum consensus specification (phase0 and Altair) wherever possible. Keystead-specific choices are marked **[KSTD]**, with the reason.

## 1. Cryptography (owner decision B1)

**Scheme.** BLS over BLS12-381, as in the IETF `draft-irtf-cfrg-bls-signature`:
- the **proof-of-possession** scheme, ciphersuite `BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_`;
- public keys in G1 (48 bytes) and signatures in G2 (96 bytes), as in Ethereum.

**Library: `blst`.** No pairing, hash-to-curve or subgroup code of our own.

**Checks:**
- Every public key passes **KeyValidate** (on the curve, in the subgroup, not the identity) when registered (§2).
- Every signature is checked for subgroup membership, and a signature that is the identity point is refused (stricter than the draft's `CoreVerify`, which allows it; a second implementation must refuse it too).
- Aggregates are verified with `FastAggregateVerify` over a single message.

**Domains.** Every signed message is
`signing_root(kind, data) = Tagged("KSTD/ffg/" + kind, magic:4 | genesis_hash:32 | fork_version:u32 | data)`, integers little-endian as everywhere in the formats.
Including the genesis hash and the fork version stops replay across networks and hard forks.

**Keys (wallet).** EIP-2333 derivation from the BIP-39 seed, at the EIP-2334 signing path `m/12381/<coin>/<account>/0/0`:
- **one finality key per wallet account**, not one per stake;
- separate from every secp256k1 key.

## 2. Validators **[KSTD]**

A **validator** is a registered finality key. Its weight is the sum of the amounts of its active stakes. Validators, not stakes, make up the finality set, which keeps the set and its bitfields as small as the number of signing accounts.

**Stake output format (format change, before the freeze):**

```
Stake = 0x01 | vote_key:33 | reward_lock:32 | ffg_key:48 | deposit_sig:96
```

**Deposit signature.** `deposit_sig` signs
`signing_root("deposit", ffg_key | lock | reward_lock | amount:u64)`
under `ffg_key`. A transaction creating a Stake output is invalid unless `ffg_key` passes KeyValidate and `deposit_sig` verifies. As in Ethereum's deposit signature, this both:
- proves possession of the key; and
- binds the key to this stake's owner, so nobody can attach someone else's key to their own coins.

A key that has been burned (§8) can never be registered again.

**Registry.** Consensus state keeps an ordered list of validators. Each entry holds:
- the key;
- its stakes;
- its activation, exit and withdrawable epochs;
- its inactivity score;
- whether it has been burned.

A validator's **index** is its position in the list. It is assigned when it is first activated and never changes.

**Fixed history.** Validator changes are driven only by **fixed history**. It is defined in one of two modes.
- **Finality mode:** once some checkpoint other than genesis is final on the chain, fixed history is the blocks strictly below the latest final checkpoint's height, whose bodies are fixed (§10). Every branch containing that final checkpoint computes the same registry.
- **Bootstrap mode:** before any non-genesis checkpoint is final, and whenever finality is switched off (below), fixed history is the blocks at heights `<= h − bootstrap_depth`, where `h` is the height of the block being processed.
  - Without this, nobody could ever activate at launch, and finality could never start (review N1).
  - In bootstrap mode the registry is not shared between branches the way it is in finality mode. That is acceptable, because nothing is final while it applies.
- **The registry frontier (revision 7, reviews N1, Q1).** Each branch keeps `frontier`, a high-water mark of the fixed-history boundary its registry has been processed to: at each epoch boundary, `frontier = max(frontier, b)`, where `b` is the highest height in fixed history there (`h − bootstrap_depth` in bootstrap mode, the latest final checkpoint's height − 1 in finality mode, whichever the exits or activations used). It never moves down, even when finality switches back on and fixed history falls back. Each epoch's start records it (`epoch_frontier`), and **every justified checkpoint carries the `epoch_frontier` of its epoch**, set when §5 step 2 justifies it, so fork choice can read it however old the checkpoint is.

**Activation:**
- A stake is queued for activation once its creating transaction is in fixed history and the stake is eligible (`stake_age`, measured at the first block of the epoch being processed: at the transition at the first block of `E`, at height `(E − 1)·L`; rev 8).
- The queue is ordered by the height of the creating block, then by outpoint.
- **Before finality has first switched on**, every queued stake is activated at the next epoch boundary, with no churn limit, as Ethereum activates its genesis set (revision 6, review H1), and the activation credit doesn't accrue meanwhile (rev 8). From then on the activation budget below applies.
- The stake's weight counts from `activation_epoch = E + activation_delay`, where `E` is the epoch whose first block runs the transition that dequeues it.

**Exit:**
- The spend of a stake into Unbonding (§3.4) is queued for exit once it is in fixed history. The queue is ordered by the height of the spending block, then by outpoint (rev 8).
- **A transaction that spends Stake outputs may spend only stakes registered to one finality key** (a new rule for `consensus.md` §3.4). This makes every Unbonding output attributable to one validator.
- The weight stops counting at `exit_epoch`.
- The stake's Unbonding outputs become **withdrawable** at `withdrawable_epoch = exit_epoch + withdrawal_delay`, in every mode. A stake whose `activation_epoch` was never set (it never left the activation queue) becomes withdrawable once its spend is in the exits' fixed history (the exit boundary, bootstrap history during a stall): at the transition of `E` that first finds it there, `exit_epoch = withdrawable_epoch = E`, with no churn (rev 8). A stake dequeued but spent before its `activation_epoch` goes through the exit queue like any other. A spend takes a stake out of the activation queue (it is never queued for activation again). A transaction spending several stakes of one key gives all its Unbonding outputs the **largest** of their stakes' withdrawable epochs (review M4).

**Churn: two budgets, with carry-over (revision 6, review H2).** `churn(e) = max(churn_min, total active amount × churn_bp / 10,000)`, for each of two queues kept apart, as in Ethereum: **activations** and **exits**.
- Each queue has a `credit`. At each epoch boundary: `credit += churn(e)` (less any share the guard below gives the queue's moves); then, while the queue's head has `amount <= credit`, that stake is processed and `credit -= amount`. Credit is kept across epochs while the queue isn't empty, so a stake larger than one epoch's budget waits until enough has built up (Electra's carry-over). Once the queue is empty, what's left of its credit passes to the moves' credit below and the queue's credit is 0, so an idle queue can't bank a burst.
- **The moves' credits (ADR 0078, replacing ADR 0076's rule).** Returns from dormancy have a `return_credit`, and validators going dormant a `dormancy_credit`, which only those moves spend. They are fed by what the queue leaves once it is empty, and by the guard: once a validator not burned has waited `move_wait_epochs` (4) epochs to go dormant (or to return), the move's credit gets, before the queue's, the smaller of half the epoch's churn (rounded down) and what the validators due for it (not burned) still need beyond the credit they have, until none has waited that long. A move's credit is capped at `churn(e)` only when no move waits on it, so a validator larger than that still builds up enough. So a queue's carry-over and a move's never mix: a burst of exits or activations is never paid for by credit saved for a waiting move, and a steady queue can't hold a move back for good.
- So neither queue can starve the other: a flood of new stake never blocks exits.
- `churn_min` is kept small relative to `min_ffg_weight`, so a small set cannot turn over within a few epochs (review N3).
- Churn counts amounts, not effective weights.
- A stake's `exit_epoch` is the epoch after the one in which its exit leaves the queue: `E + 1`, for an exit leaving at the transition of `E`.

**Change to `consensus.md` §3.4 rule 4 (owner decision D2).** An Unbonding coin is spendable only when both:
- the old height rule holds; and
- its stake's `withdrawable_epoch` has been reached on the spending chain.

If the validator is burned first, the coin is destroyed instead (§8).

**Activation threshold, with hysteresis.**
- **On:** finality is **on** for epoch `e` once the active set (dormant validators included) has had at least `min_ffg_validators` validators and at least `min_ffg_weight` of **amount** (not effective weight, so the inactivity leak cannot switch it off) at the start of each of the last `ffg_hysteresis` epochs.
- **Off:** it switches **off** only after the set has been below either bar at the start of `ffg_hysteresis` consecutive epochs.
- **While off:**
  - nothing is justified; `justification_bits` shift in zeros;
  - inactivity scores are not updated;
  - the registry runs in bootstrap mode;
  - attestations are still valid and counted for the per-validator flags (they are never required).
- **When it switches back on,** the sources are the existing `current_justified` and `previous_justified` values (the last ones, possibly genesis).
- **The first switch-on is recorded (ADR 0109).** The epoch `E` at whose start finality first switches on is kept as `first_on` (§14), and never changes after. "Before finality has first switched on" in this document means `first_on` unset. §8's burns read it.
- **No votes means no finality, never "everything final".**

**Queues across modes (rev 5, §12b.4).** Each stake is queued for activation at most once and for exit at most once: the queues are sets keyed by outpoint, so when the fixed-history frontier moves back at a mode switch nothing is queued again or dropped. The exit budget applies in every mode. A large staker sitting on the activation bars can switch finality off and on (`ffg_hysteresis` damps it); this is an accepted denial of service.

**Dormant validators (owner decision F1; revisions 6 and 7, reviews H6, N4).** Weight only, never coins:
- A validator whose vote was not counted in `ffg_dormant_epochs` consecutive epochs is **due to go dormant**. Its `dormant_count` counts those epochs (saturating at 255) and is counted whether finality is on or off.
- A dormant validator whose vote is counted in an epoch is **due to return**. A counted vote also clears "due to go dormant" for one still waiting for credit, and resets its `dormant_count`.
- Before finality has first switched on, returns are unlimited, as activations are (§2).
- Both moves wait for churn (§2 step order below). A dormant validator is out of the committee totals: its weight counts neither in the total nor in the attesting weight (§5). It keeps its committee slot, so it can vote and return.
- The on/off bars count dormant validators by amount, as active ones: so censoring attestations to make validators dormant cannot switch finality off.
- With E1, stake delegated for its block votes is often offline for finality by design; without dormancy finality would stall, recover through the leak, and stall again. Dormancy spends only `dormancy_credit`, and returns only `return_credit` (ADR 0078; a burned validator never goes dormant or returns: it is leaving). So dormancy and returns never take churn from exits or activations, except the guard's half once one has waited `move_wait_epochs`, and a steady flow of exits or new stake can't hold them back for good. Removing a large offline share still takes time; the testnet measures it.

**Order at an epoch boundary (§5 step 4; revision 7).** On the state after §5 steps 1–3:
1. inactivity scores (§6);
2. the activation side: the epoch's churn into the activation credit, less the guard's half to `return_credit` if a return has waited `move_wait_epochs`; activations; if the activation queue is now empty, the activation credit passes to `return_credit`; returns from `return_credit`; `return_credit` capped at the churn if no return is still waiting;
3. the exit side, the same with exits, `dormancy_credit` and validators going dormant;
4. each walk is in queue order (activations and exits, §2), or for returns and dormancy longest waiting first (`wait` descending, then index; ADR 0078), and **stops** at the first that doesn't fit (it waits, ahead of later ones);
5. last, each validator still due to go dormant or return (and not burned) has `wait` raised by one (saturating at 255); every other validator's `wait` is 0.
Before finality has first switched on, activations and returns are unlimited and no activation or return credit accrues (§2).
A large exit at the head of the queue delays later ones; that is accepted, as in Ethereum.

**Exits during a stall (rev 5, §12b.5).** While finality is on but has not advanced for more than `min_epochs_to_inactivity_penalty` epochs (the leak has started), exits are taken from bootstrap-mode fixed history (`bootstrap_depth` below the block), not from final history. So a stall can delay an Unbonding coin by at most about `bootstrap_depth` blocks plus the churn queue and `withdrawal_delay`, instead of locking it until finality resumes. Activations still wait for final history.

## 3. Epochs, checkpoints and committees

**Epochs.** An epoch is `L = checkpoint_interval` blocks (20 on mainnet). The checkpoint of epoch `e` on a chain is `(e, id of the block at height e·L)`.
- Genesis is justified and final. Its checkpoint's hash is **zero**, as phase0's genesis checkpoints are: the genesis header commits to the stake root, which commits to the finality state, so that state can't contain the genesis hash (rev 8).
- Epochs follow height, not time. During vote timeouts, an epoch can last up to about 20 hours.

**Committees (Ethereum style, owner decision D3).** Each active validator votes **once per epoch**, at an assigned slot:
1. The active validators of epoch `e` are shuffled with Ethereum's swap-or-not shuffle (phase0 `compute_shuffled_index`, 90 rounds). The seed is `Tagged("KSTD/ffg/seed", draw seed of the checkpoint block of e - 1 | e:u64)`, so it is fixed an epoch ahead. The draw seed (ADR 0114, `consensus.md` §4.6) is derived from that block's proof-of-work output, so re-rolling the shuffle costs a block's work; for a format-4 block it is its commitment, today's hash.
2. The shuffled list of `n` validators is split into `c = L - vote_delay` committees with Ethereum's formula: committee `j` is positions `n·j / c` to `n·(j + 1) / c - 1` (rounded down). With fewer validators than committees, some committees are empty and their slots have no votes.
3. Committee `j` votes at height `e·L + vote_delay + j`, so the target is always buried by at least `vote_delay` blocks, and honest votes are spread across the epoch rather than coming all at one moment.
4. **Committees never change once seeded** (rev 8). The active set of epoch `e` is fixed by the state after §4 steps 1 and 2 of the checkpoint block of `e − 1`, the block its seed names (a cancellation in that block, then its transition). A burned validator keeps its seat until its `exit_epoch` (at most `E + 2`, §8), as a slashed validator stays seated in phase0, so a burn never moves anyone else's slot; it drops out of §5's weights at once.

**Attestations (a vote and its aggregate):**

```
VoteData    = slot_height:u64 | source_epoch:u64 | source_hash:32 | target_epoch:u64 | target_hash:32
Attestation = committee:u32 | data: VoteData | bits: list<u8> | sig:96
```

- `bits` has one bit per member of that committee, in shuffled order. It must have the exact bit length, at least one bit set, and zero padding.
- `sig` aggregates the signatures of the set members over `signing_root("vote", VoteData)`.

**Block format change.** `Block = Header | txs | votes | attestations: list<Attestation> | evidence: list<Evidence>`.
- At most `max_attestations_per_block` attestations and `max_evidence_per_block` pieces of evidence per block.
- They are committed by extra merkle leaves (`"KSTD/ffg-attestations/v1"`, `"KSTD/ffg-evidence/v1"`), **present in every block, even when the list is empty**, **before the votes leaf**, which stays last (`consensus.md` §4.1, ADR 0053): the leaves are the transactions, the stake-change leaf, the extension leaf (if any), the attestations leaf, the evidence leaf, then the votes leaf (revision 6, review M1). Always present (owner, 2026-10-23, after the f2 build review): a light client checks the preimages of the stake-change and votes leaves, so with both finality leaves always present each tail leaf's place names its kind, and a server can't pass the attestations or evidence leaf off as the extension leaf to hide it. Block extension types 1 and 2 are released (ADR 0081): finality's data has its own leaves.
- **Identical attestations may not repeat in a block**; overlapping bits are allowed and counted once.
- **Attestations, evidence and all finality state are independent of whether a block's body is cancelled** (§4.6). They stand either way.

## 4. Attestation validity (Ethereum phase0 `process_attestation`, adapted)

**Processing order for a block `X` (revision 6, review H4).** In this order:
1. `X`'s votes on its parent (`consensus.md` §4.6), including any cancellation of the parent's body.
2. If `X` is the first block of an epoch, the epoch transition (§5) on the state so far.
3. The **snapshot point** for both the stake root and the finality state (`header-v4.md` §2, §14): what is committed is the state here.
4. `X`'s attestations, against the **post-transition** state.
5. `X`'s transactions (including its coinbase, whose rewards read this state, §7).
6. `X`'s evidence (§8): burns come after the transactions, so they cover outputs `X` itself created.

Attestations in a block are in ascending `(target_epoch, committee, data)` order, with `data` compared field by field in its encoded order (`slot_height`, `source_epoch`, `source_hash`, `target_epoch`, `target_hash`): integers as numbers, hashes as bytes. Identical attestations may not repeat in one block. There are at most `max_attestations_per_block`.

In block `X` at height `h`, epoch `E = h / L`, an attestation is valid when:
1. `data.target_epoch ∈ {E - 1, E}`, and `data.slot_height` is the slot of `committee` in that epoch.
2. `data.slot_height + 1 <= h <= data.slot_height + L`. That is the inclusion window.
3. `data.target_hash` is `X`'s ancestor at height `target_epoch·L`.
4. **Source matched by target epoch** (post-transition state, step 2 above). If `target_epoch == E`, then `(source_epoch, source_hash) == current_justified`. If `target_epoch == E - 1`, it must equal `previous_justified`.
   - **Honest voters** use as source the **realised** `current_justified` of their head chain's state when they vote. This is the value rule 4 checks for the current epoch, and after the transition it is `previous_justified` for the previous epoch.
5. The aggregate signature verifies against the committee members whose bits are set.

Bits for members whose matching vote is already counted are allowed. They are counted once. An invalid attestation makes the block invalid.

## 5. Justification and finalisation (Ethereum phase0, exactly)

**State per chain.** Each chain carries:
- `previous_justified` and `current_justified` checkpoints;
- `justification_bits`, 4 bits;
- `finalized`;
- per validator, whether a matching target vote was counted for the previous epoch and for the current epoch.

**At the first block of each epoch `E`** (processing epoch `E - 1`), when `E >= 2`: the whole transition is skipped while `E < 2`, as phase0's is, which is safe because `bootstrap_depth >= 2L` means nothing can register before it runs (rev 8). Step 1 always runs. Steps 2 and 3 run only when `E >= 3` (phase0 skips them while the ending epoch, `E − 1`, is at most 1, so the genesis checkpoint is never re-justified under a real hash) and finality was on for `E − 1`, the epoch whose votes they count (rev 8); otherwise the bits shift in zeros.

1. Set `previous_justified = current_justified`, and shift `justification_bits` left by one.
2. If the weight of validators with a matching target vote for `E - 2` is at least `2/3` of the total weight for `E - 2`, then `current_justified = checkpoint of E - 2` and bit 1 is set. Likewise for `E - 1`, which sets bit 0. Comparisons are done as `3 × attesting >= 2 × total`, in `u128`.
3. Finalisation rules, applied in order, with `old_prev` and `old_cur` the values from before step 1:
   - bits 1, 2, 3 set and `old_prev` is epoch `E - 4`: `finalized = old_prev`;
   - bits 1, 2 set and `old_prev` is epoch `E - 3`: `finalized = old_prev`;
   - bits 0, 1, 2 set and `old_cur` is epoch `E - 3`: `finalized = old_cur`;
   - bits 0, 1 set and `old_cur` is epoch `E - 2`: `finalized = old_cur`.
4. Apply the epoch boundary's order in §2 (inactivity, activations and returns, exits and dormancy, credits), with `finalized` as step 3 left it.

**Weights.** All weights are **effective weights** (§6) of the validators active, not dormant and not burned (rev 8: a burned validator leaves both the attesting weight and the total at once, though it still counts by amount for churn and the on/off bars until its `exit_epoch`, §8; where phase0 keeps a slashed validator in the total until it exits; accountable safety still holds, since conflicting finalisations still need a third of a shared registry to equivocate), as of the transition (the current scores and dormancy, as phase0 uses current balances): `attesting` is the weight of those with a counted vote for the epoch concerned, and `total` the weight of all of them active in that epoch (revision 7, review N3).

## 6. Inactivity (Ethereum Altair inactivity scores, applied to weight) **[KSTD]**

Coins are only burned for equivocation (§8). Inactivity changes **finality weight**, never coins.

**Scores.** Each validator active in `E − 2` has an `inactivity_score`. At the boundary of `E`, reading epoch `E − 2`, the last whose votes are complete (Altair's "previous epoch"; rev 8; the same epoch drives dormancy counting, §2):
- if it had a timely matching target vote for `E − 2`: `score -= min(1, score)`;
- if not: `score += inactivity_score_bias` (4);
- when finality is not delayed (`(E − 2) − finalized epoch <= min_epochs_to_inactivity_penalty`, which is 4): `score -= min(inactivity_score_recovery_rate, score)`, with a recovery rate of 16. The leak (and §2's exits during a stall) starts when it is greater.

**Effective weight.** `amount × leak_base / (leak_base + score)`, computed in `u128` and rounded down.
- It falls steadily the longer a validator misses votes during a stall.
- It recovers gradually, not in one jump.
- It never sticks at a floor.

**Branch-specific, as in Ethereum.** The scores depend on which votes each branch counted, so a very long partition can let both sides finalise without anyone equivocating. The parameters must make that weeks. Nodes then need operator action (§9).

## 7. Incentive **[KSTD]**

**The rule (revision 6, review H5; built 2026-10-24, in `consensus.md` §4.7 and §7).** In block `N+1` carrying votes on `N`, a carried committee vote is **unpaid** when all of these hold, read from the state at `N+1`'s snapshot point (§4 step 3):
- finality is on;
- the vote's stake is **under the rule**: its leaf in the governing snapshot has `voter_key == vote_key` (it isn't voting through an active node; an inactive or retiring node's delegators are under the rule). Built as this test: a *degraded* node is still active, signs its delegators' votes and earns no commission (`delegation.md`), so its delegators are **not** under the rule, though this line once said they were (owner, 2026-10-25, ADR 0087: kept as built);
- its stake's validator was active and not dormant throughout epoch `E − 2`, with `E` the current epoch: `activation_epoch + 2 <= E`, `E − 2 < exit_epoch`, and the "dormant in `E − 2`" flag clear (revision 7, review Q3; stakes still queued, newer, or returning are paid as usual);
- that validator's vote was not counted for epoch `E − 2`, whose inclusion window has closed (revision 7, review N5: the previous epoch's window may still be open, so honest late committees would be unpaid). "Counted" is the only test: an attestation is valid only inside its window.

An unpaid vote still counts toward the three votes a block needs and toward `v` in `pow_issued` (`consensus.md` §7); it gets no output, no `fund_fee`, and its `gross` is not issued (it stays in the reserve), exactly as a vote not carried. Finality votes have no reward of their own, so this ties them to the existing one. Vectors cover each case.

**Delegated stakes (owner decision E1).** A stake whose block votes an active service node signs (`delegation.md`) still signs finality with its own key, from its owner's wallet. Its block-vote reward is **not** tied to its finality votes: it isn't under the rule. Otherwise delegation would pay nothing to exactly the owners it is for, those whose wallets are often offline. Their finality weight still leaks, and goes dormant, while they are offline (F1); that costs weight, never coins.

**Accepted cost:** miners earn nothing for including attestations, so a miner, or a hashrate majority, can deny chosen stakers this reward by leaving out their attestations for a whole inclusion window. The harm is lost rewards, not weight: while finality advances, inactivity scores recover. Alternative for the reviewers: scale the miner's subsidy by attestations included, as for block votes.

## 8. Equivocation and burning (owner decision D1)

**Equivocation.** Two `VoteData` values `d1 != d2` signed by the same validator are equivocation if:
- **double vote:** `d1.target_epoch == d2.target_epoch`; or
- **surround vote:** `d1.source_epoch < d2.source_epoch` and `d2.target_epoch < d1.target_epoch`.

In evidence, `d1` is the first `IndexedVote`: for a surround vote, the surrounding vote comes first.

**Evidence:**

```
IndexedVote = keys: list<48 bytes> | data: VoteData | sig:96    (1 to max_evidence_signers keys, ascending)
Evidence    = IndexedVote | IndexedVote | pops: list<(key:48 | pop:96)>
```

**Proof of possession (revision 6, review C1).** An aggregate over keys is sound only if every key has proven possession of its secret; otherwise a "rogue key" built from a victim's key forges a vote the victim never cast. So every key in an `IndexedVote` must be **possession-proven** on the including chain: in its `proven_keys` set (every key with `uses > 0`, §14: a Stake output with it, whose `deposit_sig` proves possession, has taken effect; it leaves when the last such body is cancelled or disconnected; rev 8), or carried with an inline proof:

Each `pop` is the IETF `PopProve` signature of its key (its own domain separation tag). `pops` keys are ascending with no duplicates, each appears in one of the votes' keys and is not already in `proven_keys`, at most `2 × max_evidence_signers` of them; every key passes KeyValidate before any signature is checked. A key neither proven nor in `pops` makes the evidence invalid. Inline proofs keep evidence usable on a branch where the key never staked.

**By key, not index (rev 5, §12b.1).** Evidence names validators by their public keys, and each `sig` is the aggregate over those keys. Checking it needs no registry, so evidence from one branch verifies on any other, which is exactly when indices would differ. Relays keep the single-signer votes they pass on, so evidence is usually two votes by one key each; aggregates with more signers are allowed up to `max_evidence_signers`. A relayed vote names its signer's key (ADR 0080, node policy), so a node keeps a vote for another branch's checkpoint too, once that key holds coins evidence could burn on its own chain (so it is possession-proven), and relays the evidence it finds. Past about 1,150 validators (64 signers in each of 18 committees an epoch) no block aggregate can be evidence, and relayed single votes are what catch equivocation (ADR 0080).

**Checking evidence.**
- The keys are checked directly (KeyValidate, possession, then the aggregate signature, under the `fork_version` in force at the height of each vote's `target_epoch` checkpoint). What a key's burn removes is looked up in the **including chain's** state.
- A validator whose stakes are partly exited is burned in full: every stake that is active or pending, and every Unbonding output that is not yet withdrawable.
- Evidence carried in a block whose body is later cancelled still stands, like attestations. If the block carrying the evidence is reorganised away, the burn is undone along with it.
- **Cancellation and burns (revisions 6 and 7, reviews H4, N2).** When block `N+1` cancels `N`'s body (`consensus.md` §4.6), in this order:
  1. `N`'s body is undone: its outputs disappear and the coins it spent return. Burns by `N`'s evidence of outputs `N` itself created are undone with them: their amounts come off `burned` and their burn entries go (the outputs never existed). `N`'s evidence still stands: its keys stay banned, and its burns of earlier outputs stand.
  2. Any restored Stake output carrying a banned key is burned at once, in `N+1`, at this step (before the snapshot point), and counted in `burned`. `N+1` carries no evidence for it: wallets and light clients treat a banned key as having no stakes left (§12, §14). (Restored Unbonding outputs are never burned: a body could spend only withdrawable ones (D2), and burns never cover withdrawable coins; rev 8.)
  Vectors cover a spend and its Unbonding burned in one block then cancelled, and a stake created and burned in one block then cancelled.
- **A burned stake still in a block-vote snapshot** stays in the draw (so the ranking doesn't move), but its votes are invalid from the block after the burn.
- **Filters stay a function of the block (rev 5, §12b.7).** Burned outpoints are not filter items, so `filter_root` stays a context-free check (`consensus.md` §4.2 unchanged). Wallets learn of a burn from the block's evidence leaf, which names the keys: a wallet knows its own.

- Keys are ascending with no duplicates; at least one key is in both.
- Each `sig` is the aggregate over its `keys`.

Evidence is valid in a block when:
- **finality has switched on on the including chain at some point (`first_on` set, §2), and both votes target `first_on − 1` or later** (ADR 0109). Before that, nothing is final for a burn to protect, and a signing bug must not cost anyone their stake. Why `first_on − 1`: §5 runs at the first block of `E + 1` with finality on for `E` and counts the votes for `E − 1` and `E`, so votes for `first_on − 1`, cast while finality was still off, are the earliest it can ever count. Earlier votes are never counted towards any justification, so they can't be part of the supermajority links that accountable safety burns for (below). For a surround vote, the earlier target is the surrounded vote's. Once `first_on` is set, evidence burns in every later off period too (owner, 2026-11-05);
- both votes verify and form an equivocation;
- some common key has something left to burn on the including chain, after the block's earlier evidence (rev 8: so a second piece naming only keys already burned, in the same block or before, is invalid).

Checking order (rev 8; ADR 0109's rule first, before any signature): `first_on` and the votes' target epochs; every named key passes KeyValidate; every named key is in `proven_keys` (read after the block's transactions, §4) or has an inline proof, and no inline proof is for a key already in `proven_keys`; the inline proofs verify; then both aggregate signatures.

**Effect.** Every common key that is not yet burned is **burned**. What it covers (rev 5, §12b.6):
- every unspent Stake output carrying the key, whether registered, queued, or not yet in fixed history;
- every Unbonding output from a spend of such a stake that is not yet withdrawable (the state records each Unbonding output's key until it is withdrawable; a spend names one key, §2);
- these are removed from the coin set and their amount is **destroyed**;
- a Stake output created with a banned key is invalid.
- The total is added to a `burned` figure in consensus state. Burned coins are never reissued.
  - The `consensus.md` §6 invariant (`minted + reserve <= MAX_SUPPLY`) is unchanged.
  - Circulating supply is `minted - burned` (rev 5, §12b.9); `consensus.md` §6 says so (adopted 2026-10-24).
- The validator is exited at once, and its key is banned. "At once" (rev 8), exactly: every stake entry of the key, in whatever state, gets `state = 5` and `exit_epoch = min(exit_epoch, E + 2)`; `activation_epoch`, `withdrawable_epoch`, `spent_at` and `spend_txid` are unchanged. So it leaves both queues without using churn, and its entries leave as any exit's do (§14). The committees of `E` and `E + 1`, already seeded, never change (§3). Its weight leaves §5's attesting weight and total at once; until its `exit_epoch` it still counts by amount in churn's total and the on/off bars (§2), and its inactivity score, `dormant_count` and flags keep updating as any validator's, but it never goes dormant or returns.
- Unlike phase0, which sends a slashed validator through the exit churn, a burned validator's weight leaves outside churn. §9's weak-subjectivity formula doesn't count it (§13 item 8).

No reward goes to whoever submits the evidence, so nobody can profit from triggering a burn.

**Withdrawal delay.** `withdrawal_delay` gives evidence time to land before coins can leave.

**Accountable safety (FFG).** Two conflicting final checkpoints imply that validators holding at least a third of a shared registry's weight equivocated, and those validators can be burned:
- **"Shared":** activations come only from finality-fixed history, within churn; exits, and dormancy, also from bootstrap-mode history during a stall (§2), within churn; and fork choice compares justification only between branches sharing the registry it rests on (F2, §9). Within the weak-subjectivity period (§9), the overlap is enough. (Revision 6, review H3: earlier wording claimed every change was through final history.)
- **"Burned":** withdrawal waits for `withdrawal_delay`.

**Partitions (ADR 0080).** Accountable safety needs the weights the two conflicting checkpoints were counted against to overlap: little weight may have changed between them. Dormancy (§2) changes weight within a branch, so a side of a long partition can drop the other side's weight from its totals, and two sides can finalise conflicting checkpoints with far less than a third of the weight equivocating (a key signing on both sides counts on both). What bounds it is time: dormancy moves about one epoch's churn of weight an epoch, after `ffg_dormant_epochs` without a vote, so a side holding a share `s` of the active amount `T` can't justify before about `ffg_dormant_epochs + T × (1 − 3s/2) / churn(e)` epochs apart. A move's built-up credit (§2, §13 item 9) can release more than one epoch's churn at once, so the bound may be short by about `move_wait_epochs`. With an even split, `ffg_dormant_epochs + T / (4 × churn(e))` epochs:
- mainnet (`churn(e)` 0.02% of `T`, since finality is on only from `min_ffg_weight`, 100,000 KSTD, where that exceeds `churn_min`): 8 + 1,250 epochs (about 17 days), past the weak-subjectivity period (§9);
- testnet, while `churn_min` dominates (below 250,000 KSTD active): 8 + `T / 200 KSTD` epochs: about 4 hours at the 1,000 KSTD minimum, 19 hours at 10,000 KSTD and 7 days at 100,000 KSTD; as mainnet from 250,000 KSTD.

A node shown such a conflict keeps its own final checkpoint and flags it (§9 rule 6); nothing reverts on its own.

## 9. Fork choice

1. **Never revert finality.** A node never makes active a chain that does not contain its own `finalized` checkpoint.
2. **Weak subjectivity.**
   - Each release carries an **assumed checkpoint** (epoch, hash). Chains with a different block at that height are refused; shorter chains are fine, for syncing.
   - The **weak-subjectivity period** (rev 5, §12b.3), after Ethereum's `compute_weak_subjectivity_period` with a safety decay `D` of 10%: `ws_epochs = withdrawal_delay + ceil(T × D / 100 / (2 × churn))`, with `T` the active amount and `churn = churn(e)`: activations and exits each have that budget per epoch (§2), so the set can change by up to twice it (revision 6), **stated in blocks** (`ws_epochs × L`). It is in blocks because epochs follow height: zero-work timed-out blocks still advance it, and only stretch it in time.
   - **A node offline longer than that (owner decision F3)**, whose own latest final checkpoint is more than that many blocks below the chain it is shown, follows the best chain as usual but raises a plain warning ("This wallet was offline a long time: make sure you're on the real Keystead network") and offers to load the assumed checkpoint of a newer release.
   - The project publishes the figure with each release.
   - **Launch window (rev 5, §12b.2).** Until the honest chain's first finalisation, a private fork with `min_ffg_weight` spread over Sybil keys and some hashrate could finalise first (`min_ffg_validators` is no defence against Sybil keys). The release right after the first finalisation ships that checkpoint as its assumed checkpoint. The divergence rule (owner decision F2, rule 3 below) covers both the launch window and the first finalisation after an off period.
3. **Chain order (EIP-1011 style; owner decision N4(b), which replaces N4(a)).** Among the remaining chains, order by:
   - the **highest justified epoch**, using the tip's **unrealised** justification (justification computed as if the epoch ended at the tip; Ethereum's "pull-up tips"; only votes for the tip's current or previous epoch count). Exactly (rev 5, §12b.10): on a copy of the tip's state, run §5 steps 1 and 2 as if the next block opened epoch `E + 1`, counting the matching target votes included so far for epochs `E` and `E − 1`; the resulting `current_justified` is the tip's unrealised justification. Nothing else of §5 runs;
   - **but only between branches that share the registry their justifications rest on** (owner decision F2; revisions 6 and 7, reviews H3, N1): two branches are compared by justification only if their common ancestor's height is at least each one's `epoch_frontier` of its (unrealised) justified epoch (§2's high-water mark). Otherwise justification is ignored between them. So a private fork that split off below what fed either registry, after an off period as at launch, can't win by justification. "Share" means the membership: dormancy and inactivity scores still differ by branch, bounded by churn, as for the leak;
   - then work, then length;
   - on an exact tie, the chain seen first stays; at start-up, the smaller tip hash wins.

   **Procedure (revision 7, review N1).** The pairwise comparison above needn't be transitive, so a node applies it only against its active tip: a valid chain becomes active when it beats the active tip under it (rules 1 and 2 first). The result can depend on the order chains arrive, as any longest-chain rule's ties do; honest nodes converge as votes and work accumulate.

   This is the fork choice of Ethereum's Casper FFG over proof of work (EIP-1011).

   **Why N4(a) was dropped.** N4(a) let a branch with more work but lower justification become active. Honest signers would then either have to contradict their earlier votes (and be burned) or stop voting and be leaked away, so a hashrate majority could capture finality (third review, finding 1).

   **What this means for security** (owner-approved wording, ADR 0018):
   - **Final history** cannot be reverted unless at least a third of finality weight provably equivocates and is burned.
   - **Recent, not yet final history** can be reorganised by two-thirds of finality weight, or by majority hashrate.

4. **Honest validators never vote below their sources.** A validator's signing protection refuses to vote on a chain whose justified epoch is below a checkpoint it has already used as a source. This is a signing rule, not fork choice: the node follows the same chain as any other (revision 6, review L).
5. **Evaluating branches (node policy, with network parameters).** A node validates without writing a branch that:
   - forks above its own final checkpoint and the assumed checkpoint;
   - is at most `fork_eval_depth` blocks long;
   - has done at least `fork_eval_min_work_bp` of the node's own work over the same heights.

   Before full validation it first checks the claimed justification (the attestations' signatures). Results are cached. At most one evaluation runs per peer, and peers that send invalid branches are dropped.
6. **Conflicting final checkpoint** (a valid branch finalising a different block at or below the node's own final height): keep its own, raise a loud alert, gather the evidence (§8), and offer an operator command to choose. Short of a third of the weight equivocating, this takes a partition longer than §8's bound (ADR 0080).

## 10. What finality covers

`finalized = (e, B)` fixes:
- every block up to and including `B`;
- the bodies (`consensus.md` §4.6 cancellation) of every block below `B`.

Wallets and services treat a block at height `b` as final once a checkpoint at `b + 1` or above is final. Validator-registry changes use only blocks below `B` (§2).

## 11. Parameters (proposed, for the reviewers to tune)

| | mainnet | testnet | regtest |
|---|---|---|---|
| `checkpoint_interval` L (blocks) | 20 | 20 | 5 |
| `vote_delay` (blocks) | 2 | 2 | 2 |
| `activation_delay` (epochs) | 4 | 4 | 1 |
| `withdrawal_delay` (epochs) | 504 (about 7 days) | 504 | 4 |
| `churn_min` | 10 KSTD | 50 KSTD (ADR 0080) | 10 KSTD |
| `bootstrap_depth` (blocks) | 144 | 144 | 10 |
| `ffg_hysteresis` (epochs) | 8 | 8 | 2 |
| `churn_bp` (per epoch) | 2 (0.02%; about 1.4% a day) | 2 | 5,000 |
| `min_ffg_validators` | 16 | 4 | 3 |
| `min_ffg_weight` | 100,000 KSTD | 1,000 KSTD | 30 KSTD |
| `ffg_dormant_epochs` | 8 | 8 | 2 |
| `move_wait_epochs` (ADR 0078) | 4 | 4 | 4 |
| `inactivity_score_bias`, `inactivity_score_recovery_rate` | 4, 16 | 4, 16 | 4, 16 |
| `min_epochs_to_inactivity_penalty` | 4 | 4 | 4 |
| `leak_base` | 4,096 | 4,096 | 16 |
| `max_attestations_per_block` | 64 | 64 | 64 |
| `max_evidence_per_block` | 4 | 4 | 4 |
| `max_evidence_signers` (keys per vote in evidence) | 64 | 64 | 64 |
| `max_bls_per_block` (verifications: attestations, two per evidence, each inline proof, each new Stake's `deposit_sig`) | 512 | 512 | 512 |
| `fork_eval_depth` (blocks) | 2,880 | 2,880 | 60 |
| `fork_eval_min_work_bp` | 5,000 | 5,000 | 0 |
| `fork_version` | 1 | 1 | 1 |
| Assumed checkpoint | genesis | genesis | genesis |

**Leak timing (mainnet).** With `leak_base` 4,096 and a score rising by 4 per epoch, finality resumes once `offline × leak_base / (leak_base + 4n) ≤ online / 2`:

| Stake offline | Epochs | Time at 20-minute epochs |
|---|---|---|
| 40% | about 341 | about 4.7 days |
| 50% | about 1,024 | about 14 days |
| 90% | about 17,400 | about 241 days |

Real epochs are longer during vote timeouts. The reviewers should tune `leak_base`, weighing how long a partition must last before both sides can finalise against how fast the chain recovers from mass loss.

## 12. Effect on existing chain data and code

- **Format:** stake outputs and blocks change; the stake leaf and root go to v3 and tail proofs gain the attestations and evidence leaves (§14). Unbonding gains the withdrawable rule. Regtest and testnet chains restart. Genesis hashes change again (the empty root changes).
- **New consensus state:** the validator registry, justification state, inactivity scores and `burned`, all rebuilt on reorganisation.
- **Wallet:** one finality key per account; votes signed at the assigned slot; a durable signing-protection record (Ethereum's slashing protection) that refuses double or surround votes and survives restores.
  - **One signer per key (revision 6, review H7).** The same recovery phrase on two computers would sign two different votes for one target when their chains differ, and the whole account would be burned. So at every start, and after a restore, the wallet first watches blocks and relayed attestations for `doppelganger_epochs` (2) epochs: if its key signs anywhere it didn't, it never signs and says plainly that finality signing runs on one computer at a time; while signing, it also stops at once if it sees its key in an attestation it didn't make. Two computers started at the same moment can still both sign once; the wallet says so. The settings let the user choose which computer signs.
  - **Burns:** the wallet reads each block's evidence leaf; a burn of its own key removes its stakes and Unbonding coins from what it shows, with the reason (review M8). Burns spend nothing, so no filter shows them: a wallet asks its node for the evidence of every block it doesn't fetch whole. A light client stops at a block carrying evidence until it checks evidence itself (f7, a pre-testnet gate item; rev 8).
- **New dependency:** `blst`.

## 12a. Precision (answers to review N9)

- **Weights.**
  - The finality threshold (§5) uses **effective weight**, as of the transition (§5).
  - The activation threshold (§2) and churn use **amounts**.
- **Activation eligibility:** `stake_age` is measured against the height of the first block of the epoch being processed.
- **Registry processing:**
  - The registry processes **stakes**: queues, churn and activation are per stake.
  - Weights are summed per **validator** (key).
  - A validator with no active or pending stake stays in the registry with weight 0 and no committee seat.
- **Honest voting:** an honest validator votes at its slot height, on its node's active chain, as soon as that block is its tip. The source rule is in §4.
- **Merkle leaves:** the attestations leaf, then the evidence leaf, each present in every block, come before the votes leaf, which stays last (§3). The `checkpoint_sigs` of the rejected one-round draft no longer exist.
- **Reorganisations:** evidence and attestations are undone, with all finality state, when the block carrying them is disconnected.

## 12b. The third internal review's fixes (written in, revision 5)

1. **Evidence by public key** (§8).
2. **Launch window:** an assumed checkpoint right after the first finalisation; the divergence rule adopted (owner decision F2, §9).
3. **Churn and the weak-subjectivity period:** `churn_min` kept small; the formula, in blocks (§9).
4. **Off periods:** queues keyed by outpoint, churn on exits in both modes, when `exit_epoch` is set, the toggle accepted (§2).
5. **Exits during a stall:** from bootstrap-mode history once the leak has started (§2).
6. **Burn mapping** (§8).
7. **Filters:** burns are not filter items; wallets read the evidence leaf (§8).
8. **Censorship by a hashrate majority:** still open for the outside review; the testnet measures attestation inclusion (§13).
9. **Supply wording:** circulating supply is `minted - burned` (§8).
10. **Precision:** "fixed history" throughout; the unrealised justification exactly (§9); deposit signatures are re-checked under the `fork_version` in force at the creating block's height (the network's `fork_version` table).

## 12c. The review of revision 5 (answered in revision 6)

Critical C1 (rogue-key evidence: proof of possession, §8). High: H1 (testnet start: no activation limit before finality first switches on, testnet bars, §2, §11); H2 (separate budgets with carry-over, §2); H3 (owner F2's divergence rule, §9; §8's wording); H4 (processing order, burns after transactions, cancellation can't restore a banned key's coins, §4, §8); H5 (the reward rule exactly, §7); H6 (owner F1's dormancy, §2); H7 (one signer per key, §12). Medium: M1 (leaf order), M2 (commitment layout), M3 (terms), M4 (nine precisions: frontier, step 4, off-mode withdrawals, several stakes per spend, attestations while off, evidence's `fork_version`, burned stakes in snapshots, fork choice by epoch, `E >= 2`), M5 (BLS budget per block, smaller evidence), M6 (light-client tracking and costs), M7 (owner F3), M8 (wallets read burns). Low: rule 4 is a signing rule (§9); `deposit_sig` doesn't bind `vote_key` and needn't (the vote key can't move coins, and a stake's owner chooses both); `delegation.md`'s `min_self_stake` keeps using `minted` (burns are rare and small against the clamp); ADR 0018's first decision list and `consensus.md` §4.4/§10.4 are superseded by this text when it is adopted.

## 12d. The review of revision 6 (answered in revision 7)

High: N1 (the frontier as a high-water mark, the comparison applied against the active tip, "share" meaning membership; the stale launch-window text, §2, §9); N2 (cancellation undoes the cancelled block's burns of its own outputs before burning restored banned-key outputs, §8). Medium: N3 (the commitment by key, with `spent_at`, the Unbonding link, a banned list, dormancy pending flags, frontiers; weights as of the transition; `ffg` placed after `registry_count`; `proven` follows the body, §14, §5); N4 (dormancy's order, its stop rule, the counting in both modes, a dormant vote excluded from both sides, and the bars counting dormant amount so censorship can't switch finality off, §2); N5 (the reward rule reads epoch `E − 2`, §7); N6 (one `Evidence` form with the `pops` rules, the leaf order consistent, §8, §12a, §14); N7 (testnet `churn_min` 500 KSTD). Then (review of revision 7, "ready to build"): Q1 the frontier defined, and carried by each justified checkpoint; Q2 stakes carry `spend_txid`, and when their entries leave; Q3 the reward rule's bound is `E − 2` throughout, dormancy included; and its lows (§12a's weights, `proven` counts uses, returns before the first switch-on, a vote clears "due to go dormant", §5 step 4 points to §2). Low: head-of-line blocking accepted (§2); a transaction with more new Stake outputs than half of `max_bls_per_block` is never relayed or mined (node policy), and public-key aggregation (cheap additions, bounded by committee size) isn't counted in the budget; doppelganger stops while signing too (§12); when one block opens both a staking epoch and a finality epoch, `delegation.md`'s boundary steps run first, then the epoch transition, both before the snapshot point (they don't read each other's state); the weak-subjectivity period with the two budgets is about 754 epochs (about 10.5 days) on mainnet's figures, and F3's warning uses the published figure.

## 12e. Precisions found while building revision 7 (written in, revision 8)

Owner, 2026-10-23 (ADR 0077); none changes a rule approved in revision 7, except item 15, which adds a field to the commitment. Items 1–6 and 8–10 follow Ethereum and were checked by the f3 build review; items 7 and 11–17 by a separate review of revision 8. Also written in: ADR 0078 (owner, 2026-10-23, after the separate review of revision 8): dormancy and returns spend credits of their own, fed by what an empty queue leaves and, after `move_wait_epochs`, by half the churn; it replaces ADR 0076's rule, whose saved credit could be spent in one burst of exits (review H1) and whose wait had no bound (review M4). The committed state gains `return_credit`, `dormancy_credit` and each validator's `wait`.
1. Validator flag 128, "dormant during the previous epoch" (§14).
2. A stake entry leaves two epochs after its exit epoch, once its spend's Unbonding outputs have their withdrawable epoch (§14).
3. Justification runs only if finality was on for `E − 1` (§5).
4. Inactivity, dormancy counting and the leak's delay read `E − 2` (§6).
5. Stake age at `(E − 1)·L`; `activation_epoch = E + activation_delay`; `exit_epoch = E + 1` (§2).
6. The exit queue is ordered by the spending block's height, then outpoint (§2).
7. A stake spent before it activated is withdrawable at `E` once its spend is fixed, with no churn (§2).
8. Before finality first switches on, the activation credit doesn't accrue (§2).
9. The transition is skipped for `E < 2`; justification waits until `E >= 3`, as phase0's (§5; revision 7 said `E >= 2`).
10. Genesis checkpoints carry a zero hash (§3).
11. A burned key keeps its committee seat until its stakes leave, and drops out of the weight totals at once, both the attesting weight and the total (phase0 keeps a slashed validator in the total until it exits); it never goes dormant or returns meanwhile (§3, §5, §8).
12. `proven.uses` counts transactions (§14).
13. A burned key's stake entries exit at most at `E + 2` instead of leaving at once, so seeded committees never change (§3, §8).
14. Cancellation burns restored Stake outputs only; restored Unbonding outputs were withdrawable (§8).
15. Unbonding entries carry their `amount` in the commitment (§14). Format change, approved by the owner.
16. Evidence must burn something, after the block's earlier evidence; the checking order (§8).
17. Wallets ask their node for every block's evidence; light clients stop at evidence until f7 (§12).

## 14. Delegation and light clients (revision 5)

**Delegation (owner decision E1).** Finality is signed by each stake's own finality key, whatever its block votes do (`delegation.md`). A node can never get a delegator's coins burned. See §7 for rewards.

**Commitments.** For light clients and bootstrap, as `header-v4.md` and `delegation.md` did for stakes and the service-node registry:
- **Stake leaf v3** adds the Stake output's `ffg_key:48` and `deposit_sig:96` after `node_reward_lock`: the leaf is the whole output, because a light client checking an unstaking spend rebuilds the spent output exactly (signatures commit to it), as `header-v4.md` §3 requires (found while building, 2026-10-23).
- **Stake root v3** adds `ffg:32` after `registry_count`, the finality state at the snapshot point (§4 step 3; reviews M2, N3):

```
checkpoint   = epoch:u64 | hash:32 | frontier:u32      # frontier: §2, for justified checkpoints; 0 for finalized
ffg_state    = Tagged("KSTD/ffg-state/v1",
                 on:u8 | hysteresis:u8 | first_on
               | previous_justified:checkpoint | current_justified:checkpoint
               | justification_bits:u8 | finalized:checkpoint | burned:u64
               | activation_credit:u64 | exit_credit:u64 | return_credit:u64 | dormancy_credit:u64
               | frontier:u32 | previous_epoch_frontier:u32 | current_epoch_frontier:u32
               | validators:32 | stakes:32 | unbonding:32 | proven:32 | banned:32)
first_on     = 0:u8 (finality has never switched on) | 1:u8 epoch:u64 (the epoch it first did; ADR 0109)
               # the never-on form is the earlier `ever_on:u8` false, byte for byte: genesis and every
               # chain before finality's first switch-on keep their roots
validators   = chunked("KSTD/ffg-validators/v2", (key:48 | score:u64 | flags:u8 | dormant_count:u8
               | wait:u8) …)          # wait: epochs waiting to go dormant or return (ADR 0078)
               # index order; flags: 1 vote counted for the previous epoch, 2 for the current one,
               # 4 for the one before the previous, 8 dormant, 16 due to go dormant, 32 due to return,
               # 64 dormant during the one before the previous, 128 dormant during the previous
               # (rev 8: 64 can't be known at E without it; it is 128 one transition later)
stakes       = chunked("KSTD/ffg-stakes/v2", (outpoint:36 | key:48 | amount:u64 | state:u8
               | created:u32 | spent_at:u32 | spend_txid:32 | activation_epoch:u64 | exit_epoch:u64
               | withdrawable_epoch:u64) …)
               # outpoint order; every stake carrying a key, spent or not until its exit is done;
               # state: 0 waiting for fixed history, 1 queued, 2 active, 3 spent (waiting for fixed
               # history), 4 exit queued, 5 exiting; spent_at u32::MAX and spend_txid zero while
               # unspent; an entry leaves at the first boundary E with exit_epoch + 2 <= E (justification
               # and committees still read E − 2 and E − 1) once no Unbonding output of its spend
               # waits for its withdrawable epoch (rev 8); a burned key's entries exit at most at E + 2 (§8)
unbonding    = chunked("KSTD/ffg-unbonding/v2", (outpoint:36 | key:48 | spend_txid:32
               | amount:u64 | withdrawable_epoch:u64) …)
               # outpoint order; withdrawable_epoch u64::MAX until its spend's stakes have exited;
               # amount (rev 8, owner 2026-10-23): what a burn adds to burned, since the state is
               # rebuilt without the coin set; an entry leaves at the boundary its epoch is reached
proven       = chunked("KSTD/ffg-proven/v2", (key:48 | uses:u32) …)   # ascending
banned       = chunked("KSTD/ffg-banned/v2", key:48 …)          # ascending, every burned key
```

  **Chunked (ADR 0082, owner 2026-10-24).** Each of the five lists is committed in runs of 1,024 items (`consensus.md` §4.10's `chunked`); before that each was a flat `v1` list, `Tagged(…, count:u32 | item …)`, with the same items in the same order. `ffg_state` keeps its tag and layout. A light client starting from an assumed checkpoint gets the head and each list's count and chunk hashes in the set's index, checks them against the root's `ffg` field before any page, and then each page as it arrives (`header-v4.md` §5); the review's finding that a hostile node could make it fetch the whole state before a lie showed is closed this way.

  Epochs not yet set are `u64::MAX`. Stakes and Unbonding outputs name their validator by key, since a key that never activated has no index (review N3). A key is in `proven` while at least one transaction creating a Stake output with it has taken effect: `uses` counts transactions (two Stake outputs with one key in one transaction count once; rev 8), up when such a body takes effect, down when it is cancelled or disconnected (inline proofs cover evidence meanwhile). A separate implementation produces vectors for it, as for the stake and registry roots.
- **Tail proofs** carry the attestations and evidence leaves (between the extension leaf and the votes leaf, §3), so a light client fetches a block's attestations and evidence proven against its header.

**Light clients (owner decision E2).** A light client keeps the finality state the way it keeps stakes: it derives it, period by period, from the blocks' stake changes, attestations and evidence, checks every attestation's aggregate signature against its own registry and committees, and runs §5's justification and finalisation itself. It shows "Final" only for what its own state finalised. From an assumed checkpoint it starts from the finality state the `StakeSet` pages carry (revision 6: the pages gain the five lists above; the other fields come in the set's index, ADR 0082), rebuilt to the root.
- **What it newly tracks (review M6):** each Unbonding output and its key, from the spending transactions `StakeDiff` already serves; the queues, credits and per-validator flags; the shuffle for each epoch's committees. It derives incrementally, so it needs a window's pages only while deriving that window (falling more than `light_max_reorg` behind is the existing limit, `header-v4.md` §5).
- **What it newly verifies:** each new Stake output's `deposit_sig`, each attestation's aggregate, each evidence (within `max_bls_per_block`). About 2 ms of pairings for a typical block; about 100 ms at the cap.
- **Tail proofs** (`header-v4.md` §5) cover the attestations and evidence leaves, which sit between the extension leaf and the votes leaf.

## 13. Open items for the reviewers

1. Is the registry-through-finality rule, with churn and the weak-subjectivity period, enough to keep the accountable-safety overlap?
2. Fork choice: PoW work plus unrealised justification instead of LMD-GHOST. Check for bouncing or balancing attacks, and miners choosing which attestations to include.
3. The inactivity rule on weight, the `leak_base` trade-off, and partitions.
4. The burn mechanics: evidence timing and `withdrawal_delay`, and the supply accounting for `burned`.
5. Committees and shuffle seed: the miner of an epoch's checkpoint block influences the next epoch's committee order. That only reorders slots, but confirm.
6. Interaction with `consensus.md` §4.6: zero-work timed-out blocks, cancellation, voter periods and absence (the latter govern block votes only).
7. DoS: verification cost per block (aggregating public keys over committees of `|W| / 18`), cached aggregate keys, and branch evaluation.
8. Burned weight leaves outside churn (§8, rev 8), and burned validators leave §5's total at once where phase0 keeps them until exit: confirm accountable safety and the weak-subjectivity period still hold.
9. Dormancy and returns have credits of their own, with a guard after `move_wait_epochs` (ADR 0078, replacing ADR 0076's rule after the revision 8 review): check the bound on weight changes per epoch it gives (a queue's churn, plus at most a move's own built-up credit, which a long waiter's return to voting can release to the validators behind it in one epoch) against §8 and §9; and the cost, exits or activations at as little as half speed while a large offline share drains (with E1, offline delegated stake is expected), against §9's and §12's withdrawal times.
10. Evidence at scale (ADR 0080): past about 1,150 validators every committee has more than `max_evidence_signers` signers, so block aggregates can't be evidence and relayed single votes, which name their key, are what catch equivocation. Is that enough, or should `max_evidence_signers` (and `max_bls_per_block`) grow with committees?
11. Partitions (§8, ADR 0080): check the bound on how long a partition must last before both sides can finalise, and testnet's `churn_min` of 50 KSTD against it.
12. *Settled (owner, 2026-10-25, ADR 0087):* the reward rule (§7) uses `voter_key == vote_key` for "under the rule", so a degraded node's delegators (whose votes the node still signs) are not under it, while an inactive or retiring node's are; and dormancy ends the rule for a staker who stays offline. Both kept as built: delegators aren't at fault for their node's failure (owner decision E1), and a dormant validator already loses finality weight.
13. *Burns wait for finality (ADR 0109).* Evidence burns only votes for `first_on − 1` or later (§8). Is that threshold right, and does it leave the launch window of §9 rule 2, or the first finalisation after an off period, open to anything burns would otherwise have caught? Votes signed on a private branch whose finality switched on earlier don't burn on the honest chain while they are older than its own `first_on − 1`.
