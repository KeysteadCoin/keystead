//! Chat data from relays and from invites people paste or scan: envelopes,
//! the payloads inside them (once decrypted), invite links, and backup
//! chunks from the backup's mailbox. Hostile.
//!
//! Property: never panics; whatever decodes re-encodes to the same bytes.
#![no_main]

use keystead_common::{Decode, Encode};
use keystead_messaging::{backup, BackupKeys, Chat, Envelope, Invite, Payload};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(envelope) = Envelope::from_bytes(data) {
        assert_eq!(envelope.to_bytes(), data);
    }
    if let Ok(payload) = Payload::from_bytes(data) {
        assert_eq!(payload.to_bytes(), data);
    }
    if let Ok(invite) = Invite::from_bytes(data) {
        assert_eq!(invite.to_bytes(), data);
        let _ = invite.verify(0);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Invite::from_link(text);
    }
    // As backup chunks: each a length byte (times 64) and that many bytes,
    // so any byte value can appear in an ID, index, count or data. With
    // the key they were made under unknown, nothing checks out; whatever
    // would come back together is within the caps and opens under no key.
    let keys = BackupKeys::from_seed(&[1; 64]);
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut rest = data;
    while let Some((&len, tail)) = rest.split_first() {
        let len = (usize::from(len) * 64).min(tail.len());
        chunks.push(tail[..len].to_vec());
        rest = &tail[len..];
    }
    let sets = backup::assemble(&chunks, &keys.chunk);
    assert!(sets.is_empty(), "a chunk checked out without the key");
    assert!(Chat::best_backup(&keys, &chunks).is_none());
});
