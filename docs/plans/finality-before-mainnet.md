# Assessment: finality's outside review and mainnet

Status: **assessment only** (2026-11-04); no change made. For the mainnet
launch gate "finality's outside review, or a written acceptance of the risk"
(the acceptance is `docs/launch/finality-risk-acceptance.md`).

## The question

ADR 0085 moved finality's outside proof-of-stake review to after launch
(trigger 1: the dev fund can pay, 1,000 active wallets, or 12 months).
Finality is built (`docs/spec/finality.md` revision 8; ADRs 0018, 0076–0080;
`crates/consensus/src/ffg_state.rs`, `crates/node/src/finality.rs`,
`crates/node/src/evidence.rs`). The format freezes at the public testnet
(ADRs 0017, 0053, 0081). Can the risky parts wait for a soft fork, and if
not, what is the cheapest way to get an outside look before genesis?

## Short answer

- **Turning burns or finality on after launch is a hard fork**, whichever way
  it is done. Turning them *off* after launch is a soft fork. The asymmetry
  decides most of this.
- **Mainnet finality is naturally off for the first one to several months**
  (`min_ffg_weight` 100,000 KSTD). That does not defer the review: the
  registry, queues, the Unbonding withdrawal rule and burns run from genesis,
  and their state is committed in every header. Any finding is a hard fork
  from block 0.
- **Recommendation:** a paid, spec-only design review by one independent
  proof-of-stake researcher, scoped to the Keystead deviations from Ethereum,
  done before mainnet genesis. Estimated $8,000–$20,000. Details in the last
  section.

## 1. Can burns, or finality, be switched on later by soft fork?

A soft fork may only make fewer blocks valid. Old nodes must still accept
every block new nodes accept, and must compute the same commitments.

### What the format already carries

| Item | Where | Effect on the question |
|---|---|---|
| `attestations` and `evidence` lists in every block | `finality.md` §3 (block format); `consensus.md` §4 | Already valid fields. No new field is needed to carry evidence. |
| Attestations and evidence merkle leaves, present even when empty | `finality.md` §3 | Placement fixed; a light client can't be shown a hidden leaf. |
| Stake output `ffg_key:48 \| deposit_sig:96` | `finality.md` §2 | Every stake is a finality validator from genesis. |
| Stake root v3 with `ffg:32`, the finality state at the snapshot point | `finality.md` §14; `consensus.md` §4.10 (line 501–503) | Committed by every header, checked by full nodes (`consensus.md` §4.3 rule 9, line 485). |
| `ffg_state` holds `on`, `ever_on`, justification, `finalized`, `burned`, the credits, and the `validators`, `stakes`, `unbonding`, `proven`, `banned` lists | `finality.md` §14 | Any change in how this state evolves changes the committed root. |

### Case A: evidence invalid at launch, valid (and burning) later

- Old nodes would refuse every block carrying evidence. A block old nodes
  refuse but new nodes accept is a **loosening: a hard fork**.
- Even if old nodes accepted the block, the burn changes `burned`, `banned`,
  the `stakes` and `unbonding` lists, and §5's weights. New nodes' `ffg` root
  differs from old nodes', so old nodes refuse the header. **Hard fork again.**

### Case B: evidence accepted at launch but burning nothing, burns later

- Making burned coins unspendable is, on its own, a restriction. But the burn
  is part of the committed state transition, so the roots diverge as in case
  A. **Hard fork.**
- A soft-fork shape exists in theory, the way `header-v4.md` §1 (lines 62–66)
  routes "stakes removed without a spend" through the block extension area:
  keep the old `ffg` state exactly as old nodes compute it, put a second
  "banned keys" commitment in an extension, and add new rules that a banned
  key's stakes can't be spent, can't block-vote and can't attest.
  - The burned weight then stays in the old state's totals forever (its stakes
    are never spent, so never exit). Old §5 counts it in the denominator
    while it can no longer attest: a large burn stalls finality until the
    leak shrinks it, then recovery restores it, and it can stall again (§6).
  - `burned` and circulating supply (§8, `consensus.md` §6) would be wrong in
    the committed state. Two finality states, one committed and one not, is
    more unreviewed consensus code, not less.
  - It also needs ADR 0053's "before the first deployment" items (deployment
    state along each block's own ancestry, a state-table vector), not built.
  - **Not practical.** It costs more than a hard fork and is harder to review.

### Case C: finality entirely off at launch (an unreachable `min_ffg_weight`), on later

- Raising the bar back changes `on` (`ffg_state.rs:1090–1105`), so the root
  differs: **hard fork**. Fork choice also changes, from work to justification
  first (§9 rule 3), which splits old and new nodes whenever they disagree.
- "Off" doesn't remove much code from consensus. While off (§2): the registry
  still runs in bootstrap mode, the queues and churn still apply, dormancy is
  still counted, the Unbonding `withdrawable_epoch` rule (owner decision D2)
  applies "in every mode", and evidence still burns.

### The reverse direction is a soft fork

Making evidence invalid, or attestations invalid, after launch only removes
blocks. Old nodes see a chain with no evidence (or no attestations) and
compute the same state. So an **emergency kill switch is a soft fork**:
"blocks carrying evidence are invalid from height H". Two limits:
- through ADR 0053 signalling it takes at least one 10,080-block window
  (a week) plus `min_active`: too slow for an emergency. In practice it would
  be a flag-day release enforced by hashrate majority;
- it can't undo a burn that already happened. Undoing one is a hard fork.

### Burns are live from the first stake, not from the first finalisation

`apply_evidence` (`ffg_state.rs:650–715`) never reads `on` or `ever_on`.
Wallets sign while finality is off, since dormancy counts either way (§2). So
the most irreversible harm (a wrong burn, from a consensus bug or a wallet
signing twice; §12 "one signer per key") is possible from launch day, while
nothing is yet final for burns to protect.

A pre-freeze option for the reviewer, not a proposal to build now (a
consensus change, needs sign-off): **evidence burns nothing while finality has
never switched on** (`ever_on` false). Votes in epochs where finality is off
are never counted (§5 steps 2–3), so they can't form the supermajority links
that FFG's accountable-safety proof burns for. This is a rule from genesis,
not a fork. It needs checking for the off-again periods after `ever_on`, and
for §9's launch window.

### How long the natural delay lasts

Finality switches on once at least 16 validators and 100,000 KSTD of active
amount hold for 8 epochs (§2, `params.rs:199–219`). Supply grows by about
**5,034 KSTD a day** from mining (4.994 × 70% × 1,440 blocks). The 30% staking
budget adds little: it goes to the Staking Reserve before block 20,160, and
after that payouts are capped at 35% APR of what is staked (about 96 KSTD a day
on 100,000 staked).

| Share of supply staked with finality keys | Supply needed | Finality on, roughly |
|---|---|---|
| 100% | 100,000 | day 21 |
| 50% | 200,000 | day 41 |
| 30% | 333,000 | day 67 |
| 20% | 500,000 | day 100 |
| 10% | 1,000,000 | day 200 |

Plus about a day of stake age and a few hours of activation and hysteresis.
The founder's own mining (ADR 0066) could bring it forward to about day 21–40,
but only by making the founder most of the finality weight: over a third can
stall finality alone, and over two-thirds can finalise alone. That should be
published if it happens.

**What the delay buys:** a window where a hard fork is cheaper. Nothing is
final, few people hold coins, and releases already ship often (ADR 0066
decision 5). **What it doesn't buy:** a soft-fork path. Every finding still
needs a hard fork, and every burn in that window is still final.

## 2. What protection remains meanwhile, and what is lost

Until finality first switches on, the chain has (`consensus.md`, PoS
validation of mined blocks; ADRs 0017, 0054, 0056):

| Protection | Holds | Limit |
|---|---|---|
| Block votes from block 20,160 (3 of 5, rejection cancels the body) | A rewrite needs majority hashrate **and** a large minority of stake | By simulation, about a third of the stake with 1.4× honest hashrate, or a quarter with 2.3× (`voting-fixes-options.md` §7.3) |
| Timed-out blocks (1 hour) add no work (ADR 0054) | Hashrate without stake can't out-race the honest chain | Only once voting is in force (at least 16 eligible stakes) |
| Multi-algo 40% cap (ADR 0056) and per-algo LWMA | One hardware class can't dominate | Off until 3 algos each have 10 of the last 100 blocks |
| Founder miners on all four lanes until 20,160 (ADR 0066) | No free empty lane | Operational, not consensus |
| Release checkpoints (assumed checkpoint, §9 rule 2; ADR 0066 decision 5) | Nodes refuse chains that differ at the shipped height | Only as fresh as the last release; nodes that don't update |

**Lost while finality is off:**
- final history, and the "Final" label in the wallet;
- KSTD deposit crediting for the market (ADR 0103 decision 4: the market can't
  open before finality is on);
- the second layer against a large merge-mining pool that also controls a
  minority of stake: until finality, such a pool can rewrite recent history;
- before 20,160, everything above rests on proof of work alone.

**Never acceptable:** finality on with burns off. Without burns, a third of
the weight can equivocate for free and finalise two conflicting histories,
while the wallet says "Final". That is worse than no finality.

## 3. What can't be deferred because of the format freeze

These are in the block, transaction or header formats, or in committed state.
After the freeze, a new field can arrive only through the 64 KiB extension
area (shared by every type, ADR 0053), and any change to how committed state
evolves is a hard fork.

- The Stake output's `ffg_key` and `deposit_sig` (§2), and the
  one-key-per-unstaking-spend rule.
- The block's `attestations` and `evidence` lists and their leaves (§3).
- `VoteData`, `Attestation`, `IndexedVote`, `Evidence` encodings (§3, §8),
  and the signing domains with `fork_version` (§1).
- Stake leaf v3 and stake root v3 with `ffg:32`, and `ffg_state`'s layout:
  every field, including the credits, `wait` and Unbonding `amount` that
  revision 8 and ADR 0078 added (§14).
- The state transition itself: justification thresholds, churn, dormancy
  credits, inactivity, the burn rules. These are not formats, but the root
  commits their result, so they freeze with it.
- Parameters in that transition (`leak_base`, `churn_bp`, `withdrawal_delay`,
  `min_ffg_weight`, and the rest of §11). §11 still says "proposed, for the
  reviewers to tune". Tuning them after mainnet is a hard fork.

The spec's status line already allows one testnet reset if the review changes
the format before mainnet. So the hard deadline is **mainnet genesis**, not
the testnet start.

## 4. Cheapest outside-review routes

The package exists: `docs/review/finality-rev7-to-rev8/` (both revisions, the
diff, and a list of the six places revision 8 departs from Ethereum or from
revision 7). §13 lists eleven open questions.

Costs below are **estimates** from general market knowledge, not quotes.

| Route | What it is | Rough cost | Time | Value |
|---|---|---|---|---|
| **Scoped spec review** by one independent PoS researcher | The `[KSTD]` deviations, §13 items 1, 8, 9, 10 and 11, ADR 0078's bound, fork choice over PoW (§9) | $8,000–$20,000 (about 5–10 days at $1,500–$2,500 a day) | 2–6 weeks including scheduling | High: a named expert reads the whole design |
| Narrow delta review | Only the README's six items and §13 item 8 | $3,000–$8,000 (2–3 days) | 1–3 weeks | Medium: checks the riskiest changes, not the whole |
| Firm design review (consensus-specialist audit firms) | Formal engagement, written report | $30,000–$100,000+ | Booked weeks to months ahead | High, but more than a solo pre-launch project can pay |
| Spec bug bounty | Fixed pool paid per finding, self-run on GitHub | $5,000–$15,000 pool, paid only on findings | Open-ended | Low on its own: an unknown pre-launch project draws few qualified researchers |
| Public request for comment | A focused post on ethresear.ch, the Ethereum R&D Discord, and emails to authors of the Gasper and FFG papers | $0 in cash; owner time | Weeks; replies uncertain | Medium as a supplement; good for narrow questions (§13 items 8 and 9) |
| Model checking (TLA+ or Quint) of §2's churn and dormancy credits | Mechanical check of ADR 0078's bound and the queues | $0 in-house, or a firm's fee | 1–2 weeks of work | Checks one bounded piece, not the design |

Notes:
- A design review does not cover the code. The code audit stays under
  trigger 1's second step (ADR 0085 values, item 1).
- Three internal reviews found design-level problems in earlier rounds,
  including a critical one (ADR 0018) and a high one in revision 8's first
  dormancy fix (ADR 0076 → 0078). Internal review has kept finding real
  issues, which is the case for an outside one.

## 5. Recommendation

**Commission the scoped spec review, before mainnet genesis.** One independent
proof-of-stake researcher, about a week of work, on the existing package,
with the brief limited to the `[KSTD]` choices, §13, and the `ever_on` burn
question in section 1. Post the same questions publicly at the same time, at
no cost, to widen the net.

Why this one:
- Every finding after genesis is a hard fork, even while finality is off.
  Before genesis, the same finding costs one testnet reset.
- It is the only route that both fits a solo budget and puts a qualified
  reader on the whole design. A bounty or a forum post alone may get no
  qualified reader at all.
- It doesn't need the dev fund, which is why ADR 0085 deferred it; it needs
  the owner to fund it once, in the low tens of thousands at most.

If that can't be funded before genesis:
1. Post the public request for comment now, and commission the review to
   start at launch and finish before finality first switches on (section 1's
   table: likely 1–3 months). A hard fork in that window is the cheapest one
   mainnet will ever have.
2. Decide the `ever_on` burn rule before the freeze, with an internal
   independent review, so a wrong burn can't happen before the outside
   review lands.
3. Record the rest as a written acceptance of the risk for that launch
   gate, naming a flag-day soft fork that makes evidence invalid as the
   emergency switch.
