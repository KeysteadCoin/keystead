//! The recovery itself, apart from the terminal (ADR 0059, "Recovery
//! tool"): a Keystead recovery phrase in, the Monero 25-word seed, the
//! primary address and, if asked, the private keys out. The keys come from
//! `keystead-xmr` (ADR 0059's scheme, pinned by its vectors), the 25 words
//! from monero-oxide's `monero-seed`. Nothing here touches a disk or a
//! network.

use bip39::Mnemonic;
use keystead_xmr::{MoneroNetwork, XmrAccount, XmrKeys};
use zeroize::Zeroizing;

/// What the tool shows. Every field but `address` is as secret as the
/// phrase: it can spend the XMR.
pub struct Recovered {
    pub words: Zeroizing<String>,
    pub address: String,
    pub spend_key: Zeroizing<String>,
    pub view_key: Zeroizing<String>,
}

impl std::fmt::Debug for Recovered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recovered")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecoverError {
    /// Not 12 or 24 words, a word not on the BIP-39 list, or a failed
    /// checksum: nothing is derived from it.
    Phrase,
    Keys,
}

impl std::fmt::Display for RecoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecoverError::Phrase => f.write_str(
                "those aren't valid recovery words: check each word and that there are 12 or 24 \
                 of them, in order",
            ),
            RecoverError::Keys => f.write_str("the Monero keys couldn't be made from these words"),
        }
    }
}

/// The phrase as typed: any spacing or capitals, nothing else.
fn tidy(text: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(text.len()));
    for (i, word) in text.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        // Each lowercased copy wiped too (review, L4).
        let lower = Zeroizing::new(word.to_lowercase());
        out.push_str(&lower);
    }
    out
}

/// Recovers the XMR of `phrase` (12 or 24 English BIP-39 words, no
/// passphrase, as Keystead makes them) on `network`.
pub fn recover(phrase: &str, network: MoneroNetwork) -> Result<Recovered, RecoverError> {
    let tidy = tidy(phrase);
    let count = tidy.split(' ').count();
    if count != 12 && count != 24 {
        return Err(RecoverError::Phrase);
    }
    let mnemonic = Mnemonic::parse_normalized(&tidy).map_err(|_| RecoverError::Phrase)?;
    let seed = Zeroizing::new(mnemonic.to_seed(""));
    drop(mnemonic);
    let keys = XmrKeys::from_seed(&seed).map_err(|_| RecoverError::Keys)?;
    let account = XmrAccount::from_seed(&seed).map_err(|_| RecoverError::Keys)?;
    let words = keys.monero_words().map_err(|_| RecoverError::Keys)?;
    let (spend_key, view_key) = keys.key_hex();
    Ok(Recovered {
        words,
        address: account.primary_address(network),
        spend_key,
        view_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Vec<serde_json::Value> {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/xmr_derivation.json"))
                .unwrap();
        v["vectors"].as_array().unwrap().clone()
    }

    /// Every row of this scheme's vectors (ADR 0059: checked against Cake's
    /// and Monero's own tests), on mainnet and stagenet, however typed.
    #[test]
    fn reproduces_the_vectors() {
        for v in vectors() {
            let name = v["name"].as_str().unwrap();
            assert_eq!(v["passphrase"].as_str().unwrap_or(""), "", "{name}");
            let phrase = v["mnemonic"].as_str().unwrap();
            let messy = format!("  {}\n", phrase.to_uppercase().replace(' ', "   "));
            for typed in [phrase.to_string(), messy] {
                let r = recover(&typed, MoneroNetwork::Mainnet).unwrap();
                assert_eq!(
                    r.words.as_str(),
                    v["monero_mnemonic_25"].as_str().unwrap(),
                    "{name}"
                );
                assert_eq!(r.address, v["address_mainnet"].as_str().unwrap(), "{name}");
                assert_eq!(
                    r.spend_key.as_str(),
                    v["private_spend_key"].as_str().unwrap()
                );
                assert_eq!(r.view_key.as_str(), v["private_view_key"].as_str().unwrap());
            }
            let stagenet = recover(phrase, MoneroNetwork::Stagenet).unwrap();
            assert_eq!(
                stagenet.address,
                v["address_stagenet"].as_str().unwrap(),
                "{name}"
            );
        }
    }

    /// A failed checksum, a wrong count, an unknown word: refused.
    #[test]
    fn refuses_a_phrase_that_doesn_t_check() {
        let good = "abandon abandon abandon abandon abandon abandon abandon abandon abandon \
                    abandon abandon about";
        assert!(recover(good, MoneroNetwork::Mainnet).is_ok());
        let wrong_checksum = good.replace("about", "abandon");
        for bad in [
            wrong_checksum.as_str(),
            "abandon abandon abandon",
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
             abandon notaword",
            "",
        ] {
            assert_eq!(
                recover(bad, MoneroNetwork::Mainnet).unwrap_err(),
                RecoverError::Phrase,
                "{bad}"
            );
        }
    }

    #[test]
    fn debug_shows_only_the_address() {
        let r = recover(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
             abandon about",
            MoneroNetwork::Mainnet,
        )
        .unwrap();
        let shown = format!("{r:?}");
        assert!(shown.contains(&r.address));
        assert!(!shown.contains(&r.spend_key[..16]));
        assert!(!shown.contains(r.words.split(' ').next().unwrap()));
    }

    /// ADR 0059: no networking crate anywhere in this tool's dependency
    /// tree, checked from cargo's own view of it.
    #[test]
    fn no_network_code_in_the_dependency_tree() {
        let out = std::process::Command::new(env!("CARGO"))
            .args([
                "tree",
                "-p",
                "kstd-xmr-recover",
                "-e",
                "normal",
                "--prefix",
                "none",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("cargo tree runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tree = String::from_utf8_lossy(&out.stdout);
        assert!(tree.contains("monero-seed"), "{tree}");
        for crate_name in [
            "ureq",
            "rustls",
            "hyper",
            "reqwest",
            "tokio",
            "mio",
            "socket2",
            "native-tls",
            "openssl",
            "webpki",
            "curl",
            "tungstenite",
            "simple-request",
            "monero-daemon-rpc",
            "monero-epee",
        ] {
            assert!(
                !tree
                    .lines()
                    .any(|l| l.starts_with(&format!("{crate_name} "))),
                "{crate_name} is in the tree"
            );
        }
    }
}
