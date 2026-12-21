# 0069 — Design addenda reconciled with the current sources

Date: 2026-10-22 · Status: accepted (owner's answers to the "Design addenda against the current sources" list of open questions: "keep current sources on 1–8 and 10–12 (reconciliation stays equality). #9: 'only a reconciliation mismatch, or the announced pre-opening freeze'. #13: keep the 24h fee warm-up; remove it from CHANGES.md's 'Not included' list. Drop 14. Adopt 15–19 (P&L as two lines, never one total), 21, 22. 20: later, not approved. 23, 24: state the dependencies. 25–29: apply the approved CHANGES.md items in docs/design/, and add a 'superseded by docs/design/…' header to LIQUIDITY_POOL.md and MULTI_ASSET_WALLET.md; fund addresses (#28) need my sign-off when built."). Open Decisions #4, #5, #15, #16. Design: `docs/design/liquidity-pool-and-market.md`, `docs/design/multi-asset-wallet.md`.

LP and MAW below are the 2026-10-14 liquidity-pool and multi-asset design addenda, then at the repo root; their content has since been merged into `docs/design/liquidity-pool-and-market.md` and `docs/design/multi-asset-wallet.md`. Nothing here changes consensus.

## Decision

**Conflicts: keep the current source**
1. Pool layout: one pool for every pair, with routing (ADR 0010).
2. Roadmap order: the project roadmap's (phase 8 multi-asset, BTC and LTC first, XMR last; phase 9 market and custody).
3. Local ASIC proxy: solo against the user's own node, or a KSTD-aware pool only; no promised parent-chain income (ADR 0011, ADR 0016 #9).
4. XMR derivation: ADR 0059.
5. Key export: ADR 0059 and the IPC rule.
6. ETH providers: ADR 0060.
7. USDC only at launch, no USDT (ADR 0016 #12).
8. Open questions and placeholders: settled by ADR 0016 (5% / 20% price impact, 10% circuit breaker, monthly tranches, first pools, 30-day order expiry, 50 orders, on-ramp review timing).
9. **"Always withdraw":** withdrawals stop **only on a reconciliation mismatch, or the announced pre-opening freeze** (approved change #9, item 27 below; the freeze is now two closings, ADR 0089 #9).
10. Reconciliation stays **equality** (on-chain == ledger); a surplus is a mismatch too.
11. Single-sided deposits: approved changes #7 and #9, items 26 and 27 below (ratio of totals for KSTD pools before opening, reference price for non-KSTD pools).
12. XMR "Arriving" amounts sit under "Not spendable yet", with reason and time (UX rule).
13. **The 24-hour fee warm-up stays**, though the withdrawal wait goes (approved change #6, item 25 below). Removed from the owner's "Not included" list of changes not to build.

**Additions**
14. Dropped: no Electrum servers for BTC/LTC; compact filters only.
15. Adopted: "You need a little ETH to send USDC"; the USDC freeze notice at the first USDC received.
16. Adopted: 24h change on Home; one recommended fee per chain in fiat (Simple), low/medium/high and custom (Advanced).
17. Adopted: stop-loss Advanced-only; limit orders 1–90 days, no fee unless filled; price alerts local.
18. Adopted: tax export with fiat value at the time, historical prices fetched only if the user opts in (ADR 0016 #36).
19. Adopted: P&L across self-custody and market balances, **as two lines, never one total**.
20. **Later, not approved:** third-party fiat on-ramp, recurring buys, trading API. The on-ramp also needs the legal review.
21. Adopted: XMR pools fall under the custody legal review (privacy-coin rules), as part of the market legal gate.
22. Adopted: a new asset gets pools against KSTD, BTC and USDC first.
23. Dependency stated: the LP fund gets a prediction-market cut only if prediction markets ship (ADR 0014, deferred).
24. Dependency stated: finality crediting and the on-chain liabilities root depend on finality (paused, ADR 0018); the root also needs the data output (Open Decision #13).

**The owner's approved changes applied in `docs/design/` (numbered as in the owner's change list; still deferred for building)**
25. #6: the 24-hour withdrawal wait is removed (replaces ADR 0016 #19's withdrawal wait; the warm-up stays, item 13).
26. #7 and #8: non-KSTD pools need a reference-price first deposit (median of several major exchanges, refused if about 0.5% off) and stay closed to trading until the buy side holds $100k (BTC/ETH/USDC pairs) or $50k (XMR/LTC/DOGE pairs), with the reference price re-checked at opening.
27. #9: KSTD pools take deposits from genesis and open for trading at block 20,160, priced at the ratio of the deposit totals; single-sided deposits, live totals, deposits and withdrawals frozen in the last 24 hours before opening, a prominent impermanent-loss warning, no returns promised.
28. #5: the LP fund's 0.05% in non-KSTD pools is paid in those coins to a fund multisig address per chain, included in proof of reserves and shown in the explorer. **The fund addresses need the owner's sign-off when built.**
29. #10: the miner auto-LP option (opt-in, off by default, adjustable or off at any time, example 10%; merge-miners can deposit two-sided).

LP and MAW get a "Superseded" header and are kept for history (both were later removed from the repository).

## Applied

- `docs/design/liquidity-pool-and-market.md`: items 9, 10, 13, 17–29; ADR 0016's numbers in place of the [X] and [Y] placeholders (item 8); the stale 99 / 0.5 / 0.5 test lines corrected to ADR 0065's split; open questions marked settled.
- `docs/design/multi-asset-wallet.md`: items 4–6, 12, 14–16, 21 (pointers to ADRs 0016, 0059, 0060; Electrum removed for BTC/LTC).
- `docs/design/wallet-prototype.dc.html`: the 24-hour withdrawal-wait text replaced by the batch schedule (item 25). The fee warm-up text stays.
- The owner's change list: "keeping a 24h fee warm-up" removed from "Not included".
- ADR 0016 item 19: marked.
- The LP and MAW addenda: "Superseded" header.
- The list of open questions: the section is cleared.

## Still open (raised by applying #6, specified with the market code)

- With no wait, whether a withdrawal is priced at request or when its batch runs, and whether a queued request can be cancelled. The prototype still shows a "Cancel withdrawal" button.
- The reference-price check's exchanges and exact threshold ("about 0.5%").
- KSTD deposits are credited only after finality, which is paused (ADR 0018). Until finality exists, the KSTD pools' opening deposits (from genesis) cannot be credited.
