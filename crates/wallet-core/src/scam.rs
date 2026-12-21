//! Scam warnings on untrusted notes (`docs/design/wallet-safety.md`, Part 2
//! and §6.1): the note in a payment link, or in a chat request for money,
//! is someone else's text. A note that asks for secrets, points somewhere
//! to "fix" something, or gives a number to call is the dust-plus-memo
//! pattern seen on other chains. The wallet labels it; it never blocks the
//! payment, and it never claims a note without a label is safe.
//!
//! A plain heuristic, deliberately: it will miss some scams and label some
//! honest notes. The label says what it saw.

/// Why a note looks like a scam, most serious first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteWarning {
    /// It mentions recovery words, a seed, a private key or a password.
    AsksForSecrets,
    /// It carries a web link.
    Link,
    /// It carries a phone number.
    PhoneNumber,
    /// "Refund", "support", "verify", "urgent" and the like.
    Pressure,
}

impl NoteWarning {
    /// The warning in plain words, for the payment review.
    pub fn words(self) -> &'static str {
        match self {
            NoteWarning::AsksForSecrets => {
                "This note mentions your recovery words, keys or password. Keystead never asks \
                 for them, and no one else should either: anyone who has them can take your money."
            }
            NoteWarning::Link => {
                "This note has a web link. Scammers send links that look like help or a refund. \
                 Don't open it to \"fix\" anything about your wallet."
            }
            NoteWarning::PhoneNumber => {
                "This note gives a phone number. Keystead has no phone support, and scammers ask \
                 people to call them."
            }
            NoteWarning::Pressure => {
                "This note uses words scammers use (a refund, support, verifying, a deadline). \
                 Don't pay because a note tells you to: check with the person another way."
            }
        }
    }
}

/// Words that point at the user's secrets.
const SECRETS: &[&str] = &[
    "recovery phrase",
    "recovery words",
    "seed phrase",
    "seed words",
    "secret words",
    "secret phrase",
    "private key",
    "mnemonic",
    "password",
    "passphrase",
    "12 word",
    "24 word",
    "twelve word",
];

/// Words of the refund-and-support pattern, matched as whole words.
const PRESSURE: &[&str] = &[
    "refund",
    "support",
    "helpdesk",
    "verify",
    "verification",
    "validate",
    "urgent",
    "suspended",
    "locked",
    "compensation",
    "airdrop",
    "giveaway",
    "double",
    "unlock",
    "restore",
    "sync",
    "claim",
];

/// The most serious warning `note` calls for, if any.
pub fn note_warning(note: &str) -> Option<NoteWarning> {
    let lower = note.to_lowercase();
    // "recovery-phrase", "12-word", doubled spaces: one spacing for the
    // phrases.
    let spaced = lower
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if SECRETS.iter().any(|w| spaced.contains(w)) {
        return Some(NoteWarning::AsksForSecrets);
    }
    if has_link(&lower) {
        return Some(NoteWarning::Link);
    }
    if has_phone_number(&lower) {
        return Some(NoteWarning::PhoneNumber);
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if PRESSURE.iter().any(|p| words.contains(p)) {
        return Some(NoteWarning::Pressure);
    }
    None
}

/// A URL, or a bare domain such as `example.com/help`.
fn has_link(lower: &str) -> bool {
    if lower.contains("://") || lower.contains("www.") {
        return true;
    }
    // A word with a dot followed by two or more letters: a domain name.
    lower.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        word.split_once('.').is_some_and(|(name, rest)| {
            let tld: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            !name.is_empty() && name.chars().any(|c| c.is_ascii_alphabetic()) && tld.len() >= 2
        })
    })
}

/// Words that go with a number to call or message.
const CALL: &[&str] = &[
    "call", "phone", "tel", "text", "whatsapp", "telegram", "signal", "contact", "ring",
];

/// Seven or more digits, allowing the spaces, dashes, dots and brackets of
/// a written phone number, that start with a `+` or come with a word like
/// "call" (so an invoice number or a date isn't taken for one).
fn has_phone_number(lower: &str) -> bool {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let asks_to_call = CALL.iter().any(|c| words.contains(c));
    let mut digits = 0;
    let mut plus = false;
    let mut previous = ' ';
    for c in lower.chars() {
        if c.is_ascii_digit() {
            if digits == 0 {
                plus = previous == '+';
            }
            digits += 1;
            if digits >= 7 && (plus || asks_to_call) {
                return true;
            }
        } else if !matches!(c, ' ' | '-' | '.' | '(' | ')' | '+') {
            digits = 0;
        }
        if !c.is_whitespace() && c != '(' {
            previous = c;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scam_notes_are_labelled_by_what_they_do() {
        let cases = [
            ("Refund pending, call support", Some(NoteWarning::Pressure)),
            (
                "Enter your recovery phrase to receive",
                Some(NoteWarning::AsksForSecrets),
            ),
            (
                "send your private key to unlock",
                Some(NoteWarning::AsksForSecrets),
            ),
            (
                "type your 12-word recovery-phrase",
                Some(NoteWarning::AsksForSecrets),
            ),
            (
                "your  secret   words please",
                Some(NoteWarning::AsksForSecrets),
            ),
            (
                "visit https://keystead-help.example",
                Some(NoteWarning::Link),
            ),
            ("go to keystead-refund.com now", Some(NoteWarning::Link)),
            (
                "Call +1 (555) 012-3456 for help",
                Some(NoteWarning::PhoneNumber),
            ),
            ("URGENT: wallet suspended", Some(NoteWarning::Pressure)),
        ];
        for (note, expected) in cases {
            assert_eq!(note_warning(note), expected, "{note}");
        }
    }

    #[test]
    fn everyday_notes_pass() {
        for note in [
            "",
            "Dinner on Friday",
            "rent for March",
            "Thanks! 2 coffees",
            "half of the 3.5 KSTD we said",
            "Supported by our club",
            "invoice 20261024",
            "lunch 12.50",
            "order 4417 2093 5521",
        ] {
            assert_eq!(note_warning(note), None, "{note}");
        }
    }
}
