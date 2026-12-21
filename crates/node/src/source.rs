//! Lets a wallet use this node, running in the same process, as its source
//! of chain data. The node has already fully validated everything it hands
//! out; the wallet still checks filters against headers, exactly as it
//! would with an untrusted server.

use std::sync::Arc;

use keystead_common::Hash256;
use keystead_consensus::block::DigestedHeader;
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::{Block, Tx};
use keystead_wallet_core::{ChainSource, SourceError};

use crate::node::{lock, Node};

pub struct NodeSource(pub Arc<Node>);

fn failed(e: impl ToString) -> SourceError {
    SourceError(e.to_string())
}

impl ChainSource for NodeSource {
    fn evidence(
        &self,
        hash: &Hash256,
    ) -> Result<Vec<keystead_consensus::ffg::Evidence>, SourceError> {
        Ok(lock(&self.0.chain)
            .block(hash)
            .map_err(failed)?
            .map(|block| block.evidence)
            .unwrap_or_default())
    }

    fn burned_keys(&self, at: &Hash256) -> Result<Option<Vec<[u8; 48]>>, SourceError> {
        let chain = lock(&self.0.chain);
        if !chain.is_active(at) {
            return Ok(None);
        }
        let state = chain.finality_state_at(at).map_err(failed)?;
        Ok(Some(state.banned.into_iter().collect()))
    }

    fn withdrawable(
        &self,
        outpoint: &keystead_consensus::OutPoint,
    ) -> Result<keystead_wallet_core::source::Withdrawable, SourceError> {
        use keystead_wallet_core::source::Withdrawable;
        let chain = lock(&self.0.chain);
        if chain.utxo(outpoint).map_err(failed)?.is_none() {
            return Ok(Withdrawable::Gone);
        }
        let state = chain.finality_state().map_err(failed)?;
        Ok(match state.unbonding.get(outpoint) {
            None => Withdrawable::Free,
            Some(u) if u.withdrawable_epoch == keystead_consensus::ffg_state::UNSET => {
                Withdrawable::Pending
            }
            Some(u) => Withdrawable::At(u.withdrawable_epoch),
        })
    }

    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        let chain = lock(&self.0.chain);
        Ok((chain.height(), chain.tip_hash()))
    }

    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        Ok(lock(&self.0.chain).hash_at(height))
    }

    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        Ok(lock(&self.0.chain).entry(hash).map(|e| DigestedHeader {
            header: e.header,
            proof_digest: e.proof_digest,
        }))
    }

    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        Ok(self.block(hash)?.map(|b| BlockFilter::for_block(&b)))
    }

    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        lock(&self.0.chain).block(hash).map_err(failed)
    }

    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        lock(&self.0.chain).body_voided(hash).map_err(failed)
    }

    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        Ok(lock(&self.0.mempool).transactions())
    }

    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.0.submit_tx(tx.clone(), None).map_err(failed)
    }
}
