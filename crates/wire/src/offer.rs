//! The self-custody swap board (`docs/design/self-custody-swap-ui.md`):
//! offers to swap KSTD for BTC or LTC, posted on the chat relays, and the
//! messages that start a swap from one.
//!
//! **Rooms.** Three public rooms of their own, apart from the chat
//! channels (`room`), so nothing here can crowd out a conversation or the
//! other way round, and each keeps its messages as long as they matter:
//! - [`SwapRoom::Offers`]: offers, their withdrawals and "taken" notes, and
//!   the team's posting-fee setting ([`Body::Fee`]); a week.
//! - [`SwapRoom::Accepts`]: a taker's accept of one offer; a day.
//! - [`SwapRoom::Presence`]: a maker's "still here" for an open offer, at
//!   most every [`PRESENCE_SECS`]; [`PRESENCE_RETENTION_SECS`]. Kept apart
//!   so that heartbeats, the most frequent message, never push an offer
//!   out of a full room.
//!
//! **Keys.** Each offer is signed by a key of its own, made for it and
//! never used again: the offer names a swap key that later shows on chain,
//! so one key across offers would link a wallet's swaps to each other (and
//! the chat rooms' room key must never sign one, or it would link chat to
//! coins). The same goes for each accept. So nobody else can tell two
//! offers come from one wallet: the "one live offer per wallet" rule is the
//! posting wallet's own, and what limits a spammer is the posting fee, one
//! fee payment per offer ([`fee_commitment`]).
//!
//! **The posting fee.** An offer names a KSTD transaction, in a block, that
//! pays the dev fund at least the fee in force and carries
//! [`fee_commitment`] of the offer's key in a data output. The amount is
//! the network's default ([`default_fee`]) until the team signs a
//! [`Body::Fee`] in the offers room; the newest such setting wins. Checking
//! the transaction needs the chain, so it is the wallet's job, not
//! [`check`]'s (a relay stores an offer without it).
//!
//! Everything here comes from strangers. [`check`] is the one gate, on the
//! relay (before storing) and in the wallet (before showing): size first,
//! then the format, then the rules, then the signature.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
pub use keystead_consensus::Network;

use crate::relay::MailboxProof;
use crate::room::team_keys;

/// The format's version: the first byte of every swap-board message.
pub const VERSION: u8 = 1;
/// What every swap-board message's signature starts with.
pub const DOMAIN: &[u8] = b"KSTD/swap-board/v1";
/// What a message's ID hashes, before its encoding.
const ID_DOMAIN: &[u8] = b"KSTD/swap-board-id/v1";
/// What a room's relay ID hashes.
const ROOM_ID_DOMAIN: &[u8] = b"KSTD/swap-room/v1";
/// What a posting fee's commitment hashes.
const FEE_DOMAIN: &[u8] = b"KSTD/swap-offer-fee/v1";
/// The longest message: an offer (the largest body) with its header,
/// author and signature, rounded up.
pub const MAX_SWAP_MESSAGE: usize = 512;
/// An offer is live at most this long after it was posted (owner,
/// 2026-11-25): a week.
pub const MAX_OFFER_SECS: u64 = 7 * 24 * 60 * 60;
/// How far ahead of the reader's clock a message may be dated.
pub const MAX_FUTURE_SECS: u64 = 60 * 60;
/// A maker's wallet says it is still there this often while its offer is
/// open...
pub const PRESENCE_SECS: u64 = 5 * 60;
/// ...and counts as online while its last word is at most this old (two
/// missed heartbeats and some).
pub const ONLINE_SECS: u64 = 12 * 60;
/// How long the presence room's messages are kept and read.
pub const PRESENCE_RETENTION_SECS: u64 = 15 * 60;
/// How long the accepts room's messages are kept and read: an accept the
/// maker hasn't confirmed within [`CONFIRM_SECS`] has lapsed anyway.
pub const ACCEPT_RETENTION_SECS: u64 = 24 * 60 * 60;
/// How long the offers room's messages are kept and read: an offer's
/// longest life, and an hour for clocks.
pub const OFFER_RETENTION_SECS: u64 = MAX_OFFER_SECS + 60 * 60;
/// A maker confirms an accept within this long, or it lapses (owner,
/// 2026-11-25): the taker's wallet stops waiting and nothing of the
/// taker's was ever locked.
pub const CONFIRM_SECS: u64 = 10 * 60;
/// The largest amount an offer can name, in base units: what a swap note
/// can carry (`MAX_SWAP_AMOUNT` in wallet-core).
pub const MAX_AMOUNT: u64 = (1 << 48) - 1;
/// The first lock's window is at least an hour and at most three days, in
/// time: shorter leaves no room to act, longer ties coins up for nothing.
pub const MIN_FIRST_SECS: u64 = 60 * 60;
pub const MAX_FIRST_SECS: u64 = 3 * 24 * 60 * 60;
/// The posting fee the team can set, at most, in KSTD base units (1 KSTD):
/// a bound so a mistyped setting can't price everyone off the board.
pub const MAX_FEE: u64 = 100_000_000;

/// One of the board's rooms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwapRoom {
    Offers,
    Accepts,
    Presence,
}

impl SwapRoom {
    pub const ALL: [SwapRoom; 3] = [SwapRoom::Offers, SwapRoom::Accepts, SwapRoom::Presence];

    fn code(self) -> u8 {
        match self {
            SwapRoom::Offers => 1,
            SwapRoom::Accepts => 2,
            SwapRoom::Presence => 3,
        }
    }

    /// How long its messages are kept, and how old one may be when read.
    pub fn retention(self) -> u64 {
        match self {
            SwapRoom::Offers => OFFER_RETENTION_SECS,
            SwapRoom::Accepts => ACCEPT_RETENTION_SECS,
            SwapRoom::Presence => PRESENCE_RETENTION_SECS,
        }
    }
}

/// The coin an offer swaps KSTD for. Never XMR: Monero has no scripts to
/// lock against (owner, 2026-11-25).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Coin {
    Btc,
    Ltc,
}

impl Coin {
    fn code(self) -> u8 {
        match self {
            Coin::Btc => 1,
            Coin::Ltc => 2,
        }
    }

    fn from_code(code: u8) -> Option<Coin> {
        [Coin::Btc, Coin::Ltc]
            .into_iter()
            .find(|c| c.code() == code)
    }

    /// Its target block time, for comparing windows in time.
    pub fn block_secs(self) -> u64 {
        match self {
            Coin::Btc => 600,
            Coin::Ltc => 150,
        }
    }
}

/// KSTD's target block time.
pub const KSTD_BLOCK_SECS: u64 = 60;

/// An offer: the maker's terms, which a taker takes as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The maker gives KSTD and gets `coin` (else the other way round).
    pub maker_gives_kstd: bool,
    pub coin: Coin,
    /// In base units, above zero, at most [`MAX_AMOUNT`].
    pub kstd_amount: u64,
    pub coin_amount: u64,
    /// The maker's swap key for this swap, compressed secp256k1 (checked
    /// by the wallet when it builds the locks).
    pub maker_key: [u8; 33],
    /// `SHA256` of the maker's secret.
    pub hash: [u8; 32],
    /// The first lock's window (the maker's, on the chain of what the
    /// maker gives), in that chain's blocks.
    pub maker_window: u32,
    /// The second lock's window (the taker's), in its chain's blocks.
    pub taker_window: u32,
    /// When it stops being live (Unix seconds): after its time, at most
    /// [`MAX_OFFER_SECS`] after.
    pub expires: u64,
    /// The KSTD transaction that paid its posting fee, and its block's
    /// height.
    pub fee_txid: [u8; 32],
    pub fee_height: u64,
}

impl Offer {
    /// The chains of the first and second lock: the maker's lock is on the
    /// chain of what the maker gives.
    fn block_secs(&self) -> (u64, u64) {
        if self.maker_gives_kstd {
            (KSTD_BLOCK_SECS, self.coin.block_secs())
        } else {
            (self.coin.block_secs(), KSTD_BLOCK_SECS)
        }
    }

    /// The windows are workable: the first within [`MIN_FIRST_SECS`] and
    /// [`MAX_FIRST_SECS`] in time, the second above zero and at most half
    /// the first's (ADR 0088 #12, the rule `start_swap` holds a swap to).
    pub fn windows_hold(&self) -> bool {
        let (first, second) = self.block_secs();
        let first_secs = u64::from(self.maker_window) * first;
        let second_secs = u64::from(self.taker_window) * second;
        (MIN_FIRST_SECS..=MAX_FIRST_SECS).contains(&first_secs)
            && self.taker_window > 0
            && second_secs.saturating_mul(2) <= first_secs
    }
}

/// A taker's accept: the swap key and lock timeouts it will swap with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accept {
    /// The ID of the offer taken.
    pub offer: [u8; 32],
    /// The taker's swap key for this swap, compressed secp256k1.
    pub taker_key: [u8; 33],
    /// The two locks' timeouts as `SwapTerms` has them: a KSTD lock's
    /// wait in blocks (relative), a BTC or LTC lock's block height
    /// (absolute), which the taker worked out from its tip and the offer's
    /// window and the maker checks against its own before locking.
    pub maker_timeout: u32,
    pub taker_timeout: u32,
}

/// What a swap-board message says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// An offer (in the offers room).
    Offer(Offer),
    /// "My offer with this ID is off" (offers room, by the offer's key).
    Withdraw { offer: [u8; 32] },
    /// "My offer went to the accept with this ID" (offers room, by the
    /// offer's key): other takers stop waiting, and it leaves the board.
    Taken { offer: [u8; 32], accept: [u8; 32] },
    /// An accept (in the accepts room).
    Accept(Accept),
    /// "I'm still here for this offer" (presence room, by the offer's key).
    Present { offer: [u8; 32] },
    /// The posting fee from now on, in KSTD base units (offers room, by a
    /// team key only).
    Fee { units: u64 },
}

impl Body {
    fn kind(&self) -> u8 {
        match self {
            Body::Offer(_) => 1,
            Body::Withdraw { .. } => 2,
            Body::Taken { .. } => 3,
            Body::Accept(_) => 4,
            Body::Present { .. } => 5,
            Body::Fee { .. } => 6,
        }
    }

    /// The room it belongs in.
    pub fn room(&self) -> SwapRoom {
        match self {
            Body::Offer(_) | Body::Withdraw { .. } | Body::Taken { .. } | Body::Fee { .. } => {
                SwapRoom::Offers
            }
            Body::Accept(_) => SwapRoom::Accepts,
            Body::Present { .. } => SwapRoom::Presence,
        }
    }
}

/// A swap-board message before it is signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub network: Network,
    /// When the author says it was written (Unix seconds).
    pub time: u64,
    pub body: Body,
}

fn network_code(network: Network) -> u8 {
    match network {
        Network::Mainnet => 1,
        Network::Testnet => 2,
        Network::Regtest => 3,
    }
}

fn network_from_code(code: u8) -> Option<Network> {
    Network::ALL
        .into_iter()
        .find(|network| network_code(*network) == code)
}

impl Draft {
    fn encode_unsigned(&self, author: &[u8; 32], out: &mut Vec<u8>) {
        out.push(VERSION);
        out.push(network_code(self.network));
        out.push(self.body.kind());
        self.time.encode(out);
        match &self.body {
            Body::Offer(o) => {
                out.push(u8::from(o.maker_gives_kstd));
                out.push(o.coin.code());
                o.kstd_amount.encode(out);
                o.coin_amount.encode(out);
                o.maker_key.encode(out);
                o.hash.encode(out);
                o.maker_window.encode(out);
                o.taker_window.encode(out);
                o.expires.encode(out);
                o.fee_txid.encode(out);
                o.fee_height.encode(out);
            }
            Body::Withdraw { offer } | Body::Present { offer } => offer.encode(out),
            Body::Taken { offer, accept } => {
                offer.encode(out);
                accept.encode(out);
            }
            Body::Accept(a) => {
                a.offer.encode(out);
                a.taker_key.encode(out);
                a.maker_timeout.encode(out);
                a.taker_timeout.encode(out);
            }
            Body::Fee { units } => units.encode(out),
        }
        author.encode(out);
    }

    /// Signs it with `key`.
    pub fn sign(self, key: &SigningKey) -> SwapMessage {
        let author = key.verifying_key().to_bytes();
        let mut unsigned = Vec::new();
        self.encode_unsigned(&author, &mut unsigned);
        let signature = key.sign(&signed_message(&unsigned)).to_bytes();
        SwapMessage {
            draft: self,
            author,
            signature,
        }
    }
}

fn signed_message(unsigned: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(DOMAIN.len() + unsigned.len());
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(unsigned);
    out
}

/// A signed swap-board message, as posted to relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapMessage {
    pub draft: Draft,
    /// The Ed25519 public key that signed it.
    pub author: [u8; 32],
    pub signature: [u8; 64],
}

impl SwapMessage {
    fn unsigned(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.draft.encode_unsigned(&self.author, &mut out);
        out
    }

    /// What it is known by: a hash of everything but the signature, so
    /// the same message signed again is the same message.
    pub fn id(&self) -> [u8; 32] {
        let unsigned = self.unsigned();
        let mut data = Vec::with_capacity(ID_DOMAIN.len() + unsigned.len());
        data.extend_from_slice(ID_DOMAIN);
        data.extend_from_slice(&unsigned);
        Hash256::sha256(&data).0
    }

    /// Signed by one of its network's team keys.
    pub fn by_team(&self) -> bool {
        team_keys(self.draft.network).contains(&self.author)
    }

    fn signature_holds(&self) -> bool {
        let Ok(key) = VerifyingKey::from_bytes(&self.author) else {
            return false;
        };
        key.verify_strict(
            &signed_message(&self.unsigned()),
            &Signature::from_bytes(&self.signature),
        )
        .is_ok()
    }
}

impl Encode for SwapMessage {
    fn encode(&self, out: &mut Vec<u8>) {
        self.draft.encode_unsigned(&self.author, out);
        self.signature.encode(out);
    }
}

impl Decode for SwapMessage {
    /// The format only; [`check`] applies the rules and the signature.
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if r.u8()? != VERSION {
            return Err(DecodeError::Invalid("swap-board message version"));
        }
        let network = network_from_code(r.u8()?).ok_or(DecodeError::Invalid("network"))?;
        let kind = r.u8()?;
        let time = r.u64()?;
        let body = match kind {
            1 => {
                let maker_gives_kstd = match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(DecodeError::Invalid("offer direction")),
                };
                let coin = Coin::from_code(r.u8()?).ok_or(DecodeError::Invalid("offer coin"))?;
                Body::Offer(Offer {
                    maker_gives_kstd,
                    coin,
                    kstd_amount: r.u64()?,
                    coin_amount: r.u64()?,
                    maker_key: r.array()?,
                    hash: r.array()?,
                    maker_window: r.u32()?,
                    taker_window: r.u32()?,
                    expires: r.u64()?,
                    fee_txid: r.array()?,
                    fee_height: r.u64()?,
                })
            }
            2 => Body::Withdraw { offer: r.array()? },
            3 => Body::Taken {
                offer: r.array()?,
                accept: r.array()?,
            },
            4 => Body::Accept(Accept {
                offer: r.array()?,
                taker_key: r.array()?,
                maker_timeout: r.u32()?,
                taker_timeout: r.u32()?,
            }),
            5 => Body::Present { offer: r.array()? },
            6 => Body::Fee { units: r.u64()? },
            _ => return Err(DecodeError::Invalid("swap-board message kind")),
        };
        Ok(SwapMessage {
            draft: Draft {
                network,
                time,
                body,
            },
            author: r.array()?,
            signature: r.array()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OfferError {
    #[error("the message is too large")]
    TooLarge,
    #[error("the message is malformed: {0}")]
    Malformed(#[from] DecodeError),
    #[error("the message is for another network")]
    WrongNetwork,
    #[error("that kind of message doesn't belong in this room")]
    WrongRoom,
    #[error("only the Keystead team sets the posting fee")]
    NotTeam,
    #[error("the message is dated in the future")]
    FromTheFuture,
    #[error("the message is too old")]
    TooOld,
    #[error("an offer must say what it swaps: amounts above zero and not too large")]
    BadAmount,
    #[error("an offer can be open for at most a week")]
    BadExpiry,
    #[error("the offer's lock times don't work")]
    BadWindows,
    #[error("that posting fee is out of range")]
    BadFee,
    #[error("the signature doesn't hold")]
    BadSignature,
}

/// Checks `bytes`, a message filed in `room` on `network`, read at `now`,
/// dated no earlier than `oldest` when given. The only way a swap-board
/// message is accepted, by relays and wallets alike. The posting fee's
/// transaction is the wallet's to check (it needs the chain).
pub fn check(
    bytes: &[u8],
    network: Network,
    room: SwapRoom,
    now: u64,
    oldest: Option<u64>,
) -> Result<SwapMessage, OfferError> {
    if bytes.len() > MAX_SWAP_MESSAGE {
        return Err(OfferError::TooLarge);
    }
    let message = SwapMessage::from_bytes(bytes)?;
    let draft = &message.draft;
    if draft.network != network {
        return Err(OfferError::WrongNetwork);
    }
    if draft.body.room() != room {
        return Err(OfferError::WrongRoom);
    }
    if draft.time > now.saturating_add(MAX_FUTURE_SECS) {
        return Err(OfferError::FromTheFuture);
    }
    if oldest.is_some_and(|oldest| draft.time < oldest) {
        return Err(OfferError::TooOld);
    }
    match &draft.body {
        Body::Offer(o) => {
            let amount_ok = |a: u64| (1..=MAX_AMOUNT).contains(&a);
            if !amount_ok(o.kstd_amount) || !amount_ok(o.coin_amount) {
                return Err(OfferError::BadAmount);
            }
            if o.expires <= draft.time || o.expires - draft.time > MAX_OFFER_SECS {
                return Err(OfferError::BadExpiry);
            }
            if !o.windows_hold() {
                return Err(OfferError::BadWindows);
            }
        }
        Body::Fee { units } => {
            if *units > MAX_FEE {
                return Err(OfferError::BadFee);
            }
            if !message.by_team() {
                return Err(OfferError::NotTeam);
            }
        }
        _ => {}
    }
    if !message.signature_holds() {
        return Err(OfferError::BadSignature);
    }
    Ok(message)
}

/// The relay ID a room's messages are filed under, the same on every relay
/// (public, so nothing is salted), and never a chat room's (another
/// domain).
pub fn room_relay_id(network: Network, room: SwapRoom) -> [u8; 32] {
    let mut data = Vec::with_capacity(ROOM_ID_DOMAIN.len() + 2);
    data.extend_from_slice(ROOM_ID_DOMAIN);
    data.push(network_code(network));
    data.push(room.code());
    Hash256::sha256(&data).0
}

/// The room whose relay ID is `id`, if any.
pub fn room_of(network: Network, id: &[u8; 32]) -> Option<SwapRoom> {
    SwapRoom::ALL
        .into_iter()
        .find(|room| room_relay_id(network, *room) == *id)
}

/// What a fetch names to read a room: its relay ID with an all-zero
/// signature, as the chat rooms (`room::room_reader`).
pub fn room_reader(network: Network, room: SwapRoom) -> MailboxProof {
    MailboxProof {
        public: room_relay_id(network, room),
        signature: [0; 64],
    }
}

/// What the posting fee's data output holds for an offer signed by
/// `author`: binds one fee payment to one offer key, so a payment can't be
/// named by offers of other keys.
pub fn fee_commitment(network: Network, author: &[u8; 32]) -> [u8; 32] {
    let mut data = Vec::with_capacity(FEE_DOMAIN.len() + 33);
    data.extend_from_slice(FEE_DOMAIN);
    data.push(network_code(network));
    data.extend_from_slice(author);
    Hash256::sha256(&data).0
}

/// The posting fee until the team sets one, in KSTD base units: 0.01 KSTD
/// (owner, 2026-11-25), on every network. A default, not a rule: the
/// newest [`Body::Fee`] the team signs replaces it.
pub fn default_fee(_network: Network) -> u64 {
    1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const NOW: u64 = 1_800_000_000;
    const NET: Network = Network::Regtest;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn team() -> SigningKey {
        let secret = Hash256::sha256(crate::room::REGTEST_TEAM_TEST_PHRASE.as_bytes()).0;
        SigningKey::from_bytes(&secret)
    }

    fn offer() -> Offer {
        Offer {
            maker_gives_kstd: true,
            coin: Coin::Btc,
            kstd_amount: 100 * 100_000_000,
            coin_amount: 214_000,
            maker_key: [2; 33],
            hash: [7; 32],
            // 24 hours of KSTD blocks, then 12 of Bitcoin's.
            maker_window: 1_440,
            taker_window: 72,
            expires: NOW + 3 * 24 * 60 * 60,
            fee_txid: [9; 32],
            fee_height: 1_000,
        }
    }

    fn signed(body: Body, by: &SigningKey) -> SwapMessage {
        Draft {
            network: NET,
            time: NOW,
            body,
        }
        .sign(by)
    }

    fn checked(m: &SwapMessage) -> Result<SwapMessage, OfferError> {
        check(&m.to_bytes(), NET, m.draft.body.room(), NOW, Some(NOW - 60))
    }

    #[test]
    fn every_kind_round_trips_and_checks() {
        let o = signed(Body::Offer(offer()), &key(1));
        let bodies = [
            Body::Offer(offer()),
            Body::Withdraw { offer: o.id() },
            Body::Taken {
                offer: o.id(),
                accept: [3; 32],
            },
            Body::Accept(Accept {
                offer: o.id(),
                taker_key: [3; 33],
                maker_timeout: 1_440,
                taker_timeout: 900_072,
            }),
            Body::Present { offer: o.id() },
        ];
        for body in bodies {
            let m = signed(body, &key(1));
            assert!(m.to_bytes().len() <= MAX_SWAP_MESSAGE);
            assert_eq!(checked(&m), Ok(m.clone()));
        }
        let fee = signed(Body::Fee { units: 500_000 }, &team());
        assert_eq!(checked(&fee), Ok(fee.clone()));
    }

    #[test]
    fn only_the_team_sets_the_fee_and_within_bounds() {
        let anyone = signed(Body::Fee { units: 1 }, &key(1));
        assert_eq!(checked(&anyone), Err(OfferError::NotTeam));
        let too_dear = signed(Body::Fee { units: MAX_FEE + 1 }, &team());
        assert_eq!(checked(&too_dear), Err(OfferError::BadFee));
        let zero = signed(Body::Fee { units: 0 }, &team());
        assert!(checked(&zero).is_ok(), "the team can make posting free");
    }

    #[test]
    fn a_message_in_the_wrong_room_or_network_is_refused() {
        let o = signed(Body::Offer(offer()), &key(1));
        for room in [SwapRoom::Accepts, SwapRoom::Presence] {
            assert_eq!(
                check(&o.to_bytes(), NET, room, NOW, None),
                Err(OfferError::WrongRoom)
            );
        }
        assert_eq!(
            check(&o.to_bytes(), Network::Testnet, SwapRoom::Offers, NOW, None),
            Err(OfferError::WrongNetwork)
        );
    }

    #[test]
    fn offers_live_at_most_a_week_and_expire_after_they_are_posted() {
        let mut o = offer();
        o.expires = NOW + MAX_OFFER_SECS;
        assert!(checked(&signed(Body::Offer(o.clone()), &key(1))).is_ok());
        o.expires += 1;
        assert_eq!(
            checked(&signed(Body::Offer(o.clone()), &key(1))),
            Err(OfferError::BadExpiry)
        );
        o.expires = NOW;
        assert_eq!(
            checked(&signed(Body::Offer(o), &key(1))),
            Err(OfferError::BadExpiry)
        );
    }

    #[test]
    fn amounts_and_windows_are_bounded() {
        for (kstd, coin) in [(0, 1), (1, 0), (MAX_AMOUNT + 1, 1), (1, MAX_AMOUNT + 1)] {
            let mut o = offer();
            o.kstd_amount = kstd;
            o.coin_amount = coin;
            assert_eq!(
                checked(&signed(Body::Offer(o), &key(1))),
                Err(OfferError::BadAmount)
            );
        }
        // The second lock longer than half the first, in time: 73 Bitcoin
        // blocks is 12h10m against 24h.
        let mut o = offer();
        o.taker_window = 73;
        assert_eq!(
            checked(&signed(Body::Offer(o), &key(1))),
            Err(OfferError::BadWindows)
        );
        // The other direction: the first lock on Litecoin (150 s blocks).
        let mut o = offer();
        o.maker_gives_kstd = false;
        o.coin = Coin::Ltc;
        o.maker_window = 576; // 24 hours
        o.taker_window = 720; // 12 hours of KSTD
        assert!(checked(&signed(Body::Offer(o.clone()), &key(1))).is_ok());
        o.maker_window = 23; // under an hour
        o.taker_window = 1;
        assert_eq!(
            checked(&signed(Body::Offer(o.clone()), &key(1))),
            Err(OfferError::BadWindows)
        );
        o.maker_window = 1_729; // over three days
        assert_eq!(
            checked(&signed(Body::Offer(o.clone()), &key(1))),
            Err(OfferError::BadWindows)
        );
        o.maker_window = 576;
        o.taker_window = 0;
        assert_eq!(
            checked(&signed(Body::Offer(o), &key(1))),
            Err(OfferError::BadWindows)
        );
    }

    #[test]
    fn forged_future_and_old_messages_are_refused() {
        let o = signed(Body::Offer(offer()), &key(1));
        let mut forged = o.clone();
        forged.author = key(2).verifying_key().to_bytes();
        assert_eq!(checked(&forged), Err(OfferError::BadSignature));
        let mut changed = o.clone();
        if let Body::Offer(inner) = &mut changed.draft.body {
            inner.coin_amount += 1;
        }
        assert_eq!(checked(&changed), Err(OfferError::BadSignature));
        let future = Draft {
            network: NET,
            time: NOW + MAX_FUTURE_SECS + 1,
            body: Body::Present { offer: o.id() },
        }
        .sign(&key(1));
        assert_eq!(checked(&future), Err(OfferError::FromTheFuture));
        let old = Draft {
            network: NET,
            time: NOW - 61,
            body: Body::Present { offer: o.id() },
        }
        .sign(&key(1));
        assert_eq!(checked(&old), Err(OfferError::TooOld));
    }

    #[test]
    fn rooms_are_apart_from_each_other_and_from_chat() {
        let mut ids = std::collections::BTreeSet::new();
        for network in Network::ALL {
            for room in SwapRoom::ALL {
                let id = room_relay_id(network, room);
                assert_eq!(room_of(network, &id), Some(room));
                assert!(ids.insert(id));
            }
            for room in crate::room::Room::ALL {
                assert!(ids.insert(crate::room::room_relay_id(network, room)));
            }
        }
    }

    #[test]
    fn the_fee_commitment_binds_key_and_network() {
        let a = key(1).verifying_key().to_bytes();
        let b = key(2).verifying_key().to_bytes();
        assert_ne!(fee_commitment(NET, &a), fee_commitment(NET, &b));
        assert_ne!(
            fee_commitment(NET, &a),
            fee_commitment(Network::Testnet, &a)
        );
        assert_eq!(default_fee(NET), 1_000_000, "0.01 KSTD");
    }

    proptest! {
        // Hostile bytes never panic and never pass without a signature.
        #[test]
        fn any_bytes_are_safe(bytes in proptest::collection::vec(any::<u8>(), 0..600)) {
            for room in SwapRoom::ALL {
                let _ = check(&bytes, NET, room, NOW, None);
            }
        }

        #[test]
        fn any_corruption_is_refused(at in 0usize..400, flip in 1u8..=255) {
            let m = signed(Body::Offer(offer()), &key(1));
            let mut bytes = m.to_bytes();
            let at = at % bytes.len();
            bytes[at] ^= flip;
            prop_assert!(check(&bytes, NET, SwapRoom::Offers, NOW, None).is_err());
        }
    }
}
