//! The self-custody swap board in the app (`keystead_wire::offer`,
//! `docs/design/self-custody-swap-ui.md`): posting an offer, the board of
//! other people's, accepting one, and the maker's confirm, which starts the
//! swap that `swaps.rs` then runs.
//!
//! - **Posting** pays the posting fee to the dev fund (an ordinary payment,
//!   approved like any other) with the offer key's commitment, waits for it
//!   to be in a block, then publishes the offer. Posting locks nothing.
//!   One live offer per wallet, the wallet's own rule (nobody else can
//!   check it: each offer has a key of its own).
//! - **The maker's wallet** says "still here" every `PRESENCE_SECS` while
//!   its offer is live, and lists the accepts it gets. The maker confirms
//!   one within `CONFIRM_SECS`: its heights are checked against this
//!   wallet's own tips, then the swap starts (and the maker locks first),
//!   and "taken" is posted so other takers stop waiting.
//! - **Accepting** fills the swap's terms from the offer (no copy-paste),
//!   starts the swap as taker (approved; nothing is locked until the
//!   maker's lock is final), and posts the accept. If the maker goes with
//!   someone else, or withdraws, the swap ends with nothing locked.
//! - **The board** shows an offer only once its fee checks out on chain, in
//!   a block that stands; offers whose maker isn't online can't be
//!   accepted (a maker must be running to lock).
//!
//! Offer keys are kept in the sealed swap records (`swaps.sealed`) and sign
//! only board messages: nothing they sign moves coins.

use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use keystead_chat_sync::swap_board::{post_to_relays, AcceptView, OfferView, SwapBoard};
use keystead_chat_sync::tcp::TcpConnector;
use keystead_common::Amount;
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::wallet::pays_offer_fee;
use keystead_wire::offer::{
    self, default_fee, fee_commitment, Accept, Body, Coin, Draft, Offer, SwapMessage, CONFIRM_SECS,
    KSTD_BLOCK_SECS, MAX_OFFER_SECS, PRESENCE_SECS,
};
use serde::{Deserialize, Serialize};

use crate::btc::btc_text;
use crate::channels::unavailable;
use crate::chat::policy;
use crate::swaps::{in_words, Asset, SwapItem, SwapTerms};
use crate::{say, AppCore, Approval, Approver, UserError};

/// The board is read again at most this often (posting, accepting and
/// confirming read at once).
pub const READ_SECS: u64 = 20;
/// The first lock lasts this long and the second half of it (ADR 0088
/// #12): 24 and 12 hours, in each chain's blocks.
const FIRST_SECS: u64 = 24 * 60 * 60;
// 11 hours, not 12 (review of 0.1.8): `start_swap` measures the first
// lock's window from the maker's own tip at confirm, so a block or two
// arriving between accept and confirm must not push the second lock past
// half the first. 2 hours of headroom.
const SECOND_SECS: u64 = 11 * 60 * 60;
/// How far a taker's BTC height may be from the maker's own reckoning:
/// light clients' tips lag by a block or two.
const BTC_HEIGHT_SLACK: u64 = 3;
/// The same for LTC: its blocks come four times as often, so the same
/// half hour or so of lag is 12 of them.
const LTC_HEIGHT_SLACK: u64 = 12;
/// A taker gives up waiting for the maker's lock after the confirm window
/// and this much more for the lock to reach a block.
// 110 minutes: with the confirm window, 2 hours, so a taker waiting on a
// Bitcoin lock waits 12 blocks, not 4 (review of 0.1.8: Bitcoin's blocks
// come in bursts and gaps).
const LOCK_GRACE_SECS: u64 = 110 * 60;

/// Fee checks a refresh runs at most (each may download a block in light
/// mode).
const FEE_CHECKS_PER_REFRESH: usize = 20;
/// A fee whose block isn't known yet, or isn't deep yet, is checked again
/// after this long.
const FEE_RETRY_SECS: u64 = if cfg!(test) { 0 } else { 60 };
/// A fee block this many past this wallet's tip is a wallet behind; more is
/// junk.
const FEE_AHEAD_BLOCKS: u64 = 10;
/// A fee counts for good once its block is this deep (regtest: at once).
const FEE_SETTLED_DEPTH: u64 = 3;

/// What checking an offer's fee on chain found.
enum FeeCheck {
    Paid {
        settled: bool,
    },
    /// Not paid: for good only once that is settled (swap review S-6), so a
    /// wallet that is behind, or a block that may still be reorganised,
    /// never strikes a real offer off for the session.
    NotPaid {
        settled: bool,
    },
    Unknown,
}

/// Why an accept whose swap key is on another accept too can't be confirmed.
const COPIED: &str = "Someone copied this accept, so it can't be told apart from the real one. \
     Wait for another.";

/// A fee height far past the tip is checked again after this long: it is
/// junk, or this wallet is far behind (S-6).
const FEE_AHEAD_RETRY_SECS: u64 = if cfg!(test) { 0 } else { 600 };

/// A fee check as kept: final either way, shown but checked again (paid,
/// not deep yet), or to try again from a time (its block wasn't there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checked {
    Final(bool),
    Shown(u64),
    Retry(u64),
}

/// An offer key, sealed with the swap records. Never printed.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(crate) struct OfferKey(String);

impl std::fmt::Debug for OfferKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OfferKey(..)")
    }
}

impl OfferKey {
    fn new() -> Result<OfferKey, UserError> {
        let mut secret = zeroize::Zeroizing::new([0u8; 32]);
        getrandom::getrandom(secret.as_mut()).map_err(say)?;
        Ok(OfferKey(hex::encode(&secret[..])))
    }

    fn signing(&self) -> Result<SigningKey, UserError> {
        let bytes = zeroize::Zeroizing::new(hex::decode(&self.0).map_err(say)?);
        let secret: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| "damaged offer record".to_string())?;
        Ok(SigningKey::from_bytes(&secret))
    }
}

/// This wallet's own offer, sealed with the swap records.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct OfferRecord {
    /// The swap counter its swap key and secret come from.
    pub(crate) counter: u32,
    key: OfferKey,
    maker_gives_kstd: bool,
    /// "btc" or "ltc".
    coin: String,
    kstd_amount: u64,
    coin_amount: u64,
    maker_window: u32,
    taker_window: u32,
    expires: u64,
    created: u64,
    /// The posting fee paid, in KSTD base units, and its transaction.
    fee: u64,
    fee_txid: String,
    fee_height: Option<u64>,
    /// The offer's own time, fixed before it is first published: signing
    /// is deterministic, so a retry sends the very same offer (same ID).
    #[serde(default)]
    offer_time: Option<u64>,
    /// The offer's ID once published.
    id: Option<String>,
    /// "paying" (fee sent, not in a block yet), "posted", "started" (a swap
    /// began from it), "withdrawn" or "expired".
    pub(crate) state: String,
    problem: Option<String>,
}

impl OfferRecord {
    /// Live: paying or posted, before it expires.
    pub(crate) fn live(&self, now: u64) -> bool {
        matches!(self.state.as_str(), "paying" | "posted") && now < self.expires
    }

    fn coin(&self) -> Coin {
        if self.coin == "ltc" {
            Coin::Ltc
        } else {
            Coin::Btc
        }
    }
}

/// An accept this wallet posted as taker, until its swap starts or ends.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct AcceptRecord {
    offer: String,
    accept: String,
    pub(crate) counter: u32,
    at: u64,
}

/// What a wallet posts, from the "Post an offer" form. Amounts are decimal
/// text.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OfferDraft {
    /// The maker gives KSTD (else gets it).
    pub sell_kstd: bool,
    /// "btc" or "ltc".
    pub coin: String,
    pub kstd_amount: String,
    pub coin_amount: String,
    /// Hours it stays live, 1 to 168.
    pub hours: u32,
}

/// One offer as the board shows it, from the viewer's side (they would be
/// the taker).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapOfferItem {
    /// Its ID, in hex: what an accept names.
    pub id: String,
    /// "BTC" or "LTC".
    pub coin: &'static str,
    /// The maker sells KSTD (the viewer would buy it).
    pub maker_gives_kstd: bool,
    pub you_get: &'static str,
    pub you_get_amount: String,
    pub you_pay: &'static str,
    pub you_pay_amount: String,
    /// "1 KSTD = 0.0000214 BTC".
    pub rate: String,
    /// "in 2 days".
    pub expires: String,
    pub expires_at: u64,
    /// The first 12 hex characters of the offer's key.
    pub maker: String,
    /// Heard from in the last few minutes.
    pub online: bool,
    /// This wallet's own offer.
    pub mine: bool,
    pub can_accept: bool,
    /// Why it can't be accepted now, in plain words.
    pub why_not: Option<String>,
}

/// An accept of this wallet's offer, for the maker's confirm.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OfferAcceptItem {
    pub id: String,
    pub at: u64,
    /// "in 8 minutes": when it lapses unconfirmed.
    pub lapses: String,
    /// Its terms check out against this wallet's own reckoning.
    pub ok: bool,
    pub why_not: Option<String>,
}

/// This wallet's own offer.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MyOffer {
    /// "paying", "posted", "started", "withdrawn" or "expired".
    pub state: String,
    /// Where it stands, in plain words.
    pub status: String,
    pub offer: Option<SwapOfferItem>,
    pub accepts: Vec<OfferAcceptItem>,
    pub problem: Option<String>,
}

/// The board as the Swap screen shows it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapBoardView {
    /// Posting and accepting work here.
    pub available: bool,
    /// Why not, in plain words.
    pub note: Option<String>,
    /// What's wrong right now (the relays aren't answering).
    pub problem: Option<String>,
    /// The posting fee in force, in KSTD ("0.01").
    pub fee: String,
    pub offers: Vec<SwapOfferItem>,
    pub mine: Option<MyOffer>,
}

/// The board's state for this run of the app.
pub(crate) struct OfferBoard {
    board: SwapBoard<TcpConnector>,
    read_at: Option<u64>,
    /// Each offer's fee check, while the offer is on the board.
    fee_checks: BTreeMap<[u8; 32], Checked>,
    problem: Option<String>,
    /// When this wallet last said it was still there.
    present_at: u64,
}

impl OfferBoard {
    pub(crate) fn new(network: Network, magic: [u8; 4]) -> Self {
        OfferBoard {
            board: SwapBoard::new(TcpConnector::new(magic, policy(network)), network),
            read_at: None,
            fee_checks: BTreeMap::new(),
            problem: None,
            present_at: 0,
        }
    }

    fn read(&mut self, relays: &[String], now: u64, force: bool) {
        let due = self
            .read_at
            .is_none_or(|at| force || now < at || now >= at.saturating_add(READ_SECS));
        if !due {
            return;
        }
        let report = self.board.read(relays, now);
        self.read_at = Some(now);
        self.problem = (report.read_from == 0 && !report.problems.is_empty())
            .then(|| "The swap board's relays aren't answering right now.".to_string());
    }
}

// ---- Pure helpers ------------------------------------------------------

fn coin_from(text: &str) -> Result<Coin, UserError> {
    match text {
        "btc" => Ok(Coin::Btc),
        "ltc" => Ok(Coin::Ltc),
        _ => Err("Swaps are for Bitcoin or Litecoin.".into()),
    }
}

fn coin_ticker(coin: Coin) -> &'static str {
    match coin {
        Coin::Btc => "BTC",
        Coin::Ltc => "LTC",
    }
}

fn coin_name(coin: Coin) -> &'static str {
    match coin {
        Coin::Btc => "Bitcoin",
        Coin::Ltc => "Litecoin",
    }
}

/// The swap engine's asset for `coin`: KSTD<->BTC and KSTD<->LTC.
fn coin_asset(coin: Coin) -> Result<Asset, UserError> {
    match coin {
        Coin::Btc => Ok(Asset::Btc),
        Coin::Ltc => Ok(Asset::Ltc),
    }
}

/// How many blocks a coin lock's height in an accept may be off by.
fn height_slack(coin: Coin) -> u64 {
    match coin {
        Coin::Btc => BTC_HEIGHT_SLACK,
        Coin::Ltc => LTC_HEIGHT_SLACK,
    }
}

fn blocks(secs: u64, block_secs: u64) -> u32 {
    u32::try_from(secs / block_secs).unwrap_or(u32::MAX)
}

/// The standard windows for an offer: 24 hours for the first lock (the
/// maker's, on the chain of what the maker gives) and 11 for the second,
/// each in its own chain's blocks.
pub(crate) fn windows(maker_gives_kstd: bool, coin: Coin) -> (u32, u32) {
    if maker_gives_kstd {
        (
            blocks(FIRST_SECS, KSTD_BLOCK_SECS),
            blocks(SECOND_SECS, coin.block_secs()),
        )
    } else {
        (
            blocks(FIRST_SECS, coin.block_secs()),
            blocks(SECOND_SECS, KSTD_BLOCK_SECS),
        )
    }
}

/// The two locks' timeouts for a swap taken from `offer` now, as
/// `SwapTerms` has them: a KSTD lock's wait in blocks, a coin lock's
/// absolute height from `coin_tip`. (maker's, taker's).
pub(crate) fn timeouts(offer: &Offer, coin_tip: u32) -> (u32, u32) {
    let abs = |window: u32| coin_tip.saturating_add(window);
    if offer.maker_gives_kstd {
        (offer.maker_window, abs(offer.taker_window))
    } else {
        (abs(offer.maker_window), offer.taker_window)
    }
}

/// Whether an accept's timeouts are the ones the maker would work out now
/// from `coin_tip`: the KSTD lock's exactly, the coin lock's within a few
/// blocks (light clients' tips lag): 3 on Bitcoin, 12 on Litecoin.
/// Swap review S-5: an accept carries the taker's swap key but nothing
/// proves its author holds it, so anyone can copy an honest accept under
/// their own author key. A swap key on more than one accept means one of
/// them is a copy, and the maker can't tell which: none of them is
/// confirmed. (The honest taker's own copy-free accept still can't be told
/// apart from a hostile relay's, see open decision #80.)
// DECISION #80: option (b), refuse duplicated keys; (a), a signature by
// the swap key in the accept, is the full fix and changes the wire format.
pub(crate) fn key_is_copied(accepts: &[AcceptView], accept: &AcceptView) -> bool {
    accepts
        .iter()
        .filter(|a| a.accept.taker_key == accept.accept.taker_key)
        .count()
        > 1
}

pub(crate) fn accept_fits(offer: &Offer, accept: &Accept, coin_tip: u32) -> Result<(), UserError> {
    let (maker, taker) = timeouts(offer, coin_tip);
    let slack = height_slack(offer.coin);
    let near = |got: u32, want: u32| u64::from(got.abs_diff(want)) <= slack;
    let fits = if offer.maker_gives_kstd {
        accept.maker_timeout == maker && near(accept.taker_timeout, taker)
    } else {
        near(accept.maker_timeout, maker) && accept.taker_timeout == taker
    };
    if !fits {
        return Err(
            "This accept's lock times don't match the offer. It can't be confirmed.".into(),
        );
    }
    // The rule `start_swap` holds the swap to, measured as it measures it
    // (coin heights from this wallet's own tip), so an accept shown as fine
    // is one the confirm takes (review of 0.1.8).
    let coin_secs = offer.coin.block_secs();
    let coin_window = |height: u32| u64::from(height.saturating_sub(coin_tip)) * coin_secs;
    let (first_secs, second_secs) = if offer.maker_gives_kstd {
        (
            u64::from(accept.maker_timeout) * KSTD_BLOCK_SECS,
            coin_window(accept.taker_timeout),
        )
    } else {
        (
            coin_window(accept.maker_timeout),
            u64::from(accept.taker_timeout) * KSTD_BLOCK_SECS,
        )
    };
    if second_secs == 0 || second_secs.saturating_mul(2) > first_secs {
        return Err("This accept's lock times no longer leave the second lock half the first. It can't be confirmed.".into());
    }
    Ok(())
}

/// "1 KSTD = 0.00002140 BTC", from the offer's amounts (integer math).
pub(crate) fn rate_text(kstd_amount: u64, coin_amount: u64, coin: Coin) -> String {
    let per = u128::from(coin_amount) * 100_000_000 / u128::from(kstd_amount.max(1));
    let per = u64::try_from(per).unwrap_or(u64::MAX);
    format!("1 KSTD = {} {}", btc_text(per), coin_ticker(coin))
}

fn amount_units(text: &str, what: &str) -> Result<u64, UserError> {
    Amount::parse_kstd(text.trim())
        .filter(|a| !a.is_zero())
        .map(Amount::units)
        .filter(|u| *u <= offer::MAX_AMOUNT)
        .ok_or_else(|| format!("Enter the {what} amount as a number above zero."))
}

fn id_from(text: &str) -> Result<[u8; 32], UserError> {
    hex::decode(text.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .ok_or_else(|| "That offer isn't on the board.".to_string())
}

/// One offer for the board, from the viewer's side.
fn item(view: &OfferView, now: u64, mine: bool, why_not: Option<String>) -> SwapOfferItem {
    let o = &view.offer;
    let coin = coin_ticker(o.coin);
    let kstd = Amount::from_units(o.kstd_amount).to_kstd_string();
    let other = btc_text(o.coin_amount);
    let (you_get, you_get_amount, you_pay, you_pay_amount) = if o.maker_gives_kstd {
        ("KSTD", kstd, coin, other)
    } else {
        (coin, other, "KSTD", kstd)
    };
    let online = view.online(now);
    let why_not = why_not
        .or_else(|| mine.then(|| "This is your own offer.".to_string()))
        .or_else(|| {
            (!online).then(|| {
                "Its maker's wallet isn't online, so the swap couldn't start. Try again later."
                    .to_string()
            })
        });
    SwapOfferItem {
        id: hex::encode(view.id),
        coin,
        maker_gives_kstd: o.maker_gives_kstd,
        you_get,
        you_get_amount,
        you_pay,
        you_pay_amount,
        rate: rate_text(o.kstd_amount, o.coin_amount, o.coin),
        expires: in_words(now, o.expires),
        expires_at: o.expires,
        maker: hex::encode(view.author)[..12].to_string(),
        online,
        mine,
        can_accept: why_not.is_none(),
        why_not,
    }
}

// ---- The app's side ----------------------------------------------------

impl AppCore {
    /// Why the board can't be used here, in plain words, or None.
    fn board_off(&self, relays: &[String]) -> Option<String> {
        if !crate::swaps_open(self.network) {
            return Some(crate::SWAPS_CLOSED.into());
        }
        // In the board's own words: the channels' messages spoke of
        // "the channels" here (0.1.8 walkthrough).
        unavailable(self.network, relays).map(|_| {
            if relays.is_empty() {
                "Choose your chat relays first, in Chat: the swap board is read through them."
                    .to_string()
            } else {
                "The swap board opens on this network once the team's signing key is in the app."
                    .to_string()
            }
        })
    }

    /// Runs `action` on the board, read from the relays first when due (or
    /// now, when `force`d). The board's lock is the only one held.
    pub(crate) fn with_board<T>(
        &self,
        force: bool,
        action: impl FnOnce(&mut OfferBoard, &[String], u64) -> T,
    ) -> T {
        let relays = self.channel_relays();
        let now = unix_now();
        let mut board = lock(&self.offer_board);
        let board = board.get_or_insert_with(|| OfferBoard::new(self.network, self.params.magic));
        if self.board_off(&relays).is_none() {
            board.read(&relays, now, force);
        }
        action(board, &relays, now)
    }

    /// Posts `message` to the relays with no lock held: each relay's stamp
    /// takes seconds (more in a debug build), and the board's lock held
    /// meanwhile would stall every refresh of the Swap screen, and every
    /// other post, until it was done (seen in the 0.1.8 walkthrough). Then
    /// the board takes it in at once.
    /// Tests: the accepts of the first offer on this wallet's board.
    #[cfg(test)]
    pub(crate) fn first_offer_accepts(&self) -> Vec<AcceptView> {
        self.with_board(true, |b, _, now| {
            let offers = b.board.board().offers(now);
            offers
                .first()
                .map(|o| b.board.board().accepts(&o.id).to_vec())
                .unwrap_or_default()
        })
    }

    pub(crate) fn publish_swap_message(&self, message: &SwapMessage) -> Result<(), UserError> {
        let relays = self.channel_relays();
        let now = unix_now();
        let mut connector = TcpConnector::new(self.params.magic, policy(self.network));
        let (held, _problems) = post_to_relays(&mut connector, self.network, &relays, message, now);
        if held.is_empty() {
            return Err(
                "Your relays didn't take it. Check your connection, then try again.".into(),
            );
        }
        let mut board = lock(&self.offer_board);
        board
            .get_or_insert_with(|| OfferBoard::new(self.network, self.params.magic))
            .board
            .take_own(message, unix_now());
        Ok(())
    }

    /// This wallet's offer and accept records (the swap records' copies).
    fn offer_records(&self) -> (Option<OfferRecord>, Vec<AcceptRecord>) {
        lock(&self.swaps)
            .as_ref()
            .map_or((None, Vec::new()), |book| {
                (book.offer.clone(), book.accepts.clone())
            })
    }

    /// Changes the sealed offer record with `change`, and saves.
    fn change_offer(&self, change: impl FnOnce(&mut Option<OfferRecord>)) -> Result<(), UserError> {
        self.with_wallet(|active| {
            let mut swaps = lock(&self.swaps);
            let book = swaps.as_mut().ok_or("The swap records aren't open.")?;
            change(&mut book.offer);
            let copy = book.clone();
            self.save_book(&active.wallet, &copy)
        })
    }

    /// Whether `view`'s posting fee checks out on chain, at the fee in
    /// force at its block's time (which the poster can't choose).
    fn check_offer_fee(&self, view: &OfferView, tip: u64) -> FeeCheck {
        let o = &view.offer;
        // A height past the tip: a few blocks is a wallet behind; more is
        // junk, refused outright (review of 0.1.8: unknowable heights used
        // to be checked again every refresh).
        if o.fee_height > tip {
            return if o.fee_height > tip.saturating_add(FEE_AHEAD_BLOCKS) {
                // Junk, or a wallet far behind: never final from here.
                FeeCheck::NotPaid { settled: false }
            } else {
                FeeCheck::Unknown
            };
        }
        let depth = tip.saturating_sub(o.fee_height).saturating_add(1);
        let settled = depth >= FEE_SETTLED_DEPTH || self.network == Network::Regtest;
        let found = self.with_source(|source| {
            let hash = source.block_hash(o.fee_height).ok()??;
            if source.body_voided(&hash).ok()? {
                return Some(None);
            }
            let block = source.block(&hash).ok()??;
            let tx = block
                .txs
                .into_iter()
                .find(|tx| tx.txid().0 == o.fee_txid && !tx.is_coinbase());
            Some(tx.map(|tx| (tx, block.header.time)))
        });
        let (tx, block_time) = match found {
            None => return FeeCheck::Unknown,
            Some(None) => return FeeCheck::NotPaid { settled },
            Some(Some(found)) => found,
        };
        let fee = self.with_board(false, |b, _, _| {
            b.board
                .board()
                .fee_at(block_time, default_fee(self.network))
        });
        let commitment = fee_commitment(self.network, &view.author);
        if !pays_offer_fee(
            &tx,
            self.params.dev_fund_lock,
            &commitment,
            Amount::from_units(fee),
        ) {
            return FeeCheck::NotPaid { settled };
        }
        FeeCheck::Paid { settled }
    }

    /// The offers whose fee checks out (checking new ones, at most a few a
    /// call so a flood can't stall the screen), with the board's state.
    fn checked_offers(&self, force: bool) -> (Vec<OfferView>, Option<String>, u64) {
        let (views, problem, fee_now, now) = self.with_board(force, |b, _, now| {
            let views = b.board.board().offers(now);
            // Only offers still on the board keep a cached check.
            let live: std::collections::BTreeSet<[u8; 32]> = views.iter().map(|v| v.id).collect();
            b.fee_checks.retain(|id, _| live.contains(id));
            let views: Vec<(OfferView, Option<Checked>)> = views
                .into_iter()
                .map(|v| {
                    let known = b.fee_checks.get(&v.id).copied();
                    (v, known)
                })
                .collect();
            let fee = b.board.board().fee(default_fee(self.network));
            (views, b.problem.clone(), fee, now)
        });
        let tip = self.chain_tip().map_or(0, |(height, _, _)| height);
        // Newest first: junk that arrived early can't spend the budget on
        // every refresh and keep later offers unchecked (review of 0.1.8).
        let mut budget = FEE_CHECKS_PER_REFRESH;
        let mut results: BTreeMap<[u8; 32], Checked> = BTreeMap::new();
        for (view, known) in views.iter().rev() {
            let due = match known {
                Some(Checked::Final(_)) => false,
                Some(Checked::Retry(at) | Checked::Shown(at)) => *at <= now,
                None => true,
            };
            if !due || budget == 0 {
                continue;
            }
            budget -= 1;
            let result = match self.check_offer_fee(view, tip) {
                FeeCheck::Paid { settled: true } => Checked::Final(true),
                // Paid, not deep yet: shown, checked again later (a block
                // can still be reorganised away or voided).
                FeeCheck::Paid { settled: false } => {
                    Checked::Shown(now.saturating_add(FEE_RETRY_SECS))
                }
                FeeCheck::NotPaid { settled: true } => Checked::Final(false),
                FeeCheck::NotPaid { settled: false } if view.offer.fee_height > tip => {
                    Checked::Retry(now.saturating_add(FEE_AHEAD_RETRY_SECS))
                }
                FeeCheck::NotPaid { settled: false } | FeeCheck::Unknown => {
                    Checked::Retry(now.saturating_add(FEE_RETRY_SECS))
                }
            };
            results.insert(view.id, result);
        }
        let mut checked = Vec::new();
        let mut paid = Vec::new();
        for (view, known) in views {
            let state = results.get(&view.id).copied().or(known);
            if matches!(state, Some(Checked::Final(true) | Checked::Shown(_))) {
                paid.push(view.id);
                checked.push(view);
            }
        }
        self.with_board(false, |b, _, _| {
            for (id, result) in results {
                b.fee_checks.insert(id, result);
            }
            for id in &paid {
                b.board.board_mut().mark_paid(id);
            }
        });
        (checked, problem, fee_now)
    }

    /// The swap board for the Swap screen: live offers whose fee checks
    /// out, and this wallet's own offer.
    pub fn swap_board(&self) -> Result<SwapBoardView, UserError> {
        let relays = self.channel_relays();
        let note = self.board_off(&relays);
        let (offers, problem, fee) = if note.is_none() {
            self.checked_offers(false)
        } else {
            (Vec::new(), None, default_fee(self.network))
        };
        let now = unix_now();
        let (mine, _) = self.offer_records();
        let my_author = mine
            .as_ref()
            .and_then(|r| r.key.signing().ok())
            .map(|k| k.verifying_key().to_bytes());
        // An offer this wallet can't take, said up front: its coin is off
        // here, or it would have this wallet give BTC or LTC as the taker
        // off regtest (swap review S-1, M-1). Own offers: the coin only.
        let why_not = |o: &Offer, own: bool| {
            coin_asset(o.coin)
                .and_then(|coin| {
                    if own {
                        return self.coin_gate(coin);
                    }
                    let taker_gives = if o.maker_gives_kstd {
                        coin
                    } else {
                        Asset::Kstd
                    };
                    self.swap_gate(coin, false, taker_gives)
                })
                .err()
        };
        let items: Vec<SwapOfferItem> = offers
            .iter()
            .map(|v| {
                let own = Some(v.author) == my_author;
                item(v, now, own, why_not(&v.offer, own))
            })
            .collect();
        let mine = mine.map(|r| self.my_offer(&r, &items, now));
        Ok(SwapBoardView {
            available: note.is_none(),
            note,
            problem,
            fee: Amount::from_units(fee).to_kstd_string(),
            offers: items,
            mine,
        })
    }

    fn my_offer(&self, r: &OfferRecord, items: &[SwapOfferItem], now: u64) -> MyOffer {
        let offer =
            r.id.as_ref()
                .and_then(|id| items.iter().find(|i| &i.id == id).cloned());
        let state = if r.state == "posted" && now >= r.expires {
            "expired".to_string()
        } else {
            r.state.clone()
        };
        let status = match state.as_str() {
            "paying" => "Paying the posting fee. Your offer goes on the board once it's in a block (about a minute).".to_string(),
            "posted" if offer.is_some() => format!("On the board. It ends {}. Keep Keystead open so people can take it.", in_words(now, r.expires)),
            "posted" => "Posted. Waiting for the board to show it.".to_string(),
            "started" => "Someone took it and the swap has started: see it in your swaps below.".to_string(),
            "withdrawn" => "You took it off the board.".to_string(),
            _ => "It ended without being taken.".to_string(),
        };
        let accepts = if state == "posted" {
            self.offer_accepts(r, now)
        } else {
            Vec::new()
        };
        MyOffer {
            state,
            status,
            offer,
            accepts,
            problem: r.problem.clone(),
        }
    }

    /// The accepts of this wallet's posted offer, newest first, each with
    /// whether it can be confirmed now.
    fn offer_accepts(&self, r: &OfferRecord, now: u64) -> Vec<OfferAcceptItem> {
        let Some(id) = r.id.as_deref().and_then(|id| id_from(id).ok()) else {
            return Vec::new();
        };
        let offer = self.with_board(false, |b, _, _| b.board.board().offer(&id));
        let Some(offer) = offer else {
            return Vec::new();
        };
        let coin = offer.offer.coin;
        let coin_tip = coin_asset(coin).and_then(|a| self.coin_tip(a)).ok();
        let accepts = self.with_board(false, |b, _, _| b.board.board().accepts(&id).to_vec());
        let mut list: Vec<OfferAcceptItem> = accepts
            .iter()
            .filter(|a| a.time.saturating_add(CONFIRM_SECS) > now)
            .map(|a| {
                let why_not = match coin_tip {
                    _ if key_is_copied(&accepts, a) => Some(COPIED.to_string()),
                    Some(tip) => accept_fits(&offer.offer, &a.accept, tip).err(),
                    None => Some(format!(
                        "{} isn't open, so this can't be checked.",
                        coin_name(coin)
                    )),
                };
                OfferAcceptItem {
                    id: hex::encode(a.id),
                    at: a.time,
                    lapses: in_words(now, a.time.saturating_add(CONFIRM_SECS)),
                    ok: why_not.is_none(),
                    why_not,
                }
            })
            .collect();
        list.reverse();
        list
    }

    /// Posts a swap offer: pays the posting fee (approved through
    /// `approver`), and the offer goes on the board once that payment is in
    /// a block. Locks nothing. One live offer per wallet.
    pub fn post_swap_offer(
        &self,
        approver: &dyn Approver,
        draft: OfferDraft,
    ) -> Result<MyOffer, UserError> {
        let relays = self.channel_relays();
        if let Some(why) = self.board_off(&relays) {
            return Err(why);
        }
        let coin = coin_from(&draft.coin)?;
        // The coin's own side must be on: Bitcoin for a BTC offer, Litecoin
        // for an LTC one (not both).
        self.coin_gate(coin_asset(coin)?)?;
        self.ready_to_send()?;
        let now = unix_now();
        let (mine, _) = self.offer_records();
        if mine.as_ref().is_some_and(|r| r.live(now)) {
            return Err(
                "You already have an offer up. Take it off the board first: one offer at a time."
                    .into(),
            );
        }
        let kstd_amount = amount_units(&draft.kstd_amount, "KSTD")?;
        let coin_amount = amount_units(&draft.coin_amount, coin_ticker(coin))?;
        if !(1..=168).contains(&draft.hours) {
            return Err("An offer can stay up from 1 hour to 1 week.".into());
        }
        let expires = now
            .saturating_add(u64::from(draft.hours) * 3_600)
            .min(now + MAX_OFFER_SECS);
        let (maker_window, taker_window) = windows(draft.sell_kstd, coin);
        let keys = self.reserve_swap_keys()?;
        // Held by the offer from now on, not by this session: never handed
        // to another swap (`reserve_swap_keys` skips an offer's counter).
        lock(&self.reserved_counters).remove(&keys.counter);
        let key = OfferKey::new()?;
        let author = key.signing()?.verifying_key().to_bytes();
        let (_, _, fee) = self.checked_offers(true);
        let fee_text = Amount::from_units(fee).to_kstd_string();
        let (give, get) = if draft.sell_kstd {
            (
                format!("{} KSTD", Amount::from_units(kstd_amount).to_kstd_string()),
                format!("{} {}", btc_text(coin_amount), coin_ticker(coin)),
            )
        } else {
            (
                format!("{} {}", btc_text(coin_amount), coin_ticker(coin)),
                format!("{} KSTD", Amount::from_units(kstd_amount).to_kstd_string()),
            )
        };
        let approval = Approval {
            title: "Post this swap offer".into(),
            message: [
                format!("Offer {give} for {get}, on the public swap board, for {} hours.", draft.hours),
                format!("Posting costs {fee_text} KSTD, paid to the Keystead dev fund. It isn't refunded."),
                "Posting locks nothing. When someone accepts, you confirm before anything is locked.".into(),
                "Keep Keystead open while your offer is up: people can only take it while your wallet is online.".into(),
            ]
            .join("\n\n"),
            accept: "Pay and post".into(),
        };
        if !self.ask(approver, &approval)? {
            return Err("You didn't approve it, so nothing was posted.".into());
        }
        let commitment = fee_commitment(self.network, &author);
        let txid = self.with_wallet(|active| {
            let prepared = active
                .wallet
                .prepare_offer_fee(&commitment, Amount::from_units(fee))
                .map_err(say)?;
            self.with_source(|source| active.wallet.send(prepared, source))
                .map_err(say)
        })?;
        let record = OfferRecord {
            counter: keys.counter,
            key,
            maker_gives_kstd: draft.sell_kstd,
            coin: draft.coin.clone(),
            kstd_amount,
            coin_amount,
            maker_window,
            taker_window,
            expires,
            created: now,
            fee,
            fee_txid: txid.to_string(),
            fee_height: None,
            offer_time: None,
            id: None,
            state: "paying".into(),
            problem: None,
        };
        let copy = record.clone();
        self.with_wallet(|active| {
            let mut swaps = lock(&self.swaps);
            let book = swaps.as_mut().ok_or("The swap records aren't open.")?;
            // The last offer's key and hash were public: its counter is
            // never used for another swap (review of 0.1.8, ADR 0115 #3).
            if let Some(old) = book.offer.take() {
                book.retired_counters.insert(old.counter);
            }
            book.offer = Some(copy);
            let saved = book.clone();
            self.save_book(&active.wallet, &saved)
        })?;
        self.activity.push("A swap offer's posting fee was paid");
        let items = Vec::new();
        Ok(self.my_offer(&record, &items, now))
    }

    /// Takes this wallet's offer off the board.
    pub fn withdraw_swap_offer(&self) -> Result<(), UserError> {
        let (mine, _) = self.offer_records();
        let Some(r) = mine.filter(|r| r.live(unix_now())) else {
            return Err("You have no offer up.".into());
        };
        if let Some(id) = r.id.as_deref() {
            let message = self.offer_message(
                &r,
                Body::Withdraw {
                    offer: id_from(id)?,
                },
            )?;
            self.publish_swap_message(&message)?;
        }
        self.change_offer(|offer| {
            if let Some(o) = offer {
                o.state = "withdrawn".into();
            }
        })
    }

    fn offer_message(&self, r: &OfferRecord, body: Body) -> Result<SwapMessage, UserError> {
        Ok(Draft {
            network: self.network,
            time: unix_now(),
            body,
        }
        .sign(&r.key.signing()?))
    }

    /// Accepts the offer `id` from the board: starts the swap as taker on
    /// the offer's own terms (approved through `approver`; nothing is
    /// locked until the maker's lock is final), then posts the accept for
    /// the maker to confirm.
    pub fn accept_swap_offer(
        &self,
        approver: &dyn Approver,
        id: &str,
    ) -> Result<SwapItem, UserError> {
        let relays = self.channel_relays();
        if let Some(why) = self.board_off(&relays) {
            return Err(why);
        }
        let id = id_from(id)?;
        let now = unix_now();
        let (offers, _, _) = self.checked_offers(true);
        let view = offers
            .into_iter()
            .find(|v| v.id == id)
            .ok_or("That offer isn't on the board any more.")?;
        let (mine, _) = self.offer_records();
        let mine_author = mine
            .and_then(|r| r.key.signing().ok())
            .map(|k| k.verifying_key().to_bytes());
        if Some(view.author) == mine_author {
            return Err("This is your own offer.".into());
        }
        if !view.online(now) {
            return Err(
                "Its maker's wallet isn't online, so the swap couldn't start. Try again later."
                    .into(),
            );
        }
        let o = view.offer.clone();
        let coin = coin_asset(o.coin)?;
        // Refused before any key is reserved or accept posted (swap review S-1):
        // the taker gives the coin when the maker gives KSTD.
        let taker_gives = if o.maker_gives_kstd {
            coin
        } else {
            Asset::Kstd
        };
        self.swap_gate(coin, false, taker_gives)?;
        let coin_tip = self.coin_tip(coin)?;
        let (maker_timeout, taker_timeout) = timeouts(&o, coin_tip);
        let keys = self.reserve_swap_keys()?;
        let (give, get, give_units, get_units) = if o.maker_gives_kstd {
            (coin, Asset::Kstd, o.coin_amount, o.kstd_amount)
        } else {
            (Asset::Kstd, coin, o.kstd_amount, o.coin_amount)
        };
        let text = |units: u64| Amount::from_units(units).to_kstd_string();
        let terms = SwapTerms {
            counter: keys.counter,
            maker: false,
            give,
            give_amount: text(give_units),
            get_amount: text(get_units),
            their_key: hex::encode(o.maker_key),
            hash: Some(hex::encode(o.hash)),
            our_timeout: taker_timeout,
            their_timeout: maker_timeout,
            get: Some(get),
        };
        // The maker has CONFIRM_SECS to confirm, then its lock needs a
        // block: past that, nothing of ours was locked and the swap ends.
        let first_secs = if o.maker_gives_kstd {
            KSTD_BLOCK_SECS
        } else {
            o.coin.block_secs()
        };
        let gives_up = (CONFIRM_SECS + LOCK_GRACE_SECS).div_ceil(first_secs);
        let item = self.start_swap_from_offer(approver, terms, gives_up)?;
        // The accept, signed by a key of its own (never used again).
        let accept_key = OfferKey::new()?.signing()?;
        // Dated when it is sent, not when the approval opened: a slow
        // approval mustn't post an accept that has already lapsed.
        let message = Draft {
            network: self.network,
            time: unix_now(),
            body: Body::Accept(Accept {
                offer: id,
                taker_key: <[u8; 33]>::try_from(
                    hex::decode(&keys.public_key).map_err(say)?.as_slice(),
                )
                .map_err(|_| "damaged swap key".to_string())?,
                maker_timeout,
                taker_timeout,
            }),
        }
        .sign(&accept_key);
        let posted = self.publish_swap_message(&message);
        if let Err(e) = posted {
            // Nothing of ours is locked: end it rather than wait.
            self.end_unlocked(item.counter, "The accept couldn't be sent to the maker.");
            return Err(e);
        }
        let record = AcceptRecord {
            offer: hex::encode(id),
            accept: hex::encode(message.id()),
            counter: item.counter,
            at: now,
        };
        self.with_wallet(|active| {
            let mut swaps = lock(&self.swaps);
            let book = swaps.as_mut().ok_or("The swap records aren't open.")?;
            book.accepts.push(record);
            let copy = book.clone();
            self.save_book(&active.wallet, &copy)
        })?;
        Ok(item)
    }

    /// Confirms the accept `accept` of this wallet's offer: checks its
    /// terms against this wallet's own tips, starts the swap as maker
    /// (approved through `approver`; the maker locks first, now), and posts
    /// "taken" so other takers stop waiting.
    pub fn confirm_swap_accept(
        &self,
        approver: &dyn Approver,
        accept: &str,
    ) -> Result<SwapItem, UserError> {
        let accept_id = id_from(accept)?;
        let now = unix_now();
        let (mine, _) = self.offer_records();
        let r = mine
            .filter(|r| r.state == "posted" && r.live(now))
            .ok_or("You have no offer up.")?;
        let offer_id = id_from(
            r.id.as_deref()
                .ok_or("Your offer isn't on the board yet.")?,
        )?;
        let (offer, accepts) = self.with_board(true, |b, _, _| {
            (
                b.board.board().offer(&offer_id),
                b.board.board().accepts(&offer_id).to_vec(),
            )
        });
        let offer = offer.ok_or("Your offer isn't on the board.")?;
        let a = accepts
            .iter()
            .find(|a| a.id == accept_id)
            .ok_or("That accept isn't here any more.")?
            .clone();
        if key_is_copied(&accepts, &a) {
            return Err(COPIED.into());
        }
        if a.time.saturating_add(CONFIRM_SECS) <= now {
            return Err("That accept lapsed: it wasn't confirmed in time.".into());
        }
        let coin = coin_asset(offer.offer.coin)?;
        self.coin_gate(coin)?;
        let coin_tip = self.coin_tip(coin)?;
        accept_fits(&offer.offer, &a.accept, coin_tip)?;
        let o = &offer.offer;
        let (give, get, give_units, get_units) = if o.maker_gives_kstd {
            (Asset::Kstd, coin, o.kstd_amount, o.coin_amount)
        } else {
            (coin, Asset::Kstd, o.coin_amount, o.kstd_amount)
        };
        let text = |units: u64| Amount::from_units(units).to_kstd_string();
        // The offer's counter, held since posting, is this swap's.
        lock(&self.reserved_counters).insert(r.counter);
        let terms = SwapTerms {
            counter: r.counter,
            maker: true,
            give,
            give_amount: text(give_units),
            get_amount: text(get_units),
            their_key: hex::encode(a.accept.taker_key),
            hash: Some(hex::encode(o.hash)),
            our_timeout: a.accept.maker_timeout,
            their_timeout: a.accept.taker_timeout,
            get: Some(get),
        };
        let item = self.start_swap(approver, terms)?;
        self.change_offer(|offer| {
            if let Some(o) = offer {
                o.state = "started".into();
            }
        })?;
        // Best effort: takers who aren't chosen also stop once the offer
        // lapses or their wait for a lock ends.
        if let Ok(message) = self.offer_message(
            &r,
            Body::Taken {
                offer: offer_id,
                accept: accept_id,
            },
        ) {
            let _ = self.publish_swap_message(&message);
        }
        Ok(item)
    }

    /// Ends taker swap `counter` with nothing locked, saying `why`, if
    /// nothing of ours was locked.
    fn end_unlocked(&self, counter: u32, why: &str) {
        let _ = self.with_wallet(|active| {
            let mut swaps = lock(&self.swaps);
            let book = swaps.as_mut().ok_or("The swap records aren't open.")?;
            let Some(rec) = book
                .records
                .iter_mut()
                .find(|r| r.counter == counter && r.outcome.is_none())
            else {
                return Ok(());
            };
            if rec.maker || rec.our_lock_txid.is_some() {
                return Ok(());
            }
            rec.outcome = Some("nothing_locked".into());
            rec.problem = Some(why.to_string());
            book.accepts.retain(|a| a.counter != counter);
            let copy = book.clone();
            self.save_book(&active.wallet, &copy)
        });
    }

    /// The board's part of the background loop, after the swap watcher:
    /// publishes this wallet's offer once its fee is in a block, says it is
    /// still there while it is live, and ends taker swaps whose maker went
    /// with someone else.
    pub fn offer_tick(&self) {
        let relays = self.channel_relays();
        if self.board_off(&relays).is_some() {
            return;
        }
        let now = unix_now();
        let (mine, accepts) = self.offer_records();
        if let Some(r) = mine {
            if let Err(e) = self.offer_tick_maker(&r, now) {
                let _ = self.change_offer(|offer| {
                    if let Some(o) = offer {
                        o.problem = Some(e);
                    }
                });
            }
        }
        for a in accepts {
            let (Ok(offer), Ok(ours)) = (id_from(&a.offer), id_from(&a.accept)) else {
                continue;
            };
            let ended = self.with_board(false, |b, _, _| b.board.board().ended(&offer));
            match ended {
                Some(Some(chosen)) if chosen != ours => self.end_unlocked(
                    a.counter,
                    "The other person went with someone else's accept.",
                ),
                Some(None) => self.end_unlocked(
                    a.counter,
                    "The other person took their offer off the board.",
                ),
                _ => {}
            }
        }
        // Accepts whose swap is over or started are let go.
        let _ = self.with_wallet(|active| {
            let mut swaps = lock(&self.swaps);
            let Some(book) = swaps.as_mut() else {
                return Ok(());
            };
            let before = book.accepts.len();
            let open: Vec<u32> = book
                .records
                .iter()
                .filter(|r| r.outcome.is_none() && r.our_lock_txid.is_none())
                .map(|r| r.counter)
                .collect();
            book.accepts
                .retain(|a| open.contains(&a.counter) && a.at + 86_400 > now);
            if book.accepts.len() != before {
                let copy = book.clone();
                self.save_book(&active.wallet, &copy)?;
            }
            Ok(())
        });
    }

    fn offer_tick_maker(&self, r: &OfferRecord, now: u64) -> Result<(), UserError> {
        match r.state.as_str() {
            "paying" => {
                if now >= r.expires {
                    return self.change_offer(|offer| {
                        if let Some(o) = offer {
                            o.state = "expired".into();
                        }
                    });
                }
                // The fee's block, from this wallet's own history.
                let height = self.with_wallet(|active| {
                    Ok(active
                        .wallet
                        .history(5_000)
                        .map_err(say)?
                        .into_iter()
                        .find(|e| e.txid.to_string() == r.fee_txid)
                        .and_then(|e| e.height))
                })?;
                let Some(height) = height else {
                    return Ok(());
                };
                let fee_txid: [u8; 32] = hex::decode(&r.fee_txid)
                    .ok()
                    .and_then(|b| b.try_into().ok())
                    .ok_or("damaged offer record")?;
                let keys = self.swap_keys_for(r.counter)?;
                let offer = Offer {
                    maker_gives_kstd: r.maker_gives_kstd,
                    coin: r.coin(),
                    kstd_amount: r.kstd_amount,
                    coin_amount: r.coin_amount,
                    maker_key: keys.0,
                    hash: keys.1,
                    maker_window: r.maker_window,
                    taker_window: r.taker_window,
                    expires: r.expires,
                    fee_txid,
                    fee_height: height,
                };
                // Its time and ID are kept before it goes out (review of 0.1.8).
                let time = match r.offer_time {
                    Some(time) => time,
                    None => {
                        self.change_offer(|offer| {
                            if let Some(o) = offer {
                                o.offer_time = Some(now);
                                o.fee_height = Some(height);
                            }
                        })?;
                        now
                    }
                };
                let message = Draft {
                    network: self.network,
                    time,
                    body: Body::Offer(offer),
                }
                .sign(&r.key.signing()?);
                let id = hex::encode(message.id());
                self.change_offer(|offer| {
                    if let Some(o) = offer {
                        o.id = Some(id);
                    }
                })?;
                self.publish_swap_message(&message)?;
                self.change_offer(|offer| {
                    if let Some(o) = offer {
                        o.fee_height = Some(height);
                        o.state = "posted".into();
                        o.problem = None;
                    }
                })?;
                self.activity.push("Your swap offer is on the board");
                Ok(())
            }
            "posted" if now >= r.expires => self.change_offer(|offer| {
                if let Some(o) = offer {
                    o.state = "expired".into();
                }
            }),
            "posted" => {
                let Some(id) = r.id.as_deref() else {
                    return Ok(());
                };
                let id = id_from(id)?;
                let due = self.with_board(false, |b, _, now| {
                    b.present_at.saturating_add(PRESENCE_SECS) <= now
                });
                if due {
                    let message = self.offer_message(r, Body::Present { offer: id })?;
                    self.publish_swap_message(&message)?;
                    self.with_board(false, |b, _, now| b.present_at = now);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(maker_gives_kstd: bool) -> Offer {
        let (maker_window, taker_window) = windows(maker_gives_kstd, Coin::Btc);
        Offer {
            maker_gives_kstd,
            coin: Coin::Btc,
            kstd_amount: 100 * 100_000_000,
            coin_amount: 214_000,
            maker_key: [2; 33],
            hash: [7; 32],
            maker_window,
            taker_window,
            expires: 2_000_000_000,
            fee_txid: [9; 32],
            fee_height: 10,
        }
    }

    #[test]
    fn standard_windows_are_24_and_11_hours_in_each_chains_blocks() {
        assert_eq!(windows(true, Coin::Btc), (1_440, 66));
        assert_eq!(windows(false, Coin::Btc), (144, 660));
        assert_eq!(windows(true, Coin::Ltc), (1_440, 264));
        assert_eq!(windows(false, Coin::Ltc), (576, 660));
        // Every standard offer passes the board's own check.
        for gives in [true, false] {
            for coin in [Coin::Btc, Coin::Ltc] {
                let mut o = offer(gives);
                o.coin = coin;
                (o.maker_window, o.taker_window) = windows(gives, coin);
                assert!(o.windows_hold(), "{gives} {coin:?}");
            }
        }
    }

    #[test]
    fn timeouts_are_relative_on_kstd_and_absolute_on_the_coin() {
        // Maker gives KSTD: its lock waits 1,440 blocks; the taker's BTC
        // lock ends 66 blocks past the BTC tip.
        assert_eq!(timeouts(&offer(true), 900_000), (1_440, 900_066));
        // Maker gives BTC: its lock ends 144 past the tip; the taker's KSTD
        // lock waits 660.
        assert_eq!(timeouts(&offer(false), 900_000), (900_144, 660));
    }

    fn accept(maker_timeout: u32, taker_timeout: u32) -> Accept {
        Accept {
            offer: [1; 32],
            taker_key: [3; 33],
            maker_timeout,
            taker_timeout,
        }
    }

    #[test]
    fn an_accept_fits_only_with_the_offers_lock_times() {
        let o = offer(true);
        assert!(accept_fits(&o, &accept(1_440, 900_066), 900_000).is_ok());
        // A light client a block or two behind is fine...
        assert!(accept_fits(&o, &accept(1_440, 900_064), 900_000).is_ok());
        assert!(accept_fits(&o, &accept(1_440, 900_069), 900_000).is_ok());
        // ...more isn't, and the KSTD wait must be exact.
        assert!(accept_fits(&o, &accept(1_440, 900_070), 900_000).is_err());
        assert!(accept_fits(&o, &accept(1_439, 900_066), 900_000).is_err());
        // A taker trying to make its own lock last longer (refund later):
        assert!(accept_fits(&o, &accept(1_440, 900_200), 900_000).is_err());
        // The other direction: the maker's BTC height is the near one.
        let o = offer(false);
        assert!(accept_fits(&o, &accept(900_144, 660), 900_000).is_ok());
        assert!(accept_fits(&o, &accept(900_144, 661), 900_000).is_err());
        assert!(accept_fits(&o, &accept(900_100, 660), 900_000).is_err());
    }

    /// Review of 0.1.8 #6: blocks landing between the taker's accept and
    /// the maker's confirm must not make every confirm fail. What
    /// `accept_fits` lets through, `start_swap`'s half-the-first rule takes.
    #[test]
    fn an_accept_still_fits_after_blocks_land_before_the_confirm() {
        // Maker gives BTC: the taker reckoned from tip 900,000; the maker
        // confirms at 900,001..=900,003.
        let o = offer(false);
        let a = accept(900_144, 660);
        for maker_tip in 900_000..=900_003 {
            assert!(accept_fits(&o, &a, maker_tip).is_ok(), "tip {maker_tip}");
        }
        // Maker gives KSTD: a taker whose BTC tip was a few ahead.
        let o = offer(true);
        for taker_tip in 900_000..=900_003 {
            let (_, taker) = timeouts(&o, taker_tip);
            assert!(accept_fits(&o, &accept(1_440, taker), 900_000).is_ok());
        }
        // Litecoin, 12 blocks of slack, still within half the first lock.
        let mut o = offer(false);
        o.coin = Coin::Ltc;
        (o.maker_window, o.taker_window) = windows(false, Coin::Ltc);
        let a = accept(900_576, 660);
        for maker_tip in [900_000, 900_006, 900_012] {
            assert!(
                accept_fits(&o, &a, maker_tip).is_ok(),
                "ltc tip {maker_tip}"
            );
        }
        // A second lock past half the first is refused here, before the
        // confirm, not only by start_swap.
        let mut o = offer(true);
        o.taker_window = 72;
        assert!(accept_fits(&o, &accept(1_440, 900_072 + 3), 900_000).is_err());
    }

    #[test]
    fn the_rate_is_worked_out_in_integers() {
        assert_eq!(
            rate_text(100 * 100_000_000, 214_000, Coin::Btc),
            format!("1 KSTD = {} BTC", btc_text(2_140))
        );
        assert_eq!(
            rate_text(1, 1, Coin::Ltc),
            format!("1 KSTD = {} LTC", btc_text(100_000_000))
        );
    }

    #[test]
    fn an_offer_key_is_never_printed() {
        let key = OfferKey::new().unwrap();
        assert_eq!(format!("{key:?}"), "OfferKey(..)");
        assert!(key.signing().is_ok());
    }
}
