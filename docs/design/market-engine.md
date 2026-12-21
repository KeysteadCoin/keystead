# Market engine (`crates/market`)

Status: built as a library, not yet wired to a server. Design source: `docs/design/liquidity-pool-and-market.md`; numbers from ADR 0016, 0065, 0069 and 0085 (the swap fee, ADR 0065; the LP fund's share in non-KSTD pools and the reference-price, minimum-liquidity and opening-window rules, ADR 0069 #26–#28 and ADR 0089), and the oracle guard bands for thin non-KSTD pools (owner-approved 2026-10-23, described below).

The engine is the custodial market's arithmetic: pools, shares, swaps and routing, fees, positions, caps, outside-price checks and resting orders. It's a **pure library**: no networking, storage, clock or randomness. The market server calls it and moves coins on chains based on what it returns. All math is integer fixed point (`u128`, with 256/512-bit intermediates), checked, and deterministic: overflow is a typed error, never a panic, and only ordered collections are used.

## What the caller supplies

| Input | Where it comes from |
|---|---|
| `Now { height, time }` on every mutating call | The KSTD chain height (KSTD opening, pre-opening freeze) and a timestamp in seconds (warm-up, commitments, order expiry). Time never goes backwards (`TimeWentBackwards`). |
| Confirmed deposits (`credit_deposit`) | Custody, only **after** the deposit's chain confirmed it. KSTD: once a finality checkpoint covers it. The engine trusts that this was checked. |
| `UsdPrices` (micro-USD per whole coin) | The multi-exchange median. KSTD is priced at its pool's price once trading opens, and at 0 before (ADR 0085 Values #8). Used for the caps and liquidity minimums. The caps take them per call (`credit_deposit`, `cap_room_micro_usd`); the KSTD window minimum uses the copy recorded by `set_usd_prices(prices, now)`, stamped with `now.time`, which the caller should supply before anything else at each height. |
| Reference prices (`Price`, B units per A unit) | `aggregate_reference(quotes, now)` over at least 3 exchange quotes. Used for the first deposit and opening of non-KSTD pools, the guard band, and the circuit breaker. |
| `MarketConfig` | `MarketConfig::new(kstd_open_height)`: ADR 0065 fees, ADR 0085 caps enforced, KSTD bonus **off**. |

What the engine returns for the caller to act on: cap refunds (`CapOutcome.refund`, which goes back to the sender), balances to pay out (`withdraw` takes them off the ledger), fund balances (`Account::DevFund` and `Account::LpFund` per asset, to pay to each chain's fund address), and order events (`drain_events`).

## API

- **Types:** `Asset` (KSTD, BTC, ETH, XMR, LTC, DOGE, USDC; decimals 8, 8, 18, 12, 8, 8, 6), `Units(u128)` in base units, `Pair` (canonical order), `Price` (×1e18), `Account::{User(UserId), DevFund, LpFund}`, `LotId`, `OrderId`.
- **Ledger:** `credit_deposit`, `withdraw` (refused while `set_withdrawals_halted(true)`), `balance`, `held(asset)` / `net_inflow(asset)` (always equal; reconciliation compares them with the chains), `cap_room_micro_usd`.
- **Pools:** `create_pool`, `add_liquidity` (two-sided; or either side into a KSTD opening window), `add_liquidity_single` (window as is; otherwise swaps half, then adds), `remove_liquidity` (pro-rata reserves plus accrued fees), `withdraw_window`, `commit` (loyalty tier), `open_external_pool`, `update_reference`, `set_paused`, `tick`.
- **Swaps:** `quote` (best of the direct pool and every two-hop route), `quote_route`, `swap` and `swap_route` with `SwapKind::{ExactIn, ExactOut}` and a limit (minimum out, or maximum in).
- **Orders:** `place_order` (limit or stop, input held in escrow), `cancel_order`, orders checked after every swap on their pool.
- **Bonus:** `pay_kstd_bonus` returns `BonusDisabled` unless `kstd_bonus_enabled`, which stays off until the owner approves it after trigger 2's legal review.
- **Pure checks:** `aggregate_reference`, `circuit_breaker`, `guard_band_bps`, `min_liquidity_micro_usd`, `DepositCaps::apply`, `FeeSchedule::fee`.

Every mutating call is all or nothing: it runs on a copy and keeps it only on success.

## Rules as built

- **Fees (ADR 0065):** 0.40% of the input per hop, taken in the input asset: 0.30% to depositors, 0.05% dev, 0.05% LP; the protocol fee is capped at 0.15% (a compile-time check, and `FeeSchedule::new` refuses more). A trader's warmed-up shares in the hop's pool earn the 0.20% depositor rate on the part of the input they cover; the protocol fee is always paid.
- **Depositors' fees stay out of the reserves.** They go to a per-pool fee pot and are paid per position through an accumulator weighted by loyalty tier. Only positions past their 24-hour warm-up (`WARMUP_SECS`) have weight. Accrued fees are paid with every withdrawal from the position. Fees that arrive while no position is warmed up are held, and shared out by weight among the positions found warmed up when the market is next brought up to date (positions that finish warming up in the same step share them). If every position leaves before any warms up, the held fees go to the LP fund with the pot's rounding remainder.
- **Loyalty (ADR 0016 #17):** 30/90/180 days at 1.25×/1.5×/2× weight. Leaving early is always allowed: the boost earned is given back to the *other* warmed-up depositors, and the position keeps its 1× share. Every position the leaver holds in that pool (a partial exit's remaining shares, and any other positions) is left out of that distribution. If no other owner's position is warmed up, the forfeit goes to the LP fund (`Removed.forfeit_to_lp`) rather than waiting, since a later distribution would include the leaver's remaining shares (review L-A).
- **KSTD pools:** the opening window takes deposits on either side only **before its freeze starts** (`open_height − 1,440`; `kstd_open_height` is 20,160 on mainnet, 2,016 on testnet). Window withdrawals close `WINDOW_WITHDRAW_LEAD_BLOCKS` (360, about 6 hours) **earlier**, at `open_height − 1,800` (review M-B): if both closed together, a withdrawal in the last block before the freeze could drop a side below its minimum (free griefing, repeatable every retry) or skew the opening ratio, and nobody could answer it. With the lead, anyone can still deposit for 6 hours after the last possible withdrawal. At the open height, the window opens if both sides are non-empty and at their minimums: the KSTD side at least `kstd_window_min_kstd`, and the other side worth at least `kstd_window_min_other_micro_usd` at the prices recorded by `set_usd_prices`, if those are at most `USD_PRICE_MAX_AGE_SECS` (1 hour) old. Then reserves = the window totals and `shares_i = floor(S·a_i/2X) + floor(S·b_i/2Y)` with `S = floor(sqrt(X·Y))`; a deposit too small to earn a share is returned.
  - **Failed opening:** if a side is empty or below its minimum, the other side's USD price is missing or stale, or the refunds would leave a side empty, the window doesn't open. Nothing is priced and every depositor can withdraw in full. A fresh window starts with its open height `KSTD_WINDOW_RETRY_BLOCKS` (7 days, plus the withdrawal lead, plus the freeze) later, so no deposit made at or after a freeze start can ever count toward that opening.
  - **Missing or stale price (review M-A, M-C):** fails like an unmet minimum. There is no waiting state: a window is never past its open height without having opened or been rescheduled, so withdrawals can't reopen while deposits stay shut. A feed outage at the open height costs a retry cycle, not a lopsided opening.
  - **Remaining price-source difference:** the caps value deposits at the `prices` passed to each `credit_deposit`, while the window minimum uses the stamped copy from `set_usd_prices`. Both should come from the same median feed; within the 1-hour bound they can differ by that feed's movement. This is kept so `credit_deposit` stays usable without a recorded price; the caller should pass the same prices to both.
- **Pools without KSTD:** refused while the caps are enforced (ADR 0085 Values #5). The first deposit is two-sided and within 50 bps of the reference. A pool trades only after `open_external_pool`: the smaller side worth at least the minimum ($100k, or $50k if both sides are XMR/LTC/DOGE) and the price within 50 bps of a re-checked reference. Swaps need a guard: no reference pauses the pool.
- **Guard band (owner-approved 2026-10-23):** refuses a trade that ends more than the band from the reference *and* further from it than it started (a trade back toward the reference is always allowed). The band is 2.5% below 2× the minimum depth, 5% below 5×, and off from 5×. Never applied to KSTD pools.
- **Circuit breaker:** pauses a pool without KSTD more than 10% (strictly) from the reference. **KSTD pools ignore any reference entirely**, for the breaker and the guard band alike (the same approval); only the operator's `set_paused` pauses one. While a pool is paused, proportional withdrawals still work.
- **Price impact:** quotes flag 5% or more; more than 20% is refused, per hop.
- **Routing:** the direct pool and every route through one third asset. Highest output (exact in) or lowest input (exact out) wins; ties go to the direct pool, then to the lower intermediate asset. Pools not trading or paused are never used.
- **Caps (ADR 0085):** $500 per user and $25,000 in total, over each user's whole holdings (balances, pool positions with pending fees, windows, order escrow) at the caller's prices. Fund accounts are not counted. The excess is returned, not credited.
- **Orders:** all-or-nothing fills through the swap path, oldest first, repeated until a pass fills nothing. A limit order fills when the fill's average price is at or above `min_price`. A stop order arms when the spot price is at or below `trigger`, then acts as a limit order. Expiry is 1–90 days (default 30); there are at most 50 open orders per account and no fee unless filled.

## Rounding (every rule; all favour the pool or the cap)

| Quantity | Rule |
|---|---|
| Fee total | `ceil(exact fee)`: the trader never pays less than the exact fee |
| Depositors', dev parts | `floor` of each exact part |
| LP part | `total − depositors − dev`: gets all rounding, at least its exact share and less than 3 units over it |
| Exact-input output | `floor(y·net/(x+net))` |
| Exact-output net input | `ceil(x·out/(y−out))`, then the smallest gross input whose fee leaves that much; any surplus stays in the pool |
| First-deposit shares | `floor(sqrt(a·b))` |
| Later deposits | `shares = min(floor(a·S/X), floor(b·S/Y))`; amounts taken `ceil(shares·X/S)`, `ceil(shares·Y/S)`; the rest stays in the balance |
| Withdrawals | `floor(shares·X/S)`, `floor(shares·Y/S)` (the last shares take exactly what is left) |
| Opening-window shares | `floor` per side per depositor; unissued shares add to every share's value |
| Fee accumulator | `floor(amount·1e18 + carry) / weight`, with the remainder carried; a position's share is `floor(weight·Δacc/1e18)` |
| Pot remainder | Stays in the pot; goes to the LP fund when the pool's last share is withdrawn |
| Discount coverage | `floor(trader_shares·reserve_in/S)` |
| USD value for caps | `ceil`; units that fit the room are `floor(room·10^dec/price)`: exact at the boundary |
| USD value for minimums | `floor` |
| Deviation (bps) | `ceil`, so "more than N bps" is exact |
| Reference median (even count) | floor of the mean of the two middle quotes |

## Placeholders (DECISION #16)

Each is a named constant marked `// DECISION #16` in the code.

| Constant | Value used | Source of the gap |
|---|---|---|
| `REFERENCE_TOLERANCE_BPS` | 50 | "about 0.5%" (ADR 0069, still open) |
| `MAX_SOURCE_AGE_SECS` | 10 | "older than a few seconds" (the guard-band approval) |
| `SOURCE_OUTLIER_BPS` | 100 | "far from the others" |
| `GUARD_BAND_THIN_BPS` / `GUARD_BAND_WIDE_BPS` | 250 / 500 | "2–3%, widening as the pool deepens" |
| `GUARD_WIDEN_MULTIPLE` / `GUARD_OFF_MULTIPLE` | 2× / 5× the minimum | "a published depth threshold" |
| `min_liquidity_micro_usd` for mixed pairs | $100k if either side is BTC/ETH/USDC | the minimum-liquidity rule (ADR 0069 #26) doesn't classify e.g. XMR/BTC |
| `Pool::discount_cap` | the trader's warmed-up claim on the input side | "scaled to share size" (ADR 0016 #18) |
| KSTD bonus amount | the caller's argument; no rate | not specified anywhere |

## The KSTD opening window (ADR 0089)

Added after review C1/M1 and settled by the owner (ADR 0089). Under ratio-of-totals pricing, the side holding the last deposit owns half the pool, so a token deposit on a thin side can capture the other side's value.

| Constant | Value used | Why |
|---|---|---|
| `KSTD_WINDOW_MIN_KSTD` | 1,000 KSTD | KSTD has no price before opening, so this is an amount. It is about 1.4% of the ~70,500 KSTD that PoW issues before block 20,160, and about five hours of all PoW issuance: more than one small miner brings alone, but reachable by the community. |
| `KSTD_WINDOW_MIN_OTHER_MICRO_USD` | $5,000 | Under the $500-per-user cap this takes at least 10 depositors, so no single person sets the opening price with a token deposit. It sits well inside the $25,000 total cap. |
| `KSTD_WINDOW_RETRY_BLOCKS` | 7 days + the 6-hour withdrawal lead + the 1-day freeze | Enough time for others to see the live totals and balance a lopsided window before the next attempt. |
| `WINDOW_WITHDRAW_LEAD_BLOCKS` | 360 blocks (about 6 hours) | Window withdrawals close this long before deposits do, so any withdrawal can be answered by a deposit (review M-B). Withdrawals close 30 hours before opening and deposits 24 hours before, replacing the opening window's original single freeze (ADR 0089 #9). |
| `USD_PRICE_MAX_AGE_SECS` | 1 hour (in `Now.time` seconds) | A price older than this at the open height counts as missing and fails the opening (review M-C). Tolerates a short feed hiccup, never a days-old price. |
| `KSTD_WINDOW_MIN_DEPOSITORS` | 10 per side | Counted at opening among depositors who get shares, after the cap and dust returns (owner). |
| `KSTD_WINDOW_COUNT_MIN_KSTD` / `KSTD_WINDOW_COUNT_MIN_OTHER_MICRO_USD` | 10 KSTD / $50 | A depositor counts toward the ten only with this much on the side, after the cap; the $50 at the same fresh price as the minimum, converted rounding up (`UsdPrices::units_worth_at_least`). Fixed, so a late large deposit can't push anyone under it (owner, ADR 0089). |
| `KSTD_WINDOW_MAX_DEPOSITOR_PCT` | 25% | Each side's cap `c` is the largest with every amount held to `c` and nobody above 25% of the capped total (`Pool::window_caps`, binary search). The price and reserves use the capped totals; the excess goes back to the depositor's balance at opening (owner). |

The minimums, the depositor count and the cap make a cheap capture expensive; they don't make ratio-of-totals pricing fair. A side that just meets its minimum against a much larger other side still owns half the pool, and one person with several accounts can still act as several depositors (ADR 0089 #11).

## Notes for the owner

- **M3, settled (ADR 0089 #12):** depositors' fees are kept in a separate per-pool pot, not added to the reserves, because the 24-hour warm-up and the loyalty weights can't be applied to fees mixed into the reserves. Fees are paid with every withdrawal, so nothing needs to be claimed. `liquidity-pool-and-market.md` now says so.
- **L3:** once trading opens, the caps value KSTD at the pool's own price (ADR 0085 Values #8), and one swap can push that price. Someone could lower KSTD's price just before depositing to fit more under the cap. A time-weighted pool price for cap valuation would fix this later.
- **L4:**
  - `advance` runs at the start of every call. A persistent error there (an overflow in a pool's fee accounting, say) blocks every operation, withdrawals included, until the code is fixed.
  - Every call clones the whole market for all-or-nothing behaviour. That's fine for a library and tests, but a scale concern for a busy server.

## Not here

The server, persistence, custody (addresses, sweeps, batches, reconciliation), finality checks, the Merkle-sum liabilities root, and the miner auto-LP option. Auto-LP's deposits are ordinary `add_liquidity` calls. Partial order fills are also not supported.
