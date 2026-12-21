//! Ethereum and USDC self-custody for Keystead (ADR 0098). Phase 8: keys
//! and addresses (stage 1), balances from several providers, two agreeing
//! (stage 2, ADR 0060); signing comes next.
//!
//! - [`keys`]: secp256k1 keys from the wallet's 64-byte recovery seed, on
//!   MetaMask's path `m/44'/60'/0'/0/i`.
//! - [`address`]: checking an Ethereum address (EIP-55) before any money
//!   moves to it.
//! - [`network`]: which Ethereum network each Keystead network uses
//!   (Sepolia only until the separate review), and its pinned USDC
//!   contract.
//! - [`rpc`]: ETH and USDC balances at the finalized block, from
//!   independent JSON-RPC providers, two agreeing.
//! - [`amount`]: wei and USDC units.
//! - [`tx`]: the EIP-1559 transaction, encoded and signed.
//! - [`transfer`]: ETH and USDC payments, their fees, and the wallet's own
//!   payments that aren't final yet.

pub mod address;
pub mod amount;
pub mod keys;
pub mod network;
pub mod rpc;
pub mod transfer;
pub mod tx;

pub use address::{parse_address, AddressError, AddressWarning, EthAddress, ParsedAddress};
pub use amount::{UsdcUnits, Wei, USDC_DECIMALS, WEI_PER_ETH};
pub use keys::{EthKey, KeyError, MAX_ACCOUNT, SEED_LEN};
pub use network::{chain_for, EthChain, NetworkError};
pub use rpc::{
    BalanceError, Balances, Block, Code, EthRpc, Https, LogError, Provider, Receipt, RpcError,
    TransferLogs, Transport, UsdcTransfer, MAX_LOG_WINDOW,
};
pub use transfer::{
    fee_limit, Asset, FeeQuote, Fees, OwnSend, Payment, PaymentError, Speed, ETH_GAS, GWEI,
    HIGH_FEE_FLOOR, MAX_FEE_PER_GAS, USDC_GAS,
};
pub use tx::{Eip1559, SignError, SignedTx};
