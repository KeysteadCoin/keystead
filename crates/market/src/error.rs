use thiserror::Error;

use crate::asset::{Asset, Pair, Units};
use crate::market::{Account, LotId, OrderId};

/// Everything the engine can refuse. A refused operation changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MarketError {
    #[error("arithmetic overflow")]
    Overflow,
    #[error("amount must be above zero")]
    ZeroAmount,
    #[error("a pair needs two different assets, got {0} twice")]
    SameAsset(Asset),
    #[error("{0} is not in this pair")]
    AssetNotInPair(Asset),
    #[error("no pool for {0}")]
    UnknownPool(Pair),
    #[error("pool {0} already exists")]
    PoolExists(Pair),
    #[error("not enough {asset}: need {needed}, have {available}")]
    InsufficientBalance {
        asset: Asset,
        needed: Units,
        available: Units,
    },
    #[error("pool {0} is not open for trading")]
    NotTrading(Pair),
    #[error("swaps on pool {0} are paused")]
    Paused(Pair),
    #[error("pool {0} holds no liquidity")]
    EmptyPool(Pair),
    #[error("pool {0} is in its pre-opening freeze")]
    Frozen(Pair),
    #[error("pool {0} is open for trading: its opening window has closed")]
    WindowClosed(Pair),
    #[error("nothing deposited in the opening window of {0}")]
    NothingInWindow(Pair),
    #[error("the first deposit into {0} needs both assets")]
    FirstDepositNeedsBothSides(Pair),
    #[error("pool {0} has no reference price; it can't take a first deposit or trade")]
    NoReference(Pair),
    #[error("price is {deviation_bps} bps from the reference, above the {limit_bps} bps limit")]
    ReferenceMismatch {
        deviation_bps: u128,
        limit_bps: u128,
    },
    #[error("buy side holds {have_micro_usd} micro-USD, below the {need_micro_usd} minimum")]
    BelowMinimumLiquidity {
        have_micro_usd: u128,
        need_micro_usd: u128,
    },
    #[error("pools without KSTD take no deposits while the deposit caps apply (ADR 0085)")]
    NonKstdPoolsClosedUnderCaps,
    #[error("the trade would move the price outside the {band_bps} bps guard band")]
    OutsideGuardBand { band_bps: u128 },
    #[error(
        "the trade would move the pool price {impact_bps} bps, above the {limit_bps} bps limit"
    )]
    PriceImpactTooHigh { impact_bps: u128, limit_bps: u128 },
    #[error("the pool can't supply that much")]
    InsufficientLiquidity,
    #[error("the trade is too small to return anything")]
    ZeroOutput,
    #[error("slippage limit hit: would get {actual}, limit {limit}")]
    SlippageExceeded { actual: Units, limit: Units },
    #[error("no route from {from} to {to}")]
    NoRoute { from: Asset, to: Asset },
    #[error("unknown position {0:?}")]
    UnknownLot(LotId),
    #[error("{0:?} is not the owner")]
    NotOwner(Account),
    #[error("position holds fewer shares than requested")]
    InsufficientShares,
    #[error("position already has an active commitment")]
    AlreadyCommitted,
    #[error("withdrawals are halted pending reconciliation")]
    WithdrawalsHalted,
    #[error("time went backwards")]
    TimeWentBackwards,
    #[error("no USD price for {0}")]
    MissingUsdPrice(Asset),
    #[error("the KSTD bonus rewards flag is off")]
    BonusDisabled,
    #[error("the KSTD bonus is paid only into pools with KSTD")]
    BonusNeedsKstdPool,
    #[error("the pool has no warmed-up depositors to pay a bonus to")]
    NoBonusRecipients,
    #[error("at most {0} open orders per user")]
    TooManyOrders(usize),
    #[error("order expiry must be between 1 and 90 days")]
    BadExpiry,
    #[error("unknown order {0:?}")]
    UnknownOrder(OrderId),
    #[error("invalid fee schedule")]
    InvalidFeeSchedule,
    #[error("the pool changed since the quote was made")]
    StaleQuote,
    #[error("the dev fund never provides pool liquidity")]
    DevFundNeverProvidesLiquidity,
    #[error("price must be above zero")]
    ZeroPrice,
}
