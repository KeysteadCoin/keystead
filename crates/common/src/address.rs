//! Human-readable addresses: Bech32m over `version || 32-byte lock hash`.
//!
//! The prefix (HRP) names the network, so a mainnet address pasted into a
//! testnet wallet fails to decode instead of sending funds nowhere.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, Hrp};

/// The only address version defined so far: a 32-byte lock hash.
pub const ADDRESS_VERSION: u8 = 0;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("not a valid Keystead address (bad characters or checksum)")]
    Malformed,
    #[error("address is for a different network (expected prefix `{expected}`)")]
    WrongNetwork { expected: String },
    #[error("unsupported address version {0}")]
    UnsupportedVersion(u8),
    #[error("address payload has the wrong length")]
    WrongLength,
    #[error("invalid network prefix")]
    InvalidHrp,
}

pub fn encode(hrp: &str, lock_hash: &[u8; 32]) -> Result<String, AddressError> {
    let hrp = Hrp::parse(hrp).map_err(|_| AddressError::InvalidHrp)?;
    let mut payload = Vec::with_capacity(33);
    payload.push(ADDRESS_VERSION);
    payload.extend_from_slice(lock_hash);
    bech32::encode::<Bech32m>(hrp, &payload).map_err(|_| AddressError::Malformed)
}

pub fn decode(expected_hrp: &str, address: &str) -> Result<[u8; 32], AddressError> {
    let expected = Hrp::parse(expected_hrp).map_err(|_| AddressError::InvalidHrp)?;
    let checked = CheckedHrpstring::new::<Bech32m>(address).map_err(|_| AddressError::Malformed)?;
    if checked.hrp() != expected {
        return Err(AddressError::WrongNetwork {
            expected: expected_hrp.to_string(),
        });
    }
    let payload: Vec<u8> = checked.byte_iter().collect();
    let (version, body) = payload.split_first().ok_or(AddressError::WrongLength)?;
    if *version != ADDRESS_VERSION {
        return Err(AddressError::UnsupportedVersion(*version));
    }
    <[u8; 32]>::try_from(body).map_err(|_| AddressError::WrongLength)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let hash = [7u8; 32];
        let addr = encode("kstd", &hash).unwrap();
        assert!(addr.starts_with("kstd1"));
        assert_eq!(decode("kstd", &addr), Ok(hash));
    }

    #[test]
    fn rejects_other_network() {
        let addr = encode("tkstd", &[7u8; 32]).unwrap();
        assert_eq!(
            decode("kstd", &addr),
            Err(AddressError::WrongNetwork {
                expected: "kstd".into()
            })
        );
    }

    #[test]
    fn rejects_typos() {
        let mut addr = encode("kstd", &[7u8; 32]).unwrap();
        let last = addr.pop().unwrap();
        addr.push(if last == 'q' { 'p' } else { 'q' });
        assert_eq!(decode("kstd", &addr), Err(AddressError::Malformed));
    }
}
