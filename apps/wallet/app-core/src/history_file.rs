//! The JSON history files kept at rest, sealed (ADR 0122): SOL's and
//! Ethereum's kept histories and the XMR scan state. Each coin side holds
//! one [`HistoryFile`] from the unlocked wallet (its at-rest key, one seed
//! for every store) and reads and writes its file through it; nothing is
//! read before the wallet is unlocked.

use std::path::{Path, PathBuf};

use keystead_wallet_core::at_rest::{AtRest, Loaded};
use zeroize::Zeroizing;

/// Where a coin's JSON history is kept, and the key it is sealed under.
#[derive(Clone, Debug)]
pub(crate) struct HistoryFile {
    dir: PathBuf,
    at_rest: AtRest,
    /// The wallet file says history is encrypted: a plain file is then
    /// set aside, never read; before, it is encrypted where it lies.
    sealed: bool,
}

/// What reading one found.
pub(crate) enum Read {
    /// No file, or one set aside (damaged, plain where it must be sealed,
    /// another wallet's): start afresh.
    Nothing,
    /// The same, and say so: the file was moved aside.
    SetAside,
    /// It couldn't be read this time (a file held open, a disk error, a
    /// plain one not yet encrypted). The file is still there: nothing may
    /// be written over it.
    Unavailable,
    Contents(Zeroizing<Vec<u8>>),
}

impl HistoryFile {
    pub(crate) fn new(dir: &Path, at_rest: &AtRest, sealed: bool) -> Self {
        HistoryFile {
            dir: dir.to_path_buf(),
            at_rest: at_rest.clone(),
            sealed,
        }
    }

    /// The contents of `file`, if they can be read and are at most
    /// `max_len` bytes.
    pub(crate) fn read(&self, file: &str, max_len: usize) -> Read {
        let Ok(store) = self.at_rest.history_file(&self.dir, file) else {
            return Read::Unavailable;
        };
        match store.load(self.sealed) {
            Ok(Loaded::Contents(bytes)) if bytes.len() <= max_len => Read::Contents(bytes),
            Ok(Loaded::Contents(_)) | Ok(Loaded::Missing) => Read::Nothing,
            Ok(Loaded::SetAside) => Read::SetAside,
            Err(_) => Read::Unavailable,
        }
    }

    /// Replaces `file`'s contents, sealed (an atomic replace).
    pub(crate) fn write(&self, file: &str, contents: &[u8]) -> Result<(), String> {
        self.at_rest
            .history_file(&self.dir, file)
            .and_then(|store| store.save(contents))
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
impl HistoryFile {
    /// A file in `dir` under a fixed test key, with history sealed.
    pub(crate) fn for_tests(dir: &Path) -> Self {
        HistoryFile::new(dir, &AtRest::from_seed(&[7; 64], "regtest"), true)
    }
}
