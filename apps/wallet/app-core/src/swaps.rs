//! Atomic swaps in the app (ADR 0088, 0090): the swap records, the
//! watcher that claims and refunds on its own, deadlines in plain words,
//! and the plain `swaps-due.json` that lets a locked app say a swap needs
//! it.
//!
//! - **Records** are sealed beside the wallet (`swaps.sealed`, a key from
//!   the seed; ADR 0090 #5) and hold no secret: a swap's secret and keys
//!   come from its counter. They are written before anything is locked.
//! - **The watcher** ([`AppCore::swap_tick`]) asks `keystead-swap` what to
//!   do for each open swap, from what both chains show, and does it:
//!   claims and refunds pay this wallet and count against no limit; a
//!   taker's lock is part of the swap the user approved when taking it.
//!   Bitcoin claims and refunds are bumped by replacement (RBF) if not
//!   confirmed within 3 blocks, or at the next block when within 6 blocks
//!   of the deadline. Keystead's node has no replacement, so a KSTD claim
//!   or refund not in a block after 10 blocks is sent again instead.
//! - **Restore:** notes found in this wallet's own lock transactions (KSTD,
//!   Bitcoin and Litecoin) become records again; the sealed records come
//!   first. A KSTD lock's note says which coin the other side locked.
//! - **Coins:** a swap is KSTD for BTC or KSTD for LTC, either way; never
//!   BTC for LTC. Litecoin's locks work as Bitcoin's do (the same contract
//!   and per-swap key), on Litecoin's own light client, settled at
//!   `LTC_SWAP_DEPTH`; a Bitcoin swap needs Bitcoin on and a Litecoin swap
//!   Litecoin, not both.
//! - **One phrase on two devices is unsafe for swaps** (wallet-core,
//!   review H1): don't run swaps from the same recovery words on two
//!   computers.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering;

use keystead_btc::bitcoin::consensus::encode;
use keystead_btc::bitcoin::{Amount as Sats, FeeRate, Transaction};
use keystead_btc::{fee_limit, next_bump, BtcWallet, Coin, Htlc, MempoolTarget, MIN_FEE_RATE};
use keystead_common::Amount;
use keystead_consensus::hashlock::HashLock;
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_swap::{
    deadline_gap_secs, next, Action, Lock, Margins, Outcome, Pace, Role, Seen, SpentBy, View,
    MIN_DEADLINE_GAP_SECS,
};
use keystead_wallet_core::swap::swap_lock;
use keystead_wallet_core::swap_note::{NoteCoin, SwapNote, SwapRole, MAX_SWAP_AMOUNT};
use keystead_wallet_core::wallet::{swap_depth, SwapCoin};
use keystead_wallet_core::{SendOptions, Wallet};
use serde::{Deserialize, Serialize};

use crate::btc::{btc_text, BtcSide};
pub use keystead_swap::MAX_OPEN_SWAPS;

use crate::{say, AppCore, Approval, Approver, Notice, NoticeKind, UserError};

/// The plain record beside the wallet: how many swaps are open and when
/// each needs acting on, nothing else (ADR 0090 #6).
pub const SWAPS_DUE_FILE: &str = "swaps-due.json";
const KSTD_BLOCK_SECS: u64 = 60;
const BTC_BLOCK_SECS: u64 = 600;
const LTC_BLOCK_SECS: u64 = 150;
/// Regtest only: KSTD finality needs stakers, which a development chain
/// usually lacks, so there a KSTD lock counts as settled at this depth.
/// Every other network waits for finality (ADR 0088 #13).
const REGTEST_SETTLED_DEPTH: u64 = 2;
/// Bitcoin claims and refunds are bumped if not confirmed within this many
/// blocks (ADR 0090 #10)...
const BUMP_AFTER: u32 = 3;
/// ...or at each new block once their deadline is this close.
const BUMP_NEAR_DEADLINE: u64 = 6;
/// A KSTD claim or refund not in a block after this many blocks is sent
/// again (no replacement on Keystead's node).
const KSTD_RESEND_AFTER: u64 = 10;
/// The most a taker's KSTD lock is allowed for to be mined, before its
/// relative wait starts (S-4).
const KSTD_LOCK_MINING_SECS: u64 = 1_800;
/// KSTD blocks the spacing is measured over: one voter period.
const KSTD_PACE_SPAN: u64 = 144;
/// A restored Bitcoin contract is watched from this many blocks before
/// its timeout (3 days): the lock was made inside its window.
const BTC_RESTORE_BACK: u32 = 432;
/// The same 3 days in Litecoin's blocks, for a restored Litecoin contract.
const LTC_RESTORE_BACK: u32 = 1_728;
/// Finished swaps kept for the list.
const MAX_DONE_KEPT: usize = 50;

/// A coin a swap gives or gets: KSTD, and BTC or LTC on the other side.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Asset {
    Kstd,
    Btc,
    Ltc,
}

/// Whether this wallet may be the taker who gives `give` on `network`
/// (swap security review S-1; owner, 2026-12-01). A taker who gives
/// Bitcoin or Litecoin can lose it to pinning: the maker hides its claim,
/// and with it the secret, in an unconfirmed transaction it keeps from
/// being mined, then refunds its own KSTD. This wallet sees Bitcoin and
/// Litecoin spends only once mined, so it would learn the secret too late.
/// Until the mempool watch exists (ADR 0117 mempool watch;
/// `docs/design/htlc-pinning.md`, which keeps swaps on regtest until
/// then), such a swap runs on regtest only. A taker giving KSTD, and every
/// maker, are unchanged. A swap already open whose lock was sent keeps
/// running to its claim or refund; one whose lock wasn't sent never sends
/// it ([`may_lock_second`]).
pub fn taker_may_give(network: Network, give: Asset) -> Result<(), UserError> {
    if give == Asset::Kstd || network == Network::Regtest {
        return Ok(());
    }
    Err(format!(
        "Swaps where you give {} to someone's offer are paused for now: this \
         wallet can't yet watch for a trick that could cost you the {}. \
         Offers that ask you for KSTD still work.",
        give.name(),
        give.name()
    ))
}

/// Per coin (BTC, LTC): the swap locks a light client must not offer again
/// by itself (merge review H-1), and those known safe to.
#[derive(Default)]
struct LockHolds {
    held: [BTreeSet<keystead_btc::bitcoin::Txid>; 2],
    safe: [BTreeSet<keystead_btc::bitcoin::Txid>; 2],
}

impl LockHolds {
    /// Sorts `rec`'s own BTC or LTC lock: held back if it is a taker's,
    /// unless known to be still safe to send (`safe`, from
    /// `taker_lock_still_safe`; None when the swap couldn't be assessed).
    /// A maker's lock is the first lock and is always safe to send again
    /// (re-review R-6).
    fn sort(&mut self, rec: &SwapRecord, safe: Option<bool>) {
        let coin = match rec.give {
            Asset::Btc => 0,
            Asset::Ltc => 1,
            _ => return,
        };
        let Some(txid) = rec
            .our_lock_txid
            .as_deref()
            .and_then(|t| t.parse::<keystead_btc::bitcoin::Txid>().ok())
        else {
            return;
        };
        if rec.maker || safe == Some(true) {
            self.safe[coin].insert(txid);
        } else {
            self.held[coin].insert(txid);
        }
    }

    /// The set for `side` (coin 0 BTC, 1 LTC): the held locks, plus any of
    /// its unconfirmed payments into a swap contract not known safe (a lock
    /// whose record doesn't name it yet, review of the H-1 fix, M2).
    fn for_side(&self, coin: usize, side: &BtcSide) -> BTreeSet<keystead_btc::bitcoin::Txid> {
        let mut held = self.held[coin].clone();
        held.extend(
            side.unconfirmed_contract_payments()
                .into_iter()
                .filter(|t| !self.safe[coin].contains(t)),
        );
        held
    }
}

/// The mark ([`SwapRecord::tell_once`]) of a taker swap held back before
/// its lock by [`may_lock_second`].
const GATED: &str = "gated";

/// Whether an open swap may send its second lock now (swap review S-1, review
/// L-1): a taker whose lock isn't sent yet passes [`taker_may_give`] as a
/// new swap would. A maker, or a swap whose lock was already sent, always
/// may.
pub(crate) fn may_lock_second(network: Network, rec: &SwapRecord) -> Result<(), UserError> {
    if rec.maker || rec.our_lock_txid.is_some() {
        return Ok(());
    }
    taker_may_give(network, rec.give)
}

impl Asset {
    fn ticker(self) -> &'static str {
        match self {
            Asset::Kstd => "KSTD",
            Asset::Btc => "BTC",
            Asset::Ltc => "LTC",
        }
    }

    /// The chain's name, for plain words ("Bitcoin is off").
    fn name(self) -> &'static str {
        match self {
            Asset::Kstd => "Keystead",
            Asset::Btc => "Bitcoin",
            Asset::Ltc => "Litecoin",
        }
    }

    fn block_secs(self) -> u64 {
        match self {
            Asset::Kstd => KSTD_BLOCK_SECS,
            Asset::Btc => BTC_BLOCK_SECS,
            Asset::Ltc => LTC_BLOCK_SECS,
        }
    }

    fn text(self, units: u64) -> String {
        match self {
            Asset::Kstd => Amount::from_units(units).to_kstd_string(),
            // 8 decimals, like KSTD.
            Asset::Btc | Asset::Ltc => btc_text(units),
        }
    }

    /// The coin swapped with KSTD in the records before Litecoin swaps.
    fn default_coin() -> Asset {
        Asset::Btc
    }

    fn parse(self, text: &str) -> Result<u64, UserError> {
        Amount::parse_kstd(text.trim())
            .filter(|a| !a.is_zero())
            .map(Amount::units)
            .filter(|u| *u <= MAX_SWAP_AMOUNT)
            .ok_or_else(|| format!("Enter the {} amount as a number above zero.", self.ticker()))
    }
}

/// A claim or refund this wallet sent and hasn't seen in a block yet.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingSpend {
    claim: bool,
    txid: String,
    /// The chain's height when it was (last) sent.
    sent_at: u64,
    /// Bitcoin: the transaction (public once broadcast), for bumping, and
    /// its fee rate in sat per 1,000 weight units.
    tx_hex: Option<String>,
    fee_rate: Option<u64>,
}

/// One swap, as kept sealed. Holds no secret.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwapRecord {
    pub(crate) counter: u32,
    pub(crate) maker: bool,
    pub(crate) give: Asset,
    pub(crate) give_amount: u64,
    pub(crate) get_amount: u64,
    /// The other side's swap key, compressed, in hex.
    pub(crate) their_key: String,
    /// The secret's hash, in hex.
    pub(crate) hash: String,
    pub(crate) our_timeout: u32,
    pub(crate) their_timeout: u32,
    /// The KSTD and Bitcoin heights before the swap was set up: where the
    /// watches start.
    pub(crate) kstd_from: u64,
    pub(crate) btc_from: u32,
    /// The coin swapped with KSTD: BTC or LTC. Records from before
    /// Litecoin swaps have none and are BTC's.
    #[serde(default = "Asset::default_coin")]
    pub(crate) coin: Asset,
    /// A Litecoin swap's Litecoin height before it was set up (as
    /// `btc_from`).
    #[serde(default)]
    pub(crate) ltc_from: u32,
    /// Taker: the first chain's height by which the first lock must be
    /// seen, or nothing of ours is locked and the swap ends.
    pub(crate) taker_gives_up_at: u64,
    pub(crate) created: u64,
    pub(crate) our_lock_txid: Option<String>,
    pub(crate) spend: Option<PendingSpend>,
    /// "swapped", "refunded", "nothing_locked" or "lost" once over.
    pub(crate) outcome: Option<String>,
    /// Found from a recovery note rather than started here.
    pub(crate) restored: bool,
    /// The last thing that went wrong, in plain words.
    pub(crate) problem: Option<String>,
    /// When the wallet must next act (Unix seconds), as the watcher last
    /// worked it out: for `swaps-due.json`.
    pub(crate) act_by: Option<u64>,
    /// Notices already given for this swap.
    pub(crate) told: Vec<String>,
}

/// A BTC payment this wallet sent, kept sealed so a later speed-up can be
/// checked against it (review M5: `btc.db` isn't encrypted).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct BtcSendRecord {
    pub(crate) txid: String,
    pub(crate) to: String,
    pub(crate) amount: u64,
}

/// Everything sealed in `swaps.sealed`.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SwapBook {
    pub(crate) records: Vec<SwapRecord>,
    /// Counters that ever had a record, so a restore scan never brings a
    /// finished swap back.
    #[serde(default)]
    pub(crate) known: BTreeSet<u32>,
    #[serde(default)]
    pub(crate) btc_sends: Vec<BtcSendRecord>,
    /// Litecoin's, the same way (ADR 0117 #2): kept apart, so a record of
    /// one coin never vouches for a payment of the other.
    #[serde(default)]
    pub(crate) ltc_sends: Vec<BtcSendRecord>,
    /// This wallet's swap-board offer, live or the last one (`offers`).
    #[serde(default)]
    pub(crate) offer: Option<crate::offers::OfferRecord>,
    /// Accepts this wallet posted as taker, until their swap starts.
    #[serde(default)]
    pub(crate) accepts: Vec<crate::offers::AcceptRecord>,
    /// Counters of this wallet's earlier offers: their keys and hashes were
    /// on the board, so they are never handed to another swap.
    #[serde(default)]
    pub(crate) retired_counters: BTreeSet<u32>,
}

impl SwapBook {
    fn sends(&self, coin: Coin) -> &Vec<BtcSendRecord> {
        match coin {
            Coin::Bitcoin => &self.btc_sends,
            Coin::Litecoin => &self.ltc_sends,
        }
    }

    fn sends_mut(&mut self, coin: Coin) -> &mut Vec<BtcSendRecord> {
        match coin {
            Coin::Bitcoin => &mut self.btc_sends,
            Coin::Litecoin => &mut self.ltc_sends,
        }
    }
}

/// Most payments of each coin kept for speeding up (the newest).
const MAX_BTC_SENDS_KEPT: usize = 200;

/// `swaps-due.json`: how many swaps are open and the earliest time each
/// needs acting on. Nothing else: it reveals that a swap is open, not with
/// whom or for how much (ADR 0090 #6).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SwapsDue {
    pub open: usize,
    pub act_by: Vec<u64>,
}

/// The terms of a swap already agreed with the other side (negotiation
/// over chat is a later stage). Amounts are decimal text.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapTerms {
    /// From [`AppCore::reserve_swap_keys`].
    pub counter: u32,
    pub maker: bool,
    pub give: Asset,
    pub give_amount: String,
    pub get_amount: String,
    /// The other side's swap key, compressed, in hex.
    pub their_key: String,
    /// Taker: the maker's hash, in hex. Maker: this wallet's own (checked).
    pub hash: Option<String>,
    /// Our lock's timeout: KSTD blocks to wait (relative), or a Bitcoin or
    /// Litecoin block height (absolute).
    pub our_timeout: u32,
    pub their_timeout: u32,
    /// What this wallet gets. Left out: BTC when giving KSTD, KSTD when
    /// giving a coin (as before Litecoin swaps). One side is always KSTD.
    #[serde(default)]
    pub get: Option<Asset>,
}

/// A swap's public keys, for agreeing terms. Nothing secret.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapKeys {
    pub counter: u32,
    /// This wallet's swap key for it, compressed, in hex.
    pub public_key: String,
    /// The hash of this wallet's secret for it (used when this wallet is
    /// the maker), in hex.
    pub hash: String,
}

/// One swap for the list and detail screens.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapItem {
    pub counter: u32,
    /// "maker" or "taker".
    pub role: &'static str,
    pub give: &'static str,
    pub give_amount: String,
    pub get: &'static str,
    pub get_amount: String,
    /// "open", "swapped", "refunded", "nothing_locked" or "lost".
    pub state: String,
    /// Where it stands, in plain words.
    pub status: String,
    /// "Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)",
    /// while the app is needed.
    pub deadline: Option<String>,
    pub act_by: Option<u64>,
    pub restored: bool,
    pub problem: Option<String>,
    pub created: u64,
}

/// Open swaps that need the app, for the tray and the quit warning.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SwapHold {
    pub open: usize,
    /// "about 9:40 pm tomorrow (in 26 hours)", or "until it finishes".
    pub until: String,
}

const WEEKDAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

/// How long until `at`, in words: "in about 3 hours".
pub fn in_words(now: u64, at: u64) -> String {
    let minutes = at.saturating_sub(now).div_ceil(60);
    let (count, unit) = if minutes < 120 {
        (minutes.max(1), "minute")
    } else if minutes < 48 * 60 {
        ((minutes + 30) / 60, "hour")
    } else {
        ((minutes + 12 * 60) / (24 * 60), "day")
    };
    format!(
        "in about {count} {unit}{}",
        if count == 1 { "" } else { "s" }
    )
}

/// When `at` is, in words: "about 9:40 pm tomorrow (in 26 hours)" with
/// the viewer's UTC offset (minutes east), or "in about 26 hours" without
/// one. Rounded to 10 minutes; "now" once past. Pure, made in Rust (ADR
/// 0090 #9).
pub fn when_words(now: u64, at: u64, utc_offset_minutes: Option<i32>) -> String {
    if at <= now {
        return "now".into();
    }
    let relative = in_words(now, at);
    let Some(offset) = utc_offset_minutes else {
        return relative;
    };
    let shift = |t: u64| t as i64 + i64::from(offset) * 60;
    // Rounded to the nearest 10 minutes.
    let local = (shift(at) + 300).div_euclid(600) * 600;
    let today = shift(now).div_euclid(86_400);
    let day = local.div_euclid(86_400);
    let minute_of_day = local.rem_euclid(86_400) / 60;
    let (hour, minute) = (minute_of_day / 60, minute_of_day % 60);
    let (hour12, half) = match hour {
        0 => (12, "am"),
        1..=11 => (hour, "am"),
        12 => (12, "pm"),
        _ => (hour - 12, "pm"),
    };
    let which = match day - today {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        // 1970-01-01 was a Thursday.
        _ => format!("on {}", WEEKDAYS[day.rem_euclid(7) as usize]),
    };
    let relative = relative.trim_start_matches("in about ");
    format!("about {hour12}:{minute:02} {half} {which} (in {relative})")
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    hex::decode(text).ok()?.try_into().ok()
}

fn hex33(text: &str) -> Option<[u8; 33]> {
    hex::decode(text).ok()?.try_into().ok()
}

impl SwapRecord {
    fn is_open(&self) -> bool {
        self.outcome.is_none()
    }

    fn note(&self) -> Result<SwapNote, UserError> {
        Ok(SwapNote {
            role: if self.maker {
                SwapRole::Maker
            } else {
                SwapRole::Taker
            },
            // A KSTD lock's note names the other side's chain; a coin
            // lock's other side is the KSTD lock, written 0.
            their_coin: if self.give == Asset::Kstd && self.coin == Asset::Ltc {
                NoteCoin::Ltc
            } else {
                NoteCoin::Btc
            },
            their_key: hex33(&self.their_key).ok_or("damaged swap record")?,
            hash: hex32(&self.hash).ok_or("damaged swap record")?,
            our_timeout: self.our_timeout,
            their_timeout: self.their_timeout,
            their_amount: self.get_amount,
        })
    }

    fn role(&self) -> Role {
        if self.maker {
            Role::Maker
        } else {
            Role::Taker
        }
    }

    /// KSTD for BTC or KSTD for LTC, either way: the coin is BTC or LTC,
    /// and this wallet gives KSTD or that coin. Anything else (a damaged
    /// record) is never acted on.
    fn check_assets(&self) -> Result<(), UserError> {
        let coin_ok = matches!(self.coin, Asset::Btc | Asset::Ltc);
        if coin_ok && (self.give == Asset::Kstd || self.give == self.coin) {
            Ok(())
        } else {
            Err("damaged swap record".into())
        }
    }

    /// What this wallet gets.
    fn get(&self) -> Asset {
        if self.give == Asset::Kstd {
            self.coin
        } else {
            Asset::Kstd
        }
    }

    /// The swap's other asset than `asset` (one of its two).
    fn other(&self, asset: Asset) -> Asset {
        if asset == self.give {
            self.get()
        } else {
            self.give
        }
    }

    /// `keystead-btc`'s coin for this swap's coin side.
    fn btc_coin(&self) -> Coin {
        match self.coin {
            Asset::Ltc => Coin::Litecoin,
            _ => Coin::Bitcoin,
        }
    }

    /// The coin chain's height before setup.
    fn coin_from(&self) -> u32 {
        match self.coin {
            Asset::Ltc => self.ltc_from,
            _ => self.btc_from,
        }
    }

    /// This swap's contract on its coin's chain: ours or theirs.
    fn htlc(&self, wallet: &Wallet, note: &SwapNote, ours: bool) -> Result<Htlc, UserError> {
        wallet
            .coin_swap_htlc(self.btc_coin(), self.counter, note, ours)
            .map_err(say)
    }

    /// The chain of the first lock: the one the maker gives.
    fn first_asset(&self) -> Asset {
        if self.maker {
            self.give
        } else {
            self.get()
        }
    }

    /// The window of a lock in its own chain's blocks: KSTD's wait is
    /// relative; a Bitcoin or Litecoin lock's absolute height counts from
    /// setup.
    fn window(&self, asset: Asset, timeout: u32) -> u64 {
        match asset {
            Asset::Kstd => u64::from(timeout),
            Asset::Btc | Asset::Ltc => {
                u64::from(timeout).saturating_sub(u64::from(self.coin_from()))
            }
        }
    }

    fn margins(&self) -> Margins {
        let (maker_timeout, taker_timeout) = if self.maker {
            (self.our_timeout, self.their_timeout)
        } else {
            (self.their_timeout, self.our_timeout)
        };
        let first = self.first_asset();
        let first_window = self.window(first, maker_timeout);
        let second_window = self.window(self.other(first), taker_timeout);
        Margins {
            // At least 18 of the first lock's 24 hours left (§4).
            taker_min_remaining: first_window * 3 / 4,
            // Never claim inside the last quarter of the window (§3).
            maker_claim_margin: second_window / 4,
            taker_gives_up_at: self.taker_gives_up_at,
        }
    }

    fn tell_once(&mut self, key: &str) -> bool {
        if self.told.iter().any(|k| k == key) {
            return false;
        }
        self.told.push(key.to_string());
        true
    }
}

/// What a lock looks like on its chain, with what acting on it needs.
struct LockSight {
    lock: Lock,
    /// KSTD: the coin at the lock that matches the agreed amount.
    coin: Option<SwapCoin>,
}

/// Builds a swap claim, refund or bump with `build` at `wanted`, or, when
/// the fee guard refuses that, at the highest rate the guard allows for a
/// lock of `amount` (swap review S-3): a deadline spend is never refused
/// for its fee, and never pays more than the guard.
// DECISION #79: paying past the guard near a deadline (up to the amount
// less dust) is the owner's call; until then the guard is the ceiling.
fn capped(
    wanted: FeeRate,
    amount: Sats,
    mut build: impl FnMut(FeeRate) -> Result<Transaction, UserError>,
) -> Result<(Transaction, FeeRate), UserError> {
    let first = match build(wanted) {
        Ok(tx) => return Ok((tx, wanted)),
        Err(e) => e,
    };
    // The guard's cap over the spend's weight: the weight doesn't depend on
    // the rate, so a probe at the floor gives it.
    let Ok(probe) = build(MIN_FEE_RATE) else {
        return Err(first);
    };
    let limit = fee_limit(amount).to_sat();
    let weight = probe.weight().to_wu().max(1);
    // Fees are priced on the largest witness, a little above the probe's
    // weight: start just under the cap and step down until it builds.
    let mut kwu = limit.saturating_mul(1_000) / weight;
    for _ in 0..16 {
        let rate = FeeRate::from_sat_per_kwu(kwu);
        if rate <= MIN_FEE_RATE {
            break;
        }
        if let Ok(tx) = build(rate) {
            return Ok((tx, rate));
        }
        kwu = kwu.saturating_mul(15) / 16;
    }
    Ok((probe, MIN_FEE_RATE))
}

/// Every swap chain's tip (0 for a coin that isn't open).
#[derive(Clone, Copy)]
struct Tips {
    kstd: u64,
    btc: u64,
    ltc: u64,
    /// KSTD's mean block spacing over the last voter period, from block
    /// timestamps (S-4); `None` before there are that many blocks.
    kstd_secs: Option<u64>,
}

impl Tips {
    fn of(&self, asset: Asset) -> u64 {
        match asset {
            Asset::Kstd => self.kstd,
            Asset::Btc => self.btc,
            Asset::Ltc => self.ltc,
        }
    }
}

/// The open side of `coin` (BTC or LTC) of the two, mutable, and the
/// other side's wallet for a sign-off's history floor (review of L4, M1).
fn split_sides<'a>(
    coin: Asset,
    btc: &'a mut Option<BtcSide>,
    ltc: &'a mut Option<BtcSide>,
) -> (Option<&'a mut BtcSide>, Vec<&'a BtcWallet>) {
    let (side, other) = match coin {
        Asset::Ltc => (ltc, btc),
        _ => (btc, ltc),
    };
    let other: &'a Option<BtcSide> = other;
    (
        side.as_mut(),
        other.as_ref().map(|s| &s.wallet).into_iter().collect(),
    )
}

/// The open side of `coin` of the two.
fn side_of<'a>(
    coin: Asset,
    btc: Option<&'a BtcSide>,
    ltc: Option<&'a BtcSide>,
) -> Option<&'a BtcSide> {
    match coin {
        Asset::Ltc => ltc,
        _ => btc,
    }
}

/// A KSTD lock as the wallet's scan saw it (ADR 0088 #13: a Pay coin of
/// the agreed amount, not a coinbase, settled once final).
fn kstd_sight(
    wallet: &Wallet,
    lock: &HashLock,
    amount: u64,
    final_height: u64,
    regtest: bool,
    sent: bool,
) -> Result<LockSight, UserError> {
    let coins = wallet
        .swap_coins(&lock.lock_hash(), final_height)
        .map_err(say)?;
    let spent = |c: &SwapCoin| {
        c.spend.as_ref().map(|s| {
            if s.secret.is_some() {
                SpentBy::Claim
            } else {
                SpentBy::Refund
            }
        })
    };
    let agreed = coins.iter().find(|c| {
        c.output.amount.units() == amount
            && c.output.kind == keystead_consensus::OutputKind::Pay
            && !c.coinbase
    });
    if let Some(c) = agreed {
        let settled = c.is_final || (regtest && c.confirmations >= REGTEST_SETTLED_DEPTH);
        return Ok(LockSight {
            lock: Lock::Seen(Seen {
                as_agreed: true,
                settled,
                refund_at: c.height.saturating_add(u64::from(lock.refund_after)),
                spent: spent(c),
            }),
            coin: Some(c.clone()),
        });
    }
    if let Some(c) = coins.first() {
        // Paid, but not as agreed: never acted on.
        return Ok(LockSight {
            lock: Lock::Seen(Seen {
                as_agreed: false,
                settled: false,
                refund_at: c.height.saturating_add(u64::from(lock.refund_after)),
                spent: spent(c),
            }),
            coin: None,
        });
    }
    Ok(LockSight {
        lock: if sent { Lock::Sent } else { Lock::NotSent },
        coin: None,
    })
}

/// A Bitcoin or Litecoin contract as the light client's watch saw it:
/// settled at `depth` confirmations (`BTC_SWAP_DEPTH`, `LTC_SWAP_DEPTH`)
/// with exactly the agreed amount; spends counted once in a block.
fn btc_sight(side: &BtcSide, htlc: &Htlc, amount: u64, sent: bool, depth: u32) -> LockSight {
    let pending = if sent { Lock::Sent } else { Lock::NotSent };
    let Some(watched) = side.watch.get(htlc) else {
        return LockSight {
            lock: pending,
            coin: None,
        };
    };
    let spent = watched
        .spends()
        .iter()
        .find(|s| s.height.is_some())
        .map(|s| {
            if htlc.extract_secret(&s.tx).is_some() {
                SpentBy::Claim
            } else {
                SpentBy::Refund
            }
        });
    let lock = match watched.funding(Sats::from_sat(amount)) {
        Ok(Some(funding)) => match funding.height {
            Some(height) => Lock::Seen(Seen {
                as_agreed: true,
                settled: watched
                    .tip_height()
                    .saturating_sub(height)
                    .saturating_add(1)
                    >= depth,
                refund_at: u64::from(htlc.refund_first_block(Some(height)).unwrap_or(u32::MAX)),
                spent,
            }),
            None => pending,
        },
        Ok(None) => pending,
        Err(_) => Lock::Seen(Seen {
            as_agreed: false,
            settled: false,
            refund_at: u64::from(htlc.refund_first_block(None).unwrap_or(u32::MAX)),
            spent,
        }),
    };
    LockSight { lock, coin: None }
}

/// Everything decided about one swap at one moment.
struct Assessment {
    view: View,
    action: Action,
    ours: LockSight,
    theirs: LockSight,
    ours_lock: Option<HashLock>,
    theirs_lock: Option<HashLock>,
    ours_htlc: Option<Htlc>,
    theirs_htlc: Option<Htlc>,
    secret: Option<[u8; 32]>,
    tips: Tips,
}

fn seen(lock: &Lock) -> Option<Seen> {
    match lock {
        Lock::Seen(s) => Some(*s),
        _ => None,
    }
}

impl AppCore {
    /// Works out where `rec` stands and what to do next. Clears a pending
    /// spend once its lock is seen spent. `side` is the open side of the
    /// swap's coin (Bitcoin's or Litecoin's).
    fn assess(
        &self,
        wallet: &Wallet,
        side: Option<&BtcSide>,
        rec: &mut SwapRecord,
        tips: Tips,
    ) -> Result<Assessment, UserError> {
        rec.check_assets()?;
        let note = rec.note()?;
        let n = rec.counter;
        let regtest = self.network == Network::Regtest;
        let final_height = self.final_height();
        let mut ours_lock = None;
        let mut theirs_lock = None;
        let mut ours_htlc = None;
        let mut theirs_htlc = None;
        let sent = rec.our_lock_txid.is_some();
        let depth = swap_depth(rec.btc_coin());
        let name = rec.coin.name();
        let btc_needed = || {
            side.ok_or_else(|| {
                format!(
                    "{name} is off or not open, so this swap can't be followed. Turn {name} on in \
                     Settings."
                )
            })
        };
        let ours = match rec.give {
            Asset::Kstd => {
                let l = wallet.swap_lock(n, &note).map_err(say)?;
                let sight = kstd_sight(wallet, &l, rec.give_amount, final_height, regtest, sent)?;
                ours_lock = Some(l);
                sight
            }
            Asset::Btc | Asset::Ltc => {
                let h = rec.htlc(wallet, &note, true)?;
                let sight = btc_sight(btc_needed()?, &h, rec.give_amount, sent, depth);
                ours_htlc = Some(h);
                sight
            }
        };
        let theirs = match rec.get() {
            Asset::Kstd => {
                let l = swap_lock(
                    note.hash,
                    wallet.swap_public_key(n).map_err(say)?,
                    note.their_key,
                    note.their_timeout,
                )
                .map_err(say)?;
                let sight = kstd_sight(wallet, &l, rec.get_amount, final_height, regtest, false)?;
                theirs_lock = Some(l);
                sight
            }
            Asset::Btc | Asset::Ltc => {
                let h = rec.htlc(wallet, &note, false)?;
                let sight = btc_sight(btc_needed()?, &h, rec.get_amount, false, depth);
                theirs_htlc = Some(h);
                sight
            }
        };
        // The secret: ours as maker; as taker, once the maker's claim of
        // our lock revealed it (on either chain).
        let secret = if rec.maker {
            Some(*wallet.swap_secret(n))
        } else {
            let kstd = wallet.learned_secret(&note.hash).map_err(say)?;
            let btc = match (side, &ours_htlc) {
                (Some(side), Some(h)) => side
                    .watch
                    .get(h)
                    .and_then(|w| w.secret())
                    .map(|s| *s.expose()),
                _ => None,
            };
            // Or from the maker's claim still waiting in a mempool, where a
            // pinning maker would keep it (ADR 0117, mempool watch).
            let mempool = side.and_then(|s| s.mempool_secret(&note.hash));
            kstd.or(btc).or(mempool)
        };
        // A pending spend is over once its lock shows spent.
        if let Some(spend) = &rec.spend {
            let target = if spend.claim {
                &theirs.lock
            } else {
                &ours.lock
            };
            if seen(target).is_some_and(|s| s.spent.is_some()) {
                rec.spend = None;
            }
        }
        let (first, second) = if rec.maker {
            (ours.lock, theirs.lock)
        } else {
            (theirs.lock, ours.lock)
        };
        let first_asset = rec.first_asset();
        let view = View {
            first,
            second,
            first_height: tips.of(first_asset),
            second_height: tips.of(rec.other(first_asset)),
            secret_known: secret.is_some(),
            spend_pending: rec.spend.is_some(),
            claim_pending: rec.spend.as_ref().is_some_and(|s| s.claim),
        };
        let action = next(rec.role(), &rec.margins(), &view);
        Ok(Assessment {
            view,
            action,
            ours,
            theirs,
            ours_lock,
            theirs_lock,
            ours_htlc,
            theirs_htlc,
            secret,
            tips,
        })
    }

    /// When the wallet must next act for `rec` (Unix seconds), and its
    /// status in plain words.
    fn deadline_and_status(
        network: Network,
        rec: &SwapRecord,
        a: &Assessment,
        now: u64,
    ) -> (Option<u64>, String) {
        let first_asset = rec.first_asset();
        let second_asset = rec.other(first_asset);
        let time_at = |asset: Asset, height: u64| {
            now.saturating_add(
                height
                    .saturating_sub(a.tips.of(asset))
                    .saturating_mul(asset.block_secs()),
            )
        };
        let (give, get) = (rec.give.ticker(), rec.get().ticker());
        let margin = rec.margins().maker_claim_margin;
        if let Action::Done(outcome) = a.action {
            let words = match outcome {
                Outcome::Swapped => format!(
                    "Done. You received {} {get}.",
                    rec.get().text(rec.get_amount)
                ),
                Outcome::Refunded => format!("Your {give} came back."),
                Outcome::NothingLocked => "Ended: nothing of yours was locked.".into(),
                Outcome::Lost => format!(
                    "The swap ended without your {give} coming back: its deadline passed \
                     before Keystead could act."
                ),
            };
            return (None, words);
        }
        let refund_words = |asset: Asset, at: u64| {
            if a.tips.of(asset) >= at {
                "Refund opens now".to_string()
            } else {
                format!("Refund opens {}", in_words(now, time_at(asset, at)))
            }
        };
        match a.action {
            Action::ClaimFirst | Action::ClaimSecond => return (Some(now), "Claiming now".into()),
            Action::RefundFirst | Action::RefundSecond => {
                return (Some(now), "Refunding now".into())
            }
            // Held back by the swap review S-1 gate: nothing to do but wait for
            // the swap to end by itself.
            Action::LockSecond if may_lock_second(network, rec).is_err() => {
                return (
                    None,
                    format!("Paused: your {give} won't be locked; the swap ends by itself"),
                )
            }
            Action::LockSecond => return (Some(now), format!("Locking your {give} now")),
            _ => {}
        }
        if let Some(spend) = &rec.spend {
            let what = if spend.claim { "claim" } else { "refund" };
            return (
                Some(now),
                format!("Waiting for your {what} to confirm on the network"),
            );
        }
        let (first, second) = (seen(&a.view.first), seen(&a.view.second));
        if rec.maker {
            let Some(f) = first else {
                return (None, format!("Locking your {give}…"));
            };
            match second {
                Some(s) if s.as_agreed && s.settled && s.spent.is_none() => (
                    Some(time_at(second_asset, s.refund_at.saturating_sub(margin))),
                    format!("Their {get} is locked. Collecting it…"),
                ),
                Some(s) if s.as_agreed => (
                    Some(time_at(first_asset, f.refund_at)),
                    format!("Their {get} is locked. Waiting for it to confirm."),
                ),
                Some(_) => (
                    Some(time_at(first_asset, f.refund_at)),
                    format!(
                        "Their lock isn't as agreed, so it won't be claimed. {}.",
                        refund_words(first_asset, f.refund_at)
                    ),
                ),
                None => (
                    Some(time_at(first_asset, f.refund_at)),
                    format!(
                        "Waiting for the other person to lock their {get}. {}.",
                        refund_words(first_asset, f.refund_at)
                    ),
                ),
            }
        } else {
            match (first, second) {
                (_, None) if rec.our_lock_txid.is_some() => (None, format!("Locking your {give}…")),
                (None, None) => (
                    None,
                    format!("Waiting for the other person to lock their {get}"),
                ),
                (Some(_), None) => (
                    None,
                    format!(
                        "Their {get} is locked. Waiting for it to be final before locking yours."
                    ),
                ),
                (first, Some(s)) => {
                    if a.view.secret_known {
                        let by = first.map(|f| time_at(first_asset, f.refund_at));
                        (by, format!("Collecting their {get}…"))
                    } else {
                        (
                            Some(time_at(second_asset, s.refund_at)),
                            format!(
                                "Waiting for the other person to collect your {give}. {}.",
                                refund_words(second_asset, s.refund_at)
                            ),
                        )
                    }
                }
            }
        }
    }

    fn item(&self, rec: &SwapRecord, status: String, now: u64) -> SwapItem {
        let offset = self.utc_offset();
        SwapItem {
            counter: rec.counter,
            role: if rec.maker { "maker" } else { "taker" },
            give: rec.give.ticker(),
            give_amount: rec.give.text(rec.give_amount),
            get: rec.get().ticker(),
            get_amount: rec.get().text(rec.get_amount),
            state: rec.outcome.clone().unwrap_or_else(|| "open".into()),
            status,
            deadline: rec.act_by.filter(|_| rec.is_open()).map(|at| {
                if at <= now {
                    "Keep Keystead open: it is acting on this swap now".to_string()
                } else {
                    format!("Keep Keystead open until {}", when_words(now, at, offset))
                }
            }),
            act_by: rec.act_by.filter(|_| rec.is_open()),
            restored: rec.restored,
            problem: rec.problem.clone(),
            created: rec.created,
        }
    }

    /// The viewer's UTC offset in minutes, if the page has said.
    fn utc_offset(&self) -> Option<i32> {
        let offset = self.utc_offset.load(Ordering::Relaxed);
        (offset != i32::MIN).then_some(offset)
    }

    /// The page tells Rust its time zone (minutes east of UTC), for
    /// deadlines in local clock time. A display hint only.
    pub fn set_utc_offset(&self, minutes: i32) {
        if (-14 * 60..=14 * 60).contains(&minutes) {
            self.utc_offset.store(minutes, Ordering::Relaxed);
        }
    }

    // ---- Records -------------------------------------------------------

    /// Loads the sealed records when the wallet opens (an unreadable file
    /// is logged and left alone: the notes on chain bring swaps back), and
    /// registers every open swap's watches again (`wallet.db` and the
    /// watch list aren't sealed).
    pub(crate) fn open_swaps(&self) {
        let _ = self.with_wallet(|active| {
            let book = match active.wallet.load_swap_records() {
                Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                    self.activity.push("The swap records could not be read");
                    SwapBook::default()
                }),
                Ok(None) => SwapBook::default(),
                Err(_) => {
                    self.activity
                        .push("The swap records could not be read; looking for swaps on chain");
                    SwapBook::default()
                }
            };
            {
                let mut btc = lock(&self.btc);
                let mut ltc = lock(&self.ltc);
                for rec in book.records.iter().filter(|r| r.is_open()) {
                    let (side, _) = split_sides(rec.coin, &mut btc, &mut ltc);
                    let _ = register(&mut active.wallet, side, rec);
                }
            }
            *lock(&self.swaps) = Some(book);
            *lock(&self.swaps_scanned) = None;
            Ok(())
        });
    }

    /// How many swaps of `coin` (BTC or LTC) against KSTD are open (none
    /// while the wallet is locked: the records aren't loaded): what keeps
    /// that coin running whatever its setting says.
    pub(crate) fn open_swap_count_of(&self, coin: Asset) -> usize {
        lock(&self.swaps).as_ref().map_or(0, |b| {
            b.records
                .iter()
                .filter(|r| r.is_open() && r.coin == coin)
                .count()
        })
    }

    /// Registers every open swap's watches again, for a Bitcoin or Litecoin
    /// side just opened (pentest P-2). Idempotent. Lock order: `btc`,
    /// `swaps`, then `ltc`.
    pub(crate) fn register_open_swaps(&self) {
        let _ = self.with_wallet(|active| {
            let mut btc = lock(&self.btc);
            let swaps = lock(&self.swaps);
            let mut ltc = lock(&self.ltc);
            if let Some(book) = swaps.as_ref() {
                for rec in book.records.iter().filter(|r| r.is_open()) {
                    let (side, _) = split_sides(rec.coin, &mut btc, &mut ltc);
                    let _ = register(&mut active.wallet, side, rec);
                }
            }
            Ok(())
        });
    }

    /// Seals `book` and writes `swaps-due.json`.
    pub(crate) fn save_book(&self, wallet: &Wallet, book: &SwapBook) -> Result<(), UserError> {
        let bytes = serde_json::to_vec(book).map_err(say)?;
        wallet.save_swap_records(&bytes).map_err(say)?;
        write_due(&self.wallet_dir, book);
        Ok(())
    }

    /// Records a payment of `coin` this wallet sent (for a later speed-up).
    pub(crate) fn record_btc_send(
        &self,
        coin: Coin,
        wallet: &Wallet,
        txid: keystead_btc::bitcoin::Txid,
        to: String,
        amount: u64,
    ) {
        let mut swaps = lock(&self.swaps);
        let Some(book) = swaps.as_mut() else {
            return;
        };
        let sends = book.sends_mut(coin);
        sends.push(BtcSendRecord {
            txid: txid.to_string(),
            to,
            amount,
        });
        let excess = sends.len().saturating_sub(MAX_BTC_SENDS_KEPT);
        sends.drain(..excess);
        if self.save_book(wallet, book).is_err() {
            self.activity.push("The swap records could not be saved");
        }
    }

    /// This wallet's sealed record of a payment of `coin`: where and how
    /// much. A Bitcoin record never answers for Litecoin, nor the reverse.
    pub(crate) fn btc_send_record(
        &self,
        coin: Coin,
        txid: &keystead_btc::bitcoin::Txid,
    ) -> Option<(String, u64)> {
        let text = txid.to_string();
        lock(&self.swaps).as_ref().and_then(|book| {
            book.sends(coin)
                .iter()
                .rev()
                .find(|s| s.txid == text)
                .map(|s| (s.to.clone(), s.amount))
        })
    }

    pub(crate) fn btc_sent_txids(&self, coin: Coin) -> Vec<keystead_btc::bitcoin::Txid> {
        lock(&self.swaps).as_ref().map_or(Vec::new(), |book| {
            book.sends(coin)
                .iter()
                .filter_map(|s| s.txid.parse().ok())
                .collect()
        })
    }

    // ---- Starting a swap ---------------------------------------------------

    /// Reserves a swap counter and gives its public parts, for agreeing
    /// terms. Each counter is one swap and one note, never locked twice
    /// (its note's keystream depends on it), so it is marked used at once.
    /// One reserved this session and not started yet is handed out again
    /// rather than a new one; wallet-core gives an unused one from an
    /// earlier session again, and limits new ones (ADR 0093, pentest
    /// P-3): a page calling this over and over can't push a real swap past
    /// a restore's scan. Picked and kept under the session lock, as
    /// `start_swap` takes a counter out under it, so one counter can't be
    /// started twice (review of #42).
    pub fn reserve_swap_keys(&self) -> Result<SwapKeys, UserError> {
        // Not only the screen: the commands refuse too (checklist 1.6).
        if !crate::swaps_open(self.network) {
            return Err(crate::SWAPS_CLOSED.into());
        }
        // Bitcoin or Litecoin on: the swap started with these keys checks
        // its own coin.
        self.btc_gate()
            .or_else(|e| self.ltc_gate().map_err(|_| e))?;
        self.with_wallet(|active| {
            // Counters with a record, open or ended, are never given again.
            // ...nor the counter of this wallet's swap-board offer: its key
            // and hash are on the board, for the swap its accept starts.
            let held = lock(&self.swaps)
                .as_ref()
                .and_then(|b| b.offer.as_ref())
                .map(|o| o.counter);
            let recorded: BTreeSet<u32> =
                lock(&self.swaps).as_ref().map_or_else(BTreeSet::new, |b| {
                    b.records
                        .iter()
                        .map(|r| r.counter)
                        .chain(held)
                        .chain(b.retired_counters.iter().copied())
                        .collect()
                });
            let mut reserved = lock(&self.reserved_counters);
            let n = match reserved.iter().copied().find(|n| Some(*n) != held) {
                Some(n) => n,
                None => active.wallet.reserve_swap_counter(&recorded).map_err(say)?,
            };
            reserved.insert(n);
            Ok(SwapKeys {
                counter: n,
                public_key: hex::encode(active.wallet.swap_public_key(n).map_err(say)?),
                hash: hex::encode(active.wallet.swap_hash(n)),
            })
        })
    }

    /// Starts a swap on terms already agreed, once the user approves it
    /// through `approver`. A maker locks at once; a taker's lock follows
    /// automatically once the other side's lock is final (it is part of
    /// the swap approved here). At most [`MAX_OPEN_SWAPS`] open at once.
    pub fn start_swap(
        &self,
        approver: &dyn Approver,
        terms: SwapTerms,
    ) -> Result<SwapItem, UserError> {
        self.start_swap_inner(approver, terms, None)
    }

    /// [`Self::start_swap`] for a taker accepting a board offer: it gives
    /// up waiting for the maker's lock after `gives_up` blocks of the first
    /// chain (the maker's confirm window and a block's worth), not a
    /// quarter of the lock's window.
    pub(crate) fn start_swap_from_offer(
        &self,
        approver: &dyn Approver,
        terms: SwapTerms,
        gives_up: u64,
    ) -> Result<SwapItem, UserError> {
        self.start_swap_inner(approver, terms, Some(gives_up))
    }

    /// Swap `counter`'s public key and hash, as raw bytes (for an offer).
    pub(crate) fn swap_keys_for(&self, counter: u32) -> Result<([u8; 33], [u8; 32]), UserError> {
        self.with_wallet(|active| {
            Ok((
                active.wallet.swap_public_key(counter).map_err(say)?,
                active.wallet.swap_hash(counter),
            ))
        })
    }

    /// The gate of a swap this wallet starts: `coin`'s side (Bitcoin's or
    /// Litecoin's), then, as the taker giving `give`,
    /// [`taker_may_give`].
    pub(crate) fn swap_gate(&self, coin: Asset, maker: bool, give: Asset) -> Result<(), UserError> {
        self.coin_gate(coin)?;
        if !maker {
            taker_may_give(self.network, give)?;
        }
        Ok(())
    }

    /// The gate of `coin`'s side: Bitcoin's or Litecoin's.
    pub(crate) fn coin_gate(&self, coin: Asset) -> Result<(), UserError> {
        match coin {
            Asset::Btc => self.btc_gate(),
            Asset::Ltc => self.ltc_gate(),
            Asset::Kstd => Err(SWAP_COINS.into()),
        }
    }

    /// The tip of `coin`'s chain, from its open side.
    pub(crate) fn coin_tip(&self, coin: Asset) -> Result<u32, UserError> {
        match coin {
            Asset::Btc => self.with_btc(|side| Ok(side.tip())),
            Asset::Ltc => self.with_ltc(|side| Ok(side.tip())),
            Asset::Kstd => Err(SWAP_COINS.into()),
        }
    }

    fn start_swap_inner(
        &self,
        approver: &dyn Approver,
        terms: SwapTerms,
        gives_up: Option<u64>,
    ) -> Result<SwapItem, UserError> {
        if !crate::swaps_open(self.network) {
            return Err(crate::SWAPS_CLOSED.into());
        }
        let coin = swap_coin(terms.give, terms.get)?;
        self.swap_gate(coin, terms.maker, terms.give)?;
        self.ready_to_send()?;
        let open = lock(&self.swaps)
            .as_ref()
            .map_or(0, |b| b.records.iter().filter(|r| r.is_open()).count());
        if open >= MAX_OPEN_SWAPS {
            return Err(format!(
                "At most {MAX_OPEN_SWAPS} swaps can be open at once. Wait for one to finish."
            ));
        }
        if !lock(&self.reserved_counters).contains(&terms.counter) {
            return Err("Those swap terms weren't made for this session; start again.".into());
        }
        let get = if terms.give == Asset::Kstd {
            coin
        } else {
            Asset::Kstd
        };
        let give_amount = terms.give.parse(&terms.give_amount)?;
        let get_amount = get.parse(&terms.get_amount)?;
        let their_key =
            hex33(terms.their_key.trim()).ok_or("The other side's swap key isn't valid.")?;
        let coin_tip = self.coin_tip(coin)?;
        let kstd_tip = self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
        let rec = self.with_wallet(|active| {
            let n = terms.counter;
            let own_hash = active.wallet.swap_hash(n);
            let hash = match (terms.maker, terms.hash.as_deref()) {
                (true, None) => own_hash,
                (true, Some(h)) if hex32(h.trim()) == Some(own_hash) => own_hash,
                (true, Some(_)) => return Err("That hash isn't this wallet's for the swap.".into()),
                (false, Some(h)) => hex32(h.trim()).ok_or("The swap's hash isn't valid.")?,
                (false, None) => return Err("A taker needs the maker's hash.".into()),
            };
            let mut rec = SwapRecord {
                counter: n,
                maker: terms.maker,
                give: terms.give,
                give_amount,
                get_amount,
                their_key: hex::encode(their_key),
                hash: hex::encode(hash),
                our_timeout: terms.our_timeout,
                their_timeout: terms.their_timeout,
                kstd_from: kstd_tip,
                btc_from: if coin == Asset::Btc { coin_tip } else { 0 },
                coin,
                ltc_from: if coin == Asset::Ltc { coin_tip } else { 0 },
                taker_gives_up_at: 0,
                created: unix_now(),
                our_lock_txid: None,
                spend: None,
                outcome: None,
                restored: false,
                problem: None,
                act_by: None,
                told: Vec::new(),
            };
            check_timeouts(&rec)?;
            let first = rec.first_asset();
            let (maker_timeout, _) = if rec.maker {
                (rec.our_timeout, rec.their_timeout)
            } else {
                (rec.their_timeout, rec.our_timeout)
            };
            // A taker gives up if the first lock isn't seen within a quarter
            // of its window (nothing of ours is locked then).
            let quarter = rec.window(first, maker_timeout) / 4;
            rec.taker_gives_up_at = match first {
                Asset::Kstd => kstd_tip,
                Asset::Btc | Asset::Ltc => u64::from(coin_tip),
            }
            .saturating_add(gives_up.map_or(quarter, |g| g.min(quarter)));
            // Both locks are buildable (valid keys and waits).
            let note = rec.note()?;
            rec.htlc(&active.wallet, &note, true)?;
            active.wallet.swap_lock(n, &note).map_err(say)?;
            Ok(rec)
        })?;
        let approval = swap_approval(&rec, unix_now(), self.utc_offset());
        if !self.ask(approver, &approval)? {
            return Err("You didn't approve it, so the swap wasn't started.".into());
        }
        // Written before anything is locked (atomic-swaps.md §5).
        self.with_wallet(|active| {
            if !lock(&self.reserved_counters).remove(&rec.counter) {
                return Err("Those swap terms were already used; start again.".into());
            }
            let mut btc = lock(&self.btc);
            let mut swaps = lock(&self.swaps);
            let mut ltc = lock(&self.ltc);
            let book = swaps.get_or_insert_with(SwapBook::default);
            // One swap per counter, whatever the reserved set says (review
            // of #42): a second record would share the first's secret.
            let locked = active
                .wallet
                .safety_state()
                .map_err(say)?
                .is_swap_locked(rec.counter);
            if locked || book.records.iter().any(|r| r.counter == rec.counter) {
                return Err("Those swap terms were already used; start again.".into());
            }
            book.known.insert(rec.counter);
            book.records.push(rec.clone());
            self.save_book(&active.wallet, book)?;
            let (side, _) = split_sides(rec.coin, &mut btc, &mut ltc);
            register(&mut active.wallet, side, &rec)?;
            Ok(())
        })?;
        self.activity.push("A swap was started");
        let mut notices = Vec::new();
        if rec.maker {
            // The maker locks first, now: the lock was approved above.
            let locked = self.with_wallet(|active| {
                let mut btc = lock(&self.btc);
                let mut swaps = lock(&self.swaps);
                let mut ltc = lock(&self.ltc);
                let book = swaps.as_mut().ok_or("The swap records aren't open.")?;
                let stored = book
                    .records
                    .iter_mut()
                    .find(|r| r.counter == rec.counter)
                    .ok_or("The swap record went missing.")?;
                let (side, others) = split_sides(stored.coin, &mut btc, &mut ltc);
                let result = self.lock_ours(&mut active.wallet, side, &others, stored);
                if let Err(e) = &result {
                    stored.problem = Some(e.clone());
                    // Only a lock that never went out ends the swap (S-2).
                    // One that may have stays open: watched, and refunded
                    // at its deadline if nobody takes it.
                    if stored.our_lock_txid.is_none() {
                        stored.outcome = Some("nothing_locked".into());
                    }
                }
                let maybe_sent = stored.our_lock_txid.is_some();
                let book_copy = book.clone();
                self.save_book(&active.wallet, &book_copy)?;
                match result {
                    Err(e) if maybe_sent => {
                        self.activity
                            .push(format!("Swap lock sent, but not recorded cleanly: {e}"));
                        Ok(())
                    }
                    other => other,
                }
            });
            if let Err(e) = locked {
                return Err(format!(
                    "The swap couldn't lock your {}: {e}",
                    rec.give.ticker()
                ));
            }
            notices.push((
                NoticeKind::Swap,
                "Swap started".to_string(),
                format!(
                    "Your {} is locked. Keep Keystead open until the swap says Done.",
                    rec.give.ticker()
                ),
            ));
        }
        self.add_notices(notices);
        self.swap_detail(rec.counter)?
            .ok_or_else(|| "The swap record went missing.".to_string())
    }

    /// The network the S-1 lock gate applies (tests can hold a regtest
    /// swap back as if on a public network).
    fn gate_network(&self) -> Network {
        #[cfg(test)]
        if let Some(network) = *lock(&self.gate_network_for_tests) {
            return network;
        }
        self.network
    }

    /// KSTD's mean block spacing over the last voter period, from block
    /// timestamps (S-4). `None` on regtest (blocks are made by hand there)
    /// or before the chain is that long.
    pub(crate) fn kstd_block_secs(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(secs) = *lock(&self.kstd_secs_for_tests) {
            return Some(secs);
        }
        if self.network == Network::Regtest {
            return None;
        }
        self.with_source(|source| {
            let (tip, tip_hash) = source.tip().ok()?;
            let start = tip.checked_sub(KSTD_PACE_SPAN)?;
            let newest = source.header(&tip_hash).ok()??.header.time;
            let hash = source.block_hash(start).ok()??;
            let oldest = source.header(&hash).ok()??.header.time;
            Some(newest.saturating_sub(oldest) / KSTD_PACE_SPAN)
        })
    }

    /// The least gap, in seconds, between the taker's refund and the
    /// maker's that the taker locks with (S-4): [`MIN_DEADLINE_GAP_SECS`],
    /// or only "the right order" on regtest, where windows are minutes.
    fn min_deadline_gap(&self) -> i128 {
        if self.network == Network::Regtest {
            0
        } else {
            i128::from(MIN_DEADLINE_GAP_SECS)
        }
    }

    /// The pessimistic gap between the two refunds if the taker locked now
    /// ([`deadline_gap_secs`]); `None` before the first lock is seen.
    fn deadline_gap(rec: &SwapRecord, a: &Assessment) -> Option<i128> {
        let first = seen(&a.view.first)?;
        let first_asset = rec.first_asset();
        let second_asset = rec.other(first_asset);
        let pace = |asset: Asset| Pace {
            nominal_secs: asset.block_secs(),
            measured_secs: if asset == Asset::Kstd {
                a.tips.kstd_secs
            } else {
                None
            },
        };
        let first_left = first.refund_at.saturating_sub(a.view.first_height);
        let (second_left, mining) = match second_asset {
            // Relative: it starts once our lock is mined.
            Asset::Kstd => (u64::from(rec.our_timeout), KSTD_LOCK_MINING_SECS),
            // Absolute height, fixed when the swap was set up.
            Asset::Btc | Asset::Ltc => (
                u64::from(rec.our_timeout).saturating_sub(a.view.second_height),
                0,
            ),
        };
        Some(deadline_gap_secs(
            first_left,
            &pace(first_asset),
            second_left,
            &pace(second_asset),
            mining,
        ))
    }

    /// Asks the mempools about the locks of open swaps where this wallet is
    /// the taker and gave BTC or LTC, until each one's secret is known or
    /// its lock is spent in a block (ADR 0117 mempool watch). The requests run with no
    /// lock held (review F-4): the targets are read under the locks, the
    /// sources asked, and what they showed kept under the coin's lock.
    pub(crate) fn mempool_pass(&self) {
        #[cfg(test)]
        if self.mempool_blind_for_tests.load(Ordering::SeqCst) {
            return;
        }
        let jobs = {
            let session = lock(&self.session);
            let Some(active) = session.as_ref() else {
                return;
            };
            let btc = lock(&self.btc);
            let swaps = lock(&self.swaps);
            let ltc = lock(&self.ltc);
            let Some(book) = swaps.as_ref() else { return };
            Self::mempool_targets(&active.wallet, btc.as_ref(), ltc.as_ref(), book)
        };
        for (coin, watch, targets) in jobs {
            let report = watch.check(&targets);
            let mut side = match coin {
                Asset::Ltc => lock(&self.ltc),
                _ => lock(&self.btc),
            };
            if let Some(side) = side.as_mut() {
                side.store_mempool(&targets, report);
            }
        }
    }

    /// Each open coin's due checks: its watch and the locks to ask about.
    fn mempool_targets(
        wallet: &Wallet,
        btc: Option<&BtcSide>,
        ltc: Option<&BtcSide>,
        book: &SwapBook,
    ) -> Vec<(Asset, keystead_btc::MempoolWatch, Vec<MempoolTarget>)> {
        let mut targets: [Vec<MempoolTarget>; 2] = Default::default();
        for rec in book.records.iter().filter(|r| {
            r.is_open() && !r.maker && r.give != Asset::Kstd && r.our_lock_txid.is_some()
        }) {
            let Ok(note) = rec.note() else { continue };
            let Ok(htlc) = rec.htlc(wallet, &note, true) else {
                continue;
            };
            let Some(side) = (match rec.coin {
                Asset::Ltc => ltc,
                _ => btc,
            }) else {
                continue;
            };
            if side.mempool_secret(&note.hash).is_some() {
                continue;
            }
            let Some(watched) = side.watch.get(&htlc) else {
                continue;
            };
            // Spent in a block: the light client reads it from there.
            if watched.spends().iter().any(|s| s.height.is_some()) {
                continue;
            }
            let Ok(Some(funding)) = watched.funding(Sats::from_sat(rec.give_amount)) else {
                continue;
            };
            let outpoint = funding.funding.outpoint();
            targets[usize::from(rec.coin == Asset::Ltc)].push(MempoolTarget { htlc, outpoint });
        }
        let [btc_targets, ltc_targets] = targets;
        let mut jobs = Vec::new();
        for (coin, side, targets) in [
            (Asset::Btc, btc, btc_targets),
            (Asset::Ltc, ltc, ltc_targets),
        ] {
            if let Some(side) = side.filter(|s| !targets.is_empty() && s.mempool_due()) {
                jobs.push((coin, side.mempool_watch(), targets));
            }
        }
        jobs
    }

    /// Sends this wallet's own lock for `rec`. `side` is the open side of
    /// the swap's coin; `others` the user's wallets of the other coins, for
    /// the sign-off's history floor (review of L4, M1).
    fn lock_ours(
        &self,
        wallet: &mut Wallet,
        side: Option<&mut BtcSide>,
        others: &[&BtcWallet],
        rec: &mut SwapRecord,
    ) -> Result<(), UserError> {
        let note = rec.note()?;
        let n = rec.counter;
        let txid = match rec.give {
            Asset::Kstd => {
                let prepared = wallet
                    .prepare_swap_lock(
                        n,
                        &note,
                        Amount::from_units(rec.give_amount),
                        &SendOptions::default(),
                    )
                    .map_err(say)?;
                let txid = prepared.tx().txid().to_string();
                match self.with_source(|source| wallet.send(prepared, source)) {
                    Ok(sent) => sent.to_string(),
                    // The broadcast itself failed: nothing went out.
                    Err(e @ keystead_wallet_core::WalletError::Source(_)) => return Err(say(e)),
                    // Out, then a local record failed (S-2): the lock is
                    // real, so the swap stays open on it and keeps going.
                    Err(e) => {
                        rec.our_lock_txid = Some(txid);
                        return Err(say(e));
                    }
                }
            }
            Asset::Btc | Asset::Ltc => {
                let litecoin = rec.give == Asset::Ltc;
                let side = side.ok_or_else(|| format!("{} isn't open.", rec.give.name()))?;
                let rate = side.fee_rate();
                let price_note = if litecoin {
                    crate::ltc::ltc_price_note(wallet)
                } else {
                    crate::btc::stale_price_note(wallet)
                };
                let in_words = |text: String| {
                    if litecoin {
                        crate::ltc::as_litecoin(text)
                    } else {
                        text
                    }
                };
                // Counted as the coin locked, at its own price, with the
                // other coin's wallet in the history floor.
                let prepared = wallet
                    .prepare_btc_swap_lock(
                        &mut side.wallet,
                        others,
                        n,
                        &note,
                        Sats::from_sat(rec.give_amount),
                        rate,
                    )
                    .map_err(|e| in_words(crate::btc::say_priced(e, price_note)))?;
                // Sent without a dialog (approved when the swap was taken),
                // so a stale price is said in the activity log.
                if let Some(note) = prepared.counted_at().and_then(crate::btc::price_note) {
                    self.activity
                        .push(format!("Swap lock sent. {}", in_words(note)));
                }
                let tx = prepared.tx().clone();
                let txid = tx.compute_txid();
                // A broadcast that timed out may still go out: the light
                // client keeps a transaction no peer took in time and hands
                // it on later (BTC review B-1). So it is kept as sent
                // (counted, its coins spent) and the swap stays open on it,
                // never closed as "nothing locked" (S-2).
                match side.broadcast(&tx) {
                    Ok(()) => {}
                    Err(e) if crate::btc::broadcast_timed_out(&e) => {
                        side.watch.record_broadcast(&tx, unix_now());
                        rec.our_lock_txid = Some(txid.to_string());
                        side.resent.insert(txid);
                        let _ = wallet.btc_sent(prepared, &mut side.wallet);
                        return Err(e);
                    }
                    // Anything else: nothing left the wallet (review F-2).
                    Err(e) => {
                        let _ = wallet.btc_not_sent(prepared);
                        return Err(e);
                    }
                }
                rec.our_lock_txid = Some(txid.to_string());
                side.resent.insert(txid);
                wallet
                    .btc_sent(prepared, &mut side.wallet)
                    .map_err(say)?
                    .to_string()
            }
        };
        rec.our_lock_txid = Some(txid);
        rec.problem = None;
        Ok(())
    }

    // ---- The watcher ---------------------------------------------------

    /// Checks every open swap and does what each needs (lock, claim,
    /// refund, bump), then returns the notices raised. Called from the
    /// background loop after each sync, and first after a wake or restart,
    /// before chat (ADR 0090 #8). Records are saved after any change.
    pub fn swap_tick(&self) -> Vec<Notice> {
        self.mempool_pass();
        // The held-back locks are worked out afresh each tick (merge review
        // H-1): until this tick has, nothing is offered, so a tick that
        // fails part-way leaves no stale list (review of the fix, M1). Each
        // lock is taken alone, so the documented lock order holds.
        if let Some(side) = lock(&self.btc).as_mut() {
            side.hold_back = None;
        }
        if let Some(side) = lock(&self.ltc).as_mut() {
            side.hold_back = None;
        }
        let found = self.swap_tick_inner().unwrap_or_else(|e| {
            self.activity.push(format!("Swap check failed: {e}"));
            Vec::new()
        });
        self.swaps_checked.store(true, Ordering::SeqCst);
        // A swap found on chain (a restore with Bitcoin off) keeps Bitcoin
        // on: open it now, outside the tick's locks, so its contracts are
        // watched and the next scan sees Bitcoin's own notes (review of
        // #42).
        // Each "is it open?" is read into a local first: a guard taken in an
        // `if` condition lives through the whole condition, and the gates
        // take `swaps` (review: `ltc` then `swaps` against the documented
        // btc, swaps, ltc order deadlocked the watcher).
        let btc_closed = lock(&self.btc).is_none();
        if btc_closed && self.btc_gate().is_ok() {
            self.open_btc();
        }
        // ...and a Litecoin swap keeps Litecoin on.
        let ltc_closed = lock(&self.ltc).is_none();
        if ltc_closed && self.ltc_gate().is_ok() {
            self.open_ltc();
        }
        self.add_notices(found)
    }

    /// Whether swaps were checked since the wallet opened or the computer
    /// woke. Chat waits for it (ADR 0090 #8).
    pub fn swaps_checked(&self) -> bool {
        self.swaps_checked.load(Ordering::SeqCst)
    }

    /// The computer woke from sleep (the shell saw the clock jump): swaps
    /// are checked first again.
    pub fn note_wake(&self) {
        self.swaps_checked.store(false, Ordering::SeqCst);
    }

    fn swap_tick_inner(&self) -> Result<Vec<(NoticeKind, String, String)>, UserError> {
        // Read before any of the tick's locks: it asks the chain source.
        let kstd_secs = self.kstd_block_secs();
        let mut session = lock(&self.session);
        let Some(active) = session.as_mut() else {
            return Ok(Vec::new());
        };
        let wallet = &mut active.wallet;
        let mut btc_guard = lock(&self.btc);
        let mut swaps = lock(&self.swaps);
        let Some(book) = swaps.as_mut() else {
            return Ok(Vec::new());
        };
        // `ltc` last (lock order: `btc`, `swaps`, `ltc`).
        let mut ltc_guard = lock(&self.ltc);
        let mut changed = false;
        let tips = Tips {
            kstd: wallet.synced_height().map_err(say)?,
            btc: btc_guard.as_ref().map_or(0, |s| u64::from(s.tip())),
            ltc: ltc_guard.as_ref().map_or(0, |s| u64::from(s.tip())),
            kstd_secs,
        };
        // Restore: notes on chain become records again (each new tip).
        let scanned = (tips.kstd, tips.btc, tips.ltc);
        if *lock(&self.swaps_scanned) != Some(scanned) {
            changed |=
                self.merge_recovered(wallet, btc_guard.as_mut(), ltc_guard.as_mut(), book, tips)?;
            *lock(&self.swaps_scanned) = Some(scanned);
        }
        let mut notices = Vec::new();
        let now = unix_now();
        // Taker locks the light clients must not offer again by themselves
        // (merge review H-1): see `BtcSide::hold_back`.
        let mut holds = LockHolds::default();
        for rec in book.records.iter_mut().filter(|r| r.is_open()) {
            let before = rec.clone();
            let (mut side, others) = split_sides(rec.coin, &mut btc_guard, &mut ltc_guard);
            let assessed = self.assess(wallet, side.as_deref(), rec, tips);
            let a = match assessed {
                Ok(a) => a,
                Err(e) => {
                    // Not known to be safe: held back.
                    holds.sort(rec, None);
                    if rec.problem.as_deref() != Some(e.as_str()) {
                        rec.problem = Some(e);
                    }
                    changed |= *rec != before;
                    continue;
                }
            };
            if let Some(side) = side.as_deref() {
                let configured = side.mempool_sources();
                let watching = !rec.maker && rec.give != Asset::Kstd && rec.our_lock_txid.is_some();
                if watching
                    && configured > 0
                    && side.mempool_last.is_some_and(|(answering, _, _)| {
                        answering < crate::mempool_watch::needed(configured)
                    })
                    && a.secret.is_none()
                    && rec.tell_once("watch_down")
                {
                    notices.push((
                        NoticeKind::Security,
                        "A swap can't be fully watched".to_string(),
                        format!(
                            "Keystead can't reach enough services to check the {} network for \
                             a hidden claim of your lock. Keep the app open; it keeps trying.",
                            rec.give.name()
                        ),
                    ));
                }
            }
            let result = self.act(wallet, side.as_deref_mut(), &others, rec, &a, &mut notices);
            if let Err(e) = result {
                let key = format!("problem:{e}");
                if rec.tell_once(&key) {
                    notices.push((
                        NoticeKind::Security,
                        "A swap needs attention".to_string(),
                        format!("Keystead couldn't act on a swap yet: {e} It will keep trying."),
                    ));
                }
                rec.problem = Some(e);
            }
            // The deadline as it stands after acting.
            let after = self.assess(wallet, side.as_deref(), rec, tips).ok();
            if let Some(after) = &after {
                rec.act_by = Self::deadline_and_status(self.gate_network(), rec, after, now).0;
            }
            let safe = after
                .as_ref()
                .is_some_and(|after| self.taker_lock_still_safe(rec, after));
            holds.sort(rec, Some(safe));
            changed |= *rec != before;
        }
        // From now on this session, the light clients may offer their own
        // pending payments again, all but these.
        if let Some(side) = btc_guard.as_mut() {
            side.hold_back = Some(holds.for_side(0, side));
        }
        if let Some(side) = ltc_guard.as_mut() {
            side.hold_back = Some(holds.for_side(1, side));
        }
        // Finished swaps stop being watched, and only the newest are kept.
        for rec in book.records.iter().filter(|r| !r.is_open()) {
            let (side, _) = split_sides(rec.coin, &mut btc_guard, &mut ltc_guard);
            unregister(wallet, side, rec);
        }
        let done: Vec<usize> = book
            .records
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_open())
            .map(|(i, _)| i)
            .collect();
        if done.len() > MAX_DONE_KEPT {
            let drop: BTreeSet<usize> =
                done[..done.len() - MAX_DONE_KEPT].iter().copied().collect();
            let mut index = 0;
            book.records.retain(|_| {
                let keep = !drop.contains(&index);
                index += 1;
                keep
            });
            changed = true;
        }
        if changed {
            self.save_book(wallet, book)?;
        }
        Ok(notices)
    }

    /// Does what `a.action` says for `rec`, and keeps a pending spend
    /// moving.
    fn act(
        &self,
        wallet: &mut Wallet,
        side: Option<&mut BtcSide>,
        others: &[&BtcWallet],
        rec: &mut SwapRecord,
        a: &Assessment,
        notices: &mut Vec<(NoticeKind, String, String)>,
    ) -> Result<(), UserError> {
        let (give, get) = (rec.give.ticker(), rec.get().ticker());
        match a.action {
            Action::Wait | Action::LockFirst => {
                let mut side = side;
                if a.ours.lock == Lock::Sent
                    && rec.give != Asset::Kstd
                    && (rec.maker || self.taker_lock_still_safe(rec, a))
                {
                    if let Some(side) = side.as_deref_mut() {
                        Self::resend_lock(side, rec);
                    }
                }
                if rec.spend.is_some() {
                    self.keep_spend_moving(wallet, side, rec, a)?;
                }
                Ok(())
            }
            Action::LockSecond => {
                // Swap review S-1, review L-1 (owner, 2026-12-01): a taker swap
                // opened before this gate (on an older release, or waiting
                // on the maker's lock) never sends a BTC or LTC lock off
                // regtest: the same check as a new swap. That is the HTLC's
                // safe path: the taker never commits, and any KSTD the
                // maker locked comes back to it at its own deadline. The
                // record stays open and watched, and the swap's own rules
                // end it as "nothing locked" once its window to lock has
                // passed, so a lock an older release sent without recording
                // it (crash, failed save) is still seen and refunded rather
                // than left unwatched (L-1 review, Low). A swap whose lock
                // was already sent is left alone.
                if let Err(why) = may_lock_second(self.gate_network(), rec) {
                    // No `problem`: a planned, safe pause, not a fault; the
                    // status line says "Paused" (gate review, Low 1).
                    if rec.tell_once(GATED) {
                        notices.push((
                            NoticeKind::Swap,
                            "Swap: your lock won't be sent".to_string(),
                            format!(
                                "Nothing of yours is locked. {why} This swap ends by itself \
                                 once its time to lock has passed."
                            ),
                        ));
                    }
                    return Ok(());
                }
                // A taker giving BTC or LTC locks only while the mempool
                // watch works (ADR 0117 mempool watch, `htlc-pinning.md` item 4): a
                // pinned claim is invisible to the light client.
                let mut side = side;
                if rec.give != Asset::Kstd {
                    if let Some(side) = side.as_deref_mut() {
                        let configured = side.mempool_sources();
                        let checked = configured > 0 || self.network != Network::Regtest;
                        if checked
                            && side.mempool_alive() < crate::mempool_watch::needed(configured)
                        {
                            let why = format!(
                                "Keystead can't check the {} network for a hidden claim right \
                                 now, so your lock waits. Nothing of yours is locked.",
                                rec.give.name()
                            );
                            if rec.problem.as_deref() != Some(why.as_str()) {
                                rec.problem = Some(why);
                            }
                            return Ok(());
                        }
                    }
                }
                // The real gap between the two refunds (S-4): measured, not
                // assumed. Too thin, and a maker can refund its own lock and
                // still claim ours; the swap ends with nothing locked.
                if let Some(gap) = Self::deadline_gap(rec, a) {
                    if gap < self.min_deadline_gap() {
                        rec.outcome = Some("nothing_locked".into());
                        rec.problem = None;
                        rec.act_by = None;
                        if rec.tell_once("gap") {
                            notices.push((
                                NoticeKind::Swap,
                                "Swap ended".to_string(),
                                format!(
                                    "The time left on their {get} lock is too short next to \
                                     yours, so your {give} wasn't locked. Nothing of yours was \
                                     locked."
                                ),
                            ));
                        }
                        return Ok(());
                    }
                }
                self.lock_ours(wallet, side, others, rec)?;
                if rec.tell_once("locked") {
                    notices.push((
                        NoticeKind::Swap,
                        "Swap: your lock was sent".to_string(),
                        format!(
                            "Their {get} is locked and final, so your {give} is now locked too."
                        ),
                    ));
                }
                Ok(())
            }
            Action::ClaimFirst | Action::ClaimSecond => {
                let secret = a.secret.ok_or("The swap's secret isn't known yet.")?;
                self.spend(wallet, side, rec, a, Some(secret))?;
                if rec.tell_once("claim") {
                    notices.push((
                        NoticeKind::Swap,
                        format!("Swap: collecting your {get}"),
                        format!("Keystead sent the claim for your {get}. Keep it open until it confirms."),
                    ));
                }
                Ok(())
            }
            Action::RefundFirst | Action::RefundSecond => {
                self.spend(wallet, side, rec, a, None)?;
                if rec.tell_once("refund") {
                    notices.push((
                        NoticeKind::Swap,
                        format!("Swap: taking your {give} back"),
                        format!(
                            "The other side didn't finish in time, so Keystead sent the refund of \
                             your {give}."
                        ),
                    ));
                }
                Ok(())
            }
            Action::Done(outcome) => {
                rec.outcome = Some(
                    match outcome {
                        Outcome::Swapped => "swapped",
                        Outcome::Refunded => "refunded",
                        Outcome::NothingLocked => "nothing_locked",
                        Outcome::Lost => "lost",
                    }
                    .into(),
                );
                rec.spend = None;
                rec.problem = None;
                rec.act_by = None;
                // A swap found finished on restore needs no news.
                if !rec.restored && rec.tell_once("done") {
                    let (title, body) = match outcome {
                        Outcome::Swapped => (
                            "Swap done".to_string(),
                            format!("You received {} {get}.", rec.get().text(rec.get_amount)),
                        ),
                        Outcome::Refunded => (
                            "Swap refunded".to_string(),
                            format!("Your {give} came back to this wallet."),
                        ),
                        Outcome::NothingLocked if rec.told.iter().any(|k| k == GATED) => (
                            "Swap ended".to_string(),
                            format!(
                                "Your {give} lock was held back, so nothing of yours was locked."
                            ),
                        ),
                        Outcome::NothingLocked => (
                            "Swap ended".to_string(),
                            "The other side didn't lock in time. Nothing of yours was locked."
                                .to_string(),
                        ),
                        Outcome::Lost => (
                            "Swap ended badly".to_string(),
                            format!(
                                "Your {give} didn't come back: the swap's deadline passed before \
                                 Keystead could act."
                            ),
                        ),
                    };
                    let kind = if outcome == Outcome::Lost {
                        NoticeKind::Security
                    } else {
                        NoticeKind::Swap
                    };
                    notices.push((kind, title, body));
                }
                self.activity.push("A swap finished");
                Ok(())
            }
        }
    }

    /// Whether a taker's lock, sent but not seen, may still be handed to the
    /// network (review F-2): every condition a first send has, checked
    /// again. Too late, gated, or too thin a gap: it isn't re-sent.
    fn taker_lock_still_safe(&self, rec: &SwapRecord, a: &Assessment) -> bool {
        let mut view = a.view;
        view.second = Lock::NotSent;
        next(rec.role(), &rec.margins(), &view) == Action::LockSecond
            && taker_may_give(self.gate_network(), rec.give).is_ok()
            && Self::deadline_gap(rec, a).is_some_and(|gap| gap >= self.min_deadline_gap())
    }

    /// Our BTC or LTC lock, sent but not seen on its chain, is handed to
    /// the network again once a session (S-2): the light client's own queue
    /// doesn't outlive a restart. The same transaction, never a new one.
    fn resend_lock(side: &mut BtcSide, rec: &SwapRecord) {
        let Some(txid) = rec
            .our_lock_txid
            .as_deref()
            .and_then(|t| t.parse::<keystead_btc::bitcoin::Txid>().ok())
        else {
            return;
        };
        if !side.resent.insert(txid) {
            return;
        }
        if let Some(tx) = side.wallet.transaction(txid) {
            let _ = side.broadcast(&tx);
        }
    }

    /// Sends a claim (`secret`) of the other side's lock, or a refund of
    /// ours, at the chain's fee rate.
    fn spend(
        &self,
        wallet: &mut Wallet,
        side: Option<&mut BtcSide>,
        rec: &mut SwapRecord,
        a: &Assessment,
        secret: Option<[u8; 32]>,
    ) -> Result<(), UserError> {
        let claim = secret.is_some();
        let (asset, sight, lock, htlc, expected) = if claim {
            (
                rec.get(),
                &a.theirs,
                a.theirs_lock.as_ref(),
                a.theirs_htlc.as_ref(),
                rec.get_amount,
            )
        } else {
            (
                rec.give,
                &a.ours,
                a.ours_lock.as_ref(),
                a.ours_htlc.as_ref(),
                rec.give_amount,
            )
        };
        let n = rec.counter;
        let pending = match asset {
            Asset::Kstd => {
                let lock = lock.ok_or("The swap's KSTD lock isn't known.")?;
                let coin = sight
                    .coin
                    .as_ref()
                    .ok_or("The swap's KSTD lock isn't on the chain as agreed.")?;
                let txid = self.with_source(|source| {
                    let prepared = wallet.prepare_swap_spend(
                        n,
                        lock,
                        coin.outpoint,
                        secret,
                        claim.then(|| Amount::from_units(expected)),
                        None,
                        source,
                    )?;
                    wallet.send_swap_spend(prepared, source)
                });
                PendingSpend {
                    claim,
                    txid: txid.map_err(say)?.to_string(),
                    sent_at: a.tips.kstd,
                    tx_hex: None,
                    fee_rate: None,
                }
            }
            Asset::Btc | Asset::Ltc => {
                let name = asset.name();
                let side = side.ok_or_else(|| format!("{name} isn't open."))?;
                let htlc =
                    htlc.ok_or_else(|| format!("The swap's {name} contract isn't known."))?;
                let depth = swap_depth(rec.btc_coin());
                let (tx, rate) = capped(side.swap_fee_rate(), Sats::from_sat(expected), |rate| {
                    match secret {
                        Some(secret) => wallet.btc_swap_claim(
                            &mut side.wallet,
                            &side.watch,
                            n,
                            htlc,
                            Sats::from_sat(expected),
                            depth,
                            &secret,
                            rate,
                        ),
                        None => wallet.btc_swap_refund(
                            &mut side.wallet,
                            &side.watch,
                            n,
                            htlc,
                            Sats::from_sat(expected),
                            rate,
                        ),
                    }
                    .map_err(say)
                })?;
                // A timeout here leaves the spend queued in the light client
                // (BTC review B-1); the next pass builds a competing spend of
                // the same contract, so nothing is paid twice.
                side.broadcast(&tx)?;
                PendingSpend {
                    claim,
                    txid: tx.compute_txid().to_string(),
                    sent_at: a.tips.of(asset),
                    tx_hex: Some(encode::serialize_hex(&tx)),
                    fee_rate: Some(rate.to_sat_per_kwu()),
                }
            }
        };
        rec.spend = Some(pending);
        rec.problem = None;
        Ok(())
    }

    /// A Bitcoin claim or refund not confirmed within 3 blocks (or at the
    /// next block near its deadline) is bumped; a KSTD one not in a block
    /// after 10 blocks is let go, to be sent again.
    fn keep_spend_moving(
        &self,
        wallet: &mut Wallet,
        side: Option<&mut BtcSide>,
        rec: &mut SwapRecord,
        a: &Assessment,
    ) -> Result<(), UserError> {
        let Some(spend) = rec.spend.clone() else {
            return Ok(());
        };
        let asset = if spend.claim { rec.get() } else { rec.give };
        match asset {
            Asset::Kstd => {
                if a.tips.kstd >= spend.sent_at.saturating_add(KSTD_RESEND_AFTER) {
                    rec.spend = None;
                }
                Ok(())
            }
            Asset::Btc | Asset::Ltc => {
                let side = side.ok_or_else(|| format!("{} isn't open.", asset.name()))?;
                let tip = a.tips.of(asset);
                let sight = if spend.claim { &a.theirs } else { &a.ours };
                // Every block once inside the maker's claim margin, not every
                // 3 (S-3): past the deadline the claim can be replaced.
                let near_blocks = BUMP_NEAR_DEADLINE.max(rec.margins().maker_claim_margin);
                let near = seen(&sight.lock)
                    .is_some_and(|s| spend.claim && s.refund_at.saturating_sub(tip) <= near_blocks);
                let due = tip >= spend.sent_at.saturating_add(u64::from(BUMP_AFTER))
                    || (near && tip > spend.sent_at);
                if !due {
                    return Ok(());
                }
                let prev: Transaction = spend
                    .tx_hex
                    .as_deref()
                    .and_then(|h| encode::deserialize_hex(h).ok())
                    .ok_or("damaged swap record")?;
                let (htlc, expected) = if spend.claim {
                    (a.theirs_htlc.as_ref(), rec.get_amount)
                } else {
                    (a.ours_htlc.as_ref(), rec.give_amount)
                };
                // The rate `prev` really paid (its fee was priced on the
                // largest witness, so a little above the one asked for):
                // a replacement must beat that.
                let paid_out = prev
                    .output
                    .iter()
                    .fold(Sats::ZERO, |sum, o| sum.checked_add(o.value).unwrap_or(sum));
                let old = Sats::from_sat(expected)
                    .checked_sub(paid_out)
                    .and_then(|fee| fee.div_by_weight_ceil(prev.weight()))
                    .unwrap_or_else(|| FeeRate::from_sat_per_kwu(spend.fee_rate.unwrap_or(250)));
                let wanted = next_bump(old).max(side.swap_fee_rate());
                let htlc = htlc
                    .ok_or_else(|| format!("The swap's {} contract isn't known.", asset.name()))?;
                let secret = if spend.claim { a.secret } else { None };
                let (tx, rate) = capped(wanted, Sats::from_sat(expected), |rate| {
                    wallet
                        .btc_swap_bump(
                            &mut side.wallet,
                            &side.watch,
                            rec.counter,
                            htlc,
                            Sats::from_sat(expected),
                            &prev,
                            secret.as_ref(),
                            rate,
                        )
                        .map_err(say)
                })?;
                // A replacement must pay more than what it replaces; at
                // the guard's cap it can't, so the earlier one stands.
                if rate <= old {
                    return Ok(());
                }
                // A timeout here leaves the spend queued in the light client
                // (BTC review B-1); the next pass builds a competing spend of
                // the same contract, so nothing is paid twice.
                side.broadcast(&tx)?;
                rec.spend = Some(PendingSpend {
                    txid: tx.compute_txid().to_string(),
                    sent_at: tip,
                    tx_hex: Some(encode::serialize_hex(&tx)),
                    fee_rate: Some(rate.to_sat_per_kwu()),
                    ..spend
                });
                Ok(())
            }
        }
    }

    /// Adds records for swaps found from notes on chain (KSTD, Bitcoin and
    /// Litecoin) that the sealed records don't hold. Whether any was added.
    fn merge_recovered(
        &self,
        wallet: &mut Wallet,
        mut btc: Option<&mut BtcSide>,
        mut ltc: Option<&mut BtcSide>,
        book: &mut SwapBook,
        tips: Tips,
    ) -> Result<bool, UserError> {
        let mut added = Vec::new();
        for found in wallet.recovered_swaps().map_err(say)? {
            if book.known.contains(&found.counter) {
                continue;
            }
            let amount = wallet
                .swap_coins(&found.lock.lock_hash(), 0)
                .map_err(say)?
                .iter()
                .find(|c| c.outpoint.txid == found.txid && c.outpoint.vout == found.vout)
                .map(|c| c.output.amount.units());
            let Some(amount) = amount else { continue };
            // The note says which chain the other side locked on.
            let coin = match found.note.their_coin {
                NoteCoin::Btc => Asset::Btc,
                NoteCoin::Ltc => Asset::Ltc,
            };
            added.push(restored_record(
                found.counter,
                &found.note,
                Asset::Kstd,
                coin,
                amount,
                found.txid.to_string(),
                found.height.saturating_sub(1),
                found.note.their_timeout.saturating_sub(restore_back(coin)),
            ));
        }
        for (coin, side) in [(Asset::Btc, btc.as_deref()), (Asset::Ltc, ltc.as_deref())] {
            let Some(side) = side else { continue };
            for found in wallet.btc_recovered_swaps(&side.wallet).map_err(say)? {
                if book.known.contains(&found.counter) {
                    continue;
                }
                added.push(restored_record(
                    found.counter,
                    &found.note,
                    coin,
                    coin,
                    found.amount.to_sat(),
                    found.txid.to_string(),
                    tips.kstd
                        .saturating_sub(2 * u64::from(found.note.their_timeout) + 1_440),
                    found.note.our_timeout.saturating_sub(restore_back(coin)),
                ));
            }
        }
        let any = !added.is_empty();
        for rec in added {
            if book.known.contains(&rec.counter) {
                continue;
            }
            let side = match rec.coin {
                Asset::Ltc => ltc.as_deref_mut(),
                _ => btc.as_deref_mut(),
            };
            let _ = register(wallet, side, &rec);
            book.known.insert(rec.counter);
            self.activity
                .push("A swap was found from its note on chain");
            book.records.push(rec);
        }
        Ok(any)
    }

    // ---- Lists ---------------------------------------------------------

    /// Every swap kept, newest first, with where it stands in plain words.
    pub fn swaps(&self) -> Result<Vec<SwapItem>, UserError> {
        let counters: Vec<u32> = lock(&self.swaps).as_ref().map_or(Vec::new(), |b| {
            b.records.iter().rev().map(|r| r.counter).collect()
        });
        let mut items = Vec::new();
        for n in counters {
            if let Some(item) = self.swap_detail(n)? {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// One swap, as [`AppCore::swaps`] lists it.
    pub fn swap_detail(&self, counter: u32) -> Result<Option<SwapItem>, UserError> {
        self.with_wallet(|active| {
            let btc = lock(&self.btc);
            let mut swaps = lock(&self.swaps);
            let ltc = lock(&self.ltc);
            let Some(rec) = swaps
                .as_mut()
                .and_then(|b| b.records.iter_mut().find(|r| r.counter == counter))
            else {
                return Ok(None);
            };
            let now = unix_now();
            let tips = Tips {
                kstd: active.wallet.synced_height().map_err(say)?,
                btc: btc.as_ref().map_or(0, |s| u64::from(s.tip())),
                ltc: ltc.as_ref().map_or(0, |s| u64::from(s.tip())),
                kstd_secs: None,
            };
            let mut copy = rec.clone();
            let side = side_of(rec.coin, btc.as_ref(), ltc.as_ref());
            let status = match self.assess(&active.wallet, side, &mut copy, tips) {
                Ok(a) if rec.is_open() => {
                    Self::deadline_and_status(self.gate_network(), &copy, &a, now).1
                }
                Ok(_) | Err(_) => match rec.outcome.as_deref() {
                    Some("swapped") => format!(
                        "Done. You received {} {}.",
                        rec.get().text(rec.get_amount),
                        rec.get().ticker()
                    ),
                    Some("refunded") => format!("Your {} came back.", rec.give.ticker()),
                    Some("nothing_locked") => "Ended: nothing of yours was locked.".into(),
                    Some(_) => format!("Ended without your {} coming back.", rec.give.ticker()),
                    None => rec
                        .problem
                        .clone()
                        .unwrap_or_else(|| "Checking…".to_string()),
                },
            };
            Ok(Some(self.item(rec, status, now)))
        })
    }

    /// Open swaps that need the app, and until when in words: from the
    /// records while unlocked, from `swaps-due.json` while locked. `None`
    /// when no swap is open (the window may close and the app quit).
    pub fn swap_hold(&self) -> Option<SwapHold> {
        let due = match lock(&self.swaps).as_ref() {
            Some(book) => due_of(book),
            None => read_due(&self.wallet_dir)?,
        };
        if due.open == 0 {
            return None;
        }
        let now = unix_now();
        let until = due
            .act_by
            .iter()
            .copied()
            .filter(|&t| t > now)
            .min()
            .map_or_else(
                || "until it finishes".to_string(),
                |at| when_words(now, at, self.utc_offset()),
            );
        Some(SwapHold {
            open: due.open,
            until,
        })
    }

    /// What `swaps-due.json` says, readable before unlocking, so the app
    /// can say at once "Unlock Keystead to finish your swap".
    pub fn swaps_due(&self) -> Option<SwapsDue> {
        read_due(&self.wallet_dir)
    }
}

/// How far before its timeout a restored contract on `coin` is watched
/// from: 3 days of its blocks.
fn restore_back(coin: Asset) -> u32 {
    match coin {
        Asset::Ltc => LTC_RESTORE_BACK,
        _ => BTC_RESTORE_BACK,
    }
}

/// Refusing anything but KSTD for BTC or KSTD for LTC.
const SWAP_COINS: &str = "A swap is KSTD for Bitcoin or for Litecoin, either way.";

/// The coin (BTC or LTC) of a swap giving `give` and getting `get`. `get`
/// left out: BTC when giving KSTD, KSTD when giving a coin. One side must
/// be KSTD and the other BTC or LTC (never BTC for LTC).
fn swap_coin(give: Asset, get: Option<Asset>) -> Result<Asset, UserError> {
    let get = get.unwrap_or(match give {
        Asset::Kstd => Asset::Btc,
        _ => Asset::Kstd,
    });
    match (give, get) {
        (Asset::Kstd, coin @ (Asset::Btc | Asset::Ltc))
        | (coin @ (Asset::Btc | Asset::Ltc), Asset::Kstd) => Ok(coin),
        _ => Err(SWAP_COINS.into()),
    }
}

/// A swap found from its note: its other side's amount is the note's.
/// `coin` is its BTC or LTC side; `coin_from` that chain's height to watch
/// from.
#[allow(clippy::too_many_arguments)]
fn restored_record(
    counter: u32,
    note: &SwapNote,
    give: Asset,
    coin: Asset,
    give_amount: u64,
    lock_txid: String,
    kstd_from: u64,
    coin_from: u32,
) -> SwapRecord {
    SwapRecord {
        counter,
        maker: note.role == SwapRole::Maker,
        give,
        give_amount,
        get_amount: note.their_amount,
        their_key: hex::encode(note.their_key),
        hash: hex::encode(note.hash),
        our_timeout: note.our_timeout,
        their_timeout: note.their_timeout,
        kstd_from,
        btc_from: if coin == Asset::Btc { coin_from } else { 0 },
        coin,
        ltc_from: if coin == Asset::Ltc { coin_from } else { 0 },
        taker_gives_up_at: 0,
        created: unix_now(),
        our_lock_txid: Some(lock_txid),
        spend: None,
        outcome: None,
        restored: true,
        problem: None,
        act_by: None,
        told: Vec::new(),
    }
}

/// The lock timeouts are workable: KSTD waits above zero, Bitcoin heights
/// in the future, and the second lock's window at most half the first's
/// in time (ADR 0088 #12).
fn check_timeouts(rec: &SwapRecord) -> Result<(), UserError> {
    rec.check_assets()?;
    for (asset, timeout) in [(rec.give, rec.our_timeout), (rec.get(), rec.their_timeout)] {
        if rec.window(asset, timeout) == 0 {
            return Err(format!(
                "The {} lock's deadline must be in the future.",
                asset.ticker()
            ));
        }
    }
    let (maker_timeout, taker_timeout) = if rec.maker {
        (rec.our_timeout, rec.their_timeout)
    } else {
        (rec.their_timeout, rec.our_timeout)
    };
    let first = rec.first_asset();
    let second = rec.other(first);
    let first_secs = rec.window(first, maker_timeout) * first.block_secs();
    let second_secs = rec.window(second, taker_timeout) * second.block_secs();
    if second_secs.saturating_mul(2) > first_secs {
        return Err(
            "The second lock must last at most half as long as the first. Check the deadlines."
                .into(),
        );
    }
    Ok(())
}

/// The approval dialog for starting a swap, in plain words.
fn swap_approval(rec: &SwapRecord, now: u64, offset: Option<i32>) -> Approval {
    let (give, get) = (rec.give.ticker(), rec.get().ticker());
    let give_text = rec.give.text(rec.give_amount);
    let get_text = rec.get().text(rec.get_amount);
    let back_after = rec.window(rec.give, rec.our_timeout) * rec.give.block_secs();
    let mut lines = vec![format!("Swap {give_text} {give} for {get_text} {get}.")];
    lines.push(if rec.maker {
        format!("Your {give} is locked now, as a payment to a new address. It counts against your sending limit.")
    } else {
        format!(
            "Your {give} is locked automatically once their {get} is locked and final, as a \
             payment to a new address. It counts against your sending limit."
        )
    });
    lines.push(format!(
        "Keep Keystead open until the swap says Done (usually 1 to 2 hours). If the other \
         person disappears, your {give} comes back by itself after the lock ends ({}), less \
         network fees.",
        when_words(now, now.saturating_add(back_after), offset)
    ));
    lines.push("Nobody, including Keystead, can take the locked coins.".into());
    Approval {
        title: "Start this swap".into(),
        message: lines.join("\n\n"),
        accept: "Start swap".into(),
    }
}

/// Watches both of `rec`'s locks: the KSTD one through the wallet's scan,
/// the Bitcoin or Litecoin one through that coin's light client (`side`,
/// the open side of the swap's coin). Idempotent.
fn register(
    wallet: &mut Wallet,
    side: Option<&mut BtcSide>,
    rec: &SwapRecord,
) -> Result<(), UserError> {
    rec.check_assets()?;
    let note = rec.note()?;
    let n = rec.counter;
    let kstd_from = rec.kstd_from.saturating_add(1);
    let mut side = side;
    for ours in [true, false] {
        let asset = if ours { rec.give } else { rec.get() };
        match asset {
            Asset::Kstd => {
                let lock = if ours {
                    wallet.swap_lock(n, &note).map_err(say)?
                } else {
                    swap_lock(
                        note.hash,
                        wallet.swap_public_key(n).map_err(say)?,
                        note.their_key,
                        note.their_timeout,
                    )
                    .map_err(say)?
                };
                wallet
                    .watch_swap_lock(lock.lock_hash(), kstd_from)
                    .map_err(say)?;
            }
            Asset::Btc | Asset::Ltc => {
                if let Some(side) = side.as_deref_mut() {
                    let htlc = rec.htlc(wallet, &note, ours)?;
                    side.watch(htlc, rec.coin_from())?;
                }
            }
        }
    }
    // A pending Bitcoin or Litecoin spend shows before it is mined (the
    // watch list lives in memory).
    if let (Some(side), Some(hex)) = (side, rec.spend.as_ref().and_then(|s| s.tx_hex.as_deref())) {
        if let Ok(tx) = encode::deserialize_hex::<Transaction>(hex) {
            side.watch.record_broadcast(&tx, unix_now());
        }
    }
    Ok(())
}

/// Stops watching a finished swap's locks.
fn unregister(wallet: &mut Wallet, side: Option<&mut BtcSide>, rec: &SwapRecord) {
    if rec.check_assets().is_err() {
        return;
    }
    let Ok(note) = rec.note() else { return };
    let n = rec.counter;
    let mut side = side;
    for ours in [true, false] {
        let asset = if ours { rec.give } else { rec.get() };
        match asset {
            Asset::Kstd => {
                let lock = if ours {
                    wallet.swap_lock(n, &note).ok()
                } else {
                    wallet.swap_public_key(n).ok().and_then(|me| {
                        swap_lock(note.hash, me, note.their_key, note.their_timeout).ok()
                    })
                };
                if let Some(lock) = lock {
                    let _ = wallet.unwatch_swap_lock(&lock.lock_hash());
                }
            }
            Asset::Btc | Asset::Ltc => {
                if let (Some(side), Ok(htlc)) = (side.as_deref_mut(), rec.htlc(wallet, &note, ours))
                {
                    side.unwatch(&htlc);
                }
            }
        }
    }
}

fn due_of(book: &SwapBook) -> SwapsDue {
    let open: Vec<&SwapRecord> = book.records.iter().filter(|r| r.is_open()).collect();
    SwapsDue {
        open: open.len(),
        act_by: open.iter().filter_map(|r| r.act_by).collect(),
    }
}

/// Writes `swaps-due.json` beside the wallet: counts and times only.
/// Best effort: a failure only loses the reminder before unlocking.
fn write_due(wallet_dir: &Path, book: &SwapBook) {
    let due = due_of(book);
    let path = wallet_dir.join(SWAPS_DUE_FILE);
    if due.open == 0 {
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(&due) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(tmp, path);
        }
    }
}

/// Reads `swaps-due.json`, bounded (it's plain and editable: a bad one is
/// ignored, and it only ever prompts the user to unlock).
fn read_due(wallet_dir: &Path) -> Option<SwapsDue> {
    let bytes = std::fs::read(wallet_dir.join(SWAPS_DUE_FILE)).ok()?;
    if bytes.len() > 4_096 {
        return None;
    }
    let due: SwapsDue = serde_json::from_slice(&bytes).ok()?;
    (due.open <= 64 && due.act_by.len() <= 64).then_some(due)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000; // 2027-01-15 08:00 UTC, a Friday

    #[test]
    fn deadlines_are_said_in_plain_words() {
        assert_eq!(in_words(NOW, NOW + 30), "in about 1 minute");
        assert_eq!(in_words(NOW, NOW + 3 * 3_600), "in about 3 hours");
        assert_eq!(in_words(NOW, NOW + 26 * 3_600), "in about 26 hours");
        assert_eq!(in_words(NOW, NOW + 3 * 86_400), "in about 3 days");
        assert_eq!(when_words(NOW, NOW - 1, Some(0)), "now");
        // No time zone known: relative only.
        assert_eq!(when_words(NOW, NOW + 26 * 3_600, None), "in about 26 hours");
        // 08:00 UTC + 26 h = 10:00 next day.
        assert_eq!(
            when_words(NOW, NOW + 26 * 3_600, Some(0)),
            "about 10:00 am tomorrow (in 26 hours)"
        );
        // The same moment at UTC+11:40 is 9:40 pm the next day... today
        // there is 19:40, so +26 h is 21:40 tomorrow.
        assert_eq!(
            when_words(NOW, NOW + 26 * 3_600, Some(11 * 60 + 40)),
            "about 9:40 pm tomorrow (in 26 hours)"
        );
        // Later the same day, rounded to 10 minutes.
        assert_eq!(
            when_words(NOW, NOW + 3 * 3_600 + 4 * 60, Some(0)),
            "about 11:00 am today (in 3 hours)"
        );
        // Further off: the weekday (Friday + 3 days = Monday).
        assert_eq!(
            when_words(NOW, NOW + 3 * 86_400, Some(0)),
            "about 8:00 am on Monday (in 3 days)"
        );
        // Midnight and noon read as 12.
        assert_eq!(
            when_words(NOW, NOW + 16 * 3_600, Some(0)),
            "about 12:00 am tomorrow (in 16 hours)"
        );
        assert_eq!(
            when_words(NOW, NOW + 4 * 3_600, Some(0)),
            "about 12:00 pm today (in 4 hours)"
        );
    }

    #[test]
    fn swaps_due_holds_only_counts_and_times() {
        let dir = tempfile::tempdir().unwrap();
        let rec = |n: u32, act_by: Option<u64>, outcome: Option<&str>| SwapRecord {
            counter: n,
            maker: true,
            give: Asset::Kstd,
            give_amount: 123_456_789,
            get_amount: 987_654,
            their_key: "02".repeat(33),
            hash: "ab".repeat(32),
            our_timeout: 1_440,
            their_timeout: 900_000,
            kstd_from: 5,
            btc_from: 899_856,
            coin: Asset::Btc,
            ltc_from: 0,
            taker_gives_up_at: 0,
            created: NOW,
            our_lock_txid: Some("cd".repeat(32)),
            spend: None,
            outcome: outcome.map(str::to_string),
            restored: false,
            problem: None,
            act_by,
            told: Vec::new(),
        };
        let book = SwapBook {
            records: vec![
                rec(1, Some(NOW + 60), None),
                rec(2, None, None),
                rec(3, Some(NOW), Some("swapped")),
            ],
            ..Default::default()
        };
        write_due(dir.path(), &book);
        let text = std::fs::read_to_string(dir.path().join(SWAPS_DUE_FILE)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(
            object.keys().collect::<Vec<_>>(),
            vec!["act_by", "open"],
            "nothing but the count and the times"
        );
        assert_eq!(object["open"], 2);
        assert_eq!(object["act_by"], serde_json::json!([NOW + 60]));
        // No amount, key, hash, txid or counter anywhere in it.
        for secretish in ["123456789", "987654", "0202", "abab", "cdcd", "1440"] {
            assert!(!text.contains(secretish), "{secretish} in {text}");
        }
        assert_eq!(
            read_due(dir.path()),
            Some(SwapsDue {
                open: 2,
                act_by: vec![NOW + 60]
            })
        );
        // Nothing open: the file goes.
        write_due(dir.path(), &SwapBook::default());
        assert!(read_due(dir.path()).is_none());
        // A planted huge one is ignored.
        std::fs::write(dir.path().join(SWAPS_DUE_FILE), vec![b' '; 10_000]).unwrap();
        assert!(read_due(dir.path()).is_none());
    }

    #[test]
    fn timeouts_must_leave_the_second_lock_half_the_first() {
        let base = SwapRecord {
            counter: 1,
            maker: true,
            give: Asset::Btc,
            give_amount: 1,
            get_amount: 1,
            their_key: String::new(),
            hash: String::new(),
            our_timeout: 1_144, // 144 blocks of BTC from 1,000: 24 hours
            their_timeout: 720, // KSTD: 12 hours
            kstd_from: 0,
            btc_from: 1_000,
            coin: Asset::Btc,
            ltc_from: 0,
            taker_gives_up_at: 0,
            created: 0,
            our_lock_txid: None,
            spend: None,
            outcome: None,
            restored: false,
            problem: None,
            act_by: None,
            told: Vec::new(),
        };
        assert!(check_timeouts(&base).is_ok());
        assert!(check_timeouts(&SwapRecord {
            their_timeout: 721,
            ..base.clone()
        })
        .is_err());
        // A Bitcoin height already passed.
        assert!(check_timeouts(&SwapRecord {
            our_timeout: 1_000,
            ..base.clone()
        })
        .is_err());
        // Margins follow the agreed windows.
        let m = base.margins();
        assert_eq!((m.taker_min_remaining, m.maker_claim_margin), (108, 180));
        // On Litecoin, from its own height: 576 blocks of 2.5 minutes are
        // the same 24 hours, so a 720-block KSTD lock (12 hours) fits.
        let ltc = SwapRecord {
            give: Asset::Ltc,
            coin: Asset::Ltc,
            btc_from: 0,
            ltc_from: 2_000,
            our_timeout: 2_576,
            ..base.clone()
        };
        assert!(check_timeouts(&ltc).is_ok());
        assert_eq!(ltc.window(Asset::Ltc, 2_576), 576);
        assert!(check_timeouts(&SwapRecord {
            their_timeout: 721,
            ..ltc.clone()
        })
        .is_err());
        // Never BTC for LTC, nor a coin record giving the other coin.
        assert!(check_timeouts(&SwapRecord {
            give: Asset::Btc,
            ..ltc.clone()
        })
        .is_err());
        assert!(check_timeouts(&SwapRecord {
            coin: Asset::Kstd,
            give: Asset::Kstd,
            ..ltc
        })
        .is_err());
    }

    /// Records sealed before Litecoin swaps (no `coin`, no `ltc_from`)
    /// load as the Bitcoin swaps they are, and write the same note.
    #[test]
    fn records_from_before_litecoin_swaps_load_as_bitcoin_ones() {
        let rec = SwapRecord {
            counter: 4,
            maker: true,
            give: Asset::Kstd,
            give_amount: 100_000_000,
            get_amount: 50_000,
            their_key: "02".repeat(33),
            hash: "ab".repeat(32),
            our_timeout: 1_440,
            their_timeout: 900_072,
            kstd_from: 5,
            btc_from: 900_000,
            coin: Asset::Btc,
            ltc_from: 0,
            taker_gives_up_at: 0,
            created: NOW,
            our_lock_txid: None,
            spend: None,
            outcome: None,
            restored: false,
            problem: None,
            act_by: None,
            told: Vec::new(),
        };
        let mut value = serde_json::to_value(&rec).unwrap();
        let object = value.as_object_mut().unwrap();
        assert!(object.remove("coin").is_some() && object.remove("ltc_from").is_some());
        let old: SwapRecord = serde_json::from_value(value).unwrap();
        assert_eq!(old, rec);
        assert_eq!((old.get(), old.coin_from()), (Asset::Btc, 900_000));
        assert_eq!(old.note().unwrap().their_coin, NoteCoin::Btc);
        // The same swap for LTC names Litecoin in its KSTD lock's note; a
        // Litecoin lock's note names the KSTD lock (0).
        let ltc = SwapRecord {
            coin: Asset::Ltc,
            ..rec.clone()
        };
        assert_eq!(ltc.note().unwrap().their_coin, NoteCoin::Ltc);
        let gives_ltc = SwapRecord {
            give: Asset::Ltc,
            ..ltc
        };
        assert_eq!(gives_ltc.note().unwrap().their_coin, NoteCoin::Btc);
        assert_eq!(gives_ltc.get(), Asset::Kstd);
        // Terms: the coin, or the refusal.
        assert_eq!(swap_coin(Asset::Kstd, None), Ok(Asset::Btc));
        assert_eq!(swap_coin(Asset::Btc, None), Ok(Asset::Btc));
        assert_eq!(swap_coin(Asset::Ltc, None), Ok(Asset::Ltc));
        assert_eq!(swap_coin(Asset::Kstd, Some(Asset::Ltc)), Ok(Asset::Ltc));
        assert!(swap_coin(Asset::Btc, Some(Asset::Ltc)).is_err());
        assert!(swap_coin(Asset::Kstd, None).is_ok());
        assert!(swap_coin(Asset::Kstd, Some(Asset::Kstd)).is_err());
    }
}
