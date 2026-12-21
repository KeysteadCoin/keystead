//! End-to-end encrypted chat and DMs (roadmap phase 7; ADR 0037, and ADR
//! 0038 for what relays need).
//!
//! The chat core: identity, contacts, Olm sessions (vodozemac, never our own
//! protocol), messages and their encrypted storage. No networking and no UI:
//! it turns what the user writes into sealed [`Outgoing`] envelopes addressed
//! to a mailbox, kept in an outbox until posted, and turns envelopes fetched
//! from our mailboxes back into messages. Each of our mailboxes has a key
//! only we hold; others get its address, which lets them post to it but not
//! read it. The mailbox has a key of its own on each relay, derived with
//! that relay's salt, so others get one address per home relay (ADR 0086
//! item 12): a relay that sees our key there learns nothing of the mailbox
//! elsewhere. The sync engine (M2c) carries envelopes to and from relays;
//! the Chat tab (M3) shows messages. Groups (ADR 0044) are in [`group`].
//!
//! **Keys never leave this crate** except sealed: the identity and sessions
//! are stored encrypted under the store key, and the backup under keys from
//! the wallet's recovery seed. Decrypted text is returned to the caller to
//! show, and never logged.

pub mod backup;
pub mod group;
pub mod invite;
pub mod payload;
pub mod seal;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use keystead_common::{Decode, Encode, Hash256};
use keystead_wire::relay::MailboxProof;
use rusqlite::{params, Connection, ErrorCode, OpenFlags, OptionalExtension, ToSql};
use vodozemac::olm::{
    Account, AccountPickle, OlmMessage, PreKeyMessage, Session, SessionConfig, SessionPickle,
};
use vodozemac::{Curve25519PublicKey, Ed25519PublicKey, Ed25519Signature};
use zeroize::{Zeroize, Zeroizing};

// Sessions use Olm version 1, the standard one Matrix runs in production
// and the audit covered (vodozemac gates version 2 behind an experimental
// feature). Its message MAC is truncated to 8 bytes, as in all of Olm.

pub use group::{Group, GroupMember, GroupMessage, GroupState, MAX_GROUPS};
pub use invite::{safety_code, Invite};
pub use payload::{Body, Envelope, Payload, RosterMember};
pub use seal::BackupKeys;
use seal::StoreKeys;

/// Bumped when the database layout changes. 2: mailbox keys, the outbox,
/// envelopes seen and home relays (ADR 0038). Stores of 1 are refused.
const SCHEMA: u8 = 2;
/// Envelopes already read are recognised for this long, so a copy (a relay
/// delivering twice, or a replay) is a copy, not a decryption error. Longer
/// than relays keep envelopes (30 days by default).
const SEEN_SECS: u64 = 60 * 24 * 60 * 60;
/// Envelopes waiting in the outbox at most: sent but not yet posted, or
/// waiting for a contact's first answer.
const MAX_OUTBOX: i64 = 5_000;
/// Messages to one contact waiting in the outbox at most, so one contact
/// whose relays never take them can't fill it for everyone.
const MAX_OUTBOX_PER_CONTACT: i64 = 500;
/// Room kept above [`MAX_OUTBOX`] for first messages and welcomes, so new
/// contacts can still connect while messages pile up.
const OUTBOX_RESERVE: i64 = 1_000;
/// A fallback key is replaced this often (ADR 0041), and contacts told.
pub const FALLBACK_ROTATE_SECS: u64 = 30 * 24 * 60 * 60;
/// A fallback key's version is the sender's clock: one further ahead of
/// ours than this is ignored (a clock that was wrong, or a contact freezing
/// our copy of their key), and our own is started again from now.
const FALLBACK_AHEAD_SECS: u64 = 7 * 24 * 60 * 60;
/// One "again" (ADR 0041) per contact in this long: a hostile contact
/// can't make us start session after session, nor replace our fallback key
/// (and drop the one before, which others may hold) again and again.
const AGAIN_WINDOW_SECS: u64 = 24 * 60 * 60;
/// How long an invite works when no other time is given: a day.
pub const DEFAULT_INVITE_SECS: u64 = 24 * 60 * 60;
/// Invites open at once. Each holds a one-time key in the identity, so this
/// bounds its size (and the mailboxes polled).
pub const MAX_OPEN_INVITES: i64 = 50;
/// Sessions kept per contact. Two people can end up with more than one
/// (invites crossed, or a new invite while the old session still works);
/// all are kept and read, as Matrix clients do, so nothing in flight is
/// lost. Beyond this, the least recently used session that has worked is
/// dropped once it has been idle for [`IDLE_SECS`]; a new or pending one
/// never is.
const MAX_SESSIONS: usize = 4;
/// Sessions that have worked are never dropped sooner than this after their
/// last message, so one the other side may still be sending on (a burst of
/// reconnects while one side is offline) survives. Past it, the limit
/// above applies; [`MAX_SESSIONS_HARD`] bounds the overflow.
const IDLE_SECS: u64 = 24 * 60 * 60;
/// The most sessions a contact can have at once, whatever their age.
const MAX_SESSIONS_HARD: usize = 8;
/// Sessions per contact still waiting for the other side's first message.
/// Another is refused, with an error the app shows, rather than pushing out
/// one whose answer may be on its way; only the user drops pending
/// sessions ([`Chat::cancel_pending`]), never a timer.
const MAX_PENDING: usize = 2;
/// Envelopes left on a relay as "readable later" ([`MessagingError::Later`])
/// for one mailbox (or, for an "again", one contact) at once, from all
/// senders together. Beyond it, and once one has waited
/// [`LATER_KEPT_SECS`], they are refused, so the sync engine acknowledges
/// them: first messages from strangers, which cost nothing to make, can't
/// keep a mailbox full (pentest F-22). A judgement call: a real first
/// message refused this way comes again (a member's session is started
/// again within a day, `group::LINK_RETRY_SECS`).
const MAX_LATER_PER_MAILBOX: i64 = 64;
/// The same, for one claimed sender identity key within a mailbox, so junk
/// from one key can't take the places a new member's first message needs
/// (review of F-22). The key is only claimed, not proven: someone making
/// many keys still meets [`MAX_LATER_PER_MAILBOX`], which is what keeps
/// the mailbox from staying full.
const MAX_LATER_PER_SENDER: i64 = 4;
/// How long an envelope is left on a relay as "readable later" at most:
/// longer than an "again" waits ([`AGAIN_WINDOW_SECS`]), so one from a
/// second restore on the same day is still read once the day is up.
const LATER_KEPT_SECS: u64 = AGAIN_WINDOW_SECS + 24 * 60 * 60;
/// Control messages about groups (rosters, epochs, joins, invites, leaves)
/// waiting in the outbox for one contact, and in all. They have a queue of
/// their own, so a member can't fill the outbox with rosters and stop the
/// admin's messages, nor messages piling up stop the rosters (pentest
/// F-25). What doesn't fit is owed and sent again (`group.rs`).
const MAX_CONTROL_PER_CONTACT: i64 = 16;
const MAX_CONTROL: i64 = 1_000;
/// Where others post to our mailboxes on each relay, and what we know of
/// theirs (ADR 0086 item 12), by blind index:
/// - `mailbox_book`: for a mailbox of someone else's (by its handle), the
///   relays they named and its address on each, with that list's version;
/// - `book_addresses`: every address in it, so two of their mailboxes
///   can't claim one;
/// - `own_addresses`: every address we named for one of our mailboxes, so
///   nobody can name one as theirs and have our messages come back to us;
/// - `exposed_on`: our mailboxes whose handle an older wallet may post to,
///   on which of our relays (by blind index) and until when: fetched at
///   the handle there, and only there, until then.
///
/// Group members' addresses are in `book_addresses` too, under their group
/// mailbox's handle, so no address is two mailboxes' across kinds.
const BOOK_TABLES: &str = "CREATE TABLE IF NOT EXISTS mailbox_book (
    owner BLOB PRIMARY KEY, sealed BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS book_addresses (
    tag BLOB NOT NULL, owner BLOB NOT NULL, PRIMARY KEY (tag, owner));
    CREATE TABLE IF NOT EXISTS own_addresses (tag BLOB PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS exposed_on (
    tag BLOB NOT NULL, relay BLOB NOT NULL, until INTEGER NOT NULL,
    PRIMARY KEY (tag, relay))";
/// A mailbox's handle is still read on a relay this long after it stopped
/// being named there (its contact moved to the addresses, or to other
/// relays, or a group mailbox moved): what was posted before they knew.
pub const HANDLE_GRACE_SECS: u64 = 48 * 60 * 60;

/// Why a hello, "again" or welcome from an older wallet (no addresses, ADR
/// 0086 item 12) is refused.
pub const OLDER_FIRST_MESSAGE: &str = "an older wallet's first message: it must update";

#[derive(Debug, thiserror::Error)]
pub enum MessagingError {
    #[error("chat storage error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("chat file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("a chat store already exists there")]
    Exists,
    #[error("chat is open in another window or program")]
    InUse,
    #[error("chat data could not be decrypted (wrong key, or damaged)")]
    Crypto,
    #[error("the system's random number source failed")]
    Randomness,
    #[error("that is not a valid Keystead chat invite")]
    BadInvite,
    /// An older wallet's invite (one address on every relay, ADR 0086 item
    /// 12): no longer read since the public testnet.
    #[error(
        "that invite is from an older version of Keystead; ask them to update and send a new one"
    )]
    OldInvite,
    #[error("that invite has expired; ask for a new one")]
    InviteExpired,
    #[error("that invite was already used")]
    InviteUsed,
    #[error("this is your own invite")]
    OwnInvite,
    #[error("too many invites are open; wait for some to be used or expire")]
    TooManyInvites,
    #[error(
        "earlier codes for this person haven't been answered yet; cancel them to use a new one"
    )]
    TooManyPending,
    #[error("this contact's identity has changed; compare safety codes with them")]
    IdentityChanged,
    #[error("a message could not be read: {0}")]
    BadMessage(&'static str),
    #[error("no such contact")]
    NoContact,
    #[error("that message is too long")]
    TooLong,
    #[error("too many messages are waiting to be sent; try again once some have gone")]
    OutboxFull,
    /// A message that can't be read yet, but may be later (an "again" from
    /// a contact who started again within the last day, ADR 0041): left
    /// where it is, to be read again later.
    #[error("that message can be read later")]
    Later,
    #[error("relays must be at most 3 distinct host:port names")]
    BadRelays,
    #[error("no such group")]
    NoGroup,
    #[error("only the group's admin can do that")]
    NotGroupAdmin,
    #[error("a group can have at most 32 people")]
    GroupFull,
    #[error("you are in too many groups; leave one first")]
    TooManyGroups,
    #[error("you are no longer in that group")]
    GroupClosed,
    #[error("check who is in this group first: it came back from a backup")]
    GroupNeedsCheck,
    /// None of our home relays has answered yet (their identity isn't
    /// pinned), so there is nowhere to name our mailbox: try again after
    /// a sync round.
    #[error("your chat relays haven't answered yet; try again in a moment")]
    RelaysNotReady,
    #[error("chat data is damaged: {0}")]
    Corrupt(String),
}

/// A sealed message ready to post, from the outbox: the mailbox it goes to,
/// the recipient's home relays (as they last told us) with the mailbox's
/// address on each, and the encoded [`Envelope`]. Stays in the outbox until
/// [`Chat::posted`].
#[derive(Clone, PartialEq, Eq)]
pub struct Outgoing {
    /// Its place in the outbox.
    pub id: i64,
    /// The contact it is for: copies of one message on several sessions
    /// share it, so the sync engine can space them out (ADR 0038). For a
    /// message to members of a group, minus the group's ID (ADR 0044).
    pub contact: i64,
    /// The mailbox's handle: what it is known by (copies to one mailbox go
    /// together). Where to post is in `addresses`.
    pub mailbox: [u8; 32],
    pub relays: Vec<String>,
    /// Where to post on each of `relays`, in order: the mailbox's address
    /// on that relay (ADR 0086 item 12), or its handle for a recipient on
    /// an older wallet.
    pub addresses: Vec<[u8; 32]>,
    pub envelope: Vec<u8>,
}

/// One of our mailboxes on one relay connection (ADR 0086 item 12): its
/// handle (what [`Chat::receive`] takes), the address it is fetched at on
/// that relay, and our proof for it there. A mailbox may be fetched at more
/// than one address: its handle too, for senders on older wallets, and,
/// for a group, the address it had before someone left, for a while.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct InboxProof {
    pub mailbox: [u8; 32],
    pub address: [u8; 32],
    pub proof: MailboxProof,
}

// Not derived: an address lets anyone post to a conversation.
impl std::fmt::Debug for InboxProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InboxProof(..)")
    }
}

/// Where an envelope goes: the relays, and the mailbox's address on each.
pub(crate) type Targets = (Vec<String>, Vec<[u8; 32]>);

/// Where someone's mailbox is (ADR 0086 item 12): that list's version, the
/// relays they named, and its address on each.
type Book = (u64, Vec<String>, Vec<[u8; 32]>);

// Not derived: an address lets anyone post to a conversation.
impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Outgoing({} bytes)", self.envelope.len())
    }
}

/// What [`Chat::receive`] made of an envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Received {
    /// Someone accepted one of our invites. `known` when it is a contact
    /// already (the same identity starting a new session, e.g. after
    /// restoring their wallet). `welcome` is our automatic answer, to post:
    /// it tells them our name and that the conversation reached us.
    Contact {
        id: i64,
        known: bool,
        /// They restored their wallet and started again with us, without an
        /// invite (ADR 0041).
        again: bool,
        welcome: Outgoing,
    },
    /// The answer to a hello of ours: the contact is confirmed, and their
    /// name is updated. Messages to them that were waiting for it are now in
    /// the outbox, ready.
    Welcome { contact: i64 },
    /// They told us their home relays changed.
    Relays { contact: i64 },
    /// They told us their current fallback key (ADR 0041).
    Keys { contact: i64 },
    Message {
        contact: i64,
        message: Box<StoredMessage>,
    },
    /// A copy of a message already received; nothing changed.
    Duplicate,
    /// A contact added us to a group they run (ADR 0044); we answered.
    GroupInvited { group: i64 },
    /// Who is in a group changed.
    GroupUpdated { group: i64 },
    /// We are no longer in a group (removed, or its admin closed it).
    GroupRemoved { group: i64 },
    /// A session with a member of a group works.
    GroupLinked { group: i64 },
    GroupMessage {
        group: i64,
        message: Box<GroupMessage>,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub struct Contact {
    pub id: i64,
    /// The name they gave themselves. Untrusted: shown as theirs, never as a
    /// verified identity.
    pub name: String,
    /// While unconfirmed, the signing key most recently claimed for them.
    pub ed25519: [u8; 32],
    pub curve25519: [u8; 32],
    /// Unix seconds.
    pub added: u64,
    /// They have answered: their keys are proven to belong together. Until
    /// then (an invite we accepted, not yet answered) the app says "waiting
    /// for them".
    pub confirmed: bool,
    /// No session on this device that can still work (restored from a
    /// backup and not started again, or started again and given up on):
    /// messages can't be exchanged until one side accepts a new invite from
    /// the other.
    pub needs_reconnect: bool,
    /// Started again after a restore (ADR 0041) and not answered yet: when
    /// it was started. `None` otherwise.
    pub reconnecting: Option<u64>,
    /// Codes of theirs we accepted that haven't been answered yet (at most
    /// 2; [`Chat::cancel_pending`] drops them).
    pub pending: usize,
    /// Their home relays, as they last told us (none for a contact
    /// restored from a backup).
    pub relays: Vec<String>,
    /// Messages to them waiting in the outbox for their welcome (which
    /// names where to send them). The app shows "waiting for them to
    /// answer" while this is above zero.
    pub waiting: usize,
    /// Messages since [`Chat::mark_read`] (sending one marks the
    /// conversation read).
    pub unread: usize,
}

// Not derived: names stay out of logs.
impl std::fmt::Debug for Contact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contact")
            .field("id", &self.id)
            .field("confirmed", &self.confirmed)
            .field("needs_reconnect", &self.needs_reconnect)
            .field("reconnecting", &self.reconnecting)
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMessage {
    pub outgoing: bool,
    /// Unix seconds, from the sender's clock.
    pub sent_at: u64,
    /// Unix seconds, our clock.
    pub stored_at: u64,
    pub msg_id: [u8; 16],
    pub body: Body,
}

/// The chat store: one per wallet, open in one place at a time.
pub struct Chat {
    db: Connection,
    keys: StoreKeys,
    account: Account,
}

/// A contact as stored: everything but the name, sealed as one record and
/// found by the blind index of its identity key.
struct ContactRecord {
    id: i64,
    curve_tag: [u8; 32],
    curve: [u8; 32],
    ed25519: [u8; 32],
    added: u64,
    confirmed: bool,
}

const CONTACT_RECORD_LEN: usize = 32 * 2 + 8 + 1;

impl ContactRecord {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(CONTACT_RECORD_LEN);
        out.extend_from_slice(&self.curve);
        out.extend_from_slice(&self.ed25519);
        out.extend_from_slice(&self.added.to_le_bytes());
        out.push(u8::from(self.confirmed));
        out
    }

    fn decode(id: i64, curve_tag: [u8; 32], bytes: &[u8]) -> Result<Self, MessagingError> {
        if bytes.len() != CONTACT_RECORD_LEN {
            return Err(MessagingError::Corrupt("contact".into()));
        }
        Ok(ContactRecord {
            id,
            curve_tag,
            curve: array32(&bytes[..32])?,
            ed25519: array32(&bytes[32..64])?,
            added: u64_at(bytes, 64)?,
            confirmed: bytes[72] != 0,
        })
    }
}

/// One Olm session with a contact, with its own two mailboxes: ours (its
/// key) and theirs (its address). Found by the blind index of our mailbox's
/// address, so a message is read with the one session it was sent on.
struct SessionRecord {
    id: i64,
    contact: i64,
    curve_tag: [u8; 32],
    mailbox_tag: [u8; 32],
    /// Our mailbox's key: only we hold it.
    in_key: [u8; 32],
    /// Their mailbox's address; meaningful only when `has_out`.
    mailbox_out: [u8; 32],
    /// We know their mailbox: always on a session they made (their hello
    /// names it); on one we made, once their welcome has. Until then,
    /// messages on it wait in the outbox.
    has_out: bool,
    /// The signing key this session was made for: the one in the invite we
    /// accepted, or in their hello. While a contact is unconfirmed, sessions
    /// may claim different keys; the first one to work decides, since only
    /// the real holder of the identity key can answer on a session, and they
    /// refuse a hello that names someone else's signing key.
    ed25519: [u8; 32],
    /// Unix seconds: made, or last read a message.
    active: u64,
    /// It has read a message from them (or began with their hello).
    proven: bool,
    /// We made it, by accepting their invite (so their welcome is due on it).
    ours: bool,
    /// Their welcome has arrived on it. One per session: it can't rename
    /// anyone later.
    welcomed: bool,
    /// Cancelled by the user while still pending: no longer counted or sent
    /// on, but still read, in case its answer was on its way. Dropped once
    /// another session works and this one has been idle for [`IDLE_SECS`].
    cancelled: bool,
    /// We started it after a restore, from their fallback key (ADR 0041),
    /// rather than from an invite of theirs.
    again: bool,
    /// Their wallet speaks the older form (one address for a mailbox on
    /// every relay; ADR 0086 item 12): what names our mailbox goes to them
    /// in that form, and our mailbox is fetched at its handle too. Cleared
    /// once a message of the second form comes on the session.
    legacy: bool,
    /// Speaking the older form, we have offered our addresses on it (a
    /// relays change of the second form, which an older wallet drops): a
    /// newer wallet answers in kind, and both move to the addresses.
    offered: bool,
}

impl Drop for SessionRecord {
    fn drop(&mut self) {
        self.in_key.zeroize();
        self.mailbox_out.zeroize();
    }
}

const SESSION_RECORD_LEN: usize = 32 * 3 + 8 + 1;

impl SessionRecord {
    fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(SESSION_RECORD_LEN));
        out.extend_from_slice(&self.in_key);
        out.extend_from_slice(&self.mailbox_out);
        out.extend_from_slice(&self.ed25519);
        out.extend_from_slice(&self.active.to_le_bytes());
        out.push(
            u8::from(self.proven)
                | u8::from(self.ours) << 1
                | u8::from(self.welcomed) << 2
                | u8::from(self.cancelled) << 3
                | u8::from(self.has_out) << 4
                | u8::from(self.again) << 5
                | u8::from(self.legacy) << 6
                | u8::from(self.offered) << 7,
        );
        out
    }

    /// The handle of our mailbox on this session.
    fn handle(&self) -> [u8; 32] {
        seal::mailbox_address(&self.in_key)
    }

    /// Associated data: the contact (by identity key) and the session (by
    /// our mailbox), so a session can't be moved to another contact.
    fn aad(&self, kind: &str) -> Vec<u8> {
        let mut id = self.curve_tag.to_vec();
        id.extend_from_slice(&self.mailbox_tag);
        record_aad(kind, &id)
    }

    /// Waiting for its first answer, and not cancelled.
    fn is_pending(&self) -> bool {
        !self.proven && !self.cancelled
    }

    /// Sending prefers a session that has worked, then the most recent.
    fn rank(&self) -> (bool, u64) {
        (self.proven, self.active)
    }
}

/// One of our mailboxes, for fetching: its key (whose address is its
/// handle), and the keys its key on each relay comes from: its own, or for
/// a group whose mailbox moved after someone left, the key it moved to and,
/// for a while, the ones before (ADR 0086 items 12 and 13).
pub(crate) struct InboxKey {
    pub(crate) key: Zeroizing<[u8; 32]>,
    pub(crate) from: Vec<Zeroizing<[u8; 32]>>,
}

impl InboxKey {
    /// A mailbox whose key on each relay comes from its own key.
    fn plain(key: Zeroizing<[u8; 32]>) -> Self {
        InboxKey {
            from: vec![key.clone()],
            key,
        }
    }
}

/// One of our invites, opened.
struct OpenInvite {
    one_time_key: [u8; 32],
    /// The key of the mailbox its first message comes to.
    key: Zeroizing<[u8; 32]>,
    expires: u64,
}

/// An outbox entry, opened: the mailbox it goes to, the relays it names
/// (`None`: the contact's, at the time it is posted) and the address on
/// each (`None`: the mailbox's own, or the contact's as last told), and the
/// envelope.
struct Queued {
    mailbox: [u8; 32],
    relays: Option<Vec<String>>,
    addresses: Option<Vec<[u8; 32]>>,
    envelope: Vec<u8>,
}

/// What an outbox entry is, for its cap.
#[derive(Clone, Copy)]
enum Queue {
    /// A message the user (or a change of relays) sent.
    Message,
    /// A first message or a welcome: how contacts connect.
    Setup,
    /// To members of a group: capped per group (its `contact` is minus the
    /// group's ID), as one message makes a copy per member.
    Group,
    /// About a group, to a contact (a roster, an epoch, a join, an invite,
    /// a leave): a small queue of its own ([`MAX_CONTROL_PER_CONTACT`]).
    Control,
}

/// A backup found on a relay that opens under our keys.
#[derive(Clone, PartialEq, Eq)]
pub struct FoundBackup {
    /// Its ID, named in its chunks.
    pub id: [u8; 16],
    /// Which of the wallet's chat identities made it ([`Chat::identity_number`]).
    pub identity_number: u64,
    /// That identity's Ed25519 key (`None` in a backup from before it was
    /// named).
    pub identity: Option<[u8; 32]>,
    /// Its counter, among that identity's backups.
    pub counter: u64,
    /// The sealed backup, for [`Chat::restore`].
    pub sealed: Vec<u8>,
}

impl FoundBackup {
    /// A restore takes the highest: the latest identity first (so a chat
    /// started fresh is never replaced by the one it replaced, whatever the
    /// clocks said), then the newest backup of it.
    pub fn rank(&self) -> (u64, u64) {
        (self.identity_number, self.counter)
    }
}

// Not derived: the sealed backup stays out of logs.
impl std::fmt::Debug for FoundBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundBackup")
            .field("identity_number", &self.identity_number)
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

/// A contact read from a backup, checked before anything is written.
struct BackupContact {
    curve: [u8; 32],
    ed25519: [u8; 32],
    name: String,
    added: u64,
    confirmed: bool,
    /// Their home relays and that list's version (none before version 3).
    relays: (u64, Vec<String>),
    /// What it takes to start again with them (ADR 0041).
    reconnect: ReconnectInfo,
    /// Where their mailbox for us is on each relay (ADR 0086 item 12):
    /// relays and addresses, with that list's version. Empty for an older
    /// wallet's mailbox, or a backup from before.
    inbox_book: Book,
}

const ACCOUNT_AAD: &[u8] = b"KSTD/chat/account";
const OWN_NAME_AAD: &[u8] = b"KSTD/chat/own-name";
const OWN_RELAYS_AAD: &[u8] = b"KSTD/chat/own-relays";
const RELAY_PINS_AAD: &[u8] = b"KSTD/chat/relay-pins";
const RELAY_KEY_PINS_AAD: &[u8] = b"KSTD/chat/relay-key-pins";
const OWN_FALLBACK_AAD: &[u8] = b"KSTD/chat/own-fallback";
/// What it takes to start again with a contact without an invite (ADR
/// 0041), kept apart from the contact's record so stores from before need
/// no change.
const RECONNECT_TABLE: &str = "CREATE TABLE IF NOT EXISTS reconnect (
    curve_tag BLOB PRIMARY KEY, sealed BLOB NOT NULL);
    -- Sessions started with our fallback key, by the blind index of who
    -- started them and their base key: fallback keys aren't used up, so a
    -- first message replayed could otherwise start another (ADR 0041).
    -- Kept while the key it used (by blind index) can still open sessions.
    CREATE TABLE IF NOT EXISTS reconnect_seen (
    tag BLOB PRIMARY KEY, key_tag BLOB NOT NULL)";
/// Envelopes left on a relay to be read later (pentest F-22), by blind
/// index: the envelope's, what it counts against (a mailbox, or a contact),
/// when it was first seen, and the scope with the identity key it claims to
/// be from (NULL in rows from before that was kept). Kept as long as copies
/// are recognised ([`SEEN_SECS`]), so one that waited too long is still
/// known as such.
const LATER_TABLE: &str = "CREATE TABLE IF NOT EXISTS later (
    tag BLOB PRIMARY KEY, scope BLOB NOT NULL, first_seen INTEGER NOT NULL,
    sender BLOB);
    CREATE INDEX IF NOT EXISTS later_by_scope ON later (scope, first_seen)";
const PREV_FALLBACK_AAD: &[u8] = b"KSTD/chat/prev-fallback";
const BACKUP_AAD: &[u8] = b"KSTD/chat/backup/v1";
/// The groups part of a backup, sealed apart inside it (ADR 0045).
const BACKUP_GROUPS_AAD: &[u8] = b"KSTD/chat/backup/v1/groups";
/// What sealing adds: the nonce and the tag.
const SEAL_OVERHEAD: usize = 12 + 16;

/// Counts bytes written, to size the backup before the groups go in.
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
/// The number of a wallet's first chat identity, and of a store or backup
/// from before identities were numbered.
pub const FIRST_IDENTITY: u64 = 1;
/// Room reserved before serialising a pickle or payload, so the buffer never
/// grows: each reallocation would leave an unwiped copy of the old one. The
/// largest are a session with its skipped keys (about 30 KB) and an
/// identity with [`MAX_OPEN_INVITES`] one-time keys (about 13 KB).
const SECRET_CAPACITY: usize = 64 * 1024;

/// Pins of our relays' salts, as stored: a count, then each relay's
/// `host:port` and salt.
fn encode_pins(pins: &[(String, [u8; 32])]) -> Vec<u8> {
    let mut out = Vec::new();
    keystead_common::codec::write_len(&mut out, pins.len());
    for (endpoint, salt) in pins {
        keystead_common::codec::write_bytes(&mut out, endpoint.as_bytes());
        out.extend_from_slice(salt);
    }
    out
}

fn decode_pins(bytes: &[u8]) -> Result<Vec<(String, [u8; 32])>, MessagingError> {
    let damaged = || MessagingError::Corrupt("relay pins".into());
    let mut r = keystead_common::Reader::new(bytes);
    let count = r.len(payload::MAX_RELAYS).map_err(|_| damaged())?;
    let mut pins = Vec::with_capacity(count);
    for _ in 0..count {
        let endpoint = r.bytes(payload::MAX_RELAY_CHARS).map_err(|_| damaged())?;
        let endpoint = String::from_utf8(endpoint).map_err(|_| damaged())?;
        let salt: [u8; 32] = r.array().map_err(|_| damaged())?;
        pins.push((endpoint, salt));
    }
    r.finish().map_err(|_| damaged())?;
    Ok(pins)
}

/// A list of home relays with its version, as stored.
fn versioned_relays(version: u64, relays: &[String]) -> Vec<u8> {
    let mut out = version.to_le_bytes().to_vec();
    payload::write_relays(&mut out, relays);
    out
}

/// Associated data naming the record a sealed value belongs to.
/// What it takes to start again with a contact without an invite (ADR
/// 0041): their fallback key (with its version) and their mailbox for us;
/// and the version of our own fallback key we last told them.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ReconnectInfo {
    fallback: Option<(u64, [u8; 32])>,
    inbox: Option<[u8; 32]>,
    told: u64,
    /// When they last started again with us (0: never).
    last_again: u64,
}

// Not derived: a mailbox address lets anyone post to a conversation.
impl std::fmt::Debug for ReconnectInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconnectInfo")
            .field("fallback", &self.fallback.map(|(v, _)| v))
            .field("inbox", &self.inbox.is_some())
            .field("told", &self.told)
            .field("last_again", &self.last_again)
            .finish()
    }
}

impl ReconnectInfo {
    const LEN: usize = 1 + 8 + 32 + 1 + 32 + 8 + 8;

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::LEN);
        let (version, key) = self.fallback.unwrap_or((0, [0; 32]));
        out.push(u8::from(self.fallback.is_some()));
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&key);
        out.push(u8::from(self.inbox.is_some()));
        out.extend_from_slice(&self.inbox.unwrap_or([0; 32]));
        out.extend_from_slice(&self.told.to_le_bytes());
        out.extend_from_slice(&self.last_again.to_le_bytes());
        out
    }

    fn decode(plain: &[u8]) -> Result<Self, MessagingError> {
        // The record from before `last_again` (M5a) reads as never.
        let mut padded;
        let plain = if plain.len() == Self::LEN - 8 {
            padded = plain.to_vec();
            padded.extend_from_slice(&[0; 8]);
            padded.as_slice()
        } else {
            plain
        };
        if plain.len() != Self::LEN || plain[0] > 1 || plain[41] > 1 {
            return Err(MessagingError::Corrupt("reconnect".into()));
        }
        Ok(ReconnectInfo {
            fallback: (plain[0] == 1)
                .then(|| -> Result<_, MessagingError> {
                    Ok((u64_at(plain, 1)?, array32(&plain[9..41])?))
                })
                .transpose()?,
            told: u64_at(plain, 74)?,
            last_again: u64_at(plain, 82)?,
            inbox: (plain[41] == 1)
                .then(|| array32(&plain[42..74]))
                .transpose()?,
        })
    }
}

fn record_aad(kind: &str, id: &[u8]) -> Vec<u8> {
    let mut aad = format!("KSTD/chat/{kind}/").into_bytes();
    aad.extend_from_slice(id);
    aad
}

fn array32(bytes: &[u8]) -> Result<[u8; 32], MessagingError> {
    <[u8; 32]>::try_from(bytes).map_err(|_| MessagingError::Corrupt("bad key length".into()))
}

fn int(value: u64) -> i64 {
    // Unix seconds are far below i64::MAX.
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, MessagingError> {
    let slice = bytes
        .get(at..at + 8)
        .ok_or_else(|| MessagingError::Corrupt("short record".into()))?;
    let mut out = [0u8; 8];
    out.copy_from_slice(slice);
    Ok(u64::from_le_bytes(out))
}

fn secret_json<T: serde::Serialize>(
    value: &T,
    what: &str,
) -> Result<Zeroizing<Vec<u8>>, MessagingError> {
    let mut out = Zeroizing::new(Vec::with_capacity(SECRET_CAPACITY));
    serde_json::to_writer(&mut *out, value).map_err(|_| MessagingError::Corrupt(what.into()))?;
    Ok(out)
}

fn payload_bytes(payload: &Payload) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(SECRET_CAPACITY));
    payload.encode(&mut out);
    out
}

/// SQLite reports a store held by another connection as busy or locked.
fn in_use(error: rusqlite::Error) -> MessagingError {
    if matches!(&error, rusqlite::Error::SqliteFailure(e, _)
        if matches!(e.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
    {
        MessagingError::InUse
    } else {
        MessagingError::Db(error)
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// The draft a build writes, under a name of its own: removed if the build
/// fails before the store is in place. Only this build's own file, never
/// handed out as a store, is ever removed: a new identity no one has seen,
/// or a copy of a backup that still exists.
struct Draft {
    path: PathBuf,
}

impl Drop for Draft {
    fn drop(&mut self) {
        for file in [
            with_suffix(&self.path, "-wal"),
            with_suffix(&self.path, "-journal"),
        ] {
            let _ = std::fs::remove_file(file);
        }
        // Once placed, this only removes the draft's second name; the store
        // itself stays at its path.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Makes a finished move survive a crash: on Unix the directory entry is
/// flushed. (NTFS journals its metadata, and Windows can't open a directory
/// to flush it this way.)
fn sync_parent(path: &Path) -> Result<(), MessagingError> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Opens the database file, creating it only when `create` (and only if it
/// does not exist), and takes an exclusive lock on it: two `Chat`s on one
/// store would each advance their own copy of a session, and saving a stale
/// one would make Olm reuse a message key.
fn connect(path: &Path, create: bool) -> Result<Connection, MessagingError> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        if path.exists() {
            return Err(MessagingError::Exists);
        }
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    // secure_delete: freed pages (old sessions, used keys) are overwritten,
    // so a later leak of the store key doesn't bring back old ratchet
    // states. EXCLUSIVE before WAL: no shared-memory index, and the lock
    // is held until the connection closes.
    db.execute_batch(
        "PRAGMA locking_mode = EXCLUSIVE;
         PRAGMA secure_delete = ON;",
    )
    .map_err(in_use)?;
    db.execute_batch("PRAGMA journal_mode = WAL;")
        .map_err(in_use)?;
    // Take the lock now with a write, so a second opener fails here.
    db.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
        .map_err(in_use)?;
    Ok(db)
}

impl Chat {
    /// Creates a chat store with a new identity. `store_key` comes from the
    /// wallet's keystore, so chat locks and unlocks with the wallet. Refuses
    /// if anything exists at `path`: an identity is never replaced.
    pub fn create(path: &Path, store_key: &[u8; 32]) -> Result<Self, MessagingError> {
        Self::create_numbered(path, store_key, FIRST_IDENTITY)
    }

    /// [`Self::create`], for the wallet's `identity_number`th chat identity
    /// (see [`Self::identity_number`]): one started fresh in place of
    /// another takes a higher number than any backup of the wallet's found.
    pub fn create_numbered(
        path: &Path,
        store_key: &[u8; 32],
        identity_number: u64,
    ) -> Result<Self, MessagingError> {
        Self::build(
            path,
            store_key,
            Account::new(),
            identity_number,
            "",
            &(0, Vec::new()),
            &[],
            None,
            &[],
        )
    }

    /// Builds a new store beside `path`, under a name no other attempt uses,
    /// and puts it in place only once it is complete, so a failure (a
    /// damaged backup, a full disk) leaves nothing at `path` and can simply
    /// be tried again. Nothing at `path` is ever replaced: a store (or its
    /// log) already there is refused.
    ///
    /// The store is put in place with a hard link, which never replaces an
    /// existing file; drives without hard links (FAT32, exFAT) are refused
    /// with an error. If the store can't be opened once in place (it is
    /// complete), `create` and `restore` report that error, and a retry
    /// reports [`MessagingError::Exists`]: the app should then [`Self::open`]
    /// it.
    #[allow(clippy::too_many_arguments)]
    fn build(
        path: &Path,
        store_key: &[u8; 32],
        account: Account,
        identity_number: u64,
        own_name: &str,
        own_relays: &(u64, Vec<String>),
        contacts: &[BackupContact],
        own_fallback: Option<(u64, [u8; 32], u64)>,
        groups: &[group::BackupGroup],
    ) -> Result<Self, MessagingError> {
        // A log without its store would be replayed into the new one.
        for existing in [
            path.to_path_buf(),
            with_suffix(path, "-wal"),
            with_suffix(path, "-journal"),
        ] {
            if existing.exists() {
                return Err(MessagingError::Exists);
            }
        }
        let draft = Draft {
            path: with_suffix(path, &format!(".new.{}", hex::encode(seal::random16()?))),
        };
        {
            let chat = Chat {
                db: connect(&draft.path, true)?,
                keys: StoreKeys::new(store_key),
                account,
            };
            let tx = chat.db.unchecked_transaction()?;
            chat.init(own_name, own_relays.0, &own_relays.1)?;
            chat.db.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('identity_number', ?1)",
                params![identity_number.to_le_bytes().to_vec()],
            )?;
            if let Some((version, key, made)) = own_fallback {
                chat.set_own_fallback(version, &key, made)?;
            }
            for c in contacts {
                let record = ContactRecord {
                    id: 0,
                    curve_tag: chat.keys.tag("curve", &c.curve),
                    curve: c.curve,
                    ed25519: c.ed25519,
                    added: c.added,
                    confirmed: c.confirmed,
                };
                let id = chat.insert_contact(&record, &c.name)?;
                let record = ContactRecord { id, ..record };
                if !c.relays.1.is_empty() {
                    chat.store_contact_relays(&record, c.relays.0, &c.relays.1)?;
                }
                if c.reconnect != ReconnectInfo::default() {
                    chat.save_reconnect(&record.curve_tag, &c.reconnect)?;
                }
                if let Some(inbox) = &c.reconnect.inbox {
                    let (version, relays, addresses) = &c.inbox_book;
                    chat.learn_book(inbox, *version, relays, addresses)?;
                }
            }
            chat.restore_groups(groups)?;
            tx.commit()?;
            // A plain journal again, so the finished store is one file.
            // SQLite answers with the mode it is in rather than failing.
            let mode: String = chat
                .db
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("delete") {
                return Err(MessagingError::Corrupt("could not finish the store".into()));
            }
        }
        if with_suffix(&draft.path, "-wal").exists() {
            return Err(MessagingError::Corrupt("could not finish the store".into()));
        }
        // A link, unlike a rename, never replaces an existing file: a store
        // that appeared at `path` meanwhile is kept, and this one refused.
        match std::fs::hard_link(&draft.path, path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(MessagingError::Exists)
            }
            Err(e) => return Err(e.into()),
        }
        sync_parent(path)?;
        drop(draft);
        Self::open(path, store_key)
    }

    /// Opens an existing chat store. Never creates one: a missing file, a
    /// locked one or any storage error comes back as such, never as "no
    /// identity".
    pub fn open(path: &Path, store_key: &[u8; 32]) -> Result<Self, MessagingError> {
        let db = connect(path, false)?;
        let keys = StoreKeys::new(store_key);
        let schema: Vec<u8> = db
            .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| MessagingError::Corrupt("no chat schema".into()))?;
        if schema != [SCHEMA] {
            return Err(MessagingError::Corrupt("unknown chat schema".into()));
        }
        let sealed: Vec<u8> = db
            .query_row("SELECT value FROM meta WHERE key = 'account'", [], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| MessagingError::Corrupt("no chat identity".into()))?;
        let pickle = seal::open(&keys.seal, ACCOUNT_AAD, &sealed)?;
        let pickle: AccountPickle = serde_json::from_slice(&pickle)
            .map_err(|_| MessagingError::Corrupt("identity".into()))?;
        // Stores from before ADR 0041 (and 0044) gain the tables on first
        // opening.
        db.execute_batch(RECONNECT_TABLE)?;
        db.execute_batch(group::GROUP_TABLES)?;
        // And, from the pentest's fixes, the envelopes left to read later
        // (F-22) and the outbox's mark for control messages (F-25): entries
        // already queued count as messages, as they did.
        db.execute_batch(LATER_TABLE)?;
        let marked: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('outbox') WHERE name = 'control')",
            [],
            |row| row.get(0),
        )?;
        if !marked {
            db.execute_batch("ALTER TABLE outbox ADD COLUMN control INTEGER NOT NULL DEFAULT 0")?;
        }
        // Where mailboxes are on each relay (ADR 0086 item 12): added below,
        // once the store is open.
        let books: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'mailbox_book')",
            [],
            |row| row.get(0),
        )?;
        // Who each envelope left for later claims to be from (review of
        // F-22); rows from before count against their mailbox only.
        let by_sender: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('later') WHERE name = 'sender')",
            [],
            |row| row.get(0),
        )?;
        if !by_sender {
            db.execute_batch("ALTER TABLE later ADD COLUMN sender BLOB")?;
        }
        let chat = Chat {
            db,
            keys,
            account: Account::from_pickle(pickle),
        };
        if books {
            // Each table on its own, so one from an earlier draft of this
            // layout (some tables there, some not) is completed.
            chat.db.execute_batch(BOOK_TABLES)?;
        } else {
            // A store from before: every mailbox was named by its one
            // address on our relays, so each is fetched at its handle there,
            // and every session speaks the older form to its contact, until
            // it offers its addresses and the contact answers in kind
            // (`Self::announce_if_due`). All at once, or not.
            let tx = chat.db.unchecked_transaction()?;
            chat.db.execute_batch(BOOK_TABLES)?;
            for relay in chat.relays()? {
                let relay = chat.keys.tag("relay", relay.as_bytes()).to_vec();
                for table in [
                    "SELECT mailbox_tag FROM sessions",
                    "SELECT mailbox_tag FROM invites",
                    "SELECT inbox_tag FROM groups",
                ] {
                    chat.db.execute(
                        &format!(
                            "INSERT OR IGNORE INTO exposed_on (tag, relay, until)
                             SELECT t.*, ?1, ?2 FROM ({table}) t"
                        ),
                        params![relay, i64::MAX],
                    )?;
                }
            }
            for mut record in chat.session_records("1 = 1", &0)? {
                record.legacy = true;
                record.offered = false;
                chat.save_record(&record)?;
            }
            tx.commit()?;
        }
        chat.checkpoint();
        Ok(chat)
    }

    /// The tables, the schema mark, the identity, our name and our home
    /// relays. The caller holds the transaction.
    fn init(
        &self,
        own_name: &str,
        own_relays_version: u64,
        own_relays: &[String],
    ) -> Result<(), MessagingError> {
        if own_name.chars().count() > payload::MAX_NAME_CHARS {
            return Err(MessagingError::TooLong);
        }
        if !payload::valid_relays(own_relays) {
            return Err(MessagingError::BadRelays);
        }
        self.db.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
             -- Our invites, by the blind index of the one-time key each one
             -- carries and of the address of the mailbox its first message
             -- comes to (whose key is sealed in the record). A first
             -- message is accepted only for an invite here that is unused and
             -- unexpired, so a one-time key restored from an old backup, or an
             -- old first message replayed, starts nothing. `expires` is kept
             -- in the clear too, for pruning.
             CREATE TABLE invites (
                 tag BLOB PRIMARY KEY, mailbox_tag BLOB NOT NULL UNIQUE,
                 sealed BLOB NOT NULL, expires INTEGER NOT NULL,
                 used INTEGER NOT NULL DEFAULT 0);
             -- Invites we accepted, with the first message we made, so
             -- accepting the same one twice sends the same message.
             CREATE TABLE accepted (
                 tag BLOB PRIMARY KEY, sealed BLOB NOT NULL,
                 expires INTEGER NOT NULL);
             CREATE TABLE contacts (
                 id INTEGER PRIMARY KEY, curve_tag BLOB NOT NULL UNIQUE,
                 record BLOB NOT NULL, name BLOB NOT NULL, relays BLOB NOT NULL);
             -- Each session by the blind index of our mailbox's address,
             -- and of theirs once known: no two sessions send to one
             -- mailbox (a peer naming someone else's would have us fill it).
             CREATE TABLE sessions (
                 id INTEGER PRIMARY KEY, contact INTEGER NOT NULL,
                 mailbox_tag BLOB NOT NULL UNIQUE, out_tag BLOB UNIQUE,
                 record BLOB NOT NULL, session BLOB NOT NULL);
             -- Envelopes to post, each sealed with the address it goes to.
             -- Not ready: on a session still waiting for their welcome (the
             -- address isn't known yet). Removed once posted. `control`:
             -- about a group, capped apart from messages.
             CREATE TABLE outbox (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, tag BLOB NOT NULL UNIQUE,
                 session INTEGER NOT NULL, contact INTEGER NOT NULL,
                 ready INTEGER NOT NULL, sealed BLOB NOT NULL,
                 control INTEGER NOT NULL DEFAULT 0);
             CREATE INDEX outbox_by_session ON outbox (session);
             -- Envelopes read, by blind index, so a copy is known as one.
             CREATE TABLE seen (tag BLOB PRIMARY KEY, expires INTEGER NOT NULL);
             CREATE INDEX sessions_by_contact ON sessions (contact);
             CREATE TABLE messages (
                 id INTEGER PRIMARY KEY, contact INTEGER NOT NULL,
                 tag BLOB NOT NULL UNIQUE, body BLOB NOT NULL);
             CREATE INDEX messages_by_contact ON messages (contact, id);",
        )?;
        self.db.execute_batch(RECONNECT_TABLE)?;
        self.db.execute_batch(group::GROUP_TABLES)?;
        self.db.execute_batch(LATER_TABLE)?;
        self.db.execute_batch(BOOK_TABLES)?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
            params![vec![SCHEMA]],
        )?;
        let pickle = secret_json(&self.account.pickle(), "identity")?;
        let sealed = seal::seal(&self.keys.seal, ACCOUNT_AAD, &pickle)?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('account', ?1)",
            params![sealed],
        )?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('name', ?1)",
            params![seal::seal(
                &self.keys.seal,
                OWN_NAME_AAD,
                own_name.as_bytes()
            )?],
        )?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('relays', ?1)",
            params![seal::seal(
                &self.keys.seal,
                OWN_RELAYS_AAD,
                &versioned_relays(own_relays_version, own_relays)
            )?],
        )?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('relay_pins', ?1)",
            params![seal::seal(
                &self.keys.seal,
                RELAY_PINS_AAD,
                &encode_pins(&[])
            )?],
        )?;
        Ok(())
    }

    fn save_account(&self, account: &Account) -> Result<(), MessagingError> {
        let pickle = secret_json(&account.pickle(), "identity")?;
        let sealed = seal::seal(&self.keys.seal, ACCOUNT_AAD, &pickle)?;
        let updated = self.db.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'account'",
            params![sealed],
        )?;
        if updated != 1 {
            return Err(MessagingError::Corrupt("no chat identity".into()));
        }
        Ok(())
    }

    /// Folds the write-ahead log back into the file, so superseded secrets
    /// don't linger in it. Best effort: a failure leaves the log for later.
    fn checkpoint(&self) {
        let _ = self
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    /// Our signing key: the identity others see.
    pub fn ed25519(&self) -> [u8; 32] {
        *self.account.ed25519_key().as_bytes()
    }

    /// Our session identity key.
    pub fn curve25519(&self) -> [u8; 32] {
        self.account.curve25519_key().to_bytes()
    }

    /// The name we give ourselves, sent with each new conversation.
    pub fn name(&self) -> Result<String, MessagingError> {
        let sealed: Vec<u8> =
            self.db
                .query_row("SELECT value FROM meta WHERE key = 'name'", [], |row| {
                    row.get(0)
                })?;
        let name = seal::open(&self.keys.seal, OWN_NAME_AAD, &sealed)?;
        String::from_utf8(name.to_vec()).map_err(|_| MessagingError::Corrupt("name".into()))
    }

    pub fn set_name(&self, name: &str) -> Result<(), MessagingError> {
        if name.chars().count() > payload::MAX_NAME_CHARS {
            return Err(MessagingError::TooLong);
        }
        self.db.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'name'",
            params![seal::seal(&self.keys.seal, OWN_NAME_AAD, name.as_bytes())?],
        )?;
        Ok(())
    }

    /// Makes an invite, valid until `now + valid_secs`. Expired invites are
    /// pruned first; at most [`MAX_OPEN_INVITES`] are open at once.
    pub fn new_invite(&mut self, now: u64, valid_secs: u64) -> Result<Invite, MessagingError> {
        self.prune(now)?;
        let open: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM invites WHERE used = 0 AND expires > ?1",
            params![int(now)],
            |row| row.get(0),
        )?;
        if open >= MAX_OPEN_INVITES {
            return Err(MessagingError::TooManyInvites);
        }
        let one_time_key = *self
            .account
            .generate_one_time_keys(1)
            .created
            .first()
            .ok_or_else(|| MessagingError::Corrupt("no one-time key made".into()))?;
        self.account.mark_keys_as_published();
        let result = self.record_invite(one_time_key, now, valid_secs);
        if result.is_err() {
            // Not saved anywhere, so it must not linger in the identity.
            self.account.remove_one_time_key(one_time_key);
        }
        result
    }

    fn record_invite(
        &self,
        one_time_key: Curve25519PublicKey,
        now: u64,
        valid_secs: u64,
    ) -> Result<Invite, MessagingError> {
        let one_time_key = one_time_key.to_bytes();
        let key = seal::new_mailbox_key()?;
        // Its address on each of our relays that is pinned (ADR 0086 item
        // 12); the others are named once they are. None pinned yet:
        // nowhere to name it.
        let (relays, addresses) = self.naming(&key)?;
        if relays.is_empty() {
            return Err(MessagingError::RelaysNotReady);
        }
        let mut invite = Invite {
            curve25519: self.curve25519(),
            ed25519: self.ed25519(),
            one_time_key,
            mailbox: seal::mailbox_address(&key),
            relays,
            addresses,
            expires: now.saturating_add(valid_secs),
            signature: [0; 64],
        };
        invite.signature = self
            .account
            .sign(invite.signed_message().as_slice())
            .to_bytes();
        let tag = self.keys.tag("invite", &one_time_key);
        let mailbox_tag = self.keys.tag("inbox", &invite.mailbox);
        let mut record = Zeroizing::new(Vec::with_capacity(72));
        record.extend_from_slice(&one_time_key);
        record.extend_from_slice(key.as_slice());
        record.extend_from_slice(&invite.expires.to_le_bytes());
        let sealed = seal::seal(&self.keys.seal, &record_aad("invite", &tag), &record)?;
        let tx = self.db.unchecked_transaction()?;
        self.db.execute(
            "INSERT INTO invites (tag, mailbox_tag, sealed, expires) VALUES (?1, ?2, ?3, ?4)",
            params![
                tag.to_vec(),
                mailbox_tag.to_vec(),
                sealed,
                int(invite.expires)
            ],
        )?;
        self.save_account(&self.account)?;
        tx.commit()?;
        Ok(invite)
    }

    /// One of our invites: its one-time key, mailbox key and expiry.
    fn open_invite(&self, tag: &[u8], sealed: &[u8]) -> Result<OpenInvite, MessagingError> {
        let plain = seal::open(&self.keys.seal, &record_aad("invite", tag), sealed)?;
        if plain.len() != 72 {
            return Err(MessagingError::Corrupt("invite".into()));
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&plain[32..64]);
        Ok(OpenInvite {
            one_time_key: array32(&plain[..32])?,
            key,
            expires: u64_at(&plain, 64)?,
        })
    }

    /// Drops what has run out:
    /// - expired invites, with their one-time keys (so they can't pile up,
    ///   or reach a backup);
    /// - the first messages kept for invites we accepted that have expired;
    /// - cancelled sessions, once another session with that contact works
    ///   and they have been idle for [`IDLE_SECS`] (with what of theirs was
    ///   waiting in the outbox);
    /// - envelopes remembered as read, after [`SEEN_SECS`].
    ///
    /// Pending sessions are never dropped by time: an answer may be on its
    /// way.
    /// Run by [`Self::new_invite`]; the app may run it any time.
    pub fn prune(&mut self, now: u64) -> Result<(), MessagingError> {
        let expired: Vec<(Vec<u8>, Vec<u8>)> = {
            let mut stmt = self
                .db
                .prepare("SELECT tag, sealed FROM invites WHERE used = 0 AND expires <= ?1")?;
            let rows = stmt.query_map(params![int(now)], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let sessions = self.session_records("1 = 1", &0)?;
        let done: Vec<i64> = sessions
            .iter()
            .filter(|s| {
                s.cancelled
                    && s.active.saturating_add(IDLE_SECS) <= now
                    && sessions.iter().any(|o| o.contact == s.contact && o.proven)
            })
            .map(|s| s.id)
            .collect();
        // On a copy, kept only once the database agrees.
        let mut account = Account::from_pickle(self.account.pickle());
        for (tag, sealed) in &expired {
            // A row that won't open is deleted below all the same; one
            // damaged row must not stop invites for good.
            if let Ok(invite) = self.open_invite(tag, sealed) {
                account.remove_one_time_key(Curve25519PublicKey::from_bytes(invite.one_time_key));
            }
        }
        let tx = self.db.unchecked_transaction()?;
        self.db.execute(
            "DELETE FROM exposed_on WHERE tag IN
                 (SELECT mailbox_tag FROM invites WHERE expires <= ?1)",
            params![int(now)],
        )?;
        self.db
            .execute("DELETE FROM invites WHERE expires <= ?1", params![int(now)])?;
        self.db.execute(
            "DELETE FROM accepted WHERE expires <= ?1",
            params![int(now)],
        )?;
        self.db
            .execute("DELETE FROM seen WHERE expires <= ?1", params![int(now)])?;
        self.db.execute(
            "DELETE FROM exposed_on WHERE until <= ?1",
            params![int(now)],
        )?;
        self.db.execute(
            "DELETE FROM later WHERE first_seen <= ?1",
            params![int(now.saturating_sub(SEEN_SECS))],
        )?;

        for id in done {
            self.delete_session(id)?;
        }
        if !expired.is_empty() {
            self.save_account(&account)?;
        }
        tx.commit()?;
        self.account = account;
        Ok(())
    }

    /// Sets aside the sessions with a contact that are still waiting for
    /// their first answer (codes of theirs we accepted that seem to have gone
    /// nowhere), so a new code can be used. They are no longer counted or
    /// sent on, but are still read: an answer may have been on its way, and
    /// the other side may already be sending on one. Returns how many.
    pub fn cancel_pending(&mut self, contact: i64) -> Result<usize, MessagingError> {
        if self.load_contact("id = ?1", &contact)?.is_none() {
            return Err(MessagingError::NoContact);
        }
        let mut pending: Vec<SessionRecord> = self
            .session_records("s.contact = ?1", &contact)?
            .into_iter()
            .filter(|s| s.is_pending())
            .collect();
        let tx = self.db.unchecked_transaction()?;
        for record in &mut pending {
            record.cancelled = true;
            self.save_record(record)?;
        }
        tx.commit()?;
        Ok(pending.len())
    }

    /// Deletes a session, and what in the outbox was waiting for its
    /// welcome (it can never go now). What was ready stays: it needs no
    /// session, and the other side may still read it. The caller holds the
    /// transaction.
    fn delete_session(&self, id: i64) -> Result<(), MessagingError> {
        // Its mailbox is no longer read anywhere, at its handle either.
        self.db.execute(
            "DELETE FROM exposed_on WHERE tag IN
                 (SELECT mailbox_tag FROM sessions WHERE id = ?1)",
            params![id],
        )?;
        self.db
            .execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        self.db.execute(
            "DELETE FROM outbox WHERE session = ?1 AND ready = 0",
            params![id],
        )?;
        Ok(())
    }

    /// Whether one of our sessions already sends to `address`.
    fn out_taken(&self, address: &[u8; 32]) -> Result<bool, MessagingError> {
        let tag = self.keys.tag("outbox-address", address).to_vec();
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE out_tag = ?1)",
            params![tag],
            |row| row.get(0),
        )?)
    }

    /// Notes the mailbox a session sends to. The caller holds the
    /// transaction.
    fn set_out_tag(&self, session: i64, address: &[u8; 32]) -> Result<(), MessagingError> {
        let tag = self.keys.tag("outbox-address", address).to_vec();
        self.db.execute(
            "UPDATE sessions SET out_tag = ?1 WHERE id = ?2",
            params![tag, session],
        )?;
        Ok(())
    }

    /// Re-seals a session's record (not its Olm state).
    fn save_record(&self, record: &SessionRecord) -> Result<(), MessagingError> {
        self.db.execute(
            "UPDATE sessions SET record = ?1 WHERE id = ?2",
            params![
                seal::seal(
                    &self.keys.seal,
                    &record.aad("session-record"),
                    &record.encode()
                )?,
                record.id
            ],
        )?;
        Ok(())
    }

    /// Accepts someone's invite: they become a contact (unconfirmed until
    /// they answer), and the first message, which tells them who we are and
    /// where to answer, goes into the outbox (and is returned) for their
    /// invite's mailbox. Accepting the same invite again queues the same
    /// first message again, as long as its session is still here; otherwise
    /// it is made afresh.
    pub fn accept_invite(
        &mut self,
        invite: &Invite,
        now: u64,
    ) -> Result<(i64, Outgoing), MessagingError> {
        invite.verify(now)?;
        if invite.curve25519 == self.curve25519() {
            return Err(MessagingError::OwnInvite);
        }
        // An invite naming one of our own mailboxes would send our first
        // message back to us.
        if self.is_ours(&invite.mailbox)? {
            return Err(MessagingError::BadInvite);
        }
        for address in &invite.addresses {
            if self.is_our_address(address)? {
                return Err(MessagingError::BadInvite);
            }
        }
        // An older wallet's invite (one address on every relay) can read
        // only the older form, which isn't spoken since the public testnet
        // (ADR 0086 item 12).
        if invite.addresses.is_empty() {
            return Err(MessagingError::OldInvite);
        }
        // The same invite: every field it signs, so a copy re-signed by
        // someone else is a different one.
        let accepted_tag = self.keys.tag("accepted", &invite.signed_message());
        if let Some(earlier) = self.earlier_acceptance(invite, &accepted_tag)? {
            return Ok(earlier);
        }
        let mut session = self
            .account
            .create_outbound_session(
                SessionConfig::version_1(),
                Curve25519PublicKey::from_bytes(invite.curve25519),
                Curve25519PublicKey::from_bytes(invite.one_time_key),
            )
            .map_err(|_| MessagingError::BadInvite)?;
        // Our mailbox for this session, by a key only we hold. Theirs comes
        // with their welcome; until then, what we send on it waits.
        let in_key = seal::new_mailbox_key()?;
        let in_address = seal::mailbox_address(&in_key);
        let ed25519 = self.ed25519();
        let relays_version = self.own_relays()?.0;
        // Our relays that are pinned, and the mailbox's address on each.
        let (relays, addresses) = self.naming(&in_key)?;
        if relays.is_empty() {
            return Err(MessagingError::RelaysNotReady);
        }
        let hello = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: Body::Hello {
                ed25519,
                signature: self
                    .account
                    .sign(invite::hello_message(&self.curve25519(), &ed25519))
                    .to_bytes(),
                name: self.name()?,
                inviter_ed25519: invite.ed25519,
                inbox: in_address,
                relays_version,
                relays: relays.clone(),
                addresses,
            },
        };
        let envelope = encrypt(&mut session, &hello)?;
        let tx = self.db.unchecked_transaction()?;
        // An invite carries no name; theirs comes with their answer.
        let contact = self.upsert_contact(&invite.curve25519, &invite.ed25519, "", false, now)?;
        self.relays_from_invite(&contact, &invite.relays)?;
        let session_id = self.add_session(
            &contact,
            &in_key,
            None,
            &invite.ed25519,
            &session,
            false,
            false,
            now,
        )?;
        // The first message goes where the invite says, on the invite's
        // relays (their home relays may change later; this mailbox stays).
        let targets = invite_targets(invite);
        let id = self.queue(
            session_id,
            contact.id,
            Some(&invite.mailbox),
            Some(&targets),
            &envelope,
            Queue::Setup,
        )?;
        // Kept, with its place in the outbox, for a second scan.
        let mut kept = Zeroizing::new(invite.mailbox.to_vec());
        kept.extend_from_slice(&in_address);
        kept.extend_from_slice(&id.to_le_bytes());
        kept.extend_from_slice(&envelope);
        let sealed = seal::seal(
            &self.keys.seal,
            &record_aad("accepted", &accepted_tag),
            &kept,
        )?;
        self.db.execute(
            "DELETE FROM accepted WHERE tag = ?1",
            params![accepted_tag.to_vec()],
        )?;
        self.db.execute(
            "INSERT INTO accepted (tag, sealed, expires) VALUES (?1, ?2, ?3)",
            params![accepted_tag.to_vec(), sealed, int(invite.expires)],
        )?;
        tx.commit()?;
        Ok((
            contact.id,
            self.outgoing(id, contact.id, &invite.mailbox, Some(&targets), envelope)?,
        ))
    }

    /// The first message made when `invite` was accepted before, if its
    /// session is still here for that same signing key. Not queued again:
    /// it is still in the outbox (same ID) or a relay already holds it.
    fn earlier_acceptance(
        &self,
        invite: &Invite,
        accepted_tag: &[u8; 32],
    ) -> Result<Option<(i64, Outgoing)>, MessagingError> {
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT sealed FROM accepted WHERE tag = ?1",
                params![accepted_tag.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plain = seal::open(
            &self.keys.seal,
            &record_aad("accepted", accepted_tag),
            &sealed,
        )?;
        if plain.len() < 72 {
            return Err(MessagingError::Corrupt("accepted invite".into()));
        }
        let session_tag = self.keys.tag("inbox", &plain[32..64]).to_vec();
        let Some(session) = self
            .session_records("s.mailbox_tag = ?1", &session_tag)?
            .pop()
        else {
            return Ok(None);
        };
        if session.ed25519 != invite.ed25519 {
            return Ok(None);
        }
        let mailbox = array32(&plain[..32])?;
        let id = i64::try_from(u64_at(&plain, 64)?)
            .map_err(|_| MessagingError::Corrupt("accepted invite".into()))?;
        let envelope = plain[72..].to_vec();
        Ok(Some((
            session.contact,
            self.outgoing(
                id,
                session.contact,
                &mailbox,
                Some(&invite_targets(invite)),
                envelope,
            )?,
        )))
    }

    /// The keys of our mailboxes: every session's, then every open
    /// invite's, then every group's. Secret: they never leave this crate.
    fn inbox_keys(&self, now: u64) -> Result<Vec<InboxKey>, MessagingError> {
        let mut out: Vec<InboxKey> = self
            .session_records("1 = 1", &0)?
            .iter()
            .map(|s| InboxKey::plain(Zeroizing::new(s.in_key)))
            .collect();
        let mut stmt = self
            .db
            .prepare("SELECT tag, sealed FROM invites WHERE used = 0 AND expires > ?1")?;
        let rows = stmt.query_map(params![int(now)], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (tag, sealed) = row?;
            out.push(InboxKey::plain(self.open_invite(&tag, &sealed)?.key));
        }
        // Last: what comes to a group's mailbox may need a roster that
        // comes on a contact's session.
        out.extend(self.group_inbox_keys(now)?);
        Ok(out)
    }

    /// The handles of our mailboxes (what [`Self::receive`] takes): every
    /// session's, then every open invite's, then every group's. The app
    /// should read what they hold in this order, so messages already on
    /// their way are read before a first message adds a session (which may
    /// drop an idle one).
    pub fn inboxes(&self, now: u64) -> Result<Vec<[u8; 32]>, MessagingError> {
        Ok(self
            .inbox_keys(now)?
            .iter()
            .map(|k| seal::mailbox_address(&k.key))
            .collect())
    }

    /// Our mailboxes on one connection to one relay, in the order of
    /// [`Self::inboxes`]: each one's address on that relay (its key there
    /// comes from the relay's `salt`, ADR 0086 item 12) with our proof, a
    /// signature over the `salt` and the connection's `challenge` (ADR
    /// 0038). On `relay` (its `host:port`), a mailbox an older wallet's
    /// contact posts to at its handle is fetched there too, only while it
    /// is named there; a group's mailbox at the address it had before
    /// someone left, for 48 hours. The sync engine fetches and
    /// acknowledges with these; the keys stay here.
    pub fn inbox_proofs(
        &self,
        relay: &str,
        salt: &[u8; 32],
        challenge: &[u8; 32],
        now: u64,
    ) -> Result<Vec<InboxProof>, MessagingError> {
        let exposed: std::collections::BTreeSet<Vec<u8>> = {
            let mut stmt = self
                .db
                .prepare("SELECT tag FROM exposed_on WHERE relay = ?1 AND until > ?2")?;
            let rows = stmt.query_map(
                params![self.keys.tag("relay", relay.as_bytes()).to_vec(), int(now)],
                |row| row.get(0),
            )?;
            rows.collect::<Result<_, _>>()?
        };
        let mut out = Vec::new();
        for k in self.inbox_keys(now)? {
            let handle = seal::mailbox_address(&k.key);
            for from in &k.from {
                let on_relay = seal::mailbox_key_on_relay(from, salt);
                out.push(InboxProof {
                    mailbox: handle,
                    address: seal::mailbox_address(&on_relay),
                    proof: seal::mailbox_proof(&on_relay, salt, challenge),
                });
            }
            if exposed.contains(self.keys.tag("inbox", &handle).as_slice()) {
                out.push(InboxProof {
                    mailbox: handle,
                    address: handle,
                    proof: seal::mailbox_proof(&k.key, salt, challenge),
                });
            }
        }
        Ok(out)
    }

    /// Our mailbox `handle` may be posted to at its handle on `relays` (an
    /// older wallet's contact was told those relays): fetched there until
    /// `until`, or later if it already was. The caller holds the
    /// transaction, or this stands alone.
    pub(crate) fn expose_on(
        &self,
        handle: &[u8; 32],
        relays: &[String],
        until: u64,
    ) -> Result<(), MessagingError> {
        let tag = self.keys.tag("inbox", handle).to_vec();
        for relay in relays {
            self.db.execute(
                "INSERT INTO exposed_on (tag, relay, until) VALUES (?1, ?2, ?3)
                 ON CONFLICT (tag, relay) DO UPDATE SET until = MAX(until, excluded.until)",
                params![
                    tag,
                    self.keys.tag("relay", relay.as_bytes()).to_vec(),
                    int(until)
                ],
            )?;
        }
        Ok(())
    }

    /// [`Self::expose_on`] until `until`, only where it isn't read at its
    /// handle already: a later call never puts the end further off.
    pub(crate) fn expose_once(
        &self,
        handle: &[u8; 32],
        relays: &[String],
        until: u64,
    ) -> Result<(), MessagingError> {
        let tag = self.keys.tag("inbox", handle).to_vec();
        for relay in relays {
            self.db.execute(
                "INSERT OR IGNORE INTO exposed_on (tag, relay, until) VALUES (?1, ?2, ?3)",
                params![
                    tag,
                    self.keys.tag("relay", relay.as_bytes()).to_vec(),
                    int(until)
                ],
            )?;
        }
        Ok(())
    }

    /// Our mailbox `handle` is no longer named at its handle on relays
    /// other than `keep`: read there [`HANDLE_GRACE_SECS`] more, at most,
    /// for what was posted before the contact knew.
    pub(crate) fn end_exposure(
        &self,
        handle: &[u8; 32],
        keep: &[String],
        now: u64,
    ) -> Result<(), MessagingError> {
        let tag = self.keys.tag("inbox", handle).to_vec();
        let keep: Vec<Vec<u8>> = keep
            .iter()
            .map(|r| self.keys.tag("relay", r.as_bytes()).to_vec())
            .collect();
        let rows: Vec<Vec<u8>> = {
            let mut stmt = self
                .db
                .prepare("SELECT relay FROM exposed_on WHERE tag = ?1")?;
            let rows = stmt.query_map(params![tag], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for relay in rows.into_iter().filter(|r| !keep.contains(r)) {
            self.db.execute(
                "UPDATE exposed_on SET until = MIN(until, ?3) WHERE tag = ?1 AND relay = ?2",
                params![tag, relay, int(now.saturating_add(HANDLE_GRACE_SECS))],
            )?;
        }
        Ok(())
    }

    /// Our mailbox `handle` is named to an older wallet's contact, on the
    /// relays we name now: fetched at its handle there.
    fn expose_legacy(&self, handle: &[u8; 32]) -> Result<(), MessagingError> {
        let relays = self.named_relays()?;
        self.expose_on(handle, &relays, u64::MAX)
    }

    /// Our home relays that are pinned, in order: the ones a mailbox can be
    /// named on (its key there needs the relay's salt). When some aren't
    /// pinned yet, everyone is told again once all are
    /// ([`Self::announce_if_due`]).
    pub(crate) fn named_relays(&self) -> Result<Vec<String>, MessagingError> {
        let pins: BTreeMap<String, [u8; 32]> = self.relay_pins()?.into_iter().collect();
        let own = self.relays()?;
        let named: Vec<String> = own
            .iter()
            .filter(|r| pins.contains_key(*r))
            .cloned()
            .collect();
        if named.len() < own.len() {
            self.db.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('announce_due', ?1)",
                params![vec![1u8]],
            )?;
        }
        Ok(named)
    }

    /// Where we name a mailbox now: our pinned relays, and on each the
    /// address of its key there, derived from `from` (its own key, or for
    /// a group whose mailbox moved, the key it moved to). Empty when none
    /// is pinned yet: the caller refuses then, rather than naming it in
    /// another form.
    pub(crate) fn naming(&self, from: &[u8; 32]) -> Result<Targets, MessagingError> {
        let relays = self.named_relays()?;
        let addresses = self.addresses_for(from, &relays)?;
        Ok((relays, addresses))
    }

    /// Our mailbox's address on each of `relays` (ADR 0086 item 12), each
    /// pinned: the address of its key on that relay, derived from `from`
    /// with the relay's salt. Each is remembered as ours.
    pub(crate) fn addresses_for(
        &self,
        from: &[u8; 32],
        relays: &[String],
    ) -> Result<Vec<[u8; 32]>, MessagingError> {
        let pins: BTreeMap<String, [u8; 32]> = self.relay_pins()?.into_iter().collect();
        let mut out = Vec::with_capacity(relays.len());
        for relay in relays {
            let salt = pins.get(relay).ok_or(MessagingError::RelaysNotReady)?;
            let address = seal::mailbox_address(&seal::mailbox_key_on_relay(from, salt));
            self.db.execute(
                "INSERT OR IGNORE INTO own_addresses (tag) VALUES (?1)",
                params![self.keys.tag("address", &address).to_vec()],
            )?;
            out.push(address);
        }
        Ok(out)
    }

    /// [`Self::addresses_for`] for a mailbox whose key is `key`.
    fn our_addresses(
        &self,
        key: &[u8; 32],
        relays: &[String],
    ) -> Result<Vec<[u8; 32]>, MessagingError> {
        self.addresses_for(key, relays)
    }

    /// Whether `address` is one of ours: a mailbox's handle, or its address
    /// on a relay.
    pub(crate) fn is_our_address(&self, address: &[u8; 32]) -> Result<bool, MessagingError> {
        let named: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM own_addresses WHERE tag = ?1)",
            params![self.keys.tag("address", address).to_vec()],
            |row| row.get(0),
        )?;
        Ok(named || self.is_ours(address)?)
    }

    /// The addresses someone names for their mailbox `handle`, checked: none
    /// is one of ours (our messages would come back to us), one a session
    /// of ours sends to, or one of another mailbox of theirs we know (we
    /// would fill someone else's mailbox).
    pub(crate) fn check_addresses(
        &self,
        handle: &[u8; 32],
        addresses: &[[u8; 32]],
    ) -> Result<(), MessagingError> {
        for address in addresses {
            if self.address_elsewhere(handle, address)?
                || self.is_our_address(address)?
                || (address != handle && self.out_taken(address)?)
            {
                return Err(MessagingError::BadMessage("mailbox already in use"));
            }
        }
        Ok(())
    }

    /// Where someone's mailbox `handle` is (ADR 0086 item 12): the relays
    /// they named for it, its address on each, and that list's version.
    /// `None` for a mailbox of an older wallet's (its handle is its address
    /// everywhere).
    fn book(&self, handle: &[u8; 32]) -> Result<Option<Book>, MessagingError> {
        let owner = self.keys.tag("book", handle);
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT sealed FROM mailbox_book WHERE owner = ?1",
                params![owner.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plain = seal::open(&self.keys.seal, &record_aad("book", &owner), &sealed)?;
        let damaged = || MessagingError::Corrupt("mailbox book".into());
        let mut r = keystead_common::Reader::new(&plain);
        let version = r.u64().map_err(|_| damaged())?;
        let relays = payload::read_relays(&mut r).map_err(|_| damaged())?;
        let addresses = payload::read_addresses(&mut r).map_err(|_| damaged())?;
        r.finish().map_err(|_| damaged())?;
        if addresses.len() != relays.len() {
            return Err(damaged());
        }
        Ok(Some((version, relays, addresses)))
    }

    /// Notes where someone's mailbox `handle` is: the relays they named and
    /// its address on each, kept unless what we have is newer (Olm reads
    /// messages in any order). Nothing for the older form (no addresses).
    /// The caller has checked the addresses ([`Self::check_addresses`]) and
    /// holds the transaction.
    pub(crate) fn learn_book(
        &self,
        handle: &[u8; 32],
        version: u64,
        relays: &[String],
        addresses: &[[u8; 32]],
    ) -> Result<(), MessagingError> {
        if addresses.is_empty() || addresses.len() != relays.len() {
            return Ok(());
        }
        if self
            .book(handle)?
            .is_some_and(|(have, _, _)| have > version)
        {
            return Ok(());
        }
        let owner = self.keys.tag("book", handle);
        let mut plain = version.to_le_bytes().to_vec();
        payload::write_relays(&mut plain, relays);
        payload::write_addresses(&mut plain, addresses);
        self.db.execute(
            "INSERT OR REPLACE INTO mailbox_book (owner, sealed) VALUES (?1, ?2)",
            params![
                owner.to_vec(),
                seal::seal(&self.keys.seal, &record_aad("book", &owner), &plain)?
            ],
        )?;
        self.note_addresses(handle, addresses)
    }

    /// Notes `addresses` as those of someone's mailbox `handle` (a
    /// contact's session, or a group member's), replacing what it had, so
    /// no other mailbox of anyone's can name one of them. The caller holds
    /// the transaction.
    pub(crate) fn note_addresses(
        &self,
        handle: &[u8; 32],
        addresses: &[[u8; 32]],
    ) -> Result<(), MessagingError> {
        let owner = self.keys.tag("book", handle);
        self.db.execute(
            "DELETE FROM book_addresses WHERE owner = ?1",
            params![owner.to_vec()],
        )?;
        for address in addresses {
            self.db.execute(
                "INSERT OR IGNORE INTO book_addresses (tag, owner) VALUES (?1, ?2)",
                params![self.keys.tag("address", address).to_vec(), owner.to_vec()],
            )?;
        }
        Ok(())
    }

    /// Whether `address` is one we know as another mailbox's than `handle`'s
    /// (a contact's session, or a group member's).
    pub(crate) fn address_elsewhere(
        &self,
        handle: &[u8; 32],
        address: &[u8; 32],
    ) -> Result<bool, MessagingError> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM book_addresses WHERE tag = ?1 AND owner != ?2)",
            params![
                self.keys.tag("address", address).to_vec(),
                self.keys.tag("book", handle).to_vec()
            ],
            |row| row.get(0),
        )?)
    }

    /// Tells every contact (and the admins of our groups) again where our
    /// mailboxes are, once all our relays are pinned, if one wasn't when we
    /// last named them (ADR 0086 item 12): they had our handle for it,
    /// which anyone who saw our key on another relay could compute; now
    /// they get the address of our key there. The sync engine runs it each
    /// round, after reading. Returns how many contacts were told.
    pub fn announce_if_due(&mut self, now: u64) -> Result<usize, MessagingError> {
        // Sessions still speaking the older form offer our addresses once:
        // a contact who updated answers in kind, and both move to them.
        self.offer_upgrades(now)?;
        let due: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'announce_due')",
            [],
            |row| row.get(0),
        )?;
        if !due {
            return Ok(0);
        }
        let own = self.relays()?;
        let pins = self.relay_pins()?;
        if own.is_empty() || !own.iter().all(|r| pins.iter().any(|(e, _)| e == r)) {
            return Ok(0);
        }
        let tx = self.db.unchecked_transaction()?;
        self.db
            .execute("DELETE FROM meta WHERE key = 'announce_due'", [])?;
        let told = self.change_relays(&own, now)?;
        tx.commit()?;
        Ok(told)
    }

    /// On each session whose contact may not have our addresses yet (one
    /// speaking the older form, or one that moved to the second form since
    /// our addresses last went), our mailbox's addresses go as a relays
    /// change of the second form (an older wallet drops it as a message it
    /// can't read). One whose outbox is full, or with nowhere to name yet,
    /// is tried next round.
    fn offer_upgrades(&mut self, now: u64) -> Result<(), MessagingError> {
        for mut record in self.session_records("1 = 1", &0)? {
            if record.offered || !record.has_out {
                continue;
            }
            let tx = self.db.unchecked_transaction()?;
            let mut session = self.load_session(&record)?;
            match self.offer_addresses(&mut record, &mut session, now) {
                Ok(()) if record.offered => {
                    if !record.legacy {
                        // They speak the second form, and have just been
                        // sent our addresses: the handle a while longer.
                        self.end_exposure(&record.handle(), &[], now)?;
                    }
                    self.save_session(&record, &session)?;
                    tx.commit()?;
                }
                Ok(()) | Err(MessagingError::OutboxFull) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Offers our mailbox's addresses on `record` (speaking the older form),
    /// sealed on `session`, and notes it. Nothing when there is nowhere to
    /// name yet. The caller holds the transaction and saves both.
    fn offer_addresses(
        &self,
        record: &mut SessionRecord,
        session: &mut Session,
        now: u64,
    ) -> Result<(), MessagingError> {
        if record.offered || !record.has_out {
            return Ok(());
        }
        let (relays, addresses) = self.naming(&record.in_key)?;
        if relays.is_empty() {
            return Ok(());
        }
        let payload = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: Body::Relays {
                version: self.own_relays()?.0,
                relays,
                addresses,
            },
        };
        let envelope = encrypt(session, &payload)?;
        self.queue(
            record.id,
            record.contact,
            Some(&record.mailbox_out),
            None,
            &envelope,
            Queue::Message,
        )?;
        record.offered = true;
        Ok(())
    }

    /// Whether `address` is one of our own mailboxes'. Someone naming one as
    /// theirs would have our messages to them land with us.
    fn is_ours(&self, address: &[u8; 32]) -> Result<bool, MessagingError> {
        let tag = self.keys.tag("inbox", address).to_vec();
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE mailbox_tag = ?1)
                 OR EXISTS (SELECT 1 FROM invites WHERE mailbox_tag = ?1)
                 OR EXISTS (SELECT 1 FROM groups WHERE inbox_tag = ?1)",
            params![tag],
            |row| row.get(0),
        )?)
    }

    /// Notes an envelope as read, so a copy is known as one. The caller
    /// holds the transaction.
    fn remember(&self, seen_tag: &[u8; 32], now: u64) -> Result<(), MessagingError> {
        self.db.execute(
            "INSERT OR IGNORE INTO seen (tag, expires) VALUES (?1, ?2)",
            params![seen_tag.to_vec(), int(now.saturating_add(SEEN_SECS))],
        )?;
        // Read at last: it no longer takes a place left for later.
        self.db.execute(
            "DELETE FROM later WHERE tag = ?1",
            params![seen_tag.to_vec()],
        )?;
        Ok(())
    }

    /// What to answer for an envelope (`seen_tag`) that can't be read yet
    /// but may be later, counted against `scope` (a mailbox, or a contact),
    /// and there against the identity key it claims to be from (`sender`):
    /// [`MessagingError::Later`], so it stays on the relay, only while
    /// fewer than [`MAX_LATER_PER_SENDER`] others from that key, and fewer
    /// than [`MAX_LATER_PER_MAILBOX`] in all, are left for `scope`, and for
    /// at most [`LATER_KEPT_SECS`] after it was first seen. Otherwise a
    /// [`MessagingError::BadMessage`], so the sync engine acknowledges it
    /// and it can't keep the mailbox full (pentest F-22). A storage error
    /// comes back as itself (the envelope stays, for next time).
    fn later(
        &self,
        scope: &[u8; 32],
        sender: &[u8; 32],
        seen_tag: &[u8; 32],
        now: u64,
    ) -> MessagingError {
        let decide = || -> Result<MessagingError, MessagingError> {
            let first_seen: Option<i64> = self
                .db
                .query_row(
                    "SELECT first_seen FROM later WHERE tag = ?1",
                    params![seen_tag.to_vec()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(first_seen) = first_seen {
                let first_seen = u64::try_from(first_seen).unwrap_or(0);
                return Ok(if now < first_seen.saturating_add(LATER_KEPT_SECS) {
                    MessagingError::Later
                } else {
                    MessagingError::BadMessage("waited too long to be read")
                });
            }
            let mut scoped_sender = scope.to_vec();
            scoped_sender.extend_from_slice(sender);
            let sender = self.keys.tag("later-sender", &scoped_sender).to_vec();
            let scope = self.keys.tag("later", scope).to_vec();
            let (waiting, from_sender): (i64, i64) = self.db.query_row(
                "SELECT COUNT(*), COALESCE(SUM(sender IS ?3), 0) FROM later
                 WHERE scope = ?1 AND first_seen > ?2",
                params![scope, int(now.saturating_sub(LATER_KEPT_SECS)), sender],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if from_sender >= MAX_LATER_PER_SENDER || waiting >= MAX_LATER_PER_MAILBOX {
                return Ok(MessagingError::BadMessage("too many waiting to be read"));
            }
            self.db.execute(
                "INSERT INTO later (tag, scope, first_seen, sender) VALUES (?1, ?2, ?3, ?4)",
                params![seen_tag.to_vec(), scope, int(now), sender],
            )?;
            Ok(MessagingError::Later)
        };
        decide().unwrap_or_else(|e| e)
    }

    /// Reads an envelope fetched from our mailbox at `mailbox` (its address).
    pub fn receive(
        &mut self,
        mailbox: &[u8; 32],
        envelope: &[u8],
        now: u64,
    ) -> Result<Received, MessagingError> {
        // Our fallback key, made once, before anything else (ADR 0041): a
        // session starting here tells the other side about it.
        self.ensure_fallback(now)?;
        // A copy of one already read (a relay delivering twice, or a
        // replay): known before anything is decrypted.
        let seen_tag = self.keys.tag("envelope", &Hash256::sha256(envelope).0);
        let seen: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM seen WHERE tag = ?1)",
            params![seen_tag.to_vec()],
            |row| row.get(0),
        )?;
        if seen {
            return Ok(Received::Duplicate);
        }
        let envelope =
            Envelope::from_bytes(envelope).map_err(|_| MessagingError::BadMessage("envelope"))?;
        let message = OlmMessage::from_parts(usize::from(envelope.kind), &envelope.body)
            .map_err(|_| MessagingError::BadMessage("olm"))?;
        let mailbox_tag = self.keys.tag("inbox", mailbox).to_vec();
        // One of our invites' mailboxes: a first message.
        let invite: Option<(Vec<u8>, Vec<u8>, i64)> = self
            .db
            .query_row(
                "SELECT tag, sealed, used FROM invites WHERE mailbox_tag = ?1",
                params![mailbox_tag],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((tag, sealed, used)) = invite {
            let OlmMessage::PreKey(pre_key) = message else {
                return Err(MessagingError::BadMessage(
                    "first message must start a session",
                ));
            };
            if used != 0 {
                return Err(MessagingError::InviteUsed);
            }
            return self.accept_first_message(&tag, &sealed, &pre_key, &seen_tag, now);
        }
        // One of our groups' mailboxes (ADR 0044).
        if let Some(group) = self.load_group("inbox_tag = ?1", &mailbox_tag)? {
            return self.receive_on_group(group, &message, &seen_tag, now);
        }
        // Otherwise a session's mailbox: only that session can read it.
        let Some(mut record) = self
            .session_records("s.mailbox_tag = ?1", &mailbox_tag)?
            .pop()
        else {
            return Err(MessagingError::BadMessage("unknown mailbox"));
        };
        let mut contact = self
            .load_contact("id = ?1", &record.contact)?
            .ok_or_else(|| MessagingError::Corrupt("session without contact".into()))?;
        let mut session = self.load_session(&record)?;
        let plaintext = match session.decrypt(&message) {
            Ok(plaintext) => Zeroizing::new(plaintext),
            // Not this session's (a failed decrypt changes nothing): perhaps
            // a session started with our fallback key, this contact,
            // restored, starting again (ADR 0041). Messages that follow on
            // that session, once it is here, are read above as usual.
            Err(_) => {
                if let OlmMessage::PreKey(pre_key) = &message {
                    if self.is_our_fallback(&pre_key.one_time_key().to_bytes())? {
                        return self.accept_again(contact, pre_key, &seen_tag, now);
                    }
                }
                return Err(MessagingError::BadMessage("decrypt"));
            }
        };
        let payload =
            Payload::from_bytes(&plaintext).map_err(|_| MessagingError::BadMessage("payload"))?;
        match &payload.body {
            Body::Hello { .. } => return Err(MessagingError::BadMessage("unexpected hello")),
            Body::Again { .. } => return Err(MessagingError::BadMessage("unexpected again")),
            Body::LinkHello { .. } => {
                return Err(MessagingError::BadMessage("unexpected group session"))
            }
            // A welcome comes once, on a session we made: it can't rename
            // anyone, or move their mailbox, later.
            Body::Welcome { .. } if !record.ours || record.welcomed => {
                return Err(MessagingError::BadMessage("unexpected welcome"))
            }
            Body::Welcome { inbox, .. } if self.is_ours(inbox)? || self.out_taken(inbox)? => {
                return Err(MessagingError::BadMessage("mailbox already in use"))
            }
            Body::Welcome {
                inbox, addresses, ..
            } => self.check_addresses(inbox, addresses)?,
            Body::Relays { addresses, .. } if record.has_out => {
                self.check_addresses(&record.mailbox_out, addresses)?
            }
            _ => {}
        }
        if contact.confirmed && contact.ed25519 != record.ed25519 {
            // Sessions made for another signing key are dropped when a
            // contact is confirmed, and no new one is made after; this is
            // damage, not a message.
            return Err(MessagingError::IdentityChanged);
        }
        // The advanced session and the message are saved together: a
        // message key Olm has used up is never lost with its message.
        let tx = self.db.unchecked_transaction()?;
        record.active = now;
        record.proven = true;
        record.cancelled = false;
        if !contact.confirmed {
            // They answered on this session: its signing key is theirs.
            contact.ed25519 = record.ed25519;
            contact.confirmed = true;
            self.save_contact(&contact)?;
            self.drop_other_claims(&contact)?;
        }
        // A message of the second form on a session speaking the older: the
        // contact's wallet reads it too (it updated, or both stores were
        // made before). The session speaks it from now on, and our handle
        // is read on it only a while longer.
        let upgraded = record.legacy && names_addresses(&payload.body);
        if upgraded {
            record.legacy = false;
            // Our addresses go to them again (below), whatever went before:
            // an offer made while their wallet was older was dropped.
            record.offered = false;
        }
        let received = match &payload.body {
            Body::Welcome {
                name,
                inbox,
                relays_version,
                relays,
                addresses,
            } => {
                // Their mailbox for this session: what waited for it can go.
                record.welcomed = true;
                record.mailbox_out = *inbox;
                record.has_out = true;
                self.set_out_tag(record.id, inbox)?;
                self.set_contact_name(&contact, name)?;
                self.learn_relays(&contact, *relays_version, relays)?;
                // An older wallet's welcome: on a new session the older form
                // isn't spoken since the public testnet (ADR 0086 item 12),
                // and nothing here is kept (the transaction isn't
                // committed). A session made before then, waiting for its
                // welcome, already speaks it, and still takes one (review).
                if addresses.is_empty() {
                    if !record.legacy {
                        return Err(MessagingError::BadMessage(OLDER_FIRST_MESSAGE));
                    }
                    // They post to our handle, on the relays we named.
                    record.offered = false;
                    self.expose_legacy(&record.handle())?;
                }
                self.learn_book(inbox, *relays_version, relays, addresses)?;
                self.release(record.id, inbox)?;
                // Our fallback key, on the session that now works.
                let keys = self.keys_payload(now)?;
                if let Body::Keys { version, .. } = keys.body {
                    self.mark_told(&contact, version)?;
                }
                let keys = encrypt(&mut session, &keys)?;
                self.queue(
                    record.id,
                    contact.id,
                    Some(inbox),
                    None,
                    &keys,
                    Queue::Setup,
                )?;
                Received::Welcome {
                    contact: contact.id,
                }
            }
            Body::Relays {
                version,
                relays,
                addresses,
            } => {
                // Where their mailbox for this session is now (ADR 0086
                // item 12).
                if record.has_out {
                    self.learn_book(&record.mailbox_out, *version, relays, addresses)?;
                }
                // Groups we run that they are in: the roster is due again,
                // so members write to where they read now (only for a list
                // newer than the one we had).
                if self.learn_relays(&contact, *version, relays)? {
                    self.relays_changed(Some(&contact.curve))?;
                }
                Received::Relays {
                    contact: contact.id,
                }
            }
            Body::GroupInvite { .. }
            | Body::GroupJoin { .. }
            | Body::GroupRoster { .. }
            | Body::GroupLeave { .. }
            | Body::GroupEpoch { .. } => {
                let mut reading = group::Reading {
                    record: &record,
                    session: &mut session,
                };
                self.group_control(&contact, &payload.body, &mut reading, now)?
            }
            Body::Keys { version, fallback } => {
                // Groups we run that they are in: the roster is due again,
                // so a session with them is started from a key they still
                // have (ADR 0044).
                if self.learn_fallback(&contact, *version, fallback, now)? {
                    self.relays_changed(Some(&contact.curve))?;
                }
                Received::Keys {
                    contact: contact.id,
                }
            }
            _ => self.store_message(&contact, false, &payload, now)?,
        };
        if upgraded {
            // They know where our mailbox is once our addresses reach them.
            // Our handle is read only a while longer once both are true:
            // they spoke the second form, and ours went after. With nowhere
            // to name yet, the next round sends it and starts that then.
            self.offer_addresses(&mut record, &mut session, now)?;
            if record.offered {
                self.end_exposure(&record.handle(), &[], now)?;
            }
        }
        self.save_session(&record, &session)?;
        self.remember(&seen_tag, now)?;
        tx.commit()?;
        Ok(received)
    }

    fn accept_first_message(
        &mut self,
        tag: &[u8],
        sealed: &[u8],
        pre_key: &PreKeyMessage,
        seen_tag: &[u8; 32],
        now: u64,
    ) -> Result<Received, MessagingError> {
        let ours = self.open_invite(tag, sealed)?;
        if pre_key.session_keys().one_time_key.to_bytes() != ours.one_time_key {
            return Err(MessagingError::BadMessage("not for this invite"));
        }
        if now >= ours.expires {
            return Err(MessagingError::InviteExpired);
        }
        let their_identity = pre_key.identity_key();
        // Decrypt with a copy of the account: the real one-time key is used
        // up only once the hello checks out, so a first message that
        // decrypts but says the wrong thing can't burn an invite.
        let mut trial = Account::from_pickle(self.account.pickle());
        let created = trial
            .create_inbound_session(SessionConfig::version_1(), their_identity, pre_key)
            .map_err(|_| MessagingError::BadMessage("session"))?;
        let mut session = created.session;
        let plaintext = Zeroizing::new(created.plaintext);
        let payload =
            Payload::from_bytes(&plaintext).map_err(|_| MessagingError::BadMessage("payload"))?;
        let Body::Hello {
            ed25519,
            signature,
            name,
            inviter_ed25519,
            inbox,
            relays_version,
            relays,
            addresses,
        } = &payload.body
        else {
            return Err(MessagingError::BadMessage("first message must say hello"));
        };
        // They must have been given our real signing key: an invite someone
        // re-signed with their own key leads nowhere.
        if *inviter_ed25519 != self.ed25519() {
            return Err(MessagingError::BadMessage("hello for another identity"));
        }
        let curve = their_identity.to_bytes();
        let key = Ed25519PublicKey::from_slice(ed25519)
            .map_err(|_| MessagingError::BadMessage("signing key"))?;
        let signature = Ed25519Signature::from_slice(signature)
            .map_err(|_| MessagingError::BadMessage("signature"))?;
        key.verify(&invite::hello_message(&curve, ed25519), &signature)
            .map_err(|_| MessagingError::BadMessage("hello signature"))?;
        if self.is_ours(inbox)? || self.out_taken(inbox)? {
            return Err(MessagingError::BadMessage("mailbox already in use"));
        }
        self.check_addresses(inbox, addresses)?;
        // An older wallet's hello reads only the older form, which isn't
        // spoken since the public testnet (ADR 0086 item 12).
        if addresses.is_empty() {
            return Err(MessagingError::BadMessage(OLDER_FIRST_MESSAGE));
        }
        let known = self
            .load_contact("curve_tag = ?1", &self.keys.tag("curve", &curve).to_vec())?
            .is_some();
        // Our mailbox for this session, named in the welcome.
        let in_key = seal::new_mailbox_key()?;
        let welcome_body = self.welcome_body(&in_key)?;
        let welcome = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: welcome_body,
        };
        let welcome = encrypt(&mut session, &welcome)?;
        // Then our fallback key (ADR 0041), on the same session.
        let keys_payload = self.keys_payload(now)?;
        let keys = encrypt(&mut session, &keys_payload)?;
        let tx = self.db.unchecked_transaction()?;
        // Their identity key is proven by the session, their signing key by
        // the hello's signature.
        let contact = self.upsert_contact(&curve, ed25519, name, true, now)?;
        self.learn_relays(&contact, *relays_version, relays)?;
        self.learn_book(inbox, *relays_version, relays, addresses)?;
        let session_id = self.add_session(
            &contact,
            &in_key,
            Some(inbox),
            ed25519,
            &session,
            true,
            false,
            now,
        )?;
        self.db
            .execute("UPDATE invites SET used = 1 WHERE tag = ?1", params![tag])?;
        // Keep the account with the one-time key used up.
        self.save_account(&trial)?;
        let id = self.queue(
            session_id,
            contact.id,
            Some(inbox),
            None,
            &welcome,
            Queue::Setup,
        )?;
        self.queue(
            session_id,
            contact.id,
            Some(inbox),
            None,
            &keys,
            Queue::Setup,
        )?;
        if let Body::Keys { version, .. } = keys_payload.body {
            self.mark_told(&contact, version)?;
        }
        self.remember(seen_tag, now)?;
        tx.commit()?;
        self.account = trial;
        let targets = hello_targets(inbox, relays, addresses);
        Ok(Received::Contact {
            id: contact.id,
            known,
            again: false,
            welcome: self.outgoing(id, contact.id, inbox, Some(&targets), welcome)?,
        })
    }

    /// Our welcome on a new session whose mailbox key is `in_key`: our name,
    /// the mailbox, our pinned relays and its address on each (the second
    /// form, ADR 0086 item 12). Refused when no relay is pinned (the hello
    /// came from one, so this is a race), never sent in another form.
    fn welcome_body(&self, in_key: &[u8; 32]) -> Result<Body, MessagingError> {
        let relays_version = self.own_relays()?.0;
        let (relays, addresses) = self.naming(in_key)?;
        if relays.is_empty() {
            return Err(MessagingError::RelaysNotReady);
        }
        Ok(Body::Welcome {
            name: self.name()?,
            inbox: seal::mailbox_address(in_key),
            relays_version,
            relays,
            addresses,
        })
    }

    /// Whether `key` is our current fallback key or the one before it.
    fn is_our_fallback(&self, key: &[u8; 32]) -> Result<bool, MessagingError> {
        if self.own_fallback()?.is_some_and(|(_, k)| k == *key) {
            return Ok(true);
        }
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'prev_fallback'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match sealed {
            Some(sealed) => {
                seal::open(&self.keys.seal, PREV_FALLBACK_AAD, &sealed)?.as_slice() == key
            }
            None => false,
        })
    }

    /// "It's me again" from `contact` (ADR 0041), on our mailbox for them:
    /// a session they started, restored, with our fallback key. Accepted
    /// only from the identity we know for them (confirmed), for a first
    /// message never seen before, saying "again"; then answered like a
    /// hello, on a new session (the old ones stay until this one works). The
    /// fallback key it used is replaced, and contacts told.
    fn accept_again(
        &mut self,
        contact: ContactRecord,
        pre_key: &PreKeyMessage,
        seen_tag: &[u8; 32],
        now: u64,
    ) -> Result<Received, MessagingError> {
        let their_identity = pre_key.identity_key();
        if !contact.confirmed || their_identity.to_bytes() != contact.curve {
            return Err(MessagingError::BadMessage("again from someone else"));
        }
        // Fallback keys aren't used up: one first message, once.
        let mut base = contact.curve.to_vec();
        base.extend_from_slice(&pre_key.base_key().to_bytes());
        let base_tag = self.keys.tag("again", &base);
        let used: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM reconnect_seen WHERE tag = ?1)",
            params![base_tag.to_vec()],
            |row| row.get(0),
        )?;
        if used {
            return Err(MessagingError::BadMessage("again already used"));
        }
        let mut info = self.load_reconnect(&contact.curve_tag)?;
        if info.last_again != 0 && now < info.last_again.saturating_add(AGAIN_WINDOW_SECS) {
            // Perhaps a second device, or a second restore the same day:
            // read once the day is up, not dropped (a few at most: the
            // identity key it names is in the clear, and anyone can claim it).
            return Err(self.later(&contact.curve_tag, &contact.curve, seen_tag, now));
        }
        // On a copy of the account: nothing changes unless it checks out.
        let mut trial = Account::from_pickle(self.account.pickle());
        let created = trial
            .create_inbound_session(SessionConfig::version_1(), their_identity, pre_key)
            .map_err(|_| MessagingError::BadMessage("session"))?;
        let mut session = created.session;
        let plaintext = Zeroizing::new(created.plaintext);
        let payload =
            Payload::from_bytes(&plaintext).map_err(|_| MessagingError::BadMessage("payload"))?;
        let Body::Again {
            name,
            inbox,
            relays_version,
            relays,
            addresses,
        } = &payload.body
        else {
            return Err(MessagingError::BadMessage("first message must say again"));
        };
        if self.is_ours(inbox)? || self.out_taken(inbox)? {
            return Err(MessagingError::BadMessage("mailbox already in use"));
        }
        self.check_addresses(inbox, addresses)?;
        // As for a hello (ADR 0086 item 12).
        if addresses.is_empty() {
            return Err(MessagingError::BadMessage(OLDER_FIRST_MESSAGE));
        }
        // Our mailbox for this session, named in the welcome; then our
        // fallback key (the one they used, replaced just after).
        let in_key = seal::new_mailbox_key()?;
        let welcome = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: self.welcome_body(&in_key)?,
        };
        let welcome = encrypt(&mut session, &welcome)?;
        let keys_payload = self.keys_payload(now)?;
        let keys = encrypt(&mut session, &keys_payload)?;
        let tx = self.db.unchecked_transaction()?;
        self.set_contact_name(&contact, name)?;
        self.learn_relays(&contact, *relays_version, relays)?;
        self.learn_book(inbox, *relays_version, relays, addresses)?;
        let session_id = self.add_session(
            &contact,
            &in_key,
            Some(inbox),
            &contact.ed25519,
            &session,
            true,
            false,
            now,
        )?;
        let id = self.queue(
            session_id,
            contact.id,
            Some(inbox),
            None,
            &welcome,
            Queue::Setup,
        )?;
        self.queue(
            session_id,
            contact.id,
            Some(inbox),
            None,
            &keys,
            Queue::Setup,
        )?;
        // Remembered while the key it used can still open sessions.
        let used_key = pre_key.one_time_key().to_bytes();
        self.db.execute(
            "INSERT INTO reconnect_seen (tag, key_tag) VALUES (?1, ?2)",
            params![
                base_tag.to_vec(),
                self.keys.tag("fallback", &used_key).to_vec()
            ],
        )?;
        if let Body::Keys { version, .. } = keys_payload.body {
            info.told = info.told.max(version);
        }
        info.last_again = now;
        self.save_reconnect(&contact.curve_tag, &info)?;
        self.save_account(&trial)?;
        self.remember(seen_tag, now)?;
        tx.commit()?;
        self.account = trial;
        // The key it used goes (it stays as the one before for a while),
        // and everyone is told of the new one. If that fails, the key is
        // marked as due, so the next round replaces it.
        if self.new_fallback(now).is_ok() {
            let _ = self.tell_fallback(now);
        } else if let Ok(Some((version, key, _))) = self.own_fallback_record() {
            let _ = self.set_own_fallback(version, &key, 0);
        }
        let targets = hello_targets(inbox, relays, addresses);
        Ok(Received::Contact {
            id: contact.id,
            known: true,
            again: true,
            welcome: self.outgoing(id, contact.id, inbox, Some(&targets), welcome)?,
        })
    }

    /// After a restore (ADR 0041): starts a new session with each contact
    /// we have none with, from what the backup kept (their fallback key,
    /// their mailbox for us, their relays), and says "again". Their welcome
    /// makes it work, as an invite's would; until then the contact shows as
    /// waiting, and messages to them wait. A contact without all three
    /// (from an older backup) still needs an invite. Returns what to post.
    pub fn reconnect(&mut self, now: u64) -> Result<Vec<Outgoing>, MessagingError> {
        let mut out = Vec::new();
        // Contacts with no session at all: one we started again and gave up
        // on (cancelled) stays, so it is never tried again by itself.
        let ids: Vec<i64> = {
            let mut stmt = self.db.prepare(
                "SELECT c.id FROM contacts c
                 WHERE NOT EXISTS (SELECT 1 FROM sessions s WHERE s.contact = c.id)
                 ORDER BY c.id",
            )?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for id in ids {
            // One contact's trouble (their outbox full, say) doesn't hold up
            // the others: theirs is tried again next round.
            if let Ok(Some(posted)) = self.reconnect_one(id, now) {
                out.push(posted);
            }
        }
        Ok(out)
    }

    /// [`Self::reconnect`] for one contact: `None` when there is nothing to
    /// start again with.
    fn reconnect_one(&mut self, id: i64, now: u64) -> Result<Option<Outgoing>, MessagingError> {
        let Some(contact) = self.load_contact("id = ?1", &id)? else {
            return Ok(None);
        };
        // Only someone whose keys were proven to belong together.
        if !contact.confirmed {
            return Ok(None);
        }
        let info = self.load_reconnect(&contact.curve_tag)?;
        let (Some((_, fallback)), Some(their_inbox)) = (info.fallback, info.inbox) else {
            return Ok(None);
        };
        // Only to a wallet that named its addresses (ADR 0086 item 12): an
        // older one couldn't read the second form, and the session waiting
        // on its answer would block every retry. Nothing is sent, and the
        // contact shows as needing a new invite (review).
        if self.book(&their_inbox)?.is_none() {
            return Ok(None);
        }
        // Where their mailbox for us is: as they last said.
        let targets = self.targets_for(&their_inbox, id)?;
        if targets.0.is_empty() {
            return Ok(None);
        }
        // Always the second form (ADR 0086 item 12): a contact whose wallet
        // never named addresses answers only once it has updated.
        // Olm refuses a key that isn't a real one (no shared secret).
        let Ok(mut session) = self.account.create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(contact.curve),
            Curve25519PublicKey::from_bytes(fallback),
        ) else {
            return Ok(None);
        };
        let in_key = seal::new_mailbox_key()?;
        let relays_version = self.own_relays()?.0;
        let (own_relays, addresses) = self.naming(&in_key)?;
        if own_relays.is_empty() {
            return Ok(None);
        }
        let again = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: Body::Again {
                name: self.name()?,
                inbox: seal::mailbox_address(&in_key),
                relays_version,
                relays: own_relays,
                addresses,
            },
        };
        let envelope = encrypt(&mut session, &again)?;
        let tx = self.db.unchecked_transaction()?;
        // As with an invite: "again" goes to their mailbox for us, and
        // what we write next waits for their welcome (which names their
        // mailbox for this session), so nothing else reaches the old one.
        let session_id = self.add_session(
            &contact,
            &in_key,
            None,
            &contact.ed25519,
            &session,
            false,
            true,
            now,
        )?;
        let entry = self.queue(
            session_id,
            id,
            Some(&their_inbox),
            None,
            &envelope,
            Queue::Setup,
        )?;
        tx.commit()?;
        Ok(Some(self.outgoing(
            entry,
            id,
            &their_inbox,
            Some(&targets),
            envelope,
        )?))
    }

    /// Adds a contact, or updates an existing one. `proven` when their
    /// signing key is proven (by a signed hello). The caller holds the
    /// transaction.
    fn upsert_contact(
        &self,
        curve: &[u8; 32],
        ed25519: &[u8; 32],
        name: &str,
        proven: bool,
        now: u64,
    ) -> Result<ContactRecord, MessagingError> {
        let curve_tag = self.keys.tag("curve", curve);
        let contact = match self.load_contact("curve_tag = ?1", &curve_tag.to_vec())? {
            Some(mut contact) => {
                if contact.ed25519 != *ed25519 && contact.confirmed {
                    // A proven pairing never changes: the same session
                    // identity with another signing key is not the same
                    // person.
                    return Err(MessagingError::IdentityChanged);
                }
                // Unconfirmed: show the latest claim; each session keeps its
                // own, and the first to work decides.
                contact.ed25519 = *ed25519;
                if proven && !contact.confirmed {
                    contact.confirmed = true;
                    self.save_contact(&contact)?;
                    self.drop_other_claims(&contact)?;
                } else {
                    self.save_contact(&contact)?;
                }
                contact
            }
            None => {
                let mut contact = ContactRecord {
                    id: 0,
                    curve_tag,
                    curve: *curve,
                    ed25519: *ed25519,
                    added: now,
                    confirmed: proven,
                };
                contact.id = self.insert_contact(&contact, "")?;
                contact
            }
        };
        self.set_contact_name(&contact, name)?;
        Ok(contact)
    }

    /// Once a contact is confirmed, sessions made for any other signing key
    /// (from invites that were forged) go.
    fn drop_other_claims(&self, contact: &ContactRecord) -> Result<(), MessagingError> {
        for session in self.session_records("s.contact = ?1", &contact.id)? {
            if session.ed25519 != contact.ed25519 {
                self.delete_session(session.id)?;
            }
        }
        Ok(())
    }

    /// Stores a new session with a contact, our mailbox's key `in_key` and
    /// their mailbox's address `out` (when known), and returns its ID.
    /// Refuses a third pending session. Beyond [`MAX_SESSIONS`], drops the
    /// least recently used sessions that have worked and been idle for
    /// [`IDLE_SECS`] (beyond [`MAX_SESSIONS_HARD`], whatever their age),
    /// never the new one or a pending one. The caller holds the transaction.
    #[allow(clippy::too_many_arguments)]
    fn add_session(
        &self,
        contact: &ContactRecord,
        in_key: &[u8; 32],
        out: Option<&[u8; 32]>,
        ed25519: &[u8; 32],
        session: &Session,
        proven: bool,
        again: bool,
        now: u64,
    ) -> Result<i64, MessagingError> {
        let in_tag = self.keys.tag("inbox", &seal::mailbox_address(in_key));
        // Our keys are random, so this never happens; checked all the same,
        // as a mailbox read by two sessions would lose messages.
        if self.is_ours(&seal::mailbox_address(in_key))? {
            return Err(MessagingError::BadMessage("mailbox already in use"));
        }
        let existing = self.session_records("s.contact = ?1", &contact.id)?;
        if !proven && existing.iter().filter(|s| s.is_pending()).count() >= MAX_PENDING {
            return Err(MessagingError::TooManyPending);
        }
        let record = SessionRecord {
            id: 0,
            contact: contact.id,
            curve_tag: contact.curve_tag,
            mailbox_tag: in_tag,
            in_key: *in_key,
            mailbox_out: out.copied().unwrap_or([0; 32]),
            has_out: out.is_some(),
            ed25519: *ed25519,
            active: now,
            proven,
            ours: !proven,
            welcomed: false,
            cancelled: false,
            again,
            // Every new session speaks the second form (ADR 0086 item 12):
            // nothing to offer.
            legacy: false,
            offered: true,
        };
        let pickle = secret_json(&session.pickle(), "session")?;
        self.db.execute(
            "INSERT INTO sessions (contact, mailbox_tag, record, session)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                contact.id,
                in_tag.to_vec(),
                seal::seal(
                    &self.keys.seal,
                    &record.aad("session-record"),
                    &record.encode()
                )?,
                seal::seal(&self.keys.seal, &record.aad("session"), &pickle)?
            ],
        )?;
        let id = self.db.last_insert_rowid();
        if let Some(out) = out {
            if self.out_taken(out)? {
                return Err(MessagingError::BadMessage("mailbox already in use"));
            }
            self.set_out_tag(id, out)?;
        }
        let mut worked: Vec<&SessionRecord> = existing.iter().filter(|s| s.proven).collect();
        worked.sort_by_key(|s| s.active);
        let mut count = existing.len() + 1;
        for old in worked {
            let idle = old.active.saturating_add(IDLE_SECS) <= now;
            if count > MAX_SESSIONS_HARD || (count > MAX_SESSIONS && idle) {
                self.delete_session(old.id)?;
                count -= 1;
            }
        }
        Ok(id)
    }

    fn insert_contact(&self, contact: &ContactRecord, name: &str) -> Result<i64, MessagingError> {
        let record = seal::seal(
            &self.keys.seal,
            &record_aad("contact", &contact.curve_tag),
            &contact.encode(),
        )?;
        let sealed_name = seal::seal(
            &self.keys.seal,
            &record_aad("name", &contact.curve_tag),
            name.as_bytes(),
        )?;
        let sealed_relays = seal::seal(
            &self.keys.seal,
            &record_aad("relays", &contact.curve_tag),
            &versioned_relays(0, &[]),
        )?;
        self.db.execute(
            "INSERT INTO contacts (curve_tag, record, name, relays) VALUES (?1, ?2, ?3, ?4)",
            params![
                contact.curve_tag.to_vec(),
                record,
                sealed_name,
                sealed_relays
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    fn store_contact_relays(
        &self,
        contact: &ContactRecord,
        version: u64,
        relays: &[String],
    ) -> Result<(), MessagingError> {
        let sealed = seal::seal(
            &self.keys.seal,
            &record_aad("relays", &contact.curve_tag),
            &versioned_relays(version, relays),
        )?;
        self.db.execute(
            "UPDATE contacts SET relays = ?1 WHERE id = ?2",
            params![sealed, contact.id],
        )?;
        Ok(())
    }

    /// Their home relays, from their hello, welcome or a change: kept only
    /// if newer than the list we have, so a message delivered late (Olm
    /// reads them in any order) never brings back relays they left.
    fn learn_relays(
        &self,
        contact: &ContactRecord,
        version: u64,
        relays: &[String],
    ) -> Result<bool, MessagingError> {
        if version > self.contact_relays(contact.id)?.0 {
            self.store_contact_relays(contact, version, relays)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Their home relays from an invite of theirs we accepted: only for a
    /// contact we know nothing of yet. An invite can be old, and its list
    /// has no version; their hello or welcome brings the current one.
    fn relays_from_invite(
        &self,
        contact: &ContactRecord,
        relays: &[String],
    ) -> Result<(), MessagingError> {
        let (version, known) = self.contact_relays(contact.id)?;
        if version == 0 && known.is_empty() {
            self.store_contact_relays(contact, 0, relays)?;
        }
        Ok(())
    }

    /// A stored list of relays and its version.
    fn open_relays(&self, aad: &[u8], sealed: &[u8]) -> Result<(u64, Vec<String>), MessagingError> {
        let plain = seal::open(&self.keys.seal, aad, sealed)?;
        let mut r = keystead_common::Reader::new(&plain);
        let read =
            |r: &mut keystead_common::Reader<'_>| -> Result<_, keystead_common::DecodeError> {
                let version = r.u64()?;
                let relays = payload::read_relays(r)?;
                r.finish()?;
                Ok((version, relays))
            };
        read(&mut r).map_err(|_| MessagingError::Corrupt("relays".into()))
    }

    fn contact_relays(&self, contact: i64) -> Result<(u64, Vec<String>), MessagingError> {
        let (tag, sealed): (Vec<u8>, Vec<u8>) = self.db.query_row(
            "SELECT curve_tag, relays FROM contacts WHERE id = ?1",
            params![contact],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        self.open_relays(&record_aad("relays", &tag), &sealed)
    }
    fn save_contact(&self, contact: &ContactRecord) -> Result<(), MessagingError> {
        let record = seal::seal(
            &self.keys.seal,
            &record_aad("contact", &contact.curve_tag),
            &contact.encode(),
        )?;
        self.db.execute(
            "UPDATE contacts SET record = ?1 WHERE id = ?2",
            params![record, contact.id],
        )?;
        Ok(())
    }

    /// Their name, as they give it; an empty one changes nothing.
    fn set_contact_name(&self, contact: &ContactRecord, name: &str) -> Result<(), MessagingError> {
        if name.is_empty() {
            return Ok(());
        }
        let sealed = seal::seal(
            &self.keys.seal,
            &record_aad("name", &contact.curve_tag),
            name.as_bytes(),
        )?;
        self.db.execute(
            "UPDATE contacts SET name = ?1 WHERE id = ?2",
            params![sealed, contact.id],
        )?;
        Ok(())
    }

    /// The contact matching `filter` (a fixed condition, never user input).
    fn load_contact(
        &self,
        filter: &str,
        value: &dyn ToSql,
    ) -> Result<Option<ContactRecord>, MessagingError> {
        let row: Option<(i64, Vec<u8>, Vec<u8>)> = self
            .db
            .query_row(
                &format!("SELECT id, curve_tag, record FROM contacts WHERE {filter}"),
                [value],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(id, tag, sealed)| {
            let plain = seal::open(&self.keys.seal, &record_aad("contact", &tag), &sealed)?;
            ContactRecord::decode(id, array32(&tag)?, &plain)
        })
        .transpose()
    }

    /// The sessions matching `filter` (a fixed condition on `s`, the
    /// sessions table, never user input), oldest first.
    fn session_records(
        &self,
        filter: &str,
        value: &dyn ToSql,
    ) -> Result<Vec<SessionRecord>, MessagingError> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT s.id, s.contact, c.curve_tag, s.mailbox_tag, s.record
             FROM sessions s JOIN contacts c ON c.id = s.contact
             WHERE {filter} ORDER BY s.id"
        ))?;
        let sql_params: &[&dyn ToSql] = if filter.contains("?1") { &[value] } else { &[] };
        let rows = stmt.query_map(sql_params, |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, Vec<u8>>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, contact, curve_tag, mailbox_tag, sealed) = row?;
            let mut record = SessionRecord {
                id,
                contact,
                curve_tag: array32(&curve_tag)?,
                mailbox_tag: array32(&mailbox_tag)?,
                in_key: [0; 32],
                mailbox_out: [0; 32],
                has_out: false,
                ed25519: [0; 32],
                active: 0,
                proven: false,
                ours: false,
                welcomed: false,
                cancelled: false,
                again: false,
                legacy: false,
                offered: false,
            };
            let plain = seal::open(&self.keys.seal, &record.aad("session-record"), &sealed)?;
            if plain.len() != SESSION_RECORD_LEN {
                return Err(MessagingError::Corrupt("session".into()));
            }
            record.in_key = array32(&plain[..32])?;
            record.mailbox_out = array32(&plain[32..64])?;
            record.ed25519 = array32(&plain[64..96])?;
            record.active = u64_at(&plain, 96)?;
            record.proven = plain[104] & 1 != 0;
            record.ours = plain[104] & 2 != 0;
            record.welcomed = plain[104] & 4 != 0;
            record.cancelled = plain[104] & 8 != 0;
            record.has_out = plain[104] & 16 != 0;
            record.again = plain[104] & 32 != 0;
            record.legacy = plain[104] & 64 != 0;
            record.offered = plain[104] & 128 != 0;
            out.push(record);
        }
        Ok(out)
    }

    fn load_session(&self, record: &SessionRecord) -> Result<Session, MessagingError> {
        let sealed: Vec<u8> = self.db.query_row(
            "SELECT session FROM sessions WHERE id = ?1",
            params![record.id],
            |row| row.get(0),
        )?;
        let pickle = seal::open(&self.keys.seal, &record.aad("session"), &sealed)?;
        let pickle: SessionPickle = serde_json::from_slice(&pickle)
            .map_err(|_| MessagingError::Corrupt("session".into()))?;
        Ok(Session::from_pickle(pickle))
    }

    fn save_session(
        &self,
        record: &SessionRecord,
        session: &Session,
    ) -> Result<(), MessagingError> {
        let pickle = secret_json(&session.pickle(), "session")?;
        self.db.execute(
            "UPDATE sessions SET record = ?1, session = ?2 WHERE id = ?3",
            params![
                seal::seal(
                    &self.keys.seal,
                    &record.aad("session-record"),
                    &record.encode()
                )?,
                seal::seal(&self.keys.seal, &record.aad("session"), &pickle)?,
                record.id
            ],
        )?;
        Ok(())
    }

    /// Seals a message to a contact, on the session that last worked. Before
    /// any has, it goes on every pending one (we can't yet tell which code
    /// was real), one envelope each; the other side keeps one copy.
    ///
    /// Every envelope goes into the outbox in the same transaction as the
    /// session it advanced, so a crash before posting loses nothing. Those
    /// whose mailbox is known are returned, ready to post; on a session
    /// still waiting for their welcome, the envelope waits in the outbox
    /// until it comes. [`MessagingError::OutboxFull`] is temporary: nothing
    /// was sent, and it clears as the outbox is posted.
    pub fn send(
        &mut self,
        contact: i64,
        body: Body,
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        if is_control(&body) {
            return Err(MessagingError::BadMessage("sent by the chat core itself"));
        }
        let tx = self.db.unchecked_transaction()?;
        let ready = self.seal_and_queue(contact, body, now)?;
        tx.commit()?;
        Ok(ready)
    }

    /// The work of [`Self::send`]; the caller holds the transaction.
    fn seal_and_queue(
        &self,
        contact: i64,
        body: Body,
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        let payload = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body,
        };
        // The same caps the receiver applies (checked again for each
        // session's own form below).
        if Payload::from_bytes(&payload_bytes(&payload)).is_err() {
            return Err(MessagingError::TooLong);
        }
        let contact = self
            .load_contact("id = ?1", &contact)?
            .ok_or(MessagingError::NoContact)?;
        let mut records = self.session_records("s.contact = ?1", &contact.id)?;
        if records.iter().any(|s| s.proven) {
            records.sort_by_key(SessionRecord::rank);
            records.drain(..records.len() - 1);
        } else {
            records.retain(SessionRecord::is_pending);
        }
        if records.is_empty() {
            return Err(MessagingError::BadMessage("no session; reconnect first"));
        }
        let kind = if is_group_control(&payload.body) {
            Queue::Control
        } else {
            Queue::Message
        };
        let mut ready = Vec::new();
        for record in &records {
            // As this session's other side reads it: our mailbox's
            // addresses for this session, or the older form for an older
            // wallet.
            let shaped = Payload {
                msg_id: payload.msg_id,
                sent_at: payload.sent_at,
                body: self.shape(record, &payload.body, now)?,
            };
            if Payload::from_bytes(&payload_bytes(&shaped)).is_err() {
                return Err(MessagingError::TooLong);
            }
            let mut session = self.load_session(record)?;
            let envelope = encrypt(&mut session, &shaped)?;
            self.save_session(record, &session)?;
            let out = record.has_out.then_some(&record.mailbox_out);
            let id = self.queue(record.id, contact.id, out, None, &envelope, kind)?;
            if let Some(mailbox) = out {
                ready.push(self.outgoing(id, contact.id, mailbox, None, envelope)?);
            }
        }
        // A change of relays, of our fallback key, or about a group is not
        // part of the conversation.
        if !is_control(&payload.body) {
            self.store_message(&contact, true, &payload, now)?;
        }
        Ok(ready)
    }

    /// A message as the other side of `record` reads it (ADR 0086 item 12):
    /// a change of relays names our mailbox's address for this session on
    /// each; to an older wallet, what names a mailbox goes in the older
    /// form (and that mailbox is then fetched at its handle too).
    fn shape(&self, record: &SessionRecord, body: &Body, now: u64) -> Result<Body, MessagingError> {
        Ok(match body {
            Body::Relays {
                version, relays, ..
            } => Body::Relays {
                version: *version,
                relays: relays.clone(),
                addresses: if record.legacy {
                    // They post to our handle on these relays now, and no
                    // longer on the others.
                    self.expose_on(&record.handle(), relays, u64::MAX)?;
                    self.end_exposure(&record.handle(), relays, now)?;
                    Vec::new()
                } else {
                    self.our_addresses(&record.in_key, relays)?
                },
            },
            Body::GroupRoster {
                group,
                epoch,
                name,
                members,
            } if record.legacy => Body::GroupRoster {
                group: *group,
                epoch: *epoch,
                name: name.clone(),
                members: members
                    .iter()
                    .map(|m| RosterMember {
                        addresses: Vec::new(),
                        ..m.clone()
                    })
                    .collect(),
            },
            Body::GroupJoin { group, inbox, .. } if record.legacy => {
                // An admin on an older wallet hands the members our handle
                // (it can't take addresses). Not once our mailbox moved:
                // someone who left knows that handle.
                let admin = self
                    .load_contact("id = ?1", &record.contact)?
                    .ok_or(MessagingError::NoContact)?;
                if !self.group_moved(&admin.curve, group)? {
                    self.expose_legacy(inbox)?;
                }
                Body::GroupJoin {
                    group: *group,
                    inbox: *inbox,
                    version: 0,
                    relays: Vec::new(),
                    addresses: Vec::new(),
                }
            }
            other => other.clone(),
        })
    }

    /// An outbox entry ready to post: to `targets` when given, otherwise
    /// to where `mailbox` is as its owner last told us (or, for an older
    /// wallet's, the contact's relays, at the handle).
    pub(crate) fn outgoing(
        &self,
        id: i64,
        contact: i64,
        mailbox: &[u8; 32],
        targets: Option<&Targets>,
        envelope: Vec<u8>,
    ) -> Result<Outgoing, MessagingError> {
        let (relays, addresses) = match targets {
            Some(t) => t.clone(),
            None => self.targets_for(mailbox, contact)?,
        };
        Ok(Outgoing {
            id,
            contact,
            mailbox: *mailbox,
            relays,
            addresses,
            envelope,
        })
    }

    /// Where to post to someone's mailbox `handle`: the relays they named
    /// for it and its address on each (ADR 0086 item 12), or, for a mailbox
    /// of an older wallet's, `contact`'s relays, at the handle.
    fn targets_for(&self, handle: &[u8; 32], contact: i64) -> Result<Targets, MessagingError> {
        if let Some((_, relays, addresses)) = self.book(handle)? {
            return Ok((relays, addresses));
        }
        let relays = if contact > 0 {
            self.contact_relays(contact)?.1
        } else {
            Vec::new()
        };
        let addresses = vec![*handle; relays.len()];
        Ok((relays, addresses))
    }

    /// Puts an envelope in the outbox, sealed with the mailbox it goes to
    /// (`None` while waiting for their welcome) and, for a first message or
    /// one to a member of a group, where it goes (`None`: where the
    /// mailbox's owner last said, at the time it is posted). Messages are
    /// capped per contact and in all; first messages and welcomes have room
    /// of their own above that, so new contacts can still connect. The
    /// caller holds the transaction.
    fn queue(
        &self,
        session: i64,
        contact: i64,
        mailbox: Option<&[u8; 32]>,
        targets: Option<&Targets>,
        envelope: &[u8],
        kind: Queue,
    ) -> Result<i64, MessagingError> {
        let count = |filter: &str, value: i64| -> Result<i64, MessagingError> {
            Ok(self.db.query_row(
                &format!("SELECT COUNT(*) FROM outbox WHERE {filter}"),
                params![value],
                |row| row.get(0),
            )?)
        };
        // Control messages are counted apart, and don't count here.
        let total = count("control = 0 AND ?1 = ?1", 0)?;
        let full = match kind {
            Queue::Message => {
                total >= MAX_OUTBOX
                    || count("control = 0 AND contact = ?1", contact)? >= MAX_OUTBOX_PER_CONTACT
            }
            Queue::Setup => total >= MAX_OUTBOX + OUTBOX_RESERVE,
            Queue::Group => {
                total >= MAX_OUTBOX
                    || count("control = 0 AND contact = ?1", contact)?
                        >= group::MAX_OUTBOX_PER_GROUP
            }
            Queue::Control => {
                count("control = 1 AND ?1 = ?1", 0)? >= MAX_CONTROL
                    || count("control = 1 AND contact = ?1", contact)? >= MAX_CONTROL_PER_CONTACT
            }
        };
        if full {
            return Err(MessagingError::OutboxFull);
        }
        let tag = seal::random16()?;
        let sealed = self.seal_outgoing(
            &tag,
            mailbox.unwrap_or(&[0; 32]),
            targets.map(|t| t.0.as_slice()),
            targets.map(|t| t.1.as_slice()),
            envelope,
        )?;
        self.db.execute(
            "INSERT INTO outbox (tag, session, contact, ready, sealed, control)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                tag.to_vec(),
                session,
                contact,
                mailbox.is_some(),
                sealed,
                matches!(kind, Queue::Control)
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// An outbox entry, sealed: the mailbox, a mark (0: no relays of its
    /// own; 1: relays; 2: relays and the address on each, ADR 0086 item
    /// 12), the relays, the addresses, and the envelope.
    fn seal_outgoing(
        &self,
        tag: &[u8],
        mailbox: &[u8; 32],
        relays: Option<&[String]>,
        addresses: Option<&[[u8; 32]]>,
        envelope: &[u8],
    ) -> Result<Vec<u8>, MessagingError> {
        let mut plain = Vec::with_capacity(33 + 512 + 97 + envelope.len());
        plain.extend_from_slice(mailbox);
        let addresses = addresses.filter(|_| relays.is_some());
        plain.push(match (relays, addresses) {
            (None, _) => 0,
            (Some(_), None) => 1,
            (Some(_), Some(_)) => 2,
        });
        payload::write_relays(&mut plain, relays.unwrap_or_default());
        if let Some(addresses) = addresses {
            payload::write_addresses(&mut plain, addresses);
        }
        plain.extend_from_slice(envelope);
        seal::seal(&self.keys.seal, &record_aad("outbox", tag), &plain)
    }

    /// An outbox entry, opened.
    fn open_outgoing(&self, tag: &[u8], sealed: &[u8]) -> Result<Queued, MessagingError> {
        let plain = seal::open(&self.keys.seal, &record_aad("outbox", tag), sealed)?;
        let damaged = || MessagingError::Corrupt("outbox".into());
        let mailbox = array32(plain.get(..32).ok_or_else(damaged)?)?;
        let mut r = keystead_common::Reader::new(&plain[32..]);
        let mark = r.u8().map_err(|_| damaged())?;
        if mark > 2 {
            return Err(damaged());
        }
        let relays = payload::read_relays(&mut r).map_err(|_| damaged())?;
        let addresses = if mark == 2 {
            let addresses = payload::read_addresses(&mut r).map_err(|_| damaged())?;
            if addresses.len() != relays.len() {
                return Err(damaged());
            }
            Some(addresses)
        } else {
            None
        };
        let envelope = r.take(r.remaining()).map_err(|_| damaged())?.to_vec();
        Ok(Queued {
            mailbox,
            relays: (mark != 0).then_some(relays),
            addresses,
            envelope,
        })
    }

    /// Their welcome named their mailbox: what waited for it on this session
    /// is ready to post. The caller holds the transaction.
    fn release(&self, session: i64, mailbox: &[u8; 32]) -> Result<(), MessagingError> {
        let waiting: Vec<(i64, Vec<u8>, Vec<u8>)> = {
            let mut stmt = self
                .db
                .prepare("SELECT id, tag, sealed FROM outbox WHERE session = ?1 AND ready = 0")?;
            let rows = stmt.query_map(params![session], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        for (id, tag, sealed) in waiting {
            let queued = self.open_outgoing(&tag, &sealed)?;
            let sealed = self.seal_outgoing(
                &tag,
                mailbox,
                queued.relays.as_deref(),
                queued.addresses.as_deref(),
                &queued.envelope,
            )?;
            self.db.execute(
                "UPDATE outbox SET ready = 1, sealed = ?1 WHERE id = ?2",
                params![sealed, id],
            )?;
        }
        Ok(())
    }

    /// Everything ready to post, oldest first. Each stays in the outbox
    /// until [`Self::posted`].
    pub fn outbox(&self) -> Result<Vec<Outgoing>, MessagingError> {
        let rows: Vec<(i64, Vec<u8>, i64, Vec<u8>)> = {
            let mut stmt = self.db.prepare(
                "SELECT id, tag, contact, sealed FROM outbox WHERE ready = 1 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, tag, contact, sealed) in rows {
            let queued = self.open_outgoing(&tag, &sealed)?;
            let targets = match (queued.relays, queued.addresses) {
                (Some(relays), Some(addresses)) => Some((relays, addresses)),
                // Relays of its own, at the mailbox's one address (an older
                // wallet's invite or roster entry, or an entry from before).
                (Some(relays), None) => {
                    let addresses = vec![queued.mailbox; relays.len()];
                    Some((relays, addresses))
                }
                (None, _) => None,
            };
            out.push(self.outgoing(
                id,
                contact,
                &queued.mailbox,
                targets.as_ref(),
                queued.envelope,
            )?);
        }
        Ok(out)
    }

    /// Takes an envelope out of the outbox: once a relay holds it, or when
    /// the app gives up on it.
    pub fn posted(&self, id: i64) -> Result<(), MessagingError> {
        self.db
            .execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Our home relays and the version of that list.
    fn own_relays(&self) -> Result<(u64, Vec<String>), MessagingError> {
        let sealed: Vec<u8> =
            self.db
                .query_row("SELECT value FROM meta WHERE key = 'relays'", [], |row| {
                    row.get(0)
                })?;
        self.open_relays(OWN_RELAYS_AAD, &sealed)
    }

    /// Our home relays (ADR 0038), named in our invites, hellos and
    /// welcomes.
    pub fn relays(&self) -> Result<Vec<String>, MessagingError> {
        Ok(self.own_relays()?.1)
    }

    /// Our current fallback key (ADR 0041), with its version and when it was
    /// made: `None` until the first is made.
    fn own_fallback_record(&self) -> Result<Option<(u64, [u8; 32], u64)>, MessagingError> {
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'own_fallback'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plain = seal::open(&self.keys.seal, OWN_FALLBACK_AAD, &sealed)?;
        if plain.len() != 48 {
            return Err(MessagingError::Corrupt("fallback key".into()));
        }
        Ok(Some((
            u64_at(&plain, 0)?,
            array32(&plain[8..40])?,
            u64_at(&plain, 40)?,
        )))
    }

    fn set_own_fallback(
        &self,
        version: u64,
        key: &[u8; 32],
        made: u64,
    ) -> Result<(), MessagingError> {
        let mut plain = Vec::with_capacity(48);
        plain.extend_from_slice(&version.to_le_bytes());
        plain.extend_from_slice(key);
        plain.extend_from_slice(&made.to_le_bytes());
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('own_fallback', ?1)",
            params![seal::seal(&self.keys.seal, OWN_FALLBACK_AAD, &plain)?],
        )?;
        Ok(())
    }

    /// Our current fallback key and its version (ADR 0041): what contacts
    /// start a new session with after a restore of theirs, without an
    /// invite. `None` until the first is made.
    pub fn own_fallback(&self) -> Result<Option<(u64, [u8; 32])>, MessagingError> {
        Ok(self.own_fallback_record()?.map(|(v, k, _)| (v, k)))
    }

    /// Our fallback key, made if there is none yet.
    fn ensure_fallback(&mut self, now: u64) -> Result<(u64, [u8; 32]), MessagingError> {
        match self.own_fallback()? {
            Some(found) => Ok(found),
            None => self.new_fallback(now),
        }
    }

    /// A new fallback key. The identity keeps the one before too (Olm keeps
    /// two), so a session started with it just before still works; the one
    /// before that goes. Its version is the time, or one more than the last.
    fn new_fallback(&mut self, now: u64) -> Result<(u64, [u8; 32]), MessagingError> {
        let previous = self.own_fallback_record()?;
        let mut trial = Account::from_pickle(self.account.pickle());
        trial.generate_fallback_key();
        let key = trial
            .fallback_key()
            .into_values()
            .next()
            .ok_or(MessagingError::Crypto)?
            .to_bytes();
        trial.mark_keys_as_published();
        // One more than the last, or the time if later; from the time again
        // if the last is far ahead of it (contacts ignore such a version).
        let version = match previous {
            Some((v, _, _)) if v <= now.saturating_add(FALLBACK_AHEAD_SECS) => {
                now.max(v.saturating_add(1))
            }
            _ => now,
        };
        let tx = self.db.unchecked_transaction()?;
        self.save_account(&trial)?;
        self.set_own_fallback(version, &key, now)?;
        // The one it replaces still opens sessions (Olm keeps it): known as
        // ours when a contact uses it.
        if let Some((_, old, _)) = previous {
            self.db.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('prev_fallback', ?1)",
                params![seal::seal(&self.keys.seal, PREV_FALLBACK_AAD, &old)?],
            )?;
        }
        // Sessions started with a key Olm no longer keeps can't be started
        // again: what remembers them can go.
        let keep: Vec<Vec<u8>> = [Some(key), previous.map(|(_, old, _)| old)]
            .into_iter()
            .flatten()
            .map(|k| self.keys.tag("fallback", &k).to_vec())
            .collect();
        match keep.as_slice() {
            [current, before] => self.db.execute(
                "DELETE FROM reconnect_seen WHERE key_tag NOT IN (?1, ?2)",
                params![current, before],
            )?,
            _ => self.db.execute(
                "DELETE FROM reconnect_seen WHERE key_tag != ?1",
                params![keep[0]],
            )?,
        };
        tx.commit()?;
        self.account = trial;
        Ok((version, key))
    }

    /// A message telling a contact our current fallback key.
    fn keys_payload(&self, now: u64) -> Result<Payload, MessagingError> {
        let (version, fallback) = self
            .own_fallback()?
            .ok_or_else(|| MessagingError::Corrupt("no fallback key".into()))?;
        Ok(Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: Body::Keys { version, fallback },
        })
    }

    /// Replaces our fallback key once it is [`FALLBACK_ROTATE_SECS`] old (or
    /// makes the first), then tells every contact we have a session with who
    /// hasn't heard of it yet. Returns whether it was replaced. The app calls
    /// it before each sync round, so a contact who couldn't be told (their
    /// outbox full) is told on a later round.
    pub fn rotate_fallback_if_due(&mut self, now: u64) -> Result<bool, MessagingError> {
        let due = match self.own_fallback_record()? {
            None => true,
            // "Made" later than now (a clock that was ahead, or a restore):
            // due now, rather than once that time comes round.
            Some((_, _, made)) => made > now || made.saturating_add(FALLBACK_ROTATE_SECS) <= now,
        };
        if due {
            self.new_fallback(now)?;
            // Our entry in the groups we run names it (ADR 0044).
            self.relays_changed(None)?;
        }
        self.tell_fallback(now)?;
        Ok(due)
    }

    /// Tells each contact with a session our current fallback key, unless
    /// they were told it already. One whose outbox is full (or who has only
    /// cancelled sessions) is skipped, and tried again next time. Returns
    /// how many were skipped.
    fn tell_fallback(&self, now: u64) -> Result<usize, MessagingError> {
        let Some((version, fallback)) = self.own_fallback()? else {
            return Ok(0);
        };
        let contacts: Vec<i64> = {
            let mut stmt = self
                .db
                .prepare("SELECT DISTINCT contact FROM sessions ORDER BY contact")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut skipped = 0;
        for id in contacts {
            let Some(contact) = self.load_contact("id = ?1", &id)? else {
                continue;
            };
            let mut info = self.load_reconnect(&contact.curve_tag)?;
            if info.told >= version {
                continue;
            }
            let tx = self.db.unchecked_transaction()?;
            match self.seal_and_queue(id, Body::Keys { version, fallback }, now) {
                Ok(_) => {
                    info.told = version;
                    self.save_reconnect(&contact.curve_tag, &info)?;
                    tx.commit()?;
                }
                Err(
                    MessagingError::OutboxFull
                    | MessagingError::BadMessage(_)
                    | MessagingError::TooManyPending,
                ) => skipped += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(skipped)
    }

    /// Notes that `contact` was sent our fallback key `version`. The caller
    /// holds the transaction.
    fn mark_told(&self, contact: &ContactRecord, version: u64) -> Result<(), MessagingError> {
        let mut info = self.load_reconnect(&contact.curve_tag)?;
        if version > info.told {
            info.told = version;
            self.save_reconnect(&contact.curve_tag, &info)?;
        }
        Ok(())
    }

    /// What it takes to start again with a contact (ADR 0041).
    fn load_reconnect(&self, curve_tag: &[u8; 32]) -> Result<ReconnectInfo, MessagingError> {
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT sealed FROM reconnect WHERE curve_tag = ?1",
                params![curve_tag.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        match sealed {
            None => Ok(ReconnectInfo::default()),
            Some(sealed) => ReconnectInfo::decode(&seal::open(
                &self.keys.seal,
                &record_aad("reconnect", curve_tag),
                &sealed,
            )?),
        }
    }

    fn save_reconnect(
        &self,
        curve_tag: &[u8; 32],
        info: &ReconnectInfo,
    ) -> Result<(), MessagingError> {
        self.db.execute(
            "INSERT OR REPLACE INTO reconnect (curve_tag, sealed) VALUES (?1, ?2)",
            params![
                curve_tag.to_vec(),
                seal::seal(
                    &self.keys.seal,
                    &record_aad("reconnect", curve_tag),
                    &info.encode()
                )?
            ],
        )?;
        Ok(())
    }

    /// Their fallback key, from a message of theirs: kept only if newer
    /// than the one we have (Olm reads messages in any order), and not far
    /// ahead of our clock (a version that high would freeze our copy).
    fn learn_fallback(
        &self,
        contact: &ContactRecord,
        version: u64,
        fallback: &[u8; 32],
        now: u64,
    ) -> Result<bool, MessagingError> {
        if version > now.saturating_add(FALLBACK_AHEAD_SECS) {
            return Ok(false);
        }
        let mut info = self.load_reconnect(&contact.curve_tag)?;
        if info.fallback.is_none_or(|(have, _)| version > have) {
            info.fallback = Some((version, *fallback));
            self.save_reconnect(&contact.curve_tag, &info)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// A contact's fallback key and its version, as they last told us (or
    /// as a backup kept it): `None` when we have none.
    pub fn contact_fallback(
        &self,
        contact: i64,
    ) -> Result<Option<(u64, [u8; 32])>, MessagingError> {
        let contact = self
            .load_contact("id = ?1", &contact)?
            .ok_or(MessagingError::NoContact)?;
        Ok(self.load_reconnect(&contact.curve_tag)?.fallback)
    }

    /// Where we last posted to a contact: their mailbox on the session that
    /// last worked, or (restored, with no session yet) the one the backup
    /// kept. `None` when we never knew.
    pub fn contact_inbox(&self, contact: i64) -> Result<Option<[u8; 32]>, MessagingError> {
        let record = self
            .load_contact("id = ?1", &contact)?
            .ok_or(MessagingError::NoContact)?;
        let mut sessions: Vec<SessionRecord> = self
            .session_records("s.contact = ?1", &contact)?
            .into_iter()
            .filter(|s| s.proven && s.has_out)
            .collect();
        sessions.sort_by_key(|s| s.active);
        if let Some(latest) = sessions.last() {
            return Ok(Some(latest.mailbox_out));
        }
        Ok(self.load_reconnect(&record.curve_tag)?.inbox)
    }

    /// The salt each of our home relays showed when first seen (ADR 0038):
    /// the sync engine signs proofs for a relay only while it shows the
    /// same one, and no other relay of ours shows it.
    pub fn relay_pins(&self) -> Result<Vec<(String, [u8; 32])>, MessagingError> {
        let sealed: Vec<u8> = self.db.query_row(
            "SELECT value FROM meta WHERE key = 'relay_pins'",
            [],
            |row| row.get(0),
        )?;
        decode_pins(&seal::open(&self.keys.seal, RELAY_PINS_AAD, &sealed)?)
    }

    /// Pins the salt one of our home relays showed. Refused for a relay not
    /// on our list; replaces its pin if it has one.
    pub fn pin_relay(&self, endpoint: &str, salt: [u8; 32]) -> Result<(), MessagingError> {
        if !self.relays()?.iter().any(|r| r == endpoint) {
            return Err(MessagingError::BadRelays);
        }
        let mut pins = self.relay_pins()?;
        pins.retain(|(e, _)| e != endpoint);
        pins.push((endpoint.to_string(), salt));
        self.save_pins(&pins)
    }

    /// The key each of our home relays' nodes proved on its encrypted
    /// connection when first seen (ADR 0040), next to its salt: the sync
    /// engine reads a relay only while it shows both. Empty in a store from
    /// before encrypted connections (their keys are pinned when next seen).
    pub fn relay_key_pins(&self) -> Result<Vec<(String, [u8; 32])>, MessagingError> {
        let sealed: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'relay_key_pins'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match sealed {
            None => Ok(Vec::new()),
            Some(sealed) => decode_pins(&seal::open(&self.keys.seal, RELAY_KEY_PINS_AAD, &sealed)?),
        }
    }

    /// Pins the key one of our home relays' nodes proved. Refused for a
    /// relay not on our list; replaces its pin if it has one.
    pub fn pin_relay_key(&self, endpoint: &str, key: [u8; 32]) -> Result<(), MessagingError> {
        if !self.relays()?.iter().any(|r| r == endpoint) {
            return Err(MessagingError::BadRelays);
        }
        let mut pins = self.relay_key_pins()?;
        pins.retain(|(e, _)| e != endpoint);
        pins.push((endpoint.to_string(), key));
        self.save_key_pins(&pins)
    }

    fn save_key_pins(&self, pins: &[(String, [u8; 32])]) -> Result<(), MessagingError> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('relay_key_pins', ?1)",
            params![seal::seal(
                &self.keys.seal,
                RELAY_KEY_PINS_AAD,
                &encode_pins(pins)
            )?],
        )?;
        Ok(())
    }

    fn save_pins(&self, pins: &[(String, [u8; 32])]) -> Result<(), MessagingError> {
        self.db.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'relay_pins'",
            params![seal::seal(
                &self.keys.seal,
                RELAY_PINS_AAD,
                &encode_pins(pins)
            )?],
        )?;
        Ok(())
    }

    /// Changes our home relays (1 to 3 distinct `host:port` names), and
    /// tells every contact we have a session with: all in one transaction,
    /// so either everyone is told or nothing changes. Returns how many were
    /// told. The list's version is the time (or one more than the last, if
    /// that is later), so it stays ahead after a restore too.
    pub fn set_relays(&mut self, relays: &[String], now: u64) -> Result<usize, MessagingError> {
        if relays.is_empty() || !payload::valid_relays(relays) {
            return Err(MessagingError::BadRelays);
        }
        let tx = self.db.unchecked_transaction()?;
        let told = self.change_relays(relays, now)?;
        tx.commit()?;
        Ok(told)
    }

    /// The work of [`Self::set_relays`] (and of telling everyone again, the
    /// list unchanged): a new version of the list, a change of relays to
    /// every contact with a session (naming our mailbox's address for that
    /// session on each relay), our groups' admins told our group mailboxes'
    /// addresses, and the rosters of groups we run due. The caller holds
    /// the transaction.
    fn change_relays(&self, relays: &[String], now: u64) -> Result<usize, MessagingError> {
        let version = now.max(self.own_relays()?.0.saturating_add(1));
        let contacts: Vec<i64> = {
            let mut stmt = self
                .db
                .prepare("SELECT DISTINCT contact FROM sessions ORDER BY contact")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        // Named: the new relays that are pinned (a mailbox's key on a relay
        // needs its salt). The rest are named once pinned; none pinned yet,
        // nobody is told until one is.
        let pins = self.relay_pins()?;
        let named: Vec<String> = relays
            .iter()
            .filter(|r| pins.iter().any(|(e, _)| e == *r))
            .cloned()
            .collect();
        if named.len() < relays.len() {
            self.db.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('announce_due', ?1)",
                params![vec![1u8]],
            )?;
        }
        let contacts = if named.is_empty() {
            Vec::new()
        } else {
            contacts
        };
        let mut told = 0;
        for contact in contacts {
            // Our mailbox's addresses go in for each session it goes on.
            let body = Body::Relays {
                version,
                relays: named.clone(),
                addresses: Vec::new(),
            };
            match self.seal_and_queue(contact, body, now) {
                Ok(_) => told += 1,
                // Only cancelled sessions left: nothing to send on.
                Err(MessagingError::BadMessage(_)) => {}
                Err(e) => return Err(e),
            }
        }
        self.db.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'relays'",
            params![seal::seal(
                &self.keys.seal,
                OWN_RELAYS_AAD,
                &versioned_relays(version, relays)
            )?],
        )?;
        // Pins of relays no longer on the list go: one added back later is
        // seen afresh.
        let mut pins = self.relay_pins()?;
        pins.retain(|(endpoint, _)| relays.contains(endpoint));
        self.save_pins(&pins)?;
        let mut keys = self.relay_key_pins()?;
        keys.retain(|(endpoint, _)| relays.contains(endpoint));
        self.save_key_pins(&keys)?;
        // Members of groups we run who aren't contacts learn it from the
        // roster (ADR 0044); the admins of groups we are in, from our
        // answer again, naming our group mailboxes' new addresses.
        self.relays_changed(None)?;
        self.rejoin_due()?;
        Ok(told)
    }

    /// Stores a message under its contact. The sealed value carries the
    /// direction and our clock, and its associated data names the contact
    /// (by identity key) and the message, so a stored message can't be
    /// moved to another conversation or turned around.
    fn store_message(
        &self,
        contact: &ContactRecord,
        outgoing: bool,
        payload: &Payload,
        now: u64,
    ) -> Result<Received, MessagingError> {
        let mut id_data = contact.curve.to_vec();
        id_data.push(u8::from(outgoing));
        id_data.extend_from_slice(&payload.msg_id);
        let tag = self.keys.tag("message", &id_data);
        let mut plain = Zeroizing::new(Vec::with_capacity(SECRET_CAPACITY));
        plain.push(u8::from(outgoing));
        plain.extend_from_slice(&now.to_le_bytes());
        payload.encode(&mut plain);
        let sealed = seal::seal(
            &self.keys.seal,
            &message_aad(&contact.curve_tag, &tag),
            &plain,
        )?;
        let inserted = self.db.execute(
            "INSERT OR IGNORE INTO messages (contact, tag, body) VALUES (?1, ?2, ?3)",
            params![contact.id, tag.to_vec(), sealed],
        )?;
        if inserted == 0 {
            return Ok(Received::Duplicate);
        }
        // Writing to someone means having read what came before.
        if outgoing {
            self.set_read_mark(contact.id, self.db.last_insert_rowid())?;
        }
        Ok(Received::Message {
            contact: contact.id,
            message: Box::new(StoredMessage {
                outgoing,
                sent_at: payload.sent_at,
                stored_at: now,
                msg_id: payload.msg_id,
                body: payload.body.clone(),
            }),
        })
    }

    pub fn contacts(&self) -> Result<Vec<Contact>, MessagingError> {
        let mut stmt = self.db.prepare(
            "SELECT c.id, c.curve_tag, c.record, c.name,
                    NOT EXISTS (SELECT 1 FROM sessions s WHERE s.contact = c.id),
                    c.relays
             FROM contacts c ORDER BY c.id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, Vec<u8>>(5)?,
            ))
        })?;
        let sessions = self.session_records("1 = 1", &0)?;
        let waiting: std::collections::BTreeMap<i64, i64> = {
            let mut stmt = self
                .db
                .prepare("SELECT contact, COUNT(*) FROM outbox WHERE ready = 0 GROUP BY contact")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut out = Vec::new();
        for row in rows {
            let (id, tag, sealed, name, no_session, relays) = row?;
            let relays = self.open_relays(&record_aad("relays", &tag), &relays)?.1;
            let plain = seal::open(&self.keys.seal, &record_aad("contact", &tag), &sealed)?;
            let record = ContactRecord::decode(id, array32(&tag)?, &plain)?;
            let name = seal::open(&self.keys.seal, &record_aad("name", &tag), &name)?;
            let unread: i64 = self.db.query_row(
                "SELECT COUNT(*) FROM messages WHERE contact = ?1 AND id > ?2",
                params![id, self.read_mark(id)?],
                |row| row.get(0),
            )?;
            out.push(Contact {
                id,
                unread: usize::try_from(unread).unwrap_or(usize::MAX),
                name: String::from_utf8(name.to_vec())
                    .map_err(|_| MessagingError::Corrupt("name".into()))?,
                ed25519: record.ed25519,
                curve25519: record.curve,
                added: record.added,
                confirmed: record.confirmed,
                needs_reconnect: no_session
                    || sessions.iter().all(|s| s.contact != id || s.cancelled),
                // Waiting on a session we started again after a restore.
                reconnecting: sessions
                    .iter()
                    .filter(|s| s.contact == id && s.again && s.is_pending())
                    .map(|s| s.active)
                    .min(),
                pending: sessions
                    .iter()
                    .filter(|s| s.contact == id && s.is_pending())
                    .count(),
                relays,
                waiting: waiting
                    .get(&id)
                    .map_or(0, |n| usize::try_from(*n).unwrap_or(usize::MAX)),
            });
        }
        Ok(out)
    }

    /// Marks a contact's messages read, up to the newest now. The mark is a
    /// message row number per contact, kept in the clear like the rows
    /// themselves.
    pub fn mark_read(&self, contact: i64) -> Result<(), MessagingError> {
        let newest: Option<i64> = self.db.query_row(
            "SELECT MAX(id) FROM messages WHERE contact = ?1",
            params![contact],
            |row| row.get(0),
        )?;
        match newest {
            Some(id) => self.set_read_mark(contact, id),
            None => Ok(()),
        }
    }

    fn read_mark(&self, contact: i64) -> Result<i64, MessagingError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![format!("read/{contact}")],
                |row| row.get(0),
            )
            .optional()?;
        // A damaged mark counts everything as unread rather than breaking
        // the contact list.
        Ok(value
            .and_then(|bytes| u64_at(&bytes, 0).ok())
            .map_or(0, |id| i64::try_from(id).unwrap_or(i64::MAX)))
    }

    fn set_read_mark(&self, contact: i64, id: i64) -> Result<(), MessagingError> {
        let id = u64::try_from(id).unwrap_or(0);
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![format!("read/{contact}"), id.to_le_bytes().to_vec()],
        )?;
        Ok(())
    }

    /// A contact's messages, oldest first: the newest `limit` of them.
    pub fn messages(&self, contact: i64, limit: u32) -> Result<Vec<StoredMessage>, MessagingError> {
        let contact = self
            .load_contact("id = ?1", &contact)?
            .ok_or(MessagingError::NoContact)?;
        let mut stmt = self.db.prepare(
            "SELECT tag, body FROM messages WHERE contact = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![contact.id, limit], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (tag, sealed) = row?;
            let plain = seal::open(
                &self.keys.seal,
                &message_aad(&contact.curve_tag, &tag),
                &sealed,
            )?;
            let (head, rest) = plain
                .split_first()
                .ok_or_else(|| MessagingError::Corrupt("message".into()))?;
            let stored_at = u64_at(rest, 0)?;
            let payload = Payload::from_bytes(&rest[8..])
                .map_err(|_| MessagingError::Corrupt("message".into()))?;
            out.push(StoredMessage {
                outgoing: *head != 0,
                sent_at: payload.sent_at,
                stored_at,
                msg_id: payload.msg_id,
                body: payload.body,
            });
        }
        out.reverse();
        Ok(out)
    }

    /// The backup: our identity (in vodozemac's dehydrated-device format),
    /// our name, our home relays, our contacts' public keys and names, the
    /// identity's number and Ed25519 key (what a search ranks backups by)
    /// and the backup counter, sealed under keys from the recovery seed
    /// ([`BackupKeys::from_seed`]). Sessions, message history and one-time
    /// keys are not in it.
    pub fn backup(&self, keys: &BackupKeys) -> Result<Vec<u8>, MessagingError> {
        Ok(self.backup_with(keys, self.backup_counter()?)?.0)
    }

    /// How many times this store has been opened and closed by the app
    /// (ADR 0039): the app keeps a copy outside the file, in the wallet's
    /// encrypted safety file, and refuses a store whose count is behind it
    /// (an older copy put back by accident, which would make Olm reuse
    /// message keys). Not a defence against someone who edits the files.
    pub fn generation(&self) -> Result<u64, MessagingError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'generation'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match value {
            None => Ok(0),
            Some(bytes) => u64_at(&bytes, 0),
        }
    }

    /// Counts one more opening (or closing) and returns the new count:
    /// one more than before, and at least `at_least` (a store made fresh
    /// starts above any count recorded for the wallet, so it is never taken
    /// for an older copy).
    pub fn raise_generation(&self, at_least: u64) -> Result<u64, MessagingError> {
        let next = self.generation()?.saturating_add(1).max(at_least);
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('generation', ?1)",
            params![next.to_le_bytes().to_vec()],
        )?;
        Ok(next)
    }

    /// Counts one more opening and returns the new count.
    pub fn bump_generation(&self) -> Result<u64, MessagingError> {
        let next = self.generation()?.saturating_add(1);
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('generation', ?1)",
            params![next.to_le_bytes().to_vec()],
        )?;
        Ok(next)
    }

    /// Which of the wallet's chat identities this store holds: 1 for the
    /// first (and for a store from before identities were numbered), higher
    /// for one started fresh in place of another. A restore takes the
    /// backup of the highest-numbered identity it finds, so an older
    /// identity's backup never comes back in place of a newer one, whatever
    /// the clocks (ADR 0039).
    pub fn identity_number(&self) -> Result<u64, MessagingError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'identity_number'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match value {
            None => Ok(FIRST_IDENTITY),
            Some(bytes) => u64_at(&bytes, 0),
        }
    }

    /// The last backup's counter (0 before any).
    fn backup_counter(&self) -> Result<u64, MessagingError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'backup_counter'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match value {
            None => Ok(0),
            Some(bytes) => u64_at(&bytes, 0),
        }
    }

    /// Makes this the wallet's latest chat identity, numbered above `newer`
    /// (the number of another identity of the wallet's seen on a relay),
    /// when the user chooses to keep using this one. Never lowers the
    /// number. Returns the new one.
    pub fn outrank(&self, newer: u64) -> Result<u64, MessagingError> {
        let next = newer.saturating_add(1).max(self.identity_number()?);
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('identity_number', ?1)",
            params![next.to_le_bytes().to_vec()],
        )?;
        Ok(next)
    }

    fn set_backup_counter(&self, counter: u64) -> Result<(), MessagingError> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('backup_counter', ?1)",
            params![counter.to_le_bytes().to_vec()],
        )?;
        Ok(())
    }

    /// A new backup for our relays (ADR 0038, M2d), in chunks for the
    /// backup's mailbox ([`BackupKeys::slot_address`]): its counter (the
    /// time, or one more than the last, so it stays ahead after a restore),
    /// its ID, and the chunks. A restore takes the backup of the highest
    /// identity number, then the highest counter, it finds
    /// ([`FoundBackup::rank`]).
    pub fn backup_chunks(
        &self,
        keys: &BackupKeys,
        now: u64,
    ) -> Result<backup::BackupChunks, MessagingError> {
        let counter = now.max(self.backup_counter()?.saturating_add(1));
        let (sealed, groups_left_out) = self.backup_with(keys, counter)?;
        let id = seal::random16()?;
        let chunks = backup::split(&sealed, id, &keys.chunk)?;
        self.set_backup_counter(counter)?;
        Ok(backup::BackupChunks {
            identity_number: self.identity_number()?,
            identity: self.ed25519(),
            counter,
            id,
            chunks,
            groups_left_out,
        })
    }

    /// The backups in `chunks` (fetched from one relay's backup mailbox;
    /// hostile) that open under `keys`.
    pub fn found_backups(keys: &BackupKeys, chunks: &[Vec<u8>]) -> Vec<FoundBackup> {
        backup::assemble(chunks, &keys.chunk)
            .into_iter()
            .filter_map(|(id, sealed)| {
                let inner = seal::open(&keys.container, BACKUP_AAD, &sealed).ok()?;
                let value: serde_json::Value = serde_json::from_slice(&inner).ok()?;
                // Read as `restore` reads them, so a backup it would refuse
                // never outranks one it would take (it checks the rest).
                let (identity_number, identity) = match value["version"].as_u64() {
                    Some(1) => (FIRST_IDENTITY, None),
                    Some(2..=4) => (
                        value["identity_number"].as_u64()?,
                        Some(array32(&hex::decode(value["ed25519"].as_str()?).ok()?).ok()?),
                    ),
                    _ => return None,
                };
                Some(FoundBackup {
                    id,
                    identity_number,
                    identity,
                    counter: value["counter"].as_u64().unwrap_or(0),
                    sealed,
                })
            })
            .collect()
    }

    /// Of the backups in `chunks` (see [`Self::found_backups`]), the one a
    /// restore takes ([`FoundBackup::rank`]). Fetch from each relay apart,
    /// and take the highest across them: one relay's chunks then can't spoil
    /// another's.
    pub fn best_backup(keys: &BackupKeys, chunks: &[Vec<u8>]) -> Option<FoundBackup> {
        Self::found_backups(keys, chunks)
            .into_iter()
            .max_by_key(FoundBackup::rank)
    }

    /// The sealed backup, and how many groups didn't fit in it.
    fn backup_with(
        &self,
        keys: &BackupKeys,
        counter: u64,
    ) -> Result<(Vec<u8>, usize), MessagingError> {
        // One-time keys belong to invites, which a restore doesn't bring
        // back; leaving them out also means a stolen backup can't open
        // first messages sent to them.
        let mut identity = Account::from_pickle(self.account.pickle());
        let invites: Vec<(Vec<u8>, Vec<u8>)> = {
            let mut stmt = self.db.prepare("SELECT tag, sealed FROM invites")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        for (tag, sealed) in &invites {
            let invite = self.open_invite(tag, sealed)?;
            identity.remove_one_time_key(Curve25519PublicKey::from_bytes(invite.one_time_key));
        }
        for key in identity.one_time_keys().into_values() {
            identity.remove_one_time_key(key);
        }
        let dehydrated = identity
            .to_dehydrated_device(&keys.identity)
            .map_err(|_| MessagingError::Crypto)?;
        let mut contacts: Vec<serde_json::Value> = Vec::new();
        for c in self.contacts()? {
            // What it takes to start again with them without an invite (ADR
            // 0041): their relays, their mailbox for us, their fallback key.
            let (relays_version, relays) = self.contact_relays(c.id)?;
            let fallback = self.contact_fallback(c.id)?.map(
                |(version, key)| serde_json::json!({ "version": version, "key": hex::encode(key) }),
            );
            let inbox = self.contact_inbox(c.id)?;
            // Where that mailbox is on each relay (ADR 0086 item 12): the
            // addresses as one hex string, and the relays only when they
            // aren't the contact's (they almost always are), to keep the
            // backup small. Left out for an older wallet's mailbox. Older
            // restores ignore it.
            let inbox_book = match &inbox {
                Some(handle) => self.book(handle)?.map(|(version, book_relays, addresses)| {
                    let mut b = serde_json::json!({
                        "version": version,
                        "addresses": hex::encode(addresses.concat()),
                    });
                    if book_relays != relays {
                        b["relays"] = book_relays.into();
                    }
                    b
                }),
                None => None,
            };
            contacts.push(serde_json::json!({
                "curve25519": hex::encode(c.curve25519),
                "ed25519": hex::encode(c.ed25519),
                "name": c.name,
                "added": c.added,
                "confirmed": c.confirmed,
                "relays_version": relays_version,
                "relays": relays,
                "inbox": inbox.map(hex::encode),
                "inbox_book": inbox_book,
                "fallback": fallback,
            }));
        }
        let own_fallback = self.own_fallback_record()?.map(|(version, key, made)| {
            serde_json::json!({ "version": version, "key": hex::encode(key), "made": made })
        });
        let mut value = serde_json::json!({
                "version": 4,
                // Contacts' mailboxes are kept with their addresses on each
                // relay (ADR 0086 item 12): `inbox_book`.
                "books": true,
                "groups": serde_json::Value::Null,
                "own_fallback": own_fallback,
                "identity_number": self.identity_number()?,
                "ed25519": hex::encode(self.ed25519()),
                "identity": { "ciphertext": dehydrated.ciphertext, "nonce": dehydrated.nonce },
                "name": self.name()?,
                "relays": self.relays()?,
                "relays_version": self.own_relays()?.0,
                "counter": counter,
                "contacts": contacts,
        });
        // Groups (ADR 0045, version 4): sealed apart (their mailbox keys are
        // never in this tree), in the room the rest leaves, as hex.
        let mut size = ByteCount(0);
        serde_json::to_writer(&mut size, &value)
            .map_err(|_| MessagingError::Corrupt("backup".into()))?;
        let room = backup::MAX_BACKUP_BYTES.saturating_sub(size.0 + SEAL_OVERHEAD + 64);
        let budget = (room / 2).saturating_sub(SEAL_OVERHEAD);
        let (groups, left_out) = self.backup_groups(budget)?;
        if groups.len() > 2 {
            value["groups"] =
                hex::encode(seal::seal(&keys.container, BACKUP_GROUPS_AAD, &groups)?).into();
        }
        let inner = secret_json(&value, "backup")?;
        Ok((seal::seal(&keys.container, BACKUP_AAD, &inner)?, left_out))
    }

    /// Creates a chat store at `path` from a backup (refusing, like
    /// [`Self::create`], if anything is there). The identity is the same, so
    /// contacts recognise us; contacts come back without sessions
    /// ([`Contact::needs_reconnect`]). No invites are open, so nothing old
    /// can start a session. The whole backup is checked before anything is
    /// written.
    pub fn restore(
        path: &Path,
        store_key: &[u8; 32],
        keys: &BackupKeys,
        backup: &[u8],
    ) -> Result<Self, MessagingError> {
        let inner = seal::open(&keys.container, BACKUP_AAD, backup)?;
        let value: serde_json::Value =
            serde_json::from_slice(&inner).map_err(|_| MessagingError::Corrupt("backup".into()))?;
        // Version 1 came before identities were numbered: the first.
        let version = value["version"].as_u64();
        let identity_number = match version {
            Some(1) => FIRST_IDENTITY,
            Some(2..=4) => value["identity_number"]
                .as_u64()
                .ok_or_else(|| MessagingError::Corrupt("backup".into()))?,
            _ => return Err(MessagingError::Corrupt("backup version".into())),
        };
        // Version 3 brings what it takes to start again with each contact
        // without an invite (ADR 0041).
        let reconnects = matches!(version, Some(3 | 4));
        let text = |v: &serde_json::Value| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| MessagingError::Corrupt("backup".into()))
        };
        let short = |name: String| {
            if name.chars().count() > payload::MAX_NAME_CHARS {
                Err(MessagingError::Corrupt("backup".into()))
            } else {
                Ok(name)
            }
        };
        let account = Account::from_dehydrated_device(
            &text(&value["identity"]["ciphertext"])?,
            &text(&value["identity"]["nonce"])?,
            &keys.identity,
        )
        .map_err(|_| MessagingError::Crypto)?;
        // The identity the backup names (what a search ranked it by) is the
        // one inside it.
        if version != Some(1) {
            let named = hex::decode(text(&value["ed25519"])?)
                .map_err(|_| MessagingError::Corrupt("backup".into()))?;
            if named.as_slice() != account.ed25519_key().as_bytes() {
                return Err(MessagingError::Corrupt("backup".into()));
            }
        }
        let own_name = short(text(&value["name"])?)?;
        let own_relays: Vec<String> = match &value["relays"] {
            serde_json::Value::Null => Vec::new(),
            serde_json::Value::Array(list) => list.iter().map(text).collect::<Result<_, _>>()?,
            _ => return Err(MessagingError::Corrupt("backup".into())),
        };
        if !payload::valid_relays(&own_relays) {
            return Err(MessagingError::Corrupt("backup".into()));
        }
        // Without it, contacts would ignore our next change of relays as
        // older than one they have.
        let own_relays_version = value["relays_version"].as_u64().unwrap_or(0);
        let counter = value["counter"].as_u64().unwrap_or(0);
        let hex32 = |v: &serde_json::Value| -> Result<[u8; 32], MessagingError> {
            let bytes =
                hex::decode(text(v)?).map_err(|_| MessagingError::Corrupt("backup".into()))?;
            array32(&bytes)
        };
        let own_fallback = match &value["own_fallback"] {
            serde_json::Value::Null => None,
            f if reconnects => Some((
                f["version"]
                    .as_u64()
                    .ok_or_else(|| MessagingError::Corrupt("backup".into()))?,
                hex32(&f["key"])?,
                f["made"].as_u64().unwrap_or(0),
            )),
            _ => None,
        };
        // Kept only if the identity brought back can open a session started
        // with it (the backup's word against the identity itself); and as
        // made at time 0, so it is replaced on the first round after a
        // restore (it sat in a backup, which may be an older one).
        let own_fallback = own_fallback
            .filter(|(_, key, _)| fallback_opens(&account, key))
            .map(|(version, key, _)| (version, key, 0));
        let mut contacts = Vec::new();
        for c in value["contacts"]
            .as_array()
            .ok_or_else(|| MessagingError::Corrupt("backup".into()))?
        {
            let key = |field: &str| -> Result<[u8; 32], MessagingError> {
                let bytes = hex::decode(text(&c[field])?)
                    .map_err(|_| MessagingError::Corrupt("backup".into()))?;
                array32(&bytes)
            };
            let mut contact = BackupContact {
                curve: key("curve25519")?,
                ed25519: key("ed25519")?,
                name: short(text(&c["name"])?)?,
                added: c["added"].as_u64().unwrap_or(0),
                confirmed: c["confirmed"].as_bool().unwrap_or(false),
                relays: (0, Vec::new()),
                reconnect: ReconnectInfo::default(),
                inbox_book: (0, Vec::new(), Vec::new()),
            };
            if reconnects {
                let relays: Vec<String> = match &c["relays"] {
                    serde_json::Value::Array(list) => {
                        list.iter().map(text).collect::<Result<_, _>>()?
                    }
                    _ => return Err(MessagingError::Corrupt("backup".into())),
                };
                if !payload::valid_relays(&relays) {
                    return Err(MessagingError::Corrupt("backup".into()));
                }
                contact.relays = (c["relays_version"].as_u64().unwrap_or(0), relays);
                contact.reconnect.inbox = match &c["inbox"] {
                    serde_json::Value::Null => None,
                    inbox => Some(hex32(inbox)?),
                };
                // From backups made since ADR 0086 item 12; absent before.
                contact.inbox_book = match &c["inbox_book"] {
                    serde_json::Value::Null => (0, Vec::new(), Vec::new()),
                    b => {
                        let relays: Vec<String> = match &b["relays"] {
                            serde_json::Value::Array(list) => {
                                list.iter().map(text).collect::<Result<_, _>>()?
                            }
                            // The contact's relays.
                            serde_json::Value::Null => contact.relays.1.clone(),
                            _ => return Err(MessagingError::Corrupt("backup".into())),
                        };
                        let joined = hex::decode(text(&b["addresses"])?)
                            .map_err(|_| MessagingError::Corrupt("backup".into()))?;
                        let addresses = joined
                            .chunks(32)
                            .map(array32)
                            .collect::<Result<Vec<_>, _>>()?;
                        if !payload::valid_relays(&relays)
                            || joined.len() % 32 != 0
                            || addresses.is_empty()
                            || addresses.len() != relays.len()
                        {
                            return Err(MessagingError::Corrupt("backup".into()));
                        }
                        (b["version"].as_u64().unwrap_or(0), relays, addresses)
                    }
                };
                // A backup from before kept no addresses: "again" would go to
                // the handle, which a contact on a newer wallet doesn't read.
                // Such a contact needs a new invite, and is shown so (no
                // session, nothing to start again with).
                if value["books"].as_bool() != Some(true) {
                    contact.reconnect.inbox = None;
                }
                contact.reconnect.fallback = match &c["fallback"] {
                    serde_json::Value::Null => None,
                    f => Some((
                        f["version"]
                            .as_u64()
                            .ok_or_else(|| MessagingError::Corrupt("backup".into()))?,
                        hex32(&f["key"])?,
                    )),
                };
            }
            if contacts
                .iter()
                .any(|known: &BackupContact| known.curve == contact.curve)
            {
                return Err(MessagingError::Corrupt("backup".into()));
            }
            contacts.push(contact);
        }
        // Version 4 brings groups (ADR 0045): only those whose admin is us,
        // or a contact the backup keeps.
        let known: Vec<([u8; 32], [u8; 32])> = contacts
            .iter()
            .filter(|c| c.confirmed)
            .map(|c| (c.curve, c.ed25519))
            .collect();
        let groups = match (&value["groups"], version) {
            (serde_json::Value::String(sealed), Some(4)) => {
                let sealed =
                    hex::decode(sealed).map_err(|_| MessagingError::Corrupt("backup".into()))?;
                let plain = seal::open(&keys.container, BACKUP_GROUPS_AAD, &sealed)?;
                group::BackupGroup::parse(
                    &plain,
                    &account.curve25519_key().to_bytes(),
                    account.ed25519_key().as_bytes(),
                    &known,
                )?
            }
            (serde_json::Value::Null, _) => Vec::new(),
            _ => return Err(MessagingError::Corrupt("backup".into())),
        };
        let chat = Self::build(
            path,
            store_key,
            account,
            identity_number,
            &own_name,
            &(own_relays_version, own_relays),
            &contacts,
            own_fallback,
            &groups,
        )?;
        // The next backup counts on from this one.
        chat.set_backup_counter(counter)?;
        Ok(chat)
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.checkpoint();
    }
}

/// Whether `body` is of the second form (types 14 to 19, ADR 0086 item
/// 12): it names a mailbox's address on each relay. Only those decode with
/// addresses.
fn names_addresses(body: &Body) -> bool {
    match body {
        Body::Hello { addresses, .. }
        | Body::Welcome { addresses, .. }
        | Body::Relays { addresses, .. }
        | Body::Again { addresses, .. }
        | Body::GroupJoin { addresses, .. } => !addresses.is_empty(),
        Body::GroupRoster { members, .. } => members.iter().any(|m| !m.addresses.is_empty()),
        _ => false,
    }
}

/// Where an invite's first message goes: its relays, at its mailbox's
/// address on each (or its one address, from an older wallet).
fn invite_targets(invite: &Invite) -> Targets {
    hello_targets(&invite.mailbox, &invite.relays, &invite.addresses)
}

/// Where a mailbox named with `relays` and `addresses` (or, in the older
/// form, none: its handle everywhere) is.
fn hello_targets(handle: &[u8; 32], relays: &[String], addresses: &[[u8; 32]]) -> Targets {
    if addresses.len() == relays.len() && !addresses.is_empty() {
        (relays.to_vec(), addresses.to_vec())
    } else {
        (relays.to_vec(), vec![*handle; relays.len()])
    }
}

/// A message's associated data: its contact (by identity key's index) and
/// its own index.
fn message_aad(curve_tag: &[u8; 32], tag: &[u8]) -> Vec<u8> {
    let mut id = curve_tag.to_vec();
    id.extend_from_slice(tag);
    record_aad("message", &id)
}

/// Whether `account` can open a session started with its fallback key
/// `key` (tried on a copy, with a throwaway sender).
fn fallback_opens(account: &Account, key: &[u8; 32]) -> bool {
    let mut trial = Account::from_pickle(account.pickle());
    let sender = Account::new();
    let Ok(mut session) = sender.create_outbound_session(
        SessionConfig::version_1(),
        account.curve25519_key(),
        Curve25519PublicKey::from_bytes(*key),
    ) else {
        return false;
    };
    let Ok(OlmMessage::PreKey(first)) = session.encrypt(b"check") else {
        return false;
    };
    trial
        .create_inbound_session(SessionConfig::version_1(), sender.curve25519_key(), &first)
        .is_ok()
}

/// About a group, to a contact: queued apart ([`Queue::Control`]).
fn is_group_control(body: &Body) -> bool {
    matches!(
        body,
        Body::GroupInvite { .. }
            | Body::GroupJoin { .. }
            | Body::GroupRoster { .. }
            | Body::GroupLeave { .. }
            | Body::GroupEpoch { .. }
    )
}

/// What the chat core sends by itself, never the app, and never keeps in a
/// conversation's history.
fn is_control(body: &Body) -> bool {
    matches!(
        body,
        Body::Hello { .. }
            | Body::Welcome { .. }
            | Body::Relays { .. }
            | Body::Keys { .. }
            | Body::Again { .. }
            | Body::GroupInvite { .. }
            | Body::GroupJoin { .. }
            | Body::GroupRoster { .. }
            | Body::GroupLeave { .. }
            | Body::LinkHello { .. }
            | Body::GroupEpoch { .. }
    )
}

fn encrypt(session: &mut Session, payload: &Payload) -> Result<Vec<u8>, MessagingError> {
    let plaintext = payload_bytes(payload);
    let message = session
        .encrypt(plaintext.as_slice())
        .map_err(|_| MessagingError::Crypto)?;
    let (kind, body) = message.to_parts();
    Ok(Envelope {
        kind: u8::try_from(kind).map_err(|_| MessagingError::Crypto)?,
        body,
    }
    .to_bytes())
}

#[cfg(test)]
mod tests;
