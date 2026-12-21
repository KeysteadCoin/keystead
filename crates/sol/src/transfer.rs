//! A SOL payment: one System Program transfer in Solana's legacy
//! transaction format, signed with the audited `ed25519-dalek` (phase 8,
//! step S3; ADR 0091).
//!
//! Only the encoding is ours (no cryptography): the message's header, its
//! three account keys (sender, receiver, the System Program), the recent
//! blockhash and the one instruction, each list prefixed by Solana's
//! compact-u16 length. `tests/vectors/sol_transfer.py`, a separate Python
//! implementation from Solana's documentation, gives the same bytes and
//! signatures. A live test has devnet's own validator check a signed one.

use ed25519_dalek::Signer;

use crate::address::SolAddress;
use crate::keys::SolKeypair;

/// The System Program's address, `11111111111111111111111111111111`.
pub const SYSTEM_PROGRAM: [u8; 32] = [0; 32];
/// The System Program's Transfer instruction.
const TRANSFER: u32 = 2;
/// The base fee per signature, in lamports: one signature, so the fee of a
/// plain transfer. Fixed by the protocol since launch; a live test checks
/// devnet still charges it.
pub const FEE_PER_SIGNATURE: u64 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    #[error("a payment to your own SOL address does nothing")]
    ToSelf,
    #[error("enter an amount above zero")]
    Zero,
    #[error("this key doesn't belong to the paying account")]
    WrongKey,
}

/// What a payment does, before it is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transfer {
    pub from: SolAddress,
    pub to: SolAddress,
    pub lamports: u64,
}

/// A signed payment, ready for the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedTransfer {
    /// The signature, which is also the payment's id on Solana.
    pub signature: [u8; 64],
    /// The whole transaction (signatures, then the message).
    pub bytes: Vec<u8>,
}

impl SignedTransfer {
    /// The payment's id, as explorers show it (base58).
    pub fn id(&self) -> String {
        bs58::encode(self.signature).into_string()
    }
}

/// Solana's compact-u16: 7 bits a byte, low first, the high bit set while
/// more follow. Lengths here are at most 12.
fn shortvec(out: &mut Vec<u8>, mut n: u16) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

impl Transfer {
    pub fn new(from: SolAddress, to: SolAddress, lamports: u64) -> Result<Transfer, TransferError> {
        if from == to {
            return Err(TransferError::ToSelf);
        }
        if lamports == 0 {
            return Err(TransferError::Zero);
        }
        Ok(Transfer { from, to, lamports })
    }

    /// The message signed: valid until `recent_blockhash` is about 150
    /// blocks old (a minute or two), so it is made just before sending.
    pub fn message(&self, recent_blockhash: &[u8; 32]) -> Vec<u8> {
        let mut m = Vec::with_capacity(150);
        // One signature (the sender's), no read-only signer, one read-only
        // account (the System Program).
        m.extend_from_slice(&[1, 0, 1]);
        shortvec(&mut m, 3);
        m.extend_from_slice(self.from.as_bytes());
        m.extend_from_slice(self.to.as_bytes());
        m.extend_from_slice(&SYSTEM_PROGRAM);
        m.extend_from_slice(recent_blockhash);
        shortvec(&mut m, 1);
        // The program is account 2; it moves lamports from 0 to 1.
        m.push(2);
        shortvec(&mut m, 2);
        m.extend_from_slice(&[0, 1]);
        shortvec(&mut m, 12);
        m.extend_from_slice(&TRANSFER.to_le_bytes());
        m.extend_from_slice(&self.lamports.to_le_bytes());
        m
    }

    /// Signs the payment with `key`, which must be the sender's.
    pub fn sign(
        &self,
        key: &SolKeypair,
        recent_blockhash: &[u8; 32],
    ) -> Result<SignedTransfer, TransferError> {
        if key.address() != self.from {
            return Err(TransferError::WrongKey);
        }
        let message = self.message(recent_blockhash);
        let signature = key.signing_key().sign(&message).to_bytes();
        let mut bytes = Vec::with_capacity(1 + 64 + message.len());
        shortvec(&mut bytes, 1);
        bytes.extend_from_slice(&signature);
        bytes.extend_from_slice(&message);
        Ok(SignedTransfer { signature, bytes })
    }
}

#[cfg(test)]
mod tests {
    use bip39::Mnemonic;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    use super::*;
    use crate::keys::{SEED_LEN, STANDARD_PATH};

    const VECTORS: &str = include_str!("../../../tests/vectors/sol_transfer.json");
    const H: u32 = 0x8000_0000;

    fn seed() -> [u8; SEED_LEN] {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        Mnemonic::parse(phrase).unwrap().to_seed("")
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Byte for byte what the separate Python implementation makes, for
    /// amounts from one lamport to the largest.
    #[test]
    fn transfers_match_the_separate_implementation() {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let sender = SolKeypair::from_seed_path(&seed(), &STANDARD_PATH).unwrap();
        let receiver = SolKeypair::from_seed_path(&seed(), &[44 | H, 501 | H, 1 | H, H]).unwrap();
        assert_eq!(sender.address().to_string(), v["sender"]);
        assert_eq!(receiver.address().to_string(), v["receiver"]);
        let blockhash: [u8; 32] = bs58::decode(v["blockhash"].as_str().unwrap())
            .into_vec()
            .unwrap()
            .try_into()
            .unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 4);
        for case in cases {
            let lamports: u64 = case["lamports"].as_str().unwrap().parse().unwrap();
            let t = Transfer::new(sender.address(), receiver.address(), lamports).unwrap();
            assert_eq!(
                t.message(&blockhash),
                hex(case["message"].as_str().unwrap())
            );
            let signed = t.sign(&sender, &blockhash).unwrap();
            assert_eq!(
                signed.signature.to_vec(),
                hex(case["signature"].as_str().unwrap())
            );
            assert_eq!(signed.bytes, hex(case["transaction"].as_str().unwrap()));
            assert_eq!(signed.id(), case["signature_base58"].as_str().unwrap());
            // And it verifies under the sender's key.
            let key = VerifyingKey::from_bytes(sender.address().as_bytes()).unwrap();
            key.verify(
                &t.message(&blockhash),
                &Signature::from_bytes(&signed.signature),
            )
            .unwrap();
        }
    }

    #[test]
    fn self_payments_zero_amounts_and_other_keys_are_refused() {
        let me = SolKeypair::from_seed(&seed());
        let other = SolKeypair::from_seed_path(&seed(), &[44 | H, 501 | H, 1 | H, H]).unwrap();
        assert_eq!(
            Transfer::new(me.address(), me.address(), 5),
            Err(TransferError::ToSelf)
        );
        assert_eq!(
            Transfer::new(me.address(), other.address(), 0),
            Err(TransferError::Zero)
        );
        let t = Transfer::new(me.address(), other.address(), 5).unwrap();
        assert_eq!(t.sign(&other, &[0; 32]), Err(TransferError::WrongKey));
    }

    #[test]
    fn compact_lengths_follow_solanas_encoding() {
        let enc = |n| {
            let mut v = Vec::new();
            shortvec(&mut v, n);
            v
        };
        assert_eq!(enc(0), [0]);
        assert_eq!(enc(127), [0x7f]);
        assert_eq!(enc(128), [0x80, 0x01]);
        assert_eq!(enc(16_384), [0x80, 0x80, 0x01]);
        assert_eq!(enc(u16::MAX), [0xff, 0xff, 0x03]);
    }
}
