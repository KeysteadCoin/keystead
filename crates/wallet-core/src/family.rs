//! Family recovery on paper (ADR 0025): the record of who holds a piece,
//! and the printable page each piece is written to. The pieces themselves
//! come from [`crate::phrase::RecoveryPhrase::family_pieces`] (ADR 0024).
//!
//! Pieces go from Rust straight to files the user chose; they never pass
//! through the UI. The record keeps names and ticks only, never a piece,
//! and lives in the encrypted safety file because the names are personal.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Longest holder name accepted.
pub const MAX_NAME_CHARS: usize = 40;

/// One person holding a piece.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Holder {
    pub name: String,
    /// The user ticked "I gave this piece to …".
    pub given: bool,
}

/// The current family split. Holds no secret.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FamilyRecord {
    pub threshold: u8,
    pub count: u8,
    /// Unix seconds.
    pub created_at: u64,
    pub holders: Vec<Holder>,
    /// Page files written and not yet deleted through the app.
    pub files: Vec<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FamilyError {
    #[error("give each person a name of 1 to 40 characters")]
    BadName,
    #[error("give each person a different name")]
    SameName,
    #[error("there must be one name per piece")]
    WrongCount,
}

/// The first line of every page, used to recognise one before deleting.
const PAGE_START: &str = "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">";

/// Whether the file at `path` starts like one of our pages.
pub fn is_page(path: &Path) -> bool {
    let mut start = [0u8; PAGE_START.len()];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut start))
        .is_ok_and(|()| start.as_slice() == PAGE_START.as_bytes())
}

/// Checks the holders' names: one per piece, distinct, 1 to 40 visible
/// characters. Returns them trimmed.
pub fn check_names(names: &[String], count: u8) -> Result<Vec<String>, FamilyError> {
    if names.len() != usize::from(count) {
        return Err(FamilyError::WrongCount);
    }
    let names: Vec<String> = names.iter().map(|n| n.trim().to_string()).collect();
    for name in &names {
        let chars = name.chars().count();
        // No control or invisible characters (which can reorder or hide
        // text on the page and in Settings).
        if chars == 0 || chars > MAX_NAME_CHARS || crate::link::display_safe(name) != *name {
            return Err(FamilyError::BadName);
        }
    }
    for (i, name) in names.iter().enumerate() {
        if names[..i]
            .iter()
            .any(|n| n.to_lowercase() == name.to_lowercase())
        {
            return Err(FamilyError::SameName);
        }
    }
    Ok(names)
}

/// A file name for a holder's page: letters, digits, spaces, `-` and `_`
/// kept, anything else (path separators included) replaced.
pub fn file_name(index: usize, count: u8, name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "Keystead recovery piece {} of {} - for {}.html",
        index + 1,
        count,
        safe.trim()
    )
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A calendar date (UTC) for the page, from Unix seconds.
pub fn date(unix: u64) -> String {
    // Howard Hinnant's days-to-civil algorithm.
    let days = (unix / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The printable page for one piece: large type, plain instructions, and
/// nothing that runs or loads from anywhere (no scripts, links or remote
/// resources). Built in one pre-sized buffer that is wiped when dropped,
/// so no copy of the words is left behind in freed memory.
pub fn page(
    index: usize,
    count: u8,
    threshold: u8,
    holder: &str,
    words: &str,
    created_at: u64,
) -> Zeroizing<String> {
    let holder = escape(holder);
    let n = index + 1;
    let mut out = Zeroizing::new(String::with_capacity(4_096 + words.len() * 2));
    // Writing to a String cannot fail.
    let _ = write!(
        out,
        r#"{PAGE_START}
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>Keystead recovery piece {n} of {count}</title>
<style>
body {{ font-family: system-ui, sans-serif; font-size: 20px; line-height: 1.5; color: #000; background: #fff; margin: 2em; }}
h1 {{ font-size: 28px; }}
ol {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 0.4em 2em; font-size: 24px; font-weight: 700; border: 3px solid #000; padding: 1em 1em 1em 3em; }}
.warn {{ border: 3px solid #000; padding: 0.6em; font-weight: 700; }}
</style>
</head>
<body>
<h1>Keystead recovery piece {n} of {count}</h1>
<p>For <strong>{holder}</strong> · made on {date}</p>
<p class="warn">Keep this page somewhere safe and private. Never type these words into a website, and never give them to anyone who contacts you about them, even someone who says they're from Keystead.</p>
<p>This is one of {count} pieces. Any {threshold} of them together can rebuild the wallet of the person who gave it to you. On its own, this page can do nothing.</p>
<ol>"#,
        date = date(created_at),
    );
    // Recovery-piece words are plain lower-case letters: nothing to escape.
    for word in words.split_whitespace() {
        out.push_str("<li>");
        out.push_str(word);
        out.push_str("</li>");
    }
    out.push_str(
        "</ol>\n<p>Only give it back to that person, in person or when they ask you themselves. To use it, they choose <strong>\"Recover with my people\"</strong> in the Keystead app.</p>\n</body>\n</html>\n",
    );
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            check_names(&names(&[" Sam ", "Ana", "Lee"]), 3).unwrap(),
            ["Sam", "Ana", "Lee"]
        );
        assert_eq!(
            check_names(&names(&["Sam", "Ana"]), 3),
            Err(FamilyError::WrongCount)
        );
        assert_eq!(
            check_names(&names(&["Sam", " ", "Lee"]), 3),
            Err(FamilyError::BadName)
        );
        assert_eq!(
            check_names(&names(&["Sam", "sam", "Lee"]), 3),
            Err(FamilyError::SameName)
        );
        assert_eq!(
            check_names(&names(&["Sam", "Ana", &"x".repeat(41)]), 3),
            Err(FamilyError::BadName)
        );
        assert_eq!(
            check_names(&names(&["Sam", "A\nB", "Lee"]), 3),
            Err(FamilyError::BadName)
        );
    }

    #[test]
    fn file_names_cannot_escape_the_folder() {
        assert_eq!(
            file_name(0, 3, "Sam"),
            "Keystead recovery piece 1 of 3 - for Sam.html"
        );
        let sneaky = file_name(1, 3, "../../Windows\\x:y");
        assert!(!sneaky.contains('/') && !sneaky.contains('\\') && !sneaky.contains(':'));
        assert!(!sneaky.contains(".."));
        assert_eq!(
            file_name(2, 5, "José"),
            "Keystead recovery piece 3 of 5 - for José.html"
        );
    }

    #[test]
    fn the_page_is_inert_and_escaped() {
        let page = page(
            0,
            3,
            2,
            "<script>alert(1)</script>",
            "academic acid acne",
            1_791_849_600,
        );
        assert!(!page.contains("<script>"));
        assert!(page.contains("&lt;script&gt;"));
        assert!(page.contains("<li>academic</li><li>acid</li><li>acne</li>"));
        assert!(page.contains("default-src 'none'"));
        assert!(!page.contains("http://") && !page.contains("https://"));
        assert!(page.contains("Any 2 of them"));
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_791_849_600), "2026-10-13");
    }
}
