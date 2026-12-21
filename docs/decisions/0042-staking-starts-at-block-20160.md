# 0042 — Staking starts at block 20,160

Date: 2026-10-18 · Status: built and reviewed. Changes ADR 0036's mainnet height. Owner: "Change the PoS activation height (stake validation height) from ~70,000 to 20,160, so it lands on an epoch boundary (14 epochs × 1,440)", then, after the findings below, "go with your recommendations, keep 20,160, testnet stays 2,016".

## Decision

- **Mainnet `voting_start_height`: 75,000 → 20,160.** 20,160 is 14 epochs of 1,440 and 140 voter periods of 144, so voting is possible from exactly block 20,160 (under 75,000 it started at the next period boundary, 75,024). About 14 days at one block a minute, against about 52.
- **Testnet stays 2,016.** Regtest stays 0.
- Every rule of ADR 0036 is unchanged; only the height moves.

## What was confirmed before the change (code reading, then tests)

1. **The height** was 75,000 (`Params::voting_start_height`, `crates/consensus/src/params.rs`), with voting from 75,024 (`stake::first_voting_height`: the first voter-period boundary at or after it, never in epoch 0). Stated in ADR 0036, `docs/spec/consensus.md` (parameters table), `tests/vectors/voting.json` and the project summary.
2. **Before the start, each block's 30% staking budget goes to the unissued Staking Reserve** (`connect_block`: everything of the subsidy not issued is set aside; with no voters, no staking reward is paid). It counts against the 21M cap, and miners are paid only the 70% PoW share. Nothing else happens to it. At 20,160 the reserve holds about 30,200 KSTD at the start (about 112,000 under 75,000); as ADR 0036 notes, it is drawn only to top stakers up to the 1% floor, which can't happen for about 12 years.
3. **Votes and the 1–35% rate start at the start:** before it every voter snapshot is empty, so no vote is required or paid and the staking pool is never computed. **Finality checkpoints don't exist** (ADR 0018: not adopted, being redesigned), so none is expected before the start or after.
4. **Stake made before the start counts from it** if it is `stake_age` (1,440) blocks old by then: made by block 18,720, it is in the snapshot taken at 20,160. Voting is in force only while at least 16 stakes count (`min_voting_stakes`); until then the chain stays on mining alone.

## The risk, stated and accepted

ADR 0036 chose 75,000 so that voting would start with a wide set of stakers. By block 20,160 only about 70,500 KSTD has been mined (the PoW share); a miner with a quarter of the hashrate is paid about 17,450 of it, of which about 16,100 is mature by 18,720, in time to stake for the start. Sixteen stakes at the 10 KSTD minimum (160 KSTD, about 46 blocks of reward) switch voting on, so **one early miner can switch voting on alone and hold the whole committee from block 20,161.** If it then withholds its votes, every block must wait out the one-hour vote timeout and adds no work, so the chain crawls until other stake counts. The mining-only stretch (SHA-256d only until multi-algorithm mining lands) also shrinks from about 52 days to about 14. Raising `min_voting_stakes` or `min_stake` for mainnet would blunt both; they are part of Open Decision #2 and must be settled before launch.

## Implementation

- `params.rs`: mainnet `voting_start_height: 20_160`.
- `docs/spec/consensus.md`, parameters table; the project summary's staking-start line.
- The wallet's Earn screen text is computed from the node (`voting_starts_at`, `blocks_until_voting`). It now says "stakes **confirmed** by block 18,720": a stake sent while the tip is 18,720 lands in 18,721 and misses the first period.
- No `CHAIN_FORMAT` change: no mainnet chain exists, and testnet and regtest are unchanged.

**Tests:**
- unit (`stake.rs`): on mainnet, voting is possible at 20,160, 20,161 and through its period, not at 20,159; 20,160 is an epoch boundary;
- vectors (`tests/vectors/voting.json`, `activation_boundary_mainnet`): heights 20,159, 20,160 and 20,161 with whether voting is possible, their voter-period start and their epoch; `first_voting_height` mainnet 20,160; the late-block rows moved to the new boundary (parent 20,159 keeps its work at an hour's gap; parent 20,160 loses it without three votes);
- integration (`crates/node/tests/voting.rs`, `voting_starts_at_20160_with_mainnet_staking_numbers`): a regtest chain with mainnet's epochs, voter periods, stake age, 16-stake minimum, halving and start.
  - It mines alone to 20,159, with 18 stakes confirmed at 301, one at exactly 18,720 and one at 18,721.
  - Up to 20,159 nothing is voted on and the staking rate is 0; the reserve equals the sum of every block's staking budget, and the coins minted equal the sum of every block's PoW share (miners got nothing more).
  - At 20,160 voting is in force with the 19 stakes old enough (the one at 18,720 counts, the one at 18,721 doesn't), and block 20,160's own budget went to the reserve too (it carries no votes and pays no staking reward).
  - Its child (20,161) can't be built without votes; with them it is accepted and pays the voters, the reserve growing by less than a block's budget.
  - About two minutes in a debug build. Service nodes and checkpoints don't exist, so ordinary stakes stand in for the first and the second isn't tested.

### Independent review (fixed)

Nothing critical or high. Confirmed: the boundary (voting possible from exactly 20,160; the snapshot taken while connecting 20,160 counts stakes confirmed by 18,720 and not 18,721; block 20,160 carries no votes and 20,161 is the first that must; the first absence check is at 20,304); the late-block rows; the reserve accounting; no `CHAIN_FORMAT` change needed; the figures here; no stale height left outside ADR 0036's history.

Fixed:
- **(Medium)** the test didn't touch the stake-age edge: it now confirms stakes at exactly 18,720 and 18,721, and checks block 20,160 pays no staking reward;
- **(Medium)** the liveness side of the early-capture risk is now stated above (a single miner holding the committee and withholding votes);
- **(Low)** the miner's share figure (99% of the PoW share, and what is mature in time); the Earn screen says "confirmed by"; the test checks miners were paid the PoW share and nothing more; a unit test's name ("at or after").

## Effect on existing chain data

None: no mainnet exists, and the testnet and regtest rules are unchanged.
