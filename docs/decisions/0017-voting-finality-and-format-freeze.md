# 0017 — Voting fixes, finality checkpoints, and the format-freeze items

Date: 2026-10-14 · Status: accepted by the owner ("yes on all but 11 go ahead and reserve the transaction field I do not want to have to preform a hard fork to add any features later"). This settles Open Decisions #9, #12 and #13 and the open ⚠ choices in ADRs 0008 and 0009. Design source: `docs/design/service-nodes.md` §4.4–4.5 and their review notes.

## Block voting (changes to built rules; stage 3b)

1. **The built voting rules stay.**
   - Backups are admitted one rank per 30 seconds of timestamp gap.
   - The one-hour timeout stays.
   - Only 3 rejects from the 5-member committee cancel a block.
   - A block carries at most 5 votes.

   The fixed list of 10 with no timeout and majority cancelling (§4.5) is **not adopted**.
2. **Suspension is removed.** Instead, fork choice discounts blocks that skipped voting. When the parent was voted on and a block carries fewer than 3 votes (it waited out the timeout), the block adds less work, or none, to its chain. An attacker with hashrate but no stake can then no longer out-race the honest chain by stamping blocks late. *Implemented:* such a block adds **no** work. The block is recognised from itself and its parent's header alone: fewer than 3 votes, and stamped at least `vote_timeout_secs` after its parent. Between chains of equal work the longer wins, so the chain still advances through these blocks and nodes converge on one branch (spec §4.4).
3. **Only committee votes are paid.** Backup votes still count toward the 3, but earn nothing.
4. **The miner's subsidy scales with the votes it carries,** as in Decred. When the parent was voted on, a block carrying `v` votes issues `v / 5` of its PoW subsidy. The unissued part goes to the Staking Reserve. Fees are not scaled. This changes the "99% block finder" rule, with the owner's sign-off.
5. **Absence.** A stake sits out the next epoch after **4** committee seats with no carried vote, up from 2. A backup vote counts as attendance.
6. **Stake-splitting incentive** (each output can hold at most one seat per block): accepted for v1.
7. **ADR 0008 ⚠ choices confirmed:**
   - the draw is seeded by the voted block;
   - a cancelled block loses its whole coinbase.

   The project summary's old wording, that the dev/LP outputs survive, is corrected.
8. **ADR 0009 ⚠ choices confirmed:**
   - a fixed fifth of the pool per paid vote;
   - reject votes are paid;
   - a cancelled block's voter rewards are voided.

   The suspension parameters go away with item 2.

## Finality checkpoints

9. **A checkpoint every 20 blocks,** signed by a committee drawn from eligible stake.
   - **Seed:** the committee is seeded from the previous final checkpoint and the epoch snapshot, never from the checkpoint block itself, so a miner cannot re-roll it.
   - **Fork choice:** a final checkpoint is a fork-choice preference (the chain with the latest final checkpoint wins, then most work), not hard invalidity. The rule for two conflicting final checkpoints is specified with it.
   - **No extra signer reward;** signers already earn vote rewards.
   - Committee size, threshold, signing window and the equivocation penalty are specified with the implementation, then reviewed.

## Format-freeze items (Open Decision #13)

10. **A stake-snapshot root is committed in the next header version.** It is designed together with the algorithm id, the AuxPoW and Monero proof container, and how work is compared across algorithms (phase 5).
11. **A typed spend condition** with policy branches and a relative lock counted in blocks (`u32`), for inheritance: "owner, or heir after N blocks without the coin moving".
12. **An 80-byte data output:**
    - amount 0, at most 80 bytes, one per transaction;
    - no lock, kept out of the coin set and out of the block filter.
13. **Delegation is a record in consensus state.** The stake output does not change, and revocation takes effect at the next epoch.
14. **Monero merge mining:** a seed is valid for `K = 12,288` blocks after first use, with at most 2 seeds valid at once.

## Upgrade hooks instead of hard forks (owner's choice on question 11)

The owner chose to **reserve extension points now**, so later features can be added without a hard fork. Recommendation 11 (plan hard forks instead) is overruled.

**How a reserved field avoids a hard fork.** It works only if current nodes are told today to accept and ignore what they don't understand. That is how Bitcoin's soft forks work (P2SH, SegWit, Taproot). The hooks to define before the format freezes:

- **Transaction extensions:** a list of `type | bytes` entries, size-capped and covered by the txid. Today's rules ignore every type; a later upgrade gives a type meaning.
- **A versioned spend condition and an extension output kind.** Today's nodes treat unknown versions as spendable by anyone; upgraded nodes enforce the new rules. This is the only way new kinds of locked value (market pools, new delegation forms) can arrive without a hard fork.
- **A block-level extension area** committed under the merkle root (like the votes leaf), ignored by today's rules.
- **Activation by signalling,** for example a version-bits threshold over a window of blocks, so new rules start only when most miners enforce them.

**The limits, stated plainly:**

- **A soft fork can only add restrictions.** Anything that loosens or changes a rule old nodes check is still a hard fork: subsidy or emission, the exact dev/LP coinbase amounts, block size, the proof-of-work algorithms, the header layout. Features must be designed around that. For example, prediction-market fees would be paid as ordinary outputs inside the market transactions, not folded into coinbase outputs 0 and 1 as `prediction-markets.md` suggests.
- **Old nodes stop fully checking upgraded transactions.** They rely on the upgraded majority to enforce the new rules. Nodes and wallets warn "upgrade required" when an unknown upgrade activates.
- **Before an upgrade activates, coins sent to an unknown version could be taken by anyone.** Node policy must refuse to relay or mine such transactions, as Bitcoin does with its reserved upgrade opcodes.
- **Multi-algo, AuxPoW and the header changes** all land before the format freezes, so they do not need this mechanism.

## Stage 3b review (independent reviewer, 2026-10-14)

No consensus split was found, and supply accounting is exact, including cancel and restore.

**Fixed:**
- **Fork choice.** As first built, blocks that add no work broke a tie only for a block extending the tip. Nodes that saw different siblings at the start of a staker outage could stay split for the whole outage, and a node that crashed before activating such a block could not recover it. Fork choice now compares work, then length.
- **Rounding proof.** `pow_issued` documents why it cannot fail.

**Raised by the review, then decided by the owner:**
1. **Staker outages.** With suspension gone, an outage of almost all stake runs at about one block an hour, with no PoW subsidy, until an epoch boundary drops the absent stakes. Those blocks add no work, so they can later be reorganised by a full-work sibling voted by any 3 snapshot stakes. **Decision: keep the committed rules.** Benching was built and then dropped (below). Finality checkpoints are the defence against the reorganisation.
2. **Backup votes count toward the miner's subsidy.** A miner holding backup stakes can drop committee votes, including rejects, without losing subsidy. Counting only committee votes (Decred's 5-of-5) would cost honest miners subsidy whenever committee members are offline. **Decision: keep counting backup votes until delegation makes committee members reliably online; revisit then.**

### Rejected: benching absent stakes within the epoch (do not re-propose without new reasoning)

Considered for the outage problem. Three options were examined; all were rejected on 2026-10-14. The implementation of option A is kept outside the repository (`benching.patch`) for reference only.

- **A. Bench every stake that could have voted and didn't, after a run of timed-out blocks.** "Could have voted" meant the admissible ranks, which grow with the gap between a block and its parent's timestamps. **Rejected because an attacker can shrink the voter set to its own stake.**
  - The miner of a private fork chooses that gap.
  - Fork from a block D hours old, then stamp one block about D hours after its parent. That one block benches up to `5 + 120·D` ranks, so every honest stake once D is large enough.
  - The attacker's own three minimum stakes then vote, and its blocks count full work again. It only has to out-mine D hours of the honest chain, which a large merge-mining pool can do. That breaks "majority hashrate and majority stake".
  - Capping the ranks benched per block does not help: the attacker just forks from further back.
  - The independent review also found quadratic storage growth and CPU cost in this design.
- **B. Bench only while at least two-thirds of the epoch's stake stays unbenched.** Safe, because the voters can never shrink to an attacker's stake. **Rejected because it does almost nothing in the case it was meant for.** Timeouts only happen when under about 3% of stake is online. After benching a third, the remaining two-thirds is still almost all silent.
- **C. Make a block's counted work depend on how much of the epoch's stake is still in its voter order.** Could give both liveness and security. **Rejected for now because fork choice would need each branch's stake state before choosing between branches.** Today chain work is computed from the block and its parent's header alone, before a branch is connected. That is a large redesign of fork choice.

### Worst case of the committed rules (owner's question, 2026-10-14)

How long does an epoch last when 97% or more of stake is offline? The numbers are mainnet parameters, computed from the code as committed.

- **Per block.**
  - Backups join one per 30 s after the first 5, so an hour admits 125 ranks.
  - A block needs 3 carried votes or the full 3,600 s timeout.
  - The timeout is measured on header timestamps. A miner can stamp at most 360 s into the future, so over many blocks the real time per timed-out block is 3,600 s.
  - With many stakes and online fraction `f`, the rank of the third online stake follows a negative binomial distribution. That gives a mean wait per block of:
    - 41 min at `f` = 3% (27% of blocks time out);
    - 50 min at 2%;
    - 58 min at 1%;
    - 60 min at 0%.
- **Per epoch.** Epochs are 1,440 blocks, so the slow blocks stretch the epoch: **about 41 days at 3% online, up to 60 days (1,440 hours) at 0%.** An outage that starts at an epoch's first block lasts the whole epoch.
- **Recovery at the boundary is not guaranteed, and does not stick.**
  - **Small stakes escape.** A silent stake is dropped only if it held at least 4 of the epoch's 7,200 committee seats, that is about 0.056% or more of the snapshot's stake. If the silent stake is spread over more than about 1,800 similar-sized outputs, most of it is never dropped, and the next epoch is just as slow.
  - **Dropped stakes return.** A stake that sits out one epoch is not judged in it, because it was not a voter. It comes back the epoch after, and the outage resumes: on the order of 60 slow days, then one normal epoch, repeating for as long as the stake stays silent.
  - `a_near_total_staker_outage_keeps_the_chain_moving_and_the_epoch_end_recovers_it` (node voting tests) shows all three steps on regtest: blocks keep coming, the boundary recovers, and the silent stakes return.
- **What limits it.**
  - The timeout length and the backup rate (consensus parameters).
  - The 360 s future-timestamp allowance.
  - The 1,440-block epoch.
  - The seat-count form of the absence rule.
  - The one-epoch-only exclusion.
- **No fix without a consensus change restores the chain's speed**, because the speed is set by consensus rules. The only lever outside consensus is to keep online stake well above 3%: founder-run bootstrap service nodes (`docs/design/service-nodes.md` §4.6) and, later, delegation.

### Outage fixes chosen by the owner (2026-10-14, "go with your recommendations, use 144 blocks")

1. **Voter periods of 144 blocks** (`voter_period`; 10 on regtest).
   - The voter snapshot is retaken, and absent stakes judged, every period instead of every 1,440-block epoch.
   - **The staking rate is recomputed every period too, from that period's snapshot (owner: "use R1").** The first build kept the rate fixed per epoch. The review found that this breaks the 1%–35% clamp for the stake actually voting:
     - about 330% for the stakers left after a mid-epoch drop;
     - zero pay when voting switches on mid-epoch.

     This changes the monetary-policy line "recompute every epoch" to "every voter period". The rejected alternatives were a daily rate applied to each period's voters (more complex) and dropping voter periods.
   - Snapshots are not taken in the first epoch, where nothing can be eligible.
   - Built (spec §3.4, §4.6, §4.7).
2. **A lower absence bar after timeouts:** a stake with no carried vote is dropped if one of its seats was on a block that itself waited out the timeout (`absence_min_slots_after_timeout = 1`). Otherwise the 4-seat bar applies.
   - The first build applied the 1-seat bar to every seat in a period that had any timeout. The review found that let one miner sit out an online stake by leaving out its vote.
   - **Caveat, accepted:** during a real outage, the miner of a block that has already waited out the timeout can still leave out a vote it has, at a fifth of its PoW subsidy per vote. That sits out an online stake whose only seat in the period that was, for one period.
   - Built.
3. **Absent stakes stay out until their coins move: not built (owner: "skip b").** The review found that every variant reopens the rejected attack:
   - **(a)** every absence lasts until the coins move;
   - **(b)** only absences judged in a period with timeouts last until the coins move;
   - **(c)** exclusions double with each consecutive absence.

   On a private fork the attacker creates the timed-out block itself, so all honest stakes with a seat would be dropped from that fork for good. Voting there would then be left to the attacker's stake, or switched off.

   Revisit once finality checkpoints exist: an exclusion tied to a final checkpoint cannot be faked on a private fork.

**Worst case with 1 and 2 (mainnet).**
- A period is 144 blocks with 720 committee seats.
- **The first slow stretch:** about 4 days at 3% online, up to 6 days (144 hours) at 0%.
- **If the silent stake is held in up to a few hundred outputs,** that first period's end drops nearly all of it, and the chain runs normally from the next period.
- **If it is spread over many small outputs** (say 10,000), each period drops only the few hundred that held a seat, and they return the period after. The outage then does not clear until those stakes move or come back online. **This is an accepted limit until checkpoints make a longer exclusion safe.**
- **Not fixed yet:** a snapshot is now stored every 144 blocks and never pruned, about 3.6 GB a year at 10,000 stakes. Prune once checkpoints bound reorganisation depth.

**Accepted:**
- A block stamped an hour or more after its parent adds no work even while voting is inactive. No honest miner has a reason to do that.
- The wallet's "staking reward" label is a display heuristic and can mislabel a finder output paid to the miner's own reward address in a block that pays no rewards.

**Tests added:**
- a hashrate-only branch cannot outweigh one voted block;
- competing timed-out blocks converge;
- stakes that never vote sit out an epoch;
- timed-out blocks pay no subsidy;
- PoW-scaling vectors.

The crash-recovery path is covered by the same weight rule but has no dedicated test.

## Effect on existing code and chain data

- **Items 1–8** change built consensus code: voting, rewards, fork choice and absence. Existing regtest chain data becomes invalid again, and the chain-format number is bumped so old data is refused with a clear error.
- **Items 9–14 and the upgrade hooks** are built in their phases (checkpoints next; the rest in phase 5, before the format freeze).
- **Every item gets** the spec text, test vectors, property tests and an independent review before it is relied on.
