//! The launch beacon (ADR 0126): mainnet's block 1 must carry the drand
//! quicknet signature for the round that falls at the genesis time, so no
//! chain can be mined before then. Genesis is public days before launch;
//! without this, a private chain stamped just after the genesis time and
//! released at it would take every early block and leave each lane's
//! difficulty far above what honest miners can meet (the pre-mine
//! simulation of 2026-12-20).
//!
//! drand quicknet (League of Entropy): scheme `bls-unchained-g1-rfc9380`,
//! signatures on G1 (48 bytes), the group key on G2 (96 bytes), the message
//! SHA-256 of the round number (u64, big-endian), RFC 9380 hash-to-curve.
//! Verified with blst's `min_sig`, the same audited library finality uses
//! (`min_pk`). The check is the signature alone: deterministic and offline,
//! with no network access and no clock.

use blst::min_sig::{PublicKey, Signature};
use blst::BLST_ERROR;
use keystead_common::Hash256;

/// quicknet's domain separation tag (RFC 9380; drand's `bls-unchained-g1-rfc9380`).
pub const QUICKNET_DST: &[u8] = b"BLS_SIG_BLS12381G1_XMD:SHA-256_SSWU_RO_NUL_";
/// A quicknet signature, compressed G1.
pub const SIGNATURE_LEN: usize = 48;

/// A drand round a network's block 1 must carry the signature of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchBeacon {
    /// The drand chain's hash (what its HTTP API is addressed by).
    pub chain_hash: [u8; 32],
    /// The drand chain's group public key, compressed G2.
    pub public_key: [u8; 96],
    /// The drand chain's genesis time and period, in seconds: round `r`
    /// is published at `genesis + (r - 1) × period`.
    pub drand_genesis: u64,
    pub period: u64,
    /// The round whose signature block 1 carries.
    pub round: u64,
}

impl LaunchBeacon {
    /// When [`LaunchBeacon::round`] is published (Unix seconds).
    pub fn round_time(&self) -> u64 {
        self.drand_genesis
            .saturating_add(self.round.saturating_sub(1).saturating_mul(self.period))
    }

    /// Whether `signature` is this round's signature from this drand chain.
    pub fn verify(&self, signature: &[u8]) -> bool {
        if signature.len() != SIGNATURE_LEN {
            return false;
        }
        let Ok(key) = PublicKey::from_bytes(&self.public_key) else {
            return false;
        };
        let Ok(sig) = Signature::from_bytes(signature) else {
            return false;
        };
        let message = Hash256::sha256(&self.round.to_be_bytes());
        sig.verify(true, message.as_bytes(), QUICKNET_DST, &[], &key, true)
            == BLST_ERROR::BLST_SUCCESS
    }
}

/// drand quicknet, as published at `https://api.drand.sh/<chain hash>/info`
/// (checked 2026-12-20).
pub const QUICKNET_CHAIN_HASH: [u8; 32] =
    hex_bytes("52db9ba70e0cc0f6eaf7803dd07447a1f5477735fd3f661792ba94600c84e971");
pub const QUICKNET_PUBLIC_KEY: [u8; 96] = hex_bytes(
    "83cf0f2896adee7eb8b5f01fcad3912212c437e0073e911fb90022d3e760183c\
     8c4b450b6a0a6c3ac6a5776a2d1064510d1fec758c921cc22b0e17e63aaf4bcb\
     5ed66304de9cf809bd274ca73bab4af5a6e9c76a4bc09e76eae8991ef5ece45a",
);
pub const QUICKNET_GENESIS: u64 = 1_692_803_367;
pub const QUICKNET_PERIOD: u64 = 3;

/// Mainnet's: quicknet round 35109412, published at 1798131600 =
/// 2026-12-24 17:00:00 UTC, mainnet's genesis time (owner, 2026-12-20).
pub const MAINNET_LAUNCH_BEACON: LaunchBeacon = LaunchBeacon {
    chain_hash: QUICKNET_CHAIN_HASH,
    public_key: QUICKNET_PUBLIC_KEY,
    drand_genesis: QUICKNET_GENESIS,
    period: QUICKNET_PERIOD,
    round: 35_109_412,
};

/// `N` bytes from `2 × N` hex digits (lower case), at compile time.
const fn hex_bytes<const N: usize>(s: &str) -> [u8; N] {
    let bytes = s.as_bytes();
    assert!(bytes.len() == 2 * N, "hex_bytes: wrong length");
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = (digit(bytes[2 * i]) << 4) | digit(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

const fn digit(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("hex_bytes: not a lower-case hex digit"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real quicknet round, as drand published it (round 1000): verified
    /// against the hard-coded key, and drand's randomness is SHA-256 of it.
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";

    fn quicknet(round: u64) -> LaunchBeacon {
        LaunchBeacon {
            round,
            ..MAINNET_LAUNCH_BEACON
        }
    }

    #[test]
    fn a_real_quicknet_round_verifies_and_nothing_else_does() {
        let sig = hex::decode(ROUND_1000).unwrap();
        assert!(quicknet(1000).verify(&sig));
        assert_eq!(
            Hash256::sha256(&sig).to_string(),
            "fe290beca10872ef2fb164d2aa4442de4566183ec51c56ff3cd603d930e54fdd"
        );
        // Another round, a changed byte, a wrong length, garbage.
        assert!(!quicknet(1001).verify(&sig));
        assert!(!quicknet(999).verify(&sig));
        let mut changed = sig.clone();
        changed[47] ^= 1;
        assert!(!quicknet(1000).verify(&changed));
        assert!(!quicknet(1000).verify(&sig[..47]));
        assert!(!quicknet(1000).verify(&[sig.clone(), vec![0]].concat()));
        assert!(!quicknet(1000).verify(&[0u8; 48]));
        // Another drand chain's key never verifies quicknet's signature.
        let mut other = quicknet(1000);
        other.public_key[95] ^= 1;
        assert!(!other.verify(&sig));
    }

    #[test]
    fn the_mainnet_round_falls_exactly_at_genesis() {
        assert_eq!(MAINNET_LAUNCH_BEACON.round_time(), 1_798_131_600);
        assert_eq!(quicknet(1).round_time(), QUICKNET_GENESIS);
        assert_eq!(quicknet(2).round_time(), QUICKNET_GENESIS + 3);
    }
}
