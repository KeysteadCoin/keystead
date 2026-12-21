//! Where work comes from and where found blocks go.

use keystead_common::Hash256;
use keystead_consensus::{Block, LockHash};

#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    /// The node won't build a block of this algorithm now: it has 40 of
    /// the last 100 blocks while the cap is in force (multi-algo §7).
    /// Typed so a front end can name the lane and point to one with room
    /// instead of showing the node's text; the miner retries by itself, so
    /// mining resumes when the share drops. Worded as the node's
    /// `TemplateError::Capped`, which the pool server matches on.
    #[error("algorithm {0} has 40 of the last 100 blocks while the cap is in force; wait, or mine another")]
    Capped(u8),
    /// Anything else, in words.
    #[error("{0}")]
    Other(String),
}

/// A supplier of blocks to mine: an in-process node, or a node over RPC.
/// (A pool will be a third implementation.)
pub trait WorkSource: Send + Sync {
    /// Hash of the current best block. Work built on anything else is stale.
    fn tip(&self) -> Result<Hash256, WorkError>;
    /// Height of the current best block, where the source is a separate
    /// process whose work is checked against it (pentest F-32: a KawPow
    /// template's height picks a resource-hungry epoch). `None` for a
    /// source in this process, whose work needs no such check.
    fn tip_height(&self) -> Result<Option<u64>, WorkError> {
        Ok(None)
    }
    /// A complete block of algorithm `algo` (multi-algo §1) on the current
    /// tip, paying `finder`, with every field set except a valid nonce (and
    /// for RandomX, the seed in `extra`).
    fn template(&self, finder: LockHash, algo: u8) -> Result<Block, WorkError>;
    /// Hands back a block whose hash meets its target (for a pool, a share
    /// meeting [`WorkSource::share_target`]).
    fn submit(&self, block: &Block) -> Result<(), WorkError>;

    /// For a pool: the target a nonce must meet to be handed back for
    /// `block`, its share target. The engine never uses one harder than
    /// the block's own, and keeps mining the job after each share. `None`
    /// (a node): the block's own target, and the job ends at a win.
    fn share_target(&self, _block: &Block) -> Option<primitive_types::U256> {
        None
    }

    /// Where nonces start: a pool gives each connection its own range (its
    /// prefix in the nonce's top bits), so two miners never send the same
    /// share. 0 for a node.
    fn nonce_base(&self) -> u64 {
        0
    }
}
