//! Service nodes and vote delegation (`docs/spec/delegation.md`, ADR 0075).
//!
//! A stake can hand its **voting** to a registered service node. Nothing
//! else changes: the stake's output stays in its owner's wallet, it stays its
//! own entry in the committee draw, and each of its paid votes still pays it,
//! with the node's commission split off. The record that delegates is signed
//! by the stake's `vote_key`, which can never move coins, so no record here
//! can authorise a spend.
//!
//! Records ride on ordinary transactions as extensions (types 2 and 3), and
//! take effect at the next epoch boundary ([`epoch_boundary`]), reaching
//! votes through the next snapshot fixed after it. State lives behind
//! [`DelegView`], so a node can keep it in its store with an overlay, as it
//! does the UTXO set; [`MemoryDeleg`] keeps it in memory.

use std::collections::{BTreeMap, BTreeSet};

use keystead_common::codec::write_bytes;
use keystead_common::{Amount, Decode, DecodeError, Encode, Hash256, Reader, COIN};
use secp256k1::ecdsa::Signature;
use secp256k1::{Message, PublicKey, SECP256K1};

use crate::chunks::{ChunkedList, ListTags};
use crate::params::Params;
use crate::stake::{epoch_of, epoch_start, Stake};
use crate::tx::{LockHash, OutPoint, Tx};
use crate::vote::{Snapshot, Vote, COMMITTEE_SIZE};

/// Transaction extension type of a [`NodeRecord`].
pub const NODE_RECORD: u32 = 2;
/// Transaction extension type of a [`DelegationRecord`].
pub const DELEGATION_RECORD: u32 = 3;
/// Most a node may take of a vote's net reward, in basis points (ADR 0016).
pub const MAX_COMMISSION: u16 = 1_000;
/// Longest network address a node may publish.
pub const MAX_ADDRESS_BYTES: usize = 64;
/// Most entries in one delegation record: 7 of 141 bytes fit the 1,024-byte
/// extension limit.
pub const MAX_ENTRIES: usize = 7;
/// Seats a node must have had in an epoch, none carried, to be degraded.
pub const DEGRADE_MIN_SEATS: u32 = 4;
/// Consecutive degraded epochs after which a node's delegations revert.
pub const DEGRADED_EPOCHS_TO_REVERT: u8 = 3;
/// Consecutive inactive epochs after which a node leaves the registry.
pub const INACTIVE_EPOCHS_TO_REMOVE: u8 = 3;
/// Epochs of grace after the minimum self-stake rises: the epoch it rises
/// in and two more (ADR 0057).
const GRACE_EXTRA_EPOCHS: u64 = 2;
/// Epochs a commission increase waits at least (ADR 0057).
const COMMISSION_DELAY_EPOCHS: u64 = 7;

const TAG_NODE_MSG: &str = "KSTD/sn-record/v1";
const TAG_DELEG_MSG: &str = "KSTD/delegate/v1";
const TAG_NODE_LEAF: &str = "KSTD/sn-node/v1";
const TAG_REGISTRY: &str = "KSTD/sn-registry/v2";
/// The registry's three lists, each committed in chunks so a light client
/// checks each page as it arrives (ADR 0082): node leaf hashes in
/// node-key order, map entries in outpoint order, tombstones in node-key
/// order.
pub const NODES_TAGS: ListTags = ListTags {
    list: "KSTD/sn-nodes/v1",
    chunk: "KSTD/sn-nodes-chunk/v1",
};
pub const PENDING_TAGS: ListTags = ListTags {
    list: "KSTD/sn-pending/v2",
    chunk: "KSTD/sn-pending-chunk/v1",
};
pub const TOMBS_TAGS: ListTags = ListTags {
    list: "KSTD/sn-tombs/v2",
    chunk: "KSTD/sn-tombs-chunk/v1",
};
/// Version byte at the front of every node leaf, so a later hard fork can
/// change its contents cleanly.
const NODE_LEAF_VERSION: u8 = 0;

/// A service node's identity: its compressed public key.
pub type NodeKey = [u8; 33];
const NO_KEY: NodeKey = [0; 33];

/// Why a record is invalid.
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone, Copy)]
pub enum RecordError {
    #[error("a delegation or service-node record doesn't decode, or breaks a format rule")]
    Malformed,
    #[error("delegation and service-node records aren't allowed in a coinbase")]
    InCoinbase,
    #[error("delegation and service-node records aren't allowed before the delegation height")]
    NotYetActive,
    #[error("a record's expiry is past, or more than an epoch ahead")]
    Expired,
    #[error("a record's sequence number isn't the next one")]
    BadSequence,
    #[error("a record's signature is invalid")]
    BadSignature,
    #[error("the service node is already registered")]
    AlreadyRegistered,
    #[error("the service node isn't registered, or is retiring")]
    UnknownNode,
    #[error("the node's self-stake is below the minimum")]
    BelowMinimum,
    #[error("a delegation names a coin that isn't an unspent stake")]
    NotAStake,
    #[error("a stake can't be delegated to its own voting key")]
    SelfDelegation,
    #[error("the delegation would put the node over the concentration cap")]
    OverCap,
    #[error("delegation state overflowed")]
    Overflow,
}

/// What a [`NodeRecord`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeAction {
    Register,
    Update,
    Retire,
}

impl NodeAction {
    fn code(self) -> u8 {
        match self {
            NodeAction::Register => 0,
            NodeAction::Update => 1,
            NodeAction::Retire => 2,
        }
    }
}

/// Registers, updates or retires a service node; signed by its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRecord {
    pub action: NodeAction,
    pub node_key: NodeKey,
    pub seq: u32,
    pub expires: u32,
    pub reward_lock: LockHash,
    /// Basis points of each delegated vote's net reward.
    pub commission: u16,
    /// Opaque to consensus.
    pub services: u32,
    /// Opaque to consensus; at most [`MAX_ADDRESS_BYTES`].
    pub address: Vec<u8>,
    pub sig: [u8; 64],
}

/// One stake's delegation (or revocation), signed by its `vote_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegationEntry {
    pub stake: OutPoint,
    /// A node key, or all zero to revoke.
    pub target: NodeKey,
    pub seq: u32,
    pub expires: u32,
    pub sig: [u8; 64],
}

/// Up to [`MAX_ENTRIES`] delegations in one transaction extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationRecord {
    pub entries: Vec<DelegationEntry>,
}

/// A record carried by a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Node(NodeRecord),
    Delegation(DelegationRecord),
}

impl NodeRecord {
    /// Everything but the signature, as [`Self::digest`] covers it.
    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.action.code());
        self.node_key.encode(out);
        self.seq.encode(out);
        self.expires.encode(out);
        self.reward_lock.encode(out);
        out.extend_from_slice(&self.commission.to_le_bytes());
        self.services.encode(out);
        write_bytes(out, &self.address);
    }

    /// What the node key signs: the network, the transaction's first input
    /// (so the signature can't be moved to another transaction) and the
    /// record.
    pub fn digest(&self, magic: [u8; 4], anchor: &OutPoint) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 36 + 160);
        buf.extend_from_slice(&magic);
        anchor.encode(&mut buf);
        self.encode_body(&mut buf);
        Hash256::tagged(TAG_NODE_MSG, &buf)
    }
}

impl Encode for NodeRecord {
    fn encode(&self, out: &mut Vec<u8>) {
        self.encode_body(out);
        self.sig.encode(out);
    }
}

impl Decode for NodeRecord {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(NodeRecord {
            action: match r.u8()? {
                0 => NodeAction::Register,
                1 => NodeAction::Update,
                2 => NodeAction::Retire,
                _ => return Err(DecodeError::Invalid("unknown node record action")),
            },
            node_key: r.array()?,
            seq: r.u32()?,
            expires: r.u32()?,
            reward_lock: LockHash::decode(r)?,
            commission: u16::from_le_bytes(r.array()?),
            services: r.u32()?,
            address: r.bytes(MAX_ADDRESS_BYTES)?,
            sig: r.array()?,
        })
    }
}

impl DelegationEntry {
    /// What the stake's vote key signs.
    pub fn digest(&self, magic: [u8; 4], anchor: &OutPoint) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 36 + 36 + 33 + 8);
        buf.extend_from_slice(&magic);
        anchor.encode(&mut buf);
        self.stake.encode(&mut buf);
        self.target.encode(&mut buf);
        self.seq.encode(&mut buf);
        self.expires.encode(&mut buf);
        Hash256::tagged(TAG_DELEG_MSG, &buf)
    }

    pub fn is_revocation(&self) -> bool {
        self.target == NO_KEY
    }
}

impl Encode for DelegationEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.stake.encode(out);
        self.target.encode(out);
        self.seq.encode(out);
        self.expires.encode(out);
        self.sig.encode(out);
    }
}

impl Decode for DelegationEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(DelegationEntry {
            stake: OutPoint::decode(r)?,
            target: r.array()?,
            seq: r.u32()?,
            expires: r.u32()?,
            sig: r.array()?,
        })
    }
}

impl Encode for DelegationRecord {
    fn encode(&self, out: &mut Vec<u8>) {
        keystead_common::codec::write_vec(out, &self.entries);
    }
}

impl Decode for DelegationRecord {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(DelegationRecord {
            entries: r.vec(MAX_ENTRIES)?,
        })
    }
}

fn is_point(key: &NodeKey) -> bool {
    PublicKey::from_slice(key).is_ok()
}

fn verify(key: &NodeKey, digest: &Hash256, sig: &[u8; 64]) -> bool {
    let (Ok(key), Ok(sig)) = (PublicKey::from_slice(key), Signature::from_compact(sig)) else {
        return false;
    };
    // libsecp256k1 accepts only low-S signatures, as for votes.
    SECP256K1
        .verify_ecdsa(&Message::from_digest(digest.0), &sig, &key)
        .is_ok()
}

fn decode_exact<T: Decode>(data: &[u8]) -> Result<T, RecordError> {
    let mut r = Reader::new(data);
    let value = T::decode(&mut r).map_err(|_| RecordError::Malformed)?;
    r.finish().map_err(|_| RecordError::Malformed)?;
    Ok(value)
}

/// The records `tx` carries, checked against every context-free rule
/// (spec §2.1). Other extension types are left alone. A coinbase may carry
/// none.
pub fn tx_records(tx: &Tx) -> Result<Vec<Record>, RecordError> {
    let mut records = Vec::new();
    for extension in &tx.extensions {
        let record = match extension.kind {
            NODE_RECORD => Record::Node(decode_exact(&extension.data)?),
            DELEGATION_RECORD => Record::Delegation(decode_exact(&extension.data)?),
            _ => continue,
        };
        if tx.is_coinbase() {
            return Err(RecordError::InCoinbase);
        }
        check_form(&record)?;
        records.push(record);
    }
    Ok(records)
}

fn check_form(record: &Record) -> Result<(), RecordError> {
    match record {
        Record::Node(node) => {
            let retire_empty = node.reward_lock == LockHash([0; 32])
                && node.commission == 0
                && node.services == 0
                && node.address.is_empty();
            if !is_point(&node.node_key)
                || node.commission > MAX_COMMISSION
                || node.address.len() > MAX_ADDRESS_BYTES
                || (node.action == NodeAction::Retire && !retire_empty)
            {
                return Err(RecordError::Malformed);
            }
        }
        Record::Delegation(delegation) => {
            let entries = &delegation.entries;
            if entries.is_empty() || entries.len() > MAX_ENTRIES {
                return Err(RecordError::Malformed);
            }
            let mut stakes: Vec<OutPoint> = entries.iter().map(|e| e.stake).collect();
            stakes.sort_unstable();
            if stakes.windows(2).any(|w| w[0] == w[1])
                || entries
                    .iter()
                    .any(|e| !e.is_revocation() && !is_point(&e.target))
            {
                return Err(RecordError::Malformed);
            }
        }
    }
    Ok(())
}

/// Parameter changes waiting for the next boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFields {
    pub reward_lock: LockHash,
    pub services: u32,
    pub address: Vec<u8>,
}

/// A commission change and the boundary it applies from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingCommission {
    pub commission: u16,
    pub from: u64,
}

/// One registered service node (spec §3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeState {
    pub seq: u32,
    pub reward_lock: LockHash,
    pub commission: u16,
    pub services: u32,
    pub address: Vec<u8>,
    pub pending_fields: Option<PendingFields>,
    pub pending_commission: Option<PendingCommission>,
    /// Registered since the last boundary: can't be active yet.
    pub new: bool,
    pub retiring: bool,
    /// Active in the current epoch.
    pub active: bool,
    /// The minimum self-stake it last met.
    pub met_min: Amount,
    /// Last epoch of a grace period, while one runs.
    pub grace_until: Option<u64>,
    pub inactive_epochs: u8,
    /// This epoch's committee seats, and how many of them were carried.
    pub seats: u32,
    pub carried: u32,
    pub degraded: bool,
    pub degraded_epochs: u8,
}

impl NodeState {
    fn registered(record: &NodeRecord) -> Self {
        NodeState {
            seq: record.seq,
            reward_lock: record.reward_lock,
            commission: record.commission,
            services: record.services,
            address: record.address.clone(),
            pending_fields: None,
            pending_commission: None,
            new: true,
            retiring: false,
            active: false,
            met_min: Amount::ZERO,
            grace_until: None,
            inactive_epochs: 0,
            seats: 0,
            carried: 0,
            degraded: false,
            degraded_epochs: 0,
        }
    }
}

fn encode_flag(out: &mut Vec<u8>, flag: bool) {
    out.push(u8::from(flag));
}

fn decode_flag(r: &mut Reader<'_>) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError::Invalid("flag must be 0 or 1")),
    }
}

impl Encode for NodeState {
    fn encode(&self, out: &mut Vec<u8>) {
        self.seq.encode(out);
        self.reward_lock.encode(out);
        out.extend_from_slice(&self.commission.to_le_bytes());
        self.services.encode(out);
        write_bytes(out, &self.address);
        encode_flag(out, self.pending_fields.is_some());
        if let Some(p) = &self.pending_fields {
            p.reward_lock.encode(out);
            p.services.encode(out);
            write_bytes(out, &p.address);
        }
        encode_flag(out, self.pending_commission.is_some());
        if let Some(p) = &self.pending_commission {
            out.extend_from_slice(&p.commission.to_le_bytes());
            p.from.encode(out);
        }
        encode_flag(out, self.new);
        encode_flag(out, self.retiring);
        encode_flag(out, self.active);
        self.met_min.encode(out);
        encode_flag(out, self.grace_until.is_some());
        if let Some(g) = self.grace_until {
            g.encode(out);
        }
        out.push(self.inactive_epochs);
        self.seats.encode(out);
        self.carried.encode(out);
        encode_flag(out, self.degraded);
        out.push(self.degraded_epochs);
    }
}

impl Decode for NodeState {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(NodeState {
            seq: r.u32()?,
            reward_lock: LockHash::decode(r)?,
            commission: u16::from_le_bytes(r.array()?),
            services: r.u32()?,
            address: r.bytes(MAX_ADDRESS_BYTES)?,
            pending_fields: if decode_flag(r)? {
                Some(PendingFields {
                    reward_lock: LockHash::decode(r)?,
                    services: r.u32()?,
                    address: r.bytes(MAX_ADDRESS_BYTES)?,
                })
            } else {
                None
            },
            pending_commission: if decode_flag(r)? {
                Some(PendingCommission {
                    commission: u16::from_le_bytes(r.array()?),
                    from: r.u64()?,
                })
            } else {
                None
            },
            new: decode_flag(r)?,
            retiring: decode_flag(r)?,
            active: decode_flag(r)?,
            met_min: Amount::decode(r)?,
            grace_until: if decode_flag(r)? {
                Some(r.u64()?)
            } else {
                None
            },
            inactive_epochs: r.u8()?,
            seats: r.u32()?,
            carried: r.u32()?,
            degraded: decode_flag(r)?,
            degraded_epochs: r.u8()?,
        })
    }
}

/// A stake's pending change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    To(NodeKey),
    Revoke,
}

/// A stake's delegation state: kept while the stake is unspent, once it has
/// had a record, so its sequence number survives a revocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapEntry {
    pub seq: u32,
    pub current: Option<NodeKey>,
    pub pending: Option<Pending>,
}

impl Encode for MapEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.seq.encode(out);
        self.current.unwrap_or(NO_KEY).encode(out);
        let (flag, key) = match self.pending {
            None => (0u8, NO_KEY),
            Some(Pending::To(key)) => (1, key),
            Some(Pending::Revoke) => (2, NO_KEY),
        };
        out.push(flag);
        key.encode(out);
    }
}

impl Decode for MapEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let seq = r.u32()?;
        let current: NodeKey = r.array()?;
        let flag = r.u8()?;
        let key: NodeKey = r.array()?;
        let pending = match (flag, key == NO_KEY) {
            (0, true) => None,
            (1, false) => Some(Pending::To(key)),
            (2, true) => Some(Pending::Revoke),
            _ => return Err(DecodeError::Invalid("bad pending delegation")),
        };
        Ok(MapEntry {
            seq,
            current: (current != NO_KEY).then_some(current),
            pending,
        })
    }
}

/// What the current epoch needs from the last boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegMeta {
    /// The current epoch's minimum self-stake.
    pub min_self_stake: Amount,
    /// Nodes active in the current epoch.
    pub active_count: u32,
}

impl Default for DelegMeta {
    /// Before the first boundary: epoch 0's minimum (nothing minted yet,
    /// so the floor), and no active node.
    fn default() -> Self {
        DelegMeta {
            min_self_stake: min_self_stake(Amount::ZERO),
            active_count: 0,
        }
    }
}

impl Encode for DelegMeta {
    fn encode(&self, out: &mut Vec<u8>) {
        self.min_self_stake.encode(out);
        self.active_count.encode(out);
    }
}

impl Decode for DelegMeta {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(DelegMeta {
            min_self_stake: Amount::decode(r)?,
            active_count: r.u32()?,
        })
    }
}

/// Read and write access to the delegation state. `all_*` return every
/// item in key order.
pub trait DelegView {
    fn node(&self, key: &NodeKey) -> Option<NodeState>;
    fn set_node(&mut self, key: NodeKey, node: Option<NodeState>);
    fn entry(&self, stake: &OutPoint) -> Option<MapEntry>;
    fn set_entry(&mut self, stake: OutPoint, entry: Option<MapEntry>);
    fn tomb(&self, key: &NodeKey) -> Option<u32>;
    fn set_tomb(&mut self, key: NodeKey, seq: Option<u32>);
    fn meta(&self) -> DelegMeta;
    fn set_meta(&mut self, meta: DelegMeta);
    fn all_nodes(&self) -> Vec<(NodeKey, NodeState)>;
    fn all_entries(&self) -> Vec<(OutPoint, MapEntry)>;
    fn all_tombs(&self) -> Vec<(NodeKey, u32)>;
}

/// The delegation state in memory, in ordered maps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryDeleg {
    pub nodes: BTreeMap<NodeKey, NodeState>,
    pub entries: BTreeMap<OutPoint, MapEntry>,
    pub tombs: BTreeMap<NodeKey, u32>,
    pub meta: DelegMeta,
}

/// More nodes, entries or tombstones than can exist: one per stake at
/// most, and 21,000,000 KSTD at the 10 KSTD minimum is 2.1 million stakes.
/// Bounds what is read back.
const MAX_ITEMS: usize = 2_200_000;

/// A key and its value, as lists of the delegation state are encoded (in
/// the store's snapshots and on the wire).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyed<K, V>(pub K, pub V);

impl<K: Encode, V: Encode> Encode for Keyed<K, V> {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
    }
}

impl<K: Decode, V: Decode> Decode for Keyed<K, V> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Keyed(K::decode(r)?, V::decode(r)?))
    }
}

/// Reads back a list written in key order, refusing any other order (so
/// one state has one encoding).
fn ordered<K: Decode + Ord, V: Decode>(r: &mut Reader<'_>) -> Result<BTreeMap<K, V>, DecodeError> {
    let items: Vec<Keyed<K, V>> = r.vec(MAX_ITEMS)?;
    let mut map = BTreeMap::new();
    for Keyed(k, v) in items {
        if map.last_key_value().is_some_and(|(last, _)| *last >= k) {
            return Err(DecodeError::Invalid("delegation state out of order"));
        }
        map.insert(k, v);
    }
    Ok(map)
}

impl Encode for MemoryDeleg {
    fn encode(&self, out: &mut Vec<u8>) {
        let nodes: Vec<Keyed<NodeKey, NodeState>> = self
            .nodes
            .iter()
            .map(|(k, v)| Keyed(*k, v.clone()))
            .collect();
        keystead_common::codec::write_vec(out, &nodes);
        let entries: Vec<Keyed<OutPoint, MapEntry>> =
            self.entries.iter().map(|(k, v)| Keyed(*k, *v)).collect();
        keystead_common::codec::write_vec(out, &entries);
        let tombs: Vec<Keyed<NodeKey, u32>> =
            self.tombs.iter().map(|(k, v)| Keyed(*k, *v)).collect();
        keystead_common::codec::write_vec(out, &tombs);
        self.meta.encode(out);
    }
}

impl Decode for MemoryDeleg {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(MemoryDeleg {
            nodes: ordered(r)?,
            entries: ordered(r)?,
            tombs: ordered(r)?,
            meta: DelegMeta::decode(r)?,
        })
    }
}

fn put<K: Ord, V>(map: &mut BTreeMap<K, V>, key: K, value: Option<V>) {
    match value {
        Some(value) => map.insert(key, value),
        None => map.remove(&key),
    };
}

impl DelegView for MemoryDeleg {
    fn node(&self, key: &NodeKey) -> Option<NodeState> {
        self.nodes.get(key).cloned()
    }
    fn set_node(&mut self, key: NodeKey, node: Option<NodeState>) {
        put(&mut self.nodes, key, node);
    }
    fn entry(&self, stake: &OutPoint) -> Option<MapEntry> {
        self.entries.get(stake).copied()
    }
    fn set_entry(&mut self, stake: OutPoint, entry: Option<MapEntry>) {
        put(&mut self.entries, stake, entry);
    }
    fn tomb(&self, key: &NodeKey) -> Option<u32> {
        self.tombs.get(key).copied()
    }
    fn set_tomb(&mut self, key: NodeKey, seq: Option<u32>) {
        put(&mut self.tombs, key, seq);
    }
    fn meta(&self) -> DelegMeta {
        self.meta
    }
    fn set_meta(&mut self, meta: DelegMeta) {
        self.meta = meta;
    }
    fn all_nodes(&self) -> Vec<(NodeKey, NodeState)> {
        self.nodes.iter().map(|(k, v)| (*k, v.clone())).collect()
    }
    fn all_entries(&self) -> Vec<(OutPoint, MapEntry)> {
        self.entries.iter().map(|(k, v)| (*k, *v)).collect()
    }
    fn all_tombs(&self) -> Vec<(NodeKey, u32)> {
        self.tombs.iter().map(|(k, v)| (*k, *v)).collect()
    }
}

/// `clamp(minted × 5 / 10,000, 100 KSTD, 10,000 KSTD)` (ADR 0049).
pub fn min_self_stake(minted: Amount) -> Amount {
    let share = u128::from(minted.units()) * 5 / 10_000;
    let share = u64::try_from(share).unwrap_or(u64::MAX);
    Amount::from_units(share.clamp(100 * COIN, 10_000 * COIN))
}

/// The first epoch boundary at or after `height`.
fn boundary_at_or_after(height: u64, params: &Params) -> u64 {
    height
        .div_ceil(params.epoch_length)
        .saturating_mul(params.epoch_length)
}

/// The nodes a stake's entry counts toward: its current target and its
/// pending one, once each.
fn targets(entry: &MapEntry) -> impl Iterator<Item = NodeKey> {
    let pending = match entry.pending {
        Some(Pending::To(key)) if entry.current != Some(key) => Some(key),
        _ => None,
    };
    entry.current.into_iter().chain(pending)
}

/// Each node's self-stake and claimed weight (spec §2.2), indexed once per
/// block, so a record costs a lookup rather than a scan of every stake and
/// delegation (review H2). Kept in step as the block's transactions spend
/// and create stakes ([`Self::spent`], [`Self::created`]) and its records
/// change pending targets. Sums are below the 21M cap, far inside `u64`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Weights {
    /// Stakes under the key (their `vote_key`) whose current target is none.
    own: BTreeMap<NodeKey, u64>,
    /// Stakes whose current or pending target is the node.
    delegated: BTreeMap<NodeKey, u64>,
    /// While a trial runs ([`Self::begin`]): each sum's value before each
    /// change (`true` for `own`), so [`Self::rollback`] can undo the trial
    /// without a copy of every sum.
    journal: Option<Vec<(bool, NodeKey, u64)>>,
}

impl Weights {
    /// The weights of `stakes`, every unspent stake, under `view`'s
    /// delegations.
    pub fn new(view: &impl DelegView, stakes: &BTreeMap<OutPoint, Stake>) -> Self {
        let entries: BTreeMap<OutPoint, MapEntry> = view.all_entries().into_iter().collect();
        let mut weights = Weights::default();
        for stake in stakes.values() {
            let entry = entries.get(&stake.outpoint).copied().unwrap_or_default();
            weights.change(stake, &entry, true);
        }
        weights
    }

    fn change(&mut self, stake: &Stake, entry: &MapEntry, add: bool) {
        let amount = stake.amount.units();
        let apply = |map: &mut BTreeMap<NodeKey, u64>,
                     journal: &mut Option<Vec<(bool, NodeKey, u64)>>,
                     is_own: bool,
                     key: NodeKey| {
            let sum = map.entry(key).or_default();
            if let Some(journal) = journal {
                journal.push((is_own, key, *sum));
            }
            *sum = if add {
                sum.saturating_add(amount)
            } else {
                sum.saturating_sub(amount)
            };
        };
        if entry.current.is_none() {
            apply(&mut self.own, &mut self.journal, true, stake.vote_key);
        }
        for key in targets(entry) {
            apply(&mut self.delegated, &mut self.journal, false, key);
        }
    }

    /// Starts a trial: changes from here on can be undone.
    pub fn begin(&mut self) {
        self.journal = Some(Vec::new());
    }

    /// Keeps the trial's changes.
    pub fn commit(&mut self) {
        self.journal = None;
    }

    /// Undoes every change since [`Self::begin`].
    pub fn rollback(&mut self) {
        for (is_own, key, old) in self.journal.take().unwrap_or_default().into_iter().rev() {
            let map = if is_own {
                &mut self.own
            } else {
                &mut self.delegated
            };
            map.insert(key, old);
        }
    }

    /// A stake created in the block (it has no delegation yet).
    pub fn created(&mut self, stake: &Stake) {
        self.change(stake, &MapEntry::default(), true);
    }

    /// A stake spent in the block: call before its entry is removed.
    pub fn spent(&mut self, view: &impl DelegView, stake: &Stake) {
        let entry = view.entry(&stake.outpoint).unwrap_or_default();
        self.change(stake, &entry, false);
    }

    fn own(&self, key: &NodeKey) -> Amount {
        Amount::from_units(self.own.get(key).copied().unwrap_or(0))
    }

    fn claimed(&self, key: &NodeKey) -> Amount {
        let delegated = self.delegated.get(key).copied().unwrap_or(0);
        Amount::from_units(self.own(key).units().saturating_add(delegated))
    }
}

/// What a block's records are checked against, beyond the state.
pub struct RecordContext<'a> {
    pub params: &'a Params,
    /// Height of the block carrying the records.
    pub height: u64,
    /// The eligible total (before absence) of the snapshot governing the
    /// block's period: the concentration cap's base.
    pub eligible_total: Amount,
}

fn check_window(expires: u32, ctx: &RecordContext<'_>) -> Result<(), RecordError> {
    let expires = u64::from(expires);
    if ctx.height <= expires && expires <= ctx.height.saturating_add(ctx.params.epoch_length) {
        Ok(())
    } else {
        Err(RecordError::Expired)
    }
}

fn next_seq(last: u32) -> Result<u32, RecordError> {
    last.checked_add(1).ok_or(RecordError::Overflow)
}

/// Applies one transaction's records (spec §2.2), in order, to `view`.
/// `anchor` is the transaction's first input; `stakes` is every unspent
/// stake at this point (after the transaction itself), and `weights` their
/// [`Weights`], kept in step here. On error `view` and `weights` may be
/// partly changed and must be discarded.
pub fn apply_records(
    view: &mut impl DelegView,
    records: &[Record],
    anchor: &OutPoint,
    stakes: &BTreeMap<OutPoint, Stake>,
    weights: &mut Weights,
    ctx: &RecordContext<'_>,
) -> Result<(), RecordError> {
    if records.is_empty() {
        return Ok(());
    }
    if ctx.height < ctx.params.delegation_height {
        return Err(RecordError::NotYetActive);
    }
    for record in records {
        match record {
            Record::Node(node) => apply_node(view, node, anchor, weights, ctx)?,
            Record::Delegation(delegation) => {
                for entry in &delegation.entries {
                    apply_entry(view, entry, anchor, stakes, weights, ctx)?;
                }
            }
        }
    }
    Ok(())
}

fn apply_node(
    view: &mut impl DelegView,
    record: &NodeRecord,
    anchor: &OutPoint,
    weights: &Weights,
    ctx: &RecordContext<'_>,
) -> Result<(), RecordError> {
    check_window(record.expires, ctx)?;
    let key = record.node_key;
    let existing = view.node(&key);
    let last_seq = match (&existing, record.action) {
        (None, NodeAction::Register) => view.tomb(&key).unwrap_or(0),
        (Some(_), NodeAction::Register) => return Err(RecordError::AlreadyRegistered),
        (Some(node), _) if !node.retiring => node.seq,
        _ => return Err(RecordError::UnknownNode),
    };
    if record.seq != next_seq(last_seq)? {
        return Err(RecordError::BadSequence);
    }
    if !verify(&key, &record.digest(ctx.params.magic, anchor), &record.sig) {
        return Err(RecordError::BadSignature);
    }
    let node = match (existing, record.action) {
        (_, NodeAction::Register) => {
            if weights.own(&key) < view.meta().min_self_stake {
                return Err(RecordError::BelowMinimum);
            }
            NodeState::registered(record)
        }
        (Some(mut node), NodeAction::Update) => {
            let next = boundary_at_or_after(ctx.height.saturating_add(1), ctx.params);
            let from = if record.commission <= node.commission {
                next
            } else {
                // The first boundary at least the delay after the end of
                // the current epoch (ADR 0057).
                let end =
                    epoch_start(ctx.height, ctx.params).saturating_add(ctx.params.epoch_length);
                let delay = (COMMISSION_DELAY_EPOCHS.saturating_mul(ctx.params.epoch_length))
                    .max(ctx.params.unbonding_delay);
                boundary_at_or_after(end.saturating_add(delay), ctx.params)
            };
            node.pending_fields = Some(PendingFields {
                reward_lock: record.reward_lock,
                services: record.services,
                address: record.address.clone(),
            });
            node.pending_commission = Some(PendingCommission {
                commission: record.commission,
                from,
            });
            node.seq = record.seq;
            node
        }
        (Some(mut node), NodeAction::Retire) => {
            node.retiring = true;
            node.seq = record.seq;
            node
        }
        (None, _) => return Err(RecordError::UnknownNode),
    };
    view.set_node(key, Some(node));
    Ok(())
}

fn apply_entry(
    view: &mut impl DelegView,
    entry: &DelegationEntry,
    anchor: &OutPoint,
    stakes: &BTreeMap<OutPoint, Stake>,
    weights: &mut Weights,
    ctx: &RecordContext<'_>,
) -> Result<(), RecordError> {
    check_window(entry.expires, ctx)?;
    let stake = stakes.get(&entry.stake).ok_or(RecordError::NotAStake)?;
    let mut state = view.entry(&entry.stake).unwrap_or_default();
    if entry.seq != next_seq(state.seq)? {
        return Err(RecordError::BadSequence);
    }
    if !verify(
        &stake.vote_key,
        &entry.digest(ctx.params.magic, anchor),
        &entry.sig,
    ) {
        return Err(RecordError::BadSignature);
    }
    let before = state;
    state.seq = entry.seq;
    if entry.is_revocation() {
        state.pending = Some(Pending::Revoke);
    } else {
        if entry.target == stake.vote_key {
            return Err(RecordError::SelfDelegation);
        }
        if view.node(&entry.target).is_none_or(|n| n.retiring) {
            return Err(RecordError::UnknownNode);
        }
        state.pending = Some(Pending::To(entry.target));
    }
    weights.change(stake, &before, false);
    weights.change(stake, &state, true);
    view.set_entry(entry.stake, Some(state));
    if !entry.is_revocation()
        && weights.claimed(&entry.target)
            > concentration_cap(ctx.eligible_total, view.meta().active_count)
    {
        return Err(RecordError::OverCap);
    }
    Ok(())
}

/// The checks a transaction's records can fail without the stake set or
/// the weights (node policy: a relay refuses such a record before reading
/// every stake, review N2): the delegation height, each record's expiry,
/// sequence number and signature, the node it names, and for each entry
/// its stake's vote key (from `vote_key_of`). A record passing these can
/// still fail the minimum self-stake or the cap.
pub fn precheck_records(
    view: &impl DelegView,
    records: &[Record],
    anchor: &OutPoint,
    vote_key_of: impl Fn(&OutPoint) -> Option<NodeKey>,
    ctx: &RecordContext<'_>,
) -> Result<(), RecordError> {
    if records.is_empty() {
        return Ok(());
    }
    if ctx.height < ctx.params.delegation_height {
        return Err(RecordError::NotYetActive);
    }
    for record in records {
        match record {
            Record::Node(record) => {
                check_window(record.expires, ctx)?;
                let last_seq = match (view.node(&record.node_key), record.action) {
                    (None, NodeAction::Register) => view.tomb(&record.node_key).unwrap_or(0),
                    (Some(_), NodeAction::Register) => return Err(RecordError::AlreadyRegistered),
                    (Some(node), _) if !node.retiring => node.seq,
                    _ => return Err(RecordError::UnknownNode),
                };
                if record.seq != next_seq(last_seq)? {
                    return Err(RecordError::BadSequence);
                }
                if !verify(
                    &record.node_key,
                    &record.digest(ctx.params.magic, anchor),
                    &record.sig,
                ) {
                    return Err(RecordError::BadSignature);
                }
            }
            Record::Delegation(delegation) => {
                for entry in &delegation.entries {
                    check_window(entry.expires, ctx)?;
                    let vote_key = vote_key_of(&entry.stake).ok_or(RecordError::NotAStake)?;
                    let last_seq = view.entry(&entry.stake).unwrap_or_default().seq;
                    if entry.seq != next_seq(last_seq)? {
                        return Err(RecordError::BadSequence);
                    }
                    if !verify(
                        &vote_key,
                        &entry.digest(ctx.params.magic, anchor),
                        &entry.sig,
                    ) {
                        return Err(RecordError::BadSignature);
                    }
                    if !entry.is_revocation() {
                        if entry.target == vote_key {
                            return Err(RecordError::SelfDelegation);
                        }
                        if view.node(&entry.target).is_none_or(|n| n.retiring) {
                            return Err(RecordError::UnknownNode);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// `max(T × 5 / 100, T × 2 / max(1, A))`, each rounded down (ADR 0049).
pub fn concentration_cap(eligible_total: Amount, active: u32) -> Amount {
    let t = u128::from(eligible_total.units());
    let five_percent = t * 5 / 100;
    let by_count = t * 2 / u128::from(active.max(1));
    Amount::from_units(u64::try_from(five_percent.max(by_count)).unwrap_or(u64::MAX))
}

/// A stake was spent: its delegation ends with it.
pub fn stake_spent(view: &mut impl DelegView, stake: &OutPoint) {
    if view.entry(stake).is_some() {
        view.set_entry(*stake, None);
    }
}

/// Records one voted block's committee seats (spec §3.2): `voters` is the
/// block's snapshot, `seed` the voted block's
/// [`crate::vote::draw_seed`] (ADR 0114), `carried` the votes its child
/// carried. Call only for a block in force.
pub fn record_seats(
    view: &mut impl DelegView,
    voters: &Snapshot,
    seed: &crate::vote::DrawSeed,
    carried: &[Vote],
) {
    for member in voters.ranking(seed.as_hash(), COMMITTEE_SIZE) {
        let Some(mut node) = view.node(&member.voter_key) else {
            continue;
        };
        node.seats = node.seats.saturating_add(1);
        if carried.iter().any(|v| v.stake == member.outpoint) {
            node.carried = node.carried.saturating_add(1);
        }
        view.set_node(member.voter_key, Some(node));
    }
}

/// Clears, in one pass, every current delegation to one of `keys`, and with
/// `pending` every pending delegation to one of them too.
fn clear_delegations(view: &mut impl DelegView, keys: &BTreeSet<NodeKey>, pending: bool) {
    if keys.is_empty() {
        return;
    }
    for (stake, mut entry) in view.all_entries() {
        let mut changed = false;
        if entry.current.is_some_and(|k| keys.contains(&k)) {
            entry.current = None;
            changed = true;
        }
        if pending && matches!(entry.pending, Some(Pending::To(k)) if keys.contains(&k)) {
            entry.pending = None;
            changed = true;
        }
        if changed {
            view.set_entry(stake, Some(entry));
        }
    }
}

/// The epoch-boundary steps (spec §3), at the snapshot point of the epoch's
/// first block `height`: `stakes` is every unspent stake there, and
/// `minted` the chain's minted total there (before the block's coinbase).
pub fn epoch_boundary(
    view: &mut impl DelegView,
    stakes: &BTreeMap<OutPoint, Stake>,
    height: u64,
    minted: Amount,
    params: &Params,
) -> Result<(), RecordError> {
    debug_assert!(height.is_multiple_of(params.epoch_length));
    // 1. Judge the epoch just ended.
    for (key, mut node) in view.all_nodes() {
        if node.seats >= DEGRADE_MIN_SEATS && node.carried == 0 {
            node.degraded = true;
            node.degraded_epochs = node.degraded_epochs.saturating_add(1);
        } else if node.carried > 0 {
            node.degraded = false;
            node.degraded_epochs = 0;
        }
        node.seats = 0;
        node.carried = 0;
        view.set_node(key, Some(node));
    }
    // 2. Retiring nodes leave; last boundary's tombstones go.
    for (key, _) in view.all_tombs() {
        view.set_tomb(key, None);
    }
    let mut removed = BTreeSet::new();
    for (key, node) in view.all_nodes() {
        if node.retiring {
            view.set_node(key, None);
            view.set_tomb(key, Some(node.seq));
            removed.insert(key);
        }
    }
    clear_delegations(view, &removed, false);
    // 3. Delegations to a node degraded 3 epochs in a row revert, pending
    // ones too, so step 5 can't hand them straight back.
    let mut reverted = BTreeSet::new();
    for (key, mut node) in view.all_nodes() {
        if node.degraded_epochs >= DEGRADED_EPOCHS_TO_REVERT {
            node.degraded_epochs = 0;
            view.set_node(key, Some(node));
            reverted.insert(key);
        }
    }
    clear_delegations(view, &reverted, true);
    // 4. Pending updates whose time has come.
    for (key, mut node) in view.all_nodes() {
        let mut changed = false;
        if let Some(fields) = node.pending_fields.take() {
            node.reward_lock = fields.reward_lock;
            node.services = fields.services;
            node.address = fields.address;
            changed = true;
        }
        if let Some(pending) = node.pending_commission.filter(|p| p.from <= height) {
            node.commission = pending.commission;
            node.pending_commission = None;
            changed = true;
        }
        if changed {
            view.set_node(key, Some(node));
        }
    }
    // 5. Pending delegations and revocations, in outpoint order.
    for (stake, mut entry) in view.all_entries() {
        let Some(pending) = entry.pending.take() else {
            continue;
        };
        match pending {
            Pending::To(key) if view.node(&key).is_some() => entry.current = Some(key),
            Pending::To(_) => {}
            Pending::Revoke => entry.current = None,
        }
        view.set_entry(stake, Some(entry));
    }
    // 6. New nodes may be active from this epoch.
    for (key, mut node) in view.all_nodes() {
        if node.new {
            node.new = false;
            view.set_node(key, Some(node));
        }
    }
    // 7. Activity, from the self-stake the steps above left, all taken
    // before any node is removed here (a removal's freed stake counts from
    // the next boundary).
    let epoch = epoch_of(height, params);
    let minimum = min_self_stake(minted);
    let entries: BTreeMap<OutPoint, MapEntry> = view.all_entries().into_iter().collect();
    let mut eligible_own: BTreeMap<NodeKey, u64> = BTreeMap::new();
    for stake in stakes.values() {
        let undelegated = entries
            .get(&stake.outpoint)
            .is_none_or(|e| e.current.is_none());
        if undelegated && stake.is_eligible(height, params) {
            let sum = eligible_own.entry(stake.vote_key).or_default();
            *sum = sum
                .checked_add(stake.amount.units())
                .ok_or(RecordError::Overflow)?;
        }
    }
    let mut active_count = 0u32;
    let mut removed = BTreeSet::new();
    for (key, mut node) in view.all_nodes() {
        let own = Amount::from_units(eligible_own.get(&key).copied().unwrap_or(0));
        // Grace only when the minimum rose past a node that was active and
        // still holds what it last met (ADR 0057); never when its own stake
        // fell. It runs from the first such epoch through two more.
        let in_grace = node.active
            && own >= node.met_min
            && node
                .grace_until
                .unwrap_or(epoch.saturating_add(GRACE_EXTRA_EPOCHS))
                >= epoch;
        let active = if own >= minimum {
            node.met_min = minimum;
            node.grace_until = None;
            true
        } else if in_grace {
            node.grace_until
                .get_or_insert(epoch.saturating_add(GRACE_EXTRA_EPOCHS));
            true
        } else {
            node.grace_until = None;
            false
        };
        node.active = active;
        node.inactive_epochs = if active {
            0
        } else {
            node.inactive_epochs.saturating_add(1)
        };
        if node.inactive_epochs >= INACTIVE_EPOCHS_TO_REMOVE {
            view.set_node(key, None);
            view.set_tomb(key, Some(node.seq));
            removed.insert(key);
            continue;
        }
        active_count = active_count.saturating_add(u32::from(active));
        view.set_node(key, Some(node));
    }
    clear_delegations(view, &removed, false);
    view.set_meta(DelegMeta {
        min_self_stake: minimum,
        active_count,
    });
    Ok(())
}

/// Who votes for `stake`, and on what terms, in a snapshot fixed now
/// (spec §5): its node's key, commission (0 while degraded) and reward lock
/// if it is delegated to a node active and not retiring; else its own key.
pub fn with_voter(view: &impl DelegView, mut stake: Stake) -> Stake {
    stake.voter_key = stake.vote_key;
    stake.commission = 0;
    stake.node_reward_lock = LockHash([0; 32]);
    let Some(key) = view.entry(&stake.outpoint).and_then(|e| e.current) else {
        return stake;
    };
    if let Some(node) = view.node(&key).filter(|n| n.active && !n.retiring) {
        stake.voter_key = key;
        stake.commission = if node.degraded { 0 } else { node.commission };
        stake.node_reward_lock = node.reward_lock;
    }
    stake
}

/// A node's leaf hash: `Tagged("KSTD/sn-node/v1", version:u8 | node_key |
/// node …)`, the item the registry's node list commits.
pub fn node_leaf(key: &NodeKey, node: &NodeState) -> Hash256 {
    let mut leaf = vec![NODE_LEAF_VERSION];
    key.encode(&mut leaf);
    node.encode(&mut leaf);
    Hash256::tagged(TAG_NODE_LEAF, &leaf)
}

/// What the registry commitment commits: its three lists and the epoch's
/// figures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryLists {
    pub nodes: ChunkedList,
    pub pending: ChunkedList,
    pub tombs: ChunkedList,
    pub meta: DelegMeta,
}

impl RegistryLists {
    /// The registry commitment (spec §5): its hash and the number of
    /// nodes. `Tagged("KSTD/sn-registry/v2", nodes:32 | pending:32 |
    /// tombs:32 | min_self_stake:u64 | active_count:u32)`: the epoch's
    /// minimum and active count are set at its first block, so a light
    /// client starting mid-epoch reads them here rather than from a
    /// boundary it never saw.
    pub fn root(&self) -> (Hash256, u32) {
        let mut buf = Vec::with_capacity(3 * 32 + 12);
        self.nodes.hash(NODES_TAGS).encode(&mut buf);
        self.pending.hash(PENDING_TAGS).encode(&mut buf);
        self.tombs.hash(TOMBS_TAGS).encode(&mut buf);
        self.meta.encode(&mut buf);
        (Hash256::tagged(TAG_REGISTRY, &buf), self.nodes.count)
    }
}

impl Encode for RegistryLists {
    fn encode(&self, out: &mut Vec<u8>) {
        self.nodes.encode(out);
        self.pending.encode(out);
        self.tombs.encode(out);
        self.meta.encode(out);
    }
}

impl Decode for RegistryLists {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(RegistryLists {
            nodes: ChunkedList::decode(r)?,
            pending: ChunkedList::decode(r)?,
            tombs: ChunkedList::decode(r)?,
            meta: DelegMeta::decode(r)?,
        })
    }
}

/// The registry's lists, as [`registry_root`] commits them.
pub fn registry_lists(view: &impl DelegView) -> RegistryLists {
    RegistryLists {
        nodes: ChunkedList::of(
            NODES_TAGS,
            view.all_nodes().iter().map(|(k, n)| node_leaf(k, n).0),
        ),
        pending: ChunkedList::of(
            PENDING_TAGS,
            view.all_entries()
                .into_iter()
                .map(|(s, e)| Keyed(s, e).to_bytes()),
        ),
        tombs: ChunkedList::of(
            TOMBS_TAGS,
            view.all_tombs()
                .into_iter()
                .map(|(k, s)| Keyed(k, s).to_bytes()),
        ),
        meta: view.meta(),
    }
}

/// The registry commitment (spec §5): its hash and the number of nodes.
pub fn registry_root(view: &impl DelegView) -> (Hash256, u32) {
    registry_lists(view).root()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;
    use crate::tx::TxExtension;
    use secp256k1::SecretKey;

    fn params() -> &'static Params {
        // Regtest: epochs of 20, periods of 10, unbonding 31, delegation
        // from genesis.
        Network::Regtest.params()
    }

    fn secret(n: u8) -> SecretKey {
        SecretKey::from_slice(&[n; 32]).unwrap()
    }

    fn key(n: u8) -> NodeKey {
        PublicKey::from_secret_key(SECP256K1, &secret(n)).serialize()
    }

    fn sign(n: u8, digest: Hash256) -> [u8; 64] {
        SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &secret(n))
            .serialize_compact()
    }

    fn outpoint(n: u8) -> OutPoint {
        OutPoint {
            txid: Hash256::sha256(&[n]),
            vout: u32::from(n),
        }
    }

    const ANCHOR: OutPoint = OutPoint {
        txid: Hash256([9; 32]),
        vout: 0,
    };

    /// Stake `n` of `kstd` KSTD, created at `height`, voting with key `voter`.
    fn stake(n: u8, kstd: u64, voter: u8, height: u64) -> Stake {
        Stake {
            outpoint: outpoint(n),
            amount: Amount::from_units(kstd * COIN),
            lock: LockHash([7; 32]),
            vote_key: key(voter),
            reward_lock: LockHash([n; 32]),
            height,
            voter_key: key(voter),
            commission: 0,
            node_reward_lock: LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    fn set(stakes: &[Stake]) -> BTreeMap<OutPoint, Stake> {
        stakes.iter().map(|s| (s.outpoint, *s)).collect()
    }

    fn ctx(height: u64, eligible_kstd: u64) -> RecordContext<'static> {
        RecordContext {
            params: params(),
            height,
            eligible_total: Amount::from_units(eligible_kstd * COIN),
        }
    }

    fn node_record(n: u8, action: NodeAction, seq: u32, commission: u16) -> NodeRecord {
        let mut record = NodeRecord {
            action,
            node_key: key(n),
            seq,
            expires: 10,
            reward_lock: if action == NodeAction::Retire {
                LockHash([0; 32])
            } else {
                LockHash([100 + n; 32])
            },
            commission,
            services: 0,
            address: Vec::new(),
            sig: [0; 64],
        };
        record.sig = sign(n, record.digest(params().magic, &ANCHOR));
        record
    }

    /// Stake `n` (signed with its vote key `voter`) delegating to node
    /// `target` (0 revokes).
    fn entry(n: u8, voter: u8, target: u8, seq: u32) -> DelegationEntry {
        entry_until(n, voter, target, seq, 10)
    }

    fn entry_until(n: u8, voter: u8, target: u8, seq: u32, expires: u32) -> DelegationEntry {
        let mut entry = DelegationEntry {
            stake: outpoint(n),
            target: if target == 0 { NO_KEY } else { key(target) },
            seq,
            expires,
            sig: [0; 64],
        };
        entry.sig = sign(voter, entry.digest(params().magic, &ANCHOR));
        entry
    }

    fn apply(
        view: &mut MemoryDeleg,
        record: Record,
        stakes: &BTreeMap<OutPoint, Stake>,
        ctx: &RecordContext<'_>,
    ) -> Result<(), RecordError> {
        let mut scratch = view.clone();
        let mut weights = Weights::new(&scratch, stakes);
        apply_records(&mut scratch, &[record], &ANCHOR, stakes, &mut weights, ctx)?;
        *view = scratch;
        Ok(())
    }

    /// A node 1 with 100 KSTD of its own (stake 1), registered.
    fn registered() -> (MemoryDeleg, Vec<Stake>) {
        let stakes = vec![stake(1, 100, 1, 0)];
        let mut view = MemoryDeleg::default();
        apply(
            &mut view,
            Record::Node(node_record(1, NodeAction::Register, 1, 500)),
            &set(&stakes),
            &ctx(5, 1_000),
        )
        .unwrap();
        (view, stakes)
    }

    fn tx_with(kind: u32, data: Vec<u8>, coinbase: bool) -> Tx {
        use crate::tx::{SpendCondition, TxIn, TxOut, Witness};
        Tx {
            version: crate::tx::TX_VERSION_EXTENSIONS,
            inputs: if coinbase {
                Vec::new()
            } else {
                vec![TxIn {
                    prevout: ANCHOR,
                    witness: Witness::direct(SpendCondition::single(key(1)), Vec::new()),
                }]
            },
            outputs: vec![TxOut::pay(Amount::from_units(1), LockHash([1; 32]))],
            lock_time: 0,
            extensions: vec![TxExtension { kind, data }],
        }
    }

    #[test]
    fn records_round_trip_and_their_form_is_checked() {
        let node = node_record(1, NodeAction::Register, 1, 1_000);
        let tx = tx_with(NODE_RECORD, node.to_bytes(), false);
        assert_eq!(tx_records(&tx), Ok(vec![Record::Node(node.clone())]));
        // In a coinbase: refused.
        let tx = tx_with(NODE_RECORD, node.to_bytes(), true);
        assert_eq!(tx_records(&tx), Err(RecordError::InCoinbase));
        // Over the commission cap, an unknown action, trailing bytes.
        let mut over = node.clone();
        over.commission = MAX_COMMISSION + 1;
        let tx = tx_with(NODE_RECORD, over.to_bytes(), false);
        assert_eq!(tx_records(&tx), Err(RecordError::Malformed));
        let mut bytes = node.to_bytes();
        bytes[0] = 3;
        assert_eq!(
            tx_records(&tx_with(NODE_RECORD, bytes, false)),
            Err(RecordError::Malformed)
        );
        let mut bytes = node.to_bytes();
        bytes.push(0);
        assert_eq!(
            tx_records(&tx_with(NODE_RECORD, bytes, false)),
            Err(RecordError::Malformed)
        );
        // A retire carrying fields; a key that isn't a point.
        let mut retire = node_record(1, NodeAction::Retire, 2, 0);
        retire.services = 1;
        assert_eq!(
            tx_records(&tx_with(NODE_RECORD, retire.to_bytes(), false)),
            Err(RecordError::Malformed)
        );
        let mut junk = node.clone();
        junk.node_key = [5; 33];
        assert_eq!(
            tx_records(&tx_with(NODE_RECORD, junk.to_bytes(), false)),
            Err(RecordError::Malformed)
        );
        // Delegations: 1 to 7 entries, no stake twice, targets are points
        // or zero.
        let seven = DelegationRecord {
            entries: (1..=7).map(|n| entry(n, n, 20, 1)).collect(),
        };
        let bytes = seven.to_bytes();
        assert!(bytes.len() <= crate::tx::MAX_EXTENSION_BYTES);
        assert_eq!(
            tx_records(&tx_with(DELEGATION_RECORD, bytes, false)),
            Ok(vec![Record::Delegation(seven)])
        );
        for bad in [
            DelegationRecord { entries: vec![] },
            DelegationRecord {
                entries: (1..=8).map(|n| entry(n, n, 20, 1)).collect(),
            },
            DelegationRecord {
                entries: vec![entry(1, 1, 20, 1), entry(1, 1, 0, 2)],
            },
            DelegationRecord {
                entries: vec![DelegationEntry {
                    target: [5; 33],
                    ..entry(1, 1, 20, 1)
                }],
            },
        ] {
            assert_eq!(
                tx_records(&tx_with(DELEGATION_RECORD, bad.to_bytes(), false)),
                Err(RecordError::Malformed)
            );
        }
        // Other extension types are left alone.
        assert_eq!(tx_records(&tx_with(9, vec![1, 2, 3], false)), Ok(vec![]));
    }

    #[test]
    fn registration_needs_the_minimum_the_next_seq_a_good_signature_and_a_live_expiry() {
        let stakes = set(&[stake(1, 99, 1, 0), stake(2, 100, 2, 0)]);
        let mut view = MemoryDeleg::default();
        let reg = |n| Record::Node(node_record(n, NodeAction::Register, 1, 0));
        // 99 KSTD is below the 100 KSTD floor.
        assert_eq!(
            apply(&mut view, reg(1), &stakes, &ctx(5, 1_000)),
            Err(RecordError::BelowMinimum)
        );
        // Expiry: valid at heights 0 to 10 for `expires = 10`, but not more
        // than an epoch (20) ahead.
        assert_eq!(
            apply(&mut view, reg(2), &stakes, &ctx(11, 1_000)),
            Err(RecordError::Expired)
        );
        let mut far = node_record(2, NodeAction::Register, 1, 0);
        far.expires = 26;
        far.sig = sign(2, far.digest(params().magic, &ANCHOR));
        assert_eq!(
            apply(
                &mut view,
                Record::Node(far.clone()),
                &stakes,
                &ctx(5, 1_000)
            ),
            Err(RecordError::Expired)
        );
        assert_eq!(
            apply(&mut view, Record::Node(far), &stakes, &ctx(6, 1_000)),
            Ok(())
        );
        // Registered: again is refused; seq 2 is an update, not a register.
        assert_eq!(
            apply(&mut view, reg(2), &stakes, &ctx(6, 1_000)),
            Err(RecordError::AlreadyRegistered)
        );
        // Another node's signature, or another anchor.
        let mut forged = node_record(1, NodeAction::Register, 1, 0);
        forged.node_key = key(2);
        let mut fresh = MemoryDeleg::default();
        let two = set(&[stake(2, 100, 2, 0)]);
        assert_eq!(
            apply(&mut fresh, Record::Node(forged), &two, &ctx(5, 1_000)),
            Err(RecordError::BadSignature)
        );
        let good = node_record(2, NodeAction::Register, 1, 0);
        let other_anchor = OutPoint {
            txid: Hash256([8; 32]),
            vout: 0,
        };
        assert_eq!(
            apply_records(
                &mut fresh.clone(),
                &[Record::Node(good.clone())],
                &other_anchor,
                &two,
                &mut Weights::new(&fresh, &two),
                &ctx(5, 1_000)
            ),
            Err(RecordError::BadSignature)
        );
        // Seq must start at 1.
        let mut seq2 = good;
        seq2.seq = 2;
        seq2.sig = sign(2, seq2.digest(params().magic, &ANCHOR));
        assert_eq!(
            apply(&mut fresh, Record::Node(seq2), &two, &ctx(5, 1_000)),
            Err(RecordError::BadSequence)
        );
        // Below the delegation height, nothing.
        let mut late = params().clone();
        late.delegation_height = 100;
        let early = RecordContext {
            params: &late,
            height: 5,
            eligible_total: Amount::ZERO,
        };
        assert_eq!(
            apply_records(
                &mut fresh,
                &[reg(2)],
                &ANCHOR,
                &two,
                &mut Weights::default(),
                &early
            ),
            Err(RecordError::NotYetActive)
        );
    }

    #[test]
    fn a_held_delegation_cant_be_mined_after_a_later_one() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        let stakes = set(&stakes);
        let c = ctx(5, 1_000);
        // Seq 1 delegates, seq 2 revokes; once 2 is in, 1 is spent.
        let first = Record::Delegation(DelegationRecord {
            entries: vec![entry(2, 2, 1, 1)],
        });
        let revoke = Record::Delegation(DelegationRecord {
            entries: vec![entry(2, 2, 0, 2)],
        });
        assert_eq!(
            apply(&mut view, revoke.clone(), &stakes, &c),
            Err(RecordError::BadSequence)
        );
        apply(&mut view, first.clone(), &stakes, &c).unwrap();
        apply(&mut view, revoke, &stakes, &c).unwrap();
        assert_eq!(
            apply(&mut view, first, &stakes, &c),
            Err(RecordError::BadSequence)
        );
        assert_eq!(
            view.entry(&outpoint(2)),
            Some(MapEntry {
                seq: 2,
                current: None,
                pending: Some(Pending::Revoke)
            })
        );
    }

    #[test]
    fn delegations_are_checked_against_the_stake_and_the_node() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        let stakes = set(&stakes);
        let c = ctx(5, 1_000);
        let one = |e| Record::Delegation(DelegationRecord { entries: vec![e] });
        // Signed by someone else's key; not a stake; an unregistered node;
        // the node's own stake to itself.
        assert_eq!(
            apply(&mut view, one(entry(2, 3, 1, 1)), &stakes, &c),
            Err(RecordError::BadSignature)
        );
        assert_eq!(
            apply(&mut view, one(entry(5, 5, 1, 1)), &stakes, &c),
            Err(RecordError::NotAStake)
        );
        assert_eq!(
            apply(&mut view, one(entry(2, 2, 4, 1)), &stakes, &c),
            Err(RecordError::UnknownNode)
        );
        assert_eq!(
            apply(&mut view, one(entry(1, 1, 1, 1)), &stakes, &c),
            Err(RecordError::SelfDelegation)
        );
        // A retiring node takes no new delegations.
        let mut retiring = view.clone();
        apply(
            &mut retiring,
            Record::Node(node_record(1, NodeAction::Retire, 2, 0)),
            &stakes,
            &c,
        )
        .unwrap();
        assert_eq!(
            apply(&mut retiring, one(entry(2, 2, 1, 1)), &stakes, &c),
            Err(RecordError::UnknownNode)
        );
        apply(&mut view, one(entry(2, 2, 1, 1)), &stakes, &c).unwrap();
        // The stake is spent: its entry goes.
        stake_spent(&mut view, &outpoint(2));
        assert_eq!(view.entry(&outpoint(2)), None);
    }

    #[test]
    fn the_cap_refuses_exactly_above_it() {
        // Node 1 holds 100; stake 2 (50) delegates. Claimed: 150.
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        let stakes = set(&stakes);
        let rec = Record::Delegation(DelegationRecord {
            entries: vec![entry(2, 2, 1, 1)],
        });
        // No active nodes: cap = max(5%, 200%) of T = 2T. T = 75: cap 150.
        assert_eq!(
            apply(&mut view.clone(), rec.clone(), &stakes, &ctx(5, 75)),
            Ok(())
        );
        assert_eq!(
            apply(&mut view.clone(), rec.clone(), &stakes, &ctx(5, 74)),
            Err(RecordError::OverCap)
        );
        // 50 active nodes: cap = max(5%, 4%) = 5% of T. T = 3,000: cap 150.
        view.meta.active_count = 50;
        assert_eq!(
            apply(&mut view.clone(), rec.clone(), &stakes, &ctx(5, 3_000)),
            Ok(())
        );
        assert_eq!(
            apply(&mut view, rec, &stakes, &ctx(5, 2_999)),
            Err(RecordError::OverCap)
        );
        assert_eq!(concentration_cap(Amount::from_units(100), 0).units(), 200);
        assert_eq!(concentration_cap(Amount::from_units(100), 40).units(), 5);
        assert_eq!(concentration_cap(Amount::from_units(100), 10).units(), 20);
    }

    #[test]
    fn a_pending_delegation_counts_toward_the_cap() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        stakes.push(stake(3, 50, 3, 0));
        let stakes = set(&stakes);
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry(2, 2, 1, 1)],
            }),
            &stakes,
            &ctx(5, 100),
        )
        .unwrap();
        // 100 + 50 pending + 50 = 200 = cap at T = 100.
        let third = Record::Delegation(DelegationRecord {
            entries: vec![entry(3, 3, 1, 1)],
        });
        assert_eq!(
            apply(&mut view.clone(), third.clone(), &stakes, &ctx(5, 100)),
            Ok(())
        );
        assert_eq!(
            apply(&mut view, third, &stakes, &ctx(5, 99)),
            Err(RecordError::OverCap)
        );
    }

    #[test]
    fn delegation_takes_effect_at_the_boundary_and_names_the_voter() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        let map = set(&stakes);
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry(2, 2, 1, 1)],
            }),
            &map,
            &ctx(5, 1_000),
        )
        .unwrap();
        // Pending: still its own voter.
        assert_eq!(with_voter(&view, stakes[1]).voter_key, key(2));
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        let node = view.node(&key(1)).unwrap();
        assert!(node.active && !node.new);
        assert_eq!(view.meta().active_count, 1);
        let voted = with_voter(&view, stakes[1]);
        assert_eq!(voted.voter_key, key(1));
        assert_eq!(voted.commission, 500);
        assert_eq!(voted.node_reward_lock, LockHash([101; 32]));
        // The node's own stake votes under its own key, with no commission.
        let own = with_voter(&view, stakes[0]);
        assert_eq!((own.voter_key, own.commission), (key(1), 0));
        // Degraded: commission 0, still the node's voter.
        let mut degraded = view.clone();
        let mut n = degraded.node(&key(1)).unwrap();
        n.degraded = true;
        degraded.set_node(key(1), Some(n));
        let voted = with_voter(&degraded, stakes[1]);
        assert_eq!((voted.voter_key, voted.commission), (key(1), 0));
    }

    #[test]
    fn a_new_node_is_active_from_the_next_boundary_and_inactive_ones_leave() {
        let (mut view, stakes) = registered();
        let map = set(&stakes);
        // Its stake (created at 0) is eligible at 20, the next boundary.
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        assert!(view.node(&key(1)).unwrap().active);
        // A node whose self-stake is young: inactive, and gone after three
        // inactive epochs, leaving a tombstone.
        let young = vec![stake(2, 100, 2, 15)];
        let young_map = set(&young);
        let mut v = MemoryDeleg::default();
        apply(
            &mut v,
            Record::Node(node_record(2, NodeAction::Register, 1, 0)),
            &young_map,
            &ctx(5, 1_000),
        )
        .unwrap();
        epoch_boundary(&mut v, &BTreeMap::new(), 20, Amount::ZERO, params()).unwrap();
        assert!(!v.node(&key(2)).unwrap().active);
        epoch_boundary(&mut v, &BTreeMap::new(), 40, Amount::ZERO, params()).unwrap();
        assert_eq!(v.node(&key(2)).unwrap().inactive_epochs, 2);
        epoch_boundary(&mut v, &BTreeMap::new(), 60, Amount::ZERO, params()).unwrap();
        assert_eq!(v.node(&key(2)), None);
        assert_eq!(v.tomb(&key(2)), Some(1));
        // The tombstone lasts one boundary.
        epoch_boundary(&mut v, &BTreeMap::new(), 80, Amount::ZERO, params()).unwrap();
        assert_eq!(v.tomb(&key(2)), None);
    }

    #[test]
    fn activity_counts_the_boundarys_own_delegations() {
        // Node 1 delegates its only stake to node 2 in the epoch before:
        // at the boundary its self-stake is gone, so it isn't active.
        let stakes = vec![stake(1, 100, 1, 0), stake(2, 100, 2, 0)];
        let map = set(&stakes);
        let mut view = MemoryDeleg::default();
        for n in [1, 2] {
            apply(
                &mut view,
                Record::Node(node_record(n, NodeAction::Register, 1, 0)),
                &map,
                &ctx(5, 1_000),
            )
            .unwrap();
        }
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry(1, 1, 2, 1)],
            }),
            &map,
            &ctx(5, 1_000),
        )
        .unwrap();
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        assert!(!view.node(&key(1)).unwrap().active);
        assert!(view.node(&key(2)).unwrap().active);
    }

    #[test]
    fn grace_only_when_the_minimum_rises_and_again_on_a_later_rise() {
        let (mut view, stakes) = registered();
        let map = set(&stakes);
        // 100 KSTD meets the floor.
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        assert_eq!(
            view.node(&key(1)).unwrap().met_min,
            Amount::from_units(100 * COIN)
        );
        // The minimum rises to 101 KSTD (0.05% of 202,000 KSTD minted):
        // grace for this epoch and two more.
        let minted = Amount::from_units(202_000 * COIN);
        for (h, active) in [(40, true), (60, true), (80, true), (100, false)] {
            epoch_boundary(&mut view, &map, h, minted, params()).unwrap();
            assert_eq!(view.node(&key(1)).unwrap().active, active, "at {h}");
        }
        // Topped up to 101: active by the rule, grace cleared; a second
        // rise gets a grace of its own.
        let topped = set(&[stake(1, 101, 1, 0)]);
        epoch_boundary(&mut view, &topped, 120, minted, params()).unwrap();
        let node = view.node(&key(1)).unwrap();
        assert!(node.active && node.grace_until.is_none());
        let higher = Amount::from_units(204_000 * COIN);
        epoch_boundary(&mut view, &topped, 140, higher, params()).unwrap();
        assert!(view.node(&key(1)).unwrap().active);
        assert_eq!(view.node(&key(1)).unwrap().grace_until, Some(9));
        // A node whose own stake fell gets no grace.
        let (mut fell, _) = registered();
        epoch_boundary(&mut fell, &map, 20, Amount::ZERO, params()).unwrap();
        let less = set(&[stake(1, 99, 1, 0)]);
        epoch_boundary(&mut fell, &less, 40, Amount::ZERO, params()).unwrap();
        assert!(!fell.node(&key(1)).unwrap().active);
    }

    #[test]
    fn commission_rises_wait_falls_dont_and_an_update_replaces_a_pending_rise() {
        let (mut view, stakes) = registered();
        let map = set(&stakes);
        let update = |c, seq| Record::Node(node_record(1, NodeAction::Update, seq, c));
        // 500 → 900 at height 5: the epoch ends at 20; the delay is
        // max(7 × 20, 31) = 140; so from 160.
        apply(&mut view, update(900, 2), &map, &ctx(5, 1_000)).unwrap();
        assert_eq!(
            view.node(&key(1)).unwrap().pending_commission,
            Some(PendingCommission {
                commission: 900,
                from: 160
            })
        );
        let mut later = view.clone();
        for h in (20..160).step_by(20) {
            epoch_boundary(&mut later, &map, h, Amount::ZERO, params()).unwrap();
            assert_eq!(later.node(&key(1)).unwrap().commission, 500, "at {h}");
        }
        epoch_boundary(&mut later, &map, 160, Amount::ZERO, params()).unwrap();
        assert_eq!(later.node(&key(1)).unwrap().commission, 900);
        // A fall (against the current 500) at the next boundary, replacing
        // the pending rise.
        apply(&mut view, update(200, 3), &map, &ctx(6, 1_000)).unwrap();
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        let node = view.node(&key(1)).unwrap();
        assert_eq!((node.commission, node.pending_commission), (200, None));
        assert_eq!(node.reward_lock, LockHash([101; 32]));
    }

    #[test]
    fn retiring_removes_the_node_its_delegations_and_pending_ones() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        stakes.push(stake(3, 50, 3, 0));
        let map = set(&stakes);
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry(2, 2, 1, 1)],
            }),
            &map,
            &ctx(5, 1_000),
        )
        .unwrap();
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        // Stake 3 delegates, then the node retires, in one epoch.
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry_until(3, 3, 1, 1, 30)],
            }),
            &map,
            &ctx(25, 1_000),
        )
        .unwrap();
        let mut retire = node_record(1, NodeAction::Retire, 2, 0);
        retire.expires = 30;
        retire.sig = sign(1, retire.digest(params().magic, &ANCHOR));
        apply(&mut view, Record::Node(retire), &map, &ctx(25, 1_000)).unwrap();
        // From now, snapshots count it inactive (review N9).
        assert_eq!(with_voter(&view, stakes[1]).voter_key, key(2));
        epoch_boundary(&mut view, &map, 40, Amount::ZERO, params()).unwrap();
        assert_eq!(view.node(&key(1)), None);
        assert_eq!(view.tomb(&key(1)), Some(2));
        for n in [2, 3] {
            let e = view.entry(&outpoint(n)).unwrap();
            assert_eq!((e.current, e.pending), (None, None), "stake {n}");
            assert_eq!(e.seq, 1);
        }
        // A held register can't bring it back: the tombstone wants seq 3.
        let mut again = node_record(1, NodeAction::Register, 1, 0);
        again.expires = 45;
        again.sig = sign(1, again.digest(params().magic, &ANCHOR));
        assert_eq!(
            apply(&mut view, Record::Node(again), &map, &ctx(41, 1_000)),
            Err(RecordError::BadSequence)
        );
    }

    fn seats(view: &mut MemoryDeleg, seats: u32, carried: u32) {
        let mut node = view.node(&key(1)).unwrap();
        node.seats = seats;
        node.carried = carried;
        view.set_node(key(1), Some(node));
    }

    #[test]
    fn degraded_when_none_of_four_seats_was_carried_and_reverted_after_three() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        let map = set(&stakes);
        apply(
            &mut view,
            Record::Delegation(DelegationRecord {
                entries: vec![entry(2, 2, 1, 1)],
            }),
            &map,
            &ctx(5, 1_000),
        )
        .unwrap();
        epoch_boundary(&mut view, &map, 20, Amount::ZERO, params()).unwrap();
        // Four seats, one carried: fine. Four, none: degraded.
        seats(&mut view, 4, 1);
        epoch_boundary(&mut view, &map, 40, Amount::ZERO, params()).unwrap();
        assert!(!view.node(&key(1)).unwrap().degraded);
        seats(&mut view, 4, 0);
        epoch_boundary(&mut view, &map, 60, Amount::ZERO, params()).unwrap();
        let node = view.node(&key(1)).unwrap();
        assert_eq!((node.degraded, node.degraded_epochs), (true, 1));
        // Three seats, none carried: unchanged, not cleared (review N1).
        seats(&mut view, 3, 0);
        epoch_boundary(&mut view, &map, 80, Amount::ZERO, params()).unwrap();
        let node = view.node(&key(1)).unwrap();
        assert_eq!((node.degraded, node.degraded_epochs), (true, 1));
        // Two more degraded epochs: the delegation reverts; the node stays.
        seats(&mut view, 5, 0);
        epoch_boundary(&mut view, &map, 100, Amount::ZERO, params()).unwrap();
        assert_eq!(view.entry(&outpoint(2)).unwrap().current, Some(key(1)));
        seats(&mut view, 4, 0);
        epoch_boundary(&mut view, &map, 120, Amount::ZERO, params()).unwrap();
        assert_eq!(view.entry(&outpoint(2)).unwrap().current, None);
        let node = view.node(&key(1)).unwrap();
        assert_eq!(node.degraded_epochs, 0);
        assert!(node.degraded, "still degraded until a vote is carried");
        // One carried vote clears it.
        seats(&mut view, 1, 1);
        epoch_boundary(&mut view, &map, 140, Amount::ZERO, params()).unwrap();
        assert!(!view.node(&key(1)).unwrap().degraded);
    }

    #[test]
    fn seats_are_counted_from_the_committee_and_the_carried_votes() {
        let (mut view, _) = registered();
        // Five stakes, all voting under node 1's key.
        let mut stakes: Vec<Stake> = (1..=5).map(|n| stake(n, 100, 9, 0)).collect();
        for s in &mut stakes {
            s.voter_key = key(1);
        }
        let snap = Snapshot::at_period_start(stakes.clone(), 100, params());
        let block = Hash256([3; 32]);
        let committee = snap.ranking(&block, COMMITTEE_SIZE);
        let carried: Vec<Vote> = committee[..2]
            .iter()
            .map(|s| Vote {
                stake: s.outpoint,
                block,
                approve: true,
                signals: 0,
                sig: [0; 64],
            })
            .collect();
        record_seats(
            &mut view,
            &snap,
            &crate::vote::DrawSeed::from_stored(block),
            &carried,
        );
        let node = view.node(&key(1)).unwrap();
        assert_eq!((node.seats, node.carried), (5, 2));
    }

    #[test]
    fn the_registry_root_commits_every_part_of_the_state() {
        let (view, stakes) = registered();
        let map = set(&stakes);
        let base = registry_root(&view);
        assert_eq!(base.1, 1);
        assert_eq!(registry_root(&view.clone()), base, "deterministic");
        let mut changed = view.clone();
        seats(&mut changed, 1, 0);
        assert_ne!(registry_root(&changed).0, base.0);
        let mut changed = view.clone();
        changed.set_entry(outpoint(5), Some(MapEntry::default()));
        assert_ne!(registry_root(&changed).0, base.0);
        let mut changed = view.clone();
        changed.set_tomb(key(3), Some(1));
        assert_ne!(registry_root(&changed).0, base.0);
        let mut changed = view.clone();
        changed.meta.active_count = 7;
        assert_ne!(registry_root(&changed).0, base.0);
        let mut later = view;
        epoch_boundary(&mut later, &map, 20, Amount::ZERO, params()).unwrap();
        assert_ne!(registry_root(&later).0, base.0);
        // State round-trips through its encodings.
        let node = later.node(&key(1)).unwrap();
        assert_eq!(NodeState::from_bytes(&node.to_bytes()), Ok(node));
        for e in [
            MapEntry::default(),
            MapEntry {
                seq: 3,
                current: Some(key(1)),
                pending: Some(Pending::Revoke),
            },
            MapEntry {
                seq: 4,
                current: None,
                pending: Some(Pending::To(key(2))),
            },
        ] {
            assert_eq!(MapEntry::from_bytes(&e.to_bytes()), Ok(e));
        }
    }

    #[test]
    fn weights_follow_spends_creations_and_records_and_a_trial_rolls_back() {
        let (mut view, mut stakes) = registered();
        stakes.push(stake(2, 50, 2, 0));
        stakes.push(stake(3, 20, 3, 0));
        let map = set(&stakes);
        let mut weights = Weights::new(&view, &map);
        // Equal sums for every key involved (a key may linger at zero).
        let same = |a: &Weights, b: &Weights| {
            [key(1), key(2), key(3)]
                .iter()
                .all(|k| a.own(k) == b.own(k) && a.claimed(k) == b.claimed(k))
        };
        assert_eq!(weights.own(&key(1)), Amount::from_units(100 * COIN));
        // A trial delegating stake 2, rolled back: as before.
        let before = weights.clone();
        weights.begin();
        let record = Record::Delegation(DelegationRecord {
            entries: vec![entry(2, 2, 1, 1)],
        });
        let mut scratch = view.clone();
        apply_records(
            &mut scratch,
            std::slice::from_ref(&record),
            &ANCHOR,
            &map,
            &mut weights,
            &ctx(5, 1_000),
        )
        .unwrap();
        assert_eq!(weights.claimed(&key(1)), Amount::from_units(150 * COIN));
        weights.rollback();
        assert!(same(&weights, &before));
        // Applied for real, then stake 3 created and stake 2 spent: equal
        // to the weights computed afresh each time.
        weights.begin();
        apply_records(
            &mut view,
            &[record],
            &ANCHOR,
            &map,
            &mut weights,
            &ctx(5, 1_000),
        )
        .unwrap();
        weights.commit();
        assert!(same(&weights, &Weights::new(&view, &map)));
        let mut map = map;
        let fresh = stake(4, 30, 1, 3);
        weights.created(&fresh);
        map.insert(fresh.outpoint, fresh);
        assert!(same(&weights, &Weights::new(&view, &map)));
        let spent = map.remove(&outpoint(2)).unwrap();
        weights.spent(&view, &spent);
        stake_spent(&mut view, &spent.outpoint);
        assert!(same(&weights, &Weights::new(&view, &map)));
    }

    #[test]
    fn the_minimum_self_stake_is_clamped() {
        let kstd = |n: u64| Amount::from_units(n * COIN);
        assert_eq!(min_self_stake(Amount::ZERO), kstd(100));
        assert_eq!(min_self_stake(kstd(200_000)), kstd(100));
        assert_eq!(min_self_stake(kstd(1_000_000)), kstd(500));
        assert_eq!(min_self_stake(kstd(21_000_000)), kstd(10_000));
        assert_eq!(min_self_stake(Amount::from_units(u64::MAX)), kstd(10_000));
    }
}
