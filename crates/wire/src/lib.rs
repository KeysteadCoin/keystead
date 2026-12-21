//! P2P wire format. Everything read here comes from an untrusted peer:
//! every length is capped before any allocation.
//!
//! Frame: `magic[4] | command[1] | length[4, LE] | checksum[4] | payload`,
//! where checksum is the first 4 bytes of SHA-256d(payload).

use std::io::{self, Read, Write};

use keystead_common::codec::{write_bytes, write_vec};
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
use keystead_consensus::auxpow::MAX_POW_PROOF;
use keystead_consensus::block::DigestedHeader;
use keystead_consensus::block::{ProvenHeader, TailProof, MAX_BLOCK_SIZE};
use keystead_consensus::chunks::ChunkedList;
use keystead_consensus::delegation::{Keyed, MapEntry, NodeKey, NodeState, RegistryLists};
use keystead_consensus::ffg_state::{FfgChunks, FfgHead, FfgLists};
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::StakeRoot;
use keystead_consensus::vote::{Vote, MAX_VOTES};
use keystead_consensus::{Block, BlockHeader, Tx};

pub mod offer;
pub mod relay;
pub mod room;
pub mod stamp;

use relay::{
    read_flag, write_items, MailboxProof, PostResult, RelayItem, RelayTerms, MAX_ACK,
    MAX_FETCH_MAILBOXES, MAX_ITEMS, MAX_ITEMS_BYTES, MAX_RELAY_ENVELOPE,
};

/// 2 added the light-wallet messages (ADR 0034); 3 added chain stats; 4
/// added the chat relay (ADR 0038); 5 encrypts every connection (ADR 0040);
/// 6 marks clients (light wallets and chat) in their version (ADR 0048);
/// 7 carries a block's extension area (ADR 0053); 8 marks the voting
/// fixes, so nodes on the old work and absence rules don't connect (ADR 0054);
/// 9 adds the signal field to every vote (ADR 0053); 10 fixes each voter
/// snapshot a period early, so nodes on the old timing don't connect; 11 is
/// header v4 (217 bytes, with the stake root) and the stake-change leaf; 12
/// proves a block's stake changes with its votes and adds `StakeDiff` and
/// `StakeSet` (header-v4 §5); 13 is multi-algorithm proof of work: four
/// algorithms and a proof container on every block (multi-algo revision 3);
/// 14 sends each header with its proof (AuxPoW, multi-algo §2, §5); 15 adds
/// Monero merge-mining proofs (§8.3) and the merged-seed rule (§8.2); 16
/// adds headers without their proofs, for headers-first presync between
/// nodes (ADR 0074); 17 gives a presync's requests an id each answer
/// echoes, and its own request for headers with proofs; 18 is delegation
/// (`docs/spec/delegation.md`): stakes carry their voter, and `StakeSet`
/// pages carry the service-node registry and the minted total too; 19 is
/// finality (`docs/spec/finality.md`): stakes carry a finality key, blocks
/// carry attestations and evidence, and tail proofs their leaves; 20 gives
/// `StakeDiff` and `StakeSet` pages the root's finality-state field; 21
/// adds `Justified`, a node's tip and its unrealised justified epoch, so a
/// lighter but better-justified branch is fetched (`finality.md` §9); 22
/// relays finality votes (`Attestation`, single-signer, `finality.md` f6);
/// 23 serves a block's finality data to light clients (`GetFinalityData`,
/// `FinalityData`, `finality.md` §14); 24 names a relayed finality vote's
/// signer, so a vote for another branch can be kept as evidence, and relays
/// `Evidence` (ADR 0080); 25 gives `StakeSet` pages the finality state
/// itself (`finality.md` §14), so a light client can start from an assumed
/// checkpoint; 26 commits every list behind the stake root in chunks and
/// adds `StakeSetIndex`, so a light client checks each `StakeSet` page as
/// it arrives (ADR 0082); 27 adds peer discovery (`GetAddr`, `Addr`,
/// `Listening`, ADR 0084); 28 adds the supply figures to `ChainStats`
/// (ADR 0096); 29, one bump for the public testnet: `StakeSet` pages'
/// finality state records the epoch finality first switched on, evidence
/// burns only votes it could count (ADR 0109), and `Version` marks chat
/// clients apart from light ones (ADR 0102 #1); 30, block ids that cover
/// their proof and draws seeded by work (ADR 0114): `HeadersBare` carries
/// each header's proof digest, and every block is named by its id; 31
/// adds `Stats`, a node's count-me-once note to the seed servers
/// (docs/design/network-stats.md), and `CheckReach`/`Reach`, a seed's test
/// of whether the asking node accepts connections (owner, 2026-12-09), both
/// sent only to peers on 31 or later.
///
/// Up to 29, peers had to match exactly. Since 30 a peer may speak any
/// protocol from [`MIN_PROTOCOL_VERSION`] up: the two sides learn each
/// other's from the `Version` messages ([`announced_protocol`]), which
/// travel inside the encrypted, authenticated session, so someone in the
/// middle can't change what either side says it speaks. Both then speak
/// the lower of the two ([`negotiated_protocol`]), each sending only what
/// that protocol reads ([`Message::frame_for`]).
///
/// A peer newer than this release is spoken to at this one: it is the newer
/// side that knows both protocols, and the newer side refuses us itself if
/// it can no longer speak ours (its own [`MIN_PROTOCOL_VERSION`]). 0.2.0 to
/// 0.2.4 refused any peer above their own protocol, so a bump split them
/// from newer nodes (2026-12-16, 30 against 31).
pub const PROTOCOL_VERSION: u32 = 31;

/// The oldest protocol a peer may speak: 29, the running testnet's 0.1.5,
/// whose messages differ from 30's only in `HeadersBare` (plain headers).
/// Below ADR 0114's switch height every block is format 4, whose id is its
/// commitment and ignores the proof digest, so 29 and 30 agree on every
/// id, vote, inventory entry, block and seed. From the switch on a 29 node
/// can't follow the chain: nodes drop 29 peers just before it.
pub const MIN_PROTOCOL_VERSION: u32 = 29;

/// The first protocol that follows ADR 0114's header format 5, and whose
/// `HeadersBare` carries each header's proof digest.
pub const PROOF_BOUND_ID_PROTOCOL: u32 = 30;

/// The first protocol that reads `Stats` (docs/design/network-stats.md),
/// `CheckReach` and `Reach`.
pub const STATS_PROTOCOL: u32 = 31;

/// The longest release name a `Stats` carries ("0.2.4" and the like).
pub const MAX_RELEASE_LEN: usize = 16;

/// The protocol number bound into every encrypted handshake's prologue
/// (`keystead_transport::connect`, `accept`). Frozen at 29: until 29 it
/// was the P2P protocol itself, so peers on different versions failed the
/// handshake. Since 30 the version is negotiated in the encrypted,
/// authenticated `Version` message instead, so a peer on an older
/// protocol can still connect, and someone in the middle still can't
/// downgrade either side. Never change it: every protocol from 29 on
/// shares it.
pub const HANDSHAKE_PROTOCOL: u32 = 29;

/// What the `protocol` field of every `Version` we send says: 29, frozen,
/// since 0.1.5 drops a peer whose field holds anything else. A newer
/// sender's own protocol rides in the nonce ([`version_nonce`]), which
/// 0.1.5 reads only to notice a connection to itself.
pub const VERSION_FIELD_PROTOCOL: u32 = 29;

/// The top 16 bits of a `Version` nonce that carries its sender's protocol
/// ("KP"). A 0.1.5 node's nonce is fully random, so it reads as marked,
/// with a later protocol in the next 16 bits, about once in 2^32
/// connections: such a peer then fails its first `HeadersBare` exchange
/// and is dropped, nothing worse.
const NONCE_MARK: u64 = 0x4b50;

/// The nonce to send in our `Version`: the low 32 bits of `random` (what
/// tells a connection to ourselves apart) with [`PROTOCOL_VERSION`] marked
/// above them, so peers learn our protocol while the field itself stays at
/// [`VERSION_FIELD_PROTOCOL`] for 0.1.5's sake.
pub fn version_nonce(random: u64) -> u64 {
    (NONCE_MARK << 48) | (u64::from(PROTOCOL_VERSION & 0xffff) << 32) | (random & 0xffff_ffff)
}

/// The protocol a peer's `Version` says it speaks: the one marked in its
/// nonce ([`version_nonce`]) when the field holds
/// [`VERSION_FIELD_PROTOCOL`] and the mark names a later one; otherwise
/// the field itself (a 0.1.5 peer: 29).
pub fn announced_protocol(protocol: u32, nonce: u64) -> u32 {
    let carried = ((nonce >> 32) & 0xffff) as u32;
    if protocol == VERSION_FIELD_PROTOCOL && nonce >> 48 == NONCE_MARK && carried > protocol {
        carried
    } else {
        protocol
    }
}

/// The protocol to speak with a peer that announced `announced`
/// ([`announced_protocol`]): the lower of its and ours, or `None` for a
/// peer older than [`MIN_PROTOCOL_VERSION`], which is refused. A peer
/// newer than us is never refused for it ([`PROTOCOL_VERSION`]).
pub fn negotiated_protocol(announced: u32) -> Option<u32> {
    (announced >= MIN_PROTOCOL_VERSION).then(|| announced.min(PROTOCOL_VERSION))
}

/// Addresses in one `Addr` message.
pub const MAX_ADDRS: usize = 1_000;

/// A node's address as gossiped (ADR 0084): where it accepts connections,
/// and when it was last known to be there (unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetAddr {
    pub addr: std::net::SocketAddr,
    pub seen: u64,
}

impl Encode for NetAddr {
    fn encode(&self, out: &mut Vec<u8>) {
        // 16 bytes, IPv4 as IPv4-mapped IPv6; the port big-endian.
        let ip = match self.addr.ip() {
            std::net::IpAddr::V4(v4) => v4.to_ipv6_mapped(),
            std::net::IpAddr::V6(v6) => v6,
        };
        out.extend_from_slice(&ip.octets());
        out.extend_from_slice(&self.addr.port().to_be_bytes());
        self.seen.encode(out);
    }
}

impl Decode for NetAddr {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let ip: [u8; 16] = r.array()?;
        let port = r.take(2)?;
        let port = u16::from_be_bytes([port[0], port[1]]);
        let ip = std::net::Ipv6Addr::from(ip);
        let ip = match ip.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(ip),
        };
        Ok(NetAddr {
            addr: std::net::SocketAddr::new(ip, port),
            seen: r.u64()?,
        })
    }
}
/// Largest payload of most messages: one full block plus a little framing
/// slack. [`Message::Block`], [`Message::Headers`] and
/// [`Message::HeadersProven`] have their own caps ([`max_payload`]).
pub const MAX_PAYLOAD: usize = MAX_BLOCK_SIZE + 1_024;
/// A block message also carries its proof of work, which doesn't count
/// toward the block's size but does count here (multi-algo §2).
pub const MAX_BLOCK_PAYLOAD: usize = MAX_PAYLOAD + MAX_POW_PROOF;
/// Largest `Headers` reply (multi-algo §2): with their proofs, 2,000
/// headers could reach about 200 MB, so a reply also stops at 4,000,000
/// bytes. A server fills it up to whichever cap comes first.
pub const MAX_HEADERS_BYTES: usize = 4_000_000;
pub const MAX_LOCATOR: usize = 64;
pub const MAX_INV: usize = 500;
/// Headers in one `Headers` reply (and at most [`MAX_HEADERS_BYTES`]).
pub const MAX_HEADERS: usize = 2_000;
/// Filters asked for in one `GetFilters`. The reply may hold fewer: it
/// also stops at [`MAX_FILTERS_BYTES`].
pub const MAX_FILTERS: usize = 500;
/// Filter bytes a server puts in one `Filters` reply (at least one filter).
pub const MAX_FILTERS_BYTES: usize = 512 * 1024;
/// Waiting-transaction IDs in one `MempoolTxids` reply.
pub const MAX_MEMPOOL_IDS: usize = 5_000;
/// Hashes in a merkle branch: enough for any block's transaction count.
pub const MAX_BRANCH: usize = 32;
/// Bytes of entries in one `StakeDiff` page, or of stakes in one `StakeSet`
/// page (header-v4 §5). The node never builds a bigger one.
pub const MAX_STAKE_PAGE_BYTES: usize = 1_000_000;
/// Entries in one `StakeDiff` page: the smallest entry (a height, a
/// transaction of at least 16 bytes, an index, an empty branch) is 32
/// bytes.
pub const MAX_STAKE_DIFF_ENTRIES: usize = MAX_STAKE_PAGE_BYTES / 32;
/// Stakes in one `StakeSet` page, both groups together: 216 bytes each.
pub const MAX_STAKE_SET_ENTRIES: usize = MAX_STAKE_PAGE_BYTES / 216;
/// Registry items in one `StakeSet` page: a tombstone, the smallest item,
/// is 37 bytes.
pub const MAX_REGISTRY_ITEMS: usize = MAX_STAKE_PAGE_BYTES / 37;

/// Finality-state items in one `StakeSet` page, all five lists together:
/// a banned key, the smallest item, is 48 bytes.
pub const MAX_FFG_ITEMS: usize = MAX_STAKE_PAGE_BYTES / 48;

/// The finality part of a `StakeSet` page (`finality.md` §14): a slice of
/// the state's validators, then stakes, Unbonding outputs, proven keys and
/// banned keys, each continuing where the page before stopped. The
/// state's other fields are in the [`SetIndex`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalityPart {
    pub lists: FfgLists,
}

impl Encode for FinalityPart {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.lists.validators);
        write_vec(out, &self.lists.stakes);
        write_vec(out, &self.lists.unbonding);
        write_vec(out, &self.lists.proven);
        write_vec(out, &self.lists.banned);
    }
}

impl Decode for FinalityPart {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        use keystead_consensus::ffg_state::{
            ProvenCodec, StakeCodec, UnbondingCodec, ValidatorCodec,
        };
        let mut left = MAX_FFG_ITEMS;
        let validators: Vec<ValidatorCodec> = r.vec(left)?;
        left -= validators.len();
        let stakes: Vec<StakeCodec> = r.vec(left)?;
        left -= stakes.len();
        let unbonding: Vec<UnbondingCodec> = r.vec(left)?;
        left -= unbonding.len();
        let proven: Vec<ProvenCodec> = r.vec(left)?;
        left -= proven.len();
        let banned: Vec<keystead_consensus::bls::FfgKey> = r.vec(left)?;
        Ok(FinalityPart {
            lists: FfgLists {
                validators,
                stakes,
                unbonding,
                proven,
                banned,
            },
        })
    }
}

/// The registry part of a `StakeSet` page (`docs/spec/delegation.md` §5):
/// a slice of the nodes, then the delegations, then the tombstones, each in
/// key order. The minted total and the epoch's figures are in the
/// [`SetIndex`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryPart {
    pub nodes: Vec<Keyed<NodeKey, NodeState>>,
    pub entries: Vec<Keyed<keystead_consensus::OutPoint, MapEntry>>,
    pub tombs: Vec<Keyed<NodeKey, u32>>,
}

impl Encode for RegistryPart {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.nodes);
        write_vec(out, &self.entries);
        write_vec(out, &self.tombs);
    }
}

impl Decode for RegistryPart {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let nodes: Vec<Keyed<NodeKey, NodeState>> = r.vec(MAX_REGISTRY_ITEMS)?;
        let entries: Vec<Keyed<keystead_consensus::OutPoint, MapEntry>> =
            r.vec(MAX_REGISTRY_ITEMS - nodes.len())?;
        let tombs: Vec<Keyed<NodeKey, u32>> =
            r.vec(MAX_REGISTRY_ITEMS - nodes.len() - entries.len())?;
        Ok(RegistryPart {
            nodes,
            entries,
            tombs,
        })
    }
}

/// One node of the drawn set's sum tree: its hash and the sum below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkTop {
    pub hash: Hash256,
    pub sum: u64,
}

impl Encode for ChunkTop {
    fn encode(&self, out: &mut Vec<u8>) {
        self.hash.encode(out);
        self.sum.encode(out);
    }
}

impl Decode for ChunkTop {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ChunkTop {
            hash: Hash256::decode(r)?,
            sum: r.u64()?,
        })
    }
}

/// What a light client checks against a stake root before fetching any
/// `StakeSet` page (header-v4 §5, ADR 0082): the root's preimage, the
/// drawn set's tree nodes over each run of 1,024 leaves, the rest's,
/// registry's and finality state's lists as counts and chunk hashes, and
/// the fields that are the same on every page (the minted total is the
/// preimage's). Each page is then checked chunk by chunk as it arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetIndex {
    pub preimage: StakeRoot,
    /// [`keystead_consensus::stake_root::chunk_tops`] of the drawn set.
    pub drawn: Vec<ChunkTop>,
    pub rest: ChunkedList,
    pub registry: RegistryLists,
    pub ffg_head: FfgHead,
    pub ffg: FfgChunks,
}

impl Encode for SetIndex {
    fn encode(&self, out: &mut Vec<u8>) {
        self.preimage.encode(out);
        write_vec(out, &self.drawn);
        self.rest.encode(out);
        self.registry.encode(out);
        self.ffg_head.encode(out);
        self.ffg.encode(out);
    }
}

impl Decode for SetIndex {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SetIndex {
            preimage: StakeRoot::decode(r)?,
            drawn: r.vec(keystead_consensus::chunks::MAX_LIST_CHUNKS)?,
            rest: ChunkedList::decode(r)?,
            registry: RegistryLists::decode(r)?,
            ffg_head: FfgHead::decode(r)?,
            ffg: FfgChunks::decode(r)?,
        })
    }
}

/// One stake transaction behind a block's stake-change leaf (header-v4 §5):
/// the transaction, its index in its block, and the merkle branch proving
/// it there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StakeDiffEntry {
    pub height: u64,
    pub tx: Tx,
    pub index: u32,
    pub branch: Vec<Hash256>,
}

impl Encode for StakeDiffEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.height.encode(out);
        self.tx.encode(out);
        self.index.encode(out);
        write_vec(out, &self.branch);
    }
}

impl Decode for StakeDiffEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(StakeDiffEntry {
            height: r.u64()?,
            tx: Tx::decode(r)?,
            index: r.u32()?,
            branch: r.vec(MAX_BRANCH)?,
        })
    }
}

/// One block's filter, with the block's hash so the receiver can check it
/// against the header chain it already holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterEntry {
    pub block: Hash256,
    pub filter: BlockFilter,
}

impl Encode for FilterEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.block.encode(out);
        self.filter.encode(out);
    }
}

impl Decode for FilterEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(FilterEntry {
            block: Hash256::decode(r)?,
            filter: BlockFilter::decode(r)?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("message is for a different network")]
    BadMagic,
    #[error("payload of {0} bytes exceeds the limit")]
    TooLarge(usize),
    #[error("payload checksum mismatch")]
    BadChecksum,
    #[error("unknown command {0}")]
    UnknownCommand(u8),
    #[error("malformed payload: {0}")]
    Decode(#[from] DecodeError),
    /// What the peer's protocol has no way to carry (a format-5 header to
    /// a protocol-29 peer).
    #[error("{0} can't be sent to a protocol-{1} peer")]
    Unsendable(&'static str, u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// First message in each direction. `nonce` detects connecting to self.
    /// `client`: the sender is a light wallet or chat app, not a node
    /// (ADR 0048): a node counts it apart from its peers, and sends it no
    /// transactions or votes to relay. `chat`: a client that is a chat
    /// app's connection, not a light wallet's, so the node counts the two
    /// apart too (ADR 0102 #1). On the wire one byte: 0 a node, 1 a light
    /// client, 2 a chat client.
    Version {
        protocol: u32,
        height: u64,
        nonce: u64,
        client: bool,
        chat: bool,
    },
    Verack,
    /// "Send me what follows the first of these hashes you recognise."
    GetBlocks(Vec<Hash256>),
    /// Block hashes the sender has.
    Inv(Vec<Hash256>),
    /// Request for full blocks.
    GetData(Vec<Hash256>),
    Block(Box<Block>),
    Tx(Box<Tx>),
    Ping(u64),
    Pong(u64),
    /// A stake's vote on the sender's current best block.
    Vote(Box<Vote>),

    // Light-wallet messages (ADR 0034). A full node answers them from its
    // active chain; the light client checks every answer itself.
    /// "Send me the headers after the first of these hashes you recognise."
    GetHeaders(Vec<Hash256>),
    /// Up to [`MAX_HEADERS`] consecutive active-chain headers, each with
    /// its proof of work, in at most [`MAX_HEADERS_BYTES`].
    Headers(Vec<ProvenHeader>),
    // Headers-first presync between nodes (ADR 0074). Each request has an
    // id its answer echoes, so an answer is never taken for another's.
    /// As `GetHeaders`, for headers without their proofs: what a node's
    /// presync weighs a branch with.
    GetHeadersBare {
        id: u32,
        locator: Vec<Hash256>,
    },
    /// Up to [`MAX_HEADERS`] consecutive active-chain headers, no proofs:
    /// each with its proof's digest instead, so its id can be worked out
    /// (ADR 0114). To and from a protocol-29 peer, plain headers on the
    /// wire, all of format 4 (whose id needs no digest): read back with a
    /// zero digest; a format-5 header in one is malformed.
    HeadersBare {
        id: u32,
        headers: Vec<DigestedHeader>,
    },
    /// As `GetHeaders`, for a presync fetching a branch again with its
    /// proofs.
    GetHeadersProven {
        id: u32,
        locator: Vec<Hash256>,
    },
    /// As `Headers`, answering `GetHeadersProven`.
    HeadersProven {
        id: u32,
        headers: Vec<ProvenHeader>,
    },
    /// The sender's tip and the epoch its unrealised justification reaches
    /// (`finality.md` §9), sent when it connects and with each new tip. A
    /// claim only: it lets a presync fetch a branch with less work but a
    /// later justified checkpoint, and fork choice then checks it.
    Justified {
        tip: Hash256,
        epoch: u64,
    },
    /// A wallet's finality vote (`finality.md` §3), one signer: relayed
    /// until a block carries it, aggregated when one does. With its
    /// signer's key (ADR 0080), so a node on another branch, where the
    /// committee position names someone else, can still check it and keep
    /// it as evidence.
    Attestation(Box<RelayedAttestation>),
    /// Evidence of a finality double or surround vote (`finality.md` §8),
    /// checked against the sender's chain: relayed so that any miner can
    /// carry it (ADR 0080).
    Evidence(Box<keystead_consensus::ffg::Evidence>),
    /// "Send me this block's attestations and evidence" (a light client
    /// deriving finality, `finality.md` §14).
    GetFinalityData(Hash256),
    /// A block's attestations and evidence: the light client checks them
    /// against the attestations and evidence leaves its proven tail gives.
    FinalityData {
        block: Hash256,
        attestations: Vec<keystead_consensus::ffg::Attestation>,
        evidence: Vec<keystead_consensus::ffg::Evidence>,
    },
    /// Filters for `count` (at most [`MAX_FILTERS`]) active-chain blocks
    /// from height `start`.
    GetFilters {
        start: u64,
        count: u32,
    },
    /// Filters for consecutive heights from `start`; possibly fewer than
    /// asked for (the reply is size-capped).
    Filters {
        start: u64,
        filters: Vec<FilterEntry>,
    },
    /// "Send me the votes this block carries, with their proof."
    GetVotes(Hash256),
    /// The votes block `block` carries (about its parent), its stake
    /// changes and extension leaf, the proof of all of them against its
    /// header (header-v4 §5), and the server's word on whether the votes
    /// cancelled the parent: unverifiable by a light client, and only
    /// meaningful when at least 3 of the votes reject.
    Votes {
        block: Hash256,
        votes: Vec<Vote>,
        tail: TailProof,
        parent_cancelled: bool,
    },
    /// "Send page `page` of the stake transactions behind the snapshot
    /// fixed at the voter period's first block `period_start`."
    GetStakeDiff {
        period_start: Hash256,
        page: u32,
    },
    /// Every transaction in the window before `period_start` that spends
    /// or creates a stake, cancelled blocks included, in ascending (height,
    /// index), paged (header-v4 §5). `last` marks the final page.
    StakeDiff {
        period_start: Hash256,
        page: u32,
        last: bool,
        /// The period's stake root's finality-state field (`finality.md`
        /// §14), the same on every page: a light client takes it as given
        /// until it derives the finality state itself, and the root still
        /// has to match the header.
        ffg: Hash256,
        entries: Vec<StakeDiffEntry>,
    },
    /// "Send page `page` of the stakes behind the stake root `root`."
    GetStakeSet {
        root: Hash256,
        page: u32,
    },
    /// The drawn set, then the rest, each in ascending outpoint order,
    /// then the registry, then the finality state, paged (header-v4 §5,
    /// delegation §5, `finality.md` §14). `last` marks the final page.
    StakeSet {
        root: Hash256,
        page: u32,
        last: bool,
        drawn: Vec<Stake>,
        rest: Vec<Stake>,
        registry: RegistryPart,
        finality: Box<FinalityPart>,
    },
    /// "Which nodes do you know?" (ADR 0084). Answered once a connection.
    GetAddr,
    /// Nodes' addresses, at most [`MAX_ADDRS`]: an answer to `GetAddr`, or
    /// a few fresh ones passed on.
    Addr(Vec<NetAddr>),
    /// "I accept connections on this port, at the address you see me
    /// from": sent by a node that chooses to be found (ADR 0084).
    Listening(u16),
    /// A full node's note to a seed server, for the network's node count
    /// (docs/design/network-stats.md): an ID it picked at random for this
    /// UTC day (new each day and each start, never stored, linked to
    /// nothing), and the release it runs. Sent only to the node's own seed
    /// servers, and not at all with `--no-stats`.
    Stats {
        day_id: [u8; 16],
        release: Vec<u8>,
    },
    /// "Can you connect to me on this port?", to a seed server. The seed
    /// tries the address this connection comes from, never one the asker
    /// names: only the port is the asker's. Once a connection.
    CheckReach(u16),
    /// The seed's answer: whether a connection to the asker's address and
    /// port was accepted. Used only to decide whether to announce
    /// (`Listening`).
    Reach(bool),
    /// "Send the index of the stake set behind the stake root `root`."
    GetStakeSetIndex {
        root: Hash256,
    },
    /// What the client checks against `root` before any page (ADR 0082).
    /// `None`: the node has the set, but its index is too big for one
    /// message (a finality state far past what clients hold): the client
    /// derives from genesis instead, as for any set too big to fetch.
    StakeSetIndex {
        root: Hash256,
        index: Option<Box<SetIndex>>,
    },
    /// "Which transactions are waiting for a block?"
    GetMempool,
    /// Up to [`MAX_MEMPOOL_IDS`] waiting transaction IDs.
    MempoolTxids(Vec<Hash256>),
    /// Request for waiting transactions; each found comes back as `Tx`.
    GetTxs(Vec<Hash256>),
    /// "What are the chain-wide figures at your best block?"
    GetChainStats,
    /// Figures a light client cannot work out from headers and filters:
    /// the server's word, shown only when several nodes agree (ADR 0034).
    ChainStats(ChainStats),

    // Chat relay messages (ADR 0038). Any node answers; one that does not
    // relay says so.
    /// "Do you relay chat, and on what terms?"
    GetRelayTerms,
    /// `None`: this node does not relay chat.
    RelayTerms(Option<RelayTerms>),
    /// An envelope for the mailbox whose relay ID is `relay_id`, with its
    /// anti-spam stamp.
    RelayPost {
        relay_id: [u8; 32],
        envelope: Vec<u8>,
        nonce: u64,
    },
    /// The answer to one post, naming it.
    RelayPosted {
        relay_id: [u8; 32],
        envelope_hash: [u8; 32],
        result: PostResult,
    },
    /// "Send me what these mailboxes hold that arrived after `after`."
    /// Each is named by its owner's proof for this connection; a mailbox
    /// whose proof fails is left out.
    RelayFetch {
        proofs: Vec<MailboxProof>,
        after: u64,
    },
    /// Held envelopes in order of arrival; `more` when the reply was cut
    /// short (ask again after the last one's `seq`). Sent even when empty.
    RelayItems {
        items: Vec<RelayItem>,
        more: bool,
    },
    /// "I have read these; delete them." Needs the owner's proof. No reply.
    RelayAck {
        proof: MailboxProof,
        hashes: Vec<[u8; 32]>,
    },
}

/// Chain-wide figures at one block (ADR 0034, L3). A full node computes
/// them from its coin set; a light client cannot check them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainStats {
    /// The block they are for.
    pub tip: Hash256,
    pub height: u64,
    /// Coins held by the dev fund and the liquidity pool, in base units.
    pub dev_fund_units: u64,
    pub lp_units: u64,
    /// Yearly staking rate in hundredths of a percent, at the next block.
    pub staking_apr_basis_points: u64,
    /// Stake that counts for voting at the next block, in base units.
    pub voting_stake_units: u64,
    /// Whether blocks need stake votes.
    pub voting_active: bool,
    /// Coins issued and staked (ADR 0096): an optional trailing part, so a
    /// later version can drop or replace it without breaking the decoder.
    pub supply: Option<Supply>,
}

/// How much of the coin supply is staked (ADR 0096), for the wallet's
/// "38% of coins staked". A light client can't check it; it shows it only
/// when two nodes agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Supply {
    /// Coins issued so far (minted, not counting the unissued Staking
    /// Reserve), in base units.
    pub issued_units: u64,
    /// Every stake's coins, eligible or not, in base units.
    pub staked_units: u64,
}

impl ChainStats {
    /// The figures without the supply part, which is agreed on separately.
    pub fn without_supply(&self) -> ChainStats {
        ChainStats {
            supply: None,
            ..*self
        }
    }
}

impl Encode for ChainStats {
    fn encode(&self, out: &mut Vec<u8>) {
        self.tip.encode(out);
        self.height.encode(out);
        self.dev_fund_units.encode(out);
        self.lp_units.encode(out);
        self.staking_apr_basis_points.encode(out);
        self.voting_stake_units.encode(out);
        out.push(u8::from(self.voting_active));
        if let Some(supply) = self.supply {
            supply.issued_units.encode(out);
            supply.staked_units.encode(out);
        }
    }
}

impl Decode for ChainStats {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ChainStats {
            tip: Hash256::decode(r)?,
            height: r.u64()?,
            dev_fund_units: r.u64()?,
            lp_units: r.u64()?,
            staking_apr_basis_points: r.u64()?,
            voting_stake_units: r.u64()?,
            voting_active: match r.u8()? {
                0 => false,
                1 => true,
                // One encoding per message: anything else is malformed.
                _ => return Err(DecodeError::Invalid("flag")),
            },
            // Present or absent as a whole: a part of it is malformed (and
            // anything after it is refused as trailing bytes).
            supply: if r.remaining() == 0 {
                None
            } else {
                Some(Supply {
                    issued_units: r.u64()?,
                    staked_units: r.u64()?,
                })
            },
        })
    }
}

/// A relayed finality vote and the key that signed it (ADR 0080). The key
/// is a claim: a node checks the signature against it, and on its own
/// branch also that the committee position names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayedAttestation {
    pub attestation: keystead_consensus::ffg::Attestation,
    pub key: keystead_consensus::bls::FfgKey,
}

impl Message {
    fn command(&self) -> u8 {
        match self {
            Message::Version { .. } => 1,
            Message::Verack => 2,
            Message::GetBlocks(_) => 3,
            Message::Inv(_) => 4,
            Message::GetData(_) => 5,
            Message::Block(_) => 6,
            Message::Tx(_) => 7,
            Message::Ping(_) => 8,
            Message::Pong(_) => 9,
            Message::Vote(_) => 10,
            Message::GetHeaders(_) => 11,
            Message::Headers(_) => 12,
            Message::GetFilters { .. } => 13,
            Message::Filters { .. } => 14,
            Message::GetVotes(_) => 15,
            Message::Votes { .. } => 16,
            Message::GetMempool => 17,
            Message::MempoolTxids(_) => 18,
            Message::GetTxs(_) => 19,
            Message::GetChainStats => 20,
            Message::ChainStats(_) => 21,
            Message::GetRelayTerms => 22,
            Message::RelayTerms(_) => 23,
            Message::RelayPost { .. } => 24,
            Message::RelayPosted { .. } => 25,
            Message::RelayFetch { .. } => 26,
            Message::RelayItems { .. } => 27,
            Message::RelayAck { .. } => 28,
            Message::GetStakeDiff { .. } => 29,
            Message::StakeDiff { .. } => 30,
            Message::GetStakeSet { .. } => 31,
            Message::StakeSet { .. } => 32,
            Message::GetHeadersBare { .. } => 33,
            Message::HeadersBare { .. } => 34,
            Message::GetHeadersProven { .. } => 35,
            Message::HeadersProven { .. } => 36,
            Message::Justified { .. } => 37,
            Message::Attestation(_) => 38,
            Message::GetFinalityData(_) => 39,
            Message::FinalityData { .. } => 40,
            Message::Evidence(_) => 41,
            Message::GetStakeSetIndex { .. } => 42,
            Message::StakeSetIndex { .. } => 43,
            Message::GetAddr => 44,
            Message::Addr(_) => 45,
            Message::Listening(_) => 46,
            Message::Stats { .. } => 47,
            Message::CheckReach(_) => 48,
            Message::Reach(_) => 49,
        }
    }

    fn payload(&self) -> Vec<u8> {
        self.payload_for(PROTOCOL_VERSION)
    }

    /// The payload as a peer speaking `protocol` reads it.
    fn payload_for(&self, protocol: u32) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Message::Version {
                protocol,
                height,
                nonce,
                client,
                chat,
            } => {
                protocol.encode(&mut out);
                height.encode(&mut out);
                nonce.encode(&mut out);
                // A chat client is a client: `chat` alone means nothing.
                let role: u8 = match (client, chat) {
                    (false, _) => 0,
                    (true, false) => 1,
                    (true, true) => 2,
                };
                role.encode(&mut out);
            }
            Message::Verack => {}
            Message::GetBlocks(h) | Message::Inv(h) | Message::GetData(h) => {
                write_vec(&mut out, h);
            }
            Message::Block(b) => b.encode(&mut out),
            Message::Tx(t) => t.encode(&mut out),
            Message::Ping(n) | Message::Pong(n) => n.encode(&mut out),
            Message::Vote(v) => v.encode(&mut out),
            Message::GetHeaders(h) | Message::MempoolTxids(h) | Message::GetTxs(h) => {
                write_vec(&mut out, h)
            }
            Message::Headers(headers) => write_vec(&mut out, headers),
            Message::GetHeadersBare { id, locator } | Message::GetHeadersProven { id, locator } => {
                id.encode(&mut out);
                write_vec(&mut out, locator);
            }
            Message::HeadersBare { id, headers } => {
                id.encode(&mut out);
                if protocol < PROOF_BOUND_ID_PROTOCOL {
                    // Protocol 29: plain headers, checked to be format 4
                    // in `frame_for`.
                    let plain: Vec<BlockHeader> = headers.iter().map(|h| h.header).collect();
                    write_vec(&mut out, &plain);
                } else {
                    write_vec(&mut out, headers);
                }
            }
            Message::HeadersProven { id, headers } => {
                id.encode(&mut out);
                write_vec(&mut out, headers);
            }
            Message::Justified { tip, epoch } => {
                tip.encode(&mut out);
                epoch.encode(&mut out);
            }
            Message::Attestation(a) => {
                a.attestation.encode(&mut out);
                a.key.encode(&mut out);
            }
            Message::Evidence(e) => e.encode(&mut out),
            Message::GetStakeSetIndex { root } => root.encode(&mut out),
            Message::GetAddr => {}
            Message::Addr(addrs) => write_vec(&mut out, addrs),
            Message::Listening(port) => out.extend_from_slice(&port.to_be_bytes()),
            Message::Stats { day_id, release } => {
                out.extend_from_slice(day_id);
                keystead_common::codec::write_bytes(&mut out, release);
            }
            Message::CheckReach(port) => out.extend_from_slice(&port.to_be_bytes()),
            Message::Reach(ok) => out.push(u8::from(*ok)),
            Message::StakeSetIndex { root, index } => {
                root.encode(&mut out);
                match index {
                    Some(index) => {
                        out.push(1);
                        index.encode(&mut out);
                    }
                    None => out.push(0),
                }
            }
            Message::GetFinalityData(block) => block.encode(&mut out),
            Message::FinalityData {
                block,
                attestations,
                evidence,
            } => {
                block.encode(&mut out);
                write_vec(&mut out, attestations);
                write_vec(&mut out, evidence);
            }
            Message::GetFilters { start, count } => {
                start.encode(&mut out);
                count.encode(&mut out);
            }
            Message::Filters { start, filters } => {
                start.encode(&mut out);
                write_vec(&mut out, filters);
            }
            Message::GetVotes(block) => block.encode(&mut out),
            Message::Votes {
                block,
                votes,
                tail,
                parent_cancelled,
            } => {
                block.encode(&mut out);
                write_vec(&mut out, votes);
                tail.encode(&mut out);
                out.push(u8::from(*parent_cancelled));
            }
            Message::GetStakeDiff { period_start, page } => {
                period_start.encode(&mut out);
                page.encode(&mut out);
            }
            Message::StakeDiff {
                period_start,
                page,
                last,
                ffg,
                entries,
            } => {
                period_start.encode(&mut out);
                page.encode(&mut out);
                out.push(u8::from(*last));
                ffg.encode(&mut out);
                write_vec(&mut out, entries);
            }
            Message::GetStakeSet { root, page } => {
                root.encode(&mut out);
                page.encode(&mut out);
            }
            Message::StakeSet {
                root,
                page,
                last,
                drawn,
                rest,
                registry,
                finality,
            } => {
                root.encode(&mut out);
                page.encode(&mut out);
                out.push(u8::from(*last));
                write_vec(&mut out, drawn);
                write_vec(&mut out, rest);
                registry.encode(&mut out);
                finality.encode(&mut out);
            }
            Message::GetMempool | Message::GetChainStats | Message::GetRelayTerms => {}
            Message::ChainStats(stats) => stats.encode(&mut out),
            Message::RelayTerms(None) => out.push(0),
            Message::RelayTerms(Some(terms)) => {
                out.push(1);
                terms.encode(&mut out);
            }
            Message::RelayPost {
                relay_id,
                envelope,
                nonce,
            } => {
                relay_id.encode(&mut out);
                write_bytes(&mut out, envelope);
                nonce.encode(&mut out);
            }
            Message::RelayPosted {
                relay_id,
                envelope_hash,
                result,
            } => {
                relay_id.encode(&mut out);
                envelope_hash.encode(&mut out);
                result.encode(&mut out);
            }
            Message::RelayFetch { proofs, after } => {
                write_vec(&mut out, proofs);
                after.encode(&mut out);
            }
            Message::RelayItems { items, more } => {
                write_items(&mut out, items);
                out.push(u8::from(*more));
            }
            Message::RelayAck { proof, hashes } => {
                proof.encode(&mut out);
                write_vec(&mut out, hashes);
            }
        }
        out
    }

    fn decode(command: u8, payload: &[u8], protocol: u32) -> Result<Message, WireError> {
        let mut r = Reader::new(payload);
        let msg = match command {
            1 => {
                let protocol = r.u32()?;
                let height = r.u64()?;
                let nonce = r.u64()?;
                let (client, chat) = match r.u8()? {
                    0 => (false, false),
                    1 => (true, false),
                    2 => (true, true),
                    _ => return Err(DecodeError::Invalid("client role").into()),
                };
                Message::Version {
                    protocol,
                    height,
                    nonce,
                    client,
                    chat,
                }
            }
            2 => Message::Verack,
            3 => Message::GetBlocks(r.vec(MAX_LOCATOR)?),
            4 => Message::Inv(r.vec(MAX_INV)?),
            5 => Message::GetData(r.vec(MAX_INV)?),
            6 => Message::Block(Box::new(Block::decode(&mut r)?)),
            7 => Message::Tx(Box::new(Tx::decode(&mut r)?)),
            8 => Message::Ping(r.u64()?),
            9 => Message::Pong(r.u64()?),
            10 => Message::Vote(Box::new(Vote::decode(&mut r)?)),
            11 => Message::GetHeaders(r.vec(MAX_LOCATOR)?),
            12 => Message::Headers(r.vec(MAX_HEADERS)?),
            13 => Message::GetFilters {
                start: r.u64()?,
                count: r.u32()?,
            },
            14 => Message::Filters {
                start: r.u64()?,
                filters: r.vec(MAX_FILTERS)?,
            },
            15 => Message::GetVotes(Hash256::decode(&mut r)?),
            16 => Message::Votes {
                block: Hash256::decode(&mut r)?,
                votes: r.vec(MAX_VOTES)?,
                tail: TailProof::decode(&mut r)?,
                // One encoding per message: a flag other than 0 or 1 is
                // malformed.
                parent_cancelled: read_flag(&mut r)?,
            },
            17 => Message::GetMempool,
            18 => Message::MempoolTxids(r.vec(MAX_MEMPOOL_IDS)?),
            19 => Message::GetTxs(r.vec(MAX_INV)?),
            20 => Message::GetChainStats,
            21 => Message::ChainStats(ChainStats::decode(&mut r)?),
            22 => Message::GetRelayTerms,
            23 => Message::RelayTerms(if read_flag(&mut r)? {
                Some(RelayTerms::decode(&mut r)?)
            } else {
                None
            }),
            24 => Message::RelayPost {
                relay_id: r.array()?,
                envelope: r.bytes(MAX_RELAY_ENVELOPE)?,
                nonce: r.u64()?,
            },
            25 => Message::RelayPosted {
                relay_id: r.array()?,
                envelope_hash: r.array()?,
                result: PostResult::decode(&mut r)?,
            },
            26 => Message::RelayFetch {
                proofs: r.vec(MAX_FETCH_MAILBOXES)?,
                after: r.u64()?,
            },
            27 => {
                let items: Vec<RelayItem> = r.vec(MAX_ITEMS)?;
                // No relay sends more than this in one reply (an item is
                // far smaller): a larger one is refused, not held.
                let bytes: usize = items.iter().map(|i| i.envelope.len()).sum();
                if bytes > MAX_ITEMS_BYTES {
                    return Err(WireError::Decode(DecodeError::Invalid("reply too large")));
                }
                Message::RelayItems {
                    items,
                    more: read_flag(&mut r)?,
                }
            }
            28 => Message::RelayAck {
                proof: MailboxProof::decode(&mut r)?,
                hashes: r.vec(MAX_ACK)?,
            },
            29 => Message::GetStakeDiff {
                period_start: Hash256::decode(&mut r)?,
                page: r.u32()?,
            },
            30 => {
                let (period_start, page, last) =
                    (Hash256::decode(&mut r)?, r.u32()?, read_flag(&mut r)?);
                let ffg = Hash256::decode(&mut r)?;
                // The count is capped before allocating; the page's size by
                // the payload limit, checked before any of it was read.
                let entries: Vec<StakeDiffEntry> = r.vec(MAX_STAKE_DIFF_ENTRIES)?;
                let bytes = entries.iter().map(|e| e.to_bytes().len()).sum::<usize>();
                if bytes > MAX_STAKE_PAGE_BYTES {
                    return Err(WireError::Decode(DecodeError::Invalid("page too large")));
                }
                Message::StakeDiff {
                    period_start,
                    page,
                    last,
                    ffg,
                    entries,
                }
            }
            31 => Message::GetStakeSet {
                root: Hash256::decode(&mut r)?,
                page: r.u32()?,
            },
            32 => {
                let (root, page, last) = (Hash256::decode(&mut r)?, r.u32()?, read_flag(&mut r)?);
                let drawn: Vec<Stake> = r.vec(MAX_STAKE_SET_ENTRIES)?;
                let rest: Vec<Stake> = r.vec(MAX_STAKE_SET_ENTRIES - drawn.len())?;
                Message::StakeSet {
                    root,
                    page,
                    last,
                    drawn,
                    rest,
                    registry: RegistryPart::decode(&mut r)?,
                    finality: Box::new(FinalityPart::decode(&mut r)?),
                }
            }
            33 => Message::GetHeadersBare {
                id: r.u32()?,
                locator: r.vec(MAX_LOCATOR)?,
            },
            34 if protocol < PROOF_BOUND_ID_PROTOCOL => {
                let id = r.u32()?;
                let plain: Vec<BlockHeader> = r.vec(MAX_HEADERS)?;
                // A protocol-29 peer can't name a format-5 block (its id
                // needs the digest): one in its answer is malformed.
                if plain.iter().any(BlockHeader::has_proof_bound_id) {
                    return Err(DecodeError::Invalid("a format-5 header from protocol 29").into());
                }
                Message::HeadersBare {
                    id,
                    headers: plain
                        .into_iter()
                        .map(|header| DigestedHeader {
                            header,
                            // A format-4 id ignores it (ADR 0114).
                            proof_digest: Hash256::ZERO,
                        })
                        .collect(),
                }
            }
            34 => Message::HeadersBare {
                id: r.u32()?,
                headers: r.vec(MAX_HEADERS)?,
            },
            35 => Message::GetHeadersProven {
                id: r.u32()?,
                locator: r.vec(MAX_LOCATOR)?,
            },
            36 => Message::HeadersProven {
                id: r.u32()?,
                headers: r.vec(MAX_HEADERS)?,
            },
            37 => Message::Justified {
                tip: Hash256::decode(&mut r)?,
                epoch: r.u64()?,
            },
            38 => Message::Attestation(Box::new(RelayedAttestation {
                attestation: keystead_consensus::ffg::Attestation::decode(&mut r)?,
                key: r.array()?,
            })),
            41 => Message::Evidence(Box::new(keystead_consensus::ffg::Evidence::decode(&mut r)?)),
            44 => Message::GetAddr,
            45 => Message::Addr(r.vec(MAX_ADDRS)?),
            46 => {
                let port = r.take(2)?;
                Message::Listening(u16::from_be_bytes([port[0], port[1]]))
            }
            47 => Message::Stats {
                day_id: r.array()?,
                release: r.bytes(MAX_RELEASE_LEN)?,
            },
            48 => {
                let port = r.take(2)?;
                Message::CheckReach(u16::from_be_bytes([port[0], port[1]]))
            }
            49 => Message::Reach(read_flag(&mut r)?),
            42 => Message::GetStakeSetIndex {
                root: Hash256::decode(&mut r)?,
            },
            43 => Message::StakeSetIndex {
                root: Hash256::decode(&mut r)?,
                index: match read_flag(&mut r)? {
                    true => Some(Box::new(SetIndex::decode(&mut r)?)),
                    false => None,
                },
            },
            39 => Message::GetFinalityData(Hash256::decode(&mut r)?),
            40 => Message::FinalityData {
                block: Hash256::decode(&mut r)?,
                attestations: r.vec(keystead_consensus::ffg::MAX_ATTESTATIONS)?,
                evidence: r.vec(keystead_consensus::ffg::MAX_EVIDENCE)?,
            },
            other => return Err(WireError::UnknownCommand(other)),
        };
        r.finish()?;
        Ok(msg)
    }

    /// The payload's size in bytes: what sending it costs a serving node.
    pub fn payload_len(&self) -> usize {
        self.payload().len()
    }

    pub fn write_to(&self, w: &mut impl Write, magic: [u8; 4]) -> Result<(), WireError> {
        self.write_for(w, magic, PROTOCOL_VERSION)
    }

    /// [`Self::write_to`] for a peer speaking `protocol`.
    pub fn write_for(
        &self,
        w: &mut impl Write,
        magic: [u8; 4],
        protocol: u32,
    ) -> Result<(), WireError> {
        w.write_all(&self.frame_for(magic, protocol)?)?;
        Ok(())
    }

    /// The whole frame (header and payload) as it goes on the wire: what a
    /// node queues for a peer's writer to send. For a peer on
    /// [`PROTOCOL_VERSION`]; [`Self::frame_for`] for any other.
    pub fn frame(&self, magic: [u8; 4]) -> Result<Vec<u8>, WireError> {
        self.frame_for(magic, PROTOCOL_VERSION)
    }

    /// [`Self::frame`] as a peer speaking `protocol` reads it. Fails for
    /// what that protocol can't carry: a format-5 header in a
    /// `HeadersBare` to a protocol-29 peer.
    pub fn frame_for(&self, magic: [u8; 4], protocol: u32) -> Result<Vec<u8>, WireError> {
        if let Message::HeadersBare { headers, .. } = self {
            if protocol < PROOF_BOUND_ID_PROTOCOL
                && headers.iter().any(|h| h.header.has_proof_bound_id())
            {
                return Err(WireError::Unsendable("a format-5 header", protocol));
            }
        }
        let payload = self.payload_for(protocol);
        if payload.len() > max_payload(self.command()) {
            return Err(WireError::TooLarge(payload.len()));
        }
        let mut frame = Vec::with_capacity(13 + payload.len());
        frame.extend_from_slice(&magic);
        frame.push(self.command());
        // Fits: every payload cap is far below u32::MAX.
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&Hash256::sha256d(&payload).0[..4]);
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    pub fn read_from(r: &mut impl Read, magic: [u8; 4]) -> Result<Message, WireError> {
        Self::read_limited(r, magic, MAX_HEADERS_BYTES)
    }

    /// [`Self::read_from`] from a peer speaking `protocol`.
    pub fn read_from_peer(
        r: &mut impl Read,
        magic: [u8; 4],
        protocol: u32,
    ) -> Result<Message, WireError> {
        Self::read_limited_for(r, magic, MAX_HEADERS_BYTES, protocol)
    }

    /// Like [`Message::read_from`] with a tighter payload cap, for points in
    /// the protocol where only small messages are legitimate.
    pub fn read_limited(
        r: &mut impl Read,
        magic: [u8; 4],
        max_payload: usize,
    ) -> Result<Message, WireError> {
        Self::read_limited_for(r, magic, max_payload, PROTOCOL_VERSION)
    }

    /// [`Self::read_limited`] from a peer speaking `protocol`.
    pub fn read_limited_for(
        r: &mut impl Read,
        magic: [u8; 4],
        max_payload: usize,
        protocol: u32,
    ) -> Result<Message, WireError> {
        let mut head = [0u8; 13];
        r.read_exact(&mut head)?;
        if head[..4] != magic {
            return Err(WireError::BadMagic);
        }
        let command = head[4];
        let len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]) as usize;
        if len > max_payload.min(self::max_payload(command)) {
            return Err(WireError::TooLarge(len));
        }
        // Grown as the bytes arrive (pentest F-16): a peer claiming a 4 MB
        // payload and sending none makes us hold only what it sent, not
        // the 4 MB it claimed.
        let mut payload = Vec::with_capacity(len.min(INITIAL_PAYLOAD_BUFFER));
        Read::take(&mut *r, len as u64).read_to_end(&mut payload)?;
        if payload.len() != len {
            return Err(WireError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        if Hash256::sha256d(&payload).0[..4] != head[9..13] {
            return Err(WireError::BadChecksum);
        }
        Message::decode(command, &payload, protocol)
    }
}

/// What [`Message::read_limited`] reserves for a payload before any of it
/// has arrived; the buffer grows from there as bytes come in.
const INITIAL_PAYLOAD_BUFFER: usize = 64 * 1024;

/// The largest payload a message of `command` may have: a block with its
/// proof, a `Headers` or `HeadersProven` reply (headers with their proofs,
/// up to 101 KB each), or [`MAX_PAYLOAD`] for everything else. Checked
/// before the payload is read.
pub fn max_payload(command: u8) -> usize {
    match command {
        6 => MAX_BLOCK_PAYLOAD,
        12 | 36 => MAX_HEADERS_BYTES,
        _ => MAX_PAYLOAD,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC: [u8; 4] = *b"KSTR";

    /// Pentest F-16: a frame claiming a large payload that never comes
    /// makes the reader ask for small pieces as they arrive, never a
    /// buffer the size of the claim (which `vec![0; len]` handed to
    /// `read_exact` did at once).
    #[test]
    fn a_claimed_payload_is_read_as_it_arrives_not_reserved_up_front() {
        struct Spy {
            data: Vec<u8>,
            at: usize,
            largest_ask: usize,
        }
        impl Read for Spy {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.largest_ask = self.largest_ask.max(buf.len());
                let n = buf.len().min(self.data.len() - self.at);
                buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
                self.at += n;
                Ok(n)
            }
        }
        let claimed = MAX_HEADERS_BYTES;
        let mut data = MAGIC.to_vec();
        data.push(12);
        data.extend_from_slice(&(claimed as u32).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&[7; 10]);
        let mut spy = Spy {
            data,
            at: 0,
            largest_ask: 0,
        };
        let result = Message::read_from(&mut spy, MAGIC);
        assert!(
            matches!(&result, Err(WireError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof),
            "{result:?}"
        );
        assert!(
            spy.largest_ask <= INITIAL_PAYLOAD_BUFFER,
            "asked for {} bytes at once",
            spy.largest_ask
        );
        // A whole frame still reads as before.
        let mut frame = Vec::new();
        Message::Ping(7).write_to(&mut frame, MAGIC).unwrap();
        assert_eq!(frame, Message::Ping(7).frame(MAGIC).unwrap());
        assert_eq!(
            Message::read_from(&mut frame.as_slice(), MAGIC).unwrap(),
            Message::Ping(7)
        );
    }

    fn vote_data(target: u64) -> keystead_consensus::ffg::VoteData {
        keystead_consensus::ffg::VoteData {
            slot_height: target * 20 + 2,
            source_epoch: 1,
            source_hash: Hash256::sha256(b"s"),
            target_epoch: target,
            target_hash: Hash256::sha256(b"t"),
        }
    }

    fn frame(msg: &Message) -> Vec<u8> {
        let mut buf = Vec::new();
        msg.write_to(&mut buf, MAGIC).unwrap();
        buf
    }

    #[test]
    fn round_trips() {
        let h = Hash256::sha256(b"x");
        for msg in [
            Message::Version {
                protocol: 1,
                height: 7,
                nonce: 99,
                client: false,
                chat: false,
            },
            Message::Version {
                protocol: 1,
                height: 0,
                nonce: 99,
                client: true,
                chat: false,
            },
            Message::Version {
                protocol: 1,
                height: 0,
                nonce: 98,
                client: true,
                chat: true,
            },
            Message::Verack,
            Message::GetBlocks(vec![h, Hash256::ZERO]),
            Message::Inv(vec![h]),
            Message::Justified { tip: h, epoch: 9 },
            Message::GetFinalityData(h),
            Message::Attestation(Box::new(RelayedAttestation {
                attestation: keystead_consensus::ffg::Attestation {
                    committee: 3,
                    data: vote_data(4),
                    bits: vec![0, 4],
                    sig: [7; 96],
                },
                key: [9; 48],
            })),
            Message::Evidence(Box::new(keystead_consensus::ffg::Evidence {
                first: keystead_consensus::ffg::IndexedVote {
                    keys: vec![[1; 48], [2; 48]],
                    data: vote_data(4),
                    sig: [3; 96],
                },
                second: keystead_consensus::ffg::IndexedVote {
                    keys: vec![[2; 48]],
                    data: vote_data(5),
                    sig: [4; 96],
                },
                pops: Vec::new(),
            })),
            Message::FinalityData {
                block: h,
                attestations: Vec::new(),
                evidence: Vec::new(),
            },
            Message::GetData(vec![]),
            Message::Ping(5),
            Message::Pong(5),
            // Light-wallet messages (ADR 0034).
            Message::GetHeaders(vec![h]),
            Message::GetHeadersBare {
                id: 7,
                locator: vec![h, h],
            },
            Message::HeadersBare {
                id: u32::MAX,
                headers: vec![keystead_consensus::Network::Regtest
                    .params()
                    .genesis_block()
                    .digested_header()],
            },
            Message::GetHeadersProven {
                id: 9,
                locator: vec![h],
            },
            Message::HeadersProven {
                id: 9,
                headers: vec![ProvenHeader {
                    proof: keystead_consensus::block::PowProof::Native,
                    header: keystead_consensus::Network::Regtest
                        .params()
                        .genesis_block()
                        .header,
                }],
            },
            Message::Headers(vec![ProvenHeader {
                proof: keystead_consensus::block::PowProof::Native,
                header: keystead_consensus::BlockHeader {
                    version: 2,
                    prev_hash: h,
                    merkle_root: h,
                    filter_root: h,
                    reserved: Hash256::ZERO,
                    stake_root: Hash256::ZERO,
                    algo: 0,
                    extra: Hash256::ZERO,
                    time: 9,
                    bits: 0x207fffff,
                    nonce: 3,
                },
            }]),
            Message::GetFilters {
                start: 4,
                count: 10,
            },
            Message::Filters {
                start: 4,
                filters: vec![FilterEntry {
                    block: h,
                    filter: BlockFilter::build(&h, &[b"item".to_vec()].into_iter().collect()),
                }],
            },
            Message::GetVotes(h),
            Message::Votes {
                block: h,
                votes: vec![],
                tail: TailProof {
                    changes: keystead_consensus::block::StakeChanges {
                        spent: vec![keystead_consensus::OutPoint { txid: h, vout: 1 }],
                        created: vec![],
                        records: vec![h],
                    },
                    extensions_leaf: Some(h),
                    attestations_leaf: keystead_consensus::ffg::attestations_leaf(&[]),
                    evidence_leaf: keystead_consensus::ffg::evidence_leaf(&[]),
                    proof: vec![h, Hash256::ZERO],
                    leaves: 3,
                },
                parent_cancelled: true,
            },
            Message::GetStakeDiff {
                period_start: h,
                page: 2,
            },
            Message::StakeDiff {
                period_start: h,
                page: 0,
                last: true,
                ffg: Hash256([9; 32]),
                entries: vec![StakeDiffEntry {
                    height: 7,
                    tx: keystead_consensus::Tx {
                        version: 2,
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        lock_time: 0,
                        extensions: Vec::new(),
                    },
                    index: 1,
                    branch: vec![h],
                }],
            },
            Message::GetStakeSet { root: h, page: 0 },
            Message::StakeSet {
                root: h,
                page: 1,
                last: false,
                drawn: vec![Stake {
                    outpoint: keystead_consensus::OutPoint { txid: h, vout: 0 },
                    amount: keystead_common::Amount::from_units(10),
                    lock: keystead_consensus::LockHash([1; 32]),
                    vote_key: [2; 33],
                    reward_lock: keystead_consensus::LockHash([3; 32]),
                    height: 4,
                    voter_key: [2; 33],
                    commission: 0,
                    node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
                    ffg_key: [1; 48],
                    deposit_sig: [2; 96],
                }],
                rest: vec![],
                registry: RegistryPart {
                    nodes: vec![],
                    entries: vec![Keyed(
                        keystead_consensus::OutPoint { txid: h, vout: 1 },
                        MapEntry::default(),
                    )],
                    tombs: vec![Keyed([2; 33], 3)],
                },
                finality: Box::new(FinalityPart {
                    lists: keystead_consensus::ffg_state::FfgLists {
                        validators: vec![keystead_consensus::ffg_state::ValidatorCodec(
                            keystead_consensus::ffg_state::Validator {
                                key: [4; 48],
                                score: 1,
                                flags: 2,
                                dormant_count: 3,
                                wait: 4,
                            },
                        )],
                        banned: vec![[5; 48]],
                        ..Default::default()
                    },
                }),
            },
            Message::GetStakeSetIndex { root: h },
            Message::StakeSetIndex {
                root: h,
                index: None,
            },
            Message::GetAddr,
            Message::Addr(vec![
                NetAddr {
                    addr: "192.0.2.7:29333".parse().unwrap(),
                    seen: 1_800_000_000,
                },
                NetAddr {
                    addr: "[2001:db8::1]:29333".parse().unwrap(),
                    seen: 7,
                },
            ]),
            Message::Listening(29_333),
            Message::Stats {
                day_id: [7; 16],
                release: b"0.2.4".to_vec(),
            },
            Message::CheckReach(29_333),
            Message::Reach(true),
            Message::Reach(false),
            Message::StakeSetIndex {
                root: h,
                index: Some(Box::new(SetIndex {
                    preimage: StakeRoot::empty(),
                    drawn: vec![ChunkTop { hash: h, sum: 5 }],
                    rest: ChunkedList {
                        count: 1025,
                        chunks: vec![h, h],
                    },
                    registry: RegistryLists::default(),
                    ffg_head: FfgHead::default(),
                    ffg: FfgChunks::default(),
                })),
            },
            Message::GetMempool,
            Message::MempoolTxids(vec![h]),
            Message::GetTxs(vec![h]),
            Message::GetChainStats,
            Message::ChainStats(ChainStats {
                tip: h,
                height: 9,
                dev_fund_units: 1,
                lp_units: 2,
                staking_apr_basis_points: 3_500,
                voting_stake_units: 4,
                voting_active: true,
                supply: Some(Supply {
                    issued_units: 10,
                    staked_units: 5,
                }),
            }),
            Message::ChainStats(ChainStats {
                tip: h,
                height: 9,
                dev_fund_units: 1,
                lp_units: 2,
                staking_apr_basis_points: 0,
                voting_stake_units: 0,
                voting_active: false,
                supply: None,
            }),
            // Chat relay messages (ADR 0038).
            Message::GetRelayTerms,
            Message::RelayTerms(None),
            Message::RelayTerms(Some(relay::RelayTerms {
                salt: [9; 32],
                challenge: [8; 32],
                stamp_bits: 18,
                max_envelope: 21_504,
                retention_secs: 2_592_000,
            })),
            Message::RelayPost {
                relay_id: [1; 32],
                envelope: vec![5; 100],
                nonce: 77,
            },
            Message::RelayPosted {
                relay_id: [1; 32],
                envelope_hash: [2; 32],
                result: relay::PostResult::BadSize,
            },
            Message::RelayFetch {
                proofs: vec![
                    relay::MailboxProof {
                        public: [3; 32],
                        signature: [5; 64],
                    };
                    2
                ],
                after: 12,
            },
            Message::RelayItems {
                items: vec![relay::RelayItem {
                    relay_id: [1; 32],
                    seq: 13,
                    received_at: 1_000,
                    envelope: vec![6; 10],
                }],
                more: true,
            },
            Message::RelayItems {
                items: vec![],
                more: false,
            },
            Message::RelayAck {
                proof: relay::MailboxProof {
                    public: [3; 32],
                    signature: [5; 64],
                },
                hashes: vec![[2; 32]],
            },
        ] {
            let bytes = frame(&msg);
            assert_eq!(Message::read_from(&mut &bytes[..], MAGIC).unwrap(), msg);
        }
    }

    /// A raw frame with any payload, checksum and all.
    fn raw_frame(command: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.push(command);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&Hash256::sha256d(payload).0[..4]);
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn light_wallet_messages_refuse_oversized_and_malformed_payloads() {
        let too_many = |command: u8, max: usize, item: &dyn Fn(&mut Vec<u8>)| {
            let mut payload = Vec::new();
            keystead_common::codec::write_len(&mut payload, max + 1);
            for _ in 0..=max {
                item(&mut payload);
            }
            Message::read_from(&mut &raw_frame(command, &payload)[..], MAGIC)
        };
        let hash = |out: &mut Vec<u8>| out.extend_from_slice(&[0u8; 32]);
        for (command, max) in [(11, MAX_LOCATOR), (18, MAX_MEMPOOL_IDS), (19, MAX_INV)] {
            assert!(
                matches!(
                    too_many(command, max, &hash),
                    Err(WireError::Decode(DecodeError::TooLong { .. }))
                ),
                "command {command}"
            );
        }
        // More headers than a reply may hold.
        let header = |out: &mut Vec<u8>| {
            out.extend_from_slice(&[0u8; keystead_consensus::block::HEADER_SIZE]);
            out.push(0); // a native proof
        };
        assert!(matches!(
            too_many(12, MAX_HEADERS, &header),
            Err(WireError::Decode(DecodeError::TooLong { .. }))
        ));
        // Presync's messages (ADR 0074): an id, then the same caps.
        let with_id = |command: u8, max: usize, item: &dyn Fn(&mut Vec<u8>)| {
            let mut payload = 7u32.to_le_bytes().to_vec();
            keystead_common::codec::write_len(&mut payload, max + 1);
            for _ in 0..=max {
                item(&mut payload);
            }
            Message::read_from(&mut &raw_frame(command, &payload)[..], MAGIC)
        };
        let bare = |out: &mut Vec<u8>| {
            out.extend_from_slice(&[0u8; keystead_consensus::block::HEADER_SIZE]);
        };
        type Item<'a> = &'a dyn Fn(&mut Vec<u8>);
        let cases: [(u8, usize, Item); 4] = [
            (33, MAX_LOCATOR, &hash),
            (34, MAX_HEADERS, &bare),
            (35, MAX_LOCATOR, &hash),
            (36, MAX_HEADERS, &header),
        ];
        for (command, max, item) in cases {
            assert!(
                matches!(
                    with_id(command, max, item),
                    Err(WireError::Decode(DecodeError::TooLong { .. }))
                ),
                "command {command}"
            );
        }
        // A votes reply: a flag that is neither 0 nor 1, a proof longer
        // than any block needs, or a stake-change list over its cap is
        // malformed. The list's count is refused before anything is read.
        let votes_reply = |spent: usize, ext: u8, proof: usize, flag: u8| {
            let mut payload = vec![0u8; 32];
            keystead_common::codec::write_len(&mut payload, 0);
            keystead_common::codec::write_len(&mut payload, spent);
            keystead_common::codec::write_len(&mut payload, 0);
            // No record transactions (delegation §5).
            keystead_common::codec::write_len(&mut payload, 0);
            payload.push(ext);
            // The attestations and evidence leaves (finality.md §3).
            payload.extend_from_slice(&[0; 64]);
            keystead_common::codec::write_len(&mut payload, proof);
            payload.extend(std::iter::repeat_n(0u8, 32 * proof));
            payload.extend_from_slice(&3u32.to_le_bytes());
            payload.push(flag);
            Message::read_from(&mut &raw_frame(16, &payload)[..], MAGIC)
        };
        assert!(votes_reply(0, 0, 0, 0).is_ok() && votes_reply(0, 0, 0, 1).is_ok());
        for bad in [votes_reply(0, 0, 0, 2), votes_reply(0, 2, 0, 0)] {
            assert!(matches!(
                bad,
                Err(WireError::Decode(DecodeError::Invalid(_)))
            ));
        }
        for long in [
            votes_reply(0, 0, keystead_consensus::block::MAX_TAIL_PROOF + 1, 0),
            votes_reply(keystead_consensus::block::MAX_STAKE_CHANGES + 1, 0, 0, 0),
        ] {
            assert!(matches!(
                long,
                Err(WireError::Decode(DecodeError::TooLong { .. }))
            ));
        }
        // Stake pages: counts over their caps are refused before reading.
        let page_header = |payload: &mut Vec<u8>| {
            payload.extend_from_slice(&[0u8; 32]);
            payload.extend_from_slice(&0u32.to_le_bytes());
            payload.push(1);
        };
        let mut diff = Vec::new();
        page_header(&mut diff);
        // The finality-state field (protocol 20).
        diff.extend_from_slice(&[0u8; 32]);
        keystead_common::codec::write_len(&mut diff, MAX_STAKE_DIFF_ENTRIES + 1);
        assert!(matches!(
            Message::read_from(&mut &raw_frame(30, &diff)[..], MAGIC),
            Err(WireError::Decode(DecodeError::TooLong { .. }))
        ));
        let mut set = Vec::new();
        page_header(&mut set);
        keystead_common::codec::write_len(&mut set, 0);
        keystead_common::codec::write_len(&mut set, MAX_STAKE_SET_ENTRIES + 1);
        assert!(matches!(
            Message::read_from(&mut &raw_frame(32, &set)[..], MAGIC),
            Err(WireError::Decode(DecodeError::TooLong { .. }))
        ));
        // Trailing bytes after a request.
        let mut get_votes = vec![0u8; 33];
        get_votes[32] = 7;
        assert!(matches!(
            Message::read_from(&mut &raw_frame(15, &get_votes)[..], MAGIC),
            Err(WireError::Decode(DecodeError::TrailingBytes))
        ));
    }

    /// ADR 0096: `ChainStats`' supply part is all there or not at all.
    #[test]
    fn chain_stats_supply_is_a_whole_trailing_part() {
        let base = ChainStats {
            tip: Hash256([3; 32]),
            height: 7,
            dev_fund_units: 1,
            lp_units: 2,
            staking_apr_basis_points: 0,
            voting_stake_units: 0,
            voting_active: false,
            supply: None,
        };
        let with = ChainStats {
            supply: Some(Supply {
                issued_units: 100,
                staked_units: 40,
            }),
            ..base
        };
        let (old, new) = (base.to_bytes(), with.to_bytes());
        assert_eq!(new.len(), old.len() + 16);
        let read = |bytes: &[u8]| Message::read_from(&mut &raw_frame(21, bytes)[..], MAGIC);
        assert_eq!(read(&old).unwrap(), Message::ChainStats(base));
        assert_eq!(read(&new).unwrap(), Message::ChainStats(with));
        // Part of it, or more than it: malformed.
        assert!(matches!(
            read(&new[..old.len() + 8]),
            Err(WireError::Decode(DecodeError::UnexpectedEof))
        ));
        let mut longer = new.clone();
        longer.push(0);
        assert!(matches!(
            read(&longer),
            Err(WireError::Decode(DecodeError::TrailingBytes))
        ));
        assert_eq!(
            ChainStats {
                supply: Some(Supply {
                    issued_units: 1,
                    staked_units: 1
                }),
                ..base
            }
            .without_supply(),
            base
        );
    }

    #[test]
    fn relay_messages_refuse_oversized_and_malformed_payloads() {
        let read = |command: u8, payload: &[u8]| {
            Message::read_from(&mut &raw_frame(command, payload)[..], MAGIC)
        };
        let too_long = |result: Result<Message, WireError>| {
            matches!(result, Err(WireError::Decode(DecodeError::TooLong { .. })))
        };
        let invalid = |result: Result<Message, WireError>| {
            matches!(result, Err(WireError::Decode(DecodeError::Invalid(_))))
        };
        // Terms: a flag that is neither 0 nor 1.
        assert!(invalid(read(23, &[2])));
        // A post: an envelope one byte over the cap.
        let post = |size: usize| {
            let mut payload = vec![0u8; 32];
            keystead_common::codec::write_bytes(&mut payload, &vec![0u8; size]);
            payload.extend_from_slice(&0u64.to_le_bytes());
            read(24, &payload)
        };
        assert!(post(relay::MAX_RELAY_ENVELOPE).is_ok());
        assert!(too_long(post(relay::MAX_RELAY_ENVELOPE + 1)));
        // An answer with an unknown result.
        let mut posted = vec![0u8; 64];
        // (9 is `Refused`, a room post's answer.)
        posted.push(10);
        assert!(invalid(read(25, &posted)));
        // A fetch for more mailboxes than allowed.
        let fetch = |count: usize| {
            let mut payload = Vec::new();
            keystead_common::codec::write_len(&mut payload, count);
            payload.extend(std::iter::repeat_n(0u8, 96 * count));
            payload.extend_from_slice(&0u64.to_le_bytes());
            read(26, &payload)
        };
        assert!(fetch(relay::MAX_FETCH_MAILBOXES).is_ok());
        assert!(too_long(fetch(relay::MAX_FETCH_MAILBOXES + 1)));
        // Items: a bad "more" flag, and an item with an oversized envelope.
        let mut items = Vec::new();
        keystead_common::codec::write_len(&mut items, 0);
        items.push(2);
        assert!(invalid(read(27, &items)));
        let mut items = Vec::new();
        keystead_common::codec::write_len(&mut items, 1);
        items.extend_from_slice(&[0u8; 48]);
        keystead_common::codec::write_len(&mut items, relay::MAX_RELAY_ENVELOPE + 1);
        assert!(too_long(read(27, &items)));
        // Items adding up to more than a reply may hold.
        let mut items = Vec::new();
        let count = relay::MAX_ITEMS_BYTES / relay::MAX_RELAY_ENVELOPE + 1;
        keystead_common::codec::write_len(&mut items, count);
        for _ in 0..count {
            items.extend_from_slice(&[0u8; 48]);
            keystead_common::codec::write_bytes(&mut items, &vec![0u8; relay::MAX_RELAY_ENVELOPE]);
        }
        items.push(0);
        assert!(invalid(read(27, &items)));
        // An acknowledgement for too many envelopes.
        let mut ack = vec![0u8; 96];
        keystead_common::codec::write_len(&mut ack, relay::MAX_ACK + 1);
        ack.extend(std::iter::repeat_n(0u8, 32 * (relay::MAX_ACK + 1)));
        assert!(too_long(read(28, &ack)));
        // Trailing bytes after a terms request.
        assert!(matches!(
            read(22, &[0]),
            Err(WireError::Decode(DecodeError::TrailingBytes))
        ));
    }

    proptest::proptest! {
        /// Whatever a peer sends, under any command, reading it never
        /// panics: it is a message or an error.
        #[test]
        fn any_payload_under_any_command_is_read_without_panicking(
            command in 0u8..=31,
            payload in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..400),
        ) {
            let _ = Message::read_from(&mut &raw_frame(command, &payload)[..], MAGIC);
        }
    }

    #[test]
    fn each_command_has_its_own_payload_cap() {
        // A frame claiming `len` bytes for `command`: refused (or not) from
        // the frame head alone, before the payload is read.
        let claim = |command: u8, len: usize| {
            let mut bytes = MAGIC.to_vec();
            bytes.push(command);
            bytes.extend_from_slice(&(len as u32).to_le_bytes());
            bytes.extend_from_slice(&[0; 4]);
            Message::read_from(&mut &bytes[..], MAGIC)
        };
        let too_large = |r: Result<Message, WireError>| matches!(r, Err(WireError::TooLarge(_)));
        // Headers with their proofs: up to 4,000,000 bytes (multi-algo §2).
        // Presync's answer with proofs has the same cap (merge-mined
        // headers are large).
        for command in [12, 36] {
            assert!(!too_large(claim(command, MAX_HEADERS_BYTES)), "{command}");
            assert!(
                too_large(claim(command, MAX_HEADERS_BYTES + 1)),
                "{command}"
            );
        }
        // A block with its proof: the proof doesn't count toward the
        // block's size, but does count here.
        assert_eq!(MAX_BLOCK_PAYLOAD, MAX_PAYLOAD + 101_000);
        assert!(!too_large(claim(6, MAX_BLOCK_PAYLOAD)));
        assert!(too_large(claim(6, MAX_BLOCK_PAYLOAD + 1)));
        // Everything else keeps the old cap.
        for command in [1, 4, 7, 10, 11, 13, 14, 33, 34, 35] {
            assert!(!too_large(claim(command, MAX_PAYLOAD)), "{command}");
            assert!(too_large(claim(command, MAX_PAYLOAD + 1)), "{command}");
        }
        // And a tighter cap still wins.
        let mut small = MAGIC.to_vec();
        small.push(12);
        small.extend_from_slice(&100u32.to_le_bytes());
        small.extend_from_slice(&[0; 4]);
        assert!(too_large(Message::read_limited(&mut &small[..], MAGIC, 64)));
    }

    #[test]
    fn rejects_hostile_frames() {
        let good = frame(&Message::Ping(5));

        let mut wrong_net = good.clone();
        wrong_net[0] ^= 1;
        assert!(matches!(
            Message::read_from(&mut &wrong_net[..], MAGIC),
            Err(WireError::BadMagic)
        ));

        // Claims a 4 GB payload: refused before allocating.
        let mut huge = good.clone();
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            Message::read_from(&mut &huge[..], MAGIC),
            Err(WireError::TooLarge(_))
        ));

        let mut corrupt = good.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(matches!(
            Message::read_from(&mut &corrupt[..], MAGIC),
            Err(WireError::BadChecksum)
        ));

        let mut unknown = good.clone();
        unknown[4] = 200;
        assert!(matches!(
            Message::read_from(&mut &unknown[..], MAGIC),
            Err(WireError::UnknownCommand(200))
        ));

        assert!(matches!(
            Message::read_from(&mut &good[..good.len() - 1], MAGIC),
            Err(WireError::Io(_))
        ));

        // An inventory list longer than the cap.
        let mut payload = Vec::new();
        write_vec(&mut payload, &vec![Hash256::ZERO; MAX_INV + 1]);
        let mut bytes = MAGIC.to_vec();
        bytes.push(4);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&Hash256::sha256d(&payload).0[..4]);
        bytes.extend_from_slice(&payload);
        assert!(matches!(
            Message::read_from(&mut &bytes[..], MAGIC),
            Err(WireError::Decode(DecodeError::TooLong { .. }))
        ));
    }

    /// A format-4 and a format-5 header, each with a nonzero proof digest.
    fn digested(format: u32) -> DigestedHeader {
        let mut header = keystead_consensus::Network::Regtest
            .params()
            .genesis_block()
            .header;
        header.version = (header.version & !0xff) | format;
        DigestedHeader {
            header,
            proof_digest: Hash256([7; 32]),
        }
    }

    /// A newer peer is spoken to at our protocol, never refused for being
    /// newer; only one older than the minimum is (2026-12-16: 0.2.0 refused
    /// 0.2.4's 31, splitting the testnet).
    #[test]
    fn a_newer_peer_is_spoken_to_at_ours_and_only_an_older_one_is_refused() {
        assert_eq!(negotiated_protocol(0), None);
        assert_eq!(negotiated_protocol(MIN_PROTOCOL_VERSION - 1), None);
        assert_eq!(
            negotiated_protocol(MIN_PROTOCOL_VERSION),
            Some(MIN_PROTOCOL_VERSION)
        );
        assert_eq!(
            negotiated_protocol(PROTOCOL_VERSION),
            Some(PROTOCOL_VERSION)
        );
        for newer in [PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 9, 0xffff, u32::MAX] {
            assert_eq!(
                negotiated_protocol(newer),
                Some(PROTOCOL_VERSION),
                "{newer}"
            );
        }
        // As a newer node's `Version` reaches us: marked in its nonce.
        let nonce = (NONCE_MARK << 48) | (u64::from(PROTOCOL_VERSION + 1) << 32) | 7;
        assert_eq!(
            negotiated_protocol(announced_protocol(VERSION_FIELD_PROTOCOL, nonce)),
            Some(PROTOCOL_VERSION)
        );
    }

    /// The upgrade from 29 (ADR 0114): our `Version` keeps 29 in its field,
    /// as 0.1.5 demands, and carries 30 in its nonce; a 0.1.5 nonce reads
    /// as 29; the handshake's prologue stays 29.
    #[test]
    fn a_version_announces_its_protocol_in_the_nonce_and_keeps_29_in_the_field() {
        assert_eq!(HANDSHAKE_PROTOCOL, 29);
        assert_eq!(VERSION_FIELD_PROTOCOL, MIN_PROTOCOL_VERSION);
        for random in [0, 1, u64::MAX, 0x1234_5678_9abc_def0] {
            let nonce = version_nonce(random);
            assert_eq!(nonce & 0xffff_ffff, random & 0xffff_ffff);
            assert_eq!(
                announced_protocol(VERSION_FIELD_PROTOCOL, nonce),
                PROTOCOL_VERSION
            );
            // Another field value is taken as it stands.
            assert_eq!(announced_protocol(31, nonce), 31);
        }
        // 0.1.5's random nonces: 29, unless marked (about 2^-32).
        for nonce in [0, 7, u64::MAX, 0x4b50_0000_0000_0001, 0x4b50_001d_0000_0000] {
            assert_eq!(announced_protocol(29, nonce), 29, "{nonce:x}");
        }
        assert_eq!(announced_protocol(29, 0x4b50_001e_0000_0000), 30);
        // Round trip through the message.
        let v = Message::Version {
            protocol: VERSION_FIELD_PROTOCOL,
            height: 5,
            nonce: version_nonce(99),
            client: false,
            chat: false,
        };
        let frame = v.frame(MAGIC).unwrap();
        assert_eq!(Message::read_from(&mut &frame[..], MAGIC).unwrap(), v);
    }

    /// `HeadersBare` to and from a protocol-29 peer: plain format-4
    /// headers, exactly as 0.1.5 encoded them, read back with a zero
    /// digest (their ids unchanged); a format-5 header can't be sent that
    /// way, and one received that way is malformed. Protocol 30 keeps the
    /// digests. Both shapes fit their caps at [`MAX_HEADERS`].
    #[test]
    fn headers_bare_speaks_each_peers_protocol() {
        let old = digested(4);
        let new = digested(5);
        let msg = Message::HeadersBare {
            id: 3,
            headers: vec![old, old],
        };
        // As 0.1.5 wrote it: id, then a vector of plain headers.
        let mut legacy = Vec::new();
        3u32.encode(&mut legacy);
        write_vec(&mut legacy, &[old.header, old.header]);
        let frame = msg.frame_for(MAGIC, 29).unwrap();
        assert_eq!(frame, raw_frame(34, &legacy));
        let back = Message::read_from_peer(&mut &frame[..], MAGIC, 29).unwrap();
        let Message::HeadersBare { id, headers } = &back else {
            panic!("{back:?}");
        };
        assert_eq!(*id, 3);
        for h in headers {
            assert_eq!(h.proof_digest, Hash256::ZERO);
            assert_eq!(h.header, old.header);
            assert_eq!(h.id(), old.id(), "a format-4 id ignores the digest");
        }
        // A 30 peer's reading of the same bytes fails: different shapes.
        assert!(Message::read_from(&mut &frame[..], MAGIC).is_err());
        // And 30 to 30 keeps the digests.
        let frame30 = msg.frame(MAGIC).unwrap();
        assert_ne!(frame30, frame);
        assert_eq!(Message::read_from(&mut &frame30[..], MAGIC).unwrap(), msg);
        assert!(Message::read_from_peer(&mut &frame30[..], MAGIC, 29).is_err());

        // A format-5 header: not sendable to 29, malformed from it.
        let mixed = Message::HeadersBare {
            id: 4,
            headers: vec![old, new],
        };
        assert!(matches!(
            mixed.frame_for(MAGIC, 29),
            Err(WireError::Unsendable(_, 29))
        ));
        assert!(mixed.frame_for(MAGIC, 30).is_ok());
        let mut forged = Vec::new();
        4u32.encode(&mut forged);
        write_vec(&mut forged, &[old.header, new.header]);
        assert!(matches!(
            Message::read_from_peer(&mut &raw_frame(34, &forged)[..], MAGIC, 29),
            Err(WireError::Decode(DecodeError::Invalid(_)))
        ));
        // Other messages are the same either way.
        let ping = Message::Ping(9);
        assert_eq!(
            ping.frame_for(MAGIC, 29).unwrap(),
            ping.frame(MAGIC).unwrap()
        );

        // The caps: a full reply fits in either shape, one more doesn't.
        for protocol in [29, 30] {
            let full = Message::HeadersBare {
                id: 1,
                headers: vec![old; MAX_HEADERS],
            };
            let frame = full.frame_for(MAGIC, protocol).unwrap();
            assert!(frame.len() - 13 <= max_payload(34));
            assert_eq!(
                Message::read_from_peer(&mut &frame[..], MAGIC, protocol)
                    .unwrap()
                    .payload_len(),
                full.payload_len()
            );
            let mut over = Vec::new();
            1u32.encode(&mut over);
            if protocol == 29 {
                write_vec(&mut over, &vec![old.header; MAX_HEADERS + 1]);
            } else {
                write_vec(&mut over, &vec![old; MAX_HEADERS + 1]);
            }
            assert!(matches!(
                Message::read_from_peer(&mut &raw_frame(34, &over)[..], MAGIC, protocol),
                Err(WireError::Decode(DecodeError::TooLong { .. }))
            ));
        }
    }
}
