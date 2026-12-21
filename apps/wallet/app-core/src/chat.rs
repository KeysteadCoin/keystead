//! Chat in the app (ADR 0037, 0038; M3). The chat store opens and closes
//! with the wallet: its key comes from the wallet's recovery seed (which
//! never leaves the wallet), so chat locks with it. A sync engine carries
//! envelopes to and from relays on a thread of the shell's, and the chat
//! backup is kept on our relays.
//!
//! What crosses to the interface: names, message text (cleaned for
//! display, never logged), invite links (public keys and addresses only)
//! and safety codes. Never a key.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use keystead_chat_sync::tcp::{AddressPolicy, TcpConnector};
use keystead_chat_sync::ChatSync;
use keystead_common::{Amount, Hash256};
use keystead_consensus::Network;
use keystead_messaging::{
    safety_code, BackupKeys, Body, Chat, GroupState, Invite, MessagingError, Received,
};
use keystead_wallet_core::hd::ChatKeys;
use keystead_wallet_core::link::display_safe;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{say, UserError};

/// A home relay and the key its node proved when first seen, if yet.
pub(crate) type RelayWithKey = (String, Option<[u8; 32]>);

/// How often chat syncs while the wallet is unlocked, at most this long
/// apart (sooner when a message waits).
pub const SYNC_SECS: u64 = 30;
/// How long a contact we started again with after a restore (ADR 0041) may
/// take to answer before the app suggests an invite instead.
pub const RECONNECT_PATIENCE_SECS: u64 = 3 * 24 * 60 * 60;
/// The backup is saved again at least this often.
const BACKUP_SECS: u64 = 7 * 24 * 60 * 60;
/// How long a new invite works.
pub const INVITE_SECS: u64 = keystead_messaging::DEFAULT_INVITE_SECS;

/// The chat store of the unlocked wallet, and what keeps it in step.
pub(crate) struct ChatSession {
    chat: Chat,
    sync: ChatSync<TcpConnector>,
    backup: BackupKeys,
    /// When the next sync round is due (Unix seconds).
    due: u64,
    /// When the backup was last saved on a relay (0: not this session).
    backed_up: u64,
    /// When saving the backup was last tried to the end (0: not this
    /// session): what schedules the next.
    backup_tried: u64,
    /// Something worth keeping changed since (a contact, our relays).
    backup_wanted: bool,
    /// The last round's problems, in plain words (no keys or messages).
    problems: Vec<String>,
    last_sync: Option<u64>,
}

/// The chat store of one wallet.
pub(crate) fn chat_path(data_dir: &Path, keys: &ChatKeys) -> PathBuf {
    chat_dir(data_dir, keys).join("chat.db")
}

fn make_folder(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(dir) => {
            std::fs::create_dir_all(dir).map_err(|_| "Chat couldn't make its folder.".to_string())
        }
        None => Ok(()),
    }
}

/// Makes the chat store's folder, for a restore.
pub(crate) fn prepare_folder(path: &Path) -> Result<(), String> {
    make_folder(path)
}

/// Sets an older chat store aside (renamed, with its logs, never deleted):
/// it can't be used, and a new one needs its place. Returns the new name.
pub(crate) fn set_aside(path: &Path, now: u64) -> Result<PathBuf, String> {
    // A name nothing has (renaming onto a file would replace it).
    let with = |extra: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(extra);
        PathBuf::from(name)
    };
    let free = |name: &PathBuf| {
        ["", "-wal", "-journal"].iter().all(|suffix| {
            let mut n = name.as_os_str().to_owned();
            n.push(suffix);
            !PathBuf::from(n).exists()
        })
    };
    let aside = (0u32..1_000)
        .map(|n| {
            if n == 0 {
                with(&format!(".older-{now}"))
            } else {
                with(&format!(".older-{now}-{n}"))
            }
        })
        .find(free)
        .ok_or_else(|| "Chat couldn't set the older file aside.".to_string())?;
    for suffix in ["-wal", "-journal"] {
        let mut log = path.as_os_str().to_owned();
        log.push(suffix);
        let log = PathBuf::from(log);
        if log.exists() {
            let mut to = aside.as_os_str().to_owned();
            to.push(suffix);
            std::fs::rename(&log, PathBuf::from(to))
                .map_err(|_| "Chat couldn't set the older file aside.".to_string())?;
        }
    }
    std::fs::rename(path, &aside)
        .map_err(|_| "Chat couldn't set the older file aside.".to_string())?;
    Ok(aside)
}

/// The chat store's folder for one wallet: named by a hash of its store
/// key, so a store left by another wallet (or another network) is never in
/// the way, and nothing has to be deleted.
pub(crate) fn chat_dir(data_dir: &Path, keys: &ChatKeys) -> PathBuf {
    let mut data = Zeroizing::new(b"keystead/chat-dir/v1".to_vec());
    data.extend_from_slice(keys.store.as_slice());
    let tag = Hash256::sha256(&data).0;
    data_dir.join("chat").join(hex::encode(&tag[..8]))
}

pub(crate) fn policy(network: Network) -> AddressPolicy {
    // Regtest relays run on this machine or its network; anywhere else a
    // contact's relays must be public servers (ADR 0038).
    if network == Network::Regtest {
        AddressPolicy::Any
    } else {
        AddressPolicy::PublicOnly
    }
}

/// The relays a chat starts with until the user names others (ADR 0094):
/// on testnet the project's seed servers, which run the chat relay on their
/// node port, shown as run by the Keystead project. None on regtest, which
/// stays on one machine, and none on mainnet until it has relays from at
/// least two different operators, one from each.
pub(crate) fn default_relays(network: Network) -> Vec<String> {
    // Tests only: a relay in process stands in for the seed servers, given
    // to a fresh chat exactly as testnet's are (the integration test of two
    // fresh installs). Per thread, so tests running side by side are
    // untouched; never in a build anyone runs.
    #[cfg(test)]
    if let Some(relays) = tests::TEST_DEFAULT_RELAYS.with(|r| r.borrow().clone()) {
        return relays;
    }
    match network {
        Network::Testnet => keystead_node::seed_nodes::seed_nodes(network)
            .iter()
            .map(|seed| seed.to_string())
            .collect(),
        Network::Mainnet | Network::Regtest => Vec::new(),
    }
}

/// The plain words for what went wrong with the chat store.
pub(crate) fn chat_problem(e: &MessagingError) -> String {
    match e {
        MessagingError::InUse => {
            "Chat is open in another copy of Keystead. Close it there to chat here.".into()
        }
        MessagingError::Exists => {
            "Chat files from before are in the way in the data folder (a store or a log left behind). Move them elsewhere, then try again.".into()
        }
        MessagingError::Io(e) => format!(
            "Chat couldn't be stored in the data folder ({e}). If the folder is on a FAT32 or exFAT drive, it needs one that supports links."
        ),
        other => format!("Chat couldn't be opened: {other}"),
    }
}

impl ChatSession {
    /// Opens the wallet's chat store, or, when `create` names an identity
    /// number ([`Chat::identity_number`]) and there is none, creates one
    /// with that number. `None` when there is none to open (a restored
    /// wallet, until its chats are brought back or started fresh). The flag
    /// says whether the store was made just now.
    pub(crate) fn open(
        data_dir: &Path,
        keys: &ChatKeys,
        network: Network,
        magic: [u8; 4],
        create: Option<u64>,
        now: u64,
    ) -> Result<Option<(ChatSession, bool)>, String> {
        let path = chat_path(data_dir, keys);
        let (chat, created) = if path.exists() {
            (
                Chat::open(&path, &keys.store).map_err(|e| chat_problem(&e))?,
                false,
            )
        } else if let Some(identity_number) = create {
            make_folder(&path)?;
            (
                Chat::create_numbered(&path, &keys.store, identity_number)
                    .map_err(|e| chat_problem(&e))?,
                true,
            )
        } else {
            return Ok(None);
        };
        Ok(Some((
            ChatSession::new(chat, keys, network, magic, now),
            created,
        )))
    }

    /// A session for a chat store just opened, made or restored.
    pub(crate) fn new(
        mut chat: Chat,
        keys: &ChatKeys,
        network: Network,
        magic: [u8; 4],
        now: u64,
    ) -> ChatSession {
        // A chat with no relays yet starts on the network's defaults; a
        // store that refuses them leaves the choice to the user, as before.
        let defaults = default_relays(network);
        let defaulted = !defaults.is_empty()
            && chat.relays().is_ok_and(|relays| relays.is_empty())
            && chat.set_relays(&defaults, now).is_ok();
        ChatSession {
            chat,
            sync: ChatSync::new(TcpConnector::new(magic, policy(network))),
            backup: BackupKeys::from_seed(&keys.backup),
            due: now,
            backed_up: 0,
            backup_tried: 0,
            backup_wanted: defaulted,
            problems: Vec::new(),
            last_sync: None,
        }
    }

    /// How many times the store has been opened.
    pub(crate) fn generation(&self) -> Result<u64, String> {
        self.chat.generation().map_err(|e| chat_problem(&e))
    }

    /// The request ID of our latest request for money to `contact`.
    #[cfg(test)]
    pub(crate) fn last_request_id(&self, contact: i64) -> [u8; 16] {
        self.chat
            .messages(contact, 500)
            .unwrap()
            .into_iter()
            .rev()
            .find_map(|m| match m.body {
                Body::PaymentRequest { request_id, .. } if m.outgoing => Some(request_id),
                _ => None,
            })
            .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn identity_number(&self) -> u64 {
        self.chat.identity_number().unwrap()
    }

    /// Restored: starts again with each contact the backup kept enough
    /// about (ADR 0041), at once rather than at the first round, so the list
    /// never shows them as needing an invite meanwhile.
    pub(crate) fn start_again(&mut self, now: u64) {
        if self.chat.reconnect(now).is_ok() {
            self.due = now;
        }
    }

    /// Pins a relay's identity seen by a search before the store existed.
    pub(crate) fn pin_relay(&self, endpoint: &str, salt: [u8; 32]) -> Result<(), String> {
        self.chat
            .pin_relay(endpoint, salt)
            .map_err(|e| chat_problem(&e))
    }

    /// Our home relays, each with the key its node proved when first seen
    /// (ADR 0040), if one has been yet.
    pub(crate) fn relay_keys(&self) -> Result<Vec<RelayWithKey>, String> {
        let pins = self.chat.relay_key_pins().map_err(|e| chat_problem(&e))?;
        Ok(self
            .chat
            .relays()
            .map_err(|e| chat_problem(&e))?
            .into_iter()
            .map(|relay| {
                let key = pins.iter().find(|(e, _)| *e == relay).map(|(_, k)| *k);
                (relay, key)
            })
            .collect())
    }

    /// Pins the key a relay's node proved, seen by a search before the
    /// store existed (ADR 0040).
    pub(crate) fn pin_relay_key(&self, endpoint: &str, key: [u8; 32]) -> Result<(), String> {
        self.chat
            .pin_relay_key(endpoint, key)
            .map_err(|e| chat_problem(&e))
    }

    /// Counts one more opening or closing, to at least `at_least`.
    pub(crate) fn raise_generation(&self, at_least: u64) -> Result<u64, String> {
        self.chat
            .raise_generation(at_least)
            .map_err(|e| chat_problem(&e))
    }

    /// One sync round, if due (or `force`d), and the backup if it is due:
    /// what arrived, for notices. Returns `None` when nothing ran.
    pub(crate) fn tick(&mut self, now: u64, force: bool) -> Option<Vec<Received>> {
        if !force && now < self.due {
            return None;
        }
        if self.chat.relays().map_or(true, |r| r.is_empty()) {
            self.problems = vec!["Choose your chat relays in Settings to start chatting.".into()];
            self.due = now.saturating_add(SYNC_SECS);
            return Some(Vec::new());
        }
        // Our fallback key, replaced when due, and contacts not yet told of
        // it told before this round posts (ADR 0041); the backup keeps the
        // new one. A failure means the old one serves a while longer: said,
        // and tried again next round.
        let renewed = self.chat.rotate_fallback_if_due(now);
        if let Ok(true) = renewed {
            self.backup_wanted = true;
        }
        // Groups (ADR 0044): rosters owed or due, sessions with members
        // started again. Best effort: what fails is tried next round.
        let _ = self.chat.group_upkeep(now);
        // Restored: start again with each contact the backup kept enough
        // about, without an invite (ADR 0041); posted by this round. Each is
        // tried once (it then waits for their answer).
        let reconnected = self.chat.reconnect(now);
        let received = match self.sync.sync(&mut self.chat, now) {
            Ok(report) => {
                self.problems = report.problems;
                self.last_sync = Some(now);
                self.due = report
                    .next_post_at
                    .map_or(now.saturating_add(SYNC_SECS), |at| {
                        at.min(now.saturating_add(SYNC_SECS))
                    });
                // What the backup holds changed: a contact, their name, or
                // their relays; who is in a group (ADR 0045).
                if report.received.iter().any(|r| {
                    matches!(
                        r,
                        Received::Contact { .. }
                            | Received::Welcome { .. }
                            | Received::Relays { .. }
                            | Received::Keys { .. }
                            | Received::GroupUpdated { .. }
                            | Received::GroupRemoved { .. }
                    )
                }) {
                    self.backup_wanted = true;
                }
                report.received
            }
            Err(e) => {
                self.problems = vec![format!("Chat couldn't sync: {e}")];
                self.due = now.saturating_add(SYNC_SECS);
                Vec::new()
            }
        };
        if let Err(e) = reconnected {
            self.problems
                .push(format!("Chat couldn't reconnect with your contacts: {e}"));
        }
        if let Err(e) = renewed {
            self.problems
                .push(format!("Chat couldn't renew its key for reconnecting: {e}"));
        }
        let backup_due = self.backup_wanted
            || self.backup_tried == 0
            || now.saturating_sub(self.backup_tried) >= BACKUP_SECS;
        if backup_due {
            match self.sync.save_backup(&self.chat, &self.backup, now) {
                Ok(saved) => {
                    if saved.saved_on > 0 {
                        self.backed_up = now;
                    }
                    // Not on every relay yet: tried again (the same backup)
                    // next round.
                    if saved.complete {
                        self.backup_wanted = false;
                        self.backup_tried = now;
                    }
                    self.problems.extend(saved.problems);
                }
                Err(e) => self.problems.push(format!("Chat backup: {e}")),
            }
        }
        Some(received)
    }

    /// Whether a backup with what changed since the last one is still to
    /// be saved on every relay.
    #[cfg(test)]
    pub(crate) fn backup_pending(&self) -> bool {
        self.backup_wanted
    }

    pub(crate) fn status(&self) -> Result<ChatStatus, UserError> {
        let relays = self.chat.relays().map_err(say)?;
        Ok(ChatStatus {
            ready: true,
            can_set_up: false,
            name: self.chat.name().map_err(say)?,
            needs_relays: relays.is_empty(),
            relays,
            project_relays: Vec::new(),
            problems: self.problems.clone(),
            last_sync: self.last_sync,
            backed_up: (self.backed_up > 0).then_some(self.backed_up),
            other_chat_elsewhere: self.sync.newer_identity().is_some(),
        })
    }

    /// Keeps using this chat when another of the wallet's, started on
    /// another device, holds some of its relays: numbered above it, so its
    /// backups replace the other's from the next save on (ADR 0039).
    pub(crate) fn keep_this_chat(&mut self, now: u64) -> Result<(), UserError> {
        let Some(other) = self.sync.newer_identity() else {
            return Err("No other chat of this wallet was found on your relays.".into());
        };
        self.chat.outrank(other).map_err(say)?;
        self.sync.forget_pending();
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    pub(crate) fn set_name(&mut self, name: &str) -> Result<(), UserError> {
        let name = name.trim();
        self.chat.set_name(name).map_err(|_| {
            format!(
                "A name can have at most {} characters.",
                keystead_messaging::payload::MAX_NAME_CHARS
            )
        })?;
        self.backup_wanted = true;
        Ok(())
    }

    pub(crate) fn set_relays(&mut self, relays: &[String], now: u64) -> Result<(), UserError> {
        let relays: Vec<String> = relays.iter().map(|r| r.trim().to_string()).collect();
        self.chat.set_relays(&relays, now).map_err(|_| {
            "Name 1 to 3 different relays, each as host:port (for example relay.example.org:9333)."
                .to_string()
        })?;
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    pub(crate) fn contacts(&self, now: u64) -> Result<Vec<ChatContact>, UserError> {
        let own = self.chat.ed25519();
        Ok(self
            .chat
            .contacts()
            .map_err(say)?
            .into_iter()
            .map(|c| ChatContact {
                id: c.id,
                name: display_safe(&c.name),
                confirmed: c.confirmed,
                needs_reconnect: c.needs_reconnect,
                reconnecting: c.reconnecting.is_some(),
                no_answer: c
                    .reconnecting
                    .is_some_and(|since| now.saturating_sub(since) >= RECONNECT_PATIENCE_SECS),
                pending: c.pending,
                waiting: c.waiting,
                unread: c.unread,
                safety_code: safety_code(&own, &c.ed25519),
            })
            .collect())
    }

    /// The addresses contacts have asked to be paid to (their recent
    /// requests): the address-poisoning check compares against these too
    /// (`wallet-safety.md` Part 2).
    pub(crate) fn requested_addresses(&self) -> Result<Vec<String>, UserError> {
        let mut out = Vec::new();
        for contact in self.chat.contacts().map_err(say)? {
            for m in self.chat.messages(contact.id, REQUEST_SCAN).map_err(say)? {
                if let Body::PaymentRequest { address, .. } = m.body {
                    if !m.outgoing && !out.contains(&address) {
                        out.push(address);
                    }
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn messages(&self, contact: i64, limit: u32) -> Result<Vec<ChatMessage>, UserError> {
        let stored = self.chat.messages(contact, limit).map_err(say)?;
        let paid = Answers::of(&stored);
        Ok(stored
            .into_iter()
            .map(|m| ChatMessage {
                answered: paid.answered.contains(&m.msg_id),
                reused: paid.reused.contains(&m.msg_id),
                ..ChatMessage::from_body(m.outgoing, m.sent_at, m.stored_at, m.msg_id, m.body)
            })
            .collect())
    }

    /// Their request for money with message ID `msg_id`, among the last
    /// [`REQUEST_SCAN`] messages with `contact`.
    pub(crate) fn request(
        &self,
        contact: i64,
        msg_id: [u8; 16],
    ) -> Result<PaymentRequest, UserError> {
        let stored = self.chat.messages(contact, REQUEST_SCAN).map_err(say)?;
        let paid = Answers::of(&stored);
        if paid.reused.contains(&msg_id) {
            return Err(
                "This request repeats an earlier one of theirs, so it can't be answered. \
                        Ask them to send it again."
                    .into(),
            );
        }
        let answered = paid.answered.contains(&msg_id);
        let used = paid.txids;
        stored
            .into_iter()
            .find(|m| m.msg_id == msg_id && !m.outgoing)
            .and_then(|m| match m.body {
                Body::PaymentRequest {
                    request_id,
                    coin,
                    amount,
                    address,
                    ..
                } => Some(PaymentRequest {
                    answered,
                    used: used.clone(),
                    request_id,
                    coin,
                    amount,
                    address,
                }),
                _ => None,
            })
            .ok_or_else(|| "That request for money isn't in this conversation.".to_string())
    }

    /// Tells `contact` we paid their request `request_id`, with the
    /// transaction. The caller has checked the transaction against it.
    pub(crate) fn tell_paid(
        &mut self,
        contact: i64,
        request_id: [u8; 16],
        txid: String,
        now: u64,
    ) -> Result<(), UserError> {
        self.chat
            .send(contact, Body::Paid { request_id, txid }, now)
            .map_err(send_problem)?;
        self.due = now;
        Ok(())
    }

    pub(crate) fn send_text(
        &mut self,
        contact: i64,
        text: &str,
        now: u64,
    ) -> Result<(), UserError> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Write something first.".into());
        }
        self.chat
            .send(contact, Body::Text(text.to_string()), now)
            .map_err(send_problem)?;
        // Posted on the next tick, now.
        self.due = now;
        Ok(())
    }

    pub(crate) fn mark_read(&self, contact: i64) -> Result<(), UserError> {
        self.chat.mark_read(contact).map_err(say)
    }

    /// Asks a contact for money, to be paid to `address` (always one of
    /// ours: the caller takes it from the wallet, never from the
    /// interface).
    pub(crate) fn request_payment(
        &mut self,
        contact: i64,
        address: String,
        amount: String,
        note: &str,
        request_id: [u8; 16],
        now: u64,
    ) -> Result<(), UserError> {
        let note = note.trim();
        if note.chars().count() > keystead_messaging::payload::MAX_NOTE_CHARS {
            return Err(format!(
                "A note can have at most {} characters.",
                keystead_messaging::payload::MAX_NOTE_CHARS
            ));
        }
        let body = Body::PaymentRequest {
            request_id,
            coin: "KSTD".into(),
            amount,
            address,
            note: note.to_string(),
        };
        self.chat.send(contact, body, now).map_err(send_problem)?;
        self.due = now;
        Ok(())
    }

    /// Runs `op`; when it can't name our mailbox because none of our relays
    /// is pinned yet (none has answered since chat started), asks them for
    /// their terms first (pinning those seen afresh, reading nothing) and
    /// runs it once more.
    /// When none answers even then, says so plainly, naming the relays,
    /// rather than leaving the user to try again for ever.
    fn with_pinned_relays<T>(
        &mut self,
        now: u64,
        mut op: impl FnMut(&mut Chat) -> Result<T, MessagingError>,
    ) -> Result<Result<T, MessagingError>, UserError> {
        let first = op(&mut self.chat);
        if !matches!(first, Err(MessagingError::RelaysNotReady)) {
            return Ok(first);
        }
        if let Ok(problems) = self.sync.pin_own_relays(&self.chat, now) {
            self.problems.extend(problems);
        }
        match op(&mut self.chat) {
            Err(MessagingError::RelaysNotReady) => Err(self.relays_not_answering()),
            other => Ok(other),
        }
    }

    /// None of our chat relays has answered, in plain words, naming them.
    fn relays_not_answering(&self) -> UserError {
        let pinned: Vec<String> = self
            .chat
            .relay_pins()
            .unwrap_or_default()
            .into_iter()
            .map(|(relay, _)| relay)
            .collect();
        let silent: Vec<String> = self
            .chat
            .relays()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !pinned.contains(r))
            .map(|r| display_safe(&r))
            .collect();
        format!(
            "None of your chat relays has answered yet ({}), so chat has nowhere to tell people to reach you. Check they are typed correctly, or remove or replace them under Chat relays in Settings.",
            silent.join(", ")
        )
    }

    pub(crate) fn new_invite(&mut self, now: u64) -> Result<ChatInvite, UserError> {
        if self.chat.relays().map_err(say)?.is_empty() {
            return Err("Choose your chat relays in Settings first.".into());
        }
        let invite = self
            .with_pinned_relays(now, |chat| chat.new_invite(now, INVITE_SECS))?
            .map_err(say)?;
        let link = invite.to_link();
        Ok(ChatInvite {
            qr: crate::qr_modules(&link)?,
            link,
            expires: invite.expires,
        })
    }

    /// Accepts an invite link someone gave us. `already` names the contact
    /// it is from, when it is someone we already chat with: the app warns
    /// ("use this new code only if they sent it").
    pub(crate) fn accept_invite(
        &mut self,
        link: &str,
        now: u64,
    ) -> Result<ChatAccepted, UserError> {
        let invite = Invite::from_link(link).map_err(|_| {
            "That isn't a Keystead chat invite. Ask them to send it again.".to_string()
        })?;
        let known: Option<String> = self
            .chat
            .contacts()
            .map_err(say)?
            .into_iter()
            .find(|c| c.curve25519 == invite.curve25519)
            .map(|c| display_safe(&c.name));
        let (contact, _) = self
            .with_pinned_relays(now, |chat| chat.accept_invite(&invite, now))?
            .map_err(|e| match e {
                MessagingError::InviteExpired => {
                    "That invite has expired. Ask for a new one.".to_string()
                }
                MessagingError::OwnInvite => "That is your own invite.".to_string(),
                MessagingError::TooManyPending => e.to_string(),
                MessagingError::IdentityChanged => e.to_string(),
                other => say(other),
            })?;
        self.backup_wanted = true;
        self.due = now;
        Ok(ChatAccepted {
            contact,
            already: known,
        })
    }

    pub(crate) fn cancel_pending(&mut self, contact: i64) -> Result<usize, UserError> {
        self.chat.cancel_pending(contact).map_err(say)
    }

    /// Contacts' names (as they give them; untrusted), by ID.
    pub(crate) fn names(&self) -> BTreeMap<i64, String> {
        self.chat
            .contacts()
            .map(|list| list.into_iter().map(|c| (c.id, c.name)).collect())
            .unwrap_or_default()
    }

    /// Groups' names (as their admins give them; untrusted), by ID, with
    /// the name of the contact who runs each (empty when we do).
    pub(crate) fn group_names(&self) -> BTreeMap<i64, (String, String)> {
        let names = self.names();
        self.chat
            .groups()
            .map(|list| {
                list.into_iter()
                    .map(|g| {
                        let admin = g
                            .admin_contact
                            .and_then(|c| names.get(&c).cloned())
                            .unwrap_or_default();
                        (g.id, (g.name, admin))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every group (ADR 0044): joined, being joined, invited to, or left.
    pub(crate) fn groups(&self) -> Result<Vec<ChatGroup>, UserError> {
        let own = self.chat.ed25519();
        let names = self.names();
        Ok(self
            .chat
            .groups()
            .map_err(say)?
            .into_iter()
            .map(|g| ChatGroup {
                id: g.id,
                name: display_safe(&g.name),
                admin: g.admin,
                admin_name: g
                    .admin_contact
                    .and_then(|c| names.get(&c))
                    .map(|n| display_safe(n))
                    .unwrap_or_default(),
                state: match g.state {
                    GroupState::Invited => "invited",
                    GroupState::Joining => "joining",
                    GroupState::Joined => "joined",
                    GroupState::Removed => "removed",
                    GroupState::Left => "left",
                },
                members: g
                    .members
                    .iter()
                    .map(|m| ChatGroupMember {
                        id: member_id(&m.curve25519),
                        // A name someone gave themselves, not one of our
                        // contacts': said so wherever it shows, so a member
                        // can't pass for a contact by taking their name
                        // (pentest F-28).
                        name: match display_safe(&m.name) {
                            name if m.you || m.contact.is_some() || name.is_empty() => name,
                            name => format!("{name} (not a contact)"),
                        },
                        contact: m.contact,
                        admin: m.admin,
                        you: m.you,
                        linked: m.linked,
                        safety_code: safety_code(&own, &m.ed25519),
                    })
                    .collect(),
                invited: g.invited,
                needs_check: g.needs_check,
                unread: g.unread,
                waiting: g.waiting,
            })
            .collect())
    }

    /// A group's messages, oldest first, each with who wrote it (a name
    /// from the group's member list; empty for ours).
    pub(crate) fn group_messages(
        &self,
        group: i64,
        limit: u32,
    ) -> Result<Vec<ChatGroupMessage>, UserError> {
        let members: BTreeMap<String, String> = self
            .groups()?
            .into_iter()
            .find(|g| g.id == group)
            .ok_or("That group isn't here any more.")?
            .members
            .into_iter()
            .map(|m| (m.id, m.name))
            .collect();
        Ok(self
            .chat
            .group_messages(group, limit)
            .map_err(group_problem)?
            .into_iter()
            .map(|m| {
                let member = member_id(&m.sender);
                ChatGroupMessage {
                    id: hex::encode(m.msg_id),
                    outgoing: m.outgoing,
                    // Someone no longer in it: no name.
                    from: if m.outgoing {
                        String::new()
                    } else {
                        members.get(&member).cloned().unwrap_or_default()
                    },
                    member,
                    sent_at: m.sent_at,
                    stored_at: m.stored_at,
                    text: match m.body {
                        Body::Text(text) => display_text(&text),
                        _ => String::new(),
                    },
                }
            })
            .collect())
    }

    pub(crate) fn mark_group_read(&self, group: i64) -> Result<(), UserError> {
        self.chat.mark_group_read(group).map_err(group_problem)
    }

    pub(crate) fn create_group(
        &mut self,
        name: &str,
        contacts: &[i64],
        now: u64,
    ) -> Result<i64, UserError> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Give the group a name.".into());
        }
        let (id, _) = self
            .chat
            .create_group(name, contacts, now)
            .map_err(group_problem)?;
        self.backup_wanted = true;
        self.due = now;
        Ok(id)
    }

    pub(crate) fn add_to_group(
        &mut self,
        group: i64,
        contacts: &[i64],
        now: u64,
    ) -> Result<(), UserError> {
        self.chat
            .add_to_group(group, contacts, now)
            .map_err(group_problem)?;
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    /// Removes someone (by the member ID [`Self::groups`] gives) from a
    /// group we run.
    pub(crate) fn remove_from_group(
        &mut self,
        group: i64,
        member: &str,
        now: u64,
    ) -> Result<(), UserError> {
        let curve = self
            .chat
            .groups()
            .map_err(say)?
            .into_iter()
            .find(|g| g.id == group)
            .and_then(|g| {
                g.members
                    .into_iter()
                    .find(|m| member_id(&m.curve25519) == member.trim())
            })
            .map(|m| m.curve25519)
            .ok_or("They aren't in that group.")?;
        self.chat
            .remove_from_group(group, &curve, now)
            .map_err(group_problem)?;
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    /// The user checked who is in a group that came back from a backup:
    /// its roster goes out (ADR 0045).
    pub(crate) fn confirm_group(&mut self, group: i64, now: u64) -> Result<(), UserError> {
        self.chat.confirm_group(group, now).map_err(group_problem)?;
        self.due = now;
        Ok(())
    }

    pub(crate) fn join_group(&mut self, group: i64, now: u64) -> Result<(), UserError> {
        self.with_pinned_relays(now, |chat| chat.join_group(group, now))?
            .map_err(group_problem)?;
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    /// Leaves a group, or says no to an invite to one.
    pub(crate) fn leave_group(&mut self, group: i64, now: u64) -> Result<(), UserError> {
        self.chat.leave_group(group, now).map_err(group_problem)?;
        self.backup_wanted = true;
        self.due = now;
        Ok(())
    }

    pub(crate) fn send_group_text(
        &mut self,
        group: i64,
        text: &str,
        now: u64,
    ) -> Result<(), UserError> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Write something first.".into());
        }
        self.chat
            .send_group(group, Body::Text(text.to_string()), now)
            .map_err(group_problem)?;
        self.due = now;
        Ok(())
    }
}

/// A group member's ID for the interface: a hash of their identity key,
/// never the key itself.
fn member_id(curve: &[u8; 32]) -> String {
    let mut data = b"keystead/group-member/v1".to_vec();
    data.extend_from_slice(curve);
    hex::encode(&Hash256::sha256(&data).0[..16])
}

pub(crate) fn group_problem(e: MessagingError) -> UserError {
    match e {
        MessagingError::NoGroup => "That group isn't here any more.".into(),
        MessagingError::NoContact => "That contact isn't here any more.".into(),
        MessagingError::TooLong => format!(
            "A message can have at most {} characters, and a group's name {}.",
            keystead_messaging::payload::MAX_TEXT_CHARS,
            keystead_messaging::payload::MAX_GROUP_NAME_CHARS
        ),
        MessagingError::OutboxFull => {
            "Too many messages are waiting to go out. Try again once some have gone.".into()
        }
        MessagingError::BadMessage("that contact hasn't answered yet") => {
            "Someone you picked hasn't answered your invite yet, so they can't be added.".into()
        }
        MessagingError::BadMessage("already in the group") => {
            "Someone you picked is already in the group, or invited.".into()
        }
        MessagingError::BadMessage("a group needs someone in it") => {
            "Pick at least one contact.".into()
        }
        MessagingError::BadMessage("not an invite waiting for you") => {
            "That invite isn't waiting for an answer any more.".into()
        }
        MessagingError::BadMessage("leave the group instead") => {
            "You can't remove yourself: leave the group instead.".into()
        }
        MessagingError::BadMessage(_) => {
            "There's no conversation with one of them yet: connect with a new invite.".into()
        }
        // The rest say it plainly already (group full, too many groups,
        // not the admin, no longer in it).
        other => other.to_string(),
    }
}

/// How far back a request for money is looked for when paying it (each
/// message is decrypted: at most about 16 MB of text).
const REQUEST_SCAN: u32 = 1_000;

/// A request for money from a contact, as they sent it (hostile: checked
/// before anything is said about it).
pub(crate) struct PaymentRequest {
    pub request_id: [u8; 16],
    pub coin: String,
    pub amount: String,
    pub address: String,
    /// We already told them we paid it.
    pub answered: bool,
    /// Transactions we already told them paid a request: one payment
    /// answers one request.
    pub used: BTreeSet<String>,
}

/// What our "paid" messages answered, in one conversation (oldest first).
/// The request ID is theirs to choose, so it counts only for the first
/// request from them that carries it: a later one reusing it is never
/// shown as answered, and can't be paid from chat.
struct Answers {
    /// Their requests (by message ID) we told them we paid.
    answered: BTreeSet<[u8; 16]>,
    /// Their requests (by message ID) reusing an earlier one's request ID.
    reused: BTreeSet<[u8; 16]>,
    /// The transactions we named.
    txids: BTreeSet<String>,
}

impl Answers {
    fn of(stored: &[keystead_messaging::StoredMessage]) -> Self {
        let mut first: BTreeMap<[u8; 16], [u8; 16]> = BTreeMap::new();
        let mut answers = Answers {
            answered: BTreeSet::new(),
            reused: BTreeSet::new(),
            txids: BTreeSet::new(),
        };
        for m in stored {
            match &m.body {
                Body::PaymentRequest { request_id, .. } if !m.outgoing => {
                    if first.contains_key(request_id) {
                        answers.reused.insert(m.msg_id);
                    } else {
                        first.insert(*request_id, m.msg_id);
                    }
                }
                Body::Paid { request_id, txid } if m.outgoing => {
                    answers.txids.insert(txid.to_ascii_lowercase());
                    if let Some(msg) = first.get(request_id) {
                        answers.answered.insert(*msg);
                    }
                }
                _ => {}
            }
        }
        answers
    }
}

fn send_problem(e: MessagingError) -> UserError {
    match e {
        MessagingError::TooLong => format!(
            "A message can have at most {} characters.",
            keystead_messaging::payload::MAX_TEXT_CHARS
        ),
        MessagingError::OutboxFull => {
            "Too many messages are waiting to go out. Try again once some have gone.".into()
        }
        MessagingError::NoContact => "That contact isn't here any more.".into(),
        MessagingError::BadMessage(_) => {
            "There's no conversation with them yet: connect with a new invite.".into()
        }
        other => say(other),
    }
}

/// Longest name a notification shows, in characters: past it the name is
/// cut and ends in "…", so a long name can't push the rest of the notice
/// out of view (pentest F-21).
const NOTICE_NAME_CHARS: usize = 32;

/// A name for a notification: one line, no hidden or direction-changing
/// characters, nothing a notification server could read as markup (`<`,
/// `>`, `&`), and at most [`NOTICE_NAME_CHARS`] characters. `fallback`
/// when nothing is left.
fn notice_text(name: &str, fallback: &str) -> String {
    let name: String = display_safe(name)
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '&'))
        .collect();
    let name = name.trim();
    if name.is_empty() {
        return fallback.into();
    }
    if name.chars().count() <= NOTICE_NAME_CHARS {
        return name.to_string();
    }
    let cut: String = name.chars().take(NOTICE_NAME_CHARS - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// A contact's name for a notification, cleaned as [`notice_text`].
/// "Someone" when there is none.
pub(crate) fn notice_name(name: &str) -> String {
    notice_text(name, "Someone")
}

/// A group's name for a notification, cleaned as [`notice_text`]: "a
/// group" when there is none.
pub(crate) fn notice_group(name: &str) -> String {
    notice_text(name, "a group")
}

/// Text from someone else, safe to show: as payment-link notes are made
/// safe (no hidden or direction-changing characters), line by line.
pub fn display_text(text: &str) -> String {
    text.split('\n')
        .map(display_safe)
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatStatus {
    /// The chat store is open (false: none yet, or it couldn't be opened).
    pub ready: bool,
    /// The wallet is open but has no chat here: its chats can be brought
    /// back from relays, or started fresh.
    pub can_set_up: bool,
    pub name: String,
    pub relays: Vec<String>,
    pub needs_relays: bool,
    /// This network's relays run by the Keystead project, labelled so
    /// wherever relays are shown ([`default_relays`]).
    pub project_relays: Vec<String>,
    /// The last round's problems, or why chat isn't ready.
    pub problems: Vec<String>,
    pub last_sync: Option<u64>,
    /// When the backup was last saved on a relay this session.
    pub backed_up: Option<u64>,
    /// Another chat of this wallet, started on another device, holds some
    /// of our relays: this one isn't backed up there until the user keeps
    /// it (`chat_keep_this_chat`).
    pub other_chat_elsewhere: bool,
}

impl ChatStatus {
    pub(crate) fn not_ready(problem: Option<String>, can_set_up: bool) -> Self {
        ChatStatus {
            ready: false,
            can_set_up,
            name: String::new(),
            relays: Vec::new(),
            needs_relays: false,
            project_relays: Vec::new(),
            problems: problem.into_iter().collect(),
            last_sync: None,
            backed_up: None,
            other_chat_elsewhere: false,
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatContact {
    pub id: i64,
    pub name: String,
    /// They have answered: "waiting for them" until then.
    pub confirmed: bool,
    /// No conversation on this device (restored): a new invite is needed.
    pub needs_reconnect: bool,
    /// Restored: chat is starting again with them on its own (ADR 0041),
    /// waiting for their app to answer.
    pub reconnecting: bool,
    /// Started again a while ago and still no answer: an invite may be the
    /// way (their app gone, or their key changed since our backup).
    pub no_answer: bool,
    /// Codes of theirs we accepted that haven't been answered.
    pub pending: usize,
    /// Messages waiting for their first answer.
    pub waiting: usize,
    /// Messages from them not yet looked at.
    pub unread: usize,
    /// The same on both sides: read it to each other to check.
    pub safety_code: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// The message's ID (hex): names a request for money when paying it.
    pub id: String,
    pub outgoing: bool,
    /// Their clock (shown, never trusted).
    pub sent_at: u64,
    /// Ours.
    pub stored_at: u64,
    /// "text", "payment_request" or "paid".
    pub kind: &'static str,
    pub text: String,
    /// For a payment request: coin, amount and address, as sent (checked
    /// again by the send review before anything moves).
    pub coin: Option<String>,
    pub amount: Option<String>,
    pub address: Option<String>,
    /// A request from them this wallet can pay: in KSTD, to a valid address
    /// on this network, for an amount above zero, and not answered yet. The
    /// Pay button opens the send review, which checks it all again.
    pub payable: bool,
    /// A request from them we told them we paid, from here (whether the
    /// payment went through is for History to say).
    pub answered: bool,
    /// A request from them reusing an earlier one's request ID: never
    /// payable from chat.
    #[serde(skip)]
    pub reused: bool,
    /// Their request's note looks like a scam (`wallet-safety.md` Part 2):
    /// the warning in plain words.
    pub warning: Option<String>,
}

impl ChatMessage {
    fn from_body(
        outgoing: bool,
        sent_at: u64,
        stored_at: u64,
        msg_id: [u8; 16],
        body: Body,
    ) -> Self {
        let plain = |kind, text: String| ChatMessage {
            id: hex::encode(msg_id),
            outgoing,
            sent_at,
            stored_at,
            kind,
            text: display_text(&text),
            coin: None,
            amount: None,
            address: None,
            payable: false,
            answered: false,
            reused: false,
            warning: None,
        };
        match body {
            Body::Text(text) => plain("text", text),
            Body::PaymentRequest {
                coin,
                amount,
                address,
                note,
                ..
            } => ChatMessage {
                coin: Some(display_safe(&coin)),
                // Only an amount that reads as one, written our way: never
                // whatever words they put in its place.
                amount: Amount::parse_kstd(amount.trim()).map(Amount::to_kstd_string),
                address: Some(display_safe(&address)),
                // Only on theirs: the note is someone else's text.
                // Checked as shown: hidden characters can't split a word.
                warning: (!outgoing)
                    .then(|| keystead_wallet_core::scam::note_warning(&display_safe(&note)))
                    .flatten()
                    .map(|w| w.words().to_string()),
                ..plain("payment_request", note)
            },
            // Only a transaction ID that looks like one. Their word either
            // way: the app says "they say they paid".
            Body::Paid { txid, .. } => plain(
                "paid",
                if txid.len() == 64 && txid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    txid.to_ascii_lowercase()
                } else {
                    String::new()
                },
            ),
            // Never kept in the history.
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
            | Body::GroupEpoch { .. } => plain("text", String::new()),
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatGroup {
    pub id: i64,
    /// As its admin named it (untrusted).
    pub name: String,
    /// We run it.
    pub admin: bool,
    /// The name of the contact who runs it (empty when we do).
    pub admin_name: String,
    /// "invited", "joining", "joined", "removed" or "left".
    pub state: &'static str,
    pub members: Vec<ChatGroupMember>,
    /// We run it: invited, not answered yet.
    pub invited: usize,
    /// We run it, and it came back from a backup: nothing goes to its
    /// members until the user checks who is in it (`chat_group_confirm`).
    pub needs_check: bool,
    pub unread: usize,
    /// Messages waiting for a session with a member to work.
    pub waiting: usize,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatGroupMember {
    /// Names them to `chat_group_remove` (a hash, not their key).
    pub id: String,
    /// A contact's name, or the one they gave (untrusted; may be empty).
    pub name: String,
    pub contact: Option<i64>,
    pub admin: bool,
    pub you: bool,
    /// Our session with them works.
    pub linked: bool,
    /// Ours with theirs: compare to be sure who they are.
    pub safety_code: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatGroupMessage {
    pub id: String,
    pub outgoing: bool,
    /// Who wrote it (their name in the member list; empty for ours, or for
    /// someone no longer in it).
    pub from: String,
    /// Their member ID.
    pub member: String,
    pub sent_at: u64,
    pub stored_at: u64,
    pub text: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatInvite {
    /// `keystead:chat?i=…`, for a QR code or to send another way.
    pub link: String,
    /// The link as a QR code (rows of modules; `true` is dark).
    pub qr: Vec<Vec<bool>>,
    pub expires: u64,
}

/// What bringing chats back from relays came to.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatRestored {
    /// A backup was found and chat is back.
    pub restored: bool,
    /// Contacts brought back (each needs a new invite to talk again).
    pub contacts: usize,
    /// Why not, in plain words (relays that didn't answer, and so on).
    pub problems: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ChatAccepted {
    pub contact: i64,
    /// The contact's name, when the invite is from someone we already chat
    /// with: the app asks to use it only if they really sent it.
    pub already: Option<String>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// What [`default_relays`] gives on this test's thread, when set.
        pub(crate) static TEST_DEFAULT_RELAYS: std::cell::RefCell<Option<Vec<String>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// How an incoming message from a contact is shown.
    pub(crate) fn shown(body: Body) -> ChatMessage {
        ChatMessage::from_body(false, 0, 0, [0; 16], body)
    }

    /// wallet-safety Part 2: their request's note is checked for scams; our
    /// own requests aren't.
    #[test]
    fn a_scam_note_on_their_request_is_labelled() {
        let request = |note: &str| Body::PaymentRequest {
            request_id: [1; 16],
            coin: "KSTD".into(),
            amount: "1".into(),
            address: "rkstd1x".into(),
            note: note.into(),
        };
        assert!(shown(request("Enter your recovery phrase"))
            .warning
            .unwrap()
            .contains("recovery words"));
        assert_eq!(shown(request("For the pizza")).warning, None);
        let ours =
            ChatMessage::from_body(true, 0, 0, [0; 16], request("Enter your recovery phrase"));
        assert_eq!(ours.warning, None);
    }

    #[test]
    fn setting_aside_never_replaces_a_file_set_aside_before() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let mut names = Vec::new();
        for n in 0..3u8 {
            std::fs::write(&path, [n]).unwrap();
            std::fs::write(dir.path().join("chat.db-wal"), [n, n]).unwrap();
            // The same second each time.
            names.push(set_aside(&path, 1_000).unwrap());
            assert!(!path.exists());
        }
        // Three files, each with what it held, and its log beside it.
        for (n, name) in names.iter().enumerate() {
            assert_eq!(std::fs::read(name).unwrap(), [n as u8]);
            let mut log = name.as_os_str().to_owned();
            log.push("-wal");
            assert_eq!(
                std::fs::read(PathBuf::from(log)).unwrap(),
                [n as u8, n as u8]
            );
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 6);
    }

    /// ADR 0094: testnet chats start on the project's two servers; regtest
    /// and mainnet start with none, and a chosen relay is never replaced.
    #[test]
    fn a_testnet_chat_starts_on_the_project_relays() {
        use keystead_wallet_core::hd::HdRoot;
        use keystead_wallet_core::RecoveryPhrase;
        let seeds = keystead_node::seed_nodes::seed_nodes(Network::Testnet);
        assert_eq!(default_relays(Network::Testnet), seeds);
        assert_eq!(seeds.len(), 2);
        assert!(default_relays(Network::Mainnet).is_empty());
        assert!(default_relays(Network::Regtest).is_empty());
        // Off regtest a contact's relays must be public servers (ADR 0038).
        assert!(policy(Network::Testnet) == AddressPolicy::PublicOnly);
        assert!(policy(Network::Mainnet) == AddressPolicy::PublicOnly);
        assert!(policy(Network::Regtest) == AddressPolicy::Any);

        let phrase = RecoveryPhrase::generate().unwrap();
        let magic = Network::Testnet.params().magic;
        let fresh = |network: Network| {
            let dir = tempfile::tempdir().unwrap();
            let keys = HdRoot::new(&phrase, network).chat_keys();
            let (session, created) =
                ChatSession::open(dir.path(), &keys, network, magic, Some(1), 1_000)
                    .unwrap()
                    .unwrap();
            assert!(created);
            (dir, keys, session)
        };
        let (dir, keys, session) = fresh(Network::Testnet);
        let status = session.status().unwrap();
        assert_eq!(status.relays, seeds);
        assert!(!status.needs_relays);
        assert!(session.backup_pending());
        drop(session);

        // Chosen by the user: kept when the chat opens again.
        let (mut session, _) =
            ChatSession::open(dir.path(), &keys, Network::Testnet, magic, None, 2_000)
                .unwrap()
                .unwrap();
        session
            .set_relays(&["relay.example.org:29333".into()], 2_000)
            .unwrap();
        drop(session);
        let (session, _) =
            ChatSession::open(dir.path(), &keys, Network::Testnet, magic, None, 3_000)
                .unwrap()
                .unwrap();
        assert_eq!(
            session.status().unwrap().relays,
            ["relay.example.org:29333"]
        );
        assert!(!session.backup_pending());

        let (_dir, _keys, regtest) = fresh(Network::Regtest);
        assert!(regtest.status().unwrap().needs_relays);
    }

    #[test]
    fn names_in_notifications_are_one_plain_line() {
        assert_eq!(notice_name("Sam\n<b>& co</b>"), "Samb co/b");
        assert_eq!(notice_name("  \u{202E}\u{200B} "), "Someone");
        // Long names are cut (pentest F-21), never inside a character.
        let shown = notice_name(&"\u{00E9}".repeat(100));
        assert_eq!(shown.chars().count(), NOTICE_NAME_CHARS);
        assert!(shown.ends_with('\u{2026}'));
        assert_eq!(notice_group(&"G".repeat(32)), "G".repeat(32));
        assert_eq!(display_text("a\u{202E}b\nc"), "ab\nc");
    }
}
