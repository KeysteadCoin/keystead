//! Merged RandomX seeds (`docs/spec/multi-algo.md` §8.2, ADR 0061): which
//! seed a Monero merge-mined RandomX block may name, decided from headers
//! alone.
//!
//! A RandomX block whose seed isn't the native one (§8.1) names a merged
//! seed (a native proof can't: it must use the native seed). It may use a
//! live merged seed, or introduce one that isn't live unless another seed
//! was introduced within `G` blocks; with `S` live, an introduction evicts
//! the least recently used. A seed is live while it was introduced less
//! than `K` blocks ago, used less than `U` blocks ago, and not evicted since.
//!
//! The state kept after a block is exact and small: the seeds live there
//! (at most `S`) and the introductions within `G`. A seed that isn't live
//! can be forgotten: its next appearance is a new introduction whatever its
//! past. Each block's state is a function of its ancestors' headers, so a
//! reorganisation needs nothing but the other branch's states.

use keystead_common::codec::{write_len, Decode, DecodeError, Encode, Reader};
use keystead_common::Hash256;

use crate::error::BlockError;

/// A seed stays live for `K` blocks after its latest introduction...
pub const SEED_K: u64 = 6_144;
/// ...and `U` blocks after its latest use.
pub const SEED_U: u64 = 360;
/// At most `S` merged seeds are live at once.
pub const SEED_S: usize = 3;
/// No other seed may be introduced within `G` blocks of an introduction
/// (inclusive; well inside the spec's 1,000-ancestor lookback).
pub const SEED_G: u64 = 128;
/// Kept introductions: within `G`, a seed only re-introduces itself, so
/// this is far more than ever needed; a cap for decoding.
const MAX_INTROS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveSeed {
    seed: Hash256,
    /// Its latest introduction.
    intro: u64,
    /// Its latest use (an introduction counts).
    last: u64,
}

/// What a merged block at some height does with its seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedUse {
    /// The seed is live: a use.
    Use,
    /// The seed isn't live: an introduction, evicting this seed if `S` were
    /// live.
    Introduce { evicts: Option<Hash256> },
}

/// The merged-seed state after a block (§8.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergedSeeds {
    /// Seeds live after the block, in introduction order.
    live: Vec<LiveSeed>,
    /// `(height, seed)` of every introduction within `G` of the block.
    intros: Vec<(u64, Hash256)>,
}

impl MergedSeeds {
    fn is_live(s: &LiveSeed, height: u64) -> bool {
        height.saturating_sub(s.intro) < SEED_K && height.saturating_sub(s.last) < SEED_U
    }

    /// The seeds live at `height` (a block after this state's), in byte
    /// order.
    pub fn live_at(&self, height: u64) -> Vec<Hash256> {
        let mut out: Vec<Hash256> = self
            .live
            .iter()
            .filter(|s| Self::is_live(s, height))
            .map(|s| s.seed)
            .collect();
        out.sort();
        out
    }

    /// The live seed used most recently at `height`, if any: what a
    /// merged-mining template names when nothing better is known.
    pub fn most_recent(&self, height: u64) -> Option<Hash256> {
        self.live
            .iter()
            .filter(|s| Self::is_live(s, height))
            .max_by_key(|s| (s.last, s.seed))
            .map(|s| s.seed)
    }

    /// What a block at `height` naming the merged seed `seed` would do, or
    /// why it may not.
    pub fn classify(&self, seed: &Hash256, height: u64) -> Result<SeedUse, BlockError> {
        if self
            .live
            .iter()
            .any(|s| s.seed == *seed && Self::is_live(s, height))
        {
            return Ok(SeedUse::Use);
        }
        // A seed's own earlier introduction doesn't count (ADR 0061).
        if self
            .intros
            .iter()
            .any(|(i, s)| s != seed && height.saturating_sub(*i) <= SEED_G)
        {
            return Err(BlockError::SeedNotAllowed);
        }
        let live: Vec<&LiveSeed> = self
            .live
            .iter()
            .filter(|s| Self::is_live(s, height))
            .collect();
        let evicts = if live.len() >= SEED_S {
            // The least recently used; no two share a last use (each block
            // names one seed), and the seed's bytes break a tie anyway.
            live.iter().min_by_key(|s| (s.last, s.seed)).map(|s| s.seed)
        } else {
            None
        };
        Ok(SeedUse::Introduce { evicts })
    }

    /// The state after a block at `height` naming the merged seed `seed`.
    pub fn apply(&self, seed: &Hash256, height: u64) -> Result<(MergedSeeds, SeedUse), BlockError> {
        let kind = self.classify(seed, height)?;
        let mut next = MergedSeeds {
            live: self
                .live
                .iter()
                .filter(|s| Self::is_live(s, height))
                .copied()
                .collect(),
            intros: self
                .intros
                .iter()
                .filter(|(i, _)| height.saturating_sub(*i) <= SEED_G)
                .copied()
                .collect(),
        };
        match kind {
            SeedUse::Use => {
                for s in &mut next.live {
                    if s.seed == *seed {
                        s.last = height;
                    }
                }
            }
            SeedUse::Introduce { evicts } => {
                if let Some(gone) = evicts {
                    next.live.retain(|s| s.seed != gone);
                }
                next.live.push(LiveSeed {
                    seed: *seed,
                    intro: height,
                    last: height,
                });
                next.intros.push((height, *seed));
            }
        }
        Ok((next, kind))
    }
}

impl Encode for MergedSeeds {
    fn encode(&self, out: &mut Vec<u8>) {
        write_len(out, self.live.len());
        for s in &self.live {
            s.seed.encode(out);
            s.intro.encode(out);
            s.last.encode(out);
        }
        write_len(out, self.intros.len());
        for (h, s) in &self.intros {
            h.encode(out);
            s.encode(out);
        }
    }
}

impl Decode for MergedSeeds {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let n = r.len(SEED_S)?;
        let mut live = Vec::with_capacity(n);
        for _ in 0..n {
            live.push(LiveSeed {
                seed: Hash256::decode(r)?,
                intro: r.u64()?,
                last: r.u64()?,
            });
        }
        let n = r.len(MAX_INTROS)?;
        let mut intros = Vec::with_capacity(n);
        for _ in 0..n {
            intros.push((r.u64()?, Hash256::decode(r)?));
        }
        Ok(MergedSeeds { live, intros })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(name: &str) -> Hash256 {
        let mut b = [0u8; 32];
        b[..name.len()].copy_from_slice(name.as_bytes());
        Hash256(b)
    }

    #[test]
    fn the_state_round_trips_and_stays_small() {
        let mut s = MergedSeeds::default();
        for (h, name) in [(100, "A"), (300, "B"), (500, "C"), (700, "D"), (701, "D")] {
            s = s.apply(&seed(name), h).unwrap().0;
        }
        assert!(s.live.len() <= SEED_S);
        assert_eq!(MergedSeeds::from_bytes(&s.to_bytes()).unwrap(), s);
    }
}
