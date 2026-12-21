//! Litecoin's header rules, as Litecoin Core 0.21 applies them (`pow.cpp`,
//! `chainparams.cpp`, `validation.cpp`): scrypt proof of work, the retarget
//! every 2,016 blocks, the test network's minimum-difficulty blocks, and the
//! time rules. Cross-checked by `tests/vectors/ltc_headers.py`, a separate
//! Python implementation run on real headers.

use bitcoin::block::Header;
use bitcoin::consensus::encode::serialize;
use primitive_types::U256;

use crate::litecoin::LitecoinNetwork;

/// Blocks per difficulty period.
pub const INTERVAL: u32 = 2_016;
/// Target seconds between blocks.
pub const SPACING: u32 = 150;
/// Target seconds per period (3.5 days).
pub const TIMESPAN: i64 = 302_400;
/// How far past the local clock a header's time may be (Litecoin Core's
/// `MAX_FUTURE_BLOCK_TIME`).
pub const MAX_FUTURE_SECS: u64 = 2 * 60 * 60;
/// Blocks in the median-time-past window.
pub const MEDIAN_WINDOW: usize = 11;

/// One network's rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LtcParams {
    pub network: LitecoinNetwork,
    /// The easiest target a block may have.
    pub pow_limit: U256,
    /// Test networks: a block more than two spacings after its parent may
    /// use the easiest target.
    pub allow_min_difficulty: bool,
    /// Regtest: the target never changes at a period's end.
    pub no_retargeting: bool,
    /// The lowest header version accepted (BIP34, BIP66 and BIP65 are long
    /// active on mainnet and testnet, so every header past a checkpoint
    /// has at least 4).
    pub min_version: i32,
}

impl LtcParams {
    pub fn for_network(network: LitecoinNetwork) -> LtcParams {
        // 00000fff...ff on mainnet and testnet, 7fff...ff on regtest.
        let (pow_limit, allow_min_difficulty, no_retargeting, min_version) = match network {
            LitecoinNetwork::Mainnet => ((U256::one() << 236) - 1, false, false, 4),
            LitecoinNetwork::Testnet => ((U256::one() << 236) - 1, true, false, 4),
            LitecoinNetwork::Regtest => ((U256::one() << 255) - 1, true, true, 1),
        };
        LtcParams {
            network,
            pow_limit,
            allow_min_difficulty,
            no_retargeting,
            min_version,
        }
    }

    /// The easiest target in compact form.
    pub fn pow_limit_bits(&self) -> u32 {
        bits_from_target(self.pow_limit)
    }
}

/// `arith_uint256::SetCompact`: the target a header's `bits` stands for, or
/// `None` when it is negative, overflows or is zero (all invalid).
pub fn target_from_bits(bits: u32) -> Option<U256> {
    let size = bits >> 24;
    let word = bits & 0x007f_ffff;
    let negative = word != 0 && bits & 0x0080_0000 != 0;
    let overflow =
        word != 0 && (size > 34 || (word > 0xff && size > 33) || (word > 0xffff && size > 32));
    if negative || overflow {
        return None;
    }
    let target = if size <= 3 {
        U256::from(word >> (8 * (3 - size)))
    } else {
        // size <= 34 here, and the overflow test above keeps every set bit
        // within 256.
        U256::from(word) << (8 * (size - 3) as usize)
    };
    (!target.is_zero()).then_some(target)
}

/// `arith_uint256::GetCompact` for a non-negative target.
pub fn bits_from_target(target: U256) -> u32 {
    let mut size = target.bits().div_ceil(8) as u32;
    let mut compact = if size <= 3 {
        (target.low_u64() << (8 * (3 - size))) as u32
    } else {
        (target >> (8 * (size - 3) as usize)).low_u32()
    };
    if compact & 0x0080_0000 != 0 {
        compact >>= 8;
        size += 1;
    }
    compact | (size << 24)
}

/// The target at a period's end (`CalculateNextWorkRequired`): the last
/// block's target scaled by how long the period took, at most four times
/// either way. `first_time` is the block a full period before the last
/// (Litecoin goes back 2,016 blocks, not Bitcoin's 2,015). Litecoin shifts
/// the target down one bit first when it is near the limit, so the product
/// can't overflow 256 bits; the lowest bit is lost, as in Litecoin Core.
pub fn retarget(params: &LtcParams, last_bits: u32, first_time: u32, last_time: u32) -> u32 {
    if params.no_retargeting {
        return last_bits;
    }
    let span = (i64::from(last_time) - i64::from(first_time)).clamp(TIMESPAN / 4, TIMESPAN * 4);
    // The last block passed the proof-of-work check, so its bits are valid.
    let Some(mut target) = target_from_bits(last_bits) else {
        return bits_from_target(params.pow_limit);
    };
    let shift = target.bits() > params.pow_limit.bits() - 1;
    if shift {
        target >>= 1;
    }
    // span is clamped positive and below 2^21; wrapping as arith_uint256
    // does (it can't, after the shift).
    target = target.overflowing_mul(U256::from(span as u64)).0 / U256::from(TIMESPAN as u64);
    if shift {
        target <<= 1;
    }
    bits_from_target(target.min(params.pow_limit))
}

/// The work a block with these bits adds (`GetBlockProof`): about 2^256
/// divided by its target.
pub fn work(bits: u32) -> U256 {
    match target_from_bits(bits) {
        Some(target) => (!target / (target + 1)) + 1,
        None => U256::zero(),
    }
}

/// Whether `header`'s scrypt hash meets its own target, and that target is
/// valid and no easier than the network allows (`CheckProofOfWork`).
pub fn pow_ok(params: &LtcParams, header: &Header) -> bool {
    let bits = header.bits.to_consensus();
    let Some(target) = target_from_bits(bits) else {
        return false;
    };
    if target > params.pow_limit {
        return false;
    }
    let hash = keystead_pow_algos::scrypt_1024_1_1(&serialize(header));
    U256::from_little_endian(&hash) <= target
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../../../../tests/vectors/ltc_headers.json");

    /// Retargets near the limit, where the one-bit shift applies, as the
    /// Python implementation computes them.
    #[test]
    fn retargets_match_the_separate_implementation() {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let params = LtcParams::for_network(LitecoinNetwork::Mainnet);
        let cases = v["retarget_cases"].as_array().unwrap();
        assert!(cases.len() >= 30);
        for case in cases {
            let bits = case[0].as_u64().unwrap() as u32;
            let span = case[1].as_i64().unwrap();
            let want = case[2].as_u64().unwrap() as u32;
            // first_time 0 and last_time span, as the script passes them;
            // a negative span is a last block stamped before the first.
            let (first, last) = if span < 0 {
                ((-span) as u32, 0)
            } else {
                (0, span as u32)
            };
            assert_eq!(
                retarget(&params, bits, first, last),
                want,
                "{bits:#x} {span}"
            );
        }
    }

    #[test]
    fn compact_targets_round_trip_and_refuse_invalid_forms() {
        let params = LtcParams::for_network(LitecoinNetwork::Mainnet);
        assert_eq!(params.pow_limit_bits(), 0x1e0f_ffff);
        assert_eq!(
            LtcParams::for_network(LitecoinNetwork::Regtest).pow_limit_bits(),
            0x207f_ffff
        );
        for bits in [
            0x1e0f_fff0,
            0x192e_d12f,
            0x1d00_ffff,
            0x0300_8000,
            0x0400_8000,
        ] {
            assert_eq!(bits_from_target(target_from_bits(bits).unwrap()), bits);
        }
        assert_eq!(target_from_bits(0x0480_0001), None, "negative");
        assert_eq!(target_from_bits(0xff12_3456), None, "overflow");
        assert_eq!(target_from_bits(0x2300_0100), None, "overflow at 34 bytes");
        assert_eq!(target_from_bits(0x1d00_0000), None, "zero");
        assert_eq!(target_from_bits(0x0100_3456), None, "rounds to zero");
    }

    #[test]
    fn work_is_two_to_the_256_over_the_target() {
        // Bitcoin's difficulty-1 target: 0x100010001 work per block.
        assert_eq!(work(0x1d00_ffff), U256::from(0x1_0001_0001u64));
        assert_eq!(work(0x0480_0001), U256::zero());
    }
}
