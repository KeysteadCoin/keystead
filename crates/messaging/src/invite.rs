//! Invites: how two people become contacts, with no directory. The person
//! inviting shows a QR code or link; the other scans it and sends the first
//! message. An invite works once, and only until it expires.

use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};

use crate::payload::{read_addresses, read_relays, write_addresses, write_relays};
use crate::MessagingError;

/// The link scheme, shared with payment links (ADR 0023).
pub const LINK_PREFIX: &str = "keystead:chat?i=";
/// 2: the mailbox's address and the inviter's home relays replaced the
/// shared secret (ADR 0038). Read, from older wallets; not made.
const INVITE_V2: u8 = 2;
/// 3: the mailbox's address on each relay too (ADR 0086 item 12). Older
/// wallets can't read these: they must update to accept a new invite.
const INVITE_V3: u8 = 3;
/// Longest link read: an invite with three relays of the longest kind is
/// about 1,300 characters.
const MAX_LINK_CHARS: usize = 2_000;

#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    /// The inviter's Olm identity key (Curve25519).
    pub curve25519: [u8; 32],
    /// The inviter's signing key (Ed25519).
    pub ed25519: [u8; 32],
    /// A one-time key made for this invite only.
    pub one_time_key: [u8; 32],
    /// The mailbox the first message goes to: its handle (in an invite of
    /// an older wallet, its address on every relay). Anyone who sees the
    /// invite could use it first (only the inviter can read the mailbox);
    /// the inviter sees who joined and can check the safety code with them.
    pub mailbox: [u8; 32],
    /// The inviter's home relays, where that mailbox is.
    pub relays: Vec<String>,
    /// The mailbox's address on each of `relays`, in order (version 3): a
    /// mailbox key per relay. Empty in an invite of an older wallet.
    pub addresses: Vec<[u8; 32]>,
    /// Unix seconds.
    pub expires: u64,
    /// By `ed25519`, over everything above.
    pub signature: [u8; 64],
}

// Not derived: the mailbox and relays stay out of logs.
impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invite")
            .field("ed25519", &hex::encode(self.ed25519))
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl Invite {
    /// What the signature covers: a domain tag and every field but itself.
    pub fn signed_message(&self) -> Vec<u8> {
        let mut out = b"KSTD/chat-invite/v2".to_vec();
        self.encode_unsigned(&mut out);
        out
    }

    fn encode_unsigned(&self, out: &mut Vec<u8>) {
        let v3 = !self.addresses.is_empty();
        out.push(if v3 { INVITE_V3 } else { INVITE_V2 });
        out.extend_from_slice(&self.curve25519);
        out.extend_from_slice(&self.ed25519);
        out.extend_from_slice(&self.one_time_key);
        out.extend_from_slice(&self.mailbox);
        write_relays(out, &self.relays);
        if v3 {
            write_addresses(out, &self.addresses);
        }
        out.extend_from_slice(&self.expires.to_le_bytes());
    }

    /// Checks the signature and expiry. Done before anything else is used.
    pub fn verify(&self, now: u64) -> Result<(), MessagingError> {
        if now >= self.expires {
            return Err(MessagingError::InviteExpired);
        }
        let key = vodozemac::Ed25519PublicKey::from_slice(&self.ed25519)
            .map_err(|_| MessagingError::BadInvite)?;
        let signature = vodozemac::Ed25519Signature::from_slice(&self.signature)
            .map_err(|_| MessagingError::BadInvite)?;
        key.verify(&self.signed_message(), &signature)
            .map_err(|_| MessagingError::BadInvite)
    }

    pub fn to_link(&self) -> String {
        format!("{LINK_PREFIX}{}", hex::encode(self.to_bytes()))
    }

    /// Reads a link. Hostile input: only the exact form is accepted.
    pub fn from_link(link: &str) -> Result<Self, MessagingError> {
        let link = link.trim();
        if link.len() > MAX_LINK_CHARS {
            return Err(MessagingError::BadInvite);
        }
        let hex_part = link
            .strip_prefix(LINK_PREFIX)
            .ok_or(MessagingError::BadInvite)?;
        let bytes = hex::decode(hex_part).map_err(|_| MessagingError::BadInvite)?;
        Self::from_bytes(&bytes).map_err(|_| MessagingError::BadInvite)
    }
}

impl Encode for Invite {
    fn encode(&self, out: &mut Vec<u8>) {
        self.encode_unsigned(out);
        out.extend_from_slice(&self.signature);
    }
}

impl Decode for Invite {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = r.u8()?;
        if version != INVITE_V2 && version != INVITE_V3 {
            return Err(DecodeError::Invalid("invite version"));
        }
        let curve25519 = r.array()?;
        let ed25519 = r.array()?;
        let one_time_key = r.array()?;
        let mailbox = r.array()?;
        let relays = read_relays(r)?;
        let addresses = if version == INVITE_V3 {
            let addresses = read_addresses(r)?;
            // One for each relay (two may be the handle: relays whose salt
            // the inviter didn't know yet).
            if addresses.is_empty() || addresses.len() != relays.len() {
                return Err(DecodeError::Invalid("invite addresses"));
            }
            addresses
        } else {
            Vec::new()
        };
        Ok(Invite {
            curve25519,
            ed25519,
            one_time_key,
            mailbox,
            relays,
            addresses,
            expires: r.u64()?,
            signature: r.array()?,
        })
    }
}

/// The message a person accepting an invite signs, binding their signing
/// key to their session identity key.
pub fn hello_message(curve25519: &[u8; 32], ed25519: &[u8; 32]) -> Vec<u8> {
    let mut out = b"KSTD/chat-hello/v1".to_vec();
    out.extend_from_slice(curve25519);
    out.extend_from_slice(ed25519);
    out
}

/// A code two people can read to each other to check they are talking to
/// each other and nobody in between: the same on both sides, 12 groups of
/// 5 digits from both signing keys.
pub fn safety_code(a: &[u8; 32], b: &[u8; 32]) -> String {
    let (first, second) = if a <= b { (a, b) } else { (b, a) };
    let mut data = b"KSTD/chat-safety/v1".to_vec();
    data.extend_from_slice(first);
    data.extend_from_slice(second);
    let digest = Hash256::sha256(&data).0;
    digest
        .chunks(2)
        .take(12)
        .map(|pair| {
            format!(
                "{:05}",
                (u32::from(pair[0]) << 8 | u32::from(pair[1])) % 100_000
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(account: &vodozemac::olm::Account, expires: u64) -> Invite {
        let mut invite = Invite {
            curve25519: account.curve25519_key().to_bytes(),
            ed25519: *account.ed25519_key().as_bytes(),
            one_time_key: [5; 32],
            mailbox: [6; 32],
            relays: vec!["relay-one.example:9333".into(), "10.0.0.2:9333".into()],
            addresses: vec![[7; 32], [8; 32]],
            expires,
            signature: [0; 64],
        };
        invite.signature = account.sign(invite.signed_message().as_slice()).to_bytes();
        invite
    }

    #[test]
    fn invites_verify_round_trip_and_refuse_tampering() {
        let account = vodozemac::olm::Account::new();
        let invite = signed(&account, 1_000);
        invite.verify(999).unwrap();
        assert!(matches!(
            invite.verify(1_000),
            Err(MessagingError::InviteExpired)
        ));
        let back = Invite::from_link(&invite.to_link()).unwrap();
        assert_eq!(back, invite);
        // Any field changed: the signature no longer fits.
        let mut tampered = invite.clone();
        tampered.mailbox[0] ^= 1;
        assert!(matches!(tampered.verify(0), Err(MessagingError::BadInvite)));
        let mut moved = invite.clone();
        moved.relays[1] = "10.0.0.3:9333".into();
        assert!(matches!(moved.verify(0), Err(MessagingError::BadInvite)));
        let mut readdressed = invite.clone();
        readdressed.addresses[1][0] ^= 1;
        assert!(matches!(
            readdressed.verify(0),
            Err(MessagingError::BadInvite)
        ));
        // Version 3 names an address for each relay.
        let mut short = invite.clone();
        short.addresses.pop();
        assert!(Invite::from_link(&short.to_link()).is_err());
        let debug = format!("{invite:?}");
        assert!(!debug.contains(&hex::encode(invite.mailbox)) && !debug.contains("relay-one"));
        // Three relays of the longest kind, with their addresses, still fit
        // a link.
        let mut longest = invite.clone();
        longest.relays = (0..3).map(|n| format!("{n}{}", "r".repeat(99))).collect();
        longest.addresses = vec![[1; 32], [2; 32], [3; 32]];
        assert_eq!(Invite::from_link(&longest.to_link()).unwrap(), longest);
        let mut later = invite.clone();
        later.expires += 1;
        assert!(later.verify(0).is_err());
        // Malformed links.
        for bad in [
            "",
            "keystead:chat?i=zz",
            "keystead:pay?i=00",
            &invite.to_link()[..40],
        ] {
            assert!(Invite::from_link(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_older_wallets_invite_still_reads() {
        // Version 2: no addresses (the handle is the address everywhere),
        // signed over its own encoding.
        let account = vodozemac::olm::Account::new();
        let mut old = signed(&account, 1_000);
        old.addresses.clear();
        old.signature = account.sign(old.signed_message().as_slice()).to_bytes();
        assert_eq!(old.to_bytes()[0], INVITE_V2);
        let back = Invite::from_link(&old.to_link()).unwrap();
        assert!(back.addresses.is_empty());
        back.verify(999).unwrap();
        // The same invite claiming version 3 without addresses: refused.
        let mut bytes = old.to_bytes();
        bytes[0] = INVITE_V3;
        assert!(Invite::from_bytes(&bytes).is_err());
    }

    #[test]
    fn the_safety_code_is_the_same_on_both_sides() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert_eq!(safety_code(&a, &b), safety_code(&b, &a));
        assert_ne!(safety_code(&a, &b), safety_code(&a, &[3u8; 32]));
        assert_eq!(safety_code(&a, &b).split(' ').count(), 12);
    }
}
