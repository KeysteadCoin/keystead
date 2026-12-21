//! Signed messages: proof that whoever controls an address agreed to some
//! text, without moving money. The format is `docs/spec/signed-messages.md`;
//! this is not a consensus rule.

use keystead_common::codec::Reader;
use keystead_common::{Decode, Hash256};
use keystead_consensus::{IndexedSig, LockHash, SpendCondition, Tx, Witness};
use secp256k1::ecdsa::Signature;
use secp256k1::{Message, PublicKey, SECP256K1};

use crate::keys::SecretKey;

/// Domain tag: differs from every consensus tag, so a message signature can
/// never authorise a spend or a vote, and from other chains' formats.
const TAG: &str = "KSTD/signed-message/v1";
const VERSION: u8 = 1;
pub const MAX_CHARS: usize = 1_000;
/// Implied by `MAX_CHARS` (a character is at most 4 bytes); checked first
/// because it is cheap, before counting characters in hostile input.
pub const MAX_BYTES: usize = 4_000;
/// Decoded signature bytes accepted, to bound work on hostile input.
const MAX_SIGNATURE_BYTES: usize = 4_096;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MessageError {
    #[error("write a message to sign")]
    Empty,
    #[error("a message can be at most 1,000 characters")]
    TooLong,
    #[error(
        "this looks like a transaction. This tool only signs words you wrote yourself, never transactions"
    )]
    LooksLikeTransaction,
    #[error(
        "this looks like an approval request (EIP-712). This tool only signs words you wrote yourself"
    )]
    LooksLikeApproval,
}

fn within_limits(message: &str) -> Result<(), MessageError> {
    if message.is_empty() {
        return Err(MessageError::Empty);
    }
    if message.len() > MAX_BYTES || message.chars().count() > MAX_CHARS {
        return Err(MessageError::TooLong);
    }
    Ok(())
}

/// What a signature covers (spec §1): the network, the address's lock and
/// the exact bytes of the message, length-prefixed.
fn digest(magic: [u8; 4], lock: &LockHash, message: &str) -> Hash256 {
    let mut data = Vec::with_capacity(4 + 32 + 4 + message.len());
    data.extend_from_slice(&magic);
    data.extend_from_slice(&lock.0);
    // Both callers check `within_limits` (at most 4,000 bytes) first, so
    // the fallback is never used; it only avoids a silent truncation.
    let len = u32::try_from(message.len()).unwrap_or(u32::MAX);
    data.extend_from_slice(&len.to_le_bytes());
    data.extend_from_slice(message.as_bytes());
    Hash256::tagged(TAG, &data)
}

/// The signing tool's refusals (spec §4): it is for words the user wrote,
/// never for something that could be mistaken for an approval.
fn check_signable(message: &str) -> Result<(), MessageError> {
    within_limits(message)?;
    // Hex however it is dressed: with `0x`, spaces or line breaks.
    let compact: String = message.chars().filter(|c| !c.is_whitespace()).collect();
    let bare = compact
        .strip_prefix("0x")
        .or_else(|| compact.strip_prefix("0X"))
        .unwrap_or(&compact);
    if let Ok(bytes) = hex::decode(bare) {
        if Tx::from_bytes(&bytes).is_ok() {
            return Err(MessageError::LooksLikeTransaction);
        }
    }
    if let Ok(value) = serde_json::from_str(message.trim()) {
        if has_typed_data(&value, 0) {
            return Err(MessageError::LooksLikeApproval);
        }
    }
    Ok(())
}

/// Whether JSON holds an EIP-712 request anywhere: at the top, nested (as in
/// an `eth_signTypedData` call's params), or inside a JSON-encoded string.
/// Depth is capped; messages are at most 4,000 bytes anyway.
fn has_typed_data(value: &serde_json::Value, depth: usize) -> bool {
    use serde_json::Value;
    if depth > 8 {
        return false;
    }
    match value {
        Value::Object(map) => {
            (map.contains_key("types") && map.contains_key("primaryType"))
                || map.values().any(|v| has_typed_data(v, depth + 1))
        }
        Value::Array(items) => items.iter().any(|v| has_typed_data(v, depth + 1)),
        Value::String(text) => {
            serde_json::from_str::<Value>(text).is_ok_and(|inner| has_typed_data(&inner, depth + 1))
        }
        _ => false,
    }
}

/// The text a wallet signs to give a Keystead mining pool its payout
/// addresses on the merged-mining parent chains (`crates/pool` README,
/// "Parent payout addresses"): plain words, so the person signing can read
/// exactly what they agree to. `pool` names the pool (its own KSTD
/// address, from its stats), so the message can't be taken to another
/// pool. `None` means no address for that coin. The
/// time (seconds since 1970) only ever goes up: the pool refuses a message
/// no later than the last one it took, so an old one can't be replayed.
pub fn pool_payout_addresses(
    network: &str,
    pool: &str,
    kstd_address: &str,
    btc: Option<&str>,
    ltc: Option<&str>,
    time: u64,
) -> String {
    format!(
        "Keystead pool payout addresses\nNetwork: {network}\nPool: {pool}\nKeystead address: {kstd_address}\nBitcoin: {}\nLitecoin: {}\nTime: {time}",
        btc.unwrap_or("none"),
        ltc.unwrap_or("none"),
    )
}

/// Whether [`sign`] would sign `message` (spec §4's refusals and limits),
/// without a key: checked before the user is asked to approve it.
pub fn check(message: &str) -> Result<(), MessageError> {
    check_signable(message)
}

/// Signs `message` for the single-key address of `key` (spec §2).
pub fn sign(key: &SecretKey, magic: [u8; 4], message: &str) -> Result<String, MessageError> {
    check_signable(message)?;
    let condition = SpendCondition::single(key.public_key());
    let digest = digest(magic, &condition.lock_hash(), message);
    let witness = Witness {
        condition,
        sigs: vec![IndexedSig {
            key_index: 0,
            sig: key.sign(&digest),
        }],
        path: keystead_consensus::SpendPath::Direct,
    };
    let mut bytes = vec![VERSION];
    witness.encode_direct(&mut bytes);
    Ok(hex::encode(bytes))
}

/// Whether `signature` is a valid signature of `message` for the address
/// whose lock is `lock` on the network with `magic` (spec §3). Anything
/// that cannot be decoded is simply not valid.
pub fn verify(magic: [u8; 4], lock: &LockHash, message: &str, signature: &str) -> bool {
    if within_limits(message).is_err() {
        return false;
    }
    // ASCII whitespace only (spec §3), so every implementation agrees.
    let text = signature.trim_ascii();
    if text.len() > 2 * MAX_SIGNATURE_BYTES {
        return false;
    }
    let Ok(bytes) = hex::decode(text) else {
        return false;
    };
    let Some((&VERSION, rest)) = bytes.split_first() else {
        return false;
    };
    // The direct form only: policy addresses can't sign messages yet.
    let mut reader = Reader::new(rest);
    let Ok(witness) = Witness::decode_direct(&mut reader) else {
        return false;
    };
    if reader.finish().is_err() {
        return false;
    }
    if witness.check_structure().is_err() || witness.condition.lock_hash() != *lock {
        return false;
    }
    let digest = Message::from_digest(digest(magic, lock, message).0);
    witness.sigs.iter().all(|indexed| {
        let Some(key) = witness.condition.pubkeys.get(indexed.key_index as usize) else {
            return false;
        };
        let (Ok(key), Ok(sig)) = (
            PublicKey::from_slice(key),
            Signature::from_compact(&indexed.sig),
        ) else {
            return false;
        };
        // libsecp256k1 rejects high-S signatures: one valid encoding each.
        SECP256K1.verify_ecdsa(&digest, &sig, &key).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Encode;
    use keystead_consensus::Network;

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes(&[byte; 32]).unwrap()
    }

    fn lock_of(key: &SecretKey) -> LockHash {
        SpendCondition::single(key.public_key()).lock_hash()
    }

    const MAGIC: fn() -> [u8; 4] = || Network::Regtest.params().magic;

    #[test]
    fn signs_and_verifies() {
        let k = key(1);
        let sig = sign(&k, MAGIC(), "I own this address.").unwrap();
        assert_eq!(sig.len(), 216);
        assert!(verify(MAGIC(), &lock_of(&k), "I own this address.", &sig));
        // Upper case and surrounding whitespace are fine.
        let loud = format!("  {}\n", sig.to_uppercase());
        assert!(verify(MAGIC(), &lock_of(&k), "I own this address.", &loud));
        // Deterministic.
        assert_eq!(sign(&k, MAGIC(), "I own this address.").unwrap(), sig);
    }

    #[test]
    fn anything_changed_fails() {
        let k = key(1);
        let lock = lock_of(&k);
        let sig = sign(&k, MAGIC(), "hello").unwrap();
        assert!(!verify(
            Network::Testnet.params().magic,
            &lock,
            "hello",
            &sig
        ));
        assert!(!verify(MAGIC(), &lock, "hello.", &sig));
        assert!(!verify(MAGIC(), &lock, "Hello", &sig));
        assert!(!verify(MAGIC(), &lock_of(&key(2)), "hello", &sig));
        // A flipped byte anywhere, a trailing byte, another version.
        let bytes = hex::decode(&sig).unwrap();
        for i in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[i] ^= 1;
            assert!(
                !verify(MAGIC(), &lock, "hello", &hex::encode(&bad)),
                "byte {i}"
            );
        }
        assert!(!verify(MAGIC(), &lock, "hello", &format!("{sig}00")));
        assert!(!verify(
            MAGIC(),
            &lock,
            "hello",
            &format!("02{}", &sig[2..])
        ));
        assert!(!verify(MAGIC(), &lock, "hello", ""));
        assert!(!verify(MAGIC(), &lock, "hello", "not hex"));
    }

    /// The same signature with `s` replaced by `n - s`: mathematically valid
    /// ECDSA, but the high-S form libsecp256k1 rejects.
    fn high_s(signature: &str) -> String {
        const N: [u8; 32] = [
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFE, 0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B, 0xBF, 0xD2, 0x5E, 0x8C,
            0xD0, 0x36, 0x41, 0x41,
        ];
        let mut bytes = hex::decode(signature).unwrap();
        // The last 32 bytes are `s` of the (only) compact signature.
        let s_start = bytes.len() - 32;
        let s = bytes[s_start..].to_vec();
        let mut borrow = 0i16;
        for i in (0..32).rev() {
            let d = i16::from(N[i]) - i16::from(s[i]) - borrow;
            bytes[s_start + i] = d.rem_euclid(256) as u8;
            borrow = i16::from(d < 0);
        }
        hex::encode(bytes)
    }

    #[test]
    fn a_high_s_signature_is_not_valid() {
        let k = key(1);
        let sig = sign(&k, MAGIC(), "hello").unwrap();
        let twin = high_s(&sig);
        assert_ne!(twin, sig);
        assert!(!verify(MAGIC(), &lock_of(&k), "hello", &twin));
        // It really is the same signature in high-S form.
        let bytes = hex::decode(&twin).unwrap();
        let mut parsed = Signature::from_compact(&bytes[bytes.len() - 64..]).unwrap();
        parsed.normalize_s();
        assert_eq!(
            hex::encode(parsed.serialize_compact()),
            sig[sig.len() - 128..]
        );
    }
    #[test]
    fn message_limits() {
        let k = key(1);
        assert_eq!(sign(&k, MAGIC(), ""), Err(MessageError::Empty));
        let max = "é".repeat(MAX_CHARS);
        let sig = sign(&k, MAGIC(), &max).unwrap();
        assert!(verify(MAGIC(), &lock_of(&k), &max, &sig));
        assert_eq!(
            sign(&k, MAGIC(), &"a".repeat(MAX_CHARS + 1)),
            Err(MessageError::TooLong)
        );
        // 1,000 four-byte characters: exactly the byte limit, still fine.
        assert!(sign(&k, MAGIC(), &"😀".repeat(MAX_CHARS)).is_ok());
    }

    #[test]
    fn refuses_to_sign_transactions_and_approvals() {
        let k = key(1);
        let tx = Tx {
            version: keystead_consensus::tx::TX_VERSION,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lock_time: 0,
            extensions: Vec::new(),
        };
        let tx_hex = hex::encode(tx.to_bytes());
        assert_eq!(
            sign(&k, MAGIC(), &tx_hex),
            Err(MessageError::LooksLikeTransaction)
        );
        let typed =
            r#"{"types":{"EIP712Domain":[]},"primaryType":"Permit","domain":{},"message":{}}"#;
        assert_eq!(
            sign(&k, MAGIC(), typed),
            Err(MessageError::LooksLikeApproval)
        );
        // However it is dressed up.
        let dressed = format!("0x{}\n{}", &tx_hex[..4], &tx_hex[4..]);
        assert_eq!(
            sign(&k, MAGIC(), &dressed),
            Err(MessageError::LooksLikeTransaction)
        );
        let nested = format!(r#"{{"method":"eth_signTypedData_v4","params":["0xabc",{typed}]}}"#);
        assert_eq!(
            sign(&k, MAGIC(), &nested),
            Err(MessageError::LooksLikeApproval)
        );
        let encoded = serde_json::to_string(&serde_json::json!({ "params": [typed] })).unwrap();
        assert_eq!(
            sign(&k, MAGIC(), &encoded),
            Err(MessageError::LooksLikeApproval)
        );
        // Ordinary text, even with hex or JSON in it, is fine.
        assert!(sign(&k, MAGIC(), "deadbeef").is_ok());
        assert!(sign(&k, MAGIC(), r#"{"note":"hi"}"#).is_ok());
    }

    #[test]
    fn a_two_of_three_signature_verifies() {
        let keys = [key(1), key(2), key(3)];
        let condition =
            SpendCondition::multisig(2, keys.iter().map(SecretKey::public_key).collect()).unwrap();
        let lock = condition.lock_hash();
        let d = digest(MAGIC(), &lock, "we agree");
        let mut sigs: Vec<IndexedSig> = Vec::new();
        for (index, pubkey) in condition.pubkeys.iter().enumerate().take(2) {
            let signer = keys.iter().find(|k| &k.public_key() == pubkey).unwrap();
            sigs.push(IndexedSig {
                key_index: index as u8,
                sig: signer.sign(&d),
            });
        }
        let mut bytes = vec![VERSION];
        Witness {
            condition: condition.clone(),
            sigs: sigs.clone(),
            path: keystead_consensus::SpendPath::Direct,
        }
        .encode_direct(&mut bytes);
        assert!(verify(MAGIC(), &lock, "we agree", &hex::encode(&bytes)));
        // One signature short: not valid.
        let mut short = vec![VERSION];
        Witness {
            condition,
            sigs: sigs[..1].to_vec(),
            path: keystead_consensus::SpendPath::Direct,
        }
        .encode_direct(&mut short);
        assert!(!verify(MAGIC(), &lock, "we agree", &hex::encode(&short)));
    }
    fn witness_hex(witness: &Witness) -> String {
        let mut bytes = vec![VERSION];
        witness.encode_direct(&mut bytes);
        hex::encode(bytes)
    }

    /// A signature for `condition` (not checked for validity), each listed
    /// key index signed by the matching secret key.
    fn raw_signature(
        condition: SpendCondition,
        signers: &[(u8, &SecretKey)],
        magic: [u8; 4],
        message: &str,
    ) -> String {
        let d = digest(magic, &condition.lock_hash(), message);
        let sigs = signers
            .iter()
            .map(|(index, key)| IndexedSig {
                key_index: *index,
                sig: key.sign(&d),
            })
            .collect();
        witness_hex(&Witness::direct(condition, sigs))
    }

    /// The canonical m-of-n signature: the first `threshold` keys in key
    /// order sign.
    fn multisig_signature(
        keys: &[SecretKey],
        threshold: u8,
        magic: [u8; 4],
        message: &str,
    ) -> (SpendCondition, String) {
        let condition =
            SpendCondition::multisig(threshold, keys.iter().map(SecretKey::public_key).collect())
                .unwrap();
        let signers: Vec<(u8, &SecretKey)> = condition
            .pubkeys
            .iter()
            .enumerate()
            .take(threshold as usize)
            .map(|(i, pk)| {
                (
                    i as u8,
                    keys.iter().find(|k| &k.public_key() == pk).unwrap(),
                )
            })
            .collect();
        let signature = raw_signature(condition.clone(), &signers, magic, message);
        (condition, signature)
    }

    #[test]
    #[ignore]
    fn write_vectors() {
        use serde_json::json;
        let p = Network::Regtest.params();
        let mut valid = Vec::new();
        for (byte, msg) in [
            (1u8, "I own this address."),
            (2u8, "Keystead ✓ 鍵 — line one\nline two"),
        ] {
            let k = key(byte);
            let lock = lock_of(&k);
            valid.push(json!({
                "secret_key": hex::encode([byte; 32]),
                "address": keystead_common::address::encode(p.hrp, &lock.0).unwrap(),
                "message": msg,
                "digest": digest(p.magic, &lock, msg).to_string(),
                "signature": sign(&k, p.magic, msg).unwrap(),
            }));
        }
        let keys = [key(3), key(4), key(5)];
        let (condition, signature) = multisig_signature(&keys, 2, p.magic, "We both agree.");
        valid.push(json!({
            "secret_keys": keys.iter().map(|k| k.to_hex().to_string()).collect::<Vec<_>>(),
            "threshold": 2,
            "address": keystead_common::address::encode(p.hrp, &condition.lock_hash().0).unwrap(),
            "message": "We both agree.",
            "digest": digest(p.magic, &condition.lock_hash(), "We both agree.").to_string(),
            "signature": signature,
        }));
        // Structurally bad witnesses, each for the lock of its own (bad)
        // condition so that only the structure rule can reject it.
        let (k1, k2) = (key(1), key(2));
        let (pk1, pk2) = (k1.public_key(), k2.public_key());
        let (high, low) = if pk1 > pk2 { (&k1, &k2) } else { (&k2, &k1) };
        let raw = |threshold: u8, pubkeys: Vec<[u8; 33]>, signers: &[(u8, &SecretKey)]| {
            let condition = SpendCondition { threshold, pubkeys };
            let address =
                keystead_common::address::encode(p.hrp, &condition.lock_hash().0).unwrap();
            (
                address,
                raw_signature(condition, signers, p.magic, "I own this address."),
            )
        };
        let structural = [
            ("threshold 0", raw(0, vec![pk1], &[])),
            (
                "keys out of order",
                raw(1, vec![high.public_key(), low.public_key()], &[(0, high)]),
            ),
            ("duplicate keys", raw(1, vec![pk1, pk1], &[(0, &k1)])),
            ("fewer signatures than the threshold", {
                let (condition, _) = multisig_signature(&keys, 2, p.magic, "I own this address.");
                let first = keys
                    .iter()
                    .find(|k| k.public_key() == condition.pubkeys[0])
                    .unwrap();
                let address =
                    keystead_common::address::encode(p.hrp, &condition.lock_hash().0).unwrap();
                (
                    address,
                    raw_signature(condition, &[(0, first)], p.magic, "I own this address."),
                )
            }),
            ("key index out of range", raw(1, vec![pk1], &[(1, &k1)])),
        ];
        let k = key(1);
        let address = keystead_common::address::encode(p.hrp, &lock_of(&k).0).unwrap();
        let other = keystead_common::address::encode(p.hrp, &lock_of(&key(2)).0).unwrap();
        let sig = sign(&k, p.magic, "I own this address.").unwrap();
        let mut flipped = hex::decode(&sig).unwrap();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        let testnet_sig = sign(&k, Network::Testnet.params().magic, "I own this address.").unwrap();
        let mut invalid: Vec<serde_json::Value> = structural
            .iter()
            .map(|(why, (address, signature))| {
                json!({"why": why, "address": address, "message": "I own this address.", "signature": signature})
            })
            .collect();
        let simple = json!([
            {"why": "signed for testnet", "address": address, "message": "I own this address.", "signature": testnet_sig},
            {"why": "message changed", "address": address, "message": "I own this address", "signature": sig},
            {"why": "another address", "address": other, "message": "I own this address.", "signature": sig},
            {"why": "a signature byte changed", "address": address, "message": "I own this address.", "signature": hex::encode(&flipped)},
            {"why": "a trailing byte", "address": address, "message": "I own this address.", "signature": format!("{sig}00")},
            {"why": "version 2", "address": address, "message": "I own this address.", "signature": format!("02{}", &sig[2..])},
            {"why": "empty message", "address": address, "message": "", "signature": sig},
            {"why": "high-S form of a valid signature", "address": address, "message": "I own this address.", "signature": high_s(&sig)},
        ]);
        invalid.extend(simple.as_array().unwrap().iter().cloned());
        let file = json!({
            "spec": "docs/spec/signed-messages.md",
            "network": "regtest",
            "magic": hex::encode(p.magic),
            "tag": TAG,
            "note": "Test keys only. Signatures are deterministic (RFC 6979). Every 'invalid' case must fail verification on regtest.",
            "valid": valid,
            "invalid": invalid,
        });
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/vectors/signed_message.json"
        );
        std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
    }

    /// The published vectors (spec §5) still hold.
    #[test]
    fn vectors() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/signed_message.json"))
                .unwrap();
        let p = Network::Regtest.params();
        assert_eq!(file["magic"], hex::encode(p.magic));
        let lock = |a: &serde_json::Value| {
            LockHash(keystead_common::address::decode(p.hrp, a.as_str().unwrap()).unwrap())
        };
        let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
        let valid = file["valid"].as_array().unwrap();
        assert!(valid.len() >= 3);
        for v in valid {
            let message = text(&v["message"]);
            let (expected_lock, expected_signature) = match v["secret_key"].as_str() {
                Some(secret) => {
                    let k = SecretKey::from_hex(secret).unwrap();
                    (lock_of(&k), sign(&k, p.magic, &message).unwrap())
                }
                None => {
                    let keys: Vec<SecretKey> = v["secret_keys"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| SecretKey::from_hex(s.as_str().unwrap()).unwrap())
                        .collect();
                    let threshold = v["threshold"].as_u64().unwrap() as u8;
                    let (condition, signature) =
                        multisig_signature(&keys, threshold, p.magic, &message);
                    (condition.lock_hash(), signature)
                }
            };
            assert_eq!(lock(&v["address"]), expected_lock);
            assert_eq!(
                digest(p.magic, &expected_lock, &message).to_string(),
                text(&v["digest"])
            );
            assert_eq!(expected_signature, text(&v["signature"]));
            assert!(verify(
                p.magic,
                &lock(&v["address"]),
                &message,
                &text(&v["signature"])
            ));
        }
        let invalid = file["invalid"].as_array().unwrap();
        assert!(invalid.len() >= 13);
        for v in invalid {
            assert!(
                !verify(
                    p.magic,
                    &lock(&v["address"]),
                    &text(&v["message"]),
                    &text(&v["signature"])
                ),
                "{}",
                v["why"]
            );
        }
    }
}
