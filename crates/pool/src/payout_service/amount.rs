//! Amounts as `kstd-payout`'s RPC carries them (payout plan §2.5): JSON
//! numbers in KSTD with up to 8 decimals, as Bitcoin Core carries BTC
//! (1 KSTD = 100,000,000 base units, the same scale as satoshis).
//!
//! **Never through a float.** A number is read from its JSON text (the raw
//! token, `serde_json::value::RawValue`) and turned into base units by
//! integer parsing; a reply prints amounts with exactly 8 decimals from
//! integer arithmetic. A string such as `"0.5"` is accepted, as Core does.
//! An exponent (`9.9e-7`) is accepted, as Core accepts it, by moving the
//! decimal point in the text. Refused: a sign, more than 8 decimals,
//! anything above the 21,000,000 KSTD cap, and anything that isn't a
//! decimal number.

use keystead_common::amount::{COIN, MAX_SUPPLY};
use serde_json::value::RawValue;

/// Why an amount was refused (all `-3`, "Invalid amount", as Core).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AmountError {
    #[error("amount is not a number or a decimal string")]
    NotANumber,
    #[error("amount must not be negative")]
    Negative,
    #[error("amount has more than 8 decimals")]
    TooPrecise,
    #[error("amount is above the 21,000,000 KSTD supply")]
    TooLarge,
    #[error("amount must be a plain decimal (no exponent)")]
    NotPlain,
}

/// Decimals of one KSTD.
const DECIMALS: usize = 8;

/// Base units of a raw JSON token: a number (`12.5`) or a string (`"12.5"`).
pub fn parse_raw(raw: &RawValue) -> Result<u64, AmountError> {
    let text = raw.get().trim();
    let inner = match text.strip_prefix('"') {
        Some(rest) => rest.strip_suffix('"').ok_or(AmountError::NotANumber)?,
        None => text,
    };
    parse_decimal(inner)
}

/// Base units of a plain decimal text in KSTD: digits, then optionally a
/// point and 1 to 8 digits. `0`, `0.5`, `12`, `12.50000000`.
pub fn parse_decimal(text: &str) -> Result<u64, AmountError> {
    if text.starts_with('-') {
        return Err(AmountError::Negative);
    }
    // A number with an exponent (`9.9e-7`, as JavaScript writes small
    // numbers, and as Bitcoin Core accepts): the decimal point is moved in
    // the text, exactly (review M4). Words such as `true` aren't numbers.
    if text.starts_with(|c: char| c.is_ascii_digit()) && text.contains(['e', 'E']) {
        return parse_decimal(&without_exponent(text)?);
    }
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) {
        return Err(AmountError::NotANumber);
    }
    // No leading zeros on the whole part (`012`), as JSON numbers don't
    // allow them either; `0.5` is fine.
    if whole.len() > 1 && whole.starts_with('0') {
        return Err(AmountError::NotANumber);
    }
    let frac = match frac {
        None => "",
        Some(f) if digits(f) => f,
        Some(_) => return Err(AmountError::NotANumber),
    };
    if frac.len() > DECIMALS {
        return Err(AmountError::TooPrecise);
    }
    // At most 8 whole digits fit under the cap (21,000,000); longer is too
    // large without parsing (and can't overflow).
    if whole.len() > 8 {
        return Err(AmountError::TooLarge);
    }
    let whole: u64 = whole.parse().map_err(|_| AmountError::NotANumber)?;
    let mut frac_units: u64 = 0;
    for (i, b) in frac.bytes().enumerate() {
        let place = 10u64.pow((DECIMALS - 1 - i) as u32);
        frac_units += u64::from(b - b'0') * place;
    }
    let units = whole
        .checked_mul(COIN)
        .and_then(|w| w.checked_add(frac_units))
        .ok_or(AmountError::TooLarge)?;
    if units > MAX_SUPPLY.units() {
        return Err(AmountError::TooLarge);
    }
    Ok(units)
}

/// The plain decimal an exponent form stands for: `9.9e-7` → `0.00000099`.
/// Exponents beyond ±32 are refused: no amount needs them, and they would
/// only make long strings.
fn without_exponent(text: &str) -> Result<String, AmountError> {
    let (mantissa, exponent) = text.split_once(['e', 'E']).ok_or(AmountError::NotANumber)?;
    let exponent: i32 = match exponent.strip_prefix('+') {
        Some(e) => e.parse(),
        None => exponent.parse(),
    }
    .map_err(|_| AmountError::NotANumber)?;
    if exponent.unsigned_abs() > 32 {
        return Err(if exponent > 0 {
            AmountError::TooLarge
        } else {
            AmountError::TooPrecise
        });
    }
    let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
        || (mantissa.contains('.') && frac.is_empty())
    {
        return Err(AmountError::NotANumber);
    }
    let digits = format!("{whole}{frac}");
    // Where the point goes in `digits` once the exponent is applied.
    let point = whole.len() as i64 + i64::from(exponent);
    let len = digits.len() as i64;
    let (int_part, frac_part) = if point <= 0 {
        (
            "0".to_string(),
            format!("{}{digits}", "0".repeat((-point) as usize)),
        )
    } else if point >= len {
        (
            format!("{digits}{}", "0".repeat((point - len) as usize)),
            String::new(),
        )
    } else {
        (
            digits[..point as usize].to_string(),
            digits[point as usize..].to_string(),
        )
    };
    let int_part = int_part.trim_start_matches('0');
    let int_part = if int_part.is_empty() { "0" } else { int_part };
    let frac_part = frac_part.trim_end_matches('0');
    Ok(if frac_part.is_empty() {
        int_part.to_string()
    } else {
        format!("{int_part}.{frac_part}")
    })
}

/// `units` as KSTD with exactly 8 decimals: `12.50000000`.
pub fn format(units: u64) -> String {
    format!("{}.{:08}", units / COIN, units % COIN)
}

/// `units` as a negative KSTD amount (Core shows sends and fees negative):
/// `-12.50000000`; zero as `0.00000000`.
pub fn format_negative(units: u64) -> String {
    if units == 0 {
        format(0)
    } else {
        format!("-{}", format(units))
    }
}

/// `units` as a JSON number token (raw, so it is printed exactly as
/// [`format`] writes it, never through a float).
pub fn json(units: u64) -> Box<RawValue> {
    // A plain decimal is always valid JSON.
    RawValue::from_string(format(units)).unwrap_or_else(|_| zero())
}

/// As [`json`], negative.
pub fn json_negative(units: u64) -> Box<RawValue> {
    RawValue::from_string(format_negative(units)).unwrap_or_else(|_| zero())
}

fn zero() -> Box<RawValue> {
    // Proof it can't fail: "0" is a JSON number.
    RawValue::from_string("0".to_string()).expect("\"0\" is valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn raw(s: &str) -> Box<RawValue> {
        RawValue::from_string(s.to_string()).unwrap()
    }

    #[test]
    fn plain_decimals_parse_exactly() {
        assert_eq!(parse_raw(&raw("0")), Ok(0));
        assert_eq!(parse_raw(&raw("1")), Ok(COIN));
        assert_eq!(parse_raw(&raw("0.5")), Ok(50_000_000));
        assert_eq!(parse_raw(&raw("12.50000000")), Ok(1_250_000_000));
        assert_eq!(parse_raw(&raw("0.00000001")), Ok(1));
        assert_eq!(parse_raw(&raw("\"0.1\"")), Ok(10_000_000));
        // 0.1 + 0.2 is exact here, unlike in a float.
        assert_eq!(
            parse_raw(&raw("0.1")).unwrap() + parse_raw(&raw("0.2")).unwrap(),
            parse_raw(&raw("0.3")).unwrap()
        );
        assert_eq!(parse_raw(&raw("21000000")), Ok(MAX_SUPPLY.units()));
    }

    #[test]
    fn anything_else_is_refused() {
        for (text, err) in [
            ("-1", AmountError::Negative),
            ("\"-0.5\"", AmountError::Negative),
            ("1e-9", AmountError::TooPrecise),
            ("1.5e-8", AmountError::TooPrecise),
            ("1e8", AmountError::TooLarge),
            ("1e400", AmountError::TooLarge),
            ("\"1e\"", AmountError::NotANumber),
            ("\"1.e3\"", AmountError::NotANumber),
            ("\"1e3.5\"", AmountError::NotANumber),
            ("0.000000001", AmountError::TooPrecise),
            ("21000000.00000001", AmountError::TooLarge),
            ("100000000", AmountError::TooLarge),
            ("99999999999999999999", AmountError::TooLarge),
            ("\"\"", AmountError::NotANumber),
            ("\"1.\"", AmountError::NotANumber),
            ("\".5\"", AmountError::NotANumber),
            ("\"01\"", AmountError::NotANumber),
            ("\"1,5\"", AmountError::NotANumber),
            ("\" 1\"", AmountError::NotANumber),
            ("\"+1\"", AmountError::NotANumber),
            ("true", AmountError::NotANumber),
            ("null", AmountError::NotANumber),
            ("[1]", AmountError::NotANumber),
            ("\"0x10\"", AmountError::NotANumber),
        ] {
            assert_eq!(parse_raw(&raw(text)), Err(err), "{text}");
        }
    }

    /// As Bitcoin Core and JavaScript write them; still exact.
    #[test]
    fn exponents_are_moved_exactly() {
        assert_eq!(parse_raw(&raw("9.9e-7")), Ok(99));
        assert_eq!(parse_raw(&raw("1E-8")), Ok(1));
        assert_eq!(parse_raw(&raw("1e3")), Ok(1_000 * COIN));
        assert_eq!(parse_raw(&raw("2.1e7")), Ok(MAX_SUPPLY.units()));
        assert_eq!(parse_raw(&raw("1.50000000e0")), Ok(150_000_000));
        assert_eq!(parse_raw(&raw("12.5E+1")), Ok(125 * COIN));
        assert_eq!(parse_raw(&raw("0.000e5")), Ok(0));
        assert_eq!(parse_raw(&raw("\"5e-1\"")), Ok(50_000_000));
    }

    #[test]
    fn replies_print_eight_decimals() {
        assert_eq!(format(0), "0.00000000");
        assert_eq!(format(1), "0.00000001");
        assert_eq!(format(1_250_000_000), "12.50000000");
        assert_eq!(format_negative(312), "-0.00000312");
        assert_eq!(format_negative(0), "0.00000000");
        assert_eq!(json(COIN).get(), "1.00000000");
        assert_eq!(json_negative(COIN).get(), "-1.00000000");
    }

    proptest! {
        /// parse(format(x)) == x for every amount up to the supply.
        #[test]
        fn formatting_and_parsing_round_trip(units in 0..=MAX_SUPPLY.units()) {
            prop_assert_eq!(parse_decimal(&format(units)), Ok(units));
            prop_assert_eq!(parse_raw(&json(units)), Ok(units));
        }
    }
}
