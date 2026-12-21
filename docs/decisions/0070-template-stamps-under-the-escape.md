# 0070 — Templates stamp blocks under the cap escape (backdated parents)

Date: 2026-10-22 · Status: accepted (owner: "Backdated parents: A now"). Raised by the separate review of P5-4c (high). Spec: `docs/spec/multi-algo.md` §7, `consensus.md` §4.4. Node policy, not consensus.

## Context

Under the escape's literal wording (ADR 0056, kept on 2026-10-22), a block stamped at least `cap_escape_secs` (600 s) after its parent adds no work. A parent may be stamped as early as the median of the last 11 timestamps plus one second; with one or two algorithms mined, that median runs 11–22 minutes behind real time. A miner who stamps its own block that early makes the next honest block, stamped at real time, an escape with no work, while its own keeps its work: a selfish-mining amplifier.

## Decision

1. **Option A, node policy:** a block template that doesn't need the escape (its algorithm wouldn't break the cap) is stamped at most `parent time + cap_escape_secs − 1`, and still above the median time past. The stale-tip clamp for voted blocks uses the same bound (it was `vote_timeout_secs − 1`, which the escape already zeroes). Pools using `getblocktemplate` get this automatically.
2. Where voting is in force and a block can't carry enough votes by then, the template waits out the vote timeout as before (and that block adds no work).
3. **Before the public testnet** (added to the pre-testnet gate): re-run the simulator with a backdating attacker under this policy, for both escape wordings. If the amplifier still matters under A, the owner reconsiders option B (the alternative wording: only a block that would break the cap must wait, and only it adds no work).

## Consequences

- Honest blocks never lose their work to the escape because of a backdated parent.
- **Block times can trail real time after an idle spell.** When the chain has been quiet for 10 minutes or more, an honest block is still stamped at most 599 s after its parent, so timestamps catch up by at most 599 s per block. Seen first in tests: chains mined quickly from a genesis days in the past stamp every block 599 s apart (tests now build templates relative to the tip). On a live network this happens at launch and on a quiet testnet; wallets show block times that lag until mining catches up, and LWMA sees 599 s gaps where real gaps were longer. Option B would avoid it.
- Tests: `an_honest_block_after_a_backdated_parent_keeps_its_work` (node multi-algo tests); the stale-tip voting test expects `parent + cap_escape_secs − 1` and keeps its work; the late-block test stamps under the escape before and after the voting start.

## Re-run with a backdating attacker (2026-10-22, the pre-testnet gate)

`tools/multialgo-sim/backdate.py` (results in its README). An attacker with a share of the hashrate on every mined algorithm stamps its public blocks at the median time past + 1.

- **The amplifier is gone under option A**, for both wordings: no honest block loses its work, and the attacker's share of counted work equals its share of blocks, on every profile and share tested (10%, 25%, 40%). Under the literal wording without A, it was real: 2% of honest work lost at 10% on four algorithms, 31% at 25% on one, with the attacker's work share up to 1.38× its block share.
- **New finding: option A has a liveness cost under backdating.** Honest stamps can't advance more than 599 s per block, while backdated blocks pull the median back. With one or two algorithms mined and an attacker at 25–40%, the chain's clock falls 2–3 days behind real time, and LWMA, seeing short solve times, slows the chain to 11–33% of its block rate. With three algorithms and 40%, about 5 hours and 87%. With four algorithms (the launch plan, ADR 0066), at most 14 minutes and 97%.
- A catch-up (stamp at real time once the parent trails by more than 30 minutes) bounds the lag but brings the amplifier back on one or two algorithms. Option B's wording has neither cost.
- **Decided (owner, 2026-10-22): keep option A** with the literal wording, and add monitoring: the founder's lane operator, and a node warning, alert when the tip's timestamp trails real time by more than 30 minutes. It relies on ADR 0066's four founder lanes keeping the chain out of the one- and two-algorithm regime. Revisit option B if testnet shows lanes dropping to one or two (B, a consensus change, would have to land before the format freeze).
- **Monitoring built** (`crates/node/src/clock.rs`): the node notes when each new tip reached it against the time it claims. It warns when every one of the last 6 tips trailed real time by more than 30 minutes, all reached it within the last 2 hours (a quiet chain isn't a lagging one), and the lag isn't shrinking (a node catching up on old blocks sees it fall block after block). `getblockchaininfo` reports `clock_lag_secs` and a plain-words entry in `warnings`, which a founder's lane operator alerts on; the node logs once when the lag starts and once when it clears.


## Addendum 2: catching up after a stall (owner, 2026-10-28)

**Seen on testnet:** nobody mined from 2026-10-15 to 2026-10-28. When mining resumed, every block was stamped 599 s after its parent, so 69 blocks moved the chain's clock only 11.5 hours, and every wallet kept calling the chain stuck (its newest block more than 30 minutes old) and paused sending. Catching up the 13 days would have taken about 1,900 blocks.

**Decided:** a template whose tip is more than `STALL_SECS` (1 hour, the vote timeout) behind its own clock is stamped at real time instead of just under the escape (`crates/node/src/miner.rs`). That block adds no work, but fork choice takes it on length (spec section 4.4), and the next block is on time and adds work again. Where voting is in force, nothing changes: with enough votes on hand the block is still stamped under the escape (stamped at real time it would count as timed out, and every committee member it didn't carry would sit out the next period), and without them it waits out the timeout as before.

**What it costs:** the re-run above found that a catch-up at 30 minutes brings the amplifier back with one or two algorithms mined, where a backdating attacker holds the clock days behind. With four algorithms mined (the launch plan, ADR 0066) the attacker holds it back at most 14 minutes, under the hour, so honest blocks are never pushed into the catch-up there. The one- and two-algorithm regime is the one this ADR already has the owner revisit (option B). The 14 minutes come from the run without a catch-up; a one-hour catch-up wasn't simulated.

A second cost, found by the separate review (2026-10-28): until the catch-up block has a block on top, a sibling stamped under the escape adds work and beats it, and while it has only one, a private pair of 599 s blocks reorgs both. So after a stall, a miner on the old policy, or an attacker, wins the first block race once, without any backdating. It is bounded to stall recovery, and the chain keeps moving either way.

Test: `after_a_stall_the_block_is_stamped_at_real_time` (node voting tests); the late-block test checks that a tip exactly `STALL_SECS` old is still stamped under the escape.

## Addendum 3: revisit triggered, option A reaffirmed (owner, 2026-11-06)

Testnet dropped to two mined lanes (KawPow about 75%, RandomX about 25%; no SHA-256 or Scrypt), the condition this ADR set for reconsidering option B. The owner reaffirms option A for good: B is not built, and the testnet restart carries only the burns-wait change (ADR 0109), not a change to the escape wording.

A's liveness cost bites only in the one- and two-lane regime under a backdating attacker. On the private testnet the owner controls the miners, so there is no such attacker; the escape (ADR 0056) and the stall catch-up (Addendum 2) keep the chain moving through thin or quiet spells.

The owner is adding a small ASIC to mine a third lane (SHA-256 or Scrypt) on the private testnet for realism, without committing to all four lanes on testnet yet.

A's mainnet safety continues to rest on ADR 0066 (four founder lanes mined at launch), which stays a mainnet launch gate. If a lane can't be kept mined on mainnet, option B returns as a pre-freeze consensus decision, with its own reset cost at that point.
