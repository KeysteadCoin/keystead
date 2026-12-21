//! The official Keystead channels in Chat (WIRING.md, "Chat: official
//! channels"): Keystead Developers (team posts only), and the open rooms
//! General chat, Suggestions, and New coin and token requests.
//!
//! Everything shown was checked in Rust (`keystead_wire::room::check`):
//! a post is labelled "Keystead team" only when the network's team key
//! signed it, and a relay can't forge, relabel or move anything. Posts and
//! votes are signed here with the wallet's room key (`ChatKeys::room`),
//! which never leaves Rust; only text, labels, counts and post IDs cross to
//! the interface. The room key is not linked by keys to the chat identity,
//! the mailboxes or the coins; that is all. A relay sees the same network
//! address for this wallet's rooms and mailboxes, and every post and vote of
//! one wallet carries the same room key.
//!
//! Open rooms are open only where a team key ships (`team_keys`): without
//! one nothing in them could be hidden, so they stay read-only until then.
//!
//! Channels are read from the chat's own relays (or the network's default
//! relays before chat is set up), at most every [`READ_SECS`], on the
//! caller's thread (the shell runs these calls off its async workers).
//! Mainnet has no relays, so nothing is read or posted there.

use std::collections::{BTreeMap, BTreeSet};

use ed25519_dalek::SigningKey;
use keystead_chat_sync::rooms::{PostView, Rooms};
use keystead_chat_sync::tcp::TcpConnector;
use keystead_consensus::Network;
use keystead_wire::room::{self, team_keys, Body, Draft, Room, RoomMessage};
use serde::Serialize;

use crate::chat::{display_text, policy};
use crate::UserError;

/// Rooms are read again at most this often (posting and voting read at
/// once).
pub const READ_SECS: u64 = 20;

/// One channel in the list.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// "dev", "general", "ideas" or "requests".
    pub id: String,
    pub name: String,
    pub sub: String,
    /// "team" (only the team posts) or "open".
    pub kind: String,
    /// The composer works here (open rooms, on a network with relays).
    pub can_post: bool,
    /// Posts here have votes.
    pub can_vote: bool,
    /// Posts that arrived since it was last opened (this session).
    pub unread: u32,
    /// Why this channel isn't open in this version or setup, in plain
    /// words (the screen marks it "Coming soon").
    pub note: Option<String>,
    /// What's wrong right now (the relays aren't answering), in plain
    /// words: the channel works, it just can't be read at the moment.
    pub problem: Option<String>,
}

/// One post as a channel shows it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChannelMessage {
    /// Its ID, in hex: what a vote names.
    pub id: String,
    /// "Keystead team", "You", or "Member" and the first 12 hex characters
    /// of its room key.
    pub author: String,
    /// Signed by the network's team key, checked here.
    pub team: bool,
    pub mine: bool,
    /// Plain text, made safe to show.
    pub text: String,
    /// When its author says it was written (Unix seconds).
    pub time: u64,
    /// Different people who voted for it; none where there are no votes.
    pub votes: Option<u32>,
    pub my_vote: bool,
}

fn names(room: Room) -> (&'static str, &'static str) {
    match room {
        Room::Team => ("Keystead Developers", "Updates from the team"),
        Room::General => ("General chat", "Meet other Keystead users"),
        Room::Suggestions => ("Suggestions", "Ideas for Keystead, with votes"),
        Room::Requests => (
            "New coin and token requests",
            "Vote on what gets added to Trade",
        ),
    }
}

/// The channels' state for this run of the app.
pub(crate) struct Channels {
    rooms: Rooms<TcpConnector>,
    /// When the rooms were last read.
    read_at: Option<u64>,
    /// Posts already looked at, per channel. In memory: what was there at
    /// the first read of a run counts as looked at.
    seen: BTreeMap<Room, BTreeSet<[u8; 32]>>,
    /// The last read's problems, in plain words.
    problems: Vec<String>,
}

pub(crate) fn room_of(id: &str) -> Result<Room, UserError> {
    Room::from_slug(id).ok_or_else(|| "There's no such channel.".to_string())
}

/// The wallet's room key, from its seed.
pub(crate) fn room_key(secret: &[u8; 32]) -> SigningKey {
    SigningKey::from_bytes(secret)
}

/// Whether the channels can be used on `network` with `relays`, and if not
/// why, in plain words.
pub(crate) fn unavailable(network: Network, relays: &[String]) -> Option<String> {
    if network == Network::Mainnet {
        Some("The official channels open on mainnet once it has chat relays.".into())
    } else if team_keys(network).is_empty() {
        // DECISION #56: until the team key ships, nothing posted could be
        // hidden, so open rooms stay read-only (and there is nothing to
        // read either).
        Some(
            "The official channels open on this network once the team's signing key is in the app, so posts can be moderated."
                .into(),
        )
    } else if relays.is_empty() {
        Some("Choose your chat relays first: the channels are read through them.".into())
    } else {
        None
    }
}

impl Channels {
    pub(crate) fn new(network: Network, magic: [u8; 4]) -> Self {
        Channels {
            rooms: Rooms::new(TcpConnector::new(magic, policy(network)), network),
            read_at: None,
            seen: BTreeMap::new(),
            problems: Vec::new(),
        }
    }

    fn network(&self) -> Network {
        self.rooms.network()
    }

    /// Reads the rooms from `relays` when due (or now, when `force`d).
    pub(crate) fn read(&mut self, relays: &[String], now: u64, force: bool) {
        if unavailable(self.network(), relays).is_some() {
            return;
        }
        let due = self
            .read_at
            .is_none_or(|at| force || now < at || now >= at.saturating_add(READ_SECS));
        if !due {
            return;
        }
        let first = self.read_at.is_none();
        let report = self.rooms.read(relays, now);
        self.read_at = Some(now);
        self.problems = if report.read_from == 0 && !report.problems.is_empty() {
            vec!["The channels' relays aren't answering right now.".into()]
        } else {
            Vec::new()
        };
        if first {
            for room in Room::ALL {
                let ids = self
                    .rooms
                    .board()
                    .view(room, None)
                    .into_iter()
                    .map(|p| p.id);
                self.seen.entry(room).or_default().extend(ids);
            }
        }
    }

    /// The channel list, for the reader whose room key is `me`.
    pub(crate) fn list(&self, relays: &[String], me: Option<&[u8; 32]>) -> Vec<Channel> {
        let network = self.network();
        let off = unavailable(network, relays);
        Room::ALL
            .into_iter()
            .map(|room| {
                let (name, sub) = names(room);
                let seen = self.seen.get(&room);
                let unread = self
                    .rooms
                    .board()
                    .view(room, me)
                    .iter()
                    .filter(|p| me != Some(&p.author) && !seen.is_some_and(|s| s.contains(&p.id)))
                    .count();
                let note = off.clone();
                let problem = self.problems.first().cloned();
                Channel {
                    id: room.slug().into(),
                    name: name.into(),
                    sub: sub.into(),
                    kind: if room.is_team() { "team" } else { "open" }.into(),
                    can_post: !room.is_team() && off.is_none(),
                    can_vote: room.has_votes() && off.is_none(),
                    unread: u32::try_from(unread).unwrap_or(u32::MAX),
                    note,
                    problem,
                }
            })
            .collect()
    }

    /// What `room` shows, marked as looked at.
    pub(crate) fn messages(&mut self, room: Room, me: Option<&[u8; 32]>) -> Vec<ChannelMessage> {
        let shown = self.rooms.board().view(room, me);
        self.seen
            .entry(room)
            .or_default()
            .extend(shown.iter().map(|p| p.id));
        shown.into_iter().map(|p| shown_post(p, me)).collect()
    }

    /// Posts `text` in `room` as `key`: open rooms only.
    pub(crate) fn post(
        &mut self,
        room: Room,
        text: &str,
        key: &SigningKey,
        relays: &[String],
        now: u64,
    ) -> Result<(), UserError> {
        if room.is_team() {
            return Err("Only the Keystead team posts in Keystead Developers.".into());
        }
        if let Some(why) = unavailable(self.network(), relays) {
            return Err(why);
        }
        let text = room::clean_text(text).map_err(|e| match e {
            room::RoomError::Empty => "Write something first.".to_string(),
            _ => format!("Posts can be at most {} characters.", room::MAX_TEXT_CHARS),
        })?;
        let message = Draft {
            network: self.network(),
            room,
            time: now,
            body: Body::Post { text },
        }
        .sign(key);
        self.send(&message, relays, now)
    }

    /// Votes for post `post` (its ID in hex) in `room` as `key`.
    pub(crate) fn vote(
        &mut self,
        room: Room,
        post: &str,
        key: &SigningKey,
        relays: &[String],
        now: u64,
    ) -> Result<(), UserError> {
        if !room.has_votes() {
            return Err("Posts in this channel don't have votes.".into());
        }
        if let Some(why) = unavailable(self.network(), relays) {
            return Err(why);
        }
        let post = hex::decode(post)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
            .ok_or_else(|| "That post isn't here.".to_string())?;
        let board = self.rooms.board();
        if !board.shows(room, &post) {
            return Err("That post isn't here any more.".into());
        }
        let me = key.verifying_key().to_bytes();
        if board.voted(room, &post, &me) {
            return Err("You've already voted for this.".into());
        }
        let message = Draft {
            network: self.network(),
            room,
            time: now,
            body: Body::Vote { post },
        }
        .sign(key);
        self.send(&message, relays, now)
    }

    /// Posts `message` to the relays, then reads them back: done only when
    /// a relay serves it.
    fn send(
        &mut self,
        message: &RoomMessage,
        relays: &[String],
        now: u64,
    ) -> Result<(), UserError> {
        let report = self.rooms.publish(relays, message, now);
        if report.held_by.is_empty() {
            return Err(
                "Your relays didn't take it. Check your connection, then try again.".into(),
            );
        }
        self.read(relays, now, true);
        if !self.rooms.board().holds(message) {
            return Err(
                "Your relays took it but don't show it in the channel: they need a newer Keystead to hold the official channels."
                    .into(),
            );
        }
        if let Body::Post { .. } = message.draft.body {
            self.seen
                .entry(message.draft.room)
                .or_default()
                .insert(message.id());
        }
        Ok(())
    }
}

fn shown_post(p: PostView, me: Option<&[u8; 32]>) -> ChannelMessage {
    let mine = me == Some(&p.author);
    let author = if p.team {
        "Keystead team".to_string()
    } else if mine {
        "You".to_string()
    } else {
        format!("Member {}", &hex::encode(p.author)[..12])
    };
    ChannelMessage {
        id: hex::encode(p.id),
        author,
        team: p.team,
        mine,
        text: display_text(&p.text),
        time: p.time,
        votes: p.votes.map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
        my_vote: p.my_vote,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relays() -> Vec<String> {
        vec!["relay.example:29333".to_string()]
    }

    #[test]
    fn mainnet_reads_and_posts_nothing() {
        let mut mainnet = Channels::new(Network::Mainnet, Network::Mainnet.params().magic);
        // Not read at all: no relay is contacted.
        mainnet.read(&relays(), 1, true);
        assert_eq!(mainnet.read_at, None);
        let list = mainnet.list(&relays(), None);
        assert!(list.iter().all(|c| !c.can_post
            && !c.can_vote
            && c.note.as_deref().is_some_and(|n| n.contains("mainnet"))));
        let key = room_key(&[1; 32]);
        let refused = mainnet.post(Room::General, "hi", &key, &relays(), 1);
        assert!(refused.unwrap_err().contains("mainnet"));
    }

    #[test]
    fn with_its_team_key_a_network_opens_its_rooms_once_it_has_relays() {
        // Testnet has the owner's team key (DECISION #56) and regtest its
        // test key: without relays, every channel says what to do; with
        // them, the open rooms take posts and the team's channel shows first.
        for network in [Network::Testnet, Network::Regtest] {
            let channels = Channels::new(network, network.params().magic);
            let none = channels.list(&[], None);
            assert!(
                none.iter().all(
                    |c| !c.can_post && c.note.as_deref().is_some_and(|n| n.contains("relays"))
                ),
                "{network:?}"
            );
            let with = channels.list(&relays(), None);
            assert_eq!(with[0].id, "dev");
            assert!(
                with[1].can_post && with[1].note.is_none() && with[1].problem.is_none(),
                "{network:?}"
            );
        }
        assert!(room_of("dev").is_ok() && room_of("../etc").is_err());
    }

    #[test]
    fn relays_not_answering_is_a_problem_now_not_coming_soon() {
        let mut regtest = Channels::new(Network::Regtest, Network::Regtest.params().magic);
        // Nothing listens on port 1 here.
        let down = vec!["127.0.0.1:1".to_string()];
        regtest.read(&down, 1, true);
        let list = regtest.list(&down, None);
        assert!(list.iter().all(|c| c.note.is_none()
            && c.problem
                .as_deref()
                .is_some_and(|p| p.contains("aren't answering"))));
        assert!(list[1].can_post);
    }
}
