# 0001 — Monetary policy and reward rounding for phase 1

Date: 2026-10-13 · Status: accepted (owner: "go ahead with all of it, use your recommendations")

## Decisions

1. **Monetary policy confirmed as proposed.** 21,000,000 KSTD cap, 8 decimals, 60 s target spacing, halving every 2,102,400 blocks, subsidy split 70% PoW / 30% staking budget.
2. **Initial subsidy is 4.99429223 KSTD** (499,429,223 units) = `floor(cap / (2 × halving interval))`. Total emission lands a few KSTD under the cap (genesis pays nothing and every halving rounds down) and can never exceed it.
3. **Before PoS exists, the 30% staking budget is not issued.** It accrues to the Staking Reserve (a counter in chain state, counted against the cap). It is not paid to miners.
   - Why: paying it to miners would change the emission curve and would have to be clawed back by a hard fork at PoS activation.
4. **Rounding.** All shares round down.
   - 70/30 split: dust goes to the staking budget.
   - 99 / 0.5 / 0.5 coinbase split: `dev = lp = floor(total × 5 / 1000)`; the finder gets `total − dev − lp`, so dust goes to the finder.
5. **The finder must claim exactly their share.** Under-claiming is invalid, so supply always equals the schedule.
6. **Coinbase maturity: 100 blocks** (about 100 minutes).

## Effect on existing chain data

None: no chain existed before this decision.

## Still open

- Min stake and stake age (Open Decision #2).
- How and when the Staking Reserve is released once PoS activates (phase 4).

## Addendum (owner, 2026-11-06): locked

The monetary policy (`docs/spec/consensus.md`) is final for the public testnet and mainnet: no further changes expected. Changing any value now needs the owner's explicit sign-off, as for the Consensus rules, and would be a hard fork (on testnet, a restart).
