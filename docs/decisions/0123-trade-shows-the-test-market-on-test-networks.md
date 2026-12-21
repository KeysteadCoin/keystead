# ADR 0123: Trade shows the test market on test networks, read-only

**Status:** decided (owner, 2026-10-31). Wallet UI only: no wire, consensus or market-rule change.

## Context

The wallet has a test market (app-core `trade.rs`): `crates/market` run in process, on regtest and testnet only, with made-up pools and test balances that are never the wallet's coins. Its commands give real quotes, routes, price impact, the slippage minimum, limit and stop orders, the order book and the opening window. The Trade screen's layout had no place to say "test coins", and its "you have" line is the wallet's own balance.

Options considered: (a) keep the screen on sample data until the market server exists; (b) wire it to the test market on test networks with a "Test market" tag and enable trading with test coins; (c) as (b), but with the trade and order buttons left off.

## Decision: option (c)

- **On test networks** (regtest and testnet), Trade shows the test market's figures, read-only: quotes, the order book and the opening window, with a **"Test market"** tag beside the title.
- **Trades and orders stay disabled:** Review/Confirm and the order buttons remain "coming soon" buttons, so nothing that looks like a real trade can be made.
- **Mainnet keeps the sample (preview) data** until the custodial market opens (ADR 0103).

## Why

Testers see the real engine's quotes and the opening window without any trade that looks real. Enabling trades on test coins, option (b), can follow once the read-only screen has been looked at.
