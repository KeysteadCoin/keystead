//! The market: every pool, the users' ledger balances, the fund accounts
//! and the order book, behind one set of operations.
//!
//! - **Pure and deterministic.** No clock, no randomness, no I/O. Every
//!   mutating call takes `now` (block height and timestamp) from the caller,
//!   and time may not go backwards. Only ordered collections are used.
//! - **All or nothing.** A mutating call works on a copy of the state and
//!   keeps it only if every step succeeded, so a refused call changes
//!   nothing. (Simple and safe; a server with many pools may later want
//!   finer-grained undo.)
//! - **Conservation.** Per asset, what the ledger holds (balances, pool
//!   reserves, fee pots, opening windows, order escrow) always equals what
//!   was credited from chains minus what was withdrawn to them.
//!   [`Market::held`] and [`Market::net_inflow`] let the caller check it,
//!   and reconciliation compares the same figure with the chains.
//!
//! What the caller must do before calling in: credit a deposit only once
//! its chain has confirmed it (KSTD: once a finality checkpoint covers it),
//! and supply prices (USD prices for the caps and minimums, a reference
//! price for pools without KSTD) from the multi-exchange median.

use std::collections::BTreeMap;

use primitive_types::U256;

use crate::asset::{Asset, Pair, Side, Units};
use crate::caps::{CapOutcome, DepositCaps};
use crate::error::MarketError;
use crate::fee::FeeSchedule;
use crate::orders::{
    Order, OrderEvent, OrderKind, OrderRequest, DEFAULT_ORDER_EXPIRY_SECS, MAX_OPEN_ORDERS,
    MAX_ORDER_EXPIRY_SECS, MIN_ORDER_EXPIRY_SECS,
};
use crate::pool::{
    Guard, HopQuote, LoyaltyTier, OpenDecision, OpeningPreview, Pool, PoolKind, Removed,
    WindowRules, PRICE_IMPACT_WARN_BPS,
};
use crate::price::{ratio_deviation_bps, Price, UsdPrices, MICRO_USD, PRICE_SCALE};
use crate::reference::{
    circuit_breaker, guard_band_bps, min_liquidity_micro_usd, BreakerDecision,
    REFERENCE_TOLERANCE_BPS,
};

/// KSTD pools open for trading at the start of stake voting (ADR 0069
/// #27, ADR 0042): block 20,160 on mainnet.
pub const MAINNET_KSTD_OPEN_HEIGHT: u64 = 20_160;
/// ... and 2,016 on testnet.
pub const TESTNET_KSTD_OPEN_HEIGHT: u64 = 2_016;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(pub u64);

/// Who holds a ledger balance or a pool position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Account {
    User(UserId),
    /// Receives the 0.05% dev part of every swap. Never deposits into pools.
    DevFund,
    /// Receives the 0.05% LP part and all fee rounding dust; holds the
    /// protocol-owned liquidity.
    LpFund,
}

/// A pool position (one deposit's shares).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LotId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrderId(pub u64);

/// The caller's notion of now: the chain height (KSTD opening, freeze) and
/// a timestamp in seconds (warm-up, commitments, order expiry). The engine
/// never reads a clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Now {
    pub height: u64,
    pub time: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketConfig {
    pub fees: FeeSchedule,
    pub caps: DepositCaps,
    /// [`MAINNET_KSTD_OPEN_HEIGHT`] or [`TESTNET_KSTD_OPEN_HEIGHT`].
    pub kstd_open_height: u64,
    /// The KSTD depositor bonus ("liquidity mining", paid from the LP fund).
    /// **Off, and never to be turned on without the owner's explicit
    /// approval after post-launch trigger 2's legal review**
    /// (liquidity-pool-and-market.md, ADR 0016 #25, ADR 0085 #3):
    /// project-paid yield on customer deposits is what regulators pursued
    /// in crypto "earn" programs.
    pub kstd_bonus_enabled: bool,
    /// A KSTD opening window opens only if its KSTD side holds at least
    /// this much ([`KSTD_WINDOW_MIN_KSTD`] by default).
    pub kstd_window_min_kstd: Units,
    /// ... and its other side is worth at least this, in micro-USD at the
    /// last [`Market::set_usd_prices`], if that is at most
    /// [`USD_PRICE_MAX_AGE_SECS`] old ([`KSTD_WINDOW_MIN_OTHER_MICRO_USD`]).
    pub kstd_window_min_other_micro_usd: u128,
    /// ... and each side has at least this many depositors holding shares
    /// at opening ([`KSTD_WINDOW_MIN_DEPOSITORS`]).
    pub kstd_window_min_depositors: usize,
    /// No one depositor counts for more than this percent of a side in the
    /// opening price; the excess is returned at opening
    /// ([`KSTD_WINDOW_MAX_DEPOSITOR_PCT`]).
    pub kstd_window_max_depositor_pct: u128,
    /// A depositor counts toward [`Self::kstd_window_min_depositors`] only
    /// with at least this much KSTD on the KSTD side
    /// ([`KSTD_WINDOW_COUNT_MIN_KSTD`]) ...
    pub kstd_window_count_min_kstd: Units,
    /// ... and with at least this much value on the other side, in
    /// micro-USD at the same fresh price as the minimum
    /// ([`KSTD_WINDOW_COUNT_MIN_OTHER_MICRO_USD`]). While it is above zero
    /// an opening needs a fresh price even if
    /// [`Self::kstd_window_min_other_micro_usd`] is zero.
    pub kstd_window_count_min_other_micro_usd: u128,
}

/// The KSTD side's minimum for a window to open. KSTD has no price before
/// its pools open, so this is an amount.
// Owner, 2026-10-26 (ADR 0089): 1,000 KSTD, about 1.4% of the roughly
// 70,500 KSTD that proof of work issues before block 20,160 (4.994 x 70% x
// 20,160) and about five hours of all PoW issuance: more than one small
// miner can bring alone, small enough for the community to reach.
pub const KSTD_WINDOW_MIN_KSTD: Units = Units::new(1_000 * 100_000_000);

/// The other side's minimum for a window to open, in micro-USD.
// Owner, 2026-10-26 (ADR 0089): $5,000. Under ADR 0085's $500-per-user cap
// that takes at least 10 depositors, so one person can't set the opening
// price with a token deposit, and it sits well inside the $25,000 total cap.
pub const KSTD_WINDOW_MIN_OTHER_MICRO_USD: u128 = 5_000 * MICRO_USD;

/// The USD prices recorded by [`Market::set_usd_prices`] count as missing
/// once they are older than this, in the seconds of [`Now::time`]. A KSTD
/// window reaching its open height without a fresh price doesn't open.
// Owner, 2026-10-26 (ADR 0089): 1 hour. The caller pushes a median every
// block or so; an hour tolerates a short feed hiccup but never lets a
// days-old price decide whether the other side met its minimum.
pub const USD_PRICE_MAX_AGE_SECS: u64 = 60 * 60;

/// Each side of a KSTD window needs at least this many distinct depositors
/// holding shares at opening (owner, 2026-10-26, ADR 0089), so a handful of
/// accounts can't set the opening price between them. Counted after the
/// per-depositor cap and the return of deposits too small for a share.
pub const KSTD_WINDOW_MIN_DEPOSITORS: usize = 10;

/// One depositor counts for at most this percent of a side in the opening
/// price (owner, 2026-10-26, ADR 0089). What they put in above it is
/// returned to their balance when the pool opens, so the reserves match the
/// price exactly.
pub const KSTD_WINDOW_MAX_DEPOSITOR_PCT: u128 = 25;

/// What a KSTD-side depositor needs there, after the cap, to count toward
/// [`KSTD_WINDOW_MIN_DEPOSITORS`] (owner, 2026-10-26, ADR 0089): a
/// fixed 10 KSTD (which happens to be 1% of the side's minimum).
/// Fixed rather than a share of the side, so a late large deposit can't
/// push others under it and stop the pool opening.
pub const KSTD_WINDOW_COUNT_MIN_KSTD: Units = Units::new(10 * 100_000_000);

/// The other side's floor to count, in micro-USD (owner, 2026-10-26,
/// ADR 0089): a fixed $50.
pub const KSTD_WINDOW_COUNT_MIN_OTHER_MICRO_USD: u128 = 50 * MICRO_USD;

impl MarketConfig {
    /// ADR 0065's fees, ADR 0085's caps (enforced), bonus off.
    pub fn new(kstd_open_height: u64) -> MarketConfig {
        MarketConfig {
            fees: FeeSchedule::default(),
            caps: DepositCaps::default(),
            kstd_open_height,
            kstd_bonus_enabled: false,
            kstd_window_min_kstd: KSTD_WINDOW_MIN_KSTD,
            kstd_window_min_other_micro_usd: KSTD_WINDOW_MIN_OTHER_MICRO_USD,
            kstd_window_min_depositors: KSTD_WINDOW_MIN_DEPOSITORS,
            kstd_window_max_depositor_pct: KSTD_WINDOW_MAX_DEPOSITOR_PCT,
            kstd_window_count_min_kstd: KSTD_WINDOW_COUNT_MIN_KSTD,
            kstd_window_count_min_other_micro_usd: KSTD_WINDOW_COUNT_MIN_OTHER_MICRO_USD,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapKind {
    /// Spend exactly this much of the input asset.
    ExactIn(Units),
    /// Receive exactly this much of the output asset.
    ExactOut(Units),
}

/// A priced route: what [`Market::swap`] would do now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    /// The assets passed through, from input to output: two for a direct
    /// swap, three for a two-hop route.
    pub route: Vec<Asset>,
    pub hops: Vec<HopQuote>,
    pub amount_in: Units,
    pub amount_out: Units,
    /// The largest price impact of any hop, in bps.
    pub price_impact_bps: u128,
    /// At least [`PRICE_IMPACT_WARN_BPS`]: Simple mode warns strongly.
    pub impact_warning: bool,
}

/// What an add of liquidity did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiquidityAdded {
    /// Recorded in a KSTD pool's opening window; shares come at opening.
    Window { amounts: [Units; 2] },
    /// A new position. `used` is what was taken, per side (A, B); the rest
    /// stays in the balance.
    Lot {
        id: LotId,
        shares: u128,
        used: [Units; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Market {
    config: MarketConfig,
    now: Option<Now>,
    balances: BTreeMap<(Account, Asset), Units>,
    pools: BTreeMap<Pair, Pool>,
    orders: BTreeMap<OrderId, Order>,
    next_lot: u64,
    next_order: u64,
    withdrawals_halted: bool,
    /// Credited from chains minus withdrawn to them, per asset.
    net_inflow: BTreeMap<Asset, Units>,
    events: Vec<OrderEvent>,
    /// The caller's latest USD prices, for the KSTD window minimums, and
    /// the timestamp they were recorded at (`None` before the first).
    usd_prices: UsdPrices,
    usd_prices_at: Option<u64>,
}

impl Market {
    pub fn new(config: MarketConfig) -> Market {
        Market {
            config,
            now: None,
            balances: BTreeMap::new(),
            pools: BTreeMap::new(),
            orders: BTreeMap::new(),
            next_lot: 1,
            next_order: 1,
            withdrawals_halted: false,
            net_inflow: BTreeMap::new(),
            events: Vec::new(),
            usd_prices: UsdPrices::new(),
            usd_prices_at: None,
        }
    }

    // ---- views -------------------------------------------------------------

    pub fn config(&self) -> &MarketConfig {
        &self.config
    }

    pub fn balance(&self, account: Account, asset: Asset) -> Units {
        self.balances
            .get(&(account, asset))
            .copied()
            .unwrap_or_default()
    }

    pub fn pool(&self, pair: Pair) -> Option<&Pool> {
        self.pools.get(&pair)
    }

    pub fn pools(&self) -> impl Iterator<Item = &Pool> {
        self.pools.values()
    }

    pub fn order(&self, id: OrderId) -> Option<&Order> {
        self.orders.get(&id)
    }

    pub fn orders(&self) -> impl Iterator<Item = &Order> {
        self.orders.values()
    }

    pub fn withdrawals_halted(&self) -> bool {
        self.withdrawals_halted
    }

    /// Credited from `asset`'s chain minus withdrawn to it.
    pub fn net_inflow(&self, asset: Asset) -> Units {
        self.net_inflow.get(&asset).copied().unwrap_or_default()
    }

    /// Everything the ledger holds in `asset`: balances (fund accounts
    /// included), pool reserves, fee pots, opening windows and order escrow.
    /// Always equals [`Self::net_inflow`].
    pub fn held(&self, asset: Asset) -> Result<Units, MarketError> {
        let mut sum = Units::ZERO;
        for ((_, a), units) in &self.balances {
            if *a == asset {
                sum = sum.checked_add(*units)?;
            }
        }
        for pool in self.pools.values() {
            if let Some(side) = pool.pair().side_of(asset) {
                sum = sum.checked_add(pool.reserve(side))?;
                sum = sum.checked_add(pool.fee_pot(side))?;
                sum = sum.checked_add(pool.window_totals()[side.index()])?;
            }
        }
        for order in self.orders.values() {
            if order.sell == asset {
                sum = sum.checked_add(order.amount_in)?;
            }
        }
        Ok(sum)
    }

    /// Order events since the last call, oldest first.
    pub fn drain_events(&mut self) -> Vec<OrderEvent> {
        std::mem::take(&mut self.events)
    }

    /// Which pool holds a position.
    pub fn pool_of_lot(&self, id: LotId) -> Option<Pair> {
        self.pools
            .values()
            .find(|p| p.lot(id).is_some())
            .map(Pool::pair)
    }

    // ---- plumbing ----------------------------------------------------------

    /// Runs `f` on a copy brought up to `now`, keeping the copy only if `f`
    /// succeeds.
    fn transact<T>(
        &mut self,
        now: Now,
        f: impl FnOnce(&mut Market) -> Result<T, MarketError>,
    ) -> Result<T, MarketError> {
        let mut draft = self.clone();
        draft.advance(now)?;
        let out = f(&mut draft)?;
        *self = draft;
        Ok(out)
    }

    fn advance(&mut self, now: Now) -> Result<(), MarketError> {
        if let Some(prev) = self.now {
            if now.height < prev.height || now.time < prev.time {
                return Err(MarketError::TimeWentBackwards);
            }
        }
        self.now = Some(now);
        let mut refunds = Vec::new();
        // The opening uses the very rules its decision was made with.
        let decisions: Vec<(OpenDecision, WindowRules)> = self
            .pools
            .values()
            .map(|p| self.window_decision(p, now))
            .collect();
        for (pool, (decision, rules)) in self.pools.values_mut().zip(decisions) {
            refunds.extend(pool.advance(now, &mut self.next_lot, decision, rules)?);
        }
        for r in refunds {
            self.credit(r.account, r.asset, r.amount)?;
        }
        let expired: Vec<OrderId> = self
            .orders
            .values()
            .filter(|o| o.expires_at <= now.time)
            .map(|o| o.id)
            .collect();
        for id in expired {
            if let Some(o) = self.orders.remove(&id) {
                self.credit(o.owner, o.sell, o.amount_in)?;
                self.events.push(OrderEvent::Expired {
                    id,
                    owner: o.owner,
                    refund: o.amount_in,
                });
            }
        }
        Ok(())
    }

    /// Whether a KSTD window whose open height has come may open: both
    /// sides non-empty and at their minimums. Only consulted at the open
    /// height; the window took no deposits during its freeze. A USD price
    /// that is missing, or older than [`USD_PRICE_MAX_AGE_SECS`] at `now`,
    /// fails the opening (review M-A, M-C): the window is rescheduled with a
    /// fresh deposit period and freeze rather than left waiting past its
    /// open height, where withdrawals would reopen while deposits stay shut.
    fn window_decision(&self, pool: &Pool, now: Now) -> (OpenDecision, WindowRules) {
        let pair = pool.pair();
        let mut rules = WindowRules {
            min_depositors: self.config.kstd_window_min_depositors,
            max_depositor_pct: self.config.kstd_window_max_depositor_pct,
            count_floor: [Units::ZERO; 2],
        };
        let (Some(_), true) = (pair.side_of(Asset::Kstd), pool.is_collecting()) else {
            return (OpenDecision::Open, rules);
        };
        // Only consulted from the open height on: skip the work before it
        // (review of ADR 0089, M1: the cap search runs over the window).
        if let PoolKind::Kstd { open_height } = pool.kind() {
            if now.height < open_height {
                return (OpenDecision::Fail, rules);
            }
        }
        // A missing or stale price fails the opening here too.
        let Ok(r) = self.window_rules(pair, now) else {
            return (OpenDecision::Fail, rules);
        };
        rules = r;
        (self.window_verdict(pool, now, rules), rules)
    }

    /// The opening-window rules for `pair` at `now`, with each side's floor
    /// to count toward the minimum depositors: an amount on the KSTD side,
    /// the USD floor converted at the latest prices on the other, which must
    /// be at most [`USD_PRICE_MAX_AGE_SECS`] old.
    fn window_rules(&self, pair: Pair, now: Now) -> Result<WindowRules, MarketError> {
        let mut count_floor = [Units::ZERO; 2];
        if let Some(kstd_side) = pair.side_of(Asset::Kstd) {
            count_floor[kstd_side.index()] = self.config.kstd_window_count_min_kstd;
            let min_usd = self.config.kstd_window_count_min_other_micro_usd;
            if min_usd > 0 {
                let asset = pair.asset(kstd_side.other());
                if !self.usd_prices_fresh(now) {
                    return Err(MarketError::MissingUsdPrice(asset));
                }
                count_floor[kstd_side.other().index()] =
                    self.usd_prices.units_worth_at_least(asset, min_usd)?;
            }
        }
        Ok(WindowRules {
            min_depositors: self.config.kstd_window_min_depositors,
            max_depositor_pct: self.config.kstd_window_max_depositor_pct,
            count_floor,
        })
    }

    fn usd_prices_fresh(&self, now: Now) -> bool {
        self.usd_prices_at
            .is_some_and(|at| now.time.saturating_sub(at) <= USD_PRICE_MAX_AGE_SECS)
    }

    /// What a KSTD window would open as at `now`, for the live display:
    /// the opening price's totals, the reserves, and how many depositors
    /// count on each side. `None` while a side would be empty; an error
    /// while the USD price needed for the other side's floor is missing or
    /// stale.
    pub fn opening_preview(
        &self,
        pair: Pair,
        now: Now,
    ) -> Result<Option<OpeningPreview>, MarketError> {
        let pool = self
            .pools
            .get(&pair)
            .ok_or(MarketError::UnknownPool(pair))?;
        if !pool.is_collecting() {
            return Ok(None);
        }
        pool.opening_preview(self.window_rules(pair, now)?)
    }

    fn window_verdict(&self, pool: &Pool, now: Now, rules: WindowRules) -> OpenDecision {
        let pair = pool.pair();
        let Some(kstd_side) = pair.side_of(Asset::Kstd) else {
            return OpenDecision::Fail;
        };
        let other_side = kstd_side.other();
        // The minimums and the depositor count apply to what the opening
        // would actually hold: each depositor held to the cap, deposits too
        // small for a share returned (ADR 0089).
        let Ok(Some(preview)) = pool.opening_preview(rules) else {
            return OpenDecision::Fail;
        };
        if preview
            .depositors
            .iter()
            .any(|n| *n < self.config.kstd_window_min_depositors)
        {
            return OpenDecision::Fail;
        }
        let totals = preview.reserves;
        let kstd = totals[kstd_side.index()];
        let other = totals[other_side.index()];
        if kstd.is_zero() || other.is_zero() || kstd < self.config.kstd_window_min_kstd {
            return OpenDecision::Fail;
        }
        let min_usd = self.config.kstd_window_min_other_micro_usd;
        if min_usd == 0 {
            return OpenDecision::Open;
        }
        if !self.usd_prices_fresh(now) {
            return OpenDecision::Fail;
        }
        let asset = pair.asset(other_side);
        match self.usd_prices.value_floor(asset, other) {
            Ok(v) if v >= min_usd => OpenDecision::Open,
            Ok(_) | Err(MarketError::MissingUsdPrice(_)) => OpenDecision::Fail,
            // Too large to value: certainly above the minimum.
            Err(MarketError::Overflow) => OpenDecision::Open,
            // Any other refusal fails closed.
            Err(_) => OpenDecision::Fail,
        }
    }

    /// Records the caller's latest USD prices, stamped with `now`, then
    /// brings the market up to `now` like [`Self::tick`]. They are used to
    /// check a KSTD opening window's minimum when its open height comes, and
    /// only while at most [`USD_PRICE_MAX_AGE_SECS`] old. The prices are
    /// recorded before the market advances, so prices supplied at the open
    /// height are the ones the opening uses. The caller should supply prices
    /// before anything else at each new height.
    pub fn set_usd_prices(&mut self, prices: UsdPrices, now: Now) -> Result<(), MarketError> {
        let mut draft = self.clone();
        draft.usd_prices = prices;
        draft.usd_prices_at = Some(now.time);
        draft.advance(now)?;
        *self = draft;
        let pairs: Vec<Pair> = self.pools.keys().copied().collect();
        for pair in pairs {
            self.process_orders(pair)?;
        }
        Ok(())
    }

    /// The latest USD prices and the time they were recorded.
    pub fn usd_prices(&self) -> (&UsdPrices, Option<u64>) {
        (&self.usd_prices, self.usd_prices_at)
    }

    fn credit(&mut self, account: Account, asset: Asset, amount: Units) -> Result<(), MarketError> {
        if amount.is_zero() {
            return Ok(());
        }
        let slot = self.balances.entry((account, asset)).or_default();
        *slot = slot.checked_add(amount)?;
        Ok(())
    }

    fn debit(&mut self, account: Account, asset: Asset, amount: Units) -> Result<(), MarketError> {
        if amount.is_zero() {
            return Ok(());
        }
        let available = self.balance(account, asset);
        let left = available
            .checked_sub(amount)
            .map_err(|_| MarketError::InsufficientBalance {
                asset,
                needed: amount,
                available,
            })?;
        if left.is_zero() {
            self.balances.remove(&(account, asset));
        } else {
            self.balances.insert((account, asset), left);
        }
        Ok(())
    }

    fn pool_mut(&mut self, pair: Pair) -> Result<&mut Pool, MarketError> {
        self.pools
            .get_mut(&pair)
            .ok_or(MarketError::UnknownPool(pair))
    }

    fn pool_ref(&self, pair: Pair) -> Result<&Pool, MarketError> {
        self.pools.get(&pair).ok_or(MarketError::UnknownPool(pair))
    }

    /// Brings the market up to `now` without doing anything else: opens KSTD
    /// pools whose height has come, starts warmed-up positions, ends
    /// commitments and expires orders, then checks every order book.
    pub fn tick(&mut self, now: Now) -> Result<(), MarketError> {
        self.transact(now, |_| Ok(()))?;
        let pairs: Vec<Pair> = self.pools.keys().copied().collect();
        for pair in pairs {
            self.process_orders(pair)?;
        }
        Ok(())
    }

    // ---- ledger ------------------------------------------------------------

    /// Adds a pool. KSTD pairs collect an opening window until
    /// `kstd_open_height`; the others wait for a first deposit at the
    /// reference price.
    pub fn create_pool(&mut self, pair: Pair) -> Result<(), MarketError> {
        if self.pools.contains_key(&pair) {
            return Err(MarketError::PoolExists(pair));
        }
        self.pools
            .insert(pair, Pool::new(pair, self.config.kstd_open_height));
        Ok(())
    }

    /// Credits a confirmed on-chain deposit. A user's deposit is cut to the
    /// caps; the refund part is not credited and the caller sends it back
    /// (ADR 0085 Values #9). Fund accounts aren't capped.
    pub fn credit_deposit(
        &mut self,
        account: Account,
        asset: Asset,
        amount: Units,
        prices: &UsdPrices,
        now: Now,
    ) -> Result<CapOutcome, MarketError> {
        self.transact(now, |m| {
            if amount.is_zero() {
                return Err(MarketError::ZeroAmount);
            }
            let outcome = match account {
                Account::User(_) if m.config.caps.enforced => {
                    let (user, total) = m.held_values(account, prices)?;
                    m.config.caps.apply(prices, asset, amount, user, total)?
                }
                _ => CapOutcome {
                    credited: amount,
                    refund: Units::ZERO,
                },
            };
            m.credit(account, asset, outcome.credited)?;
            let inflow = m.net_inflow(asset).checked_add(outcome.credited)?;
            m.net_inflow.insert(asset, inflow);
            Ok(outcome)
        })
    }

    /// Room left under the caps for `user`, in micro-USD.
    pub fn cap_room_micro_usd(
        &self,
        user: UserId,
        prices: &UsdPrices,
    ) -> Result<u128, MarketError> {
        if !self.config.caps.enforced {
            return Ok(u128::MAX);
        }
        let (held, total) = self.held_values(Account::User(user), prices)?;
        Ok(self.config.caps.room_micro_usd(held, total))
    }

    /// Takes `amount` off the ledger for a withdrawal to the chain. Refused
    /// while withdrawals are halted for a reconciliation mismatch.
    pub fn withdraw(
        &mut self,
        account: Account,
        asset: Asset,
        amount: Units,
        now: Now,
    ) -> Result<(), MarketError> {
        self.transact(now, |m| {
            if m.withdrawals_halted {
                return Err(MarketError::WithdrawalsHalted);
            }
            if amount.is_zero() {
                return Err(MarketError::ZeroAmount);
            }
            m.debit(account, asset, amount)?;
            let inflow = m.net_inflow(asset).checked_sub(amount)?;
            m.net_inflow.insert(asset, inflow);
            Ok(())
        })
    }

    /// Set by reconciliation on a mismatch; cleared by a person.
    pub fn set_withdrawals_halted(&mut self, halted: bool) {
        self.withdrawals_halted = halted;
    }

    /// Each user's holdings valued at `prices` (rounded up): `account`'s
    /// and the sum over all users. Fund accounts don't count toward the caps.
    fn held_values(
        &self,
        account: Account,
        prices: &UsdPrices,
    ) -> Result<(u128, u128), MarketError> {
        let mut by_account: BTreeMap<Account, BTreeMap<Asset, Units>> = BTreeMap::new();
        let mut add = |acct: Account, asset: Asset, units: Units| -> Result<(), MarketError> {
            if let Account::User(_) = acct {
                let slot = by_account
                    .entry(acct)
                    .or_default()
                    .entry(asset)
                    .or_default();
                *slot = slot.checked_add(units)?;
            }
            Ok(())
        };
        for ((acct, asset), units) in &self.balances {
            add(*acct, *asset, *units)?;
        }
        for order in self.orders.values() {
            add(order.owner, order.sell, order.amount_in)?;
        }
        for pool in self.pools.values() {
            let pair = pool.pair();
            for (acct, dep) in pool.window() {
                add(*acct, pair.a(), dep.a)?;
                add(*acct, pair.b(), dep.b)?;
            }
            for (id, lot) in pool.lots() {
                let reserves = pool.lot_reserves(*id)?;
                let fees = pool.pending_fees(*id)?;
                for side in [Side::A, Side::B] {
                    let i = side.index();
                    add(
                        lot.owner,
                        pair.asset(side),
                        reserves[i].checked_add(fees[i])?,
                    )?;
                }
            }
        }
        let mut mine = 0u128;
        let mut total = 0u128;
        for (acct, assets) in &by_account {
            let mut value = 0u128;
            for (asset, units) in assets {
                if !units.is_zero() {
                    value = value
                        .checked_add(prices.value_ceil(*asset, *units)?)
                        .ok_or(MarketError::Overflow)?;
                }
            }
            if *acct == account {
                mine = value;
            }
            total = total.checked_add(value).ok_or(MarketError::Overflow)?;
        }
        Ok((mine, total))
    }

    // ---- liquidity ---------------------------------------------------------

    /// Adds liquidity from `account`'s balance. Into a KSTD pool's opening
    /// window, either side or both; otherwise two-sided at the pool ratio
    /// (or, for a pool's first deposit, at the depositor's ratio, which in a
    /// pool without KSTD must match `reference`).
    pub fn add_liquidity(
        &mut self,
        account: Account,
        pair: Pair,
        amounts: [Units; 2],
        reference: Option<Price>,
        now: Now,
    ) -> Result<LiquidityAdded, MarketError> {
        self.transact(now, |m| m.add_inner(account, pair, amounts, reference, now))
    }

    fn add_inner(
        &mut self,
        account: Account,
        pair: Pair,
        amounts: [Units; 2],
        reference: Option<Price>,
        now: Now,
    ) -> Result<LiquidityAdded, MarketError> {
        if account == Account::DevFund {
            // The dev fund never touches pool liquidity (design doc).
            return Err(MarketError::DevFundNeverProvidesLiquidity);
        }
        if !pair.has_kstd() && self.config.caps.enforced {
            // ADR 0085 Values #5: only KSTD pools open until trigger 2.
            return Err(MarketError::NonKstdPoolsClosedUnderCaps);
        }
        let collecting = self.pool_ref(pair)?.is_collecting();
        if collecting {
            self.debit(account, pair.a(), amounts[0])?;
            self.debit(account, pair.b(), amounts[1])?;
            self.pool_mut(pair)?.add_to_window(account, amounts, now)?;
            return Ok(LiquidityAdded::Window { amounts });
        }
        let id = LotId(self.next_lot);
        self.next_lot = self.next_lot.checked_add(1).ok_or(MarketError::Overflow)?;
        let added = self
            .pool_mut(pair)?
            .add_liquidity(id, account, amounts, reference, now)?;
        self.debit(account, pair.a(), added.used[0])?;
        self.debit(account, pair.b(), added.used[1])?;
        Ok(LiquidityAdded::Lot {
            id,
            shares: added.shares,
            used: added.used,
        })
    }

    /// A single-sided add (Simple mode's default). In an opening window it
    /// is recorded as is. In a trading pool, half is swapped at the pool
    /// price through the normal swap path (fee and price-impact rules
    /// included), then both halves are added; what the ratio leaves over
    /// stays in the balance.
    pub fn add_liquidity_single(
        &mut self,
        account: Account,
        pair: Pair,
        asset: Asset,
        amount: Units,
        now: Now,
    ) -> Result<LiquidityAdded, MarketError> {
        let side = pair
            .side_of(asset)
            .ok_or(MarketError::AssetNotInPair(asset))?;
        let other = pair.asset(side.other());
        let out = self.transact(now, |m| {
            if m.pool_ref(pair)?.is_collecting() {
                let mut amounts = [Units::ZERO; 2];
                amounts[side.index()] = amount;
                return m.add_inner(account, pair, amounts, None, now);
            }
            let half = Units::new(amount.get() / 2);
            let q = m.quote_route(account, &[asset, other], SwapKind::ExactIn(half))?;
            m.execute(account, &q)?;
            let mut amounts = [Units::ZERO; 2];
            amounts[side.index()] = amount.checked_sub(half)?;
            amounts[side.other().index()] = q.amount_out;
            m.add_inner(account, pair, amounts, None, now)
        })?;
        self.process_orders(pair)?;
        Ok(out)
    }

    /// Withdraws `shares` from a position: pro-rata reserves and accrued
    /// fees go to the owner's balance. Works while swaps are paused by the
    /// circuit breaker (proportional withdrawals always do).
    pub fn remove_liquidity(
        &mut self,
        account: Account,
        lot: LotId,
        shares: u128,
        now: Now,
    ) -> Result<Removed, MarketError> {
        self.transact(now, |m| {
            let pair = m.pool_of_lot(lot).ok_or(MarketError::UnknownLot(lot))?;
            let removed = m.pool_mut(pair)?.remove_liquidity(lot, account, shares)?;
            for side in [Side::A, Side::B] {
                let i = side.index();
                let asset = pair.asset(side);
                m.credit(account, asset, removed.reserves[i])?;
                m.credit(account, asset, removed.fees[i])?;
                m.credit(Account::LpFund, asset, removed.dust_to_lp[i])?;
                m.credit(Account::LpFund, asset, removed.forfeit_to_lp[i])?;
            }
            Ok(removed)
        })
    }

    /// Takes back `account`'s opening-window deposits. Refused (`Frozen`)
    /// from [`crate::pool::WINDOW_WITHDRAW_LEAD_BLOCKS`] before the
    /// pre-opening freeze until the window opens or is rescheduled.
    pub fn withdraw_window(
        &mut self,
        account: Account,
        pair: Pair,
        now: Now,
    ) -> Result<[Units; 2], MarketError> {
        self.transact(now, |m| {
            let amounts = m.pool_mut(pair)?.withdraw_window(account, now)?;
            m.credit(account, pair.a(), amounts[0])?;
            m.credit(account, pair.b(), amounts[1])?;
            Ok(amounts)
        })
    }

    /// Commits a position for a loyalty tier, starting now.
    pub fn commit(
        &mut self,
        account: Account,
        lot: LotId,
        tier: LoyaltyTier,
        now: Now,
    ) -> Result<(), MarketError> {
        self.transact(now, |m| {
            let pair = m.pool_of_lot(lot).ok_or(MarketError::UnknownLot(lot))?;
            m.pool_mut(pair)?.commit(lot, account, tier, now)
        })
    }

    /// Pays `amount` KSTD of bonus from the LP fund to a KSTD pool's
    /// warmed-up depositors. Refused unless `kstd_bonus_enabled`, which is
    /// off (see [`MarketConfig::kstd_bonus_enabled`]).
    // DECISION #16: no bonus rate or schedule is specified anywhere; the
    // amount is the caller's, so nothing here sets one.
    pub fn pay_kstd_bonus(
        &mut self,
        pair: Pair,
        amount: Units,
        now: Now,
    ) -> Result<(), MarketError> {
        if !self.config.kstd_bonus_enabled {
            return Err(MarketError::BonusDisabled);
        }
        self.transact(now, |m| {
            if amount.is_zero() {
                return Err(MarketError::ZeroAmount);
            }
            m.debit(Account::LpFund, Asset::Kstd, amount)?;
            m.pool_mut(pair)?.distribute_bonus(amount)
        })
    }

    // ---- outside prices ----------------------------------------------------

    /// Opens a pool without KSTD for trading (ADR 0069 #26): its buy side
    /// must hold the minimum at `prices` (each side valued rounded down; the
    /// smaller side counts), and its price must be within the tolerance of
    /// the re-checked `reference` (B units per A unit).
    pub fn open_external_pool(
        &mut self,
        pair: Pair,
        reference: Price,
        prices: &UsdPrices,
        now: Now,
    ) -> Result<(), MarketError> {
        self.transact(now, |m| {
            let pool = m.pool_ref(pair)?;
            if pool.kind() != PoolKind::External || pool.is_trading() {
                return Err(MarketError::WindowClosed(pair));
            }
            if pool.total_shares() == 0 {
                return Err(MarketError::EmptyPool(pair));
            }
            let have = buy_side_micro_usd(pool, prices)?;
            let need = min_liquidity_micro_usd(pair);
            if have < need {
                return Err(MarketError::BelowMinimumLiquidity {
                    have_micro_usd: have,
                    need_micro_usd: need,
                });
            }
            let deviation_bps =
                ratio_deviation_bps(pool.reserve(Side::B), pool.reserve(Side::A), reference)?;
            if deviation_bps > REFERENCE_TOLERANCE_BPS {
                return Err(MarketError::ReferenceMismatch {
                    deviation_bps,
                    limit_bps: REFERENCE_TOLERANCE_BPS,
                });
            }
            let guard = band_guard(reference, have, need);
            let pool = m.pool_mut(pair)?;
            pool.set_guard(Some(guard));
            pool.set_paused(false);
            pool.set_trading();
            Ok(())
        })
    }

    /// Feeds the latest reference for a pool (from
    /// [`crate::reference::aggregate_reference`]; `None` when it failed).
    ///
    /// - Pool without KSTD: no reference pauses it (never one feed alone);
    ///   otherwise the circuit breaker decides, and the guard band is set
    ///   from the buy side's depth at `prices`.
    /// - KSTD pool: ignored entirely, for the breaker and the guard band
    ///   alike (market-engine.md): no outside price ever acts on a KSTD pool.
    ///   Only the operator's [`Self::set_paused`] can pause one.
    pub fn update_reference(
        &mut self,
        pair: Pair,
        reference: Option<Price>,
        prices: &UsdPrices,
        now: Now,
    ) -> Result<(), MarketError> {
        self.transact(now, |m| {
            let pool = m.pool_ref(pair)?;
            let price = pool.price();
            let (paused, guard) = match (pool.kind(), reference) {
                (PoolKind::External, None) => (true, None),
                (PoolKind::External, Some(r)) => {
                    let have = buy_side_micro_usd(pool, prices)?;
                    let guard = band_guard(r, have, min_liquidity_micro_usd(pair));
                    (breaker_pauses(price, r)?, Some(guard))
                }
                (PoolKind::Kstd { .. }, _) => return Ok(()),
            };
            let pool = m.pool_mut(pair)?;
            pool.set_paused(paused);
            pool.set_guard(guard);
            Ok(())
        })?;
        self.process_orders(pair)
    }

    /// The operator's manual pause (the circuit breaker's alert path).
    pub fn set_paused(&mut self, pair: Pair, paused: bool, now: Now) -> Result<(), MarketError> {
        self.transact(now, |m| {
            m.pool_mut(pair)?.set_paused(paused);
            Ok(())
        })?;
        self.process_orders(pair)
    }

    // ---- swaps -------------------------------------------------------------

    /// The best route for a swap as the market stands after the last call:
    /// the direct pool and every two-hop route through a third asset are
    /// priced, and the one giving the most out (exact input) or taking the
    /// least in (exact output) wins; ties go to the direct pool, then to
    /// the lower intermediate asset. Pools not trading are never used.
    pub fn quote(
        &self,
        account: Account,
        from: Asset,
        to: Asset,
        kind: SwapKind,
    ) -> Result<Quote, MarketError> {
        if from == to {
            return Err(MarketError::SameAsset(from));
        }
        let mut routes = vec![vec![from, to]];
        for mid in Asset::ALL {
            if mid != from && mid != to {
                routes.push(vec![from, mid, to]);
            }
        }
        let mut best: Option<Quote> = None;
        let mut direct_err = None;
        for (n, route) in routes.iter().enumerate() {
            match self.quote_route(account, route, kind) {
                Ok(q) => {
                    let better = match (&best, kind) {
                        (None, _) => true,
                        (Some(b), SwapKind::ExactIn(_)) => q.amount_out > b.amount_out,
                        (Some(b), SwapKind::ExactOut(_)) => q.amount_in < b.amount_in,
                    };
                    if better {
                        best = Some(q);
                    }
                }
                Err(e) if n == 0 => direct_err = Some(e),
                Err(_) => {}
            }
        }
        match (best, direct_err) {
            (Some(q), _) => Ok(q),
            (None, Some(e)) if !matches!(e, MarketError::UnknownPool(_)) => Err(e),
            (None, _) => Err(MarketError::NoRoute { from, to }),
        }
    }

    /// Prices one fixed route. Each hop's discount uses `account`'s
    /// warmed-up shares in that hop's pool.
    pub fn quote_route(
        &self,
        account: Account,
        route: &[Asset],
        kind: SwapKind,
    ) -> Result<Quote, MarketError> {
        if route.len() < 2 {
            return Err(MarketError::NoRoute {
                from: route.first().copied().unwrap_or(Asset::Kstd),
                to: route.last().copied().unwrap_or(Asset::Kstd),
            });
        }
        let fees = &self.config.fees;
        let mut hops = Vec::with_capacity(route.len() - 1);
        match kind {
            SwapKind::ExactIn(amount) => {
                let mut amount = amount;
                for w in route.windows(2) {
                    let pool = self.pool_ref(Pair::new(w[0], w[1])?)?;
                    let cap = pool.discount_cap(account, w[0])?;
                    let q = pool.quote_exact_in(fees, w[0], amount, cap)?;
                    amount = q.amount_out;
                    hops.push(q);
                }
            }
            SwapKind::ExactOut(amount) => {
                let mut amount = amount;
                for w in route.windows(2).rev() {
                    let pool = self.pool_ref(Pair::new(w[0], w[1])?)?;
                    let cap = pool.discount_cap(account, w[0])?;
                    let q = pool.quote_exact_out(fees, w[1], amount, cap)?;
                    amount = q.amount_in;
                    hops.push(q);
                }
                hops.reverse();
            }
        }
        let (first, last) = match (hops.first(), hops.last()) {
            (Some(f), Some(l)) => (f, l),
            _ => {
                return Err(MarketError::NoRoute {
                    from: route[0],
                    to: route[route.len() - 1],
                })
            }
        };
        let price_impact_bps = hops.iter().map(|h| h.price_impact_bps).max().unwrap_or(0);
        Ok(Quote {
            route: route.to_vec(),
            amount_in: first.amount_in,
            amount_out: last.amount_out,
            price_impact_bps,
            impact_warning: price_impact_bps >= PRICE_IMPACT_WARN_BPS,
            hops,
        })
    }

    /// Swaps from `account`'s balance by the best route. `limit` is the
    /// least to receive (exact input) or the most to pay (exact output);
    /// the swap fails rather than fill worse. Resting orders on every pool
    /// it passed through are checked afterwards.
    pub fn swap(
        &mut self,
        account: Account,
        from: Asset,
        to: Asset,
        kind: SwapKind,
        limit: Units,
        now: Now,
    ) -> Result<Quote, MarketError> {
        self.swap_with(account, kind, limit, now, |m| {
            m.quote(account, from, to, kind)
        })
    }

    /// Swaps along one fixed route (as quoted by [`Self::quote_route`]),
    /// with the same limit rule as [`Self::swap`].
    pub fn swap_route(
        &mut self,
        account: Account,
        route: &[Asset],
        kind: SwapKind,
        limit: Units,
        now: Now,
    ) -> Result<Quote, MarketError> {
        self.swap_with(account, kind, limit, now, |m| {
            m.quote_route(account, route, kind)
        })
    }

    fn swap_with(
        &mut self,
        account: Account,
        kind: SwapKind,
        limit: Units,
        now: Now,
        price: impl FnOnce(&Market) -> Result<Quote, MarketError>,
    ) -> Result<Quote, MarketError> {
        let q = self.transact(now, |m| {
            let q = price(m)?;
            match kind {
                SwapKind::ExactIn(_) if q.amount_out < limit => {
                    return Err(MarketError::SlippageExceeded {
                        actual: q.amount_out,
                        limit,
                    })
                }
                SwapKind::ExactOut(_) if q.amount_in > limit => {
                    return Err(MarketError::SlippageExceeded {
                        actual: q.amount_in,
                        limit,
                    })
                }
                _ => {}
            }
            m.execute(account, &q)?;
            Ok(q)
        })?;
        for hop in &q.hops {
            self.process_orders(hop.pair)?;
        }
        Ok(q)
    }

    /// Applies a quote made on the current state: takes the input from the
    /// balance, runs each hop, pays the funds their parts, credits the output.
    fn execute(&mut self, account: Account, q: &Quote) -> Result<(), MarketError> {
        self.debit(account, q.route[0], q.amount_in)?;
        self.run_hops(&q.hops)?;
        self.credit(account, q.route[q.route.len() - 1], q.amount_out)
    }

    fn run_hops(&mut self, hops: &[HopQuote]) -> Result<(), MarketError> {
        for hop in hops {
            self.pool_mut(hop.pair)?.apply(hop)?;
            self.credit(Account::DevFund, hop.input, hop.fee.dev)?;
            self.credit(Account::LpFund, hop.input, hop.fee.lp)?;
        }
        Ok(())
    }

    // ---- orders ------------------------------------------------------------

    /// Places a limit or stop order on the pool of `sell`/`buy`, holding the
    /// input in escrow. It may fill at once if the pool already allows.
    pub fn place_order(
        &mut self,
        account: Account,
        req: OrderRequest,
        now: Now,
    ) -> Result<OrderId, MarketError> {
        let pair = Pair::new(req.sell, req.buy)?;
        let id = self.transact(now, |m| {
            m.pool_ref(pair)?;
            if req.amount_in.is_zero() {
                return Err(MarketError::ZeroAmount);
            }
            let expires_in = req.expires_in_secs.unwrap_or(DEFAULT_ORDER_EXPIRY_SECS);
            if !(MIN_ORDER_EXPIRY_SECS..=MAX_ORDER_EXPIRY_SECS).contains(&expires_in) {
                return Err(MarketError::BadExpiry);
            }
            let min_price = match req.kind {
                OrderKind::Limit { min_price } | OrderKind::Stop { min_price, .. } => min_price,
            };
            if min_price.scaled() == 0 {
                return Err(MarketError::ZeroPrice);
            }
            let open = m.orders.values().filter(|o| o.owner == account).count();
            if open >= MAX_OPEN_ORDERS {
                return Err(MarketError::TooManyOrders(MAX_OPEN_ORDERS));
            }
            m.debit(account, req.sell, req.amount_in)?;
            let id = OrderId(m.next_order);
            m.next_order = m.next_order.checked_add(1).ok_or(MarketError::Overflow)?;
            m.orders.insert(
                id,
                Order {
                    id,
                    owner: account,
                    pair,
                    sell: req.sell,
                    buy: req.buy,
                    amount_in: req.amount_in,
                    kind: req.kind,
                    triggered: false,
                    placed_at: now.time,
                    expires_at: now.time.saturating_add(expires_in),
                },
            );
            Ok(id)
        })?;
        self.process_orders(pair)?;
        Ok(id)
    }

    /// Cancels an open order and returns its escrow. No fee.
    pub fn cancel_order(
        &mut self,
        account: Account,
        id: OrderId,
        now: Now,
    ) -> Result<Units, MarketError> {
        self.transact(now, |m| {
            let order = m.orders.get(&id).ok_or(MarketError::UnknownOrder(id))?;
            if order.owner != account {
                return Err(MarketError::NotOwner(account));
            }
            let order = *order;
            m.orders.remove(&id);
            m.credit(account, order.sell, order.amount_in)?;
            Ok(order.amount_in)
        })
    }

    /// Checks every resting order on `pair`, oldest first, and repeats while
    /// a pass filled something (a fill moves the price, which may let an
    /// older opposite order through). Each order fills at most once, so this
    /// ends. An order that can't fill now just waits.
    fn process_orders(&mut self, pair: Pair) -> Result<(), MarketError> {
        loop {
            let mut filled = false;
            let ids: Vec<OrderId> = self
                .orders
                .values()
                .filter(|o| o.pair == pair)
                .map(|o| o.id)
                .collect();
            for id in ids {
                let Some(order) = self.orders.get(&id).copied() else {
                    continue;
                };
                let pool = self.pool_ref(pair)?;
                if let OrderKind::Stop { trigger, .. } = order.kind {
                    if !order.triggered {
                        let side_sell = pair
                            .side_of(order.sell)
                            .ok_or(MarketError::AssetNotInPair(order.sell))?;
                        let spot = Price::from_ratio(
                            pool.reserve(side_sell.other()),
                            pool.reserve(side_sell),
                        );
                        match spot {
                            Ok(spot) if spot <= trigger && !pool.reserve(side_sell).is_zero() => {
                                if let Some(o) = self.orders.get_mut(&id) {
                                    o.triggered = true;
                                }
                                self.events.push(OrderEvent::Triggered { id });
                            }
                            _ => continue,
                        }
                    }
                }
                let pool = self.pool_ref(pair)?;
                let Ok(cap) = pool.discount_cap(order.owner, order.sell) else {
                    continue;
                };
                let Ok(hop) =
                    pool.quote_exact_in(&self.config.fees, order.sell, order.amount_in, cap)
                else {
                    continue;
                };
                if !meets_limit(hop.amount_out, order.amount_in, order.min_price()) {
                    continue;
                }
                let mut draft = self.clone();
                let done = (|| {
                    draft.orders.remove(&id);
                    draft.run_hops(&[hop])?;
                    draft.credit(order.owner, order.buy, hop.amount_out)
                })();
                if done.is_ok() {
                    *self = draft;
                    self.events.push(OrderEvent::Filled {
                        id,
                        owner: order.owner,
                        amount_in: order.amount_in,
                        amount_out: hop.amount_out,
                    });
                    filled = true;
                }
            }
            if !filled {
                return Ok(());
            }
        }
    }
}

/// `out / in >= min_price`, exactly: `out * PRICE_SCALE >= min_price * in`.
fn meets_limit(amount_out: Units, amount_in: Units, min_price: Price) -> bool {
    U256::from(amount_out.get()).full_mul(U256::from(PRICE_SCALE))
        >= U256::from(min_price.scaled()).full_mul(U256::from(amount_in.get()))
}

/// The smaller side's value, each rounded down: in a constant-product pool
/// both sides hold equal value at the pool price, so this is the buy side
/// whichever way a trade goes (ADR 0069 #26).
fn buy_side_micro_usd(pool: &Pool, prices: &UsdPrices) -> Result<u128, MarketError> {
    let pair = pool.pair();
    let a = prices.value_floor(pair.a(), pool.reserve(Side::A))?;
    let b = prices.value_floor(pair.b(), pool.reserve(Side::B))?;
    Ok(a.min(b))
}

fn band_guard(reference: Price, have: u128, need: u128) -> Guard {
    match guard_band_bps(have, need) {
        Some(band_bps) => Guard::Band {
            reference,
            band_bps,
        },
        None => Guard::Off,
    }
}

fn breaker_pauses(price: Option<Price>, reference: Price) -> Result<bool, MarketError> {
    match price {
        // An empty pool has no price to stray.
        None => Ok(false),
        Some(p) => Ok(matches!(
            circuit_breaker(p, reference)?,
            BreakerDecision::Pause { .. }
        )),
    }
}
