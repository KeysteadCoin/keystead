//! Secrets the page sends (passwords, recovery words, family pieces).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// A password, recovery words or a family piece sent by the page: kept in
/// a string wiped from memory when it is dropped (review, 2026-10-24: they
/// were plain `String`s). Only this copy is wiped: the page's own strings,
/// the IPC request's bytes and the parsed JSON value Tauri reads arguments
/// from (this is cloned out of it) stay until they are freed.
pub struct Secret(Zeroizing<String>);

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Secret(Zeroizing::new(s)))
    }
}

impl std::ops::Deref for Secret {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Secret {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Recovery words going to the page, on the screens approved to show them
/// (ADR 0005 #14, ADR 0025 #3). Serialized straight from a list wiped when
/// it is dropped (pentest F-21: they were copied into a plain `Vec<String>`
/// that was never wiped). Tauri's own JSON copy of the reply is beyond our
/// reach, as for [`Secret`].
pub struct SecretWords(Zeroizing<Vec<String>>);

impl SecretWords {
    pub(crate) fn new(words: Zeroizing<Vec<String>>) -> Self {
        SecretWords(words)
    }
}

impl Serialize for SecretWords {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl std::ops::Deref for SecretWords {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.0
    }
}

/// Never the words themselves, even in a test failure.
impl std::fmt::Debug for SecretWords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretWords({} words)", self.0.len())
    }
}

/// One secret text going to the page, on the one screen approved to show
/// it (the XMR export, ADR 0059: the same exception as the recovery
/// phrase's). Wiped when dropped; never shown by `Debug`.
pub struct SecretText(Zeroizing<String>);

impl SecretText {
    pub(crate) fn new(text: &str) -> Self {
        SecretText(Zeroizing::new(text.to_string()))
    }
}

impl Serialize for SecretText {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl std::ops::Deref for SecretText {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText")
    }
}

impl PartialEq for SecretWords {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Secrets read from the page as the commands receive them: a string,
    /// a list, and an absent optional one.
    #[test]
    fn secrets_read_as_the_page_sends_them() {
        let password: Secret = serde_json::from_str("\"correct horse battery\"").unwrap();
        assert_eq!(&*password, "correct horse battery");
        let pieces: Vec<Secret> = serde_json::from_str("[\"one two\", \"three\"]").unwrap();
        let read: Vec<&str> = pieces.iter().map(AsRef::as_ref).collect();
        assert_eq!(read, ["one two", "three"]);
        let none: Option<Secret> = serde_json::from_str("null").unwrap();
        assert!(none.as_deref().is_none());
        assert!(serde_json::from_str::<Secret>("7").is_err());
    }

    /// Words go to the page as a plain JSON list, from a wiped list, and
    /// never show in debug output (pentest F-21).
    #[test]
    fn words_go_out_as_a_list_and_stay_out_of_debug_output() {
        let words = SecretWords::new(Zeroizing::new(vec!["abandon".into(), "zoo".into()]));
        assert_eq!(
            serde_json::to_string(&words).unwrap(),
            r#"["abandon","zoo"]"#
        );
        assert_eq!(format!("{words:?}"), "SecretWords(2 words)");
        assert_eq!(&words[..], ["abandon", "zoo"]);
    }
}
