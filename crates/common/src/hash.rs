use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::codec::{Decode, DecodeError, Encode, Reader};

/// A 32-byte hash. Displayed as plain hex; when compared against a PoW target
/// the bytes are read as a big-endian integer, so leading zeros show first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Hash256(pub [u8; 32]);

impl Hash256 {
    pub const ZERO: Hash256 = Hash256([0u8; 32]);

    pub fn sha256(data: &[u8]) -> Self {
        Hash256(Sha256::digest(data).into())
    }

    /// Double SHA-256.
    pub fn sha256d(data: &[u8]) -> Self {
        Hash256(Sha256::digest(Sha256::digest(data)).into())
    }

    /// Domain-separated hash in the BIP-340 style:
    /// `SHA256(SHA256(tag) || SHA256(tag) || data)`. A hash made under one tag
    /// can never be replayed as a hash under another.
    pub fn tagged(tag: &str, data: &[u8]) -> Self {
        let tag_hash = Sha256::digest(tag.as_bytes());
        let mut h = Sha256::new();
        h.update(tag_hash);
        h.update(tag_hash);
        h.update(data);
        Hash256(h.finalize().into())
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn is_zero(&self) -> bool {
        self.0 == [0u8; 32]
    }
}

impl fmt::Display for Hash256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for Hash256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash256({self})")
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("expected 64 hex characters")]
pub struct ParseHashError;

impl FromStr for Hash256 {
    type Err = ParseHashError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut out = [0u8; 32];
        hex::decode_to_slice(s, &mut out).map_err(|_| ParseHashError)?;
        Ok(Hash256(out))
    }
}

impl Encode for Hash256 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

impl Decode for Hash256 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Hash256(r.array()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_answers() {
        assert_eq!(
            Hash256::sha256(b"abc").to_string(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            Hash256::sha256d(b"hello").to_string(),
            "9595c9df90075148eb06860365df33584b75bff782a510c6cd4883a419833d50"
        );
    }

    #[test]
    fn tags_separate_domains() {
        assert_ne!(Hash256::tagged("a", b"x"), Hash256::tagged("b", b"x"));
        assert_ne!(Hash256::tagged("a", b"x"), Hash256::sha256(b"x"));
    }

    #[test]
    fn hex_round_trip() {
        let h = Hash256::sha256(b"abc");
        assert_eq!(h.to_string().parse::<Hash256>(), Ok(h));
        assert_eq!("zz".parse::<Hash256>(), Err(ParseHashError));
    }
}
