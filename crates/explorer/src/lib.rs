//! Keystead's read-only query layer for the public web explorer, and the
//! public HTTP API keysteadcoin.com reads (`kstd-public-api`; contract in
//! `docs/design/public-api.md`).
//!
//! Read-only by construction: it reads a node over the node's local
//! JSON-RPC (read-only calls only) and holds no keys, wallet or write path.
//! It never depends on `keystead-node`, `keystead-wallet-core` or anything
//! else that handles keys (engineering-rules.md, Component boundaries).

pub mod api;
pub mod backend;
pub mod http;
pub mod index;
pub mod lanes;
pub mod pools;
pub mod route;
