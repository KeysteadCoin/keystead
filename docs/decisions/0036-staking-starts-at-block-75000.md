# 0036 — Staking starts at block 75,000

Date: 2026-10-16. Status: accepted and built. **Mainnet height changed to 20,160 by ADR 0042;** the rules here are unchanged. Owner: "lets make a change that staking doesnt activate for the first 75k blocks that should give plenty of time to build a user base with coins to stake", then "go with your recommendations".

## Decision

**Stake voting, and with it staking rewards, absence and the committee checks, is possible only in voter periods that start at or after `voting_start_height`.**
- Mainnet: 75,000. Periods are 144 blocks, so voting starts at **block 75,024**, about 52 days after genesis at one block a minute.
- Testnet: 2,016 (a period boundary; about 1.4 days), so staking can be tried there.
- Regtest: 0. Unchanged: voting is possible from the first period after epoch 0.

Before that, every voter snapshot is empty, exactly as epoch 0's always were, so the chain runs on mining alone. From the first such period on, every existing rule applies unchanged, including the 16-stake minimum.

**Why.** A young chain has few stakers. A handful of stakes, 160 KSTD at the 10 KSTD minimum, would be enough to switch voting on, and they are easy to grind or to buy. Waiting lets a user base acquire coins and stake them, so voting starts with a wide set of stakers. The outside consensus review (`docs/consensus-review-brief.md`) found the launch period the weakest. This doesn't fix the attacks in that brief that work at any stake count.

## Recommendations accepted

1. **Coins may be staked before the start.** Their stake age counts, so they vote and earn from the first voting period.
2. **Testnet's start is short (2,016),** so staking can be tested there.
3. **The staking budget stays as designed.** While voting is off, the 30% staking share of each block's subsidy goes to the unissued Staking Reserve. That is about 112,000 KSTD over the 75,000 blocks. It counts against the 21M cap and is drawn only to top stakers up to the 1% floor, so much of it may never be issued. Paying it to miners instead was not chosen, because that would change the 70/30 split.

## What it means

- **The first 52 days are secured by proof of work alone,** SHA-256d only until multi-algorithm mining lands. That hashrate can be rented, so exchanges and services should require more confirmations during this stretch.
- **The wallet's Earn screen** says when staking rewards start ("Staking rewards start at block 75,024, in about N days. You can stake now…").

## Implementation

| Where | What |
|---|---|
| `Params::voting_start_height` | the new parameter |
| `stake::voting_possible` and `stake::first_voting_height` | one statement of the rule |
| `Chain::snapshot_for` and the snapshot taken at a period start | use it in place of the old epoch-0 test |
| `StakingInfo` | gains `voting_starts_at` and `blocks_until_voting` |

**Tests:**
- unit tests for the boundaries on all three networks;
- a node test where three eligible stakes don't switch voting on before a start height of 175 (first voting period 180, against 140 normally). Vote-less blocks are accepted up to 179. Block 180 is in force, and its child can't be built without votes. With them it is accepted and pays the voters.
- a UI test of the start message.

## After the independent review (fixed)

- **The testnet reset is now enforced.** `CHAIN_FORMAT` goes from 4 to 5, so a node refuses chain data written under the old rule (`ChainError::OutdatedData`) instead of silently disagreeing. As before, a stale regtest chain is set aside.
- **The Earn screen is accurate.** It names the block by which coins must be staked to count from the start (`stake_age` blocks before it), and that at least 16 stakes must count. It shows no countdown while the wallet is still catching up.
- **Stronger tests:**
  - per network, voting is possible at the first height and not the one before;
  - a property test that the rule is constant within a voter period (so taking and reading snapshots agree) and that `first_voting_height` is its first height;
  - pinned values in `tests/vectors/voting.json`;
  - app-core asserts the new fields.
- **RPC:** `getstakinginfo` reports `voting_start_height` and `first_voting_height`.
- **The two draft specs** (`header-v4.md`, `multi-algo.md`) note how the rule must be keyed under their timing.
- **The reserve, more precisely.** The 1% floor draws on the reserve only when stake exceeds 100 times the yearly staking budget (78.75M KSTD in era 0, down to 9.8M in era 3). So nothing can be drawn before about year 12, and the roughly 112,400 KSTD is in effect unissued for over a decade.
- **No finality before 75,024 either,** since checkpoints need voting. Until then a shipped assumed checkpoint is the only backstop against deep reorganisations.

**Then decided by the owner ("go with your recommendations"):**
- **Late blocks lose their work only once voting is possible.**
  - The no-work rule for blocks stamped at least `vote_timeout_secs` after their parent (`consensus.md` §4.4) now also requires the parent's voter period to be able to have voters (`stake::voting_possible`).
  - During the 52-day mining-only phase, an honest block found more than an hour after its parent (after hashrate leaves) keeps its full work, and can't be cheaply replaced by a rival stamped earlier.
  - `work_needs_votes`, `header_work` and `counted_work` take the parent's height. The full node and the light client both apply it, from the block index and the header store.
  - `CHAIN_FORMAT` goes to 6, because stored chain work changes for such blocks.
  - Tests:
    - the property test now covers parent heights on both sides of the start;
    - a unit check that a late block below the start adds full work whatever it carries;
    - the light client's late-block test, before and after the start.
- **The spec text** in `consensus.md` §4.4, §4.6 and §8, and the project summary's line, are signed off.

**After that change's review (fixed):**
- **Light header stores carry a format marker** (`STORE_FORMAT` 2). A store written before this, on any network, is refused (`LightError::Outdated`); the app sets it aside and starts a new one.
- **Node policy:** where voting could be in force but isn't (fewer than 16 stakes), the block template stamps a block that would be an hour or more late just under the timeout instead. Such a block can carry no votes, so a true timestamp would only cost it its work, while LWMA counts at most six block times of any gap. This is not consensus: a miner may still stamp the true time, and its block then adds no work, as before.
- **Tests:**
  - a light batch crossing the start (only the header whose parent is at the start is asked about, and `accept` agrees);
  - a node test (an hour-late block whose parent is below the start adds full work, and the template caps the time where voting is possible but not in force);
  - vectors in `tests/vectors/voting.json` (`late_block_counts_mainnet`).

## Effect on existing chain data

- No mainnet exists.
- A testnet chain built before this would disagree from its first voter period after epoch 0 below 2,016, so testnet chains are reset.
- Regtest and testnet node data written before this is refused (`CHAIN_FORMAT` 6; a stale regtest chain is set aside automatically), and so are light-mode header stores.
