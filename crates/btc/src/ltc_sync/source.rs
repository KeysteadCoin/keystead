//! [`LitecoinSource`]: the Litecoin light client as a [`ChainSource`], so
//! the Litecoin wallet syncs exactly as the Bitcoin one does (ADR 0092).
//!
//! It runs as a task on the caller's Tokio runtime, like Bitcoin's Kyoto,
//! which owns the peers and the chain: headers checked by Litecoin's rules
//! from the release checkpoint, filter headers from several peers, filters
//! checked against them and matched with the wallet's scripts, and the
//! matching blocks checked against their headers and applied. The wallet
//! asks for updates over a channel, so a caller giving up mid-wait (the app
//! syncs with a time budget) loses nothing: what was found stays with the
//! task until an update is taken.
//!
//! A restore from before the release checkpoint starts at
//! an older checkpoint, the last block before SegWit activated
//! ([`segwit_checkpoint`]): headers, filter headers and filters a batch at
//! a time, keeping only what checking the next batch needs, until the chain
//! reaches the release checkpoint's block and filter header exactly (the
//! crossing, `Engine::cross`). Nothing found is handed to the wallet before
//! then. Between runs the chain is kept in a [`HeaderStore`] (see
//! [`super::store`]), so a start only fetches what is new; a crossing
//! keeps a resume point there after each batch instead, so closing the app
//! mid-restore doesn't start it over (review of 6.4, M-4).

use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bdk_kyoto::bip157::tokio;
use bdk_wallet::chain::indexed_tx_graph::IndexedTxGraph;
use bdk_wallet::chain::keychain_txout::KeychainTxOutIndex;
use bdk_wallet::chain::{BlockId, CheckPoint, ConfirmationBlockTime, DescriptorId, TxUpdate};
use bdk_wallet::{KeychainKind, Update};
use bitcoin::bip158::{BlockFilter, FilterHeader};
use bitcoin::block::{Header, Version};
use bitcoin::consensus::encode::deserialize;
use bitcoin::hashes::Hash;
use bitcoin::{
    Amount, Block, BlockHash, CompactTarget, FeeRate, ScriptBuf, Transaction, TxMerkleNode,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use super::chain::{Checkpoint, Connected, HeaderChain, HeaderError, MAX_HEADERS};
use super::filters::{scan_filters, sync_filter_headers, FilterError, FilterHeaders};
use super::peer::{self, Peer};
use super::rules::LtcParams;
use super::store::{self, HeaderStore, ResumePoint, KEEP_HEADERS};
use super::{sync_headers, HeaderSyncError};
use crate::fee::FEE_ESTIMATE_BLOCKS;
use crate::litecoin::LitecoinNetwork;
use crate::network::Coin;
use crate::sync::{
    ChainSource, ChainUpdate, FeeSource, StartFrom, SyncError, SyncHealth, MAINNET_MIN_PEERS,
    RECOVERY_SCRIPTS, TEST_NETWORK_PEERS,
};
use crate::wallet::BtcWallet;
use crate::watch::{HtlcWatchList, WatchError};

/// How long to wait between looks for new blocks once synced.
const POLL: Duration = Duration::from_secs(30);
/// How long to wait before trying peers again when none could be found.
const RETRY: Duration = Duration::from_secs(20);
/// Connecting and the handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Most peers kept at once: more are added when the ones we have disagree.
const MAX_PEERS: usize = 8;
/// Most addresses tried before the DNS seeds are asked again.
const MAX_CANDIDATES: usize = 200;
/// Blocks scanned before the scripts are taken again.
const SCAN_CHUNK: u32 = 2_000;
/// Most times one chunk is scanned again for addresses its own blocks
/// brought into use (each time needs a payment past the lookahead).
const MAX_RESCANS: usize = 8;
/// Network groups ([`NetGroup`]) whose peers can't continue a restore's
/// headers from where they stand (since a peer of another group last
/// extended them) before it starts over, if they are also most of the
/// groups connected: the headers so far may be a branch only a dishonest
/// peer knows (review of 6.4, R-1: counted by group, not address, so a
/// few cheap addresses can't do it).
const CROSSING_DOUBTS: usize = 2;
/// Times a restore's crossing starts over because peers led it off before
/// the client stops and says so (review of 6.4, M-2); the app then shows
/// the problem and tries again with a new client, after a pause that grows.
const MAX_CROSSING_RESTARTS: u32 = 3;
/// Most points a crossing keeps to roll back to, one per network group
/// (the latest batch that group extended).
const MAX_ROLLBACK_POINTS: usize = 8;
/// Network groups whose headers were all ahead of this computer's clock,
/// with none connecting since, before the clock is taken to be wrong
/// (review of 6.4, R-2); fewer when fewer peers are needed.
const CLOCK_GROUPS: usize = 3;
/// Most groups noted as ahead of the clock at once.
const MAX_CLOCK_GROUPS: usize = 64;
/// A crossing that got no new headers from any peer for this long lets
/// the peer whose turn it is go (review of 6.4, M-1). Every request has
/// its own 30-second limit too ([`peer::REQUEST_TIMEOUT`]).
const CROSSING_STALL: Duration = Duration::from_secs(300);
/// A batch of a crossing's headers slower than this is used, then its
/// peer is replaced by another (review of 6.4, M-1): an honest node sends
/// 2,000 headers (160 kB) in a second or two, so a peer this slow could
/// stretch a restore by hours.
const SLOW_HEADERS: Duration = Duration::from_secs(20);
/// New blocks between saves of the header chain (about 15 minutes).
const SAVE_EVERY: u32 = 6;

/// Settings for [`LitecoinSource`], as [`crate::KyotoConfig`] for Bitcoin.
#[derive(Clone, Debug)]
pub struct LtcConfig {
    pub start: StartFrom,
    /// Peers to try first (Advanced mode: the user's own litecoind).
    pub peers: Vec<SocketAddr>,
    /// Connect only to `peers` (the user's own node, or regtest).
    pub peers_only: bool,
    /// How many peers must agree on filter headers.
    pub required_peers: u8,
    /// Where the header chain is kept between runs (none: fetched again
    /// from the checkpoint at each start). It must hand back only what it
    /// saved itself: the app seals it ([`super::store`]).
    pub header_store: Option<Arc<dyn HeaderStore>>,
}

impl LtcConfig {
    /// Discovered peers; three must agree on mainnet, two on the test
    /// networks (the same numbers as Bitcoin, for the same reasons).
    pub fn for_network(network: LitecoinNetwork, start: StartFrom) -> LtcConfig {
        LtcConfig {
            start,
            peers: Vec::new(),
            peers_only: false,
            required_peers: match network {
                LitecoinNetwork::Mainnet => MAINNET_MIN_PEERS,
                _ => TEST_NETWORK_PEERS,
            },
            header_store: None,
        }
    }

    fn check(&self, network: LitecoinNetwork) -> Result<(), SyncError> {
        if self.peers_only && self.peers.is_empty() {
            return Err(SyncError::NoPeers);
        }
        if network == LitecoinNetwork::Regtest && !self.peers_only {
            // Regtest has no DNS seeds: a local node must be named.
            return Err(SyncError::NoPeers);
        }
        if network == LitecoinNetwork::Mainnet
            && !self.peers_only
            && self.required_peers < MAINNET_MIN_PEERS
        {
            return Err(SyncError::TooFewPeers {
                asked: self.required_peers,
                minimum: MAINNET_MIN_PEERS,
            });
        }
        Ok(())
    }
}

/// The checkpoint this release starts Litecoin's chain from. Mainnet and
/// testnet: the last block of a retarget period, fetched on 2026-10-28 from
/// Litecoin peers, checked against litecoinspace.org and by
/// `tests/vectors/ltc_headers.py` (a test pins these to its output).
/// Regtest: genesis.
pub fn release_checkpoint(network: LitecoinNetwork) -> Checkpoint {
    let made = |height, header: &str, prev_times, anchor_time, walk_bits, filter_header: &str| {
        Checkpoint {
            height,
            header: parse_header(header),
            prev_times,
            anchor_time,
            walk_bits,
            // Constant, valid 64-digit hex.
            filter_header: FilterHeader::from_str(filter_header)
                .unwrap_or_else(|_| FilterHeader::all_zeros()),
        }
    };
    match network {
        LitecoinNetwork::Mainnet => made(
            3_201_407,
            "000000205c16ca52be682f7b28500d8c15dba22a0cd2c1f5a4b1ffd07006da76cd560ca50047c926aef379cf3aa9721821b272c7edd5d3d9dc8cef3b080493939aa4d03fde0cde6a2fd12e19ce54c693",
            [
                1_792_936_585,
                1_792_936_626,
                1_792_936_674,
                1_792_936_697,
                1_792_936_713,
                1_792_936_743,
                1_792_936_790,
                1_792_936_825,
                1_792_936_943,
                1_792_937_103,
            ],
            1_792_635_808,
            0x192e_d12f,
            "6916cdb79ab79fd5b7bc763e59460d5d2822f21c5c83c7ef7494c45ce5e3e3bd",
        ),
        LitecoinNetwork::Testnet => made(
            4_943_231,
            "00000020ac9a85e07de09dce6019defc8a5c4fdd1b775abcf73698ae66203c4a4a509115cffd4c454b7552b2c6e86511a130d9a762efc76bedcdda5a4e9877a69eaa4c5c50eae16afcff031d8240fd46",
            [
                1_793_190_456,
                1_793_190_459,
                1_793_190_461,
                1_793_190_462,
                1_793_190_464,
                1_793_190_464,
                1_793_190_467,
                1_793_190_470,
                1_793_190_471,
                1_793_190_478,
            ],
            1_793_185_246,
            0x1d03_fffc,
            "c15ced20b6d1607a8a6d45b9cfacb3cec9aca3b99a8599c54f9ed5c2f5823c16",
        ),
        LitecoinNetwork::Regtest => {
            let genesis = regtest_genesis();
            let filter = BlockFilter::new_script_filter(&genesis, |o| {
                Err::<ScriptBuf, _>(bitcoin::bip158::Error::UtxoMissing(*o))
            })
            // The only transaction is the coinbase, whose input is never
            // looked up.
            .map(|f| f.filter_header(&FilterHeader::all_zeros()))
            .unwrap_or_else(|_| FilterHeader::all_zeros());
            Checkpoint {
                height: 0,
                header: genesis.header,
                prev_times: [0; 10],
                anchor_time: 0,
                walk_bits: genesis.header.bits.to_consensus(),
                filter_header: filter,
            }
        }
    }
}

/// The older checkpoint a restore starts from: the last
/// block before SegWit activated (`SegwitHeight` in Litecoin Core's
/// `chainparams.cpp`: 1,201,536 on mainnet, 6,048 on testnet), so the first
/// block scanned is the first that could pay one of this wallet's
/// addresses (all SegWit). Fetched on 2026-12-06 from two Litecoin
/// peers that agreed (headers and filter headers), the mainnet hash checked
/// against litecoinspace.org, and by `tests/vectors/ltc_headers.py` (a test
/// pins these to its output). A restore's headers from here must reach
/// [`release_checkpoint`]'s block and filter header exactly. Regtest has
/// none: its release checkpoint is genesis.
pub fn segwit_checkpoint(network: LitecoinNetwork) -> Option<Checkpoint> {
    let made = |height, header: &str, prev_times, anchor_time, walk_bits, filter_header: &str| {
        Checkpoint {
            height,
            header: parse_header(header),
            prev_times,
            anchor_time,
            walk_bits,
            // Constant, valid 64-digit hex.
            filter_header: FilterHeader::from_str(filter_header)
                .unwrap_or_else(|_| FilterHeader::all_zeros()),
        }
    };
    match network {
        LitecoinNetwork::Mainnet => Some(made(
            1_201_535,
            "03000020180b50daa4cd89d13a82dcfff882ade697b95fbc8030ffb18a16bc876cb202f0cd12d8b81fca6e63b5a72358669c14f056ab4739ffc28d9756a210016307189c69391359abb25d1a59087118",
            [
                1_494_431_371,
                1_494_431_399,
                1_494_431_609,
                1_494_431_646,
                1_494_431_647,
                1_494_431_652,
                1_494_431_656,
                1_494_431_766,
                1_494_431_914,
                1_494_432_081,
            ],
            1_494_147_095,
            0x1a5d_b2ab,
            "2ff4cea67ac6cf5b8aa8aea8bc2a2b6c3dcb7a23a0197a81eb2425449b2394af",
        )),
        // A minimum-difficulty block: its walk bits are the period's last
        // normal ones (the script walks the whole period).
        LitecoinNetwork::Testnet => Some(made(
            6_047,
            "03000020ca2cad2750efd0f1c3660671b893e94b5b1c6105b80cbcf6b34b454d69f6d234af5d9264b9cacc283270d86deb5174ee507f8d6de38d8ef3a1e5953a57c12983932caa58ffff0f1e00050811",
            [
                1_487_545_942,
                1_487_546_150,
                1_487_546_260,
                1_487_546_563,
                1_487_546_660,
                1_487_546_669,
                1_487_546_695,
                1_487_546_887,
                1_487_546_933,
                1_487_547_235,
            ],
            1_487_271_985,
            0x1e03_73ef,
            "0433779034adb45719e817cc912dcec9a3e74146a096551e8ccd14a0f0c6d3a5",
        )),
        LitecoinNetwork::Regtest => None,
    }
}

/// How a source starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// From the release checkpoint, or a chain kept from an earlier run
    /// starting no higher than `need` (the lowest block the scan may start
    /// after).
    Release { need: u32 },
    /// Crossing from the SegWit checkpoint to the release checkpoint, the
    /// scan starting after block `start` (whose hash, when the wallet knows
    /// it, the headers must agree with).
    Cross {
        start: u32,
        start_hash: Option<BlockHash>,
    },
}

/// Where a source for a wallet whose chain ends at `tip` (its lowest
/// watched contract's at `low`, the wallet's own otherwise) starts, given
/// this release's checkpoints. Scans that would start below the SegWit
/// checkpoint are refused: nothing there can pay this wallet.
fn plan(
    start: StartFrom,
    tip: (u32, BlockHash),
    low: u32,
    release: u32,
    segwit: Option<u32>,
) -> Result<Plan, SyncError> {
    let cross = |from: u32, hash: Option<BlockHash>| match segwit {
        Some(s) if from >= s => Ok(Plan::Cross {
            start: from,
            start_hash: hash,
        }),
        Some(_) => Err(SyncError::RestoreBeforeCheckpoint),
        // No crossing on this network (testnet, owner 2026-12-06): start at
        // the release checkpoint, fast; payments before it aren't looked
        // for, and the status says so.
        None => Ok(Plan::Release { need: release }),
    };
    match start {
        StartFrom::JustCreated => Ok(Plan::Release { need: u32::MAX }),
        StartFrom::Restore => match segwit {
            Some(s) => cross(s, None),
            None => Ok(Plan::Release { need: release }),
        },
        StartFrom::RestoreFrom { height, .. } if height >= release => {
            Ok(Plan::Release { need: height })
        }
        StartFrom::RestoreFrom { height, hash } => cross(height, Some(hash)),
        StartFrom::LastSync if low >= release => Ok(Plan::Release { need: low }),
        StartFrom::LastSync => cross(low, (low == tip.0).then_some(tip.1)),
    }
}

fn parse_header(hex: &str) -> Header {
    // Constant, valid 80-byte headers (checked by a test).
    let bytes: [u8; 80] = bitcoin::hex::FromHex::from_hex(hex).unwrap_or([0; 80]);
    deserialize(&bytes).unwrap_or(Header {
        version: Version::ONE,
        prev_blockhash: BlockHash::all_zeros(),
        merkle_root: TxMerkleNode::all_zeros(),
        time: 0,
        bits: CompactTarget::from_consensus(0),
        nonce: 0,
    })
}

/// Litecoin's regtest genesis block (Litecoin Core's `CreateGenesisBlock`:
/// Bitcoin's coinbase with Litecoin's message and key, 50 LTC). A test
/// checks it hashes to [`LitecoinNetwork::genesis_hash`].
pub fn regtest_genesis() -> Block {
    use bitcoin::blockdata::{opcodes, script};
    use bitcoin::{absolute, transaction, OutPoint, Sequence, TxIn, TxOut, Witness};
    let message = "NY Times 05/Oct/2011 Steve Jobs, Apple\u{2019}s Visionary, Dies at 56";
    // Fits a push (69 bytes).
    let message =
        bitcoin::script::PushBytesBuf::try_from(message.as_bytes().to_vec()).unwrap_or_default();
    let script_sig = script::Builder::new()
        .push_int(486_604_799)
        // Satoshi's genesis pushes 4 as one byte, not as OP_4.
        .push_slice([4u8])
        .push_slice(message)
        .into_script();
    let key: [u8; 65] = bitcoin::hex::FromHex::from_hex(
        "040184710fa689ad5023690c80f3a49c8f13f8d45b8c857fbcbc8bc4a8e4d3eb4b10f4d4604fa08dce601aaf0f470216fe1b51850b4acf21b179c45070ac7b03a9",
    )
    .unwrap_or([0; 65]);
    let script_pubkey = script::Builder::new()
        .push_slice(key)
        .push_opcode(opcodes::all::OP_CHECKSIG)
        .into_script();
    let coinbase = Transaction {
        version: transaction::Version::ONE,
        lock_time: absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig,
            sequence: Sequence::MAX,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(50 * 100_000_000),
            script_pubkey,
        }],
    };
    let merkle_root = TxMerkleNode::from_raw_hash(coinbase.compute_txid().to_raw_hash());
    Block {
        header: Header {
            version: Version::ONE,
            prev_blockhash: BlockHash::all_zeros(),
            merkle_root,
            time: 1_296_688_602,
            bits: CompactTarget::from_consensus(0x207f_ffff),
            nonce: 0,
        },
        txdata: vec![coinbase],
    }
}

/// Litecoin's block subsidy at `height`: 50 LTC, halving every 840,000
/// blocks (every 150 on regtest).
pub fn subsidy(network: LitecoinNetwork, height: u32) -> Amount {
    let interval = match network {
        LitecoinNetwork::Regtest => 150,
        _ => 840_000,
    };
    let halvings = height / interval;
    if halvings >= 64 {
        return Amount::ZERO;
    }
    Amount::from_sat((50 * 100_000_000u64) >> halvings)
}

type Graph = IndexedTxGraph<ConfirmationBlockTime, KeychainTxOutIndex<KeychainKind>>;

enum Command {
    Update(oneshot::Sender<Result<ChainUpdate, SyncError>>),
    Broadcast(Transaction, oneshot::Sender<Result<(), SyncError>>),
    FeeRates(usize, oneshot::Sender<Vec<FeeRate>>),
    MinRelay(oneshot::Sender<Option<FeeRate>>),
}

/// The Litecoin light client for one wallet.
///
/// Build it with [`LitecoinSource::new`], then call
/// [`LitecoinSource::start`] from inside a Tokio runtime.
pub struct LitecoinSource {
    commands: mpsc::Sender<Command>,
    engine: Option<Engine>,
    task: Option<tokio::task::JoinHandle<()>>,
    disagree: Arc<AtomicBool>,
    /// While a restore crosses to the release checkpoint: the height its
    /// verified headers have reached (0 otherwise).
    crossing_at: Arc<AtomicU32>,
    /// The release checkpoint's height: where a crossing ends.
    release_height: u32,
    /// Built with swap contracts to watch ([`LitecoinSource::new_watching`]).
    watching: bool,
    /// What [`LitecoinSource::clock_wrong`] reads.
    clock_wrong: Arc<AtomicBool>,
}

impl std::fmt::Debug for LitecoinSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LitecoinSource")
            .field("started", &self.task.is_some())
            .field("health", &self.health())
            .finish_non_exhaustive()
    }
}

impl LitecoinSource {
    /// Prepares the client for `wallet`, a Litecoin wallet. Opens no
    /// connection yet.
    pub fn new(wallet: &BtcWallet, config: LtcConfig) -> Result<LitecoinSource, SyncError> {
        Self::build(wallet, Vec::new(), config)
    }

    /// Prepares the client for `wallet` and the swap contracts in `watch`,
    /// followed together: every filter is matched against the contracts'
    /// scripts too, and each matching block is applied to each contract's
    /// own record, as Bitcoin's client does for its watch wallets
    /// (`KyotoSource::new_watching`). With nothing watched this is
    /// [`LitecoinSource::new`].
    ///
    /// The set of contracts is fixed when the client is built: after
    /// [`HtlcWatchList::watch`] or `unwatch` the app builds a new one, which
    /// scans again from the earliest point any of them (or the wallet)
    /// stopped. As for Bitcoin, watching needs `config.start` to be
    /// [`StartFrom::LastSync`]: a restore or a new wallet's first sync runs
    /// alone first. Take its updates with [`crate::sync_once_watching`];
    /// plain `next_update` refuses ([`SyncError::Watching`]).
    pub fn new_watching(
        wallet: &BtcWallet,
        watch: &HtlcWatchList,
        config: LtcConfig,
    ) -> Result<LitecoinSource, SyncError> {
        if watch.is_empty() {
            return Self::new(wallet, config);
        }
        if wallet.coin() != Coin::Litecoin {
            return Err(SyncError::WrongCoin);
        }
        if config.start != StartFrom::LastSync {
            return Err(SyncError::WatchNeedsSyncedWallet);
        }
        // The same chain as the wallet's: Litecoin's genesis, not only the
        // same rust-bitcoin network type.
        if watch.network() != wallet.network()
            || watch.genesis() != wallet.checkpoint_at_or_below(0).hash()
        {
            return Err(SyncError::Watch(WatchError::WrongNetwork));
        }
        let watches = watch
            .iter()
            .map(|w| WatchScan {
                id: w.id(),
                script: w.htlc().script_pubkey(),
                graph: IndexedTxGraph::new(w.bdk().spk_index().clone()),
                initial_index: w.bdk().spk_index().clone(),
                cp: w.bdk().latest_checkpoint(),
                initial_cp: w.bdk().latest_checkpoint(),
            })
            .collect();
        Self::build(wallet, watches, config)
    }

    fn build(
        wallet: &BtcWallet,
        watches: Vec<WatchScan>,
        config: LtcConfig,
    ) -> Result<LitecoinSource, SyncError> {
        if wallet.coin() != Coin::Litecoin {
            return Err(SyncError::WrongCoin);
        }
        let network = LitecoinNetwork::for_keystead(wallet.account().network());
        config.check(network)?;
        let release = release_checkpoint(network);
        // Only mainnet crosses from SegWit (owner, 2026-12-06): a testnet
        // restore keeps the fast start at the release checkpoint.
        let segwit = match network {
            LitecoinNetwork::Mainnet => segwit_checkpoint(network),
            _ => None,
        };
        let bdk = wallet.bdk();
        let wallet_tip = bdk.latest_checkpoint();
        let low = watches
            .iter()
            .map(|w| w.cp.height())
            .fold(wallet_tip.height(), u32::min);
        let plan = plan(
            config.start,
            (wallet_tip.height(), wallet_tip.hash()),
            low,
            release.height,
            segwit.as_ref().map(|s| s.height),
        )?;
        let params = LtcParams::for_network(network);
        let (chain, crossing, stored_need) = match (plan, segwit) {
            (Plan::Cross { start, start_hash }, Some(segwit)) => (
                HeaderChain::new(params, segwit.clone()),
                Some(Crossing::new(segwit, start, start_hash, &wallet_tip)),
                None,
            ),
            (Plan::Release { need }, _) => {
                (HeaderChain::new(params, release.clone()), None, Some(need))
            }
            // plan() crosses only from a SegWit checkpoint.
            (Plan::Cross { .. }, None) => return Err(SyncError::RestoreBeforeCheckpoint),
        };
        if let Some(c) = &crossing {
            // A start at the SegWit checkpoint itself is checked here: the
            // crossing checks only the blocks it fetches.
            if c.start == c.segwit.height
                && c.start_hash
                    .is_some_and(|h| h != c.segwit.header.block_hash())
            {
                return Err(SyncError::RestoreBeforeCheckpoint);
            }
        }
        let restore = matches!(
            config.start,
            StartFrom::Restore | StartFrom::RestoreFrom { .. }
        );
        let scripts_ahead = if restore {
            RECOVERY_SCRIPTS.max(bdk.spk_index().lookahead())
        } else {
            bdk.spk_index().lookahead()
        };
        let (commands, inbox) = mpsc::channel(16);
        let disagree = Arc::new(AtomicBool::new(false));
        let crossing_at = Arc::new(AtomicU32::new(
            crossing.as_ref().map_or(0, |c| c.segwit.height),
        ));
        let release_height = release.height;
        let watching = !watches.is_empty();
        let clock_wrong = Arc::new(AtomicBool::new(false));
        let engine = Engine {
            network,
            store: config.header_store.clone(),
            config,
            fheaders: FilterHeaders::new(
                chain.checkpoint().height,
                chain.checkpoint().filter_header,
            ),
            chain,
            release,
            crossing,
            stored_need,
            saved_tip: None,
            initial_index: bdk.spk_index().clone(),
            peers: Vec::new(),
            addrs: Vec::new(),
            candidates: Vec::new(),
            avoid: HashSet::new(),
            wallet_cp: bdk.latest_checkpoint(),
            cp: bdk.latest_checkpoint(),
            graph: IndexedTxGraph::new(bdk.spk_index().clone()),
            scripts_ahead,
            watches,
            scanned: None,
            synced_once: false,
            fresh: false,
            disagree: disagree.clone(),
            crossing_at: crossing_at.clone(),
            crossing_batch: MAX_HEADERS as u32,
            slow_headers: SLOW_HEADERS,
            inbox,
            waiting: None,
            rng: RandomState::new(),
            ahead_of_clock: HashSet::new(),
            clock_wrong: clock_wrong.clone(),
        };
        Ok(LitecoinSource {
            commands,
            engine: Some(engine),
            task: None,
            disagree,
            crossing_at,
            release_height,
            watching,
            clock_wrong,
        })
    }

    /// Whether this source watches swap contracts.
    pub fn is_watching(&self) -> bool {
        self.watching
    }

    /// Whether this computer's clock looks wrong (review of 6.4, R-2):
    /// peers of several network groups all sent headers ahead of it, and
    /// none has connected since. Litecoin can't sync until the clock is
    /// right; the app says so instead of trying peer after peer in
    /// silence. Clears once headers connect again.
    pub fn clock_wrong(&self) -> bool {
        self.clock_wrong.load(Ordering::Relaxed)
    }

    /// While a restore crosses from before the release checkpoint (review
    /// of 6.4, M-4): the height its verified headers (and the filters up
    /// to them) have reached, and the release checkpoint's height, where
    /// the crossing ends. `None` when not crossing.
    pub fn restoring(&self) -> Option<(u32, u32)> {
        match self.crossing_at.load(Ordering::Relaxed) {
            0 => None,
            at => Some((at.min(self.release_height), self.release_height)),
        }
    }

    /// Starts the client on the current Tokio runtime. Panics outside one
    /// (as `tokio::spawn` does); calling it twice does nothing.
    pub fn start(&mut self) {
        if let Some(engine) = self.engine.take() {
            self.task = Some(tokio::spawn(engine.run()));
        }
    }

    /// Stops the client.
    pub fn shutdown(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, SyncError> {
        if self.task.is_none() {
            return Err(SyncError::NotStarted);
        }
        let (tx, rx) = oneshot::channel();
        self.commands
            .send(make(tx))
            .await
            .map_err(|_| SyncError::Stopped)?;
        rx.await.map_err(|_| SyncError::Stopped)
    }
}

impl LitecoinSource {
    /// Offers `tx` to peers again without waiting (a payment of ours not
    /// yet in a block, after a restart). Dropped only if the task's queue is
    /// full; the next session offers it again.
    pub fn offer(&self, tx: &Transaction) {
        let (reply, _) = oneshot::channel();
        let _ = self
            .commands
            .try_send(Command::Broadcast(tx.clone(), reply));
    }
}

impl Drop for LitecoinSource {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ChainSource for LitecoinSource {
    async fn next_update(&mut self) -> Result<Update, SyncError> {
        if self.watching {
            // Taking the wallet's update alone would drop the contracts'.
            return Err(SyncError::Watching);
        }
        Ok(self.ask(Command::Update).await??.wallet)
    }

    async fn next_chain_update(&mut self) -> Result<ChainUpdate, SyncError> {
        self.ask(Command::Update).await?
    }

    async fn broadcast(&mut self, tx: &Transaction) -> Result<(), SyncError> {
        if self.task.is_none() {
            return Err(SyncError::NotStarted);
        }
        // Queued at once or refused (review of the B-1 fix, L1): a payment
        // the app counts as sent after a timeout must be in the queue, never
        // still waiting for room in it.
        let (reply, answer) = oneshot::channel();
        self.commands
            .try_send(Command::Broadcast(tx.clone(), reply))
            .map_err(|_| SyncError::Broadcast)?;
        answer.await.map_err(|_| SyncError::Stopped)?
    }

    fn health(&self) -> SyncHealth {
        if self.disagree.load(Ordering::Relaxed) {
            SyncHealth::PeersDisagree
        } else {
            SyncHealth::Ok
        }
    }

    fn coin(&self) -> Coin {
        Coin::Litecoin
    }
}

impl FeeSource for LitecoinSource {
    async fn recent_block_fee_rates(&mut self, n: usize) -> Result<Vec<FeeRate>, SyncError> {
        self.ask(|reply| Command::FeeRates(n.min(FEE_ESTIMATE_BLOCKS), reply))
            .await
    }

    async fn min_relay_fee_rate(&mut self) -> Result<Option<FeeRate>, SyncError> {
        self.ask(Command::MinRelay).await
    }
}

/// One watched swap contract, as the task follows it.
struct WatchScan {
    /// The key its updates go under ([`crate::WatchedHtlc::id`]).
    id: DescriptorId,
    /// The contract's output script: what filters are matched against.
    /// BIP158 filters hold every spent output's script too, so its spends
    /// match as well as its fundings.
    script: ScriptBuf,
    /// Every transaction found paying or spending it since the source
    /// started, indexed by its watch wallet's own index (which knows the
    /// fundings it saw before, so later spends of them are kept).
    graph: Graph,
    /// The index the graph started from (a crossing that starts over
    /// drops what it found).
    initial_index: KeychainTxOutIndex<KeychainKind>,
    /// Its watch wallet's chain, plus every block from where the scan
    /// started, as `Engine::cp` is for the wallet.
    cp: CheckPoint,
    /// Its watch wallet's chain when the source was built.
    initial_cp: CheckPoint,
}

/// The network a peer's address is in, as Bitcoin Core and Litecoin Core
/// group peers: an IPv4 /16 or an IPv6 /32 (an IPv4-mapped IPv6 address
/// as its IPv4 one). Many addresses in one group are cheap for one
/// operator; many groups are not (review of 6.4, R-1). Peers the user
/// named themselves ("only these peers") are each their own group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NetGroup {
    V4([u8; 2]),
    V6([u8; 4]),
    Named(SocketAddr),
}

fn net_group(addr: SocketAddr) -> NetGroup {
    match addr.ip().to_canonical() {
        std::net::IpAddr::V4(ip) => {
            let o = ip.octets();
            NetGroup::V4([o[0], o[1]])
        }
        std::net::IpAddr::V6(ip) => {
            let o = ip.octets();
            NetGroup::V6([o[0], o[1], o[2], o[3]])
        }
    }
}

/// A restore crossing from the SegWit checkpoint to the release one.
struct Crossing {
    segwit: Checkpoint,
    /// The restore's own start and its hash, as the client was built: what
    /// its resume point is saved under, even after `start` moves (R-5).
    origin: (u32, Option<BlockHash>),
    /// The highest block the scan starts after.
    start: u32,
    /// `start`'s hash, when the wallet knows it: the chain must agree,
    /// checked once it has landed ([`BlockCheck`]).
    start_hash: Option<BlockHash>,
    /// The highest block whose filter was checked so far.
    scanned: u32,
    /// Network groups of the peers that couldn't continue our headers
    /// since a peer of another group last extended them.
    doubters: HashSet<NetGroup>,
    /// The group of the peer that last extended them.
    extended_by: Option<NetGroup>,
    /// After each batch: where the crossing stood, by the group of the
    /// peer that extended it (the latest per group, oldest first, at most
    /// [`MAX_ROLLBACK_POINTS`]). Doubts roll back to the latest a group
    /// that doesn't doubt extended (review of 6.4, R-1).
    points: Vec<(NetGroup, ResumePoint)>,
    /// Times it started over because peers led it off.
    restarts: u32,
    /// Which peer is asked for the next batch: they take turns.
    turn: usize,
    /// When headers last came in.
    progress_at: tokio::time::Instant,
    /// The wallet's own blocks from after the SegWit checkpoint up to
    /// `start`, with the chain's hash at each as the headers passed.
    checks: Vec<BlockCheck>,
    /// The real blocks where the wallet's own weren't, found by an earlier
    /// landing: they join the wallet's chain, replacing its own there.
    displace: Vec<BlockId>,
    /// The blocks whose filters matched, in the order they were applied
    /// (what a resume point lists).
    matched: Vec<BlockId>,
    /// A resumed crossing's matched blocks, to fetch and apply again (in
    /// that order) before it carries on.
    pending: VecDeque<BlockId>,
}

/// One of the wallet's blocks, and the crossing chain's hash at its height
/// (review of 6.4, M-3: compared only after landing, so headers no
/// checkpoint has vouched for yet can't stop a restore).
#[derive(Clone, Copy, Debug)]
struct BlockCheck {
    block: BlockId,
    seen: Option<BlockHash>,
}

impl Crossing {
    fn new(
        segwit: Checkpoint,
        start: u32,
        start_hash: Option<BlockHash>,
        wallet_tip: &CheckPoint,
    ) -> Crossing {
        let mut checks: Vec<BlockCheck> = wallet_tip
            .iter()
            .map(|cp| cp.block_id())
            .filter(|b| b.height > segwit.height && b.height <= start)
            .map(|block| BlockCheck { block, seen: None })
            .collect();
        if let Some(hash) = start_hash {
            if start > segwit.height && !checks.iter().any(|k| k.block.height == start) {
                checks.push(BlockCheck {
                    block: BlockId {
                        height: start,
                        hash,
                    },
                    seen: None,
                });
            }
        }
        Crossing {
            segwit,
            origin: (start, start_hash),
            start,
            start_hash,
            scanned: start,
            doubters: HashSet::new(),
            extended_by: None,
            points: Vec::new(),
            restarts: 0,
            turn: 0,
            progress_at: tokio::time::Instant::now(),
            checks,
            displace: Vec::new(),
            matched: Vec::new(),
            pending: VecDeque::new(),
        }
    }
}

/// The highest block of `tip`'s chain at or above `floor` that `chain`
/// holds too; `floor` if none does.
fn shared_height(chain: &HeaderChain, tip: &CheckPoint, floor: u32) -> u32 {
    for block in tip.iter() {
        if block.height() < floor {
            break;
        }
        if chain.hash_at(block.height()) == Some(block.hash()) {
            return block.height();
        }
    }
    floor
}

/// The reason a client stopped, again for the next caller: the same for
/// the stops it can give (its other errors aren't cloneable, and only
/// these end a client).
fn again(e: &SyncError) -> SyncError {
    match e {
        SyncError::RestoreStuck => SyncError::RestoreStuck,
        SyncError::RestoreBeforeCheckpoint => SyncError::RestoreBeforeCheckpoint,
        _ => SyncError::Stopped,
    }
}

/// What the task owns.
struct Engine {
    network: LitecoinNetwork,
    config: LtcConfig,
    chain: HeaderChain,
    fheaders: FilterHeaders,
    /// This release's checkpoint.
    release: Checkpoint,
    /// A restore from before it, until it reaches it.
    crossing: Option<Crossing>,
    /// Where the chain is kept between runs.
    store: Option<Arc<dyn HeaderStore>>,
    /// A kept chain may be used if it starts no higher than this (set
    /// until it is first read).
    stored_need: Option<u32>,
    /// The tip last saved.
    saved_tip: Option<u32>,
    /// The wallet's index when the source was built (a crossing that
    /// starts over drops what it found).
    initial_index: KeychainTxOutIndex<KeychainKind>,
    peers: Vec<Peer<TcpStream>>,
    /// `peers[i]`'s address.
    addrs: Vec<SocketAddr>,
    candidates: Vec<SocketAddr>,
    /// Peers that misbehaved or failed, not tried again this run.
    avoid: HashSet<SocketAddr>,
    /// The wallet's chain when the source was built.
    wallet_cp: CheckPoint,
    /// The chain the next update carries: the wallet's, plus every block
    /// from where the scan started.
    cp: CheckPoint,
    /// Every relevant transaction found since the source started.
    graph: Graph,
    scripts_ahead: u32,
    /// The swap contracts followed with the wallet (empty unless built with
    /// [`LitecoinSource::new_watching`]).
    watches: Vec<WatchScan>,
    /// The highest block whose filter was checked and, if it matched,
    /// applied. `None` until the first headers are in.
    scanned: Option<u32>,
    synced_once: bool,
    /// Synced since the last update was taken.
    fresh: bool,
    disagree: Arc<AtomicBool>,
    /// What [`LitecoinSource::restoring`] reads.
    crossing_at: Arc<AtomicU32>,
    /// Headers asked of a peer per crossing batch (fewer only in tests).
    crossing_batch: u32,
    /// [`SLOW_HEADERS`] (shorter only in tests).
    slow_headers: Duration,
    inbox: mpsc::Receiver<Command>,
    /// An update asked for before there was one to give.
    waiting: Option<oneshot::Sender<Result<ChainUpdate, SyncError>>>,
    rng: RandomState,
    /// Network groups whose peers sent headers ahead of our clock since
    /// headers last connected (review of 6.4, R-2).
    ahead_of_clock: HashSet<NetGroup>,
    /// What [`LitecoinSource::clock_wrong`] reads.
    clock_wrong: Arc<AtomicBool>,
}

/// Why a round stopped early: the peer at fault (to drop), or a reason to
/// stop the whole client.
enum RoundError {
    Peer {
        addr: SocketAddr,
    },
    NoPeers,
    /// Our clock looks wrong (R-2): no peer is at fault, so none is
    /// dropped; it waits, and asks again.
    Clock,
    Fatal(SyncError),
}

impl Engine {
    async fn run(mut self) {
        self.load_chain();
        loop {
            match self.round().await {
                Ok(changed) => {
                    self.fresh |= changed || !self.synced_once;
                    self.synced_once = true;
                    self.answer_waiting();
                    self.keep_chain();
                    self.idle(POLL).await;
                }
                Err(RoundError::Peer { addr }) => self.drop_peer(addr),
                Err(RoundError::NoPeers | RoundError::Clock) => self.idle(RETRY).await,
                Err(RoundError::Fatal(e)) => {
                    self.crossing_at.store(0, Ordering::Relaxed);
                    if let Some(w) = self.waiting.take() {
                        let _ = w.send(Err(again(&e)));
                    }
                    // Answer whatever comes next with the stop, in the same
                    // words: the caller may have stopped waiting when it
                    // came (review of 6.4, M-2).
                    while let Some(cmd) = self.inbox.recv().await {
                        self.refuse(cmd, &e);
                    }
                    return;
                }
            }
            if self.inbox.is_closed() && self.waiting.is_none() {
                return;
            }
        }
    }

    /// Starts from the chain kept by an earlier run, if there is one that
    /// checks out and starts low enough for this scan; a file that doesn't
    /// check out is set aside.
    fn load_chain(&mut self) {
        if self.crossing.is_some() {
            self.load_resume();
            return;
        }
        let (Some(store), Some(need)) = (self.store.clone(), self.stored_need.take()) else {
            return;
        };
        let Some(bytes) = store.load() else {
            return;
        };
        match store::decode(&bytes, *self.chain.params(), &self.release, Self::now()) {
            Ok(chain) if chain.checkpoint().height <= need => {
                self.fheaders =
                    FilterHeaders::new(chain.checkpoint().height, chain.checkpoint().filter_header);
                self.saved_tip = Some(chain.tip_height());
                self.chain = chain;
            }
            // Sound, but starting above where this scan must (a wallet
            // store rebuilt, say): unused, and replaced at the next save.
            Ok(_) => {}
            // Only real damage is set aside (review of 6.4, L-4): a sound
            // file from an older release, or ahead of a clock moved back,
            // is replaced at the next save instead of piling up.
            Err(e) if e.is_damage() => store.set_aside(),
            Err(_) => {}
        }
    }

    /// Carries an interrupted crossing on from its resume point, if one
    /// was saved for this restore and checks out (review of 6.4, M-4). A
    /// client watching swap contracts neither keeps nor uses one: their
    /// scripts weren't part of what it matched.
    fn load_resume(&mut self) {
        if !self.watches.is_empty() {
            return;
        }
        let (Some(store), Some(c)) = (self.store.clone(), self.crossing.as_ref()) else {
            return;
        };
        let Some(bytes) = store.load() else {
            return;
        };
        let point = match store::decode_resume(
            &bytes,
            *self.chain.params(),
            &self.release,
            &c.segwit,
            c.start,
            c.start_hash,
        ) {
            Ok(point) => point,
            Err(e) if e.is_damage() => return store.set_aside(),
            // The header chain, or another restore's: replaced at the next
            // save.
            Err(_) => return,
        };
        self.resume(point);
    }

    /// Starts the crossing from `point` (checked by
    /// [`store::decode_resume`]): its checkpoint, what it found to fetch
    /// again, what it saw of the wallet's own blocks, and its start if a
    /// landing had moved it lower (R-5).
    fn resume(&mut self, point: ResumePoint) {
        let Some(c) = self.crossing.as_mut() else {
            return;
        };
        if point.start < c.start {
            c.start = point.start;
            c.start_hash = point.start_hash;
            let start = c.start;
            c.checks.retain(|k| k.block.height <= start);
        }
        for check in &mut c.checks {
            check.seen = point
                .checks
                .iter()
                .find(|(h, hash, _)| *h == check.block.height && *hash == check.block.hash)
                .and_then(|(_, _, seen)| *seen);
        }
        let block = |(height, hash): (u32, BlockHash)| BlockId { height, hash };
        c.displace = point.displace.into_iter().map(block).collect();
        c.pending = point.matched.into_iter().map(block).collect();
        c.scanned = point.base.height.max(c.start);
        let displace = c.displace.clone();
        self.crossing_at.store(point.base.height, Ordering::Relaxed);
        self.fheaders = FilterHeaders::new(point.base.height, point.base.filter_header);
        self.chain = HeaderChain::new(*self.chain.params(), point.base);
        for b in displace {
            self.add_block(b);
        }
    }

    /// Saves where the crossing stands (just after a batch, when the chain
    /// holds only its last block): not while peers disagree about filter
    /// headers, unless it is a start over (whose resume point is the SegWit
    /// checkpoint, replacing one that may have led it off).
    fn save_resume(&mut self, start_over: bool) {
        if !start_over && (!self.watches.is_empty() || self.disagree.load(Ordering::Relaxed)) {
            return;
        }
        if let Some(point) = self.point_here() {
            self.save_point(&point);
        }
    }

    /// Where the crossing stands, as a resume point: only just after a
    /// batch (or a start over), when the chain holds only its last block
    /// and nothing is waiting to be fetched again.
    fn point_here(&self) -> Option<ResumePoint> {
        let c = self.crossing.as_ref()?;
        if !c.pending.is_empty() || self.chain.held() != 1 {
            return None;
        }
        let pair = |b: &BlockId| (b.height, b.hash);
        Some(ResumePoint {
            start: c.start,
            start_hash: c.start_hash,
            base: self.chain.checkpoint().clone(),
            matched: c.matched.iter().map(pair).collect(),
            checks: c
                .checks
                .iter()
                .map(|k| (k.block.height, k.block.hash, k.seen))
                .collect(),
            displace: c.displace.iter().map(pair).collect(),
            // Saved under the restore's own start, so the next client,
            // built from it, carries on from here (R-5).
            moved_from: ((c.start, c.start_hash) != c.origin).then_some(c.origin),
        })
    }

    /// Saves `point` as the resume point.
    fn save_point(&self, point: &ResumePoint) {
        let (Some(store), Some(c)) = (&self.store, &self.crossing) else {
            return;
        };
        let point = point.clone();
        match store::encode_resume(self.network, &self.release, &c.segwit, &point) {
            Some(bytes) => store.save(&bytes),
            // Too much to list: a resume point at the SegWit checkpoint
            // (a start over), rather than a stale one.
            None => {
                let reset = ResumePoint {
                    base: c.segwit.clone(),
                    matched: Vec::new(),
                    checks: Vec::new(),
                    displace: Vec::new(),
                    ..point
                };
                if let Some(bytes) =
                    store::encode_resume(self.network, &self.release, &c.segwit, &reset)
                {
                    store.save(&bytes);
                }
            }
        }
    }

    /// Saves the chain every few blocks, once a round has ended in sync:
    /// never mid-restore, and never while peers disagree about filter
    /// headers (the kept start's filter header would carry their dispute
    /// into later runs). A long run's chain is trimmed to the same window.
    fn keep_chain(&mut self) {
        if self.crossing.is_some() || self.disagree.load(Ordering::Relaxed) {
            return;
        }
        let tip = self.chain.tip_height();
        if self.chain.held() > 2 * KEEP_HEADERS as usize {
            let base = tip - KEEP_HEADERS;
            let scanned = self.scanned.unwrap_or(0);
            if let (true, Some(fh)) = (base <= scanned, self.fheaders.get(base)) {
                self.chain.rebase(base, fh);
                self.fheaders.rebase(base);
            }
        }
        let Some(store) = &self.store else {
            return;
        };
        if self
            .saved_tip
            .is_some_and(|saved| tip < saved.saturating_add(SAVE_EVERY))
        {
            return;
        }
        if let Some(bytes) = store::encode(&self.chain, &self.fheaders, &self.release) {
            store.save(&bytes);
            self.saved_tip = Some(tip);
        }
    }

    fn refuse(&mut self, cmd: Command, why: &SyncError) {
        match cmd {
            Command::Update(r) => drop(r.send(Err(again(why)))),
            Command::Broadcast(_, r) => drop(r.send(Err(SyncError::Stopped))),
            Command::FeeRates(_, r) => drop(r.send(Vec::new())),
            Command::MinRelay(r) => drop(r.send(None)),
        }
    }

    /// Waits `time`, handling commands meanwhile.
    async fn idle(&mut self, time: Duration) {
        let until = tokio::time::Instant::now() + time;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(until) => return,
                cmd = self.inbox.recv() => match cmd {
                    Some(cmd) => self.handle(cmd).await,
                    None => return,
                },
            }
        }
    }

    async fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Update(reply) => {
                self.waiting = Some(reply);
                self.answer_waiting();
            }
            Command::Broadcast(tx, reply) => {
                // Sent even if the caller stopped waiting (BTC review B-1): the
                // app counts a timed-out payment as sent, never as "try
                // again", so it must go out, as Bitcoin's client sends a
                // queued one when a peer asks.
                let mut sent = false;
                for peer in &mut self.peers {
                    sent |= peer.send_tx(&tx).await.is_ok();
                }
                let _ = reply.send(if sent {
                    Ok(())
                } else {
                    Err(SyncError::Broadcast)
                });
            }
            Command::FeeRates(n, reply) => {
                let rates = self.fee_rates(n).await;
                let _ = reply.send(rates);
            }
            Command::MinRelay(reply) => {
                // BIP133's rate is per 1,000 virtual bytes: a quarter of
                // that per 1,000 weight units.
                let rate = self
                    .peers
                    .iter()
                    .filter_map(|p| p.fee_filter)
                    .min()
                    .map(|r| FeeRate::from_sat_per_kwu((r.max(0) as u64) / 4));
                let _ = reply.send(rate);
            }
        }
    }

    /// Gives the waiting caller the update, if synced since the last one.
    /// Every update carries everything found since the source started
    /// (BDK applies it again harmlessly), so one the caller dropped after
    /// it was sent loses nothing (review of L3, M1).
    fn answer_waiting(&mut self) {
        if !self.fresh {
            return;
        }
        let Some(reply) = self.waiting.take() else {
            return;
        };
        if reply.send(Ok(self.update())).is_ok() {
            self.fresh = false;
        }
    }

    /// Everything found since the source started: the wallet's update and
    /// each watched contract's.
    fn update(&self) -> ChainUpdate {
        ChainUpdate {
            wallet: Update {
                tx_update: TxUpdate::from(self.graph.graph().clone()),
                last_active_indices: self.graph.index.last_used_indices(),
                chain: Some(self.cp.clone()),
            },
            watched: self
                .watches
                .iter()
                .map(|w| {
                    (
                        w.id,
                        Update {
                            tx_update: TxUpdate::from(w.graph.graph().clone()),
                            last_active_indices: w.graph.index.last_used_indices(),
                            chain: Some(w.cp.clone()),
                        },
                    )
                })
                .collect(),
        }
    }

    fn drop_peer(&mut self, addr: SocketAddr) {
        if let Some(i) = self.addrs.iter().position(|a| *a == addr) {
            self.addrs.remove(i);
            self.peers.remove(i);
        }
        self.avoid.insert(addr);
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn required(&self) -> usize {
        if self.config.peers_only {
            self.config
                .required_peers
                .max(1)
                .min(self.config.peers.len() as u8) as usize
        } else {
            self.config.required_peers.max(1) as usize
        }
    }

    /// Connects until `want` peers are up, trying each known address at
    /// most once per call (review of L3, H1: it used to refill forever
    /// when fewer than `want` could be reached).
    async fn ensure_peers(&mut self, want: usize) -> Result<(), RoundError> {
        let mut refilled = false;
        while self.peers.len() < want {
            if self.candidates.is_empty() {
                if refilled {
                    return Err(RoundError::NoPeers);
                }
                refilled = true;
                self.candidates = self.config.peers.clone();
                if !self.config.peers_only {
                    let mut found = peer::seed_addresses(self.network).await;
                    // Shuffled so every client doesn't pick the same nodes
                    // (not security: any honest peer will do).
                    found.sort_by_key(|a| self.rng.hash_one(a));
                    found.truncate(MAX_CANDIDATES);
                    self.candidates.extend(found);
                }
                let (avoid, addrs) = (&self.avoid, &self.addrs);
                self.candidates
                    .retain(|a| !avoid.contains(a) && !addrs.contains(a));
                // Tried in order: the user's own nodes first.
                self.candidates.reverse();
                if self.candidates.is_empty() {
                    // Everyone failed once: forgive them and wait.
                    self.avoid.clear();
                    return Err(RoundError::NoPeers);
                }
            }
            let Some(addr) = self.candidates.pop() else {
                continue;
            };
            if self.addrs.contains(&addr) {
                continue;
            }
            let nonce = self.rng.hash_one((addr, Self::now()));
            match peer::connect(
                addr,
                self.network,
                Self::now() as i64,
                nonce,
                CONNECT_TIMEOUT,
            )
            .await
            {
                Ok(p) => {
                    self.peers.push(p);
                    self.addrs.push(addr);
                }
                Err(_) => {
                    self.avoid.insert(addr);
                }
            }
        }
        Ok(())
    }

    /// One pass: headers, filter headers, filters and blocks up to the
    /// tip. Returns whether anything changed for the wallet.
    async fn round(&mut self) -> Result<bool, RoundError> {
        let required = self.required();
        self.ensure_peers(required).await?;
        if self.crossing.is_some() {
            self.cross().await?;
        }

        // Headers from each peer: the branch with the most work wins.
        let now = Self::now();
        let mut bad = None;
        for i in 0..self.peers.len() {
            match sync_headers(&mut self.chain, &mut self.peers[i], now).await {
                Ok(Connected::Extended { .. } | Connected::Reorganized { .. }) => {
                    self.headers_connected();
                }
                Ok(_) => {}
                // Kept, as before; noted, so a clock set back shows (R-2).
                Err(HeaderSyncError::Header(HeaderError::TimeTooNew { .. })) => {
                    let _ = self.ahead_of_clock(self.addrs[i]);
                }
                Err(HeaderSyncError::Header(e)) if !e.is_misbehaviour() => {}
                Err(_) => {
                    bad = Some(self.addrs[i]);
                    break;
                }
            }
        }
        // Whatever stopped the loop, a branch already switched to is
        // followed from its fork (review of L3, H2).
        let fork = self.chain.take_fork();
        if let Some(fork) = fork {
            self.fheaders.truncate_above(fork);
            if let Some(s) = self.scanned.as_mut() {
                *s = (*s).min(fork);
            }
        }
        if let Some(addr) = bad {
            return Err(RoundError::Peer { addr });
        }
        if self.scanned.is_none() {
            self.scanned = Some(self.scan_start().map_err(RoundError::Fatal)?);
        }

        self.sync_fheaders(required).await?;

        // Filters, then the blocks they match, from rotating peers.
        let from = self.scanned.unwrap_or(self.chain.tip_height()) + 1;
        let to = self.fheaders.tip_height();
        let mut changed = fork.is_some();
        if from <= to {
            changed = true;
            let mut start = from;
            while start <= to {
                let end = to.min(start.saturating_add(SCAN_CHUNK - 1));
                self.scan_chunk(start, end).await?;
                for height in start..=end {
                    if let Some(hash) = self.chain.hash_at(height) {
                        self.add_block(BlockId { height, hash });
                    }
                }
                self.scanned = Some(end);
                start = end + 1;
            }
        } else if !self.synced_once {
            // Nothing to scan (a new wallet): the tip, so it knows its height.
            self.add_block(BlockId {
                height: self.chain.tip_height(),
                hash: self.chain.tip_hash(),
            });
        }
        Ok(changed)
    }

    /// Brings the filter headers up to the chain's tip, from enough
    /// agreeing peers. If they split and no more peers can be found, the
    /// plurality is used (always flagged).
    async fn sync_fheaders(&mut self, required: usize) -> Result<(), RoundError> {
        let mut plurality = false;
        loop {
            let need = if plurality || self.peers.len() >= MAX_PEERS {
                1
            } else {
                required
            };
            match sync_filter_headers(&self.chain, &mut self.fheaders, &mut self.peers, need).await
            {
                Ok(round) => {
                    if round.disagreement {
                        // Kept for the life of the source, as for Bitcoin.
                        self.disagree.store(true, Ordering::Relaxed);
                    }
                    if self.fheaders.tip_height() >= self.chain.tip_height() {
                        break;
                    }
                    // Stuck on a split: ask one more peer.
                    self.disagree.store(true, Ordering::Relaxed);
                    if plurality || self.peers.len() >= MAX_PEERS {
                        return Err(RoundError::NoPeers);
                    }
                    let more = self.peers.len() + 1;
                    if self.ensure_peers(more).await.is_err() {
                        plurality = true;
                    }
                }
                Err(FilterError::TooFewPeers) => self.ensure_peers(required).await?,
                Err(FilterError::Misbehaved { peer, .. } | FilterError::Failed { peer, .. }) => {
                    return Err(RoundError::Peer {
                        addr: self.addrs[peer],
                    });
                }
            }
        }
        Ok(())
    }

    /// A restore from before the release checkpoint:
    /// headers from the SegWit checkpoint, a batch at a time from the
    /// peers in turn, each checked by Litecoin's full rules; their filter
    /// headers from enough agreeing peers; their filters scanned (from the
    /// restore's start); then everything behind the batch's last block
    /// forgotten, so memory stays at a batch however far it goes. The
    /// headers must reach the release checkpoint's block exactly, and the
    /// filter headers its filter header: by the hash links, every header
    /// and filter on the way was then the real one. Until then nothing
    /// found reaches the wallet (blocks with real-looking work can be made
    /// from 2017's difficulty), and if the headers miss, all found is
    /// dropped and it starts over with other peers. Commands are answered
    /// between batches.
    ///
    /// Review of 6.4: below the release checkpoint every batch must be
    /// full (2,000 headers, or all that is left), and the peers take turns
    /// (M-1); a peer whose header breaks a rule is let go without starting
    /// over, since the headers held were each checked and link back to the
    /// SegWit checkpoint (M-2); filter headers that miss at landing are
    /// asked for again before starting over (M-2); the wallet's own blocks
    /// are compared only once the landing has vouched for the chain (M-3);
    /// and after [`MAX_CROSSING_RESTARTS`] it stops and says so.
    async fn cross(&mut self) -> Result<(), RoundError> {
        loop {
            self.fetch_pending().await?;
            self.cross_to_release().await?;
            if self.land().await? {
                return Ok(());
            }
        }
    }

    /// Headers (with their filter headers and filters) up to the release
    /// checkpoint's height.
    async fn cross_to_release(&mut self) -> Result<(), RoundError> {
        let required = self.required();
        let (release_height, release_hash) =
            (self.release.height, self.release.header.block_hash());
        while self.chain.tip_height() < release_height {
            self.drain_inbox().await;
            if self.peers.is_empty() {
                return Err(RoundError::NoPeers);
            }
            let Some(c) = self.crossing.as_mut() else {
                return Ok(());
            };
            // The peers take turns, so one slow peer serves only its share.
            let i = c.turn % self.peers.len();
            c.turn = c.turn.wrapping_add(1);
            let addr = self.addrs[i];
            if c.progress_at.elapsed() >= CROSSING_STALL {
                // No new headers from any peer for a while: the one whose
                // turn it is goes, and another is found.
                c.progress_at = tokio::time::Instant::now();
                return Err(RoundError::Peer { addr });
            }
            let tip = self.chain.tip_height();
            // Nothing past the release checkpoint: the rest is the normal
            // sync's.
            let want = (release_height - tip).min(self.crossing_batch) as usize;
            let asked = tokio::time::Instant::now();
            let headers = self.peers[i]
                .get_headers(self.chain.locator())
                .await
                .map_err(|_| RoundError::Peer { addr })?;
            let slow = asked.elapsed() >= self.slow_headers;
            if headers.is_empty() {
                // It has nothing after our tip: our headers may be a branch
                // only another peer knew.
                return Err(self.doubt(addr));
            }
            if headers.len() < want {
                // A node at Litecoin's tip sends a full batch this far
                // below it: a short one is no progress, whatever it holds.
                return Err(RoundError::Peer { addr });
            }
            match self.chain.connect(&headers[..want], Self::now()) {
                Ok(Connected::Extended { .. }) => {}
                // It doesn't know our tip: as an empty answer.
                Ok(_) | Err(HeaderError::NotConnected) => return Err(self.doubt(addr)),
                // Ahead of our clock: this peer goes, unless peers of
                // several groups all were, when the clock is what's wrong
                // (R-2).
                Err(HeaderError::TimeTooNew { .. }) => return Err(self.ahead_of_clock(addr)),
                // A header that breaks a rule says nothing against the
                // headers held: only this peer goes.
                Err(_) => return Err(RoundError::Peer { addr }),
            }
            self.note_progress(addr, tip);
            let new_tip = self.chain.tip_height();
            if new_tip == release_height && self.chain.tip_hash() != release_hash {
                // Valid work, but not the chain this release vouches for.
                self.restart_crossing(None)?;
                return Err(RoundError::Peer { addr });
            }
            self.sync_fheaders(required).await?;
            self.scan_crossing().await?;
            // Scanned up to the tip (or not started yet): keep only the
            // last block, all the next batch's checks need. At the release
            // checkpoint the last batch stays, so its filter headers can be
            // asked for again if they miss.
            if new_tip < release_height {
                self.batch_done(new_tip);
            }
            if slow {
                // Used, but a node that slow is replaced by another.
                return Err(RoundError::Peer { addr });
            }
        }
        Ok(())
    }

    /// A batch up to `new_tip` checked and scanned: everything behind its
    /// last block forgotten, and where it stands kept, as the resume point
    /// and as the point its peer's group extended (R-1).
    fn batch_done(&mut self, new_tip: u32) {
        let Some(fh) = self.fheaders.get(new_tip) else {
            return;
        };
        self.chain.rebase(new_tip, fh);
        self.fheaders.rebase(new_tip);
        if let Some(point) = self.point_here() {
            if let Some(c) = self.crossing.as_mut() {
                if let Some(group) = c.extended_by {
                    c.points.retain(|(g, _)| *g != group);
                    c.points.push((group, point));
                    if c.points.len() > MAX_ROLLBACK_POINTS {
                        c.points.remove(0);
                    }
                }
            }
        }
        self.save_resume(false);
    }

    /// Scans the crossing's filters from the block after the last scanned
    /// up to the filter headers' tip, adding only the blocks that matched
    /// to the wallet's chain (a restore's two million wouldn't fit).
    async fn scan_crossing(&mut self) -> Result<(), RoundError> {
        let to = self.fheaders.tip_height();
        let Some(scanned) = self.crossing.as_ref().map(|c| c.scanned) else {
            return Ok(());
        };
        let mut start = scanned + 1;
        while start <= to {
            let end = to.min(start.saturating_add(SCAN_CHUNK - 1));
            let found = self.scan_chunk(start, end).await?;
            for &block in &found {
                self.add_block(block);
            }
            if let Some(c) = self.crossing.as_mut() {
                c.matched.extend(found);
                c.scanned = end;
            }
            start = end + 1;
        }
        Ok(())
    }

    /// A resumed crossing's matched blocks, fetched again (each checked
    /// against its hash, which our verified headers gave) and applied in
    /// the order they first were, so the wallet's addresses come into use
    /// as they did.
    async fn fetch_pending(&mut self) -> Result<(), RoundError> {
        loop {
            let Some(block) = self
                .crossing
                .as_ref()
                .and_then(|c| c.pending.front().copied())
            else {
                return Ok(());
            };
            self.drain_inbox().await;
            if self.peers.is_empty() {
                return Err(RoundError::NoPeers);
            }
            let i = block.height as usize % self.peers.len();
            let addr = self.addrs[i];
            let got = self.peers[i]
                .get_block(block.hash)
                .await
                .map_err(|_| RoundError::Peer { addr })?;
            self.apply_block(&got, block.height);
            self.add_block(block);
            if let Some(c) = self.crossing.as_mut() {
                c.pending.pop_front();
                c.matched.push(block);
            }
        }
    }

    /// At the release checkpoint's block: its filter header, or none of
    /// it; then the wallet's own blocks on the way. Returns whether it
    /// landed (false: it must cross again, from a lower start).
    async fn land(&mut self) -> Result<bool, RoundError> {
        let (release_height, release_hash, release_fh) = (
            self.release.height,
            self.release.header.block_hash(),
            self.release.filter_header,
        );
        if self.fheaders.get(release_height) != Some(release_fh) {
            self.disagree.store(true, Ordering::Relaxed);
            if self.refetch_last_span().await {
                // The filters of that span were checked against the wrong
                // headers: scanned again.
                self.scan_crossing().await?;
            } else {
                // The dispute is further back, and which peers led us off
                // can't be told: all are let go.
                for addr in self.addrs.clone() {
                    self.drop_peer(addr);
                }
                self.restart_crossing(None)?;
                return Err(RoundError::NoPeers);
            }
        }
        if self.start_moved() {
            return Ok(false);
        }
        self.chain = HeaderChain::new(*self.chain.params(), self.release.clone());
        self.fheaders = FilterHeaders::new(release_height, release_fh);
        self.add_block(BlockId {
            height: release_height,
            hash: release_hash,
        });
        let start = self.crossing.take().map_or(release_height, |c| c.start);
        self.crossing_at.store(0, Ordering::Relaxed);
        self.scanned = Some(release_height.max(start));
        Ok(true)
    }

    /// The filter headers missed the release checkpoint's: the last span
    /// (since the last batch kept) is asked for again from every peer,
    /// and from more if they can be found (review of 6.4, M-2). An answer
    /// that chains from the filter header held there to the release's is
    /// the real one, as the release vouches for it: taken, and the span's
    /// filters are to be scanned again. Peers whose answer from the same
    /// start misses are let go. Returns false if none reached it: the
    /// dispute is further back, and the crossing must start over.
    async fn refetch_last_span(&mut self) -> bool {
        let (release_height, release_hash, release_fh) = (
            self.release.height,
            self.release.header.block_hash(),
            self.release.filter_header,
        );
        let base = self.fheaders.base();
        let Some(prev) = self.fheaders.get(base) else {
            return false;
        };
        if base >= release_height || release_height - base > MAX_HEADERS as u32 {
            return false;
        }
        let more = (self.peers.len() + self.required()).min(MAX_PEERS);
        let _ = self.ensure_peers(more).await;
        let mut wrong = Vec::new();
        let mut found = None;
        for i in 0..self.peers.len() {
            let Ok(cf) = self.peers[i].get_cfheaders(base + 1, release_hash).await else {
                continue;
            };
            if cf.previous_filter_header != prev
                || cf.filter_hashes.len() != (release_height - base) as usize
            {
                // Disagrees further back (or answered something else).
                continue;
            }
            let mut fh = prev;
            let mut span = Vec::with_capacity(cf.filter_hashes.len());
            for hash in &cf.filter_hashes {
                fh = hash.filter_header(&fh);
                span.push(fh);
            }
            if fh == release_fh {
                found = Some(span);
                break;
            }
            wrong.push(self.addrs[i]);
        }
        for addr in wrong {
            self.drop_peer(addr);
        }
        let Some(span) = found else {
            return false;
        };
        self.fheaders.replace_above_base(span);
        if let Some(c) = self.crossing.as_mut() {
            c.scanned = c.scanned.min(base.max(c.start));
        }
        true
    }

    /// Headers came in from `addr` after block `from`: notes the progress,
    /// and the chain's hash at each of the wallet's own blocks they passed
    /// (compared only after landing, M-3).
    fn note_progress(&mut self, addr: SocketAddr, from: u32) {
        let tip = self.chain.tip_height();
        self.crossing_at.store(tip, Ordering::Relaxed);
        self.headers_connected();
        let group = self.group(addr);
        let Some(c) = self.crossing.as_mut() else {
            return;
        };
        // A peer of another group carried on from the headers held: they
        // aren't a branch only one operator knows, so earlier doubts lapse
        // (M-2, by group since R-1).
        if c.extended_by != Some(group) {
            c.doubters.clear();
        }
        c.extended_by = Some(group);
        c.progress_at = tokio::time::Instant::now();
        for check in &mut c.checks {
            if (from + 1..=tip).contains(&check.block.height) {
                check.seen = self.chain.hash_at(check.block.height);
            }
        }
    }

    /// The group `addr` is counted in: its network's ([`net_group`]), or
    /// its own when the user named the peers.
    fn group(&self, addr: SocketAddr) -> NetGroup {
        if self.config.peers_only {
            NetGroup::Named(addr)
        } else {
            net_group(addr)
        }
    }

    /// A peer couldn't continue the crossing's headers. It starts over
    /// once peers of [`CROSSING_DOUBTS`] or more network groups couldn't
    /// since a peer of another group last extended them, and they are
    /// most of the groups connected (counting the doubters let go):
    /// addresses in one group count once (review of 6.4, R-1).
    fn doubt(&mut self, addr: SocketAddr) -> RoundError {
        let group = self.group(addr);
        let mut connected: HashSet<NetGroup> = self.addrs.iter().map(|a| self.group(*a)).collect();
        let Some(c) = self.crossing.as_mut() else {
            return RoundError::Peer { addr };
        };
        c.doubters.insert(group);
        connected.extend(c.doubters.iter().copied());
        let doubting = c.doubters.len();
        if doubting >= CROSSING_DOUBTS && doubting * 2 > connected.len() {
            let doubters = c.doubters.clone();
            if let Err(e) = self.restart_crossing(Some(&doubters)) {
                return e;
            }
        }
        RoundError::Peer { addr }
    }

    /// Starts the crossing again because peers led it off: after doubts
    /// (`doubters`, their groups), from the last batch a peer of another
    /// group extended (R-1), else from the SegWit checkpoint. After
    /// [`MAX_CROSSING_RESTARTS`] the client stops with
    /// [`SyncError::RestoreStuck`], which the app shows (it then pauses,
    /// longer each time, and tries again with a new client).
    fn restart_crossing(&mut self, doubters: Option<&HashSet<NetGroup>>) -> Result<(), RoundError> {
        let Some(c) = self.crossing.as_mut() else {
            return Ok(());
        };
        c.restarts += 1;
        let stuck = c.restarts >= MAX_CROSSING_RESTARTS;
        let back_to = doubters.and_then(|d| c.points.iter().rposition(|(g, _)| !d.contains(g)));
        match back_to {
            Some(i) => {
                // The later points are the doubters' groups': dropped.
                c.points.truncate(i + 1);
                let point = c.points[i].1.clone();
                self.roll_back(point);
            }
            None => self.reset_crossing(),
        }
        if stuck {
            return Err(RoundError::Fatal(SyncError::RestoreStuck));
        }
        Ok(())
    }

    /// The crossing back at the SegWit checkpoint, with everything it
    /// found dropped.
    fn reset_crossing(&mut self) {
        let Some(c) = self.crossing.as_mut() else {
            return;
        };
        c.points.clear();
        let segwit = c.segwit.clone();
        self.drop_found();
        self.crossing_at.store(segwit.height, Ordering::Relaxed);
        self.fheaders = FilterHeaders::new(segwit.height, segwit.filter_header);
        self.chain = HeaderChain::new(*self.chain.params(), segwit);
        self.save_resume(true);
    }

    /// The crossing back at `point`, an earlier batch's (R-1): what was
    /// found after it dropped, and what it had found fetched again. It
    /// becomes the resume point too (the SegWit checkpoint while peers
    /// disagree about filter headers, as a start over saves).
    fn roll_back(&mut self, point: ResumePoint) {
        self.drop_found();
        let keep = self.watches.is_empty() && !self.disagree.load(Ordering::Relaxed);
        if keep {
            self.save_point(&point);
        } else if let Some(c) = self.crossing.as_ref() {
            let reset = ResumePoint {
                base: c.segwit.clone(),
                matched: Vec::new(),
                checks: Vec::new(),
                ..point.clone()
            };
            self.save_point(&reset);
        }
        self.resume(point);
    }

    /// Everything the crossing found dropped (the wallet's and contracts'
    /// graphs and chains back as the source was built, the real blocks to
    /// replace the wallet's own kept), ready to start again from a point.
    fn drop_found(&mut self) {
        let Some(c) = self.crossing.as_mut() else {
            return;
        };
        c.scanned = c.start;
        c.doubters.clear();
        c.extended_by = None;
        c.matched.clear();
        c.pending.clear();
        c.progress_at = tokio::time::Instant::now();
        for check in &mut c.checks {
            check.seen = None;
        }
        let displace = c.displace.clone();
        self.graph = IndexedTxGraph::new(self.initial_index.clone());
        self.cp = self.wallet_cp.clone();
        for w in &mut self.watches {
            w.graph = IndexedTxGraph::new(w.initial_index.clone());
            w.cp = w.initial_cp.clone();
        }
        for block in displace {
            self.add_block(block);
        }
    }

    /// Headers connected: the clock is fine (R-2).
    fn headers_connected(&mut self) {
        self.ahead_of_clock.clear();
        self.clock_wrong.store(false, Ordering::Relaxed);
    }

    /// `addr` sent headers ahead of our clock. Until peers of
    /// [`CLOCK_GROUPS`] groups (fewer if fewer peers are needed) all have,
    /// with none connecting since, the peer goes; after that our clock is
    /// taken to be wrong (R-2): no one else is dropped for it, the app
    /// says so, and the client waits and asks again.
    fn ahead_of_clock(&mut self, addr: SocketAddr) -> RoundError {
        let group = self.group(addr);
        if self.ahead_of_clock.len() < MAX_CLOCK_GROUPS {
            self.ahead_of_clock.insert(group);
        }
        if self.ahead_of_clock.len() >= self.required().clamp(1, CLOCK_GROUPS) {
            self.clock_wrong.store(true, Ordering::Relaxed);
            RoundError::Clock
        } else {
            RoundError::Peer { addr }
        }
    }

    /// After landing (review of 6.4, M-3): whether one of the wallet's own
    /// blocks below where the scan starts isn't on the chain just vouched
    /// for (a block reorganised away since it last synced, or a starting
    /// block that isn't Litecoin's). If so the scan must start lower, from
    /// the highest block they share (the SegWit checkpoint if none), and
    /// the real blocks at the others replace the wallet's there. Only
    /// verified headers decide this: no peer can stop a restore with it.
    fn start_moved(&mut self) -> bool {
        let Some(c) = self.crossing.as_mut() else {
            return false;
        };
        let Some(lowest_off) = c
            .checks
            .iter()
            .filter(|k| k.seen != Some(k.block.hash))
            .map(|k| k.block.height)
            .min()
        else {
            return false;
        };
        let shared = c
            .checks
            .iter()
            .filter(|k| k.block.height < lowest_off)
            .map(|k| k.block)
            .max_by_key(|b| b.height);
        c.start = shared.map_or(c.segwit.height, |b| b.height);
        c.start_hash = shared.map(|b| b.hash);
        let start = c.start;
        c.displace.extend(c.checks.iter().filter_map(|k| {
            let hash = k.seen?;
            (k.block.height > start && hash != k.block.hash).then_some(BlockId {
                height: k.block.height,
                hash,
            })
        }));
        c.checks.retain(|k| k.block.height <= start);
        self.reset_crossing();
        true
    }

    /// Answers the commands waiting, without blocking.
    async fn drain_inbox(&mut self) {
        while let Ok(cmd) = self.inbox.try_recv() {
            self.handle(cmd).await;
        }
    }

    /// Scans blocks `from` to `to` and applies the matching ones. When
    /// they bring addresses into use, the scripts past them are matched
    /// over the same blocks again, until no new ones appear (review of L3,
    /// M3: a payment past the lookahead in the same stretch was missed).
    /// Returns the blocks that matched.
    async fn scan_chunk(&mut self, from: u32, to: u32) -> Result<Vec<BlockId>, RoundError> {
        let pick = (from as usize) % self.peers.len();
        let addr = self.addrs[pick];
        let mut done: HashSet<ScriptBuf> = HashSet::new();
        let mut found = Vec::new();
        for _ in 0..MAX_RESCANS {
            let scripts: HashSet<ScriptBuf> = self.scripts().difference(&done).cloned().collect();
            if scripts.is_empty() {
                break;
            }
            let peer = &mut self.peers[pick];
            let matched = scan_filters(&self.chain, &self.fheaders, peer, from, to, &scripts)
                .await
                .map_err(|_| RoundError::Peer { addr })?;
            for (height, hash) in matched {
                let block = self.peers[pick]
                    .get_block(hash)
                    .await
                    .map_err(|_| RoundError::Peer { addr })?;
                self.apply_block(&block, height);
                found.push(BlockId { height, hash });
            }
            done.extend(scripts);
        }
        Ok(found)
    }

    /// Adds a block of our chain to the chain each update carries: the
    /// wallet's and every watched contract's.
    fn add_block(&mut self, block: BlockId) {
        self.cp = self.cp.clone().insert(block);
        for w in &mut self.watches {
            w.cp = w.cp.clone().insert(block);
        }
    }

    /// Applies a matching block to the wallet and to every watched
    /// contract; each keeps only what pays or spends its own scripts.
    fn apply_block(&mut self, block: &Block, height: u32) {
        let _ = self.graph.apply_block_relevant(block, height);
        for w in &mut self.watches {
            let _ = w.graph.apply_block_relevant(block, height);
        }
    }

    /// The highest block already scanned, decided once the first headers
    /// are in: the wallet's, and no higher than where any watched contract
    /// stopped (each is followed from its own last block).
    fn scan_start(&mut self) -> Result<u32, SyncError> {
        let floor = self.chain.checkpoint().height;
        let start = self.wallet_scan_start()?;
        Ok(self
            .watches
            .iter()
            .map(|w| shared_height(&self.chain, &w.cp, floor))
            .fold(start, u32::min))
    }

    fn wallet_scan_start(&mut self) -> Result<u32, SyncError> {
        let cp = self.chain.checkpoint().clone();
        // The checkpoint's block goes into the wallet's chain (and each
        // contract's), which then drops any block of its own that
        // disagrees there.
        self.add_block(BlockId {
            height: cp.height,
            hash: cp.header.block_hash(),
        });
        match self.config.start {
            StartFrom::JustCreated => Ok(self.chain.tip_height()),
            StartFrom::Restore => Ok(cp.height),
            StartFrom::RestoreFrom { height, hash } => {
                if self.chain.hash_at(height) == Some(hash) {
                    Ok(height)
                } else {
                    Err(SyncError::RestoreBeforeCheckpoint)
                }
            }
            StartFrom::LastSync => {
                let tip = self.wallet_cp.height();
                if tip < cp.height {
                    return Err(SyncError::RestoreBeforeCheckpoint);
                }
                // The highest block the wallet and our chain share.
                Ok(shared_height(&self.chain, &self.wallet_cp, cp.height))
            }
        }
    }

    /// The scripts filters are matched against: every one handed out, and
    /// `scripts_ahead` past the last on each chain.
    fn scripts(&self) -> HashSet<ScriptBuf> {
        let index = &self.graph.index;
        let mut out = HashSet::new();
        for keychain in [KeychainKind::External, KeychainKind::Internal] {
            let revealed = index.last_revealed_index(keychain).map_or(0, |i| i + 1);
            let upto = revealed.saturating_add(self.scripts_ahead) as usize;
            if let Some(iter) = index.unbounded_spk_iter(keychain) {
                out.extend(iter.take(upto).map(|(_, s)| s));
            }
        }
        out.extend(self.watches.iter().map(|w| w.script.clone()));
        out
    }

    /// The average fee rate of up to `n` of the latest blocks: (coinbase
    /// minus subsidy) / weight, as bip157 does for Bitcoin. Each block is
    /// checked against its header, which carries proof of work.
    async fn fee_rates(&mut self, n: usize) -> Vec<FeeRate> {
        let mut out = Vec::new();
        if self.crossing.is_some() {
            // The chain is still years behind: its blocks say nothing of
            // today's fees.
            return out;
        }
        let tip = self.chain.tip_height();
        let Some(peer) = self.peers.first_mut() else {
            return out;
        };
        for back in 0..n as u32 {
            let Some(height) = tip.checked_sub(back) else {
                break;
            };
            let Some(hash) = self.chain.hash_at(height) else {
                break;
            };
            let Ok(block) = peer.get_block(hash).await else {
                continue;
            };
            // Checked: a block's contents aren't vouched for by its header's
            // work, and Amount's sum overflows (review of L3, M2).
            let Some(paid) = block.txdata.first().and_then(|cb| {
                cb.output
                    .iter()
                    .try_fold(Amount::ZERO, |sum, o| sum.checked_add(o.value))
            }) else {
                continue;
            };
            let fees = paid
                .checked_sub(subsidy(self.network, height))
                .unwrap_or(Amount::ZERO);
            let weight = block.weight().to_wu().max(1);
            out.push(FeeRate::from_sat_per_kwu(
                fees.to_sat().saturating_mul(1_000) / weight,
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use bdk_kyoto::bip157::tokio;
    use keystead_consensus::Network;

    use super::*;
    use crate::ltc_sync::chain::tests::{vector_checkpoint, VECTORS};
    use crate::ltc_sync::Connected;
    use crate::sync::sync_once;
    use crate::wallet::tests::{ltc_account, regtest_wallet};

    /// The shipped checkpoints are the vectors' (which the separate Python
    /// implementation checked on real headers), the SegWit ones included
    /// (for restores): the last block before SegWit's first, each a
    /// period's last block, far below the release's.
    #[test]
    fn release_checkpoints_are_the_checked_ones() {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        for (net, segwit_height) in [
            (LitecoinNetwork::Mainnet, 1_201_536),
            (LitecoinNetwork::Testnet, 6_048),
        ] {
            let cp = segwit_checkpoint(net).unwrap();
            assert_eq!(cp.height + 1, segwit_height);
            assert!(cp.height < release_checkpoint(net).height);
        }
        assert_eq!(segwit_checkpoint(LitecoinNetwork::Regtest), None);
        for (name, cp) in [
            (
                "mainnet_segwit",
                segwit_checkpoint(LitecoinNetwork::Mainnet),
            ),
            (
                "testnet_segwit",
                segwit_checkpoint(LitecoinNetwork::Testnet),
            ),
        ] {
            let cp = cp.unwrap();
            assert_eq!(cp, vector_checkpoint(&v[name]), "{name}");
            assert_eq!(
                cp.header.block_hash().to_string(),
                v[name]["checkpoint"]["hash"].as_str().unwrap()
            );
            // Fetched and checked on a stated day, by named sources.
            assert!(v[name]["source"].as_str().unwrap().contains("2026-12-06"));
        }
        assert_eq!(
            segwit_checkpoint(LitecoinNetwork::Mainnet)
                .unwrap()
                .header
                .block_hash()
                .to_string(),
            // litecoinspace.org's block 1,201,535 (2026-12-06).
            "b50ce9202c152e481ca509156028af954654ed13e4b0656eb497554aa753db0b"
        );
        for (name, net) in [
            ("mainnet", LitecoinNetwork::Mainnet),
            ("testnet", LitecoinNetwork::Testnet),
        ] {
            let cp = release_checkpoint(net);
            assert_eq!(cp, vector_checkpoint(&v[name]), "{name}");
            assert_eq!(
                cp.header.block_hash().to_string(),
                v[name]["checkpoint"]["hash"].as_str().unwrap()
            );
        }
    }

    /// Regtest starts at genesis: the block rebuilt here hashes to
    /// Litecoin's regtest genesis, with Litecoin's merkle root, and its
    /// filter header follows BIP157 from zero.
    #[test]
    fn regtest_starts_at_a_rebuilt_genesis() {
        let genesis = regtest_genesis();
        assert_eq!(
            genesis.header.merkle_root.to_string(),
            "97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9"
        );
        assert!(genesis.check_merkle_root());
        assert_eq!(
            genesis.block_hash(),
            LitecoinNetwork::Regtest.genesis_hash()
        );
        let cp = release_checkpoint(LitecoinNetwork::Regtest);
        assert_eq!(cp.height, 0);
        assert_ne!(cp.filter_header, FilterHeader::all_zeros());
        // The first blocks after it are checked with what exists.
        let mut chain = HeaderChain::new(
            super::super::LtcParams::for_network(LitecoinNetwork::Regtest),
            cp,
        );
        assert_eq!(chain.tip_height(), 0);
        assert_eq!(chain.connect(&[], 0), Ok(Connected::Nothing));
    }

    #[test]
    fn subsidy_halves_every_840000_blocks() {
        let ltc = |n: u64| Amount::from_sat(n * 100_000_000);
        assert_eq!(subsidy(LitecoinNetwork::Mainnet, 0), ltc(50));
        assert_eq!(subsidy(LitecoinNetwork::Mainnet, 839_999), ltc(50));
        assert_eq!(subsidy(LitecoinNetwork::Mainnet, 840_000), ltc(25));
        // Today's (third halving, block 2,520,000; next at 3,360,000).
        assert_eq!(
            subsidy(LitecoinNetwork::Mainnet, 3_201_407),
            Amount::from_sat(625_000_000)
        );
        assert_eq!(subsidy(LitecoinNetwork::Regtest, 150), ltc(25));
        assert_eq!(subsidy(LitecoinNetwork::Mainnet, u32::MAX), Amount::ZERO);
    }

    #[test]
    fn the_source_refuses_what_it_cannot_do() {
        let ltc_test = BtcWallet::open_in_memory(&ltc_account(Network::Testnet)).unwrap();
        let ltc_main = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        let ltc_reg = BtcWallet::open_in_memory(&ltc_account(Network::Regtest)).unwrap();
        let start = StartFrom::JustCreated;
        // A Bitcoin wallet.
        let btc = regtest_wallet();
        let cfg = LtcConfig::for_network(LitecoinNetwork::Regtest, start);
        assert!(matches!(
            LitecoinSource::new(&btc, cfg),
            Err(SyncError::WrongCoin)
        ));
        // Regtest needs a named node; "only these peers" needs one listed.
        let cfg = LtcConfig::for_network(LitecoinNetwork::Regtest, start);
        assert!(matches!(
            LitecoinSource::new(&ltc_reg, cfg),
            Err(SyncError::NoPeers)
        ));
        let mut cfg = LtcConfig::for_network(LitecoinNetwork::Testnet, start);
        cfg.peers_only = true;
        assert!(matches!(
            LitecoinSource::new(&ltc_test, cfg),
            Err(SyncError::NoPeers)
        ));
        // Mainnet: three agreeing strangers, and no scan from before
        // SegWit (a restore itself now crosses from the SegWit checkpoint).
        let mut cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, start);
        cfg.required_peers = 2;
        assert!(matches!(
            LitecoinSource::new(&ltc_main, cfg),
            Err(SyncError::TooFewPeers {
                asked: 2,
                minimum: 3
            })
        ));
        let cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::Restore);
        assert!(LitecoinSource::new(&ltc_main, cfg).is_ok());
        let before_segwit = StartFrom::RestoreFrom {
            height: 1_201_534,
            hash: BlockHash::all_zeros(),
        };
        let cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, before_segwit);
        assert!(matches!(
            LitecoinSource::new(&ltc_main, cfg),
            Err(SyncError::RestoreBeforeCheckpoint)
        ));
        // At the SegWit checkpoint itself, a hash other than its own.
        let not_it = StartFrom::RestoreFrom {
            height: 1_201_535,
            hash: BlockHash::all_zeros(),
        };
        let cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, not_it);
        assert!(matches!(
            LitecoinSource::new(&ltc_main, cfg),
            Err(SyncError::RestoreBeforeCheckpoint)
        ));
        // Progress while restoring (review of 6.4, M-4): from the SegWit
        // checkpoint to the release one; none for a new wallet.
        let cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::Restore);
        let restoring = LitecoinSource::new(&ltc_main, cfg).unwrap();
        assert_eq!(restoring.restoring(), Some((1_201_535, 3_201_407)));
        let cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, start);
        assert_eq!(
            LitecoinSource::new(&ltc_main, cfg).unwrap().restoring(),
            None
        );
        // Not started: asked for nothing.
        let cfg = LtcConfig::for_network(LitecoinNetwork::Testnet, start);
        let mut source = LitecoinSource::new(&ltc_test, cfg).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(matches!(
            rt.block_on(source.next_update()),
            Err(SyncError::NotStarted)
        ));
        assert_eq!(source.coin(), Coin::Litecoin);
        assert_eq!(source.health(), SyncHealth::Ok);
    }

    /// A block at `height` holding `txs`, on no real chain (the engine is
    /// driven directly, without peers).
    fn block_with(height: u32, txs: Vec<Transaction>) -> Block {
        let mut header = regtest_genesis().header;
        header.time = 1_700_000_000 + height;
        header.nonce = height;
        Block {
            header,
            txdata: txs,
        }
    }

    fn own_node(start: StartFrom) -> LtcConfig {
        let mut cfg = LtcConfig::for_network(LitecoinNetwork::Regtest, start);
        cfg.peers = vec!["127.0.0.1:19444".parse().unwrap()];
        cfg.peers_only = true;
        cfg.required_peers = 1;
        cfg
    }

    /// Swap contracts on Litecoin are followed like the wallet (ADR 0090
    /// #4): the filters match their scripts too, and each matching block is
    /// kept for each contract, so its funding, its spend (with heights) and
    /// the secret a claim reveals reach the app's watch list. Only a list of
    /// Litecoin's own chain, and a wallet that has synced, can be watched.
    #[test]
    fn a_watching_litecoin_source_follows_its_contracts() {
        use crate::watch::tests::{claim_of, funding_tx, htlc, SECRET, VALUE};
        let mut wallet = BtcWallet::open_in_memory(&ltc_account(Network::Regtest)).unwrap();
        let up = crate::wallet::tests::update(&wallet, 3, vec![], vec![]);
        wallet.apply_update(up).unwrap();
        let ours = htlc(1_000);
        let theirs = htlc(2_000);
        let mut watch = HtlcWatchList::for_wallet(&wallet);
        assert_eq!(watch.genesis(), LitecoinNetwork::Regtest.genesis_hash());
        watch
            .watch(ours.clone(), wallet.checkpoint_at_or_below(0))
            .unwrap();
        watch
            .watch(theirs.clone(), wallet.checkpoint_at_or_below(0))
            .unwrap();
        // A Bitcoin list can't start from a Litecoin block.
        let mut bitcoin = HtlcWatchList::new(bitcoin::Network::Regtest);
        assert!(matches!(
            bitcoin.watch(ours.clone(), wallet.checkpoint_at_or_below(0)),
            Err(WatchError::BadStart)
        ));

        // Nothing watched: the plain client. Watching needs a synced
        // wallet, a Litecoin one, and a list of Litecoin's chain.
        let empty = HtlcWatchList::for_wallet(&wallet);
        let plain =
            LitecoinSource::new_watching(&wallet, &empty, own_node(StartFrom::LastSync)).unwrap();
        assert!(!plain.is_watching());
        for start in [StartFrom::JustCreated, StartFrom::Restore] {
            assert!(matches!(
                LitecoinSource::new_watching(&wallet, &watch, own_node(start)),
                Err(SyncError::WatchNeedsSyncedWallet)
            ));
        }
        let btc = regtest_wallet();
        assert!(matches!(
            LitecoinSource::new_watching(&btc, &watch, own_node(StartFrom::LastSync)),
            Err(SyncError::WrongCoin)
        ));
        bitcoin
            .watch(ours.clone(), crate::watch::tests::genesis())
            .unwrap();
        assert!(matches!(
            LitecoinSource::new_watching(&wallet, &bitcoin, own_node(StartFrom::LastSync)),
            Err(SyncError::Watch(WatchError::WrongNetwork))
        ));

        let mut source =
            LitecoinSource::new_watching(&wallet, &watch, own_node(StartFrom::LastSync)).unwrap();
        assert!(source.is_watching());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // The plain call would drop the contracts' updates: refused.
        assert!(matches!(
            rt.block_on(source.next_update()),
            Err(SyncError::Watching)
        ));
        let mut engine = source.engine.take().unwrap();
        let scripts = engine.scripts();
        assert!(scripts.contains(&ours.script_pubkey()));
        assert!(scripts.contains(&theirs.script_pubkey()));

        // Their contract is funded in block 5; an unrelated payment in block
        // 6 is kept by nobody.
        let funding = funding_tx(&theirs, VALUE, 7);
        let claim = claim_of(&theirs, &theirs.funding_in(&funding, VALUE).unwrap());
        let other = crate::wallet::tests::payment_to(ScriptBuf::new(), VALUE, 9);
        for (height, block) in [
            (5, block_with(5, vec![funding.clone()])),
            (6, block_with(6, vec![other])),
        ] {
            engine.apply_block(&block, height);
            engine.add_block(BlockId {
                height,
                hash: block.block_hash(),
            });
        }
        let update = engine.update();
        assert!(update.wallet.tx_update.txs.is_empty(), "not the wallet's");
        assert_eq!(update.watched.len(), 2);
        // Applied as the app applies it (`sync_once_watching`).
        wallet.apply_update(update.wallet).unwrap();
        for (id, up) in update.watched {
            watch.apply_update(id, up).unwrap();
        }
        let w = watch.get(&theirs).unwrap();
        assert_eq!(w.tip_height(), 6);
        assert_eq!(w.funding(VALUE).unwrap().unwrap().height, Some(5));
        assert!(w.spends().is_empty() && w.secret().is_none());
        // Our own contract saw nothing.
        let w = watch.get(&ours).unwrap();
        assert_eq!(w.funding(VALUE), Ok(None));
        assert!(w.spends().is_empty());

        // The client is built again (as after a new watch) and the claim
        // comes in block 7: its spend is kept, though this client never saw
        // the funding (the contract's own index knows it), with its height
        // and the secret it reveals.
        let mut again =
            LitecoinSource::new_watching(&wallet, &watch, own_node(StartFrom::LastSync)).unwrap();
        let mut engine = again.engine.take().unwrap();
        let block = block_with(7, vec![claim.clone()]);
        engine.apply_block(&block, 7);
        engine.add_block(BlockId {
            height: 7,
            hash: block.block_hash(),
        });
        let update = engine.update();
        for (id, up) in update.watched {
            watch.apply_update(id, up).unwrap();
        }
        let w = watch.get(&theirs).unwrap();
        assert_eq!(w.tip_height(), 7);
        let spends = w.spends();
        assert_eq!(spends.len(), 1);
        assert_eq!((*spends[0].tx).clone(), claim);
        assert_eq!(spends[0].height, Some(7));
        assert_eq!(w.secret().unwrap().expose(), &SECRET);
        assert!(watch.get(&ours).unwrap().spends().is_empty());
    }

    /// Review of L3, H1: with fewer reachable peers than required, the
    /// client waits between tries (answering commands, and giving no
    /// update) instead of spinning on the peers it already has.
    #[test]
    fn too_few_reachable_peers_waits_instead_of_spinning() {
        use crate::ltc_sync::peer::filter_services;
        use crate::ltc_sync::peer::tests::Remote;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let net = LitecoinNetwork::Testnet;
            // A node that answers the handshake, then only listens.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let node = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut remote = Remote::over(stream, net);
                        remote.accept(filter_services()).await;
                        while remote.next().await.is_some() {}
                    });
                }
            });
            // An address nothing listens on.
            let dead = {
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                l.local_addr().unwrap()
            };
            let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Testnet)).unwrap();
            let mut cfg = LtcConfig::for_network(net, StartFrom::JustCreated);
            cfg.peers = vec![node, dead];
            cfg.peers_only = true;
            cfg.required_peers = 2;
            let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
            source.start();
            let relay =
                tokio::time::timeout(Duration::from_secs(15), source.min_relay_fee_rate()).await;
            assert!(relay.is_ok(), "the client stopped answering");
            let update = tokio::time::timeout(Duration::from_secs(1), source.next_update()).await;
            assert!(update.is_err(), "an update without the required peers");
        });
    }

    /// BTC review B-1: a payment the caller stopped waiting for still reaches
    /// peers, and `offer` hands one to them without waiting.
    #[test]
    fn a_broadcast_goes_out_after_the_caller_stops_waiting() {
        use crate::ltc_sync::peer::filter_services;
        use crate::ltc_sync::peer::tests::Remote;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let net = LitecoinNetwork::Testnet;
            let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let node = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let seen_tx = seen_tx.clone();
                    tokio::spawn(async move {
                        let mut remote = Remote::over(stream, net);
                        remote.accept(filter_services()).await;
                        use bitcoin::p2p::message::NetworkMessage;
                        while let Some(msg) = remote.next().await {
                            match msg {
                                // At the tip: nothing new, so the client
                                // keeps this peer and goes idle.
                                NetworkMessage::GetHeaders(_) => {
                                    remote.send(NetworkMessage::Headers(vec![])).await;
                                }
                                NetworkMessage::Ping(n) => {
                                    remote.send(NetworkMessage::Pong(n)).await;
                                }
                                NetworkMessage::Tx(tx) => {
                                    let _ = seen_tx.send(tx.compute_txid());
                                }
                                _ => {}
                            }
                        }
                    });
                }
            });
            let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Testnet)).unwrap();
            let mut cfg = LtcConfig::for_network(net, StartFrom::JustCreated);
            cfg.peers = vec![node];
            cfg.peers_only = true;
            cfg.required_peers = 1;
            let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
            source.start();
            // Connected once it answers.
            let _ =
                tokio::time::timeout(Duration::from_secs(15), source.min_relay_fee_rate()).await;
            let tx = |n: u32| Transaction {
                version: bitcoin::transaction::Version::TWO,
                lock_time: bitcoin::absolute::LockTime::from_consensus(n),
                // One input and one output: a transaction with none reads
                // back as a segwit marker.
                input: vec![bitcoin::TxIn::default()],
                output: vec![bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(1_000),
                    script_pubkey: bitcoin::ScriptBuf::new(),
                }],
            };
            // The caller gives up at once.
            let given_up = tx(1);
            let _ =
                tokio::time::timeout(Duration::from_millis(1), source.broadcast(&given_up)).await;
            let got = tokio::time::timeout(Duration::from_secs(10), seen.recv()).await;
            assert_eq!(
                got.ok().flatten(),
                Some(given_up.compute_txid()),
                "still sent"
            );
            let offered = tx(2);
            source.offer(&offered);
            let got = tokio::time::timeout(Duration::from_secs(10), seen.recv()).await;
            assert_eq!(got.ok().flatten(), Some(offered.compute_txid()), "offered");
        });
    }

    /// A Litecoin testnet wallet restored from the release checkpoint
    /// against real peers: it ends at the network's tip, and the fee
    /// estimate reads real blocks. Needs the internet: `cargo test -p
    /// keystead-btc -- --ignored live_`.
    #[test]
    #[ignore = "needs the internet and Litecoin peers"]
    fn live_testnet_wallet_sync() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut wallet = BtcWallet::open_in_memory(&ltc_account(Network::Testnet)).unwrap();
        let cfg = LtcConfig::for_network(LitecoinNetwork::Testnet, StartFrom::Restore);
        let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
        rt.block_on(async {
            source.start();
            let started = std::time::Instant::now();
            let health = tokio::time::timeout(
                Duration::from_secs(600),
                sync_once(&mut wallet, &mut source),
            )
            .await
            .expect("synced within ten minutes")
            .unwrap();
            eprintln!(
                "testnet wallet at {} after {:?}, health {health:?}, balance {:?}",
                wallet.tip_height(),
                started.elapsed(),
                wallet.balance()
            );
            assert!(wallet.tip_height() > release_checkpoint(LitecoinNetwork::Testnet).height);
            let rates = source.recent_block_fee_rates(3).await.unwrap();
            let relay = source.min_relay_fee_rate().await.unwrap();
            eprintln!("fee rates {rates:?}, relay {relay:?}");
            assert!(!rates.is_empty());
        });
    }

    // ---- restores from before the release checkpoint ----

    /// Where each start begins: below SegWit refused, between the two
    /// checkpoints a crossing, at or above the release checkpoint as
    /// before.
    #[test]
    fn restore_starts_are_routed_by_the_two_checkpoints() {
        let (release, segwit) = (3_201_407, 1_201_535);
        let h = |n: u8| BlockHash::from_byte_array([n; 32]);
        let tip = (2_000_000, h(1));
        // SyncError has no equality: compared by its text.
        let route = |start, tip: (u32, BlockHash), low| {
            plan(start, tip, low, release, Some(segwit)).map_err(|e| e.to_string())
        };
        let refused = || Err(SyncError::RestoreBeforeCheckpoint.to_string());
        assert_eq!(
            route(StartFrom::JustCreated, tip, tip.0),
            Ok(Plan::Release { need: u32::MAX })
        );
        assert_eq!(
            route(StartFrom::Restore, tip, tip.0),
            Ok(Plan::Cross {
                start: segwit,
                start_hash: None
            })
        );
        // Named blocks: below SegWit refused; between, a crossing that
        // checks the block; above, unchanged.
        let from = |height| StartFrom::RestoreFrom { height, hash: h(2) };
        assert_eq!(route(from(segwit - 1), tip, tip.0), refused());
        assert_eq!(
            route(from(2_500_000), tip, tip.0),
            Ok(Plan::Cross {
                start: 2_500_000,
                start_hash: Some(h(2))
            })
        );
        assert_eq!(
            route(from(release), tip, tip.0),
            Ok(Plan::Release { need: release })
        );
        assert_eq!(
            route(from(release + 5), tip, tip.0),
            Ok(Plan::Release { need: release + 5 })
        );
        // A wallet last synced: above the release checkpoint as before;
        // below it (a later release moved it up) crossing from its own tip,
        // or from a watched contract's lower one; below SegWit refused.
        let synced = (release + 100, h(3));
        assert_eq!(
            route(StartFrom::LastSync, synced, synced.0),
            Ok(Plan::Release { need: synced.0 })
        );
        assert_eq!(
            route(StartFrom::LastSync, tip, tip.0),
            Ok(Plan::Cross {
                start: tip.0,
                start_hash: Some(h(1))
            })
        );
        assert_eq!(
            route(StartFrom::LastSync, synced, 1_500_000),
            Ok(Plan::Cross {
                start: 1_500_000,
                start_hash: None
            })
        );
        assert_eq!(route(StartFrom::LastSync, (1_000, h(4)), 1_000), refused());
        // Testnet doesn't cross (owner, 2026-12-06): every start below the
        // release checkpoint starts at it, fast.
        let release = 4_943_231;
        for start in [
            StartFrom::Restore,
            StartFrom::RestoreFrom {
                height: 10_000,
                hash: h(5),
            },
            StartFrom::LastSync,
        ] {
            assert_eq!(
                plan(start, (1_000, h(4)), 1_000, release, None).ok(),
                Some(Plan::Release { need: release })
            );
        }
        // Regtest has no SegWit checkpoint: a restore starts at genesis.
        assert_eq!(
            plan(StartFrom::Restore, (0, h(0)), 0, 0, None).ok(),
            Some(Plan::Release { need: 0 })
        );
    }

    /// The vectors' 60 real headers after the mainnet SegWit checkpoint,
    /// each with an empty filter (it matches nothing, so no block is
    /// asked for), and a stand-in "release" checkpoint at the last of them
    /// with the filter header those filters chain to.
    struct Crossing60 {
        segwit: Checkpoint,
        headers: Vec<Header>,
        filters: Vec<Vec<u8>>,
        release: Checkpoint,
    }

    fn crossing60() -> Crossing60 {
        let r = crate::ltc_sync::chain::tests::real("mainnet_segwit");
        let segwit = segwit_checkpoint(LitecoinNetwork::Mainnet).unwrap();
        assert_eq!(r.checkpoint, segwit);
        let filters = vec![vec![0u8]; r.headers.len()];
        let mut chain = HeaderChain::new(r.params, segwit.clone());
        chain.connect(&r.headers, r.now).unwrap();
        let fh = filters.iter().fold(segwit.filter_header, |prev, f| {
            bitcoin::bip158::FilterHash::hash(f).filter_header(&prev)
        });
        let release = chain.checkpoint_at(chain.tip_height(), fh).unwrap();
        Crossing60 {
            segwit,
            headers: r.headers,
            filters,
            release,
        }
    }

    /// How a fake node departs from an honest one.
    #[derive(Clone, Default)]
    struct Serve {
        /// At most this many headers per answer (a stingy peer).
        most: Option<usize>,
        /// The header at this index of `c.headers` sent with a broken nonce.
        corrupt: Option<usize>,
        /// Waits this long before each headers answer (a slow peer).
        delay: Duration,
        /// From this index of `c.headers` on, other (empty) filters than
        /// the real ones, with the filter headers they chain to.
        lie_from: Option<usize>,
        /// Headers requests answered.
        asked: Arc<AtomicU32>,
    }

    /// A Litecoin node on localhost serving `c`'s headers and filters, and
    /// noting the lowest block any filter was asked for.
    async fn fake_node(c: &Crossing60, lowest_filter: Arc<std::sync::Mutex<u32>>) -> SocketAddr {
        fake_node_serving(c, lowest_filter, Serve::default()).await
    }

    /// [`fake_node`], departing from an honest node as `serve` says.
    async fn fake_node_serving(
        c: &Crossing60,
        lowest_filter: Arc<std::sync::Mutex<u32>>,
        serve: Serve,
    ) -> SocketAddr {
        use crate::ltc_sync::peer::filter_services;
        use crate::ltc_sync::peer::tests::Remote;
        use bitcoin::bip158::FilterHash;
        use bitcoin::p2p::message::NetworkMessage;
        use bitcoin::p2p::message_filter::{CFHeaders, CFilter};
        let base = c.segwit.height;
        let mut hashes = vec![c.segwit.header.block_hash()];
        hashes.extend(c.headers.iter().map(|h| h.block_hash()));
        let mut filters = c.filters.clone();
        if let Some(from) = serve.lie_from {
            for f in &mut filters[from..] {
                // Also empty (it matches nothing), but hashes otherwise.
                *f = vec![0u8, 0u8];
            }
        }
        let mut fhs = vec![c.segwit.filter_header];
        for f in &filters {
            let next = FilterHash::hash(f).filter_header(fhs.last().unwrap());
            fhs.push(next);
        }
        let mut headers = c.headers.clone();
        if let Some(i) = serve.corrupt {
            headers[i].nonce ^= 1;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (hashes, fhs) = (hashes.clone(), fhs.clone());
                let (headers, filters) = (headers.clone(), filters.clone());
                let lowest_filter = lowest_filter.clone();
                let serve = serve.clone();
                tokio::spawn(async move {
                    let net = LitecoinNetwork::Mainnet;
                    let mut remote = Remote::over_waiting(stream, net, Duration::from_secs(120));
                    remote.accept(filter_services()).await;
                    let at = |hash: &BlockHash| hashes.iter().position(|h| h == hash);
                    while let Some(msg) = remote.next().await {
                        match msg {
                            NetworkMessage::GetHeaders(g) => {
                                serve.asked.fetch_add(1, Ordering::Relaxed);
                                tokio::time::sleep(serve.delay).await;
                                let from = g.locator_hashes.iter().find_map(at);
                                let mut out = from.map_or(Vec::new(), |i| headers[i..].to_vec());
                                out.truncate(serve.most.unwrap_or(usize::MAX));
                                remote.send(NetworkMessage::Headers(out)).await;
                            }
                            NetworkMessage::GetCFHeaders(g) => {
                                let start = (g.start_height - base) as usize;
                                let stop = at(&g.stop_hash).unwrap();
                                remote
                                    .send(NetworkMessage::CFHeaders(CFHeaders {
                                        filter_type: 0,
                                        stop_hash: g.stop_hash,
                                        previous_filter_header: fhs[start - 1],
                                        filter_hashes: (start..=stop)
                                            .map(|i| FilterHash::hash(&filters[i - 1]))
                                            .collect(),
                                    }))
                                    .await;
                            }
                            NetworkMessage::GetCFilters(g) => {
                                {
                                    let mut low = lowest_filter.lock().unwrap();
                                    *low = (*low).min(g.start_height);
                                }
                                let start = (g.start_height - base) as usize;
                                let stop = at(&g.stop_hash).unwrap();
                                for i in start..=stop {
                                    remote
                                        .send(NetworkMessage::CFilter(CFilter {
                                            filter_type: 0,
                                            block_hash: hashes[i],
                                            filter: filters[i - 1].clone(),
                                        }))
                                        .await;
                                }
                            }
                            NetworkMessage::Ping(n) => remote.send(NetworkMessage::Pong(n)).await,
                            _ => {}
                        }
                    }
                });
            }
        });
        addr
    }

    /// A mainnet Litecoin wallet's engine on the fake node, with `release`
    /// standing in for the release checkpoint.
    fn crossing_engine(start: StartFrom, node: SocketAddr, release: &Checkpoint) -> Engine {
        crossing_engine_on(start, vec![node], release)
    }

    /// [`crossing_engine`] on several nodes, all of which must agree on
    /// filter headers.
    fn crossing_engine_on(
        start: StartFrom,
        nodes: Vec<SocketAddr>,
        release: &Checkpoint,
    ) -> Engine {
        let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        let mut cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, start);
        cfg.required_peers = nodes.len() as u8;
        cfg.peers = nodes;
        cfg.peers_only = true;
        let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
        let mut engine = source.engine.take().unwrap();
        engine.release = release.clone();
        engine
    }

    fn multi_thread() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    /// A restore crosses from the SegWit checkpoint by Litecoin's rules,
    /// scanning every filter on the way, and lands on the release
    /// checkpoint: the chain then starts there, holding one block, and the
    /// wallet's chain gets the release checkpoint's block. A named start
    /// is scanned from the block after it.
    #[test]
    fn a_restore_crosses_to_the_release_checkpoint() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            for (start, first_filter) in [
                (StartFrom::Restore, c.segwit.height + 1),
                (
                    StartFrom::RestoreFrom {
                        height: c.segwit.height + 30,
                        hash: c.headers[29].block_hash(),
                    },
                    c.segwit.height + 31,
                ),
            ] {
                let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
                let node = fake_node(&c, lowest.clone()).await;
                let mut engine = crossing_engine(start, node, &c.release);
                assert!(engine.crossing.is_some());
                assert_eq!(engine.chain.checkpoint(), &c.segwit);
                // Progress is shown from the start (review of 6.4, M-4).
                assert_eq!(engine.crossing_at.load(Ordering::Relaxed), c.segwit.height);
                assert!(engine.round().await.is_ok());
                assert!(engine.crossing.is_none());
                assert_eq!(engine.crossing_at.load(Ordering::Relaxed), 0);
                assert_eq!(engine.chain.checkpoint(), &c.release);
                assert_eq!(engine.chain.held(), 1);
                assert_eq!(engine.scanned, Some(c.release.height));
                assert_eq!(*lowest.lock().unwrap(), first_filter);
                let release_block = engine.cp.get(c.release.height).unwrap();
                assert_eq!(release_block.hash(), c.release.header.block_hash());
                assert!(!engine.disagree.load(Ordering::Relaxed));
                // Nothing in between joined the wallet's chain (none matched).
                assert!(engine.cp.get(c.release.height - 1).is_none());
            }
        });
    }

    /// Headers that don't reach the release checkpoint's block, or filter
    /// headers that don't reach its filter header (and no peer has the
    /// real ones), are refused: everything found is dropped and the
    /// crossing starts over from the SegWit checkpoint (with the peers let
    /// go, for the filter headers). A starting block the wallet names is
    /// checked only after landing (review of 6.4, M-3).
    #[test]
    fn a_crossing_that_misses_the_release_checkpoint_starts_over() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let node = fake_node(&c, lowest).await;
            // Another block at the release checkpoint's height.
            let mut other = c.release.clone();
            other.header.nonce ^= 1;
            let mut engine = crossing_engine(StartFrom::Restore, node, &other);
            assert!(matches!(
                engine.round().await,
                Err(RoundError::Peer { addr }) if addr == node
            ));
            let crossing = engine.crossing.as_ref().unwrap();
            assert_eq!(crossing.scanned, c.segwit.height);
            assert_eq!(crossing.restarts, 1);
            assert_eq!(engine.chain.checkpoint(), &c.segwit);
            assert_eq!(engine.chain.tip_height(), c.segwit.height);

            // The right block, but filter headers chaining elsewhere.
            let mut other = c.release.clone();
            other.filter_header = FilterHeader::all_zeros();
            let mut engine = crossing_engine(StartFrom::Restore, node, &other);
            assert!(matches!(engine.round().await, Err(RoundError::NoPeers)));
            assert!(engine.disagree.load(Ordering::Relaxed));
            assert!(engine.peers.is_empty() && engine.avoid.contains(&node));
            assert_eq!(engine.chain.tip_height(), c.segwit.height);
            assert_eq!(engine.fheaders.tip_height(), c.segwit.height);
            assert_eq!(engine.crossing.as_ref().unwrap().scanned, c.segwit.height);
            assert!(engine.cp.get(c.release.height).is_none());

            // A named start the headers disagree with, on a branch that
            // doesn't land: no stop, only the start over the landing
            // decides (unverified headers can't stop a restore).
            let wrong = StartFrom::RestoreFrom {
                height: c.segwit.height + 30,
                hash: c.headers[30].block_hash(),
            };
            let mut other = c.release.clone();
            other.header.nonce ^= 1;
            let mut engine = crossing_engine(wrong, node, &other);
            assert!(matches!(engine.round().await, Err(RoundError::Peer { .. })));
            assert_eq!(
                engine.crossing.as_ref().unwrap().start,
                c.segwit.height + 30
            );

            // On the chain that lands, the same start isn't Litecoin's
            // block: the scan starts again from the SegWit checkpoint
            // (none of the wallet's blocks is shared), and the real block
            // at that height replaces the wallet's.
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let node = fake_node(&c, lowest.clone()).await;
            let mut engine = crossing_engine(wrong, node, &c.release);
            assert!(engine.round().await.is_ok());
            assert!(engine.crossing.is_none());
            assert_eq!(engine.chain.checkpoint(), &c.release);
            assert_eq!(*lowest.lock().unwrap(), c.segwit.height + 1);
            assert_eq!(
                engine.cp.get(c.segwit.height + 30).map(|b| b.hash()),
                Some(c.headers[29].block_hash())
            );
        });
    }

    /// Peers that can't continue the crossing's headers: after two
    /// different ones, it starts over (its headers may be a branch only
    /// one peer knew). The same peer twice counts once, and another peer
    /// extending the headers in between clears the doubts (review of 6.4,
    /// M-2).
    #[test]
    fn a_crossing_doubted_by_two_peers_starts_over() {
        let c = crossing60();
        let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
        let rt = multi_thread();
        let node = rt.block_on(fake_node(&c, lowest));
        let mut engine = crossing_engine(StartFrom::Restore, node, &c.release);
        let now = u64::from(c.headers[59].time) + 600;
        let peer = |n: u16| -> SocketAddr { SocketAddr::from(([127, 0, 0, 1], n)) };
        engine.chain.connect(&c.headers[..10], now).unwrap();
        engine.note_progress(peer(9), c.segwit.height);
        // Two empty answers with progress from another peer between them.
        assert!(matches!(engine.doubt(peer(1)), RoundError::Peer { .. }));
        engine.chain.connect(&c.headers[10..20], now).unwrap();
        engine.note_progress(peer(2), c.segwit.height + 10);
        assert!(matches!(engine.doubt(peer(3)), RoundError::Peer { .. }));
        assert_eq!(engine.chain.tip_height(), c.segwit.height + 20);
        // One peer twice.
        assert!(matches!(engine.doubt(peer(3)), RoundError::Peer { .. }));
        assert_eq!(engine.chain.tip_height(), c.segwit.height + 20);
        // Progress from the peer whose headers are doubted clears nothing.
        engine.chain.connect(&c.headers[20..30], now).unwrap();
        engine.note_progress(peer(2), c.segwit.height + 20);
        assert!(matches!(engine.doubt(peer(4)), RoundError::Peer { .. }));
        assert_eq!(engine.chain.tip_height(), c.segwit.height);
        let crossing = engine.crossing.as_ref().unwrap();
        assert!(crossing.doubters.is_empty());
        assert_eq!(crossing.restarts, 1);
    }

    fn v4(a: u8, b: u8, c: u8) -> SocketAddr {
        SocketAddr::from(([a, b, 0, c], 9333))
    }

    /// Peers are grouped as Litecoin Core groups them: an IPv4 /16, an
    /// IPv6 /32, an IPv4-mapped IPv6 address as its IPv4 one.
    #[test]
    fn peers_are_grouped_by_network() {
        assert_eq!(net_group(v4(10, 1, 1)), net_group(v4(10, 1, 2)));
        assert_ne!(net_group(v4(10, 1, 1)), net_group(v4(10, 2, 1)));
        let v6 = |s: &str| SocketAddr::new(s.parse().unwrap(), 9333);
        assert_eq!(
            net_group(v6("2001:db8::1")),
            net_group(v6("2001:db8:ffff::2"))
        );
        assert_ne!(net_group(v6("2001:db8::1")), net_group(v6("2001:db9::1")));
        assert_eq!(net_group(v6("::ffff:10.1.7.7")), net_group(v4(10, 1, 1)));
    }

    /// A mainnet crossing engine counting doubts by network group (not
    /// "only these peers"), with `addrs` as its connected peers.
    fn grouped_engine(
        c: &Crossing60,
        rt: &tokio::runtime::Runtime,
        addrs: &[SocketAddr],
    ) -> Engine {
        let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
        let node = rt.block_on(fake_node(c, lowest));
        let mut engine = crossing_engine(StartFrom::Restore, node, &c.release);
        engine.config.peers_only = false;
        engine.addrs = addrs.to_vec();
        engine
    }

    /// Review of 6.4, R-1: doubts count by network group. Two addresses
    /// in one /16 are one doubter; doubters of two groups that aren't most
    /// of the groups connected don't start it over; most of them do.
    #[test]
    fn doubts_count_by_network_group_and_need_most_groups() {
        let c = crossing60();
        let rt = multi_thread();
        // One /16, twice: no start over.
        let mut engine = grouped_engine(&c, &rt, &[v4(10, 1, 1), v4(10, 1, 2), v4(20, 2, 1)]);
        assert!(matches!(
            engine.doubt(v4(10, 1, 1)),
            RoundError::Peer { .. }
        ));
        assert!(matches!(
            engine.doubt(v4(10, 1, 2)),
            RoundError::Peer { .. }
        ));
        let crossing = engine.crossing.as_ref().unwrap();
        assert_eq!(crossing.restarts, 0);
        assert_eq!(crossing.doubters.len(), 1);

        // Two groups of five: not most of them, no start over.
        let five = [
            v4(10, 1, 1),
            v4(20, 2, 1),
            v4(30, 3, 1),
            v4(40, 4, 1),
            v4(50, 5, 1),
        ];
        let mut engine = grouped_engine(&c, &rt, &five);
        engine.doubt(v4(10, 1, 9));
        engine.doubt(v4(20, 2, 9));
        assert_eq!(engine.crossing.as_ref().unwrap().restarts, 0);
        // A third: most of them.
        engine.doubt(v4(30, 3, 9));
        assert_eq!(engine.crossing.as_ref().unwrap().restarts, 1);
    }

    /// Review of 6.4, R-1: doubts roll the crossing back to the last batch
    /// a peer of a group that doesn't doubt extended, which becomes the
    /// resume point; with none, back to the SegWit checkpoint.
    #[test]
    fn doubts_roll_back_to_the_last_batch_another_group_extended() {
        let c = crossing60();
        let rt = multi_thread();
        let (a, b, d) = (v4(10, 1, 1), v4(20, 2, 1), v4(30, 3, 1));
        let mut engine = grouped_engine(&c, &rt, &[a, b, d]);
        let store = Arc::new(MemStore::default());
        engine.store = Some(store.clone());
        let now = u64::from(c.headers[59].time) + 600;
        let batch = |engine: &mut Engine, from: usize, to: usize, by: SocketAddr| {
            let tip = engine.chain.tip_height();
            engine.chain.connect(&c.headers[from..to], now).unwrap();
            engine
                .fheaders
                .extend_for_tests((from..to).map(|i| FilterHeader::from_byte_array([i as u8; 32])));
            engine.note_progress(by, tip);
            let new_tip = engine.chain.tip_height();
            engine.batch_done(new_tip);
        };
        batch(&mut engine, 0, 10, a);
        batch(&mut engine, 10, 20, b);
        batch(&mut engine, 20, 30, d);
        assert_eq!(engine.chain.checkpoint().height, c.segwit.height + 30);
        // Peers of B's and D's groups can't continue: back to A's batch.
        engine.doubt(v4(20, 2, 9));
        engine.doubt(v4(30, 3, 9));
        let crossing = engine.crossing.as_ref().unwrap();
        assert_eq!(crossing.restarts, 1);
        assert_eq!(crossing.points.len(), 1);
        assert_eq!(crossing.scanned, c.segwit.height + 10);
        assert_eq!(engine.chain.checkpoint().height, c.segwit.height + 10);
        assert_eq!(engine.chain.tip_hash(), c.headers[9].block_hash());
        assert_eq!(engine.fheaders.base(), c.segwit.height + 10);
        assert_eq!(
            engine.crossing_at.load(Ordering::Relaxed),
            c.segwit.height + 10
        );
        let params = LtcParams::for_network(LitecoinNetwork::Mainnet);
        let saved = |store: &MemStore| {
            store::decode_resume(
                &store.load().unwrap(),
                params,
                &c.release,
                &c.segwit,
                c.segwit.height,
                None,
            )
            .unwrap()
            .base
        };
        assert_eq!(saved(&store).height, c.segwit.height + 10);

        // Now A's group doubts too (with another, most of four groups):
        // nothing another group extended is left, so the SegWit checkpoint.
        engine.doubt(v4(10, 1, 9));
        engine.doubt(v4(40, 4, 9));
        assert_eq!(engine.crossing.as_ref().unwrap().restarts, 1);
        engine.doubt(v4(20, 2, 9));
        let crossing = engine.crossing.as_ref().unwrap();
        assert_eq!(crossing.restarts, 2);
        assert!(crossing.points.is_empty());
        assert_eq!(engine.chain.checkpoint(), &c.segwit);
        assert_eq!(saved(&store), c.segwit);
    }

    /// Review of 6.4, R-2: headers ahead of our clock let their peer go,
    /// until peers of three groups (as many as must agree) all sent them
    /// with none connecting since: then the clock is taken to be wrong, no
    /// one else is let go, and the source says so, until headers connect.
    #[test]
    fn headers_all_ahead_of_the_clock_say_the_clock_is_wrong() {
        let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        let mut source = LitecoinSource::new(
            &wallet,
            LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::Restore),
        )
        .unwrap();
        let mut engine = source.engine.take().unwrap();
        assert!(matches!(
            engine.ahead_of_clock(v4(10, 1, 1)),
            RoundError::Peer { .. }
        ));
        // The same group again counts once.
        assert!(matches!(
            engine.ahead_of_clock(v4(10, 1, 2)),
            RoundError::Peer { .. }
        ));
        assert!(matches!(
            engine.ahead_of_clock(v4(20, 2, 1)),
            RoundError::Peer { .. }
        ));
        assert!(!source.clock_wrong());
        assert!(matches!(
            engine.ahead_of_clock(v4(30, 3, 1)),
            RoundError::Clock
        ));
        assert!(source.clock_wrong());
        assert!(matches!(
            engine.ahead_of_clock(v4(40, 4, 1)),
            RoundError::Clock
        ));
        // Headers connect (the clock was put right): cleared.
        engine.headers_connected();
        assert!(!source.clock_wrong());
        assert!(matches!(
            engine.ahead_of_clock(v4(30, 3, 1)),
            RoundError::Peer { .. }
        ));
        // With the user's own node alone, its word is enough.
        let mut cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::Restore);
        cfg.peers = vec![v4(10, 1, 1)];
        cfg.peers_only = true;
        cfg.required_peers = 1;
        let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
        let mut engine = source.engine.take().unwrap();
        assert!(matches!(
            engine.ahead_of_clock(v4(10, 1, 1)),
            RoundError::Clock
        ));
        assert!(source.clock_wrong());
    }

    /// After [`MAX_CROSSING_RESTARTS`] starts over, the client stops with a
    /// plain error, and gives it to every later caller too.
    #[test]
    fn a_crossing_that_keeps_starting_over_stops_and_says_so() {
        let c = crossing60();
        let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
        let rt = multi_thread();
        let node = rt.block_on(fake_node(&c, lowest));
        let mut engine = crossing_engine(StartFrom::Restore, node, &c.release);
        for _ in 1..MAX_CROSSING_RESTARTS {
            assert!(engine.restart_crossing(None).is_ok());
        }
        assert!(matches!(
            engine.restart_crossing(None),
            Err(RoundError::Fatal(SyncError::RestoreStuck))
        ));
        assert!(matches!(
            again(&SyncError::RestoreStuck),
            SyncError::RestoreStuck
        ));
        assert!(matches!(again(&SyncError::NoPeers), SyncError::Stopped));
        assert!(SyncError::RestoreStuck
            .to_string()
            .contains("own Litecoin node"));
        // The stop reaches a caller that asks after it came.
        let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        let mut source = LitecoinSource::new(
            &wallet,
            LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::Restore),
        )
        .unwrap();
        let mut engine = source.engine.take().unwrap();
        let (reply, answer) = oneshot::channel();
        engine.refuse(Command::Update(reply), &SyncError::RestoreStuck);
        assert!(matches!(
            rt.block_on(answer).unwrap(),
            Err(SyncError::RestoreStuck)
        ));
    }

    /// Review of 6.4, M-1 and M-2: the peers take turns serving headers; a
    /// short batch below the release checkpoint, or a header breaking a
    /// rule, lets that peer go without starting over (the headers held
    /// stay), and the crossing carries on with the others and lands.
    #[test]
    fn a_stingy_or_lying_peer_is_let_go_without_starting_over() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            for bad in [
                Serve {
                    most: Some(5),
                    ..Serve::default()
                },
                Serve {
                    corrupt: Some(25),
                    ..Serve::default()
                },
            ] {
                let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
                let good_asked = Arc::new(AtomicU32::new(0));
                let good = fake_node_serving(
                    &c,
                    lowest.clone(),
                    Serve {
                        asked: good_asked.clone(),
                        ..Serve::default()
                    },
                )
                .await;
                let bad_asked = bad.asked.clone();
                let bad_node = fake_node_serving(&c, lowest, bad).await;
                let mut engine =
                    crossing_engine_on(StartFrom::Restore, vec![good, bad_node], &c.release);
                engine.crossing_batch = 20;
                assert!(matches!(
                    engine.round().await,
                    Err(RoundError::Peer { addr }) if addr == bad_node
                ));
                // One batch each, in turn.
                assert_eq!(good_asked.load(Ordering::Relaxed), 1);
                assert_eq!(bad_asked.load(Ordering::Relaxed), 1);
                // The first batch kept, nothing of the bad one's, and no
                // start over.
                let crossing = engine.crossing.as_ref().unwrap();
                assert_eq!(crossing.restarts, 0);
                assert_eq!(crossing.scanned, c.segwit.height + 20);
                assert_eq!(engine.chain.tip_height(), c.segwit.height + 20);
                assert_eq!(
                    engine.crossing_at.load(Ordering::Relaxed),
                    c.segwit.height + 20
                );
                // The good peer alone carries on from there and lands.
                engine.drop_peer(bad_node);
                engine.config.required_peers = 1;
                assert!(engine.round().await.is_ok());
                assert!(engine.crossing.is_none());
                assert_eq!(engine.chain.checkpoint(), &c.release);
                // Two more batches, then the normal sync's look past the
                // release checkpoint.
                assert_eq!(good_asked.load(Ordering::Relaxed), 4);
            }
        });
    }

    /// Review of 6.4, M-1: a peer slow to send headers is replaced after
    /// its batch is used, and with no new headers from anyone for a while
    /// the peer whose turn it is goes.
    #[test]
    fn a_slow_or_stalled_peer_is_replaced() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let slow = fake_node_serving(
                &c,
                lowest.clone(),
                Serve {
                    delay: Duration::from_millis(300),
                    ..Serve::default()
                },
            )
            .await;
            let mut engine = crossing_engine(StartFrom::Restore, slow, &c.release);
            engine.crossing_batch = 20;
            engine.slow_headers = Duration::from_millis(100);
            assert!(matches!(
                engine.round().await,
                Err(RoundError::Peer { addr }) if addr == slow
            ));
            assert_eq!(engine.chain.tip_height(), c.segwit.height + 20);

            let node = fake_node(&c, lowest).await;
            let mut engine = crossing_engine(StartFrom::Restore, node, &c.release);
            let long_ago = tokio::time::Instant::now()
                .checked_sub(CROSSING_STALL + Duration::from_secs(1))
                .unwrap();
            engine.crossing.as_mut().unwrap().progress_at = long_ago;
            assert!(matches!(
                engine.round().await,
                Err(RoundError::Peer { addr }) if addr == node
            ));
            assert_eq!(engine.chain.tip_height(), c.segwit.height);
            // Its clock starts again, and the crossing carries on.
            assert!(engine.round().await.is_ok());
        });
    }

    /// Review of 6.4, M-2: filter headers that miss the release
    /// checkpoint's at landing are asked for again; one peer whose span
    /// reaches it is believed (the release vouches for it), the peer that
    /// led the crossing off is let go, the span's filters are scanned
    /// again, and the crossing lands without starting over.
    #[test]
    fn filter_headers_that_miss_at_landing_are_asked_again() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let liar = fake_node_serving(
                &c,
                lowest.clone(),
                Serve {
                    lie_from: Some(45),
                    ..Serve::default()
                },
            )
            .await;
            let honest = fake_node(&c, lowest).await;
            let mut engine = crossing_engine_on(StartFrom::Restore, vec![liar, honest], &c.release);
            engine.crossing_batch = 20;
            // It lands; the normal sync after it then wants two agreeing
            // peers, and only one is left.
            assert!(matches!(engine.round().await, Err(RoundError::NoPeers)));
            assert!(engine.crossing.is_none());
            assert_eq!(engine.chain.checkpoint(), &c.release);
            // The liar was let go (and, with every listed peer tried, is
            // forgiven for the next round, as any failed peer is).
            assert_eq!(engine.addrs, vec![honest]);
            // Flagged all the same.
            assert!(engine.disagree.load(Ordering::Relaxed));
        });
    }

    /// A store in memory, noting when it is told to set its file aside.
    #[derive(Debug, Default)]
    struct MemStore {
        bytes: std::sync::Mutex<Option<Vec<u8>>>,
        set_aside: AtomicBool,
    }

    impl HeaderStore for MemStore {
        fn load(&self) -> Option<Vec<u8>> {
            self.bytes.lock().unwrap().clone()
        }
        fn save(&self, bytes: &[u8]) {
            *self.bytes.lock().unwrap() = Some(bytes.to_vec());
        }
        fn set_aside(&self) {
            self.set_aside.store(true, Ordering::Relaxed);
            *self.bytes.lock().unwrap() = None;
        }
    }

    /// A chain kept by an earlier run is picked up when it checks out and
    /// starts low enough for the scan; a tampered one is set aside and the
    /// sync starts from the release checkpoint; after a round in sync, the
    /// chain is saved.
    #[test]
    fn a_kept_chain_is_reloaded_or_set_aside() {
        let r = crate::ltc_sync::chain::tests::real("mainnet");
        let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
        chain.connect(&r.headers, r.now).unwrap();
        let mut fh = FilterHeaders::new(r.checkpoint.height, r.checkpoint.filter_header);
        fh.extend_for_tests((1..=60).map(|i| FilterHeader::from_byte_array([i as u8; 32])));
        let bytes = store::encode(&chain, &fh, &r.checkpoint).unwrap();
        let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        let engine_with = |store: Arc<MemStore>, start: StartFrom| {
            let mut cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, start);
            cfg.header_store = Some(store);
            let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
            source.engine.take().unwrap()
        };

        // Reloaded: the chain carries on from its tip.
        let store = Arc::new(MemStore::default());
        store.save(&bytes);
        let mut engine = engine_with(store.clone(), StartFrom::JustCreated);
        engine.load_chain();
        assert_eq!(engine.chain.tip_hash(), chain.tip_hash());
        assert_eq!(engine.saved_tip, Some(r.checkpoint.height + 60));
        assert!(!store.set_aside.load(Ordering::Relaxed));
        // Not saved again until six more blocks.
        store.bytes.lock().unwrap().take();
        engine.keep_chain();
        assert!(store.bytes.lock().unwrap().is_none());

        // Tampered: set aside, and the release checkpoint as before.
        let mut bad = bytes.clone();
        let last = bad.len() - 4;
        bad[last] ^= 1;
        let store = Arc::new(MemStore::default());
        store.save(&bad);
        let mut engine = engine_with(store.clone(), StartFrom::JustCreated);
        engine.load_chain();
        assert!(store.set_aside.load(Ordering::Relaxed));
        assert_eq!(engine.chain.tip_height(), r.checkpoint.height);

        // Sound but from another release (or ahead of a clock moved back):
        // not damage, so not set aside, only replaced at the next save
        // (review of 6.4, L-4).
        let mut older = r.checkpoint.clone();
        older.header.nonce ^= 1;
        let foreign = store::encode(&chain, &fh, &older).unwrap();
        let store = Arc::new(MemStore::default());
        store.save(&foreign);
        let mut engine = engine_with(store.clone(), StartFrom::JustCreated);
        engine.load_chain();
        assert!(!store.set_aside.load(Ordering::Relaxed));
        assert_eq!(engine.chain.tip_height(), r.checkpoint.height);
        assert!(!store::StoreError::OtherRelease.is_damage());
        assert!(!store::StoreError::Header(HeaderError::TimeTooNew { height: 1 }).is_damage());
        assert!(store::StoreError::Header(HeaderError::BadPow { height: 1 }).is_damage());
        assert!(store::StoreError::Format.is_damage());

        // A restore crosses instead: the kept chain isn't even read.
        let store = Arc::new(MemStore::default());
        store.save(&bytes);
        let mut engine = engine_with(store.clone(), StartFrom::Restore);
        engine.load_chain();
        assert_eq!(engine.chain.checkpoint().height, 1_201_535);
        assert!(!store.set_aside.load(Ordering::Relaxed));

        // Saved once in sync, and not while peers disagree.
        let store = Arc::new(MemStore::default());
        let mut engine = engine_with(store.clone(), StartFrom::JustCreated);
        engine.chain = chain;
        engine.fheaders = fh;
        engine.disagree.store(true, Ordering::Relaxed);
        engine.keep_chain();
        assert!(store.bytes.lock().unwrap().is_none());
        engine.disagree.store(false, Ordering::Relaxed);
        engine.keep_chain();
        assert_eq!(store.bytes.lock().unwrap().as_deref(), Some(&bytes[..]));
    }

    /// Review of 6.4, M-4: a crossing keeps a resume point after each
    /// batch; a new client for the same restore carries on from it (its
    /// progress shown from there, nothing below it fetched again) and
    /// lands. A start over replaces it with one at the SegWit checkpoint,
    /// and a client not crossing leaves it alone.
    #[test]
    fn an_interrupted_crossing_resumes_where_it_stopped() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            let store = Arc::new(MemStore::default());
            let with_store = |node, store: &Arc<MemStore>| {
                let mut engine = crossing_engine(StartFrom::Restore, node, &c.release);
                engine.store = Some(store.clone());
                engine.crossing_batch = 20;
                engine
            };
            // Stopped in its third batch by a peer breaking the rules.
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let bad = fake_node_serving(
                &c,
                lowest,
                Serve {
                    corrupt: Some(45),
                    ..Serve::default()
                },
            )
            .await;
            let mut engine = with_store(bad, &store);
            engine.load_chain();
            assert!(matches!(engine.round().await, Err(RoundError::Peer { .. })));
            assert_eq!(engine.chain.tip_height(), c.segwit.height + 40);
            assert!(!store.set_aside.load(Ordering::Relaxed));
            drop(engine);

            // A new client (the app restarted) carries on from block 40.
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let good = fake_node(&c, lowest.clone()).await;
            let mut engine = with_store(good, &store);
            engine.load_chain();
            assert_eq!(engine.chain.checkpoint().height, c.segwit.height + 40);
            assert_eq!(engine.fheaders.base(), c.segwit.height + 40);
            assert_eq!(
                engine.crossing_at.load(Ordering::Relaxed),
                c.segwit.height + 40
            );
            assert_eq!(
                engine.crossing.as_ref().unwrap().scanned,
                c.segwit.height + 40
            );
            assert!(engine.round().await.is_ok());
            assert!(engine.crossing.is_none());
            assert_eq!(engine.chain.checkpoint(), &c.release);
            assert_eq!(*lowest.lock().unwrap(), c.segwit.height + 41);

            // Another restore (a named start) doesn't use it.
            let named = StartFrom::RestoreFrom {
                height: c.segwit.height + 30,
                hash: c.headers[29].block_hash(),
            };
            let mut other = crossing_engine(named, good, &c.release);
            other.store = Some(store.clone());
            store.save(
                &store::encode_resume(
                    LitecoinNetwork::Mainnet,
                    &c.release,
                    &c.segwit,
                    &ResumePoint {
                        start: c.segwit.height,
                        start_hash: None,
                        base: c.segwit.clone(),
                        matched: Vec::new(),
                        checks: Vec::new(),
                        displace: Vec::new(),
                        moved_from: None,
                    },
                )
                .unwrap(),
            );
            other.load_chain();
            assert_eq!(other.chain.checkpoint(), &c.segwit);
            assert!(!store.set_aside.load(Ordering::Relaxed));

            // A start over leaves a resume point at the SegWit checkpoint.
            let mut engine = with_store(good, &store);
            engine
                .chain
                .connect(&c.headers[..20], u64::MAX / 2)
                .unwrap();
            let fh = FilterHeader::from_byte_array([3; 32]);
            engine.chain.rebase(c.segwit.height + 20, fh);
            engine.save_resume(false);
            let params = LtcParams::for_network(LitecoinNetwork::Mainnet);
            let saved = |store: &MemStore| {
                store::decode_resume(
                    &store.load().unwrap(),
                    params,
                    &c.release,
                    &c.segwit,
                    c.segwit.height,
                    None,
                )
                .unwrap()
                .base
            };
            assert_eq!(saved(&store).height, c.segwit.height + 20);
            assert!(engine.restart_crossing(None).is_ok());
            assert_eq!(saved(&store), c.segwit);

            // A client not crossing leaves it alone: not damage.
            let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
            let mut cfg = LtcConfig::for_network(LitecoinNetwork::Mainnet, StartFrom::JustCreated);
            cfg.header_store = Some(store.clone());
            let mut engine = LitecoinSource::new(&wallet, cfg)
                .unwrap()
                .engine
                .take()
                .unwrap();
            engine.load_chain();
            assert!(!store.set_aside.load(Ordering::Relaxed));
            assert!(store.load().is_some());
        });
    }

    /// Review of 6.4, R-5: a landing that moves the scan's start lower
    /// (the wallet's starting block isn't Litecoin's) saves its resume
    /// points under the restore's own start, so a new client, built from
    /// that start, carries on from them with the moved start and the real
    /// block to put in the wallet's place, and lands.
    #[test]
    fn a_moved_start_resumes_in_the_next_client() {
        let c = crossing60();
        let rt = multi_thread();
        rt.block_on(async {
            let wrong = StartFrom::RestoreFrom {
                height: c.segwit.height + 30,
                hash: c.headers[30].block_hash(),
            };
            let store = Arc::new(MemStore::default());
            let lowest = Arc::new(std::sync::Mutex::new(u32::MAX));
            let node = fake_node(&c, lowest.clone()).await;
            let with_store = |store: &Arc<MemStore>| {
                let mut engine = crossing_engine(wrong, node, &c.release);
                engine.store = Some(store.clone());
                engine.crossing_batch = 20;
                engine
            };
            // Lands, moves the start to the SegWit checkpoint, crosses
            // again (saving after each batch) and lands.
            let mut engine = with_store(&store);
            engine.load_chain();
            assert!(engine.round().await.is_ok());
            assert!(engine.crossing.is_none());
            drop(engine);

            // Interrupted before the last batch, as the store now says: a
            // new client for the same restore takes it.
            let mut engine = with_store(&store);
            engine.load_chain();
            let crossing = engine.crossing.as_ref().unwrap();
            assert_eq!(crossing.start, c.segwit.height);
            assert_eq!(crossing.start_hash, None);
            assert_eq!(crossing.origin.0, c.segwit.height + 30);
            assert_eq!(
                crossing.displace,
                vec![BlockId {
                    height: c.segwit.height + 30,
                    hash: c.headers[29].block_hash(),
                }]
            );
            assert_eq!(engine.chain.checkpoint().height, c.segwit.height + 40);
            *lowest.lock().unwrap() = u32::MAX;
            assert!(engine.round().await.is_ok());
            assert!(engine.crossing.is_none());
            assert_eq!(*lowest.lock().unwrap(), c.segwit.height + 41);
            assert_eq!(
                engine.cp.get(c.segwit.height + 30).map(|b| b.hash()),
                Some(c.headers[29].block_hash())
            );
        });
    }

    /// Against real Litecoin mainnet peers: headers from
    /// the SegWit checkpoint to the release checkpoint by Litecoin's full
    /// rules, a batch at a time with only the last block kept, landing on
    /// the release checkpoint's hash; and the filter headers over the same
    /// span from three agreeing peers, landing on its filter header.
    /// Timed. Needs the internet: `cargo test -p keystead-btc --release --
    /// --ignored live_mainnet_crossing --nocapture`.
    #[test]
    #[ignore = "needs the internet and Litecoin peers; about two million headers"]
    fn live_mainnet_crossing() {
        let rt = multi_thread();
        let wallet = BtcWallet::open_in_memory(&ltc_account(Network::Mainnet)).unwrap();
        // Headers and filter headers only: a wallet "last synced" at the
        // release checkpoint's own block scans nothing on the way.
        let release = release_checkpoint(LitecoinNetwork::Mainnet);
        let cfg = LtcConfig::for_network(
            LitecoinNetwork::Mainnet,
            StartFrom::RestoreFrom {
                height: release.height - 1,
                hash: release.header.prev_blockhash,
            },
        );
        let mut source = LitecoinSource::new(&wallet, cfg).unwrap();
        let mut engine = source.engine.take().unwrap();
        rt.block_on(async {
            let started = std::time::Instant::now();
            let mut rounds = 0;
            while engine.crossing.is_some() {
                rounds += 1;
                assert!(rounds < 200, "too many failed rounds");
                let required = engine.required();
                if engine.ensure_peers(required).await.is_err() {
                    continue;
                }
                match engine.cross().await {
                    Ok(()) => {}
                    Err(RoundError::Peer { addr }) => {
                        eprintln!("dropping {addr} at {}", engine.chain.tip_height());
                        engine.drop_peer(addr);
                    }
                    Err(RoundError::NoPeers) => eprintln!("no peers"),
                    Err(RoundError::Clock) => panic!("this computer's clock looks wrong"),
                    Err(RoundError::Fatal(e)) => panic!("{e}"),
                }
            }
            eprintln!(
                "crossed {} blocks in {:?}; disagreement {}",
                release.height - 1_201_535,
                started.elapsed(),
                engine.disagree.load(Ordering::Relaxed)
            );
            assert_eq!(engine.chain.checkpoint(), &release);
            assert_eq!(
                engine.fheaders.get(release.height),
                Some(release.filter_header)
            );
        });
    }
}
