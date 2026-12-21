//! Walking a branch of headers without their proofs (headers-first
//! presync, ADR 0074): every header rule but the proof of work
//! ([`crate::validate::check_header_rules`]), the ancestry rolled forward
//! header by header, and the work the branch adds (§6.1, from headers
//! alone). No proof-of-work engine is involved: a branch can be weighed
//! before anything costly is spent on it.

use std::collections::BTreeMap;

use keystead_common::Hash256;
use primitive_types::{U256, U512};

use crate::block::{BlockHeader, PowProof};
use crate::error::BlockError;
use crate::multi::{seed_height, Ancestry, PowEngines};
use crate::params::Params;
use crate::pow::{HeaderInfo, MEDIAN_TIME_SPAN};
use crate::validate::{check_header_rules, header_work, HeaderContext};

/// A branch being walked from a known block (the fork point).
#[derive(Clone, Debug)]
pub struct BranchCheck {
    fork_height: u64,
    parent: BlockHeader,
    /// The parent's id (ADR 0114): its commitment while it is format 4,
    /// otherwise covering its proof, which bare headers carry as a digest.
    parent_id: Hash256,
    parent_height: u64,
    /// The next header's ancestry.
    ancestry: Ancestry,
    /// The last ancestors' times and bits, ending at the parent (median
    /// time past).
    recent: Vec<HeaderInfo>,
    /// The branch's own ids at RandomX seed heights (multiples of
    /// 2,048), for the native seeds of headers further on.
    seed_hashes: BTreeMap<u64, Hash256>,
    /// The work the branch has added since the fork point.
    work: U512,
    count: u64,
}

impl BranchCheck {
    /// Starts after `parent` (id `parent_id`), a block the caller knows at
    /// `parent_height`, with the ancestry of its child and its last
    /// ancestors (ending at `parent`), as the caller's chain gives them.
    pub fn new(
        parent: BlockHeader,
        parent_id: Hash256,
        parent_height: u64,
        ancestry: Ancestry,
        mut recent: Vec<HeaderInfo>,
    ) -> Self {
        if recent.len() > MEDIAN_TIME_SPAN {
            recent.drain(..recent.len() - MEDIAN_TIME_SPAN);
        }
        BranchCheck {
            fork_height: parent_height,
            parent,
            parent_id,
            parent_height,
            ancestry,
            recent,
            seed_hashes: BTreeMap::new(),
            work: U512::zero(),
            count: 0,
        }
    }

    /// Checks the next header of the branch, whose proof has digest
    /// `proof_digest` ([`PowProof::digest`]; the proof itself isn't needed),
    /// and adds its work. `seed_below` gives the id at a height at or below
    /// the fork point on the caller's chain (a native seed the branch
    /// shares). Returns the work the header adds. On an error the walk is
    /// unchanged.
    pub fn push(
        &mut self,
        header: &BlockHeader,
        proof_digest: &Hash256,
        now: u64,
        params: &Params,
        seed_below: &dyn Fn(u64) -> Option<Hash256>,
    ) -> Result<U256, BlockError> {
        let height = self.parent_height + 1;
        let native_seed = self.native_seed(seed_below)?;
        let context = HeaderContext {
            recent: &self.recent,
            ancestry: &self.ancestry,
            native_seed,
        };
        check_header_rules(header, &self.parent_id, &context, now, params)?;
        let work = header_work(
            header,
            &self.parent,
            self.parent_height,
            &self.ancestry,
            params,
        )?;
        let mut ancestry = self.ancestry.clone();
        ancestry.advance(header, height, &native_seed)?;
        let id = crate::block::block_id(header, proof_digest);
        // Nothing can fail from here: the walk moves on.
        self.ancestry = ancestry;
        self.recent.push(HeaderInfo::from(header));
        if self.recent.len() > MEDIAN_TIME_SPAN {
            self.recent.remove(0);
        }
        if height.is_multiple_of(crate::multi::SEED_EPOCH) {
            self.seed_hashes.insert(height, id);
        }
        self.work += U512::from(work);
        self.parent = *header;
        self.parent_id = id;
        self.parent_height = height;
        self.count += 1;
        Ok(work)
    }

    /// Checks the proof of the header that would come next, in the context
    /// the node's own chain gives it (`check_header_contextual`'s second
    /// half). The walk doesn't move: [`Self::push`] the header after.
    /// Returns the work output (ADR 0114).
    pub fn check_next_proof(
        &self,
        header: &BlockHeader,
        proof: &PowProof,
        engines: &mut dyn PowEngines,
        params: &Params,
        seed_below: &dyn Fn(u64) -> Option<Hash256>,
    ) -> Result<crate::multi::WorkOutput, BlockError> {
        let native_seed = self.native_seed(seed_below)?;
        crate::multi::check_proof(
            header,
            proof,
            self.ancestry.height,
            &native_seed,
            &self.ancestry.seeds,
            engines,
            params,
        )
    }

    /// The native RandomX seed of the next header.
    fn native_seed(
        &self,
        seed_below: &dyn Fn(u64) -> Option<Hash256>,
    ) -> Result<Hash256, BlockError> {
        let target = seed_height(self.parent_height + 1);
        if target > self.fork_height {
            self.seed_hashes.get(&target).copied()
        } else {
            seed_below(target)
        }
        // A caller that can't give its own chain's hash: refuse rather than
        // guess (never the header's fault, so never a ban).
        .ok_or_else(|| BlockError::PowEngine("a native seed below the fork is unknown".into()))
    }

    /// The work the branch has added since the fork point.
    pub fn work(&self) -> U512 {
        self.work
    }

    /// Headers checked so far.
    pub fn len(&self) -> u64 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The branch's last header and its height.
    pub fn tip(&self) -> (&BlockHeader, u64) {
        (&self.parent, self.parent_height)
    }

    /// The id of the branch's last header (ADR 0114).
    pub fn tip_id(&self) -> Hash256 {
        self.parent_id
    }

    /// The height of the header that would come next: the one its proof
    /// is checked at.
    pub fn next_height(&self) -> u64 {
        self.ancestry.height
    }

    /// The fork point's height.
    pub fn fork_height(&self) -> u64 {
        self.fork_height
    }

    /// The ancestry of the block after the branch's tip.
    pub fn ancestry(&self) -> &Ancestry {
        &self.ancestry
    }
}
