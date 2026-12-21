//! The self-custody swap board (`keystead_wire::offer`) on relays: reading
//! its three rooms, posting to them, and what they add up to.
//!
//! As with the chat rooms (`rooms`), relays are trusted for nothing: every
//! message read goes through `offer::check` before it counts, so a relay
//! can withhold, delay or repeat messages, never forge or change one. What
//! the board shows is the union of what every relay served.
//!
//! **What the board shows** ([`Board::offers`]): each offer that is live
//! (not expired, withdrawn or taken), at most one per offer key, with when
//! its maker was last heard from. Whether its fee was paid is the wallet's
//! question (it needs the chain): the board says which transaction to look
//! at. One offer per fee payment follows from that check, not from the
//! board: a payment commits to one offer key (`offer::fee_commitment`), so
//! an offer naming someone else's payment fails it. The board never keeps
//! "the first offer naming a payment", or copying a real offer's fee
//! reference into one posted first would push the real one out.
//!
//! **Bounded against a hostile relay**, as the chat rooms are: at most
//! [`MAX_OFFERS`] offers, of which at most [`MAX_OFFERS_PER_SOURCE`] that
//! only one relay served; at most [`MAX_ACCEPTS_PER_OFFER`] accepts per
//! offer; at most [`MAX_NEW_PER_ROUND`] new messages from one relay a
//! round. A relay flooding the board crowds out only itself.

use std::collections::{BTreeMap, BTreeSet};

use keystead_common::Encode;
use keystead_wire::offer::{
    self, room_reader, room_relay_id, Accept, Body, Network, Offer, SwapMessage, SwapRoom,
    CONFIRM_SECS, ONLINE_SECS,
};
use keystead_wire::relay::{PostResult, RelayItem};
use keystead_wire::room::room_stamp_bits;
use keystead_wire::stamp;

use crate::{Connector, Named, RelayLink, SyncError, MAX_STAMP_TRIES};

/// Pages read from one relay in one round.
pub const MAX_PAGES: usize = 10;
/// New messages taken from one relay in one round.
pub const MAX_NEW_PER_ROUND: usize = 2_000;
/// Live offers kept; past it the first seen go.
pub const MAX_OFFERS: usize = 2_000;
/// Offers only one relay served (chat names at most 3 relays).
pub const MAX_OFFERS_PER_SOURCE: usize = MAX_OFFERS / 3;
/// Accepts kept for one offer, first seen first.
pub const MAX_ACCEPTS_PER_OFFER: usize = 20;
/// Withdrawals, "taken" notes and heartbeats kept, each.
pub const MAX_NOTES: usize = 10_000;
/// Team fee settings kept (the newest counts).
pub const MAX_FEES: usize = 100;

/// Which relay served a message.
pub type Source = u16;

/// One live offer as the board shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferView {
    pub id: [u8; 32],
    /// The offer's own key (its author).
    pub author: [u8; 32],
    /// When its maker says it was posted.
    pub time: u64,
    pub offer: Offer,
    /// When its maker was last heard from (the offer itself or a
    /// heartbeat), by the maker's own clock.
    pub last_heard: u64,
}

impl OfferView {
    /// Heard from within [`ONLINE_SECS`] of `now`.
    pub fn online(&self, now: u64) -> bool {
        self.last_heard.saturating_add(ONLINE_SECS) >= now
    }
}

/// One accept of an offer, as the board holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptView {
    pub id: [u8; 32],
    pub author: [u8; 32],
    pub time: u64,
    pub accept: Accept,
}

struct Held {
    author: [u8; 32],
    time: u64,
    offer: Offer,
    /// When this board first saw it (its own counter).
    seen: u64,
    sources: BTreeSet<Source>,
}

/// A withdrawal or "taken" seen before its offer: the accept it names if
/// taken, and when it came.
type EarlyEnd = (Option<[u8; 32]>, u64);

/// What the swap board's rooms hold, from every relay read, checked.
///
/// Everything kept is bounded by the offers held (at most [`MAX_OFFERS`]):
/// heartbeats, withdrawals, "taken" notes and accepts count only for an
/// offer held and, but for accepts, only from its own key, and go with it.
/// The one exception, withdrawals and "taken" notes that come before their
/// offer, is capped at [`MAX_NOTES`], its oldest going first. Full, the
/// board drops what it can check least: offers whose fee the wallet hasn't
/// found paid ([`Board::mark_paid`]) go before paid ones (review of 0.1.8).
#[derive(Default)]
pub struct Board {
    offers: BTreeMap<[u8; 32], Held>,
    /// Offers by when first seen, for dropping the first seen.
    order: BTreeSet<(u64, [u8; 32])>,
    /// Offers only one relay served, per relay.
    only_from: BTreeMap<Source, BTreeSet<(u64, [u8; 32])>>,
    /// The offer holding each key.
    by_author: BTreeMap<[u8; 32], [u8; 32]>,
    /// Offers whose fee the wallet found paid: dropped last.
    paid: BTreeSet<[u8; 32]>,
    /// Held offers withdrawn or taken (by their own key): ID to the accept
    /// taken, if it was taken.
    ended: BTreeMap<[u8; 32], Option<[u8; 32]>>,
    /// Withdrawals and "taken" notes for offers not seen yet, per offer and
    /// signer, so a forged one can't replace the real one. They count once
    /// the offer comes, if its key signed them.
    ended_early: BTreeMap<([u8; 32], [u8; 32]), EarlyEnd>,
    /// The newest heartbeat time of each held offer, from its own key.
    heard: BTreeMap<[u8; 32], u64>,
    accepts: BTreeMap<[u8; 32], Vec<AcceptView>>,
    /// The team's fee settings: (their time, ID) to amount.
    fees: BTreeMap<(u64, [u8; 32]), u64>,
    next_seen: u64,
}

impl Board {
    /// Takes in one message filed in `room`, served by `source`: checked,
    /// then added. Returns its ID when it was new.
    pub fn take(
        &mut self,
        network: Network,
        room: SwapRoom,
        bytes: &[u8],
        now: u64,
        source: Source,
    ) -> Option<[u8; 32]> {
        let oldest = now.saturating_sub(room.retention());
        let message = offer::check(bytes, network, room, now, Some(oldest)).ok()?;
        self.add(&message, source, now)
    }

    fn add(&mut self, m: &SwapMessage, source: Source, now: u64) -> Option<[u8; 32]> {
        let id = m.id();
        // A time ahead of the reader's clock (up to an hour passes the
        // check) counts as now: it can't make a maker look online longer, or
        // an accept last longer.
        let time = m.draft.time.min(now);
        match &m.draft.body {
            Body::Offer(o) => self.add_offer(id, m.author, m.draft.time, o, source),
            Body::Withdraw { offer } => self.end(*offer, m.author, None, now).then_some(id),
            Body::Taken { offer, accept } => {
                self.end(*offer, m.author, Some(*accept), now).then_some(id)
            }
            Body::Present { offer } => {
                // Only for an offer held, from its own key.
                if self.offers.get(offer).map(|h| h.author) != Some(m.author) {
                    return None;
                }
                let last = self.heard.entry(*offer).or_insert(0);
                (time > *last).then(|| {
                    *last = time;
                    id
                })
            }
            Body::Accept(a) => self.add_accept(id, m.author, time, a, now),
            Body::Fee { units } => {
                if self.fees.contains_key(&(m.draft.time, id)) {
                    return None;
                }
                self.fees.insert((m.draft.time, id), *units);
                while self.fees.len() > MAX_FEES {
                    self.fees.pop_first();
                }
                Some(id)
            }
        }
    }

    fn add_offer(
        &mut self,
        id: [u8; 32],
        author: [u8; 32],
        time: u64,
        o: &Offer,
        source: Source,
    ) -> Option<[u8; 32]> {
        if let Some(held) = self.offers.get_mut(&id) {
            if held.sources.insert(source) && held.sources.len() == 2 {
                let key = (held.seen, id);
                for set in self.only_from.values_mut() {
                    set.remove(&key);
                }
            }
            return None;
        }
        // One offer per key (only its holder can sign another).
        if self.by_author.contains_key(&author) {
            return None;
        }
        // A withdrawal or "taken" that came first, signed by this key.
        if let Some((accept, _)) = self.ended_early.remove(&(id, author)) {
            self.ended.insert(id, accept);
        }
        self.ended_early.retain(|(offer, _), _| *offer != id);
        let seen = self.next_seen;
        self.next_seen += 1;
        self.offers.insert(
            id,
            Held {
                author,
                time,
                offer: o.clone(),
                seen,
                sources: BTreeSet::from([source]),
            },
        );
        self.order.insert((seen, id));
        self.only_from.entry(source).or_default().insert((seen, id));
        self.by_author.insert(author, id);
        // One relay alone: its own go past its share, unpaid first.
        while self
            .only_from
            .get(&source)
            .is_some_and(|set| set.len() > MAX_OFFERS_PER_SOURCE)
        {
            let victim = self
                .only_from
                .get(&source)
                .and_then(|set| self.first_to_drop(set));
            let Some(victim) = victim else {
                break;
            };
            self.drop_offer(victim);
        }
        while self.offers.len() > MAX_OFFERS {
            let Some(victim) = self.first_to_drop(&self.order) else {
                break;
            };
            self.drop_offer(victim);
        }
        self.offers.contains_key(&id).then_some(id)
    }

    /// The first seen of `among` not found paid, else the first seen.
    fn first_to_drop(&self, among: &BTreeSet<(u64, [u8; 32])>) -> Option<[u8; 32]> {
        among
            .iter()
            .find(|(_, id)| !self.paid.contains(id))
            .or_else(|| among.iter().next())
            .map(|(_, id)| *id)
    }

    fn drop_offer(&mut self, id: [u8; 32]) {
        let Some(held) = self.offers.remove(&id) else {
            return;
        };
        self.order.remove(&(held.seen, id));
        for set in self.only_from.values_mut() {
            set.remove(&(held.seen, id));
        }
        self.by_author.remove(&held.author);
        self.paid.remove(&id);
        self.ended.remove(&id);
        self.heard.remove(&id);
        self.accepts.remove(&id);
    }

    /// The wallet found offer `id`'s posting fee paid: it is dropped last
    /// when the board is full.
    pub fn mark_paid(&mut self, id: &[u8; 32]) {
        if self.offers.contains_key(id) {
            self.paid.insert(*id);
        }
    }

    /// Lets go of what has run out by `now`: expired offers (with all that
    /// goes with them) and early withdrawals older than the offers room
    /// keeps anything.
    pub fn prune(&mut self, now: u64) {
        let expired: Vec<[u8; 32]> = self
            .offers
            .iter()
            .filter(|(_, held)| held.offer.expires <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.drop_offer(id);
        }
        let oldest = now.saturating_sub(SwapRoom::Offers.retention());
        self.ended_early.retain(|_, (_, at)| *at >= oldest);
    }

    /// A withdrawal or "taken" for `offer`, counted only when signed by the
    /// offer's own key.
    fn end(&mut self, offer: [u8; 32], by: [u8; 32], accept: Option<[u8; 32]>, now: u64) -> bool {
        if self.ended.contains_key(&offer) {
            return false;
        }
        match self.offers.get(&offer) {
            Some(held) if held.author == by => {
                self.ended.insert(offer, accept);
                true
            }
            Some(_) => false,
            None => {
                if self.ended_early.contains_key(&(offer, by)) {
                    return false;
                }
                if self.ended_early.len() >= MAX_NOTES {
                    // Full: the oldest goes, so junk can't freeze it.
                    let oldest = self
                        .ended_early
                        .iter()
                        .min_by_key(|(_, (_, at))| *at)
                        .map(|(key, _)| *key);
                    if let Some(key) = oldest {
                        self.ended_early.remove(&key);
                    }
                }
                self.ended_early.insert((offer, by), (accept, now));
                true
            }
        }
    }

    fn add_accept(
        &mut self,
        id: [u8; 32],
        author: [u8; 32],
        time: u64,
        a: &Accept,
        now: u64,
    ) -> Option<[u8; 32]> {
        // Only for an offer the board holds (an accept of nothing is junk),
        // and only while the maker could still confirm it.
        if !self.offers.contains_key(&a.offer) || time.saturating_add(CONFIRM_SECS) <= now {
            return None;
        }
        let list = self.accepts.entry(a.offer).or_default();
        if list.iter().any(|v| v.id == id) {
            return None;
        }
        // Full, the oldest goes: an attacker filling the list early can't
        // keep later takers out.
        list.retain(|v| v.time.saturating_add(CONFIRM_SECS) > now);
        if list.len() >= MAX_ACCEPTS_PER_OFFER {
            let oldest = list
                .iter()
                .enumerate()
                .min_by_key(|(_, v)| v.time)
                .map(|(at, v)| (at, v.time));
            match oldest {
                Some((at, oldest_time)) if oldest_time < time => {
                    list.remove(at);
                }
                _ => return None,
            }
        }
        list.push(AcceptView {
            id,
            author,
            time,
            accept: a.clone(),
        });
        Some(id)
    }

    fn view(&self, id: [u8; 32], held: &Held) -> OfferView {
        OfferView {
            id,
            author: held.author,
            time: held.time,
            offer: held.offer.clone(),
            last_heard: self.heard.get(&id).copied().unwrap_or(0).max(held.time),
        }
    }

    /// The offers live at `now`: not expired, withdrawn or taken; first
    /// seen first.
    pub fn offers(&self, now: u64) -> Vec<OfferView> {
        self.order
            .iter()
            .filter_map(|(_, id)| self.offers.get(id).map(|held| (*id, held)))
            .filter(|(id, held)| held.offer.expires > now && !self.ended.contains_key(id))
            .map(|(id, held)| self.view(id, held))
            .collect()
    }

    /// The offer `id`, live or not, if the board holds it.
    pub fn offer(&self, id: &[u8; 32]) -> Option<OfferView> {
        self.offers.get(id).map(|held| self.view(*id, held))
    }

    /// Whether offer `id` was withdrawn or taken, and the accept it went to
    /// if taken.
    pub fn ended(&self, id: &[u8; 32]) -> Option<Option<[u8; 32]>> {
        self.ended.get(id).copied()
    }

    /// The accepts of offer `id`, first seen first.
    pub fn accepts(&self, id: &[u8; 32]) -> &[AcceptView] {
        self.accepts.get(id).map_or(&[], Vec::as_slice)
    }

    /// The posting fee in force: the newest team setting by its own time,
    /// else `default`.
    pub fn fee(&self, default: u64) -> u64 {
        self.fees
            .last_key_value()
            .map_or(default, |(_, units)| *units)
    }

    /// The posting fee that was in force at `time`: the newest team setting
    /// dated at or before it, else `default`. The wallet asks with the time
    /// of the fee's own block, which the poster can't choose (review of
    /// 0.1.8: an offer's own time could be backdated to an older fee).
    pub fn fee_at(&self, time: u64, default: u64) -> u64 {
        self.fees
            .range(..=(time, [0xff; 32]))
            .next_back()
            .map_or(default, |(_, units)| *units)
    }
}

/// What one round of reading did.
#[derive(Debug, Default)]
pub struct ReadReport {
    pub read_from: usize,
    pub new: usize,
    pub refused: usize,
    /// Relays and what went wrong; never a key.
    pub problems: Vec<String>,
}

/// The swap board of one network, read from and posted to relays.
pub struct SwapBoard<C: Connector> {
    connector: C,
    network: Network,
    board: Board,
    cursors: BTreeMap<String, u64>,
    sources: BTreeMap<String, Source>,
}

impl<C: Connector> SwapBoard<C> {
    pub fn new(connector: C, network: Network) -> Self {
        SwapBoard {
            connector,
            network,
            board: Board::default(),
            cursors: BTreeMap::new(),
            sources: BTreeMap::new(),
        }
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn board(&self) -> &Board {
        &self.board
    }

    pub fn board_mut(&mut self) -> &mut Board {
        &mut self.board
    }

    fn source(&mut self, endpoint: &str) -> Source {
        if let Some(source) = self.sources.get(endpoint) {
            return *source;
        }
        let next = Source::try_from(self.sources.len()).unwrap_or(Source::MAX);
        self.sources.insert(endpoint.to_string(), next);
        next
    }

    /// Reads all three rooms on each of `relays` since the last round.
    pub fn read(&mut self, relays: &[String], now: u64) -> ReadReport {
        self.board.prune(now);
        let mut report = ReadReport::default();
        let readers: Vec<_> = SwapRoom::ALL
            .into_iter()
            .map(|room| room_reader(self.network, room))
            .collect();
        for endpoint in relays {
            let mut link = match self.connector.connect(endpoint, Named::Own) {
                Ok(link) => link,
                Err(e) => {
                    report.problems.push(format!("{endpoint}: {e}"));
                    continue;
                }
            };
            let source = self.source(endpoint);
            let mut after = self.cursors.get(endpoint).copied().unwrap_or(0);
            let mut answered = false;
            let before = report.new;
            for _ in 0..MAX_PAGES {
                let (items, more) = match link.fetch(readers.clone(), after) {
                    Ok(page) => page,
                    Err(e) => {
                        report.problems.push(format!("{endpoint}: {e}"));
                        break;
                    }
                };
                answered = true;
                let last = items.iter().map(|item| item.seq).max();
                self.take_page(&items, now, source, &mut report);
                match last {
                    Some(last) if last > after => after = last,
                    _ => break,
                }
                if !more || report.new - before >= MAX_NEW_PER_ROUND {
                    break;
                }
            }
            if answered {
                report.read_from += 1;
            }
            self.cursors.insert(endpoint.clone(), after);
        }
        report
    }

    fn take_page(
        &mut self,
        items: &[RelayItem],
        now: u64,
        source: Source,
        report: &mut ReadReport,
    ) {
        for item in items {
            let Some(room) = offer::room_of(self.network, &item.relay_id) else {
                report.refused += 1;
                continue;
            };
            match self
                .board
                .take(self.network, room, &item.envelope, now, source)
            {
                Some(_) => report.new += 1,
                None => {
                    // Already held, or refused: only a failed check counts.
                    let oldest = now.saturating_sub(room.retention());
                    if offer::check(&item.envelope, self.network, room, now, Some(oldest)).is_err()
                    {
                        report.refused += 1;
                    }
                }
            }
        }
    }

    /// Posts `message` (signed) to each of `relays`, in its room, stamped
    /// as each asks; checked here first. Returns the relays that hold it
    /// and what went wrong elsewhere.
    pub fn publish(
        &mut self,
        relays: &[String],
        message: &SwapMessage,
        now: u64,
    ) -> (Vec<String>, Vec<String>) {
        let (held, problems) =
            post_to_relays(&mut self.connector, self.network, relays, message, now);
        if !held.is_empty() {
            self.take_own(message, now);
        }
        (held, problems)
    }

    /// Takes in a message this wallet posted itself, at once (as
    /// [`SwapBoard::publish`] does once a relay holds it).
    pub fn take_own(&mut self, message: &SwapMessage, now: u64) {
        let _ = self.board.add(message, Source::MAX, now);
    }
}

/// Posts `message` to each of `relays` through `connector`, after the same
/// check a relay makes: the relays that hold it, and the problems. Apart
/// from any board, so the slow part (each relay's stamp, seconds at the
/// room stamp) runs with no board borrowed or locked; then
/// [`SwapBoard::take_own`] takes it in.
pub fn post_to_relays<C: Connector>(
    connector: &mut C,
    network: Network,
    relays: &[String],
    message: &SwapMessage,
    now: u64,
) -> (Vec<String>, Vec<String>) {
    let room = message.draft.body.room();
    let bytes = message.to_bytes();
    let oldest = now.saturating_sub(room.retention());
    if let Err(e) = offer::check(&bytes, network, room, now, Some(oldest)) {
        return (Vec::new(), vec![format!("not posted: {e}")]);
    }
    let (mut held, mut problems) = (Vec::new(), Vec::new());
    for endpoint in relays {
        let result = connector
            .connect(endpoint, Named::Own)
            .and_then(|mut link| post(link.as_mut(), network, room, &bytes));
        match result {
            Ok(result) if result.delivered() => held.push(endpoint.clone()),
            Ok(result) => problems.push(format!("{endpoint}: {result:?}")),
            Err(e) => problems.push(format!("{endpoint}: {e}")),
        }
    }
    (held, problems)
}

/// Posts one message's bytes to `room` on one relay with the room stamp its
/// terms ask (the chat rooms' stamp: `room::room_stamp_bits`).
fn post(
    link: &mut dyn RelayLink,
    network: Network,
    room: SwapRoom,
    bytes: &[u8],
) -> Result<PostResult, SyncError> {
    let id = room_relay_id(network, room);
    let mut result = PostResult::BadStamp;
    for _ in 0..MAX_STAMP_TRIES {
        let Some(terms) = link.terms()? else {
            return Ok(PostResult::NotRelay);
        };
        if u32::from(terms.stamp_bits) > stamp::MAX_BITS {
            return Err(SyncError::Network(
                "the relay asks for more work than any relay may".into(),
            ));
        }
        let bits = room_stamp_bits(u32::from(terms.stamp_bits));
        let nonce = stamp::make(&id, bytes, bits).ok_or_else(|| {
            SyncError::Network("the relay asks for more work than any relay may".into())
        })?;
        result = link.post(id, bytes, nonce)?;
        if result != PostResult::BadStamp {
            break;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use keystead_common::Hash256;
    use keystead_wire::offer::{Coin, Draft, PRESENCE_SECS};
    use keystead_wire::room::REGTEST_TEAM_TEST_PHRASE;

    use super::*;

    const NOW: u64 = 1_800_000_000;
    const NET: Network = Network::Regtest;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn team() -> SigningKey {
        SigningKey::from_bytes(&Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0)
    }

    fn offer(fee: u8) -> Offer {
        Offer {
            maker_gives_kstd: true,
            coin: Coin::Btc,
            kstd_amount: 100 * 100_000_000,
            coin_amount: 214_000,
            maker_key: [2; 33],
            hash: [7; 32],
            maker_window: 1_440,
            taker_window: 72,
            expires: NOW + 24 * 60 * 60,
            fee_txid: [fee; 32],
            fee_height: 1_000,
        }
    }

    fn msg(body: Body, time: u64, by: &SigningKey) -> SwapMessage {
        Draft {
            network: NET,
            time,
            body,
        }
        .sign(by)
    }

    fn take(board: &mut Board, m: &SwapMessage, source: Source) -> Option<[u8; 32]> {
        board.take(NET, m.draft.body.room(), &m.to_bytes(), NOW, source)
    }

    #[test]
    fn one_offer_per_key() {
        let mut board = Board::default();
        let first = msg(Body::Offer(offer(1)), NOW, &key(1));
        assert!(take(&mut board, &first, 0).is_some());
        // The same key again, with another fee: refused.
        let again = msg(Body::Offer(offer(2)), NOW, &key(1));
        assert!(take(&mut board, &again, 0).is_none());
        assert_eq!(board.offers(NOW).len(), 1);
    }

    #[test]
    fn a_copied_fee_reference_posted_first_doesnt_push_the_real_offer_out() {
        let mut board = Board::default();
        let real = msg(Body::Offer(offer(1)), NOW, &key(1));
        // A copy of its fee reference, under another key, seen first.
        let copy = msg(Body::Offer(offer(1)), NOW, &key(2));
        assert!(take(&mut board, &copy, 0).is_some());
        assert!(take(&mut board, &real, 0).is_some());
        // Both are held; the wallet's fee check (the commitment names the
        // real offer's key) shows only the real one.
        assert_eq!(board.offers(NOW).len(), 2);
        assert_ne!(
            offer::fee_commitment(NET, &copy.author),
            offer::fee_commitment(NET, &real.author)
        );
    }

    #[test]
    fn expired_withdrawn_and_taken_offers_leave_the_board() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        let b = msg(Body::Offer(offer(2)), NOW, &key(2));
        let c = msg(Body::Offer(offer(3)), NOW, &key(3));
        for m in [&a, &b, &c] {
            take(&mut board, m, 0);
        }
        // Someone else can't withdraw an offer.
        let not_theirs = msg(Body::Withdraw { offer: a.id() }, NOW, &key(9));
        assert!(take(&mut board, &not_theirs, 0).is_none());
        let withdrawn = msg(Body::Withdraw { offer: a.id() }, NOW, &key(1));
        assert!(take(&mut board, &withdrawn, 0).is_some());
        let taken = msg(
            Body::Taken {
                offer: b.id(),
                accept: [5; 32],
            },
            NOW,
            &key(2),
        );
        assert!(take(&mut board, &taken, 0).is_some());
        assert_eq!(board.ended(&b.id()), Some(Some([5; 32])));
        let live: Vec<_> = board.offers(NOW).into_iter().map(|o| o.id).collect();
        assert_eq!(live, vec![c.id()]);
        // Past its expiry, the last one goes too.
        assert!(board.offers(NOW + 24 * 60 * 60).is_empty());
    }

    #[test]
    fn a_withdrawal_that_arrives_first_still_counts() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        let withdrawn = msg(Body::Withdraw { offer: a.id() }, NOW, &key(1));
        assert!(take(&mut board, &withdrawn, 0).is_some());
        take(&mut board, &a, 0);
        assert!(board.offers(NOW).is_empty());
        // But one by another key doesn't.
        let mut board = Board::default();
        let fake = msg(Body::Withdraw { offer: a.id() }, NOW, &key(9));
        take(&mut board, &fake, 0);
        take(&mut board, &a, 0);
        assert_eq!(board.offers(NOW).len(), 1);
    }

    #[test]
    fn presence_comes_from_the_offer_key_and_goes_stale() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW - 3_600, &key(1));
        take(&mut board, &a, 0);
        assert!(!board.offers(NOW)[0].online(NOW));
        // A heartbeat by another key says nothing about this maker.
        let other = msg(Body::Present { offer: a.id() }, NOW, &key(9));
        take(&mut board, &other, 0);
        assert!(!board.offers(NOW)[0].online(NOW));
        let here = msg(Body::Present { offer: a.id() }, NOW, &key(1));
        take(&mut board, &here, 0);
        let view = &board.offers(NOW)[0];
        assert!(view.online(NOW));
        assert!(view.online(NOW + PRESENCE_SECS));
        assert!(!view.online(NOW + ONLINE_SECS + 1));
    }

    #[test]
    fn accepts_are_kept_per_offer_and_bounded() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        take(&mut board, &a, 0);
        let accept = |n: u8, offer: [u8; 32]| {
            msg(
                Body::Accept(Accept {
                    offer,
                    taker_key: [3; 33],
                    maker_timeout: 1_440,
                    taker_timeout: 900_072,
                }),
                NOW,
                &key(n),
            )
        };
        // An accept of an offer the board doesn't hold is junk.
        assert!(take(&mut board, &accept(50, [8; 32]), 0).is_none());
        for n in 0..(MAX_ACCEPTS_PER_OFFER as u8 + 5) {
            take(&mut board, &accept(n + 100, a.id()), 0);
        }
        assert_eq!(board.accepts(&a.id()).len(), MAX_ACCEPTS_PER_OFFER);
    }

    #[test]
    fn the_newest_team_fee_counts_and_only_the_teams() {
        let mut board = Board::default();
        assert_eq!(board.fee(1_000_000), 1_000_000);
        let forged = msg(Body::Fee { units: 1 }, NOW, &key(1));
        assert!(take(&mut board, &forged, 0).is_none());
        let older = msg(Body::Fee { units: 500_000 }, NOW - 100, &team());
        let newer = msg(Body::Fee { units: 200_000 }, NOW - 10, &team());
        take(&mut board, &newer, 0);
        take(&mut board, &older, 0);
        assert_eq!(board.fee(1_000_000), 200_000, "newest by the team's time");
        // An offer is held to the fee of its own time.
        assert_eq!(board.fee_at(NOW - 200, 1_000_000), 1_000_000);
        assert_eq!(board.fee_at(NOW - 50, 1_000_000), 500_000);
        assert_eq!(board.fee_at(NOW, 1_000_000), 200_000);
    }

    // ---- Review of 0.1.8: junk can't freeze or flood the board ----

    fn accept_of(offer: [u8; 32], time: u64, by: &SigningKey) -> SwapMessage {
        msg(
            Body::Accept(Accept {
                offer,
                taker_key: [3; 33],
                maker_timeout: 1_440,
                taker_timeout: 900_072,
            }),
            time,
            by,
        )
    }

    fn take_at(board: &mut Board, m: &SwapMessage, now: u64) -> Option<[u8; 32]> {
        board.take(NET, m.draft.body.room(), &m.to_bytes(), now, 0)
    }

    #[test]
    fn heartbeats_count_only_for_held_offers_and_never_ahead_of_now() {
        let mut board = Board::default();
        // For an offer not held: dropped, so junk can't fill the board.
        let early = msg(Body::Present { offer: [4; 32] }, NOW, &key(1));
        assert!(take(&mut board, &early, 0).is_none());
        let a = msg(Body::Offer(offer(1)), NOW - 3_600, &key(1));
        take(&mut board, &a, 0);
        // Dated an hour ahead: counts as now, not as an hour of "online".
        let ahead = msg(Body::Present { offer: a.id() }, NOW + 3_000, &key(1));
        assert!(take(&mut board, &ahead, 0).is_some());
        let view = &board.offers(NOW)[0];
        assert!(view.online(NOW));
        assert!(!view.online(NOW + ONLINE_SECS + 1));
    }

    #[test]
    fn a_forged_early_withdrawal_cant_replace_the_real_one() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        let real = msg(Body::Withdraw { offer: a.id() }, NOW, &key(1));
        let forged = msg(Body::Withdraw { offer: a.id() }, NOW, &key(9));
        take(&mut board, &real, 0);
        take(&mut board, &forged, 0);
        take(&mut board, &a, 0);
        assert!(board.offers(NOW).is_empty(), "the real withdrawal counted");
    }

    #[test]
    fn early_withdrawals_past_the_cap_push_out_the_oldest_not_the_new() {
        let mut board = Board::default();
        for n in 0..(MAX_NOTES as u32 + 1) {
            let junk = Hash256::sha256(&n.to_be_bytes()).0;
            let m = msg(Body::Withdraw { offer: junk }, NOW, &key(9));
            assert!(take_at(&mut board, &m, NOW + u64::from(n)).is_some());
        }
        // The real one still gets in, and counts.
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        let real = msg(Body::Withdraw { offer: a.id() }, NOW, &key(1));
        assert!(take_at(&mut board, &real, NOW + 20_000).is_some());
        take_at(&mut board, &a, NOW + 20_000);
        assert!(board.offers(NOW + 20_000).is_empty());
    }

    #[test]
    fn accepts_last_the_confirm_window_and_the_newest_push_out_the_oldest() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        take(&mut board, &a, 0);
        // Too old to confirm: not taken in.
        let stale = accept_of(a.id(), NOW - CONFIRM_SECS, &key(50));
        assert!(take(&mut board, &stale, 0).is_none());
        // An attacker fills the list a minute early...
        for n in 0..MAX_ACCEPTS_PER_OFFER as u8 {
            take(&mut board, &accept_of(a.id(), NOW - 60, &key(100 + n)), 0);
        }
        // ...a real taker after still gets in, and the oldest went.
        let real = accept_of(a.id(), NOW, &key(7));
        assert!(take(&mut board, &real, 0).is_some());
        let held = board.accepts(&a.id());
        assert_eq!(held.len(), MAX_ACCEPTS_PER_OFFER);
        assert!(held.iter().any(|v| v.id == real.id()));
    }

    #[test]
    fn a_full_board_drops_unpaid_offers_before_paid_ones() {
        let mut board = Board::default();
        let paid = msg(Body::Offer(offer(1)), NOW, &key(1));
        take(&mut board, &paid, 0);
        take(&mut board, &paid, 1);
        board.mark_paid(&paid.id());
        for n in 0..(MAX_OFFERS as u32 + 10) {
            let mut o = offer(0);
            o.fee_txid = Hash256::sha256(&n.to_be_bytes()).0;
            let mut secret = [0u8; 32];
            secret[..4].copy_from_slice(&n.to_be_bytes());
            secret[31] = 0xdd;
            let junk = msg(Body::Offer(o), NOW, &SigningKey::from_bytes(&secret));
            take(&mut board, &junk, 0);
            take(&mut board, &junk, 1);
        }
        assert!(
            board.offer(&paid.id()).is_some(),
            "the paid offer was pushed out"
        );
        assert!(board.offers(NOW).len() <= MAX_OFFERS);
    }

    #[test]
    fn expired_offers_and_what_goes_with_them_are_let_go() {
        let mut board = Board::default();
        let a = msg(Body::Offer(offer(1)), NOW, &key(1));
        take(&mut board, &a, 0);
        take(
            &mut board,
            &msg(Body::Present { offer: a.id() }, NOW, &key(1)),
            0,
        );
        take(&mut board, &accept_of(a.id(), NOW, &key(7)), 0);
        board.prune(NOW + 24 * 60 * 60);
        assert!(board.offer(&a.id()).is_none());
        assert!(board.accepts(&a.id()).is_empty());
        assert!(board.heard.is_empty());
    }

    #[test]
    fn one_relay_flooding_the_board_crowds_out_only_itself() {
        let mut board = Board::default();
        // Two relays serve the real offers.
        let real: Vec<_> = (0..10u8)
            .map(|n| msg(Body::Offer(offer(n)), NOW, &key(n + 1)))
            .collect();
        for m in &real {
            take(&mut board, m, 0);
            take(&mut board, m, 1);
        }
        // A third serves thousands from throwaway keys.
        for n in 0..(MAX_OFFERS_PER_SOURCE as u32 + 200) {
            let mut o = offer(0);
            o.fee_txid = Hash256::sha256(&n.to_be_bytes()).0;
            let mut secret = [0u8; 32];
            secret[..4].copy_from_slice(&n.to_be_bytes());
            secret[31] = 0xee;
            let junk = msg(Body::Offer(o), NOW, &SigningKey::from_bytes(&secret));
            take(&mut board, &junk, 2);
        }
        let live = board.offers(NOW);
        for m in &real {
            assert!(
                live.iter().any(|o| o.id == m.id()),
                "a real offer was pushed out"
            );
        }
        assert!(live.len() <= MAX_OFFERS_PER_SOURCE + real.len());
    }
}
