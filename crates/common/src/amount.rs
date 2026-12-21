use std::fmt;

use crate::codec::{Decode, DecodeError, Encode, Reader};
use crate::fixed::mul_div_floor;

/// Base units per KSTD (8 decimals).
pub const COIN: u64 = 100_000_000;

/// Hard cap: 21,000,000 KSTD in base units.
pub const MAX_SUPPLY: Amount = Amount(21_000_000 * COIN);

/// A quantity of KSTD in base units. All arithmetic is checked: money never
/// wraps and never touches floating point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(u64);

impl Amount {
    pub const ZERO: Amount = Amount(0);

    pub const fn from_units(units: u64) -> Self {
        Amount(units)
    }

    pub const fn units(self) -> u64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub fn checked_add(self, rhs: Amount) -> Option<Amount> {
        self.0.checked_add(rhs.0).map(Amount)
    }

    pub fn checked_sub(self, rhs: Amount) -> Option<Amount> {
        self.0.checked_sub(rhs.0).map(Amount)
    }

    /// `floor(self * num / den)`. `None` if `den == 0` or the result overflows.
    pub fn mul_div_floor(self, num: u64, den: u64) -> Option<Amount> {
        mul_div_floor(self.0, num, den).map(Amount)
    }

    /// Parses a decimal KSTD amount as a person would type it ("1.5",
    /// "0.00000001", "12"). Exact: no floating point is involved. `None`
    /// for anything else, including more than 8 decimals or a value above
    /// the supply cap.
    pub fn parse_kstd(text: &str) -> Option<Amount> {
        let text = text.trim();
        let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
        let digits_only = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if (whole.is_empty() && fraction.is_empty())
            || !digits_only(whole)
            || !digits_only(fraction)
            || fraction.len() > 8
        {
            return None;
        }
        let whole: u64 = if whole.is_empty() {
            0
        } else {
            whole.parse().ok()?
        };
        // Right-pad the fraction to 8 digits: "5" means 50,000,000 units.
        let fraction: u64 = format!("{fraction:0<8}").parse().ok()?;
        let amount = Amount(whole.checked_mul(COIN)?.checked_add(fraction)?);
        (amount <= MAX_SUPPLY).then_some(amount)
    }

    /// The amount as a plain decimal string without the unit, trailing
    /// zeros removed ("1.5", "0.00000001", "12").
    pub fn to_kstd_string(self) -> String {
        let fraction = format!("{:08}", self.0 % COIN);
        let fraction = fraction.trim_end_matches('0');
        if fraction.is_empty() {
            format!("{}", self.0 / COIN)
        } else {
            format!("{}.{fraction}", self.0 / COIN)
        }
    }

    /// Sums amounts, returning `None` on overflow.
    pub fn checked_sum<I: IntoIterator<Item = Amount>>(iter: I) -> Option<Amount> {
        iter.into_iter()
            .try_fold(Amount::ZERO, |acc, a| acc.checked_add(a))
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:08} KSTD", self.0 / COIN, self.0 % COIN)
    }
}

impl Encode for Amount {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
}

impl Decode for Amount {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Amount(r.u64()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_uses_eight_decimals() {
        assert_eq!(Amount::from_units(0).to_string(), "0.00000000 KSTD");
        assert_eq!(Amount::from_units(1).to_string(), "0.00000001 KSTD");
        assert_eq!(
            Amount::from_units(499_429_223).to_string(),
            "4.99429223 KSTD"
        );
        assert_eq!(MAX_SUPPLY.to_string(), "21000000.00000000 KSTD");
    }

    #[test]
    fn parses_typed_amounts_exactly() {
        let units = |s| Amount::parse_kstd(s).map(Amount::units);
        assert_eq!(units("1"), Some(100_000_000));
        assert_eq!(units("1.5"), Some(150_000_000));
        assert_eq!(units(" 0.00000001 "), Some(1));
        assert_eq!(units(".5"), Some(50_000_000));
        assert_eq!(units("5."), Some(500_000_000));
        assert_eq!(units("0.1"), Some(10_000_000)); // not 9,999,999
        assert_eq!(units("21000000"), Some(MAX_SUPPLY.units()));
        for bad in [
            "",
            ".",
            "abc",
            "1,5",
            "-1",
            "+1",
            "1e3",
            "0.000000001",
            "21000000.00000001",
            "1.2.3",
            "99999999999999999999",
        ] {
            assert_eq!(units(bad), None, "{bad:?} should be rejected");
        }
    }

    #[test]
    fn plain_strings_round_trip() {
        for s in ["0", "1", "1.5", "0.00000001", "12.3456789", "21000000"] {
            assert_eq!(Amount::parse_kstd(s).unwrap().to_kstd_string(), s);
        }
    }

    #[test]
    fn arithmetic_is_checked() {
        let max = Amount::from_units(u64::MAX);
        assert_eq!(max.checked_add(Amount::from_units(1)), None);
        assert_eq!(Amount::ZERO.checked_sub(Amount::from_units(1)), None);
        assert_eq!(Amount::checked_sum([max, Amount::from_units(1)]), None);
        assert_eq!(
            Amount::checked_sum([Amount::from_units(2), Amount::from_units(3)]),
            Some(Amount::from_units(5))
        );
    }
}
