//! Shared types for every Keystead crate: amounts, fixed-point math, hashes,
//! canonical serialization, and address encoding.

pub mod address;
pub mod amount;
pub mod codec;
pub mod fixed;
pub mod hash;
pub mod hll;
pub mod netstats;
pub mod quorum;
pub mod relay;
#[cfg(feature = "rpc-server")]
pub mod rpc_server;

pub use amount::{Amount, COIN, MAX_SUPPLY};
pub use codec::{Decode, DecodeError, Encode, Reader};
pub use hash::Hash256;
