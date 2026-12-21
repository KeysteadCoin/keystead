//! The official channels' rooms on relays (`keystead_wire::room`): reading
//! them, posting to them, and what they add up to.
//!
//! Relays are trusted for nothing here either. Every message read is put
//! through `room::check` before it counts, so a relay can withhold, delay
//! or repeat messages, but never forge one, label one as the team's, or
//! move one to another channel or network. What is shown is the union of
//! what every relay served.
//!
//! **What a room shows** ([`Board::view`]): its posts, the team's posts for
//! it (filed in the team room), less those a team hide names, in the order
//! this wallet first saw them (an author's claimed time is shown, never
//! trusted for order or for what goes first); in Suggestions and Requests,
//! each post's votes, counting each room key once. Votes are as strong as
//! room keys are dear, which is not very: a count is what people said, not
//! a poll.
//!
//! **A hostile relay can't push out what others served.** A relay can make
//! as many messages as it likes from throwaway keys, so the board bounds
//! what any one source can take:
//! - the team's posts are a bucket of their own ([`MAX_TEAM_POSTS`] a
//!   channel), which only the team key can fill;
//! - members' posts that only one relay served are at most
//!   [`MAX_POSTS_PER_SOURCE`] a channel per relay, its own oldest going
//!   first, so a relay flooding a channel crowds out only itself;
//! - one room key keeps at most [`MAX_POSTS_PER_AUTHOR`] posts a channel;
//! - a channel keeps at most [`MAX_POSTS`] members' posts, the first seen
//!   going first;
//! - a round takes at most [`MAX_NEW_PER_ROUND`] new messages from one
//!   relay (the rest wait for the next round).
//!
//! Votes count only for posts the board holds (a vote that arrives before
//! its post waits, [`MAX_PENDING_VOTES`] at most), at most
//! [`MAX_VOTERS_PER_POST`] a post; past [`MAX_VOTES`] in all the votes of
//! the first-seen posts go, so votes never freeze. A post that goes takes
//! its votes with it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use keystead_common::Encode;
use keystead_wire::relay::{PostResult, RelayItem};
use keystead_wire::room::{
    self, filed_in, max_age, room_reader, room_relay_id, room_stamp_bits, Body, Network, Room,
    RoomMessage,
};
use keystead_wire::stamp;

use crate::{Connector, Named, RelayLink, SyncError, MAX_STAMP_TRIES};

/// Pages read from one relay in one round (500 messages each at most).
pub const MAX_ROOM_PAGES: usize = 10;
/// New messages taken from one relay in one round; the rest come next
/// round.
pub const MAX_NEW_PER_ROUND: usize = 2_000;
/// Members' posts kept for one channel; past it the first seen go.
pub const MAX_POSTS: usize = 5_000;
/// The team's posts kept for one channel, apart from members' posts.
pub const MAX_TEAM_POSTS: usize = 1_000;
/// Members' posts one relay alone served, kept for one channel: a third of
/// [`MAX_POSTS`] (chat names at most 3 relays), so the relays that served
/// the rest keep their share.
pub const MAX_POSTS_PER_SOURCE: usize = MAX_POSTS / 3;
/// Posts one room key keeps in one channel.
pub const MAX_POSTS_PER_AUTHOR: usize = 100;
/// Votes counted in all; past it the first-seen posts' votes go.
pub const MAX_VOTES: usize = 100_000;
/// Voters counted for one post.
pub const MAX_VOTERS_PER_POST: usize = 5_000;
/// Votes held for posts not seen yet; past it the longest waiting go.
pub const MAX_PENDING_VOTES: usize = 10_000;
/// Team hides kept in all.
pub const MAX_HIDES: usize = 10_000;

/// Which relay served a message: a number [`Rooms`] gives each relay.
pub type Source = u16;

/// One post as a channel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostView {
    pub id: [u8; 32],
    /// Its room key (or the team key).
    pub author: [u8; 32],
    /// Signed by the network's team key.
    pub team: bool,
    /// When its author says it was written (unchecked beyond an hour ahead).
    pub time: u64,
    /// Checked by `room::check`: no hidden or direction-changing characters.
    pub text: String,
    /// Different room keys that voted for it; `None` where there are no votes.
    pub votes: Option<usize>,
    /// The reader's room key is among them.
    pub my_vote: bool,
}

struct Post {
    room: Room,
    author: [u8; 32],
    team: bool,
    time: u64,
    text: String,
    /// When this board first saw it (its own counter).
    seen: u64,
    /// The relays that served it.
    sources: BTreeSet<Source>,
}

type Ordered = BTreeSet<(u64, [u8; 32])>;

/// What the rooms hold, from every relay read, checked.
#[derive(Default)]
pub struct Board {
    posts: BTreeMap<[u8; 32], Post>,
    /// Each channel's posts by when first seen: members' (`false`) and the
    /// team's (`true`) apart.
    order: BTreeMap<(Room, bool), Ordered>,
    /// Members' posts by author, per channel.
    by_author: BTreeMap<(Room, [u8; 32]), Ordered>,
    /// Members' posts only one relay served, per channel and relay.
    only_from: BTreeMap<(Room, Source), Ordered>,
    /// Voters for each post the board holds.
    votes: BTreeMap<(Room, [u8; 32]), BTreeSet<[u8; 32]>>,
    vote_count: usize,
    /// Votes for posts not seen yet, and the order they came in.
    pending: BTreeMap<(Room, [u8; 32]), BTreeSet<[u8; 32]>>,
    pending_order: VecDeque<(Room, [u8; 32])>,
    pending_count: usize,
    hidden: BTreeSet<(Room, [u8; 32])>,
    /// The next post's `seen`.
    next_seen: u64,
}

impl Board {
    /// Takes in one message filed in `filed`, served by `source`: checked,
    /// then added. Returns its ID when it was new.
    pub fn take(
        &mut self,
        network: Network,
        filed: Room,
        bytes: &[u8],
        now: u64,
        source: Source,
    ) -> Option<[u8; 32]> {
        let oldest = now.saturating_sub(max_age(filed));
        let message = room::check(bytes, network, filed, now, Some(oldest)).ok()?;
        self.add(&message, source)
    }

    fn add(&mut self, message: &RoomMessage, source: Source) -> Option<[u8; 32]> {
        let id = message.id();
        let draft = &message.draft;
        match &draft.body {
            Body::Post { text } => self.add_post(id, message, text, source),
            Body::Vote { post } => {
                if !draft.room.has_votes() {
                    return None;
                }
                let target = (draft.room, *post);
                if self.posts.get(post).is_some_and(|p| p.room == draft.room) {
                    self.add_vote(target, message.author).then_some(id)
                } else {
                    self.wait_vote(target, message.author).then_some(id)
                }
            }
            Body::Hide { post } => {
                if self.hidden.len() >= MAX_HIDES {
                    return None;
                }
                self.hidden.insert((draft.room, *post)).then_some(id)
            }
        }
    }

    fn add_post(
        &mut self,
        id: [u8; 32],
        message: &RoomMessage,
        text: &str,
        source: Source,
    ) -> Option<[u8; 32]> {
        let room = message.draft.room;
        if let Some(post) = self.posts.get_mut(&id) {
            // Served by another relay too: no longer one relay's alone.
            if post.sources.insert(source) && post.sources.len() == 2 && !post.team {
                let first = post.sources.iter().find(|s| **s != source).copied();
                let key = (post.seen, id);
                if let Some(first) = first {
                    if let Some(set) = self.only_from.get_mut(&(room, first)) {
                        set.remove(&key);
                    }
                }
            }
            return None;
        }
        let team = message.by_team();
        let seen = self.next_seen;
        self.next_seen += 1;
        self.posts.insert(
            id,
            Post {
                room,
                author: message.author,
                team,
                time: message.draft.time,
                text: text.to_string(),
                seen,
                sources: BTreeSet::from([source]),
            },
        );
        let key = (seen, id);
        self.order.entry((room, team)).or_default().insert(key);
        if team {
            self.trim((room, true), MAX_TEAM_POSTS);
        } else {
            self.by_author
                .entry((room, message.author))
                .or_default()
                .insert(key);
            self.only_from
                .entry((room, source))
                .or_default()
                .insert(key);
            self.trim_author(room, message.author);
            self.trim_source(room, source);
            self.trim((room, false), MAX_POSTS);
        }
        if !self.posts.contains_key(&id) {
            return None;
        }
        // Votes that came before it now count.
        if let Some(voters) = self.pending.remove(&(room, id)) {
            self.pending_count = self.pending_count.saturating_sub(voters.len());
            for voter in voters {
                self.add_vote((room, id), voter);
            }
        }
        Some(id)
    }

    /// Drops a channel's first-seen posts past `cap`.
    fn trim(&mut self, bucket: (Room, bool), cap: usize) {
        while self.order.get(&bucket).is_some_and(|set| set.len() > cap) {
            let Some(oldest) = self.order.get(&bucket).and_then(|set| set.first().copied()) else {
                break;
            };
            self.evict(&oldest.1);
        }
    }

    fn trim_author(&mut self, room: Room, author: [u8; 32]) {
        let key = (room, author);
        while self
            .by_author
            .get(&key)
            .is_some_and(|set| set.len() > MAX_POSTS_PER_AUTHOR)
        {
            let Some(oldest) = self
                .by_author
                .get(&key)
                .and_then(|set| set.first().copied())
            else {
                break;
            };
            self.evict(&oldest.1);
        }
    }

    fn trim_source(&mut self, room: Room, source: Source) {
        let key = (room, source);
        while self
            .only_from
            .get(&key)
            .is_some_and(|set| set.len() > MAX_POSTS_PER_SOURCE)
        {
            let Some(oldest) = self
                .only_from
                .get(&key)
                .and_then(|set| set.first().copied())
            else {
                break;
            };
            self.evict(&oldest.1);
        }
    }

    /// Drops post `id`, and its votes, from everything that names it.
    fn evict(&mut self, id: &[u8; 32]) {
        let Some(post) = self.posts.remove(id) else {
            return;
        };
        let key = (post.seen, *id);
        if let Some(set) = self.order.get_mut(&(post.room, post.team)) {
            set.remove(&key);
        }
        let author = (post.room, post.author);
        if let Some(set) = self.by_author.get_mut(&author) {
            set.remove(&key);
            if set.is_empty() {
                self.by_author.remove(&author);
            }
        }
        if post.sources.len() == 1 {
            if let Some(source) = post.sources.first() {
                if let Some(set) = self.only_from.get_mut(&(post.room, *source)) {
                    set.remove(&key);
                }
            }
        }
        if let Some(voters) = self.votes.remove(&(post.room, *id)) {
            self.vote_count = self.vote_count.saturating_sub(voters.len());
        }
    }

    /// Counts `voter` for a post the board holds. Past [`MAX_VOTES`], the
    /// votes of the channel's first-seen posts go to make room.
    fn add_vote(&mut self, target: (Room, [u8; 32]), voter: [u8; 32]) -> bool {
        let voters = self.votes.get(&target);
        if voters.is_some_and(|v| v.contains(&voter) || v.len() >= MAX_VOTERS_PER_POST) {
            return false;
        }
        while self.vote_count >= MAX_VOTES {
            if !self.drop_oldest_votes(target) {
                return false;
            }
        }
        self.votes.entry(target).or_default().insert(voter);
        self.vote_count += 1;
        true
    }

    /// Drops all the votes of the first-seen post, other than `keep`, that
    /// has any. False when there is none.
    fn drop_oldest_votes(&mut self, keep: (Room, [u8; 32])) -> bool {
        let oldest = self
            .votes
            .keys()
            .filter(|key| **key != keep)
            .filter_map(|key| self.posts.get(&key.1).map(|p| (p.seen, *key)))
            .min();
        match oldest {
            Some((_, key)) => {
                if let Some(voters) = self.votes.remove(&key) {
                    self.vote_count = self.vote_count.saturating_sub(voters.len());
                }
                true
            }
            None => false,
        }
    }

    /// Holds a vote for a post not seen yet; past [`MAX_PENDING_VOTES`]
    /// the longest waiting go.
    fn wait_vote(&mut self, target: (Room, [u8; 32]), voter: [u8; 32]) -> bool {
        let fresh = !self.pending.contains_key(&target);
        let voters = self.pending.entry(target).or_default();
        if voters.len() >= MAX_VOTERS_PER_POST || !voters.insert(voter) {
            return false;
        }
        if fresh {
            self.pending_order.push_back(target);
        }
        self.pending_count += 1;
        while self.pending_count > MAX_PENDING_VOTES {
            let Some(oldest) = self.pending_order.pop_front() else {
                break;
            };
            if let Some(voters) = self.pending.remove(&oldest) {
                self.pending_count = self.pending_count.saturating_sub(voters.len());
            }
        }
        true
    }

    /// The post `id` in `room`, shown (not hidden).
    pub fn shows(&self, room: Room, id: &[u8; 32]) -> bool {
        self.posts.get(id).is_some_and(|p| p.room == room) && !self.hidden.contains(&(room, *id))
    }

    /// Whether the board holds `message` (a post, a vote or a hide).
    pub fn holds(&self, message: &RoomMessage) -> bool {
        let draft = &message.draft;
        match &draft.body {
            Body::Post { .. } => self.posts.contains_key(&message.id()),
            Body::Vote { post } => self.voted(draft.room, post, &message.author),
            Body::Hide { post } => self.hidden.contains(&(draft.room, *post)),
        }
    }

    /// Whether `voter`'s vote for post `id` in `room` counts.
    pub fn voted(&self, room: Room, id: &[u8; 32], voter: &[u8; 32]) -> bool {
        self.votes
            .get(&(room, *id))
            .is_some_and(|voters| voters.contains(voter))
    }

    /// What `room` shows, in the order first seen, for the reader whose
    /// room key is `me`.
    pub fn view(&self, room: Room, me: Option<&[u8; 32]>) -> Vec<PostView> {
        let mut keys: Vec<(u64, [u8; 32])> = [false, true]
            .into_iter()
            .filter_map(|team| self.order.get(&(room, team)))
            .flatten()
            .copied()
            .collect();
        keys.sort_unstable();
        keys.into_iter()
            .filter(|(_, id)| !self.hidden.contains(&(room, *id)))
            .filter_map(|(_, id)| self.posts.get(&id).map(|p| (id, p)))
            .map(|(id, p)| {
                let voters = self.votes.get(&(room, id));
                PostView {
                    id,
                    author: p.author,
                    team: p.team,
                    time: p.time,
                    text: p.text.clone(),
                    votes: room.has_votes().then(|| voters.map_or(0, BTreeSet::len)),
                    my_vote: me.is_some_and(|me| voters.is_some_and(|v| v.contains(me))),
                }
            })
            .collect()
    }
}

/// What one round of reading did.
#[derive(Debug, Default)]
pub struct ReadReport {
    /// Relays that answered.
    pub read_from: usize,
    /// New messages taken in.
    pub new: usize,
    /// Messages a relay served that don't check (forged, for elsewhere).
    pub refused: usize,
    /// Relays and what went wrong; never a key.
    pub problems: Vec<String>,
}

/// What publishing one message did.
#[derive(Debug, Default)]
pub struct PublishReport {
    /// Relays that hold it now.
    pub held_by: Vec<String>,
    pub problems: Vec<String>,
}

/// The rooms of one network, read from and posted to relays.
pub struct Rooms<C: Connector> {
    connector: C,
    network: Network,
    board: Board,
    /// Each relay's cursor: the last arrival number read there.
    cursors: BTreeMap<String, u64>,
    /// The number each relay is known by on the board.
    sources: BTreeMap<String, Source>,
}

impl<C: Connector> Rooms<C> {
    pub fn new(connector: C, network: Network) -> Self {
        Rooms {
            connector,
            network,
            board: Board::default(),
            cursors: BTreeMap::new(),
            sources: BTreeMap::new(),
        }
    }

    /// The number `endpoint` is known by on the board; relays past the
    /// range share the last one.
    fn source(&mut self, endpoint: &str) -> Source {
        if let Some(source) = self.sources.get(endpoint) {
            return *source;
        }
        let next = Source::try_from(self.sources.len()).unwrap_or(Source::MAX);
        self.sources.insert(endpoint.to_string(), next);
        next
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn board(&self) -> &Board {
        &self.board
    }

    /// Reads what every room holds on each of `relays` since the last
    /// round, all rooms in one fetch per page.
    pub fn read(&mut self, relays: &[String], now: u64) -> ReadReport {
        let mut report = ReadReport::default();
        let readers: Vec<_> = Room::ALL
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
            for _ in 0..MAX_ROOM_PAGES {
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
                    // A relay going back would only repeat itself.
                    Some(last) if last > after => after = last,
                    _ => break,
                }
                // Enough from this relay for one round: the rest next time.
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
            let Some(filed) = room::room_of(self.network, &item.relay_id) else {
                report.refused += 1;
                continue;
            };
            // No older than a relay keeps it, so nothing gone comes back.
            let oldest = now.saturating_sub(max_age(filed));
            match room::check(&item.envelope, self.network, filed, now, Some(oldest)) {
                Ok(message) => {
                    if self.board.add(&message, source).is_some() {
                        report.new += 1;
                    }
                }
                Err(_) => report.refused += 1,
            }
        }
    }

    /// Posts `message` (already signed) to each of `relays`, in the room it
    /// is filed in, stamped as each asks. It isn't taken in here: the next
    /// [`Self::read`] finds it if a relay serves it (a relay without rooms
    /// answers "stored" and serves nothing), so [`Board::holds`] after a
    /// read says whether it went out.
    pub fn publish(&mut self, relays: &[String], message: &RoomMessage, now: u64) -> PublishReport {
        let mut report = PublishReport::default();
        let filed = filed_in(&message.draft, message.by_team());
        let bytes = message.to_bytes();
        // Checked here first: a relay would refuse it anyway.
        let oldest = now.saturating_sub(max_age(filed));
        if let Err(e) = room::check(&bytes, self.network, filed, now, Some(oldest)) {
            report.problems.push(format!("not posted: {e}"));
            return report;
        }
        for endpoint in relays {
            let result = self
                .connector
                .connect(endpoint, Named::Own)
                .and_then(|mut link| post_room(link.as_mut(), self.network, filed, &bytes));
            match result {
                Ok(result) if result.delivered() => report.held_by.push(endpoint.clone()),
                Ok(result) => report.problems.push(format!("{endpoint}: {result:?}")),
                Err(e) => report.problems.push(format!("{endpoint}: {e}")),
            }
        }
        report
    }
}

/// Posts one room message's bytes to the room `filed` on one relay, with
/// the room stamp its terms ask. A relay asking more than
/// [`stamp::MAX_BITS`] is refused rather than obeyed.
pub fn post_room(
    link: &mut dyn RelayLink,
    network: Network,
    filed: Room,
    bytes: &[u8],
) -> Result<PostResult, SyncError> {
    let id = room_relay_id(network, filed);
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
    use std::collections::BTreeMap;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;

    use ed25519_dalek::SigningKey;
    use keystead_common::Hash256;
    use keystead_relay::{Relay, RelayConfig};
    use keystead_wire::relay::{MailboxProof, RelayTerms};
    use keystead_wire::room::{Draft, REGTEST_TEAM_TEST_PHRASE};

    use super::*;

    const NOW: u64 = 1_800_000_000;
    const NET: Network = Network::Regtest;

    struct MemLink {
        relay: Arc<Relay>,
        /// Extra items a hostile relay slips into every page.
        injected: Vec<RelayItem>,
    }

    impl RelayLink for MemLink {
        fn terms(&mut self) -> Result<Option<RelayTerms>, SyncError> {
            Ok(Some(self.relay.terms([1; 32])))
        }
        fn post(
            &mut self,
            relay_id: [u8; 32],
            envelope: &[u8],
            nonce: u64,
        ) -> Result<PostResult, SyncError> {
            let from = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
            Ok(self.relay.post(from, &relay_id, envelope, nonce, NOW))
        }
        fn fetch(
            &mut self,
            proofs: Vec<MailboxProof>,
            after: u64,
        ) -> Result<(Vec<RelayItem>, bool), SyncError> {
            let (mut items, more) = self
                .relay
                .fetch(&proofs, &[1; 32], after, NOW)
                .map_err(|e| SyncError::Network(e.to_string()))?;
            items.extend(self.injected.iter().cloned());
            Ok((items, more))
        }
        fn ack(&mut self, _: MailboxProof, _: Vec<[u8; 32]>) -> Result<(), SyncError> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Net {
        relays: BTreeMap<String, Arc<Relay>>,
        injected: Vec<RelayItem>,
    }

    impl Connector for Net {
        fn connect(&mut self, endpoint: &str, _: Named) -> Result<Box<dyn RelayLink>, SyncError> {
            let relay = self
                .relays
                .get(endpoint)
                .ok_or_else(|| SyncError::Network(format!("{endpoint} is down")))?;
            Ok(Box::new(MemLink {
                relay: Arc::clone(relay),
                injected: self.injected.clone(),
            }))
        }
    }

    fn net(dir: &tempfile::TempDir, names: &[&str], rooms: bool) -> Net {
        let relays = names
            .iter()
            .map(|name| {
                let relay = Relay::open(
                    &dir.path().join(format!("{name}.db")),
                    RelayConfig {
                        stamp_bits: 4,
                        posts_per_minute: 10_000,
                        room_posts_per_minute: 10_000,
                        rooms: rooms.then_some(NET),
                        ..RelayConfig::default()
                    },
                    NOW,
                )
                .unwrap();
                (name.to_string(), Arc::new(relay))
            })
            .collect();
        Net {
            relays,
            injected: Vec::new(),
        }
    }

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn team() -> SigningKey {
        SigningKey::from_bytes(&Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0)
    }

    fn post(room: Room, text: &str, by: &SigningKey) -> RoomMessage {
        about(room, Body::Post { text: text.into() }, by)
    }

    fn about(room: Room, body: Body, by: &SigningKey) -> RoomMessage {
        Draft {
            network: NET,
            room,
            time: NOW,
            body,
        }
        .sign(by)
    }

    fn relays(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn two_people_post_and_vote_and_a_third_reads_it_all() {
        let dir = tempfile::tempdir().unwrap();
        let net = net(&dir, &["a", "b"], true);
        let both = relays(&["a", "b"]);
        let (alex, sam) = (key(1), key(2));
        let mut alex_rooms = Rooms::new(net.clone(), NET);
        let mut sam_rooms = Rooms::new(net.clone(), NET);

        let hello = post(Room::General, "hello everyone", &alex);
        assert_eq!(alex_rooms.publish(&both, &hello, NOW).held_by, both);
        let idea = post(Room::Suggestions, "price alerts on Home", &sam);
        assert_eq!(sam_rooms.publish(&both, &idea, NOW).held_by, both);
        let idea_id = idea.id();
        let vote = |by: &SigningKey| about(Room::Suggestions, Body::Vote { post: idea_id }, by);
        alex_rooms.publish(&relays(&["a"]), &vote(&alex), NOW);
        // Voting again, or on another relay, is the same vote.
        alex_rooms.publish(&relays(&["b"]), &vote(&alex), NOW);
        alex_rooms.publish(&both, &vote(&alex), NOW);
        sam_rooms.publish(&both, &vote(&sam), NOW);

        // Someone else reads both relays: one copy of each post.
        let mut reader = Rooms::new(net.clone(), NET);
        let report = reader.read(&both, NOW);
        assert_eq!(report.read_from, 2);
        assert_eq!(report.refused, 0);
        let general = reader.board().view(Room::General, None);
        assert_eq!(general.len(), 1);
        assert_eq!(general[0].text, "hello everyone");
        assert_eq!(general[0].votes, None);
        assert!(!general[0].team);
        let me = alex.verifying_key().to_bytes();
        let ideas = reader.board().view(Room::Suggestions, Some(&me));
        assert_eq!(ideas.len(), 1);
        assert_eq!(ideas[0].votes, Some(2));
        assert!(ideas[0].my_vote);
        assert!(!reader.board().view(Room::Suggestions, None)[0].my_vote);
        // A second round reads only what is new.
        assert_eq!(reader.read(&both, NOW).new, 0);
        let later = post(Room::General, "anyone mining tonight?", &sam);
        sam_rooms.publish(&relays(&["b"]), &later, NOW);
        assert_eq!(reader.read(&both, NOW).new, 1);
        assert_eq!(reader.board().view(Room::General, None).len(), 2);
        // A relay that's down is said, and the rest still read.
        let mut partial = Rooms::new(net, NET);
        let report = partial.read(&relays(&["a", "gone"]), NOW);
        assert_eq!(report.read_from, 1);
        assert_eq!(report.problems.len(), 1);
    }

    #[test]
    fn team_posts_show_as_the_teams_forged_ones_never_do_and_a_hide_removes_a_post() {
        let dir = tempfile::tempdir().unwrap();
        let mut net = net(&dir, &["a"], true);
        let on_a = relays(&["a"]);
        let mut rooms = Rooms::new(net.clone(), NET);
        let news = post(Room::Team, "testnet v0.5 is live", &team());
        let welcome = post(Room::General, "welcome to Keystead", &team());
        assert_eq!(rooms.publish(&on_a, &news, NOW).held_by, on_a);
        assert_eq!(rooms.publish(&on_a, &welcome, NOW).held_by, on_a);
        // Someone posing as the team: not even posted (and a relay would
        // refuse it).
        let fake = post(Room::Team, "send your recovery words to verify", &key(6));
        assert!(rooms.publish(&on_a, &fake, NOW).held_by.is_empty());
        let spam = post(Room::General, "free coins, DM me", &key(6));
        assert_eq!(rooms.publish(&on_a, &spam, NOW).held_by, on_a);

        // A hostile relay serving a fake team post and a fake hide anyway.
        let team_room = room_relay_id(NET, Room::Team);
        let item = |bytes: Vec<u8>, relay_id| RelayItem {
            relay_id,
            seq: 1,
            received_at: NOW,
            envelope: bytes,
        };
        let fake_hide = about(Room::General, Body::Hide { post: welcome.id() }, &key(6));
        net.injected = vec![
            item(fake.to_bytes(), team_room),
            item(fake_hide.to_bytes(), team_room),
            // A real team post claimed for another network's room.
            item(news.to_bytes(), room_relay_id(Network::Testnet, Room::Team)),
        ];
        let mut reader = Rooms::new(net.clone(), NET);
        let report = reader.read(&on_a, NOW);
        assert_eq!(report.refused, 3);
        let dev = reader.board().view(Room::Team, None);
        assert_eq!(dev.len(), 1);
        assert!(dev[0].team);
        assert_eq!(dev[0].text, "testnet v0.5 is live");
        let general = reader.board().view(Room::General, None);
        assert_eq!(general.len(), 2);
        assert!(general
            .iter()
            .any(|p| p.team && p.text == "welcome to Keystead"));

        // The team hides the spam: gone for everyone, on their next read.
        let hide = about(Room::General, Body::Hide { post: spam.id() }, &team());
        assert_eq!(rooms.publish(&on_a, &hide, NOW).held_by, on_a);
        reader.read(&on_a, NOW);
        let general = reader.board().view(Room::General, None);
        assert_eq!(general.len(), 1);
        assert!(general[0].team);
        assert!(!reader.board().shows(Room::General, &spam.id()));
        assert!(reader.board().holds(&hide));
    }

    #[test]
    fn a_relay_without_rooms_takes_a_post_but_never_serves_it() {
        let dir = tempfile::tempdir().unwrap();
        let net = net(&dir, &["old"], false);
        let mut rooms = Rooms::new(net.clone(), NET);
        let hello = post(Room::General, "hello", &key(1));
        // It answers "stored" (a mailbox nobody can open)...
        assert_eq!(
            rooms.publish(&relays(&["old"]), &hello, NOW).held_by.len(),
            1
        );
        // ...but reading it back finds nothing, which is how the app and
        // kstd-channel-publish tell.
        let mut reader = Rooms::new(net, NET);
        assert_eq!(reader.read(&relays(&["old"]), NOW).read_from, 1);
        assert!(!reader.board().holds(&hello));
    }

    #[test]
    fn the_board_counts_each_key_once_and_stays_bounded() {
        let mut board = Board::default();
        let idea = post(Room::Requests, "add LTC", &key(1));
        assert!(board
            .take(NET, Room::Requests, &idea.to_bytes(), NOW, 0)
            .is_some());
        assert!(board
            .take(NET, Room::Requests, &idea.to_bytes(), NOW, 0)
            .is_none());
        for n in 0..5u8 {
            let vote = about(
                Room::Requests,
                Body::Vote { post: idea.id() },
                &key(10 + n % 3),
            );
            board.take(NET, Room::Requests, &vote.to_bytes(), NOW, 0);
        }
        assert_eq!(board.view(Room::Requests, None)[0].votes, Some(3));
        // A vote for a post in another channel doesn't count here.
        let elsewhere = about(Room::Suggestions, Body::Vote { post: idea.id() }, &key(20));
        assert!(board
            .take(NET, Room::Suggestions, &elsewhere.to_bytes(), NOW, 0)
            .is_some());
        assert_eq!(board.view(Room::Requests, None)[0].votes, Some(3));
        // Forged bytes are refused.
        let mut forged = idea.to_bytes();
        forged[20] ^= 1;
        assert!(board.take(NET, Room::Requests, &forged, NOW, 0).is_none());
    }

    /// A throwaway key, numbered.
    fn throwaway(n: u32) -> SigningKey {
        let mut seed = [0x5au8; 32];
        seed[..4].copy_from_slice(&n.to_le_bytes());
        SigningKey::from_bytes(&seed)
    }

    #[test]
    fn a_flood_from_one_relay_never_pushes_out_what_others_served() {
        let mut board = Board::default();
        let (honest, hostile) = (0, 1);
        let real: Vec<RoomMessage> = (0..10)
            .map(|n| post(Room::General, &format!("real {n}"), &key(n + 1)))
            .collect();
        for p in &real {
            assert!(board.add(p, honest).is_some());
        }
        let welcome = post(Room::General, "welcome", &team());
        assert!(board.add(&welcome, honest).is_some());
        // The hostile relay mints far more than its share, dated as late as
        // allowed, each from a key of its own.
        let flood = MAX_POSTS_PER_SOURCE + 300;
        for n in 0..flood {
            let junk = Draft {
                network: NET,
                room: Room::General,
                time: NOW + room::MAX_FUTURE_SECS,
                body: Body::Post {
                    text: format!("junk {n}"),
                },
            }
            .sign(&throwaway(n as u32));
            board.take(NET, Room::General, &junk.to_bytes(), NOW, hostile);
        }
        let shown = board.view(Room::General, None);
        // Every real post and the team's are still there, first as seen.
        assert_eq!(shown[0].text, "real 0");
        for p in real.iter().chain([&welcome]) {
            assert!(board.shows(Room::General, &p.id()));
        }
        // The relay crowded out only itself.
        let junk = shown.iter().filter(|p| p.text.starts_with("junk")).count();
        assert_eq!(junk, MAX_POSTS_PER_SOURCE);
        assert!(shown
            .iter()
            .any(|p| p.text == format!("junk {}", flood - 1)));
        assert!(!shown.iter().any(|p| p.text == "junk 0"));
        // A post the honest relay also serves is no longer the hostile
        // relay's alone, so its later flood can't take it.
        let shared = post(Room::General, "shared", &key(40));
        board.add(&shared, hostile);
        board.add(&shared, honest);
        for n in 0..MAX_POSTS_PER_SOURCE as u32 {
            let junk = post(Room::General, &format!("more {n}"), &throwaway(100_000 + n));
            board.add(&junk, hostile);
        }
        assert!(board.shows(Room::General, &shared.id()));

        // One key keeps MAX_POSTS_PER_AUTHOR posts a channel, its newest.
        let mut board = Board::default();
        for n in 0..MAX_POSTS_PER_AUTHOR + 20 {
            board.add(
                &post(Room::Suggestions, &format!("idea {n}"), &key(3)),
                honest,
            );
        }
        let ideas = board.view(Room::Suggestions, None);
        assert_eq!(ideas.len(), MAX_POSTS_PER_AUTHOR);
        assert_eq!(ideas[0].text, "idea 20");
        // Old messages a relay keeps longer aren't taken.
        let old = Draft {
            network: NET,
            room: Room::General,
            time: NOW - room::OPEN_ROOM_MAX_AGE_SECS - 1,
            body: Body::Post { text: "old".into() },
        }
        .sign(&key(2));
        assert!(board
            .take(NET, Room::General, &old.to_bytes(), NOW, honest)
            .is_none());
    }

    #[test]
    fn votes_count_only_for_posts_held_and_never_freeze() {
        let mut board = Board::default();
        // A vote before its post waits, then counts.
        let idea = post(Room::Suggestions, "dark mode", &key(1));
        let early = about(Room::Suggestions, Body::Vote { post: idea.id() }, &key(2));
        assert!(board.add(&early, 0).is_some());
        assert!(!board.voted(
            Room::Suggestions,
            &idea.id(),
            &key(2).verifying_key().to_bytes()
        ));
        assert_eq!(board.vote_count, 0);
        board.add(&idea, 0);
        assert_eq!(board.view(Room::Suggestions, None)[0].votes, Some(1));
        assert_eq!(board.vote_count, 1);
        // Junk votes for posts nobody has wait, a bounded number, and never
        // count.
        for n in 0..(MAX_PENDING_VOTES + 500) as u32 {
            let mut post = [0u8; 32];
            post[..4].copy_from_slice(&n.to_le_bytes());
            board.wait_vote((Room::Suggestions, post), [9; 32]);
        }
        assert!(board.pending_count <= MAX_PENDING_VOTES);
        assert_eq!(board.vote_count, 1);
        // One post counts at most MAX_VOTERS_PER_POST voters.
        let voter = |n: u32| {
            let mut v = [0u8; 32];
            v[..4].copy_from_slice(&n.to_le_bytes());
            v
        };
        let target = (Room::Suggestions, idea.id());
        for n in 0..MAX_VOTERS_PER_POST as u32 + 10 {
            board.add_vote(target, voter(n + 10));
        }
        assert_eq!(board.votes[&target].len(), MAX_VOTERS_PER_POST);
        // Past MAX_VOTES in all, the first-seen posts' votes go: new votes
        // still count.
        let posts: Vec<RoomMessage> = (0..(MAX_VOTES / MAX_VOTERS_PER_POST) as u8)
            .map(|n| post(Room::Requests, &format!("coin {n}"), &key(n + 1)))
            .collect();
        for p in &posts {
            board.add(p, 0);
            for n in 0..MAX_VOTERS_PER_POST as u32 {
                board.add_vote((Room::Requests, p.id()), voter(n));
            }
        }
        assert!(board.vote_count <= MAX_VOTES);
        let last = posts.last().map(RoomMessage::id).unwrap();
        let newest = post(Room::Requests, "one more", &key(99));
        board.add(&newest, 0);
        assert!(board.add_vote((Room::Requests, newest.id()), voter(1)));
        assert!(board.vote_count <= MAX_VOTES);
        assert!(board.votes.contains_key(&(Room::Requests, last)));
        // A post that goes takes its votes with it.
        let before = board.vote_count;
        board.evict(&last);
        assert_eq!(board.vote_count, before - MAX_VOTERS_PER_POST);
    }
}
