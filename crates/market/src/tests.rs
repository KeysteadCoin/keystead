//! Engine tests across modules: pools opening, swaps, fees, warm-up,
//! loyalty, caps, outside prices, routing and orders, plus the property
//! tests the design doc asks for.

use proptest::prelude::*;

use crate::asset::{Asset, Pair, Side, Units};
use crate::caps::{CapOutcome, TOTAL_CAP_MICRO_USD};
use crate::error::MarketError;
use crate::fee::FeeSchedule;
use crate::market::{
    Account, LiquidityAdded, LotId, Market, MarketConfig, Now, SwapKind, UserId,
    TESTNET_KSTD_OPEN_HEIGHT, USD_PRICE_MAX_AGE_SECS,
};
use crate::orders::{OrderEvent, OrderKind, OrderRequest, DAY_SECS, MAX_OPEN_ORDERS};
use crate::pool::{
    Guard, LoyaltyTier, OpenDecision, Pool, PoolKind, WindowRules, KSTD_WINDOW_RETRY_BLOCKS,
    PRE_OPEN_FREEZE_BLOCKS, WARMUP_SECS, WINDOW_WITHDRAW_LEAD_BLOCKS,
};

/// Pool-level tests open from one depositor per side, uncapped.
const ANY_WINDOW: WindowRules = WindowRules {
    min_depositors: 1,
    max_depositor_pct: 100,
    count_floor: [Units::ZERO; 2],
};
use crate::price::{Price, UsdPrice, UsdPrices, MICRO_USD, PRICE_SCALE};
use crate::reference::{GUARD_BAND_THIN_BPS, REFERENCE_TOLERANCE_BPS};

const U1: Account = Account::User(UserId(1));
const U2: Account = Account::User(UserId(2));
const U3: Account = Account::User(UserId(3));
const U4: Account = Account::User(UserId(4));
const OPEN: u64 = TESTNET_KSTD_OPEN_HEIGHT;
/// 1,000,000 KSTD and 10 BTC: the KSTD/BTC pool used throughout.
const X_KSTD: u128 = 1_000_000 * 100_000_000;
const Y_BTC: u128 = 10 * 100_000_000;

fn at(height: u64, time: u64) -> Now {
    Now { height, time }
}

fn u(n: u128) -> Units {
    Units::new(n)
}

fn pair(x: Asset, y: Asset) -> Pair {
    Pair::new(x, y).unwrap()
}

fn kb() -> Pair {
    pair(Asset::Kstd, Asset::Btc)
}

/// Most tests open a window from one depositor per side, so the depositor
/// count and the per-depositor cap (ADR 0089) are relaxed here; the tests
/// of those rules use [`MarketConfig::new`]'s values.
fn config(caps: bool) -> MarketConfig {
    let mut c = MarketConfig::new(OPEN);
    c.caps.enforced = caps;
    c.kstd_window_min_depositors = 1;
    c.kstd_window_max_depositor_pct = 100;
    c.kstd_window_count_min_kstd = Units::ZERO;
    c.kstd_window_count_min_other_micro_usd = 0;
    c
}

/// `config(false)` with the owner's opening-window rules back on.
fn config_window_rules() -> MarketConfig {
    let mut c = config(false);
    let d = MarketConfig::new(OPEN);
    c.kstd_window_min_depositors = d.kstd_window_min_depositors;
    c.kstd_window_max_depositor_pct = d.kstd_window_max_depositor_pct;
    c.kstd_window_count_min_kstd = d.kstd_window_count_min_kstd;
    c.kstd_window_count_min_other_micro_usd = d.kstd_window_count_min_other_micro_usd;
    c
}

/// Depositor `n` of a crowd (ids from 100, clear of U1..U4).
fn crowd(n: u64) -> Account {
    Account::User(UserId(100 + n))
}

/// A market with the caller's USD prices already recorded (the KSTD
/// window minimums need the other side's price).
fn market(c: MarketConfig) -> Market {
    let mut m = Market::new(c);
    m.set_usd_prices(usd_prices(), at(0, 0)).unwrap();
    m
}

/// Supplies fresh USD prices at `now` (the caller does this every block).
fn refresh(m: &mut Market, now: Now) {
    m.set_usd_prices(usd_prices(), now).unwrap();
}

fn fund(m: &mut Market, acct: Account, asset: Asset, amount: u128, now: Now) {
    let out = m
        .credit_deposit(acct, asset, u(amount), &UsdPrices::new(), now)
        .unwrap();
    assert_eq!(out.refund, Units::ZERO);
}

fn lot_of(m: &Market, p: Pair, owner: Account) -> LotId {
    *m.pool(p)
        .unwrap()
        .lots()
        .find(|(_, l)| l.owner == owner)
        .unwrap()
        .0
}

fn assert_conserved(m: &Market) {
    for asset in Asset::ALL {
        assert_eq!(m.held(asset).unwrap(), m.net_inflow(asset), "{asset}");
    }
}

/// KSTD/BTC opened from a window (U1 all KSTD, U2 all BTC, at time 10),
/// both positions warmed up. Returns the market and the time now.
fn opened_market() -> (Market, Now) {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let now = at(OPEN + 1, 10 + WARMUP_SECS);
    refresh(&mut m, now);
    (m, now)
}

// ---- opening a KSTD pool ---------------------------------------------------

#[test]
fn kstd_pool_trades_only_from_its_open_height_at_the_ratio_of_totals() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    fund(&mut m, U3, Asset::Btc, 100_000_000, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    assert_eq!(m.pool(kb()).unwrap().window_totals(), [u(X_KSTD), u(Y_BTC)]);
    let before = at(OPEN - PRE_OPEN_FREEZE_BLOCKS - 1, 20);
    assert_eq!(
        m.swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(1_000)),
            Units::ZERO,
            before
        ),
        Err(MarketError::NotTrading(kb()))
    );
    m.tick(at(OPEN, 30)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(pool.reserve(Side::A), u(X_KSTD));
    assert_eq!(pool.reserve(Side::B), u(Y_BTC));
    // Price = ratio of totals: 1e-5 satoshi per KSTD unit (B per A).
    assert_eq!(
        pool.price(),
        Some(Price::from_scaled(PRICE_SCALE / 100_000))
    );
    // Equal value on both sides: equal shares.
    let s1 = pool.lot(lot_of(&m, kb(), U1)).unwrap().shares;
    let s2 = pool.lot(lot_of(&m, kb(), U2)).unwrap().shares;
    assert_eq!(s1, s2);
    assert!(s1 + s2 <= pool.total_shares());
    assert_conserved(&m);
}

#[test]
fn opening_window_freezes_in_the_last_24_hours() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    let freeze = OPEN - PRE_OPEN_FREEZE_BLOCKS;
    m.add_liquidity(
        U1,
        kb(),
        [u(X_KSTD / 2), Units::ZERO],
        None,
        at(freeze - 1, 20),
    )
    .unwrap();
    assert_eq!(
        m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, at(freeze, 30)),
        Err(MarketError::Frozen(kb()))
    );
    assert_eq!(
        m.withdraw_window(U1, kb(), at(OPEN - 1, 40)),
        Err(MarketError::Frozen(kb()))
    );
    // One side empty at the open height: it doesn't open, and a fresh
    // window with its own deposit period and freeze begins.
    m.tick(at(OPEN, 50)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_collecting());
    assert_eq!(pool.failed_openings(), 1);
    let next_open = OPEN + KSTD_WINDOW_RETRY_BLOCKS;
    assert_eq!(
        pool.kind(),
        PoolKind::Kstd {
            open_height: next_open
        }
    );
    // Its depositor can take everything back.
    assert_eq!(
        m.withdraw_window(U1, kb(), at(OPEN + 1, 60)),
        Ok([u(X_KSTD / 2), Units::ZERO])
    );
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, at(OPEN + 2, 70))
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, at(OPEN + 2, 70))
        .unwrap();
    m.tick(at(next_open - 1, 80)).unwrap();
    assert!(m.pool(kb()).unwrap().is_collecting());
    m.tick(at(next_open, 90)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(pool.opened_with(), Some([u(X_KSTD), u(Y_BTC)]));
    // After opening, withdrawals work again (from the new positions).
    let lot = lot_of(&m, kb(), U1);
    let shares = m.pool(kb()).unwrap().lot(lot).unwrap().shares;
    m.remove_liquidity(U1, lot, shares, at(next_open + 1, 100))
        .unwrap();
    assert_conserved(&m);
}

/// Review C1: a one-sided window could be taken after the open height by a
/// one-unit deposit on the empty side, which then owned half the pool.
#[test]
fn a_late_deposit_on_an_empty_side_cannot_take_the_window() {
    for mins in [true, false] {
        let mut c = config(false);
        if !mins {
            c.kstd_window_min_kstd = Units::ZERO;
            c.kstd_window_min_other_micro_usd = 0;
        }
        let mut m = market(c);
        m.create_pool(kb()).unwrap();
        let t = at(1, 10);
        fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
        fund(&mut m, U2, Asset::Btc, 1, t);
        m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
            .unwrap();
        // The attacker waits for the open height, then adds one satoshi.
        let late = at(OPEN + 1, 20);
        m.add_liquidity(U2, kb(), [Units::ZERO, u(1)], None, late)
            .unwrap();
        m.tick(at(OPEN + 2, 30)).unwrap();
        let pool = m.pool(kb()).unwrap();
        assert!(!pool.is_trading(), "mins {mins}");
        assert_eq!(pool.lots().count(), 0);
        // Both can take back exactly what they put in.
        assert_eq!(
            m.withdraw_window(U2, kb(), at(OPEN + 3, 40)),
            Ok([Units::ZERO, u(1)])
        );
        assert_eq!(
            m.withdraw_window(U1, kb(), at(OPEN + 3, 40)),
            Ok([u(X_KSTD), Units::ZERO])
        );
        assert_eq!(m.balance(U1, Asset::Kstd), u(X_KSTD));
        assert_conserved(&m);
    }
}

#[test]
fn a_side_below_its_minimum_keeps_the_window_shut() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    // $4,800 of BTC at $60,000: under the $5,000 minimum.
    fund(&mut m, U2, Asset::Btc, 8_000_000, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(8_000_000)], None, t)
        .unwrap();
    m.tick(at(OPEN, 20)).unwrap();
    assert!(m.pool(kb()).unwrap().is_collecting());
    assert_eq!(m.pool(kb()).unwrap().failed_openings(), 1);
    // The KSTD side's minimum: 999 KSTD against enough BTC fails too.
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    fund(&mut m, U1, Asset::Kstd, 999 * 100_000_000, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(999 * 100_000_000), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    m.tick(at(OPEN, 20)).unwrap();
    assert!(m.pool(kb()).unwrap().is_collecting());
}

/// Review M-A: a missing price at the open height used to leave the window
/// waiting past its open height with withdrawals open and deposits shut, so
/// one depositor could reshape the opening during a feed outage. Now it
/// fails like any other unmet minimum: a fresh window with its own deposit
/// period, withdrawal lead and freeze.
#[test]
fn a_missing_price_at_the_open_height_reschedules_the_window() {
    let t = at(1, 10);
    let mut m = Market::new(config(false));
    m.create_pool(kb()).unwrap();
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    m.tick(at(OPEN, 20)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_collecting());
    assert_eq!(pool.failed_openings(), 1);
    let next_open = OPEN + KSTD_WINDOW_RETRY_BLOCKS;
    assert_eq!(
        pool.kind(),
        PoolKind::Kstd {
            open_height: next_open
        }
    );
    // Deposits and withdrawals are both open again, so any withdrawal can
    // be answered; a price arriving now does not open the old window.
    refresh(&mut m, at(OPEN + 1, 30));
    assert!(m.pool(kb()).unwrap().is_collecting());
    fund(&mut m, U3, Asset::Btc, 1_000, at(OPEN + 1, 30));
    m.add_liquidity(U3, kb(), [Units::ZERO, u(1_000)], None, at(OPEN + 1, 30))
        .unwrap();
    assert_eq!(
        m.withdraw_window(U3, kb(), at(OPEN + 2, 40)),
        Ok([Units::ZERO, u(1_000)])
    );
    // With a fresh price at the new open height it opens.
    refresh(&mut m, at(next_open, 50));
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(pool.opened_with(), Some([u(X_KSTD), u(Y_BTC)]));
    assert_conserved(&m);
}

/// Review M-C: the stored prices carry the time they were supplied; at the
/// open height a price more than an hour old counts as missing.
#[test]
fn a_stale_price_at_the_open_height_reschedules_the_window() {
    for (age, opens) in [
        (USD_PRICE_MAX_AGE_SECS, true),
        (USD_PRICE_MAX_AGE_SECS + 1, false),
    ] {
        let t = at(1, 10);
        let mut m = Market::new(config(false));
        m.create_pool(kb()).unwrap();
        fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
        fund(&mut m, U2, Asset::Btc, Y_BTC, t);
        m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
            .unwrap();
        m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
            .unwrap();
        refresh(&mut m, at(OPEN - 1, 1_000));
        m.tick(at(OPEN, 1_000 + age)).unwrap();
        let pool = m.pool(kb()).unwrap();
        assert_eq!(pool.is_trading(), opens, "age {age}");
        assert_eq!(pool.failed_openings(), u32::from(!opens));
        assert_eq!(m.usd_prices().1, Some(1_000));
        assert_conserved(&m);
    }
}

/// Review M-B (b): window withdrawals close a lead before deposits do, so a
/// last-moment withdrawal that skews the opening ratio can be answered.
#[test]
fn window_withdrawals_close_before_deposits() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    fund(&mut m, U3, Asset::Btc, Y_BTC, t);
    fund(&mut m, U4, Asset::Btc, 2 * Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    m.add_liquidity(U3, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let deposits_close = OPEN - PRE_OPEN_FREEZE_BLOCKS;
    let withdrawals_close = deposits_close - WINDOW_WITHDRAW_LEAD_BLOCKS;
    // U3 pulls half the BTC side at the last block withdrawals allow,
    // moving the opening price by half.
    assert_eq!(
        m.withdraw_window(U3, kb(), at(withdrawals_close - 1, 20)),
        Ok([Units::ZERO, u(Y_BTC)])
    );
    assert_eq!(
        m.withdraw_window(U2, kb(), at(withdrawals_close, 30)),
        Err(MarketError::Frozen(kb()))
    );
    // Others can still answer for the whole lead: deposits close only at
    // the freeze.
    m.add_liquidity(
        U4,
        kb(),
        [Units::ZERO, u(Y_BTC)],
        None,
        at(deposits_close - 1, 40),
    )
    .unwrap();
    assert_eq!(
        m.add_liquidity(U4, kb(), [Units::ZERO, u(1)], None, at(deposits_close, 50)),
        Err(MarketError::Frozen(kb()))
    );
    assert_eq!(
        m.withdraw_window(U4, kb(), at(deposits_close, 50)),
        Err(MarketError::Frozen(kb()))
    );
    refresh(&mut m, at(OPEN, 60));
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(pool.opened_with(), Some([u(X_KSTD), u(2 * Y_BTC)]));
    assert_conserved(&m);
}

/// Review M-B (a): a withdrawal at the last allowed block that drops a side
/// below its minimum is answered by a deposit during the lead, and the
/// window opens on time.
#[test]
fn a_last_moment_withdrawal_below_the_minimum_can_be_answered() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, 10_000_000, t);
    fund(&mut m, U3, Asset::Btc, 10_000_000, t);
    fund(&mut m, U4, Asset::Btc, 10_000_000, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    // $3,000 each at $60,000 per BTC: $6,000 together, over the minimum.
    m.add_liquidity(U2, kb(), [Units::ZERO, u(5_000_000)], None, t)
        .unwrap();
    m.add_liquidity(U3, kb(), [Units::ZERO, u(5_000_000)], None, t)
        .unwrap();
    let withdrawals_close = OPEN - PRE_OPEN_FREEZE_BLOCKS - WINDOW_WITHDRAW_LEAD_BLOCKS;
    // U3 leaves at the last moment: $3,000 left, under the minimum.
    m.withdraw_window(U3, kb(), at(withdrawals_close - 1, 20))
        .unwrap();
    // U4 sees it and tops the side up while deposits are still open.
    m.add_liquidity(
        U4,
        kb(),
        [Units::ZERO, u(10_000_000)],
        None,
        at(withdrawals_close + 1, 30),
    )
    .unwrap();
    refresh(&mut m, at(OPEN, 40));
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(pool.failed_openings(), 0);
    assert_eq!(pool.opened_with(), Some([u(X_KSTD), u(15_000_000)]));
    assert_conserved(&m);
}

/// Review L1: refunds of share-less deposits could leave a side empty with
/// shares outstanding, and later deposits divided by zero.
#[test]
fn an_opening_that_would_leave_a_side_empty_does_not_happen() {
    let mut c = config(false);
    c.kstd_window_min_kstd = Units::ZERO;
    c.kstd_window_min_other_micro_usd = 0;
    let mut m = market(c);
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, 4, t);
    fund(&mut m, U2, Asset::Btc, 1, t);
    fund(&mut m, U3, Asset::Btc, 1, t);
    m.add_liquidity(U1, kb(), [u(4), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(1)], None, t)
        .unwrap();
    m.add_liquidity(U3, kb(), [Units::ZERO, u(1)], None, t)
        .unwrap();
    m.tick(at(OPEN, 20)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(!pool.is_trading());
    assert_eq!(pool.total_shares(), 0);
    assert_eq!(pool.window_totals(), [u(4), u(2)]);
    for (who, amounts) in [(U1, [u(4), Units::ZERO]), (U2, [Units::ZERO, u(1)])] {
        assert_eq!(m.withdraw_window(who, kb(), at(OPEN + 1, 30)), Ok(amounts));
    }
    assert_conserved(&m);
}

#[test]
fn window_deposits_too_small_for_a_share_are_returned() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    fund(&mut m, U3, Asset::Kstd, 1, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    m.add_liquidity(U3, kb(), [u(1), Units::ZERO], None, t)
        .unwrap();
    m.tick(at(OPEN, 20)).unwrap();
    assert_eq!(m.balance(U3, Asset::Kstd), u(1));
    assert_eq!(m.pool(kb()).unwrap().reserve(Side::A), u(X_KSTD));
    assert_conserved(&m);
}

/// A window with `kstd` and `btc` deposits from distinct depositors (KSTD
/// from crowd 0.., BTC from crowd 50..), all at height 1.
fn crowd_window(kstd: &[u128], btc: &[u128]) -> Market {
    crowd_window_with(config_window_rules(), kstd, btc)
}

fn crowd_window_with(c: MarketConfig, kstd: &[u128], btc: &[u128]) -> Market {
    let mut m = market(c);
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    for (i, a) in kstd.iter().enumerate() {
        let who = crowd(i as u64);
        fund(&mut m, who, Asset::Kstd, *a, t);
        m.add_liquidity(who, kb(), [u(*a), Units::ZERO], None, t)
            .unwrap();
    }
    for (i, b) in btc.iter().enumerate() {
        let who = crowd(50 + i as u64);
        fund(&mut m, who, Asset::Btc, *b, t);
        m.add_liquidity(who, kb(), [Units::ZERO, u(*b)], None, t)
            .unwrap();
    }
    m
}

const KSTD_EACH: u128 = 200 * 100_000_000;
const BTC_EACH: u128 = 1_000_000; // $600 at $60,000

/// ADR 0089: ten depositors on each side open the pool; nine on one side
/// don't, and every deposit stays withdrawable in full.
#[test]
fn a_window_needs_ten_depositors_on_each_side() {
    let mut m = crowd_window(&[KSTD_EACH; 10], &[BTC_EACH; 10]);
    m.tick(at(OPEN, 20)).unwrap();
    assert!(m.pool(kb()).unwrap().is_trading());
    assert_conserved(&m);

    let mut m = crowd_window(&[KSTD_EACH; 10], &[BTC_EACH * 10 / 9; 9]);
    m.tick(at(OPEN, 20)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_collecting());
    assert_eq!(pool.failed_openings(), 1);
    assert_eq!(
        m.withdraw_window(crowd(50), kb(), at(OPEN + 1, 30)),
        Ok([Units::ZERO, u(BTC_EACH * 10 / 9)])
    );
    assert_conserved(&m);

    let mut m = crowd_window(&[KSTD_EACH * 10 / 9; 9], &[BTC_EACH; 10]);
    m.tick(at(OPEN, 20)).unwrap();
    assert!(m.pool(kb()).unwrap().is_collecting());
}

/// ADR 0089: a whale on one side counts for at most 25% of it in the
/// opening price, and gets the rest back when the pool opens.
#[test]
fn one_depositor_counts_for_at_most_a_quarter_of_a_side() {
    let whale = 100 * BTC_EACH;
    let mut btc = vec![BTC_EACH; 9];
    btc.push(whale);
    let mut m = crowd_window(&[KSTD_EACH; 10], &btc);
    m.tick(at(OPEN, 20)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_trading());
    // Nine at 1,000,000 sat: c <= (9,000,000 + c) / 4, so c = 3,000,000.
    let cap = 3 * BTC_EACH;
    let priced_btc = 9 * BTC_EACH + cap;
    assert_eq!(pool.opened_with(), Some([u(10 * KSTD_EACH), u(priced_btc)]));
    assert_eq!(pool.reserve(Side::B), u(priced_btc));
    assert_eq!(m.balance(crowd(59), Asset::Btc), u(whale - cap));
    assert!(cap * 100 <= priced_btc * 25);
    assert_conserved(&m);
}

/// The cap is the largest that keeps everyone within 25% of the capped
/// side, and fewer than four depositors on a side can't price it at all.
#[test]
fn window_caps_are_the_largest_that_fit() {
    let mut p = Pool::new(kb(), OPEN);
    let t = at(1, 10);
    for (i, b) in [1u128, 1, 1, 1, 1, 1, 1, 1, 1, 100].iter().enumerate() {
        p.add_to_window(crowd(i as u64), [Units::ZERO, u(*b)], t)
            .unwrap();
    }
    // 9 + c >= 4c: c = 3.
    assert_eq!(p.window_caps(25).unwrap(), [Units::ZERO, u(3)]);
    assert_eq!(p.window_caps(100).unwrap(), [Units::ZERO, u(100)]);
    let mut p = Pool::new(kb(), OPEN);
    for i in 0..3 {
        p.add_to_window(crowd(i), [u(5), Units::ZERO], t).unwrap();
    }
    assert_eq!(p.window_caps(25).unwrap(), [Units::ZERO; 2]);
    p.add_to_window(crowd(3), [u(5), Units::ZERO], t).unwrap();
    assert_eq!(p.window_caps(25).unwrap(), [u(5), Units::ZERO]);
}

/// Review of ADR 0089 (L-4): the minimums apply to the capped side. Nine
/// depositors with $400 of BTC each and one with $10,000: $13,600 before
/// the cap, but the cap is $1,200 (3,600 + c >= 4c), so $4,800 is priced,
/// under the $5,000 minimum.
#[test]
fn a_whale_cannot_carry_a_side_over_its_minimum() {
    let small = 666_666; // $399.99 at $60,000
    let mut btc = vec![small; 9];
    btc.push(16_666_666); // $9,999.99
    let mut m = crowd_window(&[KSTD_EACH; 10], &btc);
    m.tick(at(OPEN, 20)).unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(pool.is_collecting());
    assert_eq!(pool.failed_openings(), 1);
}

/// Review of ADR 0089 (L-4): a depositor whose deposit is too small for a
/// share doesn't count toward the ten.
#[test]
fn a_depositor_too_small_for_a_share_does_not_count() {
    let mut kstd = vec![KSTD_EACH; 9];
    kstd.push(1);
    // With the count floor off, only the no-share rule excludes the 1 unit.
    let mut c = config_window_rules();
    c.kstd_window_count_min_kstd = Units::ZERO;
    let mut m = crowd_window_with(c, &kstd, &[BTC_EACH; 10]);
    let preview = m.opening_preview(kb(), at(1, 10)).unwrap().unwrap();
    assert_eq!(preview.depositors, [9, 10]);
    m.tick(at(OPEN, 20)).unwrap();
    assert!(m.pool(kb()).unwrap().is_collecting());
    assert_conserved(&m);
}

/// ADR 0089: a depositor counts toward the ten only with at
/// least 10 KSTD on the KSTD side, or $50 on the other at the fresh price
/// ($50 at $60,000 is 83,334 sat, rounded up).
#[test]
fn a_depositor_counts_only_above_the_fixed_floor() {
    let opens = |kstd_last: u128, btc_last: u128| {
        let mut kstd = vec![KSTD_EACH; 9];
        kstd.push(kstd_last);
        let mut btc = vec![BTC_EACH; 9];
        btc.push(btc_last);
        let mut m = crowd_window(&kstd, &btc);
        m.tick(at(OPEN, 20)).unwrap();
        assert_conserved(&m);
        m.pool(kb()).unwrap().is_trading()
    };
    let ten_kstd = 10 * 100_000_000;
    assert!(opens(ten_kstd, 83_334));
    assert!(!opens(ten_kstd, 83_333));
    assert!(!opens(ten_kstd - 1, 83_334));
    // At $50,000 the floor is exactly 100,000 sat: ceil, not floor + 1.
    let opens_at_50k = |btc_last: u128| {
        let mut btc = vec![2 * BTC_EACH; 9]; // $1,000 each at $50,000
        btc.push(btc_last);
        let mut m = crowd_window(&[KSTD_EACH; 10], &btc);
        let prices = usd_prices().with(Asset::Btc, UsdPrice(50_000 * MICRO_USD));
        m.set_usd_prices(prices, at(OPEN, 20)).unwrap();
        m.pool(kb()).unwrap().is_trading()
    };
    assert!(opens_at_50k(100_000));
    assert!(!opens_at_50k(99_999));
    // The preview needs the price for the $50 floor.
    let m = crowd_window(&[KSTD_EACH; 10], &[BTC_EACH; 10]);
    let stale = at(2, USD_PRICE_MAX_AGE_SECS + 1);
    assert!(matches!(
        m.opening_preview(kb(), stale),
        Err(MarketError::MissingUsdPrice(_))
    ));
    assert_eq!(
        m.opening_preview(kb(), at(2, 10))
            .unwrap()
            .unwrap()
            .depositors,
        [10, 10]
    );
}

proptest! {
    /// For any window: once capped, nobody holds more than the percentage
    /// of the capped side, and the cap could not be one unit higher unless
    /// nobody was capped.
    #[test]
    fn window_caps_hold_and_are_maximal(
        amounts in prop::collection::vec(1u128..1_000_000_000_000, 1..30),
        pct in 1u128..100,
    ) {
        let mut p = Pool::new(kb(), OPEN);
        let t = at(1, 10);
        for (i, a) in amounts.iter().enumerate() {
            p.add_to_window(crowd(i as u64), [u(*a), Units::ZERO], t).unwrap();
        }
        let cap = p.window_caps(pct).unwrap()[0].get();
        let sum_at = |c: u128| amounts.iter().map(|a| (*a).min(c)).sum::<u128>();
        prop_assert!(cap * 100 <= sum_at(cap) * pct);
        let top = *amounts.iter().max().unwrap();
        if cap < top {
            prop_assert!((cap + 1) * 100 > sum_at(cap + 1) * pct);
        }
        let totals = p.window_capped_totals([u(cap), Units::ZERO]).unwrap();
        prop_assert_eq!(totals[0].get(), sum_at(cap));
    }
}

// ---- swaps and fees ---------------------------------------------------------

#[test]
fn exact_input_swap_pays_the_fee_split_and_keeps_k() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    let pool = m.pool(kb()).unwrap().clone();
    let k0 = pool.reserve(Side::A).get() * pool.reserve(Side::B).get();
    let q = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(100_000_000)),
            Units::ZERO,
            now,
        )
        .unwrap();
    assert_eq!(q.route, vec![Asset::Btc, Asset::Kstd]);
    let fee = q.hops[0].fee;
    assert_eq!(fee.total, u(400_000));
    assert_eq!(fee.depositors, u(300_000));
    assert_eq!(fee.dev, u(50_000));
    assert_eq!(fee.lp, u(50_000));
    assert_eq!(m.balance(Account::DevFund, Asset::Btc), u(50_000));
    assert_eq!(m.balance(Account::LpFund, Asset::Btc), u(50_000));
    assert_eq!(m.pool(kb()).unwrap().fee_pot(Side::B), u(300_000));
    let net = 100_000_000 - 400_000;
    let expected_out = X_KSTD * net / (Y_BTC + net);
    assert_eq!(q.amount_out, u(expected_out));
    assert_eq!(m.balance(U3, Asset::Kstd), u(expected_out));
    assert!(q.impact_warning, "a 10% trade moves the price over 5%");
    let pool = m.pool(kb()).unwrap();
    assert!(pool.reserve(Side::A).get() * pool.reserve(Side::B).get() >= k0);
    assert_conserved(&m);
}

#[test]
fn exact_output_swap_pays_exactly_out_for_the_least_input() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    let want = u(1_000 * 100_000_000);
    let q = m
        .quote(U3, Asset::Btc, Asset::Kstd, SwapKind::ExactOut(want))
        .unwrap();
    assert_eq!(q.amount_out, want);
    // One unit less input can't pay for it.
    let less = q.amount_in.get() - 1;
    let fee = FeeSchedule::default().fee(u(less), Units::ZERO).unwrap();
    let net = less - fee.total.get();
    assert!(X_KSTD * net / (Y_BTC + net) < want.get());
    let done = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactOut(want),
            q.amount_in,
            now,
        )
        .unwrap();
    assert_eq!(done.amount_in, q.amount_in);
    assert_eq!(m.balance(U3, Asset::Kstd), want);
    assert_conserved(&m);
}

#[test]
fn slippage_and_impact_limits_refuse_without_changing_anything() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 1_000_000_000, now);
    let before = m.clone();
    let q = m
        .quote(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(10_000_000)),
        )
        .unwrap();
    let limit = u(q.amount_out.get() + 1);
    assert_eq!(
        m.swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(10_000_000)),
            limit,
            now
        ),
        Err(MarketError::SlippageExceeded {
            actual: q.amount_out,
            limit
        })
    );
    // 2 BTC into 10 moves the price about 30%: above the 20% hard limit.
    assert!(matches!(
        m.swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(200_000_000)),
            Units::ZERO,
            now
        ),
        Err(MarketError::PriceImpactTooHigh { .. })
    ));
    assert_eq!(m, before);
}

#[test]
fn time_may_not_go_backwards() {
    let (mut m, now) = opened_market();
    assert_eq!(
        m.tick(at(now.height, now.time - 1)),
        Err(MarketError::TimeWentBackwards)
    );
    assert_eq!(
        m.tick(at(now.height - 1, now.time)),
        Err(MarketError::TimeWentBackwards)
    );
}

// ---- warm-up, loyalty and discount -----------------------------------------

#[test]
fn a_deposit_made_just_before_a_large_swap_earns_none_of_its_fee() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Kstd, X_KSTD, now);
    fund(&mut m, U3, Asset::Btc, Y_BTC, now);
    let added = m
        .add_liquidity(U3, kb(), [u(X_KSTD), u(Y_BTC)], None, now)
        .unwrap();
    let LiquidityAdded::Lot { id: jit, .. } = added else {
        panic!("expected a lot")
    };
    fund(&mut m, U4, Asset::Btc, 100_000_000, now);
    let q = m
        .swap(
            U4,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(100_000_000)),
            Units::ZERO,
            now,
        )
        .unwrap();
    let pool = m.pool(kb()).unwrap();
    assert_eq!(pool.pending_fees(jit).unwrap(), [Units::ZERO; 2]);
    let f1 = pool.pending_fees(lot_of(&m, kb(), U1)).unwrap()[1];
    let f2 = pool.pending_fees(lot_of(&m, kb(), U2)).unwrap()[1];
    assert_eq!(f1, f2);
    assert!(f1.get() + f2.get() <= q.hops[0].fee.depositors.get());
    assert!(f1.get() + f2.get() + 2 >= q.hops[0].fee.depositors.get());
    // Withdrawing at once returns at most what went in, and no fee.
    let shares = pool.lot(jit).unwrap().shares;
    let removed = m.remove_liquidity(U3, jit, shares, now).unwrap();
    assert_eq!(removed.fees, [Units::ZERO; 2]);
    assert_conserved(&m);
}

#[test]
fn fees_with_nobody_warmed_up_wait_for_the_first_who_is() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let open = at(OPEN, 20);
    m.tick(open).unwrap();
    fund(&mut m, U3, Asset::Btc, 10_000_000, open);
    let q = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(10_000_000)),
            Units::ZERO,
            open,
        )
        .unwrap();
    let pool = m.pool(kb()).unwrap();
    let l1 = lot_of(&m, kb(), U1);
    assert_eq!(pool.pending_fees(l1).unwrap(), [Units::ZERO; 2]);
    // After the warm-up, the next fee carries the held one with it.
    let later = at(OPEN + 10, 10 + WARMUP_SECS);
    fund(&mut m, U3, Asset::Btc, 1_000_000, later);
    let q2 = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(1_000_000)),
            Units::ZERO,
            later,
        )
        .unwrap();
    let pool = m.pool(kb()).unwrap();
    let paid = pool.pending_fees(l1).unwrap()[1].get()
        + pool.pending_fees(lot_of(&m, kb(), U2)).unwrap()[1].get();
    let total = q.hops[0].fee.depositors.get() + q2.hops[0].fee.depositors.get();
    assert!(paid <= total && paid + 2 >= total);
}

/// The saved proptest case, as a fixed test (2026-10-28): fees held while
/// nobody was warmed up are shared out the moment someone is, not at the
/// side's next fee. Before the fix a partial early exit was paid without its
/// share and the rest of its lot was left holding a unit.
#[test]
fn held_fees_reach_the_warmed_up_at_once_and_a_partial_exit_takes_them_all() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let open = at(OPEN, 20);
    m.tick(open).unwrap();
    // A BTC fee while nobody is warmed up: held.
    fund(&mut m, U3, Asset::Btc, 10_000_000, open);
    let q = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(10_000_000)),
            Units::ZERO,
            open,
        )
        .unwrap();
    let held = q.hops[0].fee.depositors.get();
    assert!(held > 0);
    let (l1, l2) = (lot_of(&m, kb(), U1), lot_of(&m, kb(), U2));
    assert_eq!(
        m.pool(kb()).unwrap().pending_fees(l1).unwrap(),
        [Units::ZERO; 2]
    );
    // Warmed up: the held fee is theirs now, with no further swap.
    let later = at(OPEN + 10, 10 + WARMUP_SECS);
    m.tick(later).unwrap();
    let pool = m.pool(kb()).unwrap();
    let (f1, f2) = (
        pool.pending_fees(l1).unwrap()[1].get(),
        pool.pending_fees(l2).unwrap()[1].get(),
    );
    assert!(f1 > 0 && f2 > 0);
    assert!(
        f1 + f2 <= held && f1 + f2 + 2 >= held,
        "{f1} + {f2} vs {held}"
    );
    // A partial early exit under a commitment, with a boost earned on the
    // KSTD side (so a forfeit is handed on, as in the saved case), takes
    // every fee the lot had at 1x (rounded down) and leaves the rest of the
    // lot holding none.
    m.commit(U1, l1, LoyaltyTier::Days30, later).unwrap();
    fund(&mut m, U3, Asset::Kstd, 10_000_000_000, later);
    m.swap(
        U3,
        Asset::Kstd,
        Asset::Btc,
        SwapKind::ExactIn(u(10_000_000_000)),
        Units::ZERO,
        later,
    )
    .unwrap();
    let f2_kstd = m.pool(kb()).unwrap().pending_fees(l2).unwrap()[0].get();
    let shares = m.pool(kb()).unwrap().lot(l1).unwrap().shares;
    let removed = m.remove_liquidity(U1, l1, shares / 3, later).unwrap();
    assert!(removed.forfeited[0].get() > 0, "a boost was forfeited");
    assert_eq!(removed.fees[1].get(), f1);
    let pool = m.pool(kb()).unwrap();
    assert_eq!(pool.pending_fees(l1).unwrap(), [Units::ZERO; 2]);
    // U2's BTC fee is untouched; the forfeit reached U2, never U1.
    assert_eq!(pool.pending_fees(l2).unwrap()[1].get(), f2);
    assert!(pool.pending_fees(l2).unwrap()[0].get() > f2_kstd);
    assert_conserved(&m);
}

/// A lot that warms up after held fees were shared out gets none of them
/// (advance(): never paid a fee from before it matured).
#[test]
fn a_lot_warming_up_later_gets_none_of_the_fees_held_before() {
    let mut m = market(config(false));
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let open = at(OPEN, 20);
    m.tick(open).unwrap();
    // U3 joins just after the opening; its lot warms up a day after the
    // first two.
    fund(&mut m, U3, Asset::Kstd, X_KSTD, open);
    fund(&mut m, U3, Asset::Btc, Y_BTC, open);
    m.add_liquidity(U3, kb(), [u(X_KSTD / 10), u(Y_BTC)], None, open)
        .unwrap();
    fund(&mut m, U4, Asset::Btc, 10_000_000, open);
    m.swap(
        U4,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(10_000_000)),
        Units::ZERO,
        open,
    )
    .unwrap();
    let first = at(OPEN + 10, 10 + WARMUP_SECS);
    m.tick(first).unwrap();
    let second = at(OPEN + 20, 20 + WARMUP_SECS);
    m.tick(second).unwrap();
    let l3 = lot_of(&m, kb(), U3);
    let pool = m.pool(kb()).unwrap();
    assert!(pool.lot(l3).unwrap().mature);
    assert_eq!(pool.pending_fees(l3).unwrap(), [Units::ZERO; 2]);
    // The next BTC fee: U3 gets its share of that one alone (before the
    // fix, the held fee rode along with it and U3 got part of it too).
    fund(&mut m, U4, Asset::Btc, 1_000_000, second);
    let q = m
        .swap(
            U4,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(1_000_000)),
            Units::ZERO,
            second,
        )
        .unwrap();
    let pool = m.pool(kb()).unwrap();
    let share = q.hops[0].fee.depositors.get() * pool.lot(l3).unwrap().shares / pool.total_shares();
    let got = pool.pending_fees(l3).unwrap()[1].get();
    assert!(
        got <= share + 1 && got + 1 >= share,
        "{got} vs its share {share} of the new fee"
    );
    assert_conserved(&m);
}

#[test]
fn loyalty_boost_doubles_the_share_and_early_exit_gives_it_back() {
    let (mut m, now) = opened_market();
    let l1 = lot_of(&m, kb(), U1);
    let l2 = lot_of(&m, kb(), U2);
    m.commit(U1, l1, LoyaltyTier::Days180, now).unwrap();
    assert_eq!(
        m.commit(U1, l1, LoyaltyTier::Days30, now),
        Err(MarketError::AlreadyCommitted)
    );
    assert_eq!(
        m.commit(U1, l2, LoyaltyTier::Days30, now),
        Err(MarketError::NotOwner(U1))
    );
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(100_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    let pool = m.pool(kb()).unwrap();
    let f1 = pool.pending_fees(l1).unwrap()[1].get();
    let f2 = pool.pending_fees(l2).unwrap()[1].get();
    // Equal shares, 2x against 1x: two thirds against one third of
    // 300,000, less the accumulator's rounding (a unit or two, kept in the
    // pot).
    assert!((199_998..=200_000).contains(&f1), "{f1}");
    assert!((99_998..=100_000).contains(&f2), "{f2}");
    // U1 leaves early: paid at 1x, the extra goes to U2.
    let shares = pool.lot(l1).unwrap().shares;
    let removed = m.remove_liquidity(U1, l1, shares, now).unwrap();
    assert_eq!(removed.fees[1].get() + removed.forfeited[1].get(), f1);
    assert!((99_998..=100_000).contains(&removed.fees[1].get()));
    let f2_after = m.pool(kb()).unwrap().pending_fees(l2).unwrap()[1].get();
    assert!((199_996..=200_000).contains(&f2_after), "{f2_after}");
    assert_conserved(&m);
}

/// Review L2: a partial early exit must not win back part of its own
/// forfeited boost.
#[test]
fn a_partial_early_exit_gives_its_whole_boost_to_the_others() {
    let (mut m, now) = opened_market();
    let l1 = lot_of(&m, kb(), U1);
    let l2 = lot_of(&m, kb(), U2);
    m.commit(U1, l1, LoyaltyTier::Days180, now).unwrap();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(100_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    let f2 = m.pool(kb()).unwrap().pending_fees(l2).unwrap()[1].get();
    let half = m.pool(kb()).unwrap().lot(l1).unwrap().shares / 2;
    let removed = m.remove_liquidity(U1, l1, half, now).unwrap();
    let forfeit = removed.forfeited[1].get();
    assert!(forfeit >= 99_998);
    let pool = m.pool(kb()).unwrap();
    // The remaining half of U1's lot gets none of it...
    assert_eq!(pool.pending_fees(l1).unwrap(), [Units::ZERO; 2]);
    // ...and U2 gets all of it, less accumulator rounding.
    let f2_after = pool.pending_fees(l2).unwrap()[1].get();
    assert!(
        f2_after.abs_diff(f2 + forfeit) <= 2,
        "{f2_after} vs {}",
        f2 + forfeit
    );
    assert_conserved(&m);
}

/// Review L-A: with nobody else warmed up, a forfeit used to wait for the
/// next distribution, which counted the leaver's remaining shares: one
/// small swap later the leaver had it all back. It now goes to the LP fund.
#[test]
fn a_forfeit_with_no_one_else_warmed_up_goes_to_the_lp_fund() {
    let (mut m, now) = opened_market();
    let l1 = lot_of(&m, kb(), U1);
    let l2 = lot_of(&m, kb(), U2);
    m.commit(U1, l1, LoyaltyTier::Days180, now).unwrap();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(100_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    // B leaves in full; A is now the only warmed-up position.
    let s2 = m.pool(kb()).unwrap().lot(l2).unwrap().shares;
    m.remove_liquidity(U2, l2, s2, now).unwrap();
    let lp_before = m.balance(Account::LpFund, Asset::Btc);
    // A exits half early.
    let half = m.pool(kb()).unwrap().lot(l1).unwrap().shares / 2;
    let removed = m.remove_liquidity(U1, l1, half, now).unwrap();
    let forfeit = removed.forfeited[1];
    assert!(forfeit.get() >= 99_998, "{forfeit}");
    assert_eq!(removed.forfeit_to_lp, removed.forfeited);
    assert_eq!(
        m.balance(Account::LpFund, Asset::Btc),
        lp_before.checked_add(forfeit).unwrap()
    );
    // One small swap: A earns only that swap's depositors' fee, nothing of
    // the forfeit.
    fund(&mut m, U3, Asset::Btc, 1_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(1_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    let pending = m.pool(kb()).unwrap().pending_fees(l1).unwrap()[1];
    assert!(pending.get() <= 3, "{pending}");
    assert_conserved(&m);
}

/// The forfeit also skips the leaver's *other* positions in the pool.
#[test]
fn a_forfeit_never_reaches_the_leavers_other_positions() {
    let (mut m, now) = opened_market();
    let l1 = lot_of(&m, kb(), U1);
    let l2 = lot_of(&m, kb(), U2);
    // A second, uncommitted position for U1, warmed up.
    fund(&mut m, U1, Asset::Kstd, X_KSTD, now);
    fund(&mut m, U1, Asset::Btc, Y_BTC, now);
    let LiquidityAdded::Lot { id: l3, .. } = m
        .add_liquidity(U1, kb(), [u(X_KSTD / 10), u(Y_BTC / 10)], None, now)
        .unwrap()
    else {
        panic!("expected a position");
    };
    let now = at(now.height + 1, now.time + WARMUP_SECS);
    m.commit(U1, l1, LoyaltyTier::Days180, now).unwrap();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(100_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    let pool = m.pool(kb()).unwrap();
    let f2 = pool.pending_fees(l2).unwrap()[1].get();
    let f3 = pool.pending_fees(l3).unwrap();
    let s1 = pool.lot(l1).unwrap().shares;
    let removed = m.remove_liquidity(U1, l1, s1, now).unwrap();
    let forfeit = removed.forfeited[1].get();
    assert!(forfeit > 0);
    assert_eq!(removed.forfeit_to_lp, [Units::ZERO; 2]);
    let pool = m.pool(kb()).unwrap();
    assert_eq!(pool.pending_fees(l3).unwrap(), f3);
    let f2_after = pool.pending_fees(l2).unwrap()[1].get();
    assert!(f2_after.abs_diff(f2 + forfeit) <= 2, "{f2_after}");
    assert_conserved(&m);
}

#[test]
fn a_commitment_served_in_full_keeps_its_boost() {
    let (mut m, now) = opened_market();
    let l1 = lot_of(&m, kb(), U1);
    m.commit(U1, l1, LoyaltyTier::Days30, now).unwrap();
    fund(&mut m, U3, Asset::Btc, 100_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(100_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    let after = at(
        now.height + 1,
        now.time + LoyaltyTier::Days30.duration_secs(),
    );
    let shares = m.pool(kb()).unwrap().lot(l1).unwrap().shares;
    let removed = m.remove_liquidity(U1, l1, shares, after).unwrap();
    // 1.25 / 2.25 of 300,000 = 166,666.67, less rounding.
    assert!((166_664..=166_666).contains(&removed.fees[1].get()));
    assert_eq!(removed.forfeited, [Units::ZERO; 2]);
}

#[test]
fn warmed_up_depositors_pay_the_discounted_fee_on_what_their_shares_cover() {
    let (mut m, now) = opened_market();
    // U2 owns half the pool: a claim on 5 BTC of input reserve.
    fund(&mut m, U2, Asset::Btc, 100_000_000, now);
    let q = m
        .swap(
            U2,
            Asset::Btc,
            Asset::Kstd,
            SwapKind::ExactIn(u(100_000_000)),
            Units::ZERO,
            now,
        )
        .unwrap();
    let fee = q.hops[0].fee;
    assert_eq!(fee.depositors, u(200_000));
    assert_eq!(fee.dev, u(50_000));
    assert_eq!(fee.lp, u(50_000));
    assert_eq!(fee.total, u(300_000));
}

// ---- deposits, withdrawals and caps ----------------------------------------

#[test]
fn proportional_deposit_then_withdrawal_returns_no_more_than_went_in() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Kstd, 12_345_678_901, now);
    fund(&mut m, U3, Asset::Btc, 123_457, now);
    let LiquidityAdded::Lot { id, shares, used } = m
        .add_liquidity(U3, kb(), [u(12_345_678_901), u(123_457)], None, now)
        .unwrap()
    else {
        panic!("expected a lot")
    };
    let removed = m.remove_liquidity(U3, id, shares, now).unwrap();
    for (got, put) in removed.reserves.iter().zip(used) {
        assert!(*got <= put);
        assert!(put.get() - got.get() <= 1);
    }
    assert_conserved(&m);
}

#[test]
fn the_last_withdrawal_sends_the_pot_dust_to_the_lp_fund() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 33_333_333, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(33_333_333)),
        Units::ZERO,
        now,
    )
    .unwrap();
    for owner in [U1, U2] {
        let lot = lot_of(&m, kb(), owner);
        let shares = m.pool(kb()).unwrap().lot(lot).unwrap().shares;
        m.remove_liquidity(owner, lot, shares, now).unwrap();
    }
    let pool = m.pool(kb()).unwrap();
    assert_eq!(pool.total_shares(), 0);
    assert_eq!(pool.reserve(Side::A), Units::ZERO);
    assert_eq!(pool.fee_pot(Side::B), Units::ZERO);
    assert_conserved(&m);
}

#[test]
fn deposits_over_the_caps_are_returned() {
    let mut m = market(config(true));
    let prices = UsdPrices::new()
        .with(Asset::Btc, UsdPrice(60_000 * MICRO_USD))
        .with(Asset::Kstd, UsdPrice(0));
    let t = at(1, 10);
    // $500 at $60,000/BTC: 833,333 satoshi fit.
    let out = m
        .credit_deposit(U1, Asset::Btc, u(1_000_000), &prices, t)
        .unwrap();
    assert_eq!(
        out,
        CapOutcome {
            credited: u(833_333),
            refund: u(166_667)
        }
    );
    // 833,333 sat is worth $499.9998: 200 micro-dollars of room left.
    assert_eq!(m.cap_room_micro_usd(UserId(1), &prices).unwrap(), 200);
    // KSTD counts at zero before its pool opens.
    let out = m
        .credit_deposit(U1, Asset::Kstd, u(X_KSTD), &prices, t)
        .unwrap();
    assert_eq!(out.refund, Units::ZERO);
    // Fund accounts aren't capped.
    m.credit_deposit(Account::LpFund, Asset::Btc, u(Y_BTC), &prices, t)
        .unwrap();
    // The total cap binds across users: 49 more at $499.9998 each.
    for id in 10..59 {
        m.credit_deposit(
            Account::User(UserId(id)),
            Asset::Btc,
            u(833_333),
            &prices,
            t,
        )
        .unwrap();
    }
    let room = m.cap_room_micro_usd(UserId(99), &prices).unwrap();
    assert!(room < 500 * MICRO_USD);
    assert_eq!(room, TOTAL_CAP_MICRO_USD - 50 * 499_999_800);
    assert_eq!(room, 10_000);
    assert_conserved(&m);
    // Pools without KSTD take nothing while the caps apply.
    m.create_pool(pair(Asset::Btc, Asset::Usdc)).unwrap();
    assert_eq!(
        m.add_liquidity(U1, pair(Asset::Btc, Asset::Usdc), [u(1), u(1)], None, t),
        Err(MarketError::NonKstdPoolsClosedUnderCaps)
    );
}

#[test]
fn withdrawals_halt_on_a_reconciliation_mismatch() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 1_000, now);
    m.set_withdrawals_halted(true);
    assert_eq!(
        m.withdraw(U3, Asset::Btc, u(1_000), now),
        Err(MarketError::WithdrawalsHalted)
    );
    m.set_withdrawals_halted(false);
    m.withdraw(U3, Asset::Btc, u(1_000), now).unwrap();
    assert_eq!(m.balance(U3, Asset::Btc), Units::ZERO);
    assert_conserved(&m);
}

// ---- pools without KSTD -----------------------------------------------------

fn bu() -> Pair {
    pair(Asset::Btc, Asset::Usdc)
}

/// 600 USDC units per satoshi: $60,000 per BTC.
fn btc_usdc_reference() -> Price {
    Price::from_scaled(600 * PRICE_SCALE)
}

fn usd_prices() -> UsdPrices {
    UsdPrices::new()
        .with(Asset::Btc, UsdPrice(60_000 * MICRO_USD))
        .with(Asset::Usdc, UsdPrice(MICRO_USD))
        .with(Asset::Kstd, UsdPrice(0))
}

/// A BTC/USDC pool seeded with 2 BTC and 120,000 USDC, not yet trading.
fn seeded_btc_usdc() -> (Market, Now) {
    let mut m = market(config(false));
    m.create_pool(bu()).unwrap();
    let now = at(1, 10);
    fund(&mut m, U1, Asset::Btc, 200_000_000, now);
    fund(&mut m, U1, Asset::Usdc, 120_000 * 1_000_000, now);
    m.add_liquidity(
        U1,
        bu(),
        [u(200_000_000), u(120_000 * 1_000_000)],
        Some(btc_usdc_reference()),
        now,
    )
    .unwrap();
    (m, now)
}

#[test]
fn first_deposit_without_kstd_must_match_the_reference() {
    let mut m = market(config(false));
    m.create_pool(bu()).unwrap();
    let now = at(1, 10);
    fund(&mut m, U1, Asset::Btc, 200_000_000, now);
    fund(&mut m, U1, Asset::Usdc, 200_000 * 1_000_000, now);
    // 0.6% above the reference.
    let off = [u(100_000_000), u(60_360 * 1_000_000)];
    assert_eq!(
        m.add_liquidity(U1, bu(), off, Some(btc_usdc_reference()), now),
        Err(MarketError::ReferenceMismatch {
            deviation_bps: 60,
            limit_bps: REFERENCE_TOLERANCE_BPS
        })
    );
    assert_eq!(
        m.add_liquidity(U1, bu(), off, None, now),
        Err(MarketError::NoReference(bu()))
    );
    assert_eq!(
        m.add_liquidity(
            U1,
            bu(),
            [u(100_000_000), Units::ZERO],
            Some(btc_usdc_reference()),
            now
        ),
        Err(MarketError::FirstDepositNeedsBothSides(bu()))
    );
    // Exactly 0.5% off is accepted.
    let edge = [u(100_000_000), u(60_300 * 1_000_000)];
    m.add_liquidity(U1, bu(), edge, Some(btc_usdc_reference()), now)
        .unwrap();
}

#[test]
fn pool_without_kstd_opens_only_at_its_minimum_and_the_reference() {
    let (mut m, now) = seeded_btc_usdc();
    fund(&mut m, U2, Asset::Usdc, 1_000_000, now);
    assert_eq!(
        m.swap(
            U2,
            Asset::Usdc,
            Asset::Btc,
            SwapKind::ExactIn(u(1_000_000)),
            Units::ZERO,
            now
        ),
        Err(MarketError::NotTrading(bu()))
    );
    // $120k against a $100k minimum: enough, but the reference moved 1%.
    let moved = Price::from_scaled(606 * PRICE_SCALE);
    assert!(matches!(
        m.open_external_pool(bu(), moved, &usd_prices(), now),
        Err(MarketError::ReferenceMismatch { .. })
    ));
    // With BTC at $40,000 the buy side is $80k: below the minimum.
    let cheap = UsdPrices::new()
        .with(Asset::Btc, UsdPrice(40_000 * MICRO_USD))
        .with(Asset::Usdc, UsdPrice(MICRO_USD));
    assert!(matches!(
        m.open_external_pool(bu(), btc_usdc_reference(), &cheap, now),
        Err(MarketError::BelowMinimumLiquidity { .. })
    ));
    m.open_external_pool(bu(), btc_usdc_reference(), &usd_prices(), now)
        .unwrap();
    let pool = m.pool(bu()).unwrap();
    assert!(pool.is_trading());
    assert_eq!(
        pool.guard(),
        Some(Guard::Band {
            reference: btc_usdc_reference(),
            band_bps: GUARD_BAND_THIN_BPS
        })
    );
    m.swap(
        U2,
        Asset::Usdc,
        Asset::Btc,
        SwapKind::ExactIn(u(1_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    assert_conserved(&m);
}

#[test]
fn guard_band_refuses_trades_that_push_the_price_too_far() {
    let (mut m, now) = seeded_btc_usdc();
    m.open_external_pool(bu(), btc_usdc_reference(), &usd_prices(), now)
        .unwrap();
    fund(&mut m, U2, Asset::Usdc, 10_000 * 1_000_000, now);
    // 4,000 USDC into 120,000 moves the price about 6.8%.
    assert_eq!(
        m.swap(
            U2,
            Asset::Usdc,
            Asset::Btc,
            SwapKind::ExactIn(u(4_000 * 1_000_000)),
            Units::ZERO,
            now
        ),
        Err(MarketError::OutsideGuardBand {
            band_bps: GUARD_BAND_THIN_BPS
        })
    );
    // 500 USDC moves it under 1%: fine.
    m.swap(
        U2,
        Asset::Usdc,
        Asset::Btc,
        SwapKind::ExactIn(u(500 * 1_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    // The reference moves 4% up: the pool is now outside the band, and a
    // trade back toward it is still allowed.
    let up = Price::from_scaled(624 * PRICE_SCALE);
    m.update_reference(bu(), Some(up), &usd_prices(), now)
        .unwrap();
    m.swap(
        U2,
        Asset::Usdc,
        Asset::Btc,
        SwapKind::ExactIn(u(500 * 1_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
}

#[test]
fn breaker_and_missing_reference_pause_swaps_but_not_withdrawals() {
    let (mut m, now) = seeded_btc_usdc();
    m.open_external_pool(bu(), btc_usdc_reference(), &usd_prices(), now)
        .unwrap();
    fund(&mut m, U2, Asset::Usdc, 1_000_000, now);
    // Measured against the reference: 600 is 10.04% below 667.
    let far = Price::from_scaled(667 * PRICE_SCALE);
    m.update_reference(bu(), Some(far), &usd_prices(), now)
        .unwrap();
    assert!(m.pool(bu()).unwrap().is_paused());
    assert_eq!(
        m.swap(
            U2,
            Asset::Usdc,
            Asset::Btc,
            SwapKind::ExactIn(u(1_000_000)),
            Units::ZERO,
            now
        ),
        Err(MarketError::Paused(bu()))
    );
    // Back within 10%: runs again.
    let near = Price::from_scaled(660 * PRICE_SCALE);
    m.update_reference(bu(), Some(near), &usd_prices(), now)
        .unwrap();
    assert!(!m.pool(bu()).unwrap().is_paused());
    // No agreeing sources: pauses (never one feed alone).
    m.update_reference(bu(), None, &usd_prices(), now).unwrap();
    assert!(m.pool(bu()).unwrap().is_paused());
    // Proportional withdrawals keep working.
    let lot = lot_of(&m, bu(), U1);
    let shares = m.pool(bu()).unwrap().lot(lot).unwrap().shares;
    m.remove_liquidity(U1, lot, shares / 2, now).unwrap();
    assert_conserved(&m);
}

#[test]
fn kstd_pools_ignore_the_reference_entirely() {
    let (mut m, now) = opened_market();
    let before = m.clone();
    m.update_reference(kb(), None, &UsdPrices::new(), now)
        .unwrap();
    // A reference twice the pool's price: no pause, no band (market-engine.md).
    let far = Price::from_scaled(2 * PRICE_SCALE / 100_000);
    m.update_reference(kb(), Some(far), &UsdPrices::new(), now)
        .unwrap();
    let pool = m.pool(kb()).unwrap();
    assert!(!pool.is_paused());
    assert_eq!(pool.guard(), None);
    assert_eq!(m, before);
    fund(&mut m, U3, Asset::Btc, 1_000_000, now);
    m.swap(
        U3,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(1_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    // Only the operator's hand pauses one.
    m.set_paused(kb(), true, now).unwrap();
    assert!(m.pool(kb()).unwrap().is_paused());
}

// ---- routing -----------------------------------------------------------------

/// KSTD/BTC and KSTD/USDC open at the same KSTD price, so BTC/USDC can
/// route through KSTD.
fn two_kstd_pools() -> (Market, Now) {
    let mut m = market(config(false));
    let ku = pair(Asset::Kstd, Asset::Usdc);
    m.create_pool(kb()).unwrap();
    m.create_pool(ku).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, 2 * X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    fund(&mut m, U2, Asset::Usdc, 600_000 * 1_000_000, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    m.add_liquidity(U1, ku, [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, ku, [Units::ZERO, u(600_000 * 1_000_000)], None, t)
        .unwrap();
    let now = at(OPEN + 1, 10 + WARMUP_SECS);
    refresh(&mut m, now);
    (m, now)
}

#[test]
fn routes_through_a_third_asset_and_never_through_a_closed_pool() {
    let (mut m, now) = two_kstd_pools();
    // A thin BTC/USDC pool that isn't trading: never used.
    m.create_pool(bu()).unwrap();
    fund(&mut m, U3, Asset::Btc, 10_000_000, now);
    let q = m
        .quote(
            U3,
            Asset::Btc,
            Asset::Usdc,
            SwapKind::ExactIn(u(10_000_000)),
        )
        .unwrap();
    assert_eq!(q.route, vec![Asset::Btc, Asset::Kstd, Asset::Usdc]);
    assert_eq!(q.hops.len(), 2);
    let q_out = m
        .quote(
            U3,
            Asset::Btc,
            Asset::Usdc,
            SwapKind::ExactOut(u(1_000 * 1_000_000)),
        )
        .unwrap();
    assert_eq!(q_out.route, q.route);
    assert_eq!(q_out.amount_out, u(1_000 * 1_000_000));
    // Execution matches the quote exactly.
    let done = m
        .swap(
            U3,
            Asset::Btc,
            Asset::Usdc,
            SwapKind::ExactIn(u(10_000_000)),
            q.amount_out,
            now,
        )
        .unwrap();
    assert_eq!(done, q);
    assert_eq!(m.balance(U3, Asset::Usdc), q.amount_out);
    assert_conserved(&m);
    assert_eq!(
        m.quote(U3, Asset::Btc, Asset::Eth, SwapKind::ExactIn(u(1))),
        Err(MarketError::NoRoute {
            from: Asset::Btc,
            to: Asset::Eth
        })
    );
}

// ---- orders --------------------------------------------------------------------

fn limit(sell: Asset, buy: Asset, amount: u128, min_price: u128) -> OrderRequest {
    OrderRequest {
        sell,
        buy,
        amount_in: u(amount),
        kind: OrderKind::Limit {
            min_price: Price::from_scaled(min_price),
        },
        expires_in_secs: None,
    }
}

#[test]
fn limit_order_fills_once_the_price_crosses_and_never_worse() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 1_000_000, now);
    // Sell 0.01 BTC for at least 105,000 KSTD units per satoshi (spot 100,000).
    let min = 105_000 * PRICE_SCALE;
    let id = m
        .place_order(U3, limit(Asset::Btc, Asset::Kstd, 1_000_000, min), now)
        .unwrap();
    assert!(m.order(id).is_some());
    assert_eq!(m.balance(U3, Asset::Btc), Units::ZERO, "held in escrow");
    // Someone buys BTC with 5% of the KSTD reserve: the price rises ~10%.
    fund(&mut m, U4, Asset::Kstd, X_KSTD / 20, now);
    m.swap(
        U4,
        Asset::Kstd,
        Asset::Btc,
        SwapKind::ExactIn(u(X_KSTD / 20)),
        Units::ZERO,
        now,
    )
    .unwrap();
    assert!(m.order(id).is_none());
    let got = m.balance(U3, Asset::Kstd);
    assert!(got.get() * PRICE_SCALE >= min * 1_000_000);
    let events = m.drain_events();
    assert!(events.iter().any(|e| matches!(e,
        OrderEvent::Filled { id: f, amount_out, .. } if *f == id && *amount_out == got)));
    assert_conserved(&m);
}

#[test]
fn stop_order_triggers_on_the_way_down() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 1_000_000, now);
    let req = OrderRequest {
        sell: Asset::Btc,
        buy: Asset::Kstd,
        amount_in: u(1_000_000),
        kind: OrderKind::Stop {
            trigger: Price::from_scaled(95_000 * PRICE_SCALE),
            min_price: Price::from_scaled(85_000 * PRICE_SCALE),
        },
        expires_in_secs: Some(DAY_SECS),
    };
    let id = m.place_order(U3, req, now).unwrap();
    assert!(!m.order(id).unwrap().triggered);
    // BTC sold into the pool: its price falls about 10%.
    fund(&mut m, U4, Asset::Btc, 50_000_000, now);
    m.swap(
        U4,
        Asset::Btc,
        Asset::Kstd,
        SwapKind::ExactIn(u(50_000_000)),
        Units::ZERO,
        now,
    )
    .unwrap();
    assert!(m.order(id).is_none());
    let events = m.drain_events();
    assert!(matches!(events[0], OrderEvent::Triggered { .. }));
    assert!(matches!(events[1], OrderEvent::Filled { .. }));
    assert_conserved(&m);
}

#[test]
fn orders_expire_cancel_and_are_limited_per_user() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 1_000, now);
    let mut req = limit(Asset::Btc, Asset::Kstd, 10, 1_000_000 * PRICE_SCALE);
    req.expires_in_secs = Some(DAY_SECS - 1);
    assert_eq!(m.place_order(U3, req, now), Err(MarketError::BadExpiry));
    req.expires_in_secs = Some(DAY_SECS);
    let first = m.place_order(U3, req, now).unwrap();
    for _ in 1..MAX_OPEN_ORDERS {
        m.place_order(U3, req, now).unwrap();
    }
    assert_eq!(
        m.place_order(U3, req, now),
        Err(MarketError::TooManyOrders(MAX_OPEN_ORDERS))
    );
    assert_eq!(
        m.cancel_order(U2, first, now),
        Err(MarketError::NotOwner(U2))
    );
    assert_eq!(m.cancel_order(U3, first, now), Ok(u(10)));
    m.tick(at(now.height + 1, now.time + DAY_SECS)).unwrap();
    assert_eq!(m.orders().count(), 0);
    assert_eq!(m.balance(U3, Asset::Btc), u(1_000));
    let expired = m
        .drain_events()
        .into_iter()
        .filter(|e| matches!(e, OrderEvent::Expired { .. }))
        .count();
    assert_eq!(expired, MAX_OPEN_ORDERS - 1);
    assert_conserved(&m);
}

// ---- the KSTD bonus -------------------------------------------------------------

#[test]
fn kstd_bonus_is_off_by_default() {
    assert!(!MarketConfig::new(OPEN).kstd_bonus_enabled);
    let (mut m, now) = opened_market();
    fund(&mut m, Account::LpFund, Asset::Kstd, 1_000, now);
    assert_eq!(
        m.pay_kstd_bonus(kb(), u(1_000), now),
        Err(MarketError::BonusDisabled)
    );
}

#[test]
fn kstd_bonus_when_enabled_goes_to_warmed_up_depositors() {
    let mut c = config(false);
    c.kstd_bonus_enabled = true;
    let mut m = market(c);
    m.create_pool(kb()).unwrap();
    let t = at(1, 10);
    fund(&mut m, U1, Asset::Kstd, X_KSTD, t);
    fund(&mut m, U2, Asset::Btc, Y_BTC, t);
    m.add_liquidity(U1, kb(), [u(X_KSTD), Units::ZERO], None, t)
        .unwrap();
    m.add_liquidity(U2, kb(), [Units::ZERO, u(Y_BTC)], None, t)
        .unwrap();
    let now = at(OPEN + 1, 10 + WARMUP_SECS);
    refresh(&mut m, now);
    fund(&mut m, Account::LpFund, Asset::Kstd, 1_000, now);
    m.pay_kstd_bonus(kb(), u(1_000), now).unwrap();
    let pool = m.pool(kb()).unwrap();
    let bonus = pool.pending_fees(lot_of(&m, kb(), U1)).unwrap()[0].get();
    assert!((499..=500).contains(&bonus), "{bonus}");
    assert_eq!(m.balance(Account::LpFund, Asset::Kstd), Units::ZERO);
    assert_conserved(&m);
}

// ---- single-sided adds -----------------------------------------------------------

#[test]
fn single_sided_add_swaps_half_then_adds_both() {
    let (mut m, now) = opened_market();
    fund(&mut m, U3, Asset::Btc, 10_000_000, now);
    let added = m
        .add_liquidity_single(U3, kb(), Asset::Btc, u(10_000_000), now)
        .unwrap();
    assert!(matches!(added, LiquidityAdded::Lot { .. }));
    // Little is left over: at most the rounding of the ratio.
    assert!(m.balance(U3, Asset::Btc).get() < 150_000);
    assert_conserved(&m);
}

// ---- properties -------------------------------------------------------------------

fn pool_with(x: u128, y: u128) -> Pool {
    let open = PRE_OPEN_FREEZE_BLOCKS + 1;
    let mut p = Pool::new(kb(), open);
    let mut next = 1;
    p.add_to_window(U1, [u(x), u(y)], at(0, 0)).unwrap();
    p.advance(at(open, 0), &mut next, OpenDecision::Open, ANY_WINDOW)
        .unwrap();
    assert!(p.is_trading());
    p
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn k_never_decreases_across_a_swap(
        x in 1_000u128..1_000_000_000_000_000_000,
        y in 1_000u128..1_000_000_000_000_000_000,
        amount in 1u128..1_000_000_000_000_000_000,
        exact_out in any::<bool>(),
        a_to_b in any::<bool>(),
        discount in 0u128..1_000_000_000_000,
    ) {
        let mut p = pool_with(x, y);
        let fees = FeeSchedule::default();
        let (input, output) = if a_to_b { (Asset::Kstd, Asset::Btc) } else { (Asset::Btc, Asset::Kstd) };
        let q = if exact_out {
            p.quote_exact_out(&fees, output, u(amount), u(discount))
        } else {
            p.quote_exact_in(&fees, input, u(amount), u(discount))
        };
        if let Ok(q) = q {
            let before = primitive_types::U256::from(x).full_mul(primitive_types::U256::from(y));
            p.apply(&q).unwrap();
            let after = primitive_types::U256::from(p.reserve(Side::A).get())
                .full_mul(primitive_types::U256::from(p.reserve(Side::B).get()));
            prop_assert!(after >= before);
            prop_assert_eq!(q.amount_in.get(), q.net_in.get() + q.fee.total.get());
            if exact_out {
                prop_assert_eq!(q.amount_out, u(amount));
                // Minimal: one unit less input can't pay for the output.
                let less = q.amount_in.get() - 1;
                if less > 0 {
                    let f = fees.fee(u(less), u(discount)).unwrap();
                    let (xi, yo) = if a_to_b { (x, y) } else { (y, x) };
                    let net = less - f.total.get();
                    let got = keystead_common::fixed::mul_div_floor_u128(yo, net, xi + net).unwrap();
                    prop_assert!(got < amount);
                }
            }
        }
    }

    #[test]
    fn deposit_then_withdraw_never_returns_more(
        x in 1_000u128..1_000_000_000_000_000,
        y in 1_000u128..1_000_000_000_000_000,
        a in 1u128..1_000_000_000_000_000,
        b in 1u128..1_000_000_000_000_000,
    ) {
        let mut p = pool_with(x, y);
        let id = LotId(99);
        if let Ok(added) = p.add_liquidity(id, U2, [u(a), u(b)], None, at(0, 0)) {
            prop_assert!(added.used[0] <= u(a) && added.used[1] <= u(b));
            let removed = p.remove_liquidity(id, U2, added.shares).unwrap();
            prop_assert!(removed.reserves[0] <= added.used[0]);
            prop_assert!(removed.reserves[1] <= added.used[1]);
        }
    }

    #[test]
    fn a_two_hop_route_never_beats_its_two_hops_done_apart(
        amount in 1_000u128..2_000_000,
        btc_first in any::<bool>(),
    ) {
        let (m0, now) = two_kstd_pools();
        let (from, to) = if btc_first { (Asset::Btc, Asset::Usdc) } else { (Asset::Usdc, Asset::Btc) };
        let route = [from, Asset::Kstd, to];
        let mut joint = m0.clone();
        fund(&mut joint, U3, from, amount, now);
        let mut apart = joint.clone();
        let q = joint.swap_route(U3, &route, SwapKind::ExactIn(u(amount)), Units::ZERO, now);
        let h1 = apart.swap_route(U3, &[from, Asset::Kstd], SwapKind::ExactIn(u(amount)), Units::ZERO, now);
        match (q, h1) {
            (Ok(q), Ok(h1)) => {
                let h2 = apart
                    .swap_route(U3, &[Asset::Kstd, to], SwapKind::ExactIn(h1.amount_out), Units::ZERO, now)
                    .unwrap();
                prop_assert_eq!(q.amount_out, h2.amount_out);
                prop_assert_eq!(&joint, &apart);
            }
            (Err(_), _) => {}
            (Ok(_), Err(e)) => prop_assert!(false, "joint route worked, first hop failed: {e}"),
        }
    }

    #[test]
    fn cap_boundaries_are_exact(
        price in 1u128..100_000_000_000_000,
        amount in 1u128..1_000_000_000_000_000,
        user_held in 0u128..600_000_000,
        total_held in 0u128..26_000_000_000,
        asset_ix in 0usize..7,
    ) {
        let asset = Asset::ALL[asset_ix];
        let prices = UsdPrices::new().with(asset, UsdPrice(price));
        let caps = crate::caps::DepositCaps::default();
        let out = caps.apply(&prices, asset, u(amount), user_held, total_held).unwrap();
        prop_assert_eq!(out.credited.get() + out.refund.get(), amount);
        let room = caps.room_micro_usd(user_held, total_held);
        let value = prices.value_ceil(asset, out.credited).unwrap();
        prop_assert!(value <= room);
        if out.credited.get() < amount {
            let one_more = prices.value_ceil(asset, u(out.credited.get() + 1)).unwrap();
            prop_assert!(one_more > room);
        }
    }

    #[test]
    fn no_sequence_of_operations_creates_value(ops in proptest::collection::vec(any_op(), 1..40)) {
        let (mut m, start) = two_kstd_pools();
        let mut now = start;
        let users = [U1, U2, U3, U4];
        for u_ in users {
            fund(&mut m, u_, Asset::Btc, 50_000_000, now);
            fund(&mut m, u_, Asset::Kstd, X_KSTD / 50, now);
            fund(&mut m, u_, Asset::Usdc, 50_000 * 1_000_000, now);
        }
        let assets = [Asset::Kstd, Asset::Btc, Asset::Usdc];
        for op in ops {
            now = at(now.height + 1, now.time + op.dt);
            let who = users[op.who % 4];
            let a = assets[op.a % 3];
            let b = assets[op.b % 3];
            let amount = u(op.amount);
            let before = m.clone();
            let r: Result<(), MarketError> = match op.kind % 9 {
                0 => m.swap(who, a, b, SwapKind::ExactIn(amount), Units::ZERO, now).map(|_| ()),
                1 => m.swap(who, a, b, SwapKind::ExactOut(amount), u(u128::MAX), now).map(|_| ()),
                2 => Pair::new(a, b).and_then(|p| {
                    m.add_liquidity(who, p, [amount, u(op.amount.saturating_mul(3))], None, now).map(|_| ())
                }),
                3 => {
                    let lots: Vec<(LotId, u128, Account)> = m
                        .pools()
                        .flat_map(|p| p.lots().map(|(id, l)| (*id, l.shares, l.owner)))
                        .collect();
                    match lots.get(op.amount as usize % lots.len().max(1)) {
                        Some((id, shares, owner)) => m
                            .remove_liquidity(*owner, *id, (*shares / (1 + op.dt as u128 % 3)).max(1), now)
                            .map(|_| ()),
                        None => Ok(()),
                    }
                }
                4 => {
                    let lots: Vec<(LotId, Account)> = m
                        .pools()
                        .flat_map(|p| p.lots().map(|(id, l)| (*id, l.owner)))
                        .collect();
                    match lots.get(op.amount as usize % lots.len().max(1)) {
                        Some((id, owner)) => m.commit(*owner, *id, LoyaltyTier::Days30, now),
                        None => Ok(()),
                    }
                }
                5 => m
                    .place_order(who, OrderRequest {
                        sell: a,
                        buy: b,
                        amount_in: amount,
                        kind: OrderKind::Limit { min_price: Price::from_scaled(1 + op.amount * PRICE_SCALE / 1_000_000) },
                        expires_in_secs: Some(DAY_SECS),
                    }, now)
                    .map(|_| ()),
                6 => m.withdraw(who, a, amount, now),
                7 => Pair::new(a, b).and_then(|p| m.add_liquidity_single(who, p, a, amount, now).map(|_| ())),
                _ => {
                    let ids: Vec<_> = m.orders().map(|o| (o.id, o.owner)).collect();
                    match ids.first() {
                        Some((id, owner)) => m.cancel_order(*owner, *id, now).map(|_| ()),
                        None => Ok(()),
                    }
                }
            };
            // A refused operation changes nothing.
            if r.is_err() {
                prop_assert_eq!(&m, &before);
            }
            for asset in Asset::ALL {
                prop_assert_eq!(m.held(asset).unwrap(), m.net_inflow(asset));
            }
        }
        // Everyone leaves: what is left in every pool is only rounding.
        let lots: Vec<(LotId, u128, Account)> = m
            .pools()
            .flat_map(|p| p.lots().map(|(id, l)| (*id, l.shares, l.owner)))
            .collect();
        for (id, shares, owner) in lots {
            m.remove_liquidity(owner, id, shares, now).unwrap();
        }
        for p in m.pools() {
            prop_assert_eq!(p.total_shares(), 0);
            prop_assert_eq!(p.reserve(Side::A), Units::ZERO);
            prop_assert_eq!(p.fee_pot(Side::A), Units::ZERO);
            prop_assert_eq!(p.fee_pot(Side::B), Units::ZERO);
        }
        for asset in Asset::ALL {
            prop_assert_eq!(m.held(asset).unwrap(), m.net_inflow(asset));
        }
    }
}

#[derive(Clone, Debug)]
struct Op {
    kind: usize,
    who: usize,
    a: usize,
    b: usize,
    amount: u128,
    dt: u64,
}

fn any_op() -> impl Strategy<Value = Op> {
    (
        0usize..9,
        0usize..4,
        0usize..3,
        0usize..3,
        1u128..20_000_000,
        prop_oneof![Just(0u64), 1u64..3_600, Just(WARMUP_SECS)],
    )
        .prop_map(|(kind, who, a, b, amount, dt)| Op {
            kind,
            who,
            a,
            b,
            amount,
            dt,
        })
}

// ---- per-user value, from unopened windows ---------------------------------

#[derive(Clone, Debug)]
struct WinOp {
    kind: usize,
    who: usize,
    side: usize,
    amount: u128,
    dh: u64,
    /// The caller supplies fresh USD prices before this step (otherwise
    /// the feed is down, and a window reaching its open height fails).
    fresh: bool,
}

fn any_win_op() -> impl Strategy<Value = WinOp> {
    (
        0usize..10,
        0usize..3,
        0usize..3,
        1u128..1_000_000,
        prop_oneof![
            4 => 0u64..3,
            1 => Just(WINDOW_WITHDRAW_LEAD_BLOCKS),
            1 => Just(PRE_OPEN_FREEZE_BLOCKS),
            1 => Just(OPEN),
            1 => Just(KSTD_WINDOW_RETRY_BLOCKS),
        ],
        prop_oneof![3 => Just(true), 1 => Just(false)],
    )
        .prop_map(|(kind, who, side, amount, dh, fresh)| WinOp {
            kind,
            who,
            side,
            amount,
            dh,
            fresh,
        })
}

/// `a * Y0 + b * X0`: the value of `(a, b)` at the price the pool opened at.
fn value_at(open: [Units; 2], a: Units, b: Units) -> primitive_types::U512 {
    let w = |x: Units, y: Units| primitive_types::U256::from(x.get()).full_mul(y.get().into());
    w(a, open[1]) + w(b, open[0])
}

/// What a user holds: balances, plus every position's reserves and
/// pending fees, per side (KSTD, BTC).
fn holdings(m: &Market, who: Account) -> [Units; 2] {
    let mut out = [m.balance(who, Asset::Kstd), m.balance(who, Asset::Btc)];
    let pool = m.pool(kb()).unwrap();
    for (id, lot) in pool.lots() {
        if lot.owner == who {
            let r = pool.lot_reserves(*id).unwrap();
            let f = pool.pending_fees(*id).unwrap();
            for i in 0..2 {
                out[i] = out[i].checked_add(r[i]).unwrap().checked_add(f[i]).unwrap();
            }
        }
    }
    for (acct, dep) in pool.window() {
        if *acct == who {
            out[0] = out[0].checked_add(dep.a).unwrap();
            out[1] = out[1].checked_add(dep.b).unwrap();
        }
    }
    out
}

/// Rounding any one call can move to a user, per side, in base units.
const SLACK_UNITS_PER_OP: u128 = 4;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// From an unopened KSTD window, through deposits and withdrawals at
    /// any height (the withdrawal lead, freezes, the open height, failed
    /// openings, price-feed outages and fresh windows), opening, adds,
    /// removes, commitments with early exits, bonus payments and a trader's
    /// swaps, nobody gains value they weren't given.
    ///
    /// How it is measured (review L-B). Three depositors never swap; a
    /// fourth user only swaps. Everything is valued at the opening price
    /// `p0` (the ratio of the window totals).
    /// - **Sum, exact:** per asset, users plus the two funds hold exactly
    ///   what was funded, and the funds never pay out except the bonus; so
    ///   the users together hold at most what they brought, plus the bonus
    ///   (counted once, not per user). This holds at any price, the final
    ///   price included.
    /// - **Per user:** a window deposit, an add or a remove moves no value
    ///   at `p0` (the opening converts at `p0`; later adds and removes are
    ///   pro rata), so beyond rounding a user can only gain what swaps
    ///   transferred. One swap moves at most `v(out)` to the trader and at
    ///   most `v(in)` of curve gain plus `v(fee) <= v(in)` of fees to a
    ///   depositor, so each user's gain is bounded by the bonus, plus
    ///   `sum over swaps of 2 v(in) + v(out)`, plus `SLACK_UNITS_PER_OP`
    ///   units per side per call, plus eight shares of opening rounding.
    ///   Swap gains and losses between users are legitimate, so no
    ///   per-user bound is tighter than that; with no swaps it is the
    ///   rounding bound. The trader's swaps are kept small (at most about
    ///   1e-4 of a minimum-sized pool each) and the window minimums large,
    ///   so a capture of a meaningful part of the pool can't hide in the
    ///   allowance.
    /// - **Forfeits:** no early exit's forfeited boost reaches any position
    ///   of its leaver.
    /// - **Window timing:** no deposit made at or after a window's freeze
    ///   counts toward that opening, no window withdrawal succeeds within
    ///   the lead, and no window stays collecting past its open height.
    /// If the pool never opens, everyone gets back exactly what they put in.
    #[test]
    fn nobody_gets_back_more_than_they_put_in(ops in proptest::collection::vec(any_win_op(), 1..60)) {
        let mut c = config(false);
        c.kstd_bonus_enabled = true;
        // 100 KSTD, and 0.01 BTC ($600 at $60,000).
        c.kstd_window_min_kstd = u(10_000_000_000);
        c.kstd_window_min_other_micro_usd = 600 * MICRO_USD;
        let mut m = Market::new(c);
        m.create_pool(kb()).unwrap();
        let depositors = [U1, U2, U3];
        let trader = U4;
        let users = [U1, U2, U3, U4];
        let start = at(1, 10);
        let funded = [u(100_000_000_000_000), u(100_000_000_000)];
        for who in users {
            fund(&mut m, who, Asset::Kstd, funded[0].get(), start);
            fund(&mut m, who, Asset::Btc, funded[1].get(), start);
        }
        let lp_start = u(1_000_000_000_000);
        fund(&mut m, Account::LpFund, Asset::Kstd, lp_start.get(), start);
        let mut bonus_paid = Units::ZERO;
        let mut calls: u128 = 0;
        // Sum over swaps of 2 v(in) + v(out), as (KSTD, BTC) units.
        let mut swap_budget = [Units::ZERO; 2];
        // Height of each user's latest window deposit still in the window.
        let mut last_deposit: std::collections::BTreeMap<Account, u64> = Default::default();
        let mut now = start;
        for op in ops {
            now = at(now.height + op.dh, now.time + 600 + op.dh * 60);
            if op.fresh {
                refresh(&mut m, now);
                calls += 1;
            }
            let who = depositors[op.who];
            let window_open_height = match m.pool(kb()).unwrap().kind() {
                PoolKind::Kstd { open_height } => open_height,
                PoolKind::External => unreachable!(),
            };
            let was_trading = m.pool(kb()).unwrap().is_trading();
            let amounts = match op.side {
                0 => [u(op.amount * 1_000_000), Units::ZERO],
                1 => [Units::ZERO, u(op.amount * 1_000)],
                _ => [u(op.amount * 1_000_000), u(op.amount * 1_000)],
            };
            let lots: Vec<(LotId, u128, Account)> = m
                .pool(kb())
                .unwrap()
                .lots()
                .map(|(id, l)| (*id, l.shares, l.owner))
                .collect();
            let picked = lots.get(op.amount as usize % lots.len().max(1)).copied();
            let before = m.clone();
            calls += 1;
            let mut swapped = None;
            let r: Result<(), MarketError> = match op.kind {
                0 | 1 => m.add_liquidity(who, kb(), amounts, None, now).map(|added| {
                    if matches!(added, LiquidityAdded::Window { .. }) {
                        last_deposit.insert(who, now.height);
                    }
                }),
                2 => m.withdraw_window(who, kb(), now).map(|_| {
                    last_deposit.remove(&who);
                    let PoolKind::Kstd { open_height } = m.pool(kb()).unwrap().kind() else {
                        unreachable!()
                    };
                    let close = open_height - PRE_OPEN_FREEZE_BLOCKS - WINDOW_WITHDRAW_LEAD_BLOCKS;
                    assert!(now.height < close, "withdrew at {} >= {close}", now.height);
                }),
                3 => match picked {
                    Some((id, shares, owner)) => {
                        // Every other position of the leaver, and the rest
                        // of this one, as they stand before the exit.
                        let pool = m.pool(kb()).unwrap();
                        let others: Vec<(LotId, [Units; 2])> = pool
                            .lots()
                            .filter(|(o, l)| **o != id && l.owner == owner)
                            .map(|(o, _)| (*o, pool.pending_fees(*o).unwrap()))
                            .collect();
                        let take = (shares / (1 + op.side as u128)).max(1);
                        m.remove_liquidity(owner, id, take, now).map(|_| {
                            // No forfeit reaches the leaver.
                            let pool = m.pool(kb()).unwrap();
                            for (o, fees) in &others {
                                assert_eq!(pool.pending_fees(*o).unwrap(), *fees);
                            }
                            if pool.lot(id).is_some() {
                                assert_eq!(pool.pending_fees(id).unwrap(), [Units::ZERO; 2]);
                            }
                        })
                    }
                    None => m.tick(now),
                },
                4 => match picked {
                    Some((id, _, owner)) => m.commit(owner, id, LoyaltyTier::Days30, now),
                    None => m.tick(now),
                },
                5 => m.pay_kstd_bonus(kb(), u(op.amount), now).map(|_| {
                    bonus_paid = bonus_paid.checked_add(u(op.amount)).unwrap();
                }),
                7 => m
                    .swap(trader, Asset::Kstd, Asset::Btc, SwapKind::ExactIn(u(op.amount)), Units::ZERO, now)
                    .map(|q| swapped = Some((q.amount_in, q.amount_out, Side::A))),
                8 => m
                    .swap(trader, Asset::Btc, Asset::Kstd, SwapKind::ExactIn(u(op.amount / 10_000 + 1)), Units::ZERO, now)
                    .map(|q| swapped = Some((q.amount_in, q.amount_out, Side::B))),
                9 => m
                    .swap(trader, Asset::Btc, Asset::Kstd, SwapKind::ExactOut(u(op.amount)), u(u128::MAX), now)
                    .map(|q| swapped = Some((q.amount_in, q.amount_out, Side::B))),
                _ => m.tick(now),
            };
            if r.is_err() {
                prop_assert_eq!(&m, &before);
                // A refused call still leaves time where it was.
                m.tick(now).unwrap();
            }
            if let Some((amount_in, amount_out, input)) = swapped {
                let i = input.index();
                let budget_in = amount_in.checked_add(amount_in).unwrap();
                swap_budget[i] = swap_budget[i].checked_add(budget_in).unwrap();
                swap_budget[1 - i] = swap_budget[1 - i].checked_add(amount_out).unwrap();
            }
            let pool = m.pool(kb()).unwrap();
            if let PoolKind::Kstd { open_height } = pool.kind() {
                // Review M-A: never collecting past the open height.
                prop_assert!(!pool.is_collecting() || now.height < open_height);
            }
            if !was_trading && pool.is_trading() {
                // It just opened at `window_open_height`, from the window as
                // it stood before this call: every deposit in it was made
                // before that window's freeze.
                let freeze = window_open_height.saturating_sub(PRE_OPEN_FREEZE_BLOCKS);
                for (owner, _) in before.pool(kb()).unwrap().window() {
                    let h = last_deposit.get(owner).copied();
                    prop_assert!(h.is_some_and(|h| h < freeze), "{h:?} vs {freeze}");
                }
                last_deposit.clear();
            }
            for asset in Asset::ALL {
                prop_assert_eq!(m.held(asset).unwrap(), m.net_inflow(asset));
            }
        }
        // Settle: let any window reach a verdict (with a price), then
        // everyone leaves.
        for _ in 0..3 {
            now = at(now.height + KSTD_WINDOW_RETRY_BLOCKS, now.time + 1);
            refresh(&mut m, now);
            calls += 1;
            if m.pool(kb()).unwrap().is_trading() {
                break;
            }
        }
        for who in depositors {
            let _ = m.withdraw_window(who, kb(), now);
            calls += 1;
        }
        let lots: Vec<(LotId, u128, Account)> = m
            .pool(kb())
            .unwrap()
            .lots()
            .map(|(id, l)| (*id, l.shares, l.owner))
            .collect();
        for (id, shares, owner) in lots {
            m.remove_liquidity(owner, id, shares, now).unwrap();
            calls += 1;
        }
        // The sums, exact: users plus funds hold what was funded, the funds
        // paid out nothing but the bonus.
        let fund_bal = |acct: Account, asset: Asset| m.balance(acct, asset);
        let mut users_sum = [Units::ZERO; 2];
        for who in users {
            for (i, asset) in [Asset::Kstd, Asset::Btc].into_iter().enumerate() {
                users_sum[i] = users_sum[i].checked_add(m.balance(who, asset)).unwrap();
            }
        }
        for (i, asset) in [Asset::Kstd, Asset::Btc].into_iter().enumerate() {
            let all = users_sum[i]
                .checked_add(fund_bal(Account::DevFund, asset))
                .unwrap()
                .checked_add(fund_bal(Account::LpFund, asset))
                .unwrap();
            let lp = if i == 0 { lp_start } else { Units::ZERO };
            let put = u(funded[i].get() * 4).checked_add(lp).unwrap();
            prop_assert_eq!(all, put);
            let bonus = if i == 0 { bonus_paid } else { Units::ZERO };
            prop_assert!(
                fund_bal(Account::LpFund, asset).checked_add(bonus).unwrap() >= lp,
                "the LP fund paid out more than the bonus"
            );
            prop_assert!(users_sum[i] <= u(funded[i].get() * 4).checked_add(bonus).unwrap());
        }
        let pool = m.pool(kb()).unwrap();
        prop_assert_eq!(pool.total_shares(), 0);
        match pool.opened_with() {
            None => {
                for who in users {
                    prop_assert_eq!(holdings(&m, who), funded);
                }
            }
            Some(open) => {
                let s0 = keystead_common::fixed::sqrt_mul_floor_u128(open[0].get(), open[1].get());
                let share = [open[0].get().div_ceil(s0), open[1].get().div_ceil(s0)];
                let rounding = calls * SLACK_UNITS_PER_OP;
                let allowance = value_at(open, swap_budget[0], swap_budget[1])
                    + value_at(open, u(rounding + 8 * share[0]), u(rounding + 8 * share[1]));
                // The allowance is small next to the pool: taking a tenth
                // of even the smallest possible opening would show.
                prop_assert!(
                    allowance < value_at(open, open[0], open[1]) / 10,
                    "allowance {allowance} too large to mean anything"
                );
                // The bonus is a real transfer from the LP fund: counted
                // once, for whoever received it.
                let slack = allowance + value_at(open, bonus_paid, Units::ZERO);
                let put = value_at(open, funded[0], funded[1]);
                for who in users {
                    let [k, b] = holdings(&m, who);
                    let got = value_at(open, k, b);
                    prop_assert!(got <= put + slack, "{who:?}: {got} > {put} + {slack}");
                }
            }
        }
    }
}
