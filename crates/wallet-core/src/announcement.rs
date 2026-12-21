//! Signed announcements from the Keystead team (updates-and-vaults.md
//! Part 1 §1): a short text, signed offline with an ed25519 team key and
//! checked against a public key built into the app.
//!
//! The format is one small JSON object:
//!
//! ```json
//! {"network":"testnet","id":7,"level":"important",
//!  "text":"Version 0.4.2 fixes a sync problem. Update now.",
//!  "issued":1793000000,"expires":1794000000,"min_version":"0.4.2",
//!  "signature":"<128 hex digits>"}
//! ```
//!
//! The signature covers [`signing_bytes`]: a domain tag, then every field
//! in a fixed order, each variable-length one prefixed by its length, so no
//! two announcements encode alike and no other Keystead signature (votes,
//! messages, transactions: other tags) can be replayed as one.
//!
//! **Text only.** Announcements can't carry links, addresses or requests:
//! the only thing the app offers with one is "Update now", which goes to
//! the built-in, signature-checking updater. [`check_text`] is the rule; the
//! signing tool refuses what the app would drop, so the owner finds out
//! before publishing. A stolen team key can then still say something, but
//! cannot point anyone to a fake download, a payment address or a website.
//!
//! Signing and checking use `ed25519-dalek` (audited, already used for
//! SOL); nothing here is our own cryptography.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use keystead_consensus::Network;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::link::display_safe;

/// The domain tag at the start of every signed encoding.
pub const DOMAIN: &[u8] = b"KSTD/announcement/v1";
/// The most a fetched announcement file may be, before it is even parsed.
pub const MAX_JSON_BYTES: usize = 4_096;
/// The longest text, in characters (about three sentences).
pub const MAX_TEXT_CHARS: usize = 400;
/// An announcement may be shown for at most this long after it was issued,
/// so a forgotten one can't stay up for years.
pub const MAX_LIFETIME_SECS: u64 = 180 * 86_400;
/// How far in the future `issued` may be, for clocks set a little wrong.
pub const MAX_ISSUED_AHEAD_SECS: u64 = 86_400;
/// Letters-and-digits words adding up to this many characters look like an
/// address, key or hash, even split into groups (see [`check_text`]).
pub const MAX_MIXED_CHARS: usize = 20;
/// A run of this many letters and digits with nothing between them reads
/// as an address, key or hash: the shortest coin address the wallet knows
/// (base58, 26 characters) is longer, the longest common words shorter.
pub const MAX_RUN_CHARS: usize = 25;

/// How prominently the app shows an announcement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// A banner on Home, dismissable.
    Info,
    /// A banner on every screen until the app is updated.
    Important,
    /// A full-screen notice on every start until the app is updated.
    Critical,
}

impl Level {
    fn code(self) -> u8 {
        match self {
            Level::Info => 0,
            Level::Important => 1,
            Level::Critical => 2,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Important => "important",
            Level::Critical => "critical",
        }
    }

    pub fn from_name(name: &str) -> Option<Level> {
        [Level::Info, Level::Important, Level::Critical]
            .into_iter()
            .find(|l| l.name() == name)
    }
}

/// An announcement's content: everything the signature covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Announcement {
    /// The network it is for (`regtest`, `testnet`, `mainnet`).
    pub network: String,
    /// Rises with every new announcement: an older or repeated id is
    /// refused (no rollback to an earlier message).
    pub id: u64,
    pub level: Level,
    pub text: String,
    /// Unix seconds.
    pub issued: u64,
    /// Unix seconds; not shown from then on.
    pub expires: u64,
    /// Shown only to versions older than this one (`major.minor.patch`):
    /// updating to it makes the announcement go away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
}

/// The JSON as published: the content and its signature, nothing else.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    network: String,
    id: u64,
    level: Level,
    text: String,
    issued: u64,
    expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_version: Option<String>,
    signature: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AnnouncementError {
    #[error("the announcement is over {MAX_JSON_BYTES} bytes")]
    TooLarge,
    #[error("the announcement is not in the expected format")]
    Malformed,
    #[error("the signature does not check out")]
    BadSignature,
    #[error("the announcement is for another network")]
    WrongNetwork,
    #[error("unknown network `{0}`")]
    UnknownNetwork(String),
    #[error("the announcement has expired")]
    Expired,
    #[error("the announcement is dated in the future")]
    FromTheFuture,
    #[error("an announcement must expire after it is issued, and within 180 days")]
    BadLifetime,
    #[error("the id must be 1 or more")]
    BadId,
    #[error("min_version must look like 1.2.3")]
    BadVersion,
    #[error("important and critical announcements need a min_version")]
    NeedsMinVersion,
    #[error("the text {0}")]
    BadText(&'static str),
}

/// The bytes the signature covers: the domain tag, then each field in a
/// fixed order, variable-length ones prefixed by their length.
///
/// `tag | u8 len | network | id u64 BE | level u8 | issued u64 BE |
/// expires u64 BE | u8 len | min_version (empty when none) | u16 BE len |
/// text`.
pub fn signing_bytes(a: &Announcement) -> Result<Vec<u8>, AnnouncementError> {
    let network = a.network.as_bytes();
    let version = a.min_version.as_deref().unwrap_or("").as_bytes();
    let text = a.text.as_bytes();
    let network_len = u8::try_from(network.len()).map_err(|_| AnnouncementError::Malformed)?;
    let version_len = u8::try_from(version.len()).map_err(|_| AnnouncementError::BadVersion)?;
    let text_len =
        u16::try_from(text.len()).map_err(|_| AnnouncementError::BadText("is too long"))?;
    let mut out =
        Vec::with_capacity(DOMAIN.len() + 32 + network.len() + version.len() + text.len());
    out.extend_from_slice(DOMAIN);
    out.push(network_len);
    out.extend_from_slice(network);
    out.extend_from_slice(&a.id.to_be_bytes());
    out.push(a.level.code());
    out.extend_from_slice(&a.issued.to_be_bytes());
    out.extend_from_slice(&a.expires.to_be_bytes());
    out.push(version_len);
    out.extend_from_slice(version);
    out.extend_from_slice(&text_len.to_be_bytes());
    out.extend_from_slice(text);
    Ok(out)
}

/// `major.minor.patch`, each 1 to 5 digits.
fn plain_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Dots and at signs that look like `.` and `@` (ideographic, full-width,
/// half-width, small and leader forms), turned into the plain ones before
/// the link rule runs, so an ideographic full stop between `site` and
/// `com` is caught as `site.com`.
fn plain_punctuation(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{3002}' | '\u{FF0E}' | '\u{FF61}' | '\u{FE52}' | '\u{2024}' | '\u{0701}'
            | '\u{0702}' => '.',
            '\u{FF20}' | '\u{FE6B}' => '@',
            c => c,
        })
        .collect()
}

/// Whether some stretch of the text reads like a web address or an IPv4
/// address. The text is cut into pieces of letters, digits, `-` and `.`
/// (so `site.com/get` and `evil.com:8080` yield `site.com` and
/// `evil.com`); a piece is refused when a label after a dot starts with two
/// or more letters (`site.com`, `Settings.Updates`; but `0.4.2`, `v0.4`
/// and `e.g` pass), or when it holds four dot-separated numbers in a row
/// (`203.0.113.5`).
fn looks_like_domain_or_ip(text: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '.'))
        .any(|piece| {
            let labels: Vec<&str> = piece.split('.').collect();
            let named = labels.windows(2).any(|pair| {
                let letters = pair[1].chars().take_while(|c| c.is_alphabetic()).count();
                !pair[0].is_empty() && letters >= 2
            });
            let numbered = labels.windows(4).any(|four| {
                four.iter()
                    .all(|l| (1..=3).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_digit()))
            });
            named || numbered
        })
}

/// The text rule (updates-and-vaults.md: "no links, no addresses, no
/// requests"). It refuses, rather than rewrites, so what is signed is what
/// is shown:
///
/// - not empty, at most [`MAX_TEXT_CHARS`] characters, one line;
/// - no hidden or direction-changing characters (anything
///   [`display_safe`] would remove);
/// - no link: no `://`, `www.`, `@`, and no word shaped like `name.tld`;
/// - no address, key or hash: no run of [`MAX_RUN_CHARS`] letters and
///   digits, and words that mix letters and digits may not add up to
///   [`MAX_MIXED_CHARS`] characters, so one split into groups (`bc1q 7cyr
///   …`) is caught too, while `v0.4.2` or `24h` pass.
///
/// Requests ("send", "type your words") can't be told apart from text by a
/// rule; the guard there is that the app offers no action but Update now.
pub fn check_text(text: &str) -> Result<(), AnnouncementError> {
    if text.trim().is_empty() {
        return Err(AnnouncementError::BadText("is empty"));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(AnnouncementError::BadText("is over 400 characters"));
    }
    if text.contains('\n') || display_safe(text) != text {
        return Err(AnnouncementError::BadText(
            "has a line break or a hidden or direction-changing character",
        ));
    }
    check_no_links(text)
}

/// The link and address part of [`check_text`], for any length of text
/// (the app also applies it to release notes).
pub fn check_no_links(text: &str) -> Result<(), AnnouncementError> {
    let text = plain_punctuation(text);
    let text = text.as_str();
    let lower = text.to_lowercase();
    if lower.contains("://") || lower.contains("www.") || lower.contains('@') {
        return Err(AnnouncementError::BadText("looks like it holds a link"));
    }
    if looks_like_domain_or_ip(text) {
        return Err(AnnouncementError::BadText(
            "has something shaped like a web or IP address (name.tld, 1.2.3.4)",
        ));
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut run = 0usize;
    for c in text.chars() {
        run = if c.is_alphanumeric() { run + 1 } else { 0 };
        if run >= MAX_RUN_CHARS {
            return Err(AnnouncementError::BadText(
                "has a long run of letters and digits, like an address or key",
            ));
        }
    }
    let mixed: usize = words
        .iter()
        .map(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            let letters = w.chars().any(char::is_alphabetic);
            let digits = w.chars().any(|c| c.is_ascii_digit());
            if letters && digits {
                w.chars().filter(|c| c.is_alphanumeric()).count()
            } else {
                0
            }
        })
        .sum();
    if mixed >= MAX_MIXED_CHARS {
        return Err(AnnouncementError::BadText(
            "has too many words mixing letters and digits, like an address split into groups",
        ));
    }
    Ok(())
}

/// Every rule on the content that doesn't depend on the clock.
pub fn check_fields(a: &Announcement) -> Result<Network, AnnouncementError> {
    let network = Network::from_name(&a.network)
        .ok_or_else(|| AnnouncementError::UnknownNetwork(a.network.clone()))?;
    if a.id == 0 {
        return Err(AnnouncementError::BadId);
    }
    if a.expires <= a.issued || a.expires - a.issued > MAX_LIFETIME_SECS {
        return Err(AnnouncementError::BadLifetime);
    }
    if a.min_version.as_deref().is_some_and(|v| !plain_version(v)) {
        return Err(AnnouncementError::BadVersion);
    }
    // Important and critical ones show until the app is updated: they must
    // say past which version, or they'd stay up after the update.
    if a.level != Level::Info && a.min_version.is_none() {
        return Err(AnnouncementError::NeedsMinVersion);
    }
    check_text(&a.text)?;
    Ok(network)
}

/// Signs `a` (after checking it as the app will) and returns the JSON to
/// publish. For the offline signing tool.
pub fn sign(a: &Announcement, key: &SigningKey) -> Result<String, AnnouncementError> {
    check_fields(a)?;
    let signature = key.sign(&signing_bytes(a)?);
    let wire = Wire {
        network: a.network.clone(),
        id: a.id,
        level: a.level,
        text: a.text.clone(),
        issued: a.issued,
        expires: a.expires,
        min_version: a.min_version.clone(),
        signature: hex::encode(signature.to_bytes()),
    };
    serde_json::to_string(&wire).map_err(|_| AnnouncementError::Malformed)
}

/// Checks a fetched announcement file: size, format, every field rule,
/// the network, the dates against `now`, and the signature against `key`.
/// Only an announcement that passes all of it comes back.
pub fn verify(
    json: &[u8],
    key: &VerifyingKey,
    network: Network,
    now: u64,
) -> Result<Announcement, AnnouncementError> {
    if json.len() > MAX_JSON_BYTES {
        return Err(AnnouncementError::TooLarge);
    }
    let wire: Wire = serde_json::from_slice(json).map_err(|_| AnnouncementError::Malformed)?;
    let mut sig = [0u8; 64];
    hex::decode_to_slice(&wire.signature, &mut sig).map_err(|_| AnnouncementError::Malformed)?;
    let a = Announcement {
        network: wire.network,
        id: wire.id,
        level: wire.level,
        text: wire.text,
        issued: wire.issued,
        expires: wire.expires,
        min_version: wire.min_version,
    };
    // Strict: no malleable or small-order signatures (RFC 8032 checks).
    key.verify_strict(&signing_bytes(&a)?, &Signature::from_bytes(&sig))
        .map_err(|_| AnnouncementError::BadSignature)?;
    if check_fields(&a)? != network {
        return Err(AnnouncementError::WrongNetwork);
    }
    if a.issued > now.saturating_add(MAX_ISSUED_AHEAD_SECS) {
        return Err(AnnouncementError::FromTheFuture);
    }
    if now >= a.expires {
        return Err(AnnouncementError::Expired);
    }
    Ok(a)
}

/// A new team key from the OS's random source. The caller writes its
/// 32-byte seed to a private file and wipes it.
pub fn new_key() -> Result<SigningKey, getrandom::Error> {
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::getrandom(seed.as_mut())?;
    Ok(SigningKey::from_bytes(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    /// A throwaway key made for these tests.
    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn sample() -> Announcement {
        Announcement {
            network: "testnet".into(),
            id: 3,
            level: Level::Important,
            text: "Version 0.4.2 fixes a sync problem. Update now from Settings.".into(),
            issued: NOW - 60,
            expires: NOW + 86_400,
            min_version: Some("0.4.2".into()),
        }
    }

    fn check(a: &Announcement) -> Result<Announcement, AnnouncementError> {
        let json = sign(a, &key())?;
        verify(
            json.as_bytes(),
            &key().verifying_key(),
            Network::Testnet,
            NOW,
        )
    }

    #[test]
    fn a_good_announcement_verifies() {
        assert_eq!(check(&sample()), Ok(sample()));
        let mut plain = sample();
        plain.min_version = None;
        plain.level = Level::Info;
        assert_eq!(check(&plain), Ok(plain));
        let mut critical = sample();
        critical.level = Level::Critical;
        assert_eq!(check(&critical), Ok(critical));
    }

    #[test]
    fn important_and_critical_need_a_min_version() {
        for level in [Level::Important, Level::Critical] {
            let mut a = sample();
            a.level = level;
            a.min_version = None;
            assert_eq!(check_fields(&a), Err(AnnouncementError::NeedsMinVersion));
            assert_eq!(sign(&a, &key()), Err(AnnouncementError::NeedsMinVersion));
            // Signed by hand anyway: still refused on verify.
            let sig = key().sign(&signing_bytes(&a).unwrap());
            let json = serde_json::json!({
                "network": "testnet", "id": a.id, "level": level.name(),
                "text": a.text, "issued": a.issued, "expires": a.expires,
                "signature": hex::encode(sig.to_bytes()),
            })
            .to_string();
            assert_eq!(
                verify(
                    json.as_bytes(),
                    &key().verifying_key(),
                    Network::Testnet,
                    NOW
                ),
                Err(AnnouncementError::NeedsMinVersion)
            );
        }
    }

    #[test]
    fn a_changed_field_or_signature_is_refused() {
        let json = sign(&sample(), &key()).unwrap();
        let vk = key().verifying_key();
        for (from, to) in [
            ("\"id\":3", "\"id\":4"),
            ("important", "critical"),
            ("sync problem", "sync trouble"),
            ("0.4.2\"", "0.4.3\""),
        ] {
            let forged = json.replacen(from, to, 1);
            assert_ne!(forged, json, "{from}");
            assert_eq!(
                verify(forged.as_bytes(), &vk, Network::Testnet, NOW),
                Err(AnnouncementError::BadSignature),
                "{from}"
            );
        }
        // Dropping min_version changes the signed bytes too.
        let dropped = json.replacen(",\"min_version\":\"0.4.2\"", "", 1);
        assert_eq!(
            verify(dropped.as_bytes(), &vk, Network::Testnet, NOW),
            Err(AnnouncementError::BadSignature)
        );
        // A flipped bit in the signature itself.
        let sig_at = json.find("\"signature\":\"").unwrap() + 13;
        let mut bytes = json.into_bytes();
        bytes[sig_at] = if bytes[sig_at] == b'0' { b'1' } else { b'0' };
        assert_eq!(
            verify(&bytes, &vk, Network::Testnet, NOW),
            Err(AnnouncementError::BadSignature)
        );
    }

    #[test]
    fn another_key_or_network_is_refused() {
        let json = sign(&sample(), &key()).unwrap();
        let other = SigningKey::from_bytes(&[8u8; 32]).verifying_key();
        assert_eq!(
            verify(json.as_bytes(), &other, Network::Testnet, NOW),
            Err(AnnouncementError::BadSignature)
        );
        assert_eq!(
            verify(
                json.as_bytes(),
                &key().verifying_key(),
                Network::Mainnet,
                NOW
            ),
            Err(AnnouncementError::WrongNetwork)
        );
    }

    #[test]
    fn dates_are_checked() {
        let json = sign(&sample(), &key()).unwrap();
        let vk = key().verifying_key();
        let expires = sample().expires;
        assert_eq!(
            verify(json.as_bytes(), &vk, Network::Testnet, expires),
            Err(AnnouncementError::Expired)
        );
        assert!(verify(json.as_bytes(), &vk, Network::Testnet, expires - 1).is_ok());
        let mut future = sample();
        future.issued = NOW + MAX_ISSUED_AHEAD_SECS + 1;
        future.expires = future.issued + 10;
        assert_eq!(check(&future), Err(AnnouncementError::FromTheFuture));
        let mut long = sample();
        long.expires = long.issued + MAX_LIFETIME_SECS + 1;
        assert_eq!(check(&long), Err(AnnouncementError::BadLifetime));
        let mut backwards = sample();
        backwards.expires = backwards.issued;
        assert_eq!(check(&backwards), Err(AnnouncementError::BadLifetime));
    }

    #[test]
    fn oversized_or_malformed_files_are_refused() {
        let vk = key().verifying_key();
        let big = vec![b' '; MAX_JSON_BYTES + 1];
        assert_eq!(
            verify(&big, &vk, Network::Testnet, NOW),
            Err(AnnouncementError::TooLarge)
        );
        let json = sign(&sample(), &key()).unwrap();
        let extra = json.replacen('{', "{\"url\":\"x\",", 1);
        assert_eq!(
            verify(extra.as_bytes(), &vk, Network::Testnet, NOW),
            Err(AnnouncementError::Malformed)
        );
        for junk in ["", "[]", "null", "{\"id\":1}"] {
            assert_eq!(
                verify(junk.as_bytes(), &vk, Network::Testnet, NOW),
                Err(AnnouncementError::Malformed),
                "{junk}"
            );
        }
        let mut bad = sample();
        bad.min_version = Some("v1".into());
        assert_eq!(check(&bad), Err(AnnouncementError::BadVersion));
        bad.min_version = None;
        bad.id = 0;
        assert_eq!(check(&bad), Err(AnnouncementError::BadId));
    }

    #[test]
    fn links_addresses_and_hidden_characters_are_refused() {
        for text in [
            "Download the fix at https://keystead-update.example now.",
            "Go to keystead-wallet.com for the new version.",
            "Visit www.keystead.org",
            "Write to support@keystead.org",
            "Open the update at abcdef.onion today.",
            "Send 1 BTC to bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq to verify.",
            "Pay bc1q ar0s rrr7 xfkv y5l6 43ly dnw9 re59 to verify.",
            "Pay 0x52908400098527886E0F7030069857D2E4169EE7 now",
            "Get it from keystead-fix.com/get today.",
            "Connect to evil.com:8080 now.",
            "Connect to 203.0.113.5 to update.",
            "Go to keystead\u{3002}com now.",
            "Go to keystead\u{FF0E}com now.",
            "Go to keystead\u{FF61}com now.",
            "Write to help\u{FF20}keystead now.",
            "Open (keystead.org) for help.",
            "Update now\u{202E}gnp.exe",
            "Line one\nline two",
            "Hidden\u{200B}space",
            "",
            "   ",
        ] {
            assert!(
                matches!(check_text(text), Err(AnnouncementError::BadText(_))),
                "{text:?}"
            );
        }
        assert!(check_text(&"a".repeat(MAX_TEXT_CHARS + 1)).is_err());
    }

    #[test]
    fn ordinary_text_passes() {
        for text in [
            "Version 0.4.2 fixes a sync problem. Update now.",
            "Testnet v0.4 is live: finality checkpoints every 20 blocks.",
            "A security fix for 24h staking waits, e.g. after a restart. Update now.",
            "Internationalisation is better. Thanks for testing Keystead!",
        ] {
            assert_eq!(check_text(text), Ok(()), "{text}");
        }
    }

    #[test]
    fn the_encoding_is_fixed_and_length_prefixed() {
        let a = Announcement {
            network: "regtest".into(),
            id: 1,
            level: Level::Info,
            text: "Hi".into(),
            issued: 2,
            expires: 3,
            min_version: None,
        };
        let mut want = DOMAIN.to_vec();
        want.push(7);
        want.extend_from_slice(b"regtest");
        want.extend_from_slice(&1u64.to_be_bytes());
        want.push(0);
        want.extend_from_slice(&2u64.to_be_bytes());
        want.extend_from_slice(&3u64.to_be_bytes());
        want.push(0);
        want.extend_from_slice(&2u16.to_be_bytes());
        want.extend_from_slice(b"Hi");
        assert_eq!(signing_bytes(&a).unwrap(), want);
        // Moving text into the version can't produce the same bytes.
        let mut b = a.clone();
        b.min_version = Some("Hi".into());
        b.text = String::new();
        assert_ne!(signing_bytes(&a).unwrap(), signing_bytes(&b).unwrap());
    }

    #[test]
    fn new_keys_differ() {
        let a = new_key().unwrap();
        let b = new_key().unwrap();
        assert_ne!(a.verifying_key(), b.verifying_key());
    }
}
