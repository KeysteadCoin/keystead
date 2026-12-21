# 0009 — Staking rewards, suspension and absent stakes (phase 4, stage 3)

> The ⚠ choices below were confirmed in ADR 0017. ADR 0017 also **removes suspension**, pays only committee votes, scales the miner's subsidy by votes carried, and raises the absence bar to 4 seats.

Date: 2026-10-13 · Status: implemented; the choices marked ⚠ need the owner's confirmation

Full rules: `docs/spec/consensus.md` §4.6 (suspension, absence) and §4.7 (rewards). Vectors: `tests/vectors/staking_rewards.json`.

## What was built

- **Rewards are paid to votes.** The block that carries votes on its parent pays each carried vote, in its coinbase, straight to that stake's `reward_lock`. A stake that does not vote earns nothing for that block.
- **The rate.** Per block: `pool = staking budget`, clamped so that the voter set as a whole earns between 1% and 35% a year on the **gross** reward. Below 1% the pool is topped up from the Staking Reserve while it lasts. The voter set's total is fixed for the epoch (its snapshot), so the rate in effect changes once per epoch, as the monetary policy then asked.
- **The funds' share.** Every vote's reward pays 0.5% to the dev fund and 0.5% to the liquidity pool, added to coinbase outputs 0 and 1. The staker gets the rest (99%, with the rounding dust).
- **Accounting.** What a block does not pay out stays in the Staking Reserve; a top-up draws on it. `minted + reserve` still grows by exactly the subsidy every block.
- **Suspension.** After 3 timed-out blocks in one epoch, the rest of that epoch runs without votes at full speed (no rewards either). Before this, absent stakers could hold the chain to one block an hour for the whole epoch.
- **Absent stakes sit out an epoch.** A stake that sat on at least 2 committees in an epoch and had no vote carried in any of them is left out of the next epoch's voter set, then returns the epoch after.
- **Node, miner and RPC:** block templates pay the voters they carry; `getstakeinfo` reports the current rate.
- **Wallet and app:** reward payments show as "Staking reward"; the staking screen and the always-visible strip show the current rate and what the wallet's stakes have earned.

Together, suspension and absence close the open problem recorded in ADR 0008: absent stakers can now slow at most 3 blocks per epoch, and are then out for a full epoch.

## ⚠ Choices that need confirmation

1. **Each vote earns a fixed fifth of the pool, not an even split of it.** The project summary said "each block's staking budget is split evenly among the stakers who vote in it". Taken literally, 3 voters would share the whole pool, so every stake that stays offline *raises* the pay of the ones that vote, and a miner who leaves out other people's votes raises the pay of their own stakes. With a fixed fifth, carrying a vote never costs anyone else, and the unpaid part stays unissued in the reserve. The cost: the 35% ceiling is reached only by stake that votes in every one of its seats. **Recommendation: keep the fixed fifth.**
2. **Rejecting votes are paid too.** The vote is the service; paying only approvals would reward rubber-stamping.
3. **A cancelled block's voter rewards are cancelled with it.** Its whole coinbase is voided (ADR 0008), so the rewards for the votes it carried go too, and return to the reserve. The voters did nothing wrong, but the alternative would be a coinbase that is half valid, which ADR 0008 already ruled out for the fund outputs.
4. **The suspension and absence numbers** (3 timeouts, 2 seats) are mine. Both are parameters (`timeouts_before_suspension`, `absence_min_slots`).

## Settled by the owner

- The 1%–35% clamp applies to the **gross** reward (Open Decision 11, first half; answered when stage 1 was approved). The staker receives 99% of it.

## Effect on existing chain data

Stored chain state changed: every block now has a timeout record, and undo data carries the staking payouts. Chain data now records a format number (2), and older data is refused with a clear "older version" error instead of being misread. The wallet app sets an outdated regtest chain aside and starts fresh, as it already did for a wrong genesis. A command-line node needs its `./data/regtest` moved aside by hand. The wallet database moved to schema 3 and rescans once. No testnet or mainnet data exists yet.

## Known limits

- **Too few stakes after removing the absent ones switches voting off for that epoch.** For example, if most of the network's stake is offline, the next epoch may have fewer than 16 eligible stakes. No one is voted on or paid then. It recovers automatically the epoch after.
- **Rewards are only as live as the wallet.** A stake whose wallet is closed misses its seats, earns nothing for them and, if it misses every seat in an epoch, sits out the next. The app says "keep the app open", and vote delegation (a later phase) is the real fix.
- **The wallet tells a reward from a mining payout by its position in the coinbase.** It labels a payment "Staking reward" only when every output it received sits in the reward slots. A block the wallet both found and voted on shows as "Mined", but its reward coins still count toward "rewards earned".
