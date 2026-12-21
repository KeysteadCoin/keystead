//! Trade on a **test market** (2026-10-31; WIRING.md, Trade):
//! `crates/market`'s engine run in process, on regtest and testnet only,
//! with made-up pools and test balances. It gives the Trade screen real
//! quotes, price impact, routes, limit and stop orders and the opening
//! window's display from the reviewed engine, with no market server yet.
//!
//! Nothing here touches a chain, a key or custody: no deposit address, no
//! sweep, no withdrawal. The balances are credited by [`TestMarket::new`]
//! and live only in memory; they are gone when the app closes, and they are
//! never the wallet's own coins. Mainnet is refused.
//!
//! The pools are opened the way the real ones open (ADR 0089): each KSTD
//! pool's window is filled by ten made-up depositors per side under the
//! deposit caps in force (ADR 0085: $500 a user, $25,000 in all), so only
//! KSTD pools trade, and four of them fit. KSTD/XMR is left collecting, too
//! few depositors to open, so the opening window has something to show.
//!
//! Every amount crosses to the page as an exact decimal string and every
//! sum is done here (WIRING.md). A trade or an order is shown first
//! ([`TestMarket::preview_trade`], [`TestMarket::preview_order`]) and done
//! only from that preview, the way Send works; the page can't change what
//! it approves.

use std::collections::BTreeMap;

use keystead_common::fixed::{mul_div_ceil_u128, mul_div_floor_u128};
use keystead_consensus::Network;
use keystead_market::market::TESTNET_KSTD_OPEN_HEIGHT;
use keystead_market::price::MICRO_USD;
use keystead_market::{
    Account, Asset, Market, MarketConfig, MarketError, Now, OrderId, OrderKind, OrderRequest, Pair,
    Price, Quote, SwapKind, Units, UsdPrice, UsdPrices, UserId, PRICE_SCALE,
};
use serde::Serialize;

use crate::eth::{decimal_text, parse_decimal};
use crate::{lock, unix_now, AppCore, Approval, Approver, UserError};

/// This wallet's account in the test market.
pub const TEST_USER: Account = Account::User(UserId(1));

/// A preview older than this is refused: prices move.
pub const PREVIEW_FRESH_SECS: u64 = 120;

/// The most slippage a trade may allow, in bps (5%).
pub const MAX_SLIPPAGE_BPS: u32 = 500;

/// Book levels shown per side.
pub const BOOK_LEVELS: usize = 10;

/// Significant digits a price is shown with (rounded down).
const PRICE_DIGITS: usize = 10;

/// The test market's dollar prices, in micro-USD per whole coin (the
/// prototype's sample figures). KSTD has none: it is priced by its pools.
const TEST_USD: [(Asset, u128); 6] = [
    (Asset::Btc, 63_317 * MICRO_USD),
    (Asset::Eth, 3_351 * MICRO_USD),
    (Asset::Xmr, 162 * MICRO_USD),
    (Asset::Ltc, 68 * MICRO_USD),
    (Asset::Doge, 110_000),
    (Asset::Usdc, MICRO_USD),
];

/// The pools opened for the test (KSTD with each of these).
const OPEN_POOLS: [Asset; 4] = [Asset::Btc, Asset::Eth, Asset::Ltc, Asset::Usdc];

/// Depositors per side of each opened window: one more than the ten
/// needed (ADR 0089), since each one's $500 is rounded down to whole base
/// units and ten would fall just short of the $5,000 minimum.
const CROWD: u64 = 11;
/// Each made-up depositor's KSTD.
const CROWD_KSTD: u128 = 10_000;
/// Each made-up depositor's other side, in dollars: the per-user cap.
/// Four pools of eleven fit under the $25,000 total cap.
const CROWD_USD: u128 = 500;
/// The collecting pool's depositors per side (fewer than ten: it can't
/// open) and their dollars.
const WAITING: (Asset, u64, u128) = (Asset::Xmr, 3, 300);

/// What this wallet holds in the test market to start: KSTD (valued at
/// zero before trading opens, so outside the cap) and $480 of others,
/// under its $500 cap.
const START_KSTD: u128 = 10_000;
const START_USD: [(Asset, u128); 2] = [(Asset::Btc, 380), (Asset::Usdc, 100)];

fn coin(ticker: &str) -> Result<Asset, UserError> {
    Asset::ALL
        .into_iter()
        .find(|a| a.ticker() == ticker)
        .ok_or_else(|| format!("{ticker} isn't traded here."))
}

/// A market given as "BASE/QUOTE"; it must be a pool's pair.
fn market_of(text: &str) -> Result<(Asset, Asset, Pair), UserError> {
    let (base, quote) = text
        .split_once('/')
        .ok_or_else(|| "That market isn't known.".to_string())?;
    let (base, quote) = (coin(base.trim())?, coin(quote.trim())?);
    let pair = Pair::new(base, quote).map_err(|_| "That market isn't known.".to_string())?;
    // Only as the pair is named ("KSTD/USDC", never "USDC/KSTD"): every
    // price here is the pair's own quote per base.
    if pair.a() != base {
        return Err("That market isn't known.".to_string());
    }
    Ok((base, quote, pair))
}

/// The market's words for what went wrong, in plain language.
fn words(e: MarketError) -> UserError {
    match e {
        MarketError::InsufficientBalance { asset, .. } => {
            format!("You don't have enough {asset} in the test market.")
        }
        MarketError::NotTrading(p) | MarketError::Frozen(p) => {
            format!("{} isn't open for trading yet.", label(p))
        }
        MarketError::Paused(p) => format!("Trading on {} is paused for now.", label(p)),
        MarketError::NoRoute { from, to } => {
            format!("There's no way to trade {from} for {to} yet.")
        }
        MarketError::SlippageExceeded { .. } => {
            "The price moved past your limit, so nothing was traded. Look again and retry."
                .to_string()
        }
        MarketError::InsufficientLiquidity
        | MarketError::OutsideGuardBand { .. }
        | MarketError::PriceImpactTooHigh { .. } => {
            "That's more than the pool can trade at once. Try a smaller amount.".to_string()
        }
        MarketError::ZeroOutput | MarketError::ZeroAmount => {
            "That amount is too small to trade.".to_string()
        }
        MarketError::TooManyOrders(n) => format!("You can have at most {n} waiting orders."),
        MarketError::BadExpiry => "An order lasts between 1 and 90 days.".to_string(),
        MarketError::ZeroPrice => "Enter a price above zero.".to_string(),
        MarketError::UnknownOrder(_) => "That order isn't waiting any more.".to_string(),
        other => format!("The test market refused that: {other}."),
    }
}

fn label(p: Pair) -> String {
    format!("{}/{}", p.a(), p.b())
}

/// Whole coins as base units, from a dollar figure at the test price.
fn units_for_usd(asset: Asset, dollars: u128) -> u128 {
    let price = TEST_USD
        .iter()
        .find(|(a, _)| *a == asset)
        .map(|(_, p)| *p)
        .unwrap_or(MICRO_USD);
    // dollars * 1e6 / price coins, in base units; floor.
    dollars
        .saturating_mul(MICRO_USD)
        .saturating_mul(asset.one())
        / price.max(1)
}

/// The test prices as the market takes them. KSTD at zero: the deposit
/// caps value it so before its pools trade (ADR 0085), and the test
/// market credits nothing after.
fn test_prices() -> UsdPrices {
    let mut p = UsdPrices::new();
    p.set(Asset::Kstd, UsdPrice(0));
    for (asset, micro) in TEST_USD {
        p.set(asset, UsdPrice(micro));
    }
    p
}

/// `scaled` (whole quote per whole base, times [`PRICE_SCALE`]) as text,
/// rounded down to [`PRICE_DIGITS`] significant digits.
fn price_text(scaled: u128) -> String {
    let exact = decimal_text(scaled, 18);
    let mut out = String::new();
    let mut significant = 0;
    for ch in exact.chars() {
        if significant >= PRICE_DIGITS && ch != '.' {
            // Past the digits kept: zeros before the point, nothing after.
            if out.contains('.') {
                break;
            }
            out.push('0');
            continue;
        }
        if ch.is_ascii_digit() && (significant > 0 || ch != '0') {
            significant += 1;
        }
        out.push(ch);
    }
    if out.contains('.') {
        out = out.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    out
}

/// A pool price (quote base units per base base unit, scaled) as whole
/// quote coins per whole base coin, scaled; `None` on overflow.
fn whole_price(units_price: u128, base: Asset, quote: Asset) -> Option<u128> {
    let (b, q) = (base.decimals(), quote.decimals());
    if b >= q {
        units_price.checked_mul(10u128.pow(b - q))
    } else {
        Some(units_price / 10u128.pow(q - b))
    }
}

/// The inverse: whole quote per whole base, scaled, as quote base units per
/// base base unit, scaled, rounded up or down; `None` on overflow. A sell's
/// lowest price rounds up, so it never fills below what was typed.
fn units_price(whole: u128, base: Asset, quote: Asset, up: bool) -> Option<u128> {
    let (b, q) = (base.decimals(), quote.decimals());
    if q >= b {
        whole.checked_mul(10u128.pow(q - b))
    } else if up {
        Some(whole.div_ceil(10u128.pow(b - q)))
    } else {
        Some(whole / 10u128.pow(b - q))
    }
}

/// `PRICE_SCALE² / p`, rounded up: a price turned around.
fn invert_up(p: u128) -> Option<u128> {
    mul_div_ceil_u128(PRICE_SCALE, PRICE_SCALE, p)
}

/// Fee rates, as fractions ("0.004"), and what the screen says about them.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MarketInfo {
    /// The whole fee per pool hop, "0.004" (ADR 0065).
    pub fee_rate: String,
    /// The depositors' part, "0.003".
    pub pool_fee_rate: String,
    /// The protocol fee, "0.001" (half dev fund, half LP fund).
    pub protocol_fee_rate: String,
    /// Always true for now: made-up pools and balances, nothing real.
    pub test_market: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MarketRow {
    /// "KSTD".
    pub base: &'static str,
    /// "BTC".
    pub quote: &'static str,
    /// True once its opening window has opened.
    pub trading: bool,
    /// One base coin in the quote coin; `None` before it trades.
    pub price: Option<String>,
    /// The pool's two sides, whole coins.
    pub reserve_base: String,
    pub reserve_quote: String,
    /// Both sides in dollars at the test prices, "41200.00".
    pub depth_usd: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CoinBalance {
    pub coin: &'static str,
    pub balance: String,
    /// One coin in dollars ("63317.00"); KSTD's from its USDC pool.
    pub usd: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HopFee {
    /// "KSTD/BTC".
    pub pool: String,
    /// The fee, in the coin paid into that pool.
    pub fee: String,
    pub coin: &'static str,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TradePreview {
    pub id: u64,
    /// The coins passed through: two, or three for a two-hop route.
    pub route: Vec<&'static str>,
    pub pay: String,
    pub pay_coin: &'static str,
    pub receive: String,
    pub receive_coin: &'static str,
    /// The least that will be received: below it, nothing is traded.
    pub minimum: String,
    /// One `pay_coin` in `receive_coin`, at this quote.
    pub rate: String,
    pub fees: Vec<HopFee>,
    /// The largest hop's price impact, in percent with two places ("0.42").
    pub price_impact_pct: String,
    /// Strong warning (Simple mode): the impact is large.
    pub impact_warning: bool,
    /// The sentence the review shows.
    pub sentence: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TradeDone {
    pub paid: String,
    pub paid_coin: &'static str,
    pub received: String,
    pub received_coin: &'static str,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OrderPreview {
    pub id: u64,
    /// "limit-buy", "limit-sell" or "stop-loss".
    pub kind: &'static str,
    pub market: String,
    /// What is set aside until it fills, is cancelled or expires.
    pub holds: String,
    pub holds_coin: &'static str,
    /// The price asked, in the quote coin per base coin.
    pub price: String,
    /// A stop-loss's trigger.
    pub trigger: Option<String>,
    pub expires_days: u64,
    pub sentence: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OpenOrderRow {
    pub id: String,
    pub kind: &'static str,
    pub market: String,
    /// What it holds, with its coin ("0.0060 BTC").
    pub amount: String,
    pub trigger_price: String,
    /// Days left, "29 days".
    pub expires: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BookLevel {
    /// Quote coin per base coin.
    pub price: String,
    /// Base coins waiting at that price.
    pub total: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Book {
    pub asks: Vec<BookLevel>,
    pub bids: Vec<BookLevel>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OpeningWindow {
    pub market: String,
    /// The block height it tries to open at.
    pub open_height: u64,
    /// Whole coins counted on each side (after the per-depositor cap).
    pub kstd: String,
    pub other: String,
    pub other_coin: &'static str,
    /// The opening price if it opened now; `None` while a side is empty.
    pub price: Option<String>,
    /// Depositors counted per side, and how many each side needs.
    pub depositors_kstd: usize,
    pub depositors_other: usize,
    pub depositors_needed: usize,
}

#[derive(Clone, Debug)]
enum Pending {
    Trade {
        from: Asset,
        to: Asset,
        route: Vec<Asset>,
        amount: Units,
        minimum: Units,
    },
    /// The order, and the sentence its preview showed (the approval's words).
    Order(OrderRequest, String),
}

/// The in-process test market and the preview last shown.
pub struct TestMarket {
    market: Market,
    now: Now,
    pending: Option<(u64, u64, Pending)>,
    next_id: u64,
}

impl TestMarket {
    /// Opens a fresh test market at `time` (Unix seconds). Mainnet refused.
    pub fn new(network: Network, time: u64) -> Result<TestMarket, UserError> {
        if network == Network::Mainnet {
            return Err("The test market runs on test networks only.".to_string());
        }
        let open = TESTNET_KSTD_OPEN_HEIGHT;
        let mut market = Market::new(MarketConfig::new(open));
        let prices = test_prices();
        let seed = Now { height: 1, time };
        market.set_usd_prices(prices.clone(), seed).map_err(words)?;
        let mut next_user = 100u64;
        let mut fill = |market: &mut Market,
                        other: Asset,
                        depositors: u64,
                        dollars: u128|
         -> Result<(), MarketError> {
            let pair = Pair::new(Asset::Kstd, other)?;
            for _ in 0..depositors {
                let k = Account::User(UserId(next_user));
                let o = Account::User(UserId(next_user + 1));
                next_user += 2;
                let kstd = Units::new(CROWD_KSTD * Asset::Kstd.one());
                let theirs = Units::new(units_for_usd(other, dollars));
                market.credit_deposit(k, Asset::Kstd, kstd, &prices, seed)?;
                market.credit_deposit(o, other, theirs, &prices, seed)?;
                market.add_liquidity(k, pair, side_amounts(pair, kstd, Units::ZERO), None, seed)?;
                market.add_liquidity(
                    o,
                    pair,
                    side_amounts(pair, Units::ZERO, theirs),
                    None,
                    seed,
                )?;
            }
            Ok(())
        };
        for other in OPEN_POOLS {
            market
                .create_pool(Pair::new(Asset::Kstd, other).map_err(words)?)
                .map_err(words)?;
            fill(&mut market, other, CROWD, CROWD_USD).map_err(words)?;
        }
        let (waiting, n, dollars) = WAITING;
        market
            .create_pool(Pair::new(Asset::Kstd, waiting).map_err(words)?)
            .map_err(words)?;
        fill(&mut market, waiting, n, dollars).map_err(words)?;
        market
            .credit_deposit(
                TEST_USER,
                Asset::Kstd,
                Units::new(START_KSTD * Asset::Kstd.one()),
                &prices,
                seed,
            )
            .map_err(words)?;
        for (asset, dollars) in START_USD {
            market
                .credit_deposit(
                    TEST_USER,
                    asset,
                    Units::new(units_for_usd(asset, dollars)),
                    &prices,
                    seed,
                )
                .map_err(words)?;
        }
        // The open height: the full windows open, the short one doesn't.
        let now = Now { height: open, time };
        market.set_usd_prices(prices, now).map_err(words)?;
        Ok(TestMarket {
            market,
            now,
            pending: None,
            next_id: 1,
        })
    }

    /// Moves the test market's clock to `time` (never back) and gives it
    /// fresh prices, as a market server would every block.
    fn at(&mut self, time: u64) -> Result<Now, UserError> {
        self.now.time = self.now.time.max(time);
        self.market
            .set_usd_prices(test_prices(), self.now)
            .map_err(words)?;
        Ok(self.now)
    }

    pub fn info(&self) -> MarketInfo {
        let fees = &self.market.config().fees;
        let rate = |bps: u128| decimal_text(bps, 4);
        MarketInfo {
            fee_rate: rate(fees.depositor_bps() + fees.protocol_bps()),
            pool_fee_rate: rate(fees.depositor_bps()),
            protocol_fee_rate: rate(fees.protocol_bps()),
            test_market: true,
        }
    }

    pub fn markets(&mut self, time: u64) -> Result<Vec<MarketRow>, UserError> {
        self.at(time)?;
        let prices = test_prices();
        let mut rows = Vec::new();
        for pool in self.market.pools() {
            let pair = pool.pair();
            let (base, quote) = (pair.a(), pair.b());
            let ra = pool.reserve(keystead_market::Side::A);
            let rb = pool.reserve(keystead_market::Side::B);
            let price = pool
                .price()
                .filter(|_| pool.is_trading())
                .and_then(|p| whole_price(p.scaled(), base, quote))
                .map(price_text);
            // KSTD's dollars are its pool's other side's: equal value.
            let other = prices.value_floor(quote, rb).unwrap_or(0);
            rows.push(MarketRow {
                base: base.ticker(),
                quote: quote.ticker(),
                trading: pool.is_trading(),
                price,
                reserve_base: decimal_text(ra.get(), base.decimals()),
                reserve_quote: decimal_text(rb.get(), quote.decimals()),
                depth_usd: decimal_text(other.saturating_mul(2) / 10_000, 2),
            });
        }
        Ok(rows)
    }

    /// This wallet's test balances, with each coin's dollar price.
    pub fn balances(&mut self, time: u64) -> Result<Vec<CoinBalance>, UserError> {
        self.at(time)?;
        let kstd_usd = Pair::new(Asset::Kstd, Asset::Usdc)
            .ok()
            .and_then(|p| self.market.pool(p))
            .filter(|p| p.is_trading())
            .and_then(|p| p.price())
            .and_then(|p| whole_price(p.scaled(), Asset::Kstd, Asset::Usdc));
        Ok(Asset::ALL
            .into_iter()
            .map(|asset| {
                let usd = match asset {
                    Asset::Kstd => kstd_usd.map(price_text),
                    _ => TEST_USD
                        .iter()
                        .find(|(a, _)| *a == asset)
                        .map(|(_, micro)| decimal_text(*micro / 10_000, 2)),
                };
                CoinBalance {
                    coin: asset.ticker(),
                    balance: decimal_text(
                        self.market.balance(TEST_USER, asset).get(),
                        asset.decimals(),
                    ),
                    usd,
                }
            })
            .collect())
    }

    /// Prices spending exactly `amount` of `from` for `to`, by the best
    /// route, with at most `max_slippage_bps` taken off what comes out for
    /// the minimum. Replaces any earlier preview.
    pub fn preview_trade(
        &mut self,
        from: &str,
        to: &str,
        amount: &str,
        max_slippage_bps: u32,
        time: u64,
    ) -> Result<TradePreview, UserError> {
        self.pending = None;
        let (from, to) = (coin(from)?, coin(to)?);
        if max_slippage_bps > MAX_SLIPPAGE_BPS {
            return Err("Allow at most 5% price change.".to_string());
        }
        let amount = Units::new(parse_decimal(
            amount,
            from.decimals(),
            "Enter an amount, like 0.25.",
        )?);
        if amount > self.market.balance(TEST_USER, from) {
            return Err(format!("You don't have enough {from} in the test market."));
        }
        self.at(time)?;
        let q = self
            .market
            .quote(TEST_USER, from, to, SwapKind::ExactIn(amount))
            .map_err(words)?;
        let out = q.amount_out.get();
        let off = mul_div_floor_u128(out, u128::from(max_slippage_bps), 10_000).unwrap_or(0);
        let minimum = out - off.min(out);
        let id = self.take_id();
        self.pending = Some((
            id,
            self.now.time,
            Pending::Trade {
                from,
                to,
                route: q.route.clone(),
                amount,
                minimum: Units::new(minimum),
            },
        ));
        Ok(self.trade_view(id, &q, minimum))
    }

    fn trade_view(&self, id: u64, q: &Quote, minimum: u128) -> TradePreview {
        let (from, to) = (q.route[0], q.route[q.route.len() - 1]);
        let pay = decimal_text(q.amount_in.get(), from.decimals());
        let receive = decimal_text(q.amount_out.get(), to.decimals());
        let minimum = decimal_text(minimum, to.decimals());
        let rate = Price::from_ratio(q.amount_out, q.amount_in)
            .ok()
            .and_then(|p| whole_price(p.scaled(), from, to))
            .map(price_text)
            .unwrap_or_else(|| "0".to_string());
        let impact = q.price_impact_bps.min(1_000_000);
        TradePreview {
            id,
            route: q.route.iter().map(|a| a.ticker()).collect(),
            sentence: format!(
                "You pay {pay} {from} from your test balance and get about {receive} {to}, \
                 at least {minimum} {to}."
            ),
            pay,
            pay_coin: from.ticker(),
            receive,
            receive_coin: to.ticker(),
            minimum,
            rate,
            fees: q
                .hops
                .iter()
                .map(|h| HopFee {
                    pool: label(h.pair),
                    fee: decimal_text(h.fee.total.get(), h.input.decimals()),
                    coin: h.input.ticker(),
                })
                .collect(),
            price_impact_pct: decimal_text(impact, 2),
            impact_warning: q.impact_warning,
        }
    }

    /// Does the trade last previewed, if it is `id` and still fresh. The
    /// minimum it showed is the slippage limit: worse, and nothing trades.
    pub fn confirm_trade(&mut self, id: u64, time: u64) -> Result<TradeDone, UserError> {
        let Pending::Trade {
            from,
            to,
            route,
            amount,
            minimum,
        } = self.take_pending(id, time)?
        else {
            return Err("That preview is gone. Look again.".to_string());
        };
        let now = self.at(time)?;
        let q = self
            .market
            // The route shown, not a new best one.
            .swap_route(TEST_USER, &route, SwapKind::ExactIn(amount), minimum, now)
            .map_err(words)?;
        Ok(TradeDone {
            paid: decimal_text(q.amount_in.get(), from.decimals()),
            paid_coin: from.ticker(),
            received: decimal_text(q.amount_out.get(), to.decimals()),
            received_coin: to.ticker(),
        })
    }

    /// Shows a limit or stop order on `market` ("KSTD/BTC"). `side` is
    /// "buy" or "sell" of the base coin; `kind` "limit" or "stop" (a
    /// stop-loss sells, Advanced mode only: the page asks only there).
    /// `amount` is in the base coin; `price` (and `trigger`) in the quote
    /// coin per base coin. A buy holds `amount × price` of the quote coin,
    /// rounded up, and never pays more than `price` on average.
    #[allow(clippy::too_many_arguments)]
    pub fn preview_order(
        &mut self,
        market: &str,
        side: &str,
        kind: &str,
        amount: &str,
        price: &str,
        trigger: Option<&str>,
        expires_days: u64,
        time: u64,
    ) -> Result<OrderPreview, UserError> {
        self.pending = None;
        let (base, quote, pair) = market_of(market)?;
        if self.market.pool(pair).is_none() {
            return Err("That market isn't known.".to_string());
        }
        if !(1..=90).contains(&expires_days) {
            return Err("An order lasts between 1 and 90 days.".to_string());
        }
        let amount = parse_decimal(amount, base.decimals(), "Enter an amount, like 0.25.")?;
        let whole = |text: &str| -> Result<u128, UserError> {
            parse_decimal(text, 18, "Enter a price, like 0.0000025.")
        };
        let price_whole = whole(price)?;
        if price_whole == 0 {
            return Err("Enter a price above zero.".to_string());
        }
        // A sell's lowest price rounds up; a buy's highest rounds down.
        let price_units = units_price(price_whole, base, quote, side == "sell")
            .filter(|p| *p > 0)
            .ok_or_else(|| "That price doesn't fit this market.".to_string())?;
        let too_big = || "That order is too large.".to_string();
        let (req, label_kind, holds_coin, holds) = match (side, kind) {
            ("sell", "limit") => (
                OrderRequest {
                    sell: base,
                    buy: quote,
                    amount_in: Units::new(amount),
                    kind: OrderKind::Limit {
                        min_price: Price::from_scaled(price_units),
                    },
                    expires_in_secs: Some(expires_days * 86_400),
                },
                "limit-sell",
                base,
                amount,
            ),
            ("buy", "limit") => {
                let pay =
                    mul_div_ceil_u128(amount, price_units, PRICE_SCALE).ok_or_else(too_big)?;
                let min = invert_up(price_units).ok_or_else(too_big)?;
                (
                    OrderRequest {
                        sell: quote,
                        buy: base,
                        amount_in: Units::new(pay),
                        kind: OrderKind::Limit {
                            min_price: Price::from_scaled(min),
                        },
                        expires_in_secs: Some(expires_days * 86_400),
                    },
                    "limit-buy",
                    quote,
                    pay,
                )
            }
            ("sell", "stop") => {
                let trigger = trigger.ok_or_else(|| "Enter the price to sell at.".to_string())?;
                let trigger = units_price(whole(trigger)?, base, quote, false)
                    .filter(|p| *p > 0)
                    .ok_or_else(|| "That price doesn't fit this market.".to_string())?;
                if price_units > trigger {
                    return Err(
                        "The lowest price to accept can't be above the stop price.".to_string()
                    );
                }
                (
                    OrderRequest {
                        sell: base,
                        buy: quote,
                        amount_in: Units::new(amount),
                        kind: OrderKind::Stop {
                            trigger: Price::from_scaled(trigger),
                            min_price: Price::from_scaled(price_units),
                        },
                        expires_in_secs: Some(expires_days * 86_400),
                    },
                    "stop-loss",
                    base,
                    amount,
                )
            }
            _ => return Err("Choose a limit buy, a limit sell or a stop-loss.".to_string()),
        };
        if holds == 0 {
            return Err("That amount is too small to trade.".to_string());
        }
        let have = self.market.balance(TEST_USER, holds_coin).get();
        if holds > have {
            return Err(format!(
                "You don't have enough {holds_coin} in the test market."
            ));
        }
        self.at(time)?;
        let id = self.take_id();
        let holds_text = decimal_text(holds, holds_coin.decimals());
        let price_text_ = price_text(price_whole);
        let trigger_text = match req.kind {
            OrderKind::Stop { trigger, .. } => {
                whole_price(trigger.scaled(), base, quote).map(price_text)
            }
            OrderKind::Limit { .. } => None,
        };
        let sentence = match label_kind {
            "limit-buy" => format!(
                "Sets aside {holds_text} {quote} from your test balance to buy {} {base} at \
                 {price_text_} {quote} or less, for up to {expires_days} days.",
                decimal_text(amount, base.decimals())
            ),
            "limit-sell" => format!(
                "Sets aside {holds_text} {base} from your test balance to sell at \
                 {price_text_} {quote} or more, for up to {expires_days} days."
            ),
            _ => format!(
                "Sets aside {holds_text} {base} from your test balance to sell if the price \
                 falls to {} {quote}, at no less than {price_text_} {quote}, for up to \
                 {expires_days} days.",
                trigger_text.clone().unwrap_or_default()
            ),
        };
        self.pending = Some((id, self.now.time, Pending::Order(req, sentence.clone())));
        Ok(OrderPreview {
            id,
            kind: label_kind,
            market: label(pair),
            holds: holds_text,
            holds_coin: holds_coin.ticker(),
            price: price_text_,
            trigger: trigger_text,
            expires_days,
            sentence,
        })
    }

    /// Places the order last previewed, if it is `id` and still fresh.
    pub fn confirm_order(&mut self, id: u64, time: u64) -> Result<String, UserError> {
        let Pending::Order(req, _) = self.take_pending(id, time)? else {
            return Err("That preview is gone. Look again.".to_string());
        };
        let now = self.at(time)?;
        let id = self
            .market
            .place_order(TEST_USER, req, now)
            .map_err(words)?;
        Ok(id.0.to_string())
    }

    /// Cancels one of this wallet's waiting orders; what it held comes back.
    pub fn cancel_order(&mut self, id: &str, time: u64) -> Result<String, UserError> {
        let id = id
            .parse::<u64>()
            .map_err(|_| "That order isn't waiting any more.".to_string())?;
        let order = self
            .market
            .order(OrderId(id))
            .filter(|o| o.owner == TEST_USER)
            .copied()
            .ok_or_else(|| "That order isn't waiting any more.".to_string())?;
        let now = self.at(time)?;
        let back = self
            .market
            .cancel_order(TEST_USER, OrderId(id), now)
            .map_err(words)?;
        Ok(format!(
            "{} {}",
            decimal_text(back.get(), order.sell.decimals()),
            order.sell
        ))
    }

    /// This wallet's waiting orders, oldest first.
    pub fn my_orders(&mut self, time: u64) -> Result<Vec<OpenOrderRow>, UserError> {
        let now = self.at(time)?;
        Ok(self
            .market
            .orders()
            .filter(|o| o.owner == TEST_USER)
            .map(|o| {
                let (base, quote) = (o.pair.a(), o.pair.b());
                let selling_base = o.sell == base;
                let kind = match (o.kind, selling_base) {
                    (OrderKind::Stop { .. }, _) => "stop-loss",
                    (OrderKind::Limit { .. }, true) => "limit-sell",
                    (OrderKind::Limit { .. }, false) => "limit-buy",
                };
                let shown = match o.kind {
                    OrderKind::Stop { trigger, .. } => Some(trigger.scaled()),
                    OrderKind::Limit { min_price } if selling_base => Some(min_price.scaled()),
                    OrderKind::Limit { min_price } => invert_up(min_price.scaled()),
                };
                let days = o.expires_at.saturating_sub(now.time).div_ceil(86_400);
                OpenOrderRow {
                    id: o.id.0.to_string(),
                    kind,
                    market: label(o.pair),
                    amount: format!(
                        "{} {}",
                        decimal_text(o.amount_in.get(), o.sell.decimals()),
                        o.sell
                    ),
                    trigger_price: shown
                        .and_then(|p| whole_price(p, base, quote))
                        .map(|p| format!("{} {quote}", price_text(p)))
                        .unwrap_or_else(|| "—".to_string()),
                    expires: if days == 1 {
                        "1 day".to_string()
                    } else {
                        format!("{days} days")
                    },
                }
            })
            .collect())
    }

    /// Waiting orders on `market`, added up per price: asks sell the base
    /// coin (lowest first), bids buy it (highest first).
    pub fn book(&mut self, market: &str, time: u64) -> Result<Book, UserError> {
        let (_, _, pair) = market_of(market)?;
        self.at(time)?;
        let (base, quote) = (pair.a(), pair.b());
        let mut asks: BTreeMap<u128, u128> = BTreeMap::new();
        let mut bids: BTreeMap<u128, u128> = BTreeMap::new();
        for o in self.market.orders().filter(|o| o.pair == pair) {
            if matches!(o.kind, OrderKind::Stop { .. }) && !o.triggered {
                // A stop that hasn't triggered isn't waiting at a price yet.
                continue;
            }
            let min = o.min_price().scaled();
            if o.sell == base {
                let Some(p) = whole_price(min, base, quote) else {
                    continue;
                };
                let total = asks.entry(p).or_default();
                *total = total.saturating_add(o.amount_in.get());
            } else {
                let Some(p) = invert_up(min).and_then(|p| whole_price(p, base, quote)) else {
                    continue;
                };
                let Some(units) = mul_div_floor_u128(o.amount_in.get(), min, PRICE_SCALE) else {
                    continue;
                };
                let total = bids.entry(p).or_default();
                *total = total.saturating_add(units);
            }
        }
        let level = |(p, t): (&u128, &u128)| BookLevel {
            price: price_text(*p),
            total: decimal_text(*t, base.decimals()),
        };
        Ok(Book {
            asks: asks.iter().take(BOOK_LEVELS).map(level).collect(),
            bids: bids.iter().rev().take(BOOK_LEVELS).map(level).collect(),
        })
    }

    /// Every KSTD pool still collecting its opening window, as it would
    /// open now.
    pub fn opening(&mut self, time: u64) -> Result<Vec<OpeningWindow>, UserError> {
        let now = self.at(time)?;
        let needed = self.market.config().kstd_window_min_depositors;
        let mut out = Vec::new();
        for pool in self.market.pools().filter(|p| p.is_collecting()) {
            let pair = pool.pair();
            let keystead_market::PoolKind::Kstd { open_height } = pool.kind() else {
                continue;
            };
            let Some(kstd_side) = pair.side_of(Asset::Kstd) else {
                continue;
            };
            let other_side = kstd_side.other();
            let other = pair.asset(other_side);
            let preview = self.market.opening_preview(pair, now).map_err(words)?;
            let (totals, counted) = match preview {
                Some(p) => (p.price_totals, p.depositors),
                None => (pool.window_totals(), [0, 0]),
            };
            let (k, o) = (totals[ix(kstd_side)], totals[ix(other_side)]);
            let price = Price::from_ratio(o, k)
                .ok()
                .filter(|_| !k.is_zero() && !o.is_zero())
                .and_then(|p| whole_price(p.scaled(), Asset::Kstd, other))
                .map(price_text);
            out.push(OpeningWindow {
                market: label(pair),
                open_height,
                kstd: decimal_text(k.get(), Asset::Kstd.decimals()),
                other: decimal_text(o.get(), other.decimals()),
                other_coin: other.ticker(),
                price,
                depositors_kstd: counted[ix(kstd_side)],
                depositors_other: counted[ix(other_side)],
                depositors_needed: needed,
            });
        }
        Ok(out)
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn take_pending(&mut self, id: u64, time: u64) -> Result<Pending, UserError> {
        match self.pending.take() {
            Some((shown, at, p)) if shown == id => {
                if time.saturating_sub(at) > PREVIEW_FRESH_SECS {
                    return Err("That preview is too old: prices move. Look again.".to_string());
                }
                Ok(p)
            }
            // Another id: the preview shown stays as it is.
            other => {
                self.pending = other;
                Err("That preview is gone. Look again.".to_string())
            }
        }
    }

    /// What the approval dialog says about the preview `id`, from the
    /// preview held here (never the page's words).
    pub fn approval_words(&self, id: u64) -> Result<(String, String), UserError> {
        let Some((shown, _, p)) = &self.pending else {
            return Err("That preview is gone. Look again.".to_string());
        };
        if *shown != id {
            return Err("That preview is gone. Look again.".to_string());
        }
        Ok(match p {
            Pending::Trade {
                from,
                to,
                amount,
                minimum,
                ..
            } => (
                "Trade in the test market".to_string(),
                format!(
                    "Trade {} {from} for at least {} {to}, from your test balance. These are \
                     test coins in a test market, not your wallet's coins.",
                    decimal_text(amount.get(), from.decimals()),
                    decimal_text(minimum.get(), to.decimals())
                ),
            ),
            // The preview's own sentence: kind, amounts, price, trigger and
            // days, as Rust made it.
            Pending::Order(_, sentence) => (
                "Order in the test market".to_string(),
                format!(
                    "{sentence} These are test coins in a test market, not your wallet's coins."
                ),
            ),
        })
    }
}

impl AppCore {
    /// Runs `f` on the test market, opening it on first use.
    fn test_market<T>(
        &self,
        f: impl FnOnce(&mut TestMarket, u64) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let now = unix_now();
        let mut held = lock(&self.trade);
        if held.is_none() {
            *held = Some(TestMarket::new(self.network, now)?);
        }
        match held.as_mut() {
            Some(m) => f(m, now),
            None => Err("The test market isn't open.".to_string()),
        }
    }

    pub fn market_info(&self) -> Result<MarketInfo, UserError> {
        self.test_market(|m, _| Ok(m.info()))
    }

    pub fn markets(&self) -> Result<Vec<MarketRow>, UserError> {
        self.test_market(|m, now| m.markets(now))
    }

    pub fn market_balances(&self) -> Result<Vec<CoinBalance>, UserError> {
        self.test_market(|m, now| m.balances(now))
    }

    pub fn preview_trade(
        &self,
        from: &str,
        to: &str,
        amount: &str,
        max_slippage_bps: u32,
    ) -> Result<TradePreview, UserError> {
        self.test_market(|m, now| m.preview_trade(from, to, amount, max_slippage_bps, now))
    }

    /// Does the trade last previewed once the user approves it in the
    /// native dialog, whose words come from the preview held in Rust.
    pub fn confirm_trade(&self, approver: &dyn Approver, id: u64) -> Result<TradeDone, UserError> {
        self.approve_test(approver, id, "Trade")?;
        self.test_market(|m, now| m.confirm_trade(id, now))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preview_order(
        &self,
        market: &str,
        side: &str,
        kind: &str,
        amount: &str,
        price: &str,
        trigger: Option<&str>,
        expires_days: u64,
    ) -> Result<OrderPreview, UserError> {
        self.test_market(|m, now| {
            m.preview_order(
                market,
                side,
                kind,
                amount,
                price,
                trigger,
                expires_days,
                now,
            )
        })
    }

    pub fn confirm_order(&self, approver: &dyn Approver, id: u64) -> Result<String, UserError> {
        self.approve_test(approver, id, "Place order")?;
        self.test_market(|m, now| m.confirm_order(id, now))
    }

    pub fn cancel_order(&self, id: &str) -> Result<String, UserError> {
        self.test_market(|m, now| m.cancel_order(id, now))
    }

    pub fn my_orders(&self) -> Result<Vec<OpenOrderRow>, UserError> {
        self.test_market(|m, now| m.my_orders(now))
    }

    pub fn market_book(&self, market: &str) -> Result<Book, UserError> {
        self.test_market(|m, now| m.book(market, now))
    }

    pub fn market_opening(&self) -> Result<Vec<OpeningWindow>, UserError> {
        self.test_market(|m, now| m.opening(now))
    }

    /// Asks the native dialog about preview `id`. The test market's lock
    /// isn't held while it is on screen.
    fn approve_test(
        &self,
        approver: &dyn Approver,
        id: u64,
        accept: &str,
    ) -> Result<(), UserError> {
        let (title, message) = self.test_market(|m, _| m.approval_words(id))?;
        let approval = Approval {
            title,
            message,
            accept: accept.to_string(),
        };
        if approver.approve(&approval)? {
            Ok(())
        } else {
            Err("Cancelled. Nothing was traded.".to_string())
        }
    }
}

/// A side's place in `[A, B]` arrays.
fn ix(side: keystead_market::Side) -> usize {
    match side {
        keystead_market::Side::A => 0,
        keystead_market::Side::B => 1,
    }
}

/// `[kstd, other]` in the pair's own side order.
fn side_amounts(pair: Pair, kstd: Units, other: Units) -> [Units; 2] {
    if pair.a() == Asset::Kstd {
        [kstd, other]
    } else {
        [other, kstd]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000;

    fn market() -> TestMarket {
        TestMarket::new(Network::Regtest, T).unwrap()
    }

    fn balance(m: &mut TestMarket, c: &str) -> String {
        m.balances(T)
            .unwrap()
            .into_iter()
            .find(|b| b.coin == c)
            .unwrap()
            .balance
    }

    #[test]
    fn mainnet_is_refused() {
        assert!(TestMarket::new(Network::Mainnet, T).is_err());
        assert!(TestMarket::new(Network::Testnet, T).is_ok());
    }

    #[test]
    fn four_kstd_pools_trade_and_xmr_still_collects() {
        let mut m = market();
        let rows = m.markets(T).unwrap();
        let trading: Vec<_> = rows.iter().filter(|r| r.trading).map(|r| r.quote).collect();
        assert_eq!(trading, ["BTC", "ETH", "LTC", "USDC"]);
        let xmr = rows.iter().find(|r| r.quote == "XMR").unwrap();
        assert!(!xmr.trading && xmr.price.is_none());
        // 110,000 KSTD against $5,500: five cents a KSTD.
        let usdc = rows.iter().find(|r| r.quote == "USDC").unwrap();
        assert_eq!(usdc.reserve_base, "110000");
        assert_eq!(usdc.reserve_quote, "5500");
        assert_eq!(usdc.price.as_deref(), Some("0.05"));
        assert_eq!(usdc.depth_usd, "11000");
        let open = m.opening(T).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].market, "KSTD/XMR");
        assert_eq!(open[0].depositors_needed, 10);
        assert_eq!(open[0].kstd, "30000");
        assert!(open[0].price.is_some());
    }

    #[test]
    fn fees_are_adr_0065s() {
        let info = market().info();
        assert_eq!(info.fee_rate, "0.004");
        assert_eq!(info.pool_fee_rate, "0.003");
        assert_eq!(info.protocol_fee_rate, "0.001");
        assert!(info.test_market);
    }

    #[test]
    fn a_previewed_trade_is_done_as_shown_and_only_once() {
        let mut m = market();
        let p = m.preview_trade("USDC", "KSTD", "50", 100, T).unwrap();
        assert_eq!(p.route, ["USDC", "KSTD"]);
        assert_eq!(p.pay, "50");
        assert_eq!(p.fees.len(), 1);
        assert_eq!(p.fees[0].fee, "0.2");
        // 50 USDC into 5,500 against 110,000 KSTD, less the fee: about
        // 986 KSTD.
        assert!(p.receive.starts_with("98"), "{p:?}");
        assert!(!p.impact_warning);
        let done = m.confirm_trade(p.id, T + 5).unwrap();
        assert_eq!(done.received, p.receive);
        assert_eq!(balance(&mut m, "USDC"), "50");
        assert!(m.confirm_trade(p.id, T + 6).is_err());
    }

    #[test]
    fn a_two_hop_route_shows_both_fees() {
        let mut m = market();
        let p = m.preview_trade("BTC", "USDC", "0.001", 100, T).unwrap();
        assert_eq!(p.route, ["BTC", "KSTD", "USDC"]);
        assert_eq!(p.fees.len(), 2);
        assert_eq!(p.fees[0].coin, "BTC");
        assert_eq!(p.fees[1].coin, "KSTD");
    }

    #[test]
    fn a_stale_or_replaced_preview_is_refused() {
        let mut m = market();
        let p = m.preview_trade("USDC", "KSTD", "10", 100, T).unwrap();
        assert!(m
            .confirm_trade(p.id, T + PREVIEW_FRESH_SECS + 1)
            .unwrap_err()
            .contains("too old"));
        let a = m.preview_trade("USDC", "KSTD", "10", 100, T).unwrap();
        let b = m.preview_trade("USDC", "KSTD", "20", 100, T).unwrap();
        assert!(m.confirm_trade(a.id, T).is_err());
        assert_eq!(m.confirm_trade(b.id, T).unwrap().paid, "20");
    }

    #[test]
    fn the_minimum_shown_is_the_limit() {
        let mut m = market();
        let p = m.preview_trade("USDC", "KSTD", "20", 0, T).unwrap();
        assert_eq!(p.minimum, p.receive);
        // The price moves before it is confirmed: nothing is traded.
        let now = m.now;
        m.market
            .swap(
                TEST_USER,
                Asset::Usdc,
                Asset::Kstd,
                SwapKind::ExactIn(Units::new(10 * Asset::Usdc.one())),
                Units::ZERO,
                now,
            )
            .unwrap();
        let before = balance(&mut m, "USDC");
        let e = m.confirm_trade(p.id, T).unwrap_err();
        assert!(e.contains("price moved"), "{e}");
        assert_eq!(balance(&mut m, "USDC"), before);
    }

    #[test]
    fn bad_amounts_and_coins_are_refused_plainly() {
        let mut m = market();
        assert!(m.preview_trade("USDC", "KSTD", "-1", 100, T).is_err());
        assert!(m.preview_trade("USDC", "KSTD", "1e3", 100, T).is_err());
        assert!(m
            .preview_trade("USDC", "KSTD", "0.0000001", 100, T)
            .is_err());
        assert!(m.preview_trade("USDC", "USDC", "1", 100, T).is_err());
        assert!(m.preview_trade("PEPE", "KSTD", "1", 100, T).is_err());
        assert!(m.preview_trade("USDC", "KSTD", "1", 501, T).is_err());
        let e = m.preview_trade("USDC", "KSTD", "1000", 100, T).unwrap_err();
        assert!(e.contains("enough USDC"), "{e}");
        let e = m.preview_trade("XMR", "KSTD", "1", 100, T).unwrap_err();
        assert!(e.contains("XMR") || e.contains("open"), "{e}");
    }

    #[test]
    fn a_limit_sell_waits_in_the_book_and_cancels_back() {
        let mut m = market();
        let p = m
            .preview_order("KSTD/USDC", "sell", "limit", "1000", "0.06", None, 30, T)
            .unwrap();
        assert_eq!(p.kind, "limit-sell");
        assert_eq!(p.holds, "1000");
        assert_eq!(p.holds_coin, "KSTD");
        let id = m.confirm_order(p.id, T).unwrap();
        assert_eq!(balance(&mut m, "KSTD"), "9000");
        let book = m.book("KSTD/USDC", T).unwrap();
        assert_eq!(
            book.asks,
            [BookLevel {
                price: "0.06".into(),
                total: "1000".into()
            }]
        );
        assert!(book.bids.is_empty());
        let mine = m.my_orders(T).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].trigger_price, "0.06 USDC");
        assert_eq!(mine[0].expires, "30 days");
        assert_eq!(m.cancel_order(&id, T).unwrap(), "1000 KSTD");
        assert_eq!(balance(&mut m, "KSTD"), "10000");
        assert!(m.cancel_order(&id, T).is_err());
    }

    #[test]
    fn a_limit_buy_holds_the_quote_coin_rounded_up_and_shows_as_a_bid() {
        let mut m = market();
        let p = m
            .preview_order("KSTD/USDC", "buy", "limit", "100", "0.04", None, 7, T)
            .unwrap();
        assert_eq!(p.kind, "limit-buy");
        assert_eq!(p.holds, "4");
        assert_eq!(p.holds_coin, "USDC");
        m.confirm_order(p.id, T).unwrap();
        let book = m.book("KSTD/USDC", T).unwrap();
        assert_eq!(book.bids.len(), 1);
        assert_eq!(book.bids[0].price, "0.04");
        assert_eq!(book.bids[0].total, "100");
        assert_eq!(m.my_orders(T).unwrap()[0].trigger_price, "0.04 USDC");
    }

    #[test]
    fn a_limit_order_the_pool_already_meets_fills_at_once() {
        let mut m = market();
        let p = m
            .preview_order("KSTD/USDC", "sell", "limit", "100", "0.01", None, 30, T)
            .unwrap();
        m.confirm_order(p.id, T).unwrap();
        assert!(m.my_orders(T).unwrap().is_empty());
        assert_ne!(balance(&mut m, "USDC"), "100");
    }

    #[test]
    fn a_stop_loss_needs_its_floor_under_its_trigger_and_hides_until_triggered() {
        let mut m = market();
        assert!(m
            .preview_order(
                "KSTD/USDC",
                "sell",
                "stop",
                "100",
                "0.05",
                Some("0.04"),
                30,
                T
            )
            .is_err());
        assert!(m
            .preview_order("KSTD/USDC", "sell", "stop", "100", "0.03", None, 30, T)
            .is_err());
        let p = m
            .preview_order(
                "KSTD/USDC",
                "sell",
                "stop",
                "100",
                "0.03",
                Some("0.04"),
                30,
                T,
            )
            .unwrap();
        assert_eq!(p.kind, "stop-loss");
        assert_eq!(p.trigger.as_deref(), Some("0.04"));
        m.confirm_order(p.id, T).unwrap();
        assert!(m.book("KSTD/USDC", T).unwrap().asks.is_empty());
        assert_eq!(m.my_orders(T).unwrap()[0].trigger_price, "0.04 USDC");
        assert!(m
            .preview_order(
                "KSTD/USDC",
                "buy",
                "stop",
                "100",
                "0.03",
                Some("0.04"),
                30,
                T
            )
            .is_err());
    }

    #[test]
    fn orders_check_their_inputs() {
        let mut m = market();
        assert!(m
            .preview_order("KSTD/PEPE", "sell", "limit", "1", "1", None, 30, T)
            .is_err());
        assert!(m
            .preview_order("BTC/USDC", "sell", "limit", "1", "1", None, 30, T)
            .is_err());
        assert!(m
            .preview_order("KSTD/USDC", "sell", "limit", "1", "1", None, 0, T)
            .is_err());
        assert!(m
            .preview_order("KSTD/USDC", "sell", "limit", "1", "1", None, 91, T)
            .is_err());
        assert!(m
            .preview_order("KSTD/USDC", "sell", "limit", "1", "0", None, 30, T)
            .is_err());
        assert!(m
            .preview_order("KSTD/USDC", "sell", "limit", "20000", "1", None, 30, T)
            .unwrap_err()
            .contains("enough KSTD"));
        // A trade preview isn't an order preview.
        let t = m.preview_trade("USDC", "KSTD", "1", 100, T).unwrap();
        assert!(m.confirm_order(t.id, T).is_err());
    }

    #[test]
    fn the_approval_words_come_from_the_preview() {
        let mut m = market();
        let p = m.preview_trade("USDC", "KSTD", "10", 100, T).unwrap();
        let (title, text) = m.approval_words(p.id).unwrap();
        assert_eq!(title, "Trade in the test market");
        assert!(
            text.contains("10 USDC") && text.contains("test coins"),
            "{text}"
        );
        assert!(m.approval_words(p.id + 1).is_err());
    }

    #[test]
    fn the_order_approval_says_the_price_and_kind() {
        let mut m = market();
        let p = m
            .preview_order("KSTD/USDC", "buy", "limit", "100", "0.04", None, 7, T)
            .unwrap();
        let (_, text) = m.approval_words(p.id).unwrap();
        assert!(text.contains("buy 100 KSTD at 0.04 USDC or less"), "{text}");
        assert!(
            text.contains("7 days") && text.contains("test coins"),
            "{text}"
        );
    }

    #[test]
    fn a_market_named_backwards_is_refused() {
        let mut m = market();
        assert!(m
            .preview_order("USDC/KSTD", "sell", "limit", "1", "20", None, 30, T)
            .is_err());
        assert!(m.book("USDC/KSTD", T).is_err());
    }

    #[test]
    fn a_limit_buy_shows_the_price_typed() {
        let mut m = market();
        let p = m
            .preview_order("KSTD/USDC", "buy", "limit", "100", "0.03", None, 7, T)
            .unwrap();
        m.confirm_order(p.id, T).unwrap();
        assert_eq!(m.book("KSTD/USDC", T).unwrap().bids[0].price, "0.03");
        assert_eq!(m.my_orders(T).unwrap()[0].trigger_price, "0.03 USDC");
    }

    #[test]
    fn a_sell_limit_rounds_up_to_never_fill_below_the_price_typed() {
        // KSTD (8) to USDC (6): a price with more places than USDC units hold.
        let whole = PRICE_SCALE / 3;
        let down = units_price(whole, Asset::Kstd, Asset::Usdc, false).unwrap();
        let up = units_price(whole, Asset::Kstd, Asset::Usdc, true).unwrap();
        assert_eq!(up, down + 1);
        assert!(whole_price(up, Asset::Kstd, Asset::Usdc).unwrap() >= whole);
    }

    #[test]
    fn prices_are_shown_to_ten_significant_digits_rounded_down() {
        assert_eq!(price_text(PRICE_SCALE / 20), "0.05");
        assert_eq!(price_text(PRICE_SCALE / 3), "0.3333333333");
        assert_eq!(
            price_text(PRICE_SCALE * 12_345_678_901_234),
            "12345678900000"
        );
        assert_eq!(price_text(1), "0.000000000000000001");
        assert_eq!(price_text(0), "0");
    }

    #[test]
    fn whole_and_unit_prices_round_trip_across_decimals() {
        // 1 KSTD (8) = 0.05 USDC (6): 5,000 USDC units per 1e8 KSTD units.
        let whole = PRICE_SCALE / 20;
        let units = units_price(whole, Asset::Kstd, Asset::Usdc, false).unwrap();
        assert_eq!(units, PRICE_SCALE / 2_000);
        assert_eq!(whole_price(units, Asset::Kstd, Asset::Usdc), Some(whole));
        assert_eq!(invert_up(PRICE_SCALE * 2), Some(PRICE_SCALE / 2));
        assert_eq!(invert_up(3), Some(PRICE_SCALE * PRICE_SCALE / 3 + 1));
        assert_eq!(invert_up(0), None);
    }
}
