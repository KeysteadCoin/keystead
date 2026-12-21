# 0103 — The market launches after the chain; the KSTD window starts at the market's own start

Date: 2026-11-04 · Status: **decided** (owner, 2026-11-04, D1: "Market: option (b). Chain and wallet launch first; the KSTD opening window starts at the market's own published start, not block 20,160. Plan the exact changes to CHANGES.md #9, ADR 0089 and liquidity-pool-and-market.md; no consensus change."). Amends, as a proposal below, the timing of the owner's approved opening-window change (#9; ADR 0069 #27), ADR 0042's use as the market's opening height, and `docs/design/liquidity-pool-and-market.md` "Opening a pool". Nothing here changes consensus.

## Context

The approved opening-window change (#9, ADR 0069 #27) has KSTD pools take deposits from genesis and open for trading at the start of stake voting (block 20,160, about 14 days). On 2026-11-04 the custody crate was a 3-line stub and the market server only a plan (`docs/plans/trade-market-server.md`), so meeting that schedule meant building custody, the market server, proof of reserves and the deposit caps before genesis. They hold other people's money, so they shouldn't be rushed to meet a launch date.

## Decision

1. **The chain and the wallet launch first.** On mainnet the wallet's Trade screen keeps today's preview (the rule for Trade before the market exists) until the market server is live.
2. **The KSTD opening window starts at the market's published start**, a block height announced in advance (signed announcement, ADR 0100, and the website) when the market server goes live. It is no longer genesis.
3. **Trading opens a fixed time after that start**, never at a fixed chain height. The length is still open (since settled in ADR 0109; recommendation below). The 30-hour and 24-hour pre-opening closes (ADR 0089 #9), the minimums, the 10-depositor rule, the 25% cap and the 7-day retry all keep working as they are, counted back from the new opening height.
4. **Two floors stay:** trading never opens before stake voting starts (block 20,160), and no KSTD deposit is credited until a finality checkpoint covers it (`docs/design/liquidity-pool-and-market.md`). On mainnet finality is on only from 100,000 KSTD of finality stake (`finality.md` §8), so the market can't open earlier than that whatever the published start.
5. **No consensus change.** `crates/market` already takes the opening height as configuration (`MarketConfig::new(kstd_open_height)`), so the server sets it from the published start.

## Planned changes (not applied on 2026-11-04; for the owner)

**The opening-window change (#9), proposed wording** (in the owner's change list; replace the "Decided 2026-10-21" line):

> - **Decided 2026-10-21, changed 2026-11-04 (ADR 0103):** the market launches after the chain. Deposits open at the market's published start (a height announced in advance). Trading starts a fixed time after that (ADR 0109), and never before stake voting starts (block 20,160) or before finality can credit KSTD deposits.

The "Deposits and withdrawals freeze in the last 24h" line should also point to ADR 0089 #9 (30 hours for withdrawals, 24 for deposits), which already replaced it.

**ADR 0089:** add an addendum line under "The KSTD opening window (#34)": "The window's start and open height come from ADR 0103 (the market's published start), not genesis and block 20,160; rules 6–11 are unchanged and counted from that open height."

**`docs/design/liquidity-pool-and-market.md`:**
- line 9: "including the KSTD pools' opening deposits from genesis" → "including the KSTD pools' opening deposits (from the market's published start, ADR 0103)";
- "Opening a pool", first two bullets: "Deposits open at genesis. Trading opens at the start of stake voting, block 20,160 (about 14 days; ADR 0042), never from genesis." → "Deposits open at the market's published start, announced in advance (ADR 0103). Trading opens a fixed time later (ADR 0109), never before stake voting starts (block 20,160) and never before finality can credit KSTD deposits.";
- the tests list: "a KSTD pool refuses swaps before block 20,160" → "before its open height";
- "Every pair of supported assets": "KSTD pairs at block 20,160" → "KSTD pairs at their open height (ADR 0103)".

**`crates/market`:** `MAINNET_KSTD_OPEN_HEIGHT` (20,160) becomes the floor, not the opening: the server's config takes the published open height, and a constructor check refuses one below the floor on mainnet. A small code change with a test; done with the market server, not on 2026-11-04.

## Consequences

- Nobody can deposit into a KSTD pool at genesis. Early miners who wanted to put mining rewards into the opening window wait for the market's start.
- The custody parts (Open Decision #3: the cold multisig and its holders) stop being launch gates and become market gates.
- The mainnet launch checklist lists the market as after launch.
