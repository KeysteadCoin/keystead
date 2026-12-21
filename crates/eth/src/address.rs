//! Checking an Ethereum address before any money moves to it.
//!
//! An Ethereum address is 20 bytes written as `0x` and 40 hex digits.
//! EIP-55 adds a checksum in the letters' case: a mixed-case address whose
//! case doesn't match is refused (a typo). An all-lowercase or
//! all-uppercase address carries no checksum, so it is accepted with a
//! warning to check it; the send review and first-send warning do the rest.
//! Other chains' addresses each get their own reason (multi-asset-wallet.md: refuse
//! cross-chain sends), and the zero address, which no key controls and
//! where money is lost, is refused.

use std::fmt;

use sha3::{Digest, Keccak256};

/// An Ethereum address: 20 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EthAddress([u8; 20]);

impl EthAddress {
    pub fn from_bytes(bytes: [u8; 20]) -> Self {
        EthAddress(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

/// The EIP-55 form: `0x`, then each hex letter upper-case where the same
/// position of the Keccak-256 hash of the lower-case hex is 8 or more.
impl fmt::Display for EthAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lower = lower_hex(&self.0);
        let hash = Keccak256::digest(lower.as_bytes());
        let mut out = String::with_capacity(42);
        out.push_str("0x");
        for (i, ch) in lower.chars().enumerate() {
            let nibble = (hash[i / 2] >> (if i % 2 == 0 { 4 } else { 0 })) & 0x0f;
            if ch.is_ascii_alphabetic() && nibble >= 8 {
                out.push(ch.to_ascii_uppercase());
            } else {
                out.push(ch);
            }
        }
        f.write_str(&out)
    }
}

impl fmt::Debug for EthAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EthAddress({self})")
    }
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    s
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("this is a Keystead (KSTD) address, not an Ethereum address")]
    KeysteadAddress,
    #[error("this is a Bitcoin, Litecoin or Dogecoin address, not an Ethereum address")]
    BitcoinFamilyAddress,
    #[error("this is a Solana address, not an Ethereum address")]
    SolanaAddress,
    #[error(
        "this address's capital letters don't match its checksum: \
         it has a typo. Copy it again from where it came from"
    )]
    BadChecksum,
    #[error("this is Ethereum's zero address: no one can ever spend money sent to it")]
    ZeroAddress,
    #[error("not a valid Ethereum address (it should be 0x and 40 letters and digits)")]
    Invalid,
}

/// An address that parsed, with the warning the send review must show for
/// it, if any: the two travel together so the warning can't be dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedAddress {
    pub address: EthAddress,
    pub warning: Option<AddressWarning>,
}

/// Parses `text` as an Ethereum address. Whitespace around it is ignored;
/// anything else that is not exactly one address is refused.
pub fn parse_address(text: &str) -> Result<ParsedAddress, AddressError> {
    let text = text.trim();
    let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) else {
        // Bare hex is an Ethereum address missing its 0x: say so, rather
        // than letting it base58-decode as another chain's.
        if text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AddressError::Invalid);
        }
        return Err(other_chain(text).unwrap_or(AddressError::Invalid));
    };
    if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AddressError::Invalid);
    }
    let mut bytes = [0u8; 20];
    let digits = hex.as_bytes();
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = (nibble(digits[2 * i]) << 4) | nibble(digits[2 * i + 1]);
    }
    let address = EthAddress(bytes);
    if is_mixed_case(hex) && address.to_string()[2..] != *hex {
        return Err(AddressError::BadChecksum);
    }
    if bytes == [0u8; 20] {
        return Err(AddressError::ZeroAddress);
    }
    Ok(ParsedAddress {
        address,
        warning: no_checksum(hex).then_some(AddressWarning::NoChecksum),
    })
}

/// A valid hex digit's value; only called after `is_ascii_hexdigit`.
fn nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => b - b'A' + 10,
    }
}

fn is_mixed_case(hex: &str) -> bool {
    hex.bytes().any(|b| b.is_ascii_lowercase()) && hex.bytes().any(|b| b.is_ascii_uppercase())
}

/// A warning about an address that parses but can't be fully checked. The
/// send review shows it and asks the user to check before anything is
/// signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressWarning {
    #[error(
        "this address has no checksum (its letters are all one case), so a typo \
         can't be caught. Check every character: ETH sent to the wrong address \
         can't come back"
    )]
    NoChecksum,
}

/// Whether valid address digits `hex` carry no EIP-55 checksum: letters all
/// in one case. An address with no letters at all (about 1 in 10^8) has
/// nothing to check either way.
fn no_checksum(hex: &str) -> bool {
    hex.bytes().any(|b| b.is_ascii_alphabetic()) && !is_mixed_case(hex)
}

/// Another chain's address, for a clearer refusal: KSTD and bech32 by a full
/// decode with their checksum, base58 ones by their decoded length. Anything
/// without `0x` is refused either way; this only picks the reason.
fn other_chain(text: &str) -> Option<AddressError> {
    if keystead_consensus::Network::ALL
        .iter()
        .any(|n| keystead_common::address::decode(n.params().hrp, text).is_ok())
    {
        return Some(AddressError::KeysteadAddress);
    }
    if bech32::segwit::decode(text).is_ok() {
        return Some(AddressError::BitcoinFamilyAddress);
    }
    if text.len() > 44 {
        return None;
    }
    let mut bytes = [0u8; 32];
    match bs58::decode(text).onto(&mut bytes) {
        // A legacy Bitcoin, Litecoin or Dogecoin address: version, 20-byte
        // hash, 4-byte checksum.
        Ok(25) if text.len() >= 26 => Some(AddressError::BitcoinFamilyAddress),
        Ok(32) if text.len() >= 32 => Some(AddressError::SolanaAddress),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EIP-55's own examples.
    const EIP55: [&str; 8] = [
        "0x52908400098527886E0F7030069857D2E4169EE7",
        "0x8617E340B3D01FA5F11F306F4090FD50E238070D",
        "0xde709f2102306220921060314715629080e2fb77",
        "0x27b1fdb04752bbc536007a920d24acb045561c26",
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
        "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
        "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
    ];

    #[test]
    fn eip55_examples_round_trip() {
        for a in EIP55 {
            let parsed = parse_address(&format!("  {a}\n")).unwrap().address;
            assert_eq!(parsed.to_string(), a);
            // The same address in one case parses to the same bytes.
            assert_eq!(parse_address(&a.to_lowercase()).unwrap().address, parsed);
            let upper = format!("0x{}", a[2..].to_uppercase());
            assert_eq!(parse_address(&upper).unwrap().address, parsed);
        }
    }

    #[test]
    fn a_wrong_case_is_a_typo() {
        // Flip the case of one letter of each mixed-case example.
        for a in &EIP55[4..] {
            let i = a[2..].find(|c: char| c.is_ascii_alphabetic()).unwrap() + 2;
            let mut chars: Vec<char> = a.chars().collect();
            chars[i] = if chars[i].is_ascii_uppercase() {
                chars[i].to_ascii_lowercase()
            } else {
                chars[i].to_ascii_uppercase()
            };
            let typo: String = chars.into_iter().collect();
            assert_eq!(
                parse_address(&typo),
                Err(AddressError::BadChecksum),
                "{typo}"
            );
        }
    }

    #[test]
    fn one_case_addresses_warn_and_checksummed_ones_dont() {
        let warning = |text: &str| parse_address(text).unwrap().warning;
        assert_eq!(warning(EIP55[4]), None);
        assert_eq!(
            warning(&EIP55[4].to_lowercase()),
            Some(AddressWarning::NoChecksum)
        );
        assert_eq!(warning(EIP55[0]), Some(AddressWarning::NoChecksum));
        // No letters: nothing to check, nothing to warn about.
        assert_eq!(warning("0x1234567890123456789012345678901234567890"), None);
    }

    #[test]
    fn other_chains_typos_and_the_zero_address_are_refused() {
        for network in keystead_consensus::Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(parse_address(&kstd), Err(AddressError::KeysteadAddress));
        }
        for btc in [
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh",
            "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
            "DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L",
        ] {
            assert_eq!(
                parse_address(btc),
                Err(AddressError::BitcoinFamilyAddress),
                "{btc}"
            );
        }
        assert_eq!(
            parse_address("HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk"),
            Err(AddressError::SolanaAddress)
        );
        assert_eq!(
            parse_address("0x0000000000000000000000000000000000000000"),
            Err(AddressError::ZeroAddress)
        );
        for bad in [
            "",
            "0x",
            // No 0x.
            "5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
            // No 0x, and also 32 bytes of base58 (no 0 digit, leading 1s):
            // not called a Solana address.
            "111111119fA9fA9fA9fA9fA9fA9fA9fA9fA9fA9f",
            "11111111119fA9fA9fA9fA9fA9fA9fA9fA9fA9fA",
            // One digit short, one too many.
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAe",
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed0",
            // Not hex.
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAeg",
            "0x+aAeb6053F3E94C9b9A09f33669435E7Ef1BeAe",
            &format!("{} {}", EIP55[4], EIP55[5]),
        ] {
            assert_eq!(parse_address(bad), Err(AddressError::Invalid), "{bad}");
        }
    }
}
