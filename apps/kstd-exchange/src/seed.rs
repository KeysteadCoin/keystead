//! The exchange's seed, in wallet-core's keystore (Argon2id, then
//! XChaCha20-Poly1305): made here (`init`) or typed in (`import`), and
//! opened with its password to derive keys. ADR 0109 (#75) covers this
//! with the other headless keys (a mainnet gate).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use keystead_consensus::Network;
use keystead_wallet_core::keystore::{self, KdfParams};
use keystead_wallet_core::private_file::is_private;
use keystead_wallet_core::{HdRoot, RecoveryPhrase};

/// The keystore's file in the data folder, one per network.
pub fn keystore_path(dir: &Path, network: Network) -> PathBuf {
    dir.join(format!("{}-exchange-seed.json", network.name()))
}

/// A hot wallet's password is at least this long. The keystore asks 8 of
/// a person's wallet; an always-on machine holding an exchange's coins
/// asks more.
pub const MIN_PASSWORD_CHARS: usize = 16;

/// The data folder for `network` under `datadir`, made if missing and
/// refused unless only this account can open it: anyone else who could
/// read it could copy the keystore and try passwords offline, or replace
/// it.
pub fn data_folder(datadir: &Path, network: Network) -> Result<PathBuf> {
    // The folder given is checked before anything is made inside it: a
    // subfolder made under a folder others can open would keep that access
    // after the folder itself is fixed (seen on Windows: it inherits the
    // access list it was made with). A folder the operator named is never
    // changed, only refused; one made here is made private.
    //
    // The files sit in the folder itself, named per network: a subfolder
    // made here would only inherit the folder's access list, and the
    // owner-only check (wallet-core's `is_private`) asks for an access list
    // set on the folder itself on Windows.
    let _ = network;
    make_private(datadir)?;
    check_private(datadir)?;
    Ok(datadir.to_path_buf())
}

/// Makes `folder` if missing: this account's only on Unix; on Windows it
/// takes its parent's access list, which [`check_private`] then judges.
fn make_private(folder: &Path) -> Result<()> {
    if folder.exists() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(folder)
        .with_context(|| format!("making {}", folder.display()))
}

fn check_private(folder: &Path) -> Result<()> {
    if !is_private(folder).with_context(|| format!("checking {}", folder.display()))? {
        bail!(
            "{} can be opened by other accounts on this computer, who could copy the seed's \
             keystore; make it this account's only ({}) or choose another --datadir",
            folder.display(),
            fix_hint(folder)
        );
    }
    Ok(())
}

fn fix_hint(folder: &Path) -> String {
    if cfg!(windows) {
        format!(
            "icacls \"{}\" /inheritance:r /grant:r \"%USERNAME%:(OI)(CI)F\"",
            folder.display()
        )
    } else {
        format!("chmod 700 '{}'", folder.display())
    }
}

fn check_new_password(password: &str) -> Result<()> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        bail!("the password must be at least {MIN_PASSWORD_CHARS} characters for a hot wallet");
    }
    Ok(())
}

/// Makes a new seed (12 words, 128 bits from the operating system) and
/// stores it encrypted. Returns the phrase so it can be shown once.
pub fn init(
    dir: &Path,
    network: Network,
    password: &str,
    kdf: KdfParams,
) -> Result<RecoveryPhrase> {
    check_new_password(password)?;
    let phrase = RecoveryPhrase::generate().map_err(|e| anyhow::anyhow!("{e}"))?;
    store(dir, network, &phrase, password, kdf)?;
    Ok(phrase)
}

/// Stores an existing phrase encrypted.
pub fn import(
    dir: &Path,
    network: Network,
    phrase_text: &str,
    password: &str,
    kdf: KdfParams,
) -> Result<()> {
    check_new_password(password)?;
    // A mistyped word is said by its place, never echoed: the words are the
    // seed, and an error can end up in a log.
    let phrase = RecoveryPhrase::parse(phrase_text).map_err(|e| match e {
        keystead_wallet_core::phrase::PhraseError::UnknownWord(word) => {
            let place = phrase_text
                .split_whitespace()
                .position(|w| w.eq_ignore_ascii_case(&word))
                .map_or("one".to_string(), |i| format!("word {}", i + 1));
            anyhow::anyhow!(
                "that isn't a valid recovery phrase: {place} isn't one of the recovery words"
            )
        }
        other => anyhow::anyhow!("that isn't a valid recovery phrase: {other}"),
    })?;
    store(dir, network, &phrase, password, kdf)
}

fn store(
    dir: &Path,
    network: Network,
    phrase: &RecoveryPhrase,
    password: &str,
    kdf: KdfParams,
) -> Result<()> {
    let path = keystore_path(dir, network);
    keystore::create(&path, phrase, password, network, kdf).map_err(|e| match e {
        keystore::KeystoreError::AlreadyExists => anyhow::anyhow!(
            "{} already holds a seed: this never replaces one",
            path.display()
        ),
        other => anyhow::anyhow!("writing the keystore: {other}"),
    })?;
    seal(&path)
}

/// Gives the keystore just written an access list of its own naming only
/// this account (it was written inheriting the folder's), so that `unlock`
/// can require exactly that of every keystore. The same encrypted bytes,
/// through a private file renamed over it: a move keeps the file's own
/// list.
fn seal(path: &Path) -> Result<()> {
    use std::io::Write as _;
    if keystead_wallet_core::private_file::is_private(path)? {
        return Ok(());
    }
    let bytes = zeroize::Zeroizing::new(
        std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
    );
    let sealed = path.with_extension("json.sealing");
    // Left by a crash here before: ours, and only ever a copy.
    match std::fs::remove_file(&sealed) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("replacing {}", sealed.display())),
    }
    {
        let mut file = keystead_wallet_core::private_file::create_new_private(&sealed)
            .with_context(|| format!("writing {}", sealed.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&sealed, path).with_context(|| format!("sealing {}", path.display()))?;
    if !keystead_wallet_core::private_file::is_private(path)? {
        bail!("{} could not be made this account's only", path.display());
    }
    Ok(())
}

/// Opens the keystore: the HD root (wiped when dropped).
pub fn unlock(dir: &Path, network: Network, password: &str) -> Result<HdRoot> {
    let path = keystore_path(dir, network);
    if !path.exists() {
        bail!(
            "no seed in {}: run `kstd-exchange init` or `import` first",
            dir.display()
        );
    }
    // The keystore itself, not just its folder: one moved in from elsewhere
    // keeps its own access list (and on Windows anyone may pass through a
    // folder to a file they can open).
    if !keystead_wallet_core::private_file::is_private(&path)
        .with_context(|| format!("checking who can open {}", path.display()))?
    {
        #[cfg(windows)]
        let fix = format!(
            "icacls \"{}\" /inheritance:r /grant:r \"%USERNAME%:F\"",
            path.display()
        );
        #[cfg(not(windows))]
        let fix = format!("chmod 600 '{}'", path.display());
        bail!(
            "{} can be opened by other accounts: make it this account's only ({fix})",
            path.display()
        );
    }
    let phrase = keystore::unlock(&path, password, network).map_err(|e| match e {
        keystore::KeystoreError::WrongPasswordOrCorrupt => {
            anyhow::anyhow!("wrong password, or the keystore is damaged")
        }
        other => anyhow::anyhow!("opening the keystore: {other}"),
    })?;
    Ok(HdRoot::new(&phrase, network))
}
