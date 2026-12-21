//! The anti-spam stamp on each envelope posted to a chat relay (ADR 0038):
//! a small proof of work over the relay ID it is filed under and the
//! envelope, so flooding a mailbox costs CPU. Relays choose how many bits
//! they ask for; senders find a nonce once per envelope and relay.
//!
//! The stamp covers the relay ID, not the mailbox: the relay never learns a
//! mailbox from a post, so the ID is all it can check against.

use keystead_common::Hash256;

/// Leading zero bits of `SHA256("KSTD/chat-stamp/v1" ‖ relay_id ‖
/// SHA256(envelope) ‖ nonce)`.
fn work(relay_id: &[u8; 32], envelope_hash: &[u8; 32], nonce: u64) -> u32 {
    let mut data = Vec::with_capacity(18 + 32 + 32 + 8);
    data.extend_from_slice(b"KSTD/chat-stamp/v1");
    data.extend_from_slice(relay_id);
    data.extend_from_slice(envelope_hash);
    data.extend_from_slice(&nonce.to_le_bytes());
    let digest = Hash256::sha256(&data).0;
    let mut bits = 0;
    for byte in digest {
        if byte == 0 {
            bits += 8;
        } else {
            bits += byte.leading_zeros();
            break;
        }
    }
    bits
}

/// The most a relay may ask for: about 16 million hashes on average, a few
/// seconds on a slow laptop. Relays are untrusted; asking for more is
/// refused rather than run.
pub const MAX_BITS: u32 = 24;

/// Finds a nonce meeting `bits`. About `2^bits` hashes on average; relays
/// keep `bits` small (around 16–20) so a phone or laptop pays a fraction of
/// a second. `None` when `bits` is above [`MAX_BITS`].
pub fn make(relay_id: &[u8; 32], envelope: &[u8], bits: u32) -> Option<u64> {
    if bits > MAX_BITS {
        return None;
    }
    let hash = Hash256::sha256(envelope).0;
    // At 24 bits a nonce turns up within the first 2^40 or so tries with
    // overwhelming probability, far short of the u64 range.
    (0u64..).find(|nonce| work(relay_id, &hash, *nonce) >= bits)
}

/// The bits of work `nonce` shows for `envelope` under `relay_id`: what a
/// relay compares with the stamp it asks for.
pub fn bits(relay_id: &[u8; 32], envelope: &[u8], nonce: u64) -> u32 {
    work(relay_id, &Hash256::sha256(envelope).0, nonce)
}

pub fn check(relay_id: &[u8; 32], envelope: &[u8], nonce: u64, bits: u32) -> bool {
    self::bits(relay_id, envelope, nonce) >= bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_fits_its_relay_id_and_envelope_only() {
        let (id, envelope) = ([1u8; 32], b"sealed message".as_slice());
        let nonce = make(&id, envelope, 16).unwrap();
        assert!(check(&id, envelope, nonce, 16));
        // The same nonce for another ID (fixed inputs, so this is
        // deterministic; a chance pass would be one in 65,536).
        assert!(!check(&[2u8; 32], envelope, nonce, 16));
        // Another envelope needs its own work (at 12 bits, a reused nonce
        // passes by chance one time in 4,096).
        let other = make(&id, b"another", 12).unwrap();
        assert!(check(&id, b"another", other, 12));
        assert!(check(&id, envelope, 0, 0));
        // An untrusted relay asking for too much is refused, not obeyed.
        assert_eq!(make(&id, envelope, MAX_BITS + 1), None);
        assert_eq!(make(&id, envelope, 300), None);
    }
}
