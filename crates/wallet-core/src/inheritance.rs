//! Inheritance plans (ADR 0051, on the policies of ADR 0050).
//!
//! A plan is two branches: this wallet's plan key, any time, and the heir's
//! key once a coin has sat unmoved for `after` blocks. While a plan is on,
//! the wallet's receive and change addresses are the plan's address.
//!
//! Three small formats live here:
//! - **Plan notes:** the plan's details, encrypted under a key from the
//!   recovery seed and carried in a data output of the transaction that
//!   starts (or ends) the plan, so restoring from the recovery phrase finds
//!   the plan again. ChaCha20-Poly1305 from RustCrypto; only this wallet can
//!   make or read one, so a note can't be forged into the wallet.
//! - **Heir codes:** what an heir gives the owner: one public key, and
//!   which of the heir's keys it is. Bech32m, so a typo is caught.
//! - **Claim codes:** what the letter gives the heir: the owner's plan key,
//!   the wait, and where to start looking. Public information: it can't
//!   move coins, but whoever holds it can see the plan's balance.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, Hrp};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use keystead_consensus::{Network, Params, SpendCondition};
use zeroize::Zeroizing;

use crate::keys::KeyError;

/// Format version of notes and codes.
const VERSION: u8 = 1;
const NOTE_NONCE: usize = 12;
const NOTE_PLAIN: usize = 1 + 1 + 4 + 33 + 4 + 4 + 4;
/// Nonce, ciphertext and tag: inside a data output's 80 bytes.
pub const NOTE_BYTES: usize = NOTE_NONCE + NOTE_PLAIN + 16;
const NOTE_AAD: &[u8] = b"keystead/plan-note/v1";
// A note always fits a data output.
const _: () = assert!(NOTE_BYTES <= keystead_consensus::tx::MAX_DATA_BYTES);

/// Blocks in a day at the 60-second target.
pub const BLOCKS_PER_DAY: u32 = 1_440;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CodeError {
    #[error("that code isn't complete or has a typo")]
    Malformed,
    #[error("that code is for a different network")]
    WrongNetwork,
    #[error("that code is from a newer version of Keystead")]
    UnknownVersion,
}

/// What a plan note says. `active: false` marks the plan ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanNote {
    pub plan: u32,
    pub active: bool,
    pub heir: [u8; 33],
    pub heir_index: u32,
    pub after: u32,
    /// The owner's synced height when the plan was made: where an heir's
    /// wallet starts looking.
    pub from_height: u32,
}

impl PlanNote {
    fn plain(&self) -> Zeroizing<[u8; NOTE_PLAIN]> {
        let mut out = Zeroizing::new([0u8; NOTE_PLAIN]);
        out[0] = VERSION;
        out[1] = u8::from(self.active);
        out[2..6].copy_from_slice(&self.plan.to_le_bytes());
        out[6..39].copy_from_slice(&self.heir);
        out[39..43].copy_from_slice(&self.heir_index.to_le_bytes());
        out[43..47].copy_from_slice(&self.after.to_le_bytes());
        out[47..51].copy_from_slice(&self.from_height.to_le_bytes());
        out
    }

    fn from_plain(p: &[u8]) -> Option<Self> {
        if p.len() != NOTE_PLAIN || p[0] != VERSION || p[1] > 1 {
            return None;
        }
        let u32_at = |i: usize| p.get(i..i + 4)?.try_into().ok().map(u32::from_le_bytes);
        Some(PlanNote {
            plan: u32_at(2)?,
            active: p[1] == 1,
            heir: p[6..39].try_into().ok()?,
            heir_index: u32_at(39)?,
            after: u32_at(43)?,
            from_height: u32_at(47)?,
        })
    }

    /// Encrypts the note under `key` with a fresh random nonce.
    pub fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        let mut nonce = [0u8; NOTE_NONCE];
        getrandom::getrandom(&mut nonce).map_err(|_| KeyError::Rng)?;
        let sealed = ChaCha20Poly1305::new(key.into())
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: self.plain().as_ref(),
                    aad: NOTE_AAD,
                },
            )
            // Encryption of a short buffer cannot fail.
            .map_err(|_| KeyError::Rng)?;
        let mut out = nonce.to_vec();
        out.extend(sealed);
        Ok(out)
    }

    /// The note in `bytes`, if it is one this key made; `None` for any
    /// other data (most data outputs are someone else's).
    pub fn open(key: &[u8; 32], bytes: &[u8]) -> Option<Self> {
        if bytes.len() != NOTE_BYTES {
            return None;
        }
        let (nonce, sealed) = bytes.split_at(NOTE_NONCE);
        let plain = Zeroizing::new(
            ChaCha20Poly1305::new(key.into())
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: sealed,
                        aad: NOTE_AAD,
                    },
                )
                .ok()?,
        );
        Self::from_plain(&plain)
    }
}

/// An heir's key, as the heir shares it with the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeirCode {
    pub key: [u8; 33],
    pub index: u32,
}

/// The letter's code: what the heir's wallet needs to find and claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimCode {
    pub owner: [u8; 33],
    pub heir_index: u32,
    pub after: u32,
    pub from_height: u32,
}

fn hrp(params: &Params, kind: &str) -> Result<Hrp, CodeError> {
    Hrp::parse(&format!("{}{kind}", params.hrp)).map_err(|_| CodeError::Malformed)
}

fn encode(params: &Params, kind: &str, body: &[u8]) -> Result<String, CodeError> {
    let mut payload = vec![VERSION];
    payload.extend_from_slice(body);
    bech32::encode::<Bech32m>(hrp(params, kind)?, &payload).map_err(|_| CodeError::Malformed)
}

fn decode(params: &Params, kind: &str, code: &str, len: usize) -> Result<Vec<u8>, CodeError> {
    let checked =
        CheckedHrpstring::new::<Bech32m>(code.trim_ascii()).map_err(|_| CodeError::Malformed)?;
    if checked.hrp() != hrp(params, kind)? {
        // Another network's code of the same kind, or another kind.
        let other = [Network::Mainnet, Network::Testnet, Network::Regtest]
            .iter()
            .any(|n| hrp(n.params(), kind).is_ok_and(|h| h == checked.hrp()));
        return Err(if other {
            CodeError::WrongNetwork
        } else {
            CodeError::Malformed
        });
    }
    let payload: Vec<u8> = checked.byte_iter().collect();
    let (version, body) = payload.split_first().ok_or(CodeError::Malformed)?;
    if *version != VERSION {
        return Err(CodeError::UnknownVersion);
    }
    if body.len() != len {
        return Err(CodeError::Malformed);
    }
    Ok(body.to_vec())
}

/// A public key must be a valid compressed point, or no policy can use it.
fn checked_key(bytes: &[u8]) -> Result<[u8; 33], CodeError> {
    let key: [u8; 33] = bytes.try_into().map_err(|_| CodeError::Malformed)?;
    SpendCondition::single(key)
        .check()
        .map_err(|_| CodeError::Malformed)?;
    Ok(key)
}

impl HeirCode {
    pub fn encode(&self, params: &Params) -> Result<String, CodeError> {
        let mut body = self.key.to_vec();
        body.extend_from_slice(&self.index.to_le_bytes());
        encode(params, "heir", &body)
    }

    pub fn decode(params: &Params, code: &str) -> Result<Self, CodeError> {
        let body = decode(params, "heir", code, 37)?;
        Ok(HeirCode {
            key: checked_key(&body[..33])?,
            index: u32::from_le_bytes(body[33..37].try_into().map_err(|_| CodeError::Malformed)?),
        })
    }
}

impl ClaimCode {
    pub fn encode(&self, params: &Params) -> Result<String, CodeError> {
        let mut body = self.owner.to_vec();
        body.extend_from_slice(&self.heir_index.to_le_bytes());
        body.extend_from_slice(&self.after.to_le_bytes());
        body.extend_from_slice(&self.from_height.to_le_bytes());
        encode(params, "claim", &body)
    }

    pub fn decode(params: &Params, code: &str) -> Result<Self, CodeError> {
        let body = decode(params, "claim", code, 45)?;
        let u32_at = |i: usize| {
            body[i..i + 4]
                .try_into()
                .map(u32::from_le_bytes)
                .map_err(|_| CodeError::Malformed)
        };
        Ok(ClaimCode {
            owner: checked_key(&body[..33])?,
            heir_index: u32_at(33)?,
            after: u32_at(37)?,
            from_height: u32_at(41)?,
        })
    }
}

/// The shortest wait a plan may have. It must be well over the unbonding
/// delay, so an owner who is alive always gets to take back coins the heir
/// unstakes first (ADR 0050 decision 7). 90 days on the real networks;
/// regtest uses a short one so tests can reach it.
pub fn min_wait(params: &Params) -> u32 {
    let floor = u32::try_from(params.unbonding_delay.saturating_mul(2)).unwrap_or(u32::MAX);
    match params.network {
        Network::Regtest => floor,
        _ => floor.max(90 * BLOCKS_PER_DAY),
    }
}

/// How long before the heir could claim the wallet starts reminding the
/// owner: 30 days on the real networks, a third of the wait on regtest.
pub fn reminder_window(params: &Params, after: u32) -> u32 {
    match params.network {
        Network::Regtest => after / 3,
        _ => 30 * BLOCKS_PER_DAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::SecretKey;

    fn note() -> PlanNote {
        PlanNote {
            plan: 2,
            active: true,
            heir: SecretKey::from_bytes(&[3; 32]).unwrap().public_key(),
            heir_index: 7,
            after: 525_600,
            from_height: 1_234,
        }
    }

    #[test]
    fn notes_open_only_with_their_key_and_fit_a_data_output() {
        let key = [9u8; 32];
        let sealed = note().seal(&key).unwrap();
        assert_eq!(sealed.len(), NOTE_BYTES);
        assert_eq!(PlanNote::open(&key, &sealed), Some(note()));
        // Fresh nonce each time: two seals of one note differ.
        assert_ne!(note().seal(&key).unwrap(), sealed);
        assert_eq!(PlanNote::open(&[8u8; 32], &sealed), None);
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert_eq!(PlanNote::open(&key, &bad), None);
        }
        assert_eq!(PlanNote::open(&key, &sealed[1..]), None);
        assert_eq!(PlanNote::open(&key, b"rent, October"), None);
    }

    #[test]
    fn codes_round_trip_and_refuse_typos_and_other_networks() {
        let regtest = Network::Regtest.params();
        let heir = HeirCode {
            key: note().heir,
            index: 4,
        };
        let text = heir.encode(regtest).unwrap();
        assert!(text.starts_with("rkstdheir1"));
        assert_eq!(HeirCode::decode(regtest, &text), Ok(heir));
        assert_eq!(HeirCode::decode(regtest, &format!("  {text}\n")), Ok(heir));
        assert_eq!(
            HeirCode::decode(Network::Testnet.params(), &text),
            Err(CodeError::WrongNetwork)
        );
        let mut typo = text.clone();
        let last = typo.pop().unwrap();
        typo.push(if last == 'q' { 'p' } else { 'q' });
        assert_eq!(HeirCode::decode(regtest, &typo), Err(CodeError::Malformed));
        // A claim code isn't an heir code, nor an address.
        let claim = ClaimCode {
            owner: note().heir,
            heir_index: 4,
            after: 600,
            from_height: 99,
        };
        let claim_text = claim.encode(regtest).unwrap();
        assert_eq!(ClaimCode::decode(regtest, &claim_text), Ok(claim));
        assert_eq!(
            HeirCode::decode(regtest, &claim_text),
            Err(CodeError::Malformed)
        );
        let address = keystead_common::address::encode(regtest.hrp, &[1; 32]).unwrap();
        assert_eq!(
            HeirCode::decode(regtest, &address),
            Err(CodeError::Malformed)
        );
        // Not a point on the curve: refused.
        let bad = encode(regtest, "heir", &[[5u8; 33].as_slice(), &[0; 4]].concat()).unwrap();
        assert_eq!(HeirCode::decode(regtest, &bad), Err(CodeError::Malformed));
        // A later version is named as such.
        let mut body = vec![2u8];
        body.extend_from_slice(&note().heir);
        body.extend_from_slice(&[0; 4]);
        let newer = bech32::encode::<Bech32m>(hrp(regtest, "heir").unwrap(), &body).unwrap();
        assert_eq!(
            HeirCode::decode(regtest, &newer),
            Err(CodeError::UnknownVersion)
        );
    }

    #[test]
    fn waits_are_long_enough_to_take_unstaked_coins_back() {
        for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let p = network.params();
            assert!(u64::from(min_wait(p)) > p.unbonding_delay);
        }
        assert_eq!(min_wait(Network::Mainnet.params()), 90 * BLOCKS_PER_DAY);
    }
}
