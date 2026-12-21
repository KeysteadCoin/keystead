# WIRING.md: coming-soon screens and what each needs

The wallet's screens now follow `docs/design/wallet-prototype.dc.html`, including every feature that isn't built yet. Those screens are finished UI on **labelled sample data**, so wiring a feature means swapping its sample for real data and turning on its buttons. It does not mean designing a screen.

## How the coming-soon screens are built

- **Code layout:** they live in `apps/wallet/src/screens/soon/`.
  - Each screen `X.tsx` takes `{ advanced, go }`.
  - Its sample data and its **TypeScript type** are in `X.data.ts`. That type is the contract the backend has to supply.
  - Its styles are in `x.css`.
  - The shared pieces are in `common.tsx` and `soon.css`.
- **Preview rules, all enforced in the UI:**
  - Each screen shows a "Coming soon" tag and one "Preview" note.
  - Anything that would move money, place or cancel an order, post, or export is a `SoonButton`, which is disabled and says why.
  - Choices that only change what is shown keep working: tabs, filters, picking a market, filling in forms.
- **To wire a screen:**
  1. Replace the `SAMPLE_*` default prop with real data from `api.ts`.
  2. Change sample `number` amounts to decimal `string`s, like every other amount in `api.ts`, and move any estimate into Rust.
  3. Turn each `SoonButton` back into a real button.
  4. Pass `soon={false}` to `SoonTitle` and delete the `PreviewNote`.
  5. Update that screen's tests, which today assert the actions are disabled.
- **Every money action:** a Rust preview/review step, then the OS approval window (pentest F-17), exactly like Send. The page never moves money itself.
- **Modes:** Simple and Advanced change only what is shown, never what is allowed (`engineering-rules.md`, Component boundaries). Any option shown only in Advanced must be accepted from either mode, or refused from both.
- **Navigation:** all of these screens are routed in `screens/Main.tsx` (`Tab` type, `tabs` list, routes). Advanced mode adds Spend, Pools, Explorer, Node, Predict, Meme Markets, KeyPay and Games. Taxes and reports opens from Home's "Tax report" button.

## Settled decisions these screens follow

The first version of this file got these wrong; they are corrected here and on the screens.

- **The market is a custodial AMM** (Open Decision #5, settled; ADR 0010). Custody chains are settled too (#4). Only #3's multisig threshold and key holders, and how XMR and ETH/USDC cold reserves are held, are still open.
- **The swap fee is 0.40% per pool hop** (ADR 0065): 0.30% to that pool's depositors, plus a 0.10% protocol fee (0.05% dev fund, 0.05% LP fund). The depositor discount applies to the 0.30% part only.
- **There is no withdrawal wait** (ADR 0069 #25). Withdrawals are paid in batches through the day; one over the hot float or the daily limit waits for the next cold top-up. The only 24 hours is the warm-up before a new deposit earns fees.
- **Monero merge mining for RandomX is approved** (`monero-merge-mining.md`, ADR 0071; parameters Open Decision #9, ADR 0061; proof container ADR 0068).

## Open questions for the owner (do not resolve silently)

1. **How Explorer labels a RandomX block.** Not a consensus question: a RandomX block carries either native work or a Monero merge-mining proof. Recommendation: read it from the block's proof and show "Native CPU" or "Merged with Monero" for each block; the sample's "Monero-merged" stays as one of the two.
2. **Meme Markets' Advanced-only token options** (custom supply, reward schedule, monthly release, 2-of-3 keys, treasury). Modes may only change what is shown, so Rust must accept these from both modes or refuse them from both. Recommendation: accept from both, with the same checks, since the options are only hidden in Simple mode, not forbidden. Record it in an ADR when Meme Markets comes off hold.
3. **Earn's "add funds" to an existing stake.** Each stake is its own lock today, so the screen offers "Stake more: make a new stake". A real top-up would touch consensus: does it reset the stake's age (the 1,440-block minimum), and does it change the 10 KSTD-per-stake minimum and the Sybil rules? Recommendation: keep separate stakes; it needs no consensus change, and the screen already works that way.
4. **Games: decided (owner, 2026-10-29).** For fun only; see the Games section. Real-value play is deferred behind a legal review.

## What already exists behind each screen (Code, 2026-10-29)

| Screen | Already built | Missing |
|---|---|---|
| Trade | `crates/market`: the full custodial engine (pools, swaps, two-hop routing, fees, limit/stop orders, circuit breaker, deposit caps, reference prices), reviewed integer math; atomic swaps (`crates/swap`, `start_swap`/`swaps`); spot prices for BTC/LTC/SOL (`price.rs`) | The market server and storage, every Tauri command below, candles and trade history, `crates/custody` |
| Pools | **The LP fund tile wired (2026-10-29)** from the overview's `liquidity_pool_total` and `figures`; the engine's positions, warm-up and loyalty boost | Custody (deposit addresses, sweep, batches, reconciliation; the crate is a stub), proof of reserves (no Merkle sum tree yet), every other figure and command |
| Spend | Nothing | Gift-card partner, market, everything |
| Meme Markets | Nothing (on hold since 2026-10-26) | Consensus token rules (a KIP), indexer, everything |
| Explorer | **Wired (2026-10-29):** `explorer_summary`, `explorer_blocks`, `explorer_lookup` over app-core's read-only `explorer.rs`, from the built-in node or light mode's checked headers | The address index (transaction and address search), finality participation ("N / M signed"), dev-fund payment count, a block detail view; `crates/explorer` when the public web explorer is built |
| Predict | Nothing | Consensus and KIP work |
| KeyPay | **Wired (2026-10-30):** the till (Charge, customer pays, Paid) over `keypay_total`, `keypay_charge`, `keypay_sale`, `keypay_cancel` (app-core's `keypay.rs`) and the BTC/LTC wallets' `fresh_address` / `received_at` | The merchant profile (name, logo), items, tax, tips, receipts, a sales list, "count as paid when seen", a till device that can't spend, KSTD (needs a dollar price) and SOL (needs a reference per sale), auto-sell |
| Taxes and reports | **"Full history (CSV)" wired (2026-10-29):** `export_history_csv` over app-core's `history_csv.rs`, from `history`, `btc_history` and `ltc_history` | Price history (spot only today), the tax summary and "Tax report (CSV)", SOL history (no store yet) |
| Mine: Join a pool | Solo mining (CPU and GPU) | `crates/pool` and the stratum client (phase 6) |
| Earn: helper node | Delegation records in consensus (P5-5, ADR 0075) | Service-node mode, the wallet's delegate flow |
| Chat: official channels | Chat groups and relays | The team signing key and channel checks |
| Settings: Updates, announcements | **Wired (2026-11-01):** `Updates.tsx`: Settings' last card (the version line from `appVersion`, Check now / Update now with its confirm and pause note, "Check for updates automatically") over `updateStatus`, `updateCheck`, `updateInstall`, `setUpdateAutoCheck`; announcement banners (info on Home, dismissable; important on every screen, with the chain's `networkVersionWarning`) and the critical full-screen notice over `announcements`, `dismissAnnouncement`; update notices open Settings | The release and announcement keys (ADR 0100), so the updater and announcements are off in builds until then; an end-to-end updater test with a signed package |
| Games | Nothing | Everything (For fun only; see the Games section) |

## Trade (`src/screens/soon/Trade.tsx`, data contract `Trade.data.ts`)

**Waits on the market server (roadmap phase 9).** The design is settled: a custodial AMM (ADR 0010) with constant-product pools, two-hop routing, and limit and stop orders that wait at a price. The fee is 0.40% per pool hop (ADR 0065); `feeRate`, `poolFeeRate` and `protocolFeeRate` in the sample carry it, and a two-hop quote shows both hops' fees.

Real amounts arrive as exact decimal strings (like every amount in `api.ts`) and are only formatted, never computed with, in the UI. The sample `number`s in `Trade.data.ts` are for the preview only; when wiring, change those fields to `string` and move the estimate in `quote()` into Rust.

**Done for the test market (owner, 2026-10-31; see ADR 0123):** the fields are strings now (`null` shows "–"), and on regtest and testnet `Trade.live.ts` fills them from `marketInfo`, `markets`, `marketBalances`, `previewTrade` (debounced 300 ms, stale replies dropped), `marketBook`, `marketOpening` and `myOrders`. A KSTD pool still in its opening window shows the window's opening price as its price. Review trade and the order buttons stay disabled; the screen never calls `confirmTrade`, `previewOrder`, `confirmOrder` or `cancelOrder`. Mainnet keeps the sample, in the same string shape.

| Sample field | Real source (suggested) | Type |
|---|---|---|
| `feeRate`, `poolFeeRate`, `protocolFeeRate` | part of `api.marketInfo()` → Rust `market_info` | decimal strings ("0.004", "0.003", "0.001"; ADR 0065) |
| `coins[]` (usd, change24h, balance) | prices from the market's own pools (no outside oracle, `wallet-safety.md`, price source); balances from the wallet (`overview`, `btcStatus`, …) | `{coin, usd, change24h, balance}` as strings |
| `markets[]` (base, quote, depthUsd, driftVsExchanges) | `api.markets()` → `markets`; favorites kept on this computer (`set_market_favorite`) | `Market[]` |
| `history(market, timeframe)` | `api.marketCandles(market, tf)` → `market_candles` | `Candle[]` |
| `liveTrades(market)` | `api.marketTrades(market, 10)` polled every few seconds (or an event stream); no names or addresses | `PublicTrade[]` |
| `recentTrades(market)` | same call, the last 6 | `PublicTrade[]` |
| `book(market)` | `api.marketBook(market)` → `market_book` (waiting limit/stop orders summed per price) | `{asks, bids}` |
| `openOrders` | `api.myOrders()` → `my_orders` | `OpenOrder[]` |
| `pastTrades`, `realizedProfitUsd` | `api.myTrades(year)` → `my_trades` | `PastTrade[]`, string |
| `myPools` | `api.myPoolPositions()` (shared with Pools) | `PoolPositionSummary[]` |

**Buttons that get enabled**, each through a Rust review step and the OS approval window, the way Send works (pentest F-17): the page never moves money itself.

- **Review trade** (Simple) and **Buy/Sell {coin}** (Advanced, Market): `api.previewTrade({from, to, amount, maxSlippage})` returns the exact quote (rate, fee, impact, minimum out, route) computed in Rust; the review screen shows it in large type with one sentence; **Confirm** calls `api.confirmTrade(previewId)`, which opens the OS approval window. Slippage limit enforced in Rust.
- **Place limit order / Place stop-loss**: `api.previewOrder({market, side, kind, triggerPrice, amount, expires})` → review → `api.confirmOrder(previewId)` with OS approval.
- **Cancel** (Open orders): `api.cancelOrder(id)`; asks once, no money moves.
- **Export for taxes (CSV)**: hands over to Taxes and reports (`api.exportTrades(year)` builds the file locally).
- **Withdraw** (Your pools tab): same flow as Pools → Withdraw.
- The Simple-mode note says coins sit in the market until moved back, and that moving them back goes out in the next withdrawal batch (several a day). That is the custody model's batch schedule; no wait.

Keep: the Coming soon tag and Preview note go when `soon={false}` is passed to `SoonTitle` and the note is removed.


## Liquidity pools (`src/screens/soon/Pools.tsx`, data contract `Pools.data.ts`)

**Waits on the market server and custody (roadmap phase 9).** The market type (#5) and the chains (#4) are settled; #3's multisig threshold and key holders are still open. The pools are the off-chain liquidity pool of `liquidity-pool-and-market.md` (hot float + cold reserve); none of the screen may imply a cold key is ever used by code.

Real amounts arrive as exact decimal strings; the sample `number`s are preview-only. The deposit estimate (value, half-swap price impact) moves into Rust.

| Sample field | Real source (suggested) | Type |
|---|---|---|
| `pools[]` (depth, 24h volume, 7-day fees) | `api.pools()` → Rust `pools` | `Pool[]` |
| `positions[]` (value, if held, fees, commitment, days left, state) | `api.myPoolPositions()` → `my_pool_positions` | `Position[]` |
| ~~`lpFundUsd`~~ | **Wired (2026-10-29):** the `lpFund` prop from Main, the overview's `liquidity_pool_total` (KSTD at the LP fund's address, read from the chain) and `figures`. The tile is "LP fund (on chain)", in KSTD (no price yet), its hint "on chain, checked here" or "reported by nodes", "—" when no figure is agreed. It is the fund's coins on chain, not a stake in pools that don't exist yet. | `{ total: string \| null, figures }` |
| `tiers[]` | `api.poolTiers()` or constants from the market spec once settled | `Tier[]` |
| `proof` (block, when, coverage) | `api.reserveProof()` → `reserve_proof`: the latest balance fingerprint posted on chain, and pool addresses' on-chain balances vs the ledger (`liquidity-pool-and-market.md`: LP totals come from chain data, not the server's word) | `ReserveProof` |
| `proof.mine` | `api.verifyMyReserve()` → checks this wallet's own leaf against the posted fingerprint, locally | enum |
| `coins[]` (usd, balance) | the same prices as Trade, wallet balances | strings |

**Buttons that get enabled**, money actions through Rust review + the OS approval window like Send (pentest F-17):

- **+ Add to a pool / Add**: already open the three steps (pool, amount and commitment, review) on samples. Wiring: step 3 calls `api.previewDeposit({pool, coin, amount, tierDays})` for the real figures; **Add to pool** calls `api.confirmDeposit(previewId)` with OS approval. 24-hour warm-up shown from the real deposit.
- **Withdraw**: `api.previewWithdraw(position)` → review (says it is paid in the next batch, and that leaving a commitment early drops the boost) → `api.confirmWithdraw` with OS approval. No wait (ADR 0069). Still open from ADR 0069: whether a withdrawal is priced at request or when its batch runs, and whether a queued request can be cancelled; the screen offers no cancel until that is decided.
- **Verify my balance**: `api.verifyMyReserve()`; read-only, no approval needed. A mismatch should say so plainly and point to what to do.
- Reconciliation (`liquidity-pool-and-market.md`, Withdrawals): if the server halts withdrawals after a mismatch, the screen must show that state instead of a Withdraw button.


## Spend (`screens/soon/Spend.tsx`, sample in `Spend.data.ts`)

**Depends on:** a gift-card partner being chosen (still open) and the Keystead market being open (KSTD is swapped to USDC or BTC first). Advanced mode only until both exist (ux-guide §3).

**Replace the sample with:**
- `api.spendCatalogue(): Promise<SpendStore[]>`: Rust command `spend_catalogue`, the provider's store list (id, name, kind). Cached; no user data sent.
- `api.spendQuote(storeId, amountUsd, coin): Promise<SpendQuote>`: Rust command `spend_quote`, returning `{ pay: string /* exact base-unit amount as text */, coin, direct: boolean, swapFee: string, expiresAt: number }`. Computed in Rust from the provider's invoice plus the market's swap quote; integer base units, never floats. The preview's `quote()` is display-only sample arithmetic and must not be reused.
- `SpendData.amounts` and `.coins` from the provider (denominations and accepted coins); `swapFee` from the market.

**Buttons to enable:**
- "Buy $X <store> gift card" → `api.spendReview(...)` then the normal send review screen (amount large, one sentence, fee, total), then Rust's own approval window (pentest F-17). Nothing pays from the page itself. The daily sending limit and the 24-hour new-address wait apply as for any send.
- After paying, show step 3 from the prototype: "Your $X <store> gift card is ready" with the code. Codes are stored encrypted with the wallet, shown in Activity, never logged.

**Turn off the preview:** `<SoonTitle soon={false}>`, remove `<PreviewNote>`.


## Meme Markets

**Files:** `src/screens/soon/MemeMarkets.tsx` (screen), `MemeMarkets.data.ts` (types + `SAMPLE_MEME_MARKETS`), `meme.css`, `MemeMarkets.test.tsx`.
**Shown:** Advanced mode, sidebar "Meme Markets" with a Coming soon tag. Props `{ advanced, go, data? }`. `data` defaults to the sample.
**Waits on:** the Keystead market (a custodial AMM, ADR 0010), the token rules (Meme Markets design notes §8; reserved numbers in ADR 0062), and the consensus/KIP work below. Nothing here may be wired before the market exists.

### Data the backend must provide (`MemeMarketsData`)

| Field | Source | Suggested call |
|---|---|---|
| `tokens: MemeToken[]` | Chain index of token-creation transactions plus curve/batch/pool state. `id` is the creation txid, never the ticker. | `api.memeTokens(filter, sort, query)` → Rust `meme_tokens`. Paged; server-side sort limited to `holders`, `depth`, `new`. **Never offer volume sorting.** |
| `holders`, `top10Pct`, `traders24h` | Indexer over token outputs | part of `meme_tokens` / `meme_token(id)` |
| `volume24hKstd`, `selfTrades24hKstd` | Indexer; self-trade heuristic (same-cluster in/out) | part of `meme_token(id)`; the screen shows volume minus self-trades |
| `raisedKstd`, `priceKstd`, `poolKstd`, `batchMinutes`, `stage` | Curve/batch/pool state from consensus | `meme_token(id)` |
| `supply`, `decimals`, `rewardPct/Years`, `burnable`, `treasuryPct/Years`, `multisig`, `lockMonths`, `vestMonths`, `creatorPct` | The token's creation parameters (immutable) | `meme_token(id)` |
| `held: HeldToken[]`, `createdIds` | wallet-core: this wallet's token outputs and creations | `api.memeHoldings()` → `meme_holdings` |
| `kstdUsd` | The price feed (ADR 0090), `null` until KSTD has a price; the "about $" lines are then hidden | existing price source |
| `creationFeeKstd`, `graduateAtKstd` | Consensus constants. **Placeholders (10 / 50,000) until decided.** | `api.memeRules()` → `meme_rules` |
| `launchDate` | Per token: lock dates come from that token's batch-settle block. Replace the single sample date with a per-token `settledAt`. | in `MemeToken` |

Descriptions, names, tickers and site links are untrusted user content: render as text only (already `className="untrusted"`), never as HTML or links without the "not checked" note.

### Buttons that enable when wired (all disabled now via `SoonButton`)

Each one builds and checks in Rust, shows the app's review, and is approved in the OS window (pentest F-17). The page itself never signs.

- **Review buy / Review sell / Review order** (token page): `api.memeQuote(id, side, amount, slippageBp)` → review screen ("Check before you buy/sell/order", big amount, one sentence, creator lock line, Go back), then `confirm_meme_trade` through the approval window. Batch orders: capped at 1% of supply per address in consensus; the slippage limit is enforced in the transaction, not the UI.
- **Create TICKER for N KSTD** (Create, step 3): `api.memeCreatePreview(draft: TokenDraft)` returns the canonical parameter set, fee and first-buy estimate. Then `confirm_meme_create` through the approval window. Rust re-validates everything the form checks (name 2–32, ticker 2–8 `[A-Z0-9]`, description 10–280, supply 1,000–10^12, decimals 0/2/8, reward/treasury/lock enums), and also checks the agree tick was given.
- Advanced-only draft fields (custom supply, reward curve, vesting, 2-of-3 keys, treasury, site) must be ignored or refused by Rust when Advanced is off. The UI already drops them, but Simple mode changes only what is shown, never what is allowed, so Rust must accept them from either mode or neither. Decide which, and say so in the ADR.

### Consensus / KIP dependencies

- Token creation transaction type, with immutable parameters and the id = creation txid.
- Launch rules fixed by consensus: 10-block batch with a single clearing price; 1% per-address batch cap; sniper fee 10%→normal over 60 blocks, paid into the token's pool; graduation at the constant; pool locked forever on graduation.
- Holder rewards: a supply reserve paid on a fixed schedule (flat or front-loaded), with a minimum stake age of 1 day.
- Creator lock and vesting enforced as timelocks on the creator's outputs; 2-of-3 multisig control; a public treasury release schedule.
- Holder-only burning.
- Fixed-point math only, with test vectors and property tests (`engineering-rules.md`, Determinism).
- New features only via KIP, activated by miner signalling. The "How to propose a feature" text describes this process; link it to the real KIP repository once it exists.

### Not yet designed

Picture upload (PNG/JPG under 200 KB) and the "website verified" proof are described in the copy but have no backend or UI yet. The colour tile stands in for the picture.


## Explorer (`screens/soon/Explorer.tsx`, display rules in `Explorer.data.ts`): wired

**Wired (2026-10-29)** to app-core's `explorer.rs`, a read-only module that imports nothing from the wallet or key code (a test checks its `use` lines). It moves to `crates/explorer` when the public web explorer is built. Advanced mode only.

- `api.explorerSummary()` → `explorer_summary`: the final height (hint "final checkpoint"), KSTD issued and the cap, the dev fund (hint: "on chain, checked here" or "reported by nodes"), the next halving and about how long until it, and each lane's share of the last 100 blocks. Amounts are exact decimal strings.
- `api.explorerBlocks(before, limit)` → `explorer_blocks`: at most 50 a call, newest first, genesis left out. Each row has height, hash, lane, source (ADR 0097: "Native CPU" or "Merged with Monero" for RandomX, "Merged (AuxPoW)" or "Native" for SHA-256 and Scrypt, "Native" for KawPow), the votes the next block carried ("—" while none: the tip, or voting not in force), and status: `Final` below the final height, `Rejected by vote` if the next block's votes cancelled it, otherwise `Confirming`.
- `api.explorerLookup(query)` → `explorer_lookup`: read in Rust (at most 100 characters). A height (`823`, `#823`, `1,234`) or a 64-character block hash finds the block. An address, or a 64-character id that is no block, says "Transaction and address search come with the address index".
- **Light mode:** lane, height, hash, Final and "Rejected by vote" are the light client's own checks. It keeps only a hash of each proof and counts no votes, so the source and votes cells say "Not checked in light mode", and the figures say "reported by nodes" (or "—" when fewer than two nodes agree). Its headers go back only so far, so the list and search stop there.

**Still to come:** the address index (transaction and address search, and the privacy note on the first lookup of someone else's address, `explorer.md`); finality participation for "N / M signed" (it needs an accessor inside the finality code); the dev fund's payment count (an index); a block detail view.

## Predict (`screens/soon/Predict.tsx`, sample in `Predict.data.ts`)

**Depends on:** consensus work and a KIP: market templates, parimutuel pools, resolution from chain data, claim txs (`prediction-markets.md`). Deferred until after launch and security testing. Testnet-only behind a feature flag until the owner enables it, after a CFTC-focused legal review. Advanced mode only at first.

**Replace the sample with:**
- `api.predictMarkets(): Promise<PredictQuestion[]>`: open markets from consensus state: template kind, question in plain words, `yesPct` = YES pool / total (pool ratios, nobody sets odds), plus close and resolution heights and pool sizes.
- `fee` from consensus (1% of winnings: 0.5% dev fund, 0.5% LP; folded into the resolving block's coinbase outputs).

**Buttons to enable:**
- "Yes" / "No" → an amount step, then a review stating "If you're right, you'd get about X KSTD", the 1% fee, and "Bets are final. You can lose what you put in.", then Rust's approval window (pentest F-17). Bet txs are built and signed in Rust only.
- Later: "Claim" on resolved markets (claim tx, never expires).

**Never:** questions on outside prices, sports, elections or real-world events; markets insiders control; markets that pay for harming the network (`prediction-markets.md`).

**Turn off the preview:** `<SoonTitle soon={false}>`, remove `<PreviewNote>`.


## KeyPay (`screens/soon/KeyPay.tsx`): the till wired

**Wired (2026-10-30)**, following `docs/design/keypay-pos-prototype.dc.html` trimmed for v1 (owner, 2026-10-30): "Open the till", type amounts, Charge; the customer picks Bitcoin or Litecoin and scans a code for an address used for that sale only; the till says Paid once the full amount is in a block, and when the coins can be spent. Dollars are added up and priced in Rust at a price at most 15 minutes old, rounded up; the price holds 10 minutes, and a late full payment still counts. Less than asked is shown, never taken as paid. Addresses (owner, 2026-10-30, option a): from the wallet's own receive chain; a never-paid one is reused three days (and three days of blocks synced) after its sale started, never for a payment of an earlier sale's exact amount, a paid one never; at most 15 wait unpaid, and the wallet refuses a 17th unused receive address in a row whatever the record says, so every restore's gap holds (20 in Sparrow and Electrum); a sale replaced during a visit is still watched; only payments in a block from the sale's time (less 2 hours) count; one till per recovery phrase. The Paid screen says how deep ("Paid · in 1 block"). KSTD is greyed until it has a dollar price; SOL until a sale can be told apart on its one address (a Solana Pay reference). Sales are kept in a plain `keypay.json` (at most 50, read as hostile input; history encryption at rest: ADR 0122). Nothing signs or sends.

The rest of this section is what comes after v1.


**Depends on:** the core wallet being fully built and security tested. "Have it sold for you" also needs the Keystead market.

**What it needs when built:**
- A merchant profile kept locally (name, logo), never uploaded.
- "Charge": `api.paymentLink(amount, message)` already exists (Receive's "Ask for an amount"); KeyPay is a full-screen version of it, plus watching for the payment (`history` / arriving payments) and saying "Paid" when it lands. Payments land in this wallet: no custody.
- Optional auto-sell to a steady amount: market swap after receipt, with its own review and approval (pentest F-17).

**Buttons to enable:** "Set up KeyPay" opens the merchant setup.

**Turn off the preview:** `<SoonTitle soon={false}>`, remove `<PreviewNote>`.


## Taxes and reports (`screens/soon/Reports.tsx`, sample in `Reports.data.ts`; opened from Home's "Tax report")

**Depends on:** dollar values at the time of each event, which need a price history. KSTD has no market price yet (ADR 0094 PRICE_NOTE); BTC/LTC/SOL need a historical price source (see the price-feed decision, ADR 0090). Market and pool lines wait for the market and pools.

**Replace the sample with:**
- `api.taxYears(): Promise<number[]>`: years with activity, newest first.
- `api.taxSummary(year): Promise<TaxYear | null>`: computed in Rust from this wallet's own history: mining income, staking income, pool fees, trade count, realised gains/losses, network fees, each valued at the time it happened. Amounts as exact decimal strings.

**Wired (2026-10-29): "Full history (CSV)"** → `api.exportHistoryCsv()` → `export_history_csv`. The OS save dialog asks where; the file is built in Rust (app-core's `history_csv.rs`) and written on this computer, never uploaded.
- Columns: `date_utc,coin,direction,amount,fee,txid,status`, newest first (payments not in a block yet on top), CRLF line ends.
- KSTD: `amount` without the fee, `fee` apart; directions mining reward, staking reward, staked, unstaked, to self, sent, received. An heir's notice that the owner moved their own coins (ADR 0051) isn't a row: nothing of this wallet's moved.
- Bitcoin and Litecoin: received less sent, as Home's Activity counts them, so change is never a payment. An outgoing amount therefore includes its fee (the `fee` column repeats it).
- Every cell is text a spreadsheet can't run: control and bidirectional characters dropped, a leading `= + - @` defused, quoted when needed.
- At most 10,000 rows per coin. Past that the screen says "N rows saved; older payments beyond DATE not included". Coins not in the file say why ("Bitcoin: …" when it is off, "Solana: …" while no SOL history is kept). Never cut silently.
- The download card shows for every year now, since the full history doesn't depend on one (a year with no totals used to hide it).

**Still a preview:** the year tiles and "Tax report for YEAR (CSV)" (`export_tax_csv(year)`), which need price history. The title keeps its Coming soon tag and the preview note says only the totals are samples.

**Keep:** "This is not tax advice; check the rules where you live."

**Turn off the preview** once the totals are real: `<SoonTitle soon={false}>`, remove `<PreviewNote>`.


## Mine: "Join a pool" (`screens/Mine.tsx`, data `soon/MiningPools.data.ts`)

**Waits on:** roadmap phase 6, which is the pool server, the stratum client and the 1% official pool fee in the pool software (not consensus).

**What's on screen now:**
- The "How do you want to mine?" card has "Mine solo" selected (it's real: the app mines against its own node) and "Join a pool" marked coming soon.
- Under it, a labelled preview table of sample pools.

| Sample | Real source (suggested) | Type |
|---|---|---|
| `SAMPLE_MINING_POOLS` | `api.miningPools()` → Rust `mining_pools`: pools announced on chain or in a signed list; power and network share computed from shares and blocks the node sees | `MiningPool[]` (feeBp and shareBp in basis points; rates as backend-formatted strings) |
| `LARGE_POOL_BP` | stays a UI constant (the decentralization nudge) | number |

**Done on test networks (2026-10-31):** `api.miningPools()` → Rust `mining_pools` lists the official pool from its own stats (`kstd-pool serve --stats`, `GET /stats`; `KEYSTEAD_POOL_STATS` points at it, regtest defaults to `http://127.0.0.1:3380`, testnet to the pool server `http://162.35.47.84:3380` since 2026-11-18), with "–" for any figure it doesn't give, and no sample pools. With "Join a pool" chosen, Start passes the chosen pool's address per lane (Advanced: as typed) to `minerStart` / `minerStartGpu`, which mine for it through the miner's stratum client; each lane shows its shares. "Coming soon" and the preview note stay on mainnet only, where the list is still the sample preview.

**When wired:**
- "Join a pool" becomes selectable, and each pool row becomes a button.
- Picking a pool calls `api.minerSetPool(id)`, then the existing Start button starts the stratum client.
- No money moves and there are no keys to share: payouts go to a receive address.
- Keep the warning on pools with a large share of blocks.

## Earn: helper node and "More ways to earn" (`screens/Stake.tsx`)

**What's on screen now:**
- The right pane's "How it earns" shows two choices. "While the app is open" is real and selected; "Helper node" is coming soon.
- The left pane has a disabled "+ Run a helper node" button.
- "More ways to earn" links to Pools, which is a preview.

**Waits on:** vote delegation, which is a later phase (`service-nodes.md`, `docs/spec/delegation.md`). Delegation hands over voting rights only, never funds.
- Suggested calls: `api.helperNodes()` (list, fee, uptime), `api.delegateStake(stakeId, nodeId)` with a Rust review step and OS approval, and `api.runHelperNode(fee)` for the always-on node side.
- The stake's "Estimated per year" is display-only today: amount × the published rate. Move it to Rust once delegation fees enter the figure.

## Chat: official channels (`screens/Chat.tsx`)

**Wired (2026-11-01):** `api.channels()`, `api.channelMessages(id)`, `api.channelPost(id, text)` (open rooms only; Rust refuses the team channel) and `api.channelVote(id, postId)`.
- **Format:** `keystead_wire::room`. Every message is Ed25519-signed over `"KSTD/channel-post/v1"` and its encoding (version, network, channel, kind, time, body, author). One gate, `room::check`, is used by relays before storing and by the wallet before showing.
- **Team posts:** signed by a key in `room::team_keys(network)`. Regtest has a public test key, `REGTEST_TEAM_TEST_PHRASE`, which is worthless. Testnet and mainnet have none yet (DECISION #56, #57), so nothing there is labelled as the team's. Team posts and hides go in the team room, which a relay fills only with team-signed messages.
- **Open rooms:** anyone with a relay stamp can post (`room_stamp_bits`, 2 bits over the relay's terms). Posts are signed by the wallet's room key (`ChatKeys::room`: its own HKDF label, apart from the chat identity and the wallet keys). Votes are counted in Rust, once per room key, in Suggestions and Requests only.
- **Relays:** `RelayConfig::rooms`. A room is public to read, nobody can delete from it, and when full its oldest messages are dropped. The team room keeps messages a year. Relays without rooms answer "stored" but serve nothing, so the wallet reads each post back before saying it was posted.
- **Owner tools:** `kstd-keytool team-key new|regtest`, `team-sign`, `team-hide` (offline), and `kstd-channel-publish` (online, never holds the key).
- **"Coming soon"** stays only where Rust gives a channel a note: mainnet, no relays, or testnet's team channel until its key ships.
- **Not built (needs a design pass first):** the Mute button and "Joined automatically", "+ Add contact" on General chat posts, and the team's status per suggestion ("Planned", "Under review").

## Home (`screens/Main.tsx`)

- **"Tax report"** opens Taxes and reports (preview).
- **Activity filters** are All, Received, Sent, Mining and Staking. Add Trades and Pools once the market exists; `shows()` is the filter function.
- **Pools summary card and the "In the Keystead market and pools" line:** wire them to the same position data as Pools.

## Games (`screens/soon/Games.tsx`)

**Decided (owner, 2026-10-29):** Texas Hold'em, blackjack, crash and quick games, played **for fun only** with free chips. Real-value play is **deferred behind a legal review**, the same way prediction markets were (ADR 0014). Record this in an ADR.

**Rules the design must keep:**
- **Chips have no value.** They can't be bought, sold, sent or turned into coins. A free amount arrives daily. Chips that can be bought would make this a sweepstakes or gambling product in many places.
- **Games never touch the wallet's money.** Nothing links a table or a result to a payment: no buy-in, no "settle up" button, no payment request from a game. Payments in chat stay ordinary wallet use with no game context.
- **The terms of use say it outright:** no wagering real money on games.

**Needs, when built:**
- **Card shuffling:** dealing between players without a trusted dealer needs mental-poker cryptography, which the project's rules forbid writing ourselves (`engineering-rules.md`, Security). With no audited library, For fun tables use a dealer that runs on the hosting player's app or a game relay, and the screen says so.
- **Randomness:** blackjack and crash use commit-reveal randomness so results can be checked.
- **Tables with friends:** tables run over the existing encrypted chat relays (`api.gamesTables()`, `api.gamesJoin(tableId)`). Chips are a local or relay-side balance with no on-chain presence.
