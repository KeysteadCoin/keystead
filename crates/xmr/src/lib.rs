//! Monero self-custody for Keystead (ADR 0059, ADR 0098). Phase 8, XMR
//! stage 1: the account's keys from the recovery seed, and its addresses
//! and subaddresses from monero-oxide (pinned; its changes since the audit
//! reviewed, ADR 0098 "XMR: checked before code").
//!
//! - [`keys`]: Cake Wallet's BIP-39 scheme, `m/44'/128'/0'/0/0`.
//! - [`address`]: the wallet's addresses, and checking one before paying.
//! - [`network`]: which Monero network each Keystead network uses
//!   (stagenet until the separate review).
//! - [`node`], [`transport`]: the nodes the chain is read from (stage 2);
//!   `tls`: pinned HTTPS to mainnet's public nodes (mainnet transport
//!   still an open decision).
//! - [`send`]: choosing inputs and their rings, signing a payment (stage
//!   3), checked as monero-oxide's send-path review asked.
//! - [`start`]: where a new wallet starts scanning (ADR 0059 #5).
//! - [`scan`]: following the chain and finding the wallet's money with its
//!   view key, checked as monero-oxide's review asked (stage 2).

// The key types here print their bytes if formatted (curve25519-dalek's and
// monero-oxide's `Scalar` derive `Debug`): no `dbg!` anywhere in this crate.
#![deny(clippy::dbg_macro)]

pub mod address;
pub mod export;
mod keyimage;
pub mod keys;
pub mod network;
pub mod node;
pub mod scan;
pub mod send;
pub mod start;
#[cfg(feature = "net")]
pub mod tls;
#[cfg(feature = "net")]
pub mod transport;

pub use address::{parse_address, AddressError, XmrAccount, XmrAddress};
pub use export::{ExportContents, ExportError};
pub use keys::{KeyError, XmrKeys, SEED_LEN};
/// The block type a [ChainSource] hands out, for sources outside this crate.
pub use monero_interface::ScannableBlock;
pub use network::{network_for, MoneroNetwork, NetworkError, XMR_MAINNET_ENABLED};
#[cfg(feature = "net")]
pub use node::Node;
pub use node::{
    check_own_node_url, default_nodes, trust_of, ChainSource, NodeError, NodeInfo, NodeUrlError,
    Priority, Trust, BATCH, MAX_NODE_URL, OWN_NODE,
};
pub use scan::{
    Balance, Lock, Owned, ScanState, Step, SyncError, CONFIRMATIONS, MINER_CONFIRMATIONS,
    TIME_LOCK_LEEWAY,
};
pub use send::{
    allow_ring_retry, choose_inputs, fee_bound, fee_rate, fee_rate_capped, give_up, gone,
    least_fee, live_given_up, mark_pending, plan_payment, publish, release_pending, sign_payment,
    sign_planned, spendable_in_one, Inputs, Plan, SendError, SignedXmr, MAX_FEE,
};
