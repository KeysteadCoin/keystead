//! [`LightSource`]: the wallet's chain data from untrusted full nodes
//! (ADR 0034). It is a drop-in [`ChainSource`]; the wallet's sync, with all
//! its own checks, runs unchanged on top.
//!
//! Every answer is checked before it is used, and a node caught lying is
//! dropped and not asked again for an hour:
//! - headers: [`HeaderChain`] (every consensus header rule, most work);
//! - filters: each against its header's `filter_root`;
//! - blocks: against their header;
//! - votes: against the header with a merkle proof.
//!
//! What cannot be checked is labelled: whether a block was cancelled by
//! vote, when its votes hold 3 or more rejects (the servers' majority is
//! used and the block is listed in [`LightSource::uncertain_blocks`]), and
//! payments still waiting for a block, which the wallet already treats as
//! unverified hearsay.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use keystead_common::{Amount, Hash256, MAX_SUPPLY};
use keystead_consensus::auxpow::MAX_POW_PROOF;
use keystead_consensus::block::{merkle_root_from_branch, tail_matches_header, StakeChanges};
use keystead_consensus::block::{DigestedHeader, HEADER_SIZE};
use keystead_consensus::filter::{chain_filter_hash, BlockFilter};
use keystead_consensus::reward::MAX_APR_PERCENT;
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::StakeRoot;
use keystead_consensus::tx::{OutPoint, OutputKind};
use keystead_consensus::vote::Snapshot;
use keystead_consensus::vote::Vote;
use keystead_consensus::Params;
use keystead_consensus::{Block, BlockHeader, Tx};
use keystead_wallet_core::{ChainSource, SourceError};
use keystead_wire::{
    ChainStats, Message, Supply, MAX_FILTERS, MAX_HEADERS, MAX_HEADERS_BYTES, MAX_INV,
    MAX_MEMPOOL_IDS, PROOF_BOUND_ID_PROTOCOL,
};

use crate::branch::{
    agreeing_groups, checkpoint_max_age, is_stale, needs_approval, Branch, NeedsApproval,
    STALE_QUORUM,
};
use crate::derive::snapshot_of;
use crate::derive::{derive_period, Derived, WindowBlock};
use crate::headers::HeaderChain;
use crate::headers::{DERIVATION_INVALID, DERIVATION_MISMATCH};
use crate::peer::{lock, Peer};
use crate::stakes::{FetchedSet, PeriodState, ProvenTail, SetError, SetPages};
use crate::votes::{
    governing_period, governing_snapshot, judge_child, Governing, Outcome, VotedBlock,
};
use crate::LightError;

/// Nodes, by address, that must each say a checkpoint's stake set is too
/// big to send before the client stops trying to start from it (pentest
/// F-16): one node's word, which no root can check, switched it off.
pub const TOO_BIG_QUORUM: usize = 2;
/// Records that the node at `ip` said a stake set is too big; whether
/// [`TOO_BIG_QUORUM`] addresses have now said so. One address saying it
/// again (from another port, or reconnecting) counts once.
fn too_big_agreed(from: &mut BTreeSet<IpAddr>, ip: IpAddr) -> bool {
    from.insert(ip);
    from.len() >= TOO_BIG_QUORUM
}

/// A node caught lying is not asked again for this long.
pub const BAN_TIME: Duration = Duration::from_secs(60 * 60);
/// Headers are brought up to date at most this often, unless a node
/// announces a block.
const HEADER_REFRESH: Duration = Duration::from_secs(3);
/// A node that failed, stalled or could not be reached is left alone this
/// long, so one slow node does not cost every request a timeout.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The queue of waiting payments is read at most this often.
pub const MEMPOOL_REFRESH: Duration = Duration::from_secs(30);
/// A payment this wallet sent stays listed as waiting this long even when
/// the node asked does not list it: it may not have reached that node yet,
/// and a payment wrongly taken as dropped is spent again by the next send
/// (ADR 0031), silently cancelling it.
pub const OWN_GRACE: Duration = Duration::from_secs(10 * 60);
/// Chain-wide figures are asked for at most this often.
pub const STATS_REFRESH: Duration = Duration::from_secs(30);
/// Nodes that must give the same chain-wide figures before they are shown.
pub const STATS_QUORUM: usize = 2;
/// Header batches from one node in one update: 2,000 headers each.
const MAX_HEADER_ROUNDS: usize = 1_000;
/// Verified filters kept ahead of the wallet's scan.
const MAX_CACHED_FILTERS: usize = 4 * MAX_FILTERS;
/// `GetVotes` requests sent in one round trip: far below the peer's queue,
/// and a few MB of replies even if every block were full of stake changes.
const TAIL_BATCH: usize = 64;
/// Branch tips considered at each sync, most work first.
const MAX_TIPS: usize = 64;
/// Heavier branches checked at each sync, most work first.
const MAX_CANDIDATES: usize = 8;
/// Follows in one sync at most: each one rebuilds the branch views.
const MAX_FOLLOWS: usize = 4;
/// A period whose proofs are missing is tried again after this long, not
/// on every sync.
const PENDING_RETRY: Duration = Duration::from_secs(10);
/// Blocks whose votes are checked, or whose proofs are fetched, in one
/// call at most: a client far behind catches up over several syncs.
const MAX_CHECKS_PER_SYNC: u64 = 20_000;
/// Periods derived in one call at most: a client far behind catches up
/// over several syncs rather than holding the store for minutes.
const MAX_DERIVE_ROUNDS: usize = 1_000;
/// `StakeDiff` pages one block can take: its stake transactions (at most
/// the 1 MB block) plus each entry's height, index and branch, under 4
/// times a stake transaction's own size (a branch is at most 32 hashes, a
/// stake transaction over 250 bytes), on pages filled to at least their
/// limit less one largest transaction.
const PAGES_PER_BLOCK: u32 = ((keystead_consensus::block::MAX_BLOCK_SIZE * 5)
    / (keystead_wire::MAX_STAKE_PAGE_BYTES - keystead_consensus::tx::MAX_TX_SIZE)
    + 1) as u32;
/// More stakes than can exist (21,000,000 KSTD at 10 KSTD each).
const MAX_STAKES_HELD: usize = 2_200_000;
/// `StakeSet` pages that could hold that many stakes with the registry (at
/// most three items a stake, [`SetPages::add`], none larger than a stake),
/// and the finality state up to what the client holds of it (`finality.md`
/// §14): every page but the last is filled to within one item of the
/// limit, and no item is half a page, so twice the bytes over a page.
const MAX_STAKE_SET_PAGES: u32 = ((4 * MAX_STAKES_HELD * 216
    + crate::stakes::MAX_FFG_VALIDATORS * 59
    + crate::stakes::MAX_FFG_STAKES * 157
    + crate::stakes::MAX_FFG_UNBONDING * 132
    + crate::stakes::MAX_FFG_KEYS * (52 + 48))
    * 2
    / keystead_wire::MAX_STAKE_PAGE_BYTES) as u32
    + 1;

/// Nodes given by address alone: each named by its address.
fn named(addresses: Vec<SocketAddr>) -> Vec<(String, SocketAddr)> {
    addresses.into_iter().map(|a| (a.to_string(), a)).collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    // Only used for nonces and spreading requests: a failure falls back to
    // the clock, which is enough for both.
    if getrandom::getrandom(&mut bytes).is_err() {
        return SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
    }
    u64::from_le_bytes(bytes)
}

/// Where the client stands on the branches it knows (header-v4 §4.4,
/// §4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchStatus {
    /// It follows the most-work branch it knows.
    UpToDate,
    /// A heavier branch, up to `height`, is waiting for checks (its
    /// proofs, votes or stake roots aren't settled). It isn't followed.
    HeavierPending { height: u64 },
    /// A heavier checked branch would reorganise too deep, or reach too far
    /// past its fork, to follow without the user: see
    /// [`LightSource::approve_fork`].
    NeedsApproval {
        fork: Hash256,
        fork_height: u64,
        tip: Hash256,
        tip_height: u64,
        reason: NeedsApproval,
    },
}

/// What one candidate branch came to at a sync.
enum Follow {
    Followed,
    Nothing,
    NeedsApproval(BranchStatus),
}

/// How far the followed chain is trusted (header-v4 §4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainLabel {
    StakeVerified,
    /// Followed from `from` up after too long away, without enough
    /// independent nodes agreeing: proof of work only, until a release
    /// checkpoint covers it.
    ProofOfWorkOnly {
        from: u64,
    },
}

/// Chain-wide figures and how many nodes gave exactly them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgreedStats {
    pub stats: ChainStats,
    pub nodes: usize,
}

#[derive(Default)]
struct MempoolCache {
    polled: Option<Instant>,
    txs: BTreeMap<Hash256, Tx>,
    /// The node listed as many IDs as it may: some may be missing.
    incomplete: bool,
    /// This wallet's own broadcasts, and when: kept for [`OWN_GRACE`]
    /// even when a node does not list them (yet).
    own: BTreeMap<Hash256, Instant>,
}

pub struct LightSource {
    chain: Mutex<HeaderChain>,
    magic: [u8; 4],
    /// The nodes to talk to: each Settings entry (what its key is pinned
    /// by, ADR 0043) and the address it resolved to.
    nodes: Mutex<Vec<(String, SocketAddr)>>,
    peers: Mutex<Vec<Arc<Peer>>>,
    banned: Mutex<BTreeMap<SocketAddr, Instant>>,
    /// Nodes that failed (not lied), and since when: see [`RETRY_AFTER`].
    resting: Mutex<BTreeMap<SocketAddr, Instant>>,
    last_headers: Mutex<Option<Instant>>,
    filters: Mutex<BTreeMap<Hash256, BlockFilter>>,
    mempool: Mutex<MempoolCache>,
    /// How often the queue of waiting payments is read.
    mempool_refresh: Duration,
    /// Chain-wide figures confirmed by several nodes, and when.
    stats: Mutex<Option<(Instant, Option<AgreedStats>)>>,
    pings: AtomicU64,
    /// Nodes (by Settings entry) that proved another key than the one
    /// pinned for them, and the key they showed (ADR 0043): never used until
    /// the user trusts exactly that key (or removes the node). Not asked
    /// again meanwhile (until the app restarts, when they are checked again
    /// before any request).
    key_changed: Mutex<BTreeMap<String, [u8; 32]>>,
    /// The Settings entry each connection's key was checked for: a
    /// connection is kept only while that entry still names its address.
    checked_for: Mutex<BTreeMap<SocketAddr, String>>,
    /// As of the last sync (header-v4 §4.4, §4.5).
    branch_status: Mutex<BranchStatus>,
    /// Reorganisations the user approved: the followed block where the
    /// branch parts, and the tip approved.
    approved: Mutex<BTreeSet<(Hash256, Hash256)>>,
    /// Block 1s fetched and found to carry the launch beacon (ADR 0126):
    /// a branch is followed only through one of these.
    beacon_checked: Mutex<BTreeSet<Hash256>>,
    /// Periods whose derivation is waiting for proofs, and when it was
    /// last tried: tried again only after [`PENDING_RETRY`].
    pending_since: Mutex<BTreeMap<Hash256, Instant>>,
    /// The finality-state values tried for each period's root (`finality.md`
    /// §14; served only from an assumed checkpoint): a mismatch is derived again
    /// when a node offers one not yet tried, so lying nodes reached first
    /// can't mark the honest chain for good.
    ffg_tried: Mutex<BTreeMap<Hash256, BTreeSet<Hash256>>>,
    /// Periods whose finality state this client derived itself (f7): no
    /// served value is used there, so a mismatch isn't retried with one.
    ffg_derived: Mutex<BTreeSet<Hash256>>,
    /// A checkpoint's finality state was larger than this client holds
    /// (review M1): no start from the checkpoint this run, so nothing that
    /// big is fetched again; the client derives from genesis.
    no_bootstrap: AtomicBool,
    /// The addresses of nodes that said a checkpoint's stake set is too big
    /// to send (`StakeSetIndex { index: None }`), which can't be checked
    /// against the root (pentest F-16): bootstrap is switched off only once
    /// [`TOO_BIG_QUORUM`] of them agree.
    too_big_from: Mutex<BTreeSet<IpAddr>>,
    /// Held through each [`Self::sync_stakes`]: only a sync follows a
    /// branch, so a derivation's lookups can't see the followed chain
    /// change under them (f7 review M2).
    syncing: Mutex<()>,
    /// The tip each node last showed, for the staleness rule (§4.5).
    peer_tips: Mutex<BTreeMap<SocketAddr, Hash256>>,
    /// A period on a branch the client knows whose derived root differs
    /// with every proof present (header-v4 §4.4): the chain may follow a
    /// rule this version doesn't know. Its first block's height.
    upgrade_warning: Mutex<Option<u64>>,
}

/// A period's stake transactions by height, and its root's finality-state
/// field.
type FetchedDiff = (BTreeMap<u64, Vec<Tx>>, Hash256);

impl LightSource {
    /// A light source following `chain`, talking to the nodes at
    /// `addresses`.
    pub fn new(chain: HeaderChain, addresses: Vec<SocketAddr>) -> Self {
        let magic = chain.params().magic;
        LightSource {
            chain: Mutex::new(chain),
            magic,
            nodes: Mutex::new(named(addresses)),
            peers: Mutex::new(Vec::new()),
            banned: Mutex::new(BTreeMap::new()),
            resting: Mutex::new(BTreeMap::new()),
            last_headers: Mutex::new(None),
            filters: Mutex::new(BTreeMap::new()),
            mempool: Mutex::new(MempoolCache::default()),
            mempool_refresh: MEMPOOL_REFRESH,
            stats: Mutex::new(None),
            pings: AtomicU64::new(random_u64()),
            key_changed: Mutex::new(BTreeMap::new()),
            checked_for: Mutex::new(BTreeMap::new()),
            branch_status: Mutex::new(BranchStatus::UpToDate),
            approved: Mutex::new(BTreeSet::new()),
            beacon_checked: Mutex::new(BTreeSet::new()),
            pending_since: Mutex::new(BTreeMap::new()),
            ffg_tried: Mutex::new(BTreeMap::new()),
            ffg_derived: Mutex::new(BTreeSet::new()),
            no_bootstrap: AtomicBool::new(false),
            too_big_from: Mutex::new(BTreeSet::new()),
            syncing: Mutex::new(()),
            peer_tips: Mutex::new(BTreeMap::new()),
            upgrade_warning: Mutex::new(None),
        }
    }

    /// Reads the queue of waiting payments this often instead of every
    /// [`MEMPOOL_REFRESH`] (tests).
    pub fn with_mempool_refresh(mut self, every: Duration) -> Self {
        self.mempool_refresh = every;
        self
    }

    /// Replaces the nodes to talk to, each named by its own address (nodes
    /// given as IP addresses). See [`Self::set_nodes`].
    pub fn set_addresses(&self, addresses: Vec<SocketAddr>) {
        self.set_nodes(named(addresses));
    }

    /// Replaces the nodes to talk to: each Settings entry and the address
    /// it resolved to now. Connections to others are closed. Pins are kept:
    /// a name that didn't resolve this time (or resolved elsewhere) is
    /// still checked against its pin when it next does. Only
    /// [`Self::keep_pins_for`] forgets pins.
    pub fn set_nodes(&self, nodes: Vec<(String, SocketAddr)>) {
        // A connection checked against one entry's pin isn't kept for
        // another entry that now names the same address.
        let mut checked_for = lock(&self.checked_for);
        checked_for.retain(|addr, entry| nodes.iter().any(|(e, a)| e == entry && a == addr));
        lock(&self.peers).retain(|p| checked_for.contains_key(&p.addr));
        drop(checked_for);
        // New nodes may know more: ask them at the next call.
        *lock(&self.last_headers) = None;
        *lock(&self.nodes) = nodes;
    }

    /// Forgets the pins of every node but the Settings entries `entries`:
    /// call it with the saved list, so a node removed from Settings and
    /// added back is seen afresh, and one whose name merely failed to
    /// resolve keeps its pin.
    pub fn keep_pins_for(&self, entries: &[String]) -> Result<(), LightError> {
        lock(&self.chain).keep_node_keys(entries)?;
        lock(&self.key_changed).retain(|entry, _| entries.contains(entry));
        Ok(())
    }

    /// Nodes connected right now.
    pub fn connected(&self) -> Vec<SocketAddr> {
        lock(&self.peers)
            .iter()
            .filter(|p| !p.is_closed())
            .map(|p| p.addr)
            .collect()
    }

    /// Nodes connected right now, with the key each proved on its encrypted
    /// connection (ADR 0040).
    pub fn connected_keys(&self) -> Vec<(SocketAddr, [u8; 32])> {
        lock(&self.peers)
            .iter()
            .filter(|p| !p.is_closed())
            .map(|p| (p.addr, p.node_key()))
            .collect()
    }

    /// Nodes (by Settings entry) that proved another key than the one
    /// pinned for them on their first connection (ADR 0043), with the key
    /// they showed: someone may be in between, or the node's operator gave
    /// it a new identity. Not used until trusted.
    pub fn key_changed(&self) -> Vec<(String, [u8; 32])> {
        lock(&self.key_changed)
            .iter()
            .map(|(entry, key)| (entry.clone(), *key))
            .collect()
    }

    /// The user trusts `key`, the key the node `entry` showed (compared
    /// with what its operator reads out): exactly that key is pinned, and
    /// the node is used again while it shows it. False (nothing changed)
    /// when the node isn't listed as changed, or showed another key.
    pub fn trust_new_key(&self, entry: &str, key: &[u8; 32]) -> Result<bool, LightError> {
        let mut changed = lock(&self.key_changed);
        if changed.get(entry) != Some(key) {
            return Ok(false);
        }
        lock(&self.chain).pin_node_key(entry, key)?;
        changed.remove(entry);
        Ok(true)
    }

    /// Why no node can be asked: one whose key changed is named as such.
    fn none_usable(&self) -> LightError {
        if lock(&self.key_changed).is_empty() {
            LightError::Network(
                "no Keystead node is reachable; check the node addresses in Settings".into(),
            )
        } else {
            LightError::Network(
                "a node you use shows a different key than before, so it isn't used (someone may be in between); see the Node tab"
                    .into(),
            )
        }
    }

    /// Nodes dropped for lying, and when they may be tried again.
    pub fn banned(&self) -> Vec<SocketAddr> {
        let now = Instant::now();
        lock(&self.banned)
            .iter()
            .filter(|(_, since)| now.duration_since(**since) < BAN_TIME)
            .map(|(addr, _)| *addr)
            .collect()
    }

    /// Blocks on the best chain with 3 or more rejecting votes, whose
    /// cancellation was taken from the nodes' word rather than checked, as
    /// (height, hash). Kept across restarts; the wallet flags payments in
    /// them as possibly cancelled (ADR 0034).
    pub fn uncertain_blocks(&self) -> Result<Vec<(u64, Hash256)>, LightError> {
        lock(&self.chain).uncertain_blocks()
    }

    /// The last read of waiting payments may have missed some (the node
    /// listed as many as one reply holds).
    pub fn mempool_incomplete(&self) -> bool {
        lock(&self.mempool).incomplete
    }

    /// Chain-wide figures (pool totals, staking rate) that headers and
    /// filters cannot prove: shown only when at least [`STATS_QUORUM`]
    /// nodes give exactly the same figures for this client's own best block
    /// (ADR 0034). `None` when they do not, or too few nodes answer. Asked
    /// at most every [`STATS_REFRESH`].
    pub fn chain_stats(&self) -> Option<AgreedStats> {
        if let Some((at, stats)) = *lock(&self.stats) {
            if at.elapsed() < STATS_REFRESH {
                return stats;
            }
        }
        let agreed = self.ask_stats();
        *lock(&self.stats) = Some((Instant::now(), agreed));
        agreed
    }

    /// The figures last agreed, without asking anyone: `None` when none
    /// were, or they were for another block than the best one now. For
    /// screens, which must never wait on the network.
    pub fn cached_chain_stats(&self) -> Option<AgreedStats> {
        let (_, tip) = lock(&self.chain).tip().ok()?;
        let (_, agreed) = (*lock(&self.stats))?;
        agreed.filter(|a| a.stats.tip == tip)
    }

    fn ask_stats(&self) -> Option<AgreedStats> {
        self.connect();
        let (height, tip) = lock(&self.chain).tip().ok()?;
        let mut answers: Vec<ChainStats> = Vec::new();
        for peer in self.peers() {
            match peer.request(&Message::GetChainStats, |msg| match msg {
                Message::ChainStats(stats) => Some(stats),
                _ => None,
            }) {
                // Figures for another block (a node ahead or behind) say
                // nothing about ours.
                Ok(stats) if stats.tip != tip => {}
                // Figures no chain can have are a lie, not a disagreement.
                Ok(stats) if !possible(&stats, height) => self.drop_peer(&peer, true),
                Ok(stats) => answers.push(stats),
                Err(_) => self.drop_peer(&peer, false),
            }
        }
        agree_stats(&answers)
    }
    /// The best header's height and hash, without asking the network.
    pub fn known_tip(&self) -> Result<(u64, Hash256), LightError> {
        lock(&self.chain).tip()
    }

    /// The followed chain's block at `height`, read-only (the wallet's
    /// Explorer, which may not depend on wallet-core's `ChainSource`).
    pub fn hash_at(&self, height: u64) -> Result<Option<Hash256>, LightError> {
        lock(&self.chain).hash_at(height)
    }

    /// A checked header kept by the client, on any branch.
    pub fn stored_header(&self, hash: &Hash256) -> Result<Option<BlockHeader>, LightError> {
        lock(&self.chain).header(hash)
    }

    /// The height of a header kept by the client, on any branch.
    pub fn height_of(&self, hash: &Hash256) -> Result<Option<u64>, LightError> {
        lock(&self.chain).height_of(hash)
    }

    /// Whether the block after our best header is past ADR 0114's switch
    /// (format 5), which a node on protocol 29 can't follow.
    fn past_id_switch(&self) -> bool {
        let chain = lock(&self.chain);
        let switch = chain.params().proof_bound_id_height;
        chain
            .tip()
            .is_ok_and(|(height, _)| height.saturating_add(1) >= switch)
    }

    /// Connects to every configured node that is not connected or banned.
    /// Past ADR 0114's switch, nodes on protocol 29 are dropped and not
    /// used again: they can't follow the chain from there.
    fn connect(&self) {
        let nodes = lock(&self.nodes).clone();
        let past_switch = self.past_id_switch();
        let mut left_behind = Vec::new();
        lock(&self.peers).retain(|p| {
            let old = past_switch && p.protocol() < PROOF_BOUND_ID_PROTOCOL;
            if old {
                p.disconnect();
                left_behind.push(p.addr);
            }
            !p.is_closed() && !old
        });
        for addr in left_behind {
            lock(&self.resting).insert(addr, Instant::now());
        }
        let connected = self.connected();
        let banned = self.banned();
        let now = Instant::now();
        lock(&self.resting).retain(|_, since| now.duration_since(*since) < RETRY_AFTER);
        for (entry, addr) in nodes {
            if connected.contains(&addr)
                || banned.contains(&addr)
                || lock(&self.key_changed).contains_key(&entry)
                || lock(&self.resting).contains_key(&addr)
            {
                continue;
            }
            match Peer::connect(addr, self.magic, random_u64()) {
                Ok(peer) if past_switch && peer.protocol() < PROOF_BOUND_ID_PROTOCOL => {
                    peer.disconnect();
                    lock(&self.resting).insert(addr, Instant::now());
                }
                Ok(peer) => self.check_key(&entry, peer),
                Err(LightError::Invalid(_)) => {
                    lock(&self.banned).insert(addr, Instant::now());
                }
                Err(_) => {
                    lock(&self.resting).insert(addr, Instant::now());
                }
            }
        }
    }

    /// A node just connected (only versions exchanged): used only if it is
    /// still listed and shows the key pinned for its Settings entry, or, on
    /// the first connection, once that key is pinned (ADR 0043). Our own
    /// storage failing leaves it unused (resting) rather than unchecked.
    fn check_key(&self, entry: &str, peer: Peer) {
        let addr = peer.addr;
        // Removed from the list while connecting: not used, nor pinned.
        if !lock(&self.nodes)
            .iter()
            .any(|(e, a)| e == entry && *a == addr)
        {
            peer.disconnect();
            return;
        }
        let shown = peer.node_key();
        let chain = lock(&self.chain);
        let outcome = match chain.node_key(entry) {
            Ok(Some(pinned)) if pinned == shown => Ok(true),
            Ok(Some(_)) => Ok(false),
            Ok(None) => chain.pin_node_key(entry, &shown).map(|()| true),
            Err(e) => Err(e),
        };
        drop(chain);
        match outcome {
            Ok(true) => {
                lock(&self.checked_for).insert(addr, entry.to_string());
                lock(&self.peers).push(Arc::new(peer));
            }
            Ok(false) => {
                peer.disconnect();
                lock(&self.key_changed).insert(entry.to_string(), shown);
            }
            Err(_) => {
                peer.disconnect();
                lock(&self.resting).insert(addr, Instant::now());
            }
        }
    }

    fn peers(&self) -> Vec<Arc<Peer>> {
        lock(&self.peers)
            .iter()
            .filter(|p| !p.is_closed())
            .cloned()
            .collect()
    }

    /// Drops a node. One that lied is not asked again for [`BAN_TIME`];
    /// one that failed rests for [`RETRY_AFTER`].
    fn drop_peer(&self, peer: &Peer, lied: bool) {
        peer.disconnect();
        lock(&self.peers).retain(|p| p.addr != peer.addr);
        let map = if lied { &self.banned } else { &self.resting };
        lock(map).insert(peer.addr, Instant::now());
    }

    /// Asks nodes in turn, from a random one, until one gives a checked
    /// answer. A node that lies is banned; one that fails is dropped.
    fn ask<T>(
        &self,
        mut question: impl FnMut(&Peer) -> Result<T, LightError>,
    ) -> Result<T, LightError> {
        self.connect();
        let peers = self.peers();
        if peers.is_empty() {
            return Err(self.none_usable());
        }
        let start = (random_u64() % peers.len() as u64) as usize;
        let mut last = None;
        for i in 0..peers.len() {
            let peer = &peers[(start + i) % peers.len()];
            match question(peer) {
                Ok(answer) => return Ok(answer),
                Err(e @ LightError::Invalid(_)) => {
                    self.drop_peer(peer, true);
                    last = Some(e);
                }
                Err(e @ LightError::Network(_)) => {
                    self.drop_peer(peer, false);
                    last = Some(e);
                }
                // Our own storage failing is not the node's fault.
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| LightError::Network("no node could answer".into())))
    }

    /// Asks nodes in turn, from a random one, until one has the answer.
    /// `Ok(None)` from a node means it doesn't have it (another may): no
    /// penalty. A node that lies is banned; one that fails is dropped.
    /// `Ok(None)` overall when no node had it.
    fn ask_any<T>(
        &self,
        mut question: impl FnMut(&Peer) -> Result<Option<T>, LightError>,
    ) -> Result<Option<T>, LightError> {
        self.connect();
        let peers = self.peers();
        if peers.is_empty() {
            return Ok(None);
        }
        let start = (random_u64() % peers.len() as u64) as usize;
        for i in 0..peers.len() {
            let peer = &peers[(start + i) % peers.len()];
            match question(peer) {
                Ok(Some(answer)) => return Ok(Some(answer)),
                Ok(None) => {}
                Err(LightError::Invalid(_)) => self.drop_peer(peer, true),
                Err(LightError::Network(_)) => self.drop_peer(peer, false),
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    /// One request whose reply `pick` accepts, or `None` if the node sent
    /// none: a node answers nothing for what it doesn't have, and the ping
    /// after the request shows that at once, without waiting out a timeout.
    fn one_reply<T>(
        &self,
        peer: &Peer,
        request: Message,
        pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<Option<T>, LightError> {
        let nonce = self.pings.fetch_add(1, Ordering::Relaxed);
        Ok(peer
            .request_batch(&[request], nonce, pick)?
            .into_iter()
            .next())
    }

    /// The votes `peer` says block `hash` (with `header`) carries, checked
    /// against the header, and its word on whether they cancelled the
    /// parent.
    fn votes_of(
        &self,
        peer: &Peer,
        hash: Hash256,
        header: &BlockHeader,
    ) -> Result<(Vec<Vote>, bool), LightError> {
        let (votes, tail, cancelled) = peer.request(&Message::GetVotes(hash), |msg| match msg {
            Message::Votes {
                block,
                votes,
                tail,
                parent_cancelled,
            } if block == hash => Some((votes, tail, parent_cancelled)),
            _ => None,
        })?;
        // The proof covers the stake changes too (header-v4 §5); deriving
        // stake roots from them is B6.
        if !tail_matches_header(header, &votes, &tail) {
            return Err(LightError::Invalid(format!(
                "{} sent votes that are not in the block",
                peer.addr
            )));
        }
        // Fewer than 3 rejects can never cancel: a claim otherwise is a lie.
        let rejects = votes.iter().filter(|v| !v.approve).count();
        if cancelled && rejects < 3 {
            return Err(LightError::Invalid(format!(
                "{} claims a cancellation the votes cannot make",
                peer.addr
            )));
        }
        Ok((votes, cancelled))
    }

    /// The stake root the client derived (or bootstrapped) for the voter
    /// period starting at `hash`, if it holds one (header-v4 §4.4).
    pub fn derived_root(&self, hash: &Hash256) -> Result<Option<StakeRoot>, LightError> {
        Ok(lock(&self.chain).period(hash)?.map(|state| state.root))
    }

    /// The assumed checkpoint's height, if the client started from it
    /// rather than from genesis (header-v4 §4.1).
    pub fn started_from(&self) -> Result<Option<u64>, LightError> {
        lock(&self.chain).started_from()
    }

    /// Whether the start from the assumed checkpoint is off for this run:
    /// its stake set proved too big for this client, or
    /// [`TOO_BIG_QUORUM`] nodes said so.
    pub fn checkpoint_start_off(&self) -> bool {
        self.no_bootstrap.load(Ordering::Relaxed)
    }

    /// Why deriving the period starting at `hash` failed, if it did.
    /// The finality state this client derived for the period starting at
    /// block `hash` (`finality.md` §14), at its snapshot point: what it
    /// shows as justified and final comes from here. `None` if not
    /// derived, or started from an assumed checkpoint.
    pub fn derived_finality(
        &self,
        hash: &Hash256,
    ) -> Result<Option<keystead_consensus::ffg_state::FfgState>, LightError> {
        Ok(lock(&self.chain).period(hash)?.and_then(|p| p.ffg))
    }

    /// The height of the newest checkpoint this client's own finality
    /// state calls final (`finality.md` §10, §14), from the newest period
    /// it has derived on the followed chain: a block below it is final.
    /// Up to a period behind the node's view; 0 while nothing is final or
    /// no period's state is derived yet.
    pub fn final_height(&self) -> Result<u64, LightError> {
        let chain = lock(&self.chain);
        let params = chain.params();
        let vp = params.voter_period;
        let (tip, _) = chain.tip()?;
        // Periods are kept only so far below the tip (as for burns).
        let steps = params.light_max_reorg() / vp + 3;
        let mut height = tip - tip % vp;
        for _ in 0..steps {
            if let Some(hash) = chain.hash_at(height)? {
                if let Some(ffg) = chain.period(&hash)?.and_then(|p| p.ffg) {
                    return Ok(ffg
                        .finalized
                        .epoch
                        .saturating_mul(params.ffg.checkpoint_interval));
                }
            }
            let Some(lower) = height.checked_sub(vp) else {
                break;
            };
            height = lower;
        }
        Ok(0)
    }

    pub fn derivation_failure(&self, hash: &Hash256) -> Result<Option<String>, LightError> {
        Ok(lock(&self.chain)
            .derivation(hash)?
            .map(|(_, detail)| detail))
    }

    /// The votes and stake changes held for a block, proven against its
    /// header (header-v4 §5).
    pub fn proven_tail(&self, hash: &Hash256) -> Result<Option<ProvenTail>, LightError> {
        lock(&self.chain).tail(hash)
    }

    /// Brings the client's own record of stakes up to date and decides which
    /// branch to follow (header-v4 §4.4, §4.5). The branches worth
    /// checking are the most-work one and the best one extending the
    /// followed tip. Each is checked as far as its proofs allow: blocks'
    /// votes, then period by period the stake roots. The client then
    /// follows the branch with the most work it has fully checked, within
    /// the reorganisation limits. A heavier branch that isn't settled stays
    /// pending and doesn't stall the client.
    pub fn sync_stakes(&self) -> Result<(), LightError> {
        let _one_at_a_time = lock(&self.syncing);
        let mut approval = None;
        let mut mismatch = None;
        let mut floors = Vec::new();
        // Every branch view is relative to the followed chain, so following
        // one makes the others stale: they are rebuilt after each follow.
        // Held block 1s are asked for again, apart from the candidates
        // (review M-B): released once one arrives and checks out.
        for one in self.held_to_retry()? {
            self.check_block_one(&one)?;
        }
        'rounds: for _ in 0..MAX_FOLLOWS {
            for branch in self.candidate_branches()? {
                // Never followable without its beacon: skip the costlier
                // checks below (review L-6).
                if !self.launch_beacon_ok(&branch)? {
                    continue;
                }
                self.bootstrap(&branch)?;
                self.check_branch(&branch)?;
                floors.push(self.floor(&branch)?);
                match self.try_follow(&branch)? {
                    Follow::Followed => continue 'rounds,
                    Follow::NeedsApproval(status) => {
                        approval.get_or_insert(status);
                    }
                    Follow::Nothing => {}
                }
                if let Some(height) = self.mismatch_on(&branch)? {
                    mismatch.get_or_insert(height);
                }
            }
            break;
        }
        *lock(&self.upgrade_warning) = mismatch;
        // Where it stands now that it has followed what it could.
        let status = match approval {
            Some(status) => status,
            None => match self.heavier_than_followed()? {
                Some(height) => BranchStatus::HeavierPending { height },
                None => BranchStatus::UpToDate,
            },
        };
        // Whatever the followed chain now is, its recent blocks' votes are
        // checked (they decide cancellations the wallet sees).
        let followed = Branch::followed(&lock(&self.chain))?;
        self.check_branch(&followed)?;
        *lock(&self.branch_status) = status;
        // Keep what the followed chain, and every branch still pending, may
        // need.
        floors.push(self.floor(&followed)?);
        let floor = floors.into_iter().min().unwrap_or(0);
        lock(&self.chain).prune_below(floor)
    }

    /// The first block of a period on `branch` whose derived root didn't
    /// match with every proof present, if there is one.
    fn mismatch_on(&self, branch: &Branch) -> Result<Option<u64>, LightError> {
        let chain = lock(&self.chain);
        let vp = chain.params().voter_period;
        let mut height = branch.height - branch.height % vp;
        loop {
            if let Some(hash) = branch.hash_at(&chain, height)? {
                if let Some((status, _)) = chain.derivation(&hash)? {
                    return Ok((status == DERIVATION_MISMATCH).then_some(height));
                }
                if chain.period(&hash)?.is_some() {
                    return Ok(None);
                }
            }
            if height == 0 {
                return Ok(None);
            }
            height -= vp;
        }
    }

    /// The first block of a period whose derived stake root differs from
    /// the headers' with every proof present (header-v4 §4.4): that branch
    /// stays pending, and the app should say an update may be needed (a
    /// rule this version doesn't know may apply).
    pub fn upgrade_warning(&self) -> Option<u64> {
        *lock(&self.upgrade_warning)
    }

    /// The voters governing votes on `block` (header-v4 §4.3), from the
    /// client's own state; `None` while that state isn't derived.
    pub fn governing_voters(&self, block: &Hash256) -> Result<Option<Snapshot>, LightError> {
        let chain = lock(&self.chain);
        let Some(height) = chain.height_of(block)? else {
            return Ok(None);
        };
        governing_snapshot(&chain, block, height)
    }

    /// The height of the most-work valid branch's tip, if it has more work
    /// than the followed tip.
    fn heavier_than_followed(&self) -> Result<Option<u64>, LightError> {
        let chain = lock(&self.chain);
        let (_, followed_tip) = chain.tip()?;
        let current = chain.work(&followed_tip)?.map(|(h, w)| (w, h));
        for tip in chain.tips(MAX_TIPS)? {
            match Branch::ending_at(&chain, &tip)? {
                None => continue,
                Some(branch) if held_branch(&chain, &branch)? => continue,
                Some(_) => {}
            }
            let Some((height, work)) = chain.work(&tip)? else {
                continue;
            };
            return Ok((Some((work, height)) > current).then_some(height));
        }
        Ok(None)
    }

    /// The branches worth checking (header-v4 §4.4): every valid tip with
    /// more work than the followed one, most work first, up to
    /// [`MAX_CANDIDATES`]. A heavier branch that never settles then doesn't
    /// keep the client from an ordinary reorganisation, or from extending.
    fn candidate_branches(&self) -> Result<Vec<Branch>, LightError> {
        let peer_tips: Vec<Hash256> = lock(&self.peer_tips).values().copied().collect();
        let chain = lock(&self.chain);
        let (_, followed_tip) = chain.tip()?;
        let current = chain.work(&followed_tip)?.map(|(h, w)| (w, h));
        // The most-work tips, and the tip each node last showed: however
        // many heavier tips one node makes, the others' tips are always
        // considered (review M-B).
        let mut tips: Vec<((primitive_types::U512, u64), Hash256)> = Vec::new();
        for tip in chain.tips(MAX_TIPS)?.into_iter().chain(peer_tips) {
            if tip == followed_tip || tips.iter().any(|(_, t)| *t == tip) {
                continue;
            }
            if let Some((height, work)) = chain.work(&tip)? {
                if Some((work, height)) > current {
                    tips.push(((work, height), tip));
                }
            }
        }
        tips.sort_by_key(|t| std::cmp::Reverse(t.0));
        let mut out = Vec::new();
        for (_, tip) in tips {
            if out.len() >= MAX_CANDIDATES {
                break;
            }
            if let Some(branch) = Branch::ending_at(&chain, &tip)? {
                // A branch through a held block 1 takes no slot (review M-B).
                if !held_branch(&chain, &branch)? {
                    out.push(branch);
                }
            }
        }
        Ok(out)
    }

    /// The lowest height whose proofs `branch` may still need: a period
    /// back from the oldest block a reorganisation without the user may
    /// touch, or from the oldest period not derived yet.
    fn floor(&self, branch: &Branch) -> Result<u64, LightError> {
        let (vp, keep) = {
            let chain = lock(&self.chain);
            let params = chain.params();
            (
                params.voter_period,
                params.light_max_reorg() + 2 * params.voter_period,
            )
        };
        let recent = branch.height.saturating_sub(keep);
        Ok(match self.frontier(branch)? {
            Some(next) if next <= branch.height => recent.min(next - vp),
            _ => recent,
        })
    }

    /// Fetches what `branch` needs, checks its blocks' votes, and derives
    /// its periods' stake roots in turn, as far as the proofs allow.
    fn check_branch(&self, branch: &Branch) -> Result<(), LightError> {
        let vp = lock(&self.chain).params().voter_period;
        let recent = {
            let chain = lock(&self.chain);
            let params = chain.params();
            branch
                .height
                .saturating_sub(params.light_max_reorg() + 2 * params.voter_period)
        };
        // Following the branch needs every block above the fork checked.
        self.fetch_tails(branch, self.floor(branch)?.min(branch.fork))?;
        for _ in 0..MAX_DERIVE_ROUNDS {
            let Some(next) = self.frontier(branch)? else {
                break;
            };
            if next > branch.height {
                break;
            }
            self.check_held_votes(branch, next - vp, next)?;
            if !self.derive(branch, next)? {
                break;
            }
        }
        self.check_held_votes(branch, recent.min(branch.fork), branch.height)
    }

    /// The first block of the next voter period to derive on `branch`: one
    /// period past the highest that holds a state. `None` when that one's
    /// derivation failed, or nothing is held at all.
    fn frontier(&self, branch: &Branch) -> Result<Option<u64>, LightError> {
        let chain = lock(&self.chain);
        let vp = chain.params().voter_period;
        let mut height = branch.height - branch.height % vp;
        loop {
            if let Some(hash) = branch.hash_at(&chain, height)? {
                if let Some((status, _)) = chain.derivation(&hash)? {
                    drop(chain);
                    return Ok((status == DERIVATION_MISMATCH && self.untried_ffg(&hash)?)
                        .then_some(height));
                }
                if chain.period(&hash)?.is_some() {
                    return Ok(Some(height + vp));
                }
            }
            if height == 0 {
                return Ok(None);
            }
            height -= vp;
        }
    }

    /// Fetches and checks the votes and stake changes of every block on
    /// `branch` from `from` up that the client doesn't hold yet (header-v4
    /// §5), from whichever node has them. A reply that fails its proof gets
    /// the node banned. A block no node answers for stays without: its
    /// proofs are missing, which leaves it pending, never wrong (§4.4), and
    /// the next call asks again.
    pub fn fetch_tails(&self, branch: &Branch, from: u64) -> Result<(), LightError> {
        let mut from = from;
        let last = branch.height.min(from.saturating_add(MAX_CHECKS_PER_SYNC));
        while from <= last {
            let mut wanted: BTreeMap<Hash256, (u64, BlockHeader)> = BTreeMap::new();
            {
                let chain = lock(&self.chain);
                while from <= last && wanted.len() < TAIL_BATCH {
                    if let Some(hash) = branch.hash_at(&chain, from)? {
                        if chain.tail(&hash)?.is_none() {
                            if let Some(header) = chain.header(&hash)? {
                                wanted.insert(hash, (from, header));
                            }
                        }
                    }
                    from += 1;
                }
            }
            if wanted.is_empty() {
                continue;
            }
            // Node by node until each has its proof: a node on another
            // branch answers only for the blocks it has.
            self.connect();
            let mut liars = 0;
            for peer in self.peers() {
                if wanted.is_empty() {
                    break;
                }
                let requests: Vec<Message> = wanted.keys().map(|h| Message::GetVotes(*h)).collect();
                let nonce = self.pings.fetch_add(1, Ordering::Relaxed);
                let replies = match peer.request_batch(&requests, nonce, |msg| match msg {
                    Message::Votes {
                        block, votes, tail, ..
                    } if wanted.contains_key(&block) => Some((block, ProvenTail { votes, tail })),
                    _ => None,
                }) {
                    Ok(replies) => replies,
                    Err(LightError::Network(_)) => {
                        self.drop_peer(&peer, false);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                // Under whatever leaf count each reply gives: counts aren't
                // pinned (header-v4 §5).
                let lied = replies.iter().any(|(block, proven)| {
                    !tail_matches_header(&wanted[block].1, &proven.votes, &proven.tail)
                });
                if lied {
                    self.drop_peer(&peer, true);
                    liars += 1;
                    continue;
                }
                let chain = lock(&self.chain);
                for (block, proven) in &replies {
                    chain.store_tail(block, wanted[block].0, proven)?;
                }
                drop(chain);
                for (block, _) in replies {
                    wanted.remove(&block);
                }
            }
            // Every node lied: the sync fails (no honest node to be had).
            if liars > 0 && self.peers().is_empty() {
                return Err(LightError::Invalid(
                    "every node sent votes or stake changes that are not in the block".into(),
                ));
            }
        }
        Ok(())
    }

    /// Checks the votes of every block on `branch` from `from` up to `to`
    /// whose child's tail is held and whose governing snapshot is derived
    /// (header-v4 §4.2, §4.3), and records the outcome. Others wait: their
    /// votes are pending, never judged on a node's word.
    fn check_held_votes(&self, branch: &Branch, from: u64, to: u64) -> Result<(), LightError> {
        let chain = lock(&self.chain);
        let params = chain.params();
        // One decoded snapshot, and the banned keys known there, per period
        // start, not one per block.
        type Governed = Option<(Snapshot, BTreeSet<keystead_consensus::bls::FfgKey>)>;
        let mut snapshots: BTreeMap<Option<Hash256>, Governed> = BTreeMap::new();
        let last = to
            .min(branch.height)
            .min(from.saturating_add(MAX_CHECKS_PER_SYNC));
        for height in from..last {
            let (Some(voted), Some(child)) = (
                branch.hash_at(&chain, height)?,
                branch.hash_at(&chain, height + 1)?,
            ) else {
                continue;
            };
            if chain.vote_check(&child)?.is_some() {
                continue;
            }
            let (Some(voted_block), Some(child_header)) =
                (VotedBlock::stored(&chain, &voted)?, chain.header(&child)?)
            else {
                continue;
            };
            // A view that went stale (it moved under us) never judges a
            // child against another block's votes.
            if child_header.prev_hash != voted {
                continue;
            }
            let Some(tail) = chain.tail(&child)? else {
                continue;
            };
            let period = match governing_period(&chain, &voted, height)? {
                Governing::Empty => None,
                Governing::At(hash) => Some(hash),
            };
            let snapshot = match snapshots.entry(period) {
                std::collections::btree_map::Entry::Occupied(held) => held.into_mut(),
                std::collections::btree_map::Entry::Vacant(slot) => slot.insert(match period {
                    None => Some((Snapshot::default(), BTreeSet::new())),
                    Some(hash) => chain.period(&hash)?.as_ref().map(|state| {
                        let banned = state
                            .ffg
                            .as_ref()
                            .map(|f| f.banned.iter().copied().collect())
                            .unwrap_or_default();
                        (snapshot_of(state), banned)
                    }),
                }),
            };
            let Some((snapshot, banned)) = snapshot.as_ref() else {
                continue;
            };
            let outcome = judge_child(
                &voted_block,
                &child_header,
                &tail.votes,
                &tail.tail.changes,
                banned,
                snapshot,
                params,
            );
            chain.store_vote_check(&child, height + 1, outcome)?;
        }
        Ok(())
    }

    /// Derives the state fixed at the voter period's first block at
    /// `height` on `branch` (header-v4 §4.4). `true` if it matched and is
    /// stored; `false` if something is missing (pending) or it failed
    /// (recorded).
    fn derive(&self, branch: &Branch, height: u64) -> Result<bool, LightError> {
        let e_hash = branch.hash_at(&lock(&self.chain), height)?;
        if let Some(e_hash) = e_hash {
            let tried = lock(&self.pending_since).get(&e_hash).copied();
            if tried.is_some_and(|at| at.elapsed() < PENDING_RETRY) {
                return Ok(false);
            }
        }
        let derived = self.derive_now(branch, height)?;
        if let Some(e_hash) = e_hash {
            let mut pending = lock(&self.pending_since);
            if derived {
                pending.remove(&e_hash);
            } else {
                pending.insert(e_hash, Instant::now());
            }
        }
        Ok(derived)
    }

    fn derive_now(&self, branch: &Branch, height: u64) -> Result<bool, LightError> {
        let gathered = {
            let chain = lock(&self.chain);
            let vp = chain.params().voter_period;
            gather_window(&chain, branch, height, vp)?
        };
        let Some(gathered) = gathered else {
            return Ok(false);
        };
        let Gathered {
            e_hash,
            e_header,
            previous,
            mut window,
            proofs,
            ended_voters,
            invalid,
            finality_leaves,
        } = gathered;
        if let Some(detail) = invalid {
            lock(&self.chain).store_derivation(&e_hash, height, DERIVATION_INVALID, &detail)?;
            return Ok(false);
        }
        // With no finality state to apply evidence to (only a store written
        // before `StakeSet` pages carried it), burns can't be followed:
        // pending, rather than derive a stake set that keeps burned stakes
        // (f7 review H1). A start from an assumed checkpoint has the state,
        // rebuilt to the root (pre-testnet gate, protocol 25).
        let own_finality = previous.ffg.is_some();
        let no_evidence = keystead_consensus::ffg::evidence_leaf(&[]);
        if !own_finality && finality_leaves.values().any(|(_, e)| *e != no_evidence) {
            return Ok(false);
        }
        // No node could give the whole window: pending.
        let Some((transactions, ffg)) = self.fetch_stake_diff(&e_hash, &window, &proofs)? else {
            return Ok(false);
        };
        // Each block's attestations and evidence, checked against its
        // proven leaves (`finality.md` §14), unless both are empty.
        if own_finality && !self.fetch_finality_data(&mut window, &finality_leaves)? {
            return Ok(false);
        }
        let params = lock(&self.chain).params();
        // The chain is locked per lookup, not for the whole derivation, so
        // peers and the wallet aren't held up behind signature checks (f7
        // review M4); a failed lookup fails the derivation (review L6).
        let derive = |ffg: &Hash256| -> Result<Derived, LightError> {
            let on_branch = OnBranch {
                chain: &self.chain,
                branch,
                failed: std::cell::RefCell::new(None),
            };
            let derived = derive_period(
                &previous,
                &window,
                &transactions,
                &ended_voters,
                height,
                &e_header.stake_root,
                ffg,
                &on_branch,
                params,
            );
            match on_branch.failed.into_inner() {
                Some(e) => Err(e),
                None => Ok(derived),
            }
        };
        let mut derived = derive(&ffg)?;
        lock(&self.ffg_tried).entry(e_hash).or_default().insert(ffg);
        if own_finality {
            lock(&self.ffg_derived).insert(e_hash);
        } else if matches!(derived, Derived::Mismatch(_)) {
            // From an assumed checkpoint the root's finality-state field is
            // the one input taken as served: one node's wrong value must
            // not stall the honest chain. Every node's value for the
            // period is tried; a mismatch stands only when none rebuilds
            // the header's root.
            for other in self.period_ffg_values(&e_hash) {
                if !lock(&self.ffg_tried)
                    .entry(e_hash)
                    .or_default()
                    .insert(other)
                {
                    continue;
                }
                let retried = derive(&other)?;
                if !matches!(retried, Derived::Mismatch(_)) {
                    derived = retried;
                    break;
                }
            }
        }
        let chain = lock(&self.chain);
        match derived {
            Derived::Matches(state) => {
                chain.store_period(&e_hash, height, &state)?;
                Ok(true)
            }
            Derived::Missing(_) => Ok(false),
            Derived::Invalid(detail) => {
                chain.store_derivation(&e_hash, height, DERIVATION_INVALID, &detail)?;
                Ok(false)
            }
            Derived::Mismatch(root) => {
                let detail = format!("derived root {} differs from the header's", root.hash());
                chain.store_derivation(&e_hash, height, DERIVATION_MISMATCH, &detail)?;
                Ok(false)
            }
        }
    }

    /// How far `branch` is fully checked above the followed chain: every
    /// block's carried votes valid and its period's root derived (or below
    /// the assumed checkpoint, which the release vouches for). A block
    /// proven wrong is marked invalid, so its branch is never chosen again.
    /// `None` if nothing above the fork is checked.
    fn checked_to(&self, branch: &Branch) -> Result<Option<(u64, Hash256)>, LightError> {
        let chain = lock(&self.chain);
        let params = chain.params();
        let vp = params.voter_period;
        let mut checked = None;
        let mut start = branch.fork + 1;
        if let Some(c) = params.assumed_checkpoint {
            // Never a branch without the release's checkpoint (header-v4
            // §4.1): nothing on one that hasn't reached it, or that
            // reached its height with another block, is followed.
            if branch.height < c.height || branch.hash_at(&chain, c.height)? != Some(c.hash) {
                return Ok(None);
            }
            if c.height > branch.fork {
                checked = Some((c.height, c.hash));
                start = c.height + 1;
            }
        }
        for height in start..=branch.height {
            let Some(hash) = branch.hash_at(&chain, height)? else {
                break;
            };
            match chain.vote_check(&hash)? {
                None => break,
                Some(Outcome::Invalid) => {
                    chain.mark_invalid(&hash)?;
                    break;
                }
                Some(_) => {}
            }
            let Some(period_start) = branch.hash_at(&chain, height - height % vp)? else {
                break;
            };
            if let Some((status, _)) = chain.derivation(&period_start)? {
                if status == DERIVATION_INVALID {
                    chain.mark_invalid(&period_start)?;
                }
                // A mismatch stays pending: never followed, not invalid.
                break;
            }
            if chain.period(&period_start)?.is_none() {
                break;
            }
            checked = Some((height, hash));
        }
        Ok(checked)
    }

    /// Whether `branch`'s block 1 carries the launch beacon (ADR 0126), as
    /// a full node checks it: a header chain mined before the beacon was
    /// published (a pre-mine) has none, so it is never followed. Fetched once
    /// per block 1 and checked against its header; a block 1 that fails is
    /// marked invalid. One no server sends is held out of the most-work
    /// header (not called invalid) and asked for again next round, so a
    /// server withholding its block 1 can't keep the client from a lighter
    /// honest chain (review M-A). True on a network without a beacon, on a
    /// branch not yet past genesis, when block 1 is on the followed chain
    /// (checked when it was followed; review L-2), and where block 1's
    /// header isn't kept (a client started from a release checkpoint).
    fn launch_beacon_ok(&self, branch: &Branch) -> Result<bool, LightError> {
        let one = {
            let chain = lock(&self.chain);
            match block_one_to_check(&chain, branch)? {
                Some(one) => one,
                None => return Ok(true),
            }
        };
        if lock(&self.beacon_checked).contains(&one) {
            return Ok(true);
        }
        self.check_block_one(&one)
    }

    /// The held block 1s to ask for again this round (review M-C): first
    /// those on the branches to the nodes' own tips, so an honest block 1
    /// held during an outage is asked for as soon as its node is back, then
    /// up to [`MAX_CANDIDATES`] of the rest from a random place, so no
    /// choice of hashes keeps one from ever being asked again.
    fn held_to_retry(&self) -> Result<Vec<Hash256>, LightError> {
        let peer_tips: Vec<Hash256> = lock(&self.peer_tips).values().copied().collect();
        let chain = lock(&self.chain);
        let mut out = Vec::new();
        for tip in peer_tips {
            if chain.height_of(&tip)?.is_none() {
                continue;
            }
            if let Some(branch) = Branch::ending_at(&chain, &tip)? {
                if let Some(one) = block_one_to_check(&chain, &branch)? {
                    if chain.is_held(&one) && !out.contains(&one) {
                        out.push(one);
                    }
                }
            }
        }
        let rest: Vec<Hash256> = chain
            .held(usize::MAX)
            .into_iter()
            .filter(|one| !out.contains(one))
            .collect();
        if !rest.is_empty() {
            let start = (random_u64() % rest.len() as u64) as usize;
            for i in 0..rest.len().min(MAX_CANDIDATES) {
                out.push(rest[(start + i) % rest.len()]);
            }
        }
        Ok(out)
    }

    /// Fetches block 1 `one` and checks its launch beacon: released and
    /// remembered if it carries it, marked invalid if not, held if no
    /// server sends it (review M-A). Whether it carries it.
    fn check_block_one(&self, one: &Hash256) -> Result<bool, LightError> {
        // Its header comes from the stored branch; missing, it isn't
        // checked, so it isn't followed (fifth review, hardening).
        let Some(header) = lock(&self.chain).header(one)? else {
            return Ok(false);
        };
        // A node without it answers nothing, seen at once by the ping after
        // the request: no wait, no penalty (review M-A). One that sends a
        // block not matching the header is lying.
        let block = self.ask_any(|peer| {
            let got = self.one_reply(peer, Message::GetData(vec![*one]), |msg| match msg {
                Message::Block(b) if b.id() == *one => Some(*b),
                _ => None,
            })?;
            match got {
                Some(b) if b.header != header || b.compute_merkle_root() != header.merkle_root => {
                    Err(LightError::Invalid(format!(
                        "{} sent a block 1 that does not match its header",
                        peer.addr
                    )))
                }
                other => Ok(other),
            }
        })?;
        let mut chain = lock(&self.chain);
        let Some(block) = block else {
            chain.hold(one)?;
            return Ok(false);
        };
        chain.release(one);
        if keystead_consensus::validate::block_one_carries_launch_beacon(&block, chain.params()) {
            lock(&self.beacon_checked).insert(*one);
            Ok(true)
        } else {
            chain.mark_invalid(one)?;
            Ok(false)
        }
    }

    /// Follows `branch` as far as it is checked, if that has more work
    /// than the followed tip and is within the reorganisation limits, or
    /// the user approved the fork (header-v4 §4.4, §4.5).
    fn try_follow(&self, branch: &Branch) -> Result<Follow, LightError> {
        if !self.launch_beacon_ok(branch)? {
            return Ok(Follow::Nothing);
        }
        let checked = self.checked_to(branch)?;
        let mut chain = lock(&self.chain);
        let params = chain.params();
        let (followed_height, followed_tip) = chain.tip()?;
        let work = |hash: &Hash256| -> Result<(primitive_types::U512, u64), LightError> {
            let (height, work) = chain
                .work(hash)?
                .ok_or_else(|| LightError::Corrupt("a header is missing".into()))?;
            Ok((work, height))
        };
        let current = work(&followed_tip)?;
        let Some((to, to_hash)) = checked else {
            return Ok(Follow::Nothing);
        };
        if work(&to_hash)? <= current {
            return Ok(Follow::Nothing);
        }
        let fork_hash = chain
            .hash_at(branch.fork)?
            .ok_or_else(|| LightError::Corrupt("the fork is missing".into()))?;
        let mut used_approval = false;
        if let Some(reason) = needs_approval(followed_height, branch.fork, to, params) {
            // Approved for this fork up to a tip this branch has reached
            // (blocks may have come on top since).
            let approved = lock(&self.approved).iter().copied().collect::<Vec<_>>();
            let mut covered = false;
            for (fork, tip) in approved {
                if fork != fork_hash {
                    continue;
                }
                if let Some(height) = chain.height_of(&tip)? {
                    // A block of the branch itself, above the fork.
                    if height > branch.fork
                        && height <= to
                        && branch.hash_at(&chain, height)? == Some(tip)
                    {
                        covered = true;
                    }
                }
            }
            if !covered {
                return Ok(Follow::NeedsApproval(BranchStatus::NeedsApproval {
                    fork: fork_hash,
                    fork_height: branch.fork,
                    tip: to_hash,
                    tip_height: to,
                    reason,
                }));
            }
            used_approval = true;
        }
        // Coming back after too long away (header-v4 §4.5): stake-verified
        // only if enough independent nodes agree on the tip.
        let tip_time = chain
            .header(&followed_tip)?
            .ok_or_else(|| LightError::Corrupt("the followed tip is missing".into()))?
            .time;
        if is_stale(tip_time, now_secs(), params) {
            let peers: Vec<(SocketAddr, Hash256)> = lock(&self.peer_tips)
                .iter()
                .map(|(a, h)| (*a, *h))
                .collect();
            if agreeing_groups(&chain, &peers, &to_hash)? < STALE_QUORUM {
                chain.set_work_only_from(followed_height + 1)?;
            }
        }
        chain.follow(&to_hash)?;
        // An approval is for one reorganisation: used, it is gone. An
        // ordinary follow (an extension, or a reorganisation within the
        // limits) leaves a waiting approval alone.
        if used_approval {
            lock(&self.approved).clear();
        }
        Ok(Follow::Followed)
    }

    /// Where the client stands on the branches it knows (header-v4 §4.4,
    /// §4.5), as of the last sync.
    pub fn branch_status(&self) -> BranchStatus {
        *lock(&self.branch_status)
    }

    /// The user approves following the branch that parts from the
    /// followed chain at `fork` up to `tip` (from
    /// [`BranchStatus::NeedsApproval`]); it is followed at the next sync if
    /// it still reaches `tip`. Used once.
    pub fn approve_fork(&self, fork: Hash256, tip: Hash256) {
        lock(&self.approved).insert((fork, tip));
        *lock(&self.last_headers) = None;
    }

    /// Whether the followed chain counts as stake-verified, or only proof
    /// of work: followed after too long away without enough independent
    /// nodes agreeing, and not yet covered by a release checkpoint
    /// (header-v4 §4.5).
    pub fn chain_label(&self) -> Result<ChainLabel, LightError> {
        let chain = lock(&self.chain);
        let covered = chain.params().assumed_checkpoint.map_or(0, |c| c.height);
        Ok(match chain.work_only_from()? {
            Some(from) if from > covered => ChainLabel::ProofOfWorkOnly { from },
            _ => ChainLabel::StakeVerified,
        })
    }

    /// Whether the client's starting checkpoint is older than 90 days, so
    /// the app should be updated (header-v4 §4.1). Never on regtest.
    pub fn checkpoint_outdated(&self, now: u64) -> Result<bool, LightError> {
        let chain = lock(&self.chain);
        let params = chain.params();
        let Some(max_age) = checkpoint_max_age(params) else {
            return Ok(false);
        };
        let time = match params.assumed_checkpoint {
            Some(c) => chain
                .header(&c.hash)?
                .map_or(params.genesis_time, |h| h.time),
            None => params.genesis_time,
        };
        Ok(now.saturating_sub(time) > max_age)
    }

    /// The stake transactions of the window before `period_start`, from one
    /// node, checked as header-v4 §5 says. Entries out of (height, index)
    /// order, a transaction twice, one its block's stake-change leaf
    /// doesn't name, or too many pages get the node banned. A branch that
    /// doesn't prove under the block's tail count, or entries the leaves
    /// name that are left out, are missing proofs: the next node is asked.
    fn fetch_stake_diff(
        &self,
        period_start: &Hash256,
        window: &[WindowBlock],
        proofs: &BTreeMap<u64, (Hash256, u32)>,
    ) -> Result<Option<FetchedDiff>, LightError> {
        let blocks: BTreeMap<u64, &WindowBlock> = window.iter().map(|b| (b.height, b)).collect();
        let max_pages = u32::try_from(window.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(PAGES_PER_BLOCK)
            .saturating_add(1);
        self.ask_any(|peer| {
            let mut out: BTreeMap<u64, Vec<Tx>> = BTreeMap::new();
            let mut last_key: Option<(u64, u32)> = None;
            let mut seen = BTreeSet::new();
            let mut period_ffg = None;
            for page in 0..=max_pages {
                let Some((last, ffg, entries)) = self.one_reply(
                    peer,
                    Message::GetStakeDiff {
                        period_start: *period_start,
                        page,
                    },
                    |msg| match msg {
                        Message::StakeDiff {
                            period_start: p,
                            page: n,
                            last,
                            ffg,
                            entries,
                        } if p == *period_start && n == page => Some((last, ffg, entries)),
                        _ => None,
                    },
                )?
                else {
                    // This node doesn't have the period (another branch).
                    return Ok(None);
                };
                // One value on every page; the root then checks it.
                if *period_ffg.get_or_insert(ffg) != ffg {
                    return Err(LightError::Invalid(format!(
                        "{} sent stake diff pages that disagree",
                        peer.addr
                    )));
                }
                for entry in entries {
                    let lied = |what: &str| {
                        LightError::Invalid(format!("{} sent a stake diff {what}", peer.addr))
                    };
                    let key = (entry.height, entry.index);
                    if last_key.is_some_and(|k| key <= k) {
                        return Err(lied("out of order"));
                    }
                    last_key = Some(key);
                    // Twice in one block is a lie. In two blocks it isn't: a
                    // transaction in a cancelled block is mined again.
                    let txid = entry.tx.txid();
                    if !seen.insert((entry.height, txid)) {
                        return Err(lied("with a transaction twice in a block"));
                    }
                    let (Some(block), Some(&(merkle_root, leaves))) =
                        (blocks.get(&entry.height), proofs.get(&entry.height))
                    else {
                        return Err(lied("outside the window"));
                    };
                    if !named_by(&entry.tx, &block.changes) {
                        return Err(lied(
                            "with a transaction its block's stake changes don't name",
                        ));
                    }
                    let proven = merkle_root_from_branch(
                        &entry.tx.wtxid(),
                        entry.index as usize,
                        leaves as usize,
                        &entry.branch,
                    ) == Some(merkle_root);
                    if !proven {
                        // The count held with the block's tail isn't pinned
                        // (§5): another node's tail may use another one. This
                        // node's own tail gives the count its branches use.
                        let Some(theirs) = self.tail_from(peer, &block.hash)? else {
                            return Ok(None);
                        };
                        let proves = merkle_root_from_branch(
                            &entry.tx.wtxid(),
                            entry.index as usize,
                            theirs.tail.leaves as usize,
                            &entry.branch,
                        ) == Some(merkle_root);
                        if !proves {
                            // Not proof of a lie either: another node is
                            // asked.
                            return Ok(None);
                        }
                        lock(&self.chain).store_tail(&block.hash, entry.height, &theirs)?;
                    }
                    out.entry(entry.height).or_default().push(entry.tx);
                }
                if last {
                    for block in window {
                        let txs = out.get(&block.height).map_or(&[][..], Vec::as_slice);
                        if !covers(txs, &block.changes) {
                            // Entries left out: missing, not wrong; another
                            // node is asked.
                            return Ok(None);
                        }
                    }
                    return Ok(Some((out, ffg)));
                }
            }
            Err(LightError::Invalid(format!(
                "{} sent more stake diff pages than the window could hold",
                peer.addr
            )))
        })
    }

    /// Whether a connected node now offers a finality-state value for the
    /// mismatched period at `hash` not yet tried; if so the mismatch is
    /// forgotten, to be derived again. Asked at most every
    /// [`PENDING_RETRY`].
    fn untried_ffg(&self, hash: &Hash256) -> Result<bool, LightError> {
        let last = lock(&self.pending_since).get(hash).copied();
        if last.is_some_and(|at| at.elapsed() < PENDING_RETRY) {
            return Ok(false);
        }
        lock(&self.pending_since).insert(*hash, Instant::now());
        if lock(&self.ffg_derived).contains(hash) {
            return Ok(false);
        }
        let tried = lock(&self.ffg_tried).get(hash).cloned().unwrap_or_default();
        if self.period_ffg_values(hash).is_subset(&tried) {
            return Ok(false);
        }
        lock(&self.chain).clear_derivation(hash)?;
        lock(&self.pending_since).remove(hash);
        Ok(true)
    }

    /// Each connected node's value for the finality-state field of the root
    /// at `period_start` (the first `StakeDiff` page carries it), distinct.
    fn period_ffg_values(&self, period_start: &Hash256) -> BTreeSet<Hash256> {
        let mut values = BTreeSet::new();
        for peer in self.peers() {
            let reply = self.one_reply(
                &peer,
                Message::GetStakeDiff {
                    period_start: *period_start,
                    page: 0,
                },
                |msg| match msg {
                    Message::StakeDiff {
                        period_start: p,
                        page: 0,
                        ffg,
                        ..
                    } if p == *period_start => Some(ffg),
                    _ => None,
                },
            );
            if let Ok(Some(ffg)) = reply {
                values.insert(ffg);
            }
        }
        values
    }

    /// Fills in each window block's attestations and evidence, asking any
    /// node, and checks them against the block's proven leaves: a node
    /// whose data doesn't match lied. `false` while some block's data
    /// can't be had.
    fn fetch_finality_data(
        &self,
        window: &mut [WindowBlock],
        leaves: &BTreeMap<u64, (Hash256, Hash256)>,
    ) -> Result<bool, LightError> {
        let empty = (
            keystead_consensus::ffg::attestations_leaf(&[]),
            keystead_consensus::ffg::evidence_leaf(&[]),
        );
        for block in window.iter_mut() {
            let Some(&(attestations_leaf, evidence_leaf)) = leaves.get(&block.height) else {
                return Ok(false);
            };
            if (attestations_leaf, evidence_leaf) == empty {
                continue;
            }
            let hash = block.hash;
            let got = self.ask_any(|peer| {
                let Some((attestations, evidence)) =
                    self.one_reply(peer, Message::GetFinalityData(hash), |msg| match msg {
                        Message::FinalityData {
                            block,
                            attestations,
                            evidence,
                        } if block == hash => Some((attestations, evidence)),
                        _ => None,
                    })?
                else {
                    return Ok(None);
                };
                if keystead_consensus::ffg::attestations_leaf(&attestations) != attestations_leaf
                    || keystead_consensus::ffg::evidence_leaf(&evidence) != evidence_leaf
                {
                    return Err(LightError::Invalid(format!(
                        "{} sent finality data that isn't in the block",
                        peer.addr
                    )));
                }
                Ok(Some((attestations, evidence)))
            })?;
            let Some((attestations, evidence)) = got else {
                return Ok(false);
            };
            block.attestations = attestations;
            block.evidence = evidence;
        }
        Ok(true)
    }

    /// `peer`'s tail for `block`, checked against its header; `None` if it
    /// has none. A tail that doesn't prove is a lie.
    fn tail_from(&self, peer: &Peer, block: &Hash256) -> Result<Option<ProvenTail>, LightError> {
        let Some(header) = lock(&self.chain).header(block)? else {
            return Ok(None);
        };
        let Some(proven) = self.one_reply(peer, Message::GetVotes(*block), |msg| match msg {
            Message::Votes {
                block: b,
                votes,
                tail,
                ..
            } if b == *block => Some(ProvenTail { votes, tail }),
            _ => None,
        })?
        else {
            return Ok(None);
        };
        if !tail_matches_header(&header, &proven.votes, &proven.tail) {
            return Err(LightError::Invalid(format!(
                "{} sent votes or stake changes that are not in the block",
                peer.addr
            )));
        }
        Ok(Some(proven))
    }

    /// Starts from the assumed checkpoint, if the network has one and the
    /// best chain reaches it (header-v4 §4.1): fetches both stake sets
    /// and rebuilds each root exactly. Without it, or while no node serves
    /// the sets, the client derives from genesis instead, which is slower
    /// but the same.
    fn bootstrap(&self, branch: &Branch) -> Result<(), LightError> {
        if self.no_bootstrap.load(Ordering::Relaxed) {
            return Ok(());
        }
        let (checkpoint, previous_hash, c_root) = {
            let chain = lock(&self.chain);
            let params = chain.params();
            let Some(c) = params.assumed_checkpoint else {
                return Ok(());
            };
            if c.height < params.voter_period
                || branch.hash_at(&chain, c.height)? != Some(c.hash)
                || chain.period(&c.hash)?.is_some()
                || chain.derivation(&c.hash)?.is_some()
            {
                return Ok(());
            }
            let Some(previous) = branch.hash_at(&chain, c.height - params.voter_period)? else {
                return Ok(());
            };
            let Some(header) = chain.header(&c.hash)? else {
                return Ok(());
            };
            (c, previous, header.stake_root)
        };
        // No node keeps the sets: derive from genesis instead.
        let Some(previous) = self.fetch_stake_set(&checkpoint.root.hash())? else {
            return Ok(());
        };
        let Some(at_checkpoint) = self.fetch_stake_set(&c_root)? else {
            return Ok(());
        };
        let chain = lock(&self.chain);
        let params = chain.params();
        let vp = params.voter_period;
        // The period before only serves as the checkpoint's voters: no
        // derivation starts from it, so its own block's issuance isn't
        // needed. The checkpoint's comes with the release, as its root does
        // (`docs/spec/delegation.md` §5).
        chain.store_period(
            &previous_hash,
            checkpoint.height - vp,
            &state_from_set(previous, checkpoint.height - vp, Amount::ZERO, params),
        )?;
        chain.store_period(
            &checkpoint.hash,
            checkpoint.height,
            &state_from_set(at_checkpoint, checkpoint.height, checkpoint.issued, params),
        )?;
        chain.set_started_from(checkpoint.height)?;
        Ok(())
    }

    /// The stakes behind `root`, from one node, rebuilt to exactly that
    /// root: first the set's index, checked against the root, then each
    /// page checked chunk by chunk as it arrives (ADR 0082), the drawn
    /// set and the rest each strictly ascending, never more than can exist.
    fn fetch_stake_set(&self, root: &Hash256) -> Result<Option<FetchedSet>, LightError> {
        self.ask_any(|peer| {
            let lied =
                |what: &str| LightError::Invalid(format!("{} sent a stake set {what}", peer.addr));
            let set_lie = |e: SetError| {
                lied(match e {
                    SetError::OutOfOrder => "out of order",
                    SetError::TooMany => "with more stakes than can exist",
                    SetError::WrongRoot => "that doesn't rebuild its root",
                    SetError::TooBig => "too big",
                })
            };
            let Some(index) = self.one_reply(
                peer,
                Message::GetStakeSetIndex { root: *root },
                |msg| match msg {
                    Message::StakeSetIndex { root: r, index } if r == *root => Some(index),
                    _ => None,
                },
            )?
            else {
                // This node doesn't keep that set.
                return Ok(None);
            };
            let Some(index) = index else {
                // The node says the set is too big for one message: maybe
                // so, but nothing checks it (pentest F-16). Like a node
                // that doesn't keep the set, another is asked; only several
                // nodes saying so stop the start from the checkpoint.
                if too_big_agreed(&mut lock(&self.too_big_from), peer.addr.ip()) {
                    self.no_bootstrap.store(true, Ordering::Relaxed);
                }
                return Ok(None);
            };
            let mut pages = match SetPages::new(*index, root, MAX_STAKES_HELD) {
                Ok(pages) => pages,
                // Checked against the root, so not a lie (review M1): no
                // start from a checkpoint this run.
                Err(SetError::TooBig) => {
                    self.no_bootstrap.store(true, Ordering::Relaxed);
                    return Ok(None);
                }
                Err(e) => return Err(set_lie(e)),
            };
            for page in 0..=MAX_STAKE_SET_PAGES {
                let Some((last, page_drawn, page_rest, page_registry, page_finality)) = self
                    .one_reply(
                        peer,
                        Message::GetStakeSet { root: *root, page },
                        |msg| match msg {
                            Message::StakeSet {
                                root: r,
                                page: n,
                                last,
                                drawn,
                                rest,
                                registry,
                                finality,
                            } if r == *root && n == page => {
                                Some((last, drawn, rest, registry, finality))
                            }
                            _ => None,
                        },
                    )?
                else {
                    // This node doesn't keep that set.
                    return Ok(None);
                };
                pages
                    .add(page_drawn, page_rest, page_registry, *page_finality)
                    .map_err(set_lie)?;
                if last {
                    return pages.finish().map(Some).map_err(set_lie);
                }
            }
            Err(lied("with too many pages"))
        })
    }

    /// What the client itself found about the votes `child` carries, if it
    /// has checked them (header-v4 §4.2): `Rejected` means the parent's
    /// transactions are cancelled.
    pub fn vote_outcome(&self, child: &Hash256) -> Result<Option<Outcome>, LightError> {
        lock(&self.chain).vote_check(child)
    }

    /// Brings the header chain up to date from every connected node, so the
    /// branch with the most work wins whoever has it.
    pub fn update_headers(&self) -> Result<(), LightError> {
        self.connect();
        let peers = self.peers();
        if peers.is_empty() {
            return Err(self.none_usable());
        }
        for peer in &peers {
            peer.take_announcement();
            let mut outcome = Ok(());
            // The locator starts at the most-work header: nothing past it
            // means the node is at it; otherwise its tip is the last header
            // it sent.
            let mut shown = lock(&self.chain).best()?;
            for _ in 0..MAX_HEADER_ROUNDS {
                let locator = lock(&self.chain).locator()?;
                let headers = match peer.request(&Message::GetHeaders(locator), |msg| match msg {
                    Message::Headers(h) => Some(h),
                    _ => None,
                }) {
                    Ok(headers) => headers,
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                };
                if headers.is_empty() {
                    break;
                }
                if let Some(last) = headers.last() {
                    shown = last.id();
                }
                // A node stops a reply at 2,000 headers or 4,000,000 bytes
                // (multi-algo §2). One that may have stopped at either is
                // full: ask again from its last header.
                let bytes: usize = headers
                    .iter()
                    .map(|h| keystead_common::Encode::to_bytes(h).len())
                    .sum();
                let full = headers.len() >= MAX_HEADERS
                    || bytes + 4 + HEADER_SIZE + MAX_POW_PROOF > MAX_HEADERS_BYTES;
                // Work comes from headers alone (ADR 0054), so nothing is
                // fetched before they are checked and stored.
                let accepted = lock(&self.chain).accept(&headers, now_secs());
                match accepted {
                    // A full batch that added nothing: the node is
                    // replaying what we have and would do so forever.
                    Ok(done) if full && done.added == 0 && done.weighed == 0 => {
                        outcome = Err(LightError::Network(format!(
                            "{} sent only headers already known",
                            peer.addr
                        )));
                        break;
                    }
                    Ok(_) if full => {}
                    // The node's chain ends here: a fork still being
                    // weighed didn't beat the best header, and is dropped.
                    Ok(_) => {
                        lock(&self.chain).drop_pending();
                        break;
                    }
                    // Headers that connect to nothing we know, after a
                    // locator ending at genesis: the node's chain moved
                    // under us, or it is not following the protocol.
                    Err(LightError::Orphan) => {
                        outcome = Err(LightError::Network(format!(
                            "{} sent headers that do not connect",
                            peer.addr
                        )));
                        break;
                    }
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            match outcome {
                Ok(()) => {
                    lock(&self.peer_tips).insert(peer.addr, shown);
                }
                Err(LightError::Invalid(_)) => self.drop_peer(peer, true),
                Err(LightError::Network(_)) => self.drop_peer(peer, false),
                Err(e) => return Err(e),
            }
        }
        if self.peers().is_empty() {
            return Err(LightError::Network(
                "no Keystead node gave usable headers".into(),
            ));
        }
        // Only a successful update counts: after a failure the next call
        // tries again at once.
        *lock(&self.last_headers) = Some(Instant::now());
        Ok(())
    }

    fn headers_due(&self) -> bool {
        let announced = self.peers().iter().any(|p| p.take_announcement());
        announced || lock(&self.last_headers).is_none_or(|at| at.elapsed() >= HEADER_REFRESH)
    }

    /// Fetches and checks filters from `height` on (up to one reply's
    /// worth) into the cache.
    fn fetch_filters(&self, height: u64) -> Result<(), LightError> {
        let checked = self.ask(|peer| {
            let (start, entries) = peer.request(
                &Message::GetFilters {
                    start: height,
                    count: MAX_FILTERS as u32,
                },
                |msg| match msg {
                    Message::Filters { start, filters } => Some((start, filters)),
                    _ => None,
                },
            )?;
            if start != height || entries.is_empty() {
                // Behind us, or answering something else: try another.
                return Err(LightError::Network(format!(
                    "{} has no filters from block {height}",
                    peer.addr
                )));
            }
            let chain = lock(&self.chain);
            let mut checked = Vec::new();
            for (i, entry) in entries.into_iter().enumerate() {
                let at = height + i as u64;
                let Some(expected) = chain.hash_at(at)? else {
                    break;
                };
                if entry.block != expected {
                    // Another branch, or a lie: either way not ours.
                    if i == 0 {
                        return Err(LightError::Network(format!(
                            "{} follows another chain",
                            peer.addr
                        )));
                    }
                    break;
                }
                let header = chain
                    .header(&expected)?
                    .ok_or_else(|| LightError::Corrupt("an active header is missing".into()))?;
                let parent_root = match at {
                    0 => Hash256::ZERO,
                    _ => {
                        chain
                            .header(&header.prev_hash)?
                            .ok_or_else(|| {
                                LightError::Corrupt("a parent header is missing".into())
                            })?
                            .filter_root
                    }
                };
                // The check that stops a node hiding a payment.
                if chain_filter_hash(&entry.filter.hash(), &parent_root) != header.filter_root {
                    return Err(LightError::Invalid(format!(
                        "{} sent a filter that does not match its block",
                        peer.addr
                    )));
                }
                checked.push((expected, entry.filter));
            }
            Ok(checked)
        })?;
        let mut cache = lock(&self.filters);
        if cache.len() + checked.len() > MAX_CACHED_FILTERS {
            cache.clear();
        }
        cache.extend(checked);
        Ok(())
    }

    /// Whether `block`'s transactions were cancelled by the votes its
    /// child carries (see the module notes).
    fn cancelled(&self, hash: &Hash256) -> Result<bool, LightError> {
        // A block the wallet took nothing from cannot affect it. Kept on
        // disk, so a restart does not stop the check (a block's child often
        // arrives after the wallet last ran).
        if !lock(&self.chain).was_downloaded(hash)? {
            return Ok(false);
        }
        let child = {
            let chain = lock(&self.chain);
            let Some(height) = chain.height_of(hash)? else {
                return Ok(false);
            };
            match chain.hash_at(height + 1)? {
                Some(child) => chain.header(&child)?.map(|h| (child, h)),
                None => None,
            }
        };
        // No child yet: nothing has voted on it.
        let Some((child_hash, child)) = child else {
            return Ok(false);
        };
        // Checked by the client itself (header-v4 §4.2): its committee
        // rejects decide, not the nodes. Every block it follows above the
        // assumed checkpoint has this check; only a block below it (the
        // release vouches for those, and no stake state is held there)
        // falls back to the nodes' majority below. An invalid child is on
        // a branch the client never follows.
        match lock(&self.chain).vote_check(&child_hash)? {
            Some(Outcome::Rejected) => return Ok(true),
            Some(Outcome::Approved | Outcome::NotVoted | Outcome::Invalid) => return Ok(false),
            None => {}
        }
        // No verdict of its own: above the checkpoint, every block followed
        // was checked and cancellations are never pruned, so it stood.
        // Below it (the release vouches; no stake state there), the nodes'
        // majority decides (header-v4 §4.2).
        let checkpoint = lock(&self.chain).params().assumed_checkpoint;
        let below = checkpoint.is_some_and(|c| {
            child.prev_hash == *hash && {
                let height = lock(&self.chain).height_of(hash).ok().flatten();
                height.is_some_and(|h| h < c.height)
            }
        });
        if !below {
            return Ok(false);
        }
        let (votes, _) = self.ask(|peer| self.votes_of(peer, child_hash, &child))?;
        if votes.iter().filter(|v| !v.approve).count() < 3 {
            return Ok(false);
        }
        // Possibly cancelled, and only the nodes can say: ask them all.
        let mut said_yes = 0;
        let mut answers = 0;
        for peer in self.peers() {
            match self.votes_of(&peer, child_hash, &child) {
                Ok((_, cancelled)) => {
                    answers += 1;
                    said_yes += usize::from(cancelled);
                }
                Err(LightError::Invalid(_)) => self.drop_peer(&peer, true),
                // Dropped, so a late reply cannot answer a later request.
                Err(LightError::Network(_)) => self.drop_peer(&peer, false),
                Err(e) => return Err(e),
            }
        }
        let cancelled = cancelled_by_majority(answers, said_yes)?;
        // Kept with the child that carried the votes: if a reorganisation
        // replaces that child, this verdict no longer applies.
        lock(&self.chain).mark_uncertain(hash, &child_hash, cancelled)?;
        Ok(cancelled)
    }

    /// Reads the queue of waiting payments, fetching every transaction not
    /// already seen: never a chosen few, which would show the node which
    /// ones the wallet cares about.
    fn refresh_mempool(&self) -> Result<(), LightError> {
        let known: BTreeSet<Hash256> = lock(&self.mempool).txs.keys().copied().collect();
        let (ids, fetched) = self.ask(|peer| {
            let ids = peer.request(&Message::GetMempool, |msg| match msg {
                Message::MempoolTxids(ids) => Some(ids),
                _ => None,
            })?;
            // Every unseen ID is fetched (never a chosen few), except those
            // already seen in a block the wallet downloaded: confirmed,
            // whatever a lagging or lying node lists.
            let mut wanted = Vec::new();
            for id in &ids {
                if !known.contains(id) && !lock(&self.chain).is_confirmed_tx(id)? {
                    wanted.push(*id);
                }
            }
            let mut fetched = Vec::new();
            for chunk in wanted.chunks(MAX_INV) {
                let nonce = self.pings.fetch_add(1, Ordering::Relaxed);
                let chunk_ids: BTreeSet<Hash256> = chunk.iter().copied().collect();
                fetched.extend(peer.request_all(
                    &Message::GetTxs(chunk.to_vec()),
                    nonce,
                    |msg| match msg {
                        // Only what was asked for: hearsay either way, but
                        // not unasked-for hearsay.
                        Message::Tx(tx) if chunk_ids.contains(&tx.txid()) => Some(*tx),
                        _ => None,
                    },
                )?);
            }
            Ok((ids, fetched))
        })?;
        let incomplete = ids.len() >= MAX_MEMPOOL_IDS;
        let listed: BTreeSet<Hash256> = ids.iter().copied().collect();
        let mut confirmed = BTreeSet::new();
        for id in lock(&self.mempool).txs.keys() {
            if lock(&self.chain).is_confirmed_tx(id)? {
                confirmed.insert(*id);
            }
        }
        let mut cache = lock(&self.mempool);
        let now = Instant::now();
        cache
            .own
            .retain(|_, sent| now.duration_since(*sent) < OWN_GRACE);
        let own = cache.own.clone();
        // What the node no longer lists has left its queue, unless its list
        // was cut short (then it proves nothing) or it is our own recent
        // send (it may not have reached that node yet). A payment wrongly
        // taken as dropped would be cancelled by the next send (ADR 0031).
        cache.txs.retain(|id, _| {
            !confirmed.contains(id) && (listed.contains(id) || incomplete || own.contains_key(id))
        });
        for tx in fetched {
            cache.txs.insert(tx.txid(), tx);
        }
        cache.incomplete = incomplete;
        cache.polled = Some(now);
        Ok(())
    }
}

/// What deriving one period needs, gathered from the store.
struct Gathered {
    e_hash: Hash256,
    e_header: BlockHeader,
    previous: PeriodState,
    window: Vec<WindowBlock>,
    /// Each window block's merkle root and proven leaf count.
    proofs: BTreeMap<u64, (Hash256, u32)>,
    ended_voters: Snapshot,
    /// A window block whose child carries invalid votes.
    invalid: Option<String>,
    /// Each window block's attestations and evidence leaves, from its
    /// proven tail: what the finality data fetched must match.
    finality_leaves: BTreeMap<u64, (Hash256, Hash256)>,
}

/// A branch's block hashes, as finality's targets and seeds read them.
/// The first failed lookup is kept, for the caller to return.
struct OnBranch<'a> {
    chain: &'a Mutex<HeaderChain>,
    branch: &'a Branch,
    failed: std::cell::RefCell<Option<LightError>>,
}

impl keystead_consensus::ffg_state::Ancestors for OnBranch<'_> {
    fn hash_at(&self, height: u64) -> Option<Hash256> {
        match self.branch.hash_at(&lock(self.chain), height) {
            Ok(hash) => hash,
            Err(e) => {
                self.failed.borrow_mut().get_or_insert(e);
                None
            }
        }
    }

    /// From the client's own header store: every stored header's proof was
    /// checked, so each has its seed (ADR 0114).
    fn seed_at(&self, height: u64) -> Option<keystead_consensus::vote::DrawSeed> {
        let chain = lock(self.chain);
        let seed = self
            .branch
            .hash_at(&chain, height)
            .and_then(|hash| match hash {
                Some(hash) => chain.seed(&hash),
                None => Ok(None),
            });
        match seed {
            Ok(seed) => seed,
            Err(e) => {
                self.failed.borrow_mut().get_or_insert(e);
                None
            }
        }
    }
}

/// Gathers the window before the period starting at `height` on `branch`.
/// `None` while anything is missing.
fn gather_window(
    chain: &HeaderChain,
    branch: &Branch,
    height: u64,
    vp: u64,
) -> Result<Option<Gathered>, LightError> {
    let (Some(e_hash), Some(previous_hash)) = (
        branch.hash_at(chain, height)?,
        branch.hash_at(chain, height - vp)?,
    ) else {
        return Ok(None);
    };
    let (Some(e_header), Some(previous)) = (chain.header(&e_hash)?, chain.period(&previous_hash)?)
    else {
        return Ok(None);
    };
    let Some(last) = branch.hash_at(chain, height - 1)? else {
        return Ok(None);
    };
    let Some(ended_voters) = governing_snapshot(chain, &last, height - 1)? else {
        return Ok(None);
    };
    let mut window = Vec::new();
    let mut proofs = BTreeMap::new();
    let mut finality_leaves = BTreeMap::new();
    let mut invalid = None;
    for at in height - vp..height {
        let (Some(hash), Some(child)) =
            (branch.hash_at(chain, at)?, branch.hash_at(chain, at + 1)?)
        else {
            return Ok(None);
        };
        // A view that went stale never mixes two chains' blocks.
        if chain.header(&child)?.map(|h| h.prev_hash) != Some(hash) {
            return Ok(None);
        }
        let (Some(tail), Some(child_tail), Some(header), Some(seed)) = (
            chain.tail(&hash)?,
            chain.tail(&child)?,
            chain.header(&hash)?,
            chain.seed(&hash)?,
        ) else {
            return Ok(None);
        };
        let Some(outcome) = chain.vote_check(&child)? else {
            return Ok(None);
        };
        if outcome == Outcome::Invalid && invalid.is_none() {
            invalid = Some(format!("block {} carries invalid votes", at + 1));
        }
        // More new stakes than a block's signature budget, as a full node
        // refuses them (`finality.md` §3, §11). Attestations and evidence
        // the derivation fetches and checks itself (f7).
        if invalid.is_none()
            && tail.tail.changes.created.len() > chain.params().ffg.max_bls_per_block
        {
            invalid = Some(format!("block {at} breaks the finality data rules"));
        }
        proofs.insert(at, (header.merkle_root, tail.tail.leaves));
        finality_leaves.insert(at, (tail.tail.attestations_leaf, tail.tail.evidence_leaf));
        window.push(WindowBlock {
            height: at,
            hash,
            seed,
            changes: tail.tail.changes,
            cancelled: outcome == Outcome::Rejected,
            carried: child_tail.votes,
            attestations: Vec::new(),
            evidence: Vec::new(),
        });
    }
    Ok(Some(Gathered {
        e_hash,
        e_header,
        previous,
        window,
        proofs,
        ended_voters,
        invalid,
        finality_leaves,
    }))
}

/// Whether a block's stake-change leaf names `tx` (spec §4.1): a spend
/// whose every input is listed, or a creation whose every Stake output is.
fn named_by(tx: &Tx, changes: &StakeChanges) -> bool {
    let txid = tx.txid();
    let spends = tx.outputs.iter().any(|o| o.kind == OutputKind::Unbonding);
    let creates = tx.outputs.iter().any(|o| o.is_stake());
    let records = crate::derive::carries_records(tx);
    if !spends && !creates && !records {
        return false;
    }
    // A record transaction is named by its txid (delegation §5).
    if records && !changes.records.contains(&txid) {
        return false;
    }
    let spent_ok = !spends
        || tx
            .inputs
            .iter()
            .all(|i| changes.spent.binary_search(&i.prevout).is_ok());
    let created_ok = tx.outputs.iter().enumerate().all(|(vout, o)| {
        !o.is_stake()
            || changes
                .created
                .binary_search(&OutPoint {
                    txid,
                    vout: vout as u32,
                })
                .is_ok()
    });
    spent_ok && created_ok
}

/// Whether `txs` account for every outpoint a block's leaf names.
fn covers(txs: &[Tx], changes: &StakeChanges) -> bool {
    let mut spent = BTreeSet::new();
    let mut created = BTreeSet::new();
    for tx in txs {
        if tx.outputs.iter().any(|o| o.kind == OutputKind::Unbonding) {
            spent.extend(tx.inputs.iter().map(|i| i.prevout));
        }
        let txid = tx.txid();
        for (vout, o) in tx.outputs.iter().enumerate() {
            if o.is_stake() {
                created.insert(OutPoint {
                    txid,
                    vout: vout as u32,
                });
            }
        }
    }
    changes.spent.iter().all(|o| spent.contains(o))
        && changes.created.iter().all(|o| created.contains(o))
}

/// A period state from a fetched stake set (bootstrap): every unspent stake
/// is the drawn set and the rest; who sits out is whoever is eligible but
/// not drawn. `issued` is the period's first block's own issuance.
fn state_from_set(set: FetchedSet, height: u64, issued: Amount, params: &Params) -> PeriodState {
    let FetchedSet {
        root,
        drawn,
        rest,
        registry,
        ffg,
    } = set;
    let mut unspent: Vec<Stake> = drawn.iter().chain(&rest).copied().collect();
    unspent.sort_unstable_by_key(|s| s.outpoint);
    let in_drawn: BTreeSet<OutPoint> = drawn.iter().map(|s| s.outpoint).collect();
    let absent = Snapshot::at_period_start(
        unspent.iter().copied(),
        height + params.voter_period,
        params,
    )
    .stakes()
    .iter()
    .map(|s| s.outpoint)
    .filter(|o| !in_drawn.contains(o))
    .collect();
    PeriodState {
        root,
        unspent,
        drawn,
        absent,
        deleg: registry,
        issued,
        // Rebuilt to the root's field (`finality.md` §14): from here the
        // client derives finality itself, evidence and burns included.
        ffg: Some(ffg),
    }
}

/// The nodes' verdict on a block whose votes hold 3 or more rejects (ADR
/// 0034): a majority saying cancelled, or a tie, counts as cancelled, so
/// money that may not exist is never counted. No answer at all says nothing
/// about the block: the sync fails and is retried, rather than a payment
/// being forgotten for good on one network hiccup.
/// Whether chain-wide figures for our best block, at `height`, are possible
/// at all: the height matches, no total exceeds the supply cap, the rate is
/// within the consensus clamp, and nothing is paid while voting is off.
fn possible(stats: &ChainStats, height: u64) -> bool {
    let cap = MAX_SUPPLY.units();
    stats.height == height
        && stats.dev_fund_units <= cap
        && stats.lp_units <= cap
        && stats.voting_stake_units <= cap
        && stats.staking_apr_basis_points <= MAX_APR_PERCENT * 100
        && (stats.voting_active || stats.staking_apr_basis_points == 0)
        // Stakes are issued coins. (Voting stake is the voter period's
        // snapshot, so it can exceed what is staked now: not checked.)
        && stats
            .supply
            .is_none_or(|s| s.issued_units <= cap && s.staked_units <= s.issued_units)
}

/// The figures most nodes gave, if at least [`STATS_QUORUM`] gave exactly
/// them. The supply part (ADR 0096) is agreed on separately, among those
/// nodes: kept only when [`STATS_QUORUM`] of them gave the same, so a node
/// can't withhold the pool totals by disagreeing on it alone.
fn agree_stats(answers: &[ChainStats]) -> Option<AgreedStats> {
    let mut best: Option<AgreedStats> = None;
    for stats in answers {
        let base = stats.without_supply();
        let nodes = answers
            .iter()
            .filter(|other| other.without_supply() == base)
            .count();
        if nodes >= STATS_QUORUM && best.is_none_or(|b| nodes > b.nodes) {
            best = Some(AgreedStats { stats: base, nodes });
        }
    }
    let mut best = best?;
    let supplies: Vec<_> = answers
        .iter()
        .filter(|a| a.without_supply() == best.stats)
        .filter_map(|a| a.supply)
        .collect();
    // The supply most of them gave, with at least the quorum; on a tie for
    // most, none (review: the first that reached the quorum let two nodes
    // listed early outvote three).
    let count = |s: &Supply| supplies.iter().filter(|other| *other == s).count();
    let most = supplies.iter().map(count).max().unwrap_or(0);
    let mut leaders: Vec<Supply> = Vec::new();
    for s in supplies.iter().filter(|s| count(s) == most) {
        if !leaders.contains(s) {
            leaders.push(*s);
        }
    }
    best.stats.supply = match leaders.as_slice() {
        [only] if most >= STATS_QUORUM => Some(*only),
        _ => None,
    };
    Some(best)
}

fn cancelled_by_majority(answers: usize, said_cancelled: usize) -> Result<bool, LightError> {
    if answers == 0 {
        return Err(LightError::Network(
            "no node could say whether a block was cancelled; trying again".into(),
        ));
    }
    Ok(said_cancelled * 2 >= answers)
}

fn source_error(e: LightError) -> SourceError {
    SourceError(e.to_string())
}

impl ChainSource for LightSource {
    // No `evidence`: the default (none) stands. Evidence fetched for one
    // block is only proven to be in it, not valid, and a block refused by
    // every staker could still show a stake as burned (f7 review M3). The
    // wallet takes burns from `burned_keys`, which reads the client's own
    // derivation, every signature checked.
    fn burned_keys(&self, at: &Hash256) -> Result<Option<Vec<[u8; 48]>>, SourceError> {
        // The latest period derived at or below `at`, on the followed
        // chain; `None` when `at` isn't on it, or from an assumed
        // checkpoint, which has no finality state. Periods are kept only
        // so far below the tip, so the walk is bounded by that (review L1).
        let chain = lock(&self.chain);
        let params = chain.params();
        let vp = params.voter_period;
        let Some(at_height) = chain.height_of(at).map_err(source_error)? else {
            return Ok(None);
        };
        if chain.hash_at(at_height).map_err(source_error)? != Some(*at) {
            return Ok(None);
        }
        let steps = params.light_max_reorg() / vp + 3;
        let mut height = at_height - at_height % vp;
        for _ in 0..steps {
            if let Some(hash) = chain.hash_at(height).map_err(source_error)? {
                if let Some(period) = chain.period(&hash).map_err(source_error)? {
                    return Ok(period.ffg.map(|f| f.banned.into_iter().collect()));
                }
            }
            let Some(lower) = height.checked_sub(vp) else {
                break;
            };
            height = lower;
        }
        Ok(None)
    }

    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        if self.headers_due() {
            self.update_headers().map_err(source_error)?;
            self.sync_stakes().map_err(source_error)?;
        }
        lock(&self.chain).tip().map_err(source_error)
    }

    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        lock(&self.chain).hash_at(height).map_err(source_error)
    }

    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        lock(&self.chain)
            .digested_header(hash)
            .map_err(source_error)
    }

    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        if let Some(filter) = lock(&self.filters).get(hash).cloned() {
            return Ok(Some(filter));
        }
        let height = {
            let chain = lock(&self.chain);
            match chain.height_of(hash).map_err(source_error)? {
                Some(height) if chain.is_active(hash).map_err(source_error)? => height,
                _ => return Ok(None),
            }
        };
        self.fetch_filters(height).map_err(source_error)?;
        Ok(lock(&self.filters).get(hash).cloned())
    }

    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        let Some(header) = lock(&self.chain).header(hash).map_err(source_error)? else {
            return Ok(None);
        };
        let block = self
            .ask(|peer| {
                let block = peer.request(&Message::GetData(vec![*hash]), |msg| match msg {
                    Message::Block(b) if b.id() == *hash => Some(*b),
                    _ => None,
                })?;
                if block.header != header || block.compute_merkle_root() != header.merkle_root {
                    return Err(LightError::Invalid(format!(
                        "{} sent a block that does not match its header",
                        peer.addr
                    )));
                }
                Ok(block)
            })
            .map_err(source_error)?;
        // Recorded on disk: the block (its cancellation is checked later,
        // across restarts) and its transactions, which are no longer
        // waiting. Every payment that matters to the wallet is in a block it
        // downloads (its filter matched), so a payment to it never shows as
        // both received and still on its way, whatever a node lists.
        let txids: Vec<Hash256> = block.txs.iter().map(Tx::txid).collect();
        lock(&self.chain)
            .mark_downloaded(hash, &txids)
            .map_err(source_error)?;
        let mut mempool = lock(&self.mempool);
        for txid in &txids {
            mempool.txs.remove(txid);
            mempool.own.remove(txid);
        }
        drop(mempool);
        Ok(Some(block))
    }

    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        self.cancelled(hash).map_err(source_error)
    }

    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        let polled = lock(&self.mempool).polled;
        if polled.is_none_or(|at| at.elapsed() >= self.mempool_refresh) {
            if let Err(e) = self.refresh_mempool() {
                // Never read: an empty list would tell the wallet its own
                // waiting payments were dropped, which it acts on (ADR
                // 0031). Fail the sync instead; it is retried. Read before:
                // the last list stands until the next read works.
                if polled.is_none() {
                    return Err(source_error(e));
                }
            }
        }
        Ok(lock(&self.mempool).txs.values().cloned().collect())
    }

    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.connect();
        let mut sent = 0;
        for peer in self.peers() {
            if peer.send(&Message::Tx(Box::new(tx.clone()))).is_ok() {
                sent += 1;
            }
        }
        if sent == 0 {
            return Err(SourceError(format!(
                "{}, so nothing was sent",
                self.none_usable()
            )));
        }
        // Listed at once as waiting, as a full node would: the wallet then
        // sees its own payment pending until a block or the queue says
        // otherwise. Possibly sent, never "refused": ADR 0031 covers a
        // payment the network drops.
        let txid = tx.txid();
        let mut mempool = lock(&self.mempool);
        mempool.txs.insert(txid, tx.clone());
        mempool.own.insert(txid, Instant::now());
        Ok(txid)
    }
}

/// The block 1 whose launch beacon `branch` needs checked (ADR 0126), if
/// any: none on a network without a beacon, on a branch not past genesis,
/// when block 1 is on the followed chain (checked when followed; review
/// L-2), or where its header isn't kept (a client started from a release
/// checkpoint).
fn block_one_to_check(chain: &HeaderChain, branch: &Branch) -> Result<Option<Hash256>, LightError> {
    if chain.params().launch_beacon.is_none() || branch.height < 1 || branch.fork >= 1 {
        return Ok(None);
    }
    branch.hash_at(chain, 1)
}

/// Whether `branch` runs through a block 1 held for its beacon (review
/// M-B): such a branch takes no candidate slot, and its block 1 is asked
/// for again apart from the candidates.
fn held_branch(chain: &HeaderChain, branch: &Branch) -> Result<bool, LightError> {
    Ok(block_one_to_check(chain, branch)?.is_some_and(|one| chain.is_held(&one)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pentest F-16: "too big" switches the checkpoint start off only once
    /// two addresses say it; one address saying it again counts once.
    #[test]
    fn too_big_needs_nodes_at_two_addresses() {
        let mut from = BTreeSet::new();
        let a: IpAddr = "127.0.0.2".parse().unwrap();
        let b: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(!too_big_agreed(&mut from, a));
        assert!(!too_big_agreed(&mut from, a));
        assert!(too_big_agreed(&mut from, b));
    }

    #[test]
    fn the_nodes_majority_decides_a_possible_cancellation() {
        // No answer says nothing: retried, never taken as cancelled.
        assert!(matches!(
            cancelled_by_majority(0, 0),
            Err(LightError::Network(_))
        ));
        assert!(!cancelled_by_majority(3, 1).unwrap());
        assert!(cancelled_by_majority(3, 2).unwrap());
        // A tie counts as cancelled: never count money that may not exist.
        assert!(cancelled_by_majority(2, 1).unwrap());
        assert!(cancelled_by_majority(1, 1).unwrap());
        assert!(!cancelled_by_majority(1, 0).unwrap());
    }

    #[test]
    fn impossible_chain_wide_figures_are_refused() {
        let good = ChainStats {
            tip: Hash256::ZERO,
            height: 200,
            dev_fund_units: 5,
            lp_units: 5,
            staking_apr_basis_points: 3_500,
            voting_stake_units: 30,
            voting_active: true,
            supply: Some(Supply {
                issued_units: 1_000,
                staked_units: 40,
            }),
        };
        assert!(possible(&good, 200));
        assert!(possible(&good.without_supply(), 200));
        // Voting stake is the period's snapshot: it may exceed what is
        // staked now, after an unstake, and that is no lie.
        assert!(possible(
            &ChainStats {
                supply: Some(Supply {
                    issued_units: 1_000,
                    staked_units: 10,
                }),
                ..good
            },
            200
        ));
        assert!(!possible(&good, 199));
        let cap = MAX_SUPPLY.units();
        for bad in [
            ChainStats {
                staking_apr_basis_points: 3_501,
                ..good
            },
            ChainStats {
                dev_fund_units: cap + 1,
                ..good
            },
            ChainStats {
                lp_units: cap + 1,
                ..good
            },
            ChainStats {
                voting_stake_units: cap + 1,
                ..good
            },
            // Nothing is paid while voting is off.
            ChainStats {
                voting_active: false,
                ..good
            },
            // More staked than issued.
            ChainStats {
                supply: Some(Supply {
                    issued_units: 39,
                    staked_units: 40,
                }),
                ..good
            },
            ChainStats {
                supply: Some(Supply {
                    issued_units: cap + 1,
                    staked_units: 40,
                }),
                ..good
            },
        ] {
            assert!(!possible(&bad, 200), "{bad:?}");
        }
        assert!(possible(
            &ChainStats {
                voting_active: false,
                staking_apr_basis_points: 0,
                ..good
            },
            200
        ));
    }

    /// ADR 0096: the supply part shows only when two nodes agree on it, and
    /// disagreeing on it alone never costs the pool totals.
    #[test]
    fn the_supply_part_is_agreed_on_separately() {
        let supply = |staked| {
            Some(Supply {
                issued_units: 1_000,
                staked_units: staked,
            })
        };
        let base = ChainStats {
            tip: Hash256::ZERO,
            height: 200,
            dev_fund_units: 5,
            lp_units: 5,
            staking_apr_basis_points: 0,
            voting_stake_units: 0,
            voting_active: false,
            supply: None,
        };
        let with = |staked| ChainStats {
            supply: supply(staked),
            ..base
        };
        // Two agree on everything.
        let agreed = agree_stats(&[with(40), with(40), with(41)]).unwrap();
        assert_eq!(agreed.nodes, 3);
        assert_eq!(agreed.stats.supply, supply(40));
        // The totals agree, the supply doesn't: totals kept, supply not.
        let agreed = agree_stats(&[with(40), with(41)]).unwrap();
        assert_eq!(agreed.stats, base);
        // One node gives it: not enough.
        let agreed = agree_stats(&[with(40), base]).unwrap();
        assert_eq!(agreed.stats.supply, None);
        // The most given wins, whoever answered first; a tie shows none.
        let agreed = agree_stats(&[with(7), with(7), with(40), with(40), with(40)]).unwrap();
        assert_eq!(agreed.stats.supply, supply(40));
        let agreed = agree_stats(&[with(7), with(7), with(40), with(40)]).unwrap();
        assert_eq!(agreed.stats.supply, None);
        // The totals themselves still need two.
        assert!(agree_stats(&[
            with(40),
            ChainStats {
                lp_units: 6,
                ..with(40)
            }
        ])
        .is_none());
    }
}
