//! SOL history (phase 8): what each transaction touching the wallet's SOL
//! address did to its balance, as two Solana servers run by different
//! companies agreed (`keystead_sol::history`), kept beside the wallet.
//!
//! Finalized transactions never change, so each is asked for once and kept
//! (at most [`MAX_KEPT`]); a refresh asks for at most [`NEW_PER_REFRESH`]
//! new ones, every [`HISTORY_SECS`], so free servers' rate limits hold.
//! What is listed but not read yet is kept too, so a transaction servers
//! disagreed on, or a gap of more new ones than a page, is never lost when
//! the list moves on. The file holds public chain data for this wallet's
//! address, nothing secret, like `sol.json` beside it.

use std::collections::HashSet;

use keystead_sol::history::{is_block_time, is_signature, Effect, Signature, MAX_PAGE};
use serde::{Deserialize, Serialize};

use crate::history_file::{HistoryFile, Read};

use crate::sol::sol_text;

/// Plain, as `wallet.db` and `btc.db` are (ADR 0122: encrypting them
/// all together). Display-only: nothing in it feeds the balance, sending
/// or a limit.
pub const HISTORY_FILE: &str = "sol_history.json";
/// The most transactions kept.
pub const MAX_KEPT: usize = 1_000;
/// The most transactions listed but not read yet, and the most the servers
/// no longer keep that are remembered by id.
pub const MAX_LISTED: usize = 300;
/// The most gaps (more new transactions than one page between refreshes)
/// being read down at once.
pub const MAX_GAPS: usize = 4;
/// The most pages of the list read in one refresh.
pub const PAGES_PER_REFRESH: usize = 4;
/// The most transactions asked for in one refresh.
pub const NEW_PER_REFRESH: usize = 10;
/// How often the history is refreshed.
pub const HISTORY_SECS: u64 = 300;
/// After the newest page split (one server a moment behind the others),
/// only that page is asked again this much sooner, up to [`SPLITS_SAID`]
/// times; then refreshes go back to [`HISTORY_SECS`] (second review, M1).
pub const SPLIT_RETRY_SECS: u64 = 60;
/// The newest page splitting this many refreshes running is said.
pub const SPLITS_SAID: u32 = 3;
/// The longest wait before a disputed transaction is asked for again: the
/// wait doubles from [`HISTORY_SECS`] with each disagreement.
pub const MAX_RETRY_SECS: u64 = 24 * 3_600;
/// Servers saying they no longer keep a transaction this many times, an
/// hour apart, before it is passed over (a lagging server may say it once).
pub const NULLS_TO_GONE: u32 = 3;
const NULL_RETRY_SECS: u64 = 3_600;
/// The largest history file read: what the bounds above allow, with room.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// One transaction, as two operators agreed on it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub id: String,
    pub slot: u64,
    pub time: Option<u64>,
    pub sent: u64,
    pub received: u64,
    pub fee: u64,
    /// This wallet paid the fee; otherwise it isn't this wallet's cost.
    pub paid_fee: bool,
    /// The network refused it: only the fee moved.
    pub failed: bool,
    /// A plain transfer: "Received" or "Sent"; otherwise "Other Solana
    /// activity".
    pub plain: bool,
}

impl Seen {
    pub fn new(listed: &Listed, effect: &Effect) -> Seen {
        Seen {
            id: listed.id.clone(),
            slot: listed.slot,
            time: effect.time.or(listed.time),
            sent: effect.sent,
            received: effect.received,
            fee: effect.fee,
            paid_fee: effect.paid_fee,
            failed: effect.failed,
            plain: effect.plain_transfer,
        }
    }

    /// What two operators' agreed effect could be: money moved one way at
    /// most, and a failed transaction only cost a fee.
    fn sound(&self) -> bool {
        (self.sent == 0 || self.received == 0)
            && !(self.failed && self.received > 0)
            && self.time.is_none_or(is_block_time)
    }
}

/// A transaction listed but not read yet: kept so it is asked for again
/// until servers agree on it, however far the list has moved on (review of
/// the SOL history, H2).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub slot: u64,
    pub time: Option<u64>,
    /// Servers disagreed on it the last time it was asked for.
    pub disputed: bool,
    /// Disagreements so far: each doubles the wait before the next ask.
    pub tries: u32,
    /// Times servers said they no longer keep it.
    pub nulls: u32,
    /// Not asked for again before this (unix seconds; 0: at once).
    pub retry_at: u64,
}

/// Where a gap's reading resumes, and the newest slot known when it
/// opened: reading stops on meeting a known transaction or going below
/// that slot, so it ends even when what it would meet is no longer kept
/// (second review, M2).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub before: String,
    pub floor: u64,
}

/// The kept history of one address.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    pub address: String,
    /// Newest first.
    pub seen: Vec<Seen>,
    /// Listed, not read yet (or disputed), newest first.
    pub listed: Vec<Listed>,
    /// Servers agree they no longer keep these (public servers prune old
    /// history): passed over and said. Newest first.
    pub unavailable: Vec<Listed>,
    /// Further ones past [`MAX_LISTED`], counted so the line stays true.
    pub unavailable_more: u64,
    /// Gaps being read down (review of the SOL history, H1).
    pub gaps: Vec<Gap>,
    /// Where reading further back resumes.
    pub older: Option<String>,
    /// The servers' list of this address's transactions has been read to
    /// its end (or past what is kept).
    pub reached_end: bool,
    /// More than [`MAX_KEPT`] came: the oldest were let go, and say so.
    pub truncated: bool,
}

fn newest_first(a_slot: u64, a_id: &str, b_slot: u64, b_id: &str) -> std::cmp::Ordering {
    b_slot.cmp(&a_slot).then_with(|| a_id.cmp(b_id))
}

/// Twice the wait for each disagreement, from [`HISTORY_SECS`] up to
/// [`MAX_RETRY_SECS`].
fn retry_wait(tries: u32) -> u64 {
    HISTORY_SECS
        .checked_shl(tries.min(16))
        .unwrap_or(MAX_RETRY_SECS)
        .min(MAX_RETRY_SECS)
}

impl Kept {
    fn afresh(address: &str) -> Kept {
        Kept {
            address: address.to_string(),
            ..Kept::default()
        }
    }

    /// The kept history of `address`; another address's file (a restored
    /// wallet in the same folder) starts afresh, and so does one too large,
    /// unreadable, or with anything out of bounds or inconsistent. Nothing
    /// from a bad file is kept.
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

    /// Within bounds; every id a transaction id, and each in one place
    /// only; newest first; every amount one this wallet's history could
    /// hold (second review, L9).
    fn sound(&self) -> bool {
        let bounded = self.seen.len() <= MAX_KEPT
            && self.listed.len() <= MAX_LISTED
            && self.unavailable.len() <= MAX_LISTED
            && self.gaps.len() <= MAX_GAPS;
        if !bounded {
            return false;
        }
        let pending = || self.listed.iter().chain(&self.unavailable);
        let mut ids = HashSet::new();
        let unique = self
            .seen
            .iter()
            .map(|s| s.id.as_str())
            .chain(pending().map(|l| l.id.as_str()))
            .all(|id| is_signature(id) && ids.insert(id));
        let in_order = |slots: Vec<u64>| slots.windows(2).all(|w| w[0] >= w[1]);
        unique
            && self.seen.iter().all(Seen::sound)
            && pending().all(|l| l.time.is_none_or(is_block_time))
            && in_order(self.seen.iter().map(|s| s.slot).collect())
            && in_order(self.listed.iter().map(|l| l.slot).collect())
            && in_order(self.unavailable.iter().map(|l| l.slot).collect())
            && self.gaps.iter().all(|g| is_signature(&g.before))
            && self.older.iter().all(|o| is_signature(o))
            && !(self.reached_end && self.older.is_some())
    }

    /// Best effort: if it can't be written it is asked for again later.
    pub(crate) fn save(&self, file: &HistoryFile) {
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = file.write(HISTORY_FILE, &bytes);
        }
    }

    pub fn knows(&self, id: &str) -> bool {
        self.seen.iter().any(|s| s.id == id)
            || self.listed.iter().any(|l| l.id == id)
            || self.unavailable.iter().any(|l| l.id == id)
    }

    fn knows_nothing(&self) -> bool {
        self.seen.is_empty()
            && self.listed.is_empty()
            && self.unavailable.is_empty()
            && self.unavailable_more == 0
    }

    /// The newest slot known: where a new gap's reading stops.
    fn newest_known(&self) -> u64 {
        let seen = self.seen.iter().map(|s| s.slot);
        let pending = self.listed.iter().chain(&self.unavailable).map(|l| l.slot);
        seen.chain(pending).max().unwrap_or(0)
    }

    /// Lists a page's transactions not known yet. Reading down to known
    /// history (`stop`), it stops at the first known one or below `floor`,
    /// and says whether it got there; reading further back, known ones are
    /// passed over (second review, L6).
    fn take(&mut self, page: &[Signature], floor: Option<u64>, stop: bool) -> bool {
        let mut met = false;
        for sig in page {
            if floor.is_some_and(|f| sig.slot < f) {
                met = true;
                break;
            }
            if self.knows(&sig.id) {
                if stop {
                    met = true;
                    break;
                }
                continue;
            }
            self.listed.push(Listed {
                id: sig.id.clone(),
                slot: sig.slot,
                time: sig.time,
                disputed: false,
                tries: 0,
                nulls: 0,
                retry_at: 0,
            });
        }
        self.listed
            .sort_by(|a, b| newest_first(a.slot, &a.id, b.slot, &b.id));
        met
    }

    /// The newest page. Nothing known yet: it starts the list. Otherwise
    /// what is new above the newest known is listed, and a full page that
    /// doesn't reach known history leaves a gap to read down. With no room
    /// it waits.
    pub fn list_newest(&mut self, page: &[Signature]) {
        if self.listed.len() + MAX_PAGE > MAX_LISTED {
            return;
        }
        let last = page.last().map(|s| s.id.clone());
        let full = page.len() >= MAX_PAGE;
        if self.knows_nothing() {
            self.take(page, None, true);
            match last.filter(|_| full) {
                Some(last) => self.older = Some(last),
                None => self.reached_end = true,
            }
            return;
        }
        let floor = self.newest_known();
        let reaches = page.iter().any(|s| s.slot < floor || self.knows(&s.id));
        if full && !reaches && self.gaps.len() >= MAX_GAPS {
            return;
        }
        let met = self.take(page, Some(floor), true);
        if let Some(before) = last.filter(|_| full && !met) {
            self.gaps.push(Gap { before, floor });
        }
    }

    /// The next page to read, below this id, and whether it is a gap's
    /// (read before going further back). Further back is read only once
    /// what is listed is nearly read, so newer transactions come first.
    pub fn next_page(&self) -> Option<(String, bool)> {
        if let Some(gap) = self.gaps.last() {
            return (self.listed.len() + MAX_PAGE <= MAX_LISTED)
                .then(|| (gap.before.clone(), true));
        }
        if self.reached_end || self.listed.len() >= MAX_PAGE || self.seen.len() >= MAX_KEPT {
            return None;
        }
        self.older.clone().map(|o| (o, false))
    }

    /// A page of the newest gap: closed only once it reaches known history.
    /// A list that ends first keeps the gap, resuming below what it did
    /// list, to be read again next time, and says so: `true` (second
    /// review, M3).
    pub fn list_gap(&mut self, page: &[Signature]) -> bool {
        let Some(floor) = self.gaps.last().map(|g| g.floor) else {
            return false;
        };
        if self.take(page, Some(floor), true) {
            self.gaps.pop();
            return false;
        }
        if let (Some(last), Some(gap)) = (page.last(), self.gaps.last_mut()) {
            gap.before = last.id.clone();
        }
        page.len() < MAX_PAGE
    }

    /// A page further back.
    pub fn list_older(&mut self, page: &[Signature]) {
        self.take(page, None, false);
        match page.last().filter(|_| page.len() >= MAX_PAGE) {
            Some(last) => self.older = Some(last.id.clone()),
            None => {
                self.older = None;
                self.reached_end = true;
            }
        }
    }

    /// Up to `n` listed transactions due to be asked for: new ones newest
    /// first, then those waiting again (disputed, or said not to be kept),
    /// longest waiting first, so every one gets its turn (second review,
    /// L7).
    pub fn to_read(&self, now: u64, n: usize) -> Vec<Listed> {
        let due = |l: &&Listed| l.retry_at <= now;
        let again = |l: &&Listed| l.disputed || l.nulls > 0;
        let fresh = self.listed.iter().filter(due).filter(|l| !again(l));
        let mut waited: Vec<&Listed> = self.listed.iter().filter(due).filter(again).collect();
        waited.sort_by_key(|l| (l.retry_at, std::cmp::Reverse(l.slot)));
        fresh.chain(waited).take(n).cloned().collect()
    }

    /// Two operators agreed on it.
    pub fn read(&mut self, listed: &Listed, effect: &Effect) {
        self.listed.retain(|l| l.id != listed.id);
        self.add(vec![Seen::new(listed, effect)]);
    }

    /// Servers disagreed on it: kept, and asked for again after a wait
    /// that doubles each time.
    pub fn dispute(&mut self, id: &str, now: u64) {
        for l in self.listed.iter_mut().filter(|l| l.id == id) {
            l.disputed = true;
            l.tries = l.tries.saturating_add(1);
            l.retry_at = now.saturating_add(retry_wait(l.tries));
        }
    }

    /// Servers agreed they don't keep it: asked again an hour later, and
    /// passed over after [`NULLS_TO_GONE`] such answers (review of the SOL
    /// history, M3; second review, L8).
    pub fn not_kept(&mut self, id: &str, now: u64) {
        let Some(i) = self.listed.iter().position(|l| l.id == id) else {
            return;
        };
        let l = &mut self.listed[i];
        l.nulls = l.nulls.saturating_add(1);
        l.retry_at = now.saturating_add(NULL_RETRY_SECS);
        if l.nulls < NULLS_TO_GONE {
            return;
        }
        let gone = self.listed.remove(i);
        self.unavailable.push(Listed {
            disputed: false,
            retry_at: 0,
            ..gone
        });
        self.unavailable
            .sort_by(|a, b| newest_first(a.slot, &a.id, b.slot, &b.id));
        if self.unavailable.len() > MAX_LISTED {
            self.unavailable.truncate(MAX_LISTED);
            self.unavailable_more = self.unavailable_more.saturating_add(1);
        }
    }

    /// Adds what two operators agreed on, newest first, at most
    /// [`MAX_KEPT`] (the oldest go, which is said; reading further back
    /// then stops).
    pub fn add(&mut self, new: Vec<Seen>) {
        for s in new {
            if !self.seen.iter().any(|k| k.id == s.id) {
                self.seen.push(s);
            }
        }
        self.seen
            .sort_by(|a, b| newest_first(a.slot, &a.id, b.slot, &b.id));
        if self.seen.len() > MAX_KEPT {
            self.seen.truncate(MAX_KEPT);
            self.reached_end = true;
            self.older = None;
            self.truncated = true;
        }
    }

    /// Some transaction servers disagreed on is still left out.
    pub fn disputed(&self) -> bool {
        self.listed.iter().any(|l| l.disputed)
    }

    /// Transactions still to read, listed or further back.
    pub fn incomplete(&self) -> bool {
        !self.listed.is_empty() || !self.gaps.is_empty() || !self.reached_end
    }

    /// The lines for what isn't shown: transactions Solana's servers no
    /// longer keep, and the oldest let go past [`MAX_KEPT`].
    pub fn notes(&self) -> Vec<String> {
        let gone = (self.unavailable.len() as u64).saturating_add(self.unavailable_more);
        let mut notes = Vec::new();
        match gone {
            0 => {}
            1 => notes.push(
                "1 older Solana payment can't be shown: Solana's servers no longer keep it.".into(),
            ),
            n => notes.push(format!(
                "{n} older Solana payments can't be shown: Solana's servers no longer keep them."
            )),
        }
        if self.truncated {
            notes.push(format!(
                "Only your newest {MAX_KEPT} Solana payments are kept here; older ones can't be shown."
            ));
        }
        notes
    }
}

/// One SOL transaction for History, Activity and the CSV: Bitcoin's shape
/// with SOL's 9 decimals; `failed` and `other` choose its label.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SolHistoryItem {
    pub txid: String,
    /// Received less sent is what it did to this wallet (fee included when
    /// this wallet paid it).
    pub sent: String,
    pub received: String,
    /// Only when this wallet paid it (review of the SOL history, M4).
    pub fee: Option<String>,
    /// Finalized: 1.
    pub confirmations: u32,
    pub time: Option<u64>,
    pub can_speed_up: bool,
    /// The network refused it: "Failed Solana payment", with the fee it
    /// cost.
    pub failed: bool,
    /// Not a plain transfer: "Other Solana activity", still with its amount.
    pub other: bool,
    /// As Bitcoin's: never, a finalized transaction being final.
    pub confirming: bool,
}

impl From<&Seen> for SolHistoryItem {
    fn from(s: &Seen) -> Self {
        SolHistoryItem {
            txid: s.id.clone(),
            sent: sol_text(s.sent),
            received: sol_text(s.received),
            fee: s.paid_fee.then(|| sol_text(s.fee)),
            confirmations: 1,
            time: s.time,
            can_speed_up: false,
            failed: s.failed,
            other: !s.plain && !s.failed,
            confirming: false,
        }
    }
}

/// The SOL history and how it was checked, worded as the balance is.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SolHistory {
    pub items: Vec<SolHistoryItem>,
    /// "off", "starting", "ok", "disagree" or "problem", as `SolStatus`.
    pub sync: &'static str,
    pub sync_words: String,
    /// Transactions are still being read, newer or further back.
    pub incomplete: bool,
    /// What isn't shown and why ([`Kept::notes`]).
    pub notes: Vec<String>,
}

pub const DISPUTED: &str = "Some Solana payments couldn't be checked because servers disagree.";

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_sol::rpc::base58_id;

    fn id(n: u64) -> String {
        let mut bytes = [7u8; 64];
        bytes[..8].copy_from_slice(&n.to_le_bytes());
        base58_id(&bytes)
    }

    fn seen(n: u64) -> Seen {
        Seen {
            id: id(n),
            slot: n,
            time: None,
            sent: 0,
            received: 1,
            fee: 5_000,
            paid_fee: false,
            failed: false,
            plain: true,
        }
    }

    /// A page of the servers' list, newest first, from slot `top` down.
    fn page(top: u64, len: u64) -> Vec<Signature> {
        (0..len)
            .map(|i| Signature {
                id: id(top - i),
                slot: top - i,
                time: None,
                failed: false,
            })
            .collect()
    }

    fn effect() -> Effect {
        Effect {
            sent: 0,
            received: 1,
            fee: 5_000,
            paid_fee: false,
            plain_transfer: true,
            failed: false,
            time: None,
        }
    }

    /// Reads everything listed, as refreshes would.
    fn read_all(kept: &mut Kept) {
        for l in kept.to_read(u64::MAX, usize::MAX) {
            kept.read(&l, &effect());
        }
    }

    #[test]
    fn kept_newest_first_once_each_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = Kept::load(&HistoryFile::for_tests(dir.path()), "me");
        kept.add(vec![seen(1), seen(3), seen(2), seen(3)]);
        assert_eq!(
            kept.seen.iter().map(|s| s.slot).collect::<Vec<_>>(),
            [3, 2, 1]
        );
        kept.save(&HistoryFile::for_tests(dir.path()));
        assert_eq!(Kept::load(&HistoryFile::for_tests(dir.path()), "me"), kept);
        // Another address's file starts afresh.
        assert!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "someone else")
                .seen
                .is_empty()
        );

        assert!(kept.notes().is_empty());
        kept.add((0..MAX_KEPT as u64 + 5).map(seen).collect());
        assert_eq!(kept.seen.len(), MAX_KEPT);
        assert!(kept.reached_end && kept.truncated);
        assert_eq!(kept.seen[0].slot, MAX_KEPT as u64 + 4);
        // Letting the oldest go is said, never silent.
        assert_eq!(
            kept.notes(),
            ["Only your newest 1000 Solana payments are kept here; older ones can't be shown."]
        );
    }

    /// Spoils a good file one way.
    type Spoil = Box<dyn Fn(&mut Kept)>;

    #[test]
    fn a_file_out_of_bounds_or_inconsistent_starts_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = Kept::load(&HistoryFile::for_tests(dir.path()), "me");
        kept.add(vec![seen(2), seen(1)]);
        kept.list_newest(&page(3, 3));
        assert_eq!(kept.listed.len(), 1);
        let bad: Vec<(&str, Spoil)> = vec![
            ("a bad id", Box::new(|k| k.seen[0].id = "not an id".into())),
            (
                "too many gaps",
                Box::new(|k| {
                    k.gaps = vec![
                        Gap {
                            before: id(1),
                            floor: 1
                        };
                        MAX_GAPS + 1
                    ]
                }),
            ),
            ("an id twice", Box::new(|k| k.seen[1].id = id(2))),
            ("seen and listed", Box::new(|k| k.listed[0].id = id(1))),
            ("out of order", Box::new(|k| k.seen.swap(0, 1))),
            ("both ways", Box::new(|k| k.seen[0].sent = 1)),
            ("failed yet received", Box::new(|k| k.seen[0].failed = true)),
            ("an absurd time", Box::new(|k| k.seen[0].time = Some(5))),
            (
                "ended yet going further",
                Box::new(|k| {
                    k.reached_end = true;
                    k.older = Some(id(1));
                }),
            ),
        ];
        for (why, spoil) in bad {
            let mut file = kept.clone();
            spoil(&mut file);
            file.save(&HistoryFile::for_tests(dir.path()));
            assert_eq!(
                Kept::load(&HistoryFile::for_tests(dir.path()), "me"),
                Kept::afresh("me"),
                "{why}"
            );
        }
        // Too large to be ours.
        let big = vec![b' '; MAX_FILE_BYTES as usize + 1];
        HistoryFile::for_tests(dir.path())
            .write(HISTORY_FILE, &big)
            .unwrap();
        assert_eq!(
            Kept::load(&HistoryFile::for_tests(dir.path()), "me"),
            Kept::afresh("me")
        );
        kept.save(&HistoryFile::for_tests(dir.path()));
        assert_eq!(Kept::load(&HistoryFile::for_tests(dir.path()), "me"), kept);
    }

    #[test]
    fn more_new_than_a_page_leaves_a_gap_that_is_read_down_to_the_known() {
        let mut kept = Kept::afresh("me");
        // A history of 10: one short page, the whole list.
        kept.list_newest(&page(10, 10));
        assert!(kept.reached_end);
        read_all(&mut kept);
        assert_eq!(kept.seen.len(), 10);

        // 60 new arrive between refreshes (slots 11 to 70): the newest
        // page is all new, so a gap is read down until slot 10 is met.
        kept.list_newest(&page(70, MAX_PAGE as u64));
        assert_eq!(
            kept.gaps,
            [Gap {
                before: id(46),
                floor: 10
            }]
        );
        assert_eq!(kept.next_page(), Some((id(46), true)));
        assert!(!kept.list_gap(&page(45, MAX_PAGE as u64)));
        assert_eq!(kept.gaps[0].before, id(21));
        assert!(!kept.list_gap(&page(20, 20)));
        assert!(kept.gaps.is_empty(), "closed on meeting slot 10");
        assert_eq!(kept.listed.len(), 60);
        assert!(kept.incomplete());
        read_all(&mut kept);
        let slots: Vec<u64> = kept.seen.iter().map(|s| s.slot).collect();
        assert_eq!(slots, (1..=70).rev().collect::<Vec<_>>(), "nothing skipped");
        assert!(!kept.incomplete());

        // A few new: listed down to the newest known, no gap.
        kept.list_newest(&page(73, MAX_PAGE as u64));
        assert!(kept.gaps.is_empty());
        assert_eq!(kept.listed.len(), 3);
    }

    #[test]
    fn a_gap_ends_at_its_floor_and_never_closes_short_of_it() {
        let mut kept = Kept::afresh("me");
        kept.list_newest(&page(10, 10));
        read_all(&mut kept);
        kept.list_newest(&page(70, MAX_PAGE as u64));
        // The list ends before reaching known history (servers that
        // prune): the gap stays, to be read again, and that is said.
        assert!(kept.list_gap(&page(45, 3)));
        assert_eq!(kept.gaps[0].before, id(43), "resumes below what it listed");
        assert!(kept.incomplete());
        // Its meeting point no longer kept (let go past the bound): the
        // floor still ends it, so nothing is read past it.
        kept.seen.clear();
        assert!(!kept.list_gap(&page(42, MAX_PAGE as u64)));
        assert!(!kept.list_gap(&page(17, 17)));
        assert!(kept.gaps.is_empty());
        let slots: Vec<u64> = kept.listed.iter().map(|l| l.slot).collect();
        assert_eq!(
            slots,
            (10..=70).rev().collect::<Vec<_>>(),
            "nothing skipped"
        );
    }

    #[test]
    fn a_long_history_is_read_back_only_as_what_is_listed_is_read() {
        let mut kept = Kept::afresh("me");
        kept.list_newest(&page(60, MAX_PAGE as u64));
        assert_eq!(kept.older, Some(id(36)));
        // Listed first, further back after.
        assert_eq!(kept.next_page(), None);
        read_all(&mut kept);
        assert_eq!(kept.next_page(), Some((id(36), false)));
        // A known one in an older page is passed over, not stopped at.
        kept.add(vec![seen(30)]);
        kept.list_older(&page(35, MAX_PAGE as u64));
        assert_eq!(kept.listed.len(), MAX_PAGE - 1);
        assert!(kept.knows(&id(11)));
        read_all(&mut kept);
        kept.list_older(&page(10, 10));
        assert!(kept.reached_end && kept.older.is_none());
        read_all(&mut kept);
        assert_eq!(kept.seen.len(), 60);
        assert!(!kept.incomplete());
    }

    #[test]
    fn disputed_ones_wait_longer_each_time_and_take_turns() {
        let mut kept = Kept::afresh("me");
        kept.list_newest(&page(5, 5));
        kept.dispute(&id(5), 1_000);
        assert!(kept.disputed());
        // Not asked again until its wait is over; the rest go first.
        let slots = |v: Vec<Listed>| v.iter().map(|l| l.slot).collect::<Vec<_>>();
        assert_eq!(slots(kept.to_read(1_000, 10)), [4, 3, 2, 1]);
        assert_eq!(
            slots(kept.to_read(1_000 + HISTORY_SECS * 2, 10)),
            [4, 3, 2, 1, 5]
        );
        // Twice the wait after a second disagreement, capped at a day.
        kept.dispute(&id(5), 2_000);
        assert_eq!(kept.listed[0].retry_at, 2_000 + HISTORY_SECS * 4);
        for _ in 0..40 {
            kept.dispute(&id(5), 2_000);
        }
        assert_eq!(kept.listed[0].retry_at, 2_000 + MAX_RETRY_SECS);

        // Many disputed: the longest waiting come first, so each gets a
        // turn rather than the same few every time.
        for n in 1..=4 {
            kept.dispute(&id(n), 10_000 - n);
        }
        let now = u64::MAX;
        assert_eq!(slots(kept.to_read(now, 2)), [4, 3]);
        kept.dispute(&id(4), 20_000);
        kept.dispute(&id(3), 20_000);
        assert_eq!(slots(kept.to_read(now, 2)), [2, 1]);

        read_all(&mut kept);
        assert!(!kept.disputed() && !kept.incomplete());
    }

    #[test]
    fn one_not_kept_answer_is_asked_again_and_only_repeated_ones_pass_it_over() {
        let mut kept = Kept::afresh("me");
        kept.list_newest(&page(3, 3));
        kept.not_kept(&id(2), 0);
        assert!(
            kept.unavailable.is_empty(),
            "a lagging server may say it once"
        );
        assert_eq!(kept.listed[1].retry_at, NULL_RETRY_SECS);
        for t in 1..NULLS_TO_GONE as u64 {
            kept.not_kept(&id(2), t * NULL_RETRY_SECS);
        }
        assert_eq!(kept.unavailable.len(), 1);
        assert!(kept.knows(&id(2)), "not listed again");
        assert_eq!(
            kept.notes(),
            ["1 older Solana payment can't be shown: Solana's servers no longer keep it."]
        );
        // Past the bound, the count stays true.
        kept.unavailable_more = 4;
        assert_eq!(
            kept.notes(),
            ["5 older Solana payments can't be shown: Solana's servers no longer keep them."]
        );
    }

    #[test]
    fn every_transaction_keeps_its_amount_and_a_fee_only_when_paid_here() {
        let mut s = seen(1);
        s.plain = false;
        s.sent = 1_500_000_000;
        s.received = 0;
        let item = SolHistoryItem::from(&s);
        assert_eq!((item.sent.as_str(), item.received.as_str()), ("1.5", "0"));
        assert!(item.other && !item.failed);
        assert_eq!(item.fee, None, "the other side paid it");
        s.paid_fee = true;
        assert_eq!(SolHistoryItem::from(&s).fee.as_deref(), Some("0.000005"));
        // Failed: its own label, with the fee it cost.
        s.failed = true;
        s.sent = 5_000;
        let item = SolHistoryItem::from(&s);
        assert!(item.failed && !item.other);
        assert_eq!(item.sent, "0.000005");
    }
}
