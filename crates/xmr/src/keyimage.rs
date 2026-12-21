//! A received output's key image (ADR 0059 #7, third approved step; XMR
//! stage 2): `KI = x·Hp(P)`, where `P` is the output's one-time key and
//! `x = b + key_offset` its private key.
//!
//! monero-oxide 0.2.0 has no public key-image function, so this composes
//! two audited libraries and nothing of our own: `Hp` is monero-oxide's
//! public `Point::biased_hash` (Monero's `hash_to_ec`), the multiplications
//! are curve25519-dalek's. Before a key image is made, `x·G` must equal `P`:
//! an output whose key isn't the wallet's own (a wrong offset, or a
//! malformed output) gets none. Pinned by Monero's own `generate_key_image`
//! vectors (`tests/vectors/xmr_key_image.json`). Replaced by a library
//! function once monero-oxide publishes one.
//!
//! Only public APIs cross between the two libraries: points and scalars go
//! through their 32-byte encodings.

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use monero_ed25519::Point as MoneroPoint;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyImageError {
    /// `x·G` isn't the output's key: not this wallet's, or malformed.
    #[error("this output's key isn't this wallet's")]
    NotOurs,
    /// A key or point that isn't a valid encoding.
    #[error("an invalid key")]
    Invalid,
}

/// `secret·Hp(public)`, once `secret·G == public` is checked: Monero's
/// `generate_key_image(public, secret)`.
pub(crate) fn key_image(secret: &Scalar, public: &[u8; 32]) -> Result<[u8; 32], KeyImageError> {
    if EdwardsPoint::mul_base(secret).compress().to_bytes() != *public {
        return Err(KeyImageError::NotOurs);
    }
    let hp = MoneroPoint::biased_hash(*public).compress().to_bytes();
    let hp = CompressedEdwardsY(hp)
        .decompress()
        .ok_or(KeyImageError::Invalid)?;
    Ok((hp * secret).compress().to_bytes())
}

/// The private key of an output paid to the wallet: `b + key_offset`, the
/// offset as monero-oxide gives it (its 32-byte canonical encoding).
pub(crate) fn output_secret(
    spend: &Scalar,
    key_offset: &[u8; 32],
) -> Result<Zeroizing<Scalar>, KeyImageError> {
    let offset = Zeroizing::new(
        Option::<Scalar>::from(Scalar::from_canonical_bytes(*key_offset))
            .ok_or(KeyImageError::Invalid)?,
    );
    Ok(Zeroizing::new(spend + *offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex_text: &str) -> [u8; 32] {
        hex::decode(hex_text).unwrap().try_into().unwrap()
    }

    /// All 256 of Monero's own `generate_key_image` cases.
    #[test]
    fn matches_monero_s_own_vectors() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/xmr_key_image.json"))
                .unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 256);
        for case in cases {
            let secret = Option::<Scalar>::from(Scalar::from_canonical_bytes(bytes(
                case["secret"].as_str().unwrap(),
            )))
            .unwrap();
            let public = bytes(case["public"].as_str().unwrap());
            assert_eq!(
                hex::encode(key_image(&secret, &public).unwrap()),
                case["key_image"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn a_key_that_isn_t_ours_gets_no_image() {
        let secret = Scalar::from(7u64);
        let other = EdwardsPoint::mul_base(&Scalar::from(8u64))
            .compress()
            .to_bytes();
        assert_eq!(key_image(&secret, &other), Err(KeyImageError::NotOurs));
        // An offset that isn't a canonical scalar.
        assert_eq!(
            output_secret(&secret, &[0xff; 32]).map(|_| ()),
            Err(KeyImageError::Invalid)
        );
        let x = output_secret(&secret, &Scalar::from(5u64).to_bytes()).unwrap();
        assert_eq!(*x, Scalar::from(12u64));
    }
}
