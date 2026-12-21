//! The chat relay's store (ADR 0038): sealed envelopes held for mailboxes
//! until their owner reads them or they expire.
//!
//! Everything here comes from strangers. Before an envelope is stored it
//! must fit the size limits, carry a stamp meeting the relay's terms, pass
//! the poster's rate limits, and fit both its mailbox's caps and the whole
//! store's. A full mailbox or store refuses new envelopes; it never pushes
//! out held ones, so a flood can't erase real messages.
//!
//! The relay can't read envelopes and never learns who posts, or whose a
//! mailbox is. Envelopes are filed under relay IDs (salted with this relay's
//! own random salt). Reading and deleting need the owner's proof: a
//! signature by the mailbox's key over this relay's salt and a challenge
//! made for the connection, so the key never leaves its owner and a proof
//! is of no use elsewhere. The relay does see which mailboxes an address
//! reads (ADR 0038, Known limits).
//!
//! An envelope that was read is deleted but its hash is kept until it would
//! have expired, so posting it again (a replay, or a sender retrying) does
//! not deliver it twice.
//!
//! Every operation does bounded work: a fetch reads at most a few hundred
//! index entries (plus expired ones not yet cleared), and clearing expired
//! records goes in small batches, from the node's timer, with the lock let
//! go between them.
//!
//! Filling the whole relay (pentest 2026-10, F-24; ADR 0086 item 14): a
//! relay ID nobody has fetched in the last
//! [`RelayConfig::fetched_within_secs`] holds at most
//! [`RelayConfig::unfetched_mailbox_bytes`], so mailboxes nobody reads any
//! more can't keep much. It doesn't stop a flood: an attacker can mark an
//! ID of its own (one stamped post, then a fetch with a key it made), and
//! spreading junk over many IDs costs the same per byte. What sets that
//! cost is the store's cap, the stamp rising as the store fills, and the
//! stamp rising one bit for each doubling of the last 10 minutes' posts over
//! the day's average, at most [`MAX_SURGE_BITS`].
//!
//! Official rooms (`keystead_wire::room`; WIRING.md "Chat: official
//! channels"), when [`RelayConfig::rooms`] names the node's network: the
//! few fixed relay IDs of its rooms hold public messages instead of sealed
//! envelopes. Anyone may read them (a fetch names a room with
//! `room::room_reader`, in place of a proof), nobody may delete from them,
//! and a post is stored only when it is a valid room message for that room
//! (`room::check`: the format, the signature, and, in the team room, the
//! network's team key) with the room stamp (`room::room_stamp_bits`). A full
//! room drops its oldest messages first, so a room never stops taking
//! posts; the team room can't be crowded out, since only the team can post
//! there. Room messages live [`RelayConfig::retention_secs`], the team
//! room's a year. A node with rooms off treats those IDs as mailboxes, as
//! before, and a room reader as a proof that fails.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, VerifyingKey};
use keystead_wire::offer;
use keystead_wire::relay::{
    envelope_hash, mailbox_address, proof_message, relay_id, stamp_bits_for, MailboxProof,
    PostResult, RelayItem, RelayTerms, MAX_ACK, MAX_FETCH_MAILBOXES, MAX_ITEMS, MAX_ITEMS_BYTES,
    MAX_RELAY_ENVELOPE, MIN_RELAY_ENVELOPE,
};
use keystead_wire::room::{self, Network, Room, MAX_ROOM_MESSAGE, TEAM_ROOM_RETENTION_SECS};
use keystead_wire::stamp;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Rows};

/// Bumped when the store's layout changes. 2 adds when each relay ID was
/// last fetched (ADR 0086 item 14); a layout-1 store gains it on opening.
const SCHEMA_VERSION: i64 = 2;
/// When each relay ID was last fetched by its owner (a proof that holds),
/// to the hour: an ID not fetched lately holds only the smaller quota.
const FETCHED_TABLE: &str = "CREATE TABLE IF NOT EXISTS fetched (
    relay_id BLOB PRIMARY KEY, at INTEGER NOT NULL);
    CREATE INDEX IF NOT EXISTS fetched_by_time ON fetched (at);";
/// Records cleared in one batch, and envelope bytes: with `secure_delete`
/// and full syncs, the cost follows the bytes, so both are bounded and the
/// lock is held only briefly.
const PRUNE_BATCH_ROWS: usize = 1_000;
const PRUNE_BATCH_BYTES: u64 = 8 * 1024 * 1024;
/// Batches one [`Relay::maintain`] runs, and for how long at most; the rest
/// wait for the next run.
const PRUNE_BATCHES_PER_RUN: usize = 100;
const PRUNE_RUN_TIME: Duration = Duration::from_secs(1);
/// The pause between batches, in which waiting posts and fetches go first.
const PRUNE_PAUSE: Duration = Duration::from_millis(5);
/// The write-ahead log is cut back to this after a large clearing.
const JOURNAL_SIZE_LIMIT: u64 = 64 * 1024 * 1024;
/// The window posts are counted in.
const RATE_WINDOW_SECS: u64 = 60;
/// The open rooms together hold at most this fraction of the store's
/// bytes (one quarter).
const ROOMS_SHARE: u64 = 4;
/// How much more a whole block of addresses (an IPv4 /16, an IPv6 /48) may
/// post than one address.
const BLOCK_RATE_FACTOR: u32 = 16;
/// How much more an IPv6 /32 (a provider's allocation) may post than one
/// /48 (ADR 0086): /48s are cheap, so without it one provider's customer
/// could post from as many /48s as it can rent (pentest F-24).
const WIDE_RATE_FACTOR: u32 = 4;
/// The rate sketches: this many rows of this many counters each.
const SKETCH_DEPTH: usize = 4;
const SKETCH_WIDTH: usize = 4_096;
/// The most the post rate adds to the stamp (ADR 0086 item 14).
pub const MAX_SURGE_BITS: u32 = 4;
/// The post rate is counted per minute, over a day.
const SURGE_MINUTES: usize = 24 * 60;
/// The recent window compared with the day's average: 10 minutes.
const SURGE_RECENT_MINUTES: usize = 10;
/// A relay ID's last fetch is written again only once it is this old, so a
/// mailbox fetched every 30 seconds costs a write an hour, not a round.
const FETCH_MARK_SECS: u64 = 60 * 60;
/// Marks of IDs not fetched within the window cleared in one batch.
const FETCHED_PRUNE_ROWS: i64 = 1_000;

const DAY: u64 = 24 * 60 * 60;

/// What a relay operator can set (`kstd-node --relay-*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayConfig {
    /// Stamp difficulty asked of every post while the store is less than
    /// half full. It rises by 2 bits at half full and 4 at three quarters
    /// (never above 24), so filling a relay gets dearer as it fills.
    pub stamp_bits: u32,
    /// How long an unread envelope is kept.
    pub retention_secs: u64,
    /// Envelope bytes held in all. Records, read ones included, the indexes
    /// and the write-ahead log (up to 64 MiB) take space on top: about 100
    /// bytes a record.
    pub max_bytes: u64,
    /// Records held in all, read ones (kept as hashes) included.
    pub max_rows: u64,
    /// Unread envelopes one mailbox may hold.
    pub mailbox_items: u64,
    /// Unread envelope bytes one mailbox may hold.
    pub mailbox_bytes: u64,
    /// Posts from one address per minute (an IPv6 address counts by its
    /// /64, which one home or server usually has to itself). A whole block
    /// (IPv4 /16, IPv6 /48) may post 16 times as many.
    pub posts_per_minute: u32,
    /// Unread envelope bytes a relay ID may hold while nobody has fetched
    /// it within [`Self::fetched_within_secs`] (ADR 0086 item 14): mailboxes
    /// nobody fetches any more can't take much of the store (an attacker can
    /// still mark an ID of its own, for one stamped post). Past it a post is
    /// answered "mailbox full".
    pub unfetched_mailbox_bytes: u64,
    /// How recent a fetch must be for a relay ID to hold its full
    /// [`Self::mailbox_bytes`].
    pub fetched_within_secs: u64,
    /// Posts in 10 minutes below which the post rate never raises the
    /// stamp, however quiet the day was: a relay just started, or a quiet
    /// one, doesn't make its first burst of honest posts dear.
    pub surge_floor: u64,
    /// The network whose official rooms this relay holds; `None`: no rooms
    /// (their IDs are mailboxes like any other).
    pub rooms: Option<Network>,
    /// Messages one room holds at most; past it the oldest goes.
    pub room_items: u64,
    /// Message bytes one room holds at most; past it the oldest go.
    pub room_bytes: u64,
    /// Posts to the open rooms from one address per minute, counted apart
    /// and on top of [`Self::posts_per_minute`] (ADR 0101 #2): a room
    /// is read by everyone, so one address can't push its history
    /// out at the mailboxes' rate. A block may post 16 times as
    /// many, as for mailboxes.
    pub room_posts_per_minute: u32,
}

impl Default for RelayConfig {
    fn default() -> Self {
        RelayConfig {
            stamp_bits: 18,
            retention_secs: 30 * DAY,
            max_bytes: 1024 * 1024 * 1024,
            max_rows: 4_000_000,
            mailbox_items: 1_000,
            mailbox_bytes: 4 * 1024 * 1024,
            posts_per_minute: 120,
            unfetched_mailbox_bytes: 1024 * 1024,
            fetched_within_secs: 7 * DAY,
            surge_floor: 1_000,
            rooms: None,
            room_items: 5_000,
            room_bytes: 8 * 1024 * 1024,
            room_posts_per_minute: 6,
        }
    }
}

impl RelayConfig {
    fn check(&self) -> Result<(), RelayError> {
        if self.stamp_bits > stamp::MAX_BITS {
            // Clients refuse to work that hard, so every post would fail.
            return Err(RelayError::Config("the stamp may ask for at most 24 bits"));
        }
        if self.retention_secs == 0 || self.retention_secs > 365 * DAY {
            return Err(RelayError::Config(
                "envelopes must be kept between 1 second and 1 year",
            ));
        }
        if self.max_bytes == 0
            || self.max_rows == 0
            || self.mailbox_items == 0
            || self.mailbox_bytes == 0
            || self.posts_per_minute == 0
            || self.unfetched_mailbox_bytes == 0
            || self.fetched_within_secs == 0
            || self.surge_floor == 0
            || self.room_items == 0
            || self.room_bytes < MAX_ROOM_MESSAGE as u64
            || self.room_posts_per_minute == 0
        {
            return Err(RelayError::Config("relay limits must be above zero"));
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("relay store: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("the relay store is open in another program")]
    InUse,
    #[error("the relay store has layout {0}; this node reads layout {SCHEMA_VERSION}")]
    Version(i64),
    #[error("the relay store is damaged: {0}")]
    Corrupt(&'static str),
    #[error("relay settings: {0}")]
    Config(&'static str),
    #[error("the system's random number generator failed")]
    Randomness,
}

/// What the store holds, kept in memory so posts don't add it up each time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Records, read ones included.
    pub rows: u64,
    /// Unread envelope bytes.
    pub bytes: u64,
}

pub struct Relay {
    config: RelayConfig,
    /// This relay's salt for relay IDs and proofs, made with the store.
    salt: [u8; 32],
    /// A leaf lock: nothing else is locked while it is held.
    inner: Mutex<Inner>,
}

struct Inner {
    db: Connection,
    usage: Usage,
    rate: Rate,
    /// Room posts, counted apart (ADR 0101 #2).
    room_rate: Rate,
    surge: Surge,
    /// Fetch marks held (the `fetched` table's rows), kept in memory so a
    /// mark doesn't count them each time; at most `max_rows`.
    marks: u64,
}

/// SQLite integers are signed; times and sizes here are far below the
/// limit, and anything larger is clamped rather than wrapped.
fn int(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn in_use(e: rusqlite::Error) -> RelayError {
    match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => RelayError::InUse,
        _ => RelayError::Db(e),
    }
}

/// The next (arrival number, size) from one mailbox's list.
fn next_entry(rows: &mut Rows<'_>) -> Result<Option<(u64, u64)>, rusqlite::Error> {
    Ok(match rows.next()? {
        Some(row) => Some((unsigned(row.get(0)?), unsigned(row.get(1)?))),
        None => None,
    })
}

/// A random challenge, for tests only: a node's challenge is its
/// connection's handshake hash (ADR 0040), never one made apart from it.
#[cfg(test)]
pub(crate) fn new_challenge() -> Result<[u8; 32], RelayError> {
    let mut challenge = [0u8; 32];
    getrandom::getrandom(&mut challenge).map_err(|_| RelayError::Randomness)?;
    Ok(challenge)
}

impl Relay {
    /// Opens the store at `path`, creating it if there is none.
    pub fn open(path: &Path, config: RelayConfig, now: u64) -> Result<Relay, RelayError> {
        config.check()?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::ZERO)?;
        // One node per store. EXCLUSIVE before WAL: no shared-memory index,
        // and the lock is held until the connection closes. FULL: a post
        // answered "stored" survives a power cut. secure_delete: read
        // envelopes don't linger in free pages.
        db.execute_batch(&format!(
            "PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA secure_delete = ON;
             PRAGMA synchronous = FULL;
             PRAGMA journal_size_limit = {JOURNAL_SIZE_LIMIT};"
        ))
        .map_err(in_use)?;
        db.execute_batch("PRAGMA journal_mode = WAL;")
            .map_err(in_use)?;
        db.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
            .map_err(in_use)?;

        let tx = db.transaction()?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => {
                // seq: AUTOINCREMENT, so a number is never reused and a
                // client's cursor never skips a new envelope. items_live
                // covers unread envelopes only, with what fetches and caps
                // read, so read ones (kept as hashes) cost them nothing and
                // they never touch the table.
                tx.execute_batch(&format!(
                    "CREATE TABLE meta (name TEXT PRIMARY KEY, value BLOB NOT NULL);
                     CREATE TABLE items (
                         seq INTEGER PRIMARY KEY AUTOINCREMENT,
                         relay_id BLOB NOT NULL,
                         hash BLOB NOT NULL,
                         envelope BLOB,
                         size INTEGER NOT NULL,
                         received INTEGER NOT NULL,
                         expires INTEGER NOT NULL,
                         UNIQUE (relay_id, hash)
                     );
                     CREATE INDEX items_live ON items (relay_id, seq, size, expires)
                         WHERE envelope IS NOT NULL;
                     CREATE INDEX items_by_expiry ON items (expires);
                     {FETCHED_TABLE}
                     PRAGMA user_version = {SCHEMA_VERSION};"
                ))?;
                let mut salt = [0u8; 32];
                getrandom::getrandom(&mut salt).map_err(|_| RelayError::Randomness)?;
                tx.execute(
                    "INSERT INTO meta (name, value) VALUES ('salt', ?1)",
                    [salt.as_slice()],
                )?;
            }
            // Layout 1: when each ID was last fetched is new. None has been
            // yet, so each holds the smaller quota until its owner fetches.
            1 => tx.execute_batch(&format!(
                "{FETCHED_TABLE} PRAGMA user_version = {SCHEMA_VERSION};"
            ))?,
            SCHEMA_VERSION => {}
            other => return Err(RelayError::Version(other)),
        }
        let salt: Vec<u8> =
            tx.query_row("SELECT value FROM meta WHERE name = 'salt'", [], |row| {
                row.get(0)
            })?;
        let salt =
            <[u8; 32]>::try_from(salt.as_slice()).map_err(|_| RelayError::Corrupt("salt"))?;
        tx.commit()?;

        let mut inner = Inner {
            db,
            usage: Usage::default(),
            rate: Rate::new(),
            room_rate: Rate::new(),
            surge: Surge::new(now),
            marks: 0,
        };
        // Everything that expired while the node was down, batch by batch
        // (nothing else is waiting yet). Old fetch marks are left for the
        // timer: there are at most `max_rows` of them, and they don't hold
        // up opening.
        while inner.prune(now, None)? {}
        inner.usage = inner.usage_from_disk()?;
        inner.marks = unsigned(
            inner
                .db
                .query_row("SELECT COUNT(*) FROM fetched", [], |row| row.get(0))?,
        );
        Ok(Relay {
            config,
            salt,
            inner: Mutex::new(inner),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every change is one transaction, so the store is consistent even
        // if another thread panicked while holding the lock.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stamp asked of posts now: more as the store fills, and as posts
    /// come faster than usual (`surge` bits, at most [`MAX_SURGE_BITS`]).
    fn stamp_bits(&self, usage: Usage, surge: u32) -> u32 {
        let fill = |used: u64, max: u64| {
            if used.saturating_mul(4) >= max.saturating_mul(3) {
                4
            } else if used.saturating_mul(2) >= max {
                2
            } else {
                0
            }
        };
        let extra =
            fill(usage.bytes, self.config.max_bytes).max(fill(usage.rows, self.config.max_rows));
        (self.config.stamp_bits + extra + surge.min(MAX_SURGE_BITS)).min(stamp::MAX_BITS)
    }

    /// The terms for a connection whose proofs sign `challenge`. The post
    /// rate is as of the latest time the relay saw (a post, or
    /// [`Relay::maintain`], which the node runs every 30 seconds), so the
    /// stamp asked is what a post now is checked against. A first message
    /// needs [`keystead_wire::relay::FIRST_MESSAGE_EXTRA_BITS`] more.
    pub fn terms(&self, challenge: [u8; 32]) -> RelayTerms {
        let bits = {
            let inner = self.lock();
            self.stamp_bits(inner.usage, inner.surge.bits(self.config.surge_floor))
        };
        RelayTerms {
            salt: self.salt,
            challenge,
            // At most 24.
            stamp_bits: u8::try_from(bits).unwrap_or(u8::MAX),
            max_envelope: u32::try_from(MAX_RELAY_ENVELOPE).unwrap_or(u32::MAX),
            retention_secs: self.config.retention_secs,
        }
    }

    /// The ID the mailbox with public key `public` is filed under here.
    pub fn relay_id_for(&self, public: &[u8; 32]) -> [u8; 32] {
        relay_id(&self.salt, &mailbox_address(public))
    }

    /// The relay ID `proof` opens on the connection with `challenge`, if
    /// its signature holds. Checked before the store is locked.
    fn opened(&self, proof: &MailboxProof, challenge: &[u8; 32]) -> Option<[u8; 32]> {
        let key = VerifyingKey::from_bytes(&proof.public).ok()?;
        let signature = Signature::from_bytes(&proof.signature);
        key.verify_strict(
            &proof_message(&self.salt, challenge, &proof.public),
            &signature,
        )
        .ok()?;
        Some(self.relay_id_for(&proof.public))
    }

    /// Takes an envelope for the mailbox whose relay ID is `id`, posted from
    /// `from` with stamp `nonce`.
    pub fn post(
        &self,
        from: IpAddr,
        id: &[u8; 32],
        envelope: &[u8],
        nonce: u64,
        now: u64,
    ) -> PostResult {
        if let Some(network) = self.config.rooms {
            if let Some(room) = room::room_of(network, id) {
                let retention = self.room_retention(room);
                let valid = |m: &[u8]| {
                    room::check(m, network, room, now, Some(now.saturating_sub(retention))).is_ok()
                };
                return self.post_room(
                    from,
                    id,
                    envelope,
                    nonce,
                    now,
                    room_limits(retention),
                    valid,
                );
            }
            // The self-custody swap board's rooms (`keystead_wire::offer`):
            // the same stamp, rate limits and share of the store as the open
            // chat rooms, each room kept as long as its messages matter.
            if let Some(room) = offer::room_of(network, id) {
                let retention = room.retention();
                let valid = |m: &[u8]| {
                    offer::check(m, network, room, now, Some(now.saturating_sub(retention))).is_ok()
                };
                let limits = RoomLimits {
                    max_size: offer::MAX_SWAP_MESSAGE,
                    retention,
                };
                return self.post_room(from, id, envelope, nonce, now, limits, valid);
            }
        }
        if !(MIN_RELAY_ENVELOPE..=MAX_RELAY_ENVELOPE).contains(&envelope.len()) {
            return PostResult::BadSize;
        }
        // The work shown, worked out before taking the lock.
        let work = stamp::bits(id, envelope, nonce);
        let mut inner = self.lock();
        let rate = inner.rate.slots(from, now);
        if !inner.rate.has_room(&rate, self.config.posts_per_minute) {
            return PostResult::RateLimited;
        }
        inner.surge.advance(now);
        // Against the stamp asked now, more for a first message. Only a
        // stamped post counts towards the rate limits and the post rate,
        // so they can't be filled for free.
        let asked = self.stamp_bits(inner.usage, inner.surge.bits(self.config.surge_floor));
        if work < stamp_bits_for(asked, envelope) {
            return PostResult::BadStamp;
        }
        inner.rate.add(&rate);
        inner.surge.add();
        inner
            .store(&self.config, id, envelope, now)
            .unwrap_or(PostResult::Failed)
    }

    /// How long a room's messages are kept: the team room's a year (only
    /// the team posts there), the others' as the relay's envelopes.
    fn room_retention(&self, room: Room) -> u64 {
        if room.is_team() {
            TEAM_ROOM_RETENTION_SECS
        } else {
            self.config.retention_secs
        }
    }

    /// A post to an official room or a swap-board room: the same size
    /// floor, rate limits and post-rate counting as any post, plus the
    /// rooms' own lower rate limit (ADR 0101 #2), the room stamp, and only
    /// a message `valid` accepts (the room's own check) is stored.
    #[allow(clippy::too_many_arguments)]
    fn post_room(
        &self,
        from: IpAddr,
        id: &[u8; 32],
        message: &[u8],
        nonce: u64,
        now: u64,
        limits: RoomLimits,
        valid: impl Fn(&[u8]) -> bool,
    ) -> PostResult {
        if !(MIN_RELAY_ENVELOPE..=limits.max_size).contains(&message.len()) {
            return PostResult::BadSize;
        }
        let work = stamp::bits(id, message, nonce);
        // The least any room post needs, checked before anything dearer:
        // a post without it is refused without a signature check.
        if work < room::room_stamp_bits(self.config.stamp_bits) {
            return PostResult::BadStamp;
        }
        let retention = limits.retention;
        // The signature check, the dearest part, before taking the lock
        // every post and fetch waits for. Dated within what the room keeps,
        // so an old message can't be brought back once it has gone.
        let valid = valid(message);
        let mut inner = self.lock();
        let rate = inner.rate.slots(from, now);
        let room_rate = inner.room_rate.slots(from, now);
        if !inner.rate.has_room(&rate, self.config.posts_per_minute)
            || !inner
                .room_rate
                .has_room(&room_rate, self.config.room_posts_per_minute)
        {
            return PostResult::RateLimited;
        }
        inner.surge.advance(now);
        let asked = self.stamp_bits(inner.usage, inner.surge.bits(self.config.surge_floor));
        if work < room::room_stamp_bits(asked) {
            return PostResult::BadStamp;
        }
        // Stamped: it counts, whatever it holds.
        inner.rate.add(&rate);
        inner.room_rate.add(&room_rate);
        inner.surge.add();
        if !valid {
            return PostResult::Refused;
        }
        inner
            .store_room(&self.config, id, message, now, retention)
            .unwrap_or(PostResult::Failed)
    }

    /// The relay ID a fetch's `proof` names, and whether it is a room's: a
    /// known room's for a room reader (no signature needed), or the
    /// mailbox its proof opens.
    fn readable(&self, proof: &MailboxProof, challenge: &[u8; 32]) -> Option<([u8; 32], bool)> {
        if let (Some(network), Some(id)) = (self.config.rooms, room::read_room(proof)) {
            let known =
                room::room_of(network, &id).is_some() || offer::room_of(network, &id).is_some();
            return known.then_some((id, true));
        }
        self.opened(proof, challenge).map(|id| (id, false))
    }

    /// What the mailboxes named by `proofs` (for the connection whose
    /// challenge is `challenge`) hold that arrived after `after`, in order
    /// of arrival, at most [`MAX_ITEMS`] and [`MAX_ITEMS_BYTES`] (but always
    /// at least one if there is one). True when there is more. A mailbox
    /// whose proof fails is left out.
    ///
    /// Only the first [`MAX_FETCH_MAILBOXES`] proofs are read (the wire
    /// format allows no more).
    pub fn fetch(
        &self,
        proofs: &[MailboxProof],
        challenge: &[u8; 32],
        after: u64,
        now: u64,
    ) -> Result<(Vec<RelayItem>, bool), RelayError> {
        let mut named: Vec<([u8; 32], bool)> = proofs
            .iter()
            .take(MAX_FETCH_MAILBOXES)
            .filter_map(|proof| self.readable(proof, challenge))
            .collect();
        named.sort_unstable();
        named.dedup();
        let ids: Vec<[u8; 32]> = named.iter().map(|(id, _)| *id).collect();
        let owned: Vec<[u8; 32]> = named
            .iter()
            .filter(|(_, room)| !room)
            .map(|(id, _)| *id)
            .collect();
        let mut inner = self.lock();
        // Fetched by their owner: these IDs may hold their full quota (ADR
        // 0086 item 14). Best effort: a mark that can't be written (a full
        // disk) never stops the owner reading. Rooms have no owner.
        let _ = inner.mark_fetched(&owned, now, self.config.max_rows);
        // Each mailbox's unread envelopes, in order, along the index of
        // unread ones; merged by arrival number, stopping as soon as the
        // reply is full. So a fetch reads at most MAX_ITEMS + 1 entries
        // plus one per mailbox (and expired ones not cleared yet),
        // whatever the mailboxes hold.
        let mut chosen = Vec::new();
        let mut more = false;
        {
            let mut statements = Vec::with_capacity(ids.len());
            for _ in &ids {
                statements.push(inner.db.prepare(
                    "SELECT seq, size FROM items
                     WHERE relay_id = ?1 AND seq > ?2 AND envelope IS NOT NULL
                       AND expires > ?3
                     ORDER BY seq",
                )?);
            }
            let mut lists = Vec::with_capacity(ids.len());
            for (statement, id) in statements.iter_mut().zip(&ids) {
                lists.push(statement.query(params![id, int(after), int(now)])?);
            }
            let mut heads = Vec::with_capacity(lists.len());
            for list in &mut lists {
                heads.push(next_entry(list)?);
            }
            let mut bytes = 0u64;
            loop {
                let next = heads
                    .iter()
                    .enumerate()
                    .filter_map(|(i, head)| head.map(|entry| (i, entry)))
                    .min_by_key(|(_, (seq, _))| *seq);
                let Some((i, (seq, size))) = next else {
                    break;
                };
                let total = bytes.saturating_add(size);
                if chosen.len() >= MAX_ITEMS
                    || (!chosen.is_empty() && total > MAX_ITEMS_BYTES as u64)
                {
                    more = true;
                    break;
                }
                bytes = total;
                chosen.push(seq);
                heads[i] = next_entry(&mut lists[i])?;
            }
        }
        let mut statement = inner.db.prepare_cached(
            "SELECT relay_id, envelope, received FROM items
             WHERE seq = ?1 AND envelope IS NOT NULL",
        )?;
        let mut items = Vec::with_capacity(chosen.len());
        for seq in chosen {
            let row = statement
                .query_row([int(seq)], |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .optional()?;
            // Only this store writes these rows; a damaged one is skipped.
            if let Some((id, envelope, received)) = row {
                if let Ok(relay_id) = <[u8; 32]>::try_from(id.as_slice()) {
                    items.push(RelayItem {
                        relay_id,
                        seq,
                        received_at: unsigned(received),
                        envelope,
                    });
                }
            }
        }
        Ok((items, more))
    }

    /// Deletes the envelopes named by `hashes` (their SHA-256) from the
    /// mailbox `proof` opens on the connection with `challenge`, keeping
    /// only their hashes until they would have expired. Returns how many
    /// were deleted (none when the proof fails). Only the first [`MAX_ACK`]
    /// are read.
    pub fn ack(
        &self,
        proof: &MailboxProof,
        challenge: &[u8; 32],
        hashes: &[[u8; 32]],
    ) -> Result<usize, RelayError> {
        // Nobody deletes from a room, whatever it names.
        if room::read_room(proof).is_some() {
            return Ok(0);
        }
        let Some(id) = self.opened(proof, challenge) else {
            return Ok(0);
        };
        let mut inner = self.lock();
        let mut freed = 0u64;
        let mut deleted = 0usize;
        let tx = inner.db.transaction()?;
        {
            let mut find = tx.prepare_cached(
                "SELECT seq, size FROM items
                 WHERE relay_id = ?1 AND hash = ?2 AND envelope IS NOT NULL",
            )?;
            let mut forget =
                tx.prepare_cached("UPDATE items SET envelope = NULL, size = 0 WHERE seq = ?1")?;
            for hash in hashes.iter().take(MAX_ACK) {
                let found = find
                    .query_row(params![id, hash], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })
                    .optional()?;
                if let Some((seq, size)) = found {
                    forget.execute([seq])?;
                    freed = freed.saturating_add(unsigned(size));
                    deleted += 1;
                }
            }
        }
        tx.commit()?;
        inner.usage.bytes = inner.usage.bytes.saturating_sub(freed);
        Ok(deleted)
    }

    /// Clears expired records, a small batch at a time, pausing between
    /// batches so posts and fetches waiting for the store get it (a plain
    /// unlock and relock would usually win it back first), and stopping
    /// after [`PRUNE_BATCHES_PER_RUN`] batches or [`PRUNE_RUN_TIME`]. The
    /// node runs it on its own timer. Returns true when more were left for
    /// next time.
    pub fn maintain(&self, now: u64) -> Result<bool, RelayError> {
        // The post rate moves on with the clock, also when nothing is
        // posted, so the terms don't keep asking for a burst long past.
        self.lock().surge.advance(now);
        let started = Instant::now();
        for batch in 0..PRUNE_BATCHES_PER_RUN {
            if batch > 0 {
                if started.elapsed() >= PRUNE_RUN_TIME {
                    return Ok(true);
                }
                thread::sleep(PRUNE_PAUSE);
            }
            if !self
                .lock()
                .prune(now, Some(self.config.fetched_within_secs))?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What the store holds, as counted in memory.
    pub fn usage(&self) -> Usage {
        self.lock().usage
    }

    /// What the store holds, added up from disk: for tests, which check it
    /// against [`Relay::usage`].
    #[doc(hidden)]
    pub fn usage_from_disk(&self) -> Result<Usage, RelayError> {
        self.lock().usage_from_disk()
    }
}

impl Inner {
    /// Notes that `ids` were fetched by their owner at `now`, for those that
    /// hold unread envelopes now: an ID nobody posted to (made up, with a
    /// key made for it) gets no mark, so marks cost a stamped post each and
    /// never outnumber what the store holds. Written only for an ID not
    /// marked in the last [`FETCH_MARK_SECS`], so a mailbox read every round
    /// costs a write an hour. At most `cap` marks: past it the oldest goes.
    /// One transaction.
    fn mark_fetched(&mut self, ids: &[[u8; 32]], now: u64, cap: u64) -> Result<(), RelayError> {
        let tx = self.db.transaction()?;
        let mut marks = self.marks;
        {
            let mut holds = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM items
                 WHERE relay_id = ?1 AND envelope IS NOT NULL AND expires > ?2)",
            )?;
            let mut marked = tx.prepare_cached("SELECT at FROM fetched WHERE relay_id = ?1")?;
            let mut oldest = tx.prepare_cached(
                "DELETE FROM fetched WHERE rowid =
                     (SELECT rowid FROM fetched ORDER BY at LIMIT 1)",
            )?;
            let mut mark = tx.prepare_cached(
                "INSERT INTO fetched (relay_id, at) VALUES (?1, ?2)
                 ON CONFLICT (relay_id) DO UPDATE SET at = excluded.at",
            )?;
            for id in ids {
                let held: bool = holds.query_row(params![id, int(now)], |row| row.get(0))?;
                if !held {
                    continue;
                }
                let at: Option<i64> = marked.query_row([id], |row| row.get(0)).optional()?;
                match at.map(unsigned) {
                    // Marked lately (and not in the future): nothing to do.
                    Some(at) if at <= now && now < at.saturating_add(FETCH_MARK_SECS) => {}
                    Some(_) => {
                        mark.execute(params![id, int(now)])?;
                    }
                    None => {
                        if marks >= cap {
                            marks = marks.saturating_sub(oldest.execute([])? as u64);
                        }
                        mark.execute(params![id, int(now)])?;
                        marks += 1;
                    }
                }
            }
        }
        tx.commit()?;
        self.marks = marks;
        Ok(())
    }

    fn usage_from_disk(&self) -> Result<Usage, RelayError> {
        Ok(self.db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM items",
            [],
            |row| {
                Ok(Usage {
                    rows: unsigned(row.get(0)?),
                    bytes: unsigned(row.get(1)?),
                })
            },
        )?)
    }

    fn store(
        &mut self,
        config: &RelayConfig,
        id: &[u8; 32],
        envelope: &[u8],
        now: u64,
    ) -> Result<PostResult, RelayError> {
        let hash = envelope_hash(envelope);
        let size = envelope.len() as u64;
        let tx = self.db.transaction()?;
        // An expired copy not cleared yet is cleared now: it is no longer
        // served, so it must not make this one "already held".
        let expired = tx
            .query_row(
                "SELECT seq, size FROM items
                 WHERE relay_id = ?1 AND hash = ?2 AND expires <= ?3",
                params![id, hash, int(now)],
                |row| Ok((row.get::<_, i64>(0)?, unsigned(row.get(1)?))),
            )
            .optional()?;
        if let Some((seq, _)) = expired {
            tx.execute("DELETE FROM items WHERE seq = ?1", [seq])?;
        }
        let held = tx
            .query_row(
                "SELECT 1 FROM items WHERE relay_id = ?1 AND hash = ?2",
                params![id, hash],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let mut usage = self.usage;
        if let Some((_, old_size)) = expired {
            usage.rows = usage.rows.saturating_sub(1);
            usage.bytes = usage.bytes.saturating_sub(old_size);
        }
        let result = if held {
            PostResult::AlreadyHeld
        } else {
            // Unread and unexpired envelopes of this mailbox, from the
            // index of unread ones alone: at most its cap, plus expired
            // ones waiting to be cleared.
            let (count, bytes) = tx.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM items
                 WHERE relay_id = ?1 AND envelope IS NOT NULL AND expires > ?2",
                params![id, int(now)],
                |row| Ok((unsigned(row.get(0)?), unsigned(row.get(1)?))),
            )?;
            // Past the smaller quota, only an ID its owner fetched lately
            // may hold more (asked only then, so most posts don't).
            let unfetched = bytes.saturating_add(size) > config.unfetched_mailbox_bytes
                && tx
                    .query_row(
                        "SELECT 1 FROM fetched WHERE relay_id = ?1 AND at > ?2",
                        params![id, int(now.saturating_sub(config.fetched_within_secs))],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_none();
            if count >= config.mailbox_items
                || bytes.saturating_add(size) > config.mailbox_bytes
                || unfetched
            {
                PostResult::MailboxFull
            } else if usage.rows >= config.max_rows
                || usage.bytes.saturating_add(size) > config.max_bytes
            {
                PostResult::RelayFull
            } else {
                tx.execute(
                    "INSERT INTO items (relay_id, hash, envelope, size, received, expires)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        id,
                        hash,
                        envelope,
                        int(size),
                        int(now),
                        int(now.saturating_add(config.retention_secs))
                    ],
                )?;
                usage.rows += 1;
                usage.bytes = usage.bytes.saturating_add(size);
                PostResult::Stored
            }
        };
        tx.commit()?;
        self.usage = usage;
        Ok(result)
    }

    /// Stores a room message, dropping the room's oldest first when it
    /// would be over its caps. One transaction.
    fn store_room(
        &mut self,
        config: &RelayConfig,
        id: &[u8; 32],
        message: &[u8],
        now: u64,
        retention: u64,
    ) -> Result<PostResult, RelayError> {
        let hash = envelope_hash(message);
        let size = message.len() as u64;
        let tx = self.db.transaction()?;
        let copy = tx
            .query_row(
                "SELECT seq, size, expires FROM items WHERE relay_id = ?1 AND hash = ?2",
                params![id, hash],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        unsigned(row.get(1)?),
                        unsigned(row.get(2)?),
                    ))
                },
            )
            .optional()?;
        // An expired copy not cleared yet goes, as for mailboxes; a live
        // one is this message.
        let mut victims: Vec<(i64, u64)> = Vec::new();
        match copy {
            Some((_, _, expires)) if expires > now => return Ok(PostResult::AlreadyHeld),
            Some((seq, old, _)) => victims.push((seq, old)),
            None => {}
        }
        // Everything the room holds, expired records not cleared yet
        // included: the oldest go first until the new one fits. A few
        // dozen per post at most (a post is at most MAX_ROOM_MESSAGE bytes).
        let (mut count, mut bytes) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM items WHERE relay_id = ?1",
            [id],
            |row| Ok((unsigned(row.get(0)?), unsigned(row.get(1)?))),
        )?;
        // The open rooms together hold at most a quarter of the store
        // (`ROOMS_SHARE`), so rooms can't take the room mailboxes need: past
        // it, this room drops its own oldest. The team room isn't counted
        // (only the team posts there).
        let mut room_cap = config.room_bytes;
        if let Some(network) = config.rooms {
            let open = open_rooms(network);
            if open.contains(id) {
                let mut others = 0u64;
                for other in open {
                    if other != *id {
                        let held: i64 = tx.query_row(
                            "SELECT COALESCE(SUM(size), 0) FROM items WHERE relay_id = ?1",
                            [other],
                            |row| row.get(0),
                        )?;
                        others = others.saturating_add(unsigned(held));
                    }
                }
                let share = config.max_bytes / ROOMS_SHARE;
                room_cap = room_cap.min(share.saturating_sub(others));
                if room_cap < size {
                    return Ok(PostResult::RelayFull);
                }
            }
        }
        if let Some((_, old)) = victims.first() {
            count = count.saturating_sub(1);
            bytes = bytes.saturating_sub(*old);
        }
        {
            let mut oldest =
                tx.prepare_cached("SELECT seq, size FROM items WHERE relay_id = ?1 ORDER BY seq")?;
            let mut rows = oldest.query([id])?;
            while count >= config.room_items || bytes.saturating_add(size) > room_cap {
                let Some((seq, old)) = next_entry(&mut rows)? else {
                    break;
                };
                let seq = int(seq);
                if victims.iter().any(|(v, _)| *v == seq) {
                    continue;
                }
                victims.push((seq, old));
                count = count.saturating_sub(1);
                bytes = bytes.saturating_sub(old);
            }
        }
        let mut usage = self.usage;
        for (_, old) in &victims {
            usage.rows = usage.rows.saturating_sub(1);
            usage.bytes = usage.bytes.saturating_sub(*old);
        }
        if usage.rows >= config.max_rows || usage.bytes.saturating_add(size) > config.max_bytes {
            // Nothing is dropped for a post that can't be stored anyway.
            return Ok(PostResult::RelayFull);
        }
        {
            let mut delete = tx.prepare_cached("DELETE FROM items WHERE seq = ?1")?;
            for (seq, _) in &victims {
                delete.execute([seq])?;
            }
        }
        tx.execute(
            "INSERT INTO items (relay_id, hash, envelope, size, received, expires)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                hash,
                message,
                int(size),
                int(now),
                int(now.saturating_add(retention))
            ],
        )?;
        tx.commit()?;
        usage.rows += 1;
        usage.bytes = usage.bytes.saturating_add(size);
        self.usage = usage;
        Ok(PostResult::Stored)
    }

    /// Clears one batch of expired records: up to [`PRUNE_BATCH_ROWS`], and
    /// stopping once [`PRUNE_BATCH_BYTES`] of envelopes are freed; and, with
    /// `marks` (the window a fetch mark counts for), a batch of fetch marks
    /// too old to count. True when more are left.
    fn prune(&mut self, now: u64, marks: Option<u64>) -> Result<bool, RelayError> {
        let tx = self.db.transaction()?;
        let mut batch: Vec<(i64, u64)> = Vec::new();
        let mut more = false;
        {
            let mut statement = tx.prepare_cached(
                "SELECT seq, size FROM items WHERE expires <= ?1 ORDER BY expires LIMIT ?2",
            )?;
            let rows = statement
                .query_map(params![int(now), int(PRUNE_BATCH_ROWS as u64 + 1)], |row| {
                    Ok((row.get::<_, i64>(0)?, unsigned(row.get(1)?)))
                })?;
            let mut bytes = 0u64;
            for row in rows {
                let (seq, size) = row?;
                if batch.len() >= PRUNE_BATCH_ROWS
                    || (!batch.is_empty() && bytes.saturating_add(size) > PRUNE_BATCH_BYTES)
                {
                    more = true;
                    break;
                }
                bytes = bytes.saturating_add(size);
                batch.push((seq, size));
            }
        }
        {
            let mut delete = tx.prepare_cached("DELETE FROM items WHERE seq = ?1")?;
            for (seq, _) in &batch {
                delete.execute([seq])?;
            }
        }
        // Marks too old to count any more, a batch at a time.
        let mut stale = 0;
        if let Some(window) = marks {
            stale = tx.execute(
                "DELETE FROM fetched WHERE rowid IN
                     (SELECT rowid FROM fetched WHERE at <= ?1 LIMIT ?2)",
                params![int(now.saturating_sub(window)), FETCHED_PRUNE_ROWS],
            )?;
            more |= i64::try_from(stale).unwrap_or(i64::MAX) >= FETCHED_PRUNE_ROWS;
        }
        tx.commit()?;
        self.marks = self.marks.saturating_sub(stale as u64);
        let freed = batch
            .iter()
            .fold(0u64, |sum, (_, size)| sum.saturating_add(*size));
        self.usage.rows = self.usage.rows.saturating_sub(batch.len() as u64);
        self.usage.bytes = self.usage.bytes.saturating_sub(freed);
        Ok(more)
    }
}

/// Posts counted per address and per block of addresses, in fixed memory.
///
/// Each count is a count-min sketch: a few rows of counters, each address
/// (or block) adding to one counter per row picked by a keyed hash, its
/// count read as the smallest of them. It never fills up, so no number of
/// addresses can lock others out by taking all the room; collisions can
/// only make a count look higher, and the hash's key is random, so an
/// attacker can't aim them. One address is limited to `posts_per_minute`,
/// a block (IPv4 /16, IPv6 /48) to [`BLOCK_RATE_FACTOR`] times that, and an
/// IPv6 /32 to [`WIDE_RATE_FACTOR`] times a block's.
struct Rate {
    start: u64,
    hasher: RandomState,
    addresses: Box<[[u32; SKETCH_WIDTH]; SKETCH_DEPTH]>,
    blocks: Box<[[u32; SKETCH_WIDTH]; SKETCH_DEPTH]>,
    wide: Box<[[u32; SKETCH_WIDTH]; SKETCH_DEPTH]>,
}

impl Rate {
    fn new() -> Rate {
        Rate {
            start: 0,
            hasher: RandomState::new(),
            addresses: Box::new([[0; SKETCH_WIDTH]; SKETCH_DEPTH]),
            blocks: Box::new([[0; SKETCH_WIDTH]; SKETCH_DEPTH]),
            wide: Box::new([[0; SKETCH_WIDTH]; SKETCH_DEPTH]),
        }
    }

    fn row_slots(&self, key: IpAddr) -> [usize; SKETCH_DEPTH] {
        let mut slots = [0; SKETCH_DEPTH];
        for (row, slot) in slots.iter_mut().enumerate() {
            // Fits: the remainder is below SKETCH_WIDTH.
            *slot = (self.hasher.hash_one((row, key)) % SKETCH_WIDTH as u64) as usize;
        }
        slots
    }

    fn count(sketch: &[[u32; SKETCH_WIDTH]; SKETCH_DEPTH], slots: &[usize; SKETCH_DEPTH]) -> u32 {
        sketch
            .iter()
            .zip(slots)
            .map(|(row, slot)| row[*slot])
            .min()
            .unwrap_or(0)
    }

    /// Adds one (conservatively: only the counters at the smallest value
    /// rise, which keeps collisions from inflating others).
    fn bump(sketch: &mut [[u32; SKETCH_WIDTH]; SKETCH_DEPTH], slots: &[usize; SKETCH_DEPTH]) {
        let least = Self::count(sketch, slots);
        for (row, slot) in sketch.iter_mut().zip(slots) {
            if row[*slot] == least {
                row[*slot] = least.saturating_add(1);
            }
        }
    }

    /// The counters of `from` and its block, starting a new window first
    /// if this one is over.
    fn slots(&mut self, from: IpAddr, now: u64) -> RateSlots {
        if now.saturating_sub(self.start) >= RATE_WINDOW_SECS || now < self.start {
            self.start = now;
            for row in self
                .addresses
                .iter_mut()
                .chain(self.blocks.iter_mut())
                .chain(self.wide.iter_mut())
            {
                row.fill(0);
            }
        }
        let from = from.to_canonical();
        RateSlots {
            address: self.row_slots(address_key(from)),
            block: self.row_slots(block_key(from)),
            wide: wide_key(from).map(|key| self.row_slots(key)),
        }
    }

    /// Whether the address and its blocks may post again, without counting.
    fn has_room(&self, slots: &RateSlots, limit: u32) -> bool {
        let block_limit = limit.saturating_mul(BLOCK_RATE_FACTOR);
        Self::count(&self.addresses, &slots.address) < limit
            && Self::count(&self.blocks, &slots.block) < block_limit
            && slots.wide.as_ref().is_none_or(|wide| {
                Self::count(&self.wide, wide) < block_limit.saturating_mul(WIDE_RATE_FACTOR)
            })
    }

    /// Counts one post.
    fn add(&mut self, slots: &RateSlots) {
        Self::bump(&mut self.addresses, &slots.address);
        Self::bump(&mut self.blocks, &slots.block);
        if let Some(wide) = &slots.wide {
            Self::bump(&mut self.wide, wide);
        }
    }

    /// Checks and counts one post, as [`Relay::post`] does in two steps.
    #[cfg(test)]
    fn allow(&mut self, from: IpAddr, now: u64, limit: u32) -> bool {
        let slots = self.slots(from, now);
        if !self.has_room(&slots, limit) {
            return false;
        }
        self.add(&slots);
        true
    }
}

/// Posts counted per minute over the last day, in fixed memory, for the
/// stamp that rises with the post rate (ADR 0086 item 14): one bit for each
/// doubling of the last 10 minutes' posts over the day's average for 10
/// minutes (never below the configured floor), at most [`MAX_SURGE_BITS`].
/// A flood that fills a relay in minutes pays up to 16 times the work; an
/// honest busy relay, whose average follows its traffic, pays nothing more.
/// Kept in memory: after a restart the day starts empty and the floor
/// rules.
struct Surge {
    /// Posts in each minute, a ring indexed by minute number.
    minutes: Box<[u32; SURGE_MINUTES]>,
    /// The minute number (Unix seconds / 60) the ring is current to.
    current: u64,
    /// The sum of the ring, kept so nothing is added up per post.
    day: u64,
}

impl Surge {
    fn new(now: u64) -> Surge {
        Surge {
            minutes: Box::new([0; SURGE_MINUTES]),
            current: now / 60,
            day: 0,
        }
    }

    fn slot(minute: u64) -> usize {
        // Fits: the remainder is below SURGE_MINUTES.
        (minute % SURGE_MINUTES as u64) as usize
    }

    /// Moves the ring on to `now`, emptying the minutes it passes (all of
    /// them after a day or more). A clock that went back changes nothing.
    fn advance(&mut self, now: u64) {
        let minute = now / 60;
        if minute <= self.current {
            return;
        }
        let gap = minute - self.current;
        if gap >= SURGE_MINUTES as u64 {
            self.minutes.fill(0);
            self.day = 0;
        } else {
            for m in self.current + 1..=minute {
                let slot = &mut self.minutes[Self::slot(m)];
                self.day = self.day.saturating_sub(u64::from(*slot));
                *slot = 0;
            }
        }
        self.current = minute;
    }

    /// Counts one post in the current minute.
    fn add(&mut self) {
        let slot = &mut self.minutes[Self::slot(self.current)];
        *slot = slot.saturating_add(1);
        self.day = self.day.saturating_add(1);
    }

    /// The bits the post rate adds now.
    fn bits(&self, floor: u64) -> u32 {
        let recent: u64 = (0..SURGE_RECENT_MINUTES as u64)
            .map(|back| u64::from(self.minutes[Self::slot(self.current.wrapping_sub(back))]))
            .sum();
        let usual = (self.day / (SURGE_MINUTES / SURGE_RECENT_MINUTES) as u64).max(floor);
        let mut bits = 0;
        while bits < MAX_SURGE_BITS && recent >= usual.saturating_mul(2u64 << bits) {
            bits += 1;
        }
        bits
    }
}

/// Where one poster's counts are, in each sketch.
struct RateSlots {
    address: [usize; SKETCH_DEPTH],
    block: [usize; SKETCH_DEPTH],
    /// IPv6 only: an IPv4 /16 is already a wide block.
    wide: Option<[usize; SKETCH_DEPTH]>,
}

/// An IPv4 address itself, or an IPv6 address's /64.
fn address_key(from: IpAddr) -> IpAddr {
    match from {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// An IPv4 address's /16, or an IPv6 address's /48.
fn block_key(from: IpAddr) -> IpAddr {
    match from {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], 0, 0, 0, 0, 0))
        }
        IpAddr::V4(v4) => {
            let o = v4.octets();
            IpAddr::V4(Ipv4Addr::new(o[0], o[1], 0, 0))
        }
    }
}

/// An IPv6 address's /32; none for IPv4.
fn wide_key(from: IpAddr) -> Option<IpAddr> {
    match from {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            Some(IpAddr::V6(Ipv6Addr::new(s[0], s[1], 0, 0, 0, 0, 0, 0)))
        }
        IpAddr::V4(_) => None,
    }
}

/// What a room post may be: its largest size, and how long it is kept.
struct RoomLimits {
    max_size: usize,
    retention: u64,
}

/// An official chat room's limits, kept `retention` seconds.
fn room_limits(retention: u64) -> RoomLimits {
    RoomLimits {
        max_size: MAX_ROOM_MESSAGE,
        retention,
    }
}

/// The relay IDs of every open room (the chat rooms but the team's, and the
/// swap board's), which together hold at most a share of the store.
fn open_rooms(network: Network) -> Vec<[u8; 32]> {
    Room::ALL
        .into_iter()
        .filter(|room| !room.is_team())
        .map(|room| room::room_relay_id(network, room))
        .chain(
            offer::SwapRoom::ALL
                .into_iter()
                .map(|room| offer::room_relay_id(network, room)),
        )
        .collect()
}

#[cfg(test)]
mod tests;
