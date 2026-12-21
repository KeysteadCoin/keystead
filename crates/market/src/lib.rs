//! The custodial market's engine: constant-product pools, swaps and
//! routing, fees, positions with warm-up and loyalty, deposit caps, the
//! circuit breaker and guard band, and resting limit/stop orders.
//!
//! A pure library. No networking, storage, clock or randomness: the market
//! server calls it with the time, prices and confirmed deposits, and moves
//! coins on chains from what it returns. Integer fixed-point only; every
//! rounding goes the pool's way and is documented where it happens
//! (`docs/design/market-engine.md` lists them all). Not consensus code, but
//! rounding errors here lose real money, so it gets an independent review
//! like consensus code (engineering-rules.md, Review).

pub mod asset;
pub mod caps;
pub mod error;
pub mod fee;
pub mod market;
pub mod orders;
pub mod pool;
pub mod price;
pub mod reference;

#[cfg(test)]
mod tests;

pub use asset::{Asset, Pair, Side, Units};
pub use caps::{CapOutcome, DepositCaps};
pub use error::MarketError;
pub use fee::{FeeBreakdown, FeeSchedule};
pub use market::{
    Account, LiquidityAdded, LotId, Market, MarketConfig, Now, OrderId, Quote, SwapKind, UserId,
};
pub use orders::{Order, OrderEvent, OrderKind, OrderRequest};
pub use pool::{Guard, HopQuote, LoyaltyTier, OpeningPreview, Pool, PoolKind, Removed};
pub use price::{Price, UsdPrice, UsdPrices, PRICE_SCALE};
pub use reference::{aggregate_reference, circuit_breaker, BreakerDecision, SourceQuote};
