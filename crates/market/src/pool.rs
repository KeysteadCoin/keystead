//! One constant-product pool (`x * y = k`) and its depositors.
//!
//! **Reserves and fees are kept apart.** The depositors' 0.30% does not go
//! into the reserves (where every share would grow at once); it goes into a
//! per-pool fee pot and is paid out per position through an accumulator,
//! weighted by each position's loyalty tier and counting only positions
//! past their 24-hour warm-up (ADR 0016 #17-#19, ADR 0069 #13). Both rules
//! need per-position accounting, which fees mixed into the reserves can't
//! give. Accrued fees are paid with every withdrawal from the position, so
//! nothing has to be claimed separately.
//!
//! A side effect is that reserves change only through deposits, withdrawals
//! and the curve itself, so nobody can "donate" to the reserves to inflate
//! the share price; no minimum-liquidity burn is needed for that.
//!
//! Rounding (all in the pool's favour):
//! - exact input: `out = floor(y * net_in / (x + net_in))`;
//! - exact output: `net_in = ceil(x * out / (y - out))`, then the smallest
//!   gross input whose fee leaves at least that;
//! - first deposit: `shares = floor(sqrt(a * b))`;
//! - later deposits: `shares = min(floor(a * S / X), floor(b * S / Y))`, and
//!   the amounts taken are `ceil(shares * X / S)`, `ceil(shares * Y / S)`;
//!   anything above that stays in the depositor's balance;
//! - withdrawals: `floor(shares * X / S)` and `floor(shares * Y / S)`;
//! - fee shares: `floor(weight * (acc - debt) / ACC_SCALE)`, with the
//!   remainder of each distribution carried to the next one. Units no
//!   position can claim stay in the pot and go to the LP fund when the pool
//!   empties.
//!
//! Every rule above keeps `x * y` from falling and never pays a depositor
//! more than their exact pro-rata amount.

use std::collections::BTreeMap;

use keystead_common::fixed::{mul_div_ceil_u128, mul_div_floor_u128, sqrt_mul_floor_u128};
use primitive_types::{U256, U512};

use crate::asset::{Asset, Pair, Side, Units};
use crate::error::MarketError;
use crate::fee::{FeeBreakdown, FeeSchedule};
use crate::market::{Account, LotId, Now};
use crate::price::{ceil_div_u512, ratio_deviation_bps, Price, BPS};
use crate::reference::REFERENCE_TOLERANCE_BPS;

/// New shares earn fees only after this long in the pool (ADR 0016 #19,
/// kept by ADR 0069 #13). Without it, someone could deposit just before a
/// large trade, take its fee, and leave.
pub const WARMUP_SECS: u64 = 24 * 60 * 60;

/// Deposits into a KSTD pool's opening window freeze for the last 24 hours
/// before trading opens (ADR 0089 #9): 1,440 blocks at the 60-second
/// target. Withdrawals close earlier still ([`WINDOW_WITHDRAW_LEAD_BLOCKS`]).
/// Counted in blocks because the opening itself is a block height.
pub const PRE_OPEN_FREEZE_BLOCKS: u64 = 1_440;

/// Window withdrawals close this many blocks **before** window deposits do
/// (that is, `PRE_OPEN_FREEZE_BLOCKS + WINDOW_WITHDRAW_LEAD_BLOCKS` before
/// the open height). If both closed at the same block, a withdrawal in the
/// last block before the freeze could drop a side below its minimum (free,
/// repeatable griefing that fails every attempt) or skew the opening ratio,
/// and nobody could answer it. With the lead, every withdrawal is followed
/// by at least this long in which anyone can still deposit.
// Owner, 2026-10-26 (ADR 0089): 360 blocks (about 6 hours at the 60-second
// target): long enough for others to see the live totals move and deposit,
// short against the 7-day window. Withdrawals close 30 hours before opening
// and deposits 24 hours before, replacing the single 24-hour freeze first
// proposed for the opening window.
pub const WINDOW_WITHDRAW_LEAD_BLOCKS: u64 = 360;

/// After a KSTD window fails to open, the fresh window's open height is
/// this many blocks later: 7 days of deposits and withdrawals, then the
/// withdrawal lead (deposits only), then the full 1-day freeze.
// Owner, 2026-10-26 (ADR 0089): 7 days plus the lead and the freeze, so
// others have time to see the live totals and balance a lopsided window
// before it is priced.
pub const KSTD_WINDOW_RETRY_BLOCKS: u64 =
    7 * 1_440 + WINDOW_WITHDRAW_LEAD_BLOCKS + PRE_OPEN_FREEZE_BLOCKS;

/// What the market decided about a KSTD window whose open height has come.
/// There is no "wait": a window past its open height is either open or
/// rescheduled, never left unfrozen with its open height passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenDecision {
    /// Both sides meet their minimums: open (unless a side would end empty).
    Open,
    /// A side is empty or below its minimum, or the price needed to check
    /// the minimum is missing or stale: don't open; start a fresh window.
    Fail,
}

/// Who may set a KSTD window's opening price (ADR 0089).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowRules {
    /// Each side needs this many depositors holding shares, or the window
    /// is rescheduled.
    pub min_depositors: usize,
    /// One depositor counts for at most this percent of a side; at 100 or
    /// more nobody is capped.
    pub max_depositor_pct: u128,
    /// A depositor counts toward `min_depositors` on a side only with at
    /// least this much there, after the cap (ADR 0089).
    pub count_floor: [Units; 2],
}

/// A swap moving the pool price this much gets a strong warning in Simple
/// mode (ADR 0016 #20).
pub const PRICE_IMPACT_WARN_BPS: u128 = 500;
/// A swap moving the pool price more than this is refused (ADR 0016 #20).
pub const PRICE_IMPACT_MAX_BPS: u128 = 2_000;

/// Fixed-point scale of the fee accumulators.
fn acc_scale() -> U256 {
    U256::from(1_000_000_000_000_000_000u128)
}

/// Fee weight of an uncommitted position: 1x, in percent.
pub const BASE_WEIGHT_PCT: u128 = 100;

/// A loyalty commitment (ADR 0016 #17): more weight in the fee split for
/// shares committed for a while. It only moves fees between depositors;
/// the project pays nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LoyaltyTier {
    /// 30 days at 1.25x.
    Days30,
    /// 90 days at 1.5x.
    Days90,
    /// 180 days at 2x.
    Days180,
}

impl LoyaltyTier {
    pub const fn weight_pct(self) -> u128 {
        match self {
            LoyaltyTier::Days30 => 125,
            LoyaltyTier::Days90 => 150,
            LoyaltyTier::Days180 => 200,
        }
    }

    pub const fn duration_secs(self) -> u64 {
        let days = match self {
            LoyaltyTier::Days30 => 30,
            LoyaltyTier::Days90 => 90,
            LoyaltyTier::Days180 => 180,
        };
        days * 24 * 60 * 60
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commitment {
    pub tier: LoyaltyTier,
    /// Time the boost ends; withdrawing before it forfeits the boost.
    pub until: u64,
}

/// One deposit's shares: its own warm-up and its own commitment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lot {
    pub owner: Account,
    pub shares: u128,
    pub deposited_at: u64,
    pub matures_at: u64,
    /// Past the warm-up: earning fees.
    pub mature: bool,
    pub commitment: Option<Commitment>,
    debt: [U256; 2],
    /// Fees settled to this lot and not yet paid, per side.
    accrued: [u128; 2],
    /// The part of `accrued` earned only because of the boost, given back
    /// to the other depositors if the commitment is broken.
    boost_extra: [u128; 2],
}

impl Lot {
    fn weight_pct(&self) -> u128 {
        self.commitment
            .map_or(BASE_WEIGHT_PCT, |c| c.tier.weight_pct())
    }

    fn weight(&self) -> Result<u128, MarketError> {
        if !self.mature {
            return Ok(0);
        }
        self.shares
            .checked_mul(self.weight_pct())
            .ok_or(MarketError::Overflow)
    }

    /// Fees settled so far and not yet paid, per side (A, B).
    pub fn accrued(&self) -> [Units; 2] {
        [Units::new(self.accrued[0]), Units::new(self.accrued[1])]
    }
}

/// Deposits made into a KSTD pool's opening window, not yet shares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowDeposit {
    pub a: Units,
    pub b: Units,
    /// Time of the latest deposit: the warm-up of the shares issued at
    /// opening counts from here.
    pub last_time: u64,
}

/// What a KSTD opening window would open as now ([`Pool::opening_preview`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpeningPreview {
    /// The capped totals: their ratio is the opening price.
    pub price_totals: [Units; 2],
    /// The reserves it would open with: the capped totals less deposits
    /// too small for a share, which are returned.
    pub reserves: [Units; 2],
    /// Depositors who would hold shares and count toward the minimum
    /// number on each side: at least the side's floor there, after the cap.
    pub depositors: [usize; 2],
}

struct OpeningPlan {
    preview: OpeningPreview,
    refunds: Vec<Refund>,
    holders: Vec<(Account, u128, u64)>,
}

/// A window deposit held to the per-side caps of [`Pool::window_caps`].
fn capped(dep: &WindowDeposit, caps: [Units; 2]) -> [Units; 2] {
    [
        Units::new(dep.a.get().min(caps[0].get())),
        Units::new(dep.b.get().min(caps[1].get())),
    ]
}

/// What kind of pool, which decides how it opens (ADR 0069 #26-#27).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolKind {
    /// A KSTD pair: deposits from genesis, trading from `open_height`,
    /// priced at the ratio of the deposit totals. Never uses an outside
    /// price for pricing or guarding (market-engine.md).
    Kstd { open_height: u64 },
    /// A pair without KSTD: reference-price first deposit, closed to
    /// trading until the buy side reaches its minimum, guard band.
    External,
}

/// The guard band of a pool without KSTD (market-engine.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    /// Refuse trades that end more than `band_bps` from `reference` and
    /// further from it than they started.
    Band { reference: Price, band_bps: u128 },
    /// The pool is past the published depth: no band (the circuit breaker
    /// still applies).
    Off,
}

/// A priced hop through one pool, not yet applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HopQuote {
    pub pair: Pair,
    pub input: Asset,
    pub output: Asset,
    /// What the trader puts in, fee included.
    pub amount_in: Units,
    pub fee: FeeBreakdown,
    /// What goes into the reserves: `amount_in - fee.total`.
    pub net_in: Units,
    pub amount_out: Units,
    /// How far the hop moves the pool's price, in bps rounded up.
    pub price_impact_bps: u128,
    reserves_before: [Units; 2],
}

/// Shares issued or window deposit recorded by an add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Added {
    pub shares: u128,
    pub used: [Units; 2],
}

/// What a withdrawal from a lot pays out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    /// Pro-rata reserves, per side (A, B).
    pub reserves: [Units; 2],
    /// Accrued fees paid, per side.
    pub fees: [Units; 2],
    /// Boost given up by an early exit, per side: handed to the other
    /// warmed-up depositors, or to the LP fund if there are none.
    pub forfeited: [Units; 2],
    /// The part of `forfeited` sent to the LP fund because no other
    /// position was warmed up to receive it.
    pub forfeit_to_lp: [Units; 2],
    /// Pot remainder sent to the LP fund because the pool emptied.
    pub dust_to_lp: [Units; 2],
}

/// A return of opening-window deposits too small to earn a share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refund {
    pub account: Account,
    pub asset: Asset,
    pub amount: Units,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    pair: Pair,
    kind: PoolKind,
    trading: bool,
    paused: bool,
    guard: Option<Guard>,
    reserves: [Units; 2],
    total_shares: u128,
    lots: BTreeMap<LotId, Lot>,
    window: BTreeMap<Account, WindowDeposit>,
    window_totals: [Units; 2],
    /// Depositors' fees held, per side: everything settled, carried or not
    /// yet distributed.
    fee_pot: [Units; 2],
    acc: [U256; 2],
    carry: [U256; 2],
    /// Fees that arrived while no position was warmed up, waiting for one.
    undistributed: [Units; 2],
    total_weight: u128,
    opened_with: Option<[Units; 2]>,
    failed_openings: u32,
}

impl Pool {
    pub(crate) fn new(pair: Pair, kstd_open_height: u64) -> Pool {
        let kind = if pair.has_kstd() {
            PoolKind::Kstd {
                open_height: kstd_open_height,
            }
        } else {
            PoolKind::External
        };
        Pool {
            pair,
            kind,
            trading: false,
            paused: false,
            guard: None,
            reserves: [Units::ZERO; 2],
            total_shares: 0,
            lots: BTreeMap::new(),
            window: BTreeMap::new(),
            window_totals: [Units::ZERO; 2],
            fee_pot: [Units::ZERO; 2],
            acc: [U256::zero(); 2],
            carry: [U256::zero(); 2],
            undistributed: [Units::ZERO; 2],
            total_weight: 0,
            opened_with: None,
            failed_openings: 0,
        }
    }

    pub fn pair(&self) -> Pair {
        self.pair
    }

    pub fn kind(&self) -> PoolKind {
        self.kind
    }

    pub fn is_trading(&self) -> bool {
        self.trading
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn guard(&self) -> Option<Guard> {
        self.guard
    }

    pub fn reserve(&self, side: Side) -> Units {
        self.reserves[side.index()]
    }

    pub fn total_shares(&self) -> u128 {
        self.total_shares
    }

    pub fn lot(&self, id: LotId) -> Option<&Lot> {
        self.lots.get(&id)
    }

    pub fn lots(&self) -> impl Iterator<Item = (&LotId, &Lot)> {
        self.lots.iter()
    }

    pub fn window(&self) -> impl Iterator<Item = (&Account, &WindowDeposit)> {
        self.window.iter()
    }

    /// Live totals of the opening window, per side (ADR 0069 #27).
    pub fn window_totals(&self) -> [Units; 2] {
        self.window_totals
    }

    /// Each side's cap on what one depositor counts for at opening (ADR
    /// 0089): the largest `c` with `c <= pct% of sum(min(a_i, c))` over that
    /// side's deposits, so once capped nobody holds more than `pct`% of the
    /// side. `pct * sum(min(a_i, c)) - 100c` is concave in `c` and zero at
    /// 0, so the `c` that satisfy it run from 0 to one top, which a binary
    /// search finds: at most 128 passes over the window, integers only.
    /// With fewer than `100 / pct` depositors on a side its cap is 0.
    pub fn window_caps(&self, max_pct: u128) -> Result<[Units; 2], MarketError> {
        let mut caps = [Units::ZERO; 2];
        for (i, cap) in caps.iter_mut().enumerate() {
            let amounts: Vec<u128> = self
                .window
                .values()
                .map(|d| [d.a, d.b][i].get())
                .filter(|a| *a > 0)
                .collect();
            let top = amounts.iter().copied().max().unwrap_or(0);
            if max_pct >= 100 {
                *cap = Units::new(top);
                continue;
            }
            let fits = |c: u128| -> Result<bool, MarketError> {
                let mut sum: u128 = 0;
                for a in &amounts {
                    sum = sum.checked_add((*a).min(c)).ok_or(MarketError::Overflow)?;
                }
                // c <= floor(sum * pct / 100) exactly when 100c <= sum * pct.
                let limit = mul_div_floor_u128(sum, max_pct, 100).ok_or(MarketError::Overflow)?;
                Ok(c <= limit)
            };
            // fits(lo) always holds (fits(0) trivially); hi only drops
            // below values that don't fit.
            let (mut lo, mut hi) = (0u128, top);
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if fits(mid)? {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            *cap = Units::new(lo);
        }
        Ok(caps)
    }

    /// The window's totals as the opening would price them: every
    /// depositor's amounts held to `caps` ([`Self::window_caps`]).
    pub fn window_capped_totals(&self, caps: [Units; 2]) -> Result<[Units; 2], MarketError> {
        let mut totals = [Units::ZERO; 2];
        for dep in self.window.values() {
            let used = capped(dep, caps);
            totals = [
                totals[0].checked_add(used[0])?,
                totals[1].checked_add(used[1])?,
            ];
        }
        Ok(totals)
    }

    pub fn fee_pot(&self, side: Side) -> Units {
        self.fee_pot[side.index()]
    }

    /// The pool's price: side B's base units per side A's base unit.
    pub fn price(&self) -> Option<Price> {
        if self.reserves[0].is_zero() || self.reserves[1].is_zero() {
            return None;
        }
        Price::from_ratio(self.reserves[1], self.reserves[0]).ok()
    }

    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub(crate) fn set_guard(&mut self, guard: Option<Guard>) {
        self.guard = guard;
    }

    pub(crate) fn set_trading(&mut self) {
        self.trading = true;
    }

    fn side(&self, asset: Asset) -> Result<Side, MarketError> {
        self.pair
            .side_of(asset)
            .ok_or(MarketError::AssetNotInPair(asset))
    }

    /// Still collecting its opening window (a KSTD pool before it opens).
    pub fn is_collecting(&self) -> bool {
        matches!(self.kind, PoolKind::Kstd { .. }) && !self.trading
    }

    /// Whether the opening window takes deposits at `height`: only before
    /// its freeze starts. A deposit made later can never count toward the
    /// opening it would precede; after a failed opening it goes into the
    /// fresh window.
    pub fn accepts_window_deposits(&self, height: u64) -> bool {
        match self.kind {
            PoolKind::Kstd { open_height } => {
                !self.trading && height < open_height.saturating_sub(PRE_OPEN_FREEZE_BLOCKS)
            }
            PoolKind::External => false,
        }
    }

    /// The window totals the pool opened with (its opening price), once open.
    pub fn opened_with(&self) -> Option<[Units; 2]> {
        self.opened_with
    }

    /// How many times the opening window failed to open and started again.
    pub fn failed_openings(&self) -> u32 {
        self.failed_openings
    }

    /// In the announced freeze before a KSTD pool opens (no deposits).
    pub fn is_frozen(&self, height: u64) -> bool {
        match self.kind {
            PoolKind::Kstd { open_height } => {
                !self.trading
                    && height < open_height
                    && height >= open_height.saturating_sub(PRE_OPEN_FREEZE_BLOCKS)
            }
            PoolKind::External => false,
        }
    }

    /// Whether the opening window lets depositors take theirs back at
    /// `height`: only before `open_height - freeze - lead`, so deposits stay
    /// open for [`WINDOW_WITHDRAW_LEAD_BLOCKS`] after the last possible
    /// withdrawal. After a failed opening the fresh window's open height is
    /// far ahead, so withdrawals open again at once.
    pub fn accepts_window_withdrawals(&self, height: u64) -> bool {
        match self.kind {
            PoolKind::Kstd { open_height } => {
                let close = open_height
                    .saturating_sub(PRE_OPEN_FREEZE_BLOCKS)
                    .saturating_sub(WINDOW_WITHDRAW_LEAD_BLOCKS);
                !self.trading && height < close
            }
            PoolKind::External => false,
        }
    }

    // ---- time --------------------------------------------------------------

    /// Brings the pool up to `now`: settles a KSTD pool's opening window
    /// whose height has come (as `decision` says), ends commitments that ran
    /// out, and starts lots whose warm-up is over. Must run before anything
    /// else at `now`, so a fee is never paid to a lot that matured after it
    /// or withheld from one that matured before.
    pub(crate) fn advance(
        &mut self,
        now: Now,
        next_lot: &mut u64,
        decision: OpenDecision,
        rules: WindowRules,
    ) -> Result<Vec<Refund>, MarketError> {
        let mut refunds = Vec::new();
        if let PoolKind::Kstd { open_height } = self.kind {
            if !self.trading && now.height >= open_height {
                let opened = match decision {
                    OpenDecision::Open => self.open_from_window(next_lot, rules)?,
                    OpenDecision::Fail => None,
                };
                match opened {
                    Some(r) => refunds = r,
                    None => self.reschedule(now),
                }
            }
        }
        let ids: Vec<LotId> = self.lots.keys().copied().collect();
        for id in ids {
            let Some(lot) = self.lots.get(&id) else {
                continue;
            };
            if let Some(c) = lot.commitment {
                if c.until <= now.time {
                    // Served in full: the boost earned is kept.
                    self.settle(id)?;
                    let lot = self.lot_mut(id)?;
                    let extra_weight = if lot.mature {
                        lot.shares
                            .checked_mul(c.tier.weight_pct() - BASE_WEIGHT_PCT)
                            .ok_or(MarketError::Overflow)?
                    } else {
                        0
                    };
                    lot.boost_extra = [0; 2];
                    lot.commitment = None;
                    self.total_weight = self
                        .total_weight
                        .checked_sub(extra_weight)
                        .ok_or(MarketError::Overflow)?;
                }
            }
            let acc = self.acc;
            let lot = self.lot_mut(id)?;
            if !lot.mature && lot.matures_at <= now.time {
                lot.mature = true;
                lot.debt = acc;
                let w = lot.weight()?;
                self.total_weight = self
                    .total_weight
                    .checked_add(w)
                    .ok_or(MarketError::Overflow)?;
            }
        }
        // Fees held while nobody was warmed up go to the lots that warmed up
        // at this step, now, on both sides. Held until the side's next
        // distribution instead, they reached lots that warmed up later, and
        // a withdrawal in between was paid without its share (proptest
        // `nobody_gets_back_more_than_they_put_in`, 2026-10-28).
        if self.total_weight > 0 {
            for i in 0..2 {
                self.distribute(i, Units::ZERO, false)?;
            }
        }
        Ok(refunds)
    }

    /// A window that couldn't open starts a fresh one: nothing it holds is
    /// used, every depositor can take theirs back in full, and the next
    /// opening needs its own deposit period and full freeze.
    fn reschedule(&mut self, now: Now) {
        self.kind = PoolKind::Kstd {
            open_height: now.height.saturating_add(KSTD_WINDOW_RETRY_BLOCKS),
        };
        self.failed_openings = self.failed_openings.saturating_add(1);
    }

    /// What the opening window would open as now (ADR 0089): the opening
    /// price, the reserves, how many depositors would hold shares on each
    /// side, and what goes back to whom. Pure; both the minimum check and
    /// the opening itself use it, so they can't disagree. Each depositor is
    /// held to the per-side cap of [`Self::window_caps`] and the excess
    /// returned. With `X`, `Y` the capped totals, a depositor's value at
    /// that price is `a_i * Y/X + b_i` in B units, out of `2Y`, so with
    /// `S = sqrt(X*Y)`: `shares_i = floor(S * a_i / 2X) + floor(S * b_i /
    /// 2Y)`. The floors leave a few shares unissued, which only adds to
    /// every share's value. A deposit too small for one share is returned
    /// too. `None` if a side is empty, or would be once those returns are
    /// made (shares outstanding against an empty side have no price).
    fn plan_opening(&self, rules: WindowRules) -> Result<Option<OpeningPlan>, MarketError> {
        let caps = self.window_caps(rules.max_depositor_pct)?;
        let [x, y] = self.window_capped_totals(caps)?;
        if x.is_zero() || y.is_zero() {
            return Ok(None);
        }
        let s = sqrt_mul_floor_u128(x.get(), y.get());
        let two_x = x.get().checked_mul(2).ok_or(MarketError::Overflow)?;
        let two_y = y.get().checked_mul(2).ok_or(MarketError::Overflow)?;
        let mut refunds = Vec::new();
        let mut holders = Vec::new();
        let mut depositors = [0usize; 2];
        let mut reserves = [x, y];
        for (account, dep) in &self.window {
            let used = capped(dep, caps);
            // Above the cap: returned, never priced or pooled.
            for (side, amount) in [(Side::A, dep.a), (Side::B, dep.b)] {
                let excess = amount.checked_sub(used[side.index()])?;
                if !excess.is_zero() {
                    refunds.push(Refund {
                        account: *account,
                        asset: self.pair.asset(side),
                        amount: excess,
                    });
                }
            }
            let shares = mul_div_floor_u128(s, used[0].get(), two_x)
                .and_then(|p| p.checked_add(mul_div_floor_u128(s, used[1].get(), two_y)?))
                .ok_or(MarketError::Overflow)?;
            if shares == 0 {
                // Too small to own anything: give it back rather than
                // leave it to the others.
                for (side, amount) in [(Side::A, used[0]), (Side::B, used[1])] {
                    if !amount.is_zero() {
                        reserves[side.index()] = reserves[side.index()].checked_sub(amount)?;
                        refunds.push(Refund {
                            account: *account,
                            asset: self.pair.asset(side),
                            amount,
                        });
                    }
                }
            } else {
                // A fixed floor, not a share of the side, so a late large
                // deposit can't push others under it (ADR 0089).
                for ((count, amount), floor) in
                    depositors.iter_mut().zip(used).zip(rules.count_floor)
                {
                    if !amount.is_zero() && amount.get() >= floor.get() {
                        *count += 1;
                    }
                }
                holders.push((*account, shares, dep.last_time));
            }
        }
        if reserves[0].is_zero() || reserves[1].is_zero() || holders.is_empty() {
            return Ok(None);
        }
        Ok(Some(OpeningPlan {
            preview: OpeningPreview {
                price_totals: [x, y],
                reserves,
                depositors,
            },
            refunds,
            holders,
        }))
    }

    /// The opening window as it would open now, for the live display and
    /// the minimum check: `None` while a side would be empty.
    pub(crate) fn opening_preview(
        &self,
        rules: WindowRules,
    ) -> Result<Option<OpeningPreview>, MarketError> {
        Ok(self.plan_opening(rules)?.map(|p| p.preview))
    }

    /// Opens the pool from [`Self::plan_opening`]. `None`, with nothing
    /// changed, if there is no plan or a side has fewer than
    /// `rules.min_depositors` depositors holding shares.
    fn open_from_window(
        &mut self,
        next_lot: &mut u64,
        rules: WindowRules,
    ) -> Result<Option<Vec<Refund>>, MarketError> {
        let Some(plan) = self.plan_opening(rules)? else {
            return Ok(None);
        };
        if plan
            .preview
            .depositors
            .iter()
            .any(|n| *n < rules.min_depositors)
        {
            return Ok(None);
        }
        for (account, shares, last_time) in plan.holders {
            let id = LotId(*next_lot);
            *next_lot = next_lot.checked_add(1).ok_or(MarketError::Overflow)?;
            self.insert_lot(id, account, shares, last_time)?;
        }
        self.window.clear();
        self.reserves = plan.preview.reserves;
        self.opened_with = Some(plan.preview.price_totals);
        self.window_totals = [Units::ZERO; 2];
        self.trading = true;
        Ok(Some(plan.refunds))
    }

    fn insert_lot(
        &mut self,
        id: LotId,
        owner: Account,
        shares: u128,
        deposited_at: u64,
    ) -> Result<(), MarketError> {
        self.total_shares = self
            .total_shares
            .checked_add(shares)
            .ok_or(MarketError::Overflow)?;
        self.lots.insert(
            id,
            Lot {
                owner,
                shares,
                deposited_at,
                matures_at: deposited_at.saturating_add(WARMUP_SECS),
                mature: false,
                commitment: None,
                debt: self.acc,
                accrued: [0; 2],
                boost_extra: [0; 2],
            },
        );
        Ok(())
    }

    fn lot_mut(&mut self, id: LotId) -> Result<&mut Lot, MarketError> {
        self.lots.get_mut(&id).ok_or(MarketError::UnknownLot(id))
    }

    // ---- fee accounting ----------------------------------------------------

    /// Moves the lot's share of fees distributed since its last settlement
    /// into `accrued`, splitting off the part due only to its boost.
    fn settle(&mut self, id: LotId) -> Result<(), MarketError> {
        let acc = self.acc;
        let lot = self.lot_mut(id)?;
        if !lot.mature {
            lot.debt = acc;
            return Ok(());
        }
        let weight = lot.weight()?;
        let base_weight = lot
            .shares
            .checked_mul(BASE_WEIGHT_PCT)
            .ok_or(MarketError::Overflow)?;
        for (i, acc_i) in acc.iter().enumerate() {
            let delta = acc_i
                .checked_sub(lot.debt[i])
                .ok_or(MarketError::Overflow)?;
            let earned = scaled_share(weight, delta)?;
            let base = scaled_share(base_weight, delta)?;
            lot.accrued[i] = lot.accrued[i]
                .checked_add(earned)
                .ok_or(MarketError::Overflow)?;
            // weight >= base_weight, so earned >= base.
            lot.boost_extra[i] = lot.boost_extra[i]
                .checked_add(earned - base)
                .ok_or(MarketError::Overflow)?;
            lot.debt[i] = *acc_i;
        }
        Ok(())
    }

    /// Shares `amount` of side `i` out among warmed-up weight. With
    /// `into_pot`, the units are new to the pool; without, they are already
    /// in the pot (a forfeited boost being handed on).
    fn distribute(&mut self, i: usize, amount: Units, into_pot: bool) -> Result<(), MarketError> {
        if into_pot {
            self.fee_pot[i] = self.fee_pot[i].checked_add(amount)?;
        }
        let total = self.undistributed[i].checked_add(amount)?;
        if total.is_zero() {
            return Ok(());
        }
        if self.total_weight == 0 {
            // Nobody has warmed up yet: hold it for the first who does.
            self.undistributed[i] = total;
            return Ok(());
        }
        // total < 2^128 and the scale < 2^60; the carry is below the weight.
        let num = U256::from(total.get())
            .checked_mul(acc_scale())
            .and_then(|n| n.checked_add(self.carry[i]))
            .ok_or(MarketError::Overflow)?;
        let w = U256::from(self.total_weight);
        self.acc[i] = self.acc[i]
            .checked_add(num / w)
            .ok_or(MarketError::Overflow)?;
        self.carry[i] = num % w;
        self.undistributed[i] = Units::ZERO;
        Ok(())
    }

    /// Fees the lot would be paid if it withdrew now (settled plus not yet
    /// settled), per side. Read-only.
    pub fn pending_fees(&self, id: LotId) -> Result<[Units; 2], MarketError> {
        let lot = self.lots.get(&id).ok_or(MarketError::UnknownLot(id))?;
        let mut out = [Units::ZERO; 2];
        let weight = lot.weight()?;
        for (i, slot) in out.iter_mut().enumerate() {
            let delta = self.acc[i]
                .checked_sub(lot.debt[i])
                .ok_or(MarketError::Overflow)?;
            let fresh = if lot.mature {
                scaled_share(weight, delta)?
            } else {
                0
            };
            *slot = Units::new(
                lot.accrued[i]
                    .checked_add(fresh)
                    .ok_or(MarketError::Overflow)?,
            );
        }
        Ok(out)
    }

    /// The KSTD bonus (off by default): extra KSTD from the LP fund, shared
    /// like fees among warmed-up depositors of a KSTD pool.
    pub(crate) fn distribute_bonus(&mut self, amount: Units) -> Result<(), MarketError> {
        let side = self
            .pair
            .side_of(Asset::Kstd)
            .ok_or(MarketError::BonusNeedsKstdPool)?;
        if self.total_weight == 0 {
            return Err(MarketError::NoBonusRecipients);
        }
        self.distribute(side.index(), amount, true)
    }

    // ---- deposits and withdrawals -----------------------------------------

    /// Records an opening-window deposit (one or both sides).
    pub(crate) fn add_to_window(
        &mut self,
        owner: Account,
        amounts: [Units; 2],
        now: Now,
    ) -> Result<(), MarketError> {
        if !self.is_collecting() {
            return Err(MarketError::WindowClosed(self.pair));
        }
        if !self.accepts_window_deposits(now.height) {
            return Err(MarketError::Frozen(self.pair));
        }
        if amounts[0].is_zero() && amounts[1].is_zero() {
            return Err(MarketError::ZeroAmount);
        }
        let totals = [
            self.window_totals[0].checked_add(amounts[0])?,
            self.window_totals[1].checked_add(amounts[1])?,
        ];
        let entry = self.window.entry(owner).or_default();
        let updated = WindowDeposit {
            a: entry.a.checked_add(amounts[0])?,
            b: entry.b.checked_add(amounts[1])?,
            last_time: now.time,
        };
        *entry = updated;
        self.window_totals = totals;
        Ok(())
    }

    /// Takes back everything `owner` put in the opening window.
    pub(crate) fn withdraw_window(
        &mut self,
        owner: Account,
        now: Now,
    ) -> Result<[Units; 2], MarketError> {
        if !self.is_collecting() {
            return Err(MarketError::WindowClosed(self.pair));
        }
        if !self.accepts_window_withdrawals(now.height) {
            return Err(MarketError::Frozen(self.pair));
        }
        let dep = self
            .window
            .get(&owner)
            .copied()
            .ok_or(MarketError::NothingInWindow(self.pair))?;
        self.window_totals = [
            self.window_totals[0].checked_sub(dep.a)?,
            self.window_totals[1].checked_sub(dep.b)?,
        ];
        self.window.remove(&owner);
        Ok([dep.a, dep.b])
    }

    /// Adds two-sided liquidity outside the opening window. The first
    /// deposit of a pool without KSTD must sit within the reference
    /// tolerance (ADR 0069 #26); a KSTD pool emptied after opening is
    /// re-seeded at whatever ratio its first depositor brings.
    pub(crate) fn add_liquidity(
        &mut self,
        id: LotId,
        owner: Account,
        amounts: [Units; 2],
        reference: Option<Price>,
        now: Now,
    ) -> Result<Added, MarketError> {
        if self.is_collecting() {
            return Err(MarketError::NotTrading(self.pair));
        }
        let [a, b] = amounts;
        let added = if self.total_shares == 0 {
            if a.is_zero() || b.is_zero() {
                return Err(MarketError::FirstDepositNeedsBothSides(self.pair));
            }
            if self.kind == PoolKind::External {
                let reference = reference.ok_or(MarketError::NoReference(self.pair))?;
                let deviation_bps = ratio_deviation_bps(b, a, reference)?;
                if deviation_bps > REFERENCE_TOLERANCE_BPS {
                    return Err(MarketError::ReferenceMismatch {
                        deviation_bps,
                        limit_bps: REFERENCE_TOLERANCE_BPS,
                    });
                }
            }
            let shares = sqrt_mul_floor_u128(a.get(), b.get());
            Added {
                shares,
                used: [a, b],
            }
        } else {
            let s = self.total_shares;
            let [x, y] = self.reserves;
            let by_a = mul_div_floor_u128(a.get(), s, x.get()).ok_or(MarketError::Overflow)?;
            let by_b = mul_div_floor_u128(b.get(), s, y.get()).ok_or(MarketError::Overflow)?;
            let shares = by_a.min(by_b);
            let used_a = mul_div_ceil_u128(shares, x.get(), s).ok_or(MarketError::Overflow)?;
            let used_b = mul_div_ceil_u128(shares, y.get(), s).ok_or(MarketError::Overflow)?;
            Added {
                shares,
                used: [Units::new(used_a), Units::new(used_b)],
            }
        };
        if added.shares == 0 {
            return Err(MarketError::ZeroOutput);
        }
        let reserves = [
            self.reserves[0].checked_add(added.used[0])?,
            self.reserves[1].checked_add(added.used[1])?,
        ];
        self.insert_lot(id, owner, added.shares, now.time)?;
        self.reserves = reserves;
        Ok(added)
    }

    /// Withdraws `shares` from a lot: pro-rata reserves plus every fee the
    /// lot has accrued. Before the end of a commitment, the boost is
    /// forfeited and fees earned under it count at 1x; the difference goes
    /// to the other warmed-up depositors (ADR 0016 #17).
    ///
    /// Rounding: reserves and each lot's fees are rounded down, so nobody
    /// is paid a unit the pool doesn't owe. The units rounded off stay in
    /// the pool (reserves) or its fee pot (with the sub-unit `carry`), and
    /// the pot's remainder goes to the LP fund when the last share leaves
    /// (`dust_to_lp`, the same rule as the fee split's dust; fee.rs). That
    /// remainder can be more than dust: fees held because nobody had warmed
    /// up yet, if every position leaves before anyone does. After
    /// a partial withdrawal the rest of the lot holds no fee: every one it
    /// had earned was paid out with this one.
    pub(crate) fn remove_liquidity(
        &mut self,
        id: LotId,
        owner: Account,
        shares: u128,
    ) -> Result<Removed, MarketError> {
        let lot = self.lots.get(&id).ok_or(MarketError::UnknownLot(id))?;
        if lot.owner != owner {
            return Err(MarketError::NotOwner(owner));
        }
        if shares == 0 {
            return Err(MarketError::ZeroAmount);
        }
        if shares > lot.shares {
            return Err(MarketError::InsufficientShares);
        }
        self.settle(id)?;
        let mut removed = Removed::default();
        let lot = self.lot_mut(id)?;
        let mut weight_drop: u128 = 0;
        if let Some(c) = lot.commitment.take() {
            // advance() has already ended commitments that ran out, so any
            // left here is broken early.
            for i in 0..2 {
                removed.forfeited[i] = Units::new(lot.boost_extra[i]);
                lot.accrued[i] = lot.accrued[i]
                    .checked_sub(lot.boost_extra[i])
                    .ok_or(MarketError::Overflow)?;
            }
            lot.boost_extra = [0; 2];
            if lot.mature {
                weight_drop = lot
                    .shares
                    .checked_mul(c.tier.weight_pct() - BASE_WEIGHT_PCT)
                    .ok_or(MarketError::Overflow)?;
            }
        }
        if lot.mature {
            weight_drop = weight_drop
                .checked_add(
                    shares
                        .checked_mul(BASE_WEIGHT_PCT)
                        .ok_or(MarketError::Overflow)?,
                )
                .ok_or(MarketError::Overflow)?;
        }
        removed.fees = [Units::new(lot.accrued[0]), Units::new(lot.accrued[1])];
        lot.accrued = [0; 2];
        lot.shares -= shares;
        let empty_lot = lot.shares == 0;

        let s = self.total_shares;
        for i in 0..2 {
            removed.reserves[i] = Units::new(
                mul_div_floor_u128(shares, self.reserves[i].get(), s)
                    .ok_or(MarketError::Overflow)?,
            );
            self.reserves[i] = self.reserves[i].checked_sub(removed.reserves[i])?;
            self.fee_pot[i] = self.fee_pot[i].checked_sub(removed.fees[i])?;
        }
        self.total_shares -= shares;
        self.total_weight = self
            .total_weight
            .checked_sub(weight_drop)
            .ok_or(MarketError::Overflow)?;
        if empty_lot {
            self.lots.remove(&id);
        }
        if removed.forfeited.iter().any(|f| !f.is_zero()) {
            self.hand_on_forfeit(owner, &mut removed)?;
        }
        if self.total_shares == 0 {
            // Nobody left to claim the pot's rounding remainder.
            removed.dust_to_lp = self.fee_pot;
            self.fee_pot = [Units::ZERO; 2];
            self.undistributed = [Units::ZERO; 2];
            self.acc = [U256::zero(); 2];
            self.carry = [U256::zero(); 2];
            self.total_weight = 0;
            if self.kind == PoolKind::External {
                // Must meet its minimum again before trading.
                self.trading = false;
            }
        }
        Ok(removed)
    }

    /// Hands a forfeited boost (already in the pot) to the *other* warmed-up
    /// depositors. Every lot the leaver still holds in this pool (the rest
    /// of the one it left early, and any others) is settled, left out while
    /// the forfeit is shared, and its debt moved past it, so none of it comes
    /// back to the leaver. If nobody else is warmed up, the forfeit goes to
    /// the LP fund instead of waiting: a later distribution would include
    /// the leaver's remaining weight (review L-A).
    fn hand_on_forfeit(
        &mut self,
        owner: Account,
        removed: &mut Removed,
    ) -> Result<(), MarketError> {
        // advance() shares out held fees as soon as anyone is warmed up, and
        // runs before every operation, so none can be waiting here.
        debug_assert!(self.total_weight == 0 || self.undistributed.iter().all(|u| u.is_zero()));
        let own: Vec<LotId> = self
            .lots
            .iter()
            .filter(|(_, l)| l.owner == owner)
            .map(|(id, _)| *id)
            .collect();
        let mut own_weight: u128 = 0;
        for id in &own {
            self.settle(*id)?;
            own_weight = own_weight
                .checked_add(self.lot_mut(*id)?.weight()?)
                .ok_or(MarketError::Overflow)?;
        }
        let others = self
            .total_weight
            .checked_sub(own_weight)
            .ok_or(MarketError::Overflow)?;
        if others == 0 {
            for i in 0..2 {
                self.fee_pot[i] = self.fee_pot[i].checked_sub(removed.forfeited[i])?;
            }
            removed.forfeit_to_lp = removed.forfeited;
            return Ok(());
        }
        self.total_weight = others;
        for i in 0..2 {
            self.distribute(i, removed.forfeited[i], false)?;
        }
        self.total_weight = others
            .checked_add(own_weight)
            .ok_or(MarketError::Overflow)?;
        let acc = self.acc;
        for id in &own {
            self.lot_mut(*id)?.debt = acc;
        }
        Ok(())
    }

    /// Commits a lot for a loyalty tier, from `now`.
    pub(crate) fn commit(
        &mut self,
        id: LotId,
        owner: Account,
        tier: LoyaltyTier,
        now: Now,
    ) -> Result<(), MarketError> {
        let lot = self.lots.get(&id).ok_or(MarketError::UnknownLot(id))?;
        if lot.owner != owner {
            return Err(MarketError::NotOwner(owner));
        }
        if lot.commitment.is_some() {
            return Err(MarketError::AlreadyCommitted);
        }
        self.settle(id)?;
        let lot = self.lot_mut(id)?;
        lot.commitment = Some(Commitment {
            tier,
            until: now.time.saturating_add(tier.duration_secs()),
        });
        let extra = if lot.mature {
            lot.shares
                .checked_mul(tier.weight_pct() - BASE_WEIGHT_PCT)
                .ok_or(MarketError::Overflow)?
        } else {
            0
        };
        self.total_weight = self
            .total_weight
            .checked_add(extra)
            .ok_or(MarketError::Overflow)?;
        Ok(())
    }

    /// The part of an input on `input` that `trader`'s warmed-up shares
    /// cover, which pays the discounted depositors' rate: their pro-rata
    /// claim on the input reserve, rounded down.
    // DECISION #16: ADR 0016 #18 says the discount is "scaled to share size"
    // without saying how. Rule used: the discount covers the input up to
    // the trader's own warmed-up claim on that side of the pool; the rest
    // pays the full 0.30%. Warmed-up shares only, so depositing just to cut
    // the fee on one large trade doesn't work.
    pub fn discount_cap(&self, trader: Account, input: Asset) -> Result<Units, MarketError> {
        let side = self.side(input)?;
        if self.total_shares == 0 {
            return Ok(Units::ZERO);
        }
        let mut shares: u128 = 0;
        for lot in self.lots.values() {
            if lot.owner == trader && lot.mature {
                shares = shares
                    .checked_add(lot.shares)
                    .ok_or(MarketError::Overflow)?;
            }
        }
        Ok(Units::new(
            mul_div_floor_u128(shares, self.reserves[side.index()].get(), self.total_shares)
                .ok_or(MarketError::Overflow)?,
        ))
    }

    /// The reserves a lot's shares stand for now, rounded down, per side.
    pub fn lot_reserves(&self, id: LotId) -> Result<[Units; 2], MarketError> {
        let lot = self.lots.get(&id).ok_or(MarketError::UnknownLot(id))?;
        let mut out = [Units::ZERO; 2];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = Units::new(
                mul_div_floor_u128(lot.shares, self.reserves[i].get(), self.total_shares)
                    .ok_or(MarketError::Overflow)?,
            );
        }
        Ok(out)
    }

    // ---- swaps -------------------------------------------------------------

    fn check_tradeable(&self) -> Result<(), MarketError> {
        if !self.trading {
            return Err(MarketError::NotTrading(self.pair));
        }
        if self.paused {
            return Err(MarketError::Paused(self.pair));
        }
        if self.reserves[0].is_zero() || self.reserves[1].is_zero() {
            return Err(MarketError::EmptyPool(self.pair));
        }
        Ok(())
    }

    /// Prices a swap of exactly `amount_in` of `input`.
    pub fn quote_exact_in(
        &self,
        fees: &FeeSchedule,
        input: Asset,
        amount_in: Units,
        discount_cap: Units,
    ) -> Result<HopQuote, MarketError> {
        self.check_tradeable()?;
        let side_in = self.side(input)?;
        if amount_in.is_zero() {
            return Err(MarketError::ZeroAmount);
        }
        let x = self.reserves[side_in.index()];
        let y = self.reserves[side_in.other().index()];
        let fee = fees.fee(amount_in, discount_cap)?;
        let net_in = amount_in.checked_sub(fee.total)?;
        let out = mul_div_floor_u128(y.get(), net_in.get(), x.checked_add(net_in)?.get())
            .ok_or(MarketError::Overflow)?;
        if out == 0 {
            return Err(MarketError::ZeroOutput);
        }
        self.finish_quote(side_in, amount_in, fee, net_in, Units::new(out))
    }

    /// Prices a swap paying out exactly `amount_out` of `output`.
    pub fn quote_exact_out(
        &self,
        fees: &FeeSchedule,
        output: Asset,
        amount_out: Units,
        discount_cap: Units,
    ) -> Result<HopQuote, MarketError> {
        self.check_tradeable()?;
        let side_out = self.side(output)?;
        let side_in = side_out.other();
        if amount_out.is_zero() {
            return Err(MarketError::ZeroAmount);
        }
        let x = self.reserves[side_in.index()];
        let y = self.reserves[side_out.index()];
        if amount_out >= y {
            return Err(MarketError::InsufficientLiquidity);
        }
        let need = mul_div_ceil_u128(x.get(), amount_out.get(), y.get() - amount_out.get())
            .ok_or(MarketError::Overflow)?;
        let need = need.max(1);
        let covers = |gross: u128| -> Result<Option<FeeBreakdown>, MarketError> {
            let fee = fees.fee(Units::new(gross), discount_cap)?;
            Ok((gross - fee.total.get() >= need).then_some(fee))
        };
        // gross - fee >= gross * (1 - rate) - 1, so this bound always covers.
        let rate = fees.max_rate_bps();
        let mut hi = mul_div_ceil_u128(
            need.checked_add(1).ok_or(MarketError::Overflow)?,
            BPS,
            BPS - rate,
        )
        .ok_or(MarketError::Overflow)?;
        if covers(hi)?.is_none() {
            return Err(MarketError::Overflow);
        }
        // in - fee(in) never falls as `in` grows (the fee grows by at most
        // one unit per unit), so the smallest covering input is found by
        // bisection.
        let mut lo = need;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if covers(mid)?.is_some() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let fee = covers(lo)?.ok_or(MarketError::Overflow)?;
        let amount_in = Units::new(lo);
        let net_in = amount_in.checked_sub(fee.total)?;
        self.finish_quote(side_in, amount_in, fee, net_in, amount_out)
    }

    fn finish_quote(
        &self,
        side_in: Side,
        amount_in: Units,
        fee: FeeBreakdown,
        net_in: Units,
        amount_out: Units,
    ) -> Result<HopQuote, MarketError> {
        let i = side_in.index();
        let o = side_in.other().index();
        let mut after = self.reserves;
        after[i] = after[i].checked_add(net_in)?;
        after[o] = after[o].checked_sub(amount_out)?;
        if after[o].is_zero() {
            return Err(MarketError::InsufficientLiquidity);
        }
        // Impact = 1 - (y' / x') / (y / x) = (y x' - y' x) / (y x').
        let y_x2 = U256::from(self.reserves[o].get()).full_mul(U256::from(after[i].get()));
        let y2_x = U256::from(after[o].get()).full_mul(U256::from(self.reserves[i].get()));
        let impact = ceil_div_u512(y_x2.saturating_sub(y2_x), y_x2, BPS)?;
        if impact > PRICE_IMPACT_MAX_BPS {
            return Err(MarketError::PriceImpactTooHigh {
                impact_bps: impact,
                limit_bps: PRICE_IMPACT_MAX_BPS,
            });
        }
        if self.kind == PoolKind::External {
            match self.guard {
                None => return Err(MarketError::NoReference(self.pair)),
                Some(Guard::Off) => {}
                Some(Guard::Band {
                    reference,
                    band_bps,
                }) => {
                    let before =
                        ratio_deviation_bps(self.reserves[1], self.reserves[0], reference)?;
                    let end = ratio_deviation_bps(after[1], after[0], reference)?;
                    // A trade back toward the reference is always allowed,
                    // so a pool outside the band can be brought back.
                    if end > band_bps && end > before {
                        return Err(MarketError::OutsideGuardBand { band_bps });
                    }
                }
            }
        }
        Ok(HopQuote {
            pair: self.pair,
            input: self.pair.asset(side_in),
            output: self.pair.asset(side_in.other()),
            amount_in,
            fee,
            net_in,
            amount_out,
            price_impact_bps: impact,
            reserves_before: self.reserves,
        })
    }

    /// Applies a quote made on this pool's current state: the net input
    /// joins the reserves and the depositors' fee goes to the fee pot. The
    /// dev and LP parts are the caller's to credit.
    pub(crate) fn apply(&mut self, q: &HopQuote) -> Result<(), MarketError> {
        if q.pair != self.pair || q.reserves_before != self.reserves {
            return Err(MarketError::StaleQuote);
        }
        let i = self.side(q.input)?.index();
        let o = 1 - i;
        let new_in = self.reserves[i].checked_add(q.net_in)?;
        let new_out = self.reserves[o].checked_sub(q.amount_out)?;
        self.reserves[i] = new_in;
        self.reserves[o] = new_out;
        self.distribute(i, q.fee.depositors, true)
    }
}

/// `floor(weight * delta / ACC_SCALE)` as `u128`.
fn scaled_share(weight: u128, delta: U256) -> Result<u128, MarketError> {
    let q = U256::from(weight).full_mul(delta) / U512::from(acc_scale());
    u128::try_from(q).map_err(|_| MarketError::Overflow)
}
