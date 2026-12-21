//! KeyPay (docs/design/keypay-pos-prototype.dc.html, trimmed for v1): a
//! sale in dollars, paid in Bitcoin or Litecoin to an address of its own,
//! so one payment can never be taken for another. The sale counts as paid
//! once the full amount is in a block. Nothing here signs or sends: it
//! only hands out an address and reads what the wallet has synced.
//!
//! Dollars become coin units here, in Rust, at a price no older than
//! [`PRICE_FRESH_SECS`], rounded up so the shop is never paid short. KSTD
//! has no dollar price until the market opens, so it isn't offered; SOL
//! has one address only, so its sales couldn't be told apart.
//!
//! **Addresses (owner, 2026-10-30, option a).** Sale addresses come from
//! the wallet's own receive chain. An address nothing ever paid goes back
//! to a pool once its sale ended and both [`REUSE_AFTER_SECS`] and the
//! coin's [`PayCoin::reuse_blocks`] have passed (so the wallet has synced
//! past a slow payment), and the next sale reuses it; a paid address is
//! never reused. Payments of exactly an earlier sale's amount at a reused
//! address don't count for the new sale. At most [`MAX_UNPAID`] sale
//! addresses wait unpaid, and the wallet itself refuses a new one once
//! [`MAX_RUN`] receive addresses are unused in a row (whatever happens to
//! the file), so every restore's gap holds (20 in Sparrow and Electrum, 25
//! here) and the light client watches them all. Only payments in a block
//! from a little before the sale started count.
//!
//! `keypay.json` is plain, like the wallet's other history (ADR 0122),
//! and read as hostile input: a bad entry is dropped, each sale's address
//! is checked against its index, and its coin amount is what its dollars
//! and price make (consistent, though anyone who can write the file can
//! plant a consistent one). It only decides which sale a payment shows
//! against, never what can be spent. One till per recovery phrase: another
//! device with the same phrase can hand out the same addresses.

use std::path::Path;

use keystead_btc::Received;
use serde::{Deserialize, Serialize};

use crate::btc::{btc_text, BtcSide};
use crate::{lock, qr_modules, say, unix_now, AppCore, UserError};

pub const KEYPAY_FILE: &str = "keypay.json";
/// Where a file that isn't a sales record is moved, with the time after
/// it, rather than lost.
pub const KEYPAY_DAMAGED: &str = "keypay.json.damaged";
/// Sales kept: the oldest one whose address has been paid makes room.
pub const MAX_SALES: usize = 50;
/// Sale addresses not yet paid, at most: the gap a restore must cross.
pub const MAX_UNPAID: usize = 15;
/// A never-paid sale's address goes back to the pool no sooner than this
/// after the sale started, and [`PayCoin::reuse_blocks`] after its tip.
pub const REUSE_AFTER_SECS: u64 = 3 * 24 * 60 * 60;
/// Unused receive addresses in a row, at most: [`MAX_UNPAID`] sales and
/// Receive's own, under the 20 other wallets look across.
pub const MAX_RUN: u32 = MAX_UNPAID as u32 + 1;
/// Earlier sales' amounts kept with a reused address, at most.
const MAX_RETIRED: usize = 3;
/// Payments in a block stamped this long before a sale started still
/// count for it (block times can run that far behind real time).
pub const BLOCK_TIME_SLACK_SECS: u64 = 2 * 60 * 60;
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// How long the price shown to the customer holds.
pub const HOLD_SECS: u64 = 10 * 60;
/// A price older than this isn't quoted: a till prices on the spot.
pub const PRICE_FRESH_SECS: u64 = 15 * 60;
/// The most one sale may be, in cents ($10,000).
pub const MAX_CENTS: u64 = 1_000_000;
const MAX_LINES: usize = 100;
/// An amount typed at the till, at most (review of KeyPay, L4).
const MAX_TEXT: usize = 16;
/// Below this many base units a payment is dust nobody can relay.
const MIN_UNITS: u64 = 1_000;
/// More than every coin there will be (21 million, for both): a price
/// that asks for it is wrong.
const MAX_UNITS: u64 = 21_000_000 * 100_000_000;
const MAX_ID: u64 = 1 << 40;
/// Receive indexes beyond this are no sale of this wallet's.
const MAX_INDEX: u32 = 1 << 24;
/// Base units in one coin (8 decimals for both).
const UNITS_PER_COIN: u128 = 100_000_000;
/// Micro-dollars in a cent.
const MICRO_PER_CENT: u128 = 10_000;

/// The coins a sale can be paid in.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum PayCoin {
    Btc,
    Ltc,
}

impl PayCoin {
    pub fn parse(text: &str) -> Result<PayCoin, UserError> {
        match text {
            "BTC" => Ok(PayCoin::Btc),
            "LTC" => Ok(PayCoin::Ltc),
            _ => Err("KeyPay takes Bitcoin or Litecoin for now.".into()),
        }
    }

    fn ticker(self) -> &'static str {
        match self {
            PayCoin::Btc => "BTC",
            PayCoin::Ltc => "LTC",
        }
    }

    fn name(self) -> &'static str {
        match self {
            PayCoin::Btc => "Bitcoin",
            PayCoin::Ltc => "Litecoin",
        }
    }

    /// The payment-request scheme a wallet's scanner reads (BIP21).
    fn scheme(self) -> &'static str {
        match self {
            PayCoin::Btc => "bitcoin",
            PayCoin::Ltc => "litecoin",
        }
    }

    /// Blocks the wallet must have synced past a sale's start before its
    /// never-paid address is reused: three days of them, so a payment
    /// sent then but slow to confirm is seen first.
    pub fn reuse_blocks(self) -> u32 {
        match self {
            PayCoin::Btc => 3 * 144,
            PayCoin::Ltc => 3 * 576,
        }
    }

    /// Minutes a block takes, to say how long until a payment can be spent.
    fn block_minutes(self, blocks: u32) -> u32 {
        match self {
            PayCoin::Btc => blocks.saturating_mul(10),
            PayCoin::Ltc => blocks.saturating_mul(5).div_ceil(2),
        }
    }
}

/// One sale, as kept.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
struct Sale {
    id: u64,
    coin: PayCoin,
    /// The address's index on the receive chain, marked apart again
    /// whenever the coin's wallet opens.
    index: u32,
    address: String,
    cents: u64,
    /// What the customer was asked for, in base units.
    units: u64,
    /// The dollar price of one coin it was priced at, in micro-dollars.
    price_micro: u64,
    created: u64,
    cancelled: bool,
    /// The coin's tip height when the sale started (after a sync).
    #[serde(default)]
    tip_at_start: u32,
    /// Earlier sales' amounts at this (reused) address: a payment of
    /// exactly one of them is that sale's, never this one's.
    #[serde(default)]
    retired: Vec<u64>,
}

impl Sale {
    /// In bounds, and its coin amount is what its dollars and price make:
    /// a planted entry can't ask for less than it says (review, M3).
    fn sound(&self) -> bool {
        (1..=MAX_ID).contains(&self.id)
            && self.index <= MAX_INDEX
            && (1..=MAX_CENTS).contains(&self.cents)
            && (MIN_UNITS..=MAX_UNITS).contains(&self.units)
            && units_for(self.cents, self.price_micro) == Some(self.units)
            && (1_500_000_000..=4_102_444_800).contains(&self.created)
            && !self.address.is_empty()
            && self.address.len() <= 100
            && self.address.bytes().all(|b| b.is_ascii_alphanumeric())
            && self.retired.len() <= MAX_RETIRED
            && self
                .retired
                .iter()
                .all(|u| (MIN_UNITS..=MAX_UNITS).contains(u))
    }

    /// The customer's time is up: cancelled, or the price hold ran out.
    fn ended(&self, now: u64) -> bool {
        self.cancelled || now >= self.created.saturating_add(HOLD_SECS)
    }

    /// Payments that count for this sale: in a block from a little before
    /// it started, or not yet in one, and not of exactly an earlier sale's
    /// amount at this address (review, M-b).
    fn counted(&self, received: &[Received]) -> Vec<Received> {
        let from = self.created.saturating_sub(BLOCK_TIME_SLACK_SECS);
        received
            .iter()
            .filter(|r| r.block_time.is_none_or(|t| t >= from))
            .filter(|r| !self.retired.contains(&r.amount.to_sat()))
            .copied()
            .collect()
    }
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
struct Book {
    sales: Vec<Sale>,
}

/// The file as read, each entry still unchecked.
#[derive(Deserialize)]
struct Kept {
    sales: Vec<serde_json::Value>,
}

impl Book {
    /// The kept sales. A bad entry is dropped, never the rest (review,
    /// M2); a file that isn't a sales record is moved aside, not lost. A
    /// file that can't be read just now (another program holding it) is an
    /// error, never taken for an empty record (review, M-a).
    fn load(dir: &Path) -> Result<Book, UserError> {
        let path = dir.join(KEYPAY_FILE);
        let Ok(meta) = std::fs::metadata(&path) else {
            return Ok(Book::default());
        };
        let parsed = if meta.len() > MAX_FILE_BYTES {
            None
        } else {
            let bytes = std::fs::read(&path)
                .map_err(|_| "KeyPay's sales couldn't be read just now. Try again.".to_string())?;
            serde_json::from_slice::<Kept>(&bytes).ok()
        };
        let Some(kept) = parsed else {
            let aside = dir.join(format!("{KEYPAY_DAMAGED}-{}", unix_now()));
            let _ = std::fs::rename(&path, aside);
            return Ok(Book::default());
        };
        // Each entry on its own: one that isn't a sale goes, not the rest.
        let mut book = Book {
            sales: kept
                .sales
                .into_iter()
                .filter_map(|v| serde_json::from_value::<Sale>(v).ok())
                .collect(),
        };
        let mut seen = Vec::new();
        book.sales.retain(|s| {
            let keep = s.sound() && !seen.contains(&s.id);
            seen.push(s.id);
            keep
        });
        book.sales.truncate(MAX_SALES);
        Ok(book)
    }

    fn save(&self, dir: &Path) -> Result<(), UserError> {
        let bytes = serde_json::to_vec(self).map_err(say)?;
        let tmp = dir.join(format!("{KEYPAY_FILE}.new"));
        std::fs::write(&tmp, bytes)
            .and_then(|()| std::fs::rename(&tmp, dir.join(KEYPAY_FILE)))
            .map_err(|e| format!("The sale could not be saved: {e}"))
    }

    fn get(&self, id: u64) -> Result<&Sale, UserError> {
        self.sales
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| "That sale isn't kept any more.".into())
    }

    fn next_id(&self) -> Result<u64, UserError> {
        let next = self.sales.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        if next > MAX_ID {
            return Err("KeyPay's sales record is full. Contact support.".into());
        }
        Ok(next)
    }
}

/// Where the next sale's address comes from.
#[derive(Debug, PartialEq, Eq)]
enum Slot {
    /// The address of this kept sale, never paid and long ended: reused.
    Reuse(usize),
    /// A new one from the receive chain.
    Fresh,
}

/// The next sale's address, given which kept sales' addresses were ever
/// paid (`paid[i]` for `book.sales[i]`, each judged by its own coin's
/// wallet; `false` when unknown), and room in the book. Errs when
/// [`MAX_UNPAID`] of the coin's sale addresses are still waiting.
fn choose_slot(
    book: &mut Book,
    coin: PayCoin,
    paid: &mut Vec<bool>,
    now: u64,
    tip: u32,
    units: u64,
) -> Result<Slot, UserError> {
    let unpaid: Vec<usize> = (0..book.sales.len())
        .filter(|&i| book.sales[i].coin == coin && !paid[i])
        .collect();
    let reusable = unpaid
        .iter()
        .copied()
        .filter(|&i| {
            let s = &book.sales[i];
            // Not where this amount was asked before: a payment of it
            // there wouldn't count (review, low 1).
            s.ended(now)
                && s.units != units
                && !s.retired.contains(&units)
                && now >= s.created.saturating_add(REUSE_AFTER_SECS)
                && tip >= s.tip_at_start.saturating_add(coin.reuse_blocks())
        })
        .min_by_key(|&i| book.sales[i].created);
    if let Some(i) = reusable {
        return Ok(Slot::Reuse(i));
    }
    if unpaid.len() >= MAX_UNPAID {
        return Err(format!(
            "{MAX_UNPAID} {} sales are still waiting for payment. A cancelled or unpaid one \
             frees its address three days after it started.",
            coin.name()
        ));
    }
    // Room: the oldest sale whose address was paid goes (never one that
    // could still be paid, of either coin; review L1, H-a). Its payments
    // stay in History.
    while book.sales.len() >= MAX_SALES {
        let oldest = (0..book.sales.len())
            .filter(|&i| paid[i])
            .min_by_key(|&i| book.sales[i].created)
            .ok_or(
                "KeyPay is keeping as many sales as it can and none of them is known to be paid. Turn on Bitcoin and Litecoin so their paid sales can make room.",
            )?;
        book.sales.remove(oldest);
        paid.remove(oldest);
    }
    Ok(Slot::Fresh)
}

/// Dollars typed at the till ("4.75", "12", "0.5") as cents.
pub fn parse_cents(text: &str) -> Result<u64, UserError> {
    if text.len() > MAX_TEXT {
        return Err("That amount is too long.".into());
    }
    let text = text.trim().trim_start_matches('$');
    let bad = || -> UserError { format!("\"{text}\" isn't an amount in dollars.") };
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && part.is_empty()
        || whole.len() > 7
        || part.len() > 2
        || !whole
            .bytes()
            .chain(part.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| bad())?
    };
    let part: u64 = if part.is_empty() {
        0
    } else {
        format!("{part:0<2}").parse().map_err(|_| bad())?
    };
    Ok(whole * 100 + part)
}

/// Cents as dollars, "9.85".
pub fn cents_text(cents: u64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// What `cents` buys at `price_micro` dollars-per-coin, in base units,
/// rounded up so the shop is never paid short.
pub fn units_for(cents: u64, price_micro: u64) -> Option<u64> {
    if price_micro == 0 {
        return None;
    }
    let numerator = u128::from(cents) * MICRO_PER_CENT * UNITS_PER_COIN;
    u64::try_from(numerator.div_ceil(u128::from(price_micro))).ok()
}

/// A sale as the till shows it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct KeypaySale {
    pub id: u64,
    /// "BTC" or "LTC".
    pub coin: &'static str,
    /// "Bitcoin" or "Litecoin".
    pub coin_name: &'static str,
    pub address: String,
    /// The payment request the QR code holds (`bitcoin:…?amount=…`).
    pub uri: String,
    pub qr: Vec<Vec<bool>>,
    /// What to send exactly, in the coin.
    pub amount: String,
    /// The sale in dollars, "9.85".
    pub usd: String,
    /// One coin's dollar price it was priced at, "63317.00".
    pub price_usd: String,
    /// Seconds left of the price hold (0 once it ran out).
    pub hold_left: u64,
    /// "waiting", "seen", "short", "paid", "expired" or "cancelled".
    pub state: &'static str,
    pub state_words: String,
    /// What reached the sale's address so far, in the coin.
    pub received: String,
    /// Once paid: when the coins can be spent from this wallet.
    pub spend_words: String,
}

/// The sale's state from what reached its address: paid once the full
/// amount is in a block, whenever it came (a late payment still counts).
fn view(
    sale: &Sale,
    received: &[Received],
    needed: u32,
    now: u64,
) -> Result<KeypaySale, UserError> {
    let coin = sale.coin;
    let received = sale.counted(received);
    let in_block: u64 = received
        .iter()
        .filter(|r| r.depth > 0)
        .map(|r| r.amount.to_sat())
        .fold(0, u64::saturating_add);
    let seen: u64 = received
        .iter()
        .map(|r| r.amount.to_sat())
        .fold(0, u64::saturating_add);
    let hold_end = sale.created.saturating_add(HOLD_SECS);
    let asked = format!("{} {}", btc_text(sale.units), coin.ticker());
    let mut spend_words = String::new();
    let (state, state_words) = if in_block >= sale.units {
        let shallowest = received
            .iter()
            .filter(|r| r.depth > 0)
            .map(|r| r.depth)
            .min()
            .unwrap_or(needed);
        let left = needed.saturating_sub(shallowest);
        spend_words = if left == 0 {
            "It can be spent from this wallet now.".into()
        } else {
            let blocks = if left == 1 {
                "1 more block".to_string()
            } else {
                format!("{left} more blocks")
            };
            format!(
                "It can be spent from this wallet after {blocks}, about {} minutes.",
                coin.block_minutes(left)
            )
        };
        // One block can still be undone (review, L3): said, not hidden.
        let deep = if shallowest == 1 {
            "Paid · in 1 block".to_string()
        } else {
            format!("Paid · in {shallowest} blocks")
        };
        ("paid", deep)
    } else if seen >= sale.units {
        ("seen", "Payment seen · waiting for its first block".into())
    } else if seen > 0 {
        (
            "short",
            format!(
                "Paid less than asked: received {} of {asked}.",
                btc_text(seen)
            ),
        )
    } else if sale.cancelled {
        ("cancelled", "Sale cancelled.".into())
    } else if now >= hold_end {
        (
            "expired",
            "The price hold ran out. If they already sent it, wait for its block before \
             charging again."
                .into(),
        )
    } else {
        ("waiting", "Waiting for payment…".into())
    };
    let amount = btc_text(sale.units);
    let uri = format!("{}:{}?amount={amount}", coin.scheme(), sale.address);
    Ok(KeypaySale {
        id: sale.id,
        coin: coin.ticker(),
        coin_name: coin.name(),
        address: sale.address.clone(),
        qr: qr_modules(&uri)?,
        uri,
        amount,
        usd: cents_text(sale.cents),
        price_usd: format!(
            "{}.{:02}",
            sale.price_micro / 1_000_000,
            (sale.price_micro % 1_000_000) / 10_000
        ),
        hold_left: if state == "waiting" {
            hold_end.saturating_sub(now)
        } else {
            0
        },
        state,
        state_words,
        received: btc_text(seen),
        spend_words,
    })
}

/// A kept sale's address is the wallet's receive address at its index
/// (review, M3): a planted entry can't point at someone else's address,
/// nor send the real one back to Receive.
fn matches_wallet(sale: &Sale, side: &BtcSide) -> bool {
    side.wallet
        .address_at(sale.index)
        .is_ok_and(|a| a == sale.address)
}

impl AppCore {
    /// The order's total, added up here so the page does no money maths.
    pub fn keypay_total(&self, lines: &[String]) -> Result<String, UserError> {
        if lines.len() > MAX_LINES {
            return Err(format!("An order can have at most {MAX_LINES} amounts."));
        }
        let mut total: u64 = 0;
        for line in lines {
            total = total.saturating_add(parse_cents(line)?);
        }
        if total > MAX_CENTS {
            return Err(format!("A sale can be at most ${}.", cents_text(MAX_CENTS)));
        }
        Ok(cents_text(total))
    }

    /// Prices a sale of `total` dollars in `coin` and gives it an address
    /// of its own. Nothing is signed or sent.
    pub fn keypay_charge(&self, total: &str, coin: &str) -> Result<KeypaySale, UserError> {
        let coin = PayCoin::parse(coin)?;
        let cents = parse_cents(total)?;
        if cents == 0 {
            return Err("Add something to the order first.".into());
        }
        if cents > MAX_CENTS {
            return Err(format!("A sale can be at most ${}.", cents_text(MAX_CENTS)));
        }
        // Same rule as Receive: the phrase is confirmed before receiving.
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        let now = unix_now();
        let price = match coin {
            PayCoin::Btc => *lock(&self.btc_price),
            PayCoin::Ltc => *lock(&self.ltc_price),
        };
        let price_micro = match price {
            Some((micro, at)) if now.saturating_sub(at) <= PRICE_FRESH_SECS => {
                u64::try_from(micro).map_err(|_| "That price can't be right.".to_string())?
            }
            _ => {
                return Err(format!(
                    "There's no current {} price, so this sale can't be priced. Check that \
                     price updates are on, then try again.",
                    coin.name()
                ))
            }
        };
        let units = units_for(cents, price_micro)
            .filter(|u| *u <= MAX_UNITS)
            .ok_or("That price can't be right.")?;
        if units < MIN_UNITS {
            return Err(format!("This sale is too small to pay in {}.", coin.name()));
        }
        // Lock order: session (above, released), keypay, then one coin at
        // a time.
        let _held = lock(&self.keypay);
        let mut book = Book::load(&self.wallet_dir)?;
        let id = book.next_id()?;
        // Each sale's address judged by its own coin's wallet: whether it
        // was ever paid. An entry that isn't the wallet's at its index is
        // dropped (it would block the pool). A coin whose wallet isn't open
        // leaves its sales as unpaid: never evicted, never reused.
        let mut ever_paid: Vec<(u64, bool)> = Vec::new();
        for c in [PayCoin::Btc, PayCoin::Ltc] {
            let _ = self.with_pay_coin(c, |side| {
                book.sales
                    .retain(|s| s.coin != c || matches_wallet(s, side));
                for s in book.sales.iter().filter(|s| s.coin == c) {
                    ever_paid.push((s.id, side.wallet.ever_paid(&s.address).unwrap_or(false)));
                }
                Ok(())
            });
        }
        let mut paid: Vec<bool> = book
            .sales
            .iter()
            .map(|s| ever_paid.iter().any(|(id, p)| *id == s.id && *p))
            .collect();
        let (index, address, tip, retired) = self.with_pay_coin(coin, |side| {
            // Synced this session first: the tip recorded is today's, so
            // "three days of blocks" can't pass on a stale one (review,
            // low 2).
            if side.health.is_none() {
                return Err(format!(
                    "The {} wallet is still catching up. Try again in a moment.",
                    coin.name()
                ));
            }
            let tip = side.wallet.tip_height();
            match choose_slot(&mut book, coin, &mut paid, now, tip, units)? {
                Slot::Reuse(i) => {
                    let old = book.sales.remove(i);
                    let mut retired = old.retired.clone();
                    retired.push(old.units);
                    let drop = retired.len().saturating_sub(MAX_RETIRED);
                    retired.drain(..drop);
                    Ok((old.index, old.address, tip, retired))
                }
                Slot::Fresh => {
                    // The wallet's own count, whatever the file says
                    // (review, M-a): a lost record can't widen the gap.
                    if side.wallet.unused_run() >= MAX_RUN {
                        return Err(format!(
                            "Too many {} addresses are waiting unused. Once one of the sales \
                             is paid, KeyPay can take more.",
                            coin.name()
                        ));
                    }
                    side.ready_for_addresses()?;
                    let (index, address) = side.wallet.fresh_address().map_err(say)?;
                    side.watch_new_address();
                    Ok((index, address, tip, Vec::new()))
                }
            }
        })?;
        let sale = Sale {
            id,
            coin,
            index,
            address,
            cents,
            units,
            price_micro,
            created: now,
            cancelled: false,
            tip_at_start: tip,
            retired,
        };
        book.sales.push(sale.clone());
        book.save(&self.wallet_dir)?;
        view(&sale, &[], 0, now)
    }

    /// A sale's state, from what the wallet has synced: no server is asked.
    pub fn keypay_sale(&self, id: u64) -> Result<KeypaySale, UserError> {
        let sale = {
            let _held = lock(&self.keypay);
            Book::load(&self.wallet_dir)?.get(id)?.clone()
        };
        let (received, needed) = self.with_pay_coin(sale.coin, |side| {
            if !matches_wallet(&sale, side) {
                return Err("This sale's record doesn't match this wallet.".into());
            }
            Ok((
                side.wallet.received_at(&sale.address).map_err(say)?,
                keystead_btc::confirmations_needed(side.wallet.coin()),
            ))
        })?;
        view(&sale, &received, needed, unix_now())
    }

    /// Cancels a sale. Its address stays this wallet's: anything paid to
    /// it later still lands here and still shows against the sale.
    pub fn keypay_cancel(&self, id: u64) -> Result<KeypaySale, UserError> {
        {
            let _held = lock(&self.keypay);
            let mut book = Book::load(&self.wallet_dir)?;
            let sale = book
                .sales
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or("That sale isn't kept any more.")?;
            sale.cancelled = true;
            book.save(&self.wallet_dir)?;
        }
        self.keypay_sale(id)
    }

    /// Marks every kept sale's address of `coin` apart again, as the
    /// coin's wallet opens (BDK keeps the mark in memory only). Only an
    /// entry whose address is the wallet's at its index is marked.
    pub(crate) fn keypay_keep_apart(&self, coin: PayCoin, side: &mut BtcSide) {
        let _held = lock(&self.keypay);
        // Unreadable just now: the next open tries again; KeyPay itself
        // refuses to hand out addresses until it can read its sales.
        let Ok(book) = Book::load(&self.wallet_dir) else {
            return;
        };
        for sale in book.sales {
            if sale.coin == coin && matches_wallet(&sale, side) {
                side.wallet.keep_address_apart(sale.index);
            }
        }
    }

    fn with_pay_coin<T>(
        &self,
        coin: PayCoin,
        action: impl FnOnce(&mut BtcSide) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        match coin {
            PayCoin::Btc => self.with_btc(action),
            PayCoin::Ltc => self.with_ltc(action),
        }
    }

    /// Tests: a sale's start moved back, as if `secs` had passed.
    #[cfg(test)]
    pub(crate) fn keypay_age(&self, id: u64, secs: u64) {
        let _held = lock(&self.keypay);
        let mut book = Book::load(&self.wallet_dir).unwrap();
        if let Some(sale) = book.sales.iter_mut().find(|s| s.id == id) {
            sale.created = sale.created.saturating_sub(secs);
        }
        book.save(&self.wallet_dir).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_btc::bitcoin::hashes::Hash;
    use keystead_btc::bitcoin::{Amount as Sats, Txid};

    #[test]
    fn dollars_read_as_exact_cents() {
        assert_eq!(parse_cents("4.75"), Ok(475));
        assert_eq!(parse_cents("$12"), Ok(1200));
        assert_eq!(parse_cents(".5"), Ok(50));
        assert_eq!(parse_cents("0.05"), Ok(5));
        for bad in [
            "", ".", "1.234", "-1", "1e3", "abc", "1,50", "12345678", "1..2",
        ] {
            assert!(parse_cents(bad).is_err(), "{bad}");
        }
        // Long text is refused before it is read or repeated back.
        assert_eq!(
            parse_cents(&"9".repeat(10_000)),
            Err("That amount is too long.".into())
        );
        assert_eq!(cents_text(985), "9.85");
        assert_eq!(cents_text(5), "0.05");
    }

    /// Never short: the coin amount rounds up.
    #[test]
    fn dollars_become_coin_units_rounded_up() {
        // $9.85 at $63,317.00: 0.000155566... BTC → 15,557 sats.
        assert_eq!(units_for(985, 63_317_000_000), Some(15_557));
        // Exact: $100 at $50,000 is 0.002 BTC.
        assert_eq!(units_for(10_000, 50_000_000_000), Some(200_000));
        assert_eq!(units_for(1, 0), None);
        // The largest sale at the smallest price still fits; past u64, none.
        assert_eq!(units_for(MAX_CENTS, 1), Some(1_000_000_000_000_000_000));
        assert_eq!(units_for(u64::MAX, 1), None);
    }

    const START: u64 = 1_800_000_000;

    fn sale() -> Sale {
        Sale {
            id: 1,
            coin: PayCoin::Btc,
            index: 4,
            address: "bcrt1qsaleaddress".into(),
            cents: 985,
            units: 15_557,
            price_micro: 63_317_000_000,
            created: START,
            cancelled: false,
            tip_at_start: 100,
            retired: Vec::new(),
        }
    }

    fn got(n: u8, sats: u64, depth: u32) -> Received {
        Received {
            txid: Txid::from_byte_array([n; 32]),
            amount: Sats::from_sat(sats),
            depth,
            block_time: (depth > 0).then_some(START + 60),
        }
    }

    #[test]
    fn a_sale_is_paid_once_the_full_amount_is_in_a_block() {
        let s = sale();
        let now = s.created + 60;
        let v = view(&s, &[], 3, now).unwrap();
        assert_eq!((v.state, v.hold_left), ("waiting", HOLD_SECS - 60));
        assert_eq!(v.uri, "bitcoin:bcrt1qsaleaddress?amount=0.00015557");
        assert_eq!(
            (v.amount.as_str(), v.usd.as_str(), v.price_usd.as_str()),
            ("0.00015557", "9.85", "63317.00")
        );
        assert_eq!(
            view(&s, &[got(1, 15_557, 0)], 3, now).unwrap().state,
            "seen"
        );
        let v = view(&s, &[got(1, 10_000, 1)], 3, now).unwrap();
        assert_eq!(v.state, "short");
        assert_eq!(
            v.state_words,
            "Paid less than asked: received 0.0001 of 0.00015557 BTC."
        );
        // Two payments together make it whole; the till says how deep.
        let v = view(&s, &[got(1, 10_000, 2), got(2, 5_557, 1)], 3, now).unwrap();
        assert_eq!(
            (v.state, v.state_words.as_str()),
            ("paid", "Paid · in 1 block")
        );
        assert_eq!(
            v.spend_words,
            "It can be spent from this wallet after 2 more blocks, about 20 minutes."
        );
        let v = view(&s, &[got(1, 20_000, 3)], 3, now).unwrap();
        assert_eq!(
            (v.state, v.state_words.as_str(), v.spend_words.as_str()),
            (
                "paid",
                "Paid · in 3 blocks",
                "It can be spent from this wallet now."
            )
        );
    }

    /// A payment in a block from before the sale started (another device's
    /// sale, or this address's earlier one) is not this sale's (review, M1).
    #[test]
    fn only_payments_from_the_sales_time_count() {
        let s = sale();
        let mut early = got(1, 15_557, 3);
        early.block_time = Some(START - BLOCK_TIME_SLACK_SECS - 1);
        assert_eq!(view(&s, &[early], 3, START + 60).unwrap().state, "waiting");
        early.block_time = Some(START - BLOCK_TIME_SLACK_SECS);
        assert_eq!(
            view(&s, &[early], 3, START + 60).unwrap().state,
            "paid",
            "within the slack"
        );
    }

    /// At a reused address, a payment of exactly an earlier sale's amount
    /// is that sale's, slow to confirm, not this one's (review, M-b).
    #[test]
    fn an_earlier_sales_amount_never_pays_a_reused_address() {
        let s = Sale {
            retired: vec![12_000],
            ..sale()
        };
        assert_eq!(
            view(&s, &[got(1, 12_000, 1)], 3, START + 60).unwrap().state,
            "waiting"
        );
        assert_eq!(
            view(&s, &[got(1, 15_557, 1)], 3, START + 60).unwrap().state,
            "paid"
        );
        // Too many kept, or a bad one: the entry isn't sound.
        assert!(!Sale {
            retired: vec![12_000; MAX_RETIRED + 1],
            ..sale()
        }
        .sound());
        assert!(!Sale {
            retired: vec![1],
            ..sale()
        }
        .sound());
    }

    #[test]
    fn the_hold_runs_out_but_a_late_payment_still_counts() {
        let mut s = sale();
        let later = s.created + HOLD_SECS;
        let v = view(&s, &[], 3, later).unwrap();
        assert_eq!((v.state, v.hold_left), ("expired", 0));
        // A payment slow to its block isn't a reason to charge twice.
        assert!(v
            .state_words
            .contains("If they already sent it, wait for its block"));
        assert_eq!(
            view(&s, &[got(1, 15_557, 1)], 3, later + 86_400)
                .unwrap()
                .state,
            "paid"
        );
        s.cancelled = true;
        assert_eq!(view(&s, &[], 3, later).unwrap().state, "cancelled");
        assert_eq!(
            view(&s, &[got(1, 15_557, 1)], 3, later).unwrap().state,
            "paid",
            "paid anyway"
        );
    }

    type Spoil = Box<dyn Fn(&mut Sale)>;

    /// A bad entry is dropped, never the rest; a file that can't be read
    /// is moved aside (review, M2, M3).
    #[test]
    fn the_kept_file_is_read_as_hostile_input() {
        let dir = tempfile::tempdir().unwrap();
        let good = Book {
            sales: vec![
                sale(),
                Sale {
                    id: 2,
                    index: 5,
                    ..sale()
                },
            ],
        };
        good.save(dir.path()).unwrap();
        assert_eq!(Book::load(dir.path()).unwrap(), good);
        let spoil: Vec<(&str, Spoil)> = vec![
            ("a bad address", Box::new(|s| s.address = "<script>".into())),
            (
                "asks for less than its dollars",
                Box::new(|s| s.units = 1_000),
            ),
            ("no price", Box::new(|s| s.price_micro = 0)),
            ("too large", Box::new(|s| s.cents = MAX_CENTS + 1)),
            ("an absurd time", Box::new(|s| s.created = 5)),
            ("an id past the end", Box::new(|s| s.id = u64::MAX)),
            ("an absurd index", Box::new(|s| s.index = u32::MAX)),
        ];
        for (why, f) in spoil {
            let mut bad = good.clone();
            f(&mut bad.sales[1]);
            std::fs::write(
                dir.path().join(KEYPAY_FILE),
                serde_json::to_vec(&bad).unwrap(),
            )
            .unwrap();
            assert_eq!(
                Book::load(dir.path()).unwrap().sales,
                [sale()],
                "{why}: only that one goes"
            );
        }
        // An entry of the wrong shape, or one written before a field
        // existed: only it is affected (review, low 3).
        let mut raw = serde_json::to_value(&good).unwrap();
        raw["sales"][1]["units"] = serde_json::json!("lots");
        raw["sales"][0]
            .as_object_mut()
            .unwrap()
            .remove("tip_at_start");
        std::fs::write(
            dir.path().join(KEYPAY_FILE),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();
        let read = Book::load(dir.path()).unwrap().sales;
        assert_eq!(read.len(), 1);
        assert_eq!((read[0].id, read[0].tip_at_start), (1, 0));
        // The same id twice: the first stays.
        let mut twice = good.clone();
        twice.sales[1].id = 1;
        std::fs::write(
            dir.path().join(KEYPAY_FILE),
            serde_json::to_vec(&twice).unwrap(),
        )
        .unwrap();
        assert_eq!(Book::load(dir.path()).unwrap().sales, [sale()]);
        // Not a sales record: moved aside under its time, kept for the
        // owner; a second one doesn't overwrite the first.
        std::fs::write(dir.path().join(KEYPAY_FILE), b"not json").unwrap();
        assert_eq!(Book::load(dir.path()).unwrap(), Book::default());
        assert!(!dir.path().join(KEYPAY_FILE).exists());
        let aside: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(KEYPAY_DAMAGED))
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read(aside[0].path()).unwrap(), b"not json");
        // Can't be read just now (a folder in its place stands for a file
        // another program holds): an error, never an empty record.
        std::fs::create_dir(dir.path().join(KEYPAY_FILE)).unwrap();
        assert!(Book::load(dir.path()).is_err());
    }

    /// Never-paid addresses come back after three days and as many blocks;
    /// at most MAX_UNPAID wait at once; room is made from paid sales only,
    /// of either coin (review, H1, H2, L1, H-a, M-b).
    #[test]
    fn unpaid_addresses_are_reused_and_capped() {
        let now = START + REUSE_AFTER_SECS;
        let synced = 100 + PayCoin::Btc.reuse_blocks();
        let mut book = Book {
            sales: (1..=MAX_UNPAID as u64)
                .map(|id| Sale {
                    id,
                    index: id as u32,
                    created: now - id,
                    ..sale()
                })
                .collect(),
        };
        let mut unpaid = vec![false; MAX_UNPAID];
        // All waiting, none old enough: no new address.
        assert!(choose_slot(&mut book, PayCoin::Btc, &mut unpaid, now, synced, 20_000).is_err());
        // A litecoin sale isn't held up by bitcoin's.
        assert_eq!(
            choose_slot(&mut book, PayCoin::Ltc, &mut unpaid, now, synced, 20_000),
            Ok(Slot::Fresh)
        );
        // One ended three days ago: its address is reused, once the wallet
        // has synced that many blocks past it too.
        book.sales[4].created = now - REUSE_AFTER_SECS;
        assert!(choose_slot(
            &mut book,
            PayCoin::Btc,
            &mut unpaid,
            now,
            synced - 1,
            20_000
        )
        .is_err());
        assert_eq!(
            choose_slot(&mut book, PayCoin::Btc, &mut unpaid, now, synced, 20_000),
            Ok(Slot::Reuse(4))
        );
        // Never where the same amount was asked before: its payment there
        // wouldn't count (review, low 1).
        assert_ne!(
            choose_slot(
                &mut book,
                PayCoin::Btc,
                &mut unpaid,
                now,
                synced,
                sale().units
            ),
            Ok(Slot::Reuse(4))
        );
        book.sales[4].retired = vec![30_000];
        assert_ne!(
            choose_slot(&mut book, PayCoin::Btc, &mut unpaid, now, synced, 30_000),
            Ok(Slot::Reuse(4))
        );
        book.sales[4].retired.clear();
        // Paid ones are never reused, and don't count as waiting.
        let mut paid = unpaid.clone();
        paid[4] = true;
        assert_eq!(
            choose_slot(&mut book, PayCoin::Btc, &mut paid, now, synced, 20_000),
            Ok(Slot::Fresh)
        );

        // A full book makes room from paid sales only: a litecoin charge
        // never drops bitcoin's unpaid sales (review, H-a).
        let mut full = Book {
            sales: (1..=MAX_SALES as u64)
                .map(|id| Sale {
                    id,
                    created: now - id,
                    ..sale()
                })
                .collect(),
        };
        let mut paid = vec![false; MAX_SALES];
        assert!(
            choose_slot(&mut full, PayCoin::Ltc, &mut paid, now, synced, 20_000).is_err(),
            "nothing paid: nothing goes"
        );
        assert_eq!(full.sales.len(), MAX_SALES);
        paid[MAX_SALES - 3] = true;
        paid[MAX_SALES - 2] = true;
        assert_eq!(
            choose_slot(&mut full, PayCoin::Ltc, &mut paid, now, synced, 20_000),
            Ok(Slot::Fresh)
        );
        assert_eq!(
            (full.sales.len(), paid.len()),
            (MAX_SALES - 1, MAX_SALES - 1)
        );
        assert!(
            full.sales.iter().all(|s| s.id != MAX_SALES as u64 - 1),
            "the oldest paid went"
        );
        assert!(
            full.sales.iter().any(|s| s.id == MAX_SALES as u64),
            "the oldest unpaid stays"
        );
    }
}
