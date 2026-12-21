# Voting fixes: options (P5-2)

> **Status: DECIDED (2026-10-20): 1B + 2C, with absence capped at a third of the eligible weight (a fixed rule in ADR 0054, not a parameter).** Owner: "go with §4.7 and 1B + 2C". Recorded in ADR 0054, which holds the rule text; built in P5-3 stage B (B1). This paper stays as the record of the options and the simulation.

**Why this exists.** The second review of `docs/spec/header-v4.md` (§9, revision 2) found that the remaining problems are not light-client problems. They come from how stake voting behaves on a **private branch**, and they affect full nodes today. `header-v4.md` revision 3 and `multi-algo.md` revision 3 both wait on the owner's choice here. This paper covers:

1. absence can switch voting off on a private branch, after which blocks count full work with no stake;
2. after a vote timeout, the admissible backup ranks grow without bound, and a timed-out block that still carries 3 votes counts full work;
3. briefly, what 1 and 2 change for the light client's root custody.

All figures are mainnet: `voter_period` 144, `vote_step_secs` 30, `vote_timeout_secs` 3,600, `max_future_secs` 360, `min_voting_stakes` 16, `absence_min_slots` 4, `absence_min_slots_after_timeout` 1 (`consensus.md` §8; `crates/consensus/src/params.rs:174-181`).

---

## 0. The rules as built

| Rule | Spec | Code |
|---|---|---|
| A block adds no work if it carries fewer than 3 votes and was stamped ≥ 3,600 s after its parent, and the parent's period can have voters (height ≥ `voting_start_height`, past epoch 0). Votes ≥ 3 → full work at any gap. | §4.4 | `consensus/src/validate.rs:427-454` (`header_work`, `work_needs_votes`) |
| Admissible ranks: `min(snapshot size, 5 + floor(g / 30))`, `g` = gap between the two header timestamps. **No upper bound.** | §4.6 | `consensus/src/vote.rs:302-311` |
| A block needs ≥ 3 valid votes unless `g ≥ 3,600`. | §4.6 | `vote.rs:353` |
| Voting is active for a period when its snapshot, **after absent stakes are removed**, holds ≥ 16 stakes. | §4.6 | `vote.rs:179-181`; `node/src/chain.rs:890-892, 990-997` |
| Absence: a snapshot member with no carried vote in the period is left out of the next snapshot if it held ≥ 4 committee seats, or ≥ 1 seat on a block whose child carried < 3 votes. Judged only if voting was active in the period just ended; a left-out stake is not judged in the period it sat out, so it returns the period after. | §4.6 | `vote.rs:274-297`; `chain.rs:897-931` (the early return at `905-907`) |
| PoW subsidy scaled by `min(v, c) / c`, `c = min(5, snapshot size)`; when `c = 0` the **full** subsidy is issued. | §7 | `consensus/src/reward.rs:165-168, 203-214` |

The honest miner keeps blocks under the timeout when voting is inactive (`node/src/miner.rs:71-72`), so honest blocks in an inactive period count full work.

---

## 1. Absence can switch voting off on a private branch

### 1.1 The attack, today

An attacker with hashrate and **no stake** forks privately at the first block `E0` of a period.

1. **Period P0 (144 blocks).** Honest votes never reach a private branch, so the attacker stamps every block 3,600 s after its parent with no votes. Each is valid and adds no work. Timestamps may be at most 360 s ahead of real time, so publishing the branch needs **144 hours (6 days)** of real time. Mining these blocks costs almost nothing.
2. **At `E1`.** Every committee member of P0 sat on a timed-out block and was never carried, so it is absent (the one-seat bar). P0 held 720 committee seats, drawn by weight. A stake holding a fraction `w` of the snapshot gets no seat with probability about `e^(-720·w)` (approximate: it ignores drawing without replacement). The stakes left are the ones never drawn.
3. **Variant A, zero stake.** If fewer than 16 stakes are left, voting is **inactive** for P1. P1's blocks need no votes and count full work. With `N` equal-sized stakes about `N·e^(-720/N)` are left: 0.07 at N = 100, 5.5 at 200, 14 at 250, 27 at 300, 487 at 1,000. So this works when honest stake sits in up to about 250 similar outputs, or in fewer large ones plus a few small ones. That is the likely shape in the first months after voting starts at block 20,160.
4. **Variant B, a handful of stakes (my addition, not in the review).** If enough stakes are left for voting to stay active, the attacker's own stakes are never absent, because it carries its own votes. P1's snapshot is then the attacker's stake plus the honest stakes that were never drawn. With 200 equal honest stakes holding 90% and the attacker holding 10%, about 4% of the honest weight is left, so the attacker holds roughly **70% of P1's snapshot**. It then fills committees and makes on-time, full-work blocks for all of P1. This variant is weaker when honest stake is spread out: with 1,000 equal stakes about half the honest weight is left, and with 10,000 about 93%.
5. **The work race.** P1's 144 blocks must hold more work than the honest chain made since the fork. The attacker can hash P1 from the moment P0 is mined (it is pre-mining, not publishing), and can raise P1's difficulty quickly by stamping P1's blocks close together. LWMA then cuts the target up to about 60× per 60-block window; this is my reading of §5 and has not been measured. So the condition is roughly **attacker hashrate > honest hashrate over the ~6 days**, which a large merge-mining pool can meet.
6. **After P1.** P2's snapshot is full again (absence is skipped after an inactive period, and P0's absentees return), so the attacker publishes at the end of P1. The reorganisation is about **6 days deep**.

This breaks the project's security promise (ADR 0018) that, until finality exists, a rewrite needs "majority hashrate *and* enough stake to vote its own blocks". Variant A needs no stake at all. Variant B needs a few aged 10-KSTD stakes.

**Under header v4's timing** (`header-v4.md` §2: the snapshot is fixed one period earlier), the reduced set governs P2 instead of P1. That takes two timed-out periods, **288 hours (12 days)**, which is still well inside any practical reorg window.

The same mechanism without timeouts is ADR 0018's finding (line 103): an attacker with roughly 33–45% of stake, making on-time blocks with its own backup votes, removes every honest stake through the 4-seat bar. ADR 0018 fixed that for the finality committee by sharing a snapshot across branches. It is still open for block voting.

**Why absence can't simply be made smarter.** On a private branch the attacker writes every block, so any "this stake was silent" evidence written there can be forged. Nothing in a branch's own contents tells an outage on the honest chain apart from a private branch that left honest votes out. Both take the same real time. ADR 0017 already rejected three "exclude for longer" variants for this reason. The options below therefore either **limit what absence can do** or **wait for evidence that can't be forged** (finality).

### 1.2 Options

**1A — Absence can never switch voting off.**
- *Spec change (§4.6):* "Voting is active for a period when at least `min_voting_stakes` stakes are **eligible** at its start, **before** absent stakes are left out. Absent stakes are then left out of the snapshot. A period in which voting is active but whose snapshot is empty, or holds fewer than 3 stakes, can only advance through timed-out blocks." §7 needs a matching edit: "if `c = 0` on a parent in force, `pow_issued = 0`." Without it, `reward.rs:205` issues the full subsidy, and the comment at `reward.rs:127` stops being true.
- *Fixes:* Variant A. A branch can now go PoW-only only through eligibility (fewer than 16 eligible stakes), never through absence.
- *Doesn't fix:* Variant B. On its own, 1A is **not enough**.
- *Liveness in a real outage:* when almost all stake is offline, the chain crawls at one block an hour, with no PoW subsidy, until stakers return. Today the same outage alternates: about 6 days of crawl, then one fast PoW-only period (2.4 hours) if few enough stakes are left, then the absentees return and the crawl resumes (ADR 0017, "Worst case"). The real liveness lost is that one fast period in roughly every six days. In partial outages (≥ about 3% online) absence still works as today.
- *Complexity:* small. A snapshot records its pre-absence eligible count or an `active` flag, and the `c = 0` case is handled.
- *Light clients, rewards, supply:* rewards are unchanged (an empty snapshot gives `S = 0`, so nothing is paid). Supply is unchanged (unissued subsidy goes to the reserve, as for any timed-out block).
- *Start height and the 16-stake rule:* unchanged. Below `voting_start_height` or under 16 eligible stakes, voting is off exactly as now.
- *Finality:* none. Finality draws from its own shared snapshot (ADR 0018).
- *Test:* regtest, zero-stake attacker, fork at a period start, every block timed out for a period. Assert the next period is still in force, every attacker block either has zero work or is invalid, and the honest chain stays active when the branch is revealed. The existing outage test `a_near_total_staker_outage_keeps_the_chain_moving_and_the_epoch_end_recovers_it` changes its third assertion: the chain keeps moving, but there is no PoW-only period.

**1B — 1A plus a cap on how much stake absence removes. (Recommended.)**
- *Spec change (§4.6):* 1A, plus "absent stakes are left out in order of most timed-out seats, then most seats, then outpoint, **only while** the weight left out stays at most `absence_max_share` of the snapshot's total (*proposed: 1/3*); the rest stay in." The `1/3` is a fraction of integer base units: `left_out × 3 ≤ total`. **As decided (ADR 0054, after two reviews):** the cap is a third of the **eligible** weight before absence. A stake that would pass it stays in, and the walk **continues** with the next. The walk also stops removing once only `min_voting_stakes` would remain. ADR 0054 holds the exact text.
- *Fixes:* Variant A, as in 1A. **It bounds Variant B:** an attacker holding a share `s` of a period's snapshot holds at most `s / (1 − 1/3) = 1.5·s` of the next one. It also bounds ADR 0018's non-timeout version (the 4-seat bar on a private branch) the same way. Removed stakes still return the period after, so this effect doesn't add up across periods.
- *Costs:*
  - **Outage liveness, compared with 1A:** a near-total outage is the same crawl; ADR 0017's argument against its rejected option B applies to both. In a partial outage, recovery is slower when more than a third of stake is silent. At 10% online, removing a third of the weight takes online stake to about 15%, and blocks need around 15 extra ranks (about 7–8 minutes) instead of returning to normal speed. A third, ADR-0017-style alternation (removed, back, removed) continues.
  - **Complexity:** small. The ordering must be deterministic, with a fixed tie-break.
  - **Rewards and supply:** unchanged.
  - **Light clients:** none directly.
  - **Start height, the 16-stake rule and finality:** as 1A.
- *Grinding:* `header-v4.md` §4.6 says about a third of stake can grind committees on a private branch. A 1.5× amplification could lower that bar toward roughly 22%. **This is my estimate, not a proof;** the reviewer should model it.
- *Test:* a property test that the weight left out is ≤ `total/3` for random snapshots and attendance, and that the order is deterministic. A regtest attacker holding 10% of stake, with a full timed-out period on a private branch, gets ≤ 15% of the next snapshot and can't produce on-time blocks without grinding. Vectors for the tie-break.

**1C — 1A, with absence (or longer exclusion) judged only from evidence below a final checkpoint.**
- *Spec change:* "Seats count toward absence only for blocks at or below the branch's latest final checkpoint." Later, once that holds, "excluded until the coins move or the stake votes again" becomes safe (ADR 0017's "revisit once finality checkpoints exist").
- *Fixes:* the root cause. A private branch can't finalise without a third of finality stake double-signing (ADR 0018), so its absence evidence counts for nothing.
- *Costs:*
  - It needs finality, which is **paused** for outside review. Until finality ships, 1C is 1A, and Variant B stays open.
  - In a near-total outage, finality stalls too (ADR 0018 line 114). Absence then waits for finality's inactivity leak (`finality.md`: `leak_base`), which at 0% online never completes. That ties the block-voting outage behaviour to finality parameters that aren't settled yet.
  - High complexity: snapshot construction reads final state.
  - Light clients: none beyond finality's own.
- *Test:* a private branch with any number of timed-out periods and no finality changes no snapshot. On the honest chain, absence takes effect once the period is final.

### 1.3 Recommendation

**1B now, and plan 1C as the follow-up once finality is built and reviewed.** 1A alone leaves Variant B open with almost no stake. 1C alone leaves today's chain exposed until finality ships. 1B costs little in the outage case that matters (a near-total outage is a crawl under every safe option), and its cap is a single parameter that 1C can later relax.

**Not fixed by any option:** on a branch forked from before most stake existed (deeper than `stake_age`, i.e. ≥ 1,440 blocks, and mostly in the first weeks after block 20,160), voting is legitimately inactive because fewer than 16 stakes are eligible there. That is the "until finality, stake protection starts only once stake exists" limit. Only finality and the shipped assumed checkpoint answer it.

---

## 2. Backup ranks after a timeout, and timed-out blocks with ≥ 3 votes

### 2.1 Current rule and the problem

- Admissible ranks are `5 + floor(g/30)` with no cap. That is 125 at one hour, 1,205 at ten hours, and the whole snapshot once `g ≥ 30·(size − 5)` (`vote.rs:302-311`).
- A block with `g ≥ 3,600` adds no work **only if it carries fewer than 3 votes** (`validate.rs:434`). With 3 or more it counts full work, and those 3 can be **any** stakes within the admissible ranks.

**Consequences:**
- **Full nodes, safety.** A miner holding any 3 eligible stakes (30 KSTD) can stamp a block late enough to reach its own stakes' ranks and give that block full work. ADR 0017 accepted this as "reorganised by a full-work sibling voted by any 3 snapshot stakes", pending finality. I found **no** way to turn it into a sustained work race. Every such block has a gap of ≥ 3,600 s, LWMA counts solve times only up to 360 s, and each window of such blocks makes difficulty 6× easier, so a branch made of them carries little work. (Under multi-algo, `T = 240` s and the cap is 1,440 s; the argument still holds.) The real risk is a **single full-work block** at a contested point: a sibling of an honest zero-work block during an outage.
- **Light clients.** `header-v4.md` §4.2 and §5 don't check or count these blocks, so light and full nodes can disagree on work (review finding, high).
- **Cost (DoS).** `Snapshot::ranking` is `O(ranks × snapshot)` (`vote.rs:189-220`). The gap is bounded by real time and the median-time rule, so this is not unbounded, but a block a day late at 100,000 stakes means about 3·10⁸ steps to validate.
- **Absence and pay.** A late block with 3 backup votes doesn't count as a timed-out seat (`vote.rs:275`). It also earns its miner 3/5 of the PoW subsidy (`reward.rs:203-214`), so deep backups are worth gathering after a timeout.

### 2.2 Options

**2A — Cap the admissible ranks at the timeout.**
- *Spec change (§4.6):* "the first `min(snapshot size, 5 + floor(min(g, vote_timeout_secs) / vote_step_secs))` ranks are admissible" (at most 125 on mainnet).
- *Fixes:* the unbounded growth, the CPU cost, and `header-v4.md` §5's reply bound (true for every block).
- *Doesn't fix:* any 3 stakes among the first 125 ranks still give a late block full work. With 125 or fewer stakes, that is any 3 stakes at all.
- *Outage cost:* a block whose third online stake is beyond rank 124 can only time out. That happens below about 1–3% online, where it nearly always times out anyway (ADR 0017, "Worst case").
- *Rewards, supply, the start height, the 16-stake rule, finality:* no effect.
- *Light clients:* bounded proofs, but they must still check votes on late blocks.
- *Test:* unit tests that rank 125 is refused at `g` = 10 h and 125 ranks are admissible at `g` = 3,600 and 36,000. A vector row in `tests/vectors/voting.json`.

**2B — A block stamped at or after the timeout adds no work, whatever it carries.**
- *Spec change (§4.4):* "a block adds no work when `time(block) − time(parent) ≥ vote_timeout_secs` and the parent's voter period can have voters." The vote count drops out of the work rule. Votes on such a block are still validated, can still cancel, and still pay voters and scale the subsidy.
- *Fixes:*
  - ADR 0017's accepted "full-work sibling by any 3 stakes";
  - the light-versus-full mismatch: **work becomes a function of headers alone**, so `work_needs_votes` and the light client's vote fetch for work disappear;
  - the single-block contested-point risk above.
- *Costs:* honest late blocks that did gather 3 votes lose their work. That only happens when the third online stake is past about rank 119, which means under about 3% online, when blocks were mostly zero-work already. A tiny bit more of an outage chain becomes reorganisable by a stake-holding attacker's on-time sibling; finality is the planned answer to that, as ADR 0017 already accepts.
- *Rewards and supply:* unchanged.
- *Absence:* unchanged.
- *The start height and the 16-stake rule:* the start-height gating is unchanged. Under 16 eligible stakes, an honest block an hour late was already zero-work (ADR 0017 accepted it), so there is no change.
- *Finality:* consistent with it. Fork choice still orders by justification, then work.
- *Test:* in `validate.rs`'s table (line 739), the row `(timeout × 5, 5 votes, full work)` flips to zero work. A property test that work depends only on headers. A regtest late block with 3 backup votes doesn't outweigh an on-time sibling, and an outage chain still advances by length.

**2C — Both 2A and 2B. (Recommended.)** 2B carries the safety and the light-client simplification. 2A removes the DoS and the "deep backups earn the miner subsidy" incentive, and keeps every vote proof small. Together they are two short rule edits plus a table flip.

### 2.3 Recommendation

**2C.** 2B is the review's "no-work rule" option and closes a risk ADR 0017 accepted only for lack of a cheap fix. 2A costs nothing measurable. 2A alone (the review's other option) leaves the light client checking votes on late blocks, plus the any-3-stakes block.

---

## 3. Light-client root custody (brief)

**What 1B + 2C change for `header-v4.md` revision 3:**
- *"Timed-out blocks carrying ≥ 3 votes mishandled"* (high): **closed** by 2B. Light and full nodes compute identical work from headers; §4.2's second bullet becomes the full-node rule verbatim.
- *`Votes` reply bound* (§5): true for every block under 2A.
- *"Absence forces voting inactive"* (high, pre-existing): **closed** for the zero-stake case by 1A/1B. The light client's "PoW-only" fallback is then reached only by genuine eligibility (< 16 eligible stakes). **It can't see that from the root's `count`**, which is taken after absence (review, high): the root's preimage must carry an `active` flag (`header-v4.md` §3).
- *Amplification into a forged root:* reduced from "nearly all of the next snapshot" to at most 1.5× by 1B.

**What remains for revision 3:**
- "Any 3 admissible votes vouch for a root." On-time blocks still admit up to 124 ranks at a 59-minute gap, so 3 × `min_stake` placed in those ranks (by luck, a small snapshot, or grinding) can vouch for a root.
  - Candidate fixes: only committee votes (ranks 0–4) vouch, and only approves (the review already says rejects must not); or require vouching by several distinct blocks or committee weight across the period.
- The heavier vote-less branch must stay pending rather than freezing the client (review, high).
- PoW-only mode after an inactive period lasts until a shipped checkpoint covers it; state that plainly.
- The depth, offline and checkpoint-age bounds must fit together; regtest `light_max_reorg = 0` is unworkable.
- Signature form (low-S) pinned and the root preimage checked; `Votes` serving as a DoS risk.
- Grinding by about a third of stake (§4.6) stays a property of the voting design until finality.

---

## 4. How the options combine

- **1B + 2C (recommended set).** A zero-stake private branch gets zero work for every block: on-time blocks need committee-range votes it can't produce, late blocks add none whatever they carry, and absence can't switch voting off. A branch with stake share `s` reaches at most `1.5·s` of the next snapshot. What is left is grinding with a sizeable minority of stake plus majority hashrate, and deep forks from before stake existed. Both are finality's job.
- 1A without the cap, plus 2C, still leaves Variant B (a few stakes).
- 1C depends on finality; until then it behaves as 1A.
- **Every set needs:**
  - one consensus change, reset chains (regtest and testnet set aside, `CHAIN_FORMAT` bump; there is no mainnet);
  - an independent review;
  - tests and vectors as listed.

  Shipping with the header-v4 reset avoids a second reset.
- **With header v4's timing,** absence acts a period later, so Variant A/B under today's rules needs 12 days instead of 6. That doesn't change any recommendation, and 1B's cap is applied at the moment the snapshot is fixed (`E`).
- **Outage liveness, overall:** under the recommended set, a near-total staker outage is a continuous crawl at one block per hour with no PoW subsidy, until stakers come back or finality-tied exclusion (1C) exists. Today's alternation gives one fast PoW-only period per ~6 days. I judge that loss small next to closing a zero-stake 6-day reorganisation, but it is the owner's trade-off.

---

## 5. Decisions for the owner (recommendation first)

1. **Absence (problem 1): adopt 1B** (voting stays active whatever absence removes; absence removes at most a third of the snapshot's weight per period), and **plan 1C** (absence judged only below a final checkpoint, then longer exclusion) for when finality ships. Alternatives: 1A only (cheaper, leaves the few-stakes variant open), or 1C only (waits for finality).
2. **`absence_max_share` = 1/3?** Lower means less amplification and slower partial-outage recovery. I have no strong reason for 1/3 over 1/4; the reviewer should model it.
3. **Late blocks (problem 2): adopt 2C** (cap ranks at `5 + vote_timeout/vote_step`, and no work for any block stamped ≥ `vote_timeout_secs` after its parent).
4. **Accept** that a near-total staker outage becomes a continuous one-block-an-hour crawl with no PoW-only relief period until stakers return. This changes the outage behaviour described in ADR 0017 and the project's rules ("Below that the chain runs on mining alone" still holds for eligibility; it no longer happens through absence).
5. **Amend the project's security promise** (ADR 0018) to say what holds before finality even with these fixes: a rewrite needs majority hashrate plus a sizeable minority of stake (grinding), or a fork from before stake existed.
6. **Ship these with the header-v4 chain reset**, and send this paper plus the chosen rule text to the outside PoS reviewer with `finality.md`.

## 6. What I am unsure about

- The survival figures use `e^(-720·w)`, which ignores drawing without replacement and real stake distributions. **Simulated (§7):** for equal stakes they match closely; heavy-tailed stakes leave more stakes but less weight.
- ~~That LWMA lets the attacker concentrate six days of work into one 144-block period.~~ **Simulated (§7): it can't, except near the proof-of-work limit.** The timed-out period itself eases the difficulty.
- ~~The roughly 22% grinding bound under 1B is a guess.~~ **Simulated (§7):** grinding with a share `s` needs a hashrate multiple, tabled there.
- 2B's cost assumes timeouts happen only below about 3% online (ADR 0017's figures). A different stake distribution could move that.
- I haven't checked how 1B's cap interacts with finality's inactivity leak (`finality.md` §leak) beyond noting that they act on different snapshots.

---

## 7. Simulation results (2026-10-20)

`tools/voting-sim/sim.py` re-implements §4.6 (draws, absence) and §5 (LWMA-1, exact integer) from the spec, with mainnet parameters, standard library only and fixed seeds (`python tools/voting-sim/sim.py`, seconds to run). It is analysis, not consensus code. The full output is in `tools/voting-sim/README.md`.

### 7.1 The LWMA ramp (Variant A, zero stake)

The timed-out period's 3,600-second gaps count as 360 s each (LWMA's `6T` clamp), so the difficulty falls by up to 6× per 60 blocks during it. The full-work period then starts low, and even stamped 1 second apart (the steepest LWMA allows) it can raise the difficulty only about 60× per 60 blocks.

| Honest difficulty (as target) | Work 144 blocks can hold, against the honest chain's (today / v4 timing) |
|---|---|
| at the limit | 79× / 40× |
| limit ÷ 16 | 5× / 2.5× |
| limit ÷ 64 | 1.2× / 0.6× |
| limit ÷ 256 | 0.31× / 0.16× |
| limit ÷ 65,536 and harder | below 0.002× |

**So Variant A works only while the honest difficulty is within about 80× of the proof-of-work limit** (about 40× under v4's timing, interpolating the table). On mainnet's SHA-256 limit (difficulty 1) that is a chain with almost no hashrate; testnet's limit is 256× easier still. It is real for a young chain, for testnet, and **for any algorithm whose own difficulty sits near its own limit once multi-algo exists** (P5-4 must check this per algorithm). Repeating the cycle (every other period) doesn't help: each timed-out period eases the difficulty again.

This makes 1A/1B less urgent on a mature chain than §1.1 said, but doesn't remove the need: the protection is an accident of LWMA's clamp, a young chain is exposed, and Variant B (below) doesn't depend on it in the same way.

### 7.2 Absence (one timed-out period)

**Variant A, honest stakes left** (40 trials each; voting switches off below 16):

| Stakes | `e^(-720·w)` estimate | Today | 1B, cap 1/3 |
|---|---|---|---|
| 200 equal | 5.5 | 5.3 (off in 100% of trials) | 134 (never off) |
| 250 equal | 14 | 14.1 (off in 62%) | 167 |
| 300 equal | 27 | 25.6 (never off) | 200 |
| 200 heavy-tailed (Pareto 1.2, ≥ 10 KSTD) | – | 39 (never off) | 180 |

**Variant B, the attacker's share of the next snapshot:**

| Stakes | Attacker 5% | 10% | 20% | 33% |
|---|---|---|---|---|
| 200 equal, today | 68% | 76% | 82% | 84% |
| 200 equal, 1B 1/3 | 7% | 15% | 30% | 49% |
| 1,000 heavy-tailed, today | 16% | 27% | 43% | 59% |
| 1,000 heavy-tailed, 1B 1/3 | 7% | 15% | 30% | 49% |

The 1.5× bound of 1B holds in every case; today's rule amplifies up to 14×. A cap of 1/4 gives about 1.33×. (1B as ADR 0054 decides it: a stake that doesn't fit stays in and the walk continues, and at least 16 stakes stay.)

### 7.3 Grinding (what a stake share buys on a private branch)

With no honest votes, each on-time block needs 3 of the attacker's own votes among its admissible ranks; solved blocks whose draw fails are thrown away. Honest stake: 1,000 heavy-tailed stakes; the attacker's in minimum-size stakes (its best case). Two strategies:
- **Fixed gaps** (`grind`): the best pattern is a steady 60-second gap (7 admissible ranks). Mixing long gaps with 1-second blocks loses more on the short blocks.
- **Adaptive gaps** (`adaptive`, added after review): block `N`'s hash fixes the draw for the votes `N + 1` carries, and the attacker stamps `N + 1` *after* seeing it. It sets the gap just long enough to admit its third stake, and keeps the cheapest outcomes subject to a mean clamped gap of 60 s, LWMA's fixed point. This is stronger, and the true optimum may be stronger still.

| Attacker's share of the governing snapshot | 10% | 15% | 20% | 22% | 25% | 33% | 40% | 50% |
|---|---|---|---|---|---|---|---|---|
| Hashrate needed, fixed gaps (× honest) | 32× | 13.5× | 6.2× | 4.9× | 3.8× | 2.3× | 1.6× | 1.2× |
| **Hashrate needed, adaptive gaps** | **19.6×** | **7.1×** | **3.7×** | **2.9×** | **2.3×** | **1.4×** | **1.1×** | **1.0×** |

**Reading, with 1B:**
- A 15% staker can be amplified to about 22% after one timed-out period. That still needs about 3× the honest hashrate, and the timed-out period's easing (§7.1) works against it too.
- "A third of stake can grind" (`header-v4.md` §4.6) means a third of stake **plus about 1.4× the honest hashrate**, or a quarter plus about 2.3×. These are upper bounds on the cost.
- For a small merge-mined chain, a large SHA-256 pool that doesn't merge-mine Keystead can have that. So finality is still the real answer.

### 7.4 What this changes

- **Recommendations unchanged:** 1B (the amplification table is the strongest argument) and 2C.
- **§1.1's Variant A** is limited to difficulties near the proof-of-work limit. P5-4 must re-check it per algorithm.
- **The security-promise wording (§5 item 5)** can now be concrete: before finality, a rewrite needs majority hashrate and a large minority of stake, for example a third of stake with about 1.5× the honest hashrate, or a quarter with about 2.3× (upper bounds on the cost), or a fork from before stake existed.
- **Not modelled:** adaptive policies that let the difficulty fall and recover, mixed strategies on the timed-out period itself (grinding some on-time blocks into it to hold the difficulty), real stake distributions, and multi-algo work. The outside reviewer should treat these as estimates.

