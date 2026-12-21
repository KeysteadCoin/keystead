//! Keystead light client (ADR 0034): follows the chain from untrusted full
//! nodes without downloading it, and checks everything they say.
//!
//! - [`headers::HeaderChain`]: every header checked as a full node would
//!   (link, version, difficulty, timestamps, proof of work,
//!   the vote-timeout work rule), stored on disk, most work wins.
//!
//! It holds no keys and has no UI.

pub mod branch;
pub mod derive;
pub mod headers;
pub mod peer;
pub mod source;
pub mod stakes;
pub mod votes;

pub use headers::HeaderChain;
pub use source::LightSource;

#[derive(Debug, thiserror::Error)]
pub enum LightError {
    /// A peer sent something that breaks the rules: it is dropped.
    #[error("a node sent invalid data: {0}")]
    Invalid(String),
    /// This computer couldn't check a proof of work (it couldn't build a
    /// RandomX cache or a KawPow context: memory). Not the node's fault:
    /// the sync stops with this, and no node is blamed.
    #[error("this computer couldn't check a proof of work: {0}")]
    Resource(String),
    /// A header whose parent is unknown: not wrong, just not connectable
    /// yet (or from a branch we never saw).
    #[error("a header does not connect to any known header")]
    Orphan,
    #[error("header store error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("header store is damaged: {0}")]
    Corrupt(String),
    #[error("the header store belongs to a different network")]
    WrongNetwork,
    /// Written under older rules (stored chain work, tables): never read
    /// as is. The app sets it aside and starts a new one.
    #[error("the header store is from an older version")]
    Outdated,
    /// The network did not answer in time, or no usable node is connected.
    #[error("{0}")]
    Network(String),
}
