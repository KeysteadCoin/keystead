//! The BTC wallet: a BDK wallet over the BIP84 account, stored in SQLite.
//!
//! The wallet is watch-only on disk: BDK stores the public descriptors, the
//! transactions and the chain tip it has seen, never a private key. Sending
//! takes the recovery seed for that one call, derives the account key,
//! signs, and wipes the key before returning. Spending-safety rules (daily
//! limit, the 24-hour wait, scam warnings) live in wallet-core, which will
//! call [`BtcWallet::build_send`] only once those allow the payment.

use std::path::Path;
use std::sync::Arc;

use bdk_wallet::chain::{ChainPosition, CheckPoint};
use bdk_wallet::coin_selection::InsufficientFunds;
use bdk_wallet::error::{BuildFeeBumpError, CreateTxError};
use bdk_wallet::rusqlite::Connection;
use bdk_wallet::{
    CreateWithPersistError, KeychainKind, LoadError, LoadWithPersistError, PersistedWallet,
    SignOptions, Update, Wallet,
};
use bitcoin::script::{Instruction, PushBytesBuf};
use bitcoin::{
    Address, Amount, FeeRate, Network as BitcoinNetwork, OutPoint, Psbt, Script, ScriptBuf,
    Transaction, TxOut, Txid,
};
use keystead_consensus::Network;

use crate::address::{parse_address, AddressError};
use crate::fee::{check_fee, next_bump, HighFee, MAX_FEE_RATE, MIN_FEE_RATE};
use crate::keys::{AccountSigner, Bip84Account, KeyError, SEED_LEN};
use crate::litecoin::{ltc_address, parse_ltc_address, LitecoinAddressError, LitecoinNetwork};
use crate::network::{bitcoin_network, Coin};

#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    LitecoinAddress(#[from] LitecoinAddressError),
    /// A Bitcoin-only call on another coin's wallet: refused, so a `bc1`
    /// address can never be shown for coins of another chain.
    #[error("this is not a Bitcoin wallet")]
    NotBitcoin,
    /// A coin the payment would spend went back to too few confirmations
    /// (a block was undone) after it was reviewed.
    #[error("a payment this would spend is no longer confirmed deeply enough; review it again")]
    NotDeepEnough,
    #[error("the Bitcoin wallet file could not be read or written")]
    Store(#[from] bdk_wallet::rusqlite::Error),
    #[error("the Bitcoin wallet file could not be loaded")]
    Load(#[source] LoadWithPersistError<bdk_wallet::rusqlite::Error>),
    #[error("the Bitcoin wallet file could not be created")]
    Create(#[source] CreateWithPersistError<bdk_wallet::rusqlite::Error>),
    #[error("this Bitcoin wallet file belongs to another recovery phrase or network")]
    WrongWallet,
    #[error("these recovery words do not belong to this Bitcoin wallet")]
    WrongSeed,
    #[error("not enough spendable bitcoin: {needed} needed, {available} can be spent now")]
    InsufficientFunds { needed: Amount, available: Amount },
    #[error("the amount is too small to send on the Bitcoin network")]
    BelowDustLimit,
    #[error("the fee rate must be between 1 and 1000 sat/vB")]
    FeeRateOutOfRange,
    #[error("the fee of {fee} is more than {limit} allowed for this payment")]
    FeeTooHigh { fee: Amount, limit: Amount },
    #[error("could not build the Bitcoin transaction")]
    Build(#[source] CreateTxError),
    #[error("could not sign every input of the Bitcoin transaction")]
    Sign,
    #[error("the update does not connect to this wallet's chain")]
    Update(#[from] bdk_wallet::chain::local_chain::CannotConnectError),
    #[error("a data output holds at most {MAX_DATA_LEN} bytes, not {0}")]
    DataTooLong(usize),
    #[error("this wallet has no such unconfirmed payment to replace")]
    NotInWallet,
    #[error("the payment is already confirmed, so it cannot be replaced")]
    AlreadyConfirmed,
    #[error("the payment did not allow replacement")]
    NotReplaceable,
    #[error("a replacement must pay at least {} sat/vB", .minimum.to_sat_per_vb_ceil())]
    BumpTooSmall { minimum: FeeRate },
    #[error("could not prepare the replacement")]
    Bump(#[source] BuildFeeBumpError),
}

/// Most bytes one data output (`OP_RETURN`) may carry: Bitcoin Core's
/// long-standing standard limit (an 83-byte script: `OP_RETURN`, a push
/// opcode, 80 bytes). Newer Core releases relay more, but many nodes still
/// run with this limit, and a lock transaction that does not relay is a
/// stuck swap.
pub const MAX_DATA_LEN: usize = 80;

/// The payloads of `tx`'s data outputs, in output order: each `OP_RETURN`
/// followed by exactly one push (or nothing, an empty payload). Data
/// outputs of any other shape are skipped, as this crate never makes them.
/// The bytes are untrusted: the caller must check them (ADR 0090 #4 checks
/// a recovery note by rebuilding the lock it describes).
pub fn data_outputs(tx: &Transaction) -> Vec<&[u8]> {
    tx.output
        .iter()
        .filter_map(|o| op_return_payload(&o.script_pubkey))
        .collect()
}

fn op_return_payload(script: &Script) -> Option<&[u8]> {
    if !script.is_op_return() {
        return None;
    }
    let mut parts = script.instructions();
    parts.next(); // the OP_RETURN itself
    match (parts.next(), parts.next()) {
        (None, _) => Some(&[]),
        (Some(Ok(Instruction::PushBytes(bytes))), None) => Some(bytes.as_bytes()),
        _ => None,
    }
}

fn check_rate(fee_rate: FeeRate) -> Result<(), WalletError> {
    if fee_rate < MIN_FEE_RATE || fee_rate > MAX_FEE_RATE {
        return Err(WalletError::FeeRateOutOfRange);
    }
    Ok(())
}

fn build_error(e: CreateTxError) -> WalletError {
    match e {
        CreateTxError::CoinSelection(InsufficientFunds { needed, available }) => {
            WalletError::InsufficientFunds { needed, available }
        }
        CreateTxError::OutputBelowDustLimit(_) => WalletError::BelowDustLimit,
        other => WalletError::Build(other),
    }
}

/// Confirmations a payment from someone else needs before its coins can be
/// spent on. One block can be undone by a reorganisation, and the payer
/// can then spend the same coins elsewhere: a payment passed on before
/// that would vanish with it. About 30 minutes on Bitcoin, 15 on Litecoin
/// (2.5-minute blocks). Proposed values: Bitcoin 3, Litecoin 6; the depth
/// is still an open decision (#47; the other options were 6 and 12, or 1).
///
/// Exempt: a transaction only this wallet's keys could have made, every
/// input its own coin from a transaction already this deep (its own
/// payments' change, a payment to itself). Judged by the inputs, not the
/// address paid: anyone can pay a change address, and a swap's refund pays
/// one from a contract another key can also spend (review, M1).
pub fn confirmations_needed(coin: Coin) -> u32 {
    match coin {
        Coin::Bitcoin => 3,
        Coin::Litecoin => 6,
    }
}

/// What the wallet holds, split the way the app shows it (ux-guide.md: the
/// headline balance is what can be spent now; everything else is "Not
/// spendable yet", with its reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BtcBalance {
    /// Confirmed coins, payments from others at least
    /// [`confirmations_needed`] deep: the headline balance, and the only
    /// coins [`BtcWallet::build_send`] will spend.
    pub spendable: Amount,
    /// Payments from others in a block, not yet [`confirmations_needed`]
    /// deep.
    pub confirming: Amount,
    /// Blocks until the last of those is deep enough (0 when none).
    pub confirming_blocks_left: u32,
    /// Incoming payments not yet in a block.
    pub unconfirmed_incoming: Amount,
    /// Change (and self-transfers) from this wallet's own payments that
    /// are not yet in a block.
    pub unconfirmed_change: Amount,
    /// Mining rewards still maturing (100 blocks).
    pub immature: Amount,
}

impl BtcBalance {
    /// Everything shown under "Not spendable yet".
    pub fn not_spendable_yet(&self) -> Amount {
        self.unconfirmed_incoming + self.unconfirmed_change + self.immature + self.confirming
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    Confirmed {
        height: u32,
        /// The block's timestamp (Unix seconds).
        block_time: u64,
        /// Blocks on top, counting its own (1 = just confirmed).
        confirmations: u32,
    },
    Unconfirmed {
        /// When this wallet last saw it unconfirmed (Unix seconds).
        last_seen: Option<u64>,
    },
}

/// One of the wallet's transactions, as the history list needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtcTransaction {
    pub txid: Txid,
    /// In a block, but a coin it brought is not yet deep enough to spend
    /// ([`confirmations_needed`]): History says "Confirming", not
    /// "Confirmed".
    pub confirming: bool,
    /// What left this wallet's coins (including any change that came back).
    pub sent: Amount,
    /// What arrived at this wallet's addresses (including change).
    pub received: Amount,
    /// Known when every input's value is known to the wallet.
    pub fee: Option<Amount>,
    pub status: TxStatus,
}

/// How far back [`BtcWallet::own_made`] follows this wallet's own payments
/// (change spent as soon as it confirms, again and again): far enough for
/// any real use, and bounded for a planted chain.
const OWN_CHAIN: u32 = 25;

/// A payment others made to one address ([`BtcWallet::received_at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received {
    pub txid: Txid,
    pub amount: Amount,
    /// Blocks deep, counting its own: 0 while unconfirmed.
    pub depth: u32,
    /// Its block's time, once in one.
    pub block_time: Option<u64>,
}

/// A coin held back by [`confirmations_needed`].
struct Shallow {
    outpoint: OutPoint,
    value: Amount,
    /// Blocks until it is deep enough.
    left: u32,
}

/// A payment built but **not signed**: its exact fee is known, so the
/// spending-safety rules can count it before any key is touched
/// (wallet-core does, review M3). Sign it with [`BtcWallet::sign_planned`],
/// or give it up with [`BtcWallet::cancel_planned`].
#[derive(Debug)]
pub struct PlannedSend {
    psbt: Psbt,
    to: Payee,
    amount: Amount,
    fee: Amount,
    high_fee: HighFee,
    /// For a replacement: the payment it replaces and that one's fee.
    replaces: Option<(Txid, Amount)>,
}

/// Who a payment pays: the output script, and its address as the wallet's
/// own coin writes it (`bc1…` for Bitcoin, `ltc1…` for Litecoin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payee {
    pub script: ScriptBuf,
    pub text: String,
}

impl PlannedSend {
    /// The payee's output script.
    pub fn to_script(&self) -> &Script {
        &self.to.script
    }

    /// The payee's address, written for the wallet's coin.
    pub fn to_text(&self) -> &str {
        &self.to.text
    }

    /// What goes to others (for a replacement: the same as before).
    pub fn amount(&self) -> Amount {
        self.amount
    }

    pub fn fee(&self) -> Amount {
        self.fee
    }

    /// The payment a replacement replaces, and its fee.
    pub fn replaces(&self) -> Option<(Txid, Amount)> {
        self.replaces
    }

    /// The transaction as it will be signed, for checking a replacement
    /// against the payment it replaces before any key is touched (ADR
    /// 0093, pentest W-1).
    pub fn unsigned_tx(&self) -> &Transaction {
        &self.psbt.unsigned_tx
    }
}

/// A signed payment, ready to broadcast.
#[derive(Clone, Debug)]
pub struct SignedSend {
    pub tx: Transaction,
    pub to: Payee,
    pub amount: Amount,
    pub fee: Amount,
}

/// rust-bitcoin's network a wallet of `coin` on `network` runs on inside
/// BDK. Litecoin has none of its own, so it borrows Bitcoin's of the same
/// kind (mainnet or test; never signet) for key versions and internal
/// bookkeeping, and is anchored to Litecoin's genesis instead. Litecoin
/// addresses are never written from it: [`BtcWallet::address_text`] does.
pub fn inner_network(coin: Coin, network: Network) -> BitcoinNetwork {
    match (coin, network) {
        (Coin::Bitcoin, n) => bitcoin_network(n),
        (Coin::Litecoin, Network::Mainnet) => BitcoinNetwork::Bitcoin,
        (Coin::Litecoin, Network::Testnet) => BitcoinNetwork::Testnet,
        (Coin::Litecoin, Network::Regtest) => BitcoinNetwork::Regtest,
    }
}

pub struct BtcWallet {
    inner: PersistedWallet<Connection>,
    db: Connection,
    account: Bip84Account,
}

impl std::fmt::Debug for BtcWallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BtcWallet")
            .field("coin", &self.coin())
            .field("network", &self.network())
            .finish_non_exhaustive()
    }
}

impl BtcWallet {
    /// Opens the wallet file at `path`, creating it if it is new.
    ///
    /// An existing file must hold exactly this account's descriptors and
    /// network; a file from another recovery phrase or network is refused
    /// with [`WalletError::WrongWallet`], never silently reused.
    pub fn open(path: &Path, account: &Bip84Account) -> Result<Self, WalletError> {
        Self::with_connection(Connection::open(path)?, account)
    }

    /// A wallet kept in memory only (tests, and dry runs).
    pub fn open_in_memory(account: &Bip84Account) -> Result<Self, WalletError> {
        Self::with_connection(Connection::open_in_memory()?, account)
    }

    /// The wallet in a database the caller has opened: the app opens its
    /// file encrypted at rest (ADR 0122, SQLCipher keyed before
    /// anything is read) and hands it here. Checked as [`BtcWallet::open`].
    pub fn from_connection(db: Connection, account: &Bip84Account) -> Result<Self, WalletError> {
        Self::with_connection(db, account)
    }

    fn with_connection(mut db: Connection, account: &Bip84Account) -> Result<Self, WalletError> {
        let (receive, change) = account.descriptors();
        let network = inner_network(account.coin(), account.network());
        // A Litecoin wallet is anchored to Litecoin's genesis; a Bitcoin
        // one to Bitcoin's (BDK's default). Checked on load too, so a file
        // of the other coin is refused, whatever its descriptors say.
        let genesis = match account.coin() {
            Coin::Bitcoin => bitcoin::constants::genesis_block(network).block_hash(),
            Coin::Litecoin => LitecoinNetwork::for_keystead(account.network()).genesis_hash(),
        };
        let loaded = Wallet::load()
            .descriptor(KeychainKind::External, Some(receive.clone()))
            .descriptor(KeychainKind::Internal, Some(change.clone()))
            .check_network(network)
            .check_genesis_hash(genesis)
            .load_wallet(&mut db);
        let inner = match loaded {
            Ok(Some(wallet)) => wallet,
            Ok(None) => Wallet::create(receive, change)
                .network(network)
                .genesis_hash(genesis)
                .create_wallet(&mut db)
                .map_err(WalletError::Create)?,
            Err(LoadWithPersistError::InvalidChangeSet(LoadError::Mismatch(_))) => {
                return Err(WalletError::WrongWallet)
            }
            Err(e) => return Err(WalletError::Load(e)),
        };
        Ok(BtcWallet {
            inner,
            db,
            account: account.clone(),
        })
    }

    pub fn account(&self) -> &Bip84Account {
        &self.account
    }

    /// rust-bitcoin's network the wallet runs on inside BDK. For a
    /// Litecoin wallet this is only bookkeeping (see [`inner_network`]):
    /// never use it to write or check a Litecoin address.
    pub fn network(&self) -> BitcoinNetwork {
        self.inner.network()
    }

    pub fn coin(&self) -> Coin {
        self.account.coin()
    }

    /// `script` as an address of this wallet's coin, for showing; `None`
    /// for a script with no address (a data output).
    pub fn address_text(&self, script: &Script) -> Option<String> {
        match self.coin() {
            Coin::Bitcoin => Address::from_script(script, self.network())
                .ok()
                .map(|a| a.to_string()),
            Coin::Litecoin => ltc_address(
                &script.to_owned(),
                LitecoinNetwork::for_keystead(self.account.network()),
            ),
        }
    }

    /// Parses `text` as an address of this wallet's coin and network.
    fn parse_payee(&self, text: &str) -> Result<Payee, WalletError> {
        let script = match self.coin() {
            Coin::Bitcoin => parse_address(text, self.network())?.script_pubkey(),
            Coin::Litecoin => {
                parse_ltc_address(text, LitecoinNetwork::for_keystead(self.account.network()))?
            }
        };
        let text = self.address_text(&script).ok_or(WalletError::NotInWallet)?;
        Ok(Payee { script, text })
    }

    fn require_bitcoin(&self) -> Result<(), WalletError> {
        match self.coin() {
            Coin::Bitcoin => Ok(()),
            Coin::Litecoin => Err(WalletError::NotBitcoin),
        }
    }

    /// The BDK wallet, for the sync module.
    pub(crate) fn bdk(&self) -> &Wallet {
        &self.inner
    }

    fn persist(&mut self) -> Result<(), WalletError> {
        self.inner.persist(&mut self.db)?;
        Ok(())
    }

    /// An address to receive at.
    ///
    /// Gives the first address that has not received anything yet, so
    /// asking repeatedly never runs past the gap a restore scans; once a
    /// payment arrives the next call moves on to a fresh address.
    ///
    /// Bitcoin wallets only ([`WalletError::NotBitcoin`] otherwise): use
    /// [`BtcWallet::receive_address_text`] for any coin.
    pub fn receive_address(&mut self) -> Result<Address, WalletError> {
        self.require_bitcoin()?;
        let info = self.inner.next_unused_address(KeychainKind::External);
        self.persist()?;
        Ok(info.address)
    }

    /// [`BtcWallet::receive_address`] for any coin, written as that coin
    /// writes addresses (`ltc1…` for Litecoin).
    pub fn receive_address_text(&mut self) -> Result<String, WalletError> {
        let info = self.inner.next_unused_address(KeychainKind::External);
        self.persist()?;
        self.address_text(&info.address.script_pubkey())
            .ok_or(WalletError::NotInWallet)
    }

    /// An address never handed out before, for one sale only (KeyPay):
    /// marked used at once, so Receive never shows it and no later sale
    /// gets it. Returns its index (to mark it again after a restart, see
    /// [`BtcWallet::keep_address_apart`]) and its text. Each call moves
    /// the receive chain on, so the caller must keep the run of unpaid ones
    /// short (KeyPay reuses its never-paid ones): a restore, here or in
    /// another wallet, stops looking after a gap of unused addresses.
    pub fn fresh_address(&mut self) -> Result<(u32, String), WalletError> {
        let info = self.inner.reveal_next_address(KeychainKind::External);
        self.inner.mark_used(KeychainKind::External, info.index);
        self.persist()?;
        let text = self
            .address_text(&info.address.script_pubkey())
            .ok_or(WalletError::NotInWallet)?;
        Ok((info.index, text))
    }

    /// Keeps a receive address [`BtcWallet::fresh_address`] gave out of
    /// Receive's turn again. BDK holds the mark in memory only, so the app
    /// repeats it for its sales whenever the wallet opens.
    pub fn keep_address_apart(&mut self, index: u32) {
        self.inner.mark_used(KeychainKind::External, index);
    }

    /// Every payment others made to `address`: several outputs of one
    /// transaction to it add up. A transaction spending this wallet's own
    /// coins is left out, so the wallet can't pay its own sale.
    pub fn received_at(&self, address: &str) -> Result<Vec<Received>, WalletError> {
        let payee = self.parse_payee(address)?;
        let tip = self.tip_height();
        Ok(self
            .inner
            .transactions()
            .filter_map(|wtx| {
                let tx = &wtx.tx_node.tx;
                let paid = tx
                    .output
                    .iter()
                    .filter(|o| o.script_pubkey == payee.script)
                    .try_fold(Amount::ZERO, |sum, o| sum.checked_add(o.value))?;
                let (sent, _) = self.inner.sent_and_received(tx);
                (paid > Amount::ZERO && sent == Amount::ZERO).then(|| {
                    let txid = wtx.tx_node.txid;
                    Received {
                        txid,
                        amount: paid,
                        depth: self.depth(txid, tip),
                        block_time: match wtx.chain_position {
                            ChainPosition::Confirmed { anchor, .. } => {
                                Some(anchor.confirmation_time)
                            }
                            ChainPosition::Unconfirmed { .. } => None,
                        },
                    }
                })
            })
            .collect())
    }

    /// Whether anything at all, the wallet's own payments included, has
    /// paid `address`: such an address is never handed out again.
    pub fn ever_paid(&self, address: &str) -> Result<bool, WalletError> {
        let payee = self.parse_payee(address)?;
        Ok(self.inner.transactions().any(|wtx| {
            wtx.tx_node
                .tx
                .output
                .iter()
                .any(|o| o.script_pubkey == payee.script)
        }))
    }

    /// Receive addresses handed out after the last one that was ever paid:
    /// the gap a restore, here or in another wallet, must look across.
    pub fn unused_run(&self) -> u32 {
        let revealed = self.inner.derivation_index(KeychainKind::External);
        let used = self
            .inner
            .spk_index()
            .last_used_index(KeychainKind::External);
        match (revealed, used) {
            (None, _) => 0,
            (Some(r), None) => r.saturating_add(1),
            (Some(r), Some(u)) => r.saturating_sub(u),
        }
    }

    /// The receive address at `index`, written as this coin writes it: a
    /// kept sale's address is checked against it.
    pub fn address_at(&self, index: u32) -> Result<String, WalletError> {
        let info = self.inner.peek_address(KeychainKind::External, index);
        self.address_text(&info.address.script_pubkey())
            .ok_or(WalletError::NotInWallet)
    }

    /// Height of the best block the wallet has seen.
    pub fn tip_height(&self) -> u32 {
        self.inner.latest_checkpoint().height()
    }

    pub fn balance(&self) -> BtcBalance {
        let b = self.inner.balance();
        let shallow = self.too_shallow();
        let confirming = shallow.iter().fold(Amount::ZERO, |sum, s| sum + s.value);
        // Shallow coins are confirmed, unspent and not mining rewards, so
        // BDK counts them in `confirmed`: never more than it.
        debug_assert!(confirming <= b.confirmed, "{confirming} > {}", b.confirmed);
        BtcBalance {
            spendable: b.confirmed.checked_sub(confirming).unwrap_or(Amount::ZERO),
            confirming,
            confirming_blocks_left: shallow.iter().map(|s| s.left).max().unwrap_or(0),
            unconfirmed_incoming: b.untrusted_pending,
            unconfirmed_change: b.trusted_pending,
            immature: b.immature,
        }
    }

    /// Unspent coins in a block but fewer than [`confirmations_needed`]
    /// deep, from transactions others could have made: counted apart from
    /// the balance and never picked for a payment. Mining rewards are left
    /// to their own 100-block rule (BDK counts them as immature, not
    /// confirmed).
    fn too_shallow(&self) -> Vec<Shallow> {
        let tip = self.tip_height();
        let needed = confirmations_needed(self.coin());
        self.inner
            .list_unspent()
            .filter_map(|u| {
                let deep = self.depth(u.outpoint.txid, tip);
                (deep > 0 && deep < needed).then_some((u, deep))
            })
            .filter(|(u, _)| {
                self.inner.get_tx(u.outpoint.txid).is_some_and(|tx| {
                    !tx.tx_node.tx.is_coinbase() && !self.own_made(&tx.tx_node.tx, tip, needed)
                })
            })
            .map(|(u, deep)| Shallow {
                outpoint: u.outpoint,
                value: u.txout.value,
                left: needed - deep,
            })
            .collect()
    }

    /// Blocks on top of `txid`'s, counting its own; 0 while unconfirmed or
    /// unknown.
    fn depth(&self, txid: Txid, tip: u32) -> u32 {
        match self.inner.get_tx(txid).map(|t| t.chain_position) {
            Some(ChainPosition::Confirmed { anchor, .. }) => {
                tip.saturating_sub(anchor.block_id.height).saturating_add(1)
            }
            _ => 0,
        }
    }

    /// Only this wallet's keys could have made `tx`: every input spends a
    /// coin of its own, from a transaction at least `needed` deep or itself
    /// made by this wallet alone, back to such a one (so no one else can
    /// take the inputs back either). A chain of own payments longer than
    /// [`OWN_CHAIN`] is held to the depth rule instead.
    fn own_made(&self, tx: &Transaction, tip: u32, needed: u32) -> bool {
        self.own_made_within(tx, tip, needed, OWN_CHAIN)
    }

    fn own_made_within(&self, tx: &Transaction, tip: u32, needed: u32, steps: u32) -> bool {
        !tx.input.is_empty()
            && tx.input.iter().all(|input| {
                let prev = input.previous_output;
                let ours = self
                    .inner
                    .tx_graph()
                    .get_txout(prev)
                    .is_some_and(|out| self.inner.is_mine(out.script_pubkey.clone()));
                let deep = self.depth(prev.txid, tip);
                ours && (deep >= needed
                    || deep > 0
                        && steps > 0
                        && self.inner.get_tx(prev.txid).is_some_and(|parent| {
                            !parent.tx_node.tx.is_coinbase()
                                && self.own_made_within(&parent.tx_node.tx, tip, needed, steps - 1)
                        }))
            })
    }

    /// The wallet's transactions: unconfirmed first, then newest first.
    pub fn transactions(&self) -> Vec<BtcTransaction> {
        let tip = self.tip_height();
        let shallow = self.too_shallow();
        let mut list: Vec<BtcTransaction> = self
            .inner
            .transactions()
            .map(|wtx| {
                let tx = &wtx.tx_node.tx;
                let (sent, received) = self.inner.sent_and_received(tx);
                let status = match wtx.chain_position {
                    ChainPosition::Confirmed { anchor, .. } => TxStatus::Confirmed {
                        height: anchor.block_id.height,
                        block_time: anchor.confirmation_time,
                        confirmations: tip.saturating_sub(anchor.block_id.height).saturating_add(1),
                    },
                    ChainPosition::Unconfirmed { last_seen, .. } => {
                        TxStatus::Unconfirmed { last_seen }
                    }
                };
                BtcTransaction {
                    txid: wtx.tx_node.txid,
                    confirming: shallow.iter().any(|s| s.outpoint.txid == wtx.tx_node.txid),
                    sent,
                    received,
                    fee: self.inner.calculate_fee(tx).ok(),
                    status,
                }
            })
            .collect();
        list.sort_by_key(|t| match t.status {
            TxStatus::Unconfirmed { last_seen } => (0u8, u64::MAX - last_seen.unwrap_or(0)),
            TxStatus::Confirmed { height, .. } => (1u8, u64::MAX - u64::from(height)),
        });
        list
    }

    /// Builds and signs a payment of `amount` to `to` at `fee_rate`.
    ///
    /// Spends confirmed coins only, so it can never spend more than the
    /// headline balance says. The seed is used for this call only: the
    /// account key is derived, used and wiped before this returns. Nothing
    /// is broadcast; pass the result to the sync module, then to
    /// [`BtcWallet::record_broadcast`].
    pub fn build_send(
        &mut self,
        seed: &[u8; SEED_LEN],
        to: &str,
        amount: Amount,
        fee_rate: FeeRate,
        high_fee: HighFee,
    ) -> Result<SignedSend, WalletError> {
        self.build_send_with_data(seed, to, amount, fee_rate, high_fee, None)
    }

    /// [`BtcWallet::build_send`], plus at most one data output (`OP_RETURN`)
    /// carrying `data`, at most [`MAX_DATA_LEN`] bytes. A swap's lock uses
    /// it for its encrypted recovery note (ADR 0090 #4). The data output
    /// holds no value; [`data_outputs`] reads it back.
    pub fn build_send_with_data(
        &mut self,
        seed: &[u8; SEED_LEN],
        to: &str,
        amount: Amount,
        fee_rate: FeeRate,
        high_fee: HighFee,
        data: Option<&[u8]>,
    ) -> Result<SignedSend, WalletError> {
        self.check_seed(seed)?;
        let planned = self.plan_send(to, amount, fee_rate, high_fee, data)?;
        self.sign_planned(seed, planned)
    }

    /// Builds the payment [`BtcWallet::build_send_with_data`] would, without
    /// signing it: the fee guard is checked, and the exact fee is known.
    /// Building picks a change address; [`BtcWallet::cancel_planned`] gives
    /// it back if the payment is not made.
    pub fn plan_send(
        &mut self,
        to: &str,
        amount: Amount,
        fee_rate: FeeRate,
        high_fee: HighFee,
        data: Option<&[u8]>,
    ) -> Result<PlannedSend, WalletError> {
        check_rate(fee_rate)?;
        let to = self.parse_payee(to)?;
        // Refused before any key is touched; `PushBytesBuf` itself would
        // allow far more than relay policy does.
        let data = data
            .map(|d| {
                if d.len() > MAX_DATA_LEN {
                    return Err(WalletError::DataTooLong(d.len()));
                }
                PushBytesBuf::try_from(d.to_vec()).map_err(|_| WalletError::DataTooLong(d.len()))
            })
            .transpose()?;

        let shallow: Vec<OutPoint> = self.too_shallow().iter().map(|s| s.outpoint).collect();
        let psbt = {
            let mut builder = self.inner.build_tx();
            builder
                .add_recipient(to.script.clone(), amount)
                .fee_rate(fee_rate)
                .exclude_unconfirmed();
            // Added to what exclude_unconfirmed set: `unspendable` would
            // replace it, letting unconfirmed coins through.
            for coin in shallow {
                builder.add_unspendable(coin);
            }
            if let Some(data) = &data {
                builder.add_data(data);
            }
            builder.finish().map_err(build_error)?
        };
        self.planned(psbt, to, amount, high_fee, None)
    }

    /// Checks a built PSBT's fee against the guard and wraps it.
    fn planned(
        &mut self,
        psbt: Psbt,
        to: Payee,
        amount: Amount,
        high_fee: HighFee,
        replaces: Option<(Txid, Amount)>,
    ) -> Result<PlannedSend, WalletError> {
        // The inputs carry their values (BDK fills `witness_utxo`), so the
        // fee is exact here.
        let fee = match psbt.fee() {
            Ok(fee) => fee,
            Err(_) => {
                self.unmark_change(&psbt.unsigned_tx);
                return Err(WalletError::Sign);
            }
        };
        if let Err(limit) = check_fee(fee, amount, high_fee) {
            self.unmark_change(&psbt.unsigned_tx);
            return Err(WalletError::FeeTooHigh { fee, limit });
        }
        Ok(PlannedSend {
            psbt,
            to,
            amount,
            fee,
            high_fee,
            replaces,
        })
    }

    /// Frees the change addresses an unsent transaction picked, so the
    /// next payment can use them.
    fn unmark_change(&mut self, tx: &Transaction) {
        for output in &tx.output {
            if let Some((KeychainKind::Internal, index)) =
                self.inner.derivation_of_spk(output.script_pubkey.clone())
            {
                self.inner.unmark_used(KeychainKind::Internal, index);
            }
        }
    }

    /// Gives up a planned payment: the change address it picked is free
    /// again.
    pub fn cancel_planned(&mut self, planned: PlannedSend) {
        self.unmark_change(&planned.psbt.unsigned_tx);
    }

    /// Signs a planned payment. The seed is used for this call only.
    pub fn sign_planned(
        &mut self,
        seed: &[u8; SEED_LEN],
        planned: PlannedSend,
    ) -> Result<SignedSend, WalletError> {
        if let Err(e) = self.check_seed(seed) {
            self.cancel_planned(planned);
            return Err(e);
        }
        // A sync between planning and signing may have undone a block: a
        // coin chosen then must still be deep enough (review, L5).
        let shallow = self.too_shallow();
        let spends_shallow = planned.psbt.unsigned_tx.input.iter().any(|i| {
            shallow.iter().any(|s| s.outpoint == i.previous_output)
                || self.depth(i.previous_output.txid, self.tip_height()) == 0
                    && self.inner.get_utxo(i.previous_output).is_some()
        });
        if spends_shallow {
            self.cancel_planned(planned);
            return Err(WalletError::NotDeepEnough);
        }
        let PlannedSend {
            psbt,
            to,
            amount,
            high_fee,
            ..
        } = planned;
        let unsigned = psbt.unsigned_tx.clone();
        let (tx, fee) = self
            .check_and_sign(seed, psbt, amount, high_fee)
            .inspect_err(|_| self.unmark_change(&unsigned))?;
        Ok(SignedSend {
            tx,
            to,
            amount,
            fee,
        })
    }

    /// Replaces `txid`, an unconfirmed payment this wallet made, with the
    /// same payment at `new_rate` (replace-by-fee). The recipients and
    /// their amounts (and any data output) stay; the extra fee comes out of
    /// the change, or from another confirmed coin if the change is too
    /// small. `new_rate` must be at least [`next_bump`] of the old rate.
    /// The fee guard applies to the new fee as to any payment. Nothing is
    /// broadcast; after broadcasting, pass the result to
    /// [`BtcWallet::record_broadcast`], which makes the old one drop out.
    pub fn bump_send(
        &mut self,
        seed: &[u8; SEED_LEN],
        txid: Txid,
        new_rate: FeeRate,
        high_fee: HighFee,
    ) -> Result<SignedSend, WalletError> {
        self.check_seed(seed)?;
        let planned = self.plan_bump(txid, new_rate, high_fee)?;
        self.sign_planned(seed, planned)
    }

    /// Builds the replacement [`BtcWallet::bump_send`] would, without
    /// signing it. Its `to` and `amount` are read from the payment being
    /// replaced (the caller compares them with its own record of that
    /// payment before signing, review M5), and [`PlannedSend::replaces`]
    /// gives the old fee, so the extra fee can be counted.
    pub fn plan_bump(
        &mut self,
        txid: Txid,
        new_rate: FeeRate,
        high_fee: HighFee,
    ) -> Result<PlannedSend, WalletError> {
        check_rate(new_rate)?;
        let old = self
            .inner
            .get_tx(txid)
            .map(|wtx| wtx.tx_node.tx.clone())
            .ok_or(WalletError::NotInWallet)?;
        let old_rate = self
            .inner
            .calculate_fee_rate(&old)
            .map_err(|_| WalletError::NotInWallet)?;
        let old_fee = self
            .inner
            .calculate_fee(&old)
            .map_err(|_| WalletError::NotInWallet)?;
        let minimum = next_bump(old_rate);
        if new_rate < minimum {
            return Err(WalletError::BumpTooSmall { minimum });
        }
        // What goes to others: every output that is neither change nor a
        // data output (a payment to one's own receive address counts, as
        // it did in the original).
        let recipients: Vec<&TxOut> = old
            .output
            .iter()
            .filter(|o| {
                !o.script_pubkey.is_op_return()
                    && !matches!(
                        self.inner.derivation_of_spk(o.script_pubkey.clone()),
                        Some((KeychainKind::Internal, _))
                    )
            })
            .collect();
        let first = recipients.first().ok_or(WalletError::NotInWallet)?;
        let to = Payee {
            script: first.script_pubkey.clone(),
            text: self
                .address_text(&first.script_pubkey)
                .ok_or(WalletError::NotInWallet)?,
        };
        let amount = recipients
            .iter()
            .try_fold(Amount::ZERO, |sum, o| sum.checked_add(o.value))
            .ok_or(WalletError::NotInWallet)?;

        let shallow: Vec<OutPoint> = self.too_shallow().iter().map(|s| s.outpoint).collect();
        let psbt = {
            let mut builder = self.inner.build_fee_bump(txid).map_err(|e| match e {
                BuildFeeBumpError::TransactionConfirmed(_) => WalletError::AlreadyConfirmed,
                BuildFeeBumpError::IrreplaceableTransaction(_) => WalletError::NotReplaceable,
                BuildFeeBumpError::TransactionNotFound(_) => WalletError::NotInWallet,
                other => WalletError::Bump(other),
            })?;
            builder.fee_rate(new_rate).exclude_unconfirmed();
            for coin in shallow {
                builder.add_unspendable(coin);
            }
            builder.finish().map_err(|e| match e {
                // BDK's own BIP125 checks; ours above is stricter, so these
                // are a second line only.
                CreateTxError::FeeRateTooLow { required } => WalletError::BumpTooSmall {
                    minimum: required.max(minimum),
                },
                CreateTxError::FeeTooLow { .. } => WalletError::BumpTooSmall { minimum },
                other => build_error(other),
            })?
        };
        self.planned(psbt, to, amount, high_fee, Some((txid, old_fee)))
    }

    /// An address of this wallet's change chain that has received nothing
    /// yet: where claims and refunds of swap locks pay (wallet-core picks
    /// it, never the caller, review M3).
    /// Bitcoin wallets only (swaps are Bitcoin's so far).
    pub fn change_address(&mut self) -> Result<Address, WalletError> {
        self.require_bitcoin()?;
        let info = self.inner.next_unused_address(KeychainKind::Internal);
        self.persist()?;
        Ok(info.address)
    }

    /// [`BtcWallet::change_address`] for any coin, as the output script it
    /// pays (the same bytes on Bitcoin and Litecoin): where a Litecoin
    /// swap's claims and refunds pay. Never shown as a Bitcoin address.
    pub fn change_script(&mut self) -> Result<ScriptBuf, WalletError> {
        let info = self.inner.next_unused_address(KeychainKind::Internal);
        self.persist()?;
        Ok(info.address.script_pubkey())
    }

    /// Whether `script` is one of this wallet's own (receive or change).
    pub fn is_own_script(&self, script: &Script) -> bool {
        self.inner.is_mine(script.to_owned())
    }

    fn check_seed(&self, seed: &[u8; SEED_LEN]) -> Result<(), WalletError> {
        // A seed from another phrase would sign nothing; say so plainly
        // instead of failing later with "could not sign".
        if Bip84Account::from_seed_for(seed, self.account.network(), self.coin())? != self.account {
            return Err(WalletError::WrongSeed);
        }
        Ok(())
    }

    /// Checks the fee of `psbt` against the guard for `amount`, then signs
    /// and finalizes it.
    fn check_and_sign(
        &mut self,
        seed: &[u8; SEED_LEN],
        mut psbt: Psbt,
        amount: Amount,
        high_fee: HighFee,
    ) -> Result<(Transaction, Amount), WalletError> {
        // Checked before signing, so a refused payment is never signed. The
        // inputs carry their values (BDK fills `witness_utxo`), so the fee
        // is exact here.
        let fee = psbt.fee().map_err(|_| WalletError::Sign)?;
        check_fee(fee, amount, high_fee).map_err(|limit| WalletError::FeeTooHigh { fee, limit })?;

        {
            let signer = AccountSigner::from_seed_for(seed, self.account.network(), self.coin())?;
            psbt.sign(&signer, self.inner.secp_ctx())
                .map_err(|_| WalletError::Sign)?;
        }
        let finalized = self
            .inner
            .finalize_psbt(&mut psbt, SignOptions::default())
            .map_err(|_| WalletError::Sign)?;
        if !finalized {
            return Err(WalletError::Sign);
        }
        // The fee was checked exactly above (rate bounds on the input, and
        // the absolute guard on the PSBT's own fee, which signing does not
        // change). rust-bitcoin's rate check here would only add a false
        // refusal: BDK prices signatures at their largest size, so the real
        // rate can sit a hair above the one asked for.
        let tx = psbt.extract_tx_unchecked_fee_rate();
        // Building revealed a change address; keep it, so a restart never
        // hands the same change address to another payment.
        self.persist()?;
        Ok((tx, fee))
    }

    /// One of the wallet's transactions in full, by its id (for reading its
    /// data outputs: a swap lock's recovery note, ADR 0090 #4). `None` if
    /// the wallet doesn't know it.
    pub fn transaction(&self, txid: Txid) -> Option<Arc<Transaction>> {
        self.inner.get_tx(txid).map(|wtx| wtx.tx_node.tx.clone())
    }

    /// Whether every input of `tx` spends one of this wallet's own P2WPKH
    /// coins with a valid SIGHASH_ALL signature by that coin's key: then
    /// this wallet signed `tx`, every output included, and nobody without
    /// its keys can have made or edited it. Used to trust a swap note in
    /// `tx` (ADR 0093, pentest W-2), since a copy planted in or edited
    /// in this wallet's unencrypted database carries no such signature.
    /// Checked with rust-bitcoin's sighash and libsecp256k1 only.
    pub fn signed_by_this_wallet(&self, tx: &Transaction) -> bool {
        use bitcoin::hashes::Hash;
        use bitcoin::secp256k1::{Message, Secp256k1};
        use bitcoin::sighash::{EcdsaSighashType, SighashCache};
        if tx.input.is_empty() {
            return false;
        }
        let secp = Secp256k1::verification_only();
        let mut cache = SighashCache::new(tx);
        tx.input.iter().enumerate().all(|(i, input)| {
            let Some(prev) = self.transaction(input.previous_output.txid) else {
                return false;
            };
            let Some(spent) = usize::try_from(input.previous_output.vout)
                .ok()
                .and_then(|vout| prev.output.get(vout))
            else {
                return false;
            };
            if !spent.script_pubkey.is_p2wpkh() || !self.is_own_script(&spent.script_pubkey) {
                return false;
            }
            let (Some(sig), Some(key), 2) = (
                input.witness.nth(0),
                input.witness.nth(1),
                input.witness.len(),
            ) else {
                return false;
            };
            let (Ok(mut sig), Ok(key)) = (
                bitcoin::ecdsa::Signature::from_slice(sig),
                bitcoin::CompressedPublicKey::from_slice(key),
            ) else {
                return false;
            };
            // A miner may mine our own signature flipped to high S (same
            // txid): still ours, so it is checked in low-S form (review of
            // ADR 0093).
            sig.signature.normalize_s();
            if sig.sighash_type != EcdsaSighashType::All
                || ScriptBuf::new_p2wpkh(&key.wpubkey_hash()) != spent.script_pubkey
            {
                return false;
            }
            cache
                .p2wpkh_signature_hash(i, &spent.script_pubkey, spent.value, sig.sighash_type)
                .is_ok_and(|hash| {
                    secp.verify_ecdsa(
                        &Message::from_digest(hash.to_byte_array()),
                        &sig.signature,
                        &key.0,
                    )
                    .is_ok()
                })
        })
    }

    /// The block this wallet knows at `height`, or the nearest one below it:
    /// where a watch on a swap contract starts (see `watch.rs`).
    pub fn checkpoint_at_or_below(&self, height: u32) -> CheckPoint {
        let tip = self.inner.latest_checkpoint();
        // The chain always holds genesis (height 0), so `floor_at` finds a
        // block for every height; the tip is a safe fallback regardless.
        tip.floor_at(height).unwrap_or(tip)
    }

    /// Records a transaction this wallet broadcast, so its coins count as
    /// spent (and its change as "Not spendable yet") before the next sync.
    pub fn record_broadcast(&mut self, tx: Transaction, seen_at: u64) -> Result<(), WalletError> {
        self.inner.apply_unconfirmed_txs([(tx, seen_at)]);
        self.persist()
    }

    /// Applies an update from a chain source and saves it.
    pub fn apply_update(&mut self, update: Update) -> Result<(), WalletError> {
        self.inner.apply_update(update)?;
        self.persist()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bdk_wallet::chain::{BlockId, ConfirmationBlockTime, TxUpdate};
    use bitcoin::hashes::Hash;
    use bitcoin::{absolute, transaction, BlockHash, OutPoint, ScriptBuf, Sequence, TxIn, TxOut};
    use keystead_consensus::Network;
    use std::sync::Arc;

    pub(crate) const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    pub(crate) fn seed() -> [u8; SEED_LEN] {
        bip39::Mnemonic::parse(MNEMONIC).unwrap().to_seed("")
    }

    pub(crate) fn regtest_wallet() -> BtcWallet {
        let account = Bip84Account::from_seed(&seed(), Network::Regtest).unwrap();
        BtcWallet::open_in_memory(&account).unwrap()
    }

    /// A transaction paying `value` to `script`, from an outside coin.
    pub(crate) fn payment_to(script: ScriptBuf, value: Amount, tag: u8) -> Transaction {
        Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([tag; 32]), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value,
                script_pubkey: script,
            }],
        }
    }

    pub(crate) fn block(height: u32) -> BlockId {
        BlockId {
            height,
            hash: BlockHash::from_byte_array([height as u8 + 1; 32]),
        }
    }

    /// An update that adds blocks 1..=`tip` and confirms `confirmed` in
    /// block 1, plus `unconfirmed` seen at time 1000.
    pub(crate) fn update(
        wallet: &BtcWallet,
        tip: u32,
        confirmed: Vec<Transaction>,
        unconfirmed: Vec<Transaction>,
    ) -> Update {
        let mut cp = wallet.bdk().latest_checkpoint();
        for h in 1..=tip {
            cp = cp.insert(block(h));
        }
        let mut tx_update = TxUpdate::default();
        for tx in confirmed {
            let anchor = ConfirmationBlockTime {
                block_id: block(1),
                confirmation_time: 1_700_000_000,
            };
            tx_update.anchors.insert((anchor, tx.compute_txid()));
            tx_update.txs.push(Arc::new(tx));
        }
        for tx in unconfirmed {
            tx_update.seen_ats.insert((tx.compute_txid(), 1000));
            tx_update.txs.push(Arc::new(tx));
        }
        Update {
            tx_update,
            chain: Some(cp),
            ..Default::default()
        }
    }

    #[test]
    fn regtest_addresses_are_bip84_and_on_regtest() {
        let mut wallet = regtest_wallet();
        assert_eq!(wallet.network(), BitcoinNetwork::Regtest);
        let a = wallet.receive_address().unwrap();
        assert!(a.to_string().starts_with("bcrt1q"));
        // Unused, so asking again gives the same address.
        assert_eq!(wallet.receive_address().unwrap(), a);
        // BIP84 on a test network: the same key as the vector's mainnet
        // address would be at coin type 1, so it must differ from it.
        assert_ne!(
            a.script_pubkey(),
            parse_address(
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
                BitcoinNetwork::Bitcoin
            )
            .unwrap()
            .script_pubkey()
        );
    }

    #[test]
    fn mainnet_wallet_gives_the_bip84_vector_address() {
        let account = Bip84Account::from_seed(&seed(), Network::Mainnet).unwrap();
        let mut wallet = BtcWallet::open_in_memory(&account).unwrap();
        assert_eq!(
            wallet.receive_address().unwrap().to_string(),
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu"
        );
    }

    #[test]
    fn balance_counts_only_confirmed_coins_as_spendable() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let confirmed = payment_to(a.script_pubkey(), Amount::from_sat(50_000), 1);
        let pending = payment_to(a.script_pubkey(), Amount::from_sat(7_000), 2);
        let up = update(&wallet, 3, vec![confirmed.clone()], vec![pending.clone()]);
        wallet.apply_update(up).unwrap();
        let b = wallet.balance();
        assert_eq!(b.spendable, Amount::from_sat(50_000));
        assert_eq!(b.unconfirmed_incoming, Amount::from_sat(7_000));
        assert_eq!(b.unconfirmed_change, Amount::ZERO);
        assert_eq!(b.not_spendable_yet(), Amount::from_sat(7_000));

        let history = wallet.transactions();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].txid, pending.compute_txid());
        assert_eq!(
            history[0].status,
            TxStatus::Unconfirmed {
                last_seen: Some(1000)
            }
        );
        assert_eq!(history[1].txid, confirmed.compute_txid());
        assert_eq!(history[1].received, Amount::from_sat(50_000));
        assert_eq!(history[1].sent, Amount::ZERO);
        assert!(matches!(
            history[1].status,
            TxStatus::Confirmed {
                height: 1,
                confirmations: 3,
                ..
            }
        ));
        // A new address once the first has been paid.
        assert_ne!(wallet.receive_address().unwrap(), a);
    }

    #[test]
    fn send_is_signed_validly_and_spends_confirmed_coins_only() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let funding = payment_to(a.script_pubkey(), Amount::from_sat(100_000), 1);
        let pending = payment_to(a.script_pubkey(), Amount::from_sat(900_000), 2);
        let up = update(&wallet, 3, vec![funding.clone()], vec![pending]);
        wallet.apply_update(up).unwrap();

        // The unconfirmed 900,000 sat cannot be spent yet.
        let to = Address::from_script(
            &ScriptBuf::new_p2wsh(&bitcoin::WScriptHash::all_zeros()),
            BitcoinNetwork::Regtest,
        )
        .unwrap()
        .to_string();
        let too_much = wallet.build_send(
            &seed(),
            &to,
            Amount::from_sat(200_000),
            FeeRate::from_sat_per_vb_u32(2),
            HighFee::Refuse,
        );
        assert!(matches!(
            too_much,
            Err(WalletError::InsufficientFunds { .. })
        ));

        let sent = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(60_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse,
            )
            .unwrap();
        assert_eq!(sent.tx.input.len(), 1);
        assert_eq!(
            sent.tx.input[0].previous_output,
            OutPoint::new(funding.compute_txid(), 0)
        );
        let paid: Amount = sent.tx.output.iter().map(|o| o.value).sum();
        assert_eq!(paid + sent.fee, Amount::from_sat(100_000));
        // At least the requested rate, per weight unit (BDK prices weight,
        // not the rounded-up vsize, so it may be 1 sat under 2 x vsize).
        let floor = FeeRate::from_sat_per_vb_u32(2)
            .fee_wu(sent.tx.weight())
            .unwrap();
        assert!(sent.fee >= floor, "{} < {floor}", sent.fee);

        // Bitcoin Core's script interpreter accepts the signature.
        sent.tx
            .verify(|op| {
                (*op == OutPoint::new(funding.compute_txid(), 0)).then(|| funding.output[0].clone())
            })
            .unwrap();

        // Recorded as broadcast: the coin is spent, change is pending.
        wallet.record_broadcast(sent.tx.clone(), 2000).unwrap();
        let b = wallet.balance();
        assert_eq!(b.spendable, Amount::ZERO);
        assert_eq!(
            b.unconfirmed_change,
            Amount::from_sat(100_000) - Amount::from_sat(60_000) - sent.fee
        );
    }

    #[test]
    fn send_refuses_bad_input_before_signing() {
        let mut wallet = regtest_wallet();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        let one = Amount::from_sat(10_000);
        // Mainnet address on a regtest wallet; a Keystead address.
        assert!(matches!(
            wallet.build_send(
                &seed(),
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
                one,
                rate,
                HighFee::Refuse
            ),
            Err(WalletError::Address(AddressError::WrongNetwork { .. }))
        ));
        let kstd = keystead_common::address::encode("rkstd", &[1u8; 32]).unwrap();
        assert!(matches!(
            wallet.build_send(&seed(), &kstd, one, rate, HighFee::Refuse),
            Err(WalletError::Address(AddressError::KeysteadAddress))
        ));
        let to = wallet.receive_address().unwrap().to_string();
        // Fee rates outside 1..=1000 sat/vB.
        for bad in [
            FeeRate::ZERO,
            FeeRate::from_sat_per_kwu(249),
            FeeRate::from_sat_per_vb_u32(1_001),
        ] {
            assert!(matches!(
                wallet.build_send(&seed(), &to, one, bad, HighFee::Refuse),
                Err(WalletError::FeeRateOutOfRange)
            ));
        }
        // Another phrase's seed.
        assert!(matches!(
            wallet.build_send(&[9u8; 64], &to, one, rate, HighFee::Refuse),
            Err(WalletError::WrongSeed)
        ));
    }

    #[test]
    fn wallet_file_survives_a_restart_and_refuses_another_phrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc-regtest.sqlite");
        let account = Bip84Account::from_seed(&seed(), Network::Regtest).unwrap();
        let first = {
            let mut wallet = BtcWallet::open(&path, &account).unwrap();
            let a = wallet.receive_address().unwrap();
            let pay = payment_to(a.script_pubkey(), Amount::from_sat(12_345), 1);
            let up = update(&wallet, 3, vec![pay], vec![]);
            wallet.apply_update(up).unwrap();
            a
        };
        let wallet = BtcWallet::open(&path, &account).unwrap();
        assert_eq!(wallet.balance().spendable, Amount::from_sat(12_345));
        assert_eq!(wallet.tip_height(), 3);
        assert_eq!(wallet.transactions().len(), 1);
        drop(wallet);
        let _ = first;

        let other = Bip84Account::from_seed(&[3u8; 64], Network::Regtest).unwrap();
        assert!(matches!(
            BtcWallet::open(&path, &other),
            Err(WalletError::WrongWallet)
        ));
        // Same phrase, another network (signet descriptors are the same
        // tpub, so the network check is what refuses it).
        let signet = Bip84Account::from_seed(&seed(), Network::Testnet).unwrap();
        assert!(matches!(
            BtcWallet::open(&path, &signet),
            Err(WalletError::WrongWallet)
        ));
    }

    fn p2wsh_destination() -> String {
        Address::from_script(
            &ScriptBuf::new_p2wsh(&bitcoin::WScriptHash::all_zeros()),
            BitcoinNetwork::Regtest,
        )
        .unwrap()
        .to_string()
    }

    fn funded_wallet(value: u64) -> (BtcWallet, Transaction) {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let funding = payment_to(a.script_pubkey(), Amount::from_sat(value), 1);
        // Deep enough to spend (confirmations_needed).
        let up = update(&wallet, 3, vec![funding.clone()], vec![]);
        wallet.apply_update(up).unwrap();
        (wallet, funding)
    }

    #[test]
    fn a_fee_larger_than_the_payment_or_the_cap_is_refused_unless_allowed() {
        let (mut wallet, funding) = funded_wallet(1_000_000);
        let to = p2wsh_destination();
        let top = FeeRate::from_sat_per_vb_u32(1_000);
        // The review's case: 1,000 sat at 1,000 sat/vB (meant 10) would pay
        // ~141,000 sat in fees. Refused before signing.
        let refused =
            wallet.build_send(&seed(), &to, Amount::from_sat(1_000), top, HighFee::Refuse);
        match refused {
            Err(WalletError::FeeTooHigh { fee, limit }) => {
                assert_eq!(limit, Amount::from_sat(1_000));
                assert!(fee > Amount::from_sat(100_000), "{fee}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(wallet.balance().spendable, Amount::from_sat(1_000_000));
        // 50,000 sat: under the 100,000 floor, but the fee exceeds the
        // amount itself.
        assert!(matches!(
            wallet.build_send(&seed(), &to, Amount::from_sat(50_000), top, HighFee::Refuse),
            Err(WalletError::FeeTooHigh { .. })
        ));
        // A normal rate on the same small payment is fine.
        assert!(wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(1_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse
            )
            .is_ok());
        // With the explicit override, the high fee is signed, validly.
        let sent = wallet
            .build_send(&seed(), &to, Amount::from_sat(1_000), top, HighFee::Allow)
            .unwrap();
        assert!(sent.fee > Amount::from_sat(100_000));
        sent.tx
            .verify(|op| {
                (*op == OutPoint::new(funding.compute_txid(), 0)).then(|| funding.output[0].clone())
            })
            .unwrap();
    }

    fn verify_spend_of(tx: &Transaction, funding: &Transaction) {
        tx.verify(|op| {
            (op.txid == funding.compute_txid())
                .then(|| funding.output.get(op.vout as usize).cloned())
                .flatten()
        })
        .unwrap();
    }

    #[test]
    fn a_send_can_carry_one_data_output_of_up_to_80_bytes() {
        let (mut wallet, funding) = funded_wallet(100_000);
        let to = p2wsh_destination();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        let note: Vec<u8> = (0..80u8).collect();
        let sent = wallet
            .build_send_with_data(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
                Some(&note),
            )
            .unwrap();
        verify_spend_of(&sent.tx, &funding);
        // Exactly one data output, standard: an 83-byte script, no value.
        let data: Vec<&TxOut> = sent
            .tx
            .output
            .iter()
            .filter(|o| o.script_pubkey.is_op_return())
            .collect();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0].value, Amount::ZERO);
        assert_eq!(data[0].script_pubkey.len(), 83);
        assert_eq!(data_outputs(&sent.tx), vec![note.as_slice()]);
        // The payment itself is unchanged.
        assert!(sent
            .tx
            .output
            .iter()
            .any(|o| o.value == Amount::from_sat(30_000)));

        // 81 bytes are refused before anything is built or signed.
        let (mut wallet, _) = funded_wallet(100_000);
        assert!(matches!(
            wallet.build_send_with_data(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
                Some(&[7u8; 81]),
            ),
            Err(WalletError::DataTooLong(81))
        ));
        // Without data there is no data output; an empty note is allowed.
        let plain = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
            )
            .unwrap();
        assert!(data_outputs(&plain.tx).is_empty());
        let empty = wallet
            .build_send_with_data(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
                Some(&[]),
            )
            .unwrap();
        assert_eq!(data_outputs(&empty.tx), vec![&[] as &[u8]]);
    }

    #[test]
    fn data_outputs_reads_only_single_push_op_returns() {
        let mut tx = payment_to(ScriptBuf::new_op_return([1u8, 2, 3]), Amount::ZERO, 1);
        // A second push, and a plain OP_RETURN, and a normal output.
        let two_pushes = bitcoin::script::Builder::new()
            .push_opcode(bitcoin::opcodes::all::OP_RETURN)
            .push_slice([4u8])
            .push_slice([5u8])
            .into_script();
        tx.output.push(TxOut {
            value: Amount::ZERO,
            script_pubkey: two_pushes,
        });
        tx.output.push(TxOut {
            value: Amount::ZERO,
            script_pubkey: ScriptBuf::from_bytes(vec![0x6a]),
        });
        tx.output.push(TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new_p2wsh(&bitcoin::WScriptHash::all_zeros()),
        });
        assert_eq!(data_outputs(&tx), vec![&[1u8, 2, 3][..], &[][..]]);
    }

    #[test]
    fn an_unconfirmed_send_can_be_bumped_by_replacement() {
        let (mut wallet, funding) = funded_wallet(100_000);
        let to = p2wsh_destination();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        let note = [9u8; 75];
        let first = wallet
            .build_send_with_data(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
                Some(&note),
            )
            .unwrap();
        wallet.record_broadcast(first.tx.clone(), 2_000).unwrap();
        let txid = first.tx.compute_txid();
        let old_rate = wallet.bdk().calculate_fee_rate(&first.tx).unwrap();

        // Below the bump step: refused.
        assert!(matches!(
            wallet.bump_send(&seed(), txid, rate, HighFee::Refuse),
            Err(WalletError::BumpTooSmall { .. })
        ));
        let new_rate = next_bump(old_rate);
        let bumped = wallet
            .bump_send(&seed(), txid, new_rate, HighFee::Refuse)
            .unwrap();
        verify_spend_of(&bumped.tx, &funding);
        assert_ne!(bumped.tx.compute_txid(), txid);
        // Same coin, same payment, same note; strictly more fee, by at
        // least 1 sat/vB of its size (BIP125).
        assert_eq!(
            bumped.tx.input[0].previous_output,
            first.tx.input[0].previous_output
        );
        assert!(bumped.tx.input[0].sequence.is_rbf());
        assert_eq!(bumped.amount, Amount::from_sat(30_000));
        assert_eq!(bumped.to.text, to);
        assert_eq!(data_outputs(&bumped.tx), vec![&note[..]]);
        assert!(bumped.fee >= first.fee + Amount::from_sat(bumped.tx.vsize() as u64));
        let paid: Amount = bumped.tx.output.iter().map(|o| o.value).sum();
        assert_eq!(paid + bumped.fee, Amount::from_sat(100_000));

        // Recorded: the replacement wins, and the change shrinks by the
        // extra fee.
        wallet.record_broadcast(bumped.tx.clone(), 3_000).unwrap();
        assert_eq!(
            wallet.balance().unconfirmed_change,
            Amount::from_sat(100_000) - Amount::from_sat(30_000) - bumped.fee
        );
        assert!(wallet.transactions().iter().all(|t| t.txid != txid));

        // Another seed, an unknown txid, a confirmed payment: refused.
        let again = next_bump(wallet.bdk().calculate_fee_rate(&bumped.tx).unwrap());
        let bumped_id = bumped.tx.compute_txid();
        assert!(matches!(
            wallet.bump_send(&[9u8; 64], bumped_id, again, HighFee::Refuse),
            Err(WalletError::WrongSeed)
        ));
        assert!(matches!(
            wallet.bump_send(&seed(), Txid::all_zeros(), again, HighFee::Refuse),
            Err(WalletError::NotInWallet)
        ));
        let up = update(&wallet, 3, vec![bumped.tx.clone()], vec![]);
        wallet.apply_update(up).unwrap();
        assert!(matches!(
            wallet.bump_send(&seed(), bumped_id, again, HighFee::Refuse),
            Err(WalletError::AlreadyConfirmed)
        ));
    }

    #[test]
    fn a_maturing_mining_reward_is_not_spendable() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        // A coinbase paying this wallet, confirmed in block 1.
        let mut coinbase = payment_to(a.script_pubkey(), Amount::from_sat(5_000_000), 0);
        coinbase.input[0].previous_output = OutPoint::null();
        coinbase.input[0].script_sig = ScriptBuf::from_bytes(vec![0x51, 0x51]);
        let up = update(&wallet, 50, vec![coinbase], vec![]);
        wallet.apply_update(up).unwrap();
        let b = wallet.balance();
        assert_eq!(b.spendable, Amount::ZERO);
        assert_eq!(b.immature, Amount::from_sat(5_000_000));
        // Left to its own rule, never counted twice (review, L4).
        assert_eq!(b.confirming, Amount::ZERO);
        assert_eq!(b.not_spendable_yet(), Amount::from_sat(5_000_000));
        assert!(matches!(
            wallet.build_send(
                &seed(),
                &p2wsh_destination(),
                Amount::from_sat(10_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse
            ),
            Err(WalletError::InsufficientFunds { .. })
        ));
        // Well past 100 blocks deep: spendable.
        let up = update(&wallet, 200, vec![], vec![]);
        wallet.apply_update(up).unwrap();
        assert_eq!(wallet.balance().spendable, Amount::from_sat(5_000_000));
        assert_eq!(wallet.balance().immature, Amount::ZERO);
    }

    /// A payment from someone else is counted apart, and never spent,
    /// until it is 3 blocks deep: one block can be undone and the coins
    /// spent elsewhere by the payer, taking with them anything passed on.
    #[test]
    fn a_payment_from_others_is_spent_only_once_three_deep() {
        let mut wallet = regtest_wallet();
        let a = wallet.receive_address().unwrap();
        let funding = payment_to(a.script_pubkey(), Amount::from_sat(80_000), 1);
        let to = p2wsh_destination();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        for tip in 1..=2 {
            wallet
                .apply_update(update(&wallet, tip, vec![funding.clone()], vec![]))
                .unwrap();
            let b = wallet.balance();
            assert_eq!(b.spendable, Amount::ZERO, "{tip} deep");
            assert_eq!(b.confirming, Amount::from_sat(80_000));
            assert_eq!(b.not_spendable_yet(), Amount::from_sat(80_000));
            assert!(matches!(
                wallet.build_send(
                    &seed(),
                    &to,
                    Amount::from_sat(10_000),
                    rate,
                    HighFee::Refuse
                ),
                Err(WalletError::InsufficientFunds { .. })
            ));
        }
        wallet
            .apply_update(update(&wallet, 3, vec![], vec![]))
            .unwrap();
        let b = wallet.balance();
        assert_eq!(
            (b.spendable, b.confirming),
            (Amount::from_sat(80_000), Amount::ZERO)
        );
        let sent = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(10_000),
                rate,
                HighFee::Refuse,
            )
            .unwrap();
        verify_spend_of(&sent.tx, &funding);
    }

    /// Only the shallow coin is held back: a deep one beside it is spent,
    /// and change from this wallet's own payment can be spent once it is
    /// in a block (no one else could spend its inputs).
    #[test]
    fn deep_coins_and_own_change_are_spent_while_a_shallow_one_waits() {
        let (mut wallet, funding) = funded_wallet(100_000);
        let a = wallet.receive_address().unwrap();
        let to = p2wsh_destination();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        // Pay out of the deep coin; its change comes back.
        let first = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(30_000),
                rate,
                HighFee::Refuse,
            )
            .unwrap();
        verify_spend_of(&first.tx, &funding);
        wallet.record_broadcast(first.tx.clone(), 2_000).unwrap();
        // The payment and its change in block 4, a new payment from
        // someone else in block 4 too: both 1 deep.
        let shallow = payment_to(a.script_pubkey(), Amount::from_sat(500_000), 7);
        let mut cp = wallet.bdk().latest_checkpoint();
        cp = cp.insert(block(4));
        let mut tx_update = TxUpdate::default();
        for tx in [first.tx.clone(), shallow.clone()] {
            let anchor = ConfirmationBlockTime {
                block_id: block(4),
                confirmation_time: 1_700_000_100,
            };
            tx_update.anchors.insert((anchor, tx.compute_txid()));
            tx_update.txs.push(Arc::new(tx));
        }
        wallet
            .apply_update(Update {
                tx_update,
                chain: Some(cp),
                ..Default::default()
            })
            .unwrap();
        let b = wallet.balance();
        assert_eq!(b.confirming, Amount::from_sat(500_000));
        let change = b.spendable;
        assert!(change > Amount::from_sat(60_000), "{change}");
        // The change pays; the shallow 500,000 sat is never picked.
        let second = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(20_000),
                rate,
                HighFee::Refuse,
            )
            .unwrap();
        assert!(second
            .tx
            .input
            .iter()
            .all(|i| i.previous_output.txid == first.tx.compute_txid()));
        assert!(matches!(
            wallet.build_send(
                &seed(),
                &to,
                Amount::from_sat(200_000),
                rate,
                HighFee::Refuse
            ),
            Err(WalletError::InsufficientFunds { .. })
        ));
    }

    /// Confirms `txs` in a new block at `height`, the tip.
    fn confirm_at(wallet: &mut BtcWallet, height: u32, txs: Vec<Transaction>) {
        let mut cp = wallet.bdk().latest_checkpoint();
        for h in cp.height() + 1..=height {
            cp = cp.insert(block(h));
        }
        let mut tx_update = TxUpdate::default();
        for tx in txs {
            let anchor = ConfirmationBlockTime {
                block_id: block(height),
                confirmation_time: 1_700_000_000 + u64::from(height),
            };
            tx_update.anchors.insert((anchor, tx.compute_txid()));
            tx_update.txs.push(Arc::new(tx));
        }
        wallet
            .apply_update(Update {
                tx_update,
                chain: Some(cp),
                ..Default::default()
            })
            .unwrap();
    }

    /// Judged by who could have made the transaction, not by the address
    /// paid (review, M1): someone else paying a change address waits like
    /// any payment; this wallet paying itself doesn't.
    #[test]
    fn the_depth_rule_goes_by_who_made_the_transaction() {
        let (mut wallet, _) = funded_wallet(100_000);
        let change = wallet.change_address().unwrap();
        let from_others = payment_to(change.script_pubkey(), Amount::from_sat(70_000), 8);
        let own = wallet.receive_address().unwrap().to_string();
        let to_self = wallet
            .build_send(
                &seed(),
                &own,
                Amount::from_sat(40_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse,
            )
            .unwrap();
        wallet.record_broadcast(to_self.tx.clone(), 2_000).unwrap();
        confirm_at(
            &mut wallet,
            4,
            vec![from_others.clone(), to_self.tx.clone()],
        );
        let b = wallet.balance();
        assert_eq!(
            b.confirming,
            Amount::from_sat(70_000),
            "the change address paid by others"
        );
        assert_eq!(b.confirming_blocks_left, 2);
        // The payment to itself (receive address and change): spendable.
        assert_eq!(b.spendable, Amount::from_sat(100_000) - to_self.fee);
        let history = wallet.transactions();
        let flag = |txid: Txid| history.iter().find(|t| t.txid == txid).unwrap().confirming;
        assert!(flag(from_others.compute_txid()));
        assert!(!flag(to_self.tx.compute_txid()));
    }

    /// Change spent as soon as it confirms, again and again: each payment
    /// in the chain is this wallet's own, back to a deep coin, so none
    /// waits.
    #[test]
    fn a_chain_of_own_payments_keeps_its_change_spendable() {
        let (mut wallet, _) = funded_wallet(200_000);
        let to = p2wsh_destination();
        let rate = FeeRate::from_sat_per_vb_u32(2);
        for height in 4..=7 {
            let sent = wallet
                .build_send(
                    &seed(),
                    &to,
                    Amount::from_sat(10_000),
                    rate,
                    HighFee::Refuse,
                )
                .unwrap();
            wallet.record_broadcast(sent.tx.clone(), 2_000).unwrap();
            confirm_at(&mut wallet, height, vec![sent.tx]);
            let b = wallet.balance();
            assert_eq!(b.confirming, Amount::ZERO, "block {height}");
            assert!(b.spendable > Amount::ZERO);
        }
    }

    /// A coin that was deep enough goes back to waiting when a block is
    /// undone, and a payment reviewed before that isn't signed (review,
    /// L4, L5).
    #[test]
    fn a_reorg_sends_a_coin_back_to_waiting_and_stops_its_payment() {
        let (mut wallet, funding) = funded_wallet(60_000);
        let planned = wallet
            .plan_send(
                &p2wsh_destination(),
                Amount::from_sat(10_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse,
                None,
            )
            .unwrap();
        // A longer branch where the payment is only in its last block.
        let mut cp = wallet.bdk().latest_checkpoint();
        let fork = |h: u32| BlockId {
            height: h,
            hash: BlockHash::from_byte_array([0xb0 + h as u8; 32]),
        };
        for h in 1..=4 {
            cp = cp.insert(fork(h));
        }
        let mut tx_update = TxUpdate::default();
        tx_update.anchors.insert((
            ConfirmationBlockTime {
                block_id: fork(4),
                confirmation_time: 1_700_000_400,
            },
            funding.compute_txid(),
        ));
        wallet
            .apply_update(Update {
                tx_update,
                chain: Some(cp),
                ..Default::default()
            })
            .unwrap();
        let b = wallet.balance();
        assert_eq!(
            (b.spendable, b.confirming),
            (Amount::ZERO, Amount::from_sat(60_000))
        );
        assert!(matches!(
            wallet.sign_planned(&seed(), planned),
            Err(WalletError::NotDeepEnough)
        ));
    }

    /// Speeding a payment up never adds a coin that isn't deep enough
    /// (review, L4): with only a shallow one to add, it waits.
    #[test]
    fn a_speed_up_never_adds_a_shallow_coin() {
        let (mut wallet, funding) = funded_wallet(100_000);
        let a = wallet.receive_address().unwrap();
        let to = p2wsh_destination();
        // Nearly all of it, so a higher fee needs another coin.
        let first = wallet
            .build_send(
                &seed(),
                &to,
                Amount::from_sat(99_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse,
            )
            .unwrap();
        wallet.record_broadcast(first.tx.clone(), 2_000).unwrap();
        let shallow = payment_to(a.script_pubkey(), Amount::from_sat(1_000_000), 9);
        confirm_at(&mut wallet, 4, vec![shallow.clone()]);
        let rate = FeeRate::from_sat_per_vb_u32(40);
        assert!(wallet
            .bump_send(&seed(), first.tx.compute_txid(), rate, HighFee::Allow)
            .is_err());
        // Deep enough: then it may.
        confirm_at(&mut wallet, 6, vec![]);
        let bumped = wallet
            .bump_send(&seed(), first.tx.compute_txid(), rate, HighFee::Allow)
            .unwrap();
        let inputs: Vec<Txid> = bumped
            .tx
            .input
            .iter()
            .map(|i| i.previous_output.txid)
            .collect();
        assert!(inputs.contains(&funding.compute_txid()));
        assert!(inputs.contains(&shallow.compute_txid()));
    }

    /// A sale's address: new, never Receive's, never another sale's, and
    /// what reached it is told apart from the rest of the wallet.
    #[test]
    fn a_fresh_address_is_its_own_and_counts_what_reached_it() {
        let mut wallet = regtest_wallet();
        let receive = wallet.receive_address_text().unwrap();
        let (i1, sale1) = wallet.fresh_address().unwrap();
        let (i2, sale2) = wallet.fresh_address().unwrap();
        assert!(sale1 != receive && sale2 != receive && sale1 != sale2);
        assert_ne!(i1, i2);
        assert_eq!(
            wallet.receive_address_text().unwrap(),
            receive,
            "Receive keeps its own"
        );
        let script = |text: &str| {
            parse_address(text, BitcoinNetwork::Regtest)
                .unwrap()
                .script_pubkey()
        };
        // Receive is paid: it moves on, past the sale addresses.
        let to_receive = payment_to(script(&receive), Amount::from_sat(1_000), 1);
        let to_sale = payment_to(script(&sale1), Amount::from_sat(15_557), 2);
        confirm_at(&mut wallet, 1, vec![to_receive, to_sale.clone()]);
        let next = wallet.receive_address_text().unwrap();
        assert!(next != sale1 && next != sale2 && next != receive);
        assert_eq!(
            wallet.received_at(&sale1).unwrap(),
            [Received {
                txid: to_sale.compute_txid(),
                amount: Amount::from_sat(15_557),
                depth: 1,
                block_time: Some(1_700_000_001),
            }]
        );
        assert!(wallet.received_at(&sale2).unwrap().is_empty());
        confirm_at(&mut wallet, 3, vec![]);
        assert_eq!(wallet.received_at(&sale1).unwrap()[0].depth, 3);
        assert_eq!(wallet.address_at(i1).unwrap(), sale1);
        assert_ne!(wallet.address_at(i2).unwrap(), sale1);
        // Another coin's or network's address: refused, not "nothing".
        assert!(wallet.received_at("ltc1qnotours").is_err());
    }

    /// The wallet paying its own sale address is not a customer paying.
    #[test]
    fn the_wallets_own_payment_to_a_sale_address_does_not_count() {
        let (mut wallet, _) = funded_wallet(100_000);
        let (_, sale) = wallet.fresh_address().unwrap();
        let sent = wallet
            .build_send(
                &seed(),
                &sale,
                Amount::from_sat(20_000),
                FeeRate::from_sat_per_vb_u32(2),
                HighFee::Refuse,
            )
            .unwrap();
        wallet.record_broadcast(sent.tx.clone(), 2_000).unwrap();
        confirm_at(&mut wallet, 4, vec![sent.tx]);
        assert!(wallet.received_at(&sale).unwrap().is_empty());
    }

    /// The run of unused receive addresses, and what has ever paid one.
    #[test]
    fn the_unused_run_counts_from_the_last_paid_address() {
        let mut wallet = regtest_wallet();
        assert_eq!(wallet.unused_run(), 0);
        let receive = wallet.receive_address_text().unwrap();
        let (_, a) = wallet.fresh_address().unwrap();
        let (_, b) = wallet.fresh_address().unwrap();
        assert_eq!(wallet.unused_run(), 3);
        let script = |text: &str| {
            parse_address(text, BitcoinNetwork::Regtest)
                .unwrap()
                .script_pubkey()
        };
        confirm_at(
            &mut wallet,
            1,
            vec![payment_to(script(&a), Amount::from_sat(5_000), 1)],
        );
        assert_eq!(wallet.unused_run(), 1, "only b is after the last paid one");
        assert!(wallet.ever_paid(&a).unwrap());
        assert!(!wallet.ever_paid(&b).unwrap() && !wallet.ever_paid(&receive).unwrap());
    }

    /// The mark is in memory only: a reopened wallet is told again, and
    /// Receive then still skips the sale's address.
    #[test]
    fn a_sale_address_stays_apart_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.sqlite");
        let account = Bip84Account::from_seed(&seed(), Network::Regtest).unwrap();
        let (index, sale) = {
            let mut wallet = BtcWallet::open(&path, &account).unwrap();
            wallet.receive_address_text().unwrap();
            wallet.fresh_address().unwrap()
        };
        let mut wallet = BtcWallet::open(&path, &account).unwrap();
        wallet.keep_address_apart(index);
        let receive = wallet.receive_address_text().unwrap();
        let script = parse_address(&receive, BitcoinNetwork::Regtest)
            .unwrap()
            .script_pubkey();
        confirm_at(
            &mut wallet,
            1,
            vec![payment_to(script, Amount::from_sat(1_000), 1)],
        );
        assert_ne!(wallet.receive_address_text().unwrap(), sale);
        // And a new sale never gets it again.
        assert_ne!(wallet.fresh_address().unwrap().1, sale);
    }

    #[test]
    fn a_reorg_takes_back_a_confirmation() {
        let (mut wallet, funding) = funded_wallet(40_000);
        assert_eq!(wallet.balance().spendable, Amount::from_sat(40_000));
        // Another, longer branch replaces blocks 1 to 3; the payment is
        // not in it.
        let mut cp = wallet.bdk().latest_checkpoint();
        for h in 1..=4u8 {
            cp = cp.insert(BlockId {
                height: u32::from(h),
                hash: BlockHash::from_byte_array([0xa0 + h; 32]),
            });
        }
        wallet
            .apply_update(Update {
                chain: Some(cp),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(wallet.tip_height(), 4);
        assert_eq!(wallet.balance().spendable, Amount::ZERO);
        assert!(!wallet
            .transactions()
            .iter()
            .any(|t| t.txid == funding.compute_txid()
                && matches!(t.status, TxStatus::Confirmed { .. })));
    }

    #[test]
    fn an_update_that_does_not_connect_is_refused_and_changes_nothing() {
        let (mut wallet, _) = funded_wallet(40_000);
        // A lone block with no common ancestor with this wallet's chain.
        let stray = bdk_wallet::chain::CheckPoint::new(BlockId {
            height: 10,
            hash: BlockHash::from_byte_array([0xee; 32]),
        });
        assert!(matches!(
            wallet.apply_update(Update {
                chain: Some(stray),
                ..Default::default()
            }),
            Err(WalletError::Update(_))
        ));
        assert_eq!(wallet.tip_height(), 3);
        assert_eq!(wallet.balance().spendable, Amount::from_sat(40_000));
    }

    // --- Litecoin (phase 8, L2) -------------------------------------------

    pub(crate) fn ltc_account(network: Network) -> Bip84Account {
        Bip84Account::from_seed_for(&seed(), network, Coin::Litecoin).unwrap()
    }

    /// The first regtest address of `tests/vectors/ltc_bip84.json`.
    fn ltc_vector_address(network: &str) -> String {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/ltc_bip84.json")).unwrap();
        v[network]["addresses"][0]["address"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// A Litecoin wallet gives `ltc1`/`rltc1` addresses from the vectors,
    /// and every Bitcoin-only call refuses it, so no `bc1` string is ever
    /// shown for litecoin.
    #[test]
    fn a_litecoin_wallet_receives_at_its_own_addresses_only() {
        for (network, name) in [(Network::Regtest, "regtest"), (Network::Mainnet, "mainnet")] {
            let mut wallet = BtcWallet::open_in_memory(&ltc_account(network)).unwrap();
            assert_eq!(wallet.coin(), Coin::Litecoin);
            assert_eq!(
                wallet.receive_address_text().unwrap(),
                ltc_vector_address(name)
            );
            assert!(matches!(
                wallet.receive_address(),
                Err(WalletError::NotBitcoin)
            ));
            assert!(matches!(
                wallet.change_address(),
                Err(WalletError::NotBitcoin)
            ));
            // Anchored to Litecoin's genesis, not Bitcoin's.
            assert_eq!(
                wallet.bdk().latest_checkpoint().get(0).unwrap().hash(),
                LitecoinNetwork::for_keystead(network).genesis_hash()
            );
        }
        // A Bitcoin wallet's text is its usual address.
        let mut btc = regtest_wallet();
        assert_eq!(
            btc.receive_address_text().unwrap(),
            btc.receive_address().unwrap().to_string()
        );
    }

    /// A Litecoin payment is planned, signed with the Litecoin key and valid
    /// by the script rules (Litecoin's SegWit v0 signing is Bitcoin's); its
    /// payee is written as a Litecoin address.
    #[test]
    fn a_litecoin_send_is_signed_validly() {
        let mut wallet = BtcWallet::open_in_memory(&ltc_account(Network::Regtest)).unwrap();
        let own = parse_ltc_address(
            &wallet.receive_address_text().unwrap(),
            LitecoinNetwork::Regtest,
        )
        .unwrap();
        let funding = payment_to(own, Amount::from_sat(100_000), 1);
        // Litecoin's 2.5-minute blocks: 6 deep before it can be spent.
        let up = update(&wallet, 5, vec![funding.clone()], vec![]);
        wallet.apply_update(up).unwrap();
        assert_eq!(wallet.balance().spendable, Amount::ZERO);
        assert_eq!(wallet.balance().confirming, Amount::from_sat(100_000));
        let up = update(&wallet, 6, vec![], vec![]);
        wallet.apply_update(up).unwrap();
        assert_eq!(wallet.balance().spendable, Amount::from_sat(100_000));

        let payee = ScriptBuf::new_p2wsh(&bitcoin::WScriptHash::all_zeros());
        let to = ltc_address(&payee, LitecoinNetwork::Regtest).unwrap();
        assert!(to.starts_with("rltc1"));
        let rate = FeeRate::from_sat_per_vb_u32(2);
        let planned = wallet
            .plan_send(&to, Amount::from_sat(60_000), rate, HighFee::Refuse, None)
            .unwrap();
        assert_eq!(planned.to_text(), to);
        assert_eq!(*planned.to_script(), *payee);
        let sent = wallet.sign_planned(&seed(), planned).unwrap();
        assert_eq!(sent.to.text, to);
        assert!(sent
            .tx
            .output
            .iter()
            .any(|o| o.script_pubkey == payee && o.value == Amount::from_sat(60_000)));
        sent.tx
            .verify(|op| {
                (*op == OutPoint::new(funding.compute_txid(), 0)).then(|| funding.output[0].clone())
            })
            .unwrap();
        // Another phrase's seed is refused before signing.
        let again = wallet
            .plan_send(&to, Amount::from_sat(1_000), rate, HighFee::Refuse, None)
            .unwrap();
        assert!(matches!(
            wallet.sign_planned(&[9u8; 64], again),
            Err(WalletError::WrongSeed)
        ));
    }

    /// Each wallet refuses the other chain's addresses before anything is
    /// built.
    #[test]
    fn bitcoin_and_litecoin_wallets_refuse_each_others_addresses() {
        let rate = FeeRate::from_sat_per_vb_u32(2);
        let one = Amount::from_sat(10_000);
        let mut ltc = BtcWallet::open_in_memory(&ltc_account(Network::Regtest)).unwrap();
        let mut btc = regtest_wallet();
        let btc_text = btc.receive_address_text().unwrap();
        let ltc_text = ltc.receive_address_text().unwrap();
        assert!(matches!(
            ltc.plan_send(&btc_text, one, rate, HighFee::Refuse, None),
            Err(WalletError::LitecoinAddress(
                LitecoinAddressError::BitcoinAddress
            ))
        ));
        assert!(matches!(
            btc.plan_send(&ltc_text, one, rate, HighFee::Refuse, None),
            Err(WalletError::Address(AddressError::Invalid))
        ));
    }

    /// A Litecoin wallet file can't be opened as Bitcoin, nor the reverse,
    /// and the Bitcoin light client refuses a Litecoin wallet.
    #[test]
    fn litecoin_and_bitcoin_wallet_files_never_mix() {
        let dir = tempfile::tempdir().unwrap();
        let ltc_path = dir.path().join("ltc.sqlite");
        let btc_path = dir.path().join("btc.sqlite");
        let ltc = ltc_account(Network::Regtest);
        let btc = Bip84Account::from_seed(&seed(), Network::Regtest).unwrap();
        drop(BtcWallet::open(&ltc_path, &ltc).unwrap());
        drop(BtcWallet::open(&btc_path, &btc).unwrap());
        assert!(matches!(
            BtcWallet::open(&ltc_path, &btc),
            Err(WalletError::WrongWallet)
        ));
        assert!(matches!(
            BtcWallet::open(&btc_path, &ltc),
            Err(WalletError::WrongWallet)
        ));
        // Reopened as itself: fine.
        let wallet = BtcWallet::open(&ltc_path, &ltc).unwrap();
        let config = crate::sync::KyotoConfig::for_network(
            wallet.network(),
            crate::sync::StartFrom::JustCreated,
        );
        assert!(matches!(
            crate::sync::KyotoSource::new(&wallet, config),
            Err(crate::sync::SyncError::NotBitcoin)
        ));
    }
}
