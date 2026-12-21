//! What a release puts in its parameters (ADR 0066 #5): the
//! assumed checkpoint (header-v4 §4.1) and the minimum chain work (ADR
//! 0072), read from this node's own active chain. Read-only: the values
//! go into `crates/consensus/src/params.rs` only by the owner's hand.

use keystead_common::{Amount, Hash256};
use keystead_consensus::stake_root::StakeRoot;
use primitive_types::U512;

use crate::chain::{Chain, ChainError};

/// How far below the tip a checkpoint that isn't final must be. A release
/// pins it for good, so it has to be history no ordinary reorganisation
/// reaches; a final height needs no depth.
pub const MIN_CHECKPOINT_DEPTH: u64 = 100;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CheckpointError {
    #[error("height {height} isn't at a voter period's start (a multiple of {period} above 0)")]
    NotPeriodStart { height: u64, period: u64 },
    #[error("height {height} is beyond the chain tip ({tip})")]
    AboveTip { height: u64, tip: u64 },
    #[error(
        "height {height} isn't final and is only {depth} blocks below the tip; \
         a checkpoint needs finality or at least {MIN_CHECKPOINT_DEPTH}"
    )]
    TooShallow { height: u64, depth: u64 },
    #[error(
        "no voter period's start is final or at least {MIN_CHECKPOINT_DEPTH} blocks \
         below the tip ({tip}) yet"
    )]
    ChainTooShort { tip: u64 },
    #[error("{0}")]
    Chain(String),
}

impl From<ChainError> for CheckpointError {
    fn from(e: ChainError) -> Self {
        CheckpointError::Chain(e.to_string())
    }
}

/// Which height to use, and whether it is final. `requested` is checked;
/// without one, the latest final voter-period start is preferred, then the
/// latest one at least [`MIN_CHECKPOINT_DEPTH`] below the tip.
pub fn pick_height(
    requested: Option<u64>,
    tip: u64,
    final_height: u64,
    voter_period: u64,
) -> Result<(u64, bool), CheckpointError> {
    let period = voter_period.max(1);
    // A finalized checkpoint above the active tip says nothing about it.
    let final_height = final_height.min(tip);
    match requested {
        Some(height) => {
            if height == 0 || height % period != 0 {
                return Err(CheckpointError::NotPeriodStart { height, period });
            }
            if height > tip {
                return Err(CheckpointError::AboveTip { height, tip });
            }
            let is_final = height <= final_height;
            let depth = tip - height;
            if !is_final && depth < MIN_CHECKPOINT_DEPTH {
                return Err(CheckpointError::TooShallow { height, depth });
            }
            Ok((height, is_final))
        }
        None => {
            let finalized = final_height / period * period;
            if finalized > 0 {
                return Ok((finalized, true));
            }
            let deep = tip.saturating_sub(MIN_CHECKPOINT_DEPTH) / period * period;
            if deep == 0 {
                return Err(CheckpointError::ChainTooShort { tip });
            }
            Ok((deep, false))
        }
    }
}

/// Everything a release's `assumed_checkpoint` and `min_chain_work` need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCheckpoint {
    pub network: &'static str,
    pub height: u64,
    pub hash: Hash256,
    /// The root governing votes in the checkpoint's period: the one fixed
    /// at the period before's first block (`AssumedCheckpoint::root`).
    pub root: StakeRoot,
    /// What the checkpoint block's own coinbase issued.
    pub issued: Amount,
    /// The active chain's work up to and including the checkpoint block.
    pub chain_work: U512,
    pub is_final: bool,
    pub tip: u64,
    pub final_height: u64,
}

/// The checkpoint at `requested` (or the default height) on `chain`'s
/// active chain.
pub fn release_checkpoint(
    chain: &Chain,
    requested: Option<u64>,
) -> Result<ReleaseCheckpoint, CheckpointError> {
    let params = chain.params();
    let tip = chain.height();
    let final_height = chain.own_final_height()?;
    let (height, is_final) = pick_height(requested, tip, final_height, params.voter_period)?;
    let corrupt = || CheckpointError::Chain("active chain has a gap".into());
    let hash = chain.hash_at(height).ok_or_else(corrupt)?;
    let chain_work = chain.entry(&hash).ok_or_else(corrupt)?.chain_work;
    let root = chain
        .stake_root_at(height - params.voter_period)?
        .ok_or_else(corrupt)?;
    let issued = chain.block_issued(&hash)?;
    Ok(ReleaseCheckpoint {
        network: params.network.name(),
        height,
        hash,
        root,
        issued,
        chain_work,
        is_final,
        tip,
        final_height: final_height.min(tip),
    })
}

fn hex32(hash: &Hash256) -> String {
    format!("Hash256(hex32(\"{hash}\"))")
}

impl ReleaseCheckpoint {
    /// The chain work as 64 big-endian bytes in hex, as
    /// `getblockchaininfo` shows it.
    pub fn chain_work_hex(&self) -> String {
        let mut bytes = [0u8; 64];
        self.chain_work.to_big_endian(&mut bytes);
        hex::encode(bytes)
    }

    /// The two fields as they are written in `params.rs`'s network
    /// statics, ready to paste over `assumed_checkpoint: None,` and
    /// `min_chain_work: U512([0; 8]),`.
    pub fn rust_snippet(&self) -> String {
        // Every field named, so a new one breaks this build instead of
        // leaving it out of a release.
        let StakeRoot {
            top,
            total,
            count,
            active,
            rest,
            rest_count,
            minted,
            registry,
            registry_count,
            ffg,
        } = self.root;
        // U512's limbs are little-endian: the least significant first.
        let limbs = self
            .chain_work
            .0
            .iter()
            .map(|l| format!("0x{l:016x}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "    // {network} release checkpoint: height {height}{final_note}.\n\
             \x20   assumed_checkpoint: Some(AssumedCheckpoint {{\n\
             \x20       height: {height},\n\
             \x20       hash: {hash},\n\
             \x20       root: crate::stake_root::StakeRoot {{\n\
             \x20           top: {top},\n\
             \x20           total: {total},\n\
             \x20           count: {count},\n\
             \x20           active: {active},\n\
             \x20           rest: {rest},\n\
             \x20           rest_count: {rest_count},\n\
             \x20           minted: {minted},\n\
             \x20           registry: {registry},\n\
             \x20           registry_count: {registry_count},\n\
             \x20           ffg: {ffg},\n\
             \x20       }},\n\
             \x20       issued: Amount::from_units({issued}),\n\
             \x20   }}),\n\
             \x20   min_chain_work: U512([{limbs}]),\n",
            network = self.network,
            height = self.height,
            final_note = if self.is_final {
                ", final"
            } else {
                ", not final"
            },
            hash = hex32(&self.hash),
            top = hex32(&top),
            rest = hex32(&rest),
            registry = hex32(&registry),
            ffg = hex32(&ffg),
            issued = self.issued.units(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_requested_height_must_be_a_period_start_below_the_tip() {
        assert_eq!(
            pick_height(Some(150), 1_000, 0, 144),
            Err(CheckpointError::NotPeriodStart {
                height: 150,
                period: 144
            })
        );
        assert!(matches!(
            pick_height(Some(0), 1_000, 0, 144),
            Err(CheckpointError::NotPeriodStart { .. })
        ));
        assert_eq!(
            pick_height(Some(1_152), 1_000, 0, 144),
            Err(CheckpointError::AboveTip {
                height: 1_152,
                tip: 1_000
            })
        );
        // 136 deep: fine.
        assert_eq!(pick_height(Some(864), 1_000, 0, 144), Ok((864, false)));
        // 1,008 on a tip of 1,088: only 80 deep.
        assert_eq!(
            pick_height(Some(1_008), 1_088, 0, 144),
            Err(CheckpointError::TooShallow {
                height: 1_008,
                depth: 80
            })
        );
        // Exactly the minimum depth passes.
        assert_eq!(pick_height(Some(1_008), 1_108, 0, 144), Ok((1_008, false)));
    }

    #[test]
    fn a_final_height_needs_no_depth_and_is_preferred_by_default() {
        // Final through 1,010: a shallow final height passes, marked final.
        assert_eq!(
            pick_height(Some(1_008), 1_020, 1_010, 144),
            Ok((1_008, true))
        );
        // The default is the latest final period start, even when a deeper
        // non-final one exists.
        assert_eq!(pick_height(None, 2_000, 1_010, 144), Ok((1_008, true)));
        // Nothing final: the latest period start at least 100 below the tip.
        assert_eq!(pick_height(None, 2_000, 0, 144), Ok((1_872, false)));
        assert_eq!(pick_height(None, 1_972, 0, 144), Ok((1_872, false)));
        assert_eq!(pick_height(None, 1_971, 0, 144), Ok((1_728, false)));
        // A final height above the tip counts only up to the tip.
        assert_eq!(pick_height(None, 200, 5_000, 144), Ok((144, true)));
        assert_eq!(
            pick_height(None, 243, 0, 144),
            Err(CheckpointError::ChainTooShort { tip: 243 })
        );
        assert_eq!(pick_height(None, 244, 0, 144), Ok((144, false)));
    }
}
