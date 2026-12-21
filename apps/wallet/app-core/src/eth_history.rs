//! ETH and USDC history (owner, 2026-11-01: "own sends + USDC"): what the
//! Ethereum page lists, from three sources, none of them trusted alone.
//!
//! - **This wallet's own payments**, ETH and USDC, from the record
//!   `wallet-core` keeps when each is signed (`EthSent`, in the encrypted
//!   safety file). Once a payment's nonce is final its receipt is asked for,
//!   two servers agreeing, and the fee actually paid replaces the most it
//!   could have been. A speed-up or cancel is one row: the version mined.
//! - **Every USDC payment in or out**, from the pinned contract's
//!   `Transfer` events (`keystead_eth::rpc::EthRpc::usdc_transfers`), read in
//!   windows of finalized blocks only, a few windows a refresh, remembering
//!   how far it has read. What servers disagree on is shown only as far as
//!   enough of them agree, said plainly, and asked again.
//! - **ETH received**, which standard JSON-RPC can't list: worked out from
//!   the finalized balance. When it rises by more than this wallet's own
//!   payments in between explain (their amounts and the fees their receipts
//!   say were paid), the difference is a "Received ETH" row, with no
//!   sender. Never from a balance that isn't finalized or that servers
//!   disagree on, and never while a payment of this wallet's in between has
//!   no receipt yet: what can't be explained isn't guessed.
//!
//! The file holds public chain data for this wallet's address, nothing
//! secret, like `sol_history.json` beside it. Display only: nothing in it
//! feeds a balance, sending or a limit.

use std::collections::HashSet;

use keystead_eth::{Asset, Balances, EthAddress, TransferLogs, MAX_LOG_WINDOW};
use keystead_wallet_core::safety::EthSent;
use keystead_wallet_core::wallet::ETH;
use serde::{Deserialize, Serialize};

use crate::history_file::{HistoryFile, Read};

use crate::eth::{eth_text, hex_id, in_asset, usdc_text};

/// Plain, as `sol_history.json` is (ADR 0122: encrypting them all
/// together).
pub const HISTORY_FILE: &str = "eth_history.json";
/// How far back USDC is listed when ETH is first opened: about 7 days of
/// Sepolia's 12-second blocks. The wallet keeps no ETH "birth" block, and
/// reading further back costs every refresh's free-server allowance for
/// a restored wallet's old history. Said on the page.
// DECISION #68: an ETH start block (or date) the user can set, as XMR's
// scan-from is, so a restored wallet can list older USDC payments.
pub const LOOKBACK_BLOCKS: u64 = 50_400;
/// The most windows of blocks asked about in one refresh (each is two
/// questions per server).
pub const WINDOWS_PER_TICK: usize = 4;
/// The most of this wallet's payments whose receipt is asked for in one
/// refresh.
pub const RECEIPTS_PER_TICK: usize = 4;
/// The most USDC payments, and the most ETH receipts, kept.
pub const MAX_KEPT: usize = 1_000;
/// The most ranges servers disagreed on, waiting to be asked again: past
/// it, no new blocks are read until some are settled.
pub const MAX_DISPUTED: usize = 8;
/// The largest history file read: what the bounds above allow, with room.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Sepolia's block time, only to say about when a block was.
const SECS_PER_BLOCK: u64 = 12;

/// One USDC `Transfer` event to or from this wallet.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsdcRow {
    pub tx: [u8; 32],
    pub log_index: u64,
    pub block: u64,
    /// Paid to this wallet; otherwise paid by it.
    pub incoming: bool,
    /// Who paid, or was paid.
    pub other: [u8; 20],
    pub amount: u64,
}

/// ETH received, worked out from the finalized balance.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EthInRow {
    /// The finalized block whose balance showed it (received at or before).
    pub block: u64,
    pub amount: u128,
    /// When it was worked out (the computer's clock).
    pub seen_at: u64,
}

/// The last finalized balance accounted for.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub block: u64,
    pub eth: u128,
    /// How many payments the account had made by then.
    pub nonce: u64,
}

/// Blocks `from` to `to`, both included.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub from: u64,
    pub to: u64,
}

/// Where a list starts: a block, and about when it was.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Since {
    pub block: u64,
    pub time: u64,
}

/// The kept history of one address.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub address: String,
    /// USDC is listed from here; none until the first finalized block is
    /// known.
    pub usdc_from: Option<Since>,
    /// The next block to read USDC's events in.
    pub next_block: u64,
    /// Blocks asked about at once: halved when servers won't search that
    /// many, doubled back after each answer, at most [`MAX_LOG_WINDOW`].
    pub window: u64,
    /// Ranges servers disagreed on, asked again in turn.
    pub disputed: Vec<Range>,
    /// Newest first.
    pub usdc: Vec<UsdcRow>,
    /// Newest first.
    pub received: Vec<EthInRow>,
    pub mark: Option<Mark>,
    /// ETH received is worked out from here.
    pub eth_from: Option<Since>,
    /// The account made payments this wallet didn't: some ETH received
    /// may be hidden behind them.
    pub sent_elsewhere: bool,
    /// More than [`MAX_KEPT`] came: the oldest were let go.
    pub truncated: bool,
}

impl Kept {
    fn afresh(address: &str) -> Kept {
        Kept {
            address: address.to_string(),
            usdc_from: None,
            next_block: 0,
            window: MAX_LOG_WINDOW,
            disputed: Vec::new(),
            usdc: Vec::new(),
            received: Vec::new(),
            mark: None,
            eth_from: None,
            sent_elsewhere: false,
            truncated: false,
        }
    }

    /// The kept history of `address`; another address's file, or one too
    /// large, unreadable, or out of bounds, starts afresh.
    pub(crate) fn load(file: &HistoryFile, address: &str) -> Kept {
        // Sealed at rest (ADR 0122); the size bound is on what it holds.
        match file.read(HISTORY_FILE, MAX_FILE_BYTES as usize) {
            Read::Contents(bytes) => Some(bytes),
            // Fetched again. A plain file not yet encrypted is never
            // written over (the save refuses while one is there); a sealed
            // one that couldn't be read may be: this history is fetched
            // again.
            Read::Nothing | Read::SetAside | Read::Unavailable => None,
        }
        .and_then(|bytes| serde_json::from_slice::<Kept>(&bytes).ok())
        .filter(|k| k.address == address && k.sound())
        .unwrap_or_else(|| Kept::afresh(address))
    }

    /// Within bounds, each event once, newest first, and nothing read past
    /// where reading has got to.
    fn sound(&self) -> bool {
        let bounded = self.usdc.len() <= MAX_KEPT
            && self.received.len() <= MAX_KEPT
            && self.disputed.len() <= MAX_DISPUTED
            && (1..=MAX_LOG_WINDOW).contains(&self.window);
        if !bounded {
            return false;
        }
        let mut ids = HashSet::new();
        let unique = self.usdc.iter().all(|u| ids.insert((u.tx, u.log_index)));
        let in_order = |keys: Vec<(u64, u64)>| keys.windows(2).all(|w| w[0] >= w[1]);
        unique
            && in_order(self.usdc.iter().map(|u| (u.block, u.log_index)).collect())
            && in_order(self.received.iter().map(|r| (r.block, 0)).collect())
            && self.usdc.iter().all(|u| u.block < self.next_block)
            && self
                .disputed
                .iter()
                .all(|d| d.from <= d.to && d.to < self.next_block)
            && self.usdc_from.is_none_or(|s| s.block <= self.next_block)
            && self.mark.is_some() == self.eth_from.is_some()
    }

    /// Best effort: if it can't be written it is read again later.
    pub(crate) fn save(&self, file: &HistoryFile) {
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = file.write(HISTORY_FILE, &bytes);
        }
    }

    /// Starts listing USDC [`LOOKBACK_BLOCKS`] before the finalized block.
    pub fn start(&mut self, finalized: u64, now: u64) {
        if self.usdc_from.is_some() {
            return;
        }
        let from = finalized.saturating_sub(LOOKBACK_BLOCKS);
        let ago = (finalized - from).saturating_mul(SECS_PER_BLOCK);
        self.usdc_from = Some(Since {
            block: from,
            time: now.saturating_sub(ago),
        });
        self.next_block = from;
    }

    /// The ranges to ask about now, up to `n`: the first disputed one again
    /// (a window of it), then new blocks up to `finalized`, while there is
    /// room to remember a disagreement.
    pub fn next_windows(&self, finalized: u64, n: usize) -> Vec<Range> {
        let mut out = Vec::new();
        let span = self.window.clamp(1, MAX_LOG_WINDOW);
        if let Some(d) = self.disputed.first() {
            out.push(Range {
                from: d.from,
                to: d.to.min(d.from.saturating_add(span - 1)),
            });
        }
        if self.usdc_from.is_none() {
            return out;
        }
        let room = MAX_DISPUTED.saturating_sub(self.disputed.len());
        let mut from = self.next_block;
        let mut new = 0;
        while out.len() < n && new < room && from <= finalized {
            let to = from.saturating_add(span - 1).min(finalized);
            out.push(Range { from, to });
            new += 1;
            match to.checked_add(1) {
                Some(next) => from = next,
                None => break,
            }
        }
        out
    }

    /// The answer for `range`: its events kept; new ground read past; a
    /// disagreement remembered to ask again, or one settled forgotten.
    pub fn took(&mut self, range: Range, logs: &TransferLogs, me: &EthAddress) {
        for t in &logs.transfers {
            if t.block < range.from || t.block > range.to {
                continue;
            }
            if self
                .usdc
                .iter()
                .any(|u| u.tx == t.tx && u.log_index == t.log_index)
            {
                continue;
            }
            let incoming = t.to == *me && t.from != *me;
            let other = if incoming { t.from } else { t.to };
            self.usdc.push(UsdcRow {
                tx: t.tx,
                log_index: t.log_index,
                block: t.block,
                incoming,
                other: *other.as_bytes(),
                amount: t.amount.0,
            });
        }
        self.usdc
            .sort_by_key(|a| std::cmp::Reverse((a.block, a.log_index, a.tx)));
        if self.usdc.len() > MAX_KEPT {
            self.usdc.truncate(MAX_KEPT);
            self.truncated = true;
        }
        if range.from >= self.next_block {
            self.next_block = range.to.saturating_add(1);
            if logs.disputed {
                self.disputed.push(range);
            }
        } else if let Some(i) = self
            .disputed
            .iter()
            .position(|d| d.from <= range.from && range.to <= d.to)
        {
            let d = self.disputed.remove(i);
            if logs.disputed {
                // To the back: the others get their turn.
                self.disputed.push(d);
            } else if range.to < d.to {
                self.disputed.insert(
                    i,
                    Range {
                        from: range.to + 1,
                        to: d.to,
                    },
                );
            }
        }
        self.window = self.window.saturating_mul(2).min(MAX_LOG_WINDOW);
    }

    /// Servers wouldn't search `range` at once: fewer blocks next time. A
    /// single block they won't answer for is remembered as disputed and
    /// passed, so reading never stops for good.
    pub fn too_long(&mut self, range: Range) {
        if self.window > 1 {
            self.window = (self.window / 2).max(1);
            return;
        }
        if range.from >= self.next_block && self.disputed.len() < MAX_DISPUTED {
            self.next_block = range.to.saturating_add(1);
            self.disputed.push(range);
        }
    }

    /// Works out ETH received from an agreed finalized balance (see the
    /// module's comment). `sends`: this wallet's payments. Whether anything
    /// changed comes back.
    pub fn observe_balance(&mut self, b: &Balances, sends: &[EthSent], now: u64) -> bool {
        if b.disagreement {
            return false;
        }
        let here = Mark {
            block: b.block.number,
            eth: b.eth.0,
            nonce: b.nonce,
        };
        let Some(m) = self.mark else {
            self.mark = Some(here);
            self.eth_from = Some(Since {
                block: here.block,
                time: now,
            });
            return true;
        };
        if here.block <= m.block || here.nonce < m.nonce {
            return false;
        }
        // What this wallet's payments made final since took out.
        let mut out: u128 = 0;
        let mut ours: u64 = 0;
        for s in sends
            .iter()
            .filter(|s| s.nonce >= m.nonce && s.nonce < here.nonce)
        {
            match (&s.mined, s.mined_version()) {
                (Some(mined), Some(version)) => {
                    ours += 1;
                    out = out.saturating_add(mined.fee);
                    if s.asset == ETH && mined.success && !version.cancel {
                        out = out.saturating_add(s.amount);
                    }
                }
                _ if s.taken_over => {}
                // Its receipt isn't read yet: wait for it, never guess.
                _ => return false,
            }
        }
        if ours < here.nonce - m.nonce {
            self.sent_elsewhere = true;
        }
        let explained = here.eth.saturating_add(out);
        if explained > m.eth {
            self.received.insert(
                0,
                EthInRow {
                    block: here.block,
                    amount: explained - m.eth,
                    seen_at: now,
                },
            );
            if self.received.len() > MAX_KEPT {
                self.received.truncate(MAX_KEPT);
                self.truncated = true;
            }
        }
        self.mark = Some(here);
        true
    }

    /// Blocks still to read, or none read yet.
    pub fn behind(&self, finalized: Option<u64>) -> bool {
        self.usdc_from.is_none() || finalized.is_some_and(|f| self.next_block <= f)
    }

    /// What isn't listed, and why.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(s) = self.usdc_from.filter(|s| s.block > 0) {
            notes.push(format!(
                "USDC payments before Ethereum block {} (about {}) aren't listed.",
                s.block,
                date_text(s.time)
            ));
        }
        if let Some(s) = self.eth_from {
            notes.push(format!(
                "ETH received is worked out from your balance, so the sender isn't shown. ETH \
                 received before Ethereum block {} (about {}) isn't listed.",
                s.block,
                date_text(s.time)
            ));
        }
        if self.sent_elsewhere {
            notes.push(
                "This Ethereum account also made payments that weren't sent from this wallet, \
                 so some ETH received may be missing from the list."
                    .into(),
            );
        }
        if self.truncated {
            notes.push(format!(
                "Only your newest {MAX_KEPT} USDC payments and ETH receipts are kept here; older \
                 ones can't be shown."
            ));
        }
        notes
    }
}

/// A unix time as its UTC date, "2026-11-01" (days to civil date, Howard
/// Hinnant's algorithm).
pub fn date_text(unix: u64) -> String {
    let days = i64::try_from(unix / 86_400).unwrap_or(i64::MAX / 2);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02}")
}

/// One row of the ETH and USDC history.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthHistoryItem {
    /// The transaction id (`0x…`), or for ETH worked out from the balance,
    /// "balance-<block>".
    pub id: String,
    /// "ETH" or "USDC".
    pub asset: String,
    /// "sent" or "received".
    pub direction: &'static str,
    /// In the row's own asset.
    pub amount: String,
    /// Who was paid, or who paid (checksummed); none when unknown.
    pub counterparty: Option<String>,
    /// The network fee in ETH, for this wallet's own payments.
    pub fee: Option<String>,
    /// The fee is the most it could be (the receipt isn't read yet).
    pub fee_is_max: bool,
    /// "waiting", "confirming", "final", "failed", "cancelled" or
    /// "dropped".
    pub status: &'static str,
    pub status_words: String,
    pub block: Option<u64>,
    /// When it was signed or worked out (the computer's clock), or, for a
    /// USDC payment read from the servers, about when its block was made.
    pub time: Option<u64>,
    /// `time` is an estimate: counted at 12 s a block from where the USDC
    /// listing began, so it can be placed among other payments.
    pub time_estimated: bool,
    /// Worked out from the balance: no sender, no transaction.
    pub derived: bool,
}

/// The ETH and USDC history and how it was checked, worded as the balance
/// is.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthHistory {
    pub items: Vec<EthHistoryItem>,
    /// "off", "starting", "ok", "disagree" or "problem", as `EthStatus`.
    pub sync: &'static str,
    pub sync_words: String,
    /// Still reading back, or a payment's receipt not read yet.
    pub incomplete: bool,
    pub notes: Vec<String>,
}

pub const DISPUTED: &str = "Some USDC payments couldn't be checked because Ethereum servers \
     disagree. What they agree on is shown; the rest is asked again.";

fn status_words(status: &str, taken_over: bool) -> String {
    match status {
        "waiting" => "Waiting to go into a block",
        "confirming" => "Confirming: final in about 13 minutes",
        "failed" => "Failed: the network refused it, and only the fee was paid",
        "cancelled" => "Cancelled: only the fee was paid",
        "dropped" if taken_over => {
            "Didn't go through: another payment from this account took its place"
        }
        "dropped" => "Didn't go through: no Ethereum server had it",
        _ => "Final",
    }
    .to_string()
}

/// A row for one of this wallet's payments. `reading`: the latest agreed
/// balances, for whether it is in a block or final yet.
fn own_item(s: &EthSent, reading: Option<&Balances>) -> EthHistoryItem {
    let asset = if s.asset == ETH {
        Asset::Eth
    } else {
        Asset::Usdc
    };
    let last = s.versions.last();
    let status = if let Some(m) = &s.mined {
        if !m.success {
            "failed"
        } else if s.mined_version().is_some_and(|v| v.cancel) {
            "cancelled"
        } else {
            "final"
        }
    } else if s.taken_over || s.dropped {
        "dropped"
    } else if reading.is_some_and(|b| s.nonce < b.nonce) {
        "final"
    } else if reading.is_some_and(|b| b.nonce_high.is_some_and(|n| n > s.nonce)) {
        "confirming"
    } else {
        "waiting"
    };
    let (fee, fee_is_max) = match (&s.mined, last) {
        (Some(m), _) => (Some(eth_text(m.fee)), false),
        (None, _) if status == "dropped" => (None, false),
        (None, Some(v)) => (Some(eth_text(v.max_fee)), true),
        (None, None) => (None, false),
    };
    let id = s
        .mined
        .map(|m| m.hash)
        .or_else(|| last.map(|v| v.hash))
        .map(|h| hex_id(&h))
        .unwrap_or_default();
    EthHistoryItem {
        id,
        asset: asset.ticker().into(),
        direction: "sent",
        amount: in_asset(asset, s.amount),
        counterparty: Some(EthAddress::from_bytes(s.recipient).to_string()),
        fee,
        fee_is_max,
        status,
        status_words: status_words(status, s.taken_over),
        block: s.mined.map(|m| m.block),
        time: Some(s.signed_at),
        time_estimated: false,
        derived: false,
    }
}

/// The rows, newest first (what isn't in a block yet on top), at most
/// `limit`. A USDC event of one of this wallet's own payments is that
/// payment's row, not another.
pub fn items(
    kept: &Kept,
    sends: &[EthSent],
    reading: Option<&Balances>,
    limit: usize,
) -> Vec<EthHistoryItem> {
    let mut rows: Vec<EthHistoryItem> = sends.iter().map(|s| own_item(s, reading)).collect();
    // A USDC event carries only its block: about when, counted from where
    // the listing began.
    let about = |block: u64| {
        kept.usdc_from.map(|s| {
            if block >= s.block {
                s.time
                    .saturating_add((block - s.block).saturating_mul(SECS_PER_BLOCK))
            } else {
                s.time
                    .saturating_sub((s.block - block).saturating_mul(SECS_PER_BLOCK))
            }
        })
    };
    for u in kept
        .usdc
        .iter()
        .filter(|u| !sends.iter().any(|s| s.has(&u.tx)))
    {
        rows.push(EthHistoryItem {
            id: hex_id(&u.tx),
            asset: "USDC".into(),
            direction: if u.incoming { "received" } else { "sent" },
            amount: usdc_text(u128::from(u.amount)),
            counterparty: Some(EthAddress::from_bytes(u.other).to_string()),
            fee: None,
            fee_is_max: false,
            status: "final",
            status_words: status_words("final", false),
            block: Some(u.block),
            time: about(u.block),
            time_estimated: kept.usdc_from.is_some(),
            derived: false,
        });
    }
    for r in &kept.received {
        rows.push(EthHistoryItem {
            id: format!("balance-{}", r.block),
            asset: "ETH".into(),
            direction: "received",
            amount: eth_text(r.amount),
            counterparty: None,
            fee: None,
            fee_is_max: false,
            status: "final",
            status_words: status_words("final", false),
            block: Some(r.block),
            time: Some(r.seen_at),
            time_estimated: false,
            derived: true,
        });
    }
    rows.sort_by_key(|r| std::cmp::Reverse((r.block.unwrap_or(u64::MAX), r.time.unwrap_or(0))));
    rows.truncate(limit);
    rows
}

#[cfg(test)]
mod tests {
    use keystead_eth::{Block, UsdcTransfer, UsdcUnits, Wei};
    use keystead_wallet_core::safety::{EthMined, EthSentVersion};

    use super::*;

    const COIN: u128 = 1_000_000_000_000_000_000;

    fn me() -> EthAddress {
        EthAddress::from_bytes([0x98; 20])
    }

    fn them() -> EthAddress {
        EthAddress::from_bytes([0x6f; 20])
    }

    /// The finalized balances at `block`: `eth` wei, `nonce` payments made.
    fn at(block: u64, eth: u128, nonce: u64) -> Balances {
        Balances {
            block: Block {
                number: block,
                hash: [block as u8; 32],
            },
            eth: Wei(eth),
            usdc: Ok(UsdcUnits(0)),
            eth_now: None,
            usdc_now: None,
            sent_since_final: false,
            nonce,
            nonce_now: Some(nonce),
            nonce_high: Some(nonce),
            agreeing: 2,
            disagreement: false,
        }
    }

    /// A payment of this wallet's at `nonce`, of `amount` wei (ETH) or
    /// units (USDC); mined, if `fee` is some, at a fee of that.
    fn sent(nonce: u64, asset: &str, amount: u128, fee: Option<u128>) -> EthSent {
        let hash = [nonce as u8 + 1; 32];
        EthSent {
            nonce,
            asset: asset.into(),
            recipient: [0x6f; 20],
            amount,
            signed_at: 1_000 + nonce,
            versions: vec![EthSentVersion {
                hash,
                cancel: false,
                max_fee: 1_000_000_000_000_000,
            }],
            mined: fee.map(|fee| EthMined {
                hash,
                block: 100 + nonce,
                fee,
                success: true,
            }),
            dropped: false,
            taken_over: false,
        }
    }

    #[test]
    fn eth_received_is_worked_out_only_from_a_finalized_agreed_rise() {
        let mut kept = Kept::afresh("me");
        // The first reading only marks where counting starts.
        assert!(kept.observe_balance(&at(10, 5 * COIN, 0), &[], 1_000));
        assert!(kept.received.is_empty());
        assert_eq!(kept.eth_from.unwrap().block, 10);

        // Servers disagreeing: nothing, and the mark doesn't move.
        let mut split = at(20, 7 * COIN, 0);
        split.disagreement = true;
        assert!(!kept.observe_balance(&split, &[], 1_100));
        assert!(kept.received.is_empty());

        // An older or the same finalized block: nothing.
        assert!(!kept.observe_balance(&at(10, 9 * COIN, 0), &[], 1_100));
        assert!(!kept.observe_balance(&at(9, 9 * COIN, 0), &[], 1_100));

        // 2 ETH more, agreed and finalized: a row for 2 ETH, no sender.
        assert!(kept.observe_balance(&at(20, 7 * COIN, 0), &[], 1_200));
        assert_eq!(
            kept.received,
            vec![EthInRow {
                block: 20,
                amount: 2 * COIN,
                seen_at: 1_200
            }]
        );
        let shown = items(&kept, &[], None, 10);
        assert_eq!(shown.len(), 1);
        assert!(shown[0].derived && shown[0].counterparty.is_none());
        assert_eq!(
            (shown[0].asset.as_str(), shown[0].amount.as_str()),
            ("ETH", "2")
        );
        // Nothing moved: no row.
        assert!(kept.observe_balance(&at(30, 7 * COIN, 0), &[], 1_300));
        assert_eq!(kept.received.len(), 1);
    }

    #[test]
    fn our_own_payments_are_never_taken_for_money_received() {
        let mut kept = Kept::afresh("me");
        kept.observe_balance(&at(10, 5 * COIN, 0), &[], 1_000);
        // 1 ETH sent at nonce 0 for a fee of 0.001: the balance falls by
        // both. Until its receipt is read, nothing is worked out at all.
        let fee = COIN / 1_000;
        let unread = [sent(0, ETH, COIN, None)];
        let after = at(20, 5 * COIN - COIN - fee, 1);
        assert!(!kept.observe_balance(&after, &unread, 1_100));
        assert_eq!(kept.mark.unwrap().block, 10, "waits for the receipt");
        // With it: explained exactly, no row.
        let read = [sent(0, ETH, COIN, Some(fee))];
        assert!(kept.observe_balance(&after, &read, 1_200));
        assert!(kept.received.is_empty());
        assert!(!kept.sent_elsewhere);

        // A USDC payment costs only its fee in ETH, and 0.5 ETH came in
        // meanwhile: exactly 0.5 ETH received.
        let usdc = [read[0].clone(), sent(1, "USDC", 2_500_000, Some(fee))];
        let later = at(30, after.eth.0 - fee + COIN / 2, 2);
        assert!(kept.observe_balance(&later, &usdc, 1_300));
        assert_eq!(kept.received.len(), 1);
        assert_eq!(kept.received[0].amount, COIN / 2);

        // A cancel mined in its place sent nothing but its fee; a failed
        // payment likewise.
        let mut cancelled = sent(2, ETH, COIN, Some(fee));
        cancelled.versions[0].cancel = true;
        let mut failed = sent(3, ETH, COIN, Some(fee));
        failed.mined.as_mut().unwrap().success = false;
        let all = [usdc[0].clone(), usdc[1].clone(), cancelled, failed];
        let last = at(40, later.eth.0 - 2 * fee, 4);
        assert!(kept.observe_balance(&last, &all, 1_400));
        assert_eq!(kept.received.len(), 1, "nothing new");

        // A payment made elsewhere (nonce 4, no record here) lowers the
        // balance: never a row, and the list says some may be missing.
        let elsewhere = at(50, last.eth.0 - COIN, 5);
        assert!(kept.observe_balance(&elsewhere, &all, 1_500));
        assert_eq!(kept.received.len(), 1);
        assert!(kept.sent_elsewhere);
        assert!(kept.notes().iter().any(|n| n.contains("may be missing")));
    }

    fn transfer(block: u64, tx: u8, from: EthAddress, to: EthAddress, units: u64) -> UsdcTransfer {
        UsdcTransfer {
            block,
            log_index: 0,
            tx: [tx; 32],
            from,
            to,
            amount: UsdcUnits(units),
        }
    }

    fn logs(transfers: Vec<UsdcTransfer>, disputed: bool) -> TransferLogs {
        TransferLogs {
            transfers,
            disputed,
            dissent: disputed,
        }
    }

    #[test]
    fn usdc_is_read_in_windows_that_resume_where_they_left_off() {
        let mut kept = Kept::afresh("me");
        assert!(kept.next_windows(100_000, 4).is_empty(), "not started");
        kept.start(100_000, 2_000_000);
        let from = 100_000 - LOOKBACK_BLOCKS;
        assert_eq!(kept.usdc_from.unwrap().block, from);
        let windows = kept.next_windows(100_000, 4);
        assert_eq!(windows.len(), 4);
        assert_eq!(
            windows[0],
            Range {
                from,
                to: from + MAX_LOG_WINDOW - 1
            }
        );
        assert_eq!(windows[1].from, from + MAX_LOG_WINDOW);
        for w in &windows[..2] {
            kept.took(*w, &logs(vec![], false), &me());
        }
        // Saved and read again: the next refresh asks only for what's new.
        let dir = tempfile::tempdir().unwrap();
        kept.save(&HistoryFile::for_tests(dir.path()));
        let mut kept = Kept::load(&HistoryFile::for_tests(dir.path()), "me");
        assert_eq!(kept.next_block, from + 2 * MAX_LOG_WINDOW);
        assert_eq!(
            kept.next_windows(100_000, 4)[0].from,
            from + 2 * MAX_LOG_WINDOW
        );
        assert!(kept.behind(Some(100_000)));
        // Caught up: nothing to ask until the finalized block moves.
        kept.next_block = 100_001;
        assert!(kept.next_windows(100_000, 4).is_empty());
        assert!(!kept.behind(Some(100_000)));
        let w = kept.next_windows(100_032, 4);
        assert_eq!(
            w,
            vec![Range {
                from: 100_001,
                to: 100_032
            }]
        );

        // Servers won't search that many: halved, then grown back.
        kept.too_long(w[0]);
        assert_eq!(kept.window, MAX_LOG_WINDOW / 2);
        kept.took(w[0], &logs(vec![], false), &me());
        assert_eq!(kept.window, MAX_LOG_WINDOW);
        // Another wallet's file starts afresh.
        assert_eq!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "someone else"),
            Kept::afresh("someone else")
        );
    }

    #[test]
    fn a_disagreement_keeps_what_agrees_says_so_and_is_asked_again() {
        let mut kept = Kept::afresh("me");
        kept.start(10_000, 2_000_000);
        kept.next_block = 9_000;
        let w = Range {
            from: 9_000,
            to: 9_999,
        };
        let a = transfer(9_100, 1, them(), me(), 1_000_000);
        kept.took(w, &logs(vec![a], true), &me());
        assert_eq!(kept.disputed, vec![w]);
        assert_eq!(kept.usdc.len(), 1, "what agrees is shown");
        assert!(kept.usdc[0].incoming);
        // Asked again first, then new blocks.
        let next = kept.next_windows(10_500, 4);
        assert_eq!(next[0], w);
        assert_eq!(next[1].from, 10_000);
        // Settled: forgotten; the event already kept isn't kept twice.
        let b = transfer(9_200, 2, me(), them(), 500_000);
        kept.took(w, &logs(vec![a, b], false), &me());
        assert!(kept.disputed.is_empty());
        assert_eq!(kept.usdc.len(), 2);
        assert!(!kept.usdc[0].incoming, "newest first: the payment out");
        assert_eq!(kept.usdc[0].other, *them().as_bytes());

        // Room for disagreements is bounded: past it, no new blocks.
        for i in 0..MAX_DISPUTED as u64 {
            kept.disputed.push(Range { from: i, to: i });
        }
        assert_eq!(kept.next_windows(20_000, 4).len(), 1, "only a retry");
    }

    #[test]
    fn a_usdc_payment_of_our_own_is_its_row_not_another() {
        let mut kept = Kept::afresh("me");
        kept.start(10_000, 2_000_000);
        kept.next_block = 9_000;
        let own = sent(0, "USDC", 2_500_000, Some(21_000));
        let out = transfer(9_100, own.versions[0].hash[0], me(), them(), 2_500_000);
        let into = transfer(9_200, 9, them(), me(), 7_000_000);
        kept.took(
            Range {
                from: 9_000,
                to: 9_999,
            },
            &logs(vec![out, into], false),
            &me(),
        );
        let shown = items(&kept, &[own], Some(&at(10_000, 0, 1)), 10);
        assert_eq!(shown.len(), 2);
        assert_eq!(
            shown
                .iter()
                .map(|i| (i.direction, i.asset.as_str(), i.amount.as_str()))
                .collect::<Vec<_>>(),
            vec![("received", "USDC", "7"), ("sent", "USDC", "2.5")]
        );
        // Our own: the fee actually paid, final.
        assert_eq!(shown[1].fee.as_deref(), Some("0.000000000000021"));
        assert!(!shown[1].fee_is_max);
        assert_eq!(shown[1].status, "final");
    }

    #[test]
    fn own_payments_say_waiting_confirming_or_final() {
        let kept = Kept::afresh("me");
        let s = sent(3, ETH, COIN / 100, None);
        let row = |b: Balances| items(&kept, std::slice::from_ref(&s), Some(&b), 10).remove(0);
        // Not in a block: waiting, the fee at most what it offered.
        let waiting = row(at(10, COIN, 3));
        assert_eq!((waiting.status, waiting.fee_is_max), ("waiting", true));
        assert_eq!(waiting.fee.as_deref(), Some("0.001"));
        // In a block at the newest heads: confirming.
        let mut b = at(10, COIN, 3);
        b.nonce_high = Some(4);
        assert_eq!(row(b).status, "confirming");
        // Its nonce final: final (its receipt is read next).
        assert_eq!(row(at(20, COIN, 4)).status, "final");
        let mut dropped = s.clone();
        dropped.dropped = true;
        let r = items(&kept, &[dropped], Some(&at(10, COIN, 3)), 10).remove(0);
        assert_eq!(r.status, "dropped");
        assert_eq!(r.fee, None);
    }

    #[test]
    fn a_file_out_of_bounds_starts_afresh_and_dates_read_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = Kept::afresh("me");
        kept.start(10_000, 2_000_000);
        kept.took(
            Range {
                from: kept.next_block,
                to: kept.next_block + 10,
            },
            &logs(vec![], false),
            &me(),
        );
        let mut bad = kept.clone();
        bad.window = 0;
        bad.save(&HistoryFile::for_tests(dir.path()));
        assert_eq!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "me"),
            Kept::afresh("me")
        );
        let mut bad = kept.clone();
        bad.usdc.push(UsdcRow {
            tx: [1; 32],
            log_index: 0,
            block: u64::MAX,
            incoming: true,
            other: [0; 20],
            amount: 1,
        });
        bad.save(&HistoryFile::for_tests(dir.path()));
        assert_eq!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "me"),
            Kept::afresh("me")
        );
        HistoryFile::for_tests(dir.path())
            .write(HISTORY_FILE, &vec![b' '; MAX_FILE_BYTES as usize + 1])
            .unwrap();
        assert_eq!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "me"),
            Kept::afresh("me")
        );

        assert_eq!(date_text(0), "1970-01-01");
        assert_eq!(date_text(1_793_491_200), "2026-11-01");
        assert_eq!(date_text(951_782_400), "2000-02-29");
    }
}
