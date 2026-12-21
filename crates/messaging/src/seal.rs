//! Encryption at rest, and the keys derived for chat.
//!
//! Every secret the chat store keeps (the identity, sessions, contacts' keys
//! and mailboxes, names, message text) is sealed with ChaCha20-Poly1305 under
//! a key derived from the store key, with a fresh random nonce each time and
//! the record's identity as associated data, so a sealed value cannot be
//! moved to another record. Records are found by a blind index (a keyed hash
//! of the key or mailbox), so the file shows no public key or mailbox
//! either. vodozemac's own pickle encryption derives its IV from the key, so
//! it is not used.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use keystead_wire::relay::{proof_message, MailboxProof};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::MessagingError;

/// A 32-byte secret key, wiped when dropped.
pub type SecretKey = Zeroizing<[u8; 32]>;

const NONCE_LEN: usize = 12;

/// Seals `plaintext` for the record named by `aad`: `nonce ‖ ciphertext`.
pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, MessagingError> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|_| MessagingError::Randomness)?;
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| MessagingError::Crypto)?;
    let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Opens what [`seal`] made for the same record. A wrong key, a tampered
/// value or a value moved from another record all fail the same way.
pub fn open(
    key: &[u8; 32],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, MessagingError> {
    if sealed.len() < NONCE_LEN {
        return Err(MessagingError::Crypto);
    }
    let (nonce, body) = sealed.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: body, aad })
        .map(Zeroizing::new)
        .map_err(|_| MessagingError::Crypto)
}

/// HKDF-SHA256 with a domain tag, for every key chat derives.
pub fn derive(ikm: &[u8], info: &str) -> SecretKey {
    let hk = Hkdf::<Sha256>::new(Some(b"KSTD/chat"), ikm);
    let mut out = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA256's limit (255 × 32), so this cannot
    // fail.
    hk.expand(info.as_bytes(), out.as_mut())
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

/// The two keys a chat store uses, both from the wallet's store key: one
/// seals values, the other makes the blind index records are found by.
pub struct StoreKeys {
    pub seal: SecretKey,
    pub index: SecretKey,
}

impl StoreKeys {
    pub fn new(store_key: &[u8; 32]) -> Self {
        StoreKeys {
            seal: derive(store_key, "KSTD/chat-store/v1/seal"),
            index: derive(store_key, "KSTD/chat-store/v1/index"),
        }
    }

    /// The blind index of `data` (a public key, a mailbox, a message ID):
    /// HMAC-SHA256 under the index key, separated by `kind`. Equal inputs
    /// find the same record; without the key it says nothing about them.
    pub fn tag(&self, kind: &str, data: &[u8]) -> [u8; 32] {
        // HMAC takes a key of any length, so this cannot fail.
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.index.as_slice())
            .expect("HMAC accepts any key length");
        mac.update(b"KSTD/chat-index/v1/");
        mac.update(kind.as_bytes());
        mac.update(b"/");
        mac.update(data);
        mac.finalize().into_bytes().into()
    }
}

/// The keys that protect the chat backup, from 64 secret bytes the wallet
/// derives from its BIP39 seed (never from a password: HKDF is not a
/// password hash), so restoring the wallet's words restores them. One seals the backup; one is what
/// vodozemac encrypts the identity with inside it; one authenticates each
/// chunk of the backup kept on relays; and one is where the keys of the
/// mailboxes that backup is kept in come from, one per relay (ADR 0038,
/// M2d), so the recovery words alone find it again.
pub struct BackupKeys {
    pub container: SecretKey,
    pub identity: SecretKey,
    pub chunk: SecretKey,
    slot: SecretKey,
}

impl BackupKeys {
    pub fn from_seed(seed: &[u8; 64]) -> Self {
        BackupKeys {
            container: derive(seed, "KSTD/chat-backup/v1/container"),
            identity: derive(seed, "KSTD/chat-backup/v1/identity"),
            chunk: derive(seed, "KSTD/chat-backup/v1/chunk"),
            slot: derive(seed, "KSTD/chat-backup/v1/slot"),
        }
    }

    /// The key of the backup's mailbox on the relay whose salt is `salt`:
    /// each relay's is different, so a relay (or someone watching one) can't
    /// find the backup's mailbox on another, nor link the two.
    fn slot_key(&self, salt: &[u8; 32]) -> SecretKey {
        key_on_relay(&self.slot, salt, "KSTD/chat-backup/v1/slot-on-relay")
    }

    /// The address of the backup's mailbox on the relay whose salt is `salt`.
    pub fn slot_address(&self, salt: &[u8; 32]) -> [u8; 32] {
        mailbox_address(&self.slot_key(salt))
    }

    /// Our proof for the backup's mailbox on one relay connection.
    pub fn slot_proof(&self, salt: &[u8; 32], challenge: &[u8; 32]) -> MailboxProof {
        mailbox_proof(&self.slot_key(salt), salt, challenge)
    }
}

/// A key derived from `base` for the relay whose salt is `salt` (HKDF over
/// `base ‖ salt`, under `info`): the backup's mailbox derivation (ADR 0038,
/// M2d), shared by every mailbox key that differs from relay to relay (ADR
/// 0086 item 12), each kind under its own `info`. A relay that sees the
/// derived key's public half learns nothing of `base` or of the key on
/// another relay.
fn key_on_relay(base: &[u8; 32], salt: &[u8; 32], info: &str) -> SecretKey {
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(base);
    ikm[32..].copy_from_slice(salt);
    derive(ikm.as_slice(), info)
}

/// The key of mailbox `key` on the relay whose salt is `salt` (ADR 0086
/// item 12): what the owner proves there, and whose address senders post
/// to there. `key` itself (whose address is the mailbox's handle) is shown
/// to relays only for a mailbox an older wallet writes to.
pub fn mailbox_key_on_relay(key: &[u8; 32], salt: &[u8; 32]) -> SecretKey {
    key_on_relay(key, salt, "KSTD/chat-mailbox/v1/on-relay")
}

/// The key a group mailbox `key` moves to at roster `epoch` (ADR 0086 item
/// 13: someone left the group), from which its key on each relay comes as
/// for any mailbox. The same derivation, with the epoch in the salt's
/// place.
pub fn group_key_at(key: &[u8; 32], epoch: u64) -> SecretKey {
    let mut at = [0u8; 32];
    at[..8].copy_from_slice(&epoch.to_le_bytes());
    key_on_relay(key, &at, "KSTD/chat-group-mailbox/v1/epoch")
}

/// A new mailbox key: an Ed25519 signing key (as its 32-byte seed), held
/// only by the mailbox's owner (ADR 0038). Used for nothing else.
pub fn new_mailbox_key() -> Result<SecretKey, MessagingError> {
    Ok(Zeroizing::new(random32()?))
}

/// A mailbox key's public key: what relays check proofs against.
pub fn mailbox_public(key: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(key).verifying_key().to_bytes()
}

/// A mailbox key's address: what its owner gives to the people who write
/// to it. Knowing it lets anyone post, never read or delete.
pub fn mailbox_address(key: &[u8; 32]) -> [u8; 32] {
    keystead_wire::relay::mailbox_address(&mailbox_public(key))
}

/// The owner's proof for one connection to one relay: a signature over the
/// relay's salt and the connection's challenge. The key never leaves.
pub fn mailbox_proof(key: &[u8; 32], salt: &[u8; 32], challenge: &[u8; 32]) -> MailboxProof {
    let signing = SigningKey::from_bytes(key);
    let public = signing.verifying_key().to_bytes();
    MailboxProof {
        public,
        signature: signing
            .sign(&proof_message(salt, challenge, &public))
            .to_bytes(),
    }
}
/// 32 random bytes.
pub fn random32() -> Result<[u8; 32], MessagingError> {
    let mut out = [0u8; 32];
    getrandom::getrandom(&mut out).map_err(|_| MessagingError::Randomness)?;
    Ok(out)
}

/// 16 random bytes (message and request IDs).
pub fn random16() -> Result<[u8; 16], MessagingError> {
    let mut out = [0u8; 16];
    getrandom::getrandom(&mut out).map_err(|_| MessagingError::Randomness)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_values_open_only_for_their_key_and_record() {
        let key = [7u8; 32];
        let sealed = seal(&key, b"contact:1", b"hello").unwrap();
        assert_eq!(&*open(&key, b"contact:1", &sealed).unwrap(), b"hello");
        // Another record, another key, or a flipped bit: refused.
        assert!(open(&key, b"contact:2", &sealed).is_err());
        assert!(open(&[8u8; 32], b"contact:1", &sealed).is_err());
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(open(&key, b"contact:1", &tampered).is_err());
        assert!(open(&key, b"contact:1", &sealed[..5]).is_err());
        // A fresh nonce each time.
        assert_ne!(
            seal(&key, b"x", b"same").unwrap(),
            seal(&key, b"x", b"same").unwrap()
        );
    }

    #[test]
    fn derived_keys_are_separated_by_domain() {
        // Mailbox keys: the address is of the public key, and a proof
        // verifies for its relay and connection only.
        let key = [1u8; 32];
        assert_ne!(mailbox_address(&key), mailbox_public(&key));
        assert_ne!(mailbox_address(&key), mailbox_address(&[2u8; 32]));
        let proof = mailbox_proof(&key, &[3; 32], &[4; 32]);
        assert_eq!(proof.public, mailbox_public(&key));
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&proof.public).unwrap();
        let signature = ed25519_dalek::Signature::from_bytes(&proof.signature);
        assert!(verifying
            .verify_strict(
                &proof_message(&[3; 32], &[4; 32], &proof.public),
                &signature
            )
            .is_ok());
        assert!(verifying
            .verify_strict(
                &proof_message(&[3; 32], &[5; 32], &proof.public),
                &signature
            )
            .is_err());
        let backup = BackupKeys::from_seed(&[1u8; 64]);
        assert_ne!(*backup.container, *backup.identity);
        let keys = [
            &backup.container,
            &backup.identity,
            &backup.chunk,
            &backup.slot,
        ];
        for (i, a) in keys.iter().enumerate() {
            for b in &keys[i + 1..] {
                assert_ne!(***a, ***b);
            }
        }
        // The backup's mailbox differs from relay to relay.
        assert_ne!(backup.slot_address(&[1; 32]), backup.slot_address(&[2; 32]));
        assert_eq!(backup.slot_address(&[1; 32]), backup.slot_address(&[1; 32]));
        // A mailbox's key on each relay (ADR 0086 item 12): one per salt,
        // none the mailbox's own key, and apart from the backup's slots even
        // from the same inputs; a group mailbox's key per epoch likewise.
        let (a, b) = (
            mailbox_key_on_relay(&key, &[1; 32]),
            mailbox_key_on_relay(&key, &[2; 32]),
        );
        assert_ne!(*a, *b);
        assert_ne!(*a, key);
        assert_eq!(*a, *mailbox_key_on_relay(&key, &[1; 32]));
        assert_ne!(
            *mailbox_key_on_relay(&backup.slot, &[1; 32]),
            *backup.slot_key(&[1; 32])
        );
        assert_ne!(*group_key_at(&key, 5), *group_key_at(&key, 6));
        assert_ne!(*group_key_at(&key, 0), key);
        // The backup's slot key is derived as before the derivation was
        // shared (HKDF over slot ‖ salt).
        let mut ikm = [0u8; 64];
        ikm[..32].copy_from_slice(backup.slot.as_slice());
        ikm[32..].copy_from_slice(&[9; 32]);
        assert_eq!(
            *backup.slot_key(&[9; 32]),
            *derive(&ikm, "KSTD/chat-backup/v1/slot-on-relay")
        );
        let store = StoreKeys::new(&[1u8; 32]);
        assert_ne!(*store.seal, *store.index);
        assert_ne!(*store.seal, [1u8; 32]);
        // The index: stable, keyed, and separated by kind.
        assert_eq!(store.tag("curve", b"k"), store.tag("curve", b"k"));
        assert_ne!(store.tag("curve", b"k"), store.tag("mailbox", b"k"));
        assert_ne!(
            store.tag("curve", b"k"),
            StoreKeys::new(&[2u8; 32]).tag("curve", b"k")
        );
    }
}
