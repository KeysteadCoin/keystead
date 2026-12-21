//! What is encrypted inside each chat message, and the envelope relays
//! carry. Both are hostile input on the way in: every length is capped
//! before anything is allocated, text must be valid UTF-8, and a value must
//! use its whole buffer.

use keystead_common::{Decode, DecodeError, Encode, Reader};

/// Most bytes in an envelope's ciphertext: the largest payload (4,000
/// characters, at most 16,000 bytes) plus Olm's overhead, with room to spare.
pub const MAX_ENVELOPE_BODY: usize = 20 * 1024;
/// Text messages: at most this many characters.
pub const MAX_TEXT_CHARS: usize = 4_000;
/// Payment-request notes: the same cap as payment-link notes.
pub const MAX_NOTE_CHARS: usize = 80;
/// A display name someone gives themselves (untrusted).
pub const MAX_NAME_CHARS: usize = 64;
/// Home relays a person names (ADR 0038).
pub const MAX_RELAYS: usize = 3;
/// A relay's `host:port`, at most this long.
pub const MAX_RELAY_CHARS: usize = 100;
/// Most people in a group, its admin included (ADR 0044): the roster names
/// them all in one message, which must fit in one relay envelope.
pub const MAX_GROUP_MEMBERS: usize = 32;
/// A group's name, as its admin gives it (untrusted).
pub const MAX_GROUP_NAME_CHARS: usize = 64;

/// One person in a group's roster (ADR 0044), as its admin vouches for
/// them: their identity keys, their mailbox for the group (its handle, and
/// its address on each of their home relays), their home relays, and their
/// fallback key (what a member starts a session with them from).
#[derive(Clone, PartialEq, Eq)]
pub struct RosterMember {
    pub curve25519: [u8; 32],
    pub ed25519: [u8; 32],
    /// The mailbox's handle: what it is known by. For a member on an older
    /// wallet (no `addresses`), also where to post on every relay.
    pub inbox: [u8; 32],
    pub relays: Vec<String>,
    pub fallback: Option<(u64, [u8; 32])>,
    /// Where to post on each of `relays`, in the same order (ADR 0086 item
    /// 12): a mailbox key per relay. Empty for a member on an older wallet.
    pub addresses: Vec<[u8; 32]>,
}

// Not derived: a mailbox address lets anyone post to it.
impl std::fmt::Debug for RosterMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RosterMember(..)")
    }
}

pub(crate) fn write_member(out: &mut Vec<u8>, m: &RosterMember) {
    out.extend_from_slice(&m.curve25519);
    out.extend_from_slice(&m.ed25519);
    out.extend_from_slice(&m.inbox);
    write_relays(out, &m.relays);
    match m.fallback {
        Some((version, key)) => {
            out.push(1);
            out.extend_from_slice(&version.to_le_bytes());
            out.extend_from_slice(&key);
        }
        None => out.push(0),
    }
}

pub(crate) fn read_member(r: &mut Reader<'_>) -> Result<RosterMember, DecodeError> {
    Ok(RosterMember {
        curve25519: r.array::<32>()?,
        ed25519: r.array::<32>()?,
        inbox: r.array::<32>()?,
        relays: read_relays(r)?,
        fallback: match r.u8()? {
            0 => None,
            1 => Some((r.u64()?, r.array::<32>()?)),
            _ => return Err(DecodeError::Invalid("fallback")),
        },
        addresses: Vec::new(),
    })
}

/// A member with their address on each relay (the roster's second form,
/// ADR 0086 item 12): none (a member on an older wallet), or one per relay.
pub(crate) fn write_member_v2(out: &mut Vec<u8>, m: &RosterMember) {
    write_member(out, m);
    write_addresses(out, &m.addresses);
}

pub(crate) fn read_member_v2(r: &mut Reader<'_>) -> Result<RosterMember, DecodeError> {
    let mut m = read_member(r)?;
    m.addresses = read_addresses(r)?;
    if !m.addresses.is_empty() && m.addresses.len() != m.relays.len() {
        return Err(DecodeError::Invalid("addresses"));
    }
    Ok(m)
}

/// The addresses of one mailbox on each of a list of relays (in its
/// order): at most [`MAX_RELAYS`].
pub(crate) fn write_addresses(out: &mut Vec<u8>, addresses: &[[u8; 32]]) {
    keystead_common::codec::write_len(out, addresses.len());
    for a in addresses {
        out.extend_from_slice(a);
    }
}

pub(crate) fn read_addresses(r: &mut Reader<'_>) -> Result<Vec<[u8; 32]>, DecodeError> {
    let count = r.len(MAX_RELAYS)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.array::<32>()?);
    }
    Ok(out)
}

/// The addresses a message of the second form names for its relays: one
/// for each, at least one. Two may be the same: a relay whose salt the
/// sender didn't know yet gets the mailbox's handle.
fn read_addresses_for(r: &mut Reader<'_>, relays: &[String]) -> Result<Vec<[u8; 32]>, DecodeError> {
    let addresses = read_addresses(r)?;
    if addresses.is_empty() || addresses.len() != relays.len() {
        return Err(DecodeError::Invalid("addresses"));
    }
    Ok(addresses)
}

/// A roster's members: 1 to [`MAX_GROUP_MEMBERS`], no identity or mailbox
/// twice, and no address of one member's another's. `v2`: the second form,
/// with each member's addresses.
pub(crate) fn read_members(r: &mut Reader<'_>, v2: bool) -> Result<Vec<RosterMember>, DecodeError> {
    let count = r.len(MAX_GROUP_MEMBERS)?;
    let mut members: Vec<RosterMember> = Vec::with_capacity(count);
    for _ in 0..count {
        let m = if v2 {
            read_member_v2(r)?
        } else {
            read_member(r)?
        };
        if members.iter().any(|o| {
            o.curve25519 == m.curve25519
                || o.inbox == m.inbox
                || o.addresses.iter().any(|a| m.addresses.contains(a))
        }) {
            return Err(DecodeError::Invalid("roster"));
        }
        members.push(m);
    }
    // The second form is written only when some member names addresses
    // (as every other second form needs them): one without is a second
    // encoding of a first-form roster, refused so each roster has one
    // (fuzz, chat_decode).
    if members.is_empty() || (v2 && members.iter().all(|m| m.addresses.is_empty())) {
        return Err(DecodeError::Invalid("roster"));
    }
    Ok(members)
}

/// Whether `relay` is a plausible `host:port`: 1 to 100 characters of
/// letters, digits and `.-_:[]`. Untrusted either way: the app connects to
/// it like any server the user names, and checks everything it sends.
pub fn valid_relay(relay: &str) -> bool {
    !relay.is_empty()
        && relay.len() <= MAX_RELAY_CHARS
        && relay
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
}

/// A list of home relays: at most 3, each valid, none twice.
pub fn valid_relays(relays: &[String]) -> bool {
    relays.len() <= MAX_RELAYS
        && relays.iter().all(|r| valid_relay(r))
        && relays
            .iter()
            .enumerate()
            .all(|(i, r)| !relays[..i].contains(r))
}

pub(crate) fn write_relays(out: &mut Vec<u8>, relays: &[String]) {
    keystead_common::codec::write_len(out, relays.len());
    for relay in relays {
        write_str(out, relay);
    }
}

pub(crate) fn read_relays(r: &mut Reader<'_>) -> Result<Vec<String>, DecodeError> {
    let count = r.len(MAX_RELAYS)?;
    let mut relays = Vec::with_capacity(count);
    for _ in 0..count {
        relays.push(read_str(r, MAX_RELAY_CHARS, "relay")?);
    }
    if !valid_relays(&relays) {
        return Err(DecodeError::Invalid("relays"));
    }
    Ok(relays)
}

/// What relays store and pass on: an Olm message and its kind. Nothing in
/// it says who sent it; the mailbox it is posted to says who it is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    /// 0: Olm pre-key message (the first in a session); 1: normal message.
    pub kind: u8,
    pub body: Vec<u8>,
}

const ENVELOPE_VERSION: u8 = 1;

impl Encode for Envelope {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(ENVELOPE_VERSION);
        out.push(self.kind);
        keystead_common::codec::write_bytes(out, &self.body);
    }
}

impl Decode for Envelope {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if r.u8()? != ENVELOPE_VERSION {
            return Err(DecodeError::Invalid("envelope version"));
        }
        let kind = r.u8()?;
        if kind > 1 {
            return Err(DecodeError::Invalid("envelope kind"));
        }
        Ok(Envelope {
            kind,
            body: r.bytes(MAX_ENVELOPE_BODY)?,
        })
    }
}

/// One message's content, as both sides see it.
// Debug comes from Body, which leaves out what was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payload {
    /// Chosen by the sender at random; a second copy is dropped.
    pub msg_id: [u8; 16],
    /// Sender's clock, Unix seconds (shown, never trusted for ordering).
    pub sent_at: u64,
    pub body: Body,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Body {
    /// The first message of a session from someone accepting an invite:
    /// their signing key, a signature binding it to their session identity
    /// key, the name they give themselves, the signing key they were told is
    /// the inviter's (refused if it isn't, so an invite re-signed by someone
    /// else goes nowhere), their mailbox for this session (its handle, and
    /// its address on each of their home relays), and their home relays
    /// (with the version of that list: a list never replaces a newer one).
    ///
    /// Every message naming a mailbox (hello, welcome, relays, again, join,
    /// roster) has two forms (ADR 0086 item 12): with `addresses` (one per
    /// relay, a mailbox key per relay), or, from an older wallet, without
    /// (`addresses` empty: the handle is the address on every relay). A
    /// message is sent without them only to a contact whose wallet sent
    /// that form. The form without goes when the public testnet starts.
    Hello {
        ed25519: [u8; 32],
        signature: [u8; 64],
        name: String,
        inviter_ed25519: [u8; 32],
        inbox: [u8; 32],
        relays_version: u64,
        relays: Vec<String>,
        addresses: Vec<[u8; 32]>,
    },
    Text(String),
    /// A structured payment request (wallet-safety.md, "Chat and money"): it
    /// only ever opens the normal send review.
    PaymentRequest {
        request_id: [u8; 16],
        coin: String,
        amount: String,
        address: String,
        note: String,
    },
    /// The payer's confirmation, with the transaction ID.
    Paid {
        request_id: [u8; 16],
        txid: String,
    },
    /// The inviter's automatic answer to a hello: the name they give
    /// themselves, their mailbox for this session, and their home relays.
    /// Receiving it proves the conversation reached them.
    Welcome {
        name: String,
        inbox: [u8; 32],
        relays_version: u64,
        relays: Vec<String>,
        addresses: Vec<[u8; 32]>,
    },
    /// Their home relays changed (ADR 0038): never empty. Applied only if
    /// newer than the list we have. With `addresses`, the address on each
    /// of their mailbox for the session it comes on. Not kept in the
    /// history.
    Relays {
        version: u64,
        relays: Vec<String>,
        addresses: Vec<[u8; 32]>,
    },
    /// Their current fallback key (ADR 0041): what we start a new session
    /// with after a restore of ours, without a new invite. Applied only if
    /// its version is newer than the one we have. Not kept in the history.
    Keys {
        version: u64,
        fallback: [u8; 32],
    },
    /// "It's me again" (ADR 0041): the first message of a session someone
    /// started with our fallback key after restoring their wallet, sent to
    /// our mailbox for them. Their name, their mailbox for this session,
    /// and their home relays; answered with a welcome.
    Again {
        name: String,
        inbox: [u8; 32],
        relays_version: u64,
        relays: Vec<String>,
        addresses: Vec<[u8; 32]>,
    },
    /// A contact adds us to a group they run (ADR 0044): its ID and name.
    /// Answered with a join, automatically. Not kept in the history.
    GroupInvite {
        group: [u8; 16],
        name: String,
    },
    /// The answer to an invite, to the group's admin: our mailbox for the
    /// group. In the second form also our home relays and the mailbox's
    /// address on each, and a version (a newer one replaces them: sent
    /// again when they change, or when the mailbox moves after someone left
    /// the group, ADR 0086 item 13). Not kept in the history.
    GroupJoin {
        group: [u8; 16],
        inbox: [u8; 32],
        version: u64,
        relays: Vec<String>,
        addresses: Vec<[u8; 32]>,
    },
    /// From the group's admin: everyone in it now, as of `epoch` (a newer
    /// one replaces an older one; an older one is ignored). Someone not in
    /// it has been removed. Not kept in the history.
    GroupRoster {
        group: [u8; 16],
        epoch: u64,
        name: String,
        members: Vec<RosterMember>,
    },
    /// To the group's admin: we left. Not kept in the history.
    GroupLeave {
        group: [u8; 16],
    },
    /// The first message each way on a session between two members of a
    /// group (ADR 0044): which group it is for, and the name the sender
    /// gives themselves (untrusted). Not kept in the history.
    LinkHello {
        group: [u8; 16],
        name: String,
    },
    /// To the group's admin, answering a roster older than the one we hold
    /// (ADR 0045: an admin restored on a computer whose clock is behind):
    /// the epoch we hold, so their next roster goes past it. Not kept in
    /// the history.
    GroupEpoch {
        group: [u8; 16],
        epoch: u64,
    },
}

// Not derived: message text, names and the mailbox seed never go to a log.
impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Body::Hello { .. } => "Hello(..)",
            Body::Text(_) => "Text(..)",
            Body::PaymentRequest { .. } => "PaymentRequest(..)",
            Body::Paid { .. } => "Paid(..)",
            Body::Welcome { .. } => "Welcome(..)",
            Body::Relays { .. } => "Relays(..)",
            Body::Keys { .. } => "Keys(..)",
            Body::Again { .. } => "Again(..)",
            Body::GroupInvite { .. } => "GroupInvite(..)",
            Body::GroupJoin { .. } => "GroupJoin(..)",
            Body::GroupRoster { .. } => "GroupRoster(..)",
            Body::GroupLeave { .. } => "GroupLeave(..)",
            Body::LinkHello { .. } => "LinkHello(..)",
            Body::GroupEpoch { .. } => "GroupEpoch(..)",
        })
    }
}

fn write_str(out: &mut Vec<u8>, text: &str) {
    keystead_common::codec::write_bytes(out, text.as_bytes());
}

/// A UTF-8 string of at most `max_chars` characters (and so at most four
/// times that in bytes).
fn read_str(
    r: &mut Reader<'_>,
    max_chars: usize,
    what: &'static str,
) -> Result<String, DecodeError> {
    let bytes = r.bytes(max_chars * 4)?;
    let text = String::from_utf8(bytes).map_err(|_| DecodeError::Invalid(what))?;
    if text.chars().count() > max_chars {
        return Err(DecodeError::Invalid(what));
    }
    Ok(text)
}

impl Encode for Payload {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.msg_id);
        out.extend_from_slice(&self.sent_at.to_le_bytes());
        match &self.body {
            Body::Hello {
                ed25519,
                signature,
                name,
                inviter_ed25519,
                inbox,
                relays_version,
                relays,
                addresses,
            } => {
                out.push(if addresses.is_empty() { 0 } else { HELLO_V2 });
                out.extend_from_slice(ed25519);
                out.extend_from_slice(signature);
                write_str(out, name);
                out.extend_from_slice(inviter_ed25519);
                out.extend_from_slice(inbox);
                out.extend_from_slice(&relays_version.to_le_bytes());
                write_relays(out, relays);
                if !addresses.is_empty() {
                    write_addresses(out, addresses);
                }
            }
            Body::Text(text) => {
                out.push(1);
                write_str(out, text);
            }
            Body::PaymentRequest {
                request_id,
                coin,
                amount,
                address,
                note,
            } => {
                out.push(2);
                out.extend_from_slice(request_id);
                write_str(out, coin);
                write_str(out, amount);
                write_str(out, address);
                write_str(out, note);
            }
            Body::Paid { request_id, txid } => {
                out.push(3);
                out.extend_from_slice(request_id);
                write_str(out, txid);
            }
            Body::Welcome {
                name,
                inbox,
                relays_version,
                relays,
                addresses,
            } => {
                out.push(if addresses.is_empty() { 4 } else { WELCOME_V2 });
                write_str(out, name);
                out.extend_from_slice(inbox);
                out.extend_from_slice(&relays_version.to_le_bytes());
                write_relays(out, relays);
                if !addresses.is_empty() {
                    write_addresses(out, addresses);
                }
            }
            Body::Relays {
                version,
                relays,
                addresses,
            } => {
                out.push(if addresses.is_empty() { 5 } else { RELAYS_V2 });
                out.extend_from_slice(&version.to_le_bytes());
                write_relays(out, relays);
                if !addresses.is_empty() {
                    write_addresses(out, addresses);
                }
            }
            Body::Keys { version, fallback } => {
                out.push(6);
                out.extend_from_slice(&version.to_le_bytes());
                out.extend_from_slice(fallback);
            }
            Body::Again {
                name,
                inbox,
                relays_version,
                relays,
                addresses,
            } => {
                out.push(if addresses.is_empty() { 7 } else { AGAIN_V2 });
                write_str(out, name);
                out.extend_from_slice(inbox);
                out.extend_from_slice(&relays_version.to_le_bytes());
                write_relays(out, relays);
                if !addresses.is_empty() {
                    write_addresses(out, addresses);
                }
            }
            Body::GroupInvite { group, name } => {
                out.push(8);
                out.extend_from_slice(group);
                write_str(out, name);
            }
            Body::GroupJoin {
                group,
                inbox,
                version,
                relays,
                addresses,
            } => {
                // The first form has no relays or version: an admin on an
                // older wallet takes the contact's relays.
                out.push(if addresses.is_empty() { 9 } else { JOIN_V2 });
                out.extend_from_slice(group);
                out.extend_from_slice(inbox);
                if !addresses.is_empty() {
                    out.extend_from_slice(&version.to_le_bytes());
                    write_relays(out, relays);
                    write_addresses(out, addresses);
                }
            }
            Body::GroupRoster {
                group,
                epoch,
                name,
                members,
            } => {
                let v2 = members.iter().any(|m| !m.addresses.is_empty());
                out.push(if v2 { ROSTER_V2 } else { 10 });
                out.extend_from_slice(group);
                out.extend_from_slice(&epoch.to_le_bytes());
                write_str(out, name);
                keystead_common::codec::write_len(out, members.len());
                for m in members {
                    if v2 {
                        write_member_v2(out, m);
                    } else {
                        write_member(out, m);
                    }
                }
            }
            Body::GroupLeave { group } => {
                out.push(11);
                out.extend_from_slice(group);
            }
            Body::LinkHello { group, name } => {
                out.push(12);
                out.extend_from_slice(group);
                write_str(out, name);
            }
            Body::GroupEpoch { group, epoch } => {
                out.push(13);
                out.extend_from_slice(group);
                out.extend_from_slice(&epoch.to_le_bytes());
            }
        }
    }
}

/// Message types of the second form (ADR 0086 item 12): with a mailbox's
/// address on each relay.
const HELLO_V2: u8 = 14;
const WELCOME_V2: u8 = 15;
const RELAYS_V2: u8 = 16;
const AGAIN_V2: u8 = 17;
const JOIN_V2: u8 = 18;
const ROSTER_V2: u8 = 19;

impl Decode for Payload {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let msg_id = r.array::<16>()?;
        let sent_at = r.u64()?;
        let body = match r.u8()? {
            kind @ (0 | HELLO_V2) => {
                let ed25519 = r.array::<32>()?;
                let signature = r.array::<64>()?;
                let name = read_str(r, MAX_NAME_CHARS, "name")?;
                let inviter_ed25519 = r.array::<32>()?;
                let inbox = r.array::<32>()?;
                let relays_version = r.u64()?;
                let relays = read_relays(r)?;
                let addresses = if kind == HELLO_V2 {
                    read_addresses_for(r, &relays)?
                } else {
                    Vec::new()
                };
                Body::Hello {
                    ed25519,
                    signature,
                    name,
                    inviter_ed25519,
                    inbox,
                    relays_version,
                    relays,
                    addresses,
                }
            }
            1 => Body::Text(read_str(r, MAX_TEXT_CHARS, "text")?),
            2 => Body::PaymentRequest {
                request_id: r.array::<16>()?,
                coin: read_str(r, 16, "coin")?,
                amount: read_str(r, 32, "amount")?,
                address: read_str(r, 128, "address")?,
                note: read_str(r, MAX_NOTE_CHARS, "note")?,
            },
            3 => Body::Paid {
                request_id: r.array::<16>()?,
                txid: read_str(r, 128, "txid")?,
            },
            kind @ (4 | WELCOME_V2) => {
                let name = read_str(r, MAX_NAME_CHARS, "name")?;
                let inbox = r.array::<32>()?;
                let relays_version = r.u64()?;
                let relays = read_relays(r)?;
                let addresses = if kind == WELCOME_V2 {
                    read_addresses_for(r, &relays)?
                } else {
                    Vec::new()
                };
                Body::Welcome {
                    name,
                    inbox,
                    relays_version,
                    relays,
                    addresses,
                }
            }
            kind @ (5 | RELAYS_V2) => {
                let version = r.u64()?;
                let relays = read_relays(r)?;
                // A change to no relays at all would leave them unreachable.
                if relays.is_empty() {
                    return Err(DecodeError::Invalid("relays"));
                }
                let addresses = if kind == RELAYS_V2 {
                    read_addresses_for(r, &relays)?
                } else {
                    Vec::new()
                };
                Body::Relays {
                    version,
                    relays,
                    addresses,
                }
            }
            6 => Body::Keys {
                version: r.u64()?,
                fallback: r.array::<32>()?,
            },
            kind @ (7 | AGAIN_V2) => {
                let name = read_str(r, MAX_NAME_CHARS, "name")?;
                let inbox = r.array::<32>()?;
                let relays_version = r.u64()?;
                let relays = read_relays(r)?;
                let addresses = if kind == AGAIN_V2 {
                    read_addresses_for(r, &relays)?
                } else {
                    Vec::new()
                };
                Body::Again {
                    name,
                    inbox,
                    relays_version,
                    relays,
                    addresses,
                }
            }
            8 => Body::GroupInvite {
                group: r.array::<16>()?,
                name: read_str(r, MAX_GROUP_NAME_CHARS, "group name")?,
            },
            9 => Body::GroupJoin {
                group: r.array::<16>()?,
                inbox: r.array::<32>()?,
                version: 0,
                relays: Vec::new(),
                addresses: Vec::new(),
            },
            JOIN_V2 => {
                let group = r.array::<16>()?;
                let inbox = r.array::<32>()?;
                let version = r.u64()?;
                let relays = read_relays(r)?;
                let addresses = read_addresses_for(r, &relays)?;
                Body::GroupJoin {
                    group,
                    inbox,
                    version,
                    relays,
                    addresses,
                }
            }
            kind @ (10 | ROSTER_V2) => Body::GroupRoster {
                group: r.array::<16>()?,
                epoch: r.u64()?,
                name: read_str(r, MAX_GROUP_NAME_CHARS, "group name")?,
                members: read_members(r, kind == ROSTER_V2)?,
            },
            11 => Body::GroupLeave {
                group: r.array::<16>()?,
            },
            12 => Body::LinkHello {
                group: r.array::<16>()?,
                name: read_str(r, MAX_NAME_CHARS, "name")?,
            },
            13 => Body::GroupEpoch {
                group: r.array::<16>()?,
                epoch: r.u64()?,
            },
            _ => return Err(DecodeError::Invalid("message type")),
        };
        Ok(Payload {
            msg_id,
            sent_at,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(body: Body) -> Payload {
        Payload {
            msg_id: [3; 16],
            sent_at: 1_791_849_600,
            body,
        }
    }

    #[test]
    fn every_kind_round_trips() {
        for body in [
            Body::Hello {
                ed25519: [1; 32],
                signature: [2; 64],
                name: "Alex".into(),
                inviter_ed25519: [7; 32],
                inbox: [8; 32],
                relays_version: 3,
                relays: vec!["relay.example:9333".into(), "[2001:db8::1]:9333".into()],
                addresses: Vec::new(),
            },
            Body::Text("x".repeat(MAX_TEXT_CHARS)),
            Body::Text("Rent for October ✓".into()),
            Body::PaymentRequest {
                request_id: [4; 16],
                coin: "KSTD".into(),
                amount: "1.5".into(),
                address: "rkstd1qqq".into(),
                note: "Dinner".into(),
            },
            Body::Paid {
                request_id: [4; 16],
                txid: "ab".repeat(32),
            },
            Body::Welcome {
                name: "Sam".into(),
                inbox: [6; 32],
                relays_version: 0,
                relays: vec![],
                addresses: Vec::new(),
            },
            Body::Relays {
                version: 9,
                relays: vec!["a:1".into(), "b:2".into(), "c:3".into()],
                addresses: Vec::new(),
            },
            Body::Keys {
                version: 7,
                fallback: [8; 32],
            },
            Body::Again {
                name: "Alex".into(),
                inbox: [5; 32],
                relays_version: 3,
                relays: vec!["a:1".into()],
                addresses: Vec::new(),
            },
            Body::GroupInvite {
                group: [1; 16],
                name: "Miners".into(),
            },
            Body::GroupJoin {
                group: [1; 16],
                inbox: [2; 32],
                version: 0,
                relays: vec![],
                addresses: vec![],
            },
            Body::GroupRoster {
                group: [1; 16],
                epoch: 4,
                name: "Miners".into(),
                members: vec![member(1), member(2)],
            },
            Body::GroupLeave { group: [1; 16] },
            Body::LinkHello {
                group: [1; 16],
                name: "Kim".into(),
            },
            Body::GroupEpoch {
                group: [1; 16],
                epoch: 9,
            },
        ] {
            let p = payload(body);
            assert_eq!(Payload::from_bytes(&p.to_bytes()).unwrap(), p);
        }
        let e = Envelope {
            kind: 1,
            body: vec![9; 100],
        };
        assert_eq!(Envelope::from_bytes(&e.to_bytes()).unwrap(), e);
    }

    fn member(i: u8) -> RosterMember {
        RosterMember {
            curve25519: [i; 32],
            ed25519: [i; 32],
            inbox: [i; 32],
            relays: vec!["a:1".into()],
            fallback: i.is_multiple_of(2).then_some((7, [i; 32])),
            addresses: Vec::new(),
        }
    }

    #[test]
    fn the_second_form_names_an_address_per_relay_and_the_first_still_reads() {
        let relays: Vec<String> = vec!["a:1".into(), "b:2".into()];
        let addresses = vec![[8; 32], [9; 32]];
        let mut with = member(3);
        with.relays.clone_from(&relays);
        with.addresses.clone_from(&addresses);
        // Every message naming a mailbox, in the second form (ADR 0086 item
        // 12): a type of its own, so an older wallet refuses it as unknown
        // rather than misreading it; and back as it was.
        for (body, kind) in [
            (
                Body::Hello {
                    ed25519: [1; 32],
                    signature: [2; 64],
                    name: "Alex".into(),
                    inviter_ed25519: [7; 32],
                    inbox: [8; 32],
                    relays_version: 3,
                    relays: relays.clone(),
                    addresses: addresses.clone(),
                },
                HELLO_V2,
            ),
            (
                Body::Welcome {
                    name: "Sam".into(),
                    inbox: [6; 32],
                    relays_version: 4,
                    relays: relays.clone(),
                    addresses: addresses.clone(),
                },
                WELCOME_V2,
            ),
            (
                Body::Relays {
                    version: 9,
                    relays: relays.clone(),
                    addresses: addresses.clone(),
                },
                RELAYS_V2,
            ),
            (
                Body::Again {
                    name: "Alex".into(),
                    inbox: [5; 32],
                    relays_version: 3,
                    relays: relays.clone(),
                    addresses: addresses.clone(),
                },
                AGAIN_V2,
            ),
            (
                Body::GroupJoin {
                    group: [1; 16],
                    inbox: [2; 32],
                    version: 11,
                    relays: relays.clone(),
                    addresses: addresses.clone(),
                },
                JOIN_V2,
            ),
            (
                Body::GroupRoster {
                    group: [1; 16],
                    epoch: 4,
                    name: "Miners".into(),
                    // An older wallet's member among them: no addresses.
                    members: vec![member(1), with.clone()],
                },
                ROSTER_V2,
            ),
        ] {
            let p = payload(body);
            let bytes = p.to_bytes();
            assert_eq!(bytes[24], kind);
            assert_eq!(Payload::from_bytes(&bytes).unwrap(), p);
            // One address short of the relays: refused.
            let mut short = p.clone();
            match &mut short.body {
                Body::Hello { addresses, .. }
                | Body::Welcome { addresses, .. }
                | Body::Relays { addresses, .. }
                | Body::Again { addresses, .. }
                | Body::GroupJoin { addresses, .. } => {
                    addresses.pop();
                }
                Body::GroupRoster { members, .. } => {
                    members[1].addresses.pop();
                }
                _ => unreachable!(),
            }
            assert!(Payload::from_bytes(&short.to_bytes()).is_err());
        }
        // The first form is byte for byte what older wallets write and read.
        let old = payload(Body::Relays {
            version: 9,
            relays: vec!["a:1".into()],
            addresses: vec![],
        });
        let mut expected = vec![3u8; 16];
        expected.extend_from_slice(&1_791_849_600u64.to_le_bytes());
        expected.push(5);
        expected.extend_from_slice(&9u64.to_le_bytes());
        expected.extend_from_slice(&1u32.to_le_bytes());
        expected.extend_from_slice(&3u32.to_le_bytes());
        expected.extend_from_slice(b"a:1");
        assert_eq!(old.to_bytes(), expected);
        let join = payload(Body::GroupJoin {
            group: [1; 16],
            inbox: [2; 32],
            version: 0,
            relays: vec![],
            addresses: vec![],
        });
        let mut expected = vec![3u8; 16];
        expected.extend_from_slice(&1_791_849_600u64.to_le_bytes());
        expected.push(9);
        expected.extend_from_slice(&[1; 16]);
        expected.extend_from_slice(&[2; 32]);
        assert_eq!(join.to_bytes(), expected);
        assert_eq!(Payload::from_bytes(&expected).unwrap(), join);
        // A roster whose members name no addresses goes in the first form.
        let first = payload(Body::GroupRoster {
            group: [1; 16],
            epoch: 4,
            name: String::new(),
            members: vec![member(1)],
        });
        assert_eq!(first.to_bytes()[24], 10);
        // The same roster in the second form names no addresses: refused,
        // so a roster has one encoding (fuzz, chat_decode).
        let Body::GroupRoster { members, .. } = &first.body else {
            unreachable!()
        };
        // Message ID, time, the second form's kind, the group and epoch.
        let mut v2 = first.to_bytes()[..24].to_vec();
        v2.push(ROSTER_V2);
        v2.extend_from_slice(&[1; 16]);
        v2.extend_from_slice(&4u64.to_le_bytes());
        write_str(&mut v2, "");
        keystead_common::codec::write_len(&mut v2, members.len());
        for m in members {
            write_member_v2(&mut v2, m);
        }
        assert_eq!(
            Payload::from_bytes(&v2),
            Err(DecodeError::Invalid("roster"))
        );
        // Two members can't share an address.
        let mut twin = member(4);
        twin.relays.clone_from(&relays);
        twin.addresses = vec![[9; 32], [10; 32]];
        let clash = payload(Body::GroupRoster {
            group: [1; 16],
            epoch: 4,
            name: String::new(),
            members: vec![with, twin],
        });
        assert!(Payload::from_bytes(&clash.to_bytes()).is_err());
    }

    #[test]
    fn rosters_name_each_person_and_mailbox_once() {
        let roster = |members: Vec<RosterMember>| {
            payload(Body::GroupRoster {
                group: [1; 16],
                epoch: 1,
                name: String::new(),
                members,
            })
        };
        let full: Vec<RosterMember> = (0..MAX_GROUP_MEMBERS as u8).map(member).collect();
        assert!(Payload::from_bytes(&roster(full.clone()).to_bytes()).is_ok());
        let mut over = full;
        over.push(member(200));
        let mut same_inbox = member(3);
        same_inbox.inbox = [1; 32];
        let mut same_person = member(3);
        same_person.curve25519 = [1; 32];
        for members in [
            over,
            vec![],
            vec![member(1), same_inbox],
            vec![member(1), same_person],
        ] {
            assert!(Payload::from_bytes(&roster(members).to_bytes()).is_err());
        }
        // A fallback flag that is neither.
        let mut bytes = roster(vec![member(1)]).to_bytes();
        let last = bytes.len() - 1;
        bytes[last] = 2;
        assert!(Payload::from_bytes(&bytes).is_err());
        let long = payload(Body::GroupInvite {
            group: [1; 16],
            name: "x".repeat(MAX_GROUP_NAME_CHARS + 1),
        });
        assert!(Payload::from_bytes(&long.to_bytes()).is_err());
        assert_eq!(format!("{:?}", member(1)), "RosterMember(..)");
    }

    #[test]
    fn oversize_unknown_and_malformed_are_refused() {
        let long = payload(Body::Text("x".repeat(MAX_TEXT_CHARS + 1)));
        assert!(Payload::from_bytes(&long.to_bytes()).is_err());
        let ok = payload(Body::Text("é".repeat(MAX_TEXT_CHARS)));
        assert!(Payload::from_bytes(&ok.to_bytes()).is_ok());
        let mut bytes = payload(Body::Text("hi".into())).to_bytes();
        bytes[24] = 9; // the type byte
        assert!(Payload::from_bytes(&bytes).is_err());
        // Not UTF-8.
        let mut bad = payload(Body::Text("hi".into())).to_bytes();
        let last = bad.len() - 1;
        bad[last] = 0xff;
        assert!(Payload::from_bytes(&bad).is_err());
        // Trailing bytes.
        let mut extra = payload(Body::Text("hi".into())).to_bytes();
        extra.push(0);
        assert!(Payload::from_bytes(&extra).is_err());
        // Envelopes: wrong version, wrong kind.
        assert!(Envelope::from_bytes(&[2, 0, 0]).is_err());
        assert!(Envelope::from_bytes(&[1, 2, 0]).is_err());
        // Relays: too many, repeated, or not a host and port.
        for relays in [
            vec!["a:1", "b:2", "c:3", "d:4"],
            vec!["a:1", "a:1"],
            vec!["a b:1"],
            vec![""],
            // A change to none at all.
            vec![],
        ] {
            let body = Body::Relays {
                version: 1,
                relays: relays.into_iter().map(String::from).collect(),
                addresses: Vec::new(),
            };
            assert!(Payload::from_bytes(&payload(body).to_bytes()).is_err());
        }
        assert!(!valid_relay(&"a".repeat(MAX_RELAY_CHARS + 1)));
        assert!(valid_relay(&"a".repeat(MAX_RELAY_CHARS)));
        // Debug output shows no content.
        assert_eq!(format!("{:?}", Body::Text("secret".into())), "Text(..)");
    }

    proptest::proptest! {
        #[test]
        fn decoding_never_panics(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512)) {
            let _ = Payload::from_bytes(&bytes);
            let _ = Envelope::from_bytes(&bytes);
        }

        #[test]
        fn text_round_trips(text in "\\PC{0,200}") {
            let p = payload(Body::Text(text));
            proptest::prop_assert_eq!(Payload::from_bytes(&p.to_bytes()).unwrap(), p);
        }
    }
}
