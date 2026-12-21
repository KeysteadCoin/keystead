# 0099 — The official pool: PPLNS window, payout threshold and schedule, and who pays a payout's fee

Date: 2026-10-31 · Status: **decided** (owner, 2026-10-31, answering the open questions #52–#54 below). Builds on the merged-mining pool design (`docs/design/merged-mining-pool.md` §3.2: PPLNS, one window per coin, a minimum payout per coin), the owner's answer to Open Decision #18, the merged-mining pool (same section: plain-words terms, a manual payout below the threshold, forfeiture), and the official pool's 1% fee (0.5% dev fund, 0.5% LP fund; §3.1). Plan: `docs/plans/pool-payouts.md`. Applies to the KSTD lanes of `crates/pool`; the merged coins get their own numbers when their adapters are built.

## Decisions

1. **The PPLNS window (#52): 2× the block's difficulty.** A found block pays the shares of its own lane (RandomX and KawPow apart) reaching back twice the block's difficulty in share work. Long enough that pool-hopping doesn't pay; a new miner is paid within about two blocks' worth of work. `crates/pool`: `server::DEFAULT_WINDOW_FACTOR = 2` (`kstd-pool serve --window-factor` still overrides it for tests).
2. **Payout threshold and schedule (#53): 10 KSTD, paid in one batch every 6 hours, on testnet.** A miner owed less waits for the next batch it reaches the threshold in; a manual payout below it on request, when it covers its own fee (Open Decision #18's answer, `docs/design/merged-mining-pool.md` §3.2). The terms are shown in plain words before anyone mines (the Mine screen's "Min payout" comes from the pool's stats). **Revisit before mainnet** with real fees. `crates/pool`: `ledger::DEFAULT_THRESHOLD` (10 KSTD), `PAYOUT_EVERY` (6 hours).
3. **A payout's network fee (#54): each miner's output pays its share of it, by amount, never the funds' 1%.** A batch's fee is split over the miners' outputs in proportion to their amounts, each part rounded up, so the transaction's fee is their sum; the dev and LP fund outputs pay none, so the 0.5% / 0.5% stays exact. `crates/pool`: `PayoutPlan::with_fee`.

## What stays the owner's

Signing and sending a payout (the pool's payout key, reconciliation, forfeiture) are still plan only (`docs/plans/pool-payouts.md`). The pool builds an **unsigned** plan and records it so the same balances can't be planned or marked paid twice (`kstd-pool plan` reserves them, `kstd-pool paid` and `kstd-pool release` settle the reservation); nothing in `crates/pool` holds or uses a key. Mainnet stays refused until payouts and trigger 2's review are done (pool balances are custody, Open Decision #18's answer; `docs/design/merged-mining-pool.md` §3.2, `docs/plans/pool-payouts.md`).

## Addendum (owner, 2026-11-19)

The testnet schedule is now **every 3 hours**, and automatic: `tools/seed-node/kstd-payout.timer` runs `payout-auto.sh` on the pool server, which signs with the pool's hot payout key (test networks only; kstd-pool refuses the key on mainnet). One round records last round's batch once it is in a block, then plans and pays, merging the smallest coins first when a batch would need more than 500 (`kstd-pool consolidate`; its network fee is charged to the miners' balances by amount, as a batch's is under #3, never to the funds). Anything else unexpected stops the round for a person. Mainnet payouts stayed refused as above until 2026-12-16 (replaced: see the mainnet line below and ADR 0105's addendum).

**Mainnet (owner, 2026-12-16):** the official pool pays every hour at 10 KSTD, 0.001 BTC and 0.01 LTC; see ADR 0105's addendum of 2026-12-16. The testnet schedule above is unchanged.
