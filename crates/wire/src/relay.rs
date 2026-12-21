//! Chat relay messages (ADR 0038). A relay holds sealed chat envelopes it
//! cannot read until their recipient fetches them.
//!
//! A mailbox has a **key**, an Ed25519 signing key held only by its owner,
//! and an **address**, a hash of the public key, which the owner gives to
//! the people who write to it. On each relay, envelopes are filed under a
//! **relay ID**, a hash of the address and that relay's own random salt.
//! - Posting needs only the relay ID, so a sender (who knows the address)
//!   can post but can't read or delete.
//! - Fetching and deleting need a [`MailboxProof`]: the public key and a
//!   signature over this relay's salt and a challenge the relay made for
//!   this connection. The key itself never leaves the owner, and a proof
//!   seen on one relay or connection is of no use on another.
//! - The salt makes relay IDs differ between relays, so a relay can't use
//!   the IDs it sees posted to to flood the same mailbox on another. A
//!   relay the owner fetches from sees the public key in the proof, so the
//!   chat core gives each mailbox a key per relay, derived with that
//!   relay's salt, and names one address per home relay (ADR 0086 item 12,
//!   pentest 2026-10, F-23): a key seen on one relay says nothing about the
//!   mailbox on another.
//! - A chat envelope that starts an Olm session (a first message, the only
//!   kind a wallet may keep unread for later) needs
//!   [`FIRST_MESSAGE_EXTRA_BITS`] more stamp than the relay's terms ask
//!   ([`stamp_bits_for`]; ADR 0086 item 13), so junk from throwaway keys
//!   costs more. Relays can't tell a contact's first message from a
//!   stranger's, so every first message pays it.

use keystead_common::codec::{write_bytes, write_vec};
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};

/// Largest envelope a relay takes: a chat envelope's 20 KiB body plus its
/// framing, with room to spare.
pub const MAX_RELAY_ENVELOPE: usize = 21 * 1024;
/// Smallest envelope a relay takes: no real chat envelope is shorter (its
/// Olm message alone is longer), so anything less only costs a record.
pub const MIN_RELAY_ENVELOPE: usize = 32;
/// Mailboxes in one fetch.
pub const MAX_FETCH_MAILBOXES: usize = 64;
/// Items in one reply. The reply may hold fewer: it also stops at
/// [`MAX_ITEMS_BYTES`].
pub const MAX_ITEMS: usize = 500;
/// Envelope bytes a relay puts in one reply (at least one item).
pub const MAX_ITEMS_BYTES: usize = 512 * 1024;
/// Envelopes deleted by one acknowledgement.
pub const MAX_ACK: usize = 500;
/// Stamp bits a first message needs above the relay's terms (ADR 0086 item
/// 13).
pub const FIRST_MESSAGE_EXTRA_BITS: u32 = 2;

/// Whether `envelope` is a chat envelope that starts an Olm session: the
/// chat core's envelope version 1 (`keystead-messaging`'s `Envelope`) with
/// kind 0, an Olm pre-key message. An envelope claiming another kind to
/// pay less is read by the wallet as a normal message: it opens on no
/// session and is deleted at once, never kept for later.
pub fn is_first_message(envelope: &[u8]) -> bool {
    envelope.first() == Some(&1) && envelope.get(1) == Some(&0)
}

/// The stamp bits a post of `envelope` needs when the relay's terms ask
/// `terms_bits`: [`FIRST_MESSAGE_EXTRA_BITS`] more for a first message,
/// never above [`crate::stamp::MAX_BITS`]. The same rule on both sides, so
/// an honest sender pays exactly what the relay checks.
pub fn stamp_bits_for(terms_bits: u32, envelope: &[u8]) -> u32 {
    if is_first_message(envelope) {
        terms_bits
            .saturating_add(FIRST_MESSAGE_EXTRA_BITS)
            .min(crate::stamp::MAX_BITS)
    } else {
        terms_bits.min(crate::stamp::MAX_BITS)
    }
}

fn tagged(tag: &[u8], parts: &[&[u8; 32]]) -> [u8; 32] {
    let mut data = Vec::with_capacity(tag.len() + 32 * parts.len());
    data.extend_from_slice(tag);
    for part in parts {
        data.extend_from_slice(*part);
    }
    Hash256::sha256(&data).0
}

/// The address of the mailbox whose public key is `public`: what its owner
/// gives to the people who write to it.
pub fn mailbox_address(public: &[u8; 32]) -> [u8; 32] {
    tagged(b"KSTD/chat-mailbox-address/v1", &[public])
}

/// What a mailbox's owner signs to read or delete on one connection to one
/// relay.
pub fn proof_message(salt: &[u8; 32], challenge: &[u8; 32], public: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(23 + 96);
    out.extend_from_slice(b"KSTD/chat-relay-open/v1");
    out.extend_from_slice(salt);
    out.extend_from_slice(challenge);
    out.extend_from_slice(public);
    out
}

/// A mailbox owner's proof, for one connection to one relay: the mailbox's
/// Ed25519 public key and its signature over [`proof_message`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailboxProof {
    pub public: [u8; 32],
    pub signature: [u8; 64],
}

impl Encode for MailboxProof {
    fn encode(&self, out: &mut Vec<u8>) {
        self.public.encode(out);
        self.signature.encode(out);
    }
}

impl Decode for MailboxProof {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(MailboxProof {
            public: r.array()?,
            signature: r.array()?,
        })
    }
}

/// The ID envelopes for `address` are filed under on the relay whose salt
/// is `salt` (from its [`RelayTerms`]).
pub fn relay_id(salt: &[u8; 32], address: &[u8; 32]) -> [u8; 32] {
    tagged(b"KSTD/chat-relay/v1", &[salt, address])
}

/// What an envelope is known by on a relay: its SHA-256.
pub fn envelope_hash(envelope: &[u8]) -> [u8; 32] {
    Hash256::sha256(envelope).0
}

/// What a relay asks of the envelopes posted to it, how long it keeps them,
/// its salt, and the challenge proofs on this connection sign. Untrusted: a
/// client refuses a stamp above [`crate::stamp::MAX_BITS`]. The stamp may
/// rise as the relay fills; a post refused for its stamp asks again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayTerms {
    pub salt: [u8; 32],
    /// Fresh for each connection.
    pub challenge: [u8; 32],
    pub stamp_bits: u8,
    pub max_envelope: u32,
    pub retention_secs: u64,
}

impl Encode for RelayTerms {
    fn encode(&self, out: &mut Vec<u8>) {
        self.salt.encode(out);
        self.challenge.encode(out);
        out.push(self.stamp_bits);
        self.max_envelope.encode(out);
        self.retention_secs.encode(out);
    }
}

impl Decode for RelayTerms {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(RelayTerms {
            salt: r.array()?,
            challenge: r.array()?,
            stamp_bits: r.u8()?,
            max_envelope: r.u32()?,
            retention_secs: r.u64()?,
        })
    }
}

/// A relay's answer to a post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostResult {
    Stored,
    /// The relay already has (or had, and it was read) this envelope for
    /// this ID.
    AlreadyHeld,
    /// This mailbox holds as much as the relay allows.
    MailboxFull,
    /// The relay holds as much as it allows.
    RelayFull,
    /// The stamp does not meet the relay's terms.
    BadStamp,
    /// Shorter than [`MIN_RELAY_ENVELOPE`] or longer than
    /// [`MAX_RELAY_ENVELOPE`].
    BadSize,
    /// Too many posts from this address; try later.
    RateLimited,
    /// This node does not relay chat.
    NotRelay,
    /// The relay could not store it (its own error).
    Failed,
    /// A post to an official room that isn't a valid room message there
    /// (`room::check`): never stored. Only relays with rooms send it, and
    /// only to a room post, which only clients that know it make.
    Refused,
}

impl PostResult {
    const ALL: [PostResult; 10] = [
        PostResult::Stored,
        PostResult::AlreadyHeld,
        PostResult::MailboxFull,
        PostResult::RelayFull,
        PostResult::BadStamp,
        PostResult::BadSize,
        PostResult::RateLimited,
        PostResult::NotRelay,
        PostResult::Failed,
        PostResult::Refused,
    ];

    fn code(self) -> u8 {
        match self {
            PostResult::Stored => 0,
            PostResult::AlreadyHeld => 1,
            PostResult::MailboxFull => 2,
            PostResult::RelayFull => 3,
            PostResult::BadStamp => 4,
            PostResult::BadSize => 5,
            PostResult::RateLimited => 6,
            PostResult::NotRelay => 7,
            PostResult::Failed => 8,
            PostResult::Refused => 9,
        }
    }

    /// Whether the relay has the envelope now.
    pub fn delivered(self) -> bool {
        matches!(self, PostResult::Stored | PostResult::AlreadyHeld)
    }
}

impl Encode for PostResult {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.code());
    }
}

impl Decode for PostResult {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let code = r.u8()?;
        PostResult::ALL
            .into_iter()
            .find(|result| result.code() == code)
            .ok_or(DecodeError::Invalid("post result"))
    }
}

/// One envelope held for a mailbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayItem {
    /// The ID it was posted under (one of the fetched mailboxes').
    pub relay_id: [u8; 32],
    /// The relay's order of arrival, for the next fetch's cursor.
    pub seq: u64,
    /// When the relay took it, by its clock (untrusted).
    pub received_at: u64,
    pub envelope: Vec<u8>,
}

impl Encode for RelayItem {
    fn encode(&self, out: &mut Vec<u8>) {
        self.relay_id.encode(out);
        self.seq.encode(out);
        self.received_at.encode(out);
        write_bytes(out, &self.envelope);
    }
}

impl Decode for RelayItem {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(RelayItem {
            relay_id: r.array()?,
            seq: r.u64()?,
            received_at: r.u64()?,
            envelope: r.bytes(MAX_RELAY_ENVELOPE)?,
        })
    }
}

/// A one-byte flag with one encoding: anything but 0 or 1 is malformed.
pub(crate) fn read_flag(r: &mut Reader<'_>) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError::Invalid("flag")),
    }
}

pub(crate) fn write_items(out: &mut Vec<u8>, items: &[RelayItem]) {
    write_vec(out, items);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_addresses_and_relay_ids_are_all_apart() {
        let key = [3u8; 32];
        let address = mailbox_address(&key);
        assert_ne!(address, key);
        // A proof is for one relay and one connection.
        let message = proof_message(&[1; 32], &[2; 32], &key);
        assert_ne!(message, proof_message(&[2; 32], &[2; 32], &key));
        assert_ne!(message, proof_message(&[1; 32], &[3; 32], &key));
        assert_ne!(message, proof_message(&[2; 32], &[1; 32], &key));
        assert_ne!(mailbox_address(&[4u8; 32]), address);
        let (a, b) = ([1u8; 32], [2u8; 32]);
        // Each relay files the same mailbox under its own ID.
        assert_ne!(relay_id(&a, &address), relay_id(&b, &address));
        assert_eq!(relay_id(&a, &address), relay_id(&a, &address));
        // Salt and address can't be traded for each other.
        assert_ne!(relay_id(&a, &b), relay_id(&b, &a));
        // The address is not the relay ID of any salt that equals the key.
        assert_ne!(relay_id(&key, &key), address);
    }

    #[test]
    fn first_messages_pay_two_more_bits_and_never_above_the_cap() {
        let first = [1u8, 0, 7, 7];
        assert!(is_first_message(&first));
        assert_eq!(stamp_bits_for(18, &first), 20);
        assert_eq!(stamp_bits_for(23, &first), crate::stamp::MAX_BITS);
        // A normal message, another version, a backup chunk or a short one:
        // the terms as they are.
        for other in [&[1u8, 1, 0][..], &[2, 0, 0], b"KSTDBAK\x02", &[1]] {
            assert!(!is_first_message(other));
            assert_eq!(stamp_bits_for(18, other), 18);
        }
    }

    #[test]
    fn every_post_result_has_one_code() {
        for result in PostResult::ALL {
            assert_eq!(PostResult::from_bytes(&result.to_bytes()).unwrap(), result);
        }
        assert!(PostResult::from_bytes(&[10]).is_err());
        assert!(PostResult::Stored.delivered() && PostResult::AlreadyHeld.delivered());
        assert!(!PostResult::RateLimited.delivered());
    }
}
