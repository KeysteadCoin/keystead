# 0010 — Market: a custodial AMM that is also the liquidity pool

Date: 2026-10-14 · Status: design accepted by the owner (the 2026-10-14 liquidity-pool and multi-asset design addenda, marked CONFIRMED, since merged into `docs/design/liquidity-pool-and-market.md`, ADR 0069); nothing implemented. Settles Open Decision #5. Full design: `docs/design/liquidity-pool-and-market.md`.

## Decisions

1. **The liquidity pool is the market.** It is a constant-product AMM (`x × y = k`) run on the custody service's ledger. Trades are ledger entries; coins move on-chain only for deposits and withdrawals, through the existing hot float and cold reserve.
2. **Every pair of supported assets gets its own pool** (21 with seven assets). A router compares direct and two-hop routes, and the quote shows the route chosen. This supersedes the first design's KSTD-only pairs.
3. **Swap fee:** 0.30% per pool hop, split 99% to that pool's depositors, 0.5% dev fund, 0.5% LP. The same split as every other Keystead fee.
4. **Depositor incentives:**
   - a loyalty boost and a fee discount, both of which redistribute fees and cost the project nothing;
   - KSTD bonus rewards, which are built but off behind a flag until a legal review, and change only with the owner's explicit approval.
5. **Protocol-owned liquidity:** the LP fund deposits into the KSTD pairs in scheduled tranches. It withdraws only by a public multisig decision. The dev fund never touches pool liquidity.
6. **KSTD deposits are credited only once a finality checkpoint covers them.** Other assets need a per-chain confirmation depth.
7. **Withdrawals always remain possible.** They follow a 24-hour wait priced at its end. New shares earn fees only after 24 hours. Only a reconciliation mismatch halts withdrawals.
8. **Safety:** a circuit breaker on divergence from external prices (operator safety, not consensus), and proof of reserves plus a Merkle sum tree of liabilities posted on the KSTD chain.
9. **Launch features:** limit and stop orders, charts, P&L and tax export. **Never** margin, leverage, derivatives or lending.
10. AMM and fee math is integer fixed-point only and gets an independent review (`docs/design/engineering-rules.md`, Review).

## Still open

- Every number above: Open Decision #16.
- First assets: #4.
- Cold-reserve form for XMR and ETH/USDC: #3.
- Who decides LP-fund tranches: #7.

## Dependencies found in review

- Finality crediting needs finality checkpoints (Open Decision #12).
- Posting the liabilities root on-chain needs a KSTD data output (Open Decision #13).

## Legal

A custodial exchange is regulated money transmission in most places. It ships only after a legal review, and nothing may make adding KYC later impossible.

## Effect on existing code and chain data

None. Nothing in the market or custody has been built, and no consensus rule changed.
