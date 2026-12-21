# Liquidity pool and market

Merged from the 2026-10-14 liquidity-pool design addendum and Part 2 of the multi-asset wallet addendum. Settles Open Decision #5 (ADR 0010). Numbers: Open Decision #16 (ADR 0016, ADR 0065). First assets: #4. Custody basics (hot float, cold reserve, batches, reconciliation): the Custody basics section below, as used in the Withdrawals and Proof of reserves sections, and `engineering-rules.md` (Security). The owner-approved market changes (the LP fund's share in non-KSTD pools, no withdrawal wait, pool openings, miner auto-LP) and the addenda reconciliation are recorded in ADR 0069. Where the original addendum differs, this file and the ADRs win.

## Review notes (2026-10-14, updated 2026-10-22)

- **Pools:** the "one pool per asset, paired with KSTD" layout below is **superseded** by "The full exchange" at the end: one pool for every pair of supported assets, with routing. Everything else in the first part still applies to every pool.
- **Dependencies (ADR 0069 #24):**
  - **Finality crediting** needs finality checkpoints. Finality is paused for an outside expert review (ADR 0018). Until it exists, no KSTD deposit can be credited, including the KSTD pools' opening deposits from genesis (ADR 0069 #27).
  - **The on-chain proof-of-liabilities root** needs finality and a data output in KSTD transactions, which is not in the format yet (Open Decision #13, the 80-byte data output).
- **Cold reserves for XMR and ETH/USDC** need Monero multisig and an Ethereum multisig contract respectively (Open Decision #3).
- **Legal:** a custodial exchange is regulated money transmission in most places. It ships only after a legal review (ADR 0085), and the KYC hook must stay real. **XMR pools** are part of that review, including the rules some regions apply to privacy coins (ADR 0069 #21).


## Status: CONFIRMED design · not yet implemented

## Summary
The liquidity pool **is** the market. Each supported asset gets its own trading pool paired with KSTD (KSTD/BTC, KSTD/ETH, and so on). People who deposit into a pool get **pool shares** and earn **swap fees** whenever anyone trades through it. Trades happen instantly on an off-chain ledger run by the custody service. Real coins only move on-chain for deposits and withdrawals, which use the existing hot float + cold reserve model.

**Settles Open Decision #5:** a custodial automated market maker (constant product, `x × y = k`), one pool per supported asset, paired with KSTD. Matching happens on the custody ledger; reserves are proven on-chain.

## What depositors get (the incentives)

| Incentive | Status | How it works |
|---|---|---|
| **Swap fees** | ON at launch | Every swap pays a **0.40% fee** per pool hop (ADR 0065): **0.30% goes to that pool's depositors** pro-rata to their shares, and a **0.10% protocol fee** goes **0.05% to the dev fund and 0.05% to the LP fund**. The protocol fee is capped at 0.15%. The depositors' part is kept in a fee pot per pool and paid out with each withdrawal, by shares past their 24-hour warm-up and weighted by loyalty (ADR 0089 #12); nothing needs to be claimed. |
| **Loyalty boost** | ON at launch | Depositors can commit shares for 30 / 90 / 180 days to earn a **1.25× / 1.5× / 2×** weight on the fee split. It redistributes fees among depositors (uncommitted depositors earn a bit less, committed ones more); the project pays nothing extra. **Committed shares can still be withdrawn at any time:** leaving early simply forfeits the boost, and fees earned during the commitment are recalculated at 1× (the difference goes back to the pool's other depositors). The withdrawal then follows the normal batch schedule (see Withdrawals). |
| **Fee discount** | ON at launch | Anyone holding pool shares pays a reduced swap fee on their own trades, scaled to their share size. The discount applies to the 0.30% depositors' part only (e.g. 0.20% instead of 0.30%, so 0.30% in all with the 0.10% protocol fee; ADR 0065). |
| **KSTD bonus rewards** | BUILT, **OFF** behind a feature flag | Extra KSTD paid to depositors from the LP fund ("liquidity mining"). Stays off until the owner gets a legal review: project-paid yield on customer deposits is the model regulators pursued in crypto "earn" programs. Never turn it on by default or in a config change without explicit owner approval. |

Numbers: ADR 0016 items 17 and 18, ADR 0065.

## Protocol-owned liquidity
- The LP fund (funded by the 0.5% cuts on blocks, fees and staking, and its 0.05% of every pool swap; also by a cut of prediction-market fees **if prediction markets ship**, which are deferred, ADR 0014; ADR 0069 #23) **deposits into the pools itself**, as permanent protocol-owned liquidity. This means the pools have depth even before outside depositors arrive.
- The LP fund earns KSTD; pairing it needs the other asset. Pair it gradually by depositing single-sided (see below) in small, scheduled tranches (monthly, ADR 0016 #22). Never dump it all at once.
- Protocol-owned shares are **never withdrawn** except by a multisig decision recorded publicly.
- Dev fund never touches pool liquidity.

## Deposits
- **Two-sided (Advanced mode):** deposit KSTD and the paired asset at the current pool ratio and receive shares.
- **Single-sided (Simple mode default), once a pool is trading:** deposit just one asset. Half is swapped at the current pool price, and the user sees the price impact before confirming. Then both halves are deposited. Before a pool opens for trading, single-sided deposits are priced as "Opening a pool" says, not by a swap.
- Deposit addresses, sweeps to cold storage, and confirmations follow the existing Custody section. Shares are issued only after the deposit reaches the required confirmations on its own chain.
- **KSTD deposits are credited only after finality.** A KSTD deposit isn't credited to the user's ledger balance (and can't be swapped, added to a pool, or withdrawn as another asset) until a **PoS finality checkpoint covers the block containing it**. This blocks the double-spend attack: rent hashrate, deposit KSTD, swap it to BTC, withdraw, then reorg the deposit away. A finalized block can't be reorged, so the deposit can't be undone. The wallet shows the deposit as "Confirming (about N minutes)" until then. This depends on finality, which is paused (ADR 0018; see Review notes).
- **External assets use per-chain confirmation depths** sized to that chain's reorg risk, set per asset in config (e.g. deeper for smaller PoW chains). Review the depths whenever an asset is added.
- These rules apply to every path that credits the ledger: pool deposits, plain deposits, opening-window deposits, miner auto-LP deposits, and any future market or prediction-market deposits.

### Miner auto-LP option (approved, deferred; ADR 0069 #29)
- An **opt-in** miner setting. A set share of each mining payout (example: **10%**) goes into the liquidity pool, and the rest goes to the miner's wallet.
- **Off by default.** The share can be changed, or the option turned off, at any time.
- **Merge-miners can deposit two-sided** from the same payout (for example KSTD + LTC into KSTD/LTC), so nothing has to be sold.
- It works only for coins the Keystead market trades. It plugs in between payout and wallet (ADR 0069 #29).
- The deposits it makes are ordinary pool deposits: the crediting rules above, the fee warm-up and the impermanent-loss explanation all apply. The explanation is shown when the option is turned on.

## Opening a pool (approved, deferred; ADR 0069 #26–#27)

A pool can take deposits before it is open for trading. No returns are promised or advertised for opening deposits, and the impermanent-loss warning is shown prominently before every one.

**KSTD pools (ADR 0069 #27, ADR 0089, ADR 0103, ADR 0109):**
- **Deposits open at genesis.** **Trading opens at the start of stake voting, block 20,160** (about 14 days; ADR 0042), never from genesis.
- **Single-sided deposits:** miners can deposit KSTD, others BTC and the other paired assets.
- **Live totals** of both sides are shown while the window is open.
- **The opening price is the ratio of the two sides' deposit totals.** This pricing is for KSTD pairs only. One depositor counts for at most 25% of a side; anything above that is returned at opening (ADR 0089).
- **A pool opens only with at least 1,000 KSTD and $5,000 on the other side, from at least 10 depositors per side** (each with at least 10 KSTD, or $50 on the other side, to count), and a USD price at most an hour old. Otherwise every deposit stays withdrawable and a fresh window starts 7 days later (ADR 0089).
- **Window withdrawals close 30 hours before trading opens, and deposits 24 hours before** (ADR 0089 #9, replacing a single 24-hour freeze), so a last withdrawal can still be answered by a deposit. Both are announced in advance.

**Pools without KSTD (ADR 0069 #26), e.g. BTC/USDC:**
- **The first deposit must match the reference price:** the median price from several major exchanges. It is refused if it is more than about 0.5% off. Any opening deposit window for these pools converts at that reference price.
- **Closed to trading until the buy side holds a minimum:** **$100k for BTC/ETH/USDC pairs, $50k for XMR/LTC/DOGE pairs** (owner, 2026-10-21). In a constant-product pool both sides hold equal value, so the other side matches it. The pool takes deposits meanwhile.
- **The reference price is re-checked at opening.**

## Swaps
- Swaps are instant ledger entries on the custody service, with no on-chain transaction per trade.
- Every quote shows: price, price impact, fee, and minimum received. The user sets slippage tolerance (default 1%), and the swap fails rather than filling worse.
- Large swaps that would move a pool more than **5%** get a strong warning in Simple mode and are split or blocked above a hard limit of **20%** (ADR 0016 #20).
- **Circuit breaker (operator safety, not consensus):** if a pool's price strays more than **10%** from the median of several major external exchanges (ADR 0016 #21), swaps on that pool pause automatically and the owner is alerted. This stops someone from draining a pool through a price glitch or attack.

## Custody basics (hot float and cold reserve)

These are the project's settled custody rules (Open Decision #3); the Withdrawals and Proof of reserves sections below build on them.
- **Deposits:** each user gets per-asset deposit addresses. Funds sweep automatically to cold reserve addresses. Sending *to* cold storage needs no cold key.
- **Hot float per asset:** `max(3% of that asset's pool balance, 1.5 × trailing-7-day peak daily withdrawals)`, hard-capped at 10%.
- **Withdrawals** are paid from the hot float in **10 batches a day at randomized times**. The schedule comes from a CSPRNG, so outsiders can't predict it.
- Withdrawals larger than the float, or above a per-user daily limit, queue for the next cold top-up.
- **Cold reserve:** keys stay offline in a multisig (for example 2-of-3, keys stored in separate locations). A person signs top-ups on an air-gapped machine when the float drops below its threshold. **No code path may hold or automatically use a cold key.** The threshold and the key holders are still open (Open Decision #3).
- **Reconciliation** runs after every batch and checks on-chain balances against the ledger. On any mismatch, withdrawals halt and an alert fires.

## Withdrawals

**Guarantee: depositors can always withdraw.** No lock, fee, or pool state may permanently stop a depositor from getting their funds back. **Withdrawals stop only on a reconciliation mismatch, or the announced pre-opening freeze** (ADR 0069 #9; both below).

**No withdrawal wait** (ADR 0069 #25; approved, deferred; replaces the 24-hour wait of ADR 0016 #19):
1. The depositor requests a withdrawal.
2. It enters the next hot-float batch (the existing **10 randomized batches/day**).
3. Withdrawals larger than the hot float, or above the per-user daily limit, queue for the next cold top-up, which a person signs.

**Fee warm-up (stops "just-in-time" liquidity; kept, ADR 0016 #19, ADR 0069 #13):** new shares start earning swap fees only after they've been in the pool for **24 hours**. Without this, someone could deposit right before a large trade, collect the fee, and withdraw.

**What "always" means in edge cases:**
- **Circuit breaker tripped:** swaps pause, but **proportional withdrawals (both assets) keep working**. Only single-asset withdrawals, which need a swap, wait until the pool reopens.
- **Pre-opening freeze (ADR 0069 #27, ADR 0089 #9):** withdrawals from a KSTD pool's opening window close 30 hours before it opens for trading, and deposits 24 hours before. Both are announced in advance and end when trading opens (or the window starts again).
- **Reconciliation mismatch (existing rule):** all withdrawals halt and the owner is alerted. Apart from the announced pre-opening freeze, this is the only case where withdrawals stop, because paying out while reserves and ledger disagree could pay someone else's funds. The halt must be resolved by a human and is publicly announced.

**Wallet copy:** "Withdrawals are paid in batches through the day, usually within a few hours. Large withdrawals may wait for a top-up from cold storage."

## Impermanent loss (must be disclosed)
When the two assets' prices move apart, depositors end up holding more of the one that fell. They can end up worth less than if they'd just held. This is the main risk of providing liquidity and must be explained plainly:
- Simple mode, before depositing: "If prices of KSTD and BTC move apart, you can end up with less value than if you'd just held them. Fees help make up for it, but not always."
- The position screen shows current value vs "if you'd just held," and fees earned, side by side.

## Proof of reserves
- **The wallet computes LP totals from chain data, not from the server's word.**
- Publish all pool reserve addresses on every chain, so anyone can verify assets. The LP fund's per-chain addresses (see "The full exchange", Fees) are included and shown in the explorer.
- Publish **liabilities** too: a Merkle sum tree of every user's ledger balance and pool shares, with a root posted regularly (e.g. daily) on the Keystead chain. Each user's wallet verifies its own balance is included. Posting the root depends on finality and the data output (Open Decision #13; see Review notes).
- Reconciliation (existing rule) runs after every batch: on-chain balances must **equal** the ledger, or withdrawals halt and the owner is alerted. A surplus is a mismatch too (ADR 0069 #10).

## Language rules (marketing, docs, wallet copy)
- **Never** say or imply the pool "backs" the KSTD price, guarantees a price, or that deposits raise the price. User deposits belong to the depositors.
- **Never** advertise a fixed or guaranteed return on deposits. Show **historical** fee earnings only, labeled as past results.
- OK to say: "deep liquidity," "earn trading fees," "publicly verifiable reserves."

## Placement
```
crates/custody/   # deposits, sweeps, hot float, batches, reconciliation (existing)
crates/market/    # AMM math, pool shares, fee accounting, loyalty locks, circuit breaker
```
AMM and fee math use integer fixed-point only (same rule as consensus) and get an independent review (`engineering-rules.md`, Review). They aren't consensus code, but rounding errors here lose real user money.

## Testing
- Property tests: `x × y = k` holds after every swap (minus fees); reserves match the pool's shares and the fee pot matches the fees owed; every swap charges exactly 0.30% to the pool plus the 0.10% protocol fee (0.05% dev, 0.05% LP) within documented rounding (ADR 0065).
- Deposit then immediate withdrawal returns the deposit minus nothing (no hidden fee), apart from price impact on single-sided deposits.
- Loyalty commitments: early withdrawal is always allowed, forfeits the boost, recalculates past fees at 1×, and returns the difference to other depositors; fee weights sum correctly with mixed tiers.
- Withdrawals: a request enters the next batch with no wait; one larger than the hot float or the per-user daily limit queues for the cold top-up.
- Fee warm-up: a deposit made right before a large swap earns none of that swap's fee.
- Opening a pool: a KSTD pool refuses swaps before block 20,160 and opens at the ratio of the deposit totals; withdrawals are refused in the last 30 hours before opening and deposits in the last 24, and both accepted again after; a window short of a minimum, or of 10 depositors per side, doesn't open; one depositor counts for at most 25% of a side; a first deposit into a pool without KSTD more than the threshold off the reference price is refused; such a pool refuses swaps until its buy side reaches its minimum.
- Miner auto-LP: off by default; the deposited share and the share paid to the wallet sum exactly to the payout; turning it off stops the next payout's deposit.
- Finality crediting: on regtest, deposit KSTD, try to swap or withdraw before the finality checkpoint (must be refused), then reorg the deposit away before finality and confirm the ledger never credited it. After the checkpoint, the deposit credits exactly once.
- Circuit breaker: proportional withdrawals still succeed while swaps are paused.
- Circuit breaker trips and recovers correctly on simulated external price divergence.
- Reconciliation: a simulated mismatch, in either direction, halts withdrawals.
- Proof of reserves: every user can verify inclusion; a tampered balance fails verification.

## Open questions (ask before implementing)
1. ~~Swap fee~~ (0.40%, ADR 0065); ~~loyalty tiers, discount, warm-up~~ (ADR 0016 #17–#19; the warm-up stays, ADR 0069); the withdrawal wait is removed (ADR 0069 #25).
2. ~~First pools~~ (KSTD/BTC, KSTD/USDC, BTC/USDC; ADR 0016 #23).
3. ~~Price-impact warning and circuit breaker~~ (5% / 20%, 10%; ADR 0016 #20, #21).
4. ~~Tranche schedule~~ (monthly, small; ADR 0016 #22). Who decides them stays with Open Decision #7.
5. ~~Bonus-rewards legal review timing~~ (before mainnet; ADR 0016 #25).
6. With no withdrawal wait: is a withdrawal priced when it is requested or when its batch runs, and can a queued request be cancelled? Specify with the market code.
7. The reference-price check: which exchanges, and the exact refusal threshold ("about 0.5%").


---

# The full exchange (from Part 2 of the multi-asset wallet addendum)

This **extends the first part of this file**. All its rules still apply: custodial ledger, batched withdrawals, the fee warm-up, finality crediting, opening a pool, circuit breaker, proof of reserves, fee split, impermanent-loss disclosure.

## Change: direct pairs, not only KSTD pairs
The first part of this file had one pool per asset, always paired with KSTD, so BTC → ETH routed through KSTD (two pools, two fees, double price impact). Nobody picks that over Coinbase for a BTC/ETH trade. So:

- **Every pair of supported assets gets its own pool.** With 7 assets (KSTD, BTC, ETH, XMR, LTC, DOGE, USDC) that's 21 pools: every asset paired with every other. Each opens for trading only as "Opening a pool" allows: KSTD pairs at block 20,160, the others once their buy side reaches its minimum.
- **Smart routing:** for any swap, the router compares the direct pool and two-hop routes (e.g. via KSTD or USDC) and picks the best amount out after fees and impact. The quote always shows the chosen route. Pools not yet open for trading are never routed through.
- **Fees:** the same 0.40% per pool hop on every pool, KSTD pairs and non-KSTD pairs alike: 0.30% to depositors, 0.05% to the dev fund, 0.05% to the LP fund (ADR 0065). In non-KSTD pools the funds' parts are paid in the coins traded.
- **The LP fund's 0.05% in non-KSTD pools (approved, deferred; ADR 0069 #28):** paid in those coins to a **fund multisig address on each chain**. These addresses are included in proof of reserves and shown in the explorer. Early on, that income is paired with KSTD and keeps being added into the LP fund's pools. **The fund addresses need the owner's sign-off when built** (ADR 0069 #28; fund addresses never change without it).
- **Protocol-owned liquidity** (from the LP fund) still goes only into KSTD pairs. Non-KSTD pools are funded by depositors.
- **Adding assets later (ADR 0069 #22):** a new asset gets pools against **KSTD, BTC and USDC first**, matching the first pools (ADR 0016 #23). Pools against the other assets follow only when liquidity justifies them.

## Launch feature set (the "real exchange" bar)
These are the things people expect from Coinbase/Kraken/Uniswap. All of them ship at exchange launch:

| Feature | Notes |
|---|---|
| **Markets list** | Every pair with price, 24h change, 24h volume, pool depth. Search, filters (All / KSTD pairs / Favorites), and favorites. |
| **Charts** | Line (Simple) and candlesticks with volume (Advanced). 1D / 1W / 1M / 1Y. Built from the pool's own trade history. |
| **Swap** | Any asset to any asset. Quote shows rate, route, fee in fiat, price impact, minimum received. Slippage control (Advanced). Flip button. |
| **Limit orders** | Executed by the custody service when the pool price crosses the limit. No fee unless filled; fills pay the normal pool fee. Expiry 1 day to 90 days, default 30 days; at most 50 open orders per user (ADR 0016 #24). Users can cancel anytime. Settled (ADR 0069 #17). |
| **Stop-loss** | Same mechanism as limit orders, triggered on the way down. **Advanced mode only** (ADR 0069 #17). |
| **Open orders / order history / trade history** | Separate tabs. Cancel from the list. |
| **Price alerts** | Local to the wallet; notify when a pair crosses a price. No server involvement (ADR 0069 #17). |
| **Liquidity positions** | Each pool position: current value, value if you'd just held (impermanent-loss tracker), fees earned, commitment tier and time left, withdraw (paid in the next batch). |
| **Portfolio and P&L** | Cost basis and profit/loss per asset. **Two lines, never one total** (ADR 0069 #19): "In your wallet" (self-custody) and "In the Keystead market and pools", the same split as the balance (`ux-guide.md` §4, Home). |
| **Tax export** | CSV of every trade, deposit, withdrawal, mining and staking reward with fiat value at the time. Historical prices are fetched by the app directly from a public source, **only if the user opts in** (ADR 0016 #36, ADR 0069 #18). A real reason to choose Keystead over juggling several apps. |
| **Recent trades feed** | Per pair, live. |

**Order execution rules (limit/stop):** triggers check the pool price after every swap. Orders are filled in time order at trigger. A limit order never fills worse than its limit; if the pool moves past it in one swap, it fills at the pool price. Orders are ledger entries; they're shown in proof of liabilities like balances.

## Later, not approved (ADR 0069 #20)
These are recorded as possible later work. None is approved, and none is built until the owner approves it.
- **Fiat on/off-ramp.** This is Coinbase's biggest advantage: people can buy with a bank card. The idea is to integrate third-party on-ramp providers that handle their own KYC and licensing, so Keystead never touches fiat or card data. Needs the legal review (ADR 0085: the fiat on-ramp stays off on mainnet until the owner enables it, after its own legal review). The card on-ramp plan (with KeyPay) is likewise not approved.
- Recurring buys (DCA).
- A trading API for advanced users.
- More assets and chains.

## Never (out of scope for this design)
- Margin, leverage, perpetuals, futures, options, or lending/borrowing. These are derivatives or credit products with heavy regulation, and they're the main way exchanges blow up. Don't add them, even as experiments.

## Wallet UX
**Simple mode Trade:** pick "From" and "To" coins, enter an amount, see what you'll get in plain words, review, confirm. Small line chart. Pools list for depositing.

**Advanced mode Trade:** markets list, candlestick chart with volume, swap panel with Market / Limit tabs and slippage, activity tabs (Recent trades / Open orders / Your history / Your pools), and stats (volume, depth, fees to depositors, your share).

## Testing (in addition to the first part of this file)
- Router: for random pool states, the chosen route is never worse than the direct pool, and the quote matches execution within rounding; a pool not open for trading is never used.
- Limit/stop orders: fill exactly once, never worse than limit, survive restart, cancel cleanly, and expire on time.
- Every pool (KSTD and non-KSTD) charges exactly the 0.30% pool fee plus the 0.10% protocol fee (0.05% dev, 0.05% LP), paid in the coins traded (ADR 0065).
- Portfolio and P&L: the two lines are never summed into one figure.
- Tax export: totals reconcile with the ledger and on-chain history; no price is fetched unless the user opted in.
- Per-chain address validation rejects cross-chain addresses.
- XMR: restore from seed on a fresh install finds all outputs from restore height; private view key never leaves the device.

## Open questions (ask before implementing)
1. ~~XMR seed derivation~~ (ADR 0059).
2. ~~ETH RPC providers~~ (ADR 0060).
3. ~~USDC only, or also USDT~~ (USDC only at launch; ADR 0016 #12).
4. ~~Limit-order expiry and maximum open orders~~ (30 days, 50; ADR 0016 #24).
5. ~~Fiat on-ramp legal review timing~~ (before phase 9; ADR 0016 #14). The on-ramp itself is later, not approved (ADR 0069 #20).
