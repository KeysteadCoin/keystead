//! Watching swap contracts on Bitcoin (ADR 0090 #4).
//!
//! A swap needs to see two HTLC addresses funded and spent: our own lock
//! (to refund it, or to learn the counterparty claimed it) and the
//! counterparty's lock (to check its funding, and to claim it). Neither is
//! an address of the BIP84 wallet, so its filters would never match them.
//!
//! Each watched contract gets its own watch-only BDK wallet over the single
//! descriptor [`Htlc::descriptor`]. bdk_kyoto syncs several BDK wallets with
//! one light client (`BuilderExt::build_with_wallets`): the filters are
//! checked against every wallet's scripts, and each wallet gets its own
//! update. So the swap watcher uses the same peers, the same filter-header
//! checks and the same health status as the wallet. See
//! `KyotoSource::new_watching` for how a source is built with this list.
//!
//! **Kept in memory only.** A watch wallet holds nothing that is not on the
//! chain or in the swap records: on start the app rebuilds the list from
//! its (encrypted) swap records, each starting at the block before the swap
//! was set up, and the light client rescans from the earliest of them.
//! Swaps last hours or days, so that rescan is short, and nothing new must
//! be persisted or encrypted.
//!
//! **What a watch can see.** Compact-filter sync learns only of transactions
//! in blocks: a counterparty's claim (and its secret) is seen once it is
//! mined, not while it waits in mempools. The swap's deadlines must leave
//! room for that. Transactions this wallet broadcasts itself can be
//! recorded at once ([`HtlcWatchList::record_broadcast`]).
//!
//! **Where a watch starts.** A watch must start at or before the block that
//! holds the contract's funding: a spend is matched only against funding
//! outputs the watch wallet has already seen.

use std::collections::BTreeMap;
use std::sync::Arc;

use bdk_wallet::chain::{ChainPosition, CheckPoint, DescriptorExt, DescriptorId};
use bdk_wallet::{KeychainKind, Update, Wallet};
use bitcoin::{Amount, BlockHash, Network as BitcoinNetwork, ScriptBuf, Transaction};

use crate::htlc::{Htlc, HtlcError, HtlcFunding, HtlcSecret};
use crate::wallet::BtcWallet;

/// Most contracts watched at once. A user has a handful of swaps open at a
/// time; the bound keeps a bug or a hostile swap partner from growing the
/// light client's script set without limit.
pub const MAX_WATCHED_HTLCS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("this contract is for another Bitcoin network")]
    WrongNetwork,
    #[error("at most {MAX_WATCHED_HTLCS} swap contracts can be watched at once")]
    TooMany,
    #[error("the contract could not be watched")]
    Descriptor,
    #[error("the start block is not on this network's chain")]
    BadStart,
    #[error("the update does not connect to the watched contract's chain")]
    Update(#[from] bdk_wallet::chain::local_chain::CannotConnectError),
}

/// A funding of a watched contract, with where it was seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedFunding {
    pub funding: HtlcFunding,
    /// The height of the block holding it; `None` when not confirmed: a
    /// transaction recorded with [`HtlcWatchList::record_broadcast`], or
    /// one whose block a reorg took away. The swap counts only confirmed
    /// fundings, to its agreed depth.
    pub height: Option<u32>,
}

/// A transaction spending a watched contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedSpend {
    pub tx: Arc<Transaction>,
    /// As in [`WatchedFunding::height`].
    pub height: Option<u32>,
}

/// One watched contract: the contract and its watch-only wallet.
#[derive(Debug)]
pub struct WatchedHtlc {
    htlc: Htlc,
    wallet: Wallet,
    id: DescriptorId,
}

fn height_of(position: &ChainPosition<bdk_wallet::chain::ConfirmationBlockTime>) -> Option<u32> {
    match position {
        ChainPosition::Confirmed { anchor, .. } => Some(anchor.block_id.height),
        ChainPosition::Unconfirmed { .. } => None,
    }
}

/// Confirmed before unconfirmed, then lower heights first.
fn order_key(height: Option<u32>) -> (bool, u32) {
    (height.is_none(), height.unwrap_or(0))
}

impl WatchedHtlc {
    fn new(
        htlc: Htlc,
        network: BitcoinNetwork,
        genesis: BlockHash,
        start: CheckPoint,
    ) -> Result<Self, WatchError> {
        let mut wallet = Wallet::create_single(htlc.descriptor())
            .network(network)
            .genesis_hash(genesis)
            .create_wallet_no_persist()
            .map_err(|_| WatchError::Descriptor)?;
        // Must describe exactly this contract, or the filters would watch
        // something else.
        if wallet
            .peek_address(KeychainKind::External, 0)
            .script_pubkey()
            != htlc.script_pubkey()
        {
            return Err(WatchError::Descriptor);
        }
        // Start from `start` rather than genesis, so the light client does
        // not rescan the whole chain for it. The block list runs back to
        // genesis, so it connects only on the same network.
        wallet
            .apply_update(Update {
                chain: Some(start),
                ..Default::default()
            })
            .map_err(|_| WatchError::BadStart)?;
        let id = wallet
            .public_descriptor(KeychainKind::External)
            .descriptor_id();
        Ok(WatchedHtlc { htlc, wallet, id })
    }

    pub fn htlc(&self) -> &Htlc {
        &self.htlc
    }

    /// The key bdk_kyoto gives this contract's updates.
    pub fn id(&self) -> DescriptorId {
        self.id
    }

    /// The watch-only wallet, for the sync module.
    pub(crate) fn bdk(&self) -> &Wallet {
        &self.wallet
    }

    /// Height of the best block this watch has seen.
    pub fn tip_height(&self) -> u32 {
        self.wallet.latest_checkpoint().height()
    }

    /// The funding of this contract with exactly `expected`, as
    /// [`Htlc::funding_in`] checks it, from the earliest transaction that
    /// has one. `Ok(None)`: nothing has paid the contract yet. `Err`: only
    /// wrong fundings were seen (the error of the earliest), which the swap
    /// must treat as not funded.
    pub fn funding(&self, expected: Amount) -> Result<Option<WatchedFunding>, HtlcError> {
        let script = self.htlc.script_pubkey();
        let mut found: Option<WatchedFunding> = None;
        let mut wrong: Option<(Option<u32>, HtlcError)> = None;
        for wtx in self.wallet.transactions() {
            let tx = &wtx.tx_node.tx;
            if !tx.output.iter().any(|o| o.script_pubkey == script) {
                continue;
            }
            let height = height_of(&wtx.chain_position);
            match self.htlc.funding_in(tx, expected) {
                Ok(funding) => {
                    if found
                        .as_ref()
                        .is_none_or(|f| order_key(height) < order_key(f.height))
                    {
                        found = Some(WatchedFunding { funding, height });
                    }
                }
                Err(e) => {
                    if wrong
                        .as_ref()
                        .is_none_or(|(h, _)| order_key(height) < order_key(*h))
                    {
                        wrong = Some((height, e));
                    }
                }
            }
        }
        match (found, wrong) {
            (Some(f), _) => Ok(Some(f)),
            (None, Some((_, e))) => Err(e),
            (None, None) => Ok(None),
        }
    }

    /// Every transaction that spends an output paying this contract, the
    /// earliest first. Usually one: the claim or the refund.
    pub fn spends(&self) -> Vec<WatchedSpend> {
        let script = self.htlc.script_pubkey();
        let graph = self.wallet.tx_graph();
        let mut spends: Vec<WatchedSpend> = self
            .wallet
            .transactions()
            .filter(|wtx| {
                wtx.tx_node.tx.input.iter().any(|input| {
                    graph
                        .get_txout(input.previous_output)
                        .is_some_and(|out| out.script_pubkey == script)
                })
            })
            .map(|wtx| WatchedSpend {
                tx: wtx.tx_node.tx.clone(),
                height: height_of(&wtx.chain_position),
            })
            .collect();
        spends.sort_by_key(|s| order_key(s.height));
        spends
    }

    /// The swap secret, if a spend of this contract revealed it (a claim
    /// did; a refund does not).
    pub fn secret(&self) -> Option<HtlcSecret> {
        self.spends()
            .iter()
            .find_map(|s| self.htlc.extract_secret(&s.tx))
    }
}

/// The contracts the light client watches besides the wallet.
#[derive(Debug)]
pub struct HtlcWatchList {
    network: BitcoinNetwork,
    /// The first block of the chain watched: Bitcoin's for `network`, or
    /// Litecoin's for a Litecoin wallet's list ([`Self::for_wallet`]), so a
    /// watch starts only from a block of that chain.
    genesis: BlockHash,
    watched: BTreeMap<ScriptBuf, WatchedHtlc>,
}

impl HtlcWatchList {
    /// A list for Bitcoin's `network`.
    pub fn new(network: BitcoinNetwork) -> Self {
        HtlcWatchList {
            network,
            genesis: bitcoin::constants::genesis_block(network).block_hash(),
            watched: BTreeMap::new(),
        }
    }

    /// A list for the chain `wallet` follows: its network and its genesis
    /// (a Litecoin wallet runs on Bitcoin's network type inside BDK, but is
    /// anchored to Litecoin's genesis).
    pub fn for_wallet(wallet: &BtcWallet) -> Self {
        HtlcWatchList {
            network: wallet.network(),
            genesis: wallet.checkpoint_at_or_below(0).hash(),
            watched: BTreeMap::new(),
        }
    }

    pub fn network(&self) -> BitcoinNetwork {
        self.network
    }

    /// The first block of the chain watched.
    pub fn genesis(&self) -> BlockHash {
        self.genesis
    }

    pub fn is_empty(&self) -> bool {
        self.watched.is_empty()
    }

    pub fn len(&self) -> usize {
        self.watched.len()
    }

    /// Starts watching `htlc` from `start` (see the module notes: at or
    /// before its funding's block; `BtcWallet::checkpoint_at_or_below`
    /// gives one). Watching a contract already watched changes nothing.
    ///
    /// The light client must be rebuilt (`KyotoSource::new_watching`) for
    /// the change to take effect: bdk_kyoto fixes its set of wallets when
    /// it is built.
    pub fn watch(&mut self, htlc: Htlc, start: CheckPoint) -> Result<(), WatchError> {
        let script = htlc.script_pubkey();
        if htlc.network() != self.network {
            return Err(WatchError::WrongNetwork);
        }
        if self.watched.contains_key(&script) {
            return Ok(());
        }
        if self.watched.len() >= MAX_WATCHED_HTLCS {
            return Err(WatchError::TooMany);
        }
        let watched = WatchedHtlc::new(htlc, self.network, self.genesis, start)?;
        self.watched.insert(script, watched);
        Ok(())
    }

    /// Stops watching `htlc` (a finished swap). Whether it was watched.
    /// Takes effect in the light client when it is next rebuilt; until
    /// then its updates are ignored.
    pub fn unwatch(&mut self, htlc: &Htlc) -> bool {
        self.watched.remove(&htlc.script_pubkey()).is_some()
    }

    pub fn get(&self, htlc: &Htlc) -> Option<&WatchedHtlc> {
        self.watched.get(&htlc.script_pubkey())
    }

    pub fn iter(&self) -> impl Iterator<Item = &WatchedHtlc> {
        self.watched.values()
    }

    /// Applies one contract's update from the light client. An update for
    /// a contract no longer watched is ignored.
    pub fn apply_update(&mut self, id: DescriptorId, update: Update) -> Result<(), WatchError> {
        if let Some(w) = self.watched.values_mut().find(|w| w.id == id) {
            w.wallet.apply_update(update)?;
        }
        Ok(())
    }

    /// Records a transaction this wallet broadcast (a lock, claim or
    /// refund) with every watched contract it funds or spends, so it shows
    /// before it is mined.
    pub fn record_broadcast(&mut self, tx: &Transaction, seen_at: u64) {
        for w in self.watched.values_mut() {
            // BDK keeps it only where it is relevant (pays or spends the
            // contract).
            w.wallet.apply_unconfirmed_txs([(tx.clone(), seen_at)]);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fee::HighFee;
    use crate::htlc::{HtlcKey, HtlcParams, HtlcTimelock};
    use crate::wallet::tests::{block, regtest_wallet};
    use bdk_wallet::chain::{BlockId, ConfirmationBlockTime, TxUpdate};
    use bitcoin::hashes::Hash;
    use bitcoin::{absolute, transaction, Address, FeeRate, OutPoint, TxIn, TxOut, Txid};

    pub(crate) const SECRET: [u8; 32] = [0x5e; 32];
    pub(crate) const CLAIM: [u8; 32] = [0x11; 32];
    pub(crate) const REFUND: [u8; 32] = [0x22; 32];
    pub(crate) const VALUE: Amount = Amount::from_sat(100_000);

    pub(crate) fn htlc(lock: u32) -> Htlc {
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        Htlc::new(
            HtlcParams {
                hash: secret.hash(),
                claim: HtlcKey::from_bytes(&CLAIM).unwrap().public_key(),
                refund: HtlcKey::from_bytes(&REFUND).unwrap().public_key(),
                timelock: HtlcTimelock::AfterHeight(lock),
            },
            BitcoinNetwork::Regtest,
        )
        .unwrap()
    }

    pub(crate) fn funding_tx(h: &Htlc, value: Amount, tag: u8) -> Transaction {
        Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([tag; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value,
                script_pubkey: h.script_pubkey(),
            }],
        }
    }

    fn destination() -> String {
        let key = bitcoin::PublicKey::new(HtlcKey::from_bytes(&[0x33; 32]).unwrap().public_key());
        Address::p2wpkh(&key.try_into().unwrap(), BitcoinNetwork::Regtest).to_string()
    }

    pub(crate) fn claim_of(h: &Htlc, funding: &HtlcFunding) -> Transaction {
        h.claim(
            funding,
            &destination(),
            FeeRate::from_sat_per_vb_u32(2),
            HighFee::Refuse,
            &HtlcSecret::from_slice(&SECRET).unwrap(),
            &HtlcKey::from_bytes(&CLAIM).unwrap(),
        )
        .unwrap()
    }

    /// An update for `w` that adds blocks up to `tip` and confirms each
    /// transaction at the given height, as the light client would send.
    pub(crate) fn watch_update(
        w: &WatchedHtlc,
        tip: u32,
        confirmed: Vec<(Transaction, u32)>,
    ) -> Update {
        let mut cp = w.bdk().latest_checkpoint();
        for h in 1..=tip {
            cp = cp.insert(block(h));
        }
        let mut tx_update = TxUpdate::default();
        for (tx, height) in confirmed {
            let anchor = ConfirmationBlockTime {
                block_id: block(height),
                confirmation_time: 1_700_000_000,
            };
            tx_update.anchors.insert((anchor, tx.compute_txid()));
            tx_update.txs.push(Arc::new(tx));
        }
        Update {
            tx_update,
            chain: Some(cp),
            ..Default::default()
        }
    }

    pub(crate) fn genesis() -> CheckPoint {
        regtest_wallet().checkpoint_at_or_below(0)
    }

    #[test]
    fn a_watched_contract_shows_its_funding_spend_and_secret() {
        let h = htlc(1_000);
        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        list.watch(h.clone(), genesis()).unwrap();
        // Watching again changes nothing.
        list.watch(h.clone(), genesis()).unwrap();
        assert_eq!(list.len(), 1);
        let w = list.get(&h).unwrap();
        assert_eq!(w.funding(VALUE), Ok(None));
        assert!(w.spends().is_empty());
        assert!(w.secret().is_none());

        // Funded in block 2.
        let funding = funding_tx(&h, VALUE, 1);
        let id = w.id();
        let up = watch_update(w, 3, vec![(funding.clone(), 2)]);
        list.apply_update(id, up).unwrap();
        let w = list.get(&h).unwrap();
        assert_eq!(w.tip_height(), 3);
        let seen = w.funding(VALUE).unwrap().unwrap();
        assert_eq!(seen.height, Some(2));
        assert_eq!(seen.funding, h.funding_in(&funding, VALUE).unwrap());
        // A different agreed amount does not match it.
        assert!(matches!(
            w.funding(Amount::from_sat(99_999)),
            Err(HtlcError::FundingMismatch { .. })
        ));
        assert!(w.secret().is_none());

        // Claimed in block 5: the spend is seen and the secret read back.
        let claim = claim_of(&h, &seen.funding);
        let up = watch_update(w, 6, vec![(claim.clone(), 5)]);
        list.apply_update(id, up).unwrap();
        let w = list.get(&h).unwrap();
        let spends = w.spends();
        assert_eq!(spends.len(), 1);
        assert_eq!(*spends[0].tx, claim);
        assert_eq!(spends[0].height, Some(5));
        assert_eq!(w.secret().unwrap().expose(), &SECRET);

        // Unwatched: gone, and its later updates are ignored.
        let stale = watch_update(w, 7, vec![]);
        assert!(list.unwatch(&h));
        assert!(!list.unwatch(&h));
        assert!(list.get(&h).is_none());
        list.apply_update(id, stale).unwrap();
    }

    #[test]
    fn a_reorg_takes_back_a_watched_funding() {
        let h = htlc(1_000);
        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        list.watch(h.clone(), genesis()).unwrap();
        let id = list.get(&h).unwrap().id();
        let up = watch_update(
            list.get(&h).unwrap(),
            2,
            vec![(funding_tx(&h, VALUE, 1), 1)],
        );
        list.apply_update(id, up).unwrap();
        assert!(list.get(&h).unwrap().funding(VALUE).unwrap().is_some());
        // A longer branch replaces blocks 1 and 2 without the funding.
        let mut cp = list.get(&h).unwrap().bdk().latest_checkpoint();
        for n in 1..=4u8 {
            cp = cp.insert(BlockId {
                height: u32::from(n),
                hash: bitcoin::BlockHash::from_byte_array([0xa0 + n; 32]),
            });
        }
        list.apply_update(
            id,
            Update {
                chain: Some(cp),
                ..Default::default()
            },
        )
        .unwrap();
        // Known, but no longer confirmed: the swap must not count it.
        let seen = list.get(&h).unwrap().funding(VALUE).unwrap().unwrap();
        assert_eq!(seen.height, None);
    }

    #[test]
    fn the_earliest_exact_funding_counts_and_wrong_ones_are_reported() {
        let h = htlc(1_000);
        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        list.watch(h.clone(), genesis()).unwrap();
        let id = list.get(&h).unwrap().id();
        // Only a short payment so far: reported as a mismatch.
        let short = funding_tx(&h, Amount::from_sat(90_000), 1);
        let up = watch_update(list.get(&h).unwrap(), 2, vec![(short, 1)]);
        list.apply_update(id, up).unwrap();
        assert_eq!(
            list.get(&h).unwrap().funding(VALUE),
            Err(HtlcError::FundingMismatch {
                expected: VALUE,
                found: Amount::from_sat(90_000)
            })
        );
        // Then two exact ones: the earlier block's counts.
        let later = funding_tx(&h, VALUE, 2);
        let earlier = funding_tx(&h, VALUE, 3);
        let up = watch_update(
            list.get(&h).unwrap(),
            6,
            vec![(later.clone(), 5), (earlier.clone(), 3)],
        );
        list.apply_update(id, up).unwrap();
        let seen = list.get(&h).unwrap().funding(VALUE).unwrap().unwrap();
        assert_eq!(seen.height, Some(3));
        assert_eq!(seen.funding.outpoint().txid, earlier.compute_txid());
    }

    #[test]
    fn our_own_broadcasts_show_before_they_are_mined() {
        let ours = htlc(1_000);
        let theirs = htlc(2_000);
        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        list.watch(ours.clone(), genesis()).unwrap();
        list.watch(theirs.clone(), genesis()).unwrap();
        let lock = funding_tx(&ours, VALUE, 1);
        list.record_broadcast(&lock, 1_000);
        let seen = list.get(&ours).unwrap().funding(VALUE).unwrap().unwrap();
        assert_eq!(seen.height, None);
        // Only the contract it pays keeps it.
        assert_eq!(list.get(&theirs).unwrap().funding(VALUE), Ok(None));
        assert_eq!(list.get(&theirs).unwrap().bdk().transactions().count(), 0);
    }

    #[test]
    fn watching_refuses_other_networks_and_too_many() {
        let mut list = HtlcWatchList::new(BitcoinNetwork::Signet);
        // A regtest contract on a signet list.
        assert!(matches!(
            list.watch(htlc(1_000), genesis()),
            Err(WatchError::WrongNetwork)
        ));
        // A start block from another network does not connect.
        let signet = Htlc::new(*htlc(1_000).params(), BitcoinNetwork::Signet).unwrap();
        assert!(matches!(
            list.watch(signet, genesis()),
            Err(WatchError::BadStart)
        ));

        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        for lock in 1..=MAX_WATCHED_HTLCS as u32 {
            list.watch(htlc(lock), genesis()).unwrap();
        }
        assert!(matches!(
            list.watch(htlc(100_000), genesis()),
            Err(WatchError::TooMany)
        ));
        // An already-watched contract is still fine at the limit.
        list.watch(htlc(1), genesis()).unwrap();
        assert_eq!(list.len(), MAX_WATCHED_HTLCS);
    }

    #[test]
    fn a_watch_can_start_at_a_later_block() {
        let mut wallet = regtest_wallet();
        let up = crate::wallet::tests::update(&wallet, 10, vec![], vec![]);
        wallet.apply_update(up).unwrap();
        let start = wallet.checkpoint_at_or_below(6);
        assert_eq!(start.height(), 6);
        assert_eq!(wallet.checkpoint_at_or_below(50).height(), 10);
        let h = htlc(1_000);
        let mut list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        list.watch(h.clone(), start).unwrap();
        assert_eq!(list.get(&h).unwrap().tip_height(), 6);
    }
}
