//! A HyperLogLog sketch: how many distinct items were seen, without keeping
//! the items (docs/design/network-stats.md). The seed servers count nodes
//! with it, and two seeds' counts merge into one without either seeing the
//! other's: an item seen by both counts once.
//!
//! Precision 12: 4,096 one-byte registers, about 1.6% standard error, and
//! close to exact for small counts (linear counting). Display only: the
//! estimate uses floating point, and nothing in consensus reads it.

use sha2::{Digest, Sha256};
use thiserror::Error;

/// Index bits: 2^12 registers.
const PRECISION: u32 = 12;
const REGISTERS: usize = 1 << PRECISION;
/// The largest rank a register can hold: the 64 hash bits after the index.
const MAX_RANK: u8 = (64 - PRECISION + 1) as u8;
/// The stored form's first byte.
const FORMAT: u8 = 1;
/// The stored form's length: format, precision, registers.
pub const ENCODED_LEN: usize = 2 + REGISTERS;

#[derive(Clone, PartialEq, Eq)]
pub struct Sketch {
    registers: Box<[u8; REGISTERS]>,
}

impl std::fmt::Debug for Sketch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sketch(~{})", self.estimate())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SketchError {
    #[error("a sketch is {ENCODED_LEN} bytes, not {0}")]
    Length(usize),
    #[error("not a sketch this build reads")]
    Format,
    #[error("a register holds a rank no hash can give")]
    Rank,
}

impl Default for Sketch {
    fn default() -> Self {
        Sketch {
            registers: Box::new([0; REGISTERS]),
        }
    }
}

impl Sketch {
    /// Notes `item`. Items are hashed here (SHA-256 under a fixed label),
    /// so what is kept is only each register's largest rank: the items
    /// can't be read back out.
    pub fn insert(&mut self, item: &[u8]) {
        let hash = Sha256::new()
            .chain_update(b"keystead-hll-v1")
            .chain_update(item)
            .finalize();
        let mut word = [0u8; 8];
        word.copy_from_slice(&hash[..8]);
        let bits = u64::from_be_bytes(word);
        let index = (bits >> (64 - PRECISION)) as usize;
        // The rank: the position of the first 1 in the bits after the
        // index, counting from 1; all zeros give the most.
        let rest = bits << PRECISION;
        let rank = (rest.leading_zeros() + 1).min(u32::from(MAX_RANK)) as u8;
        let slot = &mut self.registers[index];
        *slot = (*slot).max(rank);
    }

    /// Folds `other` in: afterwards this counts everything either saw, each
    /// item once.
    pub fn merge(&mut self, other: &Sketch) {
        for (mine, theirs) in self.registers.iter_mut().zip(other.registers.iter()) {
            *mine = (*mine).max(*theirs);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.registers.iter().all(|&r| r == 0)
    }

    /// About how many distinct items were inserted.
    pub fn estimate(&self) -> u64 {
        let m = REGISTERS as f64;
        let alpha = 0.7213 / (1.0 + 1.079 / m);
        let (mut sum, mut zeros) = (0.0f64, 0usize);
        for &r in self.registers.iter() {
            sum += 2f64.powi(-i32::from(r));
            if r == 0 {
                zeros += 1;
            }
        }
        let raw = alpha * m * m / sum;
        // Small counts: linear counting is near exact there.
        let estimate = if raw <= 2.5 * m && zeros > 0 {
            m * (m / zeros as f64).ln()
        } else {
            raw
        };
        estimate.round() as u64
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ENCODED_LEN);
        out.push(FORMAT);
        out.push(PRECISION as u8);
        out.extend_from_slice(&self.registers[..]);
        out
    }

    /// Reads a stored sketch, checking every register (a seed's file is
    /// read by the API host: hostile until checked).
    pub fn from_bytes(bytes: &[u8]) -> Result<Sketch, SketchError> {
        if bytes.len() != ENCODED_LEN {
            return Err(SketchError::Length(bytes.len()));
        }
        if bytes[0] != FORMAT || u32::from(bytes[1]) != PRECISION {
            return Err(SketchError::Format);
        }
        let mut sketch = Sketch::default();
        for (slot, &r) in sketch.registers.iter_mut().zip(&bytes[2..]) {
            if r > MAX_RANK {
                return Err(SketchError::Rank);
            }
            *slot = r;
        }
        Ok(sketch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(range: std::ops::Range<u32>) -> Sketch {
        let mut s = Sketch::default();
        for i in range {
            s.insert(&i.to_be_bytes());
        }
        s
    }

    #[test]
    fn small_counts_are_exact_or_nearly() {
        assert_eq!(Sketch::default().estimate(), 0);
        assert!(Sketch::default().is_empty());
        for n in [1u32, 2, 3, 10, 57, 200] {
            let e = items(0..n).estimate() as i64;
            assert!(
                (e - i64::from(n)).abs() <= 1 + i64::from(n) / 100,
                "{n} -> {e}"
            );
        }
    }

    #[test]
    fn large_counts_are_within_a_few_percent() {
        for n in [5_000u32, 50_000, 300_000] {
            let e = items(0..n).estimate() as f64;
            let err = (e - f64::from(n)).abs() / f64::from(n);
            assert!(err < 0.05, "{n} -> {e} ({:.2}%)", err * 100.0);
        }
    }

    #[test]
    fn an_item_inserted_again_or_seen_by_two_sketches_counts_once() {
        let mut a = items(0..100);
        a.merge(&items(0..100));
        assert_eq!(a, items(0..100));
        // Two seeds see overlapping nodes: the merge counts the union.
        let mut seed1 = items(0..60);
        let seed2 = items(40..100);
        seed1.merge(&seed2);
        assert_eq!(seed1, items(0..100));
        let e = seed1.estimate() as i64;
        assert!((e - 100).abs() <= 2, "{e}");
    }

    #[test]
    fn the_stored_form_round_trips_and_is_checked() {
        let s = items(0..500);
        let bytes = s.to_bytes();
        assert_eq!(bytes.len(), ENCODED_LEN);
        assert_eq!(Sketch::from_bytes(&bytes).unwrap(), s);
        assert_eq!(
            Sketch::from_bytes(&bytes[..10]),
            Err(SketchError::Length(10))
        );
        let mut bad = bytes.clone();
        bad[0] = 9;
        assert_eq!(Sketch::from_bytes(&bad), Err(SketchError::Format));
        let mut bad = bytes;
        bad[100] = MAX_RANK + 1;
        assert_eq!(Sketch::from_bytes(&bad), Err(SketchError::Rank));
    }

    #[test]
    fn the_stored_form_holds_no_item() {
        // A 16-byte ID inserted is nowhere in the bytes kept.
        let id = [0xA5u8; 16];
        let mut s = Sketch::default();
        s.insert(&id);
        let bytes = s.to_bytes();
        assert!(!bytes.windows(id.len()).any(|w| w == id));
    }
}
