# Plan: from Trade's test market to the real one (needs the owner's sign-off)

Status: **plan only** (2026-10-31). What exists is a test market:
app-core's `trade.rs` runs `crates/market` in process on regtest and testnet,
with made-up pools and test balances (`fcd0672`). Nothing reaches custody or
holds a key. This plan covers what replaces it. The custody parts (deposits,
sweeps, withdrawals, reconciliation, the caps) were out of bounds for this plan and
are the owner's to approve. Nothing here changes the caps, the fees, consensus
or the fund addresses.

## What stays

- **The engine.** `crates/market` is reviewed, integer fixed-point and pure.
  The server calls it with the time, chain height, prices and confirmed
  deposits, and moves coins from what it returns.
- **The wallet's commands.** `market_info`, `markets`, `preview_trade`,
  `confirm_trade`, `preview_order`, `confirm_order`, `cancel_order`,
  `my_orders`, `market_book` and `market_opening` keep their shapes. Behind
  them, the in-process `TestMarket` gives way to a client of the market
  server. The rule that a trade is done only from the preview Rust holds,
  through the native dialog, stays.

## What is new

1. **The market server** (a new binary over `crates/market`).
   - It holds the one `Market` and persists it after every change: an
     append-only log of inputs plus snapshots, replayed on start. The
     engine's `Market` is `Clone` and deterministic, so a replay reproduces
     it exactly.
   - It feeds the engine `Now` from the KSTD chain: height and block time,
     never its own clock for heights.
   - It pushes reference prices: the multi-exchange median
     (`aggregate_reference`) for the circuit breaker and the window minimums.
2. **Accounts.** A user is identified by a key that only signs market
   requests. It is not the chat identity (ADR 0037) and not a spending key.
   Each request is signed and carries a nonce; the server never sees the
   wallet's keys. *Needs a decision: it touches key handling.*
3. **Custody hookup** (`crates/custody`, a stub today). Every credit goes
   through the engine's `credit_deposit` and these rules:
   - a KSTD deposit only once finality covers it;
   - other coins at their per-chain depths;
   - the caps cut a deposit and refund the excess (ADR 0085), and the
     wallet shows the room left before it gives an address;
   - withdrawals go out in the 10 randomized batches a day, from the hot
     float only, with reconciliation after each batch and a halt on any
     mismatch;
   - no code path holds a cold key.

   *All of this is custody flow: plan only, for the owner's approval.*
4. **Trade history and candles.** The server records each fill (pair, side,
   amounts, price, time, no account). From that it serves `market_trades`
   and `market_candles`, and `my_trades` to the signed account.
5. **Proof of reserves and liabilities.** A Merkle sum tree over the
   balances, its root posted on the KSTD chain, and each wallet checking
   its own leaf (`docs/design/liquidity-pool-and-market.md`).

## Order of work (suggested)

1. The server with persistence and replay, on regtest, with test credits
   only. That is the test market moved out of process, with no custody.
2. Signed requests and accounts (after the key decision).
3. Fills, history and candles; wire the Trade screen (ADR 0123).
4. Custody, as its own reviewed phase (roadmap phase 9).
5. Proof of reserves; trigger 2's audit before the caps lift.

## Decisions this needs

- What the Trade screen shows before the real market (since decided, ADR 0123).
- The market account key: a dedicated key derived from the seed, signing
  market requests only (recommended), or one held by the server.
- Open Decision #3's multisig threshold and key holders, before custody.
