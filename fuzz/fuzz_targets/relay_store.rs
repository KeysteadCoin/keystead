//! The chat relay's store (ADR 0038), driven by strangers: posts, fetches,
//! acknowledgements and time passing, in any order, from a few addresses,
//! to a few mailboxes. Hostile.
//!
//! Each input is a sequence of operations; the store (with small caps, so
//! they are reached) persists across inputs, so whole histories are
//! explored, and a crash may need the inputs before it to reproduce.
//!
//! Property: never panics; the counts in memory match the disk; the caps
//! hold; a fetch returns only envelopes held unread and unexpired for the
//! mailboxes asked for, after the cursor, in order and within the reply
//! cap; and paging to the end returns exactly those, each once.
#![no_main]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;

use ed25519_dalek::{Signer, SigningKey};
use keystead_relay::{Relay, RelayConfig};
use keystead_wire::relay::{
    envelope_hash, proof_message, MailboxProof, PostResult, MAX_ITEMS_BYTES,
};
use keystead_wire::stamp;
use libfuzzer_sys::fuzz_target;

const START: u64 = 1_800_000_000;
const CHALLENGE: [u8; 32] = [0xC4; 32];

struct State {
    _dir: tempfile::TempDir,
    relay: Relay,
    config: RelayConfig,
    now: u64,
    /// Unread envelopes held, by (mailbox, envelope), with when stored.
    live: BTreeMap<(u8, Vec<u8>), u64>,
    /// Each mailbox's owner's proof, and its public key.
    proofs: Vec<MailboxProof>,
    /// The highest arrival number a fetch returned.
    last_seq: u64,
}

fn setup() -> State {
    let dir = tempfile::tempdir().unwrap();
    let config = RelayConfig {
        // No work, so the fuzzer can post; the check still runs.
        stamp_bits: 0,
        retention_secs: 600,
        max_bytes: 64 * 1024,
        max_rows: 40,
        mailbox_items: 8,
        mailbox_bytes: 24 * 1024,
        posts_per_minute: 20,
        // Smaller than a mailbox's full quota, so both are reached.
        unfetched_mailbox_bytes: 12 * 1024,
        fetched_within_secs: 300,
        surge_floor: 50,
        // Mailboxes only here; rooms have their own target (room_message).
        rooms: None,
        room_items: 8,
        room_bytes: 24 * 1024,
        room_posts_per_minute: 6,
    };
    let relay = Relay::open(&dir.path().join("relay.db"), config.clone(), START).unwrap();
    let salt = relay.terms(CHALLENGE).salt;
    let proofs = (0..6u8)
        .map(|n| {
            let key = SigningKey::from_bytes(&[n + 1; 32]);
            let public = key.verifying_key().to_bytes();
            MailboxProof {
                public,
                signature: key
                    .sign(&proof_message(&salt, &CHALLENGE, &public))
                    .to_bytes(),
            }
        })
        .collect();
    State {
        proofs,
        _dir: dir,
        relay,
        config,
        now: START,
        live: BTreeMap::new(),
        last_seq: 0,
    }
}

fn mailbox(n: u8) -> u8 {
    n % 6
}

/// Which of `asked` the relay ID is.
fn owner(state: &State, id: [u8; 32], asked: &[u8]) -> Option<u8> {
    asked.iter().copied().find(|n| {
        state
            .relay
            .relay_id_for(&state.proofs[usize::from(*n)].public)
            == id
    })
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fuzz_target!(|data: &[u8]| {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(setup);
    let mut rest = data;
    while let Some((&op, tail)) = rest.split_first() {
        rest = tail;
        match op % 7 {
            // A post: address, mailbox, length, then that many bytes.
            0 | 1 => {
                let [from, to, len, ..] = *rest else { return };
                let len = usize::from(len) * 64;
                let body = rest.get(3..).unwrap_or_default();
                let envelope: Vec<u8> = body.iter().copied().cycle().take(len).collect();
                rest = body.get(len.min(body.len())..).unwrap_or_default();
                let mailbox = mailbox(to);
                let id = state
                    .relay
                    .relay_id_for(&state.proofs[usize::from(mailbox)].public);
                let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, from % 4));
                // Stamped as the relay asks now (0 bits while it is less
                // than half full, a few more after): cheap, and still checked.
                let bits = keystead_wire::relay::stamp_bits_for(
                    u32::from(state.relay.terms(CHALLENGE).stamp_bits),
                    &envelope,
                );
                let nonce = stamp::make(&id, &envelope, bits).unwrap_or(0);
                let result = state.relay.post(ip, &id, &envelope, nonce, state.now);
                if result == PostResult::Stored {
                    state.live.insert((mailbox, envelope), state.now);
                }
            }
            // A fetch: a count, that many mailboxes, a cursor.
            2 => {
                let [count, ref tail @ ..] = *rest else {
                    return;
                };
                let count = usize::from(count % 8);
                let Some(names) = tail.get(..count) else {
                    return;
                };
                let Some(&back) = tail.get(count) else { return };
                rest = &tail[count + 1..];
                let asked: Vec<u8> = names.iter().map(|n| mailbox(*n)).collect();
                let proofs: Vec<MailboxProof> = asked
                    .iter()
                    .map(|n| state.proofs[usize::from(*n)])
                    .collect();
                // A cursor near the latest number, so it sometimes splits
                // what is held.
                let after = state.last_seq.saturating_sub(u64::from(back));
                let (items, _) = state
                    .relay
                    .fetch(&proofs, &CHALLENGE, after, state.now)
                    .unwrap();
                let bytes: usize = items.iter().map(|i| i.envelope.len()).sum();
                assert!(items.len() <= 1 || bytes <= MAX_ITEMS_BYTES);
                assert!(items.windows(2).all(|w| w[0].seq < w[1].seq));
                for item in items {
                    assert!(item.seq > after);
                    state.last_seq = state.last_seq.max(item.seq);
                    let mailbox = owner(state, item.relay_id, &asked)
                        .expect("an envelope for a mailbox not asked for");
                    let at = *state
                        .live
                        .get(&(mailbox, item.envelope))
                        .expect("an envelope not held unread");
                    assert!(at + state.config.retention_secs > state.now, "expired");
                }
            }
            // Every mailbox paged to the end: exactly what is held.
            3 => {
                let asked: Vec<u8> = (0..6).collect();
                let proofs = state.proofs.clone();
                let mut got = BTreeSet::new();
                let mut after = 0;
                loop {
                    let (items, more) = state
                        .relay
                        .fetch(&proofs, &CHALLENGE, after, state.now)
                        .unwrap();
                    for item in items {
                        after = item.seq;
                        state.last_seq = state.last_seq.max(item.seq);
                        let mailbox = owner(state, item.relay_id, &asked)
                            .expect("an envelope for a mailbox not asked for");
                        assert!(got.insert((mailbox, item.envelope)), "served twice");
                    }
                    if !more {
                        break;
                    }
                }
                let expected: BTreeSet<(u8, Vec<u8>)> = state
                    .live
                    .iter()
                    .filter(|(_, at)| **at + state.config.retention_secs > state.now)
                    .map(|(k, _)| k.clone())
                    .collect();
                assert_eq!(got, expected, "paging missed or invented envelopes");
            }
            // An acknowledgement of everything a mailbox holds, plus a hash
            // that names nothing; sometimes with a proof that doesn't hold
            // (another connection's, or a damaged signature).
            4 => {
                let [to, junk, ..] = *rest else { return };
                rest = &rest[2..];
                let mailbox = mailbox(to);
                let mut hashes: Vec<[u8; 32]> = state
                    .live
                    .keys()
                    .filter(|(m, _)| *m == mailbox)
                    .map(|(_, e)| envelope_hash(e))
                    .collect();
                hashes.push([junk; 32]);
                let mut proof = state.proofs[usize::from(mailbox)];
                match junk % 3 {
                    0 => {
                        state.relay.ack(&proof, &CHALLENGE, &hashes).unwrap();
                        state.live.retain(|(m, _), _| *m != mailbox);
                    }
                    1 => {
                        // Never the real challenge: junk 0xC4 would make it so.
                        let mut other = [junk; 32];
                        other[0] ^= u8::from(other == CHALLENGE);
                        let deleted = state.relay.ack(&proof, &other, &hashes).unwrap();
                        assert_eq!(deleted, 0, "a proof for another connection deleted");
                    }
                    _ => {
                        proof.signature[usize::from(junk) % 64] ^= 1 << (junk % 8);
                        let deleted = state.relay.ack(&proof, &CHALLENGE, &hashes).unwrap();
                        assert_eq!(deleted, 0, "a damaged proof deleted");
                    }
                }
            }
            // The node's timer clears what expired.
            5 => {
                state.relay.maintain(state.now).unwrap();
            }
            // Time passes: up to about 17 minutes.
            _ => {
                let [secs, ..] = *rest else { return };
                rest = &rest[1..];
                state.now += u64::from(secs) * 4;
            }
        }
        let usage = state.relay.usage();
        assert_eq!(usage, state.relay.usage_from_disk().unwrap());
        assert!(usage.rows <= state.config.max_rows);
        assert!(usage.bytes <= state.config.max_bytes);
    }
});
