//! Keeping the BTC wallet up to date, through compact block filters.
//!
//! The production source is [`KyotoSource`]: BDK's BIP157/158 light client.
//! It downloads block headers and each block's compact filter from ordinary
//! Bitcoin peers, checks the filters for this wallet's scripts locally, and
//! fetches only the blocks that match. No server is told which addresses
//! are ours (multi-asset-wallet.md; ADR 0069 #14, ADR 0088). Electrum and
//! Esplora are not used.
//!
//! What a light client can and cannot promise: block headers carry proof of
//! work, so on mainnet peers cannot invent a payment that is not in the
//! real chain (they would have to mine it). They can, though, hide one by
//! agreeing on false filter headers. Kyoto accepts filter headers once
//! `required_peers` peers agree, and on disagreement only disconnects; so
//! the wallet may be shown less than the truth, never more. A disagreement
//! is surfaced as [`SyncHealth::PeersDisagree`] so the app can say so.
//!
//! The wallet talks to its source only through [`ChainSource`], so tests use
//! a fake and never open a network connection.

use std::future::Future;
use std::str::FromStr;

use std::time::Duration;

use bdk_kyoto::bip157::tokio;
use bdk_kyoto::bip157::tokio::sync::mpsc;
use bdk_kyoto::builder::{Builder, BuilderExt};
use bdk_kyoto::wallets::{Multiple, Single};
use bdk_kyoto::{
    HashCheckpoint, Info, LightClient, LoggingSubscribers, Receiver, Requester, SyncConfig,
    TrustedPeer, UnboundedReceiver, UpdateSubscriber, Warning,
};
use bdk_wallet::chain::{DescriptorExt, DescriptorId};
use bdk_wallet::{KeychainKind, Update};
use bitcoin::{BlockHash, FeeRate, Network as BitcoinNetwork, Transaction};

use crate::fee::{estimate_fee_rate, FEE_ESTIMATE_BLOCKS};
use crate::network::Coin;
use crate::wallet::{BtcWallet, WalletError};
use crate::watch::{HtlcWatchList, WatchError};

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("the Bitcoin light client could not be set up")]
    Setup(#[source] bdk_kyoto::builder::BuilderError),
    #[error("\"only these peers\" is on, but no peer is listed")]
    NoPeers,
    #[error("Bitcoin mainnet needs at least {minimum} agreeing peers, not {asked}")]
    TooFewPeers { asked: u8, minimum: u8 },
    #[error("the Bitcoin light client has not been started")]
    NotStarted,
    #[error("the Bitcoin light client stopped")]
    Stopped,
    #[error("the transaction could not be handed to any Bitcoin peer")]
    Broadcast,
    #[error(transparent)]
    Wallet(#[from] WalletError),
    #[error(transparent)]
    Watch(#[from] WatchError),
    #[error("watching swap contracts needs a wallet that has synced before")]
    WatchNeedsSyncedWallet,
    #[error(
        "this light client also watches swap contracts: take its updates with sync_once_watching"
    )]
    Watching,
    /// This light client follows Bitcoin only: it checks headers with
    /// Bitcoin's proof of work. Litecoin syncs separately (ADR 0092).
    #[error("this light client follows Bitcoin only; Litecoin can't sync through it yet")]
    NotBitcoin,
    /// A source for one coin handed a wallet of another: refused before
    /// anything is applied or sent (review, L2).
    #[error("this sync source follows another coin than this wallet")]
    WrongCoin,
    /// Litecoin's light client scans no further back than the last block
    /// before SegWit activated: nothing earlier can pay a
    /// Keystead wallet's addresses, all SegWit. Also: a starting block the
    /// wallet names that isn't on Litecoin's chain.
    #[error(
        "this Litecoin wallet would need blocks from before Litecoin's SegWit upgrade (May 2017), \
         or from a block that isn't on Litecoin's chain"
    )]
    RestoreBeforeCheckpoint,
    /// A Litecoin restore from before the release checkpoint started over
    /// too many times: the peers reached kept sending history that doesn't
    /// lead to the block this release vouches for (review of 6.4, M-2).
    /// Nothing found on the way reached the wallet. The app shows it and
    /// tries again with a new client.
    #[error(
        "Litecoin peers kept sending history that doesn't check out, so the restore started \
         over several times. Keystead keeps trying with other peers; using your own Litecoin \
         node (Advanced mode) is safest"
    )]
    RestoreStuck,
}

/// Whether the balance the source reports can be trusted as complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncHealth {
    #[default]
    Ok,
    /// Peers sent conflicting compact-filter headers: at least one is
    /// lying, and a payment to this wallet may be hidden. The app shows
    /// "Bitcoin peers disagree: your BTC balance may be incomplete", and
    /// suggests connecting to the user's own node. Stays set for the life
    /// of the source; start a new source to clear it.
    PeersDisagree,
}

/// One sync's changes: the wallet's, and each watched swap contract's
/// (keyed as [`WatchedHtlc::id`](crate::watch::WatchedHtlc::id)).
#[derive(Debug, Default)]
pub struct ChainUpdate {
    pub wallet: Update,
    pub watched: Vec<(DescriptorId, Update)>,
}

/// Where wallet updates come from, and where payments go out.
pub trait ChainSource {
    /// Waits until the source has caught up with the network's tip, then
    /// returns what changed for this wallet since the last update.
    fn next_update(&mut self) -> impl Future<Output = Result<Update, SyncError>> + Send;

    /// [`ChainSource::next_update`], plus the updates of the swap
    /// contracts the source watches. A source that watches none returns
    /// the wallet's update alone, which is what this default does.
    fn next_chain_update(&mut self) -> impl Future<Output = Result<ChainUpdate, SyncError>> + Send
    where
        Self: Send,
    {
        async move {
            Ok(ChainUpdate {
                wallet: self.next_update().await?,
                watched: Vec::new(),
            })
        }
    }

    /// Hands a signed transaction to the network.
    fn broadcast(&mut self, tx: &Transaction)
        -> impl Future<Output = Result<(), SyncError>> + Send;

    /// Whether what this source reported so far can be trusted as complete.
    fn health(&self) -> SyncHealth;

    /// The coin whose chain this source follows: a wallet of another coin
    /// is refused by [`sync_once`], [`sync_once_watching`] and
    /// [`broadcast`].
    fn coin(&self) -> Coin;
}

fn same_coin<S: ChainSource>(wallet: &BtcWallet, source: &S) -> Result<(), SyncError> {
    if source.coin() == wallet.coin() {
        Ok(())
    } else {
        Err(SyncError::WrongCoin)
    }
}

/// Takes one update from `source`, saves it into `wallet`, and says whether
/// the result can be trusted as complete.
pub async fn sync_once<S: ChainSource>(
    wallet: &mut BtcWallet,
    source: &mut S,
) -> Result<SyncHealth, SyncError> {
    same_coin(wallet, source)?;
    let update = source.next_update().await?;
    wallet.apply_update(update)?;
    Ok(source.health())
}

/// [`sync_once`] for a source that also watches swap contracts: applies the
/// wallet's update and each watched contract's.
pub async fn sync_once_watching<S: ChainSource + Send>(
    wallet: &mut BtcWallet,
    watch: &mut HtlcWatchList,
    source: &mut S,
) -> Result<SyncHealth, SyncError> {
    same_coin(wallet, source)?;
    let update = source.next_chain_update().await?;
    wallet.apply_update(update.wallet)?;
    for (id, up) in update.watched {
        watch.apply_update(id, up)?;
    }
    Ok(source.health())
}

/// What a source can tell about current fees.
pub trait FeeSource {
    /// The average fee rates of up to `n` of the latest blocks, newest
    /// first. Blocks that could not be fetched are left out.
    fn recent_block_fee_rates(
        &mut self,
        n: usize,
    ) -> impl Future<Output = Result<Vec<FeeRate>, SyncError>> + Send;

    /// The lowest fee rate the connected peers relay (BIP133 `feefilter`),
    /// if known.
    fn min_relay_fee_rate(
        &mut self,
    ) -> impl Future<Output = Result<Option<FeeRate>, SyncError>> + Send;
}

/// A fee estimate, and how many blocks it came from: 0 means no block data
/// was available, and the rate is the minimum fallback
/// ([`estimate_fee_rate`]); the app should then say the fee is a guess.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeEstimate {
    pub rate: FeeRate,
    pub blocks: usize,
}

/// Estimates the fee rate for a claim, refund or payment (ADR 0090 #10):
/// the median of the last [`FEE_ESTIMATE_BLOCKS`] blocks' average fee
/// rates, never below the peers' minimum relay rate, within the crate's
/// bounds.
pub async fn estimate_fee<S: FeeSource>(source: &mut S) -> Result<FeeEstimate, SyncError> {
    let mut blocks = source.recent_block_fee_rates(FEE_ESTIMATE_BLOCKS).await?;
    // A source returning more than asked must not widen the window.
    blocks.truncate(FEE_ESTIMATE_BLOCKS);
    let min_relay = source.min_relay_fee_rate().await?;
    Ok(FeeEstimate {
        rate: estimate_fee_rate(&blocks, min_relay),
        blocks: blocks.len(),
    })
}

/// Broadcasts `tx` and, once a peer has taken it, records it in `wallet`
/// as unconfirmed (seen at `now`, Unix seconds).
pub async fn broadcast<S: ChainSource>(
    wallet: &mut BtcWallet,
    source: &mut S,
    tx: Transaction,
    now: u64,
) -> Result<(), SyncError> {
    same_coin(wallet, source)?;
    source.broadcast(&tx).await?;
    wallet.record_broadcast(tx, now)?;
    Ok(())
}

/// The block before segwit activated on mainnet (height 481,823). No BIP84
/// wallet can have received a coin before segwit (block 481,824), so a
/// restore never needs to scan earlier. The hash was checked on 2026-10-26
/// against bip157 0.7.0's own `segwit_activation` checkpoint and against
/// two block explorers (blockstream.info and mempool.space).
const MAINNET_SEGWIT_HEIGHT: u32 = 481_823;
const MAINNET_SEGWIT_HASH: &str =
    "000000000000000000cbeff0b533f8e1189cf09dfbebf57a8ebe349362811b80";

/// Addresses per chain (receive and change) a restore checks filters for.
/// 1,000 is Bitcoin Core's keypool size and what Kyoto suggests: a phrase
/// used in another wallet may have handed out many addresses, and a missed
/// coin is far worse than the extra blocks false filter matches cost
/// (BIP158's rate is 1 in 784,931 per script, about 0.25% of blocks here).
pub const RECOVERY_SCRIPTS: u32 = 1_000;

/// Where a restore of `network` starts scanning: the block before segwit on
/// mainnet; genesis on signet, testnet4 and regtest, where segwit was active
/// from the start (and on testnet3, which the app never uses: segwit came
/// at 834,624 there, so genesis is only slower, never unsafe).
pub fn restore_checkpoint(network: BitcoinNetwork) -> HashCheckpoint {
    match network {
        BitcoinNetwork::Bitcoin => HashCheckpoint::new(
            MAINNET_SEGWIT_HEIGHT,
            // A fixed, valid 64-digit hex string: checked by a test.
            BlockHash::from_str(MAINNET_SEGWIT_HASH).expect("constant block hash is valid hex"),
        ),
        other => HashCheckpoint::from_genesis(other),
    }
}

/// Where a restore from a named block starts: that block, or the restore
/// floor ([`restore_checkpoint`]) if it is below it. A block before segwit
/// can hold no BIP84 coin, so scanning there only costs time (and a
/// typed-in birthday may be a guess).
pub fn restore_from(network: BitcoinNetwork, height: u32, hash: BlockHash) -> HashCheckpoint {
    let floor = restore_checkpoint(network);
    if height <= floor.height {
        floor
    } else {
        HashCheckpoint::new(height, hash)
    }
}

/// How the light client should start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartFrom {
    /// Recovery words generated in this session: nothing can have been paid
    /// to them yet, so only headers are synced to the tip.
    JustCreated,
    /// A wallet that has synced before: carry on from its last block.
    LastSync,
    /// Words that may have been used before (restored, or not known to be
    /// new): scan filters from [`restore_checkpoint`].
    Restore,
    /// Advanced: scan from a block the user knows is before the words were
    /// first used. Faster, and safe only if that is true.
    RestoreFrom { height: u32, hash: BlockHash },
}

impl StartFrom {
    /// The start for `wallet`. `phrase_created_now` must be `true` only when
    /// the recovery words were generated in this session; when unsure, pass
    /// `false`: a needless restore costs time, a skipped one hides coins.
    pub fn choose(wallet: &BtcWallet, phrase_created_now: bool) -> StartFrom {
        if wallet.tip_height() > 0 {
            StartFrom::LastSync
        } else if phrase_created_now {
            StartFrom::JustCreated
        } else {
            StartFrom::Restore
        }
    }
}

/// Settings for [`KyotoSource`].
#[derive(Clone, Debug)]
pub struct KyotoConfig {
    pub start: StartFrom,
    /// Peers to try first (Advanced mode: the user's own node). Empty means
    /// DNS seeds only.
    pub peers: Vec<TrustedPeer>,
    /// Connect only to `peers`, never to discovered ones (the user's own
    /// node, or a regtest setup).
    pub peers_only: bool,
    /// How many peers must agree on filter headers before they are used.
    pub required_peers: u8,
}

/// Agreeing peers needed on mainnet with discovered peers. With two, two
/// colluding peers could hide a payment by agreeing on false filters.
pub const MAINNET_MIN_PEERS: u8 = 3;

/// Agreeing peers on signet and testnet. Few public test-network nodes
/// serve compact filters, so asking for three often stalls sync; two still
/// detect a single lying peer, and these coins have no value.
pub const TEST_NETWORK_PEERS: u8 = 2;

impl KyotoConfig {
    /// The defaults for `network`, starting from `start`: discovered peers,
    /// three on mainnet, two on test networks.
    pub fn for_network(network: BitcoinNetwork, start: StartFrom) -> KyotoConfig {
        KyotoConfig {
            start,
            peers: Vec::new(),
            peers_only: false,
            required_peers: match network {
                BitcoinNetwork::Bitcoin => MAINNET_MIN_PEERS,
                _ => TEST_NETWORK_PEERS,
            },
        }
    }

    /// Refuses settings that would sync from nowhere, or from too few
    /// strangers on mainnet. With `peers_only`, the user names their own
    /// nodes and trusts them, so one is enough.
    fn check(&self, network: BitcoinNetwork) -> Result<(), SyncError> {
        if self.peers_only && self.peers.is_empty() {
            return Err(SyncError::NoPeers);
        }
        if network == BitcoinNetwork::Bitcoin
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

/// A light-client warning, without any text a peer could have written
/// (engineering-rules.md: what the network sends is shown as plain text only; these
/// carry none at all).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightClientWarning {
    /// Waiting for enough peers.
    NeedPeers {
        connected: usize,
        required: usize,
    },
    PeerTimedOut,
    CouldNotConnect,
    /// A peer does not serve compact filters.
    NoCompactFilters,
    /// No new block for a long time; looking for other peers.
    StaleTip,
    /// A peer sent a message the client did not ask for.
    UnsolicitedMessage,
    /// A peer rejected one of our transactions.
    TransactionRejected {
        wtxid: bitcoin::Wtxid,
    },
    /// A peer offered a competing branch.
    EvaluatingFork,
    /// Peers sent conflicting compact-filter headers (see
    /// [`SyncHealth::PeersDisagree`]).
    FilterHeaderConflict,
    /// A peer sent something invalid and was disconnected.
    PeerMisbehaved,
    /// An internal channel closed; the client is stopping.
    ChannelDropped,
}

/// The text bip157 0.7.0 sends with a filter-header conflict (node.rs,
/// `handle_cf_headers`). It is a constant in bip157, not peer data. bip157
/// is pinned through bdk_kyoto; re-check this string whenever that moves.
const FILTER_CONFLICT_TEXT: &str = "Found a conflict while peers are sending filter headers";

impl LightClientWarning {
    fn from_kyoto(w: &Warning) -> LightClientWarning {
        match w {
            Warning::NeedConnections {
                connected,
                required,
            } => LightClientWarning::NeedPeers {
                connected: *connected,
                required: *required,
            },
            Warning::PeerTimedOut => LightClientWarning::PeerTimedOut,
            Warning::CouldNotConnect => LightClientWarning::CouldNotConnect,
            Warning::NoCompactFilters => LightClientWarning::NoCompactFilters,
            Warning::PotentialStaleTip => LightClientWarning::StaleTip,
            Warning::UnsolicitedMessage => LightClientWarning::UnsolicitedMessage,
            Warning::TransactionRejected { payload } => LightClientWarning::TransactionRejected {
                wtxid: payload.wtxid,
            },
            Warning::EvaluatingFork => LightClientWarning::EvaluatingFork,
            Warning::UnexpectedSyncError { warning } if warning == FILTER_CONFLICT_TEXT => {
                LightClientWarning::FilterHeaderConflict
            }
            Warning::UnexpectedSyncError { .. } => LightClientWarning::PeerMisbehaved,
            Warning::ChannelDropped => LightClientWarning::ChannelDropped,
        }
    }
}

/// Most warnings kept between two [`KyotoSource::take_warnings`] calls, so
/// a flood of peer trouble cannot grow memory without bound.
const MAX_KEPT_WARNINGS: usize = 1_000;

/// The compact-filter light client for one wallet.
///
/// Build it with [`KyotoSource::new`], then call [`KyotoSource::start`] from
/// inside a Tokio runtime: the client runs as a task on that runtime.
pub struct KyotoSource {
    /// Set once the client is started.
    requester: Option<Requester>,
    /// Until the client is started. Then a task of its own owns it (see
    /// [`forward_updates`]), so a caller that stops waiting never stops a
    /// sync in progress.
    updates: Option<Updates>,
    /// Whether the updates carry watched swap contracts.
    watching: bool,
    /// The updates that task finished, in order. Waiting on this is
    /// cancel-safe: an update is either still queued or handed over whole.
    finished: Option<mpsc::Receiver<Result<ChainUpdate, SyncError>>>,
    /// The task, stopped when this source is dropped.
    forwarder: Option<tokio::task::JoinHandle<()>>,
    warnings_rx: UnboundedReceiver<Warning>,
    warnings: Vec<LightClientWarning>,
    /// The light client's progress reports (it drops them when this is
    /// full: never a reason for it to wait).
    info_rx: Receiver<Info>,
    progress: Option<SyncProgress>,
    health: SyncHealth,
    idle: Option<Idle>,
}

/// How far the light client has got, for "getting ready" screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncProgress {
    /// The block headers it holds, by height.
    pub header_height: u32,
    /// Filter headers and filters checked, in thousandths of what is left
    /// to check (0 while a new wallet takes headers only).
    pub filters_permille: u16,
}

/// The wallet alone, or the wallet plus watched swap contracts (bdk_kyoto
/// types the two differently).
enum Updates {
    Single(UpdateSubscriber<Single>),
    Multiple {
        updates: UpdateSubscriber<Multiple>,
        /// The wallet's key among the updates.
        wallet: DescriptorId,
    },
}

enum Idle {
    Single(LightClient<bdk_kyoto::state::Subscribed, Single>),
    Multiple(LightClient<bdk_kyoto::state::Subscribed, Multiple>),
}

/// How long the fee estimate waits for each block it fetches. A peer may
/// never answer; a missing block only narrows the estimate.
const FEE_BLOCK_TIMEOUT: Duration = Duration::from_secs(20);

/// Finished updates queued for the caller. Each is a change since the one
/// before, so none may be dropped: when the queue is full the sync waits.
const FINISHED_UPDATES_QUEUED: usize = 4;

/// Runs the light client's update builder on a task of its own and queues
/// each finished update.
///
/// BTC review B-2: bdk_kyoto's `update()` is not cancel-safe. It takes the
/// "filters synced" event off its channel and then fetches every block the
/// filters matched; cancelled during that fetch (the app waits at most
/// 1.5 s a pass), the event is gone, and the fetch resumes only at the next
/// new block, again inside one budget. A restore with more matched blocks
/// than one budget fetches never delivered its first update (live signet:
/// none in 40 minutes). Here nothing cancels it: the caller's wait is
/// time-boxed, the sync is not.
async fn forward_updates<S: NextUpdate>(
    mut updates: S,
    finished: mpsc::Sender<Result<ChainUpdate, SyncError>>,
) {
    loop {
        let next = updates.next().await;
        let stopped = next.is_err();
        // The caller is gone (the source was dropped), or the client stopped.
        if finished.send(next).await.is_err() || stopped {
            return;
        }
    }
}

/// Where [`forward_updates`] takes updates from: bdk_kyoto's subscriber
/// (or a test's stand-in).
trait NextUpdate: Send + 'static {
    fn next(&mut self) -> impl Future<Output = Result<ChainUpdate, SyncError>> + Send;
}

impl NextUpdate for Updates {
    async fn next(&mut self) -> Result<ChainUpdate, SyncError> {
        match self {
            Updates::Single(updates) => updates
                .update()
                .await
                .map(|wallet| ChainUpdate {
                    wallet,
                    watched: Vec::new(),
                })
                .map_err(|_| SyncError::Stopped),
            Updates::Multiple { updates, wallet } => updates
                .updates()
                .await
                .map(|all| {
                    let mut out = ChainUpdate::default();
                    for (id, update) in all {
                        if id == *wallet {
                            out.wallet = update;
                        } else {
                            out.watched.push((id, update));
                        }
                    }
                    out
                })
                .map_err(|_| SyncError::Stopped),
        }
    }
}

impl std::fmt::Debug for KyotoSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KyotoSource")
            .field("started", &self.requester.is_some())
            .field("health", &self.health)
            .finish_non_exhaustive()
    }
}

impl KyotoSource {
    /// Prepares the client for `wallet`. Opens no connection yet.
    pub fn new(wallet: &BtcWallet, config: KyotoConfig) -> Result<Self, SyncError> {
        // A Litecoin wallet's network is borrowed bookkeeping: syncing it
        // here would follow Bitcoin's chain under Litecoin's keys.
        if wallet.coin() != Coin::Bitcoin {
            return Err(SyncError::NotBitcoin);
        }
        let network = wallet.network();
        config.check(network)?;
        let builder = Self::builder(network, config.clone());
        // Never fewer scripts than the wallet itself looks ahead.
        let scripts = RECOVERY_SCRIPTS.max(wallet.bdk().spk_index().lookahead());
        let restore = |cp: HashCheckpoint| SyncConfig::wallet_recovery_sync(cp, scripts).build();
        let client = match config.start {
            StartFrom::JustCreated => {
                builder.build_with_wallet(wallet.bdk(), SyncConfig::new_wallet_sync().build())
            }
            StartFrom::LastSync => builder.build_with_wallet(
                wallet.bdk(),
                SyncConfig::sync_from_last_checkpoint().build(),
            ),
            StartFrom::Restore => {
                builder.build_with_wallet(wallet.bdk(), restore(restore_checkpoint(network)))
            }
            StartFrom::RestoreFrom { height, hash } => builder
                .build_with_wallet(wallet.bdk(), restore(restore_from(network, height, hash))),
        }
        .map_err(SyncError::Setup)?;
        let (client, logging, updates) = client.subscribe();
        Ok(Self::subscribed(
            Idle::Single(client),
            Updates::Single(updates),
            logging,
        ))
    }

    /// Prepares the client for `wallet` and the swap contracts in `watch`,
    /// synced together by one light client (ADR 0090 #4). With nothing
    /// watched this is [`KyotoSource::new`].
    ///
    /// bdk_kyoto fixes the set of watched contracts when the client is
    /// built, so after [`HtlcWatchList::watch`] or `unwatch` the app drops
    /// this source and builds a new one (which reconnects to peers and
    /// rescans from the earliest watch's start, a few blocks back). It also
    /// syncs several wallets only from where each last stopped, so watching
    /// needs `config.start` to be [`StartFrom::LastSync`]: a restore, or a
    /// new wallet's first sync, runs alone first.
    ///
    /// Take its updates with [`sync_once_watching`]; plain `next_update`
    /// refuses ([`SyncError::Watching`]) rather than drop the contracts'
    /// updates.
    pub fn new_watching(
        wallet: &BtcWallet,
        watch: &HtlcWatchList,
        config: KyotoConfig,
    ) -> Result<Self, SyncError> {
        if watch.is_empty() {
            return Self::new(wallet, config);
        }
        if wallet.coin() != Coin::Bitcoin {
            return Err(SyncError::NotBitcoin);
        }
        let network = wallet.network();
        config.check(network)?;
        if config.start != StartFrom::LastSync {
            return Err(SyncError::WatchNeedsSyncedWallet);
        }
        if watch.network() != network {
            return Err(SyncError::Watch(WatchError::WrongNetwork));
        }
        let builder = Self::builder(network, config);
        let last = || SyncConfig::sync_from_last_checkpoint().build();
        let mut wallets = vec![(wallet.bdk(), last())];
        wallets.extend(watch.iter().map(|w| (w.bdk(), last())));
        let client = builder
            .build_with_wallets(wallets)
            .map_err(SyncError::Setup)?;
        let (client, logging, updates) = client.subscribe();
        Ok(Self::subscribed(
            Idle::Multiple(client),
            Updates::Multiple {
                updates,
                wallet: wallet
                    .bdk()
                    .public_descriptor(KeychainKind::External)
                    .descriptor_id(),
            },
            logging,
        ))
    }

    fn builder(network: BitcoinNetwork, config: KyotoConfig) -> Builder {
        let mut builder = Builder::new(network)
            .required_peers(config.required_peers)
            .add_peers(config.peers);
        if config.peers_only {
            builder = builder.whitelist_only();
        }
        builder
    }

    fn subscribed(idle: Idle, updates: Updates, logging: LoggingSubscribers) -> Self {
        KyotoSource {
            requester: None,
            watching: matches!(updates, Updates::Multiple { .. }),
            updates: Some(updates),
            finished: None,
            forwarder: None,
            warnings_rx: logging.warning_subscriber,
            warnings: Vec::new(),
            info_rx: logging.info_subscriber,
            progress: None,
            health: SyncHealth::Ok,
            idle: Some(idle),
        }
    }

    /// Starts the client on the current Tokio runtime. Panics outside one
    /// (as `tokio::spawn` does); calling it twice does nothing.
    pub fn start(&mut self) {
        self.requester = match self.idle.take() {
            Some(Idle::Single(client)) => Some(client.start().requester()),
            Some(Idle::Multiple(client)) => Some(client.start().requester()),
            None => return,
        };
        if let Some(updates) = self.updates.take() {
            let (tx, rx) = mpsc::channel(FINISHED_UPDATES_QUEUED);
            self.forwarder = Some(tokio::spawn(forward_updates(updates, tx)));
            self.finished = Some(rx);
        }
    }

    /// Whether this source watches swap contracts.
    pub fn is_watching(&self) -> bool {
        self.watching
    }

    fn drain_warnings(&mut self) {
        while let Ok(w) = self.warnings_rx.try_recv() {
            self.note(LightClientWarning::from_kyoto(&w));
        }
        while let Ok(info) = self.info_rx.try_recv() {
            if let Info::Progress(p) = info {
                self.progress = Some(SyncProgress {
                    header_height: p.chain_height(),
                    // Display only, never consensus: the client reports a
                    // fraction as f32.
                    filters_permille: (p.fraction_complete().clamp(0.0, 1.0) * 1000.0) as u16,
                });
            }
        }
    }

    /// The latest progress report, if any yet.
    pub fn progress(&mut self) -> Option<SyncProgress> {
        self.drain_warnings();
        self.progress
    }

    fn note(&mut self, warning: LightClientWarning) {
        if warning == LightClientWarning::FilterHeaderConflict {
            self.health = SyncHealth::PeersDisagree;
        }
        if self.warnings.len() < MAX_KEPT_WARNINGS {
            self.warnings.push(warning);
        }
    }

    /// Warnings the client raised since the last call, for the
    /// Advanced-mode log.
    pub fn take_warnings(&mut self) -> Vec<LightClientWarning> {
        self.drain_warnings();
        std::mem::take(&mut self.warnings)
    }

    /// Offers `tx` to peers again without waiting for one to take it (a
    /// payment of ours not yet in a block, after a restart: bip157 keeps it
    /// queued until a peer asks for it). Call inside the client's runtime.
    pub fn offer(&self, tx: &Transaction) {
        if let Some(requester) = self.requester.clone() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = requester.submit_package(tx).await;
            });
        }
    }

    /// Stops the client.
    pub fn shutdown(&self) {
        if let Some(requester) = &self.requester {
            // Already stopped is fine: there is nothing left to stop.
            let _ = requester.shutdown();
        }
    }
}

impl Drop for KyotoSource {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.abort();
        }
    }
}

impl ChainSource for KyotoSource {
    async fn next_update(&mut self) -> Result<Update, SyncError> {
        // Dropping the watched contracts' updates would hide a claim or a
        // refund from the swap: refuse instead.
        if self.is_watching() {
            return Err(SyncError::Watching);
        }
        Ok(self.next_chain_update().await?.wallet)
    }

    async fn next_chain_update(&mut self) -> Result<ChainUpdate, SyncError> {
        // Before `start` nothing feeds the queue, and waiting would hang.
        let finished = self.finished.as_mut().ok_or(SyncError::NotStarted)?;
        // Cancel-safe (B-2): dropping this wait loses nothing.
        let update = finished.recv().await.unwrap_or(Err(SyncError::Stopped));
        // Read the warnings raised during this sync before the caller asks
        // for `health`.
        self.drain_warnings();
        update
    }

    async fn broadcast(&mut self, tx: &Transaction) -> Result<(), SyncError> {
        let requester = self.requester.as_ref().ok_or(SyncError::NotStarted)?;
        requester
            .submit_package(tx.clone())
            .await
            .map(|_| ())
            .map_err(|_| SyncError::Broadcast)
    }

    fn health(&self) -> SyncHealth {
        self.health
    }

    /// Bitcoin only: it checks headers with Bitcoin's proof of work.
    fn coin(&self) -> Coin {
        Coin::Bitcoin
    }
}

impl FeeSource for KyotoSource {
    async fn recent_block_fee_rates(&mut self, n: usize) -> Result<Vec<FeeRate>, SyncError> {
        let requester = self.requester.as_ref().ok_or(SyncError::NotStarted)?;
        let tip = requester
            .chain_tip()
            .await
            .map_err(|_| SyncError::Stopped)?;
        let mut rates = Vec::new();
        let n = u32::try_from(n.min(FEE_ESTIMATE_BLOCKS)).unwrap_or(0);
        for back in 0..n {
            let Some(height) = tip.height.checked_sub(back) else {
                break;
            };
            let header = match requester.get_header(height).await {
                Ok(Some(h)) => h,
                Ok(None) => continue,
                Err(_) => return Err(SyncError::Stopped),
            };
            // bip157 fetches the whole block and computes (coinbase -
            // subsidy) / weight. The block is checked against its header,
            // which carries proof of work on mainnet, so a peer cannot
            // invent its fees cheaply. A block that does not come in time
            // is left out.
            let rate = tokio::time::timeout(
                FEE_BLOCK_TIMEOUT,
                requester.average_fee_rate(header.header.block_hash()),
            )
            .await;
            if let Ok(Ok(rate)) = rate {
                rates.push(rate);
            }
        }
        Ok(rates)
    }

    async fn min_relay_fee_rate(&mut self) -> Result<Option<FeeRate>, SyncError> {
        let requester = self.requester.as_ref().ok_or(SyncError::NotStarted)?;
        requester
            .broadcast_min_feerate()
            .await
            .map(Some)
            .map_err(|_| SyncError::Stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fee::{HighFee, MIN_FEE_RATE};
    use crate::wallet::tests::{payment_to, regtest_wallet, seed, update};
    use bitcoin::hashes::Hash;
    use bitcoin::{Amount, FeeRate, ScriptBuf};
    use std::collections::VecDeque;

    /// A source fed by the test: no network.
    #[derive(Default)]
    struct FakeSource {
        updates: VecDeque<Update>,
        sent: Vec<Transaction>,
        refuse_broadcast: bool,
        health: SyncHealth,
    }

    impl ChainSource for FakeSource {
        async fn next_update(&mut self) -> Result<Update, SyncError> {
            self.updates.pop_front().ok_or(SyncError::Stopped)
        }

        async fn broadcast(&mut self, tx: &Transaction) -> Result<(), SyncError> {
            if self.refuse_broadcast {
                return Err(SyncError::Broadcast);
            }
            self.sent.push(tx.clone());
            Ok(())
        }

        fn health(&self) -> SyncHealth {
            self.health
        }

        fn coin(&self) -> Coin {
            Coin::Bitcoin
        }
    }

    fn run<F: Future>(f: F) -> F::Output {
        bdk_kyoto::bip157::tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn localhost() -> Vec<TrustedPeer> {
        vec![TrustedPeer::from_ip(std::net::Ipv4Addr::LOCALHOST)]
    }

    fn own_node(start: StartFrom) -> KyotoConfig {
        KyotoConfig {
            start,
            peers: localhost(),
            peers_only: true,
            required_peers: 1,
        }
    }

    #[test]
    fn sync_applies_updates_and_broadcast_records_the_payment() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let pay = payment_to(a.script_pubkey(), Amount::from_sat(80_000), 1);
        let mut source = FakeSource::default();
        source
            .updates
            .push_back(update(&wallet, 4, vec![pay], vec![]));

        assert_eq!(
            run(sync_once(&mut wallet, &mut source)).unwrap(),
            SyncHealth::Ok
        );
        assert_eq!(wallet.balance().spendable, Amount::from_sat(80_000));
        assert_eq!(wallet.tip_height(), 4);
        // The source has nothing more: the error is typed, the wallet kept.
        assert!(matches!(
            run(sync_once(&mut wallet, &mut source)),
            Err(SyncError::Stopped)
        ));

        let to = wallet.receive_address().unwrap().to_string();
        let send = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                FeeRate::from_sat_per_vb_u32(1),
                HighFee::Refuse,
            )
            .unwrap();

        // A refused broadcast leaves the wallet unchanged.
        source.refuse_broadcast = true;
        assert!(run(broadcast(&mut wallet, &mut source, send.tx.clone(), 5)).is_err());
        assert_eq!(wallet.balance().spendable, Amount::from_sat(80_000));

        source.refuse_broadcast = false;
        run(broadcast(&mut wallet, &mut source, send.tx.clone(), 5)).unwrap();
        assert_eq!(source.sent, vec![send.tx]);
        assert_eq!(wallet.balance().spendable, Amount::ZERO);

        // A source whose peers disagreed says so with its update.
        source.health = SyncHealth::PeersDisagree;
        source.updates.push_back(update(&wallet, 5, vec![], vec![]));
        assert_eq!(
            run(sync_once(&mut wallet, &mut source)).unwrap(),
            SyncHealth::PeersDisagree
        );
    }

    /// A Bitcoin source never applies an update to, or broadcasts for, a
    /// Litecoin wallet (review, L2): refused before anything happens.
    #[test]
    fn a_source_refuses_a_wallet_of_another_coin() {
        let mut ltc = BtcWallet::open_in_memory(&crate::wallet::tests::ltc_account(
            keystead_consensus::Network::Regtest,
        ))
        .unwrap();
        let mut source = FakeSource::default();
        source.updates.push_back(update(&ltc, 4, vec![], vec![]));
        assert!(matches!(
            run(sync_once(&mut ltc, &mut source)),
            Err(SyncError::WrongCoin)
        ));
        assert_eq!(source.updates.len(), 1, "nothing was taken");
        let tx = payment_to(ScriptBuf::new(), Amount::from_sat(1), 1);
        assert!(matches!(
            run(broadcast(&mut ltc, &mut source, tx, 5)),
            Err(SyncError::WrongCoin)
        ));
        assert!(source.sent.is_empty());
        let mut watch = HtlcWatchList::new(ltc.network());
        let mut watching = FakeWatchingSource::default();
        assert!(matches!(
            run(sync_once_watching(&mut ltc, &mut watch, &mut watching)),
            Err(SyncError::WrongCoin)
        ));
    }

    /// A source that also watches contracts, fed by the test.
    #[derive(Default)]
    struct FakeWatchingSource {
        updates: VecDeque<ChainUpdate>,
        block_rates: Vec<FeeRate>,
        min_relay: Option<FeeRate>,
    }

    impl ChainSource for FakeWatchingSource {
        async fn next_update(&mut self) -> Result<Update, SyncError> {
            Err(SyncError::Watching)
        }

        async fn next_chain_update(&mut self) -> Result<ChainUpdate, SyncError> {
            self.updates.pop_front().ok_or(SyncError::Stopped)
        }

        async fn broadcast(&mut self, _: &Transaction) -> Result<(), SyncError> {
            Ok(())
        }

        fn health(&self) -> SyncHealth {
            SyncHealth::Ok
        }

        fn coin(&self) -> Coin {
            Coin::Bitcoin
        }
    }

    impl FeeSource for FakeWatchingSource {
        async fn recent_block_fee_rates(&mut self, n: usize) -> Result<Vec<FeeRate>, SyncError> {
            // Returns everything it has, even past `n`, to check the
            // estimate does not use more than six.
            let _ = n;
            Ok(self.block_rates.clone())
        }

        async fn min_relay_fee_rate(&mut self) -> Result<Option<FeeRate>, SyncError> {
            Ok(self.min_relay)
        }
    }

    #[test]
    fn a_source_without_watches_gives_the_wallet_update_alone() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let pay = payment_to(a.script_pubkey(), Amount::from_sat(80_000), 1);
        let mut source = FakeSource::default();
        source
            .updates
            .push_back(update(&wallet, 4, vec![pay], vec![]));
        let mut watch = HtlcWatchList::new(BitcoinNetwork::Regtest);
        // The trait's default: a plain source works with the watching sync.
        assert_eq!(
            run(sync_once_watching(&mut wallet, &mut watch, &mut source)).unwrap(),
            SyncHealth::Ok
        );
        assert_eq!(wallet.balance().spendable, Amount::from_sat(80_000));
    }

    #[test]
    fn a_watching_sync_applies_the_contracts_updates() {
        use crate::watch::tests::{claim_of, funding_tx, genesis, htlc, watch_update, VALUE};
        let mut wallet = regtest_wallet();
        let ours = htlc(1_000);
        let theirs = htlc(2_000);
        let mut watch = HtlcWatchList::new(BitcoinNetwork::Regtest);
        watch.watch(ours.clone(), genesis()).unwrap();
        watch.watch(theirs.clone(), genesis()).unwrap();

        let funding = funding_tx(&theirs, VALUE, 7);
        let claim = claim_of(&theirs, &theirs.funding_in(&funding, VALUE).unwrap());
        let w = watch.get(&theirs).unwrap();
        let mut source = FakeWatchingSource::default();
        source.updates.push_back(ChainUpdate {
            wallet: update(&wallet, 5, vec![], vec![]),
            watched: vec![
                (
                    w.id(),
                    watch_update(w, 5, vec![(funding.clone(), 2), (claim.clone(), 4)]),
                ),
                // An update for a contract no longer watched is ignored.
                (DescriptorId::from_byte_array([9; 32]), Update::default()),
            ],
        });
        assert_eq!(
            run(sync_once_watching(&mut wallet, &mut watch, &mut source)).unwrap(),
            SyncHealth::Ok
        );
        assert_eq!(wallet.tip_height(), 5);
        let w = watch.get(&theirs).unwrap();
        assert_eq!(w.funding(VALUE).unwrap().unwrap().height, Some(2));
        assert_eq!(w.secret().unwrap().expose(), &crate::watch::tests::SECRET);
        assert_eq!(watch.get(&ours).unwrap().funding(VALUE), Ok(None));
        // A watching source refuses the plain call instead of dropping the
        // contracts' updates.
        assert!(matches!(
            run(sync_once(&mut wallet, &mut source)),
            Err(SyncError::Watching)
        ));
    }

    #[test]
    fn the_fee_estimate_uses_six_blocks_and_the_relay_floor() {
        let vb = FeeRate::from_sat_per_vb_u32;
        let mut source = FakeWatchingSource {
            block_rates: vec![vb(5), vb(1), vb(9), vb(3), vb(7), vb(2), vb(900), vb(900)],
            ..Default::default()
        };
        assert_eq!(
            run(estimate_fee(&mut source)).unwrap(),
            FeeEstimate {
                rate: vb(5),
                blocks: 6
            }
        );
        source.min_relay = Some(vb(6));
        assert_eq!(run(estimate_fee(&mut source)).unwrap().rate, vb(6));
        // A hostile 1,000 sat/vB feefilter counts only up to twice the
        // median (5 sat/vB here).
        source.min_relay = Some(vb(1_000));
        assert_eq!(run(estimate_fee(&mut source)).unwrap().rate, vb(10));
        // No blocks: the documented fallback, flagged by `blocks: 0`, with
        // the relay rate counted up to 5 sat/vB.
        source.min_relay = Some(vb(6));
        source.block_rates.clear();
        assert_eq!(
            run(estimate_fee(&mut source)).unwrap(),
            FeeEstimate {
                rate: vb(5),
                blocks: 0
            }
        );
        source.min_relay = None;
        assert_eq!(run(estimate_fee(&mut source)).unwrap().rate, MIN_FEE_RATE);
    }

    #[test]
    fn a_watching_kyoto_source_builds_without_connecting() {
        use crate::watch::tests::{genesis, htlc};
        let wallet = regtest_wallet();
        let mut watch = HtlcWatchList::new(BitcoinNetwork::Regtest);
        // Nothing watched: the plain single-wallet client.
        let source =
            KyotoSource::new_watching(&wallet, &watch, own_node(StartFrom::Restore)).unwrap();
        assert!(!source.is_watching());

        watch.watch(htlc(1_000), genesis()).unwrap();
        // Several wallets sync only from where each stopped.
        for start in [StartFrom::JustCreated, StartFrom::Restore] {
            assert!(matches!(
                KyotoSource::new_watching(&wallet, &watch, own_node(start)),
                Err(SyncError::WatchNeedsSyncedWallet)
            ));
        }
        let mut source =
            KyotoSource::new_watching(&wallet, &watch, own_node(StartFrom::LastSync)).unwrap();
        assert!(source.is_watching());
        assert!(matches!(
            run(source.next_update()),
            Err(SyncError::Watching)
        ));
        assert!(matches!(
            run(source.next_chain_update()),
            Err(SyncError::NotStarted)
        ));
        assert!(matches!(
            run(estimate_fee(&mut source)),
            Err(SyncError::NotStarted)
        ));
        // A watch list of another network is refused.
        let mut signet = HtlcWatchList::new(BitcoinNetwork::Signet);
        let genesis = bdk_wallet::chain::CheckPoint::new(bdk_wallet::chain::BlockId {
            height: 0,
            hash: bitcoin::constants::genesis_block(BitcoinNetwork::Signet).block_hash(),
        });
        let contract =
            crate::htlc::Htlc::new(*htlc(1_000).params(), BitcoinNetwork::Signet).unwrap();
        signet.watch(contract, genesis).unwrap();
        assert!(matches!(
            KyotoSource::new_watching(&wallet, &signet, own_node(StartFrom::LastSync)),
            Err(SyncError::Watch(WatchError::WrongNetwork))
        ));
    }

    #[test]
    fn start_is_restore_unless_known_new_or_synced_before() {
        let mut wallet = regtest_wallet();
        assert_eq!(StartFrom::choose(&wallet, true), StartFrom::JustCreated);
        assert_eq!(StartFrom::choose(&wallet, false), StartFrom::Restore);
        let up = update(&wallet, 3, vec![], vec![]);
        wallet.apply_update(up).unwrap();
        assert_eq!(StartFrom::choose(&wallet, true), StartFrom::LastSync);
        assert_eq!(StartFrom::choose(&wallet, false), StartFrom::LastSync);
    }

    #[test]
    fn restore_starts_at_segwit_on_mainnet_and_genesis_elsewhere() {
        let main = restore_checkpoint(BitcoinNetwork::Bitcoin);
        assert_eq!(main.height, 481_823);
        // The same block bip157 ships as its segwit checkpoint.
        assert_eq!(main, HashCheckpoint::segwit_activation());
        for network in [
            BitcoinNetwork::Signet,
            BitcoinNetwork::Regtest,
            BitcoinNetwork::Testnet,
        ] {
            let cp = restore_checkpoint(network);
            assert_eq!(cp.height, 0);
            assert_eq!(
                cp.hash,
                bitcoin::constants::genesis_block(network).block_hash()
            );
        }
        // A restore from a named block never starts below the floor.
        let early = BlockHash::from_str(MAINNET_SEGWIT_HASH).unwrap();
        assert_eq!(restore_from(BitcoinNetwork::Bitcoin, 400_000, early), main);
        assert_eq!(restore_from(BitcoinNetwork::Bitcoin, 481_823, early), main);
        // The first block after the floor is taken as asked.
        let first = restore_from(BitcoinNetwork::Bitcoin, 481_824, early);
        assert_eq!((first.height, first.hash), (481_824, early));
        let later = restore_from(BitcoinNetwork::Bitcoin, 900_000, early);
        assert_eq!((later.height, later.hash), (900_000, early));
        let signet = restore_from(BitcoinNetwork::Signet, 5, early);
        assert_eq!((signet.height, signet.hash), (5, early));
        // Every restore scans at least as many scripts as the wallet's own
        // lookahead.
        let wallet = regtest_wallet();
        assert!(RECOVERY_SCRIPTS >= wallet.bdk().spk_index().lookahead());
    }

    #[test]
    fn peer_settings_are_checked() {
        let wallet = regtest_wallet();
        // Only listed peers, but none listed.
        let mut c = KyotoConfig::for_network(BitcoinNetwork::Regtest, StartFrom::JustCreated);
        c.peers_only = true;
        assert!(matches!(
            KyotoSource::new(&wallet, c),
            Err(SyncError::NoPeers)
        ));

        // Mainnet defaults to three peers and refuses fewer strangers, but
        // trusts the user's own node alone.
        let main = KyotoConfig::for_network(BitcoinNetwork::Bitcoin, StartFrom::LastSync);
        assert_eq!(main.required_peers, 3);
        assert!(main.check(BitcoinNetwork::Bitcoin).is_ok());
        let two = KyotoConfig {
            required_peers: 2,
            ..main.clone()
        };
        assert!(matches!(
            two.check(BitcoinNetwork::Bitcoin),
            Err(SyncError::TooFewPeers {
                asked: 2,
                minimum: 3
            })
        ));
        assert!(own_node(StartFrom::LastSync)
            .check(BitcoinNetwork::Bitcoin)
            .is_ok());
        assert_eq!(
            KyotoConfig::for_network(BitcoinNetwork::Signet, StartFrom::Restore).required_peers,
            2
        );
    }

    #[test]
    fn warnings_carry_no_peer_text_and_a_conflict_marks_the_sync() {
        let wallet = regtest_wallet();
        let mut source = KyotoSource::new(&wallet, own_node(StartFrom::JustCreated)).unwrap();
        let conflict = Warning::UnexpectedSyncError {
            warning: FILTER_CONFLICT_TEXT.into(),
        };
        let hostile = Warning::UnexpectedSyncError {
            warning: "\u{202e}evil <b>text</b>\n".into(),
        };
        assert_eq!(
            LightClientWarning::from_kyoto(&hostile),
            LightClientWarning::PeerMisbehaved
        );
        assert_eq!(source.health(), SyncHealth::Ok);
        source.note(LightClientWarning::from_kyoto(&hostile));
        assert_eq!(source.health(), SyncHealth::Ok);
        source.note(LightClientWarning::from_kyoto(&conflict));
        assert_eq!(source.health(), SyncHealth::PeersDisagree);
        assert_eq!(
            source.take_warnings(),
            vec![
                LightClientWarning::PeerMisbehaved,
                LightClientWarning::FilterHeaderConflict
            ]
        );
        // Taken once; the health stays.
        assert!(source.take_warnings().is_empty());
        assert_eq!(source.health(), SyncHealth::PeersDisagree);
        assert_eq!(
            LightClientWarning::from_kyoto(&Warning::NeedConnections {
                connected: 1,
                required: 3
            }),
            LightClientWarning::NeedPeers {
                connected: 1,
                required: 3
            }
        );
        // The kept list is bounded.
        for _ in 0..MAX_KEPT_WARNINGS + 10 {
            source.note(LightClientWarning::PeerTimedOut);
        }
        assert_eq!(source.take_warnings().len(), MAX_KEPT_WARNINGS);
    }

    #[test]
    fn kyoto_source_builds_without_connecting() {
        // `new` only prepares the client; nothing runs until `start`, which
        // this test never calls.
        let wallet = regtest_wallet();
        for start in [
            StartFrom::JustCreated,
            StartFrom::LastSync,
            StartFrom::Restore,
            StartFrom::RestoreFrom {
                height: 0,
                hash: BlockHash::all_zeros(),
            },
        ] {
            let mut source = KyotoSource::new(&wallet, own_node(start)).unwrap();
            assert!(format!("{source:?}").contains("started: false"));
            // Before `start`, asking for an update fails at once instead of
            // waiting forever on a client that is not running.
            assert!(matches!(
                run(source.next_update()),
                Err(SyncError::NotStarted)
            ));
            let tx = payment_to(Default::default(), Amount::from_sat(1), 9);
            assert!(matches!(
                run(source.broadcast(&tx)),
                Err(SyncError::NotStarted)
            ));
            assert!(source.take_warnings().is_empty());
        }
    }

    /// The B-2 fix's contract, with no network: a source slower than every
    /// wait. Waits cut off at 10 ms still receive every update, in order;
    /// the queue holds the producer rather than drop one; an error ends the
    /// task, and later waits are told it stopped.
    #[test]
    fn cut_off_waits_lose_no_update() {
        struct Slow {
            sent: u32,
            stop_after: u32,
        }
        impl NextUpdate for Slow {
            async fn next(&mut self) -> Result<ChainUpdate, SyncError> {
                tokio::time::sleep(Duration::from_millis(25)).await;
                if self.sent == self.stop_after {
                    return Err(SyncError::Stopped);
                }
                self.sent += 1;
                // The count rides in the update: `last_active_indices`.
                let mut update = ChainUpdate::default();
                update
                    .wallet
                    .last_active_indices
                    .insert(KeychainKind::External, self.sent);
                Ok(update)
            }
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = mpsc::channel(FINISHED_UPDATES_QUEUED);
            let task = tokio::spawn(forward_updates(
                Slow {
                    sent: 0,
                    stop_after: 12,
                },
                tx,
            ));
            let mut got = Vec::new();
            let mut cut = 0;
            while got.len() < 12 {
                match tokio::time::timeout(Duration::from_millis(10), rx.recv()).await {
                    Ok(Some(Ok(u))) => {
                        got.push(u.wallet.last_active_indices[&KeychainKind::External])
                    }
                    Ok(other) => panic!("{other:?}"),
                    Err(_) => cut += 1,
                }
                // Now and then let the queue fill: the producer must wait.
                if got.len() == 3 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            assert!(cut > 0, "the waits were cut off");
            assert_eq!(got, (1..=12).collect::<Vec<_>>(), "all, in order");
            assert!(matches!(rx.recv().await, Some(Err(SyncError::Stopped))));
            assert!(rx.recv().await.is_none(), "the task ended");
            task.await.unwrap();

            // Dropped while the producer waits on a full queue: no hang.
            let (tx, rx) = mpsc::channel(1);
            let task = tokio::spawn(forward_updates(
                Slow {
                    sent: 0,
                    stop_after: u32::MAX,
                },
                tx,
            ));
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(rx);
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the task ends once its caller is gone")
                .unwrap();
        });
    }
}
