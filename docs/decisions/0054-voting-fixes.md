# 0054 — Voting fixes: absence can't switch voting off, and late blocks add no work

Date: 2026-10-20 · Status: **built (P5-3 step B1, 2026-10-21); review pending.**
- Owner: "go with §4.7 and 1B + 2C" (2026-10-20), choosing from `docs/design/voting-fixes-options.md` (P5-2) after the simulation in its §7. ("§4.7" is `header-v4.md` revision 3's light-client proposal, now that draft's §4.4.)
- Independently reviewed (2026-10-20). The review's changes to the rule text are listed under "Review" below.
- Changes `consensus.md` §4.4, §4.6 and §7; the text below is now there.
- Amends ADR 0017 (absence, timed-out blocks) and replaces its accepted risk "reorganised by a full-work sibling voted by any 3 snapshot stakes".

## Why

The second review of `header-v4.md` found three problems in the voting rules as built. They affect full nodes today, not only light clients:
- **Absence could switch voting off.** On a private branch, timing out every block of one period made every honest committee member absent. Voting then went inactive, and the next period's blocks counted full work with no stake.
  - The simulation found the zero-stake form works only within about 80× of the proof-of-work limit, because the timed-out period eases the difficulty.
  - But the few-stakes form is strong: a 5% staker can hold up to 68% of the next snapshot.
- **Late blocks.** Admissible backup ranks grew without bound after a timeout. A late block carrying any 3 votes counted full work, so any 3 stakes (30 KSTD) could give a block a full-work sibling at a contested point. This also cost validation time.
- **Light clients** couldn't compute work from headers.

## Decision

### 1B: absence can never switch voting off, and removes at most a third

`consensus.md` §4.6, replacing "Voting is **active** for a block when that snapshot holds at least `min_voting_stakes` stakes":

> **Active.** Voting is active for a voter period when the period can have voters (`voting_possible`, ADR 0036) and at least `min_voting_stakes` stakes are **eligible** for it, counted **before** absent stakes are left out. Absence never changes whether a period is active.
>
> **Absent stakes are left out, up to two limits.** Absent stakes, judged as before, are walked in this order:
> 1. most seats on timed-out blocks, then
> 2. most seats, then
> 3. outpoint order.
>
> A **seat on a timed-out block** is, as in the second absence bar, a committee seat on a block `M` whose child carried fewer than 3 votes. It is not about the gap: a late child that carried 3 or more votes doesn't make its parent's seats timed out.
>
> Each stake in the walk is left out **if** leaving it out keeps both:
> - the weight left out at most a third of the eligible weight (`left_out × 3 ≤ eligible_total`, in base units);
> - the stakes kept at least `min_voting_stakes`.
>
> Otherwise it stays in, and **the walk continues** with the next one. A large silent stake that doesn't fit therefore doesn't shield the smaller absent stakes after it.
>
> Eligible weight and the eligible count are taken before anything is left out, and include every stake, the attacker's too.
>
> **Only for an active period.** When the new period isn't active, no stake is left out (absence is still judged only if the period that just ended was active).

Because at least `min_voting_stakes` (16 on mainnet and testnet, 3 on regtest) stay in, an active period's snapshot always holds at least 3 stakes and can always produce 3 votes. An active period never has to crawl through the timeout for want of stakes.

`consensus.md` §7, as a guard:

> `pow_issued(H) = 0` when the parent is in force and `c = 0`.

The count limit above makes `c = 0` unreachable while a period is active. The guard keeps the formula total, and is tested on the function itself. (Today `c = 0` takes the "not in force" branch and issues the full subsidy, which was right only while an empty snapshot meant voting was off. `reward.rs`'s comment that `c` is never zero is updated to say why.)

### 2C: ranks capped at the timeout, and late blocks add no work

`consensus.md` §4.6, the admissible ranks:

> the first `min(snapshot size, 5 + floor(min(g, vote_timeout_secs) / vote_step_secs))` ranks are admissible.

That is at most 125 on mainnet, testnet and regtest.

`consensus.md` §4.4, replacing the work exception:

> A block adds no work when `time(block) − time(parent) ≥ vote_timeout_secs` and the parent's voter period can have voters (`voting_possible`), **whatever votes it carries**.

Votes on such a block are still validated, still pay voters, still scale the subsidy and can still cancel. Only their effect on work is gone, so **a block's work is a function of headers alone**.

## Effects

- **Outages.** A near-total staker outage is now a continuous crawl, one block an hour with no PoW subsidy, until stakers return. Before, it gave one fast proof-of-work-only period about every six days.
  - The owner accepted this with 1B (options paper §5 item 4).
  - Below 16 *eligible* stakes, voting is still off and the chain runs on mining alone, as the monetary policy says (`docs/spec/consensus.md`). It no longer gets there through absence.
- **Partial outages** recover more slowly when more than a third of stake is silent. At 10% online, online stake reaches about 15% of the snapshot rather than all of it.
- **Amplification.** On a private branch, a staker with share `s` holds at most about `1.5·s` of the next snapshot (simulated: 5% → 7%, against 68% before).
- **Late blocks' votes.** A late block's votes still pay voters, scale its subsidy and can cancel, but no longer restore its work. A miner's only reason to carry them on a late block is the subsidy, so during an outage seats are judged "timed out" a little more readily. The node's own templates stamp a voted block on a stale tip just under the timeout whenever it still carries 3 votes there, so honest miners keep their work (node policy, `miner.rs`).
- **Honest late blocks** that gathered 3 votes lose their work. That needs the third online stake past rank 119, so under about 3% online, when blocks were mostly zero-work already.
- **Rewards, supply, the start height, the 16-stake rule and finality:** no change.
- **What stays open until finality.** Grinding by a large minority of stake with enough hashrate: about a third of stake with about 1.4× the honest hashrate, a quarter with about 2.3× (options paper §7.3, upper bounds on the cost). Also forks from before stake existed.
- **The project's security promise** ("Until finality exists, block votes mean a rewrite needs majority hashrate and enough stake to vote its own blocks") needs this caveat. Text proposed to the owner, who updates the promise's wording.

## Light clients

`header-v4.md` revision 4 relies on this ADR:
- the stake root's `active` flag carries 1B's "active";
- work comes from headers alone (2B);
- votes replies are bounded at 125 ranks (2A).

## Build (P5-3 stage B, step B1)

**When:** built now, ahead of header v4 (owner: "go ahead with B1, build it now", 2026-10-21). There is no public testnet, so resetting regtest twice costs nothing, the weaknesses in the running rules close now, and the outside reviewer sees built code. The rules don't depend on when a snapshot is fixed, so header v4's timing change (B2) leaves them as they are.

**Effect on existing data:**
- `CHAIN_FORMAT` 7 → 8: regtest and testnet chain data are refused and must be set aside.
- `PROTOCOL_VERSION` 7 → 8: nodes on the old rules don't connect.
- The light client's header store format 2 → 3, because stored work followed the old rule.
- Headers and blocks are unchanged.

**Code:**
- `vote.rs`: `admissible_ranks` cap; absence ordering, both limits, and continuing past a stake that doesn't fit; "active" from the eligible count.
- `validate.rs`: `header_work` without the vote count. `work_needs_votes` disappears.
- `reward.rs`: the `c = 0` case.
- `node/src/chain.rs`: snapshot construction records the eligible count and the stakes left out. The stored `active` flag replaces `Snapshot::voting_active()` (which counts stakes after absence) at every caller: `chain.rs` (both uses) and `miner.rs`, whose admissible-rank count must also come from a snapshot that is active. Under `header-v4.md`'s timing, periods before `voting_start_height` commit non-empty sets with `active = 0`, so any caller left counting stakes would start voting early on testnet or mainnet.

**Tests:**
- 1A: a regtest zero-stake attacker times out a whole period on a private branch; the next period is still active, and every attacker block is zero-work or invalid.
- 1B:
  - a property test that the weight left out is at most a third, with a deterministic order;
  - a regtest attacker with 10% of stake holds at most 15% after a timed-out period;
  - vectors for the ordering, including a large stake that doesn't fit followed by small ones that do (the walk continues), and the count limit stopping removals;
  - a late child carrying 3 votes doesn't make its parent's seats timed out.
  - a period that just ended active, followed by one that isn't: nothing is left out.
- 2A: rank 125 is refused at a 10-hour gap, and 125 ranks are admissible at 3,600 s and at 36,000 s.
- 2B:
  - `validate.rs`'s work table row `(timeout × 5, 5 votes)` flips to zero work;
  - a property test that work depends only on headers;
  - a late block with 3 backup votes doesn't outweigh an on-time sibling.
- The outage test `a_near_total_staker_outage_keeps_the_chain_moving_and_the_epoch_end_recovers_it`: the chain keeps moving, but there is no proof-of-work-only period.
- `c = 0`: the reward function issues no PoW subsidy for an in-force parent with `c = 0`; a property test that an active period's snapshot never holds fewer than `min_voting_stakes`.
- Vectors in `tests/vectors/voting.json`, computed by a separate implementation.

**Review:** an independent review, by a reviewer who did not write the code. The outside proof-of-stake reviewer gets this ADR with `header-v4.md` and `finality.md`.

## Review (independent reviewer, 2026-10-20)

Changes to the rule text from the review:
- **The count limit** (medium). Leaving out a third of the weight could leave an active snapshot with 1 or 2 stakes. Every block would then have to wait out the timeout for a whole period: 144 hours on mainnet, and easy to reach on regtest. Absence now stops before the snapshot drops below `min_voting_stakes`.
- **Continue past a stake that doesn't fit** (medium). The first draft stopped at the first stake over the cap. A silent stake with more than a third of the weight, whether in a broad outage or on purpose, then shielded every other absent stake. Both readings are deterministic; continuing removes the shield.
- **"Timed-out seat" pinned** (medium) to the vote count, as `consensus.md` §4.6 and `Attendance::record` define it, so 2B's gap-based meaning doesn't leak into absence.
- **`c = 0` reworded as a guard** (medium). With the count limit it can't happen while a period is active.
- **`voting_active()` and the `reward.rs` comment** named in the build list (low).

Confirmed by the review: 2A's cap is 125 on every network; 2B makes work a function of headers alone, matches `miner.rs` and `validate.rs`, and the length tie-break can't be gamed faster than one block per timeout; the cap's base (eligible weight, attacker included) and judging absence only after an active period are consistent.

