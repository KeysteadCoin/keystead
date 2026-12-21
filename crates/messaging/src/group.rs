//! Groups (ADR 0044): one admin, up to [`MAX_GROUP_MEMBERS`] people, every
//! message sealed for each member on an Olm session of its own (vodozemac,
//! as for contacts; never our own protocol).
//!
//! - The admin invites contacts of theirs on their contact sessions. Joining
//!   takes the invitee's say-so ([`Chat::join_group`]); they then answer
//!   with the address of a mailbox of theirs for the group. The admin sends
//!   everyone the roster: each member's identity keys, group mailbox, home
//!   relays and fallback key (ADR 0041), as the admin knows them. Only the
//!   admin's roster says who is in. A roster that couldn't be sent to
//!   someone is owed to them, and sent again until it goes.
//! - Members need not be each other's contacts. Each pair has a session of
//!   its own (a "link"), started from the roster by the member whose
//!   identity key sorts first (or by the other, when the roster has no
//!   fallback key for the second), with the other's fallback key. Until the
//!   other side answers, what is written to them waits here (sealed), not
//!   in the outbox. A link of ours left unanswered, or made for a mailbox or
//!   key the roster no longer names, is started again.
//! - A message goes to each member on their link, so relays never see one
//!   ciphertext posted to several mailboxes, and someone removed simply
//!   gets nothing more: there is no group key to replace.
//!
//! [`Chat::group_upkeep`] runs before each sync round: rosters owed or due,
//! and links to start again.

use std::collections::BTreeSet;

use keystead_common::{Decode, Reader};
use rusqlite::{params, OptionalExtension, ToSql};
use vodozemac::olm::{Account, OlmMessage, Session, SessionConfig, SessionPickle};
use vodozemac::Curve25519PublicKey;
use zeroize::Zeroizing;

use crate::payload::{self, RosterMember, MAX_GROUP_MEMBERS, MAX_GROUP_NAME_CHARS};
use crate::{
    array32, encrypt, payload_bytes, record_aad, seal, secret_json, u64_at, Body, Chat,
    ContactRecord, InboxKey, MessagingError, Outgoing, Payload, Queue, Received, SessionRecord,
    Targets,
};

/// Groups that can be open at once (joined, or being joined): each adds a
/// mailbox to every sync round.
pub const MAX_GROUPS: i64 = 100;
/// Invites waiting for our answer, at most, from one contact and in all:
/// more are refused, so nobody can bury us in them.
const MAX_INVITES_PER_CONTACT: usize = 3;
const MAX_INVITES: usize = 50;
/// Messages to members of one group waiting in the outbox at most.
pub(crate) const MAX_OUTBOX_PER_GROUP: i64 = 2_000;
/// Messages to one member waiting for a session with them at most; beyond
/// it, what we write isn't kept for them (the rest of the group still gets
/// it).
const MAX_WAITING_PER_MEMBER: i64 = 200;
/// A link of ours unanswered this long is started again (their fallback
/// key may have changed, or our first message been lost).
const LINK_RETRY_SECS: u64 = 24 * 60 * 60;
/// We run it: the roster goes out again for changed relays at most this
/// often.
const ROSTER_REFRESH_SECS: u64 = 10 * 60;
/// Joining (or brought back by a restore): our answer goes to the admin
/// again this often until their roster comes.
const REJOIN_SECS: u64 = 24 * 60 * 60;
/// Brought back by a restore: we start a session with every member,
/// whichever key sorts first, for at most this long (ADR 0045).
const RELINK_SECS: u64 = 7 * 24 * 60 * 60;
/// An epoch a member says they hold is believed only up to this far ahead
/// of our clock: one far ahead (a hostile member) would freeze the group.
const EPOCH_AHEAD_SECS: u64 = 7 * 24 * 60 * 60;
/// The groups part of a backup at most (ADR 0045): groups beyond it are
/// left out, and said so.
pub(crate) const GROUP_BACKUP_BYTES: usize = 64 * 1024;
/// When someone leaves a group, each member's mailbox for it moves to a key
/// derived from the new epoch (ADR 0086 item 13), and the one before is
/// still fetched this long, for what was sent before the new roster
/// arrived.
pub const GROUP_MOVE_OVERLAP_SECS: u64 = 48 * 60 * 60;
/// Mailboxes before the current one still fetched at most: each is kept its
/// full [`GROUP_MOVE_OVERLAP_SECS`], and no more people than a group holds
/// can leave it within that time.
const MAX_PREVIOUS_MAILBOXES: usize = MAX_GROUP_MEMBERS;

/// A roster's epoch: one more than the last, or the time if later, so a
/// roster sent after a restore (from a backup's older epoch) still outranks
/// what members have.
fn next_epoch(epoch: u64, now: u64) -> u64 {
    epoch.saturating_add(1).max(now)
}

/// The tables, made when a store is created or first opened after groups
/// came (no change to what was there).
pub(crate) const GROUP_TABLES: &str = "
    -- Each group by the blind index of its admin and ID, and of our mailbox
    -- for it; `active` (joined or being joined) is in the clear for the cap.
    CREATE TABLE IF NOT EXISTS groups (
        id INTEGER PRIMARY KEY, gid_tag BLOB NOT NULL UNIQUE,
        inbox_tag BLOB NOT NULL UNIQUE, active INTEGER NOT NULL,
        record BLOB NOT NULL);
    -- Our session with each member, by the blind index of the group and
    -- their identity key.
    CREATE TABLE IF NOT EXISTS group_links (
        id INTEGER PRIMARY KEY, grp INTEGER NOT NULL,
        member_tag BLOB NOT NULL UNIQUE, record BLOB NOT NULL,
        session BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS group_links_by_group ON group_links (grp);
    -- What we wrote to a member before our session with them worked.
    CREATE TABLE IF NOT EXISTS group_waiting (
        id INTEGER PRIMARY KEY, grp INTEGER NOT NULL,
        member_tag BLOB NOT NULL, sealed BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS group_waiting_by_member ON group_waiting (member_tag);
    CREATE TABLE IF NOT EXISTS group_messages (
        id INTEGER PRIMARY KEY, grp INTEGER NOT NULL,
        tag BLOB NOT NULL UNIQUE, body BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS group_messages_by_group ON group_messages (grp, id);";

/// Where we stand in a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupState {
    /// A contact invited us; we haven't said yes ([`Chat::join_group`]) or
    /// no ([`Chat::leave_group`]).
    Invited,
    /// We said yes; their roster hasn't come yet.
    Joining,
    Joined,
    /// The admin's roster no longer names us (or the admin closed it, or
    /// withdrew the invite).
    Removed,
    /// We left (an admin leaving closes it).
    Left,
}

impl GroupState {
    fn code(self) -> u8 {
        match self {
            GroupState::Joining => 0,
            GroupState::Joined => 1,
            GroupState::Removed => 2,
            GroupState::Left => 3,
            GroupState::Invited => 4,
        }
    }

    fn from_code(code: u8) -> Result<Self, MessagingError> {
        Ok(match code {
            0 => GroupState::Joining,
            1 => GroupState::Joined,
            2 => GroupState::Removed,
            3 => GroupState::Left,
            4 => GroupState::Invited,
            _ => return Err(MessagingError::Corrupt("group".into())),
        })
    }

    /// Its mailbox is read.
    fn active(self) -> bool {
        matches!(self, GroupState::Joining | GroupState::Joined)
    }
}

/// A group, for the app.
#[derive(Clone, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    /// The ID its members know it by (chosen at random by its admin).
    pub group_id: [u8; 16],
    /// As its admin named it (untrusted).
    pub name: String,
    /// We run it.
    pub admin: bool,
    /// The contact who runs it (`None` when we do).
    pub admin_contact: Option<i64>,
    pub state: GroupState,
    /// Everyone in it, as of the admin's latest roster (us included).
    pub members: Vec<GroupMember>,
    /// We run it: contacts invited who haven't answered yet.
    pub invited: usize,
    /// We run it, and a restore brought it back: nothing goes to its
    /// members until the user checks who is in it ([`Chat::confirm_group`]).
    pub needs_check: bool,
    /// Messages since [`Chat::mark_group_read`].
    pub unread: usize,
    /// Messages waiting for a session with a member to work.
    pub waiting: usize,
}

// Not derived: names stay out of logs.
impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Group")
            .field("id", &self.id)
            .field("admin", &self.admin)
            .field("state", &self.state)
            .field("members", &self.members.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GroupMember {
    pub curve25519: [u8; 32],
    pub ed25519: [u8; 32],
    /// They are a contact of ours too.
    pub contact: Option<i64>,
    /// A contact's name; otherwise the one they gave themselves on our
    /// session with them (untrusted, empty until it works).
    pub name: String,
    /// They run the group.
    pub admin: bool,
    pub you: bool,
    /// Our session with them works (always, for us).
    pub linked: bool,
}

// Not derived: names stay out of logs.
impl std::fmt::Debug for GroupMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupMember")
            .field("admin", &self.admin)
            .field("you", &self.you)
            .field("linked", &self.linked)
            .finish_non_exhaustive()
    }
}

/// A message in a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMessage {
    pub outgoing: bool,
    /// Who wrote it: their identity key (ours, for our own).
    pub sender: [u8; 32],
    /// Unix seconds, from the sender's clock.
    pub sent_at: u64,
    /// Unix seconds, our clock.
    pub stored_at: u64,
    pub msg_id: [u8; 16],
    pub body: Body,
}

/// A group as stored, sealed as one record.
pub(crate) struct GroupRecord {
    pub(crate) id: i64,
    gid_tag: [u8; 32],
    pub(crate) group: [u8; 16],
    name: String,
    admin_curve: [u8; 32],
    admin_ed: [u8; 32],
    epoch: u64,
    state: GroupState,
    /// Our mailbox for the group: only we hold its key.
    inbox_key: Zeroizing<[u8; 32]>,
    created: u64,
    pub(crate) members: Vec<RosterMember>,
    /// We run it: identity keys of contacts invited, not yet joined.
    invited: Vec<[u8; 32]>,
    /// We run it: identity keys of people the latest roster couldn't be
    /// sent to yet (members, or someone removed or uninvited).
    owed: Vec<[u8; 32]>,
    /// We run it: a member's relays (or ours) changed; the roster goes out
    /// again once [`ROSTER_REFRESH_SECS`] after `last_sent`. Joining: when
    /// our answer last went to the admin.
    refresh_due: bool,
    last_sent: u64,
    /// Brought back by a restore (ADR 0045): our sessions with members are
    /// gone, so we start one with every member, whichever key sorts first,
    /// until each that can be has one, or this time (Unix seconds) passes.
    /// 0: not; `u64::MAX`: from the first round on.
    relink_until: u64,
    /// We run it, and it was brought back by a restore: its members are as
    /// the backup had them, which may be out of date, so nothing goes to
    /// them (no roster, no session, no message) until the user has checked
    /// who is in it ([`Chat::confirm_group`]).
    hold: bool,
    /// The epoch our mailbox for the group last moved at (someone left; ADR
    /// 0086 item 13): its key on each relay comes from the key derived for
    /// that epoch. 0: never moved.
    moved_at: u64,
    /// Where it was before, still fetched until then (Unix seconds): the
    /// epoch it had moved at, and the time.
    previous: Vec<(u64, u64)>,
    /// Joining or in it: the version of our latest answer to the admin (a
    /// newer one replaces where they post to us).
    join_version: u64,
    /// We run it: the version of each member's latest answer we took.
    join_versions: Vec<([u8; 32], u64)>,
}

/// Owed rosters at most: members, plus as many people removed.
const MAX_OWED: usize = 2 * MAX_GROUP_MEMBERS;

impl GroupRecord {
    fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(32 * 1024));
        out.extend_from_slice(&self.group);
        keystead_common::codec::write_bytes(&mut out, self.name.as_bytes());
        out.extend_from_slice(&self.admin_curve);
        out.extend_from_slice(&self.admin_ed);
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.push(self.state.code());
        out.extend_from_slice(self.inbox_key.as_slice());
        out.extend_from_slice(&self.created.to_le_bytes());
        keystead_common::codec::write_len(&mut out, self.members.len());
        for m in &self.members {
            payload::write_member(&mut out, m);
        }
        for list in [&self.invited, &self.owed] {
            keystead_common::codec::write_len(&mut out, list.len());
            for curve in list {
                out.extend_from_slice(curve);
            }
        }
        out.push(u8::from(self.refresh_due) | u8::from(self.hold) << 1);
        out.extend_from_slice(&self.last_sent.to_le_bytes());
        out.extend_from_slice(&self.relink_until.to_le_bytes());
        // Since ADR 0086 items 12 and 13 (a record from before ends here):
        // where our mailbox moved, the members' addresses, and versions.
        out.extend_from_slice(&self.moved_at.to_le_bytes());
        keystead_common::codec::write_len(&mut out, self.previous.len());
        for (epoch, until) in &self.previous {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&until.to_le_bytes());
        }
        out.extend_from_slice(&self.join_version.to_le_bytes());
        for m in &self.members {
            payload::write_addresses(&mut out, &m.addresses);
        }
        let versions: Vec<&([u8; 32], u64)> = self
            .join_versions
            .iter()
            .filter(|(c, _)| self.member(c).is_some())
            .collect();
        keystead_common::codec::write_len(&mut out, versions.len());
        for (curve, version) in versions {
            out.extend_from_slice(curve);
            out.extend_from_slice(&version.to_le_bytes());
        }
        out
    }

    fn decode(id: i64, gid_tag: [u8; 32], plain: &[u8]) -> Result<Self, MessagingError> {
        let damaged = || MessagingError::Corrupt("group".into());
        let mut r = Reader::new(plain);
        let group = r.array::<16>().map_err(|_| damaged())?;
        let name = r
            .bytes(MAX_GROUP_NAME_CHARS * 4)
            .map_err(|_| damaged())
            .and_then(|b| String::from_utf8(b).map_err(|_| damaged()))?;
        let admin_curve = r.array::<32>().map_err(|_| damaged())?;
        let admin_ed = r.array::<32>().map_err(|_| damaged())?;
        let epoch = r.u64().map_err(|_| damaged())?;
        let state = GroupState::from_code(r.u8().map_err(|_| damaged())?)?;
        let inbox_key = Zeroizing::new(r.array::<32>().map_err(|_| damaged())?);
        let created = r.u64().map_err(|_| damaged())?;
        let count = r.len(MAX_GROUP_MEMBERS).map_err(|_| damaged())?;
        let mut members = Vec::with_capacity(count);
        for _ in 0..count {
            members.push(payload::read_member(&mut r).map_err(|_| damaged())?);
        }
        let mut keys = |max: usize| -> Result<Vec<[u8; 32]>, MessagingError> {
            let count = r.len(max).map_err(|_| damaged())?;
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(r.array::<32>().map_err(|_| damaged())?);
            }
            Ok(out)
        };
        let invited = keys(MAX_GROUP_MEMBERS)?;
        let owed = keys(MAX_OWED)?;
        let flags = r.u8().map_err(|_| damaged())?;
        if flags > 3 {
            return Err(damaged());
        }
        let (refresh_due, hold) = (flags & 1 != 0, flags & 2 != 0);
        let last_sent = r.u64().map_err(|_| damaged())?;
        let relink_until = r.u64().map_err(|_| damaged())?;
        let (mut moved_at, mut previous, mut join_version, mut join_versions) =
            (0, Vec::new(), 0, Vec::new());
        // A record from before ADR 0086 ends here.
        if r.remaining() > 0 {
            moved_at = r.u64().map_err(|_| damaged())?;
            let count = r.len(MAX_PREVIOUS_MAILBOXES).map_err(|_| damaged())?;
            for _ in 0..count {
                previous.push((
                    r.u64().map_err(|_| damaged())?,
                    r.u64().map_err(|_| damaged())?,
                ));
            }
            join_version = r.u64().map_err(|_| damaged())?;
            for m in &mut members {
                m.addresses = payload::read_addresses(&mut r).map_err(|_| damaged())?;
                if !m.addresses.is_empty() && m.addresses.len() != m.relays.len() {
                    return Err(damaged());
                }
            }
            let count = r.len(MAX_GROUP_MEMBERS).map_err(|_| damaged())?;
            for _ in 0..count {
                join_versions.push((
                    r.array::<32>().map_err(|_| damaged())?,
                    r.u64().map_err(|_| damaged())?,
                ));
            }
        }
        r.finish().map_err(|_| damaged())?;
        Ok(GroupRecord {
            id,
            gid_tag,
            group,
            name,
            admin_curve,
            admin_ed,
            epoch,
            state,
            inbox_key,
            created,
            members,
            invited,
            owed,
            refresh_due,
            last_sent,
            relink_until,
            hold,
            moved_at,
            previous,
            join_version,
            join_versions,
        })
    }

    /// Our mailbox's handle: what it is known by, whether or not it moved.
    pub(crate) fn inbox(&self) -> [u8; 32] {
        seal::mailbox_address(&self.inbox_key)
    }

    /// The key our mailbox's key on each relay comes from now: its own, or
    /// the one derived for the epoch it last moved at.
    fn current_key(&self) -> Zeroizing<[u8; 32]> {
        if self.moved_at == 0 {
            self.inbox_key.clone()
        } else {
            seal::group_key_at(&self.inbox_key, self.moved_at)
        }
    }

    /// Someone left: our mailbox moves to a key derived from `epoch`, and
    /// the one before is still fetched for [`GROUP_MOVE_OVERLAP_SECS`].
    fn move_mailbox(&mut self, epoch: u64, now: u64) {
        if epoch == self.moved_at {
            return;
        }
        self.previous.retain(|(_, until)| *until > now);
        self.previous
            .push((self.moved_at, now.saturating_add(GROUP_MOVE_OVERLAP_SECS)));
        while self.previous.len() > MAX_PREVIOUS_MAILBOXES {
            self.previous.remove(0);
        }
        self.moved_at = epoch;
    }

    /// The version of `curve`'s latest answer we took (we run it).
    fn join_version_of(&self, curve: &[u8; 32]) -> u64 {
        self.join_versions
            .iter()
            .find(|(c, _)| c == curve)
            .map_or(0, |(_, v)| *v)
    }

    fn set_join_version(&mut self, curve: [u8; 32], version: u64) {
        self.join_versions.retain(|(c, _)| *c != curve);
        self.join_versions.push((curve, version));
    }

    pub(crate) fn member(&self, curve: &[u8; 32]) -> Option<&RosterMember> {
        self.members.iter().find(|m| m.curve25519 == *curve)
    }

    /// Still starting sessions with every member after a restore.
    #[cfg(test)]
    pub(crate) fn relinking(&self) -> bool {
        self.relink_until != 0
    }

    #[cfg(test)]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    #[cfg(test)]
    pub(crate) fn inbox_key_for_test(&self) -> [u8; 32] {
        *self.inbox_key
    }

    /// People in it or invited: what counts against [`MAX_GROUP_MEMBERS`].
    fn size(&self) -> usize {
        self.members.len() + self.invited.len()
    }

    fn owe(&mut self, curve: [u8; 32]) {
        if !self.owed.contains(&curve) && self.owed.len() < MAX_OWED {
            self.owed.push(curve);
        }
    }
}

/// Our session with one member of a group.
struct LinkRecord {
    id: i64,
    grp: i64,
    member_tag: [u8; 32],
    curve: [u8; 32],
    /// The name they gave themselves on it (untrusted).
    name: String,
    /// The mailbox of theirs it seals for, as the roster named it when it
    /// was made: a roster naming another means it is made again.
    inbox: [u8; 32],
    /// We started it, from this fallback key of theirs.
    ours: bool,
    fallback: [u8; 32],
    /// It has carried a message from them (one they started always has).
    proven: bool,
    /// When it was started: by our clock (ours), or theirs (as their first
    /// message on it said), so an older first message of theirs never
    /// replaces a newer session.
    started: u64,
}

impl LinkRecord {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 * 3 + 8 + 1 + 4 + 256);
        out.extend_from_slice(&self.curve);
        out.extend_from_slice(&self.inbox);
        out.extend_from_slice(&self.fallback);
        out.extend_from_slice(&self.started.to_le_bytes());
        out.push(u8::from(self.ours) | u8::from(self.proven) << 1);
        keystead_common::codec::write_bytes(&mut out, self.name.as_bytes());
        out
    }

    fn decode(
        id: i64,
        grp: i64,
        member_tag: [u8; 32],
        plain: &[u8],
    ) -> Result<Self, MessagingError> {
        let damaged = || MessagingError::Corrupt("group link".into());
        let mut r = Reader::new(plain);
        let curve = r.array::<32>().map_err(|_| damaged())?;
        let inbox = r.array::<32>().map_err(|_| damaged())?;
        let fallback = r.array::<32>().map_err(|_| damaged())?;
        let started = r.u64().map_err(|_| damaged())?;
        let flags = r.u8().map_err(|_| damaged())?;
        let name = r
            .bytes(payload::MAX_NAME_CHARS * 4)
            .map_err(|_| damaged())
            .and_then(|b| String::from_utf8(b).map_err(|_| damaged()))?;
        r.finish().map_err(|_| damaged())?;
        Ok(LinkRecord {
            id,
            grp,
            member_tag,
            curve,
            name,
            inbox,
            ours: flags & 1 != 0,
            fallback,
            proven: flags & 2 != 0,
            started,
        })
    }
}

/// The contact session a message is being read on, with its state in
/// memory (newer than what is stored): anything sent back to that contact
/// meanwhile is sealed on it, never on a stale copy from the store.
pub(crate) struct Reading<'a> {
    pub(crate) record: &'a SessionRecord,
    pub(crate) session: &'a mut Session,
}

/// Errors that leave one person out when telling a group something (their
/// outbox is full, or there is no session to them now): what they missed is
/// owed to them, and sent again.
fn skippable(e: &MessagingError) -> bool {
    matches!(
        e,
        MessagingError::OutboxFull
            | MessagingError::BadMessage(_)
            | MessagingError::TooManyPending
            | MessagingError::RelaysNotReady
    )
}

impl Chat {
    pub(crate) fn member_tag(&self, group: &[u8; 16], curve: &[u8; 32]) -> [u8; 32] {
        let mut data = group.to_vec();
        data.extend_from_slice(curve);
        self.keys.tag("group-member", &data)
    }

    /// A group is known by its admin and its ID together: anyone who knows
    /// a group's ID can make one with the same ID, but not with the same
    /// admin.
    fn gid_tag(&self, admin: &[u8; 32], group: &[u8; 16]) -> [u8; 32] {
        let mut data = admin.to_vec();
        data.extend_from_slice(group);
        self.keys.tag("group", &data)
    }

    /// The group matching `filter` (a fixed condition, never user input).
    pub(crate) fn load_group(
        &self,
        filter: &str,
        value: &dyn ToSql,
    ) -> Result<Option<GroupRecord>, MessagingError> {
        let row: Option<(i64, Vec<u8>, Vec<u8>)> = self
            .db
            .query_row(
                &format!("SELECT id, gid_tag, record FROM groups WHERE {filter}"),
                [value],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(id, tag, sealed)| {
            let tag = array32(&tag)?;
            let plain = seal::open(&self.keys.seal, &record_aad("group", &tag), &sealed)?;
            GroupRecord::decode(id, tag, &plain)
        })
        .transpose()
    }

    fn group_of(
        &self,
        admin: &[u8; 32],
        group: &[u8; 16],
    ) -> Result<Option<GroupRecord>, MessagingError> {
        self.load_group("gid_tag = ?1", &self.gid_tag(admin, group).to_vec())
    }

    fn all_groups(&self) -> Result<Vec<GroupRecord>, MessagingError> {
        let ids: Vec<i64> = {
            let mut stmt = self.db.prepare("SELECT id FROM groups ORDER BY id")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(rec) = self.load_group("id = ?1", &id)? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    /// Our mailboxes for the groups we are in (or joining): each one's key,
    /// and the keys its key on each relay comes from: where it is now, and
    /// where it was before someone left, for [`GROUP_MOVE_OVERLAP_SECS`].
    pub(crate) fn group_inbox_keys(&self, now: u64) -> Result<Vec<InboxKey>, MessagingError> {
        Ok(self
            .all_groups()?
            .into_iter()
            .filter(|g| g.state.active())
            .map(|g| {
                let mut from = vec![g.current_key()];
                for (epoch, until) in &g.previous {
                    if *until > now {
                        from.push(if *epoch == 0 {
                            g.inbox_key.clone()
                        } else {
                            seal::group_key_at(&g.inbox_key, *epoch)
                        });
                    }
                }
                InboxKey {
                    key: g.inbox_key.clone(),
                    from,
                }
            })
            .collect())
    }

    /// Whether our mailbox for the group `group` run by `admin` has moved
    /// (someone left it).
    pub(crate) fn group_moved(
        &self,
        admin: &[u8; 32],
        group: &[u8; 16],
    ) -> Result<bool, MessagingError> {
        Ok(self
            .group_of(admin, group)?
            .is_some_and(|g| g.moved_at != 0))
    }

    /// Our answer to a group's admin: our mailbox for it, our pinned relays
    /// and its address on each, at a new version. Refused while no relay
    /// is pinned (never sent in the older form for that: an admin on an
    /// older wallet gets that form from the session). The caller saves
    /// `rec`.
    fn group_join(&self, rec: &mut GroupRecord, now: u64) -> Result<Body, MessagingError> {
        let (relays, addresses) = self.naming(&rec.current_key())?;
        if relays.is_empty() {
            return Err(MessagingError::RelaysNotReady);
        }
        rec.join_version = now.max(rec.join_version.saturating_add(1));
        Ok(Body::GroupJoin {
            group: rec.group,
            inbox: rec.inbox(),
            version: rec.join_version,
            relays,
            addresses,
        })
    }

    /// Our relays changed (or are named again): the admins of the groups we
    /// are in or joining are owed our answer again, with where our group
    /// mailboxes are now; it goes with [`Self::group_upkeep`]. The caller
    /// holds the transaction.
    pub(crate) fn rejoin_due(&self) -> Result<(), MessagingError> {
        let me = self.curve25519();
        for mut rec in self.all_groups()? {
            if rec.admin_curve != me && rec.state == GroupState::Joined {
                rec.refresh_due = true;
                self.save_group(&rec)?;
            }
            // Joining: the answer goes again anyway, now.
            if rec.admin_curve != me && rec.state == GroupState::Joining {
                rec.last_sent = 0;
                self.save_group(&rec)?;
            }
        }
        Ok(())
    }

    fn insert_group(&self, rec: &GroupRecord) -> Result<i64, MessagingError> {
        self.db.execute(
            "INSERT INTO groups (gid_tag, inbox_tag, active, record) VALUES (?1, ?2, ?3, ?4)",
            params![
                rec.gid_tag.to_vec(),
                self.keys.tag("inbox", &rec.inbox()).to_vec(),
                rec.state.active(),
                seal::seal(
                    &self.keys.seal,
                    &record_aad("group", &rec.gid_tag),
                    &rec.encode()
                )?
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub(crate) fn save_group(&self, rec: &GroupRecord) -> Result<(), MessagingError> {
        self.db.execute(
            "UPDATE groups SET inbox_tag = ?1, active = ?2, record = ?3 WHERE id = ?4",
            params![
                self.keys.tag("inbox", &rec.inbox()).to_vec(),
                rec.state.active(),
                seal::seal(
                    &self.keys.seal,
                    &record_aad("group", &rec.gid_tag),
                    &rec.encode()
                )?,
                rec.id
            ],
        )?;
        Ok(())
    }

    fn active_groups(&self) -> Result<i64, MessagingError> {
        Ok(self
            .db
            .query_row("SELECT COUNT(*) FROM groups WHERE active = 1", [], |row| {
                row.get(0)
            })?)
    }

    fn load_link(&self, member_tag: &[u8; 32]) -> Result<Option<LinkRecord>, MessagingError> {
        let row: Option<(i64, i64, Vec<u8>)> = self
            .db
            .query_row(
                "SELECT id, grp, record FROM group_links WHERE member_tag = ?1",
                params![member_tag.to_vec()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(id, grp, sealed)| {
            let plain = seal::open(
                &self.keys.seal,
                &record_aad("group-link", member_tag),
                &sealed,
            )?;
            LinkRecord::decode(id, grp, *member_tag, &plain)
        })
        .transpose()
    }

    fn links_of(&self, grp: i64) -> Result<Vec<LinkRecord>, MessagingError> {
        let tags: Vec<Vec<u8>> = {
            let mut stmt = self
                .db
                .prepare("SELECT member_tag FROM group_links WHERE grp = ?1 ORDER BY id")?;
            let rows = stmt.query_map(params![grp], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(tags.len());
        for tag in tags {
            if let Some(link) = self.load_link(&array32(&tag)?)? {
                out.push(link);
            }
        }
        Ok(out)
    }

    fn load_link_session(&self, link: &LinkRecord) -> Result<Session, MessagingError> {
        let sealed: Vec<u8> = self.db.query_row(
            "SELECT session FROM group_links WHERE id = ?1",
            params![link.id],
            |row| row.get(0),
        )?;
        let pickle = seal::open(
            &self.keys.seal,
            &record_aad("group-link-session", &link.member_tag),
            &sealed,
        )?;
        let pickle: SessionPickle = serde_json::from_slice(&pickle)
            .map_err(|_| MessagingError::Corrupt("group link".into()))?;
        Ok(Session::from_pickle(pickle))
    }

    /// Stores a link and its session: a new one (ID 0) replaces any other
    /// with that member. The caller holds the transaction.
    fn save_link(&self, link: &mut LinkRecord, session: &Session) -> Result<(), MessagingError> {
        let record = seal::seal(
            &self.keys.seal,
            &record_aad("group-link", &link.member_tag),
            &link.encode(),
        )?;
        let pickle = secret_json(&session.pickle(), "group link")?;
        let session = seal::seal(
            &self.keys.seal,
            &record_aad("group-link-session", &link.member_tag),
            &pickle,
        )?;
        if link.id == 0 {
            self.db.execute(
                "DELETE FROM group_links WHERE member_tag = ?1",
                params![link.member_tag.to_vec()],
            )?;
            self.db.execute(
                "INSERT INTO group_links (grp, member_tag, record, session)
                 VALUES (?1, ?2, ?3, ?4)",
                params![link.grp, link.member_tag.to_vec(), record, session],
            )?;
            link.id = self.db.last_insert_rowid();
        } else {
            self.db.execute(
                "UPDATE group_links SET record = ?1, session = ?2 WHERE id = ?3",
                params![record, session, link.id],
            )?;
        }
        Ok(())
    }

    /// Everything of a group's that could still go out: its sessions, what
    /// waited for them, and its outbox. The caller holds the transaction.
    fn drop_group_traffic(&self, grp: i64) -> Result<(), MessagingError> {
        // Its mailbox is no longer read: at its handle either.
        self.db.execute(
            "DELETE FROM exposed_on WHERE tag IN (SELECT inbox_tag FROM groups WHERE id = ?1)",
            params![grp],
        )?;
        self.db
            .execute("DELETE FROM group_links WHERE grp = ?1", params![grp])?;
        self.db
            .execute("DELETE FROM group_waiting WHERE grp = ?1", params![grp])?;
        self.db
            .execute("DELETE FROM outbox WHERE contact = ?1", params![-grp])?;
        Ok(())
    }

    /// Our own entry in a roster: our keys, our mailbox for the group, our
    /// home relays (with the mailbox's address on each) and fallback key
    /// now.
    fn own_member(&self, rec: &GroupRecord) -> Result<RosterMember, MessagingError> {
        let (relays, addresses) = self.naming(&rec.current_key())?;
        Ok(RosterMember {
            curve25519: self.curve25519(),
            ed25519: self.ed25519(),
            inbox: rec.inbox(),
            addresses,
            relays,
            fallback: self.own_fallback()?,
        })
    }

    /// The contact with identity key `curve`, if any.
    fn contact_by_curve(&self, curve: &[u8; 32]) -> Result<Option<ContactRecord>, MessagingError> {
        self.load_contact("curve_tag = ?1", &self.keys.tag("curve", curve).to_vec())
    }

    /// We run it: each member's relays and fallback key as we know them now
    /// (they are all contacts of ours), and our own entry. A member whose
    /// answer named their relays and addresses (ADR 0086 item 12) keeps
    /// those, as their latest answer gave them; an older wallet's gets
    /// their contact relays.
    fn refresh_members(&self, rec: &mut GroupRecord) -> Result<(), MessagingError> {
        let me = self.curve25519();
        let own = self.own_member(rec)?;
        for m in &mut rec.members {
            if m.curve25519 == me {
                *m = own.clone();
            } else if let Some(c) = self.contact_by_curve(&m.curve25519)? {
                if m.addresses.is_empty() {
                    m.relays = self.contact_relays(c.id)?.1;
                }
                m.fallback = self.load_reconnect(&c.curve_tag)?.fallback;
            }
        }
        Ok(())
    }

    /// Seals `body` to a contact: on `reading` when that is a session of
    /// theirs, otherwise as any message is. The caller holds the
    /// transaction.
    fn tell(
        &self,
        contact: i64,
        body: Body,
        now: u64,
        reading: Option<&mut Reading<'_>>,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        let Some(r) = reading.filter(|r| r.record.contact == contact) else {
            return self.seal_and_queue(contact, body, now);
        };
        let payload = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            // As this session's other side reads it (an older wallet: the
            // older form).
            body: self.shape(r.record, &body, now)?,
        };
        if Payload::from_bytes(&payload_bytes(&payload)).is_err() {
            return Err(MessagingError::TooLong);
        }
        // Queued as `seal_and_queue` would: about a group, in the control
        // queue (F-25).
        let kind = if crate::is_group_control(&payload.body) {
            Queue::Control
        } else {
            Queue::Message
        };
        let envelope = encrypt(r.session, &payload)?;
        let out = r.record.has_out.then_some(&r.record.mailbox_out);
        let id = self.queue(r.record.id, contact, out, None, &envelope, kind)?;
        Ok(match out {
            Some(mailbox) => vec![self.outgoing(id, contact, mailbox, None, envelope)?],
            None => Vec::new(),
        })
    }

    /// We run it: sends the current roster to each of `to` (members, or
    /// people removed or uninvited, so they know). Whoever can't be told
    /// now is owed it; whoever is told no longer is. The caller holds the
    /// transaction, and saves `rec`.
    fn send_roster(
        &self,
        rec: &mut GroupRecord,
        to: &[[u8; 32]],
        now: u64,
        mut reading: Option<&mut Reading<'_>>,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        // Held for a check after a restore: owed, not sent.
        if rec.hold {
            for curve in to {
                rec.owe(*curve);
            }
            return Ok(Vec::new());
        }
        let body = Body::GroupRoster {
            group: rec.group,
            epoch: rec.epoch,
            name: rec.name.clone(),
            members: rec.members.clone(),
        };
        // Someone no longer in it (removed, or an invite withdrawn) learns
        // only that: a roster naming us alone, without where our mailbox is
        // now (it moved when they left, ADR 0086 item 13).
        let out_of_it = Body::GroupRoster {
            group: rec.group,
            epoch: rec.epoch,
            name: rec.name.clone(),
            members: vec![self.admin_alone(rec)],
        };
        let me = self.curve25519();
        let mut out = Vec::new();
        for curve in to.iter().filter(|c| **c != me) {
            let Some(contact) = self.contact_by_curve(curve)? else {
                rec.owed.retain(|c| c != curve);
                continue;
            };
            let body = if rec.member(curve).is_some() {
                body.clone()
            } else {
                out_of_it.clone()
            };
            match self.tell(contact.id, body, now, reading.as_deref_mut()) {
                Ok(ready) => {
                    out.extend(ready);
                    rec.owed.retain(|c| c != curve);
                }
                Err(e) if skippable(&e) => rec.owe(*curve),
                Err(e) => return Err(e),
            }
        }
        rec.last_sent = now;
        Ok(out)
    }

    /// Our entry for someone no longer in a group we run: our keys and our
    /// mailbox's handle, and nothing of where it is.
    fn admin_alone(&self, rec: &GroupRecord) -> RosterMember {
        RosterMember {
            curve25519: self.curve25519(),
            ed25519: self.ed25519(),
            inbox: rec.inbox(),
            relays: Vec::new(),
            fallback: None,
            addresses: Vec::new(),
        }
    }

    /// Everyone in it but us.
    fn others(&self, rec: &GroupRecord) -> Vec<[u8; 32]> {
        let me = self.curve25519();
        rec.members
            .iter()
            .map(|m| m.curve25519)
            .filter(|c| *c != me)
            .collect()
    }

    /// Keeps our sessions with members in step with the roster:
    /// - those with people no longer in it go, with what waited for them;
    /// - one made for a mailbox the roster no longer names, or one of ours
    ///   left unanswered for [`LINK_RETRY_SECS`] or made from a fallback key
    ///   the roster no longer names, is made again;
    /// - with each member we have none with, we start one when it is ours
    ///   to start: their key sorts after ours, or the roster has no fallback
    ///   key of ours for them to start it from (or, brought back by a
    ///   restore, whichever key sorts first: until each member that can be
    ///   has one, for at most [`RELINK_SECS`]).
    ///
    /// Nothing is started while the group is held for a check after a
    /// restore.
    ///
    /// The caller holds the transaction.
    pub(crate) fn sync_links(
        &self,
        rec: &mut GroupRecord,
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        let me = self.curve25519();
        let in_it = rec.state == GroupState::Joined && rec.member(&me).is_some();
        let keep: BTreeSet<[u8; 32]> = if in_it {
            rec.members
                .iter()
                .filter(|m| m.curve25519 != me)
                .map(|m| self.member_tag(&rec.group, &m.curve25519))
                .collect()
        } else {
            BTreeSet::new()
        };
        let waiting_for: Vec<Vec<u8>> = {
            let mut stmt = self
                .db
                .prepare("SELECT DISTINCT member_tag FROM group_waiting WHERE grp = ?1")?;
            let rows = stmt.query_map(params![rec.id], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for tag in waiting_for {
            if !keep.contains(&array32(&tag)?) {
                self.db.execute(
                    "DELETE FROM group_waiting WHERE member_tag = ?1",
                    params![tag],
                )?;
            }
        }
        // A member on an older wallet posts to our mailbox's handle (it
        // gets the roster in the older form): fetched there too, on the
        // relays we name. Not once our mailbox has moved: someone who left
        // knows the handle, so it is read only the overlap longer, and
        // members on older wallets can't reach us after that.
        let older = rec
            .members
            .iter()
            .any(|m| m.curve25519 != me && m.addresses.is_empty());
        if in_it && older && rec.relink_until != 0 {
            // Brought back by a restore: members come back without their
            // addresses (the backup doesn't keep them), and send them again
            // when a roster names them so. Meanwhile they may post to our
            // handle, read for a while only, from the first round on: not
            // for good, as for a member on an older wallet.
            let relays = self.named_relays()?;
            self.expose_once(
                &rec.inbox(),
                &relays,
                now.saturating_add(crate::HANDLE_GRACE_SECS),
            )?;
        } else if in_it && older && rec.moved_at == 0 {
            let relays = self.named_relays()?;
            self.expose_on(&rec.inbox(), &relays, u64::MAX)?;
        } else {
            self.end_exposure(&rec.inbox(), &[], now)?;
        }
        for link in self.links_of(rec.id)? {
            let stale = match rec.member(&link.curve) {
                _ if !keep.contains(&link.member_tag) => true,
                None => true,
                Some(m) => {
                    m.inbox != link.inbox
                        || (link.ours
                            && !link.proven
                            && (m.fallback.map(|(_, k)| k) != Some(link.fallback)
                                || link.started.saturating_add(LINK_RETRY_SECS) <= now
                                || link.started > now))
                }
            };
            if stale {
                self.db
                    .execute("DELETE FROM group_links WHERE id = ?1", params![link.id])?;
            }
        }
        if !in_it || rec.hold {
            return Ok(Vec::new());
        }
        if rec.relink_until == u64::MAX {
            rec.relink_until = now.saturating_add(RELINK_SECS);
            self.save_group(rec)?;
        }
        let relinking = rec.relink_until != 0 && now < rec.relink_until;
        let ours_listed = rec.member(&me).is_some_and(|m| m.fallback.is_some());
        let mut out = Vec::new();
        for m in rec.members.iter().filter(|m| m.curve25519 != me) {
            let Some((_, fallback)) = m.fallback else {
                continue;
            };
            if m.curve25519 < me && ours_listed && !relinking {
                continue;
            }
            let tag = self.member_tag(&rec.group, &m.curve25519);
            if self.load_link(&tag)?.is_some() {
                continue;
            }
            // Olm refuses a key that isn't a real one.
            let Ok(mut session) = self.account.create_outbound_session(
                SessionConfig::version_1(),
                Curve25519PublicKey::from_bytes(m.curve25519),
                Curve25519PublicKey::from_bytes(fallback),
            ) else {
                continue;
            };
            let hello = Payload {
                msg_id: seal::random16()?,
                sent_at: now,
                body: Body::LinkHello {
                    group: rec.group,
                    name: self.name()?,
                },
            };
            let envelope = encrypt(&mut session, &hello)?;
            let targets = member_targets(m);
            let id = match self.queue(
                0,
                -rec.id,
                Some(&m.inbox),
                Some(&targets),
                &envelope,
                Queue::Group,
            ) {
                Ok(id) => id,
                // Tried again on a later round.
                Err(MessagingError::OutboxFull) => continue,
                Err(e) => return Err(e),
            };
            let mut link = LinkRecord {
                id: 0,
                grp: rec.id,
                member_tag: tag,
                curve: m.curve25519,
                name: String::new(),
                inbox: m.inbox,
                ours: true,
                fallback,
                proven: false,
                started: now,
            };
            self.save_link(&mut link, &session)?;
            out.push(self.outgoing(id, -rec.id, &m.inbox, Some(&targets), envelope)?);
        }
        // Done once every member we can start one with has a session (one
        // with no fallback key in the roster can't be), or the time is up.
        if rec.relink_until != 0 {
            let mut all = relinking;
            for m in rec.members.iter().filter(|m| m.curve25519 != me) {
                if m.fallback.is_some()
                    && self
                        .load_link(&self.member_tag(&rec.group, &m.curve25519))?
                        .is_none()
                {
                    all = false;
                }
            }
            if all || !relinking {
                rec.relink_until = 0;
                self.save_group(rec)?;
            }
        }
        Ok(out)
    }

    /// The contacts in `contacts`, checked: distinct, confirmed, and not
    /// already in or invited to `rec`.
    fn invitees(
        &self,
        rec: &GroupRecord,
        contacts: &[i64],
    ) -> Result<Vec<ContactRecord>, MessagingError> {
        let mut out: Vec<ContactRecord> = Vec::with_capacity(contacts.len());
        for id in contacts {
            let c = self
                .load_contact("id = ?1", id)?
                .ok_or(MessagingError::NoContact)?;
            if !c.confirmed {
                return Err(MessagingError::BadMessage(
                    "that contact hasn't answered yet",
                ));
            }
            if out.iter().any(|o| o.id == c.id)
                || rec.member(&c.curve).is_some()
                || rec.invited.contains(&c.curve)
            {
                return Err(MessagingError::BadMessage("already in the group"));
            }
            out.push(c);
        }
        if rec.size() + out.len() > MAX_GROUP_MEMBERS {
            return Err(MessagingError::GroupFull);
        }
        Ok(out)
    }

    /// Starts a group we run, named `name`, and invites `contacts` (each
    /// must have answered us). Each is in once they say yes; everyone gets
    /// the roster then. Returns the group's ID and what to post.
    pub fn create_group(
        &mut self,
        name: &str,
        contacts: &[i64],
        now: u64,
    ) -> Result<(i64, Vec<Outgoing>), MessagingError> {
        if name.chars().count() > MAX_GROUP_NAME_CHARS {
            return Err(MessagingError::TooLong);
        }
        if contacts.is_empty() {
            return Err(MessagingError::BadMessage("a group needs someone in it"));
        }
        if self.active_groups()? >= MAX_GROUPS {
            return Err(MessagingError::TooManyGroups);
        }
        // Our entry names our fallback key.
        self.ensure_fallback(now)?;
        let group = seal::random16()?;
        let me = self.curve25519();
        let mut rec = GroupRecord {
            id: 0,
            gid_tag: self.gid_tag(&me, &group),
            group,
            name: name.to_string(),
            admin_curve: me,
            admin_ed: self.ed25519(),
            epoch: next_epoch(0, now),
            state: GroupState::Joined,
            inbox_key: seal::new_mailbox_key()?,
            created: now,
            members: Vec::new(),
            invited: Vec::new(),
            owed: Vec::new(),
            refresh_due: false,
            last_sent: 0,
            relink_until: 0,
            hold: false,
            moved_at: 0,
            previous: Vec::new(),
            join_version: 0,
            join_versions: Vec::new(),
        };
        rec.members.push(self.own_member(&rec)?);
        let invitees = self.invitees(&rec, contacts)?;
        rec.invited = invitees.iter().map(|c| c.curve).collect();
        let tx = self.db.unchecked_transaction()?;
        rec.id = self.insert_group(&rec)?;
        let mut out = Vec::new();
        for c in &invitees {
            let body = Body::GroupInvite {
                group,
                name: rec.name.clone(),
            };
            out.extend(self.tell(c.id, body, now, None)?);
        }
        tx.commit()?;
        Ok((rec.id, out))
    }

    /// The group `group` (by ID), run by us and joined.
    fn own_group(&self, group: i64) -> Result<GroupRecord, MessagingError> {
        let rec = self
            .load_group("id = ?1", &group)?
            .ok_or(MessagingError::NoGroup)?;
        if rec.admin_curve != self.curve25519() {
            return Err(MessagingError::NotGroupAdmin);
        }
        if rec.state != GroupState::Joined {
            return Err(MessagingError::GroupClosed);
        }
        Ok(rec)
    }

    /// Invites more contacts to a group we run.
    pub fn add_to_group(
        &mut self,
        group: i64,
        contacts: &[i64],
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        let mut rec = self.own_group(group)?;
        let invitees = self.invitees(&rec, contacts)?;
        let tx = self.db.unchecked_transaction()?;
        let mut out = Vec::new();
        for c in &invitees {
            let body = Body::GroupInvite {
                group: rec.group,
                name: rec.name.clone(),
            };
            out.extend(self.tell(c.id, body, now, None)?);
            rec.invited.push(c.curve);
            rec.owed.retain(|o| *o != c.curve);
        }
        self.save_group(&rec)?;
        tx.commit()?;
        Ok(out)
    }

    /// Removes someone from a group we run, or withdraws their invite (by
    /// identity key): everyone left gets the new roster, and they get it
    /// too, so they know (owed until it goes). Our session with them goes,
    /// and nothing more is sealed for them.
    pub fn remove_from_group(
        &mut self,
        group: i64,
        member: &[u8; 32],
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        let mut rec = self.own_group(group)?;
        if *member == self.curve25519() {
            return Err(MessagingError::BadMessage("leave the group instead"));
        }
        let tx = self.db.unchecked_transaction()?;
        let out = if rec.invited.contains(member) {
            rec.invited.retain(|c| c != member);
            self.send_roster(&mut rec, &[*member], now, None)?
        } else if rec.member(member).is_some() {
            rec.members.retain(|m| m.curve25519 != *member);
            rec.epoch = next_epoch(rec.epoch, now);
            // They knew where our mailbox was: it moves (ADR 0086 item 13),
            // and the others' move as they read this roster.
            rec.move_mailbox(rec.epoch, now);
            self.refresh_members(&mut rec)?;
            self.sync_links(&mut rec, now)?;
            let mut to = self.others(&rec);
            to.push(*member);
            self.send_roster(&mut rec, &to, now, None)?
        } else {
            return Err(MessagingError::NoContact);
        };
        self.save_group(&rec)?;
        tx.commit()?;
        Ok(out)
    }

    /// A group we run, brought back by a restore, whose members the user
    /// has now checked (and changed, if need be): the roster goes to them
    /// at a new epoch, and sessions with them start. Nothing is sent for
    /// it before (ADR 0045).
    pub fn confirm_group(&mut self, group: i64, now: u64) -> Result<Vec<Outgoing>, MessagingError> {
        let mut rec = self.own_group(group)?;
        if !rec.hold {
            return Ok(Vec::new());
        }
        let tx = self.db.unchecked_transaction()?;
        rec.hold = false;
        rec.refresh_due = false;
        rec.epoch = next_epoch(rec.epoch, now);
        self.refresh_members(&mut rec)?;
        let mut to = self.others(&rec);
        // Those removed meanwhile are told too.
        for curve in std::mem::take(&mut rec.owed) {
            if !to.contains(&curve) {
                to.push(curve);
            }
        }
        let mut out = self.send_roster(&mut rec, &to, now, None)?;
        self.save_group(&rec)?;
        out.extend(self.sync_links(&mut rec, now)?);
        tx.commit()?;
        Ok(out)
    }

    /// Says yes to a group a contact invited us to: a mailbox of ours for
    /// it goes to its admin, who sends the roster.
    pub fn join_group(&mut self, group: i64, now: u64) -> Result<Vec<Outgoing>, MessagingError> {
        let mut rec = self
            .load_group("id = ?1", &group)?
            .ok_or(MessagingError::NoGroup)?;
        if rec.state != GroupState::Invited {
            return Err(MessagingError::BadMessage("not an invite waiting for you"));
        }
        if self.active_groups()? >= MAX_GROUPS {
            return Err(MessagingError::TooManyGroups);
        }
        let admin = self
            .contact_by_curve(&rec.admin_curve)?
            .ok_or(MessagingError::NoContact)?;
        // Members are told our fallback key with our entry.
        self.ensure_fallback(now)?;
        rec.state = GroupState::Joining;
        rec.last_sent = now;
        let tx = self.db.unchecked_transaction()?;
        let join = self.group_join(&mut rec, now)?;
        self.save_group(&rec)?;
        let out = self.tell(admin.id, join, now, None)?;
        tx.commit()?;
        Ok(out)
    }

    /// Leaves a group, or says no to an invite: its admin is told, and
    /// nothing more is sent or read for it (what is already here stays; an
    /// invite said no to is forgotten). An admin leaving closes the group:
    /// everyone else, and anyone still invited, is told they are no longer
    /// in it.
    pub fn leave_group(&mut self, group: i64, now: u64) -> Result<Vec<Outgoing>, MessagingError> {
        let mut rec = self
            .load_group("id = ?1", &group)?
            .ok_or(MessagingError::NoGroup)?;
        let invited = rec.state == GroupState::Invited;
        if !rec.state.active() && !invited {
            return Err(MessagingError::GroupClosed);
        }
        let me = self.curve25519();
        let tx = self.db.unchecked_transaction()?;
        self.drop_group_traffic(rec.id)?;
        let out = if rec.admin_curve == me {
            let mut to = self.others(&rec);
            to.append(&mut rec.invited);
            rec.members.retain(|m| m.curve25519 == me);
            rec.epoch = next_epoch(rec.epoch, now);
            self.refresh_members(&mut rec)?;
            rec.state = GroupState::Left;
            self.send_roster(&mut rec, &to, now, None)?
        } else {
            rec.state = GroupState::Left;
            let mut told = Vec::new();
            if let Some(admin) = self.contact_by_curve(&rec.admin_curve)? {
                match self.tell(admin.id, Body::GroupLeave { group: rec.group }, now, None) {
                    Ok(ready) => told = ready,
                    // Left all the same: they can remove us themselves.
                    Err(e) if skippable(&e) => {}
                    Err(e) => return Err(e),
                }
            }
            told
        };
        if invited {
            self.db
                .execute("DELETE FROM groups WHERE id = ?1", params![rec.id])?;
        } else {
            self.save_group(&rec)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// Writes to a group: sealed for each member on our session with them;
    /// for one whose session doesn't work yet, it waits here and goes once
    /// it does (up to [`MAX_WAITING_PER_MEMBER`]; beyond that, not kept for
    /// them). Only text, for now. Returns what is ready to post.
    pub fn send_group(
        &mut self,
        group: i64,
        body: Body,
        now: u64,
    ) -> Result<Vec<Outgoing>, MessagingError> {
        if !matches!(body, Body::Text(_)) {
            return Err(MessagingError::BadMessage("only text goes to a group"));
        }
        let rec = self
            .load_group("id = ?1", &group)?
            .ok_or(MessagingError::NoGroup)?;
        if rec.state != GroupState::Joined {
            return Err(MessagingError::GroupClosed);
        }
        if rec.hold {
            return Err(MessagingError::GroupNeedsCheck);
        }
        let payload = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body,
        };
        let bytes = payload_bytes(&payload);
        if Payload::from_bytes(&bytes).is_err() {
            return Err(MessagingError::TooLong);
        }
        let me = self.curve25519();
        let tx = self.db.unchecked_transaction()?;
        let mut out = Vec::new();
        for m in rec.members.iter().filter(|m| m.curve25519 != me) {
            let tag = self.member_tag(&rec.group, &m.curve25519);
            match self.load_link(&tag)? {
                Some(mut link) if link.proven => {
                    let mut session = self.load_link_session(&link)?;
                    let envelope = encrypt(&mut session, &payload)?;
                    self.save_link(&mut link, &session)?;
                    let targets = member_targets(m);
                    let id = self.queue(
                        0,
                        -rec.id,
                        Some(&m.inbox),
                        Some(&targets),
                        &envelope,
                        Queue::Group,
                    )?;
                    out.push(self.outgoing(id, -rec.id, &m.inbox, Some(&targets), envelope)?);
                }
                _ => self.wait_for_link(&rec, &tag, &bytes)?,
            }
        }
        self.store_group_message(&rec, &me, true, &payload, now)?;
        tx.commit()?;
        Ok(out)
    }

    /// Keeps a message for a member until our session with them works; not
    /// kept once [`MAX_WAITING_PER_MEMBER`] wait. The caller holds the
    /// transaction.
    fn wait_for_link(
        &self,
        rec: &GroupRecord,
        member_tag: &[u8; 32],
        payload: &[u8],
    ) -> Result<(), MessagingError> {
        let waiting: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM group_waiting WHERE member_tag = ?1",
            params![member_tag.to_vec()],
            |row| row.get(0),
        )?;
        if waiting >= MAX_WAITING_PER_MEMBER {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO group_waiting (grp, member_tag, sealed) VALUES (?1, ?2, ?3)",
            params![
                rec.id,
                member_tag.to_vec(),
                seal::seal(
                    &self.keys.seal,
                    &record_aad("group-waiting", member_tag),
                    payload
                )?
            ],
        )?;
        Ok(())
    }

    /// Our session with a member works: what waited for it goes, in order,
    /// sealed on `session`, as far as the outbox has room (the rest waits
    /// for the next message on it). The caller holds the transaction.
    fn flush_waiting(
        &self,
        rec: &GroupRecord,
        member: &RosterMember,
        member_tag: &[u8; 32],
        session: &mut Session,
    ) -> Result<(), MessagingError> {
        let rows: Vec<(i64, Vec<u8>)> = {
            let mut stmt = self.db.prepare(
                "SELECT id, sealed FROM group_waiting WHERE member_tag = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![member_tag.to_vec()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        for (id, sealed) in rows {
            let plain = seal::open(
                &self.keys.seal,
                &record_aad("group-waiting", member_tag),
                &sealed,
            )?;
            let payload = Payload::from_bytes(&plain)
                .map_err(|_| MessagingError::Corrupt("group message".into()))?;
            let envelope = encrypt(session, &payload)?;
            match self.queue(
                0,
                -rec.id,
                Some(&member.inbox),
                Some(&member_targets(member)),
                &envelope,
                Queue::Group,
            ) {
                Ok(_) => {}
                Err(MessagingError::OutboxFull) => return Ok(()),
                Err(e) => return Err(e),
            }
            self.db
                .execute("DELETE FROM group_waiting WHERE id = ?1", params![id])?;
        }
        Ok(())
    }

    /// Stores a group message under its sender (by identity key). The
    /// caller holds the transaction.
    fn store_group_message(
        &self,
        rec: &GroupRecord,
        sender: &[u8; 32],
        outgoing: bool,
        payload: &Payload,
        now: u64,
    ) -> Result<Received, MessagingError> {
        let mut id_data = rec.group.to_vec();
        id_data.extend_from_slice(sender);
        id_data.extend_from_slice(&payload.msg_id);
        let tag = self.keys.tag("group-message", &id_data);
        let mut plain = Zeroizing::new(Vec::with_capacity(crate::SECRET_CAPACITY));
        plain.push(u8::from(outgoing));
        plain.extend_from_slice(&now.to_le_bytes());
        plain.extend_from_slice(sender);
        keystead_common::Encode::encode(payload, &mut plain);
        let sealed = seal::seal(
            &self.keys.seal,
            &group_message_aad(&rec.gid_tag, &tag),
            &plain,
        )?;
        let inserted = self.db.execute(
            "INSERT OR IGNORE INTO group_messages (grp, tag, body) VALUES (?1, ?2, ?3)",
            params![rec.id, tag.to_vec(), sealed],
        )?;
        if inserted == 0 {
            return Ok(Received::Duplicate);
        }
        if outgoing {
            self.set_group_read_mark(rec.id, self.db.last_insert_rowid())?;
        }
        Ok(Received::GroupMessage {
            group: rec.id,
            message: Box::new(GroupMessage {
                outgoing,
                sender: *sender,
                sent_at: payload.sent_at,
                stored_at: now,
                msg_id: payload.msg_id,
                body: payload.body.clone(),
            }),
        })
    }

    /// A group message from a contact, on their contact session (`reading`):
    /// an invite, a join, a roster or a leave. The caller holds the
    /// transaction, and saves the session after.
    pub(crate) fn group_control(
        &self,
        contact: &ContactRecord,
        body: &Body,
        reading: &mut Reading<'_>,
        now: u64,
    ) -> Result<Received, MessagingError> {
        let me = self.curve25519();
        match body {
            Body::GroupInvite { group, name } => self.invited(contact, group, name, reading, now),
            Body::GroupJoin {
                group,
                inbox,
                version,
                relays,
                addresses,
            } => {
                let mut rec = self
                    .group_of(&me, group)?
                    .filter(|r| r.state == GroupState::Joined)
                    .ok_or(MessagingError::BadMessage("not a group of ours"))?;
                if let Some(at) = rec
                    .members
                    .iter()
                    .position(|m| m.curve25519 == contact.curve)
                {
                    if rec.members[at].inbox != *inbox {
                        return Err(MessagingError::BadMessage("already in the group"));
                    }
                    let newer =
                        !addresses.is_empty() && *version > rec.join_version_of(&contact.curve);
                    if newer {
                        rec.set_join_version(contact.curve, *version);
                    }
                    let moved = rec.members[at].relays != *relays
                        || rec.members[at].addresses != *addresses;
                    if newer && moved {
                        // Where their mailbox is now (their relays changed,
                        // or it moved after someone left, ADR 0086 item
                        // 13): the roster is due again, for everyone.
                        self.check_member_addresses(&rec, &contact.curve, inbox, addresses)?;
                        self.note_addresses(inbox, addresses)?;
                        rec.members[at].relays.clone_from(relays);
                        rec.members[at].addresses.clone_from(addresses);
                        rec.refresh_due = true;
                        self.save_group(&rec)?;
                        return Ok(Received::Duplicate);
                    }
                    // A second answer (theirs crossed a roster): the roster
                    // is owed to them, and goes with the next round.
                    rec.owe(contact.curve);
                    self.save_group(&rec)?;
                    return Ok(Received::Duplicate);
                }
                if !rec.invited.contains(&contact.curve) {
                    // Removed, or left, since (a restore of theirs asking
                    // again): a roster naming only us tells them they are
                    // out, and nothing about who is in, nor where our
                    // mailbox is now.
                    let body = Body::GroupRoster {
                        group: rec.group,
                        epoch: rec.epoch,
                        name: rec.name.clone(),
                        members: vec![self.admin_alone(&rec)],
                    };
                    self.tell(contact.id, body, now, Some(reading))?;
                    return Ok(Received::Duplicate);
                }
                if self.is_ours(inbox)?
                    || self.out_taken(inbox)?
                    || rec.members.iter().any(|m| m.inbox == *inbox)
                {
                    return Err(MessagingError::BadMessage("mailbox already in use"));
                }
                self.check_member_addresses(&rec, &contact.curve, inbox, addresses)?;
                self.note_addresses(inbox, addresses)?;
                rec.invited.retain(|c| *c != contact.curve);
                // Their relays and addresses as their answer names them; an
                // older wallet's answer names none, and the roster takes
                // their contact relays.
                rec.members.push(RosterMember {
                    curve25519: contact.curve,
                    ed25519: contact.ed25519,
                    inbox: *inbox,
                    relays: if addresses.is_empty() {
                        Vec::new()
                    } else {
                        relays.clone()
                    },
                    fallback: None,
                    addresses: addresses.clone(),
                });
                if !addresses.is_empty() {
                    rec.set_join_version(contact.curve, *version);
                }
                rec.epoch = next_epoch(rec.epoch, now);
                self.refresh_members(&mut rec)?;
                self.sync_links(&mut rec, now)?;
                let to = self.others(&rec);
                self.send_roster(&mut rec, &to, now, Some(reading))?;
                self.save_group(&rec)?;
                Ok(Received::GroupUpdated { group: rec.id })
            }
            Body::GroupLeave { group } => {
                let mut rec = self
                    .group_of(&me, group)?
                    .filter(|r| r.state == GroupState::Joined)
                    .ok_or(MessagingError::BadMessage("not a group of ours"))?;
                if rec.invited.contains(&contact.curve) {
                    // They said no.
                    rec.invited.retain(|c| *c != contact.curve);
                    self.save_group(&rec)?;
                    return Ok(Received::GroupUpdated { group: rec.id });
                }
                if rec.member(&contact.curve).is_none() {
                    return Ok(Received::Duplicate);
                }
                rec.members.retain(|m| m.curve25519 != contact.curve);
                rec.owed.retain(|c| *c != contact.curve);
                rec.epoch = next_epoch(rec.epoch, now);
                // They knew where our mailbox was: it moves (ADR 0086 item
                // 13), and the others' move as they read this roster.
                rec.move_mailbox(rec.epoch, now);
                self.refresh_members(&mut rec)?;
                self.sync_links(&mut rec, now)?;
                let to = self.others(&rec);
                self.send_roster(&mut rec, &to, now, Some(reading))?;
                self.save_group(&rec)?;
                Ok(Received::GroupUpdated { group: rec.id })
            }
            Body::GroupRoster {
                group,
                epoch,
                name,
                members,
            } => self.apply_roster(contact, group, *epoch, name, members, reading, now),
            Body::GroupEpoch { group, epoch } => {
                let mut rec = self
                    .group_of(&me, group)?
                    .filter(|r| r.state == GroupState::Joined)
                    .ok_or(MessagingError::BadMessage("not a group of ours"))?;
                // Only a member's word, and only within reason: one far ahead
                // of our clock would freeze the group. Only one ahead of
                // ours: the same one again changes nothing (F-25).
                if rec.member(&contact.curve).is_none()
                    || *epoch <= rec.epoch
                    || *epoch > now.saturating_add(EPOCH_AHEAD_SECS)
                {
                    return Ok(Received::Duplicate);
                }
                rec.epoch = next_epoch(*epoch, now);
                self.refresh_members(&mut rec)?;
                // The roster at the new epoch goes to whoever said so, now;
                // everyone else gets it with the next refresh, at most every
                // ROSTER_REFRESH_SECS, so one member can't make us send it
                // to all, over and over (F-25). Answering one isn't a
                // refresh: it doesn't put the next one off.
                let last_sent = rec.last_sent;
                self.send_roster(&mut rec, &[contact.curve], now, Some(reading))?;
                rec.last_sent = last_sent;
                rec.refresh_due = true;
                self.save_group(&rec)?;
                Ok(Received::Duplicate)
            }
            _ => Err(MessagingError::BadMessage("not a group message")),
        }
    }

    /// An invite from `contact` to a group they run. Kept until we say yes
    /// or no; one to a group we are in already is answered again (they may
    /// have missed our answer). The caller holds the transaction.
    fn invited(
        &self,
        contact: &ContactRecord,
        group: &[u8; 16],
        name: &str,
        reading: &mut Reading<'_>,
        now: u64,
    ) -> Result<Received, MessagingError> {
        let waiting = |from: Option<&[u8; 32]>| -> Result<usize, MessagingError> {
            Ok(self
                .all_groups()?
                .iter()
                .filter(|g| g.state == GroupState::Invited)
                .filter(|g| from.is_none_or(|c| g.admin_curve == *c))
                .count())
        };
        let room = || -> Result<(), MessagingError> {
            if waiting(Some(&contact.curve))? >= MAX_INVITES_PER_CONTACT
                || waiting(None)? >= MAX_INVITES
            {
                return Err(MessagingError::BadMessage("too many group invites"));
            }
            Ok(())
        };
        let rec = match self.group_of(&contact.curve, group)? {
            Some(mut rec) => match rec.state {
                GroupState::Invited => {
                    name.clone_into(&mut rec.name);
                    self.save_group(&rec)?;
                    rec
                }
                GroupState::Joining | GroupState::Joined => {
                    let join = self.group_join(&mut rec, now)?;
                    self.save_group(&rec)?;
                    self.tell(contact.id, join, now, Some(reading))?;
                    return Ok(Received::Duplicate);
                }
                // Asked back after leaving or being removed: our say-so
                // again, and a new mailbox if we give it.
                GroupState::Removed | GroupState::Left => {
                    room()?;
                    self.drop_group_traffic(rec.id)?;
                    rec.inbox_key = seal::new_mailbox_key()?;
                    rec.moved_at = 0;
                    rec.previous.clear();
                    rec.members.clear();
                    rec.state = GroupState::Invited;
                    name.clone_into(&mut rec.name);
                    self.save_group(&rec)?;
                    rec
                }
            },
            None => {
                room()?;
                let mut rec = GroupRecord {
                    id: 0,
                    gid_tag: self.gid_tag(&contact.curve, group),
                    group: *group,
                    name: name.to_string(),
                    admin_curve: contact.curve,
                    admin_ed: contact.ed25519,
                    epoch: 0,
                    state: GroupState::Invited,
                    inbox_key: seal::new_mailbox_key()?,
                    created: now,
                    members: Vec::new(),
                    invited: Vec::new(),
                    owed: Vec::new(),
                    refresh_due: false,
                    last_sent: 0,
                    relink_until: 0,
                    hold: false,
                    moved_at: 0,
                    previous: Vec::new(),
                    join_version: 0,
                    join_versions: Vec::new(),
                };
                rec.id = self.insert_group(&rec)?;
                rec
            }
        };
        Ok(Received::GroupInvited { group: rec.id })
    }

    /// A roster from `contact`, for a group they run. The caller holds the
    /// transaction.
    #[allow(clippy::too_many_arguments)]
    fn apply_roster(
        &self,
        contact: &ContactRecord,
        group: &[u8; 16],
        epoch: u64,
        name: &str,
        members: &[RosterMember],
        reading: &mut Reading<'_>,
        now: u64,
    ) -> Result<Received, MessagingError> {
        let mut rec = self
            .group_of(&contact.curve, group)?
            .ok_or(MessagingError::BadMessage("roster from someone else"))?;
        if !members
            .iter()
            .any(|m| m.curve25519 == contact.curve && m.ed25519 == contact.ed25519)
        {
            return Err(MessagingError::BadMessage("roster without its admin"));
        }
        let me = self.curve25519();
        let named = members.iter().find(|m| m.curve25519 == me);
        // Left or removed: nothing more of it is read.
        if matches!(rec.state, GroupState::Removed | GroupState::Left) || epoch == rec.epoch {
            return Ok(Received::Duplicate);
        }
        // Older than the one we have: ignored (Olm reads in any order), and
        // the admin told which we hold, so a roster of theirs made on a
        // clock that is behind (a restore) goes past it next time.
        if epoch < rec.epoch {
            if rec.state.active() {
                let held = Body::GroupEpoch {
                    group: *group,
                    epoch: rec.epoch,
                };
                self.tell(contact.id, held, now, Some(reading))?;
            }
            return Ok(Received::Duplicate);
        }
        let Some(mine) = named else {
            // Removed, the group closed, or our invite withdrawn.
            rec.state = GroupState::Removed;
            rec.epoch = epoch;
            rec.members = members.to_vec();
            self.drop_group_traffic(rec.id)?;
            self.save_group(&rec)?;
            return Ok(Received::GroupRemoved { group: rec.id });
        };
        if rec.state == GroupState::Invited {
            // Not ours until we say yes.
            return Ok(Received::Duplicate);
        }
        if mine.inbox != rec.inbox() || mine.ed25519 != self.ed25519() {
            return Err(MessagingError::BadMessage("roster names us wrongly"));
        }
        for m in members.iter().filter(|m| m.curve25519 != me) {
            // Sealing for someone at one of our own mailboxes, or at one a
            // session of ours already writes to, would misdirect them.
            if self.is_ours(&m.inbox)? || self.out_taken(&m.inbox)? {
                return Err(MessagingError::BadMessage("mailbox already in use"));
            }
            // Nor at an address of ours, or one we know as another
            // mailbox's (a contact's session, or another group's member).
            for address in &m.addresses {
                if self.is_our_address(address)? || self.address_elsewhere(&m.inbox, address)? {
                    return Err(MessagingError::BadMessage("mailbox already in use"));
                }
            }
            // A member's identity never changes: not within the group, and
            // not against what a contact proved to us.
            if rec
                .member(&m.curve25519)
                .is_some_and(|old| old.ed25519 != m.ed25519)
            {
                return Err(MessagingError::IdentityChanged);
            }
            if self
                .contact_by_curve(&m.curve25519)?
                .is_some_and(|c| c.confirmed && c.ed25519 != m.ed25519)
            {
                return Err(MessagingError::IdentityChanged);
            }
        }
        // Someone who was in it isn't now: they knew where our mailbox was,
        // so it moves (ADR 0086 item 13), and the admin is told below.
        let someone_left = rec.state == GroupState::Joined
            && rec.members.iter().any(|old| {
                old.curve25519 != me && !members.iter().any(|m| m.curve25519 == old.curve25519)
            });
        for m in members.iter().filter(|m| m.curve25519 != me) {
            self.note_addresses(&m.inbox, &m.addresses)?;
        }
        rec.members = members.to_vec();
        rec.epoch = epoch;
        name.clone_into(&mut rec.name);
        rec.state = GroupState::Joined;
        if someone_left {
            rec.move_mailbox(epoch, now);
        }
        // Our entry as the admin has it doesn't say where our mailbox is
        // now (it moved, our relays changed, or a restore): our answer goes
        // again, at most every ROSTER_REFRESH_SECS. Not to an older wallet,
        // which takes no addresses.
        let (named, ours) = self.naming(&rec.current_key())?;
        let speaks_addresses = !reading.record.legacy && !named.is_empty();
        let stale = speaks_addresses && (mine.relays != named || mine.addresses != ours);
        let due = (someone_left && speaks_addresses)
            || (stale
                && (now >= rec.last_sent.saturating_add(ROSTER_REFRESH_SECS)
                    || rec.last_sent > now));
        if due {
            let join = self.group_join(&mut rec, now)?;
            match self.tell(contact.id, join, now, Some(reading)) {
                Ok(_) => {
                    rec.last_sent = now;
                    rec.refresh_due = false;
                }
                // Sent with the next round's upkeep.
                Err(e) if skippable(&e) => rec.refresh_due = true,
                Err(e) => return Err(e),
            }
        }
        self.save_group(&rec)?;
        self.sync_links(&mut rec, now)?;
        Ok(Received::GroupUpdated { group: rec.id })
    }

    /// The addresses a member's answer names for their group mailbox
    /// `inbox`, checked: none of ours, none another member of the group
    /// has, and none we know as another mailbox's (a contact's session, or
    /// a member's in another group).
    fn check_member_addresses(
        &self,
        rec: &GroupRecord,
        curve: &[u8; 32],
        inbox: &[u8; 32],
        addresses: &[[u8; 32]],
    ) -> Result<(), MessagingError> {
        for address in addresses {
            if self.is_our_address(address)?
                || self.address_elsewhere(inbox, address)?
                || rec.members.iter().any(|m| {
                    m.curve25519 != *curve && (m.inbox == *address || m.addresses.contains(address))
                })
            {
                return Err(MessagingError::BadMessage("mailbox already in use"));
            }
        }
        Ok(())
    }

    /// Relays (or a fallback key) changed: `contact`'s (when they are in
    /// groups we run), or our own (`None`). Those groups' rosters are due
    /// again, and go with
    /// [`Self::group_upkeep`] (at most every [`ROSTER_REFRESH_SECS`]), so
    /// members write to where they can be read. The caller holds the
    /// transaction.
    pub(crate) fn relays_changed(&self, contact: Option<&[u8; 32]>) -> Result<(), MessagingError> {
        let me = self.curve25519();
        for mut rec in self.all_groups()? {
            if rec.admin_curve != me || rec.state != GroupState::Joined {
                continue;
            }
            if contact.is_some_and(|c| rec.member(c).is_none()) {
                continue;
            }
            rec.refresh_due = true;
            self.save_group(&rec)?;
        }
        Ok(())
    }

    /// Run before each sync round: for groups we run, rosters owed to
    /// someone (sent again), and rosters due for changed relays (sent at
    /// most every [`ROSTER_REFRESH_SECS`]); for every group we are in, our
    /// sessions with members kept in step ([`Self::sync_links`]); for one
    /// we are joining, our answer again once a day until the roster comes.
    /// Returns what is ready to post.
    pub fn group_upkeep(&mut self, now: u64) -> Result<Vec<Outgoing>, MessagingError> {
        let me = self.curve25519();
        let mut out = Vec::new();
        for mut rec in self.all_groups()? {
            let tx = self.db.unchecked_transaction()?;
            if rec.admin_curve == me && (rec.state == GroupState::Joined || !rec.owed.is_empty()) {
                let due = rec.state == GroupState::Joined
                    && rec.refresh_due
                    && (now >= rec.last_sent.saturating_add(ROSTER_REFRESH_SECS)
                        || rec.last_sent > now);
                if due {
                    rec.epoch = next_epoch(rec.epoch, now);
                    rec.refresh_due = false;
                    self.refresh_members(&mut rec)?;
                    let to = self.others(&rec);
                    out.extend(self.send_roster(&mut rec, &to, now, None)?);
                    self.save_group(&rec)?;
                } else if !rec.owed.is_empty() {
                    // Owed to a few: not a refresh, so it doesn't put the
                    // next one off (a member always owed one, their queue
                    // kept full, can't stop refreshes for everyone, F-25).
                    let to = rec.owed.clone();
                    let last_sent = rec.last_sent;
                    out.extend(self.send_roster(&mut rec, &to, now, None)?);
                    rec.last_sent = last_sent;
                    self.save_group(&rec)?;
                }
            }
            // In a group someone else runs: our answer is owed again (our
            // relays changed, or our mailbox moved and it couldn't go).
            if rec.admin_curve != me && rec.state == GroupState::Joined && rec.refresh_due {
                if let Some(admin) = self.contact_by_curve(&rec.admin_curve)? {
                    let join = self.group_join(&mut rec, now)?;
                    match self.tell(admin.id, join, now, None) {
                        Ok(ready) => {
                            out.extend(ready);
                            rec.refresh_due = false;
                            rec.last_sent = now;
                            self.save_group(&rec)?;
                        }
                        Err(e) if skippable(&e) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            if rec.state == GroupState::Joined {
                out.extend(self.sync_links(&mut rec, now)?);
            }
            // Joining: our answer again, if the roster hasn't come in a
            // day (it, or the roster, may have been lost; or a restore
            // brought the group back, ADR 0045).
            if rec.state == GroupState::Joining
                && (rec.last_sent == 0
                    || rec.last_sent > now
                    || now >= rec.last_sent.saturating_add(REJOIN_SECS))
            {
                if let Some(admin) = self.contact_by_curve(&rec.admin_curve)? {
                    let join = self.group_join(&mut rec, now)?;
                    match self.tell(admin.id, join, now, None) {
                        Ok(ready) => {
                            out.extend(ready);
                            rec.last_sent = now;
                            self.save_group(&rec)?;
                        }
                        // No session with them yet (a restore still
                        // reconnecting): next round.
                        Err(e) if skippable(&e) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            tx.commit()?;
        }
        Ok(out)
    }

    /// An envelope on our mailbox for a group: a session a member starts
    /// with us, or a message on one.
    pub(crate) fn receive_on_group(
        &mut self,
        rec: GroupRecord,
        message: &OlmMessage,
        seen_tag: &[u8; 32],
        now: u64,
    ) -> Result<Received, MessagingError> {
        if !rec.state.active() {
            return Err(MessagingError::BadMessage("not in that group"));
        }
        let OlmMessage::PreKey(pre_key) = message else {
            // A message on a session: ours with one of its members. Nothing
            // in it says whose, so each is tried (a failed decrypt changes
            // nothing).
            for link in self.links_of(rec.id)? {
                let mut session = self.load_link_session(&link)?;
                let Ok(plain) = session.decrypt(message) else {
                    continue;
                };
                let plain = Zeroizing::new(plain);
                // What reads but isn't a message of ours is tried on the
                // next session: Olm's MAC rules that out, but builds for
                // fuzzing turn the MAC check off (vodozemac's `fuzzing`).
                if Payload::from_bytes(&plain).is_err() {
                    continue;
                }
                return self.read_on_link(&rec, link, session, &plain, seen_tag, now);
            }
            return Err(MessagingError::BadMessage("decrypt"));
        };
        let sender = pre_key.identity_key().to_bytes();
        let tag = self.member_tag(&rec.group, &sender);
        // More from a session we have: they keep sending these until our
        // answer reaches them.
        let existing = self.load_link(&tag)?;
        if let Some(link) = &existing {
            let mut session = self.load_link_session(link)?;
            if let Ok(plain) = session.decrypt(message) {
                let plain = Zeroizing::new(plain);
                let link = self
                    .load_link(&tag)?
                    .ok_or_else(|| MessagingError::Corrupt("group link".into()))?;
                return self.read_on_link(&rec, link, session, &plain, seen_tag, now);
            }
        }
        let me = self.curve25519();
        let Some(member) = rec.member(&sender).cloned() else {
            // Not in the roster we have: perhaps a newer one is on its way.
            // Only a few are left for then, and not for long: anyone can
            // make these, and kept they would fill the mailbox (F-22).
            // Counted per claimed sender too, so one stranger's junk can't
            // crowd out a new member's first message.
            return Err(self.later(&rec.inbox(), &sender, seen_tag, now));
        };
        if !self.is_our_fallback(&pre_key.one_time_key().to_bytes())? {
            return Err(MessagingError::BadMessage("not our fallback key"));
        }
        // Fallback keys aren't used up: one first message, once.
        let mut base = rec.group.to_vec();
        base.extend_from_slice(&sender);
        base.extend_from_slice(&pre_key.base_key().to_bytes());
        let base_tag = self.keys.tag("group-link", &base);
        let used: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM reconnect_seen WHERE tag = ?1)",
            params![base_tag.to_vec()],
            |row| row.get(0),
        )?;
        if used {
            return Err(MessagingError::BadMessage("session already started"));
        }
        // On a copy of the account: nothing changes unless it checks out.
        let mut trial = Account::from_pickle(self.account.pickle());
        let created = trial
            .create_inbound_session(SessionConfig::version_1(), pre_key.identity_key(), pre_key)
            .map_err(|_| MessagingError::BadMessage("session"))?;
        let mut session = created.session;
        let plain = Zeroizing::new(created.plaintext);
        let payload =
            Payload::from_bytes(&plain).map_err(|_| MessagingError::BadMessage("payload"))?;
        let Body::LinkHello { group, name } = &payload.body else {
            return Err(MessagingError::BadMessage("first message must say hello"));
        };
        if *group != rec.group {
            return Err(MessagingError::BadMessage("hello for another group"));
        }
        if let Some(link) = &existing {
            // Both of us started one (our rosters differed): the one started
            // by the key sorting first stands, on both sides.
            if link.ours && !link.proven && me < sender {
                return Err(MessagingError::BadMessage("our session stands"));
            }
            // Theirs, from an older first message: the newer stands.
            if !link.ours && payload.sent_at <= link.started {
                return Err(MessagingError::BadMessage("an older session"));
            }
        }
        let answer = Payload {
            msg_id: seal::random16()?,
            sent_at: now,
            body: Body::LinkHello {
                group: rec.group,
                name: self.name()?,
            },
        };
        let tx = self.db.unchecked_transaction()?;
        let answer = encrypt(&mut session, &answer)?;
        self.queue(
            0,
            -rec.id,
            Some(&member.inbox),
            Some(&member_targets(&member)),
            &answer,
            Queue::Group,
        )?;
        self.flush_waiting(&rec, &member, &tag, &mut session)?;
        let mut link = LinkRecord {
            id: 0,
            grp: rec.id,
            member_tag: tag,
            curve: sender,
            name: name.clone(),
            inbox: member.inbox,
            ours: false,
            fallback: [0; 32],
            proven: true,
            started: payload.sent_at,
        };
        self.save_link(&mut link, &session)?;
        // Remembered while the key it used can still open sessions.
        self.db.execute(
            "INSERT INTO reconnect_seen (tag, key_tag) VALUES (?1, ?2)",
            params![
                base_tag.to_vec(),
                self.keys
                    .tag("fallback", &pre_key.one_time_key().to_bytes())
                    .to_vec()
            ],
        )?;
        self.save_account(&trial)?;
        self.remember(seen_tag, now)?;
        tx.commit()?;
        self.account = trial;
        Ok(Received::GroupLinked { group: rec.id })
    }

    /// A message read on our session with a member (`session` has read
    /// it).
    fn read_on_link(
        &self,
        rec: &GroupRecord,
        mut link: LinkRecord,
        mut session: Session,
        plain: &[u8],
        seen_tag: &[u8; 32],
        now: u64,
    ) -> Result<Received, MessagingError> {
        let Some(member) = rec.member(&link.curve).cloned() else {
            return Err(MessagingError::BadMessage("not in the group"));
        };
        let payload =
            Payload::from_bytes(plain).map_err(|_| MessagingError::BadMessage("payload"))?;
        let tx = self.db.unchecked_transaction()?;
        let first = !link.proven;
        link.proven = true;
        let received = match &payload.body {
            Body::LinkHello { group, name } if *group == rec.group => {
                name.clone_into(&mut link.name);
                if first {
                    Received::GroupLinked { group: rec.id }
                } else {
                    Received::Duplicate
                }
            }
            Body::Text(_) => self.store_group_message(rec, &link.curve, false, &payload, now)?,
            _ => return Err(MessagingError::BadMessage("not a group message")),
        };
        if first {
            self.flush_waiting(rec, &member, &link.member_tag, &mut session)?;
        }
        self.save_link(&mut link, &session)?;
        self.remember(seen_tag, now)?;
        tx.commit()?;
        Ok(received)
    }

    /// Every group we are in, were in, are joining, or are invited to,
    /// oldest first.
    pub fn groups(&self) -> Result<Vec<Group>, MessagingError> {
        let me = self.curve25519();
        let mut out = Vec::new();
        for rec in self.all_groups()? {
            let mut members = Vec::with_capacity(rec.members.len());
            for m in &rec.members {
                let contact = self.contact_by_curve(&m.curve25519)?;
                let link = self.load_link(&self.member_tag(&rec.group, &m.curve25519))?;
                let name = match &contact {
                    Some(c) => self.contact_name(c)?,
                    None => link.as_ref().map(|l| l.name.clone()).unwrap_or_default(),
                };
                members.push(GroupMember {
                    curve25519: m.curve25519,
                    ed25519: m.ed25519,
                    contact: contact.map(|c| c.id),
                    name,
                    admin: m.curve25519 == rec.admin_curve,
                    you: m.curve25519 == me,
                    linked: m.curve25519 == me || link.is_some_and(|l| l.proven),
                });
            }
            let count = |sql: &str, value: i64| -> Result<usize, MessagingError> {
                let n: i64 = self
                    .db
                    .query_row(sql, params![rec.id, value], |row| row.get(0))?;
                Ok(usize::try_from(n).unwrap_or(usize::MAX))
            };
            out.push(Group {
                id: rec.id,
                group_id: rec.group,
                name: rec.name.clone(),
                admin: rec.admin_curve == me,
                admin_contact: self.contact_by_curve(&rec.admin_curve)?.map(|c| c.id),
                state: rec.state,
                members,
                invited: rec.invited.len(),
                needs_check: rec.hold,
                unread: count(
                    "SELECT COUNT(*) FROM group_messages WHERE grp = ?1 AND id > ?2",
                    self.group_read_mark(rec.id)?,
                )?,
                waiting: count(
                    "SELECT COUNT(*) FROM group_waiting WHERE grp = ?1 AND ?2 = ?2",
                    0,
                )?,
            });
        }
        Ok(out)
    }

    /// A contact's name, as they give it.
    fn contact_name(&self, contact: &ContactRecord) -> Result<String, MessagingError> {
        let sealed: Vec<u8> = self.db.query_row(
            "SELECT name FROM contacts WHERE id = ?1",
            params![contact.id],
            |row| row.get(0),
        )?;
        let name = seal::open(
            &self.keys.seal,
            &record_aad("name", &contact.curve_tag),
            &sealed,
        )?;
        String::from_utf8(name.to_vec()).map_err(|_| MessagingError::Corrupt("name".into()))
    }

    /// A group's messages, oldest first: the newest `limit` of them.
    pub fn group_messages(
        &self,
        group: i64,
        limit: u32,
    ) -> Result<Vec<GroupMessage>, MessagingError> {
        let rec = self
            .load_group("id = ?1", &group)?
            .ok_or(MessagingError::NoGroup)?;
        let mut stmt = self.db.prepare(
            "SELECT tag, body FROM group_messages WHERE grp = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![rec.id, limit], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let damaged = || MessagingError::Corrupt("group message".into());
        let mut out = Vec::new();
        for row in rows {
            let (tag, sealed) = row?;
            let plain = seal::open(
                &self.keys.seal,
                &group_message_aad(&rec.gid_tag, &tag),
                &sealed,
            )?;
            if plain.len() < 41 {
                return Err(damaged());
            }
            let payload = Payload::from_bytes(&plain[41..]).map_err(|_| damaged())?;
            out.push(GroupMessage {
                outgoing: plain[0] != 0,
                stored_at: u64_at(&plain, 1)?,
                sender: array32(&plain[9..41])?,
                sent_at: payload.sent_at,
                msg_id: payload.msg_id,
                body: payload.body,
            });
        }
        out.reverse();
        Ok(out)
    }

    /// Marks a group's messages read, up to the newest now.
    pub fn mark_group_read(&self, group: i64) -> Result<(), MessagingError> {
        let newest: Option<i64> = self.db.query_row(
            "SELECT MAX(id) FROM group_messages WHERE grp = ?1",
            params![group],
            |row| row.get(0),
        )?;
        match newest {
            Some(id) => self.set_group_read_mark(group, id),
            None => Ok(()),
        }
    }

    fn group_read_mark(&self, group: i64) -> Result<i64, MessagingError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![format!("group-read/{group}")],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value
            .and_then(|bytes| u64_at(&bytes, 0).ok())
            .map_or(0, |id| i64::try_from(id).unwrap_or(i64::MAX)))
    }

    fn set_group_read_mark(&self, group: i64, id: i64) -> Result<(), MessagingError> {
        let id = u64::try_from(id).unwrap_or(0);
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![format!("group-read/{group}"), id.to_le_bytes().to_vec()],
        )?;
        Ok(())
    }
}

/// A group as a backup keeps it (ADR 0045), checked before anything is
/// written. One we run keeps its members (identity key and mailbox; the
/// rest comes from the contacts the backup keeps) and who is invited.
pub(crate) struct BackupGroup {
    group: [u8; 16],
    admin: [u8; 32],
    admin_ed: [u8; 32],
    name: String,
    inbox_key: Zeroizing<[u8; 32]>,
    epoch: u64,
    created: u64,
    members: Vec<([u8; 32], [u8; 32])>,
    invited: Vec<[u8; 32]>,
}

/// A group in the backup's groups part, as written: keys in hex, borrowed
/// from the (wiped) buffer it is read from or written to, so a mailbox key
/// is never copied into a string nobody wipes.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireGroup<'a> {
    group: &'a str,
    admin: &'a str,
    name: String,
    inbox_key: &'a str,
    epoch: u64,
    created: u64,
    #[serde(borrow)]
    members: Vec<WireMember<'a>>,
    #[serde(borrow)]
    invited: Vec<&'a str>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireMember<'a> {
    curve: &'a str,
    inbox: &'a str,
}

impl BackupGroup {
    /// The groups in a backup's groups part (`plain`: opened, a JSON list;
    /// checked: sizes, keys, no group, mailbox or mailbox key twice).
    /// Groups run by someone who isn't among its contacts (`contacts`:
    /// identity and signing keys), or that don't name us at our mailbox,
    /// are left out; anything malformed refuses them all.
    pub(crate) fn parse(
        plain: &[u8],
        own_curve: &[u8; 32],
        own_ed: &[u8; 32],
        contacts: &[([u8; 32], [u8; 32])],
    ) -> Result<Vec<BackupGroup>, MessagingError> {
        let damaged = || MessagingError::Corrupt("backup".into());
        let wire: Vec<WireGroup<'_>> = serde_json::from_slice(plain).map_err(|_| damaged())?;
        if wire.len() > MAX_GROUPS as usize {
            return Err(damaged());
        }
        let key = |s: &str| -> Result<Zeroizing<[u8; 32]>, MessagingError> {
            let mut out = Zeroizing::new([0u8; 32]);
            hex::decode_to_slice(s, out.as_mut()).map_err(|_| damaged())?;
            Ok(out)
        };
        let mut out: Vec<BackupGroup> = Vec::new();
        let mut addresses: BTreeSet<[u8; 32]> = BTreeSet::new();
        for g in &wire {
            let mut group = [0u8; 16];
            hex::decode_to_slice(g.group, &mut group).map_err(|_| damaged())?;
            let admin = *key(g.admin)?;
            if g.name.chars().count() > MAX_GROUP_NAME_CHARS
                || g.members.len() + g.invited.len() > MAX_GROUP_MEMBERS
            {
                return Err(damaged());
            }
            let inbox_key = key(g.inbox_key)?;
            let address = seal::mailbox_address(&inbox_key);
            let mut members: Vec<([u8; 32], [u8; 32])> = Vec::new();
            for m in &g.members {
                let (curve, inbox) = (*key(m.curve)?, *key(m.inbox)?);
                if members.iter().any(|(c, i)| *c == curve || *i == inbox) {
                    return Err(damaged());
                }
                members.push((curve, inbox));
            }
            let invited = g
                .invited
                .iter()
                .map(|c| key(c).map(|k| *k))
                .collect::<Result<Vec<_>, _>>()?;
            // Every mailbox named, ours and members', once across all.
            for a in std::iter::once(address).chain(
                members
                    .iter()
                    .filter(|(c, _)| c != own_curve)
                    .map(|(_, i)| *i),
            ) {
                if !addresses.insert(a) {
                    return Err(damaged());
                }
            }
            if out.iter().any(|o| o.admin == admin && o.group == group) {
                return Err(damaged());
            }
            let admin_ed = if admin == *own_curve {
                // One we run: it lists us, at our mailbox for it.
                if !members.iter().any(|(c, i)| c == own_curve && *i == address) {
                    continue;
                }
                *own_ed
            } else {
                match contacts.iter().find(|(c, _)| *c == admin) {
                    Some((_, ed)) => *ed,
                    None => continue,
                }
            };
            out.push(BackupGroup {
                group,
                admin,
                admin_ed,
                name: g.name.clone(),
                inbox_key,
                epoch: g.epoch,
                created: g.created,
                members,
                invited,
            });
        }
        Ok(out)
    }
}

impl Chat {
    /// The groups part of a backup (ADR 0045): a JSON list, written into a
    /// buffer that is wiped, of the groups we are in or joining, the ones
    /// run by others first (they are small), then ours, as many as fit in
    /// `budget` bytes. Also how many were left out.
    pub(crate) fn backup_groups(
        &self,
        budget: usize,
    ) -> Result<(Zeroizing<Vec<u8>>, usize), MessagingError> {
        let me = self.curve25519();
        let mut groups: Vec<GroupRecord> = self
            .all_groups()?
            .into_iter()
            .filter(|g| g.state.active())
            .collect();
        groups.sort_by_key(|g| (g.admin_curve == me, g.id));
        let budget = budget.min(GROUP_BACKUP_BYTES);
        // Room for all of it from the start: growing would leave copies.
        let mut out = Zeroizing::new(Vec::with_capacity(budget + 2));
        out.push(b'[');
        let mut left_out = 0usize;
        for g in &groups {
            let ours = g.admin_curve == me;
            let hex32 = |k: &[u8; 32]| Zeroizing::new(hex::encode(k));
            let (gid, admin, inbox_key) = (
                Zeroizing::new(hex::encode(g.group)),
                hex32(&g.admin_curve),
                hex32(&g.inbox_key),
            );
            let members: Vec<(Zeroizing<String>, Zeroizing<String>)> = if ours {
                g.members
                    .iter()
                    .map(|m| (hex32(&m.curve25519), hex32(&m.inbox)))
                    .collect()
            } else {
                Vec::new()
            };
            let invited: Vec<Zeroizing<String>> = if ours {
                g.invited.iter().map(hex32).collect()
            } else {
                Vec::new()
            };
            let wire = WireGroup {
                group: &gid,
                admin: &admin,
                name: g.name.clone(),
                inbox_key: &inbox_key,
                epoch: g.epoch,
                created: g.created,
                members: members
                    .iter()
                    .map(|(curve, inbox)| WireMember { curve, inbox })
                    .collect(),
                invited: invited.iter().map(|c| c.as_str()).collect(),
            };
            let mut one = Zeroizing::new(Vec::with_capacity(16 * 1024));
            serde_json::to_writer(&mut *one, &wire)
                .map_err(|_| MessagingError::Corrupt("backup".into()))?;
            // The comma before it, and the closing bracket.
            if out.len() + one.len() + 2 > budget {
                left_out += 1;
                continue;
            }
            if out.len() > 1 {
                out.push(b',');
            }
            out.extend_from_slice(&one);
        }
        out.push(b']');
        Ok((out, left_out))
    }

    /// Puts back the groups of a backup (ADR 0045), in a store being built
    /// (contacts, their relays and fallback keys already in it). One run by
    /// someone else comes back joining, asking its admin for the roster
    /// again. One we run comes back with its members as the backup had
    /// them, held until the user checks them ([`Self::confirm_group`]);
    /// members no longer among our contacts are left out of it. Our
    /// sessions with members are gone: we start one with each. The caller
    /// holds the transaction.
    pub(crate) fn restore_groups(&self, groups: &[BackupGroup]) -> Result<(), MessagingError> {
        let me = self.curve25519();
        for g in groups {
            let ours = g.admin == me;
            let mut rec = GroupRecord {
                id: 0,
                gid_tag: self.gid_tag(&g.admin, &g.group),
                group: g.group,
                name: g.name.clone(),
                admin_curve: g.admin,
                admin_ed: g.admin_ed,
                epoch: if ours { g.epoch } else { 0 },
                state: if ours {
                    GroupState::Joined
                } else {
                    GroupState::Joining
                },
                inbox_key: g.inbox_key.clone(),
                created: g.created,
                members: Vec::new(),
                invited: if ours { g.invited.clone() } else { Vec::new() },
                owed: Vec::new(),
                refresh_due: false,
                last_sent: 0,
                relink_until: u64::MAX,
                hold: ours,
                moved_at: 0,
                previous: Vec::new(),
                join_version: 0,
                join_versions: Vec::new(),
            };
            if ours {
                for (curve, inbox) in &g.members {
                    let ed25519 = if *curve == me {
                        self.ed25519()
                    } else {
                        // A member is a contact of ours (we invited them).
                        match self.contact_by_curve(curve)? {
                            Some(c) => c.ed25519,
                            None => continue,
                        }
                    };
                    // Where their mailbox is on each relay comes with the
                    // roster's answers: each member sends theirs again when
                    // the roster names them without it.
                    rec.members.push(RosterMember {
                        curve25519: *curve,
                        ed25519,
                        inbox: *inbox,
                        relays: Vec::new(),
                        fallback: None,
                        addresses: Vec::new(),
                    });
                }
                self.refresh_members(&mut rec)?;
            }
            self.insert_group(&rec)?;
        }
        Ok(())
    }
}
#[cfg(test)]
impl Chat {
    /// A group we run with `members` (made up) beside us, put straight in
    /// the store: for tests of sizes.
    pub(crate) fn test_group(&self, n: u8, members: usize) -> Result<i64, MessagingError> {
        let me = self.curve25519();
        let group = [n; 16];
        let mut rec = GroupRecord {
            id: 0,
            gid_tag: self.gid_tag(&me, &group),
            group,
            name: "g".repeat(MAX_GROUP_NAME_CHARS),
            admin_curve: me,
            admin_ed: self.ed25519(),
            epoch: 1,
            state: GroupState::Joined,
            inbox_key: seal::new_mailbox_key()?,
            created: 0,
            members: Vec::new(),
            invited: Vec::new(),
            owed: Vec::new(),
            refresh_due: false,
            last_sent: 0,
            relink_until: 0,
            hold: false,
            moved_at: 0,
            previous: Vec::new(),
            join_version: 0,
            join_versions: Vec::new(),
        };
        rec.members.push(self.own_member(&rec)?);
        for i in 0..members {
            let k = [
                n,
                u8::try_from(i).unwrap_or(0),
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
                7,
            ];
            rec.members.push(RosterMember {
                curve25519: k,
                ed25519: k,
                inbox: k,
                relays: Vec::new(),
                fallback: None,
                addresses: Vec::new(),
            });
        }
        self.insert_group(&rec)
    }
}

/// Where to post to a member: their relays, at their group mailbox's
/// address on each (ADR 0086 item 12), or, for an older wallet's, at its
/// handle.
fn member_targets(m: &RosterMember) -> Targets {
    if !m.addresses.is_empty() && m.addresses.len() == m.relays.len() {
        (m.relays.clone(), m.addresses.clone())
    } else {
        (m.relays.clone(), vec![m.inbox; m.relays.len()])
    }
}

/// A group message's associated data: its group and its own index.
fn group_message_aad(gid_tag: &[u8; 32], tag: &[u8]) -> Vec<u8> {
    let mut id = gid_tag.to_vec();
    id.extend_from_slice(tag);
    record_aad("group-message", &id)
}
