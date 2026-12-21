//! Integer fixed-point helpers. Consensus code must use these instead of
//! floating point so results are identical on every platform.

use primitive_types::{U256, U512};

/// `floor(a * num / den)` computed in 128 bits so the product cannot overflow.
/// Returns `None` if `den == 0` or the quotient does not fit in a `u64`.
pub fn mul_div_floor(a: u64, num: u64, den: u64) -> Option<u64> {
    if den == 0 {
        return None;
    }
    let q = (a as u128) * (num as u128) / (den as u128);
    u64::try_from(q).ok()
}

/// `floor(a * b / den)` for 128-bit operands, with a 256-bit product so the
/// multiplication cannot overflow. `None` if `den == 0` or the quotient does
/// not fit in a `u128`.
pub fn mul_div_floor_u128(a: u128, b: u128, den: u128) -> Option<u128> {
    if den == 0 {
        return None;
    }
    let q = U256::from(a).full_mul(U256::from(b)) / U512::from(den);
    u128::try_from(q).ok()
}

/// `ceil(a * b / den)` for 128-bit operands. `None` if `den == 0` or the
/// quotient does not fit in a `u128`.
pub fn mul_div_ceil_u128(a: u128, b: u128, den: u128) -> Option<u128> {
    if den == 0 {
        return None;
    }
    let product = U256::from(a).full_mul(U256::from(b));
    let den = U512::from(den);
    let (q, r) = product.div_mod(den);
    let q = if r.is_zero() { q } else { q + U512::one() };
    u128::try_from(q).ok()
}

/// `floor(sqrt(a * b))`. Always fits in a `u128`, since `a * b < 2^256`.
pub fn sqrt_mul_floor_u128(a: u128, b: u128) -> u128 {
    let root = U256::from(a).full_mul(U256::from(b)).integer_sqrt();
    // sqrt of a value below 2^256 is below 2^128.
    u128::try_from(root).unwrap_or(u128::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn u128_helpers_round_as_named() {
        assert_eq!(mul_div_floor_u128(7, 3, 2), Some(10));
        assert_eq!(mul_div_ceil_u128(7, 3, 2), Some(11));
        assert_eq!(mul_div_ceil_u128(8, 3, 2), Some(12));
        assert_eq!(mul_div_floor_u128(1, 1, 0), None);
        assert_eq!(mul_div_ceil_u128(1, 1, 0), None);
        assert_eq!(
            mul_div_floor_u128(u128::MAX, u128::MAX, u128::MAX),
            Some(u128::MAX)
        );
        assert_eq!(mul_div_floor_u128(u128::MAX, 2, 1), None);
        assert_eq!(sqrt_mul_floor_u128(u128::MAX, u128::MAX), u128::MAX);
        assert_eq!(sqrt_mul_floor_u128(10, 10), 10);
        assert_eq!(sqrt_mul_floor_u128(10, 11), 10);
        assert_eq!(sqrt_mul_floor_u128(0, 11), 0);
    }

    proptest! {
        #[test]
        fn u128_floor_and_ceil_bracket_the_exact_value(a: u128, b: u128, den in 1u128..) {
            let exact = U256::from(a).full_mul(U256::from(b));
            if let Some(q) = mul_div_floor_u128(a, b, den) {
                let low = U256::from(q).full_mul(U256::from(den));
                prop_assert!(low <= exact);
                prop_assert!(exact - low < U512::from(den));
            }
            if let Some(q) = mul_div_ceil_u128(a, b, den) {
                let high = U256::from(q).full_mul(U256::from(den));
                prop_assert!(high >= exact);
                prop_assert!(high - exact < U512::from(den));
            }
        }

        #[test]
        fn sqrt_mul_is_the_floor_root(a: u128, b: u128) {
            let r = sqrt_mul_floor_u128(a, b);
            let exact = U256::from(a).full_mul(U256::from(b));
            prop_assert!(U256::from(r).full_mul(U256::from(r)) <= exact);
            let next = U256::from(r) + U256::one();
            prop_assert!(next.full_mul(next) > exact);
        }
    }

    #[test]
    fn rounds_down() {
        assert_eq!(mul_div_floor(199, 5, 1000), Some(0));
        assert_eq!(mul_div_floor(200, 5, 1000), Some(1));
        assert_eq!(mul_div_floor(399, 5, 1000), Some(1));
        assert_eq!(mul_div_floor(1, 1, 0), None);
        assert_eq!(mul_div_floor(u64::MAX, 2, 1), None);
        assert_eq!(mul_div_floor(u64::MAX, 7, 7), Some(u64::MAX));
    }

    proptest! {
        #[test]
        fn never_exceeds_exact_value(a: u64, num in 0u64..=1_000_000, den in 1u64..=1_000_000) {
            if let Some(q) = mul_div_floor(a, num, den) {
                let exact = (a as u128) * (num as u128);
                prop_assert!((q as u128) * (den as u128) <= exact);
                prop_assert!(exact - (q as u128) * (den as u128) < den as u128);
            }
        }
    }
}
