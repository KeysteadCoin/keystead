//! Limit and stop orders resting against a pool (`docs/design/
//! liquidity-pool-and-market.md`, "Order execution rules").
//!
//! - An order sells exactly `amount_in` of one asset for the other asset of
//!   one pool. The input is held in escrow from placement, so a triggered
//!   order can never fail for lack of funds.
//! - Prices are the buy asset's base units per sell asset's base unit, times
//!   `PRICE_SCALE`.
//! - A limit order fills, in full, through the normal swap path (same fees)
//!   once the swap's own average price is at least `min_price`. So it never
//!   fills worse than its limit; if the pool has moved past the limit it
//!   fills at the pool's better price.
//! - A stop order waits until the pool's spot price of the sell asset falls
//!   to `trigger` or below, then behaves as a limit order at `min_price`.
//! - Orders are checked after every swap on their pool, oldest first (ids
//!   are issued in time order); expired orders are refunded.
//! - No fee unless filled; at most 50 open orders per account; expiry 1 to
//!   90 days, default 30 (ADR 0016 #24, ADR 0069 #17).
//!
//! Fills are all-or-nothing: an order whose whole amount can't meet its
//! limit waits. This keeps "fills exactly once" trivially true.

use crate::asset::{Asset, Pair, Units};
use crate::market::{Account, OrderId};
use crate::price::Price;

pub const MAX_OPEN_ORDERS: usize = 50;
pub const DAY_SECS: u64 = 24 * 60 * 60;
pub const MIN_ORDER_EXPIRY_SECS: u64 = DAY_SECS;
pub const MAX_ORDER_EXPIRY_SECS: u64 = 90 * DAY_SECS;
pub const DEFAULT_ORDER_EXPIRY_SECS: u64 = 30 * DAY_SECS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    Limit {
        min_price: Price,
    },
    /// Stop-loss: Advanced mode only (ADR 0069 #17); the engine doesn't
    /// know about modes, the app enforces that.
    Stop {
        trigger: Price,
        min_price: Price,
    },
}

/// What a user asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderRequest {
    pub sell: Asset,
    pub buy: Asset,
    pub amount_in: Units,
    pub kind: OrderKind,
    /// `None` means the 30-day default.
    pub expires_in_secs: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub id: OrderId,
    pub owner: Account,
    pub pair: Pair,
    pub sell: Asset,
    pub buy: Asset,
    /// Held in escrow until the order fills, is cancelled or expires.
    pub amount_in: Units,
    pub kind: OrderKind,
    /// A stop order whose trigger has been reached.
    pub triggered: bool,
    pub placed_at: u64,
    pub expires_at: u64,
}

impl Order {
    /// The lowest average price this order accepts.
    pub fn min_price(&self) -> Price {
        match self.kind {
            OrderKind::Limit { min_price } | OrderKind::Stop { min_price, .. } => min_price,
        }
    }
}

/// What happened to an order while the book was checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderEvent {
    Triggered {
        id: OrderId,
    },
    Filled {
        id: OrderId,
        owner: Account,
        amount_in: Units,
        amount_out: Units,
    },
    Expired {
        id: OrderId,
        owner: Account,
        refund: Units,
    },
}
