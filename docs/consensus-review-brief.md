# Keystead: brief for an outside consensus review

**Date:** 2026-10-16.

**For:** a reviewer experienced in proof-of-stake and hybrid PoW/PoS consensus.

**From:** the Keystead project. One developer, with AI-assisted design and AI review agents. Nothing in this brief has been reviewed by a human consensus expert yet.

**Status of the chain:** development only, on regtest and testnet. There is no mainnet and no real value at risk. The format can still change freely, including genesis.

## 1. What we ask of you

Keystead is a hybrid chain: proof of work produces blocks, and stake votes on each block, in Decred's style. Four rounds of internal (AI) review across three design drafts keep finding the same root problem.

**Without finality, the stake-voting layer cannot tell an honest staker outage from an attacker's private branch.** Every rule we write to handle one opens a cheap attack or a liveness failure in the other.

Our proposed fix is **finality based on Casper FFG**, drafted in `docs/spec/finality.md` (revision 4, paused for you). Specifically:

1. **Review `finality.md` revision 4.** Is it safe and live as an addition to our existing block voting, and what must change? Its own open items are in its §12b and §13.
2. **Judge whether finality, once in place, makes the voting-layer problems in §4 below acceptable.** If it does, the voting layer could be left close to as it is. If it doesn't, what is the minimum change?
3. **Tell us whether the light-client design in §5** is sound once finality exists, or how it should change.
4. **Tell us whether the multi-algorithm work rule in §6** should wait for finality, and which approach you would take.

Where a question has a known answer in the literature or in a live chain's history, a pointer is as useful to us as a full analysis.

## 2. The chain in one page

The full spec is `docs/spec/consensus.md`. Section numbers below refer to it.

**Proof of work.** SHA-256d today, one block per 60 s, with LWMA difficulty (§5).
- Four algorithms are planned (SHA-256d and Scrypt merge-mined through AuxPoW, RandomX with Monero merge mining, KawPow).
- Their design is unfinished (§6 of this brief).

**Stake.** A stake is a UTXO of a special kind (§3.4).
- It must hold at least 10 KSTD.
- It becomes eligible after `stake_age` = 1,440 blocks.
- Unstaking takes `unbonding_delay` = 1,440 blocks.
- Each stake has a separate `vote_key`.

**Block voting** (§4.6), applied to every block `N`:

| Rule | Detail |
|---|---|
| Voter snapshot | Fixed at the start of each voter period (144 blocks): the eligible stakes, minus "absent" ones (below). |
| Committee | 5 stakes drawn by stake weight, without replacement. The draw is seeded by `hash(N)`, which the miner chooses by mining. |
| Backups | Further ranks become admissible as `N+1`'s timestamp gap grows: `5 + g/30 s`. |
| Votes | `N+1` must carry ≥ 3 valid votes on `N`, unless `g ≥ 3,600 s` (the vote timeout), in which case 0–5 are allowed. |
| Cancellation | ≥ 3 committee rejects cancel `N`'s transactions and coinbase. The block keeps its place. |
| Active | Voting is active when the snapshot holds ≥ 16 stakes. |
| Absence | A stake with no carried vote despite ≥ 4 committee seats in a period, or ≥ 1 seat on a block that timed out, is left out of the next snapshot. It returns the period after. |

**Fork choice** (§4.4):
- most cumulative PoW work, then most blocks, then first seen;
- **a block that waited out the timeout carrying fewer than 3 votes adds no work**, so hashrate without stake can't win by stamping blocks late.

**Rewards** (§4.7, §6, §7):
- the PoW subsidy is scaled by votes carried (`v/5`);
- voters are paid per committee vote, within a 1–35% APR clamp;
- the dev fund and liquidity pool take 0.5% each of every reward path.

**Finality:** (2026-10-24) Casper FFG, `finality.md` revision 8, built for the public testnet and adopted into `consensus.md` §4.8; the one-round checkpoint draft that stood there was found unsafe and removed.

**Light wallet** (ADR 0034): headers, BIP158-style filters committed in the header, and votes proven against the header with a merkle branch. It can't check that a vote's stake is genuinely in the committee, because no header commits to the stake set.

## 3. Security goal (as first stated; restated in ADR 0018 and `docs/spec/finality.md`)

> To rewrite the chain, an attacker would need majority hashrate **and** majority stake.

With finality (ADR 0018 / `finality.md`), the goal is restated as:
- **final history** can't be reverted unless a third of finality stake provably double-signs and is burned;
- **recent history** can be reorganised by two-thirds of finality stake, or by majority hashrate.

## 4. What our reviews found in the voting layer

### 4.1 Absence lets hashrate alone switch voting off (affects full nodes today)

**The attack.**
1. An attacker with hashrate and **no stake** forks privately at a period start.
2. It makes every block wait out the vote timeout. Those blocks add no work, and every committee member gets a timed-out seat with no vote carried.
3. The next snapshot drops all of them as absent, so it holds fewer than 16 stakes and voting becomes inactive.
4. From then on, the attacker's blocks need no votes and count full work.

**The cost:** it must out-work the honest chain from the fork point, plus one period. That requires no stake at all, contrary to §3's goal.

### 4.2 Our attempted fix and why it fails (`docs/spec/voting-safety.md`, revision 2)

**The fix:**
- cap absence at a third of the snapshot's weight per period;
- stop switching voting off by snapshot size;
- switch it off only after `D` = 5 consecutive periods with no block carrying ≥ 3 votes;
- cap admissible ranks at `5 + min(g, timeout)/30`.

**Its second review found:**
- **The switch-back-on rule has no consistent definition.** While voting is off the chain carries no signal that stakers have returned.
- **Any small honest online minority keeps resetting the `D` counter.** An 85–99.9% outage then runs at about one block per 45–60 minutes indefinitely. Difficulty falls to its minimum meanwhile, so that whole stretch is cheap to rewrite later.
- **Forking from the past defeats the `D` periods.** The bound becomes "out-work 30 days of honest work", for example about 7.5 days at 5× honest hashrate, with no stake.
- **During the `D` window there is no reorganisation resistance.** Every block adds no work, so fork choice falls back to length, and a CPU attacker can overtake.
- **The absence cap bounds an attacker's snapshot share at 1.5× its real stake, held indefinitely.** Committees can be ground through the block hash, so the required hashrate is about `1/P(≥3 of 7 at share 1.5s)` times honest:

  | Attacker stake | Required hashrate |
  |---|---|
  | 10% | about 13× (about 7–8× with adaptive timestamps) |
  | 25% | about 2× |

**Our conclusion:** the voting layer alone can't separate "honest outage" from "private branch". Only finality (an accountable two-thirds of stake) can.

### 4.3 Committee grinding (inherent)

The committee for `N` is drawn from `hash(N)`, which the miner grinds. Weighted draws without replacement give an attacker with share `x` the probability `P(≥3 of k)` per attempt. Here `k` is about 7 admissible ranks at 60 s gaps. This is Decred-like, but Decred draws from tickets bought in advance, at a price.

**Question for you:** how much does finality make this matter, and should the seed change (for example, the hash of `N−k`, or a VRF)?

## 5. Light-client design (`docs/spec/header-v4.md`, revision 2)

**The design:**
- each header commits to a Merkle **sum** tree of the **next** voter period's stake snapshot, with snapshots now fixed one period earlier;
- the light client checks every vote's committee seat and signature against the root of the period it belongs to;
- it applies the full-node per-block vote rule;
- it accepts the next root once a block of the period passes.

**Its review found:**
- **A forged root needs one period of minority stake** (with grinding) against a light client, against two periods against a full node.
- **An inactive voting period anchors all later roots to proof of work only,** until a release ships a newer checkpoint.
- **A heavier branch whose votes never arrive can stall the client.**
- **Timed-out blocks that do carry ≥ 3 votes need the rank cap** to be provable.

**Our proposal:** once finality exists, light clients follow finality (sync-committee or checkpoint style) and use the stake root for per-block checks within the unfinalised tail.

**Question for you:** is that the right shape, and does the stake root still earn its place?

## 6. Multi-algorithm work rule (`docs/spec/multi-algo.md`, revision 2)

**Planned:** four algorithms each targeting 25% of blocks, per-algorithm LWMA, and a 40% cap per algorithm in the last 100 blocks.

**Two reviews found:**
- **A geometric mean of the algorithms' current work, DigiByte-style, is inflatable.** One algorithm's difficulty can be raised by a burst, or inflated by never-mined algorithms sitting at their limits.
- **Leaving inactive algorithms out of the mean is worse.** A private branch running one algorithm then counts raw single-algorithm work.
- **A single cheap block on a dormant algorithm cuts the honest chain's counted work about 870×.**
- **The cap can halt the chain** if algorithms leave. Adding a timestamp escape fixes the halt but carries an attacker past the cap.

**Question for you:** with finality bounding reorganisation depth, is a simpler rule acceptable? For example, per-algorithm work normalised by a long-window reference, or plain block count weighted by finality. Or would you advise fewer algorithms?

## 7. Documents, in reading order

| Document | What it is |
|---|---|
| `docs/spec/consensus.md` | Current rules (§4.4 fork choice, §4.6 voting, §4.7 rewards, §5 LWMA, §6–7 emission and coinbase) |
| `docs/spec/finality.md` revision 4 and ADR 0018 | The proposed fix, with its own §12b and §13 open items |
| `docs/spec/voting-safety.md` | Section 4 above, with both reviews |
| `docs/spec/header-v4.md` | Section 5 above, with both reviews |
| `docs/spec/multi-algo.md` | Section 6 above, with both reviews |
| ADR 0008, 0009, 0017 | Why the voting rules are as they are; rejected alternatives |
| ADR 0034 | The light wallet and its stated limit |
| `crates/consensus/src/vote.rs`, `crates/node/src/chain.rs` | The implementation of §4.6 |

## 8. Constraints the design must respect

These are owner-settled. They can be challenged, but say so explicitly.

- **No premine.**
- **0.5% dev fund and 0.5% liquidity pool on every reward path,** enforced in consensus.
- **APR clamped to 1–35%.**
- **Integer math only.** Consensus output identical on every platform.
- **No slashing of principal in v1.** The finality draft (owner decision D1) burns stake only for provable equivocation.
- **Desktop stakers run the wallet only while it is open.** Delegation of voting rights (never funds) to service nodes comes later.
