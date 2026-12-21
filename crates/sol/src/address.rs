//! Checking a Solana address before any money moves to it.
//!
//! A Solana address is an ed25519 public key (32 bytes) written in base58,
//! with **no checksum**: a mistyped address usually still decodes to some
//! valid 32 bytes, so the send screen's review and first-send warning
//! matter more than on Bitcoin. What can be checked here:
//! - exactly 32 bytes of valid base58, nothing else around it;
//! - not another chain's address (Keystead, Bitcoin, Litecoin, Ethereum
//!   each get their own reason, multi-asset-wallet.md: refuse cross-chain sends);
//! - whether it is a point on the curve. An ordinary wallet's address
//!   always is; one that isn't belongs to a program (or is a typo), and the
//!   app says so before sending.

use std::fmt;

use ed25519_dalek::VerifyingKey;

/// A Solana address: 32 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SolAddress([u8; 32]);

impl SolAddress {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        SolAddress(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// An ordinary wallet's address: a point on the ed25519 curve. `false`
    /// for a program-derived address, which no key controls; sending SOL
    /// to one is allowed but is rarely meant from a wallet.
    pub fn is_on_curve(&self) -> bool {
        VerifyingKey::from_bytes(&self.0).is_ok()
    }
}

impl fmt::Display for SolAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&bs58::encode(self.0).into_string())
    }
}

impl fmt::Debug for SolAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SolAddress({self})")
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("this is a Keystead (KSTD) address, not a Solana address")]
    KeysteadAddress,
    #[error("this is a Bitcoin, Litecoin or Dogecoin address, not a Solana address")]
    BitcoinOrLitecoinAddress,
    #[error("this is an Ethereum address, not a Solana address")]
    EthereumAddress,
    #[error("not a valid Solana address (wrong characters or length)")]
    Invalid,
}

/// Parses `text` as a Solana address. Whitespace around it is ignored;
/// anything else that is not exactly one address is refused.
pub fn parse_address(text: &str) -> Result<SolAddress, AddressError> {
    let text = text.trim();
    if is_keystead_address(text) {
        return Err(AddressError::KeysteadAddress);
    }
    if text.to_ascii_lowercase().starts_with("0x") {
        return Err(AddressError::EthereumAddress);
    }
    // Bech32 Bitcoin and Litecoin addresses decode as base58 too. They are
    // told apart by a full bech32 decode, checksum included, with a known
    // prefix: never by the prefix alone, which about 1 real Solana address
    // in 25,600 starts with (`Bc1…`; separate review, S1).
    if is_bitcoin_family_bech32(text) {
        return Err(AddressError::BitcoinOrLitecoinAddress);
    }
    // A Solana address is 32 to 44 base58 characters. Longer input is
    // refused before decoding; a legacy Bitcoin-family address (25 bytes,
    // 26 to 35 characters) gets its own reason.
    if text.len() > 44 {
        return Err(AddressError::Invalid);
    }
    let mut bytes = [0u8; 32];
    match bs58::decode(text).onto(&mut bytes) {
        Ok(32) if text.len() >= 32 => Ok(SolAddress(bytes)),
        Ok(25) => Err(AddressError::BitcoinOrLitecoinAddress),
        _ => Err(AddressError::Invalid),
    }
}

/// A warning about an address that parses as Solana's but likely isn't
/// meant to be. The send review shows it and asks the user to check before
/// anything is signed (ADR 0093, pentest P-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressWarning {
    #[error(
        "this looks like a Bitcoin or Litecoin address with a typo, not a Solana address. \
         Check it: SOL sent to the wrong address can't come back"
    )]
    LooksLikeBitcoin,
}

/// Whether `text`, already valid as a Solana address, starts like a
/// Bitcoin or Litecoin bech32 address (`bc1`, `tb1`, `bcrt1`, `ltc1`,
/// `tltc1`, `rltc1`, in any case): most likely one that failed its
/// checksum (a typo, or a stray character pasted with it). Any case and any
/// characters after the prefix, so a typo that adds a non-bech32 character
/// or slips a letter's case is caught too (review of ADR 0093). About 1 real
/// Solana address in 25,600 starts so (`Bc1…`): it gets the warning to
/// check, never a refusal (S1 review).
pub fn address_warning(text: &str) -> Option<AddressWarning> {
    let lower = text.trim().to_ascii_lowercase();
    ["bc1", "tb1", "bcrt1", "ltc1", "tltc1", "rltc1"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        .then_some(AddressWarning::LooksLikeBitcoin)
}

/// A bech32 or bech32m address of Bitcoin's or Litecoin's, valid checksum.
fn is_bitcoin_family_bech32(text: &str) -> bool {
    match bech32::segwit::decode(text) {
        Ok((hrp, _, _)) => {
            ["bc", "tb", "bcrt", "ltc", "tltc", "rltc"].contains(&hrp.to_lowercase().as_str())
        }
        Err(_) => false,
    }
}

fn is_keystead_address(text: &str) -> bool {
    keystead_consensus::Network::ALL
        .iter()
        .any(|n| keystead_common::address::decode(n.params().hrp, text).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test phrase's standard address (tests/vectors/sol_slip10.json).
    const GOOD: &str = "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk";

    #[test]
    fn a_wallet_address_round_trips_and_is_on_the_curve() {
        let a = parse_address(&format!("  {GOOD}\n")).unwrap();
        assert_eq!(a.to_string(), GOOD);
        assert!(a.is_on_curve());
        // A program-derived address is not on the curve. Find such bytes:
        // many 32-byte strings aren't valid points.
        let off = (0u8..=255)
            .map(|b| SolAddress::from_bytes([b; 32]))
            .find(|a| !a.is_on_curve())
            .unwrap();
        assert_eq!(parse_address(&off.to_string()), Ok(off));
        assert!(!off.is_on_curve());
    }

    #[test]
    fn other_chains_and_typos_are_refused() {
        for network in keystead_consensus::Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(parse_address(&kstd), Err(AddressError::KeysteadAddress));
        }
        for btc in [
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "BC1QCR8TE4KR609GCAWUTMRZA0J4XV80JY8Z306FYU",
            "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh",
            "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
            // Any 25-byte base58 string under 32 characters: 25 zero bytes.
            &"1".repeat(25),
        ] {
            assert_eq!(
                parse_address(btc),
                Err(AddressError::BitcoinOrLitecoinAddress),
                "{btc}"
            );
        }
        assert_eq!(
            parse_address("0x52908400098527886E0F7030069857D2E4169EE7"),
            Err(AddressError::EthereumAddress)
        );
        for bad in [
            "",
            // A character outside base58 (0, O, I, l).
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpq0",
            // One character too many.
            &format!("{GOOD}k"),
            &format!("{GOOD} {GOOD}"),
            // In the length range but decoding to fewer than 32 bytes.
            &"2".repeat(32),
            // In the length range but more than 32 bytes.
            &"z".repeat(44),
        ] {
            assert_eq!(parse_address(bad), Err(AddressError::Invalid), "{bad}");
        }
    }

    /// About 1 Solana address in 25,600 starts with `bc1` in some case
    /// (`Bc1…`): it must still be accepted, since only a full bech32 decode
    /// with a valid checksum marks a Bitcoin address (separate review, S1).
    #[test]
    fn a_solana_address_starting_like_bitcoin_is_accepted() {
        // A small xorshift: deterministic, so the test always finds the
        // same address.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let found = (0..5_000_000)
            .map(|_| {
                let mut bytes = [0u8; 32];
                for chunk in bytes.chunks_mut(8) {
                    chunk.copy_from_slice(&next().to_le_bytes());
                }
                SolAddress::from_bytes(bytes)
            })
            .find(|a| a.to_string().to_ascii_lowercase().starts_with("bc1"))
            .expect("one in about 25,600 starts so");
        let text = found.to_string();
        assert_eq!(parse_address(&text), Ok(found), "{text}");
    }

    /// ADR 0093 (pentest P-4): validated only as Solana, but a Bitcoin
    /// or Litecoin address with a typo is warned about.
    #[test]
    fn a_mistyped_bitcoin_address_is_warned_about() {
        for typo in [
            "bc1q3p3yn39ah5e67wq3gtmza8vjn3d6nuq4dfnn544",
            "BC1Q3P3YN39AH5E67WQ3GTMZA8VJN3D6NUQ4DFNN544",
        ] {
            assert!(parse_address(typo).is_ok(), "{typo}");
            assert_eq!(
                address_warning(typo),
                Some(AddressWarning::LooksLikeBitcoin)
            );
        }
        assert_eq!(address_warning(GOOD), None);
        // A case slip is a typo too: warned about, still accepted.
        assert_eq!(
            address_warning("Bc1q3p3yn39ah5e67wq3gtmza8vjn3d6nuq4dfnn544"),
            Some(AddressWarning::LooksLikeBitcoin)
        );
    }

    /// No checksum: dropping a character of a real address still gives a
    /// valid address, just someone else's. Nothing here can catch that, so
    /// the send screen's review and first-send warning must (ADR 0091).
    #[test]
    fn a_typo_can_still_be_a_valid_address() {
        let short = &GOOD[..GOOD.len() - 1];
        let parsed = parse_address(short).unwrap();
        assert_ne!(parsed, parse_address(GOOD).unwrap());
    }
}
