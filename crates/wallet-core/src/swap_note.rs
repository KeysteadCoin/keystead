//! The encrypted swap recovery note (ADR 0090 #4).
//!
//! A swap's secret and this wallet's key come from the recovery phrase,
//! but each lock also commits to the other side's key and the agreed
//! timeouts, which no seed can rebuild. So every lock transaction carries
//! one data output holding this note, encrypted, and a wallet restored
//! from the phrase alone can find its swaps and finish them when the other
//! side's lock holds exactly the amount the note names, or refund them.
//!
//! **Layout** (80 bytes, before encryption; integers big-endian). 80 is
//! the most a KSTD data output or a standard Bitcoin `OP_RETURN` carries.
//!
//! | Field | Bytes |
//! |---|---|
//! | version (1, high nibble), the other side's coin (bits 1-2) and role (0 maker, 1 taker, bit 0) | 1 |
//! | the other side's swap key (compressed secp256k1) | 33 |
//! | the secret's hash | 32 |
//! | our lock's timeout (u32, big-endian) | 4 |
//! | their lock's timeout (u32, big-endian) | 4 |
//! | the other side's lock amount, in its chain's base units (u48) | 6 |
//!
//! The amount lets a wallet restored from the phrase check the other
//! side's lock exactly before claiming it (review M2): without it, a
//! restored maker would have to refund instead.
//!
//! **Byte 0** is `(version << 4) | (coin << 1) | role`. Bit 3 is reserved
//! and must be 0. `coin` (bits 1-2) is the chain of the *other* side's lock
//! in a note in a KSTD lock: 0 Bitcoin, 1 Litecoin; 2 and 3 are refused.
//! In a note in a Bitcoin or Litecoin lock the other side is always the
//! KSTD lock, so it is written 0 there and the caller accepts only 0
//! ([`NoteCoin::Btc`]). Every note written before Litecoin swaps had bits
//! 1-3 clear (the low nibble was the role alone, 0 or 1), so each still
//! reads exactly as before, as a Bitcoin swap: version 1 stays.
//!
//! **Encryption:** ChaCha20 (RFC 8439, the audited RustCrypto `chacha20`
//! crate; nothing here is our own cipher) with a zero nonce, block counter
//! from 0, under `HKDF-SHA-256(seed, info =
//! "keystead/swap-note/v1/{network}/{n}")` for swap counter `n`. Each key
//! encrypts this one note only: a fee-bumped lock repeats the same
//! plaintext, so the same ciphertext, and nothing leaks. **Never encrypt two
//! different notes under one counter** (the keystream would repeat); a
//! counter is used for one swap, and one swap writes one note.
//!
//! **Integrity:** there is no room for a tag. A wrong key or edited bytes
//! still decrypt to *something*: parsing refuses most of it (version, role,
//! a valid compressed point), but about one random string in 2^15 passes
//! (version and role 2/256, key prefix 2/256, on the curve about 1/2).
//! The caller must therefore accept a note only if the lock it rebuilds is
//! an output of the **same transaction** the note came from. That check
//! stops a random or wrong-key match; it does **not** authenticate the
//! note against someone who can edit it before it is mined, or edit the
//! wallet's copy afterwards (ChaCha20 is malleable: flipping a ciphertext
//! bit flips the same plaintext bit, and fields the lock doesn't commit to,
//! such as the other side's amount and timeout, can be changed unnoticed).
//! So the wallet keeps each accepted note's row under an HMAC from the
//! seed (review M1), the app's sealed records stay the main source, and a
//! note never loosens a check the records make.
//!
//! Published vectors: `tests/vectors/swap_note.json`, made by a separate
//! Python implementation (`tests/vectors/swap_note.py`).

use std::ops::Range;

use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::ChaCha20;
use hkdf::Hkdf;
use keystead_consensus::Network;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::hd::HdRoot;

/// The only note version.
pub const NOTE_VERSION: u8 = 1;
/// A note's length, encrypted or not.
pub const NOTE_LEN: usize = 80;
/// The largest amount a note can carry, so the largest a swap's locks may
/// hold, in base units: 2^48 - 1 (about 2.8 million BTC or KSTD).
pub const MAX_SWAP_AMOUNT: u64 = (1 << 48) - 1;

/// The chain of the other side's lock, as a note in a KSTD lock names it
/// (bits 1-2 of byte 0). A note in a Bitcoin or Litecoin lock, whose other
/// side is the KSTD lock, always carries [`NoteCoin::Btc`] (0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteCoin {
    /// 0: Bitcoin (every note before Litecoin swaps), or "KSTD" in a coin
    /// lock's note.
    Btc,
    /// 1: Litecoin.
    Ltc,
}

impl NoteCoin {
    fn bits(self) -> u8 {
        match self {
            NoteCoin::Btc => 0,
            NoteCoin::Ltc => 1,
        }
    }

    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(NoteCoin::Btc),
            1 => Some(NoteCoin::Ltc),
            _ => None,
        }
    }
}

/// Which side of the swap wrote the note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapRole {
    /// Posted the offer, made the secret, locks first.
    Maker,
    /// Took the offer, locks second.
    Taker,
}

impl SwapRole {
    fn byte(self) -> u8 {
        match self {
            SwapRole::Maker => 0,
            SwapRole::Taker => 1,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(SwapRole::Maker),
            1 => Some(SwapRole::Taker),
            _ => None,
        }
    }
}

/// What a lock transaction's note says. Everything in it is public once
/// the locks are spent; the encryption only keeps a lock transaction from
/// telling onlookers which swap it belongs to before then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapNote {
    pub role: SwapRole,
    /// In a KSTD lock's note, the chain of the other side's lock. In a
    /// Bitcoin or Litecoin lock's note, always [`NoteCoin::Btc`] (0).
    pub their_coin: NoteCoin,
    /// The other side's swap key: the claim key on our lock, the refund key
    /// on theirs.
    pub their_key: [u8; 33],
    /// `SHA256(secret)`.
    pub hash: [u8; 32],
    /// Our lock's timeout, in its chain's terms (KSTD: `refund_after`
    /// blocks).
    pub our_timeout: u32,
    /// Their lock's timeout, in its chain's terms.
    pub their_timeout: u32,
    /// The amount their lock must hold, in its chain's base units (BTC:
    /// satoshis). At most [`MAX_SWAP_AMOUNT`].
    pub their_amount: u64,
}

impl SwapNote {
    /// The 80-byte plaintext, or `None` if the amount is over
    /// [`MAX_SWAP_AMOUNT`].
    pub fn to_bytes(&self) -> Option<[u8; NOTE_LEN]> {
        if self.their_amount > MAX_SWAP_AMOUNT {
            return None;
        }
        let mut out = [0u8; NOTE_LEN];
        out[0] = (NOTE_VERSION << 4) | (self.their_coin.bits() << 1) | self.role.byte();
        out[1..34].copy_from_slice(&self.their_key);
        out[34..66].copy_from_slice(&self.hash);
        out[66..70].copy_from_slice(&self.our_timeout.to_be_bytes());
        out[70..74].copy_from_slice(&self.their_timeout.to_be_bytes());
        out[74..80].copy_from_slice(&self.their_amount.to_be_bytes()[2..]);
        Some(out)
    }

    /// Parses a plaintext: exactly 80 bytes, version 1, bit 3 clear, a
    /// known coin and role, and a valid compressed public key. `None`
    /// otherwise.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; NOTE_LEN] = bytes.try_into().ok()?;
        if bytes[0] >> 4 != NOTE_VERSION || bytes[0] & 0x08 != 0 {
            return None;
        }
        let their_coin = NoteCoin::from_bits((bytes[0] >> 1) & 0x03)?;
        let role = SwapRole::from_byte(bytes[0] & 0x01)?;
        let their_key: [u8; 33] = bytes[1..34].try_into().ok()?;
        // Compressed only (a 33-byte slice with prefix 4 is no key), and on
        // the curve.
        if !matches!(their_key[0], 2 | 3) || secp256k1::PublicKey::from_slice(&their_key).is_err() {
            return None;
        }
        let mut amount = [0u8; 8];
        amount[2..].copy_from_slice(&bytes[74..80]);
        Some(SwapNote {
            role,
            their_coin,
            their_key,
            hash: bytes[34..66].try_into().ok()?,
            our_timeout: u32::from_be_bytes(bytes[66..70].try_into().ok()?),
            their_timeout: u32::from_be_bytes(bytes[70..74].try_into().ok()?),
            their_amount: u64::from_be_bytes(amount),
        })
    }

    /// The note encrypted for swap counter `n` of `root`'s seed, ready for
    /// a data output (KSTD) or an `OP_RETURN` (Bitcoin). `None` if the
    /// amount is over [`MAX_SWAP_AMOUNT`].
    pub fn encrypt(&self, root: &HdRoot, n: u32) -> Option<[u8; NOTE_LEN]> {
        let mut out = self.to_bytes()?;
        apply_keystream(&root.swap_note_key(n), &mut out);
        Some(out)
    }

    /// Decrypts `bytes` as swap `n`'s note. `None` if it doesn't parse. A
    /// note that parses is still unauthenticated: see the module docs.
    pub fn decrypt(root: &HdRoot, n: u32, bytes: &[u8]) -> Option<Self> {
        decrypt_with(&root.swap_note_key(n), bytes)
    }
}

fn decrypt_with(key: &[u8; 32], bytes: &[u8]) -> Option<SwapNote> {
    let mut plain = Zeroizing::new(<[u8; NOTE_LEN]>::try_from(bytes).ok()?);
    apply_keystream(key, plain.as_mut());
    SwapNote::from_bytes(plain.as_ref())
}

/// The note key for counter `n`: HKDF-SHA-256 over the seed, no salt.
pub(crate) fn note_key(seed: &[u8], network: Network, n: u32) -> Zeroizing<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(None, seed);
    let label = format!("keystead/swap-note/v1/{}/{n}", network.name());
    let mut key = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA-256's limit (255 × 32), so this
    // cannot fail.
    hk.expand(label.as_bytes(), key.as_mut())
        .expect("32 bytes is a valid HKDF-SHA-256 output length");
    key
}

/// ChaCha20 with a zero nonce, from block 0: encrypts and decrypts alike.
fn apply_keystream(key: &[u8; 32], buf: &mut [u8]) {
    let mut cipher = ChaCha20::new(key.into(), &[0u8; 12].into());
    cipher.apply_keystream(buf);
}

/// Every counter in `counters` under which `bytes` decrypts to a note that
/// parses, in counter order. Each still needs the caller's check (module
/// docs): a random match is rare, not impossible.
pub fn find_notes<'a>(
    root: &'a HdRoot,
    bytes: &'a [u8],
    counters: Range<u32>,
) -> impl Iterator<Item = (u32, SwapNote)> + 'a {
    let sized = bytes.len() == NOTE_LEN;
    counters
        .filter(move |_| sized)
        .filter_map(move |n| SwapNote::decrypt(root, n, bytes).map(|note| (n, note)))
}

/// The first counter in `counters` under which `bytes` decrypts to a note
/// that parses. Prefer [`find_notes`] where a false match at a lower
/// counter could hide the real one.
pub fn find_note(root: &HdRoot, bytes: &[u8], counters: Range<u32>) -> Option<(u32, SwapNote)> {
    find_notes(root, bytes, counters).next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phrase::RecoveryPhrase;

    fn hexed<const N: usize>(v: &serde_json::Value) -> [u8; N] {
        hex::decode(v.as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn network(v: &serde_json::Value) -> Network {
        Network::from_name(v.as_str().unwrap()).unwrap()
    }

    /// The published vectors, made by a separate Python implementation
    /// (key derivation, layout, ChaCha20 from RFC 8439), still hold.
    #[test]
    fn vectors() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/swap_note.json")).unwrap();
        let valid = file["valid"].as_array().unwrap();
        let invalid = file["invalid"].as_array().unwrap();
        assert!(valid.len() >= 6 && invalid.len() >= 6);
        // Both coins are covered, and the reserved coin values refused.
        assert!(valid.iter().any(|v| v["coin"] == 0) && valid.iter().any(|v| v["coin"] == 1));
        assert!(invalid.iter().any(|v| v["why"] == "coin 2"));
        for v in valid {
            let seed: [u8; 64] = hexed(&v["seed"]);
            let net = network(&v["network"]);
            let n = v["counter"].as_u64().unwrap() as u32;
            assert_eq!(*note_key(&seed, net, n), hexed::<32>(&v["key"]));
            let root = HdRoot::from_seed(seed, net);
            let note = SwapNote {
                role: SwapRole::from_byte(v["role"].as_u64().unwrap() as u8).unwrap(),
                // Bitcoin (0) in every vector from before Litecoin swaps,
                // unchanged; the two Litecoin ones carry 1.
                their_coin: NoteCoin::from_bits(v["coin"].as_u64().unwrap() as u8).unwrap(),
                their_key: hexed(&v["their_key"]),
                hash: hexed(&v["hash"]),
                our_timeout: v["our_timeout"].as_u64().unwrap() as u32,
                their_timeout: v["their_timeout"].as_u64().unwrap() as u32,
                their_amount: v["their_amount"].as_u64().unwrap(),
            };
            assert_eq!(note.to_bytes(), Some(hexed::<80>(&v["plaintext"])));
            let sealed: [u8; 80] = hexed(&v["ciphertext"]);
            assert_eq!(note.encrypt(&root, n), Some(sealed));
            assert_eq!(SwapNote::decrypt(&root, n, &sealed), Some(note));
            // Over a short range the real counter is found. (Over 2^31
            // counters a few hundred false matches would be expected: why
            // the caller's same-transaction check exists.)
            if n < 1_000 {
                assert!(
                    find_notes(&root, &sealed, 0..n + 1).any(|(m, found)| m == n && found == note)
                );
            }
        }
        for v in invalid {
            let root = HdRoot::from_seed(hexed(&v["seed"]), network(&v["network"]));
            let n = v["counter"].as_u64().unwrap() as u32;
            let sealed: [u8; 80] = hexed(&v["ciphertext"]);
            assert_eq!(SwapNote::decrypt(&root, n, &sealed), None, "{}", v["why"]);
        }
    }

    fn note() -> SwapNote {
        SwapNote {
            role: SwapRole::Taker,
            their_coin: NoteCoin::Btc,
            their_key: crate::keys::SecretKey::from_bytes(&[9; 32])
                .unwrap()
                .public_key(),
            hash: [4; 32],
            our_timeout: 720,
            their_timeout: 0x0102_0304,
            their_amount: 0x0a0b_0c0d_0e0f,
        }
    }

    #[test]
    fn layout_is_fixed_and_big_endian() {
        let bytes = note().to_bytes().unwrap();
        assert_eq!(bytes.len(), 80);
        assert_eq!(bytes[0], 0x11);
        assert_eq!(&bytes[66..70], &720u32.to_be_bytes());
        assert_eq!(&bytes[70..74], &[1, 2, 3, 4]);
        assert_eq!(&bytes[74..], &[0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f]);
        assert_eq!(SwapNote::from_bytes(&bytes), Some(note()));
        assert_eq!(SwapNote::from_bytes(&bytes[..79]), None);
        // The amount is capped at 2^48 - 1 (review M2).
        let most = SwapNote {
            their_amount: MAX_SWAP_AMOUNT,
            ..note()
        };
        assert_eq!(SwapNote::from_bytes(&most.to_bytes().unwrap()), Some(most));
        let over = SwapNote {
            their_amount: MAX_SWAP_AMOUNT + 1,
            ..note()
        };
        assert_eq!(over.to_bytes(), None);
        let mut longer = bytes.to_vec();
        longer.push(0);
        assert_eq!(SwapNote::from_bytes(&longer), None);
    }

    /// Litecoin swaps (owner-approved, version 1 kept): the other side's
    /// coin sits in bits 1-2 of byte 0. A Bitcoin note's bytes are exactly
    /// what they were before (so every note already on chain reads the
    /// same), a Litecoin one round-trips, and the reserved values and bit
    /// are refused.
    #[test]
    fn the_other_sides_coin_is_in_bits_1_and_2() {
        let btc = note();
        let bytes = btc.to_bytes().unwrap();
        // Taker, Bitcoin: 0x11, as the layout test and the vectors have it.
        assert_eq!(bytes[0], 0x11);
        let ltc = SwapNote {
            their_coin: NoteCoin::Ltc,
            ..note()
        };
        let ltc_bytes = ltc.to_bytes().unwrap();
        assert_eq!(ltc_bytes[0], 0x13);
        assert_eq!(&ltc_bytes[1..], &bytes[1..], "only byte 0 differs");
        assert_eq!(SwapNote::from_bytes(&ltc_bytes), Some(ltc));
        let maker = SwapNote {
            role: SwapRole::Maker,
            ..ltc
        };
        assert_eq!(maker.to_bytes().unwrap()[0], 0x12);
        assert_eq!(
            SwapNote::from_bytes(&maker.to_bytes().unwrap()),
            Some(maker)
        );
        // Coin values 2 and 3, and bit 3, are refused, with either role.
        for low in [0x04u8, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0f] {
            let mut bad = bytes;
            bad[0] = 0x10 | low;
            assert_eq!(SwapNote::from_bytes(&bad), None, "{low:#x}");
        }
        // Encrypted and back, under the counter's key: byte 0 is covered
        // by the keystream like the rest, so the two notes seal apart.
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 16]).unwrap();
        let root = HdRoot::new(&phrase, Network::Regtest);
        let sealed = ltc.encrypt(&root, 3).unwrap();
        assert_ne!(sealed[0], ltc_bytes[0]);
        assert_eq!(SwapNote::decrypt(&root, 3, &sealed), Some(ltc));
        assert_ne!(Some(sealed), btc.encrypt(&root, 3));
        // Flipping the coin bit in the ciphertext flips it in the plaintext
        // (ChaCha20 is malleable; module docs): why a restore checks the
        // other chain's lock against the note before acting on it.
        let mut flipped = sealed;
        flipped[0] ^= 0x02;
        assert_eq!(SwapNote::decrypt(&root, 3, &flipped), Some(btc));
    }

    /// Only the right phrase, network and counter open a note; the key is
    /// the HdRoot's, from the phrase's seed.
    #[test]
    fn only_the_right_phrase_network_and_counter_open_it() {
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 16]).unwrap();
        let root = HdRoot::new(&phrase, Network::Regtest);
        assert_eq!(
            *root.swap_note_key(5),
            *note_key(phrase.seed().as_ref(), Network::Regtest, 5)
        );
        // Not the swap's secret, nor another counter's key.
        assert_ne!(*root.swap_note_key(5), *root.swap_secret(5));
        assert_ne!(*root.swap_note_key(5), *root.swap_note_key(6));
        let sealed = note().encrypt(&root, 5).unwrap();
        assert_ne!(Some(sealed), note().to_bytes());
        let again = HdRoot::new(&phrase, Network::Regtest);
        assert_eq!(SwapNote::decrypt(&again, 5, &sealed), Some(note()));
        assert_eq!(find_note(&again, &sealed, 0..105), Some((5, note())));
        assert_eq!(find_note(&again, &sealed, 0..5), None);
        assert_eq!(find_note(&again, &sealed[..79], 0..105), None);
        let testnet = HdRoot::new(&phrase, Network::Testnet);
        assert_ne!(SwapNote::decrypt(&testnet, 5, &sealed), Some(note()));
        let other = HdRoot::new(
            &RecoveryPhrase::from_entropy(&[8u8; 16]).unwrap(),
            Network::Regtest,
        );
        assert_ne!(SwapNote::decrypt(&other, 5, &sealed), Some(note()));
        // The same note under the same counter seals the same way (a
        // fee-bumped lock repeats it, ADR 0090 #4).
        assert_eq!(note().encrypt(&root, 5), Some(sealed));
    }

    /// Random bytes under the wrong key mostly fail to parse, which is why
    /// the caller's same-transaction check exists at all.
    #[test]
    fn parsing_refuses_most_wrong_keys() {
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 16]).unwrap();
        let root = HdRoot::new(&phrase, Network::Regtest);
        let sealed = note().encrypt(&root, 1_000).unwrap();
        let hits = find_notes(&root, &sealed, 0..1_000).count();
        assert_eq!(hits, 0);
    }
}
