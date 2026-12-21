//! The running node: shared chain and mempool state plus peer connections.
//!
//! Lock order, to rule out deadlocks: `chain`, then `mempool`, then `peers`.
//! Never take an earlier lock while holding a later one. `connections`, a
//! peer's outbox, an address group's state (`groups` and each entry),
//! `recent_rejects` and `seed_builds` are leaves: nothing else is locked
//! while one is held, and so is the chat relay's store (ADR 0038).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::block::{DigestedHeader, ProvenHeader, HEADER_SIZE};
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::{admissible_ranks, Vote, COMMITTEE_SIZE};
use keystead_consensus::{Block, OutPoint, Params, Tx};
use keystead_relay::Relay;
use keystead_transport::{accept, connect, DeadlineReader, SecureWriter, StaticKey};
use keystead_wire::relay::{envelope_hash, PostResult};

use crate::addrbook::AddrBook;
use crate::attest::AttestationPool;
use crate::chain::{Accepted, Chain, ChainError, FinalityDuty};
use crate::kept::{self, KeptPeer, Seen, Step};
use crate::limits::{RecentRejects, RetryLater, SeedBuildLimit};
use crate::mempool::{Mempool, MempoolError};
use crate::message::{
    ChainStats, FilterEntry, Message, NetAddr, WireError, MAX_ADDRS, MAX_FILTERS,
    MAX_FILTERS_BYTES, MAX_HEADERS, MAX_HEADERS_BYTES, MAX_INV, MAX_MEMPOOL_IDS,
};
use crate::outbox::{deadline_for, DeadlineWriter, Outbox, QueueError};
use crate::presync::{take_unasked, Next, Presync, PresyncError, LIMITS, NEAR_TIP};
use crate::rpc::Bucket;
use keystead_consensus::ffg::{Attestation, VoteData};
use keystead_wire::{
    announced_protocol, negotiated_protocol, version_nonce, HANDSHAKE_PROTOCOL,
    MIN_PROTOCOL_VERSION, PROOF_BOUND_ID_PROTOCOL, STATS_PROTOCOL, VERSION_FIELD_PROTOCOL,
};

use crate::netstats::{SeedCounter, StatsOut};

/// Backup voters, beyond the committee, whose votes we will hold: ten
/// minutes' worth of 30-second steps. If a block has gone that long without
/// three votes from its first 25 voters, more backups are unlikely to help.
const MAX_BACKUPS_HELD: usize = 20;
/// Votes from one peer that could never be valid before we drop it.
const MAX_BAD_VOTES: u32 = 20;
/// How far past the tip block's epoch (its height over L, not the next
/// block's) a relayed vote that doesn't fit the tip may target and still be
/// kept as evidence (ADR 0080): a branch a little ahead of ours, or a block
/// not here yet, but not a key's votes far ahead.
const FOREIGN_EPOCHS_AHEAD: u64 = 2;
/// How far below the tip's epoch such a vote may target (review H1): the
/// window is as many targets as the evidence gatherer keeps per key, so a
/// vote inside it is either held (a repeat costs no signature check) or
/// new, never dropped at once after its check.
const FOREIGN_EPOCHS_BEHIND: u64 = crate::evidence::VOTES_PER_KEY as u64 - FOREIGN_EPOCHS_AHEAD - 1;
/// Block votes one peer may send a second, and the burst (ADR 0079): a
/// tip's committee and backups many times over.
pub const PEER_BLOCK_VOTE_RATE: (u64, u64) = (100, 1_000);
/// Finality votes one peer may send a second, and the burst: a node
/// rebroadcasting a full pool ([`crate::attest::MAX_HELD`]) every half
/// minute stays within it (review H1).
pub const PEER_FINALITY_VOTE_RATE: (u64, u64) = (2_000, 60_000);
/// Evidence one peer may make us check a second, and the burst (ADR 0080):
/// each piece can cost dozens of pairings to check, and a rebroadcast of
/// every piece a node holds (64 at most) fits in the burst. Pieces held
/// already aren't counted (review M2).
pub const PEER_EVIDENCE_RATE: (u64, u64) = (1, 64);
/// Relayed votes for another branch one peer may make us check a second,
/// and the burst (ADR 0080, review H1): a peer on another branch
/// rebroadcasting its whole pool ([`crate::attest::MAX_HELD`]) fits in the
/// burst; repeats of votes held aren't counted.
pub const PEER_FOREIGN_VOTE_RATE: (u64, u64) = (100, 60_000);
/// Peers in distinct network groups that must show our tip before a
/// restored wallet signs finality votes (ADR 0079; the light client's
/// stale quorum, header-v4 §4.5).
pub const CONFIRMING_GROUPS: usize = 4;
/// Release-pinned seeds that must show our tip for a key's first watch to
/// begin without [`CONFIRMING_GROUPS`], before the long watch (ADR 0120).
pub const CONFIRMING_SEEDS: usize = 2;
/// How far back a peer's branch may leave ours and still count as a race
/// for the latest blocks rather than a conflicting branch (ADR 0120):
/// deeper than [`CONFIRM_WITHIN`], and the walk back stops after this many
/// blocks (a branch leaving deeper conflicts all the same).
const CONFLICT_WALK: u64 = 64;
/// The most blocks one conflict check walks, whatever a peer claims.
const MAX_CONFLICT_STEPS: u64 = 4_096;
/// How far a peer's announced tip may be below ours and still confirm it.
const CONFIRM_WITHIN: u64 = 6;
/// Bits a committee can need, in bytes, with room: a registry of 2^20
/// validators over 18 committees.
const MAX_COMMITTEE_BYTES: usize = 8_192;
/// Blocks older than this aren't scanned for who voted (wallets sign only
/// on a live chain).
const RECENT_BLOCK_SECS: u64 = 2 * 3_600;

/// The voters for a tip in voting order, or `None` when voting is inactive.
type TipVoters = Option<Arc<Vec<Stake>>>;
/// The finality keys banned in the tip's finality state: a burned stake's
/// votes are invalid from the block after the burn (`finality.md` §8).
type TipBanned = Arc<BTreeSet<keystead_consensus::bls::FfgKey>>;

/// Why a finality vote was refused ([`Node::submit_attestation`]).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AttestationError {
    #[error("a relayed finality vote must have exactly one signer")]
    NotSingle,
    #[error("the finality vote can't go in the next block: {0}")]
    Invalid(String),
    #[error("the finality vote's signature is invalid")]
    BadSignature,
    #[error("the relayed finality vote names a key its committee position doesn't")]
    WrongKey,
    #[error("could not read chain state: {0}")]
    Chain(String),
}

impl AttestationError {
    /// True for votes no honest relay would send: an honest node checked
    /// the signature against the key it names. A key its position doesn't
    /// name isn't counted (review L4): it costs no signature check, and
    /// whether sibling tips can map a position differently isn't settled.
    fn is_misbehaviour(&self) -> bool {
        matches!(
            self,
            AttestationError::NotSingle | AttestationError::BadSignature
        )
    }
}

/// Why relayed evidence was refused ([`Node::submit_evidence`]). Evidence
/// this chain merely can't take (its keys burned, or not proven here) is
/// not an error: an honest peer on another branch can send it.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    /// A malformed piece, a bad key or a bad signature: no honest node
    /// relays it.
    #[error("the evidence is invalid: {0}")]
    Invalid(&'static str),
    #[error("could not read chain state: {0}")]
    Chain(String),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum VoteError {
    #[error("vote is not for the current best block")]
    NotForTip,
    #[error("voting is not active")]
    VotingInactive,
    #[error("that stake is not due to vote on this block")]
    NotDue,
    #[error("vote signature is invalid")]
    BadSignature,
    #[error("that stake was burned and can no longer vote")]
    Burned,
    #[error("could not read chain state: {0}")]
    Chain(String),
}

impl VoteError {
    /// True for votes no honest wallet would send. (A vote for a block
    /// that is not our tip is just a race, and is not held against anyone.)
    fn is_misbehaviour(&self) -> bool {
        matches!(
            self,
            VoteError::NotDue | VoteError::BadSignature | VoteError::Burned
        )
    }
}

/// Fully connected peers (nodes; clients are counted apart).
pub const MAX_PEERS: usize = 32;
/// Inbound peers may not take every slot, so an attacker who fills them
/// cannot stop us from dialing out to honest nodes.
pub const MAX_INBOUND: usize = 24;
/// Clients (light wallets and chat apps, ADR 0048) connected at once, apart
/// from the peer slots: a few addresses claiming to be clients can't take
/// the slots of nodes, nor the other way round.
pub const MAX_CLIENTS: usize = 64;
/// Chat connections from one IP address: a household behind one router has
/// a few wallets, each with a chat connection per seed and one more while
/// sending to a contact (ADR 0102's 8, owner 2026-11-01, now for chat
/// alone: ADR 0102 #1 counts it apart from light mode).
pub const MAX_CHAT_CLIENTS_PER_IP: usize = 8;
/// Light-mode connections from one IP address, counted apart from chat
/// (ADR 0102 #1): one per light-mode wallet, so four wallets behind one
/// router, and chat can't use up their room nor they chat's.
pub const MAX_LIGHT_CLIENTS_PER_IP: usize = 4;
/// Inbound sockets still in their handshake, at once (pentest F-9). Past
/// it a new one evicts the oldest of the network range holding the most,
/// so sockets that never say anything can't keep everyone else out.
pub const MAX_HALF_OPEN: usize = 32;
/// Of those, from one network range (an IPv4 /16, an IPv6 /48): a few
/// addresses, or a routed IPv6 prefix, can't take them all.
pub const MAX_HALF_OPEN_PER_RANGE: usize = 4;
/// Inbound node peers from one network range (pentest F-9): a quarter of
/// [`MAX_INBOUND`], so filling them takes four ranges at least.
pub const MAX_INBOUND_PER_RANGE: usize = 6;
/// Clients from one network range: a quarter of [`MAX_CLIENTS`].
pub const MAX_CLIENTS_PER_RANGE: usize = 16;
/// Inbound sockets, including ones still handshaking: room for the inbound
/// peers and the clients, the handshaking ones, and as many again being
/// closed after an eviction. Counted apart from outbound ones, so a flood
/// of inbound sockets cannot stop us dialing out.
pub const MAX_INBOUND_SOCKETS: usize = MAX_INBOUND + MAX_CLIENTS + 2 * MAX_HALF_OPEN;
/// Outbound sockets.
pub const MAX_OUTBOUND_SOCKETS: usize = 16;
/// How long a peer that sent a block whose proof of work failed is banned
/// (ADR 0072): its address group if it came to us, never its network range
/// (a rented host would get its provider's other customers banned). The
/// RandomX builds such proofs can cost are capped instead (pentest F-13,
/// [`crate::limits::SeedBuildLimit`]).
pub const BAN_SECS: u64 = 24 * 60 * 60;
/// How long a peer is banned for misbehaviour that costs it a little to
/// repeat (pentest F-14): an invalid block whose fault isn't its proof,
/// more than [`MAX_BAD_VOTES`] bad votes, attestations or evidence, more
/// than [`MAX_BAD_TXS`] transactions with bad signatures. By its address
/// group, so reconnecting doesn't renew its allowance.
pub const SHORT_BAN_SECS: u64 = 10 * 60;
/// Transactions with a broken signature (or key) one address group may
/// send before its short ban: no honest node relays one, since it checked
/// them.
pub const MAX_BAD_TXS: u32 = 10;
/// Tries at checking a transaction's signatures outside the chain's lock
/// before the last one checks them under it (`Node::accept_tx`). A new
/// tip comes about once a minute, so a second try nearly always holds.
pub const TX_CHECK_ATTEMPTS: u32 = 3;
/// Transaction bytes one address group may make us check per
/// [`SERVE_WINDOW_SECS`] (pentest F-11); past it they're dropped unread.
/// Sixteen blocks' worth a minute.
pub const TX_BYTES_PER_WINDOW: usize = 16 * 1024 * 1024;

/// Who a ban is for: an inbound peer's address group (it can't pick its
/// IP as freely as its port), or the address we dialled for an outbound
/// one, so a ban on an inbound host never blocks a node we chose to dial.
/// Never a whole network range: one rented host would get its provider's
/// other customers, clients among them, banned with it. Also what an
/// address group's budgets are kept by (pentest F-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BanKey {
    Inbound(IpAddr),
    Outbound(SocketAddr),
}
/// Inbound sockets from one IP address: its chat and light clients and 4
/// more, for a node peer and handshakes, as when clients were 4 of these 8
/// (ADR 0102 #1 raised the clients to 8, and later counted the two kinds
/// apart; the totals above are unchanged).
pub const MAX_CONNECTIONS_PER_IP: usize = MAX_CHAT_CLIENTS_PER_IP + MAX_LIGHT_CLIENTS_PER_IP + 4;

/// Total time allowed for a peer to complete the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A version message is 20 bytes; nothing bigger is read before handshake.
const HANDSHAKE_MAX_PAYLOAD: usize = 64;
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Address groups whose budgets and scores are kept (pentest F-14). Ones
/// with no connection are forgotten first, oldest first.
const MAX_GROUP_STATES: usize = 4_096;
/// An address group's state with no connection is kept this long, so
/// reconnecting within it renews nothing.
const GROUP_STATE_KEEP_SECS: u64 = 3_600;
/// When the inbound slots are full, peers kept whatever comes (pentest
/// F-9, as Bitcoin Core's eviction): one from each of this many network
/// ranges (picked by a hash keyed with a secret of this node's, so an
/// attacker can't aim for them), and this many that last gave us a new
/// block or transaction; then half of the rest, the longest connected.
const PROTECT_BY_RANGE: usize = 4;
const PROTECT_USEFUL: usize = 4;
/// How often the chat relay clears expired envelopes.
const RELAY_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);
/// A peer silent for this long is dropped.
const IDLE_LIMIT_SECS: u64 = 120;
/// If a peer delivers none of the blocks we asked for within this time, the
/// requests are forgotten and made again. Generous, because one full block
/// on a slow link can take minutes.
const PENDING_TIMEOUT_SECS: u64 = 300;
/// A presync's request for headers out to a peer (ADR 0074): the id its
/// answer must echo, when it was sent, whether it asked for proofs, and
/// the locator (a sound answer builds on one of its hashes, or genesis).
struct Ask {
    id: u32,
    at: u64,
    proven: bool,
    locator: Vec<Hash256>,
}

/// How long a peer has to answer a request for headers before it's asked
/// again (an over-budget peer doesn't answer).
const HEADERS_TIMEOUT_SECS: u64 = 60;
/// How often a presync's request for headers is sent again before the
/// presync is given up.
const HEADERS_RETRIES: u32 = 3;
/// Presyncs a peer may end without result per hour before it's
/// disconnected: weighing costs this node work, never the peer. Counted:
/// a branch of more than `NEAR_TIP` headers that didn't qualify or
/// stopped, and one that changed between the two passes; a losing sibling
/// at the tip isn't.
const MAX_FRUITLESS_PRESYNCS: u32 = 6;
/// Block bytes served to one peer per window. A 16 KB request can otherwise
/// make us send 500 MB.
const SERVE_WINDOW_SECS: u64 = 60;
const SERVE_BYTES_PER_WINDOW: usize = 256 * 1024 * 1024;
/// What any light-wallet request costs before its own work (ADR 0034), so
/// a flood of cheap or unanswerable requests still runs the budget down.
const REQUEST_COST: usize = 1024;
/// Cost of a chain-stats answer, read from the per-block cache. The scan
/// behind it runs at most once per block whoever asks.
const STATS_COST: usize = 4 * 1024;
/// What each mailbox in a chat relay fetch costs before what is sent
/// (ADR 0038): its proof's signature is checked and the store reads its
/// index. A full fetch of 64
/// mailboxes costs 1 MiB, so one peer can make at most a few hundred a
/// minute.
const FETCH_COST_PER_MAILBOX: usize = 16 * 1024;

/// Outbound connections to nodes the discovery thread keeps (ADR 0084).
pub const TARGET_OUTBOUND: usize = 8;
/// How often the discovery thread looks for a peer to dial.
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
/// How often the kept peers (`--connect`) are checked; regtest's tests
/// can't wait that long.
const KEPT_CHECK: Duration = Duration::from_secs(5);
const KEPT_CHECK_REGTEST: Duration = Duration::from_secs(1);
/// How often the address book is saved.
const BOOK_SAVE_SECS: u64 = 600;
/// How often a feeler connection tests an address (ADR 0108, Bitcoin's two
/// minutes); regtest's tests can't wait that long.
const FEELER_SECS: u64 = 120;
const REGTEST_FEELER_SECS: u64 = 5;
/// A feeler whose handshake hasn't finished in this long is forgotten.
const FEELER_GIVE_UP_SECS: u64 = 60;
/// How often the seed nodes are looked up again while nothing else works.
const SEED_RETRY_SECS: u64 = 300;
/// The network page's count (docs/design/network-stats.md): the first visit
/// to a seed comes this long after start at most (a random wait, so nodes
/// that start together don't all arrive at once), and a failed one is
/// tried again after [`STATS_RETRY_SECS`].
const STATS_FIRST_VISIT_SECS: u64 = 1_800;
const STATS_RETRY_SECS: u64 = 3_600;
/// Messages a visit reads at most while waiting for the seed's `Pong`.
const STATS_VISIT_MESSAGES: usize = 64;
/// Reachability (owner, 2026-12-09): a node asks a seed again after this
/// long, or when its router mapping changes.
const REACH_RECHECK_SECS: u64 = 3_600;
/// After one "no", asked again this soon (review M1): a single answer can
/// be wrong (the seed busy, a firewall prompt not yet answered, the router
/// mapping not yet made), so a node goes quiet only after two in a row.
const REACH_RETRY_SECS: u64 = 600;
/// A question a seed hasn't answered in this long is dropped and the node
/// announces as if never asked (review M2: a rate-limited or non-counting
/// seed sends no answer). Checked as messages arrive, so in practice within
/// a ping interval.
const REACH_ANSWER_SECS: u64 = 15;
/// "No" answers in a row before a node stops announcing itself.
const REACH_NOES: u8 = 2;
/// On a seed: one dial-back per network group in this long, at most
/// [`REACH_MAX_RUNNING`] at once, each given [`REACH_TIMEOUT`].
const REACH_GROUP_SECS: u64 = 60;
const REACH_MAX_RUNNING: usize = 16;
const REACH_TIMEOUT: Duration = Duration::from_secs(5);
/// What the seeds said about reaching this node (owner, 2026-12-09).
#[derive(Clone, Copy, Debug, Default)]
struct ReachState {
    /// `None` while not known: never answered, or only one "no" so far.
    known: Option<bool>,
    /// When the last answer came (0: never).
    at: u64,
    /// "No" answers in a row.
    noes: u8,
}

/// An address family: reachability is found and announced per family
/// (ADR 0121), since a node can be reachable over IPv6 and not IPv4
/// (carrier-grade NAT) or the other way round (a firewall).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    /// `addr`'s family; an IPv4-mapped IPv6 address is IPv4.
    pub fn of(addr: &SocketAddr) -> Self {
        match addr.ip() {
            IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => Family::V6,
            _ => Family::V4,
        }
    }

    fn index(self) -> usize {
        match self {
            Family::V4 => 0,
            Family::V6 => 1,
        }
    }
}

/// Network groups a seed remembers dial-backs for (bounded).
const MAX_REACH_GROUPS: usize = 4_096;
/// On a seed: IPv6 dial-backs a minute within one /32 (ADR 0121, review
/// M2). Each /64 gets one a minute, as each IPv4 /16 does; a /32 is often
/// one ISP's customers, so it is capped as a whole rather than given one.
const REACH_V6_PER_32: usize = 16;
/// The same within one /48 (re-review): a home line often has a /56, 256
/// /64s, which could otherwise take the whole /32's share alone.
const REACH_V6_PER_48: usize = 2;
/// While IPv6 isn't known to work, an IPv6 seed address is dialled this
/// often to find out again (ADR 0121).
const V6_PROBE_SECS: u64 = 3_600;

/// On a seed: whether `addr` may be dialled back now, noting it if so
/// (`checks`: when each key was last dialled). An IPv4 address is keyed by
/// its /16; an IPv6 one by its /64, with at most [`REACH_V6_PER_48`] a
/// minute in one /48 and [`REACH_V6_PER_32`] in one /32, so one customer
/// can't use up an ISP's whole /32 (review M2 and its re-review). Old entries go first; [`MAX_REACH_GROUPS`] bounds the map.
fn admit_reach(checks: &mut BTreeMap<Vec<u8>, u64>, addr: &SocketAddr, now: u64) -> bool {
    checks.retain(|_, at| now.saturating_sub(*at) < REACH_GROUP_SECS);
    let (key, per_32) = match (Family::of(addr), addr.ip()) {
        (Family::V6, IpAddr::V6(v6)) => {
            let o = v6.octets();
            let mut key = vec![0x64];
            key.extend_from_slice(&o[..8]);
            (key, Some(o[..4].to_vec()))
        }
        _ => (network_group(addr), None),
    };
    if checks.contains_key(&key) || checks.len() >= MAX_REACH_GROUPS {
        return false;
    }
    if let Some(prefix) = per_32 {
        // Keys are the tag then the /64: bytes 1..5 are the /32, 1..7 the
        // /48.
        let (mut in_32, mut in_48) = (0, 0);
        for k in checks.keys() {
            if k.first() == Some(&0x64) && k.get(1..5) == Some(&prefix[..4]) {
                in_32 += 1;
                if k.get(5..7) == key.get(5..7) {
                    in_48 += 1;
                }
            }
        }
        if in_32 >= REACH_V6_PER_32 || in_48 >= REACH_V6_PER_48 {
            return false;
        }
    }
    checks.insert(key, now);
    true
}
/// With no outbound node peer for this long, the seed nodes are looked up.
const SEED_FALLBACK_SECS: u64 = 60;
/// Addresses passed on from a node's `Listening`, or a few fresh ones: to
/// this many other peers.
const ADDR_RELAY_PEERS: usize = 2;
/// Unasked addresses a peer may send: one a second, 100 at once.
const PEER_ADDR_RATE: (u64, u64) = (1, 100);
/// An `Addr` this short may come unasked (passed-on news); longer ones
/// only as the answer to our `GetAddr`.
const MAX_UNASKED_ADDRS: usize = 10;

/// Locks a mutex, continuing with the data if another thread panicked while
/// holding it. Chain state stays consistent across panics because every
/// change is committed as one atomic store write.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct Peer {
    addr: SocketAddr,
    inbound: bool,
    /// A light wallet or chat app (ADR 0048), not a node.
    client: bool,
    /// Of clients, a chat app's connection (ADR 0102 #1).
    chat: bool,
    /// The P2P protocol we and the peer speak: the lower of its and ours
    /// ([`negotiated_protocol`]). What we send it is framed for it, and
    /// what it sends read as it.
    protocol: u32,
    /// What the peer announced ([`announced_protocol`]): above `protocol`
    /// for a newer peer. Shown only, never used to frame.
    announced: u32,
    /// The other side's key on our encrypted connection (ADR 0040).
    key: [u8; 32],
    /// What waits to be sent, written by this peer's own writer thread
    /// (pentest F-10).
    outbox: Outbox,
    /// The socket itself, to end the connection without waiting for a
    /// write in progress.
    socket: TcpStream,
    last_seen: AtomicU64,
    height: AtomicU64,
    /// The tip the peer last announced (`Message::Justified`): what counts
    /// its network group as confirming our chain (ADR 0079).
    claimed_tip: Mutex<Option<Hash256>>,
    /// When the peer last gave us a block that became our tip or a
    /// transaction we took (0: never): such a peer is kept when slots are
    /// short (pentest F-9).
    last_useful: AtomicU64,
}

impl Peer {
    /// Queues a reply to this peer's own request, waiting while its queue
    /// is past its share (only this peer's thread waits).
    fn send(&self, msg: &Message, magic: [u8; 4]) -> Result<(), WireError> {
        self.outbox
            .send(msg.frame_for(magic, self.protocol)?)
            .map_err(|e| WireError::Io(io::Error::other(e.to_string())))
    }

    /// Queues what is relayed to this peer, never waiting: a peer whose
    /// queue is full is dropped (pentest F-10).
    fn relay(&self, frame: &[u8]) {
        if self.outbox.try_send(frame.to_vec()) == Err(QueueError::Full) {
            self.disconnect();
        }
    }

    fn disconnect(&self) {
        // Ends the writer thread, and unblocks the reader thread, which
        // then unregisters the peer.
        self.outbox.close();
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Writes what is queued for `peer` until its queue closes, each message
/// within its own deadline (pentest F-10). Any failure ends the connection.
fn write_loop(
    peer: &Peer,
    mut writer: SecureWriter<DeadlineWriter>,
    deadline: &Mutex<Option<Instant>>,
) {
    use std::io::Write;
    while let Some(frame) = peer.outbox.next() {
        *lock(deadline) = Some(Instant::now() + deadline_for(frame.len()));
        if writer
            .write_all(&frame)
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
    peer.disconnect();
}

#[derive(Clone, Debug)]
pub struct PeerInfo {
    pub id: u64,
    pub addr: SocketAddr,
    pub inbound: bool,
    /// A light wallet or chat app, not a node (ADR 0048).
    pub client: bool,
    /// Of clients, a chat app's connection (ADR 0102 #1).
    pub chat: bool,
    /// The P2P protocol we and the peer speak: the lower of its and ours.
    pub protocol: u32,
    /// The protocol it announced: higher than `protocol` for a peer on a
    /// newer release.
    pub announced_protocol: u32,
    pub height: u64,
    /// The peer's key on its encrypted connection (ADR 0040): a node's
    /// identity, or a wallet's key for that one connection.
    pub key: [u8; 32],
}

/// Pieces of evidence checked as the next block on `tip` would check them
/// (signatures included), outside the chain's lock, and whether each
/// passed: at most [`CHECKED_EVIDENCE`], the latest kept.
struct CheckedEvidence {
    tip: Hash256,
    verdicts: Vec<(keystead_consensus::ffg::Evidence, bool)>,
}

/// Pieces [`CheckedEvidence`] keeps for a tip: a few templates' worth.
const CHECKED_EVIDENCE: usize = 4 * crate::evidence::TEMPLATE_TRIES;

pub struct Node {
    pub params: &'static Params,
    /// The chain store's block reader, so blocks are read for peers
    /// without the chain's lock (pentest F-15, ADR 0086 item 15).
    blocks: Option<Arc<dyn crate::store::BlockReader>>,
    pub chain: Mutex<Chain>,
    pub mempool: Mutex<Mempool>,
    /// Votes received for the current best block, by stake. Locked after
    /// `chain` and `mempool`, before `peers`.
    votes: Mutex<BTreeMap<OutPoint, Vote>>,
    /// Finality votes waiting for a block (`crate::attest`). Locked after
    /// `chain`.
    attestations: Mutex<AttestationPool>,
    /// Signed finality votes seen and the evidence built from them
    /// (`crate::evidence`). Locked after `chain`.
    evidence: Mutex<crate::evidence::EvidenceGatherer>,
    /// Pieces templates may carry, checked with their signatures outside
    /// the chain's lock for one tip ([`Node::check_template_evidence`]).
    /// Locked after `chain`, or alone.
    template_evidence: Mutex<Option<CheckedEvidence>>,
    /// Pieces [`Node::check_template_evidence`] has checked.
    template_evidence_checks: AtomicU64,
    /// Held through [`Node::check_template_evidence`], so requests arriving
    /// together check each piece once: the later ones wait, then find it
    /// checked. Taken before any other lock, never while one is held.
    template_evidence_checking: Mutex<()>,
    /// Cache for [`Node::tip_voters`]. Locked only while `chain` is held.
    tip_voters: Mutex<Option<(Hash256, TipVoters, TipBanned)>>,
    /// The last complete signalling window checked for unknown upgrade
    /// bits (spec §4.9), so each is logged once.
    signals_checked: AtomicU64,
    peers: Mutex<BTreeMap<u64, Arc<Peer>>>,
    connections: Mutex<ConnectionCounts>,
    next_peer_id: AtomicU64,
    shutdown: AtomicBool,
    /// Random per-process value sent in our version message, carrying our
    /// protocol ([`version_nonce`]).
    nonce: u64,
    /// Test only ([`Node::new_as_protocol_29`]): this node speaks protocol
    /// 29 as 0.1.5 did.
    legacy_29: bool,
    /// Chain-wide figures for the current tip, worked out once per block
    /// (they need a scan of the coin set). Locked after `chain`.
    chain_stats: Mutex<Option<ChainStats>>,
    /// The chat relay (ADR 0038), when this node offers one.
    relay: OnceLock<Relay>,
    /// Helper-node mode, when started (ADR 0105).
    /// Helper-node mode, while it runs: started and stopped as the wallet
    /// turns it on and off (owner, 2026-12-09), at most one at a time.
    service: Mutex<Option<Arc<crate::service::ServiceNode>>>,
    /// This node's identity on encrypted connections (ADR 0040).
    key: StaticKey,
    /// Blocks handed to merged-mining pool software, by hash, waiting for
    /// a proof (`crate::work::create_aux_block`). Locked after `chain`.
    pub(crate) aux_blocks: Mutex<BTreeMap<Hash256, crate::work::AuxEntry>>,
    /// The algorithm and payout address merged-mining calls use when the
    /// caller doesn't give them (`--auxpow-algo`, `--aux-address`).
    aux_defaults: OnceLock<crate::work::AuxDefaults>,
    /// P2Pool's templates and the Monero seeds learned from its solutions
    /// (`crate::merge_mining`). Locked after `chain` and `mempool`.
    pub(crate) monero: Mutex<crate::merge_mining::MoneroWork>,
    /// Banned peers and when each ban ends (ADR 0072). In memory: a restart
    /// lifts them.
    bans: Mutex<BTreeMap<BanKey, u64>>,
    /// How far the chain's block times trail real time, from when each new
    /// tip reached us (ADR 0070's addendum).
    clock: Mutex<crate::clock::ClockWatch>,
    /// Set for this run once the node's own final checkpoint was found
    /// further below the chain it is shown than the weak-subjectivity
    /// period (`finality.md` §9, owner decision F3).
    offline_too_long: AtomicBool,
    /// The highest a branch's proven headers reached in a presync: the
    /// chain this node is shown, its work proven (F3).
    shown_height: AtomicU64,
    /// Nodes heard of, for finding peers (ADR 0084). Locked after `peers`
    /// is released; never with `chain`.
    addrs: Mutex<AddrBook>,
    /// The port this node tells the nodes it dials it accepts connections
    /// on (`Listening`); 0: it doesn't say (ADR 0084).
    advertise: AtomicU16,
    /// Addresses the discovery thread is dialling now.
    dialling: Mutex<BTreeSet<SocketAddr>>,
    /// Peers the operator named (`--connect`): redialled whenever lost
    /// ([`Node::keep_connected`]), and outside discovery's
    /// [`TARGET_OUTBOUND`].
    kept: Mutex<BTreeSet<SocketAddr>>,
    /// Feeler connections under way (ADR 0108), with when each began: each
    /// is closed as soon as its handshake shows the address works, and
    /// forgotten after a minute if the handshake never finishes.
    feelers: Mutex<BTreeMap<SocketAddr, u64>>,
    /// Feelers whose handshake worked, since start (for logs and tests).
    feelers_made: AtomicU64,
    /// The network page's node count (docs/design/network-stats.md): what
    /// this node tells its seed servers once a UTC day.
    stats_out: StatsOut,
    /// On a seed server (`--stats-dir`): the day's count.
    seed_counter: OnceLock<SeedCounter>,
    /// This network's seed servers as last looked up: where `Stats` goes,
    /// and only there.
    seed_addrs: Mutex<BTreeSet<SocketAddr>>,
    /// Seeds dialled only to give today's `Stats`, with when.
    stats_visits: Mutex<BTreeMap<SocketAddr, u64>>,
    /// Whether log lines may name a peer's address (`--no-address-logs`
    /// turns it off: the seed servers keep no addresses in their logs,
    /// docs/design/network-stats.md §6).
    address_logs: AtomicBool,
    /// Whether this node accepts connections from outside, as a seed last
    /// found by dialling it back (`CheckReach`), and when; `None` while not
    /// known. A node known unreachable doesn't announce itself. One per
    /// [`Family`] (ADR 0121).
    reach: Mutex<[ReachState; 2]>,
    /// The IPv6 listener's port (ADR 0121); 0: not listening over IPv6.
    v6_port: AtomicU16,
    /// IPv6 works here (ADR 0121): a connection over it was made or
    /// accepted, and no dial since failed for want of a route. Discovery
    /// dials IPv6 addresses only while it does. Learnt from connections,
    /// not probed: a probe socket can raise a firewall prompt, and a route
    /// alone (Teredo, unique-local only) says little (review L4).
    v6_works: AtomicBool,
    /// On a counting seed: when each network group was last dialled back,
    /// and how many dial-backs run now (the rate limits).
    reach_checks: Mutex<BTreeMap<Vec<u8>, u64>>,
    reach_running: std::sync::atomic::AtomicUsize,
    /// The node keys a finality watch takes as the seeds' (ADR 0120): the
    /// release's ([`crate::seed_nodes::seed_keys`]), or on regtest a test's.
    seed_keys: Mutex<Vec<[u8; 32]>>,
    /// A regtest test pinned seed keys: the first-watch rule applies here
    /// too ([`Node::confirms_before_watch`]).
    regtest_gate: AtomicBool,
    /// Each address group's serving budget, rate limits and misbehaviour
    /// counts (pentest F-14), kept across its reconnections.
    groups: Mutex<BTreeMap<BanKey, Arc<Mutex<GroupState>>>>,
    /// Transactions from peers refused lately (pentest F-11).
    recent_rejects: Mutex<RecentRejects>,
    /// The node-wide allowance for RandomX builds for seeds this chain
    /// hasn't used (pentest F-13).
    seed_builds: Mutex<SeedBuildLimit>,
    /// Secret key for picking which network ranges' peers eviction keeps
    /// (pentest F-9), so no one can aim to be the one kept.
    evict_key: [u8; 32],
}

/// Open sockets, counted from the moment of accept or dial.
#[derive(Default)]
struct ConnectionCounts {
    inbound_by_ip: BTreeMap<IpAddr, usize>,
    outbound: usize,
    /// Inbound sockets still in their handshake (pentest F-9), by an id of
    /// their own.
    half_open: BTreeMap<u64, HalfOpen>,
    next_half_open: u64,
}

/// An inbound socket still in its handshake.
struct HalfOpen {
    range: IpAddr,
    /// To cut it off if it's evicted.
    socket: TcpStream,
}

/// Which half-open socket makes room for a new one when all
/// [`MAX_HALF_OPEN`] are taken: the oldest (lowest id) of the network
/// range holding the most. An honest handshake takes milliseconds, so it
/// is seldom the oldest, and it is seldom in the busiest range.
fn half_open_victim(open: impl Iterator<Item = (u64, IpAddr)>) -> Option<u64> {
    let mut by_range: BTreeMap<IpAddr, (usize, u64)> = BTreeMap::new();
    for (id, range) in open {
        let entry = by_range.entry(range).or_insert((0, id));
        entry.0 += 1;
        entry.1 = entry.1.min(id);
    }
    // Most sockets first; among equals, the oldest socket.
    by_range
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
        .map(|(_, oldest)| oldest)
}

/// One counted socket. Dropping it frees the slot, even if the peer thread
/// panics.
struct ConnectionSlot {
    node: Arc<Node>,
    ip: IpAddr,
    inbound: bool,
    /// While its handshake runs, its place among the half-open sockets.
    half_open: Option<u64>,
}

impl ConnectionSlot {
    /// The handshake is over (either way): its half-open place is free.
    fn handshake_done(&mut self) {
        if let Some(id) = self.half_open.take() {
            lock(&self.node.connections).half_open.remove(&id);
        }
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut connections = lock(&self.node.connections);
        if let Some(id) = self.half_open.take() {
            connections.half_open.remove(&id);
        }
        if !self.inbound {
            connections.outbound = connections.outbound.saturating_sub(1);
        } else if let Some(count) = connections.inbound_by_ip.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                connections.inbound_by_ip.remove(&self.ip);
            }
        }
    }
}

/// What a connected peer takes of the slots (ADR 0048).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    client: bool,
    /// Of clients, a chat connection: per address, chat and light clients
    /// are counted apart (ADR 0102 #1).
    chat: bool,
    inbound: bool,
    /// Its address group ([`address_group`]).
    group: IpAddr,
    /// Its network range ([`network_range`]).
    range: IpAddr,
}

/// Whether one more peer shaped like `new` fits beside `taken`. Clients and
/// nodes have slots of their own: clients up to [`MAX_CLIENTS`], at most
/// [`MAX_CHAT_CLIENTS_PER_IP`] chat and [`MAX_LIGHT_CLIENTS_PER_IP`] light
/// clients from one address group (each kind counted apart) and
/// [`MAX_CLIENTS_PER_RANGE`] from one network range; nodes up to
/// [`MAX_PEERS`], at most [`MAX_INBOUND`] of them inbound, and at most
/// [`MAX_INBOUND_PER_RANGE`] of those from one network range.
fn has_room(taken: &[Slot], new: Slot) -> bool {
    class_has_room(taken, new) && !range_full(taken, new)
}

/// Whether `new`'s class (clients, or inbound nodes) has a slot left,
/// ranges aside.
fn class_has_room(taken: &[Slot], new: Slot) -> bool {
    if new.client {
        let clients = taken.iter().filter(|s| s.client);
        let from_group = clients.clone().filter(|s| same_kind_from(s, new)).count();
        clients.count() < MAX_CLIENTS && from_group < clients_per_ip(new)
    } else {
        let nodes = taken.iter().filter(|s| !s.client);
        let inbound = nodes.clone().filter(|s| s.inbound).count();
        nodes.count() < MAX_PEERS && (!new.inbound || inbound < MAX_INBOUND)
    }
}

/// What one address group may have of `new`'s kind of client.
fn clients_per_ip(new: Slot) -> usize {
    if new.chat {
        MAX_CHAT_CLIENTS_PER_IP
    } else {
        MAX_LIGHT_CLIENTS_PER_IP
    }
}

/// Whether `s` is a client of `new`'s kind from `new`'s address group.
fn same_kind_from(s: &Slot, new: Slot) -> bool {
    s.client && s.chat == new.chat && s.group == new.group
}

/// Whether `new`'s network range already has all the inbound slots of its
/// class it may (outbound peers, our own choice, aren't limited).
fn range_full(taken: &[Slot], new: Slot) -> bool {
    if !new.inbound {
        return false;
    }
    let same = taken
        .iter()
        .filter(|s| s.inbound && s.client == new.client && s.range == new.range)
        .count();
    same >= if new.client {
        MAX_CLIENTS_PER_RANGE
    } else {
        MAX_INBOUND_PER_RANGE
    }
}

/// A connected peer as eviction sees it.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    id: u64,
    slot: Slot,
    /// When it last gave us something new (0: never).
    last_useful: u64,
}

/// Which inbound peer to drop to let `new` in when its class is full
/// (pentest F-9; Bitcoin Core's eviction, in short): none if `new` is
/// outbound, if its range or address group is full anyway, or if every
/// candidate is protected. Protected: one peer from each of
/// [`PROTECT_BY_RANGE`] network ranges (by a hash keyed with `key`), the
/// [`PROTECT_USEFUL`] that most lately gave us a new block or
/// transaction, and half of the rest, the longest connected (lowest ids).
/// Of what is left, the newest peer of the range holding the most.
fn eviction_victim(peers: &[Candidate], new: Slot, key: &[u8; 32]) -> Option<u64> {
    if !new.inbound || range_full(&peers.iter().map(|c| c.slot).collect::<Vec<_>>(), new) {
        return None;
    }
    if new.client {
        let from_group = peers
            .iter()
            .filter(|c| same_kind_from(&c.slot, new))
            .count();
        if from_group >= clients_per_ip(new) {
            return None;
        }
    }
    let mut left: Vec<Candidate> = peers
        .iter()
        .filter(|c| c.slot.inbound && c.slot.client == new.client)
        .copied()
        .collect();
    // Ranges kept: the lowest keyed hashes, one peer (the oldest) each.
    let keyed = |range: &IpAddr| {
        let mut bytes = key.to_vec();
        match range {
            IpAddr::V4(v4) => bytes.extend_from_slice(&v4.octets()),
            IpAddr::V6(v6) => bytes.extend_from_slice(&v6.octets()),
        }
        Hash256::sha256(&bytes)
    };
    let ranges: BTreeSet<(Hash256, IpAddr)> = left
        .iter()
        .map(|c| (keyed(&c.slot.range), c.slot.range))
        .collect();
    for (_, range) in ranges.into_iter().take(PROTECT_BY_RANGE) {
        if let Some(i) = left
            .iter()
            .enumerate()
            .filter(|(_, c)| c.slot.range == range)
            .min_by_key(|(_, c)| c.id)
            .map(|(i, _)| i)
        {
            left.swap_remove(i);
        }
    }
    // The most lately useful.
    left.sort_by_key(|c| std::cmp::Reverse(c.last_useful));
    let useful = left
        .iter()
        .take(PROTECT_USEFUL)
        .filter(|c| c.last_useful > 0)
        .count();
    left.drain(..useful);
    // Half of the rest, the longest connected.
    left.sort_by_key(|c| c.id);
    let oldest = left.len().div_ceil(2);
    left.drain(..oldest);
    // The range holding the most; among equals, the one with the newest
    // peer. Its newest peer goes.
    let mut by_range: BTreeMap<IpAddr, (usize, u64)> = BTreeMap::new();
    for c in &left {
        let entry = by_range.entry(c.slot.range).or_insert((0, c.id));
        entry.0 += 1;
        entry.1 = entry.1.max(c.id);
    }
    by_range
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)))
        .map(|(_, newest)| newest)
}

/// What one address group (or one outbound peer) may still make this node
/// do, kept across its reconnections (pentest F-14): every per-connection
/// allowance a peer could renew by reconnecting.
struct GroupState {
    budget: ServeBudget,
    /// Transaction bytes checked this window (pentest F-11).
    tx_bytes: ServeBudget,
    block_votes: Bucket,
    finality_votes: Bucket,
    evidence: Bucket,
    foreign_votes: Bucket,
    addrs: Bucket,
    /// Votes, attestations and evidence that could never be valid.
    bad_votes: u32,
    /// Transactions with a broken signature or key.
    bad_txs: u32,
    /// Presyncs ended without result, and since when (an hour's count).
    fruitless: (u32, u64),
    /// When a connection last used this.
    seen: u64,
}

impl GroupState {
    fn new(now: u64) -> Self {
        let at = Instant::now();
        GroupState {
            budget: ServeBudget::new(now),
            tx_bytes: ServeBudget::with_cap(now, TX_BYTES_PER_WINDOW),
            block_votes: Bucket::new(PEER_BLOCK_VOTE_RATE, at),
            finality_votes: Bucket::new(PEER_FINALITY_VOTE_RATE, at),
            evidence: Bucket::new(PEER_EVIDENCE_RATE, at),
            foreign_votes: Bucket::new(PEER_FOREIGN_VOTE_RATE, at),
            addrs: Bucket::new(PEER_ADDR_RATE, at),
            bad_votes: 0,
            bad_txs: 0,
            fruitless: (0, now),
            seen: now,
        }
    }
}

/// The rate limits a [`GroupState`] keeps.
#[derive(Clone, Copy)]
enum Rate {
    BlockVote,
    FinalityVote,
    Evidence,
    ForeignVote,
    Addr,
}

/// A connection's handle on its address group's [`GroupState`].
struct Group(Arc<Mutex<GroupState>>);

impl Group {
    fn spend(&self, now: u64, bytes: usize) -> bool {
        let mut state = lock(&self.0);
        state.seen = now;
        state.budget.spend(now, bytes)
    }

    fn has_room(&self, now: u64) -> bool {
        lock(&self.0).budget.has_room(now)
    }

    fn take(&self, rate: Rate) -> bool {
        let now = Instant::now();
        let mut state = lock(&self.0);
        match rate {
            Rate::BlockVote => state.block_votes.take(now),
            Rate::FinalityVote => state.finality_votes.take(now),
            Rate::Evidence => state.evidence.take(now),
            Rate::ForeignVote => state.foreign_votes.take(now),
            Rate::Addr => state.addrs.take(now),
        }
    }

    /// Counts transaction bytes about to be checked; false past the
    /// window's budget.
    fn spend_tx(&self, now: u64, bytes: usize) -> bool {
        lock(&self.0).tx_bytes.spend(now, bytes)
    }

    /// Counts a bad vote; true once past [`MAX_BAD_VOTES`] (and starts the
    /// count again, as the ban that follows ends it).
    fn bad_vote(&self) -> bool {
        let mut state = lock(&self.0);
        state.bad_votes += 1;
        let over = state.bad_votes > MAX_BAD_VOTES;
        if over {
            state.bad_votes = 0;
        }
        over
    }

    /// Counts a transaction with a broken signature; true once past
    /// [`MAX_BAD_TXS`].
    fn bad_tx(&self) -> bool {
        let mut state = lock(&self.0);
        state.bad_txs += 1;
        let over = state.bad_txs > MAX_BAD_TXS;
        if over {
            state.bad_txs = 0;
        }
        over
    }

    /// Counts a fruitless presync; whether the group is still within
    /// [`MAX_FRUITLESS_PRESYNCS`] this hour.
    fn fruitless(&self, now: u64) -> bool {
        let mut state = lock(&self.0);
        let (mut count, mut since) = state.fruitless;
        if now.saturating_sub(since) > 3_600 {
            (count, since) = (0, now);
        }
        count += 1;
        state.fruitless = (count, since);
        count <= MAX_FRUITLESS_PRESYNCS
    }
}

/// How many distinct network groups among `peers` announced a tip `near`
/// accepts (ADR 0079).
pub fn confirming_groups(
    peers: &[(SocketAddr, Option<Hash256>)],
    near: &dyn Fn(&Hash256) -> bool,
) -> usize {
    peers
        .iter()
        .filter(|(_, tip)| tip.as_ref().is_some_and(near))
        .map(|(addr, _)| network_group(addr))
        .collect::<BTreeSet<_>>()
        .len()
}

/// How many distinct `pinned` keys among `peers` (key, announced tip)
/// announced a tip `near` accepts (ADR 0120).
pub fn confirming_seeds(
    peers: &[([u8; 32], Option<Hash256>)],
    pinned: &[[u8; 32]],
    near: &dyn Fn(&Hash256) -> bool,
) -> usize {
    peers
        .iter()
        .filter(|(key, tip)| pinned.contains(key) && tip.as_ref().is_some_and(near))
        .map(|(key, _)| *key)
        .collect::<BTreeSet<_>>()
        .len()
}

/// Whether `tip`, a block `chain` holds, is on a branch leaving the active
/// chain more than [`CONFIRM_WITHIN`] blocks below its tip (ADR 0120). A
/// tip on the active chain (behind or at ours), a tip not held, and a
/// fresh fork at the top don't conflict.
pub(crate) fn conflicts(chain: &Chain, tip: &Hash256) -> bool {
    let height = chain.height();
    let Some(mut entry) = chain.entry(tip) else {
        return false;
    };
    let mut cursor = *tip;
    // Down to our height first (a branch held above our tip is walked
    // whole, within the cap), then at most CONFLICT_WALK more.
    let steps = entry
        .height
        .saturating_sub(height)
        .saturating_add(CONFLICT_WALK)
        .min(MAX_CONFLICT_STEPS);
    for _ in 0..=steps {
        if chain.hash_at(entry.height) == Some(cursor) {
            if cursor == *tip {
                // On our chain, however far behind: a peer catching up,
                // not a branch.
                return false;
            }
            // Where the branch leaves ours.
            return height.saturating_sub(entry.height) > CONFIRM_WITHIN;
        }
        if entry.height == 0 {
            // Another genesis: another chain.
            return true;
        }
        cursor = entry.header.prev_hash;
        match chain.entry(&cursor) {
            Some(e) => entry = e,
            None => return true,
        }
    }
    // Leaves more than CONFLICT_WALK blocks down.
    true
}

/// Where a key's first watch on this computer stands ([`Node::watch_gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchGate {
    /// Peers in enough network groups confirm the tip: the usual watch.
    Groups,
    /// Enough pinned seeds confirm it and no dialled peer shows a
    /// conflicting branch: the long watch, first time on this computer.
    Seeds,
    /// A dialled peer shows a conflicting branch: wait.
    Conflict,
    /// Neither yet: the counts so far.
    Waiting { groups: usize, seeds: usize },
}

/// A node's network group: its IPv4 /16 or IPv6 /32, an IPv4-mapped
/// address counting as IPv4 (as the light client groups them, header-v4
/// §4.5).
pub fn network_group(addr: &SocketAddr) -> Vec<u8> {
    let ip = match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            vec![4, o[0], o[1]]
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            vec![6, o[0], o[1], o[2], o[3]]
        }
    }
}

/// F3's warning (`finality.md` §9 rule 2), in the words the spec gives.
pub const OFFLINE_TOO_LONG_WARNING: &str = "This wallet was offline a long time: make sure \
    you're on the real Keystead network. A newer release carries a recent checkpoint that \
    settles it.";

/// What a node says when a branch finalised against its own final
/// checkpoint (§9 rule 6): in the log and in `getblockchaininfo`.
pub fn final_conflict_warning(conflict: &crate::chain::FinalConflict) -> String {
    format!(
        "CONFLICTING FINALITY: a {} branch (tip {}, forking at height {}) finalised epoch {} \
         at block {}, against this node's final epoch {} at block {}. This node stays on \
         its own chain. Stakers found signing both sides are burned when this node's \
         evidence reaches a block. Switch with `choosefinal <tip hash>` only on the \
         project's signed announcement of which chain the network follows, never on \
         anyone else's word.",
        if conflict.verified {
            "fully checked"
        } else {
            "longer than this node checks, so unverified,"
        },
        conflict.branch_tip,
        conflict.fork_height,
        conflict.theirs.0,
        conflict.theirs.1,
        conflict.ours.0,
        conflict.ours.1,
    )
}

/// The network range wider limits count by (pentest F-9; never bans):
/// an IPv4 /16 (an IPv4-mapped IPv6 address counts as
/// its IPv4 address) or an IPv6 /48, the prefix one site is commonly given,
/// as its first address. Wider than [`network_group`]'s IPv6 /32 would cut
/// off whole providers.
pub fn network_range(ip: IpAddr) -> IpAddr {
    match address_group(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            IpAddr::V4(std::net::Ipv4Addr::new(o[0], o[1], 0, 0))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], 0, 0, 0, 0, 0))
        }
    }
}

/// The address group per-address limits count by: an IPv4 address (an
/// IPv4-mapped IPv6 address counts as its IPv4 address), or an IPv6 /64,
/// which one host commonly has all of.
fn address_group(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

/// A held finality vote as relayed: with its signer's key (ADR 0080).
fn relayed(attestation: Attestation, key: keystead_consensus::bls::FfgKey) -> Message {
    Message::Attestation(Box::new(crate::message::RelayedAttestation {
        attestation,
        key,
    }))
}

/// Of what a node passes on, what a client gets (ADR 0048): only news of
/// blocks. Clients ask for everything else themselves (ADR 0034).
fn passes_to_clients(msg: &Message) -> bool {
    matches!(msg, Message::Inv(_))
}

/// Removes a peer from the table when its session ends for any reason.
struct Registration<'a> {
    node: &'a Node,
    id: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        lock(&self.node.peers).remove(&self.id);
    }
}

/// Ends a connection, its writer thread with it, however its session ends.
struct Closer<'a>(&'a Peer);

impl Drop for Closer<'_> {
    fn drop(&mut self) {
        self.0.disconnect();
    }
}

/// Bytes a peer may make us read and send per window: blocks served, and
/// everything a light-wallet request costs (ADR 0034). A small request can
/// otherwise make us read and send a great deal.
struct ServeBudget {
    window_start: u64,
    used: usize,
    cap: usize,
}

impl ServeBudget {
    fn new(now: u64) -> Self {
        Self::with_cap(now, SERVE_BYTES_PER_WINDOW)
    }

    /// A budget of `cap` bytes per [`SERVE_WINDOW_SECS`].
    fn with_cap(now: u64, cap: usize) -> Self {
        ServeBudget {
            window_start: now,
            used: 0,
            cap,
        }
    }

    /// Whether anything is left this window, without spending: checked
    /// before costly work whose size is only known after doing it.
    fn has_room(&mut self, now: u64) -> bool {
        self.spend(now, 0) && self.used < self.cap
    }

    /// Counts `bytes`; false once this window's budget is spent (the peer
    /// asks again later).
    fn spend(&mut self, now: u64, bytes: usize) -> bool {
        if now.saturating_sub(self.window_start) >= SERVE_WINDOW_SECS {
            self.window_start = now;
            self.used = 0;
        }
        self.used = self.used.saturating_add(bytes);
        self.used <= self.cap
    }
}

/// What to do with a block from a peer before the chain sees it
/// ([`Node::precheck_unseen_seed`]).
enum Precheck {
    /// To the chain, as usual.
    Go,
    /// Not now: the allowance for new RandomX seeds is used up. Asked for
    /// again later ([`RetryLater`]), never refused for good.
    Later,
    /// Its proof of work failed: the peer is banned.
    ProofFailed,
}

/// Proof engines for a block's new seed (pentest F-13): presync's own,
/// building a RandomX cache only within `builds`, and noting
/// the RandomX results that met their targets, for the chain to reuse.
struct Allowance<'a> {
    pow: &'a mut keystead_consensus::multi::PowCache,
    builds: &'a Mutex<SeedBuildLimit>,
    passed: Vec<crate::chain::RandomxPass>,
}

impl keystead_consensus::multi::PowEngines for Allowance<'_> {
    fn randomx(
        &mut self,
        seed: &Hash256,
    ) -> Result<&mut keystead_pow_algos::RandomX, keystead_consensus::BlockError> {
        if !self.pow.has_randomx(seed) && !lock(self.builds).allow(Instant::now()) {
            return Err(keystead_consensus::BlockError::PowEngine(
                "the allowance for RandomX caches for new seeds is used up".into(),
            ));
        }
        self.pow.randomx(seed)
    }

    fn kawpow(
        &mut self,
        epoch: u64,
    ) -> Result<&keystead_pow_algos::KawPowContext, keystead_consensus::BlockError> {
        self.pow.kawpow(epoch)
    }

    fn randomx_work(
        &mut self,
        seed: &Hash256,
        input: &[u8],
        target: primitive_types::U256,
    ) -> Result<Option<Hash256>, keystead_consensus::BlockError> {
        // Built (or refused) through `randomx`, then hashed by the cache.
        self.randomx(seed)?;
        let output = self.pow.randomx_work(seed, input, target)?;
        // Kept with its output: the block's own check takes it from the
        // chain's cache, and its seed needs it (ADR 0114).
        if let Some(out) = output {
            self.passed
                .push((*seed, Hash256::sha256(input), target, out));
        }
        Ok(output)
    }
}

/// What [`Node::read_active_block`] found.
enum Served {
    Block(Box<Block>),
    /// Not on the active chain (or not readable).
    NotHere,
    /// Its stored size is more than the budget has left: not decoded.
    OverBudget,
}

/// Whether an invalid block is the sender's own fault, so worth a short
/// ban (pentest F-14), rather than a refusal relative to this node's view:
/// a block it marked invalid before, or one building on such a block (an
/// honest peer may relay a branch it hasn't checked yet, or this node's
/// earlier verdict may come from a different copy). Those only end the
/// connection.
fn blames_sender(e: &ChainError) -> bool {
    !matches!(e, ChainError::KnownInvalid | ChainError::InvalidParent)
}

/// Records a block we declined from a peer. Bounded: forgetting old entries
/// only costs a retry.
fn remember_refused(refused: &mut BTreeSet<Hash256>, hash: Hash256) {
    if refused.len() >= 2 * MAX_INV {
        refused.clear();
    }
    refused.insert(hash);
}

impl Node {
    /// A node with a new random identity (for tests and throwaway nodes;
    /// a lasting node keeps its key with [crate::key::load_or_create]).
    pub fn new(chain: Chain) -> io::Result<Arc<Node>> {
        Self::with_key(chain, StaticKey::generate().map_err(io::Error::other)?)
    }

    /// A node whose identity on encrypted connections is key (ADR 0040).
    pub fn with_key(chain: Chain, key: StaticKey) -> io::Result<Arc<Node>> {
        Self::build(chain, key, false)
    }

    /// Test only: a node that speaks P2P protocol 29 as 0.1.5 did, for the
    /// mixed-version tests of ADR 0114's upgrade. It advertises 29 with a
    /// plain random nonce, takes only peers whose `Version` field says 29
    /// (as 0.1.5 did, so a 30 node passes), and sends and reads
    /// `HeadersBare` as plain headers. `chain` must be a regtest chain that
    /// never switches format (`proof_bound_id_height` of `u64::MAX`), as
    /// 0.1.5 knew no format 5. Refused on any other network and in any
    /// build without debug assertions; nothing in the configuration or the
    /// command line reaches it.
    #[doc(hidden)]
    pub fn new_as_protocol_29(chain: Chain) -> io::Result<Arc<Node>> {
        let params = chain.params();
        if !cfg!(debug_assertions)
            || params.network != keystead_consensus::Network::Regtest
            || params.proof_bound_id_height != u64::MAX
        {
            return Err(io::Error::other(
                "a protocol-29 node is for regtest tests only",
            ));
        }
        Self::build(
            chain,
            StaticKey::generate().map_err(io::Error::other)?,
            true,
        )
    }

    fn build(chain: Chain, key: StaticKey, legacy_29: bool) -> io::Result<Arc<Node>> {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).map_err(io::Error::other)?;
        let mut evict_key = [0u8; 32];
        getrandom::getrandom(&mut evict_key).map_err(io::Error::other)?;
        // Regtest's nodes are all local: the book takes local addresses.
        let regtest = chain.params().network == keystead_consensus::Network::Regtest;
        // The address book takes only the network's port (any on regtest).
        let book_port = if regtest {
            0
        } else {
            chain.params().default_p2p_port
        };
        let blocks = chain.block_reader();
        let network = chain.params().network;
        Ok(Arc::new(Node {
            params: chain.params(),
            blocks,
            chain: Mutex::new(chain),
            mempool: Mutex::new(Mempool::default()),
            votes: Mutex::new(BTreeMap::new()),
            attestations: Mutex::new(AttestationPool::default()),
            evidence: Mutex::new(crate::evidence::EvidenceGatherer::default()),
            template_evidence: Mutex::new(None),
            template_evidence_checks: AtomicU64::new(0),
            template_evidence_checking: Mutex::new(()),
            tip_voters: Mutex::new(None),
            signals_checked: AtomicU64::new(0),
            chain_stats: Mutex::new(None),
            aux_blocks: Mutex::new(BTreeMap::new()),
            aux_defaults: OnceLock::new(),
            monero: Mutex::new(Default::default()),
            bans: Mutex::new(BTreeMap::new()),
            clock: Mutex::new(crate::clock::ClockWatch::default()),
            offline_too_long: AtomicBool::new(false),
            shown_height: AtomicU64::new(0),
            addrs: Mutex::new(AddrBook::new(book_port)),
            advertise: AtomicU16::new(0),
            dialling: Mutex::new(BTreeSet::new()),
            kept: Mutex::new(BTreeSet::new()),
            feelers: Mutex::new(BTreeMap::new()),
            feelers_made: AtomicU64::new(0),
            stats_out: StatsOut::new(true),
            seed_counter: OnceLock::new(),
            seed_addrs: Mutex::new(BTreeSet::new()),
            stats_visits: Mutex::new(BTreeMap::new()),
            address_logs: AtomicBool::new(true),
            reach: Mutex::new([ReachState::default(); 2]),
            v6_port: AtomicU16::new(0),
            v6_works: AtomicBool::new(false),
            reach_checks: Mutex::new(BTreeMap::new()),
            reach_running: std::sync::atomic::AtomicUsize::new(0),
            seed_keys: Mutex::new(crate::seed_nodes::seed_keys(network).to_vec()),
            regtest_gate: AtomicBool::new(false),
            relay: OnceLock::new(),
            service: Mutex::new(None),
            peers: Mutex::new(BTreeMap::new()),
            connections: Mutex::new(ConnectionCounts::default()),
            next_peer_id: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
            nonce: if legacy_29 {
                u64::from_le_bytes(nonce)
            } else {
                version_nonce(u64::from_le_bytes(nonce))
            },
            legacy_29,
            key,
            groups: Mutex::new(BTreeMap::new()),
            recent_rejects: Mutex::new(RecentRejects::default()),
            seed_builds: Mutex::new(SeedBuildLimit::default()),
            evict_key,
        }))
    }

    /// The state an address group (or an outbound peer) keeps across its
    /// connections (pentest F-14), made if new. Bounded: past
    /// [`MAX_GROUP_STATES`], states no connection holds go first, the
    /// longest unused first.
    fn group_state(&self, key: BanKey) -> Group {
        let now = unix_now();
        let mut groups = lock(&self.groups);
        if let Some(state) = groups.get(&key) {
            lock(state).seen = now;
            return Group(Arc::clone(state));
        }
        if groups.len() >= MAX_GROUP_STATES {
            groups.retain(|_, s| {
                Arc::strong_count(s) > 1 || now.saturating_sub(lock(s).seen) < GROUP_STATE_KEEP_SECS
            });
        }
        if groups.len() >= MAX_GROUP_STATES {
            let mut idle: Vec<(u64, BanKey)> = groups
                .iter()
                .filter(|(_, s)| Arc::strong_count(s) == 1)
                .map(|(k, s)| (lock(s).seen, *k))
                .collect();
            idle.sort();
            let excess = groups.len() + 1 - MAX_GROUP_STATES;
            for (_, k) in idle.into_iter().take(excess) {
                groups.remove(&k);
            }
        }
        let state = Arc::new(Mutex::new(GroupState::new(now)));
        groups.insert(key, Arc::clone(&state));
        Group(state)
    }

    /// What `peer`'s budgets and bans are kept by: its address group if it
    /// came to us, else the address we dialled.
    fn group_key(peer: &Peer) -> BanKey {
        if peer.inbound {
            BanKey::Inbound(address_group(peer.addr.ip()))
        } else {
            BanKey::Outbound(peer.addr)
        }
    }

    /// This node's identity on encrypted connections: what wallets pin.
    pub fn public_key(&self) -> [u8; 32] {
        self.key.public()
    }

    /// Makes this node a chat relay (ADR 0038). Once only: false if it
    /// already is one.
    pub fn enable_relay(&self, relay: Relay) -> bool {
        self.relay.set(relay).is_ok()
    }

    pub fn relay(&self) -> Option<&Relay> {
        self.relay.get()
    }

    /// Sets what merged-mining calls use when the caller doesn't say. Once
    /// only: false if already set. Unset, they use SHA-256d and no address.
    pub fn set_aux_defaults(&self, defaults: crate::work::AuxDefaults) -> bool {
        self.aux_defaults.set(defaults).is_ok()
    }

    pub fn aux_defaults(&self) -> crate::work::AuxDefaults {
        self.aux_defaults.get().copied().unwrap_or_default()
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        for peer in lock(&self.peers).values() {
            peer.disconnect();
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Chain-wide figures at the current tip: the dev fund's and liquidity
    /// pool's coins, the staking rate and voting stake (ADR 0034, L3).
    /// Cached per tip: the fund and stake totals are kept running (ADR
    /// 0107), but the staking rate still reads the voter snapshot, and light
    /// clients and the wallet's overview ask far more often than once a block.
    pub fn chain_stats(&self) -> Result<ChainStats, ChainError> {
        let chain = lock(&self.chain);
        let tip = chain.tip_hash();
        if let Some(stats) = *lock(&self.chain_stats) {
            if stats.tip == tip {
                return Ok(stats);
            }
        }
        // Running totals kept with the coin set (ADR 0107): no scan here.
        let funds = chain.fund_totals();
        let (basis_points, voting_stake) = chain.staking_rate()?;
        let stats = ChainStats {
            tip,
            height: chain.height(),
            dev_fund_units: funds.dev_fund.units(),
            lp_units: funds.lp.units(),
            staking_apr_basis_points: basis_points,
            voting_stake_units: voting_stake.units(),
            voting_active: chain.voting_in_force(&tip)?,
            supply: Some(keystead_wire::Supply {
                issued_units: chain.totals().minted.units(),
                staked_units: funds.staked.units(),
            }),
        };
        *lock(&self.chain_stats) = Some(stats);
        Ok(stats)
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        lock(&self.peers)
            .iter()
            .map(|(id, p)| PeerInfo {
                id: *id,
                addr: p.addr,
                inbound: p.inbound,
                client: p.client,
                chat: p.chat,
                protocol: p.protocol,
                announced_protocol: p.announced,
                height: p.height.load(Ordering::Relaxed),
                key: p.key,
            })
            .collect()
    }

    /// What this node claims about its tip (`Message::Justified`).
    fn justified(&self) -> Option<Message> {
        let chain = lock(&self.chain);
        let epoch = chain.tip_justified_epoch().ok()?;
        Some(Message::Justified {
            tip: chain.tip_hash(),
            epoch,
        })
    }

    /// Validates a block and, if it becomes the new tip, announces it to
    /// every peer except the one it came from.
    pub fn submit_block(&self, block: &Block, from: Option<u64>) -> Result<Accepted, ChainError> {
        let mut gathered = Vec::new();
        let accepted = {
            let mut chain = lock(&self.chain);
            let accepted = chain.accept_block(block, unix_now())?;
            // A branch finalising a checkpoint against this node's own
            // (§9 rule 6): said loudly, once, and its votes go to the
            // evidence gatherer, so keys that signed both sides are burned.
            if let Some((conflict, votes)) = chain.take_new_conflict() {
                eprintln!("{}", final_conflict_warning(&conflict));
                gathered.extend(votes);
            }
            if let Accepted::NewTip {
                connected,
                disconnected,
            } = &accepted
            {
                lock(&self.mempool).chain_changed(connected, disconnected, &chain);
                // Who voted what in the new blocks, for wallets watching
                // their own key (§12), and votes now counted leave the pool
                // (review H1). Only for recent blocks: a wallet signs only
                // on a live chain, so initial sync skips this work (M4).
                let next_epoch = (chain.height() + 1) / self.params.ffg.checkpoint_interval;
                let recent = unix_now().saturating_sub(RECENT_BLOCK_SECS);
                let mut pool = lock(&self.attestations);
                for block in connected.iter().filter(|b| b.header.time >= recent) {
                    if let Ok(votes) = chain.indexed_votes(&block.id()) {
                        for vote in votes {
                            for key in &vote.keys {
                                pool.counted(key, &vote.data);
                                pool.saw(*key, vote.data);
                            }
                            gathered.push(vote);
                        }
                    }
                }
                pool.prune(next_epoch);
            } else if matches!(accepted, Accepted::SideChain)
                && block.header.time >= unix_now().saturating_sub(RECENT_BLOCK_SECS)
            {
                // A recent block on another branch: its votes are where a
                // key signing both sides of a fork shows (§8).
                if let Ok(votes) = chain.side_votes(&block.id()) {
                    gathered.extend(votes);
                }
            }
            accepted
        };
        // Outside the chain's lock: evidence found is relayed.
        self.gather(gathered);
        if let Accepted::NewTip { disconnected, .. } = &accepted {
            self.evidence_tick(!disconnected.is_empty());
        }
        if matches!(accepted, Accepted::NewTip { .. }) {
            // A refusal may not hold on the new tip (a coin now there, a
            // lock time passed): checked afresh.
            lock(&self.recent_rejects).clear();
            if let Some(justified) = self.justified() {
                self.broadcast(&justified, from);
            }
            self.broadcast(&Message::Inv(vec![block.id()]), from);
            self.note_unknown_signals();
            self.note_tip_time(block.header.time);
            self.drop_peers_left_behind();
        }
        Ok(accepted)
    }

    /// Whether the next block on our tip is past ADR 0114's switch (format
    /// 5), so peers on protocol 29 can't follow it.
    fn past_id_switch(&self) -> bool {
        lock(&self.chain).height().saturating_add(1) >= self.params.proof_bound_id_height
    }

    /// Once the next block is format 5, ends every connection on protocol
    /// 29 (ADR 0114's upgrade): a node or light client can't follow the
    /// chain from there, so it's left behind cleanly rather than stalling
    /// at the switch. Chat apps go too (owner, 2026-11-22): nothing on 29
    /// keeps any way to reach the chain or a wallet past the switch. New
    /// ones are refused at their version.
    fn drop_peers_left_behind(&self) {
        if !self.past_id_switch() {
            return;
        }
        // Out of the table at once, as an evicted peer is: its session
        // may linger until its socket's read returns (on Windows a
        // shutdown doesn't wake it), and it must hold no slot meanwhile.
        let old: Vec<Arc<Peer>> = {
            let mut peers = lock(&self.peers);
            let ids: Vec<u64> = peers
                .iter()
                .filter(|(_, p)| p.protocol < PROOF_BOUND_ID_PROTOCOL)
                .map(|(id, _)| *id)
                .collect();
            ids.iter().filter_map(|id| peers.remove(id)).collect()
        };
        for peer in old {
            eprintln!(
                "dropping peer {}: protocol {} can't follow header format 5",
                peer.addr, peer.protocol
            );
            peer.disconnect();
        }
    }

    /// Notes when a new tip reached us against the time it claims, and logs
    /// when the chain's clock starts or stops trailing real time by more
    /// than half an hour (ADR 0070's addendum: the warning a founder's lane
    /// operator alerts on).
    fn note_tip_time(&self, stamp: u64) {
        use crate::clock::{warning, Change};
        match lock(&self.clock).note(unix_now(), stamp) {
            Change::Started(lag) => eprintln!("warning: {}", warning(lag)),
            Change::Cleared => eprintln!("block times are back in step with real time"),
            Change::Unchanged => {}
        }
    }

    /// How far the chain's block times trail real time, in seconds, while
    /// they trail it by more than half an hour (ADR 0070's addendum).
    pub fn clock_lag(&self) -> Option<u64> {
        lock(&self.clock).lag(unix_now())
    }

    /// Whether this node was offline longer than finality's
    /// weak-subjectivity period (`finality.md` §9 rule 2, owner decision
    /// F3): it had finalised before, and its own final checkpoint is more
    /// than that many blocks below the chain it is shown: its own tip, or
    /// the highest headers a peer showed with their proofs checked
    /// (presync). Peers' announced heights don't count: any peer can claim
    /// any height (review). It follows the best chain as usual; the user is
    /// warned to make sure it is the real network. Once seen, it holds for
    /// the run: catching up would move the final checkpoint on whichever
    /// chain it follows, real or not. A node that never finalised (a new
    /// install) relies on its release's assumed checkpoint instead.
    pub fn offline_too_long(&self) -> bool {
        if self.offline_too_long.load(Ordering::Relaxed) {
            return true;
        }
        let too_long = {
            let chain = lock(&self.chain);
            match (chain.own_final_height(), chain.weak_subjectivity_blocks()) {
                (Ok(own), Ok(period)) if own > 0 => {
                    let shown = chain
                        .height()
                        .max(self.shown_height.load(Ordering::Relaxed));
                    shown.saturating_sub(own) > period
                }
                _ => false,
            }
        };
        if too_long {
            self.offline_too_long.store(true, Ordering::Relaxed);
        }
        too_long
    }

    /// Logs, once per complete signalling window, any upgrade bits most of
    /// it signalled that this node doesn't know (spec §4.9). A
    /// reorganisation that jumps past a window boundary is caught too.
    fn note_unknown_signals(&self) {
        let chain = lock(&self.chain);
        let complete = (chain.height() + 1)
            .checked_div(self.params.activation_window)
            .unwrap_or(0);
        if complete == 0 || self.signals_checked.swap(complete, Ordering::Relaxed) == complete {
            return;
        }
        for bit in chain.unknown_signals() {
            eprintln!(
                "warning: upgrade required: most recent blocks signal upgrade bit {bit}, which this node does not know"
            );
        }
    }

    /// The stakes whose votes on the current tip we will hold, in voting
    /// order (the committee, then a bounded number of backups), or `None`
    /// if voting is not active. Worked out once per tip: every incoming
    /// vote is checked against it, and ranking a large voter set for each
    /// one would let a peer keep the node busy with junk votes.
    fn tip_voters(&self, chain: &Chain) -> Result<(Hash256, TipVoters, TipBanned), ChainError> {
        let tip = chain.tip_hash();
        let mut cache = lock(&self.tip_voters);
        if let Some((hash, voters, banned)) = cache.as_ref() {
            if *hash == tip {
                return Ok((tip, voters.clone(), banned.clone()));
            }
        }
        let snapshot = chain.voters_for(&tip)?;
        let seed = chain.seed_of(&tip)?;
        let voters = chain.voting_in_force(&tip)?.then(|| {
            let depth = snapshot.len().min(COMMITTEE_SIZE + MAX_BACKUPS_HELD);
            // Drawn with the tip's seed, never its id (ADR 0114).
            Arc::new(snapshot.ranking(seed.as_hash(), depth))
        });
        let banned = Arc::new(chain.banned_keys_at(&tip)?);
        *cache = Some((tip, voters.clone(), banned.clone()));
        Ok((tip, voters, banned))
    }

    /// Accepts a vote on the current best block and relays it. Returns
    /// whether it was new. A vote is kept only if a block could actually
    /// carry it: right block, a stake in the voting order, a valid signature.
    pub fn submit_vote(&self, vote: Vote, from: Option<u64>) -> Result<bool, VoteError> {
        let new = {
            let chain = lock(&self.chain);
            let (tip, voters, banned) = self
                .tip_voters(&chain)
                .map_err(|e| VoteError::Chain(e.to_string()))?;
            if vote.block != tip {
                return Err(VoteError::NotForTip);
            }
            let voters = voters.ok_or(VoteError::VotingInactive)?;
            let stake = voters
                .iter()
                .find(|s| s.outpoint == vote.stake)
                .ok_or(VoteError::NotDue)?;
            // The key consensus checks: the stake's own, or its service
            // node's while it delegates (`delegation.md` §4). Checking the
            // stake's own key here refused every node-signed vote, and let
            // a delegator's own vote in, which then made every template
            // carrying it invalid.
            if !vote.verify(&stake.voter_key, self.params.magic) {
                return Err(VoteError::BadSignature);
            }
            // Consensus refuses a burned stake's vote (`finality.md` §8):
            // held here, it would make templates invalid too.
            if banned.contains(&stake.ffg_key) {
                return Err(VoteError::Burned);
            }
            let mut votes = lock(&self.votes);
            // The pool only ever holds votes for one block: the tip.
            votes.retain(|_, held| held.block == tip);
            // The first valid vote from a stake is kept and relayed; a
            // different one signed later (another verdict or other signals)
            // is ignored, so peers don't end up holding different votes for
            // one stake.
            match votes.entry(vote.stake) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(vote);
                    true
                }
                std::collections::btree_map::Entry::Occupied(_) => false,
            }
        };
        if new {
            self.broadcast(&Message::Vote(Box::new(vote)), from);
        }
        Ok(new)
    }

    /// The votes held for the current best block.
    pub fn votes_for_tip(&self) -> Vec<Vote> {
        let tip = lock(&self.chain).tip_hash();
        lock(&self.votes)
            .values()
            .filter(|v| v.block == tip)
            .copied()
            .collect()
    }

    /// Sends every vote we hold for the tip to every peer again. A vote
    /// that reached a peer before it had the block, or before it connected,
    /// was dropped there; without this it would never arrive.
    pub fn rebroadcast_votes(&self) {
        for vote in self.votes_for_tip() {
            self.broadcast(&Message::Vote(Box::new(vote)), None);
        }
        let mut singles = lock(&self.attestations).singles();
        // From a random point each time, so that if a peer's rate limit
        // cuts a rebroadcast short, it isn't always the same votes that
        // never get through (review H1).
        let mut start = [0u8; 8];
        if !singles.is_empty() && getrandom::getrandom(&mut start).is_ok() {
            let len = singles.len();
            singles.rotate_left((u64::from_le_bytes(start) % len as u64) as usize);
        }
        for (attestation, key) in singles {
            self.broadcast(&relayed(attestation, key), None);
        }
        // Evidence not yet carried on this chain, so a peer that missed it
        // (or connected since) can carry it (ADR 0080).
        let mut pending = {
            let chain = lock(&self.chain);
            let floor = chain.evidence_floor().ok().flatten();
            lock(&self.evidence).pending(
                &|key| !chain.burnable(key).unwrap_or(false),
                floor,
                crate::evidence::MAX_REBROADCAST,
            )
        };
        // From a random point too, so a peer's rate limit doesn't always
        // cut the same pieces (review M2).
        if !pending.is_empty() && getrandom::getrandom(&mut start).is_ok() {
            let len = pending.len();
            pending.rotate_left((u64::from_le_bytes(start) % len as u64) as usize);
        }
        for evidence in pending {
            self.broadcast(&Message::Evidence(Box::new(evidence)), None);
        }
    }

    /// Takes a wallet's finality vote (one signer) that the next block on
    /// the tip could carry, keeps it for templates, and relays it. Whether
    /// it was new. A vote whose signer's vote is already counted is
    /// dropped quietly (`Ok(false)`).
    pub fn submit_attestation(
        &self,
        attestation: Attestation,
        from: Option<u64>,
    ) -> Result<bool, AttestationError> {
        self.take_attestation(attestation, None, from, &mut || true)
    }

    /// A finality vote relayed with its signer's key (ADR 0080): as
    /// [`Node::submit_attestation`] if it fits the tip (and the key is the
    /// one its position names); otherwise, if the key is possession-proven
    /// here and the signature holds, kept as evidence and relayed while
    /// new, so a key signing on two branches is caught from relays alone.
    pub fn relay_attestation(
        &self,
        relayed: crate::message::RelayedAttestation,
        from: Option<u64>,
    ) -> Result<bool, AttestationError> {
        self.take_attestation(relayed.attestation, Some(relayed.key), from, &mut || true)
    }

    /// `foreign_budget` is asked before each signature check of a vote
    /// that doesn't fit the tip; refused, the vote is dropped unchecked.
    fn take_attestation(
        &self,
        attestation: Attestation,
        claimed: Option<keystead_consensus::bls::FfgKey>,
        from: Option<u64>,
        foreign_budget: &mut dyn FnMut() -> bool,
    ) -> Result<bool, AttestationError> {
        // Far longer than any committee's bits: refused before scanning.
        if attestation.bits.len() > MAX_COMMITTEE_BYTES {
            return Err(AttestationError::NotSingle);
        }
        let position =
            crate::attest::single_position(&attestation).ok_or(AttestationError::NotSingle)?;
        // A repeat costs nothing (f6 review H2): checked before anything.
        if lock(&self.attestations).contains(&attestation, position) {
            return Ok(false);
        }
        // The rules under the chain's lock; the signature after it, so a
        // stream of votes can't hold block processing up.
        let checked = {
            let chain = lock(&self.chain);
            match chain.check_next_attestation(&attestation, false) {
                Ok(voters) => Ok(*voters.first().ok_or(AttestationError::NotSingle)?),
                Err(ChainError::Invalid(e)) => {
                    // Another branch's vote, or one this tip can't take
                    // (yet, or any more): kept as evidence only, if its key
                    // has something here to burn, its target is near the
                    // tip's epoch (review H1), and it is one finality could
                    // count, so evidence from it could burn (ADR 0109).
                    let epoch = chain.height() / self.params.ffg.checkpoint_interval;
                    let target = attestation.data.target_epoch;
                    let floor = chain
                        .evidence_floor()
                        .map_err(|e| AttestationError::Chain(e.to_string()))?;
                    match claimed {
                        Some(key)
                            if target <= epoch + FOREIGN_EPOCHS_AHEAD
                                && target + FOREIGN_EPOCHS_BEHIND >= epoch
                                && floor.is_some_and(|floor| target >= floor)
                                && chain
                                    .burnable(&key)
                                    .map_err(|e| AttestationError::Chain(e.to_string()))? =>
                        {
                            Err(key)
                        }
                        _ => return Err(AttestationError::Invalid(e.to_string())),
                    }
                }
                Err(e) => return Err(AttestationError::Chain(e.to_string())),
            }
        };
        let (key, counted) = match checked {
            Ok(voter) => voter,
            Err(key) => return self.take_foreign_vote(attestation, key, from, foreign_budget),
        };
        if claimed.is_some_and(|claimed| claimed != key) {
            return Err(AttestationError::WrongKey);
        }
        // Already counted on the tip: nothing to keep or relay, so no
        // signature check either (f6 re-review).
        if counted {
            return Ok(false);
        }
        let root = self.params.ffg_root("vote", &attestation.data.to_bytes());
        if !keystead_consensus::bls::verify(&key, &root, &attestation.sig) {
            return Err(AttestationError::BadSignature);
        }
        let new = {
            // The aggregate's bits are rebuilt from positions: the rules
            // passed, so these bits have the committee's exact length in
            // bytes, and so will the aggregate's.
            let size = attestation.bits.len() * 8;
            let mut pool = lock(&self.attestations);
            pool.saw(key, attestation.data);
            pool.insert(&attestation, key, position, size)
        };
        self.gather(std::iter::once(keystead_consensus::ffg::IndexedVote {
            keys: vec![key],
            data: attestation.data,
            sig: attestation.sig,
        }));
        if new {
            self.broadcast(&relayed(attestation, key), from);
        }
        Ok(new)
    }

    /// A relayed vote that doesn't fit the tip, by a key proven here
    /// (ADR 0080): checked against that key, kept as evidence, and relayed
    /// while new. Never a template's: it isn't for this tip.
    fn take_foreign_vote(
        &self,
        attestation: Attestation,
        key: keystead_consensus::bls::FfgKey,
        from: Option<u64>,
        budget: &mut dyn FnMut() -> bool,
    ) -> Result<bool, AttestationError> {
        // A repeat costs nothing; past the peer's budget, nothing is
        // checked.
        let floor = lock(&self.chain).evidence_floor().ok().flatten();
        if lock(&self.evidence).holds(&key, &attestation.data, floor) || !budget() {
            return Ok(false);
        }
        let root = self.params.ffg_root("vote", &attestation.data.to_bytes());
        if !keystead_consensus::bls::verify(&key, &root, &attestation.sig) {
            return Err(AttestationError::BadSignature);
        }
        // A wallet watching its key learns of a vote it didn't sign on
        // another branch too (§12).
        lock(&self.attestations).saw(key, attestation.data);
        let kept = self.gather(std::iter::once(keystead_consensus::ffg::IndexedVote {
            keys: vec![key],
            data: attestation.data,
            sig: attestation.sig,
        }));
        if kept {
            self.broadcast(&relayed(attestation, key), from);
        }
        Ok(kept)
    }

    /// Gives checked votes to the evidence gatherer and relays any evidence
    /// they complete (ADR 0080). Whether any vote was new.
    fn gather(
        &self,
        votes: impl IntoIterator<Item = keystead_consensus::ffg::IndexedVote>,
    ) -> bool {
        let (mut kept, mut found) = (false, Vec::new());
        // The floor the gatherer judges evidence by and the keys it could
        // burn (ADR 0109), read first under the chain's lock alone.
        let (floor, staked) = {
            let chain = lock(&self.chain);
            (
                chain.evidence_floor().ok().flatten(),
                chain.staked_keys().unwrap_or_default(),
            )
        };
        let live = |key: &keystead_consensus::bls::FfgKey| staked.contains(key);
        {
            let mut gatherer = lock(&self.evidence);
            for vote in votes {
                let gathered = gatherer.gather(vote, self.params, floor, &live);
                kept |= gathered.kept;
                found.extend(gathered.found);
            }
        }
        // Verified admission (ADR 0109 C2): each piece found is checked as
        // the next block would check it, outside every lock, before it is
        // kept. Only a piece that passed is relayed (review M1: a key with
        // no coins left could otherwise double-sign for free and have every
        // node relay the result; ADR 0109: so could any key before finality
        // has switched on, or for votes below the floor).
        // A piece burning no key here is refused without its signatures
        // (review M4: the cheap test, as before C2).
        let (worth_checking, dead): (Vec<_>, Vec<_>) = found
            .into_iter()
            .partition(|evidence| crate::evidence::shared(evidence).any(&live));
        let mut checked = self.check_evidence(worth_checking);
        checked.extend(
            dead.into_iter()
                .map(|evidence| (evidence, crate::evidence::Verdict::NotLive)),
        );
        let mut relay = Vec::new();
        {
            let mut gatherer = lock(&self.evidence);
            for (evidence, verdict) in checked {
                let burns = matches!(verdict, crate::evidence::Verdict::Burns(_));
                gatherer.admit(evidence.clone(), verdict, floor, &live);
                if burns {
                    relay.push(evidence);
                }
            }
        }
        for evidence in relay {
            self.broadcast(&Message::Evidence(Box::new(evidence)), None);
        }
        kept
    }

    /// The check the next block on the tip would make of each piece
    /// (`crate::evidence::verdict`), on a copy of that block's state taken
    /// under the chain's lock and checked outside it (review H2). If the
    /// chain can't be read, every piece is `Unknown` and waits.
    fn check_evidence(
        &self,
        pieces: Vec<keystead_consensus::ffg::Evidence>,
    ) -> Vec<(keystead_consensus::ffg::Evidence, crate::evidence::Verdict)> {
        if pieces.is_empty() {
            return Vec::new();
        }
        let next = lock(&self.chain).next_evidence_state();
        match next {
            Ok((state, height)) => pieces
                .into_iter()
                .map(|piece| {
                    let verdict = crate::evidence::verdict(self.params, &state, height, &piece);
                    (piece, verdict)
                })
                .collect(),
            Err(_) => pieces
                .into_iter()
                .map(|piece| (piece, crate::evidence::Verdict::Unknown))
                .collect(),
        }
    }

    /// On a new tip (ADR 0109 C2): pieces that burn nothing here any more
    /// go dormant, and up to `VERIFY_PER_TIP` pieces are checked again and
    /// take a place if they pass. `reorganised`: blocks were disconnected,
    /// so spare pieces refused before are checked again. Outside every lock
    /// but the brief ones it takes; a chain error changes nothing.
    pub fn evidence_tick(&self, reorganised: bool) {
        let (tip, floor, staked) = {
            let chain = lock(&self.chain);
            let (Ok(floor), Ok(staked)) = (chain.evidence_floor(), chain.staked_keys()) else {
                return;
            };
            (chain.tip_hash(), floor, staked)
        };
        let live = |key: &keystead_consensus::bls::FfgKey| staked.contains(key);
        let picked = lock(&self.evidence).tick(&tip, floor, &live, reorganised);
        let checked = self.check_evidence(picked);
        let mut gatherer = lock(&self.evidence);
        for (evidence, verdict) in checked {
            gatherer.admit(evidence, verdict, floor, &live);
        }
    }

    /// Evidence from a peer (ADR 0080): checked in full as the next block
    /// would check it, then held for templates and relayed. Whether it was
    /// new here. Evidence this chain can't take (its keys are burned
    /// already, hold nothing, or aren't proven here) is dropped quietly: an
    /// honest peer on another branch can send it.
    pub fn submit_evidence(
        &self,
        evidence: keystead_consensus::ffg::Evidence,
        from: Option<u64>,
    ) -> Result<bool, EvidenceError> {
        self.take_evidence(evidence, from, &mut || true)
    }

    /// `budget` is asked before a piece's signatures are checked; refused,
    /// the piece is dropped unchecked.
    fn take_evidence(
        &self,
        evidence: keystead_consensus::ffg::Evidence,
        from: Option<u64>,
        budget: &mut dyn FnMut() -> bool,
    ) -> Result<bool, EvidenceError> {
        // Cheap first, under the chain's lock (review H2): a repeat, or a
        // piece burning nothing here, is dropped before any signature.
        let (state, height, staked) = {
            let chain = lock(&self.chain);
            let burns =
                crate::evidence::shared(&evidence).any(|key| chain.burnable(key).unwrap_or(false));
            if !burns {
                return Ok(false);
            }
            let (state, height) = chain
                .next_evidence_state()
                .map_err(|e| EvidenceError::Chain(e.to_string()))?;
            let floor = state.evidence_floor();
            if !crate::evidence::counts(&evidence, floor)
                || lock(&self.evidence).has(&evidence, floor)
            {
                return Ok(false);
            }
            (state, height, chain.staked_keys().unwrap_or_default())
        };
        if !budget() {
            return Ok(false);
        }
        keystead_consensus::ffg::check_data(&[], std::slice::from_ref(&evidence), 0, self.params)
            .map_err(|_| EvidenceError::Invalid("malformed evidence"))?;
        // The pairings outside the chain's lock, on a copy of the next
        // block's state: block processing isn't held up (review H2).
        let mut trial = (*state).clone();
        let body = keystead_consensus::ffg_state::BodyUndo::default();
        let burned = match trial.apply_evidence(self.params, height, &evidence, &body, true) {
            Ok(burns) => crate::evidence::burns_by_key(&state, &burns),
            // What no honest relay sends: it checked the piece in full.
            Err(keystead_consensus::BlockError::BadFinalityData(
                what @ ("evidence names an invalid key"
                | "evidence inline proof"
                | "evidence signature"),
            )) => return Err(EvidenceError::Invalid(what)),
            Err(_) => return Ok(false),
        };
        // Checked as the next block would check it: admitted (ADR 0109 C2).
        if !lock(&self.evidence).admit(
            evidence.clone(),
            crate::evidence::Verdict::Burns(burned),
            state.evidence_floor(),
            &|key| staked.contains(key),
        ) {
            return Ok(false);
        }
        self.broadcast(&Message::Evidence(Box::new(evidence)), from);
        Ok(true)
    }

    /// The finality votes a block on the tip can carry now: one aggregate
    /// per committee and vote, each checked as that block would check it
    /// (one with every voter already counted is left out), at most
    /// `max_attestations_per_block`.
    pub fn attestations_for(&self, chain: &Chain) -> Vec<Attestation> {
        let params = self.params;
        let next_epoch = (chain.height() + 1) / params.ffg.checkpoint_interval;
        let candidates = {
            let mut pool = lock(&self.attestations);
            pool.prune(next_epoch);
            pool.aggregates(&|_, _, _, _| true)
        };
        // Every vote in the pool had its signature checked when it came
        // in, so their aggregates hold; only the rules are checked again
        // here, for the next block (no pairing per template, review M3).
        // And each aggregate's signers must be the keys its votes were
        // checked against when they came in (f6 review N2): if a position
        // ever named another key, the aggregate would be invalid, so the
        // group is left out.
        candidates
            .into_iter()
            .filter(|(a, keys)| {
                chain.check_next_attestation(a, false).is_ok_and(|voters| {
                    voters.iter().map(|(k, _)| k).eq(keys.iter())
                        && voters.iter().any(|(_, counted)| !counted)
                })
            })
            .map(|(a, _)| a)
            .take(params.ffg.max_attestations_per_block)
            .collect()
    }

    /// The finality vote `key` should sign now, if any.
    pub fn finality_duty(
        &self,
        key: &keystead_consensus::bls::FfgKey,
    ) -> Result<Option<FinalityDuty>, ChainError> {
        lock(&self.chain).finality_duty(key)
    }

    /// How many distinct network groups (IPv4 /16, IPv6 /32) among the
    /// nodes this node dialled last announced our tip, or a block at most
    /// [`CONFIRM_WITHIN`] below it on our chain (ADR 0079).
    pub fn tip_confirming_groups(&self) -> usize {
        // Only peers this node chose to dial (review M1): inbound ones are
        // whoever reached us, and an attacker can fill those slots.
        let peers: Vec<(SocketAddr, Option<Hash256>)> = lock(&self.peers)
            .values()
            .filter(|p| !p.client && !p.inbound)
            .map(|p| (p.addr, *lock(&p.claimed_tip)))
            .collect();
        let chain = lock(&self.chain);
        let height = chain.height();
        let near = |tip: &Hash256| {
            (height.saturating_sub(CONFIRM_WITHIN)..=height).any(|h| chain.hash_at(h) == Some(*tip))
        };
        confirming_groups(&peers, &near)
    }

    /// Whether this release pins any seed keys (ADR 0120): none on regtest
    /// unless a test pins some, so the seeds' path is closed there.
    pub fn has_seed_keys(&self) -> bool {
        !lock(&self.seed_keys).is_empty()
    }

    /// How many distinct release-pinned seeds this node dialled and is
    /// connected to, whatever tip they announced: 0 means none is reached.
    pub fn connected_seeds(&self) -> usize {
        let pinned = lock(&self.seed_keys).clone();
        lock(&self.peers)
            .values()
            .filter(|p| !p.client && !p.inbound && pinned.contains(&p.key))
            .map(|p| p.key)
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// How many distinct release-pinned seeds (ADR 0120) among the nodes
    /// this node dialled last announced our tip, or a block at most
    /// [`CONFIRM_WITHIN`] below it. A seed is known by the key it proved on
    /// the encrypted connection (ADR 0040), never by its address: whoever
    /// answers at a seed's address without its key isn't counted.
    pub fn tip_confirming_seeds(&self) -> usize {
        let pinned = lock(&self.seed_keys).clone();
        if pinned.is_empty() {
            return 0;
        }
        let peers: Vec<([u8; 32], Option<Hash256>)> = lock(&self.peers)
            .values()
            .filter(|p| !p.client && !p.inbound)
            .map(|p| (p.key, *lock(&p.claimed_tip)))
            .collect();
        let chain = lock(&self.chain);
        let height = chain.height();
        let near = |tip: &Hash256| {
            (height.saturating_sub(CONFIRM_WITHIN)..=height).any(|h| chain.hash_at(h) == Some(*tip))
        };
        confirming_seeds(&peers, &pinned, &near)
    }

    /// Whether a node this node dialled announced a tip on a branch that
    /// leaves ours more than [`CONFIRM_WITHIN`] blocks below our tip
    /// (ADR 0120): not a race for the latest block but another chain, which
    /// stops a key's watch on the seeds' word. Only tips this node holds
    /// can be judged: a tip on a branch with less work than ours may never
    /// be fetched, so it is never seen here (ADR 0120, "Limits"). The long
    /// watch's length is the defence then.
    pub fn branch_conflict(&self) -> bool {
        let tips: Vec<Hash256> = lock(&self.peers)
            .values()
            .filter(|p| !p.client && !p.inbound)
            .filter_map(|p| *lock(&p.claimed_tip))
            .collect();
        let chain = lock(&self.chain);
        tips.iter().any(|tip| conflicts(&chain, tip))
    }

    /// Where a key's first watch on this computer stands (ADR 0079, ADR
    /// 0120): peers in [`CONFIRMING_GROUPS`] groups confirm the tip, or
    /// [`CONFIRMING_SEEDS`] pinned seeds do with no dialled peer on a
    /// conflicting branch (then the long watch), or neither yet.
    pub fn watch_gate(&self) -> WatchGate {
        let groups = self.tip_confirming_groups();
        if groups >= CONFIRMING_GROUPS {
            return WatchGate::Groups;
        }
        let seeds = self.tip_confirming_seeds();
        if self.branch_conflict() {
            return WatchGate::Conflict;
        }
        if seeds >= CONFIRMING_SEEDS {
            return WatchGate::Seeds;
        }
        WatchGate::Waiting { groups, seeds }
    }

    /// Test only, regtest only: takes `keys` as the seeds' node keys, so a
    /// local network can stand in for the release's seeds (ADR 0120).
    /// Refused on every other network: there only the release pins them.
    #[doc(hidden)]
    pub fn pin_seed_keys_for_regtest(&self, keys: Vec<[u8; 32]>) -> Result<(), &'static str> {
        if self.params.network != keystead_consensus::Network::Regtest {
            return Err("seed keys come only from the release off regtest");
        }
        *lock(&self.seed_keys) = keys;
        self.regtest_gate.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Whether a key's chain is confirmed before its first watch here
    /// ([`crate::first_watch`]): everywhere but regtest, which has no
    /// outside peers, unless a test pinned seed keys there.
    pub fn confirms_before_watch(&self) -> bool {
        self.params.network != keystead_consensus::Network::Regtest
            || self.regtest_gate.load(Ordering::SeqCst)
    }

    /// The operator's choice after a conflicting final checkpoint (§9 rule
    /// 6): follow the branch ending at `tip`, checked in full first, and
    /// take its final checkpoint as this node's own.
    pub fn choose_final(&self, tip: Hash256) -> Result<(), ChainError> {
        let mut chain = lock(&self.chain);
        let (connected, disconnected) = chain.choose_final(tip)?;
        lock(&self.mempool).chain_changed(&connected, &disconnected, &chain);
        lock(&self.recent_rejects).clear();
        let next_epoch = (chain.height() + 1) / self.params.ffg.checkpoint_interval;
        lock(&self.attestations).prune(next_epoch);
        drop(chain);
        // The new branch's evidence state (review L2).
        self.evidence_tick(true);
        if let Some(justified) = self.justified() {
            self.broadcast(&justified, None);
        }
        self.broadcast(&Message::Inv(vec![tip]), None);
        Ok(())
    }

    /// What a block on the tip can carry now of finality data: attestations
    /// and evidence, each checked as that block would check it.
    /// The evidence takes only what the attestations leave of the block's
    /// signature budget (§11), so the two always fit together.
    pub fn finality_for(&self, chain: &Chain) -> crate::miner::FinalityItems {
        let attestations = self.attestations_for(chain);
        let evidence = self.evidence_after(chain, attestations.len());
        crate::miner::FinalityItems {
            attestations,
            evidence,
        }
    }

    /// The evidence a block on the tip can carry now (`crate::evidence`)
    /// beside the attestations [`Self::attestations_for`] gives it, each
    /// piece checked as that block would check it.
    pub fn evidence_for(&self, chain: &Chain) -> Vec<keystead_consensus::ffg::Evidence> {
        let attestations = self.attestations_for(chain).len();
        self.evidence_after(chain, attestations)
    }

    /// Checks the pieces a template on the tip would be offered, signatures
    /// included, outside the chain's lock, for [`Self::evidence_for`] to
    /// use (ADR 0080's review H2, as relayed evidence is checked): called
    /// before a template takes the chain's lock, so only the cheap part of
    /// the check is done under it. Each piece is checked once per tip. A
    /// chain error, or a tip that moves meanwhile, leaves nothing new: the
    /// template then checks what it must itself.
    pub fn check_template_evidence(&self) {
        let _one_at_a_time = lock(&self.template_evidence_checking);
        let (tip, state, height, pending) = {
            let chain = lock(&self.chain);
            let floor = chain.evidence_floor().ok().flatten();
            let pending = lock(&self.evidence).pending(
                &|key| !chain.burnable(key).unwrap_or(false),
                floor,
                crate::evidence::TEMPLATE_TRIES,
            );
            if pending.is_empty() {
                return;
            }
            let Ok((state, height)) = chain.next_evidence_state() else {
                return;
            };
            (chain.tip_hash(), state, height, pending)
        };
        let unchecked: Vec<keystead_consensus::ffg::Evidence> = {
            let done = lock(&self.template_evidence);
            let known = |piece: &keystead_consensus::ffg::Evidence| {
                done.as_ref()
                    .is_some_and(|c| c.tip == tip && c.verdicts.iter().any(|(e, _)| e == piece))
            };
            pending.into_iter().filter(|p| !known(p)).collect()
        };
        if unchecked.is_empty() {
            return;
        }
        let verdicts: Vec<(keystead_consensus::ffg::Evidence, bool)> = unchecked
            .into_iter()
            .map(|piece| {
                self.template_evidence_checks
                    .fetch_add(1, Ordering::Relaxed);
                let passed = matches!(
                    crate::evidence::verdict(self.params, &state, height, &piece),
                    crate::evidence::Verdict::Burns(_)
                );
                (piece, passed)
            })
            .collect();
        // Kept only if they are still for the tip: a template never takes
        // an answer for another one.
        let chain = lock(&self.chain);
        if chain.tip_hash() != tip {
            return;
        }
        let mut done = lock(&self.template_evidence);
        let entry = match done.as_mut() {
            Some(c) if c.tip == tip => c,
            _ => done.insert(CheckedEvidence {
                tip,
                verdicts: Vec::new(),
            }),
        };
        for (piece, passed) in verdicts {
            if !entry.verdicts.iter().any(|(e, _)| *e == piece) {
                entry.verdicts.push((piece, passed));
            }
        }
        let over = entry.verdicts.len().saturating_sub(CHECKED_EVIDENCE);
        entry.verdicts.drain(..over);
    }

    /// How many pieces [`Self::check_template_evidence`] has checked. For
    /// tests.
    #[doc(hidden)]
    pub fn template_evidence_checks(&self) -> u64 {
        self.template_evidence_checks.load(Ordering::Relaxed)
    }

    /// [`Self::evidence_for`] in a block whose attestations take `used`
    /// signature checks.
    fn evidence_after(&self, chain: &Chain, used: usize) -> Vec<keystead_consensus::ffg::Evidence> {
        let tip = chain.tip_hash();
        let floor = chain.evidence_floor().ok().flatten();
        // The best checked pieces only, so the check below, under the
        // chain's lock, is bounded (seventh review, High 2).
        let pending = lock(&self.evidence).pending(
            &|key| !chain.burnable(key).unwrap_or(false),
            floor,
            crate::evidence::TEMPLATE_TRIES,
        );
        if pending.is_empty() {
            return Vec::new();
        }
        // Pieces checked beforehand for this tip, outside the lock, aren't
        // checked with their signatures again here.
        let checked = lock(&self.template_evidence);
        let earlier = |piece: &keystead_consensus::ffg::Evidence| {
            checked
                .as_ref()
                .filter(|c| c.tip == tip)
                .and_then(|c| c.verdicts.iter().find(|(e, _)| e == piece))
                .map(|(_, passed)| *passed)
        };
        // A chain error changes nothing.
        let picked = chain.next_evidence(&pending, used, &earlier);
        drop(checked);
        let Ok((taken, refused)) = picked else {
            return Vec::new();
        };
        // They wait, checked again from the next tip on (f8 review M1, M2;
        // C2: kept, not dropped).
        lock(&self.evidence).refuse(tip, &refused);
        taken
    }

    /// What `key` was seen voting lately, in blocks or relayed (§12: a
    /// wallet stops signing if its key signs anything it didn't).
    pub fn seen_votes(&self, key: &keystead_consensus::bls::FfgKey) -> Vec<VoteData> {
        lock(&self.attestations).seen(key)
    }

    /// The stakes that may vote on the current best block right now and
    /// have not yet done so, in voting order. Empty when voting is inactive.
    pub fn voters_wanted(&self) -> Result<(Hash256, Vec<Stake>), ChainError> {
        let chain = lock(&self.chain);
        let (tip, voters, banned) = self.tip_voters(&chain)?;
        let Some(voters) = voters else {
            return Ok((tip, Vec::new()));
        };
        let tip_time = chain.entry(&tip).map_or(0, |e| e.header.time);
        // Never more than the ranks we hold votes for, however old the tip
        // is (while syncing, the tip can be days old).
        let allowed = admissible_ranks(tip_time, unix_now(), voters.len(), self.params);
        let held = lock(&self.votes);
        let wanted = voters[..allowed.min(voters.len())]
            .iter()
            .filter(|s| held.get(&s.outpoint).is_none_or(|v| v.block != tip))
            // A burned stake can't vote (`finality.md` §8).
            .filter(|s| !banned.contains(&s.ffg_key))
            .copied()
            .collect();
        Ok((tip, wanted))
    }
    /// Adds a transaction to the mempool and relays it.
    pub fn submit_tx(&self, tx: Tx, from: Option<u64>) -> Result<Hash256, MempoolError> {
        self.submit_tx_pausing(tx, from, || {})
    }

    /// [`Node::submit_tx`], calling `pause` once where the signatures are
    /// about to be checked, with no lock held. For tests: they take the
    /// chain's lock there, or spend the coins, to show what this order of
    /// work allows (ADR 0086 item 15).
    #[doc(hidden)]
    pub fn submit_tx_pausing(
        &self,
        tx: Tx,
        from: Option<u64>,
        pause: impl FnOnce(),
    ) -> Result<Hash256, MempoolError> {
        let (_, accepted) = self.accept_tx(&tx, pause);
        let txid = accepted?;
        self.broadcast(&Message::Tx(Box::new(tx)), from);
        Ok(txid)
    }

    /// Puts `tx` in the mempool, its signatures checked without the chain's
    /// lock (pentest F-11, ADR 0086 item 15): the cheap checks and a copy
    /// of its coins under the lock, the signatures outside it, then
    /// everything again under the lock with that result, used only if the
    /// tip and the coins are still the same. A new tip in between means
    /// checking again; after [`TX_CHECK_ATTEMPTS`] the last try checks
    /// under the lock, so a busy chain never starves a transaction. Returns
    /// the tip the outcome was worked out on, with the outcome.
    fn accept_tx(&self, tx: &Tx, pause: impl FnOnce()) -> (Hash256, Result<Hash256, MempoolError>) {
        let mut pause = Some(pause);
        let mut attempt = 1;
        loop {
            let snapshot = {
                let chain = lock(&self.chain);
                match lock(&self.mempool).snapshot(tx, &chain) {
                    Ok(snapshot) => snapshot,
                    Err(e) => return (chain.tip_hash(), Err(e)),
                }
            };
            if let Some(pause) = pause.take() {
                pause();
            }
            let checked = snapshot.check(tx);
            let chain = lock(&self.chain);
            let holds = match checked.holds(tx, &chain) {
                Ok(holds) => holds,
                Err(e) => return (chain.tip_hash(), Err(e.into())),
            };
            if holds || attempt >= TX_CHECK_ATTEMPTS {
                let accepted = lock(&self.mempool).accept_checked(tx.clone(), &chain, checked);
                return (chain.tip_hash(), accepted);
            }
            attempt += 1;
        }
    }

    /// A transaction a peer sent (pentest F-11): dropped unread if it was
    /// refused lately on this tip or the peer's group is past its
    /// transaction bytes; a refusal that depends only on the transaction
    /// and the chain is remembered with the tip, and a broken signature
    /// counted against the group (a short ban past [`MAX_BAD_TXS`]).
    /// Whether the peer should be banned.
    fn submit_peer_tx(&self, tx: Tx, peer: &Peer, id: u64, group: &Group) -> bool {
        let wtxid = tx.wtxid();
        let tip = lock(&self.chain).tip_hash();
        if lock(&self.recent_rejects).contains(tip, &wtxid) {
            return false;
        }
        if !group.spend_tx(unix_now(), tx.encoded_len()) {
            return false;
        }
        // The tip comes back with the outcome, read under the same lock, so
        // a refusal is recorded with the tip it was worked out on.
        let (tip, accepted) = self.accept_tx(&tx, || {});
        match accepted {
            Ok(_) => {
                self.broadcast(&Message::Tx(Box::new(tx)), Some(id));
                peer.last_useful.store(unix_now(), Ordering::Relaxed);
                false
            }
            // Here already: nothing learned, nothing to remember. Nor a
            // refusal for the mempool's state (full, or a coin another
            // pending transaction spends): that changes without a new tip.
            Err(MempoolError::AlreadyKnown)
            | Err(MempoolError::Chain(_))
            | Err(MempoolError::Full)
            | Err(MempoolError::Conflict) => false,
            Err(e) => {
                lock(&self.recent_rejects).insert(tip, wtxid);
                let forged = matches!(
                    e,
                    MempoolError::Invalid(
                        keystead_consensus::TxError::BadSignature(_)
                            | keystead_consensus::TxError::BadPubkey(_)
                            | keystead_consensus::TxError::BadDepositSignature
                    )
                );
                forged && group.bad_tx()
            }
        }
    }

    /// Before a block from a peer goes to the chain (pentest F-13): a
    /// merged RandomX block naming a seed its branch has never used, which
    /// anyone can make up, has its proof checked here first, outside the
    /// chain's lock, in presync's own engines (so the active chain's
    /// RandomX caches are never evicted, as ADR 0074 does for presync), and
    /// only within `builds`: the node-wide allowance for peers that came to
    /// us, a connection's own for a peer we dialled (so a flood from inbound
    /// addresses can't keep out the block that introduces Monero's next
    /// seed).
    fn precheck_unseen_seed(&self, block: &Block, builds: &Mutex<SeedBuildLimit>) -> Precheck {
        let (unseen, checks, own) = {
            let chain = lock(&self.chain);
            let Some(unseen) = chain.unseen_seed(block, unix_now()) else {
                return Precheck::Go;
            };
            (unseen, chain.proof_checks(), chain.presync_pow())
        };
        let mut own = lock(&own);
        let mut engines = Allowance {
            pow: &mut own,
            builds,
            passed: Vec::new(),
        };
        let checked = keystead_consensus::multi::check_proof(
            &block.header,
            &block.pow_proof,
            unseen.height,
            &unseen.native_seed,
            &unseen.seeds,
            &mut engines,
            self.params,
        );
        match checked {
            Ok(_) => {
                let mut checks = lock(&checks);
                for (seed, input, target, output) in engines.passed {
                    checks.remember_randomx_pass(seed, input, target, output);
                }
                Precheck::Go
            }
            // Over the allowance, or this node couldn't build the cache:
            // not the peer's fault. Another peer will offer the block again.
            Err(keystead_consensus::BlockError::PowEngine(_)) => Precheck::Later,
            Err(e) if ChainError::Invalid(e.clone()).is_proof_failure() => Precheck::ProofFailed,
            // Anything else the chain refuses as usual.
            Err(_) => Precheck::Go,
        }
    }

    /// An active-chain block for a peer (pentest F-15): whether it is on
    /// the active chain is asked under the chain's lock, its stored bytes
    /// read after it (ADR 0086 item 15), charged to `budget` by their size,
    /// and only then decoded. A block that leaves the active chain between
    /// the two is still the block the peer asked for by its hash.
    fn read_active_block(&self, hash: &Hash256, budget: &Group, now: u64) -> Served {
        let under_lock = {
            let chain = lock(&self.chain);
            if !chain.is_active(hash) {
                return Served::NotHere;
            }
            // A store without a reader: read under the lock, as before.
            self.blocks.is_none().then(|| chain.block_bytes(hash))
        };
        let read = match (under_lock, &self.blocks) {
            (Some(read), _) => read,
            (None, Some(blocks)) => blocks.block_bytes(&hash.0).map_err(ChainError::from),
            (None, None) => Ok(None),
        };
        let bytes = match read {
            Ok(Some(bytes)) => bytes,
            _ => return Served::NotHere,
        };
        if !budget.spend(now, bytes.len()) {
            return Served::OverBudget;
        }
        match Block::from_bytes(&bytes) {
            Ok(block) => Served::Block(Box::new(block)),
            Err(_) => Served::NotHere,
        }
    }

    fn broadcast(&self, msg: &Message, except: Option<u64>) {
        // Clients ask for what they want (ADR 0034): of what we pass on,
        // they get only news of blocks.
        let to_clients = passes_to_clients(msg);
        let Ok(frame) = msg.frame(self.params.magic) else {
            return;
        };
        let targets: Vec<Arc<Peer>> = lock(&self.peers)
            .iter()
            .filter(|(id, p)| Some(**id) != except && (to_clients || !p.client))
            .map(|(_, p)| Arc::clone(p))
            .collect();
        // Only queued (pentest F-10): a slow peer never holds up the rest,
        // and one whose queue is full is dropped.
        for peer in targets {
            peer.relay(&frame);
        }
    }

    /// Counts a new socket against its limit. Inbound sockets have a total
    /// and a per-IP limit, and while handshaking a place among the
    /// half-open ones (pentest F-9); outbound ones, being our own choice,
    /// have only a total. The two pools are separate.
    fn reserve_connection(
        self: &Arc<Self>,
        ip: IpAddr,
        inbound: Option<&TcpStream>,
    ) -> Option<ConnectionSlot> {
        // Per address group (an IPv6 /64 is one), so one host can't take
        // more than its share by using many of its addresses.
        let range = network_range(ip);
        let ip = address_group(ip);
        let mut connections = lock(&self.connections);
        let mut half_open = None;
        if let Some(stream) = inbound {
            let total: usize = connections.inbound_by_ip.values().sum();
            let from_ip = connections.inbound_by_ip.get(&ip).copied().unwrap_or(0);
            let from_range = connections
                .half_open
                .values()
                .filter(|h| h.range == range)
                .count();
            if total >= MAX_INBOUND_SOCKETS
                || from_ip >= MAX_CONNECTIONS_PER_IP
                || from_range >= MAX_HALF_OPEN_PER_RANGE
            {
                return None;
            }
            let socket = stream.try_clone().ok()?;
            if connections.half_open.len() >= MAX_HALF_OPEN {
                let victim =
                    half_open_victim(connections.half_open.iter().map(|(id, h)| (*id, h.range)));
                if let Some(evicted) = victim.and_then(|id| connections.half_open.remove(&id)) {
                    // Its thread sees the handshake fail and frees the rest.
                    let _ = evicted.socket.shutdown(Shutdown::Both);
                }
            }
            let id = connections.next_half_open;
            connections.next_half_open += 1;
            connections.half_open.insert(id, HalfOpen { range, socket });
            half_open = Some(id);
            connections.inbound_by_ip.insert(ip, from_ip + 1);
        } else {
            if connections.outbound >= MAX_OUTBOUND_SOCKETS {
                return None;
            }
            connections.outbound += 1;
        }
        Some(ConnectionSlot {
            node: Arc::clone(self),
            ip,
            inbound: inbound.is_some(),
            half_open,
        })
    }

    /// Bans the peer for [`BAN_SECS`] (ADR 0072): its address group if it
    /// came to us, the address we dialled if not. Never its network range
    /// (see [`BanKey`]).
    fn ban(&self, peer: &Peer) {
        let key = Self::group_key(peer);
        eprintln!(
            "banning {} for 24 hours: it sent a block whose proof of work failed",
            peer.addr
        );
        lock(&self.bans).insert(key, unix_now().saturating_add(BAN_SECS));
    }

    /// Bans the peer's address group (the address we dialled, if outbound)
    /// for [`SHORT_BAN_SECS`] (pentest F-14), so reconnecting doesn't renew
    /// what it was cut off for. A longer ban in force stays.
    fn short_ban(&self, peer: &Peer, why: &str) {
        let key = Self::group_key(peer);
        if self.address_logs.load(Ordering::Relaxed) {
            eprintln!("banning {} for 10 minutes: {why}", peer.addr);
        } else {
            eprintln!("banning a peer for 10 minutes: {why}");
        }
        let until = unix_now().saturating_add(SHORT_BAN_SECS);
        let mut bans = lock(&self.bans);
        let entry = bans.entry(key).or_insert(until);
        *entry = (*entry).max(until);
    }

    fn is_banned(&self, key: BanKey) -> bool {
        let now = unix_now();
        let mut bans = lock(&self.bans);
        bans.retain(|_, until| *until > now);
        bans.contains_key(&key)
    }

    /// Whether an inbound connection from `ip` is refused: its address
    /// group is banned.
    fn inbound_banned(&self, ip: IpAddr) -> bool {
        self.is_banned(BanKey::Inbound(address_group(ip)))
    }

    /// The bans in force and when each ends.
    pub fn bans(&self) -> Vec<(BanKey, u64)> {
        let now = unix_now();
        let mut bans = lock(&self.bans);
        bans.retain(|_, until| *until > now);
        bans.iter().map(|(k, u)| (*k, *u)).collect()
    }

    /// Starts accepting inbound peers. Returns the bound address (useful
    /// when `addr` asked for port 0).
    pub fn listen(self: &Arc<Self>, addr: SocketAddr) -> io::Result<SocketAddr> {
        let listener = TcpListener::bind(addr)?;
        let local = listener.local_addr()?;
        self.accept_on(listener)?;
        if Family::of(&local) == Family::V6 {
            self.v6_port.store(local.port(), Ordering::Relaxed);
        }
        Ok(local)
    }

    /// Starts accepting inbound peers over IPv6 too (ADR 0121), on `addr`
    /// (an IPv6 address, usually `[::]` and the IPv4 listener's port). The
    /// socket takes IPv6 only, so it never collides with an IPv4 listener
    /// on the same port: Windows does so by default, Linux and macOS
    /// otherwise bind both families. A computer without IPv6 fails here;
    /// the caller carries on over IPv4.
    pub fn listen_v6(self: &Arc<Self>, addr: SocketAddr) -> io::Result<SocketAddr> {
        use socket2::{Domain, Protocol, Socket, Type};
        if Family::of(&addr) != Family::V6 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an IPv6 address",
            ));
        }
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_only_v6(true)?;
        // As std's listener does on Unix (a restart can rebind at once);
        // Windows' std leaves it off, and so does this.
        #[cfg(unix)]
        socket.set_reuse_address(true)?;
        socket.bind(&addr.into())?;
        socket.listen(128)?;
        let listener: TcpListener = socket.into();
        let local = listener.local_addr()?;
        // Named to seeds only once the loop runs (review L6).
        self.accept_on(listener)?;
        self.v6_port.store(local.port(), Ordering::Relaxed);
        Ok(local)
    }

    /// The accept loop for `listener`, on a thread of its own.
    fn accept_on(self: &Arc<Self>, listener: TcpListener) -> io::Result<()> {
        // Non-blocking so the loop can notice shutdown.
        listener.set_nonblocking(true)?;
        let node = Arc::clone(self);
        thread::spawn(move || {
            while !node.is_shutting_down() {
                match listener.accept() {
                    Ok((stream, remote)) => {
                        if node.inbound_banned(remote.ip()) {
                            continue;
                        }
                        if Family::of(&remote) == Family::V6 {
                            node.v6_works.store(true, Ordering::Relaxed);
                        }
                        // Over the limit: the socket is closed before any
                        // thread or buffer is spent on it.
                        let Some(slot) = node.reserve_connection(remote.ip(), Some(&stream)) else {
                            continue;
                        };
                        if stream.set_nonblocking(false).is_ok() {
                            node.spawn_peer(stream, true, slot);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(200)),
                }
            }
        });
        Ok(())
    }

    /// Opens an outbound connection.
    pub fn connect(self: &Arc<Self>, addr: SocketAddr) -> io::Result<()> {
        if self.is_banned(BanKey::Outbound(addr)) {
            return Err(io::Error::other("that peer is banned"));
        }
        let slot = self
            .reserve_connection(addr.ip(), None)
            .ok_or_else(|| io::Error::other("connection limit reached"))?;
        let stream = match TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT) {
            Ok(stream) => stream,
            Err(e) => {
                // No route: IPv6 doesn't work here (any more). Another
                // failure (a closed port, a timeout) says nothing about it.
                if Family::of(&addr) == Family::V6
                    && matches!(
                        e.kind(),
                        io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::HostUnreachable
                            // Linux with a link-local IPv6 address only.
                            | io::ErrorKind::AddrNotAvailable
                    )
                {
                    self.v6_works.store(false, Ordering::Relaxed);
                }
                return Err(e);
            }
        };
        if Family::of(&addr) == Family::V6 {
            self.v6_works.store(true, Ordering::Relaxed);
        }
        self.spawn_peer(stream, false, slot);
        Ok(())
    }

    /// Tells the nodes this node dials that it accepts connections on
    /// `port` (`Listening`, ADR 0084), so they pass its address on; `None`:
    /// it stays unadvertised (the wallet's default, for privacy).
    pub fn set_advertise(&self, port: Option<u16>) {
        let port = port.unwrap_or(0);
        // A new port (the router's mapping changed) is tested afresh.
        let old = self.advertise.swap(port, Ordering::Relaxed);
        if old != port {
            let mut reach = lock(&self.reach);
            reach[Family::V4.index()] = ReachState::default();
            // The IPv6 port is the listener's own, whatever the router
            // maps: its answer stands, unless advertising starts or stops
            // (review L3).
            if old == 0 || port == 0 {
                reach[Family::V6.index()] = ReachState::default();
            }
        }
    }

    /// Whether IPv6 works here, as connections showed (ADR 0121).
    pub fn ipv6_works(&self) -> bool {
        self.v6_works.load(Ordering::Relaxed)
    }

    /// The port this node names to a peer of `family`, in `CheckReach` and
    /// `Listening` (ADR 0121); 0: none. Over IPv4 the advertised port (the
    /// router's mapping, when there is one). Over IPv6, where no router
    /// maps ports, the IPv6 listener's own port, and only while this node
    /// advertises at all.
    fn port_for(&self, family: Family) -> u16 {
        let advertise = self.advertise.load(Ordering::Relaxed);
        match family {
            Family::V4 => advertise,
            Family::V6 if advertise != 0 => self.v6_port.load(Ordering::Relaxed),
            Family::V6 => 0,
        }
    }

    /// Whether this node announces itself (`Listening`) to a peer of
    /// `family` without asking first. Over IPv4: unless a seed found it
    /// unreachable (ADR 0084, as before). Over IPv6: only once a seed found
    /// it reachable (ADR 0121, owner 2026-12-10), since a home computer's
    /// IPv6 address often has no open port.
    fn may_announce(&self, family: Family) -> bool {
        let known = lock(&self.reach)[family.index()].known;
        match family {
            Family::V4 => known != Some(false),
            Family::V6 => known == Some(true),
        }
    }

    /// On an outbound seed connection, at each message: today's note when
    /// the connection outlived midnight (review H1), a question left
    /// unanswered given up on (announcing as before, review M2), and the
    /// reach question asked again when due (review M1).
    fn seed_conn_tick(
        &self,
        peer: &Peer,
        magic: [u8; 4],
        now: u64,
        reach_asked: &mut Option<(u64, u16)>,
        reach_asked_last: &mut u64,
    ) -> Result<(), WireError> {
        if self.stats_out.due_to(&peer.addr, now) {
            if let Some((day_id, release)) = self.stats_out.note(now) {
                peer.send(&Message::Stats { day_id, release }, magic)?;
                self.stats_out.sent_to(peer.addr, now);
            }
        }
        let family = Family::of(&peer.addr);
        let port = self.port_for(family);
        if let Some((at, asked_port)) = *reach_asked {
            if now.saturating_sub(at) >= REACH_ANSWER_SECS {
                *reach_asked = None;
                if port != 0 && port == asked_port && self.may_announce(family) {
                    peer.send(&Message::Listening(port), magic)?;
                }
            }
        } else if now.saturating_sub(*reach_asked_last) >= REACH_RETRY_SECS
            && self.ask_reach_of(peer, port, now)
        {
            peer.send(&Message::CheckReach(port), magic)?;
            *reach_asked = Some((now, port));
            *reach_asked_last = now;
        }
        Ok(())
    }

    /// Makes a retry after a single "no" due now, instead of after
    /// [`REACH_RETRY_SECS`] (for tests).
    #[doc(hidden)]
    pub fn reach_retry_now(&self) {
        for r in lock(&self.reach).iter_mut() {
            r.at = r.at.min(1);
        }
    }

    /// Forgets what the seeds said about reaching this node, so the next
    /// seed connection (or an open one, at its next message) asks again:
    /// after the user lets the app through a firewall (review M1).
    pub fn recheck_reach(&self) {
        *lock(&self.reach) = [ReachState::default(); 2];
    }

    /// How many nodes' addresses this node knows.
    pub fn known_addresses(&self) -> usize {
        lock(&self.addrs).len()
    }

    /// Adds addresses as if `source` had sent them (for tests and tools).
    pub fn add_addresses(&self, addrs: &[NetAddr], source: &SocketAddr) {
        lock(&self.addrs).add(addrs, source, unix_now());
    }

    /// Finds and keeps peers (ADR 0084, ADR 0108): keeps
    /// [`TARGET_OUTBOUND`] outbound connections to nodes, each in its own
    /// network group, dialled from the address book; when it has no node to
    /// try and no peer at all, looks the network's seed nodes up again
    /// (unless `use_seeds` is false). The book is read from `book` and saved
    /// there every ten minutes and on shutdown. Beside it, `anchors.dat`
    /// keeps two outbound peers across a restart, dialled first. Every two
    /// minutes a short feeler connection tests an address, so working ones
    /// reach the tried table and a tried one is only replaced after it
    /// fails a test.
    /// Whether this node counts itself in the network page's stats: its
    /// daily note to the seed servers (`--no-stats`; Advanced mode's "Count
    /// this node in network stats"). On unless turned off.
    pub fn set_stats_enabled(&self, on: bool) {
        self.stats_out.set_enabled(on);
    }

    pub fn stats_enabled(&self) -> bool {
        self.stats_out.enabled()
    }

    /// Makes this node a seed server that counts the notes it is sent
    /// (`--stats-dir`). False if it already counts.
    pub fn count_stats(&self, counter: SeedCounter) -> bool {
        self.seed_counter.set(counter).is_ok()
    }

    /// Writes a counting seed's day so far (at shutdown).
    pub fn save_stats(&self) {
        if let Some(counter) = self.seed_counter.get() {
            let _ = counter.save();
        }
    }

    /// Whether this node accepts connections from outside, as a seed found
    /// by dialling it back: `None` while not known (no seed on protocol 31
    /// has answered yet, or the node doesn't accept connections).
    /// Reachable over either family counts (ADR 0121); otherwise the IPv4
    /// answer, since most computers without IPv6 never get an IPv6 one.
    pub fn reachable(&self) -> Option<bool> {
        let [v4, v6] = *lock(&self.reach);
        if v6.known == Some(true) {
            Some(true)
        } else {
            v4.known
        }
    }

    /// [`Self::reachable`] for one address family only (ADR 0121).
    pub fn reachable_over(&self, family: Family) -> Option<bool> {
        lock(&self.reach)[family.index()].known
    }

    /// Whether to ask a seed now about `family`: never answered, answered
    /// "no" once over [`REACH_RETRY_SECS`] ago, or answered over an hour
    /// ago.
    fn reach_due(&self, family: Family, now: u64) -> bool {
        let r = lock(&self.reach)[family.index()];
        let since = now.saturating_sub(r.at);
        r.at == 0
            || (r.noes > 0 && r.noes < REACH_NOES && since >= REACH_RETRY_SECS)
            || since >= REACH_RECHECK_SECS
    }

    /// A seed's answer about `family`: "yes" is believed at once; "no"
    /// only the [`REACH_NOES`]th time in a row.
    fn note_reach(&self, family: Family, ok: bool, now: u64) {
        let mut all = lock(&self.reach);
        let r = &mut all[family.index()];
        if ok {
            r.known = Some(true);
            r.noes = 0;
        } else {
            r.noes = r.noes.saturating_add(1);
            if r.noes >= REACH_NOES {
                r.known = Some(false);
            }
        }
        r.at = now.max(1);
    }

    /// Whether this node asks `peer` (an outbound seed connection) whether
    /// it can be reached, on `port`: over the family of that connection,
    /// since the seed dials back the address it came from. `port` is
    /// [`Self::port_for`] that family, 0 (never asked) over IPv6 while no
    /// IPv6 listener runs (ADR 0121; review L2 kept it to IPv4 before).
    fn ask_reach_of(&self, peer: &Peer, port: u16, now: u64) -> bool {
        port != 0 && self.reach_due(Family::of(&peer.addr), now)
    }

    /// On a counting seed: tries a connection to `peer`'s own address (the
    /// one this connection comes from: never one it names) on `port`.
    /// `None` when the rate limits say not now (one per network group a
    /// minute, [`REACH_MAX_RUNNING`] at once): no answer is given then.
    fn dial_back(&self, peer: &Peer, port: u16, now: u64) -> Option<bool> {
        if port == 0 {
            return Some(false);
        }
        if !admit_reach(&mut lock(&self.reach_checks), &peer.addr, now) {
            return None;
        }
        if self.reach_running.fetch_add(1, Ordering::SeqCst) >= REACH_MAX_RUNNING {
            self.reach_running.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let target = SocketAddr::new(peer.addr.ip(), port);
        let ok = TcpStream::connect_timeout(&target, REACH_TIMEOUT).is_ok();
        self.reach_running.fetch_sub(1, Ordering::SeqCst);
        Some(ok)
    }

    /// Whether log lines may name peers' addresses (`--no-address-logs`).
    pub fn set_address_logs(&self, on: bool) {
        self.address_logs.store(on, Ordering::Relaxed);
    }

    /// The seed servers this node tells (as looked up, or set by a test).
    pub fn note_seeds(&self, seeds: &[SocketAddr]) {
        lock(&self.seed_addrs).extend(seeds.iter().copied());
    }

    /// Dials `seed` only to give it today's `Stats`, closing once it has it.
    pub fn visit_seed_for_stats(self: &Arc<Self>, seed: SocketAddr) {
        lock(&self.stats_visits).insert(seed, unix_now());
        let node = Arc::clone(self);
        let spawned = thread::Builder::new().spawn(move || {
            if node.connect(seed).is_err() {
                lock(&node.stats_visits).remove(&seed);
            }
        });
        if spawned.is_err() {
            lock(&self.stats_visits).remove(&seed);
        }
    }

    pub fn start_discovery(self: &Arc<Self>, book: Option<std::path::PathBuf>, use_seeds: bool) {
        let anchors_path = book.as_ref().map(|path| path.with_file_name("anchors.dat"));
        // Today's stats ID beside the book: a restart the same day is
        // counted once.
        if let Some(path) = &book {
            self.stats_out
                .keep_day_in(path.with_file_name(crate::netstats::DAY_ID_FILE));
        }
        let mut anchors = Vec::new();
        if let Some(path) = &book {
            let port = if self.params.network == keystead_consensus::Network::Regtest {
                0
            } else {
                self.params.default_p2p_port
            };
            *lock(&self.addrs) = AddrBook::load(path, port, unix_now());
        }
        if let Some(path) = &anchors_path {
            anchors = crate::addrbook::take_anchors(path);
        }
        // The peers this node had before it stopped come first, before any
        // stranger can fill its slots.
        for addr in &anchors {
            if !self.is_banned(BanKey::Outbound(*addr)) {
                self.dial_in_background(*addr);
            }
        }
        let feeler_secs = if self.params.network == keystead_consensus::Network::Regtest {
            REGTEST_FEELER_SECS
        } else {
            FEELER_SECS
        };
        let node = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("discovery".into())
            .spawn(move || {
                let mut saved_at = unix_now();
                // Seeds are looked up at once on the first pass.
                let mut seeds_at = 0u64;
                // The last time this node had an outbound node peer.
                let mut had_outbound_at = 0u64;
                let mut feeler_at = unix_now();
                // The first pass's seed lookup tries IPv6 already.
                let mut v6_probe_at = unix_now() + V6_PROBE_SECS;
                // The first visit to a seed for the network page's count:
                // a random while after start.
                let mut stats_at = {
                    let mut pick = [0u8; 8];
                    let _ = getrandom::getrandom(&mut pick);
                    unix_now() + 60 + u64::from_le_bytes(pick) % STATS_FIRST_VISIT_SECS
                };
                // The outbound peers last saved as anchors: written whenever
                // they change, since a node or wallet may stop without
                // this thread ever reaching its end (review H1). The taken
                // anchors aren't saved again unless they connect (L6).
                let mut saved_anchors: Vec<SocketAddr> = Vec::new();
                while !node.is_shutting_down() {
                    thread::sleep(DISCOVERY_INTERVAL);
                    let now = unix_now();
                    if let Some(path) = &book {
                        if now.saturating_sub(saved_at) >= BOOK_SAVE_SECS {
                            let mut book = lock(&node.addrs);
                            book.expire(now);
                            let _ = book.save(path);
                            saved_at = now;
                        }
                    }
                    lock(&node.addrs).resolve_collisions(now);
                    let feeling: BTreeSet<SocketAddr> = {
                        let mut feelers = lock(&node.feelers);
                        feelers.retain(|_, began| now.saturating_sub(*began) < FEELER_GIVE_UP_SECS);
                        feelers.keys().copied().collect()
                    };
                    let (connected, groups, outbound) = {
                        let peers = lock(&node.peers);
                        let nodes: Vec<&Arc<Peer>> = peers.values().filter(|p| !p.client).collect();
                        let connected: BTreeSet<SocketAddr> =
                            nodes.iter().map(|p| p.addr).collect();
                        // Kept peers have slots of their own
                        // (`keep_connected`): not counted here, so
                        // discovery still finds its full set of others.
                        let kept = lock(&node.kept);
                        let outbound: Vec<SocketAddr> = nodes
                            .iter()
                            .filter(|p| {
                                !p.inbound && !feeling.contains(&p.addr) && !kept.contains(&p.addr)
                            })
                            .map(|p| p.addr)
                            .collect();
                        drop(kept);
                        let groups: BTreeSet<Vec<u8>> =
                            outbound.iter().map(network_group).collect();
                        (connected, groups, outbound)
                    };
                    lock(&node.addrs).still_connected(&outbound, now);
                    let anchors_now: Vec<SocketAddr> = outbound
                        .iter()
                        .take(crate::addrbook::MAX_ANCHORS)
                        .copied()
                        .collect();
                    if !anchors_now.is_empty() && anchors_now != saved_anchors {
                        if let Some(path) = &anchors_path {
                            let _ = crate::addrbook::save_anchors(path, &anchors_now);
                        }
                        saved_anchors = anchors_now;
                    }
                    let outbound = outbound.len();
                    if outbound > 0 {
                        had_outbound_at = now;
                    }
                    // A feeler: with at least one working peer, test one
                    // address (a collision's holder first) and close.
                    if outbound > 0 && now.saturating_sub(feeler_at) >= feeler_secs {
                        feeler_at = now;
                        let mut busy = connected.clone();
                        busy.extend(lock(&node.dialling).iter().copied());
                        let mut pick = [0u8; 8];
                        let _ = getrandom::getrandom(&mut pick);
                        let target = {
                            let mut book = lock(&node.addrs);
                            let found = book.feeler(
                                &busy,
                                now,
                                u64::from_le_bytes(pick),
                                node.ipv6_works(),
                            );
                            if let Some(addr) = found {
                                book.attempt(&addr, now);
                            }
                            found
                        };
                        if let Some(addr) = target {
                            lock(&node.feelers).insert(addr, now);
                            node.dial_feeler(addr);
                        }
                    }
                    // No outbound node peer for a minute: the seed nodes,
                    // whatever the book holds (a stale or poisoned book
                    // can't keep them out, review M2).
                    if use_seeds
                        && now.saturating_sub(had_outbound_at) >= SEED_FALLBACK_SECS
                        && now.saturating_sub(seeds_at) >= SEED_RETRY_SECS
                    {
                        seeds_at = now;
                        let seeds = crate::seed_nodes::resolve_seed_nodes(node.params.network);
                        node.note_seeds(&seeds);
                        for addr in seeds {
                            let seed = NetAddr { addr, seen: now };
                            lock(&node.addrs).add(&[seed], &addr, now);
                            if !connected.contains(&addr) && !lock(&node.dialling).contains(&addr) {
                                node.dial_in_background(addr);
                            }
                        }
                    }
                    // IPv6 not known to work: one IPv6 seed address dialled
                    // an hour (ADR 0121, re-review). Otherwise a blip, seeds
                    // gaining IPv6 while it runs, or peers found before the
                    // seeds were needed would leave it off all session.
                    if use_seeds && !node.ipv6_works() && now >= v6_probe_at {
                        v6_probe_at = now + V6_PROBE_SECS;
                        let seeds = crate::seed_nodes::resolve_seed_nodes(node.params.network);
                        let dialling = lock(&node.dialling).clone();
                        if let Some(addr) = seeds.into_iter().find(|s| {
                            Family::of(s) == Family::V6
                                && !connected.contains(s)
                                && !dialling.contains(s)
                        }) {
                            node.note_seeds(&[addr]);
                            node.dial_in_background(addr);
                        }
                    }
                    // Once a UTC day, today's `Stats` to one seed server
                    // (docs/design/network-stats.md): on a connection made
                    // only for it, unless one to a seed is open (that one
                    // was told when it connected).
                    lock(&node.stats_visits)
                        .retain(|_, began| now.saturating_sub(*began) < FEELER_GIVE_UP_SECS);
                    if use_seeds && now >= stats_at && node.stats_out.due(now) {
                        stats_at = now + STATS_RETRY_SECS;
                        let mut seeds = crate::seed_nodes::resolve_seed_nodes(node.params.network);
                        node.note_seeds(&seeds);
                        // A visit over IPv6 where it doesn't work would
                        // only fail and lose the day's count for an hour
                        // (review M1).
                        if !node.ipv6_works() {
                            seeds.retain(|s| Family::of(s) == Family::V4);
                        }
                        let busy = |s: &SocketAddr| {
                            connected.contains(s) || lock(&node.dialling).contains(s)
                        };
                        if !seeds.iter().any(busy) && !seeds.is_empty() {
                            let mut pick = [0u8; 8];
                            let _ = getrandom::getrandom(&mut pick);
                            let seed =
                                seeds[(u64::from_le_bytes(pick) % seeds.len() as u64) as usize];
                            node.visit_seed_for_stats(seed);
                        }
                    }
                    let dialling: Vec<SocketAddr> = lock(&node.dialling).iter().copied().collect();
                    if outbound + dialling.len() >= TARGET_OUTBOUND {
                        continue;
                    }
                    let mut connected = connected;
                    connected.extend(dialling.iter().copied());
                    connected.extend(lock(&node.feelers).keys().copied());
                    let mut groups = groups;
                    groups.extend(dialling.iter().map(network_group));
                    // Regtest's nodes all share one machine's group.
                    if node.params.network == keystead_consensus::Network::Regtest {
                        groups.clear();
                    }
                    let mut pick = [0u8; 8];
                    let _ = getrandom::getrandom(&mut pick);
                    let v6 = node.ipv6_works();
                    let candidate = {
                        let mut book = lock(&node.addrs);
                        let found =
                            book.pick(&connected, &groups, now, u64::from_le_bytes(pick), v6);
                        if let Some(addr) = found {
                            book.attempt(&addr, now);
                        }
                        found
                    };
                    if let Some(addr) = candidate {
                        node.dial_in_background(addr);
                    }
                }
                if let Some(path) = &book {
                    let _ = lock(&node.addrs).save(path);
                }
            });
    }

    /// Runs this node as a helper node (ADR 0105) with `key`: it signs and
    /// relays the votes of every seat its key is voter for. Once only.
    pub fn start_service(
        self: &Arc<Self>,
        key: keystead_wallet_core::service_key::ServiceKey,
    ) -> Arc<crate::service::ServiceNode> {
        let mut running = lock(&self.service);
        // Already running: the one running stays (one key signs at a time).
        if let Some(service) = running.as_ref() {
            return Arc::clone(service);
        }
        let service = crate::service::ServiceNode::start(self, key);
        *running = Some(Arc::clone(&service));
        service
    }

    /// Stops helper-node mode, if it runs (the node goes on as an ordinary
    /// node; it can be started again).
    pub fn stop_service(&self) {
        // Taken out first: stopping waits for its thread, never while
        // holding this lock.
        let service = lock(&self.service).take();
        if let Some(service) = service {
            service.stop();
        }
    }

    /// What the helper node has done, if this node runs as one.
    pub fn service_info(&self) -> Option<crate::service::ServiceInfo> {
        lock(&self.service).as_ref().map(|s| s.info())
    }

    /// Feeler connections whose handshake worked since this node started
    /// (ADR 0108).
    pub fn feelers_made(&self) -> u64 {
        self.feelers_made.load(Ordering::Relaxed)
    }

    /// How many addresses the book holds as tried (connected to before).
    pub fn tried_addresses(&self) -> usize {
        lock(&self.addrs).tried_len()
    }

    /// Dials a feeler (ADR 0108) on a thread of its own; it is forgotten
    /// as a feeler however the attempt ends.
    fn dial_feeler(self: &Arc<Self>, addr: SocketAddr) {
        let node = Arc::clone(self);
        let spawned = thread::Builder::new().spawn(move || {
            if node.connect(addr).is_err() {
                lock(&node.feelers).remove(&addr);
            }
        });
        if spawned.is_err() {
            lock(&self.feelers).remove(&addr);
        }
    }

    /// Keeps outbound connections to `addrs` (`kstd-node --connect`): dials
    /// each at once, and again whenever its connection is lost or a dial
    /// fails, waiting longer each time (10 s doubling to 10 minutes, reset
    /// once a connection holds 5 minutes; [`crate::kept`]). Kept peers have
    /// slots of their own beside discovery's [`TARGET_OUTBOUND`] and its
    /// one-per-network-group rule, but stay within
    /// [`MAX_OUTBOUND_SOCKETS`]; a banned one waits out its ban. Runs on a
    /// thread of its own, with or without discovery.
    pub fn keep_connected(self: &Arc<Self>, addrs: &[SocketAddr]) {
        if addrs.is_empty() {
            return;
        }
        lock(&self.kept).extend(addrs.iter().copied());
        let check = if self.params.network == keystead_consensus::Network::Regtest {
            KEPT_CHECK_REGTEST
        } else {
            KEPT_CHECK
        };
        let node = Arc::clone(self);
        let mut schedule: BTreeMap<SocketAddr, KeptPeer> = addrs
            .iter()
            .map(|a| (*a, KeptPeer::new(unix_now())))
            .collect();
        let _ = thread::Builder::new()
            .name("kept-peers".into())
            .spawn(move || {
                while !node.is_shutting_down() {
                    let now = unix_now();
                    let connected: BTreeSet<SocketAddr> = lock(&node.peers)
                        .values()
                        .filter(|p| !p.inbound && !p.client)
                        .map(|p| p.addr)
                        .collect();
                    for (addr, peer) in schedule.iter_mut() {
                        let seen = if connected.contains(addr) {
                            Seen::Connected
                        } else if lock(&node.dialling).contains(addr) {
                            Seen::Dialling
                        } else {
                            Seen::Down
                        };
                        // Banned: not dialled, and no attempt spent.
                        if seen == Seen::Down && node.is_banned(BanKey::Outbound(*addr)) {
                            continue;
                        }
                        match peer.check(now, seen) {
                            Step::Nothing => {}
                            Step::Connected => eprintln!("kept peer {addr}: connected"),
                            Step::Lost { retry_in } => {
                                eprintln!("kept peer {addr}: lost, redialling in {retry_in} s")
                            }
                            Step::Dial { retry_in } => {
                                if retry_in > kept::FIRST_RETRY_SECS {
                                    eprintln!(
                                        "kept peer {addr}: dialling again \
                                         (next try in {retry_in} s if it fails)"
                                    );
                                }
                                node.dial_in_background(*addr);
                            }
                        }
                    }
                    thread::sleep(check);
                }
            });
    }

    /// The peers [`Node::keep_connected`] keeps.
    pub fn kept_peers(&self) -> Vec<SocketAddr> {
        lock(&self.kept).iter().copied().collect()
    }

    /// Dials `addr` on a thread of its own, so a slow connect holds up
    /// nothing else.
    fn dial_in_background(self: &Arc<Self>, addr: SocketAddr) {
        // A seed being visited for the count is left to the visit, which
        // would otherwise take this connection for itself (review L3).
        if lock(&self.stats_visits).contains_key(&addr) {
            return;
        }
        lock(&self.dialling).insert(addr);
        let node = Arc::clone(self);
        let spawned = thread::Builder::new().spawn(move || {
            let _ = node.connect(addr);
            lock(&node.dialling).remove(&addr);
        });
        if spawned.is_err() {
            lock(&self.dialling).remove(&addr);
        }
    }

    /// Passes `addrs` on to a few node peers other than `except`
    /// (ADR 0084), chosen at random.
    fn relay_addrs(&self, addrs: Vec<NetAddr>, except: u64) {
        if addrs.is_empty() {
            return;
        }
        let mut targets: Vec<Arc<Peer>> = lock(&self.peers)
            .iter()
            .filter(|(id, p)| **id != except && !p.client)
            .map(|(_, p)| Arc::clone(p))
            .collect();
        let Ok(message) = Message::Addr(addrs).frame(self.params.magic) else {
            return;
        };
        for _ in 0..ADDR_RELAY_PEERS {
            if targets.is_empty() {
                break;
            }
            let mut pick = [0u8; 8];
            let _ = getrandom::getrandom(&mut pick);
            let i = (u64::from_le_bytes(pick) % targets.len() as u64) as usize;
            let peer = targets.swap_remove(i);
            peer.relay(&message);
        }
    }

    /// Clears expired chat envelopes from the relay (ADR 0038) on its own
    /// timer, apart from the keepalive, so a large clearing never holds up
    /// pings or votes. Does nothing on a node that doesn't relay.
    pub fn start_relay_maintenance(self: &Arc<Self>) {
        if self.relay.get().is_none() {
            return;
        }
        let node = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("relay-maintenance".into())
            .spawn(move || {
                while !node.is_shutting_down() {
                    thread::sleep(RELAY_MAINTENANCE_INTERVAL);
                    if let Some(relay) = node.relay.get() {
                        let _ = relay.maintain(unix_now());
                    }
                }
            });
    }

    /// Fetches the launch beacon's drand signature for block 1's template
    /// once its round is due (ADR 0126), from several mirrors, keeping only
    /// one that verifies; until then block 1's template waits. Only on a
    /// node asked for block 1's template (a miner, a pool's node): a wallet
    /// that doesn't mine never contacts drand (review L2). Every 3 s for
    /// the first two minutes after the round is due, then every 10 s
    /// (review L3). Ends once it has the signature or the chain is past
    /// block 0. Nothing to do on a network without a beacon.
    /// `setlaunchbeacon` gives it by hand.
    pub fn start_launch_beacon(self: &Arc<Self>) {
        let Some(beacon) = self.params.launch_beacon else {
            return;
        };
        let node = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("launch-beacon".into())
            .spawn(move || {
                let mut said = false;
                while !node.is_shutting_down() {
                    let wanted = {
                        let chain = lock(&node.chain);
                        if chain.height() >= 1 || chain.launch_beacon().is_some() {
                            return;
                        }
                        chain.launch_beacon_wanted()
                    };
                    let now = unix_now();
                    let due = beacon.round_time();
                    if !wanted || now < due {
                        thread::sleep(Duration::from_secs(
                            due.saturating_sub(now).clamp(1, 30),
                        ));
                        continue;
                    }
                    match crate::launch_beacon::fetch(&beacon) {
                        Ok((sig, mirror)) => {
                            match lock(&node.chain).set_launch_beacon(&sig) {
                                Ok(()) => eprintln!(
                                    "launch beacon: drand round {} from {mirror}, verified; block 1 can be mined",
                                    beacon.round
                                ),
                                Err(e) => eprintln!("launch beacon: {e}"),
                            }
                            return;
                        }
                        Err(e) => {
                            if !said {
                                eprintln!(
                                    "launch beacon: drand round {} not fetched yet ({e}); trying again, or give it with setlaunchbeacon",
                                    beacon.round
                                );
                                said = true;
                            }
                            let retry = if unix_now() < due + 120 { 3 } else { 10 };
                            thread::sleep(Duration::from_secs(retry));
                        }
                    }
                }
            });
    }

    /// Pings peers periodically and drops the ones that have gone silent.
    pub fn start_keepalive(self: &Arc<Self>) {
        let node = Arc::clone(self);
        thread::spawn(move || {
            while !node.is_shutting_down() {
                thread::sleep(PING_INTERVAL);
                let now = unix_now();
                let peers: Vec<Arc<Peer>> = lock(&node.peers).values().cloned().collect();
                let Ok(ping) = Message::Ping(now).frame(node.params.magic) else {
                    continue;
                };
                for peer in peers {
                    let idle = now.saturating_sub(peer.last_seen.load(Ordering::Relaxed));
                    if idle > IDLE_LIMIT_SECS {
                        peer.disconnect();
                    } else {
                        // Queued, never waited on (pentest F-10).
                        peer.relay(&ping);
                    }
                }
                node.rebroadcast_votes();
            }
        });
    }

    fn spawn_peer(self: &Arc<Self>, stream: TcpStream, inbound: bool, slot: ConnectionSlot) {
        let node = Arc::clone(self);
        // Builder::spawn reports failure instead of panicking, so running
        // out of threads drops this one connection rather than killing the
        // listener. On failure the closure (and with it the slot and the
        // socket) is dropped.
        let _ = thread::Builder::new().spawn(move || {
            // Held for the life of the thread; frees the socket's slot on exit.
            let mut slot = slot;
            // Errors here mean the peer misbehaved or went away; either way
            // the connection is simply dropped.
            let _ = node.run_peer(stream, inbound, &mut slot);
        });
    }

    fn run_peer(
        self: &Arc<Self>,
        stream: TcpStream,
        inbound: bool,
        slot: &mut ConnectionSlot,
    ) -> Result<(), WireError> {
        let magic = self.params.magic;
        let addr = stream.peer_addr()?;
        stream.set_nodelay(true)?;
        let socket = stream.try_clone()?;
        // One deadline for the encrypted handshake and the version after it
        // (ADR 0040), however slowly the peer sends, or reads.
        let handshake_deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let reader = DeadlineReader::new(stream.try_clone()?, handshake_deadline);
        let writer = DeadlineWriter::new(stream, handshake_deadline);
        let write_deadline = writer.handle();
        // Our kept key proves who we are to those who connect to us. Dialling
        // out, nobody pins us, so a fresh key each time: the nodes we dial
        // (and anyone in between) can't follow this node from network to
        // network by its key.
        // The handshake's protocol number is frozen (ADR 0114's upgrade):
        // the P2P version is agreed in the versions that follow.
        let session = if inbound {
            accept(reader, writer, &self.key, magic, HANDSHAKE_PROTOCOL)
        } else {
            let dial_key = StaticKey::generate().map_err(io::Error::other)?;
            connect(reader, writer, &dial_key, magic, HANDSHAKE_PROTOCOL)
        }
        .map_err(|e| WireError::Io(io::Error::other(e.to_string())))?;
        // Dialled ourselves (as the version nonce would show too).
        if session.remote == self.key.public() {
            return Ok(());
        }
        let mut reader = session.reader;
        let mut writer = session.writer;
        // Written here, within the handshake's deadline: the writer thread
        // starts once the peer is known.
        let our_height = lock(&self.chain).height();
        // The field says 29 whatever we speak, as 0.1.5 takes no other; our
        // own protocol is marked in the nonce (ADR 0114's upgrade).
        Message::Version {
            protocol: VERSION_FIELD_PROTOCOL,
            height: our_height,
            nonce: self.nonce,
            client: false,
            chat: false,
        }
        .write_to(&mut writer, magic)?;
        // The first message must be a compatible version, and not our own.
        let first = Message::read_limited(&mut reader, magic, HANDSHAKE_MAX_PAYLOAD)?;
        let (client, chat, height, protocol, announced) = match first {
            Message::Version {
                protocol,
                height,
                nonce,
                client,
                chat,
            } if nonce != self.nonce => {
                let (protocol, announced) = if self.legacy_29 {
                    // As 0.1.5: the field must say 29, and the peer is
                    // spoken to as 29.
                    if protocol != MIN_PROTOCOL_VERSION {
                        return Ok(());
                    }
                    (MIN_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION)
                } else {
                    // A newer peer is spoken to at ours; only one older
                    // than the minimum is refused (2026-12-16: refusing
                    // newer ones split 0.2.0 from 0.2.4).
                    let announced = announced_protocol(protocol, nonce);
                    match negotiated_protocol(announced) {
                        Some(protocol) => (protocol, announced),
                        None => return Ok(()),
                    }
                };
                // Anything on 29 once the next block is format 5, chat apps
                // included: left behind (ADR 0114).
                if protocol < PROOF_BOUND_ID_PROTOCOL && self.past_id_switch() {
                    return Ok(());
                }
                // We dial nodes only: one that answers as a client isn't one.
                if client && !inbound {
                    return Ok(());
                }
                (client, chat, height, protocol, announced)
            }
            _ => return Ok(()),
        };
        let peer = Arc::new(Peer {
            addr,
            inbound,
            client,
            chat,
            protocol,
            announced,
            key: session.remote,
            outbox: Outbox::default(),
            socket,
            last_seen: AtomicU64::new(unix_now()),
            height: AtomicU64::new(height),
            claimed_tip: Mutex::new(None),
            last_useful: AtomicU64::new(0),
        });
        // Whatever happens from here, the writer thread ends with the
        // connection.
        let _closer = Closer(&peer);
        let shape = |p: &Peer| Slot {
            client: p.client,
            chat: p.chat,
            inbound: p.inbound,
            group: address_group(p.addr.ip()),
            range: network_range(p.addr.ip()),
        };
        let new = shape(&peer);
        // Room, or a peer to drop to make room (pentest F-9).
        let admit = |peers: &BTreeMap<u64, Arc<Peer>>| -> Option<Option<u64>> {
            let taken: Vec<Slot> = peers.values().map(|p| shape(p)).collect();
            if has_room(&taken, new) {
                return Some(None);
            }
            if !class_has_room(&taken, new) {
                let candidates: Vec<Candidate> = peers
                    .iter()
                    .map(|(id, p)| Candidate {
                        id: *id,
                        slot: shape(p),
                        last_useful: p.last_useful.load(Ordering::Relaxed),
                    })
                    .collect();
                return eviction_victim(&candidates, new, &self.evict_key).map(Some);
            }
            None
        };
        // No room: closed before the handshake ends, so the other side
        // knows at once it wasn't let in, and tries elsewhere.
        if admit(&lock(&self.peers)).is_none() {
            return Ok(());
        }
        {
            let (peer, deadline) = (Arc::clone(&peer), write_deadline);
            thread::Builder::new()
                .spawn(move || write_loop(&peer, writer, &deadline))
                .map_err(WireError::Io)?;
        }
        peer.send(&Message::Verack, magic)?;
        reader.get_mut().clear_deadline()?;

        let id = self.next_peer_id.fetch_add(1, Ordering::Relaxed);
        {
            // Checked again: another may have taken the last slot meanwhile.
            let mut peers = lock(&self.peers);
            if self.is_shutting_down() {
                return Ok(());
            }
            match admit(&peers) {
                None => return Ok(()),
                Some(None) => {}
                Some(Some(victim)) => {
                    if let Some(evicted) = peers.remove(&victim) {
                        eprintln!(
                            "dropping peer {} to make room for {}",
                            evicted.addr, peer.addr
                        );
                        evicted.disconnect();
                    }
                }
            }
            peers.insert(id, Arc::clone(&peer));
        }
        // In: no longer half-open.
        slot.handshake_done();
        let _registration = Registration { node: self, id };
        self.peer_loop(id, &peer, &mut reader, session.handshake_hash)
    }

    fn peer_loop(
        &self,
        id: u64,
        peer: &Peer,
        reader: &mut impl Read,
        handshake_hash: [u8; 32],
    ) -> Result<(), WireError> {
        let magic = self.params.magic;
        // Blocks we asked this peer for and have not received yet, and when
        // we last asked or last got one.
        let mut pending: BTreeSet<Hash256> = BTreeSet::new();
        let mut pending_since = unix_now();
        // Blocks this peer sent that we could not accept yet (timestamp
        // ahead of our clock) and their descendants. Without this memory we
        // would ask for them again on every announcement, forever.
        let mut refused: BTreeSet<Hash256> = BTreeSet::new();
        // Blocks put off for the new-seed allowance (pentest F-13): asked
        // for again once it has room, never refused for good, so a flood
        // of made-up seeds can't keep an honest block out.
        let mut later = RetryLater::default();
        // The new-seed allowance this connection's blocks use: the
        // node-wide one for a peer that came to us; its own for a peer we
        // dialled, which inbound addresses can't use up.
        let own_builds = Mutex::new(SeedBuildLimit::default());
        let builds = if peer.inbound {
            &self.seed_builds
        } else {
            &own_builds
        };
        // What serving this peer's address group has cost in the current
        // window, its vote rates (pre-testnet gate, ADR 0079: past them
        // votes are dropped unread; block votes have their own, so a
        // finality rebroadcast can't crowd them out, review H1), and its
        // misbehaviour so far: all kept by address group, so reconnecting
        // renews none of it (pentest F-14).
        let budget = self.group_state(Self::group_key(peer));
        // What this connection's chat relay proofs sign (ADR 0038): its
        // encrypted handshake's hash (ADR 0040), which is unique to this
        // connection. A proof made on another connection, or through someone
        // in the middle (whose two connections have different hashes), is of
        // no use here.
        let relay = self.relay.get().map(|relay| (relay, handshake_hash));

        // The headers request out to this peer, if any: one at a time, each
        // with an id its answer echoes (ADR 0074), so an answer is never
        // taken for another's; a late answer to a request given up on is
        // simply ignored.
        let out: std::cell::RefCell<Option<Ask>> = std::cell::RefCell::new(None);
        let next_id = std::cell::Cell::new(0u32);
        let mut retries = 0u32;
        // Asks for headers after `locator`, with their proofs or without.
        let ask = |peer: &Peer, proven: bool, locator: Vec<Hash256>| {
            let id = next_id.get().wrapping_add(1);
            next_id.set(id);
            let request = if proven {
                Message::GetHeadersProven {
                    id,
                    locator: locator.clone(),
                }
            } else {
                Message::GetHeadersBare {
                    id,
                    locator: locator.clone(),
                }
            };
            *out.borrow_mut() = Some(Ask {
                id,
                at: unix_now(),
                proven,
                locator,
            });
            peer.send(&request, magic)
        };
        // After a presync that came to nothing, this peer isn't asked
        // again until it announces something new.
        let quiet = std::cell::Cell::new(false);
        // A client has no blocks to give: we never ask it for any. A node
        // is asked for its headers first (ADR 0074): its branch is weighed
        // before any of its blocks is. Not while a request is out (a
        // presync asks for what it needs).
        let ask_for_more = |peer: &Peer| {
            if peer.client || quiet.get() || out.borrow().is_some() {
                return Ok(());
            }
            let locator = lock(&self.chain).locator();
            ask(peer, false, locator)
        };
        // This peer's presync, while one runs.
        let mut presync: Option<Presync> = None;
        // A presync that came to nothing (`len` headers weighed; `moved`:
        // the branch changed between the passes): the peer goes quiet, and
        // it's counted against its address group; `false` once there are
        // too many this hour.
        let fruitless_end = |len: u64, moved: bool, now: u64, go_quiet: bool| {
            if go_quiet {
                quiet.set(true);
            }
            if !moved && len <= NEAR_TIP {
                return true;
            }
            budget.fruitless(now)
        };
        // Does what a presync says to do next; `false`: the connection
        // ends. A presync that qualified and is done asks whether there is
        // more; one that didn't qualify doesn't (the peer would only send
        // the same branch again).
        let follow = |next: Result<Next, PresyncError>,
                      presync: &mut Option<Presync>,
                      pending: &mut BTreeSet<Hash256>,
                      pending_since: &mut u64,
                      now: u64|
         -> Result<bool, WireError> {
            match next {
                Ok(Next::MoreHeaders(locator)) => ask(peer, false, locator)?,
                Ok(Next::MoreProven(locator)) => ask(peer, true, locator)?,
                Ok(Next::Download(hashes)) => {
                    if pending.is_empty() {
                        *pending_since = now;
                    }
                    pending.extend(hashes.iter().copied());
                    peer.send(&Message::GetData(hashes), magic)?;
                }
                Ok(Next::Done) => {
                    let Some(ended) = presync.take() else {
                        return Ok(true);
                    };
                    // Its branch's tip on our active chain: we caught up
                    // (perhaps from another peer), so the peer is asked
                    // again. Held but not active (a tie, a branch we
                    // dropped): nothing to count, and nothing to ask until
                    // the peer has news.
                    let tip = ended.follows();
                    let (active, held, fetched) = {
                        let chain = lock(&self.chain);
                        (
                            chain.is_active(&tip),
                            chain.contains(&tip),
                            ended.fetched_all(&chain),
                        )
                    };
                    if ended.is_qualified() && fetched && !active {
                        // All of it in, and fork choice didn't take it (a
                        // claimed justification that didn't hold, a branch
                        // below our finalized checkpoint, or less
                        // justified): counted, and the peer goes quiet
                        // until it has news, so it isn't fetched again in a
                        // loop (f5 review N4, N5).
                        if !fruitless_end(ended.len(), false, now, true) {
                            return Ok(false);
                        }
                    } else if ended.is_qualified() && !ended.missed_block() || active {
                        quiet.set(false);
                        ask_for_more(peer)?;
                    } else if held && !ended.cut_by_clock() {
                        quiet.set(true);
                    } else if !fruitless_end(ended.len(), false, now, !ended.cut_by_clock()) {
                        // (A branch cut short by our clock counts, but the
                        // peer isn't silenced: the rest is still to come.)
                        return Ok(false);
                    }
                }
                // A header whose proof fails: banned for a day (ADR 0072).
                Err(PresyncError::BadProof(_)) => {
                    self.ban(peer);
                    return Ok(false);
                }
                // Headers that break a rule end the connection.
                Err(PresyncError::Misbehaving(_)) => return Ok(false),
                // The peer's branch changed between the passes (a reorg):
                // weighed again, as long as that's not too often.
                Err(PresyncError::Moved(_)) => {
                    let len = presync.take().map_or(0, |p| p.len());
                    if !fruitless_end(len, true, now, true) {
                        return Ok(false);
                    }
                    // Weighed again at once: it has moved.
                    quiet.set(false);
                    ask_for_more(peer)?;
                }
                Err(PresyncError::Stopped(_)) => {
                    let len = presync.take().map_or(0, |p| p.len());
                    if !fruitless_end(len, false, now, true) {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        };
        // The peer's claim about its tip's justification (`finality.md` §9),
        // given to its presyncs.
        let mut claim: Option<(Hash256, u64)> = None;
        if let Some(justified) = self.justified() {
            peer.send(&justified, magic)?;
        }
        // Peer discovery (ADR 0084): a node we dialled is one that works,
        // is asked who else it knows, and is told where we can be reached
        // if we choose to be found.
        let mut asked_addrs = false;
        let mut answered_addrs = false;
        let mut heard_listening = false;
        // Reachability (owner, 2026-12-09): what this side asked or was
        // asked on this connection, and the day ID a node sent with it.
        // This node's question to a seed still open: when, and for which
        // port; and when it last asked on this connection.
        let mut reach_asked: Option<(u64, u16)> = None;
        let mut reach_asked_last = 0u64;
        // On a seed: the UTC day a note was last taken on this connection
        // (one a day: a connection lasts past midnight, review H1), and
        // when a dial-back was last made for it.
        let mut stats_day: Option<u64> = None;
        let mut checked_at: Option<u64> = None;
        let mut stats_id: Option<[u8; 16]> = None;
        let seed_conn = !peer.client
            && !peer.inbound
            && peer.protocol >= STATS_PROTOCOL
            && lock(&self.seed_addrs).contains(&peer.addr);
        if !peer.client && !peer.inbound {
            lock(&self.addrs).good(&peer.addr, unix_now());
            // The network page's count (docs/design/network-stats.md):
            // today's note to a seed server, and to no other peer.
            let visiting = lock(&self.stats_visits).remove(&peer.addr).is_some();
            let now = unix_now();
            if peer.protocol >= STATS_PROTOCOL
                && lock(&self.seed_addrs).contains(&peer.addr)
                && self.stats_out.due_to(&peer.addr, now)
            {
                if let Some((day_id, release)) = self.stats_out.note(now) {
                    peer.send(&Message::Stats { day_id, release }, magic)?;
                    if !visiting {
                        self.stats_out.sent_to(peer.addr, now);
                    } else {
                        // Closed only once the seed has it: its answer to
                        // a ping sent after it comes after it.
                        let mut pick = [0u8; 8];
                        let _ = getrandom::getrandom(&mut pick);
                        let ping = u64::from_le_bytes(pick);
                        // The visit asks the reach question too (review H1):
                        // a node whose only seed contact is the visit is
                        // still checked.
                        let family = Family::of(&peer.addr);
                        let port = self.port_for(family);
                        let mut waiting_reach = self.ask_reach_of(peer, port, now);
                        if waiting_reach {
                            peer.send(&Message::CheckReach(port), magic)?;
                        }
                        peer.send(&Message::Ping(ping), magic)?;
                        let mut ponged = false;
                        for _ in 0..STATS_VISIT_MESSAGES {
                            match Message::read_from_peer(reader, magic, peer.protocol)? {
                                Message::Pong(p) if p == ping => {
                                    self.stats_out.sent_to(peer.addr, unix_now());
                                    ponged = true;
                                }
                                Message::Reach(ok) if waiting_reach => {
                                    waiting_reach = false;
                                    if self.port_for(family) == port {
                                        self.note_reach(family, ok, unix_now());
                                    }
                                }
                                _ => {}
                            }
                            if ponged
                                && (!waiting_reach
                                    || unix_now().saturating_sub(now) >= REACH_ANSWER_SECS)
                            {
                                break;
                            }
                        }
                    }
                }
            }
            if visiting {
                return Ok(());
            }
            // A feeler has done its job once the handshake worked.
            // Done: forgotten as a feeler, so the address can be dialled
            // as a peer at once (review L5's narrower fix was reverted: it
            // kept the address from being dialled for a minute).
            if lock(&self.feelers).remove(&peer.addr).is_some() {
                self.feelers_made.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            peer.send(&Message::GetAddr, magic)?;
            asked_addrs = true;
            let family = Family::of(&peer.addr);
            let port = self.port_for(family);
            if port != 0 {
                if seed_conn && self.ask_reach_of(peer, port, now) {
                    // Asked first: announced to this seed once it says it
                    // could connect (`Reach`), so it never passes on an
                    // address that doesn't work; or, unanswered, after
                    // [`REACH_ANSWER_SECS`] as before.
                    peer.send(&Message::CheckReach(port), magic)?;
                    reach_asked = Some((now, port));
                    reach_asked_last = now;
                } else if self.may_announce(family) {
                    // Over IPv4: known reachable, or not known (no seed on
                    // protocol 31 has said): announced, as before. Known
                    // unreachable: not announced at all. Over IPv6: only
                    // once known reachable (ADR 0121).
                    peer.send(&Message::Listening(port), magic)?;
                }
            }
        }
        ask_for_more(peer)?;

        loop {
            let msg = Message::read_from_peer(reader, magic, peer.protocol)?;
            // A peer we've disconnected (dropped, evicted) may still get a
            // message through before its read fails: a shutdown doesn't
            // wake a blocked read everywhere. Nothing from it is acted on.
            if peer.outbox.is_closed() {
                return Ok(());
            }
            let now = unix_now();
            peer.last_seen.store(now, Ordering::Relaxed);
            if seed_conn {
                self.seed_conn_tick(peer, magic, now, &mut reach_asked, &mut reach_asked_last)?;
            }
            // The peer announced blocks and then went quiet about them.
            // Forget those requests and start over, so sync cannot hang on
            // a block that never arrives.
            if !pending.is_empty() && now.saturating_sub(pending_since) > PENDING_TIMEOUT_SECS {
                pending.clear();
                presync = None;
                // A headers request still out is given up on: its answer,
                // if it comes, is ignored.
                *out.borrow_mut() = None;
                ask_for_more(peer)?;
            }
            // Headers asked for and not sent: a presync's request is sent
            // again (with a new id) a few times before it's given up; then
            // from the start. Not when what just came in is its answer.
            let answers = match &msg {
                Message::HeadersBare { id, .. } => out
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| a.id == *id && !a.proven),
                Message::HeadersProven { id, .. } => out
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| a.id == *id && a.proven),
                _ => false,
            };
            let overdue = out
                .borrow()
                .as_ref()
                .is_some_and(|a| now.saturating_sub(a.at) > HEADERS_TIMEOUT_SECS);
            if overdue && !answers {
                let given_up = out.borrow_mut().take();
                match given_up {
                    Some(a) if presync.is_some() && retries < HEADERS_RETRIES => {
                        retries += 1;
                        ask(peer, a.proven, a.locator)?;
                    }
                    _ => {
                        retries = 0;
                        presync = None;
                        ask_for_more(peer)?;
                    }
                }
            }
            // A presync that stopped moving gives its place back.
            if presync.as_ref().is_some_and(|p| p.stalled(now)) {
                presync = None;
                pending.clear();
                *out.borrow_mut() = None;
                ask_for_more(peer)?;
            }
            // Blocks put off for the new-seed allowance: asked for again
            // once their wait is over.
            let due = later.take_due(Instant::now());
            if !due.is_empty() {
                let wanted: Vec<Hash256> = {
                    let chain = lock(&self.chain);
                    due.into_iter()
                        .filter(|h| !chain.contains(h) && !pending.contains(h))
                        .collect()
                };
                if !wanted.is_empty() {
                    if pending.is_empty() {
                        pending_since = now;
                    }
                    pending.extend(wanted.iter().copied());
                    peer.send(&Message::GetData(wanted), magic)?;
                }
            }
            match msg {
                // A second version message is a protocol violation.
                Message::Version { .. } => return Ok(()),
                Message::Verack | Message::Pong(_) => {}
                Message::Justified { tip, epoch } => {
                    claim = Some((tip, epoch));
                    *lock(&peer.claimed_tip) = Some(tip);
                    if let Some(p) = presync.as_mut() {
                        p.set_claim(claim);
                    }
                }
                Message::Ping(n) => peer.send(&Message::Pong(n), magic)?,
                // Peer discovery (ADR 0084). Answered once a connection,
                // so a peer can't page through the whole book.
                // Only for nodes that dialled us (as Bitcoin does): a node
                // we dial can't read our book and recognise us by it
                // across networks (review M3).
                Message::GetAddr => {
                    if !peer.inbound || answered_addrs || !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    answered_addrs = true;
                    let mut seed = [0u8; 8];
                    let _ = getrandom::getrandom(&mut seed);
                    let sample = lock(&self.addrs).sample(MAX_ADDRS, now, u64::from_le_bytes(seed));
                    peer.send(&Message::Addr(sample), magic)?;
                }
                // From nodes only: the answer to our `GetAddr` once, or a
                // few passed-on addresses within the peer's rate.
                Message::Addr(addrs) => {
                    if peer.client {
                        continue;
                    }
                    if asked_addrs {
                        asked_addrs = false;
                        lock(&self.addrs).add_relayed(&addrs, &peer.addr, now);
                    } else if addrs.len() <= MAX_UNASKED_ADDRS
                        && addrs.iter().all(|_| budget.take(Rate::Addr))
                    {
                        let added = lock(&self.addrs).add_relayed(&addrs, &peer.addr, now);
                        // Only fresh news is passed on, so it dies out.
                        let fresh: Vec<NetAddr> = added
                            .into_iter()
                            .filter(|a| now.saturating_sub(a.seen) <= 600)
                            .collect();
                        self.relay_addrs(fresh, id);
                    }
                }
                // A node that dialled us says where it can be reached: at
                // the address it came from. Once a connection.
                // A node's note for the network page's count: once a
                // connection, from a node that dialled us, and counted only
                // on a seed that counts (`--stats-dir`). Its address is used
                // for the country and then dropped.
                // A seed's answer to this node's `CheckReach`: whether it
                // could connect. Used only to decide whether to announce.
                Message::Reach(ok) => {
                    let Some((_, asked_port)) = reach_asked.take() else {
                        continue;
                    };
                    let family = Family::of(&peer.addr);
                    let port = self.port_for(family);
                    // An answer about a port no longer in use says nothing
                    // (review L6); the next tick asks about the new one.
                    if port != asked_port {
                        continue;
                    }
                    self.note_reach(family, ok, now);
                    // Announced to this seed only on "yes": a "no" shows
                    // the address doesn't work from here, even if the node
                    // keeps announcing elsewhere until a second "no".
                    if ok && port != 0 {
                        peer.send(&Message::Listening(port), magic)?;
                    }
                }
                // A node asks this seed whether it accepts connections: the
                // seed tries this connection's own address, on the port it
                // names, once a connection and within the rate limits. Only
                // a counting seed (`--stats-dir`) answers.
                Message::CheckReach(port) => {
                    if !peer.inbound
                        || peer.client
                        || checked_at.is_some_and(|at| now.saturating_sub(at) < REACH_RETRY_SECS)
                        || self.seed_counter.get().is_none()
                    {
                        continue;
                    }
                    checked_at = Some(now);
                    if let Some(ok) = self.dial_back(peer, port, now) {
                        peer.send(&Message::Reach(ok), magic)?;
                        if let (true, Some(counter), Some(id)) =
                            (ok, self.seed_counter.get(), stats_id)
                        {
                            counter.record_reachable(peer.addr.ip(), &id, now);
                        }
                    }
                }
                Message::Stats { day_id, release } => {
                    let day = crate::netstats::day_of(now);
                    if !peer.inbound || peer.client || stats_day == Some(day) {
                        continue;
                    }
                    stats_day = Some(day);
                    stats_id = Some(day_id);
                    if let Some(counter) = self.seed_counter.get() {
                        counter.record(peer.addr.ip(), &day_id, &release, now);
                    }
                }
                Message::Listening(port) => {
                    if !peer.inbound || peer.client || heard_listening {
                        continue;
                    }
                    heard_listening = true;
                    let at = NetAddr {
                        addr: SocketAddr::new(peer.addr.ip(), port),
                        seen: now,
                    };
                    let added = lock(&self.addrs).add(&[at], &peer.addr, now);
                    self.relay_addrs(added, id);
                }
                Message::GetBlocks(locator) => {
                    // Metered as any request (pentest F-15): finding the
                    // fork point walks the locator, and the answer is up
                    // to MAX_INV hashes.
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    let hashes = lock(&self.chain).blocks_after(&locator, MAX_INV);
                    if !hashes.is_empty() && budget.spend(now, hashes.len() * 32) {
                        peer.send(&Message::Inv(hashes), magic)?;
                    }
                }
                Message::Inv(hashes) => {
                    quiet.set(false);
                    let wanted: Vec<Hash256> = {
                        let chain = lock(&self.chain);
                        hashes
                            .into_iter()
                            .filter(|h| {
                                !chain.contains(h)
                                    && !pending.contains(h)
                                    && !refused.contains(h)
                                    && !later.contains(h)
                            })
                            .collect()
                    };
                    if !wanted.is_empty() {
                        // A peer announcing far more than it delivers is
                        // wasting our memory: drop it.
                        if pending.len() + wanted.len() > 2 * MAX_INV {
                            return Ok(());
                        }
                        if pending.is_empty() {
                            pending_since = now;
                        }
                        pending.extend(wanted.iter().copied());
                        peer.send(&Message::GetData(wanted), magic)?;
                    }
                }
                Message::GetData(hashes) => {
                    for hash in hashes {
                        // Nothing read once the budget is spent (pentest
                        // F-15): the peer asks again later.
                        if !budget.has_room(now) {
                            break;
                        }
                        // Only active-chain blocks are served: abandoned
                        // and invalid ones help nobody. Charged by their
                        // stored size before they're decoded or sent.
                        match self.read_active_block(&hash, &budget, now) {
                            Served::Block(block) => peer.send(&Message::Block(block), magic)?,
                            Served::NotHere => continue,
                            Served::OverBudget => break,
                        }
                    }
                }
                // Light-wallet requests (ADR 0034): answered from the
                // active chain, within the same budget as blocks. Every
                // request costs at least REQUEST_COST up front, and nothing
                // costly is done once the budget is spent: the peer asks
                // again later, and gets no answer meanwhile.
                // A presync's request for headers with proofs (ADR 0074)
                // is served the same way, with its id echoed.
                request @ (Message::GetHeaders(_) | Message::GetHeadersProven { .. }) => {
                    let (id, locator) = match request {
                        Message::GetHeadersProven { id, locator } => (Some(id), locator),
                        Message::GetHeaders(locator) => (None, locator),
                        _ => continue,
                    };
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    // Headers come from the in-memory index; only merged
                    // blocks' proofs are read from disk (multi-algo §2). The
                    // byte cap leaves room for the list's length and the id.
                    // A store error gets no answer, as for the other
                    // requests.
                    let Ok(headers) = lock(&self.chain).proven_headers_after(
                        &locator,
                        MAX_HEADERS,
                        MAX_HEADERS_BYTES - 8,
                    ) else {
                        continue;
                    };
                    let bytes: usize = headers.iter().map(|h| h.to_bytes().len()).sum();
                    if budget.spend(now, bytes) {
                        // Sent even when empty: "nothing after that".
                        let answer = match id {
                            Some(id) => Message::HeadersProven { id, headers },
                            None => Message::Headers(headers),
                        };
                        peer.send(&answer, magic)?;
                    }
                }
                // Presync between nodes (ADR 0074): headers without proofs.
                Message::GetHeadersBare { id, locator } => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    // Each with its proof's digest (ADR 0114), so the peer
                    // can work out the ids. A protocol-29 peer gets plain
                    // headers, up to the first format-5 one: it can't
                    // follow those (ADR 0114's upgrade).
                    let legacy = peer.protocol < PROOF_BOUND_ID_PROTOCOL;
                    let headers: Vec<DigestedHeader> = {
                        let chain = lock(&self.chain);
                        chain
                            .blocks_after(&locator, MAX_HEADERS)
                            .iter()
                            .filter_map(|hash| {
                                chain.entry(hash).map(|e| DigestedHeader {
                                    header: e.header,
                                    proof_digest: e.proof_digest,
                                })
                            })
                            .take_while(|h| !legacy || !h.header.has_proof_bound_id())
                            .collect()
                    };
                    let each = if legacy {
                        HEADER_SIZE
                    } else {
                        HEADER_SIZE + 32
                    };
                    if budget.spend(now, headers.len() * each) {
                        // Sent even when empty: "nothing after that".
                        peer.send(&Message::HeadersBare { id, headers }, magic)?;
                    }
                }
                Message::HeadersBare { id, headers: all } => {
                    // Only the answer to the request out: anything else (a
                    // late answer to one given up on, headers sent unasked)
                    // is ignored.
                    let Some(asked) = out.borrow_mut().take_if(|a| a.id == id && !a.proven) else {
                        continue;
                    };
                    retries = 0;
                    let full = all.len() >= MAX_HEADERS;
                    let headers = {
                        let chain = lock(&self.chain);
                        // An answer builds on a hash of the locator sent (or
                        // genesis, when none was known): anything else is
                        // the peer misbehaving.
                        if let Some(first) = all.first() {
                            if !asked.locator.contains(&first.header.prev_hash)
                                && chain.hash_at(0) != Some(first.header.prev_hash)
                            {
                                return Ok(());
                            }
                        }
                        // Headers already on our chain (an answer from
                        // further back than needed) are skipped.
                        let known = if presync.is_none() {
                            all.iter().take_while(|h| chain.is_active(&h.id())).count()
                        } else {
                            0
                        };
                        let headers = &all[known..];
                        let Some(first) = headers.first() else {
                            if presync.is_some() {
                                // The branch ends here (a whole number of
                                // replies long): judged as it is.
                                drop(chain);
                                let Some(p) = presync.as_mut() else {
                                    continue;
                                };
                                let next = match p.weigh(&[], false) {
                                    Ok(()) => Ok(p.next_step(&lock(&self.chain))),
                                    Err(e) => Err(e),
                                };
                                if !follow(
                                    next,
                                    &mut presync,
                                    &mut pending,
                                    &mut pending_since,
                                    now,
                                )? {
                                    return Ok(());
                                }
                            } else if let Some(last) = all.last().filter(|_| full) {
                                // All known: the ones after, if more may
                                // follow; else nothing to weigh.
                                let mut locator = vec![last.id()];
                                locator.extend(chain.locator());
                                locator.truncate(keystead_wire::MAX_LOCATOR);
                                drop(chain);
                                ask(peer, false, locator)?;
                            }
                            continue;
                        };
                        // The answer to our request, not following the
                        // branch being weighed: the peer moved off it.
                        // Counted, and started over from where its answer
                        // forks.
                        if presync
                            .as_ref()
                            .is_some_and(|p| p.follows() != first.header.prev_hash)
                        {
                            let len = presync.take().map_or(0, |p| p.len());
                            if !fruitless_end(len, false, now, true) {
                                return Ok(());
                            }
                        }
                        if presync.is_none() {
                            match Presync::start(&chain, &first.header.prev_hash, LIMITS) {
                                Ok(mut p) => {
                                    // A new branch to weigh: the peer is
                                    // asked again if it comes to nothing
                                    // for want of an answer.
                                    quiet.set(false);
                                    p.set_claim(claim);
                                    presync = Some(p);
                                }
                                Err(PresyncError::Stopped(_)) => {
                                    if !fruitless_end(0, false, now, true) {
                                        return Ok(());
                                    }
                                    continue;
                                }
                                Err(_) => return Ok(()),
                            }
                        }
                        let hashes: Vec<Hash256> = headers.iter().map(DigestedHeader::id).collect();
                        if let Some(p) = presync.as_mut() {
                            p.prepare(&chain, &hashes);
                        }
                        headers
                    };
                    // Weighed without the chain's lock.
                    let Some(p) = presync.as_mut() else {
                        continue;
                    };
                    let next = match p.weigh(headers, full) {
                        Ok(()) => Ok(p.next_step(&lock(&self.chain))),
                        Err(e) => Err(e),
                    };
                    if !follow(next, &mut presync, &mut pending, &mut pending_since, now)? {
                        return Ok(());
                    }
                }
                // A qualified presync's headers again, now with their
                // proofs (ADR 0074): checked before any block is asked for,
                // without the chain's lock.
                Message::HeadersProven { id, headers } => {
                    let Some(asked) = out.borrow_mut().take_if(|a| a.id == id && a.proven) else {
                        continue;
                    };
                    retries = 0;
                    let Some(p) = presync.as_mut().filter(|p| p.is_qualified()) else {
                        continue;
                    };
                    if let Some(first) = headers.first() {
                        let prev = first.header.prev_hash;
                        if prev != p.follows() {
                            let genesis = lock(&self.chain).hash_at(0);
                            if !asked.locator.contains(&prev) && genesis != Some(prev) {
                                // Not built on anything we sent.
                                return Ok(());
                            }
                            // The peer moved off the branch (a reorg):
                            // weighed again.
                            let next =
                                Err(PresyncError::Moved("its answer forks elsewhere".into()));
                            if !follow(next, &mut presync, &mut pending, &mut pending_since, now)? {
                                return Ok(());
                            }
                            continue;
                        }
                    }
                    let (checks, own) = {
                        let chain = lock(&self.chain);
                        let hashes: Vec<Hash256> = headers.iter().map(ProvenHeader::id).collect();
                        p.prepare(&chain, &hashes);
                        (chain.proof_checks(), chain.presync_pow())
                    };
                    let next = match p.check_proven(&headers, &checks, &own) {
                        Ok(()) => {
                            // The chain this node is shown, with proofs
                            // (F3's measure, not a height anyone can claim).
                            self.shown_height
                                .fetch_max(p.proven_height(), Ordering::Relaxed);
                            Ok(p.next_step(&lock(&self.chain)))
                        }
                        Err(e) => Err(e),
                    };
                    if !follow(next, &mut presync, &mut pending, &mut pending_since, now)? {
                        return Ok(());
                    }
                }
                Message::GetFilters { start, count } => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    let wanted = u64::from(count).min(MAX_FILTERS as u64);
                    let tip = lock(&self.chain).height();
                    let mut filters = Vec::new();
                    // No overflow for any `start`: past the tip is an
                    // empty answer.
                    if wanted > 0 && start <= tip {
                        let last = start.saturating_add(wanted - 1).min(tip);
                        let mut size = 0usize;
                        for height in start..=last {
                            // Each filter is built from the stored block;
                            // reading it is the cost. Checked before reading.
                            if !budget.has_room(now) {
                                break;
                            }
                            let Some(hash) = lock(&self.chain).hash_at(height) else {
                                break;
                            };
                            // Charged by its stored size, decoded outside
                            // the chain's lock (pentest F-15).
                            let block = match self.read_active_block(&hash, &budget, now) {
                                Served::Block(block) => block,
                                Served::NotHere | Served::OverBudget => break,
                            };
                            let entry = FilterEntry {
                                block: block.id(),
                                filter: BlockFilter::for_block(&block),
                            };
                            size = size.saturating_add(entry.to_bytes().len());
                            filters.push(entry);
                            if size >= MAX_FILTERS_BYTES {
                                break;
                            }
                        }
                    }
                    peer.send(&Message::Filters { start, filters }, magic)?;
                }
                Message::GetFinalityData(hash) => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    // Active-chain blocks only, as for blocks; charged by
                    // the whole block's stored size before it's decoded
                    // (pentest F-15: it is read whole), then by the reply.
                    // No answer for an unknown block.
                    if !budget.has_room(now) {
                        continue;
                    }
                    if let Served::Block(block) = self.read_active_block(&hash, &budget, now) {
                        let message = Message::FinalityData {
                            block: hash,
                            attestations: block.attestations,
                            evidence: block.evidence,
                        };
                        if budget.spend(now, message.payload_len()) {
                            peer.send(&message, magic)?;
                        }
                    }
                }
                Message::GetVotes(hash) => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    // Built when the block was connected (header-v4 §5): a
                    // lookup, charged by its size. An unknown or abandoned
                    // block gets no answer.
                    let reply = lock(&self.chain).votes_reply(&hash).ok().flatten();
                    if let Some(reply) = reply {
                        let message = Message::Votes {
                            block: hash,
                            votes: reply.votes,
                            tail: reply.tail,
                            parent_cancelled: reply.parent_cancelled,
                        };
                        if budget.spend(now, message.payload_len()) {
                            peer.send(&message, magic)?;
                        }
                    }
                }
                Message::GetStakeDiff { period_start, page } => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    let found = lock(&self.chain)
                        .stake_diff_page(&period_start, page)
                        .ok()
                        .flatten();
                    if let Some(found) = found {
                        let message = Message::StakeDiff {
                            period_start,
                            page,
                            last: found.last,
                            ffg: found.ffg,
                            entries: found.entries,
                        };
                        if budget.spend(now, message.payload_len()) {
                            peer.send(&message, magic)?;
                        }
                    }
                }
                Message::GetStakeSet { root, page } => {
                    // Finding the period reads a few stored roots.
                    if !budget.spend(now, REQUEST_COST.saturating_add(STATS_COST)) {
                        continue;
                    }
                    let found = lock(&self.chain).stake_set_page(&root, page).ok().flatten();
                    if let Some(found) = found {
                        let message = Message::StakeSet {
                            root,
                            page,
                            last: found.last,
                            drawn: found.drawn,
                            rest: found.rest,
                            registry: found.registry,
                            finality: Box::new(found.finality),
                        };
                        if budget.spend(now, message.payload_len()) {
                            peer.send(&message, magic)?;
                        }
                    }
                }
                Message::GetStakeSetIndex { root } => {
                    // As `GetStakeSet`: finding the period reads a few
                    // stored roots.
                    if !budget.spend(now, REQUEST_COST.saturating_add(STATS_COST)) {
                        continue;
                    }
                    let found = lock(&self.chain).stake_set_index(&root).ok().flatten();
                    if let Some(index) = found {
                        let mut message = Message::StakeSetIndex {
                            root,
                            index: Some(Box::new(index)),
                        };
                        // Too big for one message: said, not sent, so the
                        // client knows the set is too big rather than
                        // seeing a dropped connection (review L1).
                        if message.payload_len() > keystead_wire::MAX_PAYLOAD {
                            message = Message::StakeSetIndex { root, index: None };
                        }
                        if budget.spend(now, message.payload_len()) {
                            peer.send(&message, magic)?;
                        }
                    }
                }
                Message::GetMempool => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    let ids = {
                        let mempool = lock(&self.mempool);
                        // Sorting the whole queue is the cost: charged first.
                        if budget.spend(now, mempool.len().saturating_mul(32)) {
                            Some(mempool.best_txids(MAX_MEMPOOL_IDS))
                        } else {
                            None
                        }
                    };
                    if let Some(ids) = ids {
                        peer.send(&Message::MempoolTxids(ids), magic)?;
                    }
                }
                Message::GetTxs(ids) => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    for id in ids {
                        if !budget.has_room(now) {
                            break;
                        }
                        let Some(tx) = lock(&self.mempool).get(&id) else {
                            continue;
                        };
                        if !budget.spend(now, tx.to_bytes().len()) {
                            break;
                        }
                        peer.send(&Message::Tx(Box::new(tx)), magic)?;
                    }
                }
                Message::GetChainStats => {
                    // Read from the per-block cache: a fixed, small cost.
                    if !budget.spend(now, REQUEST_COST.saturating_add(STATS_COST)) {
                        continue;
                    }
                    if let Ok(stats) = self.chain_stats() {
                        peer.send(&Message::ChainStats(stats), magic)?;
                    }
                }
                // Chat relay requests (ADR 0038), within the same budget.
                // A node that doesn't relay says so.
                Message::GetRelayTerms => {
                    if !budget.spend(now, REQUEST_COST) {
                        continue;
                    }
                    let terms = relay.map(|(relay, challenge)| relay.terms(challenge));
                    peer.send(&Message::RelayTerms(terms), magic)?;
                }
                Message::RelayPost {
                    relay_id,
                    envelope,
                    nonce,
                } => {
                    // Always answered, so the poster knows where it stands.
                    let result = if !budget.spend(now, REQUEST_COST.saturating_add(envelope.len()))
                    {
                        PostResult::RateLimited
                    } else {
                        match relay {
                            Some((relay, _)) => {
                                relay.post(peer.addr.ip(), &relay_id, &envelope, nonce, now)
                            }
                            None => PostResult::NotRelay,
                        }
                    };
                    peer.send(
                        &Message::RelayPosted {
                            relay_id,
                            envelope_hash: envelope_hash(&envelope),
                            result,
                        },
                        magic,
                    )?;
                }
                Message::RelayFetch { proofs, after } => {
                    // Charged up front by the mailboxes asked about (the
                    // store's work grows with them), then by what is sent.
                    // Over budget, the answer is "nothing yet, more to
                    // come": the client asks again later.
                    let cost = REQUEST_COST.saturating_add(proofs.len() * FETCH_COST_PER_MAILBOX);
                    let reply = if !budget.spend(now, cost) {
                        Some((Vec::new(), true))
                    } else {
                        match relay {
                            // A store error gets no answer: the client
                            // tries again, or another relay.
                            Some((relay, challenge)) => {
                                relay.fetch(&proofs, &challenge, after, now).ok()
                            }
                            None => Some((Vec::new(), false)),
                        }
                    };
                    if let Some((items, more)) = reply {
                        let bytes: usize = items.iter().map(|item| item.envelope.len()).sum();
                        // The work is done: sent whatever the budget says,
                        // which then refuses what comes next.
                        budget.spend(now, bytes);
                        peer.send(&Message::RelayItems { items, more }, magic)?;
                    }
                }
                Message::RelayAck { proof, hashes } => {
                    // Its proof's signature is checked, as a fetch's is.
                    let cost = REQUEST_COST
                        .saturating_add(FETCH_COST_PER_MAILBOX)
                        .saturating_add(hashes.len() * 64);
                    if !budget.spend(now, cost) {
                        continue;
                    }
                    if let Some((relay, challenge)) = relay {
                        let _ = relay.ack(&proof, &challenge, &hashes);
                    }
                }
                // Replies we never asked for: a full node has no use for
                // them, and they are not harmful.
                Message::Headers(_)
                | Message::Filters { .. }
                | Message::Votes { .. }
                | Message::FinalityData { .. }
                | Message::StakeDiff { .. }
                | Message::StakeSet { .. }
                | Message::StakeSetIndex { .. }
                | Message::MempoolTxids(_)
                | Message::ChainStats(_)
                | Message::RelayTerms(_)
                | Message::RelayPosted { .. }
                | Message::RelayItems { .. } => {}
                Message::Block(block) => {
                    let hash = block.id();
                    let requested = pending.remove(&hash);
                    if requested {
                        pending_since = now;
                    }
                    // Taken as it comes only on a qualified presync, or
                    // near the tip (ADR 0074); a deeper fork's headers are
                    // weighed first. (An unknown parent is an orphan:
                    // handled below by asking for headers.)
                    // The batch this block finishes, if it does.
                    let batch_done = requested && pending.is_empty();
                    if !requested {
                        // News from the peer: it may be asked again.
                        quiet.set(false);
                    }
                    let mut take = true;
                    if let Some(p) = presync.as_mut().filter(|p| p.expects(&hash)) {
                        p.touch(now);
                    } else {
                        let skip = {
                            let chain = lock(&self.chain);
                            chain.contains(&block.header.prev_hash)
                                && !take_unasked(&chain, &block.header.prev_hash)
                        };
                        if skip {
                            take = false;
                            if presync.is_none() && !batch_done {
                                ask_for_more(peer)?;
                            }
                        }
                    }
                    // A merged RandomX block naming a seed this chain has
                    // never used: its proof is checked first, outside the
                    // chain's lock and within the node-wide allowance
                    // (pentest F-13).
                    if take {
                        match self.precheck_unseen_seed(&block, builds) {
                            Precheck::Go => {}
                            Precheck::Later => {
                                take = false;
                                later.insert(hash, Instant::now());
                            }
                            Precheck::ProofFailed => {
                                self.ban(peer);
                                return Ok(());
                            }
                        }
                    }
                    // A store error (ours, not the peer's): the presync ends
                    // without asking again, so it can't loop.
                    let mut store_failed = false;
                    let result = if take {
                        Some(self.submit_block(&block, Some(id)))
                    } else {
                        None
                    };
                    match result {
                        Some(Ok(Accepted::NewTip { .. })) => {
                            peer.last_useful.store(now, Ordering::Relaxed);
                        }
                        None | Some(Ok(_)) => {}
                        // Its parent is a block we just declined: nothing to
                        // sync until our clock catches up.
                        Some(Err(ChainError::Orphan))
                            if refused.contains(&block.header.prev_hash) =>
                        {
                            remember_refused(&mut refused, hash);
                        }
                        // We are missing its ancestors: sync from this peer
                        // (unless a presync with it runs already).
                        Some(Err(ChainError::Orphan)) => {
                            // The peer has more than was weighed.
                            quiet.set(false);
                            if presync.is_none() {
                                ask_for_more(peer)?;
                            }
                        }
                        // Sending an invalid block ends the connection and
                        // bans the peer's address group for ten minutes
                        // (pentest F-14: a reconnect would renew the
                        // allowance); one whose proof of work failed bans
                        // it for a day (ADR 0072). A refusal relative to
                        // our own view only ends the connection.
                        Some(Err(e)) if e.is_invalid_block() => {
                            if e.is_proof_failure() {
                                self.ban(peer);
                            } else if blames_sender(&e) {
                                self.short_ban(peer, "it sent an invalid block");
                            }
                            return Ok(());
                        }
                        // Not a fault of the peer: its timestamp is ahead of
                        // our clock. Remembered so we do not re-request it
                        // in a loop; a new connection will fetch it later.
                        Some(Err(ChainError::Invalid(_))) => remember_refused(&mut refused, hash),
                        Some(Err(e)) => {
                            store_failed = true;
                            eprintln!("could not store block from peer {id}: {e}");
                        }
                    }
                    if store_failed {
                        presync = None;
                    } else if batch_done && out.borrow().is_none() {
                        // Batch finished, however its last block went: the
                        // presync's next step, or ask whether there is
                        // more (unless a request for headers is out
                        // already).
                        let next = presync.as_mut().map(|p| p.next_step(&lock(&self.chain)));
                        match next {
                            Some(next) => {
                                if !follow(
                                    Ok(next),
                                    &mut presync,
                                    &mut pending,
                                    &mut pending_since,
                                    now,
                                )? {
                                    return Ok(());
                                }
                            }
                            None => ask_for_more(peer)?,
                        }
                    }
                }
                Message::Tx(tx) => {
                    // Invalid or duplicate transactions are just not
                    // relayed; refusals are remembered, and broken
                    // signatures counted (pentest F-11).
                    if self.submit_peer_tx(*tx, peer, id, &budget) {
                        self.short_ban(peer, "it sent transactions with broken signatures");
                        return Ok(());
                    }
                }
                Message::Vote(_) if !budget.take(Rate::BlockVote) => {}
                Message::Attestation(_) if !budget.take(Rate::FinalityVote) => {}
                Message::Attestation(attestation) => {
                    // As for block votes: one that doesn't fit the tip yet
                    // (or any more) is kept only as evidence (ADR 0080);
                    // peers offer theirs again every half minute.
                    let relayed = *attestation;
                    if self
                        .take_attestation(
                            relayed.attestation,
                            Some(relayed.key),
                            Some(id),
                            &mut || budget.take(Rate::ForeignVote),
                        )
                        .is_err_and(|e| e.is_misbehaviour())
                        && budget.bad_vote()
                    {
                        self.short_ban(peer, "it sent too many invalid finality votes");
                        return Ok(());
                    }
                }
                Message::Evidence(evidence) => {
                    if matches!(
                        self.take_evidence(*evidence, Some(id), &mut || {
                            budget.take(Rate::Evidence)
                        }),
                        Err(EvidenceError::Invalid(_))
                    ) && budget.bad_vote()
                    {
                        self.short_ban(peer, "it sent too much invalid evidence");
                        return Ok(());
                    }
                }
                Message::Vote(vote) => {
                    // A vote for a block we do not have yet is dropped; the
                    // sender offers its votes again every half minute.
                    if let Err(e) = self.submit_vote(*vote, Some(id)) {
                        if e.is_misbehaviour() && budget.bad_vote() {
                            self.short_ban(peer, "it sent too many invalid votes");
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR 0079: tips announced by peers count once per network group
    /// (IPv4 /16, IPv6 /32), only when near our tip.
    #[test]
    fn restored_wallets_need_four_network_groups() {
        let tip = Hash256([1; 32]);
        let far = Hash256([2; 32]);
        let near = |t: &Hash256| *t == tip;
        let peer = |addr: &str, t: Option<Hash256>| (addr.parse::<SocketAddr>().unwrap(), t);
        let peers = vec![
            peer("10.1.0.1:1", Some(tip)),
            peer("10.1.9.9:1", Some(tip)),
            peer("10.2.0.1:1", Some(tip)),
            peer("[2001:db8::1]:1", Some(tip)),
            peer("[2001:db8:ffff::1]:1", Some(tip)),
            peer("[::ffff:10.3.0.1]:1", Some(tip)),
            peer("10.4.0.1:1", Some(far)),
            peer("10.5.0.1:1", None),
        ];
        assert_eq!(confirming_groups(&peers, &near), 4);
        assert!(confirming_groups(&peers[..3], &near) < CONFIRMING_GROUPS);
    }

    /// ADR 0120: seeds count by the key they proved, once each, only when
    /// near our tip; an unpinned key at any address counts for nothing.
    #[test]
    fn only_pinned_seed_keys_confirm_the_tip() {
        let tip = Hash256([1; 32]);
        let far = Hash256([2; 32]);
        let near = |t: &Hash256| *t == tip;
        let (s1, s2, other) = ([7u8; 32], [8u8; 32], [9u8; 32]);
        let pinned = [s1, s2];
        // One seed twice (two connections) is one seed.
        assert_eq!(
            confirming_seeds(&[(s1, Some(tip)), (s1, Some(tip))], &pinned, &near),
            1
        );
        assert_eq!(
            confirming_seeds(&[(s1, Some(tip)), (s2, Some(tip))], &pinned, &near),
            2
        );
        // Unauthenticated: a node without a pinned key, however many.
        let fakes = vec![(other, Some(tip)); 5];
        assert_eq!(confirming_seeds(&fakes, &pinned, &near), 0);
        // A seed on another tip, or none yet, doesn't confirm.
        assert_eq!(
            confirming_seeds(&[(s1, Some(far)), (s2, None)], &pinned, &near),
            0
        );
        // No pins (mainnet today): nothing counts.
        assert_eq!(confirming_seeds(&[(s1, Some(tip))], &[], &near), 0);
    }

    /// ADR 0120 #3: only a branch leaving ours more than CONFIRM_WITHIN
    /// blocks below our tip conflicts. A tip behind ours on our own chain
    /// (a peer catching up) never does, however far behind.
    #[test]
    fn only_a_branch_leaving_ours_deep_enough_conflicts() {
        use crate::miner::build_template;
        use crate::store::MemoryStore;
        use keystead_consensus::pow::mine;
        use keystead_consensus::{LockHash, Network};

        let params = Network::Regtest.params();
        let new_chain = || Chain::open(Box::new(MemoryStore::default()), params).unwrap();
        let next = |chain: &Chain, finder: u8| {
            let mut block = build_template(
                chain,
                &Mempool::default(),
                LockHash([finder; 32]),
                unix_now(),
                &[],
            )
            .unwrap();
            mine(&mut block.header, params).unwrap();
            block
        };

        let mut ours = new_chain();
        let mut blocks = Vec::new();
        for _ in 0..13 {
            let block = next(&ours, 1);
            ours.accept_block(&block, unix_now()).unwrap();
            blocks.push(block);
        }
        assert_eq!(ours.height(), 13);

        // A branch of `len` blocks leaving ours at height `at`.
        let branch = |ours: &mut Chain, at: u64, len: usize| {
            let mut theirs = new_chain();
            for block in &blocks[..at as usize] {
                theirs.accept_block(block, unix_now()).unwrap();
            }
            let mut tip = None;
            for _ in 0..len {
                let block = next(&theirs, 2);
                theirs.accept_block(&block, unix_now()).unwrap();
                ours.accept_block(&block, unix_now()).unwrap();
                tip = Some(block.id());
            }
            tip.unwrap()
        };

        // Our own tip, and tips behind it on our chain (the bug: 7+ behind
        // was reported as a conflict).
        assert!(!conflicts(&ours, &ours.tip_hash()));
        for height in [12, 7, 6, 1, 0] {
            let hash = ours.hash_at(height).unwrap();
            assert!(!conflicts(&ours, &hash), "behind at {height}");
        }
        // Not held: not judged.
        assert!(!conflicts(&ours, &Hash256([9; 32])));
        // Leaves ours 6 below the tip: a race, not a conflict.
        let at_six = branch(&mut ours, 7, 1);
        assert!(!conflicts(&ours, &at_six));
        // 7 below: a conflict.
        let at_seven = branch(&mut ours, 6, 1);
        assert!(conflicts(&ours, &at_seven));
        // A longer branch leaving deep down: a conflict.
        let deep = branch(&mut ours, 3, 4);
        assert!(conflicts(&ours, &deep));
        assert_eq!(ours.height(), 13, "the side branches didn't take over");
    }

    /// ADR 0121: an IPv4-mapped IPv6 address is IPv4.
    #[test]
    fn a_mapped_address_is_ipv4() {
        let family = |s: &str| Family::of(&s.parse::<SocketAddr>().unwrap());
        assert_eq!(family("1.2.3.4:1"), Family::V4);
        assert_eq!(family("[::ffff:1.2.3.4]:1"), Family::V4);
        assert_eq!(family("[2a00:1450::1]:1"), Family::V6);
        assert_eq!(family("[::1]:1"), Family::V6);
    }

    /// ADR 0121, review M2: IPv6 dial-backs are one a minute per /64, at
    /// most REACH_V6_PER_48 a minute in one /48 and REACH_V6_PER_32 in one
    /// /32; IPv4 is as before, one
    /// per /16; a minute later all are free again.
    #[test]
    fn ipv6_dial_backs_are_limited_per_64_and_capped_per_32() {
        let mut checks = BTreeMap::new();
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        // IPv4: one per /16.
        assert!(admit_reach(&mut checks, &at("8.8.1.1:1"), 100));
        assert!(!admit_reach(&mut checks, &at("8.8.200.1:1"), 100));
        assert!(admit_reach(&mut checks, &at("8.9.1.1:1"), 100));
        // IPv6: one per /64, and REACH_V6_PER_48 per /48 (one home
        // line's /56 can't take more).
        assert!(admit_reach(&mut checks, &at("[2a00:1450:0:1::1]:1"), 100));
        assert!(!admit_reach(&mut checks, &at("[2a00:1450:0:1::2]:1"), 100));
        assert!(admit_reach(&mut checks, &at("[2a00:1450:0:2::1]:1"), 100));
        assert!(!admit_reach(&mut checks, &at("[2a00:1450:0:3::1]:1"), 100));
        // Other /48s of the same /32 fill it to REACH_V6_PER_32.
        for n in 1..REACH_V6_PER_32 - 1 {
            let addr = at(&format!("[2a00:1450:{n:x}:1::1]:1"));
            assert!(admit_reach(&mut checks, &addr, 100), "/48 number {n}");
        }
        // The /32 is full for the minute; another /32 isn't.
        assert!(!admit_reach(&mut checks, &at("[2a00:1450:ff:1::1]:1"), 100));
        assert!(admit_reach(&mut checks, &at("[2a01:1450:0:1::1]:1"), 100));
        // A mapped address counts as IPv4, in its /16.
        assert!(!admit_reach(&mut checks, &at("[::ffff:8.8.3.3]:1"), 100));
        // A minute later: free again.
        let later = 100 + REACH_GROUP_SECS;
        assert!(admit_reach(
            &mut checks,
            &at("[2a00:1450:ff:1::1]:1"),
            later
        ));
        assert!(admit_reach(&mut checks, &at("[2a00:1450:0:3::1]:1"), later));
        assert!(admit_reach(&mut checks, &at("8.8.200.1:1"), later));
    }

    /// ADR 0121, review L3: a new router mapping (the advertised port)
    /// forgets the IPv4 answer only; starting or stopping advertising
    /// forgets both. Answers about one family never touch the other.
    #[test]
    fn a_new_mapping_forgets_only_the_ipv4_answer() {
        use crate::store::MemoryStore;
        let params = keystead_consensus::Network::Regtest.params();
        let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
        let node = Node::new(chain).unwrap();
        node.set_advertise(Some(29_333));
        node.note_reach(Family::V6, true, 10);
        node.note_reach(Family::V4, false, 10);
        node.note_reach(Family::V4, false, 11);
        assert_eq!(node.reachable_over(Family::V6), Some(true));
        assert_eq!(node.reachable_over(Family::V4), Some(false));
        // Reachable over either family is reachable.
        assert_eq!(node.reachable(), Some(true));
        node.set_advertise(Some(40_000));
        assert_eq!(node.reachable_over(Family::V4), None);
        assert_eq!(node.reachable_over(Family::V6), Some(true));
        node.set_advertise(None);
        assert_eq!(node.reachable_over(Family::V6), None);
        // Two IPv6 "no"s leave IPv4 alone.
        node.set_advertise(Some(29_333));
        node.note_reach(Family::V4, true, 20);
        node.note_reach(Family::V6, false, 20);
        node.note_reach(Family::V6, false, 21);
        assert_eq!(node.reachable_over(Family::V6), Some(false));
        assert_eq!(node.reachable_over(Family::V4), Some(true));
        assert_eq!(node.reachable(), Some(true));
        node.request_shutdown();
    }

    #[test]
    fn the_serving_budget_caps_each_window_and_then_renews() {
        let mut budget = ServeBudget::new(1_000);
        assert!(budget.spend(1_000, SERVE_BYTES_PER_WINDOW));
        // One byte more in the same window is refused, and stays refused.
        assert!(!budget.spend(1_010, 1));
        assert!(!budget.spend(1_000 + SERVE_WINDOW_SECS - 1, 0));
        // A new window starts afresh.
        assert!(budget.spend(1_000 + SERVE_WINDOW_SECS, 1));
        // A huge claimed size cannot wrap the counter around.
        assert!(!budget.spend(1_000 + SERVE_WINDOW_SECS, usize::MAX));
        assert!(!budget.spend(1_000 + SERVE_WINDOW_SECS, 1));
        // has_room spends nothing, and says no once the window is used up.
        let mut fresh = ServeBudget::new(5);
        assert!(fresh.has_room(5));
        assert!(fresh.spend(5, SERVE_BYTES_PER_WINDOW - 1));
        assert!(fresh.has_room(5));
        assert!(fresh.spend(5, 1));
        assert!(!fresh.has_room(5));
        assert!(fresh.has_room(5 + SERVE_WINDOW_SECS));
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;

    fn slot(client: bool, inbound: bool, group: &str) -> Slot {
        let ip: IpAddr = group.parse().unwrap();
        Slot {
            client,
            chat: false,
            inbound,
            group: address_group(ip),
            range: network_range(ip),
        }
    }

    fn chat_slot(group: &str) -> Slot {
        Slot {
            chat: true,
            ..slot(true, true, group)
        }
    }

    /// Pentest F-9: ranges are IPv4 /16s and IPv6 /48s, a mapped IPv4
    /// address counting as itself.
    #[test]
    fn network_ranges_are_ipv4_sixteens_and_ipv6_forty_eights() {
        let range = |s: &str| network_range(s.parse().unwrap());
        assert_eq!(range("10.1.2.3"), range("10.1.200.9"));
        assert_ne!(range("10.1.2.3"), range("10.2.2.3"));
        assert_eq!(range("::ffff:10.1.2.3"), range("10.1.9.9"));
        assert_eq!(range("2001:db8:1:ffff::1"), range("2001:db8:1::9"));
        assert_ne!(range("2001:db8:1::1"), range("2001:db8:2::1"));
    }

    /// Pentest F-9: a network range takes at most a few inbound slots of
    /// each class, wherever its addresses are.
    #[test]
    fn a_network_range_takes_only_its_share_of_inbound_slots() {
        let nodes: Vec<Slot> = (0..MAX_INBOUND_PER_RANGE)
            .map(|i| slot(false, true, &format!("10.7.{i}.1")))
            .collect();
        assert!(!has_room(&nodes, slot(false, true, "10.7.200.1")));
        assert!(has_room(&nodes, slot(false, true, "10.8.0.1")));
        // Outbound peers are our own choice: not limited by range.
        assert!(has_room(&nodes, slot(false, false, "10.7.200.1")));
        let clients: Vec<Slot> = (0..MAX_CLIENTS_PER_RANGE)
            .map(|i| slot(true, true, &format!("10.7.{i}.1")))
            .collect();
        assert!(!has_room(&clients, slot(true, true, "10.7.250.1")));
        assert!(has_room(&clients, slot(true, true, "10.9.0.1")));
    }

    /// Pentest F-9: past the cap, a new half-open socket evicts the oldest
    /// from the busiest range.
    #[test]
    fn a_half_open_socket_makes_room_from_the_busiest_range() {
        let a: IpAddr = "10.1.0.0".parse().unwrap();
        let b: IpAddr = "10.2.0.0".parse().unwrap();
        let c: IpAddr = "10.3.0.0".parse().unwrap();
        let open = [(5, a), (1, b), (6, a), (7, a), (2, c), (3, b)];
        assert_eq!(half_open_victim(open.into_iter()), Some(5));
        // Equal counts: the oldest socket of all goes.
        let open = [(4, a), (2, b), (9, c)];
        assert_eq!(half_open_victim(open.into_iter()), Some(2));
        assert_eq!(half_open_victim(std::iter::empty()), None);
    }

    /// Pentest F-9: with the inbound slots full, a newcomer evicts the
    /// newest peer of the busiest range, never a protected one; the
    /// longest-connected and lately useful are kept.
    #[test]
    fn eviction_drops_the_newest_of_the_busiest_range_and_keeps_the_protected() {
        let key = [7u8; 32];
        let mut peers = Vec::new();
        // An attacker's ranges hold 18 slots, three honest ranges 6.
        for i in 0..18u64 {
            peers.push(Candidate {
                id: 100 + i,
                slot: slot(false, true, &format!("10.{}.0.{}", 50 + i / 6, i % 6)),
                last_useful: 0,
            });
        }
        for i in 0..6u64 {
            peers.push(Candidate {
                id: 1 + i,
                slot: slot(false, true, &format!("10.{}.0.1", 1 + i / 2)),
                last_useful: if i == 5 { 1_000 } else { 0 },
            });
        }
        let new = slot(false, true, "10.200.0.1");
        let taken: Vec<Slot> = peers.iter().map(|c| c.slot).collect();
        assert!(!has_room(&taken, new));
        let victim = eviction_victim(&peers, new, &key).expect("someone goes");
        // From the attacker's ranges, and its newest there.
        assert!(victim >= 100, "an honest peer was evicted: {victim}");
        let range_of = |id: u64| peers.iter().find(|c| c.id == id).unwrap().slot.range;
        let newest_in_range = peers
            .iter()
            .filter(|c| c.slot.range == range_of(victim))
            .map(|c| c.id)
            .max();
        assert_eq!(Some(victim), newest_in_range);
        // A newcomer whose range is full evicts no one.
        let full = slot(false, true, "10.50.9.9");
        assert_eq!(eviction_victim(&peers, full, &key), None);
        // Nor does an outbound one.
        assert_eq!(
            eviction_victim(&peers, slot(false, false, "10.201.0.1"), &key),
            None
        );
        // Too few to evict any once the protected are set aside.
        let few: Vec<Candidate> = peers[18..20].to_vec();
        assert_eq!(eviction_victim(&few, new, &key), None);
    }

    /// Pentest F-14: what a group may still do survives its connections.
    #[test]
    fn a_groups_allowances_and_scores_outlive_its_connections() {
        let state = Arc::new(Mutex::new(GroupState::new(1_000)));
        let first = Group(Arc::clone(&state));
        for _ in 0..MAX_BAD_VOTES {
            assert!(!first.bad_vote());
        }
        assert!(first.spend(1_000, SERVE_BYTES_PER_WINDOW));
        drop(first);
        // A reconnection gets the same state: one more bad vote is over.
        let again = Group(Arc::clone(&state));
        assert!(again.bad_vote());
        assert!(!again.spend(1_001, 1));
        for _ in 0..MAX_FRUITLESS_PRESYNCS {
            assert!(again.fruitless(1_001));
        }
        assert!(!Group(state).fruitless(1_002));
    }

    /// ADR 0048: clients and nodes fill slots of their own, and the per-
    /// address limit counts an IPv6 /64 as one address.
    #[test]
    fn clients_and_nodes_have_slots_of_their_own() {
        // 64 clients from 16 addresses: the 65th is refused, from anywhere.
        let clients: Vec<Slot> = (0..MAX_CLIENTS)
            .map(|i| {
                slot(
                    true,
                    true,
                    &format!("10.0.0.{}", i / MAX_LIGHT_CLIENTS_PER_IP),
                )
            })
            .collect();
        assert!(!has_room(&clients, slot(true, true, "10.9.9.9")));
        // ...but a node still fits beside them.
        assert!(has_room(&clients, slot(false, true, "10.0.0.1")));
        // Four light clients from one address (ADR 0102 #1); a fifth from
        // it isn't, from another is.
        assert_eq!(MAX_LIGHT_CLIENTS_PER_IP, 4);
        let four = vec![slot(true, true, "10.0.0.1"); MAX_LIGHT_CLIENTS_PER_IP];
        assert!(!has_room(&four, slot(true, true, "10.0.0.1")));
        assert!(has_room(&four, slot(true, true, "10.0.0.2")));
        // An IPv6 /64 is one address; a mapped IPv4 address is that IPv4.
        let v6: Vec<Slot> = (1..=MAX_LIGHT_CLIENTS_PER_IP)
            .map(|i| slot(true, true, &format!("2001:db8:1:2::{i}")))
            .collect();
        assert!(!has_room(&v6, slot(true, true, "2001:db8:1:2:ffff::9")));
        assert!(has_room(&v6, slot(true, true, "2001:db8:1:3::1")));
        assert!(!has_room(&four, slot(true, true, "::ffff:10.0.0.1")));
        // Chat is counted apart (ADR 0102 #1): eight chat connections fit
        // beside the four light ones from one address, a ninth doesn't,
        // and they don't take the light clients' room either.
        assert_eq!(MAX_CHAT_CLIENTS_PER_IP, 8);
        let mut both = four.clone();
        both.extend(vec![chat_slot("10.0.0.1"); MAX_CHAT_CLIENTS_PER_IP - 1]);
        assert!(has_room(&both, chat_slot("10.0.0.1")));
        both.push(chat_slot("10.0.0.1"));
        assert!(!has_room(&both, chat_slot("10.0.0.1")));
        assert!(!has_room(&both, slot(true, true, "10.0.0.1")));
        let chats = vec![chat_slot("10.0.0.3"); MAX_CHAT_CLIENTS_PER_IP];
        assert!(has_room(&chats, slot(true, true, "10.0.0.3")));
        // Nodes: 24 inbound at most, 32 in all; clients don't count.
        let inbound = vec![slot(false, true, "10.1.0.1"); MAX_INBOUND];
        assert!(!has_room(&inbound, slot(false, true, "10.2.0.1")));
        assert!(has_room(&inbound, slot(false, false, "10.2.0.1")));
        assert!(has_room(&inbound, slot(true, true, "10.2.0.1")));
        let mut all = inbound;
        all.extend(vec![
            slot(false, false, "10.3.0.1");
            MAX_PEERS - MAX_INBOUND
        ]);
        assert!(!has_room(&all, slot(false, false, "10.4.0.1")));
    }

    #[test]
    fn clients_get_only_news_of_blocks() {
        assert!(passes_to_clients(&Message::Inv(Vec::new())));
        assert!(!passes_to_clients(&Message::Ping(1)));
        assert!(!passes_to_clients(&Message::GetBlocks(Vec::new())));
        let tx = Tx {
            version: 2,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lock_time: 0,
            extensions: Vec::new(),
        };
        assert!(!passes_to_clients(&Message::Tx(Box::new(tx))));
        let vote = Vote {
            stake: OutPoint {
                txid: Hash256::ZERO,
                vout: 0,
            },
            block: Hash256::ZERO,
            approve: true,
            signals: 0,
            sig: [0; 64],
        };
        assert!(!passes_to_clients(&Message::Vote(Box::new(vote))));
    }
}
