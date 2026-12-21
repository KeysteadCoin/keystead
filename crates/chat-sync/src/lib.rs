//! The chat sync engine (ADR 0038, M2c): carries sealed envelopes between a
//! chat store and relays.
//!
//! Each [`ChatSync::sync`] round:
//! 1. asks every one of our home relays for its terms (the connection's
//!    challenge, and the relay's salt, checked against the salt pinned for
//!    it in the chat store);
//! 2. fetches what our mailboxes hold on each relay it trusts, with proofs
//!    signed in the chat store for that relay and connection;
//! 3. reads it, conversations before invites, and acknowledges (deletes
//!    from the relay) only what was read or can never be read; what failed
//!    for a local reason (a full outbox, a storage error) stays on the relay
//!    for next time;
//! 4. posts the outbox to each recipient's home relays, over connections of
//!    its own (never the one that carried our proofs), stamped as each relay
//!    asks (a first message two bits more, as relays require), contacts
//!    taking turns; an entry leaves once most of those relays hold it, or
//!    every one answered and none refused it for now. Only a relay's
//!    acknowledgement counts as holding it: a relay that refused it for now
//!    (full, busy) or couldn't be reached (a connection error, or resting
//!    after one) is tried again on the normal schedule, for up to
//!    [`PARTIAL_RETRY_SECS`] (ADR 0086 item 13).
//!
//! Relays are trusted for nothing. They can drop, delay, repeat, reorder or
//! invent envelopes; the chat store refuses what it can't read and knows
//! copies. The engine's own guards:
//! - **A relay can't borrow another's identity.** Relays have no identity a
//!   wallet can check, so one could pass on another relay's salt and
//!   challenge to get a proof it can use there. Each of our relays' salt is
//!   pinned the first time it is seen, in a round where all our relays
//!   answered and no two showed the same salt; afterwards a relay is read
//!   only while it shows its pinned salt, and one showing a salt pinned to
//!   another relay never is.
//! - **Relays a contact names are public servers.** The TCP connector
//!   refuses loopback, private and link-local addresses named by a contact.
//! - **Bounded work.** A relay that fails is not tried again that round,
//!   and waits longer each time it fails; a round spends a fixed amount of
//!   proof of work and fetches a fixed number of bytes; connections to
//!   contacts' relays close at the end of the round.
//! - **Copies apart.** After the first mailbox a round posts to, each other
//!   mailbox waits a random 2 to 30 seconds (`next_post_at` says when to run
//!   again), so timing doesn't link them for someone watching the network.

pub mod rooms;
pub mod swap_board;
pub mod tcp;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use keystead_messaging::backup::{self, BackupChunks};
use keystead_messaging::payload::MAX_RELAYS;
use keystead_messaging::{BackupKeys, Chat, FoundBackup, MessagingError, Outgoing, Received};
use keystead_wire::relay::{
    envelope_hash, relay_id, stamp_bits_for, MailboxProof, PostResult, RelayItem, RelayTerms,
    MAX_ACK, MAX_FETCH_MAILBOXES,
};
use keystead_wire::stamp;

/// Pages fetched per relay and group of mailboxes in one round.
pub const MAX_PAGES: usize = 20;
/// Envelope bytes fetched in one round, from all relays; the rest comes
/// next round.
pub const MAX_FETCH_BYTES: usize = 32 * 1024 * 1024;
/// The random wait, in seconds, of an entry for another mailbox.
pub const SPACING_SECS: (u64, u64) = (2, 30);
/// The same, for a copy of a group message (ADR 0045): shorter, so a group
/// of 32 hears from one of its members in about a minute, not eight, while
/// the copies still don't all go out at once.
pub const GROUP_SPACING_SECS: (u64, u64) = (1, 4);
/// Tries per post when a relay asks for a higher stamp than it said.
pub const MAX_STAMP_TRIES: usize = 3;
/// Proof-of-work hashes spent on stamps in one round (a few seconds); the
/// rest waits for the next round.
pub const STAMP_BUDGET: u64 = 1 << 25;
/// How long a relay that failed is left alone, doubling each time, up to
/// the maximum.
pub const BACKOFF_SECS: (u64, u64) = (60, 3_600);
/// Stamps remembered, so a post retried later isn't worked out again.
const STAMPS_KEPT: usize = 10_000;
/// Bytes read from one relay's backup mailbox at most.
pub const MAX_SLOT_BYTES: usize = 10 * 1024 * 1024;
/// How long a backup not yet saved everywhere is posted again as it is,
/// rather than made afresh.
const PENDING_BACKUP_SECS: u64 = 24 * 60 * 60;
/// How long an outbox entry some of the recipient's relays hold (fewer than
/// most of them) is posted again to the others that refused it, before it
/// counts as sent: one hostile relay answering "stored" while keeping the
/// others full can't make a message vanish unnoticed (pentest F-23), and a
/// relay that stays full for days can't keep it in the outbox for good. A
/// judgement call, well inside what relays keep (30 days).
pub const PARTIAL_RETRY_SECS: u64 = 3 * 24 * 60 * 60;

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Chat(#[from] MessagingError),
    /// A connection failed, or a relay didn't answer in time.
    #[error("{0}")]
    Network(String),
    /// The system's random number generator failed.
    #[error("the system's random number generator failed")]
    Randomness,
}

/// One connection to one relay. `Send`, so the engine can live in the
/// app's shared state and run on a thread of its own.
pub trait RelayLink: Send {
    /// `None`: not a relay.
    fn terms(&mut self) -> Result<Option<RelayTerms>, SyncError>;
    fn post(
        &mut self,
        relay_id: [u8; 32],
        envelope: &[u8],
        nonce: u64,
    ) -> Result<PostResult, SyncError>;
    fn fetch(
        &mut self,
        proofs: Vec<MailboxProof>,
        after: u64,
    ) -> Result<(Vec<RelayItem>, bool), SyncError>;
    fn ack(&mut self, proof: MailboxProof, hashes: Vec<[u8; 32]>) -> Result<(), SyncError>;
    /// The relay node's key on the encrypted connection (ADR 0040): its
    /// identity, pinned with its salt. None where there is no encrypted
    /// connection (test doubles).
    fn node_key(&self) -> Option<[u8; 32]> {
        None
    }
}

/// Who named a relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    /// Our own home relays: the user's list.
    Own,
    /// A contact's home relays: untrusted.
    Contact,
}

/// Opens connections to relays by their `host:port`.
pub trait Connector: Send {
    fn connect(&mut self, endpoint: &str, named: Named) -> Result<Box<dyn RelayLink>, SyncError>;
}

/// What one round did. Problems name relays and what went wrong, never a
/// key, mailbox or message. (Debug output of what was read shows message
/// types only, never their text.)
#[derive(Debug, Default)]
pub struct SyncReport {
    /// What was read (copies left out).
    pub received: Vec<Received>,
    /// Envelopes that can never be read (forged, tampered, for an invite
    /// already used): acknowledged and dropped.
    pub unreadable: usize,
    /// Of those, ones from a contact whose identity changed: the app warns.
    pub identity_changed: usize,
    /// Outbox entries a relay now holds.
    pub posted: usize,
    /// Outbox entries no relay took this round (kept for the next).
    pub unsent: usize,
    pub problems: Vec<String>,
    /// When an entry held back for spacing is due: run again then.
    pub next_post_at: Option<u64>,
}

struct Link {
    link: Box<dyn RelayLink>,
    terms: RelayTerms,
    /// The node's key on this connection (ADR 0040).
    key: Option<[u8; 32]>,
}

/// One envelope fetched, before it is read.
struct Fetched {
    /// Its mailbox's place in our list (conversations first).
    order: usize,
    endpoint: String,
    seq: u64,
    /// The mailbox's handle, what the chat store reads it by.
    mailbox: [u8; 32],
    /// The address it was fetched at on that relay (its proof deletes it).
    address: [u8; 32],
    envelope: Vec<u8>,
}

/// A relay that failed, left alone until `until`; `wait` is the next wait.
#[derive(Clone, Copy)]
struct Backoff {
    until: u64,
    wait: u64,
}

pub struct ChatSync<C: Connector> {
    connector: C,
    /// Connections to our own relays for fetching, kept between rounds.
    links: BTreeMap<String, Link>,
    /// Relays that failed recently, by endpoint.
    backoff: BTreeMap<String, Backoff>,
    /// Outbox entries held back for spacing, until then (Unix seconds).
    not_before: BTreeMap<i64, u64>,
    /// Outbox entries some of their relays hold, not yet enough. In memory
    /// only: after a restart they are posted to every relay again, and
    /// those holding them answer so.
    holding: BTreeMap<i64, Holding>,
    /// Stamps already worked out: (relay ID, envelope hash, bits) → nonce.
    stamps: BTreeMap<([u8; 32], [u8; 32], u32), u64>,
    /// A backup not yet saved everywhere.
    pending_backup: Option<PendingBackup>,
    /// The highest number of another chat identity of the wallet's whose
    /// backup a relay held when we last saved (see [Self::newer_identity]).
    newer_identity: Option<u64>,
}

/// Errors from reading an envelope that are about this device (storage,
/// a full outbox), not the envelope: it stays on the relay for next time.
fn local(error: &MessagingError) -> bool {
    matches!(
        error,
        MessagingError::Db(_)
            | MessagingError::Io(_)
            | MessagingError::Crypto
            | MessagingError::Randomness
            | MessagingError::OutboxFull
            | MessagingError::Corrupt(_)
            | MessagingError::InUse
            // Readable later (ADR 0041): left for then.
            | MessagingError::Later
            // Our relays aren't pinned yet, so our answer can't name them:
            // read again once they are.
            | MessagingError::RelaysNotReady
    )
}

fn random_u64() -> Result<u64, SyncError> {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes).map_err(|_| SyncError::Randomness)?;
    Ok(u64::from_le_bytes(bytes))
}

fn earliest(slot: &mut Option<u64>, at: u64) {
    *slot = Some(slot.map_or(at, |n| n.min(at)));
}

/// What saving the backup did.
#[derive(Debug, Default)]
pub struct BackupReport {
    /// The new backup's counter.
    pub counter: u64,
    /// Our relays that now hold all of it (and no longer hold older ones).
    pub saved_on: usize,
    /// Every relay we trust now holds it: nothing is left to finish.
    pub complete: bool,
    pub problems: Vec<String>,
}

/// What a restore found on our relays.
#[derive(Debug, Default)]
pub struct Found {
    /// The newest backup that opens under the recovery keys (its sealed
    /// part goes to `Chat::restore`).
    pub backup: Option<FoundBackup>,
    /// The relays also hold a backup of another chat identity of the
    /// wallet's (one replaced by starting fresh, or one started fresh on
    /// another device): worth telling the user which came back.
    pub other_identity: bool,
    /// Relays that were read.
    pub read_from: usize,
    /// The salt each relay read showed: pin them (`Chat::pin_relay`) once
    /// the store is restored, so the first sync trusts what the restore did.
    pub pins: Vec<(String, [u8; 32])>,
    /// The key each relay read proved on its encrypted connection (ADR
    /// 0040): pin them too (`Chat::pin_relay_key`).
    pub key_pins: Vec<(String, [u8; 32])>,
    pub problems: Vec<String>,
}

/// A backup not yet saved on every relay, posted again as it is.
struct PendingBackup {
    backup: BackupChunks,
    made: u64,
    saved_on: BTreeSet<String>,
    /// Relays holding another chat identity's backup that outranks or
    /// rivals ours: left alone, and not tried again for this backup.
    refused: BTreeSet<String>,
}

/// What saving on one relay came to.
enum Saving {
    /// The relay holds it whole.
    Saved,
    /// Not yet (tried again later).
    NotYet,
    /// The relay holds the backup of another chat identity of the wallet's,
    /// numbered this (above ours, or equal to ours but another identity).
    Refused(u64),
}

/// What a post of one entry came to.
struct Posting {
    /// Relays that took it this round (or already had it).
    held_by: Vec<String>,
    /// A relay that saw it didn't take it for now (its mailbox or store
    /// full, busy, or a stamp not met): it is tried again.
    refused: bool,
    /// A relay couldn't be reached (a connection error, or resting after
    /// one): it didn't answer, so it is tried again too, never counted as
    /// having answered (ADR 0086 item 13).
    unanswered: bool,
    /// A relay saw it (whatever it answered).
    reached: bool,
    /// The round's proof-of-work budget ran out.
    out_of_budget: bool,
}

/// An outbox entry some of the recipient's relays hold, not yet enough of
/// them (see [`ChatSync::post`]).
struct Holding {
    relays: BTreeSet<String>,
    /// When a relay first took it.
    since: u64,
}

/// Whether a relay's answer means "not now", worth trying again: a full
/// mailbox may be one a hostile relay keeps full (pentest F-23), a full
/// relay or a busy one may have room later.
fn retry_later(result: PostResult) -> bool {
    matches!(
        result,
        PostResult::MailboxFull
            | PostResult::RelayFull
            | PostResult::RateLimited
            | PostResult::Failed
            | PostResult::BadStamp
    )
}

/// What a relay's refusal of a post means, in plain words for the Chat
/// screen (never the answer's code name).
pub fn post_problem(result: PostResult) -> &'static str {
    match result {
        PostResult::Stored | PostResult::AlreadyHeld => "holds it",
        PostResult::MailboxFull => {
            "the mailbox there is full until its owner's app collects; tried again later"
        }
        PostResult::RelayFull => "the relay is full for now; tried again later",
        PostResult::BadStamp => "asked for more work than was done; tried again later",
        PostResult::BadSize => "refused a message of that size",
        PostResult::RateLimited => {
            "too many messages from this computer just now; tried again later"
        }
        PostResult::NotRelay => "does not relay chat",
        PostResult::Failed => "couldn't store it (a problem on the relay); tried again later",
        PostResult::Refused => "refused it as not a valid post for that channel",
    }
}

/// The state of one round's posting.
struct Round {
    now: u64,
    /// Connections for posting, opened as needed and closed at the end of
    /// the round; `None`: failed this round.
    links: BTreeMap<String, Option<Link>>,
    /// Proof-of-work hashes spent.
    spent: u64,
}

impl<C: Connector> ChatSync<C> {
    pub fn new(connector: C) -> Self {
        ChatSync {
            connector,
            links: BTreeMap::new(),
            backoff: BTreeMap::new(),
            not_before: BTreeMap::new(),
            holding: BTreeMap::new(),
            stamps: BTreeMap::new(),
            pending_backup: None,
            newer_identity: None,
        }
    }

    /// Another chat identity of the wallet's (started fresh on another
    /// device) holds some of our relays, numbered this: our backup isn't
    /// kept there until the user chooses to keep using this chat
    /// (Chat::outrank, then [Self::forget_pending]).
    pub fn newer_identity(&self) -> Option<u64> {
        self.newer_identity
    }

    /// Drops the backup not yet saved everywhere (made before the chat's
    /// identity number changed): the next save makes a new one.
    pub fn forget_pending(&mut self) {
        self.pending_backup = None;
        self.newer_identity = None;
    }

    /// Whether `endpoint` is being left alone after failing.
    fn resting(&self, endpoint: &str, now: u64) -> bool {
        self.backoff.get(endpoint).is_some_and(|b| now < b.until)
    }

    /// Notes that `endpoint` failed: it is left alone a while.
    fn failed(&mut self, endpoint: &str, now: u64, why: String, report: &mut SyncReport) {
        let wait = self
            .backoff
            .get(endpoint)
            .map_or(BACKOFF_SECS.0, |b| b.wait);
        self.backoff.insert(
            endpoint.to_string(),
            Backoff {
                until: now.saturating_add(wait),
                wait: wait.saturating_mul(2).min(BACKOFF_SECS.1),
            },
        );
        report.problems.push(format!("{endpoint}: {why}"));
    }

    /// Opens a connection and reads its terms. `None` (reported) when the
    /// relay can't be used.
    fn open(
        &mut self,
        endpoint: &str,
        named: Named,
        now: u64,
        report: &mut SyncReport,
    ) -> Option<Link> {
        if self.resting(endpoint, now) {
            report
                .problems
                .push(format!("{endpoint}: failed recently; tried again later"));
            return None;
        }
        let opened = self
            .connector
            .connect(endpoint, named)
            .and_then(|mut link| Ok((link.terms()?, link)));
        match opened {
            Ok((Some(terms), link)) if u32::from(terms.stamp_bits) <= stamp::MAX_BITS => {
                self.backoff.remove(endpoint);
                Some(Link {
                    key: link.node_key(),
                    link,
                    terms,
                })
            }
            Ok((Some(_), _)) => {
                self.failed(
                    endpoint,
                    now,
                    "asks for more work than allowed".into(),
                    report,
                );
                None
            }
            Ok((None, _)) => {
                self.failed(endpoint, now, "does not relay chat".into(), report);
                None
            }
            Err(e) => {
                self.failed(endpoint, now, e.to_string(), report);
                None
            }
        }
    }

    /// Opens connections to our relays (those not already open) and returns
    /// the ones we trust this round (see [`Self::trusted`]).
    fn own_links(
        &mut self,
        chat: &Chat,
        now: u64,
        report: &mut SyncReport,
    ) -> Result<Vec<String>, SyncError> {
        let own = chat.relays()?;
        self.links.retain(|endpoint, _| own.contains(endpoint));
        for endpoint in &own {
            if !self.links.contains_key(endpoint) {
                if let Some(link) = self.open(endpoint, Named::Own, now, report) {
                    self.links.insert(endpoint.clone(), link);
                }
            }
        }
        self.trusted(chat, &own, report)
    }

    /// Asks our relays for their terms and pins those seen for the first
    /// time (as a round does, reading and posting nothing): a mailbox is
    /// named only on pinned relays (ADR 0086 item 12), so the app runs this
    /// before making an invite or an answer when none is pinned yet.
    /// Returns the problems seen.
    pub fn pin_own_relays(&mut self, chat: &Chat, now: u64) -> Result<Vec<String>, SyncError> {
        let mut report = SyncReport::default();
        self.own_links(chat, now, &mut report)?;
        Ok(report.problems)
    }

    /// Saves a chat backup on each of our relays we trust (ADR 0038, M2d),
    /// in the backup's mailbox there (its key differs from relay to relay).
    ///
    /// On each relay, over a connection used for nothing else:
    /// 1. whatever is in the mailbox that isn't ours (chunks that don't
    ///    check out under our keys) is deleted, and so is every backup of
    ///    ours but the newest complete one, which stays until the new one
    ///    is whole;
    /// 2. the new backup is posted, if the relay's share of the round's
    ///    proof of work pays for all of it (otherwise not at all: no partial
    ///    sets);
    /// 3. once the relay holds it whole, the older one goes.
    ///
    /// A backup not yet saved on every relay is kept and posted again (the
    /// same one) on the next call, for up to a day. The app runs this after
    /// a change worth keeping (a new contact, new relays), and at least
    /// weekly, well within what relays keep (30 days by default).
    pub fn save_backup(
        &mut self,
        chat: &Chat,
        keys: &BackupKeys,
        now: u64,
    ) -> Result<BackupReport, SyncError> {
        let mut report = SyncReport::default();
        let trusted = self.own_links(chat, now, &mut report)?;
        let mut saved = BackupReport::default();
        if trusted.is_empty() {
            saved.problems = report.problems;
            saved
                .problems
                .push("no relay of yours can keep the backup right now".into());
            return Ok(saved);
        }
        let mut pending = match self.pending_backup.take() {
            Some(pending) if now < pending.made.saturating_add(PENDING_BACKUP_SECS) => pending,
            _ => match chat.backup_chunks(keys, now) {
                Ok(backup) => {
                    self.newer_identity = None;
                    PendingBackup {
                        backup,
                        made: now,
                        saved_on: BTreeSet::new(),
                        refused: BTreeSet::new(),
                    }
                }
                Err(MessagingError::TooLong) => {
                    saved.problems.push(
                        "Your chat backup is too large to keep on your relays: it has too many contacts (a backup holds at most 256 KiB, about 190 contacts with the longest relay names, more with short ones). Remove contacts you no longer use so it fits again.".into(),
                    );
                    return Ok(saved);
                }
                Err(e) => return Err(e.into()),
            },
        };
        saved.counter = pending.backup.counter;
        // Said on every save, new or carried on (ADR 0045).
        if pending.backup.groups_left_out > 0 {
            saved.problems.push(format!(
                "{} of your groups don't fit in the chat backup; a restore won't bring them back",
                pending.backup.groups_left_out
            ));
        }
        let to_save: Vec<String> = trusted
            .iter()
            .filter(|e| !pending.saved_on.contains(*e) && !pending.refused.contains(*e))
            .cloned()
            .collect();
        let share = STAMP_BUDGET / u64::try_from(to_save.len().max(1)).unwrap_or(1);
        for endpoint in to_save {
            let Some((salt, key)) = self.links.get(&endpoint).map(|l| (l.terms.salt, l.key)) else {
                continue;
            };
            match self.save_on(
                &endpoint,
                salt,
                key,
                keys,
                &pending.backup,
                share,
                now,
                &mut report,
            ) {
                Saving::Saved => {
                    pending.saved_on.insert(endpoint);
                }
                Saving::NotYet => {}
                Saving::Refused(number) => {
                    pending.refused.insert(endpoint);
                    self.newer_identity = self.newer_identity.max(Some(number));
                }
            }
        }
        saved.saved_on = trusted
            .iter()
            .filter(|e| pending.saved_on.contains(*e))
            .count();
        // Relays refused for another identity's backup count as done: the
        // backup isn't tried there again (nor every round) until the next
        // one is made.
        let refused = trusted
            .iter()
            .filter(|e| pending.refused.contains(*e))
            .count();
        saved.complete = saved.saved_on + refused == trusted.len();
        if !saved.complete {
            self.pending_backup = Some(pending);
        }
        saved.problems = report.problems;
        Ok(saved)
    }

    /// Saves `backup` on one relay (see [`Self::save_backup`]).
    #[allow(clippy::too_many_arguments)]
    fn save_on(
        &mut self,
        endpoint: &str,
        salt: [u8; 32],
        key: Option<[u8; 32]>,
        keys: &BackupKeys,
        backup: &BackupChunks,
        share: u64,
        now: u64,
        report: &mut SyncReport,
    ) -> Saving {
        match self.save_whole(endpoint, salt, key, keys, backup, share, now, report) {
            Ok(()) => Saving::Saved,
            Err(None) => Saving::NotYet,
            Err(Some(number)) => Saving::Refused(number),
        }
    }

    /// [`Self::save_on`]: `Err(Some(number))` when refused for another
    /// identity's backup, `Err(None)` when not saved yet.
    #[allow(clippy::too_many_arguments)]
    fn save_whole(
        &mut self,
        endpoint: &str,
        salt: [u8; 32],
        key: Option<[u8; 32]>,
        keys: &BackupKeys,
        backup: &BackupChunks,
        share: u64,
        now: u64,
        report: &mut SyncReport,
    ) -> Result<(), Option<u64>> {
        let Some(mut link) = self.open(endpoint, Named::Own, now, report) else {
            return Err(None);
        };
        if link.terms.salt != salt || link.key != key {
            report.problems.push(format!(
                "{endpoint}: shows a different identity; backup not kept there"
            ));
            return Err(None);
        }
        let slot = keys.slot_address(&salt);
        let id_on_relay = relay_id(&salt, &slot);
        let proof = keys.slot_proof(&salt, &link.terms.challenge);
        // 1. What is there: junk and old sets go; the newest of ours stays.
        let held = match fetch_slot(link.link.as_mut(), proof, id_on_relay) {
            Ok(held) => held,
            Err(e) => {
                self.failed(endpoint, now, e.to_string(), report);
                return Err(None);
            }
        };
        let chunks: Vec<Vec<u8>> = held.iter().map(|(_, c)| c.clone()).collect();
        let best = Chat::best_backup(keys, &chunks);
        // A chat started fresh after this one (on another device) has
        // replaced it, or one numbered alike rivals it: its backup is left
        // alone, and this one isn't added. Only the user can settle which
        // to keep (a backup from before identities were named, with no
        // key, is taken for ours, as before).
        if let Some(other) = best.as_ref().filter(|b| {
            b.identity_number > backup.identity_number
                || (b.identity_number == backup.identity_number
                    && b.identity.is_some_and(|key| key != backup.identity))
        }) {
            report.problems.push(format!(
                "{endpoint}: holds the backup of another chat of this wallet (number {}, started on another device); this device's chat (number {}) isn't backed up there",
                other.identity_number, backup.identity_number
            ));
            return Err(Some(other.identity_number));
        }
        let keep = best.map(|b| b.id);
        let unwanted: Vec<[u8; 32]> = held
            .iter()
            .filter(|(_, chunk)| {
                let id = backup::chunk_id(chunk, &keys.chunk);
                id.is_none() || (id != keep && id != Some(backup.id))
            })
            .map(|(hash, _)| *hash)
            .collect();
        if ack_all(link.link.as_mut(), proof, &unwanted).is_err() {
            return Err(None);
        }
        // 2. The new one, all of it or none.
        let mut bits = u32::from(link.terms.stamp_bits);
        let cost = (backup.chunks.len() as u64).saturating_mul(1u64 << bits.min(stamp::MAX_BITS));
        if cost > share {
            report.problems.push(format!(
                "{endpoint}: asks for more work than this round has for it; backup not kept there yet"
            ));
            return Err(None);
        }
        let mut round = Round {
            now,
            links: BTreeMap::new(),
            spent: 0,
        };
        let mut whole = true;
        'chunks: for chunk in &backup.chunks {
            for _ in 0..MAX_STAMP_TRIES {
                let Some(nonce) = self.stamp(&id_on_relay, chunk, bits, &mut round) else {
                    whole = false;
                    break 'chunks;
                };
                match link.link.post(id_on_relay, chunk, nonce) {
                    Ok(result) if result.delivered() => continue 'chunks,
                    Ok(PostResult::BadStamp) => match link.link.terms() {
                        Ok(Some(terms)) if terms.salt == salt => {
                            bits = u32::from(terms.stamp_bits).max(bits + 2);
                            if bits > stamp::MAX_BITS {
                                break;
                            }
                        }
                        _ => break,
                    },
                    Ok(result) => {
                        report
                            .problems
                            .push(format!("{endpoint}: {}", post_problem(result)));
                        break;
                    }
                    Err(e) => {
                        self.failed(endpoint, now, e.to_string(), report);
                        break;
                    }
                }
            }
            whole = false;
            break;
        }
        if !whole {
            return Err(None);
        }
        // 3. Whole: the one kept until now goes.
        if keep.is_some() && keep != Some(backup.id) {
            let older: Vec<[u8; 32]> = held
                .iter()
                .filter(|(_, chunk)| backup::chunk_id(chunk, &keys.chunk) == keep)
                .map(|(hash, _)| *hash)
                .collect();
            let _ = ack_all(link.link.as_mut(), proof, &older);
        }
        Ok(())
    }

    /// One round: fetch and read, then post. `now` is Unix seconds. In
    /// between, once all our relays are pinned, contacts who were given our
    /// mailboxes' handles for a relay not pinned yet are told their
    /// addresses there (`Chat::announce_if_due`, ADR 0086 item 12).
    pub fn sync(&mut self, chat: &mut Chat, now: u64) -> Result<SyncReport, SyncError> {
        let mut report = SyncReport::default();
        self.fetch_and_read(chat, now, &mut report)?;
        chat.announce_if_due(now)?;
        self.post(chat, now, &mut report)?;
        Ok(report)
    }

    /// Which of our relays may be read this round: each must show the salt
    /// pinned for it. A relay seen for the first time is pinned only in a
    /// round where all our relays answered, and only if no other relay
    /// showed (or is pinned to) the same salt.
    fn trusted(
        &mut self,
        chat: &Chat,
        own: &[String],
        report: &mut SyncReport,
    ) -> Result<Vec<String>, SyncError> {
        let pins: BTreeMap<String, [u8; 32]> = chat.relay_pins()?.into_iter().collect();
        let key_pins: BTreeMap<String, [u8; 32]> = chat.relay_key_pins()?.into_iter().collect();
        let shown: BTreeMap<String, [u8; 32]> = own
            .iter()
            .filter_map(|e| self.links.get(e).map(|l| (e.clone(), l.terms.salt)))
            .collect();
        let all_answered = shown.len() == own.len();
        let mut trusted = Vec::new();
        for (endpoint, salt) in &shown {
            let key = self.links.get(endpoint).and_then(|l| l.key);
            let pinned_elsewhere = pins.iter().any(|(e, s)| e != endpoint && s == salt)
                || key.is_some_and(|key| key_pins.iter().any(|(e, k)| e != endpoint && *k == key));
            // Another of our relays showing this salt, or this node key (ADR
            // 0040): one server under two names, or someone passing one off
            // as another.
            let shown_elsewhere = shown.iter().any(|(e, s)| e != endpoint && s == salt)
                || key.is_some_and(|key| {
                    own.iter().any(|e| {
                        e != endpoint && self.links.get(e).and_then(|l| l.key) == Some(key)
                    })
                });
            // The node's key (ADR 0040) must match its pin too. One not yet
            // pinned (first seen, or a store from before encryption) is
            // pinned with the salt, or now.
            let key_ok = match (key_pins.get(endpoint), key) {
                (Some(pinned), Some(key)) => *pinned == key,
                (Some(_), None) => false,
                (None, _) => true,
            };
            match pins.get(endpoint) {
                Some(pin) if pin == salt && !key_ok => report.problems.push(format!(
                    "{endpoint}: its server shows a different key than before; not read (someone may be in between; remove it and add it again if its operator moved it)"
                )),
                Some(pin) if pin == salt => {
                    if let (None, Some(key)) = (key_pins.get(endpoint), key) {
                        chat.pin_relay_key(endpoint, key)?;
                    }
                    trusted.push(endpoint.clone());
                }
                Some(_) => report.problems.push(format!(
                    "{endpoint}: shows a different identity than before; not read (remove it and add it again if its operator reset it)"
                )),
                None if pinned_elsewhere || shown_elsewhere => report.problems.push(format!(
                    "{endpoint}: shows the same identity as another of your relays; not read"
                )),
                // Pinned only once all our relays answered, so one that is
                // down can't have its salt shown by another and the proof
                // for it signed there (review of M2c). Over an encrypted
                // connection (ADR 0040) the challenge is that connection's
                // own handshake, so a relay can't pass on another's: one
                // proving a node key of its own is pinned when it answers,
                // and a dead relay doesn't keep the others unpinned.
                None if !all_answered && key.is_none() => report.problems.push(format!(
                    "{endpoint}: new; read once all your relays have answered"
                )),
                // A key pinned without its salt (a restore that pinned one
                // and not the other) still has to match.
                None if !key_ok => report.problems.push(format!(
                    "{endpoint}: its server shows a different key than before; not read (someone may be in between; remove it and add it again if its operator moved it)"
                )),
                None => {
                    chat.pin_relay(endpoint, *salt)?;
                    if let Some(key) = key {
                        chat.pin_relay_key(endpoint, key)?;
                    }
                    trusted.push(endpoint.clone());
                }
            }
        }
        // A relay not trusted keeps no connection (it may show something
        // else next time), nor does one no longer on our list.
        self.links.retain(|endpoint, _| trusted.contains(endpoint));
        Ok(trusted)
    }

    fn fetch_and_read(
        &mut self,
        chat: &mut Chat,
        now: u64,
        report: &mut SyncReport,
    ) -> Result<(), SyncError> {
        let trusted = self.own_links(chat, now, report)?;
        let mut fetched: Vec<Fetched> = Vec::new();
        let mut fetched_bytes = 0usize;
        let mut proofs_used: BTreeMap<(String, [u8; 32]), MailboxProof> = BTreeMap::new();
        'relays: for endpoint in trusted {
            let Some(link) = self.links.get(&endpoint) else {
                continue;
            };
            let (salt, challenge) = (link.terms.salt, link.terms.challenge);
            // Each mailbox at its address on this relay (and at others it
            // may be posted to: its handle, or where a group's was).
            let proofs = chat.inbox_proofs(&endpoint, &salt, &challenge, now)?;
            let by_id: BTreeMap<[u8; 32], (usize, [u8; 32], [u8; 32])> = proofs
                .iter()
                .enumerate()
                .map(|(i, p)| (relay_id(&salt, &p.address), (i, p.mailbox, p.address)))
                .collect();
            for p in &proofs {
                proofs_used.insert((endpoint.clone(), p.address), p.proof);
            }
            // Acknowledged envelopes are gone from the relay, so every
            // round starts from the beginning: what is there is unread, or
            // was left for a local reason.
            for group in proofs.chunks(MAX_FETCH_MAILBOXES) {
                let group: Vec<MailboxProof> = group.iter().map(|p| p.proof).collect();
                let mut after = 0;
                for _ in 0..MAX_PAGES {
                    if fetched_bytes >= MAX_FETCH_BYTES {
                        report
                            .problems
                            .push("more to read than one round holds; the rest next round".into());
                        break 'relays;
                    }
                    let Some(link) = self.links.get_mut(&endpoint) else {
                        break;
                    };
                    let (items, more) = match link.link.fetch(group.clone(), after) {
                        Ok(page) => page,
                        Err(e) => {
                            self.links.remove(&endpoint);
                            self.failed(&endpoint, now, e.to_string(), report);
                            break;
                        }
                    };
                    let got = items.len();
                    for item in items {
                        after = after.max(item.seq);
                        fetched_bytes = fetched_bytes.saturating_add(item.envelope.len());
                        // An ID we didn't ask about: invented, ignored.
                        if let Some((order, mailbox, address)) = by_id.get(&item.relay_id) {
                            fetched.push(Fetched {
                                order: *order,
                                endpoint: endpoint.clone(),
                                seq: item.seq,
                                mailbox: *mailbox,
                                address: *address,
                                envelope: item.envelope,
                            });
                        }
                    }
                    // "Nothing yet, more to come" (a busy relay) stops here.
                    if !more || got == 0 {
                        break;
                    }
                }
            }
        }
        // Conversations before invites, so messages on their way are read
        // before a first message adds a session (which may drop an old one).
        fetched.sort_by_key(|f| (f.order, f.seq));
        let mut acks: BTreeMap<(String, [u8; 32]), Vec<[u8; 32]>> = BTreeMap::new();
        for item in fetched {
            match chat.receive(&item.mailbox, &item.envelope, now) {
                Ok(Received::Duplicate) => {}
                Ok(received) => report.received.push(received),
                Err(e) if local(&e) => {
                    report
                        .problems
                        .push(format!("a message couldn't be read yet: {e}"));
                    continue;
                }
                Err(MessagingError::IdentityChanged) => {
                    report.unreadable += 1;
                    report.identity_changed += 1;
                }
                Err(_) => report.unreadable += 1,
            }
            acks.entry((item.endpoint, item.address))
                .or_default()
                .push(envelope_hash(&item.envelope));
        }
        for ((endpoint, address), hashes) in acks {
            let Some(proof) = proofs_used.get(&(endpoint.clone(), address)).copied() else {
                continue;
            };
            for chunk in hashes.chunks(MAX_ACK) {
                let Some(link) = self.links.get_mut(&endpoint) else {
                    break;
                };
                if let Err(e) = link.link.ack(proof, chunk.to_vec()) {
                    // Not deleted: read again next round, and known then
                    // as a copy.
                    self.links.remove(&endpoint);
                    self.failed(&endpoint, now, e.to_string(), report);
                    break;
                }
            }
        }
        Ok(())
    }

    fn post(
        &mut self,
        chat: &mut Chat,
        now: u64,
        report: &mut SyncReport,
    ) -> Result<(), SyncError> {
        let outbox = chat.outbox()?;
        let present: BTreeSet<i64> = outbox.iter().map(|o| o.id).collect();
        self.not_before.retain(|id, _| present.contains(id));
        self.holding.retain(|id, _| present.contains(id));
        // Contacts take turns, one entry each per pass, so one whose relays
        // are slow or costly can't hold up the rest.
        let mut queues: BTreeMap<i64, VecDeque<Outgoing>> = BTreeMap::new();
        let mut turn: Vec<i64> = Vec::new();
        for item in outbox {
            if !queues.contains_key(&item.contact) {
                turn.push(item.contact);
            }
            queues.entry(item.contact).or_default().push_back(item);
        }
        let mut round = Round {
            now,
            links: BTreeMap::new(),
            spent: 0,
        };
        let mut mailboxes_this_round: BTreeSet<[u8; 32]> = BTreeSet::new();
        let mut out_of_budget = false;
        while queues.values().any(|q| !q.is_empty()) {
            for contact in &turn {
                let Some(item) = queues.get_mut(contact).and_then(VecDeque::pop_front) else {
                    continue;
                };
                if out_of_budget {
                    report.unsent += 1;
                    continue;
                }
                if let Some(at) = self.not_before.get(&item.id).copied() {
                    if now < at {
                        earliest(&mut report.next_post_at, at);
                        continue;
                    }
                }
                // After the first mailbox this round, another waits a while.
                if !mailboxes_this_round.is_empty() && !mailboxes_this_round.contains(&item.mailbox)
                {
                    // A negative contact is a group's (ADR 0044).
                    let (low, high) = if item.contact < 0 {
                        GROUP_SPACING_SECS
                    } else {
                        SPACING_SECS
                    };
                    let at = now
                        .saturating_add(low)
                        .saturating_add(random_u64()? % (high - low + 1));
                    self.not_before.insert(item.id, at);
                    earliest(&mut report.next_post_at, at);
                    continue;
                }
                let posting = self.post_one(&item, &mut round, report);
                if posting.reached {
                    mailboxes_this_round.insert(item.mailbox);
                }
                if !posting.held_by.is_empty() {
                    self.holding
                        .entry(item.id)
                        .or_insert_with(|| Holding {
                            relays: BTreeSet::new(),
                            since: now,
                        })
                        .relays
                        .extend(posting.held_by.iter().cloned());
                }
                // Sent once most of the recipient's relays hold it, or every
                // one answered and none refused it for now, or it has been
                // tried long enough. Until then those that refused it or
                // couldn't be reached are tried again each round: one relay
                // answering "stored" isn't enough, as it may be the one
                // dropping everything while the others are kept full or cut
                // off (F-23); only an acknowledgement counts.
                let sent = self.holding.get(&item.id).is_some_and(|h| {
                    h.relays.len() > item.relays.len() / 2
                        || (!posting.refused && !posting.unanswered && !posting.out_of_budget)
                        || now >= h.since.saturating_add(PARTIAL_RETRY_SECS)
                });
                if sent {
                    chat.posted(item.id)?;
                    self.not_before.remove(&item.id);
                    self.holding.remove(&item.id);
                    report.posted += 1;
                } else {
                    report.unsent += 1;
                    if let Some(h) = self.holding.get(&item.id) {
                        report.problems.push(format!(
                            "a message is held by {} of its {} relays; the others are tried again",
                            h.relays.len(),
                            item.relays.len()
                        ));
                    }
                }
                if posting.out_of_budget {
                    out_of_budget = true;
                    report
                        .problems
                        .push("this round's proof of work is spent; the rest next round".into());
                }
            }
        }
        // Connections for posting close here (dropped with the round).
        Ok(())
    }

    /// A stamp for `envelope` under `id` at `bits`, remembered; `None` when
    /// the round's budget can't pay for it.
    fn stamp(
        &mut self,
        id: &[u8; 32],
        envelope: &[u8],
        bits: u32,
        round: &mut Round,
    ) -> Option<u64> {
        let key = (*id, envelope_hash(envelope), bits);
        if let Some(nonce) = self.stamps.get(&key) {
            return Some(*nonce);
        }
        let cost = 1u64 << bits.min(stamp::MAX_BITS);
        if round.spent.saturating_add(cost) > STAMP_BUDGET {
            return None;
        }
        round.spent = round.spent.saturating_add(cost);
        let nonce = stamp::make(id, envelope, bits)?;
        if self.stamps.len() >= STAMPS_KEPT {
            self.stamps.clear();
        }
        self.stamps.insert(key, nonce);
        Some(nonce)
    }

    /// Posts one entry to each of its relays that doesn't hold it yet.
    fn post_one(&mut self, item: &Outgoing, round: &mut Round, report: &mut SyncReport) -> Posting {
        let mut posting = Posting {
            held_by: Vec::new(),
            refused: false,
            unanswered: false,
            reached: false,
            out_of_budget: false,
        };
        if item.relays.is_empty() || item.addresses.len() != item.relays.len() {
            report
                .problems
                .push("a message has no relays to go to yet".to_string());
            return posting;
        }
        for (endpoint, address) in item.relays.iter().zip(&item.addresses) {
            if self
                .holding
                .get(&item.id)
                .is_some_and(|h| h.relays.contains(endpoint))
            {
                continue;
            }
            if !round.links.contains_key(endpoint) {
                let opened = self.open(endpoint, Named::Contact, round.now, report);
                round.links.insert(endpoint.clone(), opened);
            }
            let Some(Some(link)) = round.links.get(endpoint) else {
                // Down, or resting after failing: tried again later.
                posting.unanswered = true;
                continue;
            };
            let mut bits = stamp_bits_for(u32::from(link.terms.stamp_bits), &item.envelope);
            // A stamp still not met after the last try: tried again later.
            let mut stamp_unmet = false;
            for _ in 0..MAX_STAMP_TRIES {
                stamp_unmet = false;
                if bits > stamp::MAX_BITS {
                    report
                        .problems
                        .push(format!("{endpoint}: asks for more work than allowed"));
                    break;
                }
                let Some(Some(link)) = round.links.get(endpoint) else {
                    break;
                };
                // The mailbox's address on this relay (ADR 0086 item 12).
                let id = relay_id(&link.terms.salt, address);
                let Some(nonce) = self.stamp(&id, &item.envelope, bits, round) else {
                    posting.out_of_budget = true;
                    return posting;
                };
                let Some(Some(link)) = round.links.get_mut(endpoint) else {
                    break;
                };
                match link.link.post(id, &item.envelope, nonce) {
                    Ok(result) => {
                        posting.reached = true;
                        if result.delivered() {
                            posting.held_by.push(endpoint.clone());
                            break;
                        }
                        if result != PostResult::BadStamp {
                            posting.refused |= retry_later(result);
                            report
                                .problems
                                .push(format!("{endpoint}: {}", post_problem(result)));
                            break;
                        }
                        stamp_unmet = true;
                        // The stamp rose as the relay filled: ask again, and
                        // never less than two bits more.
                        match link.link.terms() {
                            Ok(Some(terms)) => {
                                bits = stamp_bits_for(u32::from(terms.stamp_bits), &item.envelope)
                                    .max(bits + 2);
                                link.terms = terms;
                            }
                            // Stopped relaying: tried again later, like a
                            // relay that is down.
                            Ok(None) => {
                                stamp_unmet = false;
                                posting.unanswered = true;
                                round.links.insert(endpoint.clone(), None);
                                self.failed(endpoint, round.now, "stopped relaying".into(), report);
                                break;
                            }
                            Err(e) => {
                                stamp_unmet = false;
                                posting.unanswered = true;
                                round.links.insert(endpoint.clone(), None);
                                self.failed(endpoint, round.now, e.to_string(), report);
                                break;
                            }
                        }
                    }
                    // No answer: not "didn't take it", just not reached.
                    Err(e) => {
                        posting.unanswered = true;
                        round.links.insert(endpoint.clone(), None);
                        self.failed(endpoint, round.now, e.to_string(), report);
                        break;
                    }
                }
            }
            posting.refused |= stamp_unmet;
        }
        posting
    }
}

/// An envelope in the backup's mailbox, and its hash.
type Held = ([u8; 32], Vec<u8>);

/// What the backup's mailbox on one relay holds, with each envelope's hash:
/// what was posted under `id_on_relay`, up to [`MAX_PAGES`] pages and
/// [`MAX_SLOT_BYTES`].
fn fetch_slot(
    link: &mut dyn RelayLink,
    proof: MailboxProof,
    id_on_relay: [u8; 32],
) -> Result<Vec<Held>, SyncError> {
    let mut held = Vec::new();
    let mut bytes = 0usize;
    let mut after = 0;
    for _ in 0..MAX_PAGES {
        let (items, more) = link.fetch(vec![proof], after)?;
        let got = items.len();
        for item in items {
            after = after.max(item.seq);
            bytes = bytes.saturating_add(item.envelope.len());
            if item.relay_id == id_on_relay {
                held.push((envelope_hash(&item.envelope), item.envelope));
            }
        }
        if !more || got == 0 || bytes >= MAX_SLOT_BYTES {
            break;
        }
    }
    Ok(held)
}

/// Deletes the envelopes named by `hashes` from the mailbox `proof` opens.
fn ack_all(
    link: &mut dyn RelayLink,
    proof: MailboxProof,
    hashes: &[[u8; 32]],
) -> Result<(), SyncError> {
    for chunk in hashes.chunks(MAX_ACK) {
        link.ack(proof, chunk.to_vec())?;
    }
    Ok(())
}

/// Finds the chat backup on our relays, for a restore on a new device
/// (before there is a chat store): the newest one that opens under `keys`
/// (from the recovery words), from the relays the user names (at most 3).
/// Each relay's backups are put together on its own, and the highest rank
/// across them wins (the latest chat identity, then its newest backup), so
/// one relay can't spoil another's.
///
/// With no pins yet, a proof is signed only when every relay named answered
/// and no two showed the same salt, so a relay can't borrow another's
/// identity to read (or delete) the backup there. Nothing is deleted. The
/// salts seen are returned, for the app to pin once the store is restored.
pub fn find_backup<C: Connector>(
    connector: &mut C,
    relays: &[String],
    keys: &BackupKeys,
) -> Result<Found, SyncError> {
    let mut found = Found::default();
    if relays.is_empty() || relays.len() > MAX_RELAYS {
        found
            .problems
            .push("name 1 to 3 of your relays to look for the backup on".into());
        return Ok(found);
    }
    let mut links: Vec<(String, Box<dyn RelayLink>, RelayTerms)> = Vec::new();
    for endpoint in relays {
        let opened = connector
            .connect(endpoint, Named::Own)
            .and_then(|mut link| Ok((link.terms()?, link)));
        match opened {
            Ok((Some(terms), link)) => links.push((endpoint.clone(), link, terms)),
            Ok((None, _)) => found
                .problems
                .push(format!("{endpoint}: does not relay chat")),
            Err(e) => found.problems.push(format!("{endpoint}: {e}")),
        }
    }
    if links.len() < relays.len() {
        found.problems.push(
            "not all your relays answered; try again when they do (leave one out only if you no longer use it)"
                .into(),
        );
        return Ok(found);
    }
    let salts: BTreeSet<[u8; 32]> = links.iter().map(|(_, _, t)| t.salt).collect();
    // Nor two showing one node key (ADR 0040): one server under two names.
    let node_keys: Vec<[u8; 32]> = links.iter().filter_map(|(_, l, _)| l.node_key()).collect();
    let distinct_keys: BTreeSet<&[u8; 32]> = node_keys.iter().collect();
    if salts.len() < links.len() || distinct_keys.len() < node_keys.len() {
        found.problems.push(
            "two of your relays show the same identity; leave out the one you don't trust".into(),
        );
        return Ok(found);
    }
    let mut identities: BTreeSet<(u64, Option<[u8; 32]>)> = BTreeSet::new();
    for (endpoint, link, terms) in &mut links {
        let proof = keys.slot_proof(&terms.salt, &terms.challenge);
        let id_on_relay = relay_id(&terms.salt, &keys.slot_address(&terms.salt));
        match fetch_slot(link.as_mut(), proof, id_on_relay) {
            Ok(held) => {
                found.read_from += 1;
                found.pins.push((endpoint.clone(), terms.salt));
                if let Some(key) = link.node_key() {
                    found.key_pins.push((endpoint.clone(), key));
                }
                let chunks: Vec<Vec<u8>> = held.into_iter().map(|(_, c)| c).collect();
                for backup in Chat::found_backups(keys, &chunks) {
                    identities.insert((backup.identity_number, backup.identity));
                    if found
                        .backup
                        .as_ref()
                        .is_none_or(|b| backup.rank() > b.rank())
                    {
                        found.backup = Some(backup);
                    }
                }
            }
            Err(e) => found.problems.push(format!("{endpoint}: {e}")),
        }
    }
    if let Some(best) = &found.backup {
        // A backup from before identities were named (no key) is taken for
        // the same identity as one of its number.
        found.other_identity = identities.iter().any(|(number, identity)| {
            *number != best.identity_number
                || (identity.is_some() && best.identity.is_some() && *identity != best.identity)
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests;
