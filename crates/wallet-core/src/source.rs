//! Where the wallet gets chain data from.
//!
//! The wallet only ever asks for headers, block filters, the few blocks
//! whose filters match, and to broadcast. That is exactly what a light
//! client can obtain from untrusted servers, so the same wallet logic runs
//! against an embedded full node today and a light backend later.

use keystead_common::Hash256;
use keystead_consensus::block::DigestedHeader;
use keystead_consensus::ffg::Evidence;
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::{Block, OutPoint, Tx};

/// When an Unbonding output may be spent under finality's rule
/// (`docs/spec/finality.md` §2, D2), on top of the height rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Withdrawable {
    /// The rule no longer holds it back.
    Free,
    /// From this finality epoch on.
    At(u64),
    /// Its stakes haven't left the exit queue: no epoch yet.
    Pending,
    /// The source can't tell (a light client before it derives the
    /// finality state): the wallet assumes the earliest it could be.
    Unknown,
    /// Not in the coin set at the source's tip, though the wallet saw no
    /// block spend it: burned (`finality.md` §8), when its key is.
    Gone,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(pub String);

pub trait ChainSource {
    /// Height and hash of the best block.
    fn tip(&self) -> Result<(u64, Hash256), SourceError>;
    /// Hash of the best-chain block at `height`, if the chain is that long.
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError>;
    /// The header of block `hash`, with its proof's digest, so its id can
    /// be checked (ADR 0114).
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError>;
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError>;
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError>;
    /// True if the block's transactions were cancelled by the votes in the
    /// block after it. A cancelled block stays in the chain, but nothing in
    /// it happened: the wallet must forget what it recorded from it.
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError>;
    /// Transactions waiting for a block, so the wallet can show a payment
    /// on its way before it confirms. These are unverified hearsay: the
    /// wallet only ever displays them as "waiting for confirmation" and
    /// never counts them as money it has.
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError>;
    /// Submits a transaction to the network and returns its id.
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError>;
    /// When the Unbonding output `outpoint` may be spent under finality's
    /// rule, as far as this source knows.
    fn withdrawable(&self, _outpoint: &OutPoint) -> Result<Withdrawable, SourceError> {
        Ok(Withdrawable::Unknown)
    }
    /// The evidence a block carries (`finality.md` §8). No filter covers
    /// it, so the wallet asks for every block it doesn't fetch whole, to
    /// learn of burns of its own keys. Default: none known (a light client
    /// stops at blocks with evidence until it checks them itself, f7).
    ///
    /// The wallet takes the answer as given, so only a source that has
    /// checked the evidence may implement this: today only the embedded
    /// full node. Evidence proven only to be in a block isn't checked (f7
    /// review M3): such a source gives none, and the wallet learns of burns
    /// from [`Self::burned_keys`]. Otherwise a source could show a user's
    /// stakes and unlocking coins as "burned" (f4 review M3).
    fn evidence(&self, _hash: &Hash256) -> Result<Vec<Evidence>, SourceError> {
        Ok(Vec::new())
    }
    /// Every finality key burned on the chain up to block `at` (§8), as
    /// checked state shows it: the full node's, or the light client's own
    /// derivation (at its latest period start at or below `at`). The
    /// wallet asks at its scan point and records them there, so a reorg
    /// below that point removes them with it. `None`: not known (`at` not
    /// on the source's chain, or no checked state).
    fn burned_keys(&self, _at: &Hash256) -> Result<Option<Vec<[u8; 48]>>, SourceError> {
        Ok(None)
    }
}
