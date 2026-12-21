//! A sealed blob beside the wallet, for data the phrase can't rebuild and
//! the app keeps for itself: today the swap records (ADR 0090 #5,
//! `swaps.sealed`).
//!
//! Sealed as `safety.json` is: XChaCha20-Poly1305 under a key derived from
//! the recovery seed by HKDF-SHA256 with this blob's own label, the network
//! in the associated data (a test network's file can't be read as another
//! network's), a random nonce per write, and an atomic replace. Whoever has
//! the seed can read it; nobody else can read or alter it unnoticed. The
//! caller must not put secrets in it that the seed can make again (a
//! swap's secret and keys are re-derived from its counter).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The format of the file itself (not of what the caller stores in it).
const FORMAT_VERSION: u8 = 1;
pub(crate) const NONCE_LEN: usize = 24;
/// What a sealed file may hold, so a damaged or planted one can't make
/// the app allocate without bound.
pub const MAX_SEALED_LEN: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SealedError {
    #[error("could not read or write {0}")]
    Io(String),
    /// Damaged, altered, too large, or another wallet's or network's.
    #[error("the file {0} is damaged or isn't this wallet's")]
    Tampered(String),
}

/// One sealed file.
pub(crate) struct SealedBlob {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    aad: Vec<u8>,
    /// The most it may hold ([`MAX_SEALED_LEN`] unless set larger).
    max_len: usize,
}

/// The HKDF-SHA256 key for the sealed format: `ikm` is the secret it comes
/// from (a recovery seed, or a password stretched by Argon2id), `info` the
/// label of this use alone, so its key is never another's.
pub(crate) fn derive_key(ikm: &[u8], info: &str) -> Result<Zeroizing<[u8; 32]>, SealedError> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, ikm)
        .expand(info.as_bytes(), key.as_mut())
        .map_err(|_| SealedError::Io("key derivation failed".into()))?;
    Ok(key)
}

/// `plain` in the sealed format: the format byte, a fresh random nonce,
/// then XChaCha20-Poly1305 over `plain` with `aad`.
pub(crate) fn seal_bytes(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, SealedError> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|_| SealedError::Io("no randomness".into()))?;
    seal_bytes_with_nonce(key, aad, plain, &nonce)
}

/// [`seal_bytes`] with a given nonce. Every real write takes a fresh random
/// one through [`seal_bytes`]; a fixed one is for the known-answer vectors
/// alone (a nonce used twice under one key would expose both texts).
pub(crate) fn seal_bytes_with_nonce(
    key: &[u8; 32],
    aad: &[u8],
    plain: &[u8],
    nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, SealedError> {
    let ciphertext = XChaCha20Poly1305::new(key.into())
        .encrypt(XNonce::from_slice(nonce), Payload { msg: plain, aad })
        .map_err(|_| SealedError::Io("encryption failed".into()))?;
    let mut out = Vec::with_capacity(SEALED_OVERHEAD + plain.len());
    out.push(FORMAT_VERSION);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// What [`seal_bytes`] adds to its plain text: the format byte, the nonce
/// and the tag.
pub(crate) const SEALED_OVERHEAD: usize = 1 + NONCE_LEN + 16;

/// The plain text of `bytes` (as [`seal_bytes`] made them), or `None` if
/// they are damaged, altered, more than `max_len` of plain text, or sealed
/// under another key or `aad`.
pub(crate) fn open_bytes(
    key: &[u8; 32],
    aad: &[u8],
    bytes: &[u8],
    max_len: usize,
) -> Option<Zeroizing<Vec<u8>>> {
    if bytes.len() > max_len.saturating_add(SEALED_OVERHEAD) {
        return None;
    }
    let (&version, rest) = bytes.split_first()?;
    if version != FORMAT_VERSION || rest.len() < NONCE_LEN {
        return None;
    }
    let (nonce, ciphertext) = rest.split_at(NONCE_LEN);
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

impl SealedBlob {
    /// `seed`: the recovery phrase's BIP-39 seed. `info`: the HKDF label,
    /// unique to this file's use, so its key is never another's.
    pub(crate) fn new(
        dir: &Path,
        file: &str,
        seed: &[u8],
        info: &str,
        network: &str,
    ) -> Result<Self, SealedError> {
        Ok(SealedBlob {
            path: dir.join(file),
            key: derive_key(seed, info)?,
            aad: format!("{info}|v{FORMAT_VERSION}|{network}").into_bytes(),
            max_len: MAX_SEALED_LEN,
        })
    }

    /// The same file allowed to hold up to `max_len` bytes (the history
    /// files sealed at rest, ADR 0122, which can grow past the
    /// default).
    pub(crate) fn with_max_len(mut self, max_len: usize) -> Self {
        self.max_len = max_len;
        self
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The contents, or `None` if there is no file.
    pub(crate) fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, SealedError> {
        let bytes = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(SealedError::Io(e.to_string())),
        };
        open_bytes(&self.key, &self.aad, &bytes, self.max_len)
            .map(Some)
            .ok_or_else(|| SealedError::Tampered(self.name()))
    }

    /// Replaces the contents atomically: a crash leaves the old file or the
    /// new one, never half of one.
    pub(crate) fn save(&self, plain: &[u8]) -> Result<(), SealedError> {
        if plain.len() > self.max_len {
            return Err(SealedError::Io(format!(
                "{} would be too large",
                self.name()
            )));
        }
        let io = |e: std::io::Error| SealedError::Io(e.to_string());
        let out = seal_bytes(&self.key, &self.aad, plain)?;
        let tmp = self.path.with_extension("sealed.tmp");
        {
            let mut file = fs::File::create(&tmp).map_err(io)?;
            file.write_all(&out).map_err(io)?;
            file.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, &self.path).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/sealed_blob.json"
    );

    /// The published vectors' fixed inputs: seed, label, network, nonce,
    /// plain text. The labels are the ones real files use (the swap
    /// records, a sealed history file).
    #[allow(clippy::type_complexity)]
    fn vector_inputs() -> Vec<(
        Vec<u8>,
        &'static str,
        &'static str,
        [u8; NONCE_LEN],
        &'static [u8],
    )> {
        vec![
            (
                (0u8..64).collect(),
                "keystead/swap-records/v1",
                "testnet",
                [0x24; NONCE_LEN],
                b"{\"swaps\":[]}",
            ),
            (
                vec![0xa5; 64],
                "history|sol_history.json",
                "mainnet",
                [0x7e; NONCE_LEN],
                b"[{\"sig\":\"test\",\"amount\":1}]",
            ),
        ]
    }

    /// Writes `tests/vectors/sealed_blob.json`. Run by hand, only when the
    /// format is meant to change (which would leave existing files
    /// unreadable):
    /// `cargo test -p keystead-wallet-core sealed::tests::write_vectors -- --ignored`.
    #[test]
    #[ignore]
    fn write_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let vectors: Vec<serde_json::Value> = vector_inputs()
            .into_iter()
            .map(|(seed, info, network, nonce, plain)| {
                let blob = SealedBlob::new(dir.path(), "v.sealed", &seed, info, network).unwrap();
                let file = seal_bytes_with_nonce(&blob.key, &blob.aad, plain, &nonce).unwrap();
                serde_json::json!({
                    "seed": hex::encode(&seed),
                    "info": info,
                    "network": network,
                    "key": hex::encode(*blob.key),
                    "aad": String::from_utf8(blob.aad.clone()).unwrap(),
                    "nonce": hex::encode(nonce),
                    "plain": hex::encode(plain),
                    "file": hex::encode(file),
                })
            })
            .collect();
        let file = serde_json::json!({
            "spec": "crates/wallet-core/src/sealed.rs (SealedBlob: swaps.sealed, the sealed history files)",
            "note": "Test seeds only. 'key' is HKDF-SHA256(no salt, ikm = seed, info = info); 'aad' is info|v1|network; 'file' is the format byte 01, the nonce, then XChaCha20-Poly1305 of 'plain'. A real write draws its nonce fresh from the operating system. Existing files must keep loading byte for byte.",
            "vectors": vectors,
        });
        std::fs::write(VECTORS, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
    }

    /// Known answer (8.2 before mainnet): fixed seed, label, network and
    /// nonce seal to exactly the published bytes, and a `SealedBlob` reads
    /// those bytes back. They were checked against `main`'s sealed.rs
    /// (1d040c2, before `seal_bytes`/`open_bytes` were split out of it), so
    /// files written before the split stay readable.
    #[test]
    fn the_published_sealed_blob_vectors_hold() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/sealed_blob.json")).unwrap();
        let vectors = file["vectors"].as_array().unwrap();
        assert_eq!(vectors.len(), vector_inputs().len());
        let dir = tempfile::tempdir().unwrap();
        for (v, (seed, info, network, nonce, plain)) in vectors.iter().zip(vector_inputs()) {
            let text = |k: &str| v[k].as_str().unwrap().to_string();
            assert_eq!(text("seed"), hex::encode(&seed));
            assert_eq!(
                (text("info").as_str(), text("network").as_str()),
                (info, network)
            );
            assert_eq!(text("nonce"), hex::encode(nonce));
            assert_eq!(text("plain"), hex::encode(plain));
            let blob = SealedBlob::new(dir.path(), "v.sealed", &seed, info, network).unwrap();
            assert_eq!(hex::encode(*blob.key), text("key"));
            assert_eq!(blob.aad, format!("{info}|v1|{network}").into_bytes());
            assert_eq!(blob.aad, text("aad").into_bytes());
            let expected = hex::decode(text("file")).unwrap();
            assert_eq!(expected[0], 1);
            assert_eq!(&expected[1..1 + NONCE_LEN], &nonce);
            assert_eq!(
                seal_bytes_with_nonce(&blob.key, &blob.aad, plain, &nonce).unwrap(),
                expected
            );
            fs::write(blob.path(), &expected).unwrap();
            assert_eq!(blob.load().unwrap().unwrap().as_slice(), plain);
        }
    }

    #[test]
    fn round_trips_and_refuses_another_key_network_or_edit() {
        let dir = tempfile::tempdir().unwrap();
        let blob = SealedBlob::new(dir.path(), "x.sealed", &[1; 64], "label", "regtest").unwrap();
        assert_eq!(blob.load().unwrap(), None);
        blob.save(b"hello").unwrap();
        assert_eq!(blob.load().unwrap().unwrap().as_slice(), b"hello");
        // Another seed, label or network can't read it.
        for other in [
            SealedBlob::new(dir.path(), "x.sealed", &[2; 64], "label", "regtest").unwrap(),
            SealedBlob::new(dir.path(), "x.sealed", &[1; 64], "other", "regtest").unwrap(),
            SealedBlob::new(dir.path(), "x.sealed", &[1; 64], "label", "testnet").unwrap(),
        ] {
            assert!(matches!(other.load(), Err(SealedError::Tampered(_))));
        }
        // One flipped bit is caught.
        let path = dir.path().join("x.sealed");
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(blob.load(), Err(SealedError::Tampered(_))));
        // The plain text is nowhere in the file.
        blob.save(b"a recognisable plain text").unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes
            .windows(b"recognisable".len())
            .any(|w| w == b"recognisable"));
    }
}
