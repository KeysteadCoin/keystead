//! Payment links: `keystead:<address>?amount=…&message=…`, for asking to be
//! paid. The format is `docs/spec/payment-links.md`; this is not a
//! consensus rule. A link only fills in the Send form: it never skips the
//! review or the spending-safety rules.

use keystead_common::address::{self, AddressError};
use keystead_common::Amount;

pub const SCHEME: &str = "keystead";
/// Longer links are refused before any parsing (hostile input).
pub const MAX_LINK_CHARS: usize = 2_000;
pub const MAX_NOTE_CHARS: usize = 80;

/// Why a link was refused. Messages never repeat text from the link: it
/// is hostile input and could carry a phishing sentence.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LinkError {
    #[error("this is not a Keystead payment link")]
    NotALink,
    #[error("this payment link is too long")]
    TooLong,
    #[error("the address in this payment link is not valid")]
    BadAddress,
    #[error("this payment link is for a different Keystead network")]
    WrongNetwork,
    #[error("the amount in this payment link is not valid")]
    BadAmount,
    #[error("the note in this payment link is longer than 80 characters")]
    NoteTooLong,
    #[error("this payment link is damaged (bad % encoding, or a `#`)")]
    BadEncoding,
    #[error("this payment link gives the same setting more than once")]
    Duplicate,
    #[error("this payment link needs a feature this wallet does not have")]
    Required,
}

impl LinkError {
    /// A stable name for each reason, used by the test vectors (spec §5).
    pub fn code(&self) -> &'static str {
        match self {
            LinkError::NotALink => "not_a_link",
            LinkError::TooLong => "too_long",
            LinkError::BadAddress => "bad_address",
            LinkError::WrongNetwork => "wrong_network",
            LinkError::BadAmount => "bad_amount",
            LinkError::NoteTooLong => "note_too_long",
            LinkError::BadEncoding => "bad_encoding",
            LinkError::Duplicate => "duplicate",
            LinkError::Required => "required",
        }
    }
}
/// What a link asks for. The address is in its canonical (lower-case) form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentRequest {
    pub address: String,
    pub amount: Option<Amount>,
    /// Already made safe to show (see [`display_safe`]).
    pub message: Option<String>,
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// RFC 3986 percent-encoding: everything but unreserved characters.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if is_unreserved(b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The reverse. `+` is a literal plus (RFC 3986), not a space.
fn percent_decode(text: &str) -> Result<String, LinkError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // Exactly two hex digits (`from_str_radix` alone would also
            // take a sign, as in `%+A`).
            let hex = bytes.get(i + 1..i + 3).ok_or(LinkError::BadEncoding)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return Err(LinkError::BadEncoding);
            }
            let hex = std::str::from_utf8(hex).map_err(|_| LinkError::BadEncoding)?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| LinkError::BadEncoding)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| LinkError::BadEncoding)
}

/// Characters removed from someone else's text before it is shown
/// (spec §3): controls, invisible format characters (which can hide or
/// reorder text, such as bidirectional overrides and zero-width
/// characters), and line or paragraph separators. Also characters that
/// draw nothing, or a blank, while counting as a letter (pentest F-21):
/// variation selectors, the combining grapheme joiner, Hangul fillers and
/// the blank Braille pattern, which can pad a name to look like another.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180B}'..='\u{180D}'
                | '\u{180F}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FFA0}'
                | '\u{E0100}'..='\u{E01EF}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Combining marks (the common blocks): they stack on the previous letter.
fn is_combining(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// At most this many combining marks in a row are kept: enough for any
/// real language, too few to draw "Zalgo" text over the rest of a screen.
const MAX_COMBINING_RUN: usize = 2;

/// Text from someone else, made safe to show (spec §3).
pub fn display_safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars().filter(|c| !is_hidden(*c)) {
        if is_combining(c) {
            run += 1;
            if run > MAX_COMBINING_RUN {
                continue;
            }
        } else {
            run = 0;
        }
        out.push(c);
    }
    out
}
/// A strict decimal: digits, then optionally a point and 1 to 8 digits.
fn parse_amount(text: &str) -> Result<Amount, LinkError> {
    let (whole, fraction) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || fraction.is_some_and(|f| !digits(f) || f.len() > 8) {
        return Err(LinkError::BadAmount);
    }
    Amount::parse_kstd(text)
        .filter(|a| !a.is_zero())
        .ok_or(LinkError::BadAmount)
}

fn check_address(hrp: &str, text: &str) -> Result<String, LinkError> {
    let lock = address::decode(hrp, text).map_err(|e| match e {
        AddressError::WrongNetwork { .. } => LinkError::WrongNetwork,
        _ => LinkError::BadAddress,
    })?;
    address::encode(hrp, &lock).map_err(|_| LinkError::BadAddress)
}

/// Builds a payment link (spec §2).
pub fn build(
    hrp: &str,
    to_address: &str,
    amount: Option<Amount>,
    message: Option<&str>,
) -> Result<String, LinkError> {
    let address = check_address(hrp, to_address.trim())?;
    let mut params = Vec::new();
    if let Some(amount) = amount {
        if amount.is_zero() {
            return Err(LinkError::BadAmount);
        }
        params.push(format!("amount={}", amount.to_kstd_string()));
    }
    if let Some(message) = message.map(str::trim).filter(|m| !m.is_empty()) {
        if message.chars().count() > MAX_NOTE_CHARS {
            return Err(LinkError::NoteTooLong);
        }
        params.push(format!("message={}", percent_encode(message)));
    }
    let link = if params.is_empty() {
        format!("{SCHEME}:{address}")
    } else {
        format!("{SCHEME}:{address}?{}", params.join("&"))
    };
    if link.chars().count() > MAX_LINK_CHARS {
        return Err(LinkError::TooLong);
    }
    Ok(link)
}

/// Whether text looks like a payment link at all (so a pasted address and a
/// pasted link can be told apart).
pub fn is_link(text: &str) -> bool {
    text.trim_ascii()
        .get(..SCHEME.len() + 1)
        .is_some_and(|start| start.eq_ignore_ascii_case("keystead:"))
}

/// Parses a payment link for the network with address prefix `hrp`
/// (spec §3). Hostile input: anything doubtful is refused, not guessed.
pub fn parse(hrp: &str, link: &str) -> Result<PaymentRequest, LinkError> {
    let link = link.trim_ascii();
    if link.chars().count() > MAX_LINK_CHARS {
        return Err(LinkError::TooLong);
    }
    if !is_link(link) {
        return Err(LinkError::NotALink);
    }
    // A fragment is read differently by different URL parsers, so the
    // same link could ask for different things in different wallets.
    if link.contains('#') {
        return Err(LinkError::BadEncoding);
    }
    // Safe: `is_link` matched these 9 ASCII bytes.
    let rest = &link[SCHEME.len() + 1..];
    let (address_part, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    // QR codes may carry the address in upper case; mixed case is refused
    // (as in BIP-173).
    let has_upper = address_part.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = address_part.bytes().any(|b| b.is_ascii_lowercase());
    if has_upper && has_lower {
        return Err(LinkError::BadAddress);
    }
    let address = check_address(hrp, &address_part.to_ascii_lowercase())?;
    let mut amount = None;
    let mut message = None;
    let mut seen: Vec<String> = Vec::new();
    for pair in query.into_iter().flat_map(|q| q.split('&')) {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key)?.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if seen.contains(&key) {
            return Err(LinkError::Duplicate);
        }
        seen.push(key.clone());
        match key.as_str() {
            "amount" => amount = Some(parse_amount(&percent_decode(value)?)?),
            "message" => {
                let text = percent_decode(value)?;
                if text.chars().count() > MAX_NOTE_CHARS {
                    return Err(LinkError::NoteTooLong);
                }
                // Trimmed again after cleaning (spec §3 step 4): removing a
                // hidden character can leave spaces at an end.
                let safe = display_safe(text.trim()).trim().to_string();
                message = (!safe.is_empty()).then_some(safe);
            }
            // A required feature this wallet does not know: refuse rather
            // than silently pay without it (BIP-21).
            k if k.starts_with("req-") => return Err(LinkError::Required),
            // Anything else is optional and ignored.
            _ => {}
        }
    }
    Ok(PaymentRequest {
        address,
        amount,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::Network;
    use proptest::prelude::*;

    fn hrp() -> &'static str {
        Network::Regtest.params().hrp
    }

    fn addr() -> String {
        address::encode(hrp(), &[7u8; 32]).unwrap()
    }

    #[test]
    fn builds_and_parses() {
        let link = build(
            hrp(),
            &addr(),
            Amount::parse_kstd("1.5"),
            Some("Rent for October"),
        )
        .unwrap();
        assert_eq!(
            link,
            format!(
                "keystead:{}?amount=1.5&message=Rent%20for%20October",
                addr()
            )
        );
        let request = parse(hrp(), &link).unwrap();
        assert_eq!(request.address, addr());
        assert_eq!(request.amount, Amount::parse_kstd("1.5"));
        assert_eq!(request.message.as_deref(), Some("Rent for October"));
        // Just an address.
        assert_eq!(
            build(hrp(), &addr(), None, Some("  ")).unwrap(),
            format!("keystead:{}", addr())
        );
    }

    #[test]
    fn reads_links_as_other_tools_write_them() {
        let upper = format!(
            "KEYSTEAD:{}?AMOUNT=2&message=a+b%2Bc",
            addr().to_uppercase()
        );
        let request = parse(hrp(), &upper).unwrap();
        assert_eq!(request.address, addr());
        assert_eq!(request.amount, Amount::parse_kstd("2"));
        assert_eq!(request.message.as_deref(), Some("a+b+c"));
        // Unknown optional parameters are ignored; empty pairs too.
        let extra = format!("keystead:{}?label=Shop&&amount=0.00000001", addr());
        assert_eq!(
            parse(hrp(), &extra).unwrap().amount,
            Some(Amount::from_units(1))
        );
    }

    #[test]
    fn refuses_doubtful_links() {
        let a = addr();
        let bad = |link: String| parse(hrp(), &link).unwrap_err();
        assert_eq!(bad(a.clone()), LinkError::NotALink);
        assert_eq!(bad(format!("bitcoin:{a}")), LinkError::NotALink);
        assert_eq!(bad("keystead:rkstd1qqqq".into()), LinkError::BadAddress);
        let testnet = address::encode(Network::Testnet.params().hrp, &[7u8; 32]).unwrap();
        assert_eq!(bad(format!("keystead:{testnet}")), LinkError::WrongNetwork);
        for amount in [
            "0",
            "-1",
            "1e3",
            "1,5",
            ".5",
            "1.",
            "1.123456789",
            " 1",
            "99999999999",
        ] {
            assert_eq!(
                bad(format!("keystead:{a}?amount={}", percent_encode(amount))),
                LinkError::BadAmount,
                "{amount}"
            );
        }
        assert_eq!(
            bad(format!("keystead:{a}?amount=1&amount=2")),
            LinkError::Duplicate
        );
        assert_eq!(
            bad(format!("keystead:{a}?req-expiry=1")),
            LinkError::Required
        );
        assert_eq!(
            bad(format!("keystead:{a}?message=%zz")),
            LinkError::BadEncoding
        );
        assert_eq!(
            bad(format!("keystead:{a}?message=%ff")),
            LinkError::BadEncoding
        );
        assert_eq!(
            bad(format!("keystead:{a}?message=%4")),
            LinkError::BadEncoding
        );
        assert_eq!(
            bad(format!("keystead:{a}?message={}", "x".repeat(81))),
            LinkError::NoteTooLong
        );
        assert_eq!(
            bad(format!("keystead:{a}?x={}", "y".repeat(2_000))),
            LinkError::TooLong
        );
        assert_eq!(
            build(hrp(), &a, None, Some(&"x".repeat(81))).unwrap_err(),
            LinkError::NoteTooLong
        );
    }

    #[test]
    fn notes_are_made_safe_to_show() {
        // A right-to-left override can make "txt.exe" read as "exe.txt".
        let sneaky = format!("keystead:{}?message=%E2%80%AEcall%0Asupport%07", addr());
        assert_eq!(
            parse(hrp(), &sneaky).unwrap().message.as_deref(),
            Some("callsupport")
        );
        assert_eq!(display_safe("Rent ✓ 鍵"), "Rent ✓ 鍵");
    }

    /// The valid and invalid cases published in `tests/vectors`.
    /// A valid link with the amount and safe note it should give.
    type Valid = (String, Option<&'static str>, Option<String>);
    /// An invalid link, why, and the error code it must give.
    type Invalid = (String, &'static str, &'static str);

    fn vector_cases() -> (Vec<Valid>, Vec<Invalid>) {
        let a = addr();
        let testnet = address::encode(Network::Testnet.params().hrp, &[7u8; 32]).unwrap();
        let s = |t: &str| Some(t.to_string());
        let mixed = format!("{}{}", &a[..10], a[10..].to_uppercase());
        let valid = vec![
            (format!("keystead:{a}"), None, None),
            (
                format!("keystead:{a}?amount=1.5&message=Rent%20for%20October"),
                Some("1.5"),
                s("Rent for October"),
            ),
            (
                format!("KEYSTEAD:{}?AMOUNT=0.00000001", a.to_uppercase()),
                Some("0.00000001"),
                None,
            ),
            (
                format!("keystead:{a}?label=Shop&message=a+b%2Bc&amount=21000000"),
                Some("21000000"),
                s("a+b+c"),
            ),
            (
                format!("keystead:{a}?message=%E2%80%AEcall%0Asupport"),
                None,
                s("callsupport"),
            ),
            (
                format!("keystead:{a}?message=Caf%C3%A9%20%E2%9C%93"),
                None,
                s("Café ✓"),
            ),
            (format!("  keystead:{a}?amount=2\n"), Some("2"), None),
            (format!("keystead:{a}?=x&&amount=3"), Some("3"), None),
            // Zero-width characters removed; a combining-mark pile cut to 2.
            (
                format!("keystead:{a}?message=pa%E2%80%8By%20a%CC%81%CC%82%CC%83%CC%84"),
                None,
                s("pay a\u{301}\u{302}"),
            ),
            // Exactly 80 characters, each 2 bytes: allowed.
            (
                format!("keystead:{a}?message={}", "%C3%A9".repeat(80)),
                None,
                s(&"é".repeat(80)),
            ),
        ];
        let invalid = vec![
            (a.clone(), "no scheme", "not_a_link"),
            (format!("bitcoin:{a}"), "another scheme", "not_a_link"),
            (
                "keystead:rkstd1qqqq".to_string(),
                "bad address",
                "bad_address",
            ),
            (
                format!("keystead:{mixed}"),
                "mixed-case address",
                "bad_address",
            ),
            (
                format!("keystead:{testnet}"),
                "another network",
                "wrong_network",
            ),
            (
                format!("keystead:{a}?amount=0"),
                "zero amount",
                "bad_amount",
            ),
            (format!("keystead:{a}?amount=1e3"), "exponent", "bad_amount"),
            (
                format!("keystead:{a}?amount=.5"),
                "no whole part",
                "bad_amount",
            ),
            (
                format!("keystead:{a}?amount=1."),
                "no decimals after the point",
                "bad_amount",
            ),
            (
                format!("keystead:{a}?amount=1.123456789"),
                "more than 8 decimals",
                "bad_amount",
            ),
            (
                format!("keystead:{a}?amount=21000000.00000001"),
                "above the supply cap",
                "bad_amount",
            ),
            (
                format!("keystead:{a}?amount=1&amount=2"),
                "duplicate parameter",
                "duplicate",
            ),
            (
                format!("keystead:{a}?amount=1&%61mount=2"),
                "duplicate once decoded",
                "duplicate",
            ),
            (
                format!("keystead:{a}?Amount=1&amount=2"),
                "duplicate ignoring case",
                "duplicate",
            ),
            (
                format!("keystead:{a}?req-expiry=1"),
                "unknown required parameter",
                "required",
            ),
            (
                format!("keystead:{a}?message=%zz"),
                "bad percent encoding",
                "bad_encoding",
            ),
            (
                format!("keystead:{a}?message=%+A"),
                "a sign is not a hex digit",
                "bad_encoding",
            ),
            (
                format!("keystead:{a}?message=%ff"),
                "not UTF-8",
                "bad_encoding",
            ),
            (
                format!("keystead:{a}?message=hi#&amount=5"),
                "a fragment",
                "bad_encoding",
            ),
            (
                format!("keystead:{a}?message={}", "x".repeat(81)),
                "note over 80 characters",
                "note_too_long",
            ),
            (
                format!("keystead:{a}?message={}", "%C3%A9".repeat(81)),
                "note over 80 characters, multibyte",
                "note_too_long",
            ),
            (
                format!("keystead:{a}?x={}", "y".repeat(2_000)),
                "over 2,000 characters",
                "too_long",
            ),
        ];
        (valid, invalid)
    }
    #[test]
    #[ignore]
    fn write_vectors() {
        use serde_json::json;
        let (valid, invalid) = vector_cases();
        let file = json!({
            "spec": "docs/spec/payment-links.md",
            "network": "regtest",
            "address_prefix": hrp(),
            "valid": valid.iter().map(|(link, amount, message)| json!({
                "link": link,
                "address": addr(),
                "amount": amount,
                "message": message,
            })).collect::<Vec<_>>(),
            "invalid": invalid.iter().map(|(link, why, code)| json!({"link": link, "why": why, "error": code})).collect::<Vec<_>>(),
        });
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/vectors/payment_links.json"
        );
        std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
    }

    /// The published vectors (spec §5) still hold.
    #[test]
    fn vectors() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/payment_links.json"))
                .unwrap();
        let valid = file["valid"].as_array().unwrap();
        let invalid = file["invalid"].as_array().unwrap();
        assert!(valid.len() >= 10 && invalid.len() >= 22);
        for v in valid {
            let request = parse(hrp(), v["link"].as_str().unwrap()).unwrap();
            assert_eq!(request.address, v["address"].as_str().unwrap());
            assert_eq!(
                request.amount,
                v["amount"].as_str().map(|a| Amount::parse_kstd(a).unwrap())
            );
            assert_eq!(request.message.as_deref(), v["message"].as_str());
        }
        for v in invalid {
            let Err(error) = parse(hrp(), v["link"].as_str().unwrap()) else {
                panic!("accepted: {}", v["why"]);
            };
            assert_eq!(error.code(), v["error"].as_str().unwrap(), "{}", v["why"]);
        }
    }

    #[test]
    fn blank_and_selector_characters_are_removed() {
        // Pentest F-21: each draws nothing (or a blank) yet passed before.
        for hidden in [
            '\u{FE00}',
            '\u{FE0F}',
            '\u{E0100}',
            '\u{E01EF}',
            '\u{115F}',
            '\u{1160}',
            '\u{3164}',
            '\u{FFA0}',
            '\u{2800}',
            '\u{034F}',
            '\u{180B}',
            '\u{180F}',
        ] {
            assert_eq!(
                display_safe(&format!("Al{hidden}ice")),
                "Alice",
                "{hidden:?}"
            );
        }
        // Ordinary letters and marks are kept.
        assert_eq!(display_safe("Zo\u{0308}e \u{D55C}"), "Zo\u{0308}e \u{D55C}");
    }

    /// A hidden character before spaces: once it is removed, the spaces are
    /// at the end of the note, and go too.
    #[test]
    fn spaces_left_by_removed_hidden_characters_are_trimmed() {
        let link = format!("keystead:{}?message=%01%20%20%20hi%20%E2%80%8B", addr());
        assert_eq!(parse(hrp(), &link).unwrap().message.as_deref(), Some("hi"));
    }

    proptest! {
        #[test]
        fn round_trips(units in 1u64..=keystead_common::MAX_SUPPLY.units(), note in "\\PC{0,80}") {
            let amount = Amount::from_units(units);
            let link = build(hrp(), &addr(), Some(amount), Some(&note)).unwrap();
            let request = parse(hrp(), &link).unwrap();
            prop_assert_eq!(request.amount, Some(amount));
            let expected = display_safe(note.trim()).trim().to_string();
            prop_assert_eq!(request.message, (!expected.is_empty()).then_some(expected));
        }

        /// Read, written and read again: the same request (found by the
        /// `payment_link` fuzz target before the second trim).
        #[test]
        fn a_note_read_is_written_back_unchanged(note in "\\PC{0,80}") {
            let link = build(hrp(), &addr(), None, Some(&note)).unwrap();
            let first = parse(hrp(), &link).unwrap();
            let again = parse(
                hrp(),
                &build(hrp(), &addr(), None, first.message.as_deref()).unwrap(),
            )
            .unwrap();
            prop_assert_eq!(again, first);
        }

        #[test]
        fn never_panics(text in "\\PC{0,300}") {
            let _ = parse(hrp(), &format!("keystead:{text}"));
            let _ = parse(hrp(), &text);
        }
    }
}
