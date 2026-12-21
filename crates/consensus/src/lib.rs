//! Keystead consensus rules. The written spec in `docs/spec/` is the source
//! of truth; this crate implements it.
//!
//! Determinism: no floating point, no system time (callers pass `now`), no
//! randomness, and no iteration over unordered maps.

pub mod activation;
pub mod auxpow;
pub mod beacon;
pub mod block;
pub mod bls;
pub mod branch;
pub mod chunks;
pub mod delegation;
pub mod error;
pub mod ffg;
pub mod ffg_state;
pub mod filter;
pub mod hashlock;
pub mod monero;
pub mod multi;
pub mod params;
pub mod pow;
pub mod reward;
pub mod seeds;
pub mod stake;
pub mod stake_root;
pub mod subsidy;
pub mod tx;
pub mod validate;
pub mod vote;

pub use block::{merkle_root, Block, BlockHeader};
pub use error::{BlockError, TxError};
pub use params::{Network, Params};
pub use tx::{
    Branch, DataBytes, ExtensionOutput, IndexedSig, LockHash, OutPoint, OutputKind, Policy,
    SpendCondition, SpendPath, Tx, TxExtension, TxIn, TxOut, Witness, TX_VERSION_EXTENSIONS,
};
pub use validate::{MemoryUtxos, UtxoEntry, UtxoView};
