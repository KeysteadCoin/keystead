//! The recovery phrase: 12 words for new wallets (24 accepted when restoring;
//! BIP-39) from which every key is derived.
//! Anyone holding it controls the funds, so it is never logged and is wiped
//! from memory when dropped.

use bip39::{Language, Mnemonic};
use zeroize::{Zeroize, Zeroizing};

use crate::keys::KeyError;
use crate::slip39::{self, Group, Slip39Error};

/// Family-recovery splits offered (design Part 3): any 2 of 3 (default),
/// or any 3 of 5.
pub const FAMILY_SPLITS: [(u8, u8); 2] = [(2, 3), (3, 5)];
/// SLIP-39 iteration exponent for family pieces: the reference's default
/// (20,000 PBKDF2 iterations in total).
const FAMILY_ITERATION_EXPONENT: u8 = 1;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PhraseError {
    #[error("a recovery phrase has 12 or 24 words; this one has {0}")]
    WrongLength(usize),
    #[error("\"{0}\" is not one of the recovery words. Check the spelling.")]
    UnknownWord(String),
    #[error("these words do not form a valid recovery phrase. Check their order and spelling.")]
    BadChecksum,
}

pub struct RecoveryPhrase(Mnemonic);

impl std::fmt::Debug for RecoveryPhrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryPhrase(<redacted>)")
    }
}

impl Drop for RecoveryPhrase {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Decodes family pieces and checks, **before any key stretching**, that
/// they have exactly the settings Keystead uses, so a forged piece cannot
/// make the wallet do minutes of work. The result must be 12 or 24 words'
/// worth of entropy.
fn family_entropy(pieces: &[&str]) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    let shares = slip39::decode(pieces)?;
    let family = |s: &slip39::Share| {
        s.iteration_exponent() == FAMILY_ITERATION_EXPONENT
            && s.extendable()
            && s.group_threshold() == 1
            && s.group_count() == 1
            && FAMILY_SPLITS
                .iter()
                .any(|(threshold, _)| *threshold == s.member_threshold())
    };
    if !shares.iter().all(family) {
        return Err(Slip39Error::NotFamily);
    }
    let entropy = slip39::combine_shares(&shares, b"", FAMILY_ITERATION_EXPONENT)?;
    if entropy.len() != 16 && entropy.len() != 32 {
        return Err(Slip39Error::NotFamily);
    }
    Ok(entropy)
}

impl RecoveryPhrase {
    /// A new 12-word phrase from 128 bits of operating-system randomness
    /// (ADR 0016): the BIP-39 standard length, and far beyond guessing,
    /// while short enough that people write it down correctly.
    pub fn generate() -> Result<Self, KeyError> {
        let mut entropy = Zeroizing::new([0u8; 16]);
        getrandom::getrandom(entropy.as_mut()).map_err(|_| KeyError::Rng)?;
        Self::from_entropy(entropy.as_ref()).map_err(|_| KeyError::Rng)
    }

    /// Parses what a user typed. Extra spaces and capital letters are fine.
    pub fn parse(text: &str) -> Result<Self, PhraseError> {
        // Wiped when dropped, as the joined text is.
        let words: Zeroizing<Vec<String>> =
            Zeroizing::new(text.split_whitespace().map(str::to_lowercase).collect());
        if words.len() != 24 && words.len() != 12 {
            return Err(PhraseError::WrongLength(words.len()));
        }
        // Name the first misspelt word: far more useful than "invalid".
        if let Some(unknown) = words
            .iter()
            .find(|w| Language::English.find_word(w).is_none())
        {
            return Err(PhraseError::UnknownWord(unknown.clone()));
        }
        let joined = Zeroizing::new(words.join(" "));
        Mnemonic::parse_in_normalized(Language::English, &joined)
            .map(RecoveryPhrase)
            .map_err(|_| PhraseError::BadChecksum)
    }

    pub(crate) fn from_entropy(entropy: &[u8]) -> Result<Self, PhraseError> {
        Mnemonic::from_entropy_in(Language::English, entropy)
            .map(RecoveryPhrase)
            .map_err(|_| PhraseError::BadChecksum)
    }

    /// The raw randomness behind the phrase: what the keystore encrypts.
    pub(crate) fn entropy(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.0.to_entropy())
    }

    /// The words, for showing to the user once so they can write them down.
    /// Never log, store, or transmit the result.
    pub fn words(&self) -> Zeroizing<Vec<String>> {
        Zeroizing::new(self.0.words().map(str::to_string).collect())
    }

    /// Checks a user's answers to "what is word number N?". Positions count
    /// from zero. Used to confirm the phrase was really written down.
    pub fn check_words(&self, answers: &[(usize, &str)]) -> bool {
        let words = self.words();
        !answers.is_empty()
            && answers.iter().all(|(position, answer)| {
                words
                    .get(*position)
                    // No lowercased copy: recovery words are ASCII.
                    .is_some_and(|word| word.eq_ignore_ascii_case(answer.trim()))
            })
    }

    /// The public BIP-39 English list every recovery word comes from, for
    /// autocompleting typed words. It holds no secret.
    pub fn word_list() -> &'static [&'static str; 2048] {
        Language::English.word_list()
    }

    pub fn word_count(&self) -> usize {
        self.0.word_count()
    }

    /// Splits this phrase for family recovery (ADR 0024): the phrase's own
    /// entropy is shared with SLIP-39, so the pieces rebuild **these same
    /// words**, which keep working in any BIP-39 wallet. One piece per
    /// person. Only the splits in [`FAMILY_SPLITS`] are allowed. Pieces are
    /// as sensitive as the phrase: never log or show them in a preview.
    pub fn family_pieces(
        &self,
        threshold: u8,
        count: u8,
    ) -> Result<Vec<Zeroizing<String>>, Slip39Error> {
        if !FAMILY_SPLITS.contains(&(threshold, count)) {
            return Err(Slip39Error::BadSettings(
                "family recovery uses 2 of 3 or 3 of 5 pieces",
            ));
        }
        let groups = slip39::split(
            &self.entropy(),
            b"",
            1,
            &[Group { threshold, count }],
            FAMILY_ITERATION_EXPONENT,
            true,
        )?;
        Ok(groups.into_iter().flatten().collect())
    }

    /// Rebuilds the recovery phrase from family pieces. Works only on this
    /// device; the result is the user's original words.
    pub fn from_family_pieces(pieces: &[&str]) -> Result<Self, Slip39Error> {
        let entropy = family_entropy(pieces)?;
        Self::from_entropy(&entropy).map_err(|_| Slip39Error::NotFamily)
    }

    /// Practice recovery: whether these pieces rebuild this phrase. The
    /// rebuilt secret is compared in constant time and then wiped; nothing
    /// is kept or moved.
    pub fn matches_family_pieces(&self, pieces: &[&str]) -> Result<bool, Slip39Error> {
        use subtle::ConstantTimeEq;
        let entropy = family_entropy(pieces)?;
        Ok(bool::from(
            entropy.as_slice().ct_eq(self.entropy().as_slice()),
        ))
    }

    /// The BIP-39 seed (no passphrase) that HD keys are derived from.
    pub(crate) fn seed(&self) -> Zeroizing<[u8; 64]> {
        self.seed_with_passphrase("")
    }

    pub(crate) fn seed_with_passphrase(&self, passphrase: &str) -> Zeroizing<[u8; 64]> {
        Zeroizing::new(self.0.to_seed_normalized(passphrase))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABANDON_12: &str = "abandon abandon abandon abandon abandon abandon \
                              abandon abandon abandon abandon abandon about";

    #[test]
    fn bip39_reference_vector() {
        // First vector of the BIP-39 test suite (passphrase "TREZOR").
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        assert_eq!(phrase.words().join(" "), ABANDON_12);
        assert_eq!(
            hex::encode(*phrase.seed_with_passphrase("TREZOR")),
            "c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e5349553\
             1f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04"
        );
    }

    #[test]
    fn generated_phrases_are_12_words_and_differ() {
        let (a, b) = (
            RecoveryPhrase::generate().unwrap(),
            RecoveryPhrase::generate().unwrap(),
        );
        assert_eq!(a.word_count(), 12);
        assert_eq!(a.entropy().len(), 16);
        assert_ne!(*a.words(), *b.words());
        assert_eq!(format!("{a:?}"), "RecoveryPhrase(<redacted>)");
    }

    #[test]
    fn round_trips_through_text_and_entropy() {
        let phrase = RecoveryPhrase::generate().unwrap();
        let typed = phrase.words().join("   ").to_uppercase();
        let parsed = RecoveryPhrase::parse(&format!("  {typed}\n")).unwrap();
        assert_eq!(*parsed.seed(), *phrase.seed());
        let restored = RecoveryPhrase::from_entropy(&phrase.entropy()).unwrap();
        assert_eq!(*restored.words(), *phrase.words());
    }

    #[test]
    fn checks_backup_answers() {
        let phrase = RecoveryPhrase::parse(ABANDON_12).unwrap();
        assert!(phrase.check_words(&[(0, "abandon"), (11, " About ")]));
        assert!(!phrase.check_words(&[(0, "abandon"), (11, "abandon")]));
        assert!(!phrase.check_words(&[(12, "about")]));
        assert!(!phrase.check_words(&[]));
    }

    #[test]
    fn explains_what_is_wrong_with_a_typed_phrase() {
        assert_eq!(
            RecoveryPhrase::parse("abandon abandon").unwrap_err(),
            PhraseError::WrongLength(2)
        );
        let misspelt = ABANDON_12.replacen("abandon", "abandun", 1);
        assert_eq!(
            RecoveryPhrase::parse(&misspelt).unwrap_err(),
            PhraseError::UnknownWord("abandun".into())
        );
        // Real words, wrong last word: the checksum catches it.
        let wrong = ABANDON_12.replace("about", "abandon");
        assert_eq!(
            RecoveryPhrase::parse(&wrong).unwrap_err(),
            PhraseError::BadChecksum
        );
        assert!(RecoveryPhrase::parse(ABANDON_12).is_ok());
    }

    #[test]
    fn family_pieces_rebuild_the_same_words() {
        let phrase = RecoveryPhrase::generate().unwrap();
        let pieces = phrase.family_pieces(2, 3).unwrap();
        assert_eq!(pieces.len(), 3);
        let refs: Vec<&str> = pieces.iter().map(|p| p.as_str()).collect();
        for pair in [[0, 1], [1, 2], [0, 2]] {
            let chosen: Vec<&str> = pair.iter().map(|&i| refs[i]).collect();
            let rebuilt = RecoveryPhrase::from_family_pieces(&chosen).unwrap();
            assert_eq!(*rebuilt.words(), *phrase.words());
            assert!(phrase.matches_family_pieces(&chosen).unwrap());
        }
        assert!(RecoveryPhrase::from_family_pieces(&refs[..1]).is_err());
        // Another wallet's pieces do not match this one.
        let other = RecoveryPhrase::generate()
            .unwrap()
            .family_pieces(2, 3)
            .unwrap();
        let theirs: Vec<&str> = other.iter().take(2).map(|p| p.as_str()).collect();
        assert!(!phrase.matches_family_pieces(&theirs).unwrap());
        // 24-word phrases split too; 3 of 5 works; other splits are refused.
        let long = RecoveryPhrase::from_entropy(&[9u8; 32]).unwrap();
        let five = long.family_pieces(3, 5).unwrap();
        let three: Vec<&str> = five.iter().skip(2).map(|p| p.as_str()).collect();
        assert_eq!(
            *RecoveryPhrase::from_family_pieces(&three).unwrap().words(),
            *long.words()
        );
        assert!(phrase.family_pieces(1, 1).is_err());
        // Pieces made with other settings are refused before any work.
        let foreign = slip39::split(
            &phrase.entropy(),
            b"",
            1,
            &[Group {
                threshold: 2,
                count: 3,
            }],
            5,
            true,
        )
        .unwrap();
        let foreign: Vec<&str> = foreign[0].iter().take(2).map(|p| p.as_str()).collect();
        assert_eq!(
            RecoveryPhrase::from_family_pieces(&foreign).unwrap_err(),
            Slip39Error::NotFamily
        );
        // An 18-byte secret is not a Keystead phrase.
        let odd = slip39::split(
            &[5u8; 18],
            b"",
            1,
            &[Group {
                threshold: 2,
                count: 3,
            }],
            1,
            true,
        )
        .unwrap();
        let odd: Vec<&str> = odd[0].iter().take(2).map(|p| p.as_str()).collect();
        assert_eq!(
            RecoveryPhrase::from_family_pieces(&odd).unwrap_err(),
            Slip39Error::NotFamily
        );
        assert!(phrase.family_pieces(2, 2).is_err());
    }

    /// Writes pieces made by this code for fixed test phrases, for the
    /// recovery script and for pinning the format (ADR 0025).
    #[test]
    #[ignore]
    fn write_family_fixture() {
        let cases: Vec<serde_json::Value> = [[0u8; 16].to_vec(), [0x7fu8; 32].to_vec()]
            .iter()
            .zip([(2u8, 3u8), (3, 5)])
            .map(|(entropy, (threshold, count))| {
                let phrase = RecoveryPhrase::from_entropy(entropy).unwrap();
                let pieces = phrase.family_pieces(threshold, count).unwrap();
                serde_json::json!({
                    "words": phrase.words().join(" "),
                    "threshold": threshold,
                    "pieces": pieces.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
                })
            })
            .collect();
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/vectors/slip39/keystead_family.json"
        );
        std::fs::write(path, serde_json::to_string_pretty(&cases).unwrap() + "\n").unwrap();
    }

    /// Pieces made by an earlier build still rebuild the same words.
    #[test]
    fn family_fixture_still_rebuilds() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/vectors/slip39/keystead_family.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            let pieces: Vec<&str> = case["pieces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect();
            let threshold = case["threshold"].as_u64().unwrap() as usize;
            let rebuilt =
                RecoveryPhrase::from_family_pieces(&pieces[pieces.len() - threshold..]).unwrap();
            assert_eq!(rebuilt.words().join(" "), case["words"].as_str().unwrap());
        }
    }
    #[test]
    fn still_restores_24_word_phrases() {
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 32]).unwrap();
        assert_eq!(phrase.word_count(), 24);
        let parsed = RecoveryPhrase::parse(&phrase.words().join(" ")).unwrap();
        assert_eq!(*parsed.seed(), *phrase.seed());
        assert_eq!(RecoveryPhrase::word_list().len(), 2048);
        assert_eq!(RecoveryPhrase::word_list()[0], "abandon");
    }
}
