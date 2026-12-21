//! Official chat channels (`docs/design/WIRING.md`, "Chat: official
//! channels"): public rooms on the chat relays, and the team's signed posts.
//!
//! **Rooms.** A relay holds a room's messages under a fixed relay ID
//! ([`room_relay_id`]) that anyone can work out, and serves them to anyone
//! ([`room_reader`]): rooms are public. Posting needs the relay's stamp
//! ([`room_stamp_bits`]), as every relay post does. Nobody can delete from a
//! room: a relay drops a room's oldest messages once it is full, and drops
//! them when they expire.
//!
//! **Messages.** Every room message is signed with Ed25519 (`ed25519-dalek`)
//! over [`DOMAIN`] and its whole encoding but the signature, which names
//! the network, the channel it is shown in, the author's claimed time and
//! the body: a message signed for one network or channel is refused on any
//! other, and the same message posted twice is the same message ([`id`]).
//! - **Open posts and votes** (General chat, Suggestions, New coin and token
//!   requests) are signed by the poster's room key, a key of its own (not
//!   the chat identity, a mailbox key or a wallet key), so nothing in a
//!   public post links it **by key** to the poster's direct messages or
//!   coins. That is all it promises: a relay sees the same network address
//!   for a wallet's rooms and mailboxes, and one room key per wallet links
//!   all of that wallet's posts and votes to each other. Votes only in
//!   Suggestions and Requests; each room key counts once per post (the
//!   count is the client's, [`RoomMessage::id`] names the post voted for).
//! - **Team messages** (posts in any channel, and "hide post X") are signed
//!   by a team key that ships in the app ([`team_keys`]) and are filed in
//!   the team room, which a relay fills only with messages its network's
//!   team key signed: nobody else can push them out.
//!
//! Everything here comes from strangers. [`check`] is the one gate, the
//! same on the relay (before storing) and in the wallet (before showing):
//! size first, then the format, then the rules, then the signature. Text is
//! refused if it holds control characters (other than a line break), any
//! Unicode format character (bidi overrides, zero-width characters and the
//! rest of category Cf), characters that draw nothing, check-mark lookalikes
//! (the app marks team posts with one), more than [`MAX_COMBINING_RUN`]
//! combining marks in a row or more than [`MAX_LINE_BREAKS`] line breaks;
//! [`clean_text`] makes text that passes, for the poster.
//!
//! [`id`]: RoomMessage::id

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use keystead_common::codec::write_bytes;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
pub use keystead_consensus::Network;

use crate::relay::MailboxProof;
use crate::stamp;

/// The format's version: the first byte of every room message.
pub const VERSION: u8 = 1;
/// What every room message's signature starts with.
pub const DOMAIN: &[u8] = b"KSTD/channel-post/v1";
/// What a message's ID hashes, before its encoding.
const ID_DOMAIN: &[u8] = b"KSTD/channel-post-id/v1";
/// What a room's relay ID hashes.
const ROOM_ID_DOMAIN: &[u8] = b"KSTD/chat-room/v1";
/// Characters in a post at most.
pub const MAX_TEXT_CHARS: usize = 500;
/// Bytes of UTF-8 in a post at most (500 characters of most scripts).
pub const MAX_TEXT_BYTES: usize = 2_000;
/// Line breaks in a post at most.
pub const MAX_LINE_BREAKS: usize = 20;
/// Combining marks in a row at most: enough for real scripts, too few to
/// draw "Zalgo" text over the rest of the screen.
pub const MAX_COMBINING_RUN: usize = 4;
/// The largest room message: the header (version, network, channel, kind,
/// time), the longest text with its length, the author and the signature.
pub const MAX_ROOM_MESSAGE: usize = 4 + 8 + 4 + MAX_TEXT_BYTES + 32 + 64;
/// Stamp bits a room post needs above the relay's terms: room posts are
/// read by everyone, so junk costs more there. 4 (raised from 2 for the
/// public testnet, ADR 0101 #2): at the default 18 bits a
/// room post takes about 4 million hashes, roughly a second on a slow
/// laptop, four times the earlier work; never above `stamp::MAX_BITS`.
pub const ROOM_EXTRA_BITS: u32 = 4;
/// How far ahead of the reader's clock a message may be dated.
pub const MAX_FUTURE_SECS: u64 = 60 * 60;
/// How long a relay keeps the team room's messages: nobody but the team
/// can post there, so they don't crowd anyone out.
pub const TEAM_ROOM_RETENTION_SECS: u64 = 365 * 24 * 60 * 60;
/// How old an open room's message may be when a wallet reads it: what a
/// relay keeps by default (`RelayConfig::retention_secs`). A relay set to
/// keep longer still serves older ones; wallets don't show them.
pub const OPEN_ROOM_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// How old a message filed in `room` may be when read: older ones are
/// refused, so one can't be brought back once it has gone.
pub fn max_age(room: Room) -> u64 {
    if room.is_team() {
        TEAM_ROOM_RETENTION_SECS
    } else {
        OPEN_ROOM_MAX_AGE_SECS
    }
}

/// The regtest team key's secret is `SHA256` of this phrase. **Public and
/// worthless**: regtest only, so that a developer can post as the team on a
/// local chain (`kstd-keytool team-key regtest`). No other network trusts
/// it, and each message names its network, so nothing it signs shows
/// anywhere else.
pub const REGTEST_TEAM_TEST_PHRASE: &str =
    "keystead regtest team channel key - public test key, worthless, regtest only";

/// The public key of the regtest test key above.
pub const REGTEST_TEAM_KEY: [u8; 32] = [
    0x71, 0x9b, 0x78, 0xe9, 0x4e, 0xf1, 0xaa, 0x06, 0x28, 0xd8, 0x9d, 0x18, 0xad, 0xc6, 0xd9, 0x88,
    0xe8, 0x44, 0xa1, 0x68, 0x20, 0xe2, 0xa3, 0x34, 0x29, 0xc3, 0xc0, 0x31, 0x65, 0x49, 0x38, 0xcc,
];

/// Testnet's team key (DECISION #56): the public half of the key the owner
/// holds offline.
pub const TESTNET_TEAM_KEY: [u8; 32] = [
    0x8e, 0x06, 0x48, 0xd9, 0x7b, 0x7b, 0x8b, 0xb4, 0x4e, 0x79, 0x02, 0x64, 0x67, 0x54, 0x32, 0x95,
    0xbb, 0x3a, 0x0b, 0x8a, 0x50, 0x4d, 0x52, 0x37, 0xef, 0xf3, 0x1e, 0xd3, 0x2c, 0xe3, 0x6c, 0xce,
];

/// The team keys each network trusts: what a team message must be signed
/// by. A list, so a key can be replaced with a release that ships both.
pub fn team_keys(network: Network) -> &'static [[u8; 32]] {
    match network {
        Network::Regtest => &[REGTEST_TEAM_KEY],
        // DECISION #56 (decided, ADR 0101): made offline by the owner with
        // `kstd-keytool team-key new` (2026-11-06); its public half.
        Network::Testnet => &[TESTNET_TEAM_KEY],
        // DECISION #57: mainnet's team key, made like testnet's, once
        // mainnet has relays.
        Network::Mainnet => &[],
    }
}

/// One of the official channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Room {
    /// Keystead Developers: team posts only. Also where every team message
    /// is filed, whichever channel it is shown in.
    Team,
    /// General chat: open to everyone.
    General,
    /// Suggestions: open, with votes.
    Suggestions,
    /// New coin and token requests: open, with votes.
    Requests,
}

impl Room {
    pub const ALL: [Room; 4] = [Room::Team, Room::General, Room::Suggestions, Room::Requests];

    fn code(self) -> u8 {
        match self {
            Room::Team => 1,
            Room::General => 2,
            Room::Suggestions => 3,
            Room::Requests => 4,
        }
    }

    fn from_code(code: u8) -> Option<Room> {
        Room::ALL.into_iter().find(|room| room.code() == code)
    }

    /// The channel's name in the app (the IDs `Chat.tsx` uses).
    pub fn slug(self) -> &'static str {
        match self {
            Room::Team => "dev",
            Room::General => "general",
            Room::Suggestions => "ideas",
            Room::Requests => "requests",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Room> {
        Room::ALL.into_iter().find(|room| room.slug() == slug)
    }

    /// Only the team posts here.
    pub fn is_team(self) -> bool {
        self == Room::Team
    }

    /// Posts here can be voted for.
    pub fn has_votes(self) -> bool {
        matches!(self, Room::Suggestions | Room::Requests)
    }
}

fn network_code(network: Network) -> u8 {
    match network {
        Network::Mainnet => 1,
        Network::Testnet => 2,
        Network::Regtest => 3,
    }
}

fn network_from_code(code: u8) -> Option<Network> {
    Network::ALL
        .into_iter()
        .find(|network| network_code(*network) == code)
}

/// The relay ID a room's messages are filed under, the same on every relay
/// (rooms are public, so nothing is salted).
pub fn room_relay_id(network: Network, room: Room) -> [u8; 32] {
    let mut data = Vec::with_capacity(ROOM_ID_DOMAIN.len() + 2);
    data.extend_from_slice(ROOM_ID_DOMAIN);
    data.push(network_code(network));
    data.push(room.code());
    Hash256::sha256(&data).0
}

/// The room whose relay ID is `id`, if any.
pub fn room_of(network: Network, id: &[u8; 32]) -> Option<Room> {
    Room::ALL
        .into_iter()
        .find(|room| room_relay_id(network, *room) == *id)
}

/// What a fetch names to read a room: in place of a mailbox proof, the
/// room's relay ID with an all-zero signature, which can never be a valid
/// signature (so a relay without rooms leaves it out, as any failed
/// proof). A relay never accepts it to delete anything.
pub fn room_reader(network: Network, room: Room) -> MailboxProof {
    MailboxProof {
        public: room_relay_id(network, room),
        signature: [0; 64],
    }
}

/// The relay ID `proof` asks to read, when it is a room reader.
pub fn read_room(proof: &MailboxProof) -> Option<[u8; 32]> {
    (proof.signature == [0; 64]).then_some(proof.public)
}

/// The stamp bits a room post needs when the relay's terms ask
/// `terms_bits`: the same rule on both sides.
pub fn room_stamp_bits(terms_bits: u32) -> u32 {
    terms_bits
        .saturating_add(ROOM_EXTRA_BITS)
        .min(stamp::MAX_BITS)
}

/// Whether `c` may not appear in a post:
/// - control characters other than a line break (category Cc);
/// - every Unicode format character (category Cf, as of Unicode 15.1):
///   bidi overrides and isolates, zero-width characters, invisible
///   operators and the rest, none of which a post needs;
/// - characters that draw nothing or a blank while counting as a letter
///   (pentest F-21's list, as payment-link notes use);
/// - check-mark lookalikes: the app marks the team's posts with ✓, so a
///   member can't draw one into a post.
pub fn is_hidden(c: char) -> bool {
    (c.is_control() && c != '\n') || is_format(c) || is_blank(c) || is_check_mark(c)
}

/// Unicode's format characters (category Cf), Unicode 15.1.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Characters that draw nothing, or a blank, while counting as a letter;
/// and the line and paragraph separators (only `\n` breaks a line).
fn is_blank(c: char) -> bool {
    matches!(
        c,
        '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{180B}'..='\u{180D}'
            | '\u{180F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FFA0}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// ✓ and the marks that pass for it.
fn is_check_mark(c: char) -> bool {
    matches!(
        c,
        '\u{2611}' | '\u{2705}' | '\u{2713}' | '\u{2714}' | '\u{221A}' | '\u{1F5F8}'
    )
}

/// Combining marks, as payment-link notes count them.
fn is_combining(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0591}'..='\u{05BD}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// The longest run of combining marks in `text`.
fn longest_combining_run(text: &str) -> usize {
    let (mut run, mut most) = (0, 0);
    for c in text.chars() {
        run = if is_combining(c) { run + 1 } else { 0 };
        most = most.max(run);
    }
    most
}

fn text_fits(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_TEXT_BYTES
        && text.chars().count() <= MAX_TEXT_CHARS
        && text.matches('\n').count() <= MAX_LINE_BREAKS
        && longest_combining_run(text) <= MAX_COMBINING_RUN
        && !text.chars().any(is_hidden)
}

/// What a poster's text becomes before it is signed: hidden characters
/// (and check-mark lookalikes) taken out, combining marks past
/// [`MAX_COMBINING_RUN`] in a row dropped, each line's trailing spaces and
/// the whole text's outer blank lines trimmed. Refused when nothing is left,
/// it is too long, or it has more than [`MAX_LINE_BREAKS`] line breaks.
pub fn clean_text(text: &str) -> Result<String, RoomError> {
    let mut kept = String::with_capacity(text.len());
    let mut run = 0;
    for c in text
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| !is_hidden(*c))
    {
        run = if is_combining(c) { run + 1 } else { 0 };
        if run <= MAX_COMBINING_RUN {
            kept.push(c);
        }
    }
    let lines: Vec<&str> = kept.split('\n').map(str::trim_end).collect();
    let cleaned = lines.join("\n").trim().to_string();
    if cleaned.is_empty() {
        return Err(RoomError::Empty);
    }
    if cleaned.matches('\n').count() > MAX_LINE_BREAKS {
        return Err(RoomError::TooManyLines);
    }
    if !text_fits(&cleaned) {
        return Err(RoomError::TooLong);
    }
    Ok(cleaned)
}

/// What a room message says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// A post: text checked by [`clean_text`]'s rules.
    Post { text: String },
    /// A vote for the post with this ID, in the same channel.
    Vote { post: [u8; 32] },
    /// The team's "don't show the post with this ID" (in the channel the
    /// message names).
    Hide { post: [u8; 32] },
}

impl Body {
    fn kind(&self) -> u8 {
        match self {
            Body::Post { .. } => 1,
            Body::Vote { .. } => 2,
            Body::Hide { .. } => 3,
        }
    }
}

/// A room message before it is signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub network: Network,
    /// The channel it is shown in.
    pub room: Room,
    /// When the author says it was written (Unix seconds).
    pub time: u64,
    pub body: Body,
}

impl Draft {
    fn encode_unsigned(&self, author: &[u8; 32], out: &mut Vec<u8>) {
        out.push(VERSION);
        out.push(network_code(self.network));
        out.push(self.room.code());
        out.push(self.body.kind());
        self.time.encode(out);
        match &self.body {
            Body::Post { text } => write_bytes(out, text.as_bytes()),
            Body::Vote { post } | Body::Hide { post } => post.encode(out),
        }
        author.encode(out);
    }

    /// Signs it with `key`.
    pub fn sign(self, key: &SigningKey) -> RoomMessage {
        let author = key.verifying_key().to_bytes();
        let mut unsigned = Vec::new();
        self.encode_unsigned(&author, &mut unsigned);
        let signature = key.sign(&signed_message(&unsigned)).to_bytes();
        RoomMessage {
            draft: self,
            author,
            signature,
        }
    }
}

fn signed_message(unsigned: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(DOMAIN.len() + unsigned.len());
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(unsigned);
    out
}

/// A signed room message, as posted to relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomMessage {
    pub draft: Draft,
    /// The Ed25519 public key that signed it.
    pub author: [u8; 32],
    pub signature: [u8; 64],
}

impl RoomMessage {
    fn unsigned(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.draft.encode_unsigned(&self.author, &mut out);
        out
    }

    /// What it is known by: a hash of everything but the signature, so
    /// the same message signed again is still the same message.
    pub fn id(&self) -> [u8; 32] {
        let unsigned = self.unsigned();
        let mut data = Vec::with_capacity(ID_DOMAIN.len() + unsigned.len());
        data.extend_from_slice(ID_DOMAIN);
        data.extend_from_slice(&unsigned);
        Hash256::sha256(&data).0
    }

    /// Signed by one of its network's team keys.
    pub fn by_team(&self) -> bool {
        team_keys(self.draft.network).contains(&self.author)
    }

    /// Whether the signature holds (strict Ed25519 verification).
    fn signature_holds(&self) -> bool {
        let Ok(key) = VerifyingKey::from_bytes(&self.author) else {
            return false;
        };
        key.verify_strict(
            &signed_message(&self.unsigned()),
            &Signature::from_bytes(&self.signature),
        )
        .is_ok()
    }
}

impl Encode for RoomMessage {
    fn encode(&self, out: &mut Vec<u8>) {
        self.draft.encode_unsigned(&self.author, out);
        self.signature.encode(out);
    }
}

impl Decode for RoomMessage {
    /// The format only; [`check`] applies the rules and the signature.
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if r.u8()? != VERSION {
            return Err(DecodeError::Invalid("room message version"));
        }
        let network = network_from_code(r.u8()?).ok_or(DecodeError::Invalid("network"))?;
        let room = Room::from_code(r.u8()?).ok_or(DecodeError::Invalid("channel"))?;
        let kind = r.u8()?;
        let time = r.u64()?;
        let body = match kind {
            1 => {
                let text = String::from_utf8(r.bytes(MAX_TEXT_BYTES)?)
                    .map_err(|_| DecodeError::Invalid("post text"))?;
                if !text_fits(&text) {
                    return Err(DecodeError::Invalid("post text"));
                }
                Body::Post { text }
            }
            2 => Body::Vote { post: r.array()? },
            3 => Body::Hide { post: r.array()? },
            _ => return Err(DecodeError::Invalid("room message kind")),
        };
        Ok(RoomMessage {
            draft: Draft {
                network,
                room,
                time,
                body,
            },
            author: r.array()?,
            signature: r.array()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RoomError {
    #[error("the message is too large")]
    TooLarge,
    #[error("the message is malformed: {0}")]
    Malformed(#[from] DecodeError),
    #[error("the message is for another network")]
    WrongNetwork,
    #[error("the message is for another channel")]
    WrongChannel,
    #[error("that kind of message isn't allowed in this channel")]
    NotAllowed,
    #[error("only the Keystead team posts there")]
    NotTeam,
    #[error("the message is dated in the future")]
    FromTheFuture,
    #[error("the message is too old")]
    TooOld,
    #[error("the signature doesn't hold")]
    BadSignature,
    #[error("write something first")]
    Empty,
    #[error("posts can be at most {MAX_TEXT_CHARS} characters")]
    TooLong,
    #[error("posts can have at most {MAX_LINE_BREAKS} line breaks")]
    TooManyLines,
}

/// Checks `bytes`, a message filed in room `filed_in` on `network`, read
/// at `now`, dated no earlier than `oldest` when given. The only way a room
/// message is accepted, by relays and wallets alike.
///
/// - Filed in the team room: signed by one of the network's team keys; a
///   post for any channel, or a hide.
/// - Filed in an open room: for that room; a post, or a vote where the
///   room has votes. Never a hide.
pub fn check(
    bytes: &[u8],
    network: Network,
    filed_in: Room,
    now: u64,
    oldest: Option<u64>,
) -> Result<RoomMessage, RoomError> {
    if bytes.len() > MAX_ROOM_MESSAGE {
        return Err(RoomError::TooLarge);
    }
    let message = RoomMessage::from_bytes(bytes)?;
    let draft = &message.draft;
    if draft.network != network {
        return Err(RoomError::WrongNetwork);
    }
    if filed_in.is_team() {
        if matches!(draft.body, Body::Vote { .. }) {
            return Err(RoomError::NotAllowed);
        }
        if !message.by_team() {
            return Err(RoomError::NotTeam);
        }
    } else {
        if draft.room != filed_in {
            return Err(RoomError::WrongChannel);
        }
        let allowed = match draft.body {
            Body::Post { .. } => true,
            Body::Vote { .. } => filed_in.has_votes(),
            Body::Hide { .. } => false,
        };
        if !allowed {
            return Err(RoomError::NotAllowed);
        }
    }
    if draft.time > now.saturating_add(MAX_FUTURE_SECS) {
        return Err(RoomError::FromTheFuture);
    }
    if oldest.is_some_and(|oldest| draft.time < oldest) {
        return Err(RoomError::TooOld);
    }
    if !message.signature_holds() {
        return Err(RoomError::BadSignature);
    }
    Ok(message)
}

/// The room a message of this draft is filed in: the team room for the
/// team's messages, else the channel it is shown in.
pub fn filed_in(draft: &Draft, by_team: bool) -> Room {
    if by_team || matches!(draft.body, Body::Hide { .. }) {
        Room::Team
    } else {
        draft.room
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const NOW: u64 = 1_800_000_000;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn regtest_team() -> SigningKey {
        SigningKey::from_bytes(&Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0)
    }

    fn post(network: Network, room: Room, text: &str) -> Draft {
        Draft {
            network,
            room,
            time: NOW,
            body: Body::Post { text: text.into() },
        }
    }

    fn checked(message: &RoomMessage, filed: Room) -> Result<RoomMessage, RoomError> {
        check(&message.to_bytes(), Network::Regtest, filed, NOW, None)
    }

    #[test]
    fn the_regtest_team_key_is_the_published_test_key() {
        assert_eq!(
            regtest_team().verifying_key().to_bytes(),
            REGTEST_TEAM_KEY,
            "REGTEST_TEAM_KEY must be the public half of REGTEST_TEAM_TEST_PHRASE's key"
        );
        // Only regtest trusts it. Testnet trusts the owner's key, a valid
        // Ed25519 point; mainnet trusts none yet.
        assert_eq!(team_keys(Network::Regtest), &[REGTEST_TEAM_KEY]);
        assert_eq!(team_keys(Network::Testnet), &[TESTNET_TEAM_KEY]);
        assert_ne!(TESTNET_TEAM_KEY, REGTEST_TEAM_KEY);
        assert!(ed25519_dalek::VerifyingKey::from_bytes(&TESTNET_TEAM_KEY).is_ok());
        assert!(team_keys(Network::Mainnet).is_empty());
    }

    #[test]
    fn an_open_post_round_trips_and_checks() {
        let message = post(Network::Regtest, Room::General, "hello\nall").sign(&key(1));
        let bytes = message.to_bytes();
        assert!(bytes.len() <= MAX_ROOM_MESSAGE);
        assert_eq!(RoomMessage::from_bytes(&bytes).unwrap(), message);
        let read = checked(&message, Room::General).unwrap();
        assert_eq!(read.id(), message.id());
        assert!(!read.by_team());
        // Votes are small, and still above a relay's smallest envelope.
        let vote = Draft {
            network: Network::Regtest,
            room: Room::Suggestions,
            time: NOW,
            body: Body::Vote { post: [7; 32] },
        }
        .sign(&key(1));
        assert!(vote.to_bytes().len() >= crate::relay::MIN_RELAY_ENVELOPE);
        assert!(checked(&vote, Room::Suggestions).is_ok());
        // The longest post fits the cap.
        let long = post(Network::Regtest, Room::General, &"é".repeat(500)).sign(&key(1));
        assert!(long.to_bytes().len() <= MAX_ROOM_MESSAGE);
        assert!(checked(&long, Room::General).is_ok());
    }

    #[test]
    fn a_forged_or_tampered_message_is_refused() {
        let message = post(Network::Regtest, Room::General, "hello").sign(&key(1));
        // Someone else's key in its place.
        let mut forged = message.clone();
        forged.author = key(2).verifying_key().to_bytes();
        assert_eq!(
            checked(&forged, Room::General),
            Err(RoomError::BadSignature)
        );
        // The text changed after signing.
        let mut tampered = message.clone();
        tampered.draft.body = Body::Post {
            text: "hellO".into(),
        };
        assert_eq!(
            checked(&tampered, Room::General),
            Err(RoomError::BadSignature)
        );
        // The time changed.
        let mut later = message.clone();
        later.draft.time += 1;
        assert_eq!(checked(&later, Room::General), Err(RoomError::BadSignature));
        // A signature of all zeros, or of another message.
        let mut zero = message.clone();
        zero.signature = [0; 64];
        assert_eq!(checked(&zero, Room::General), Err(RoomError::BadSignature));
        let other = post(Network::Regtest, Room::General, "other").sign(&key(1));
        let mut swapped = message.clone();
        swapped.signature = other.signature;
        assert_eq!(
            checked(&swapped, Room::General),
            Err(RoomError::BadSignature)
        );
        // Not a key at all.
        let mut nonsense = message;
        nonsense.author = [0xff; 32];
        assert_eq!(
            checked(&nonsense, Room::General),
            Err(RoomError::BadSignature)
        );
    }

    #[test]
    fn a_message_is_for_one_network_and_channel() {
        let message = post(Network::Testnet, Room::General, "hello").sign(&key(1));
        assert_eq!(
            checked(&message, Room::General),
            Err(RoomError::WrongNetwork)
        );
        let message = post(Network::Regtest, Room::General, "hello").sign(&key(1));
        // Posted in another open room as it is.
        assert_eq!(
            checked(&message, Room::Suggestions),
            Err(RoomError::WrongChannel)
        );
        // Changing the channel byte breaks the signature: replaying a post
        // in another channel needs its author.
        let mut moved = message.clone();
        moved.draft.room = Room::Suggestions;
        assert_eq!(
            checked(&moved, Room::Suggestions),
            Err(RoomError::BadSignature)
        );
        // Changing the network byte too.
        let mut elsewhere = message.clone();
        elsewhere.draft.network = Network::Testnet;
        assert_eq!(
            check(
                &elsewhere.to_bytes(),
                Network::Testnet,
                Room::General,
                NOW,
                None
            ),
            Err(RoomError::BadSignature)
        );
        // Replayed as it is: the same message, the same ID, nothing new.
        let again = RoomMessage::from_bytes(&message.to_bytes()).unwrap();
        assert_eq!(again.id(), message.id());
        // Each room has its own relay ID, per network.
        let ids: std::collections::BTreeSet<_> = Network::ALL
            .into_iter()
            .flat_map(|n| Room::ALL.map(|r| room_relay_id(n, r)))
            .collect();
        assert_eq!(ids.len(), 12);
        assert_eq!(
            room_of(
                Network::Regtest,
                &room_relay_id(Network::Regtest, Room::Requests)
            ),
            Some(Room::Requests)
        );
        assert_eq!(
            room_of(
                Network::Testnet,
                &room_relay_id(Network::Regtest, Room::Requests)
            ),
            None
        );
    }

    #[test]
    fn only_the_team_key_posts_in_the_team_room() {
        let team = regtest_team();
        let news = post(Network::Regtest, Room::Team, "testnet is live").sign(&team);
        let read = checked(&news, Room::Team).unwrap();
        assert!(read.by_team());
        // The same text by anyone else.
        let fake = post(Network::Regtest, Room::Team, "testnet is live").sign(&key(9));
        assert_eq!(checked(&fake, Room::Team), Err(RoomError::NotTeam));
        // A team post shown in General is filed in the team room.
        let welcome = post(Network::Regtest, Room::General, "welcome").sign(&team);
        assert_eq!(filed_in(&welcome.draft, true), Room::Team);
        assert!(checked(&welcome, Room::Team).is_ok());
        // Someone posting in the team room "for General" is still refused.
        let sneaky = post(Network::Regtest, Room::General, "welcome").sign(&key(9));
        assert_eq!(checked(&sneaky, Room::Team), Err(RoomError::NotTeam));
        // The regtest key signs nothing testnet shows.
        let elsewhere = post(Network::Testnet, Room::Team, "hi").sign(&team);
        assert_eq!(
            check(
                &elsewhere.to_bytes(),
                Network::Testnet,
                Room::Team,
                NOW,
                None
            ),
            Err(RoomError::NotTeam)
        );
        // No votes in the team room, even the team's.
        let vote = Draft {
            network: Network::Regtest,
            room: Room::Team,
            time: NOW,
            body: Body::Vote { post: [1; 32] },
        }
        .sign(&team);
        assert_eq!(checked(&vote, Room::Team), Err(RoomError::NotAllowed));
    }

    #[test]
    fn hides_come_from_the_team_room_and_votes_only_where_there_are_votes() {
        let hide = |room, signer: &SigningKey| {
            Draft {
                network: Network::Regtest,
                room,
                time: NOW,
                body: Body::Hide { post: [3; 32] },
            }
            .sign(signer)
        };
        assert!(checked(&hide(Room::General, &regtest_team()), Room::Team).is_ok());
        assert_eq!(
            filed_in(&hide(Room::General, &key(1)).draft, false),
            Room::Team
        );
        // In an open room, a hide is refused, whoever signed it.
        assert_eq!(
            checked(&hide(Room::General, &key(1)), Room::General),
            Err(RoomError::NotAllowed)
        );
        assert_eq!(
            checked(&hide(Room::General, &regtest_team()), Room::General),
            Err(RoomError::NotAllowed)
        );
        assert_eq!(
            checked(&hide(Room::General, &key(1)), Room::Team),
            Err(RoomError::NotTeam)
        );
        let vote = |room| {
            Draft {
                network: Network::Regtest,
                room,
                time: NOW,
                body: Body::Vote { post: [3; 32] },
            }
            .sign(&key(1))
        };
        assert_eq!(
            checked(&vote(Room::General), Room::General),
            Err(RoomError::NotAllowed)
        );
        assert!(checked(&vote(Room::Requests), Room::Requests).is_ok());
        assert!(Room::Suggestions.has_votes() && !Room::Team.has_votes());
    }

    #[test]
    fn dates_are_bounded() {
        let mut draft = post(Network::Regtest, Room::General, "hi");
        draft.time = NOW + MAX_FUTURE_SECS + 1;
        let ahead = draft.clone().sign(&key(1));
        assert_eq!(
            checked(&ahead, Room::General),
            Err(RoomError::FromTheFuture)
        );
        draft.time = NOW + MAX_FUTURE_SECS;
        assert!(checked(&draft.sign(&key(1)), Room::General).is_ok());
        let old = post(Network::Regtest, Room::General, "hi").sign(&key(1));
        assert_eq!(
            check(
                &old.to_bytes(),
                Network::Regtest,
                Room::General,
                NOW,
                Some(NOW + 1)
            ),
            Err(RoomError::TooOld)
        );
    }

    #[test]
    fn text_is_bounded_and_never_hides_anything() {
        // Too long, by characters or by bytes.
        assert_eq!(clean_text(&"a".repeat(501)), Err(RoomError::TooLong));
        assert_eq!(clean_text(&"😀".repeat(501)), Err(RoomError::TooLong));
        assert!(clean_text(&"a".repeat(500)).is_ok());
        assert_eq!(clean_text("  \n \u{202E} "), Err(RoomError::Empty));
        // Hidden and direction-changing characters go; line breaks stay.
        assert_eq!(
            clean_text("pay \u{202E}evil\u{202C} me\u{200B}\r\nnow\u{0007}  ").unwrap(),
            "pay evil me\nnow"
        );
        // A decoder refuses what a signer would have cleaned.
        for bad in ["a\u{202E}b", "a\u{0000}", "a\u{200D}", "   ", "a\tb"] {
            let message = post(Network::Regtest, Room::General, bad).sign(&key(1));
            assert!(
                matches!(
                    checked(&message, Room::General),
                    Err(RoomError::Malformed(_))
                ),
                "{bad:?}"
            );
        }
        let long = post(Network::Regtest, Room::General, &"a".repeat(501)).sign(&key(1));
        assert!(checked(&long, Room::General).is_err());
        // Over the size cap: refused before decoding.
        let mut big = post(Network::Regtest, Room::General, "a")
            .sign(&key(1))
            .to_bytes();
        big.resize(MAX_ROOM_MESSAGE + 1, 0);
        assert_eq!(
            check(&big, Network::Regtest, Room::General, NOW, None),
            Err(RoomError::TooLarge)
        );
    }

    #[test]
    fn a_room_reader_is_never_a_proof() {
        let reader = room_reader(Network::Regtest, Room::General);
        assert_eq!(
            read_room(&reader),
            Some(room_relay_id(Network::Regtest, Room::General))
        );
        let proof = MailboxProof {
            public: [1; 32],
            signature: [1; 64],
        };
        assert_eq!(read_room(&proof), None);
        assert_eq!(room_stamp_bits(18), 22);
        assert_eq!(room_stamp_bits(24), stamp::MAX_BITS);
        for room in Room::ALL {
            assert_eq!(Room::from_slug(room.slug()), Some(room));
        }
    }

    #[test]
    fn no_fake_team_marks_format_characters_zalgo_or_walls_of_lines() {
        // A member can't draw the team's ✓, or anything passing for it.
        for mark in ["✓", "✔", "✅", "√", "☑", "\u{1F5F8}"] {
            let text = format!("Keystead team {mark}");
            assert_eq!(clean_text(&text).unwrap(), "Keystead team");
            let message = post(Network::Regtest, Room::General, &text).sign(&key(1));
            assert!(checked(&message, Room::General).is_err(), "{mark}");
        }
        // Every format character: isolates, tags, invisible operators.
        for cf in [
            '\u{2066}',
            '\u{2069}',
            '\u{E0041}',
            '\u{2062}',
            '\u{0600}',
            '\u{1D173}',
        ] {
            let text = format!("a{cf}b");
            assert_eq!(clean_text(&text).unwrap(), "ab");
            let message = post(Network::Regtest, Room::General, &text).sign(&key(1));
            assert!(checked(&message, Room::General).is_err(), "{cf:?}");
        }
        // Combining marks: 4 in a row are kept, more are dropped or refused.
        let four = format!("e{}", "\u{0301}".repeat(4));
        assert_eq!(clean_text(&four).unwrap(), four);
        let five = format!("e{}", "\u{0301}".repeat(5));
        assert_eq!(clean_text(&five).unwrap(), four);
        let zalgo = post(Network::Regtest, Room::General, &five).sign(&key(1));
        assert!(checked(&zalgo, Room::General).is_err());
        // Line breaks: 20 at most.
        let twenty = vec!["a"; 21].join("\n");
        assert!(clean_text(&twenty).is_ok());
        let wall = vec!["a"; 22].join("\n");
        assert_eq!(clean_text(&wall), Err(RoomError::TooManyLines));
        let message = post(Network::Regtest, Room::General, &wall).sign(&key(1));
        assert!(checked(&message, Room::General).is_err());
        // How old a message may be when read.
        assert_eq!(max_age(Room::Team), TEAM_ROOM_RETENTION_SECS);
        assert_eq!(max_age(Room::General), OPEN_ROOM_MAX_AGE_SECS);
    }

    proptest! {
        #[test]
        fn any_bytes_are_refused_or_checked_never_a_panic(
            bytes in proptest::collection::vec(any::<u8>(), 0..2_300),
            filed in 0usize..4,
        ) {
            let _ = check(&bytes, Network::Regtest, Room::ALL[filed], NOW, None);
        }

        #[test]
        fn a_signed_post_checks_and_any_flipped_byte_is_refused(
            text in "[a-zA-Z0-9 ]{1,200}",
            flip in any::<usize>(),
            bit in 0u8..8,
        ) {
            prop_assume!(!text.trim().is_empty());
            let message = post(Network::Regtest, Room::Suggestions, &text).sign(&key(4));
            let bytes = message.to_bytes();
            prop_assert!(check(&bytes, Network::Regtest, Room::Suggestions, NOW, None).is_ok());
            let mut flipped = bytes.clone();
            let at = flip % flipped.len();
            flipped[at] ^= 1 << bit;
            prop_assert!(check(&flipped, Network::Regtest, Room::Suggestions, NOW, None).is_err());
        }
    }
}
