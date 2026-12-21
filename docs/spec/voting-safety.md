# Keystead consensus: voting safety on private branches

> **Superseded (2026-10-21) by ADR 0054**, which settled the same problems (when voting is active, absence, admissible ranks) differently, and is built. Kept as a record; where it says voting is active "while the snapshot holds at least the minimum", ADR 0054 counts eligible stakes before absence instead.
>
> **Status: DRAFT (revision 2), NOT ADOPTED. Do not implement.** Chosen by the owner on 2026-10-16 ("start the voting-safety slice").
> - **Changes:** `consensus.md` §4.6 (when voting is active, absence, admissible ranks, the signature form) and §8 (parameters).
> - **Comes before** `header-v4.md` revision 3, which builds on it.
> - Revision 2 answers the first independent review (§8). Values marked *(proposed)* need sign-off.
> - **There is one owner decision, in §6.**

## 1. The problem

`consensus.md` §4.6 judges, when each snapshot is fixed, which stakes were **absent** in the period just ended. A stake is absent when no vote of its was carried even though it held either:
- at least `absence_min_slots` (4) committee seats; or
- at least `absence_min_slots_after_timeout` (1) seat on a block whose child carried fewer than 3 votes.

Absent stakes are left out of the new snapshot for one period. Then they return: they weren't voters in that period, so they can't be judged absent at its end (ADR 0017, "Dropped stakes return"). Voting is **active** for a period while its snapshot holds at least `min_voting_stakes` stakes.

**Attack 1 (found 2026-10-16), hashrate with no stake:**
- **The fork.** The attacker forks privately at the start of a period and makes every block wait out the vote timeout. Those blocks add no work, but every committee member gets a timed-out seat with no vote carried.
- **The purge.** The next snapshot leaves out every one of them. It falls below `min_voting_stakes`, so voting becomes inactive.
- **The payoff.** From then on the attacker's blocks need no votes and count full work. Majority hashrate alone, held for about one period (6 days of timestamps), rewrites history.

**Attack 2, hashrate with stake `s`:**
- The same purge leaves out the honest stakes but not the attacker's own, which vote.
- The next snapshot then holds almost only the attacker's stake, so it controls voting with any `s > 0`.

**Attack 3, replayed unstakes:**
- The attacker replays real unstakes from the public chain into its branch, leaves out new stakes, and unstakes its own outputs.
- The snapshot drops below `min_voting_stakes` without absence at all.

**A smaller gap:** after the timeout, the admissible ranks grow without limit. A light client can't be given a bounded proof of the votes.

## 2. Voting, once active, switches off only slowly (changes §4.6)

The cause shared by all three attacks is that voting turns **off** whenever a snapshot is small. That is decided by data a private branch controls.

**New rule.** Voting becomes active for a period when its snapshot holds at least `min_voting_stakes` stakes (unchanged). After that it stays active, whatever the snapshot's size, until either of these happens:

1. **The snapshot is empty.** No committee can be drawn.
2. **`D` consecutive voter periods have passed in which no block carried at least 3 votes.** Count the periods that just ended in which every block's child carried fewer than 3 votes, or which had no blocks. When that count reaches `D`, voting is inactive from the next period. *(proposed: `D = 5`, see §6)*

A period whose voting is inactive becomes active again by the first condition above: a snapshot with at least `min_voting_stakes` stakes. Whether voting is active depends only on the chain (snapshots and carried vote counts), so every node reaches the same answer on every branch.

**What this buys:**
- **Attacks 1 and 3.** A small or shrunken snapshot no longer switches voting off. Only `D` whole periods of no voted blocks do. On a private branch those are `D` periods of timed-out blocks, each adding no work, at least an hour apart. That is at least `D × voter_period` hours of real time (timestamps can't run ahead of the clock by more than `max_future_secs`).
  - For `D = 5` that is 720 hours, 30 days.
  - After it the attacker must still out-work the honest chain's whole span since the fork.
  - Today it is about 6 days, with no work to out-do.
- **Honest total outage** (every staker offline, or keys lost): voting switches off after `D` periods, and the chain returns to full speed and full subsidy. Today that takes one period. Until then, blocks come about hourly with no work and no PoW subsidy (§7 scales it by votes carried), and miners earn fees only.

## 3. Absence is capped (changes §4.6)

Removing stakes stays as it is (non-sticky: a removed stake returns the period after), with a cap.

**Definitions** (from today's `Attendance`):
- `C` is the **candidates**: every stake that would be in the new snapshot before absence is applied. `W` is their total amount.
- `A` is the stakes of `C` that are absent by today's rules, judged over the period just ended.
- A stake's **seats held** are the committee ranks (`0 … min(5, count) − 1`) it drew on that period's blocks.
- Its **timed-out seats** are those of its seats on blocks whose child carried fewer than 3 votes.

**The walk.** Order `A` by seats held (descending), then timed-out seats (descending), then outpoint (ascending). Outpoint order compares `txid` as 32 bytes lexicographically, then `vout` as a number. Starting with an empty **removed** set `R`, walk `A` in that order. Add stake `s` to `R` only if `3 × (amount(R) + amount(s)) ≤ W` *(proposed: at most a third)*. Otherwise skip it and continue.

**Result.** The snapshot is `C` minus `R`.

**Consequences (corrected from revision 1):**
- **The attacker's share is bounded.** An attacker holding stake `s` can push the absent weight it controls to at most `W/3`, so its share of any snapshot is at most `s / (1 − 1/3) = 1.5s`, every period. That share never compounds, because removed stakes return.

  To carry 3 votes per on-time block it must grind block hashes until committees favour it. On-time blocks average about 60 s apart under LWMA, about 7 admissible ranks. So it needs about `1 / P(≥3 of 7 at share 1.5s)` times the honest hashrate:

  | `s` | Snapshot share | P(≥3 of 7) | Hashrate needed |
  |---|---|---|---|
  | 1% | 1.5% | 1.1×10⁻⁴ | about 9,000× |
  | 10% | 15% | 0.074 | about 13.5× |
  | 25% | 37.5% | 0.52 | about 2× |
  | 33% | 50% | 0.77 | about 1.3× |

  Without absence, the boost would be 1×. A smaller cap shrinks it: 1/5 gives 1.25×. Question 2 in §6.
- **Honest outages don't fully clear.** An honest outage of fraction `q` settles at an offline share of about `(q − 1/3)/(2/3)` of each snapshot when `q > 1/3`:
  - a 60% outage settles near 40–45% offline. The online stakes still provide 3 votes within a few ranks, so blocks stay on time;
  - an 80% outage settles near 70% offline. Blocks wait for backups, and some time out.

  Today, absent stakes alternate in and out at full weight, so periods alternate slow and fast. The cap trades that for a steadier, partly-slow state.
- **A single absent stake larger than `W/3`** is never removed. It returns to the committee draws every period, and blocks that draw it wait for backups more often. This is accepted.

## 4. Admissible ranks are capped (changes §4.6)

```
admissible(g) = min(count, 5 + floor(min(g, vote_timeout_secs) / vote_step_secs))
```

That is at most 125 ranks on mainnet, so any carried vote is provable with a bounded proof (`header-v4.md` §4.3 and §5 take this form, with proofs served for every carrier block).

**The cost:** when very few stakes are online, deep backups can no longer rescue a block. Today a miner could wait 2 hours for 245 ranks. With 1% of 1,000 equal stakes online, about 87% of blocks would carry fewer than 3 votes (no work, no PoW subsidy), against about 56% for a miner willing to wait 2 hours today. The bounded proof is worth that.

**Parameter tests:**
- `vote_step_secs ≥ 1`;
- `vote_timeout_secs / vote_step_secs ≤ 1,000`.

## 5. Signatures, stated exactly (changes §4.6's vote rule)

A vote's `sig` is a 64-byte compact ECDSA signature `r ‖ s` on secp256k1:
- `r` and `s` are 32-byte big-endian integers;
- `1 ≤ r < n` and `1 ≤ s ≤ (n − 1)/2` (low-S);
- the message is the 32-byte tagged digest of §4.6, used directly with no further hashing;
- the key is the stake's 33-byte compressed `vote_key`.

This is what the code already enforces (`from_compact` plus `verify_ecdsa`). The spec now states it, as §3.3 already does for its signatures.

## 6. Decisions for the owner (recommendation first)

1. **`D`, how many periods with no voted block before voting switches off (§2).**
   - *Recommended: `D = 5` (about 30 days).*
   - It is the trade-off between two cases that chain data can't tell apart: a real total staker outage, which needs the chain back to full speed, and an attacker's private branch, which needs it to stay slow. A larger `D` makes the attack slower and the honest recovery slower too.
   - Finality checkpoints (ADR 0018) would let a recovery be told apart from an attack. They are the long-term answer.
2. **The absence cap (§3).**
   - *Recommended: one third.* It keeps today's ability to sit out a real minority of absent stake within one period, while bounding an attacker's boost to 1.5×.
   - A fifth (1.25× boost) is safer, but leaves more dead weight after a large honest outage.

## 7. Effect on existing data, and tests

**Effect on existing data:**
- A hard fork of the voting rules from genesis, bundled with `header-v4.md`'s new genesis.
- Regtest and testnet chains are set aside. Nothing on mainnet.
- Regtest tests use larger stake sets: with `min_voting_stakes = 3`, today's three- and four-stake tests barely exercise absence.

**Tests:**
- **Attack 1:** a zero-stake private branch of timed-out blocks. Under today's rules voting goes inactive after one period, and that test must fail once this is in. Under this spec voting stays active for `D` periods, and the branch gains no work throughout.
- **Attack 2:** with `s` = 10%, the attacker's snapshot share never exceeds 15%.
- **Attack 3:** a private branch replaying unstakes down to 2 stakes keeps voting active, with every block timing out.
- **Total outage:** 100% offline, so blocks time out hourly with zero work and zero subsidy. Voting switches off after exactly `D` periods, and the chain resumes at full speed. When stake returns, voting switches on again.
- **Partial outages:** at 20%, 50% and 80%, steady offline shares match §3's model, and blocks keep coming.
- **The cap:** never removes more than `W/3`. Order ties are broken by outpoint. Rebuilds are deterministic across reorganisations. An absent stake above `W/3` stays in.
- **Ranks:** the cap below, at and above the timeout; rank 125 refused at any gap.
- **Signatures:** `s = (n − 1)/2` accepted, `(n + 1)/2` refused, plus `r = 0` and `r = n`.
- **Property:** whether voting is active is a function of the branch alone, identical on every node.

## 8. Review history

**Revision 1, first independent review (2026-10-16).** Findings and how revision 2 answers them:

| Finding | Severity | Answer |
|---|---|---|
| The analysis assumed removed stakes stay removed, but they return the next period. The (2/3)^k table, the recovery numbers and two tests were wrong | high | corrected (§3) |
| With a total outage or lost keys, voting was stuck active forever: hourly zero-work, zero-subsidy blocks | high | the `D`-period switch-off (§2) |
| The real bound is per-block grinding at a 1.5s share | high | stated with numbers (§3) |
| Replayed unstakes could still make voting inactive | medium | voting no longer switches off by count (§2) |
| An absent stake larger than `W/3` is never removed | medium | accepted, stated (§3) |
| The rank cap gives up work and subsidy at very low participation | medium | stated (§4) |
| The signature form, definitions, outpoint order and regtest test sizes were underspecified | low | fixed (§3, §5, §7) |

**Revision 2, second independent review (2026-10-16).**

Fixed in revision 2:
- the signature form (it matches the code exactly);
- the rank cap and its stated cost;
- the cap walk's determinism;
- the share-bound arithmetic;
- replayed unstakes, for forks shorter than stake turnover;
- no halt is possible.

New or still open:

| Finding | Severity | Issue |
|---|---|---|
| §2's on/off rule has no single reading | critical | Every reading breaks a claim: total-outage recovery never fires, or voting stays off for good, or it oscillates. While voting is off, the chain carries no signal that stake has returned. |
| Any small online stake defeats the `D` switch-off | high | A 0.1–15% online stake keeps the counter resetting, so an 85–99.9% outage runs slow indefinitely. Difficulty falls to the limit, so the whole degraded stretch is cheap for a stakeless attacker to rewrite later. `stake_age` counted in blocks means new stake takes about 60 days to help. |
| "At least `D × voter_period` hours of real time" is false | high | The fork point can be in the past. The real bound is out-working 30 days of honest work: about 7.5 days at 5× the honest hashrate, about 7 hours at 100×, with no stake. Today's attacker must also out-work the honest chain since its fork, so `D = 5` is a 5× increase in required work, not "from nothing to 30 days". |
| Light clients can't tell whether voting is active | high | header-v4 decides it from the root's count. The state must be lagged a period and committed in the root. |
| No reorg resistance during the `D` window | high | Every block adds no work, so fork choice is by length. A CPU attacker stamping exactly 3,600 s apart overtakes after a few hundred blocks: up to 30 days of cheap double-spends. |

Medium and low:
- with a 1–2-stake active snapshot every block times out, with certainty, for 30 days, and the subsidy claim was wrong;
- the outage model ignores seat coverage: with many stakes, absence judges almost nobody;
- this is close to ADR 0017's rejected option B and must say why it differs;
- the grind bound is about 1.7× optimistic with adaptive gaps, and the attacker's share grows with honest churn over a long fork;
- the §2 definitions and cross-document mismatches.

**Status:** four review rounds across three drafts (`multi-algo.md`, `header-v4.md`, this file) keep reaching the same root. Without finality, the stake-voting layer can't tell an honest outage from a private branch, and every rule that trades one for the other leaves a cheap attack or a liveness failure. The owner is asked to decide how to proceed.
