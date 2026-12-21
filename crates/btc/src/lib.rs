//! Bitcoin self-custody for Keystead (ADR 0011, ADR 0088).
//!
//! - [`keys`]: BIP84 keys from the wallet's 64-byte recovery seed.
//! - [`network`]: which Bitcoin network each Keystead network uses.
//! - [`address`]: per-network address checks that refuse other chains.
//! - [`fee`]: fee-rate bounds and the absolute high-fee guard.
//! - [`wallet`]: the BDK wallet (balance, history, receive, send), stored
//!   in SQLite with no private key on disk.
//! - [`sync`]: compact-block-filter sync (BIP157/158) behind a trait.
//! - [`htlc`]: the hash time-locked contract for KSTD<->BTC swaps.
//! - [`watch`]: watching swap contracts with the same light client.
//! - [`mempool`]: our swap locks' spends in other nodes' mempools (pinning).
//!
//! Design: `docs/design/btc-wallet.md`. No UI code; wallet-core will wire
//! this in, behind its spending-safety rules.

pub mod address;
pub mod dogecoin;
pub mod fee;
pub mod htlc;
pub mod keys;
pub mod litecoin;
pub mod ltc_sync;
pub mod mempool;
pub mod network;
pub mod sync;
#[cfg(feature = "test-util")]
pub mod testing;
pub mod wallet;
pub mod watch;

pub use address::{parse_address, AddressError};
pub use dogecoin::{
    doge_address, parse_doge_address, DogeAccount, DogeAddressError, DogeChain, DogeNetworkError,
    DogecoinNetwork,
};
pub use fee::{
    clamp_fee_rate, estimate_fee_rate, fee_limit, next_bump, HighFee, FEE_ESTIMATE_BLOCKS,
    MAX_FEE_RATE, MIN_FEE_RATE,
};
pub use htlc::{Htlc, HtlcError, HtlcFunding, HtlcKey, HtlcParams, HtlcSecret, HtlcTimelock};
pub use keys::{Bip84Account, KeyError, SEED_LEN};
pub use litecoin::{
    ltc_address, ltc_network_for, ltc_network_with, parse_ltc_address, LitecoinAddressError,
    LitecoinNetwork, LtcNetworkError, LTC_MAINNET_ENABLED,
};
pub use mempool::{
    revealed_secret, CoreRpc, Esplora, MempoolError, MempoolReport, MempoolSource, MempoolTarget,
    MempoolTransport, MempoolWatch,
};
pub use network::{bitcoin_network, coin_type_of, Coin, TESTNET_BITCOIN_NETWORK};
pub use sync::{
    estimate_fee, restore_checkpoint, restore_from, sync_once, sync_once_watching, ChainSource,
    ChainUpdate, FeeEstimate, FeeSource, KyotoConfig, KyotoSource, LightClientWarning, StartFrom,
    SyncError, SyncHealth, SyncProgress,
};
pub use wallet::{
    confirmations_needed, data_outputs, inner_network, BtcBalance, BtcTransaction, BtcWallet,
    Payee, PlannedSend, Received, SignedSend, TxStatus, WalletError, MAX_DATA_LEN,
};
pub use watch::{HtlcWatchList, WatchError, WatchedFunding, WatchedHtlc, WatchedSpend};

// The Bitcoin types this crate's API speaks in (amounts in satoshis as
// `Amount`, fee rates, addresses), so callers use the same versions.
pub use bitcoin;
// The peer type of [`KyotoConfig::peers`], so callers can name their own
// node (regtest, or Advanced mode) without depending on the light client.
pub use bdk_kyoto::TrustedPeer;
