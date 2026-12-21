//! `kstd-exchange`: an exchange's KSTD hot wallet beside a `kstd-node`
//! (`docs/exchange/kstd-exchange.md`).
//!
//! **Whose keys.** The exchange runs this with its own seed. Keystead ships
//! the program and never sees, holds or can recover an exchange's keys.
//!
//! - Keys and signing are wallet-core's (engineering-rules.md, Component
//!   boundaries): the seed sits in its Argon2id keystore, addresses come
//!   from its HD derivation and its address encoding, byte for byte the
//!   desktop wallet's (`docs/exchange/address-vectors.json`).
//! - The node holds no keys: this talks to it over its RPC (from M2).
//! - It doesn't use the desktop `Wallet` (owner, 2026-11-27): an exchange
//!   pays new addresses all day, so the consumer wallet's 24-hour wait would
//!   block it; the adapter has caps of its own instead (M3).

pub mod addresses;
pub mod methods;
pub mod node;
pub mod password;
pub mod scanner;
pub mod seed;
pub mod server;
pub mod state;
pub mod status;
pub mod withdraw;
