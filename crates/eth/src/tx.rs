//! An Ethereum EIP-1559 transaction (type 2): its RLP encoding, the hash
//! that is signed, and the signed bytes (ADR 0098 #2).
//!
//! No published audit of alloy was found (ADR 0098, "Checked before
//! code"), so the one transaction type the wallet makes is laid out here.
//! This is a byte layout, not cryptography: the hash is Keccak-256
//! (`sha3`) and the signature secp256k1 ECDSA (`k256`, RFC 6979
//! deterministic nonces, low-s). The bytes are pinned by
//! `tests/vectors/eth_tx.py`, a separate implementation, and were accepted
//! by Sepolia's own nodes, which recovered the right sender from them.
//!
//! EIP-1559 (EIP-2718 type 2):
//! - signed hash: `keccak256(0x02 || rlp([chain_id, nonce,
//!   max_priority_fee_per_gas, max_fee_per_gas, gas_limit, to, value, data,
//!   access_list]))`;
//! - signed bytes: `0x02 || rlp([..the same nine.., y_parity, r, s])`;
//! - the transaction's id is `keccak256` of the signed bytes.

use sha3::{Digest, Keccak256};

use crate::address::EthAddress;
use crate::amount::Wei;
use crate::keys::EthKey;

/// EIP-2718's type byte for EIP-1559 transactions.
const TYPE_EIP1559: u8 = 0x02;

/// An unsigned EIP-1559 transaction with an empty access list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eip1559 {
    /// EIP-155's chain id: a signature for one chain is no good on another.
    pub chain_id: u64,
    pub nonce: u64,
    /// Wei per gas paid to the block's proposer on top of the base fee.
    pub max_priority_fee_per_gas: u128,
    /// The most wei per gas paid in all (base fee plus tip).
    pub max_fee_per_gas: u128,
    pub gas_limit: u64,
    pub to: EthAddress,
    pub value: Wei,
    pub data: Vec<u8>,
}

/// A signed transaction, ready to send.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedTx {
    /// `0x02 || rlp(...)`: what `eth_sendRawTransaction` takes.
    pub bytes: Vec<u8>,
    /// Its id: `keccak256(bytes)`.
    pub hash: [u8; 32],
    pub nonce: u64,
}

impl std::fmt::Debug for SignedTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedTx")
            .field("nonce", &self.nonce)
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignError {
    /// k256 refused (practically impossible with a valid key).
    #[error("the payment couldn't be signed")]
    Signing,
}

impl Eip1559 {
    /// The nine fields, each RLP-encoded, in order.
    fn fields(&self) -> Vec<Vec<u8>> {
        vec![
            rlp_uint(u128::from(self.chain_id)),
            rlp_uint(u128::from(self.nonce)),
            rlp_uint(self.max_priority_fee_per_gas),
            rlp_uint(self.max_fee_per_gas),
            rlp_uint(u128::from(self.gas_limit)),
            rlp_bytes(self.to.as_bytes()),
            rlp_uint(self.value.0),
            rlp_bytes(&self.data),
            // The access list: an empty list.
            rlp_list(&[]),
        ]
    }

    /// The hash the sender signs.
    pub fn signing_hash(&self) -> [u8; 32] {
        let mut payload = vec![TYPE_EIP1559];
        payload.extend(rlp_list(&self.fields()));
        Keccak256::digest(&payload).into()
    }

    /// Signs with `key`: RFC 6979, low-s (k256 normalizes s and adjusts the
    /// recovery id to match).
    pub fn sign(&self, key: &EthKey) -> Result<SignedTx, SignError> {
        let hash = self.signing_hash();
        let (signature, recovery) = key
            .signing_key()
            .sign_prehash_recoverable(&hash)
            .map_err(|_| SignError::Signing)?;
        // A recovery id whose "x reduced" bit is set can't be expressed as
        // a y parity (odds about 1 in 2^127): refused rather than sent
        // wrong.
        if recovery.is_x_reduced() {
            return Err(SignError::Signing);
        }
        let (r, s) = signature.split_bytes();
        let mut fields = self.fields();
        fields.push(rlp_uint(u128::from(u8::from(recovery.is_y_odd()))));
        fields.push(rlp_bytes(strip_zeros(&r)));
        fields.push(rlp_bytes(strip_zeros(&s)));
        let mut bytes = vec![TYPE_EIP1559];
        bytes.extend(rlp_list(&fields));
        let hash = Keccak256::digest(&bytes).into();
        Ok(SignedTx {
            bytes,
            hash,
            nonce: self.nonce,
        })
    }
}

/// Big-endian bytes of `n` without leading zeros (zero is no bytes).
fn strip_zeros(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    &bytes[start..]
}

/// An RLP string.
fn rlp_bytes(b: &[u8]) -> Vec<u8> {
    if b.len() == 1 && b[0] < 0x80 {
        return b.to_vec();
    }
    let mut out = rlp_length(b.len(), 0x80);
    out.extend_from_slice(b);
    out
}

/// An RLP unsigned integer: its minimal big-endian bytes as a string.
fn rlp_uint(n: u128) -> Vec<u8> {
    rlp_bytes(strip_zeros(&n.to_be_bytes()))
}

/// An RLP list of already-encoded items.
fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
    let len = items.iter().map(Vec::len).sum();
    let mut out = rlp_length(len, 0xc0);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

/// RLP's length prefix: `offset + len` up to 55, else `offset + 55 + the
/// length's own length`, then the length in big-endian bytes.
fn rlp_length(len: usize, offset: u8) -> Vec<u8> {
    if len <= 55 {
        // len <= 55, so this fits in a byte with either offset.
        return vec![offset + len as u8];
    }
    let len_bytes = (len as u64).to_be_bytes();
    let len_bytes = strip_zeros(&len_bytes);
    // At most 8 bytes of length: 0xb7 + 8 and 0xf7 + 8 both fit.
    let mut out = vec![offset + 55 + len_bytes.len() as u8];
    out.extend_from_slice(len_bytes);
    out
}

#[cfg(test)]
mod tests {
    use k256::ecdsa::VerifyingKey;

    use super::*;

    #[test]
    fn rlp_matches_the_spec_examples() {
        // From the Ethereum wiki's RLP page.
        assert_eq!(rlp_bytes(b"dog"), [0x83, b'd', b'o', b'g']);
        assert_eq!(
            rlp_list(&[rlp_bytes(b"cat"), rlp_bytes(b"dog")]),
            [0xc8, 0x83, b'c', b'a', b't', 0x83, b'd', b'o', b'g']
        );
        assert_eq!(rlp_bytes(b""), [0x80]);
        assert_eq!(rlp_list(&[]), [0xc0]);
        assert_eq!(rlp_uint(0), [0x80]);
        assert_eq!(rlp_uint(15), [0x0f]);
        assert_eq!(rlp_uint(1024), [0x82, 0x04, 0x00]);
        assert_eq!(rlp_bytes(&[0x00]), [0x00]);
        assert_eq!(rlp_bytes(&[0x80]), [0x81, 0x80]);
        let lorem = b"Lorem ipsum dolor sit amet, consectetur adipisicing elit";
        let mut want = vec![0xb8, 0x38];
        want.extend_from_slice(lorem);
        assert_eq!(rlp_bytes(lorem), want);
        // A list over 55 bytes.
        let long = rlp_list(&[rlp_bytes(lorem)]);
        assert_eq!(&long[..2], &[0xf8, 0x3a]);
        // A string over 255 bytes: two length bytes.
        let big = vec![7u8; 300];
        assert_eq!(&rlp_bytes(&big)[..3], &[0xb9, 0x01, 0x2c]);
    }

    fn test_key() -> EthKey {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/eth_bip44.json")).unwrap();
        let seed: [u8; 64] = hex::decode(v["seed"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        EthKey::from_seed(&seed).unwrap()
    }

    #[test]
    fn matches_the_separate_implementation() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/eth_tx.json")).unwrap();
        let key = test_key();
        for case in v["cases"].as_array().unwrap() {
            let tx = Eip1559 {
                chain_id: case["chain_id"].as_u64().unwrap(),
                nonce: case["nonce"].as_u64().unwrap(),
                max_priority_fee_per_gas: case["max_priority_fee_per_gas"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
                max_fee_per_gas: case["max_fee_per_gas"].as_str().unwrap().parse().unwrap(),
                gas_limit: case["gas_limit"].as_u64().unwrap(),
                to: crate::parse_address(case["to"].as_str().unwrap())
                    .unwrap()
                    .address,
                value: Wei(case["value"].as_str().unwrap().parse().unwrap()),
                data: hex::decode(case["data"].as_str().unwrap()).unwrap(),
            };
            let name = case["name"].as_str().unwrap();
            assert_eq!(
                hex::encode(tx.signing_hash()),
                case["signing_hash"].as_str().unwrap(),
                "{name}"
            );
            let signed = tx.sign(&key).unwrap();
            assert_eq!(
                hex::encode(&signed.bytes),
                case["signed"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                hex::encode(signed.hash),
                case["hash"].as_str().unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn the_signature_recovers_to_the_sender_and_is_low_s() {
        let key = test_key();
        let tx = Eip1559 {
            chain_id: 11_155_111,
            nonce: 3,
            max_priority_fee_per_gas: 1_000_000_000,
            max_fee_per_gas: 30_000_000_000,
            gas_limit: 21_000,
            to: key.address(),
            value: Wei(1),
            data: Vec::new(),
        };
        let hash = tx.signing_hash();
        let (sig, rec) = key.signing_key().sign_prehash_recoverable(&hash).unwrap();
        assert!(sig.normalize_s().is_none(), "already low-s");
        let back = VerifyingKey::recover_from_prehash(&hash, &sig, rec).unwrap();
        assert_eq!(&back, key.signing_key().verifying_key());
        assert!(!rec.is_x_reduced());
        // Signing is deterministic: the same transaction, the same bytes.
        assert_eq!(tx.sign(&key).unwrap(), tx.sign(&key).unwrap());
        // A different chain id changes the hash signed.
        let other = Eip1559 { chain_id: 1, ..tx };
        assert_ne!(other.signing_hash(), hash);
    }
}
