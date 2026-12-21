//! The chat sync engine (ADR 0038, M2c) against a relay whose every answer
//! comes from the fuzzer: terms (any salt, any stamp), pages of items
//! (under our real relay IDs or made up, any envelope, any "more"), post
//! results, and failures. Hostile.
//!
//! Property: a round never panics and always ends; an outbox entry leaves
//! only when a relay said it holds that very envelope; and the real
//! conversation still works afterwards.
#![no_main]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use keystead_chat_sync::{ChatSync, Connector, Named, RelayLink, SyncError};
use keystead_messaging::{Body, Chat, Received};
use keystead_wire::relay::{
    envelope_hash, relay_id, MailboxProof, PostResult, RelayItem, RelayTerms,
};
use libfuzzer_sys::fuzz_target;

const NOW: u64 = 1_800_000_000;

/// The fuzzer's bytes, read as answers.
struct Script {
    data: Vec<u8>,
    at: usize,
    /// Our mailboxes' addresses, so items can name real ones.
    mailboxes: Vec<[u8; 32]>,
    /// Envelopes a relay said it holds.
    delivered: BTreeSet<[u8; 32]>,
}

impl Script {
    fn byte(&mut self) -> Option<u8> {
        let b = self.data.get(self.at).copied();
        self.at += 1;
        b
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).filter_map(|_| self.byte()).collect()
    }
}

#[derive(Clone)]
struct Fuzzed(Arc<Mutex<Script>>);

/// One connection; its relay's salt is its own (from its name) unless the
/// fuzzer has it show another's.
struct FuzzedLink {
    script: Arc<Mutex<Script>>,
    salt: [u8; 32],
}

impl RelayLink for FuzzedLink {
    fn terms(&mut self) -> Result<Option<RelayTerms>, SyncError> {
        let mut s = self.script.lock().unwrap();
        match s.byte() {
            None | Some(0) => Err(SyncError::Network("gone".into())),
            Some(1) => Ok(None),
            Some(b) => Ok(Some(RelayTerms {
                // Mostly its own salt; sometimes another relay's.
                salt: if b & 6 == 6 { [b; 32] } else { self.salt },
                challenge: [b; 32],
                stamp_bits: b % 8,
                max_envelope: 21 * 1024,
                retention_secs: 3_600,
            })),
        }
    }

    fn post(&mut self, _id: [u8; 32], envelope: &[u8], _nonce: u64) -> Result<PostResult, SyncError> {
        let mut s = self.script.lock().unwrap();
        match s.byte() {
            None => Err(SyncError::Network("gone".into())),
            Some(b) => {
                let result = match b % 5 {
                    0 => PostResult::Stored,
                    1 => PostResult::AlreadyHeld,
                    2 => PostResult::BadStamp,
                    3 => PostResult::MailboxFull,
                    _ => PostResult::RateLimited,
                };
                if result.delivered() {
                    s.delivered.insert(envelope_hash(envelope));
                }
                Ok(result)
            }
        }
    }

    fn fetch(
        &mut self,
        _proofs: Vec<MailboxProof>,
        _after: u64,
    ) -> Result<(Vec<RelayItem>, bool), SyncError> {
        let mut s = self.script.lock().unwrap();
        let Some(count) = s.byte() else {
            return Err(SyncError::Network("gone".into()));
        };
        let mut items = Vec::new();
        for _ in 0..count % 4 {
            let pick = s.byte().unwrap_or(0);
            let relay_id = if !s.mailboxes.is_empty() && pick & 1 == 0 {
                relay_id(&self.salt, &s.mailboxes[usize::from(pick) % s.mailboxes.len()])
            } else {
                [pick; 32]
            };
            let len = usize::from(s.byte().unwrap_or(0));
            let envelope = s.bytes(len);
            items.push(RelayItem {
                relay_id,
                seq: u64::from(pick),
                received_at: 0,
                envelope,
            });
        }
        let more = s.byte().is_some_and(|b| b & 1 == 1);
        Ok((items, more))
    }

    fn ack(&mut self, _proof: MailboxProof, _hashes: Vec<[u8; 32]>) -> Result<(), SyncError> {
        let mut s = self.script.lock().unwrap();
        match s.byte() {
            Some(0) => Err(SyncError::Network("gone".into())),
            _ => Ok(()),
        }
    }
}

impl Connector for Fuzzed {
    fn connect(&mut self, endpoint: &str, _named: Named) -> Result<Box<dyn RelayLink>, SyncError> {
        let mut s = self.0.lock().unwrap();
        match s.byte() {
            None | Some(0) => Err(SyncError::Network("refused".into())),
            Some(_) => {
                let mut salt = [0u8; 32];
                salt[..endpoint.len().min(32)]
                    .copy_from_slice(&endpoint.as_bytes()[..endpoint.len().min(32)]);
                Ok(Box::new(FuzzedLink {
                    script: Arc::clone(&self.0),
                    salt,
                }))
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let dir = tempfile::tempdir().unwrap();
    let mut me = Chat::create(&dir.path().join("me.db"), &[1; 32]).unwrap();
    let mut them = Chat::create(&dir.path().join("them.db"), &[2; 32]).unwrap();
    me.set_relays(&["r1:1".into(), "r2:2".into()], NOW).unwrap();
    them.set_relays(&["t1:1".into()], NOW).unwrap();
    // Pinned as the fuzzed relays show themselves (their salt is their
    // name): mailboxes are named on pinned relays only (ADR 0086 item 12).
    for (chat, relay) in [(&me, "r1:1"), (&me, "r2:2"), (&them, "t1:1")] {
        let mut salt = [0u8; 32];
        salt[..relay.len()].copy_from_slice(relay.as_bytes());
        chat.pin_relay(relay, salt).unwrap();
    }
    // A real contact, connected by hand, and an open invite.
    let invite = me.new_invite(NOW, 3_600).unwrap();
    let (me_at_them, hello) = them.accept_invite(&invite, NOW).unwrap();
    let Received::Contact { id: them_at_me, welcome, .. } =
        me.receive(&hello.mailbox, &hello.envelope, NOW).unwrap()
    else {
        panic!("no contact")
    };
    them.receive(&welcome.mailbox, &welcome.envelope, NOW).unwrap();
    me.new_invite(NOW, 3_600).unwrap();
    me.send(them_at_me, Body::Text("queued".into()), NOW).unwrap();
    let before = me.outbox().unwrap();

    let script = Arc::new(Mutex::new(Script {
        data: data.to_vec(),
        at: 0,
        mailboxes: me.inboxes(NOW).unwrap(),
        delivered: BTreeSet::new(),
    }));
    let mut sync = ChatSync::new(Fuzzed(Arc::clone(&script)));
    let _ = sync.sync(&mut me, NOW);
    let _ = sync.sync(&mut me, NOW + 60);

    // Each entry that left the outbox was held by a relay.
    let delivered = script.lock().unwrap().delivered.clone();
    let after: BTreeSet<i64> = me.outbox().unwrap().iter().map(|o| o.id).collect();
    for entry in before.iter().filter(|o| !after.contains(&o.id)) {
        assert!(
            delivered.contains(&envelope_hash(&entry.envelope)),
            "an entry left the outbox though no relay held it"
        );
    }

    // The real conversation still works.
    let out = them
        .send(me_at_them, Body::Text("still here".into()), NOW + 100)
        .unwrap()
        .remove(0);
    match me.receive(&out.mailbox, &out.envelope, NOW + 101) {
        Ok(Received::Message { .. }) => {}
        other => panic!("the real message no longer reads: {other:?}"),
    }
});
