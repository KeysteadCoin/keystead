//! Solana self-custody for Keystead (ADR 0091). Phase 8: keys and
//! addresses (S1), balances from several providers, two agreeing (S2);
//! sending comes next.
//!
//! - [`keys`]: SLIP-0010 ed25519 keys from the wallet's 64-byte recovery
//!   seed, on Phantom's path `m/44'/501'/0'/0'`, and the restore scan's
//!   older candidates.
//! - [`address`]: checking a Solana address before any money moves to it.
//! - [`network`]: which Solana cluster each Keystead network uses (devnet
//!   only until the separate review).
//! - [`rpc`]: balances from independent JSON-RPC providers, two agreeing;
//!   a recent blockhash, and sending.
//! - [`transfer`]: a SOL payment, built and signed (S3).
//! - [`history`]: reading which transactions touched an address and what
//!   each did to its balance.

pub mod address;
pub mod history;
pub mod keys;
pub mod network;
pub mod rpc;
pub mod transfer;

pub use address::{address_warning, parse_address, AddressError, AddressWarning, SolAddress};
pub use keys::{
    restore_candidates, KeyError, RestoreCandidate, SolKeypair, MAX_RESTORE_ACCOUNTS, SEED_LEN,
    STANDARD_PATH,
};
pub use network::{cluster_for, Cluster, NetworkError};
pub use rpc::{BalanceError, BalanceReading, Https, Provider, RpcError, SolRpc, Transport};
pub use transfer::{SignedTransfer, Transfer, TransferError, FEE_PER_SIGNATURE};
