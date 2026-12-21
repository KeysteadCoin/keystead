//! Whole-folder rollback protection (ADR 0086 #17).
//!
//! The wallet already pins its safety file's generation inside its own
//! folder (pentest F-18, [`crate::safety`]): an older `safety.json` put back
//! alone is caught. A copy of the whole folder put back is not: the file and
//! its pin go back together, and every old pin is still valid. So the pin
//! also lives outside the folder, in the OS keychain (Windows Credential
//! Manager, macOS Keychain, Linux Secret Service; the app supplies the
//! [`PinStore`]), where someone who can only write to the folder can't put
//! it back.
//!
//! **One pin per wallet and network.** Everything a rollback could loosen
//! or make dangerous lives in the sealed safety file: the settings and
//! pauses (F-18), the finality mark (F-19: an old folder must never sign a
//! vote contradicting a later one, or the stake is burned), the swap
//! counter (a counter used twice reuses a maker's secret, ADR 0090 H1), and
//! whether the history is encrypted (6.1's format 3). The pin carries those
//! floors, shared by every folder of the wallet on this computer, and the
//! safety file's generation per folder: each folder has a random ID sealed
//! in its safety file, so two folders of one wallet (a restore kept beside
//! the original) don't reset each other, while a copy of a folder put back
//! keeps that folder's ID and is caught. It is written whenever the safety
//! file is saved. History databases are not pinned: an older one only
//! lacks what a rescan of the chain brings back.
//!
//! **What it holds.** Counters, epochs, a flag, folder and install IDs and
//! a MAC: no key and nothing secret. The account name is derived from the
//! seed (so two wallets' pins never mix, and the name says nothing), and
//! the MAC is keyed from it (so a pin can be deleted, never forged or
//! lowered). The name is the same on every computer that holds the wallet.
//!
//! **The install ID** is random, made once per keychain and kept there. The
//! sealed safety file records the install it was last pinned on, so a pin
//! missing from the very keychain that held it reads as deleted, not as a
//! folder brought from another computer.
//!
//! The rules (restore versus rollback) are in [`crate::wallet::Wallet`]'s
//! opening: a new wallet folder made from the recovery phrase is always
//! taken (and adopts the pin's floors); an existing folder below its pin is
//! a rollback, treated as a reset of the safety settings with sending
//! paused for 24 hours, never refused.
//!
//! **Accepted costs** (the 6.2 reviews): a folder used alternately on two
//! computers (carried on a drive, or synced) is reset at each switch, as a
//! safety file from another computer can't be told from one dropped in;
//! a folder from before this change, reopened after another folder of the
//! same wallet was pinned here, is reset once; and a second folder made by
//! copying the first (not by restoring) shares its ID, so the two reset
//! each other at each switch (a copy can't be told from one put back:
//! restore from the recovery words to make a second folder).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::safety::FinalityMark;

/// The keychain service every Keystead pin is filed under.
pub const SERVICE: &str = "Keystead";
/// The account holding this keychain's install ID.
pub const INSTALL_ACCOUNT: &str = "install";
/// The HKDF label for the pin's account name and MAC key: keys of their
/// own, not the safety file's or the history's.
const LABEL: &[u8] = b"keystead/rollback-pin/v1";
/// The longest pin value read; [`MAX_FOLDERS`] folders fit well inside it
/// (and inside Windows' 2,560-byte credential).
const MAX_VALUE: usize = 2048;
/// Folders of one wallet whose generation a pin keeps. A folder past this
/// (the lowest generation goes first) opens as one never pinned here. With
/// each folder's path tag, 8 keep a pin near 1 KB (Windows' credential
/// holds 2,560 bytes as UTF-16).
pub const MAX_FOLDERS: usize = 8;

/// The keychain (or its stand-in) could not be used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PinError {
    /// It said no, or there is none.
    #[error("the keychain isn't available: {0}")]
    Unavailable(String),
    /// It didn't answer in time (a locked keyring waiting on a prompt,
    /// say): there may be one, answering later.
    #[error("the keychain didn't answer in time")]
    TimedOut,
}

/// How well a pin store protects against a folder put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Protection {
    /// The OS keychain: outside anything a copy of the folder holds.
    Keychain,
    /// A file in the user's settings folder, outside the wallet folder
    /// (ADR 0086 #17's fallback): catches the wallet folder put back, not
    /// the whole user profile.
    Fallback,
}

/// Where pins are kept: the OS keychain in the app, a folder or memory
/// elsewhere. Values are short ASCII strings.
pub trait PinStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, PinError>;
    fn set(&self, account: &str, value: &str) -> Result<(), PinError>;
    fn protection(&self) -> Protection;
    /// Install IDs of this computer's other store (the keychain's, seen
    /// from the fallback folder, or the other way round): a file pinned on
    /// one of them is this computer's, not another's (re-review N3).
    fn other_local_installs(&self) -> Vec<String> {
        Vec::new()
    }
}

/// A random 16-byte ID as 32 lowercase hex characters (installs, folders).
pub(crate) fn new_id() -> Result<String, PinError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| PinError::Unavailable(e.to_string()))?;
    Ok(hex::encode(bytes))
}

/// Whether `tag` is one [`WalletPins::path_tag`] could have made.
fn is_tag(tag: &str) -> bool {
    tag.len() == 16
        && tag
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `id` is one [`new_id`] could have made.
pub(crate) fn is_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Pins in memory (tests, and tools that want none kept). `set_unavailable`
/// makes it fail as a missing keychain does; `calls` counts what reached it.
#[derive(Debug)]
pub struct MemoryPins {
    values: Mutex<BTreeMap<String, String>>,
    unavailable: AtomicBool,
    read_only: AtomicBool,
    calls: AtomicUsize,
    protection: Protection,
    others: Mutex<Vec<String>>,
}

impl MemoryPins {
    pub fn new(protection: Protection) -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
            unavailable: AtomicBool::new(false),
            read_only: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            protection,
            others: Mutex::new(Vec::new()),
        }
    }

    pub fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }

    /// Reads work, writes fail (a keychain that times out on writes).
    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::SeqCst);
    }

    /// The installs [`PinStore::other_local_installs`] reports.
    pub fn set_other_local_installs(&self, others: Vec<String>) {
        *self.others.lock().unwrap_or_else(|e| e.into_inner()) = others;
    }

    /// Gets and sets that reached the store.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Removes every entry: a keychain that never saw Keystead (tests that
    /// rebuild a folder as a build from before the pins left it).
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Removes an entry, as someone with access to the keychain could.
    pub fn remove(&self, account: &str) {
        self.lock().remove(account);
    }

    /// An entry as stored, to inspect or to put back.
    pub fn raw(&self, account: &str) -> Option<String> {
        self.lock().get(account).cloned()
    }

    pub fn put_raw(&self, account: &str, value: &str) {
        self.lock().insert(account.to_string(), value.to_string());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.values.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn check(&self) -> Result<(), PinError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(PinError::Unavailable("not available (test)".into()));
        }
        Ok(())
    }
}

impl PinStore for MemoryPins {
    fn get(&self, account: &str) -> Result<Option<String>, PinError> {
        self.check()?;
        Ok(self.raw(account))
    }

    fn set(&self, account: &str, value: &str) -> Result<(), PinError> {
        self.check()?;
        if self.read_only.load(Ordering::SeqCst) {
            return Err(PinError::TimedOut);
        }
        self.put_raw(account, value);
        Ok(())
    }

    fn protection(&self) -> Protection {
        self.protection
    }

    fn other_local_installs(&self) -> Vec<String> {
        self.others
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Pins as files in a folder outside the wallet's (ADR 0086 #17's fallback
/// where there is no keychain). One file per account, replaced atomically.
#[derive(Debug)]
pub struct FilePins {
    dir: PathBuf,
}

impl FilePins {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    fn path(&self, account: &str) -> Result<PathBuf, PinError> {
        // Accounts are made here: lowercase letters, digits and dashes.
        if account.is_empty()
            || !account
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(PinError::Unavailable("bad account name".into()));
        }
        Ok(self.dir.join(format!("{account}.pin")))
    }
}

impl PinStore for FilePins {
    fn get(&self, account: &str) -> Result<Option<String>, PinError> {
        let path = self.path(account)?;
        match fs::read(&path) {
            Ok(bytes) if bytes.len() <= MAX_VALUE => Ok(String::from_utf8(bytes).ok()),
            // Too long to be ours: read as no pin (it can't verify anyway).
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PinError::Unavailable(e.to_string())),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), PinError> {
        let path = self.path(account)?;
        let io = |e: std::io::Error| PinError::Unavailable(e.to_string());
        fs::create_dir_all(&self.dir).map_err(io)?;
        let tmp = path.with_extension("pin.tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(io)?;
            f.write_all(value.as_bytes()).map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, &path).map_err(io)?;
        crate::private_file::sync_dir(&self.dir).map_err(io)
    }

    fn protection(&self) -> Protection {
        Protection::Fallback
    }
}

/// What a wallet's pin records: the floors a folder put back must not go
/// under. Each only rises ([`Pin::merge`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pin {
    /// Each folder's safety-file generation (pentest F-18), by folder ID.
    pub generations: BTreeMap<String, u64>,
    /// Each folder's path tag ([`WalletPins::path_tag`]), by folder ID: a
    /// folder that lost both its database and its safety file finds its ID
    /// again by where it is (third review N-a).
    pub tags: BTreeMap<String, String>,
    /// The highest finality epochs signed (pentest F-19), for every folder.
    pub finality: Option<FinalityMark>,
    /// One past the highest swap counter handed out (ADR 0090 H1).
    pub swap_next: u32,
    /// The wallet file says history is encrypted (6.1's format 3).
    pub sealed: bool,
    /// The install it was last written on.
    pub install: String,
}

impl Pin {
    /// The pinned generation of `folder`.
    pub fn generation(&self, folder: &str) -> Option<u64> {
        self.generations.get(folder).copied()
    }

    /// The folder whose path tag is `tag`, if one is pinned.
    pub fn folder_tagged(&self, tag: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(f, t)| *t == tag && self.generations.contains_key(*f))
            .map(|(f, _)| f.as_str())
    }

    /// Each floor the higher of the two; the install is `newer`'s. Past
    /// [`MAX_FOLDERS`] folders, the lowest generations go, never `newer`'s.
    pub fn merge(&self, newer: &Pin) -> Pin {
        let finality = match (self.finality, newer.finality) {
            (Some(a), Some(b)) => Some(FinalityMark {
                target: a.target.max(b.target),
                source: a.source.max(b.source),
            }),
            (a, b) => a.or(b),
        };
        let mut generations = self.generations.clone();
        for (folder, g) in &newer.generations {
            let entry = generations.entry(folder.clone()).or_insert(0);
            *entry = (*entry).max(*g);
        }
        while generations.len() > MAX_FOLDERS {
            let lowest = generations
                .iter()
                .filter(|(f, _)| !newer.generations.contains_key(*f))
                .min_by_key(|(_, g)| **g)
                .map(|(f, _)| f.clone());
            match lowest {
                Some(f) => {
                    generations.remove(&f);
                }
                None => break,
            }
        }
        let mut tags = self.tags.clone();
        tags.extend(newer.tags.iter().map(|(f, t)| (f.clone(), t.clone())));
        tags.retain(|f, _| generations.contains_key(f));
        Pin {
            generations,
            tags,
            finality,
            swap_next: self.swap_next.max(newer.swap_next),
            sealed: self.sealed || newer.sealed,
            install: newer.install.clone(),
        }
    }
}

/// What the keychain holds for a wallet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pinned {
    /// No pin: never pinned on this keychain, or deleted.
    Nothing,
    /// A pin this wallet wrote.
    Valid(Pin),
    /// Something that isn't one: garbled, or another wallet's put in its
    /// place. Read as deleted.
    Invalid,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    generations: Vec<(String, u64)>,
    tags: Vec<(String, String)>,
    finality: Option<(u64, u64)>,
    swap_next: u32,
    sealed: bool,
    install: String,
    mac: String,
}

/// One wallet's pin in a [`PinStore`].
pub struct WalletPins {
    store: Arc<dyn PinStore>,
    account: String,
    mac_key: Zeroizing<[u8; 32]>,
    install: String,
    /// This computer's other install IDs (re-review N3).
    others: Vec<String>,
    network: String,
}

impl std::fmt::Debug for WalletPins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WalletPins")
            .field("account", &self.account)
            .field("install", &self.install)
            .finish_non_exhaustive()
    }
}

impl WalletPins {
    /// The pin of the wallet with `seed` on `network`. Makes this
    /// keychain's install ID if it has none yet.
    pub fn new(store: Arc<dyn PinStore>, seed: &[u8], network: &str) -> Result<Self, PinError> {
        let hkdf = Hkdf::<Sha256>::new(None, seed);
        let mut id = [0u8; 16];
        hkdf.expand_multi_info(&[LABEL, b"|id|", network.as_bytes()], &mut id)
            .map_err(|_| PinError::Unavailable("key derivation".into()))?;
        let mut mac_key = Zeroizing::new([0u8; 32]);
        hkdf.expand_multi_info(&[LABEL, b"|mac|", network.as_bytes()], mac_key.as_mut())
            .map_err(|_| PinError::Unavailable("key derivation".into()))?;
        let install = install_id(store.as_ref())?;
        let others = store
            .other_local_installs()
            .into_iter()
            .filter(|i| is_id(i) && *i != install)
            .collect();
        Ok(Self {
            account: format!("wallet-{network}-{}", hex::encode(id)),
            store,
            mac_key,
            install,
            others,
            network: network.to_string(),
        })
    }

    /// A short tag for the wallet folder at `dir`, keyed (so the keychain
    /// doesn't say where wallets are kept): 8 bytes of an HMAC of its path.
    pub fn path_tag(&self, dir: &Path) -> String {
        let path = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut mac = self.mac();
        mac.update(b"keystead/rollback-pin/path|");
        mac.update(path.to_string_lossy().as_bytes());
        hex::encode(&mac.finalize().into_bytes()[..8])
    }

    /// Whether `install` is this computer's: this store's, or its other
    /// store's.
    pub fn is_local(&self, install: &str) -> bool {
        install == self.install || self.others.iter().any(|o| o == install)
    }

    /// The keychain account this wallet's pin is filed under.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Whether this wallet's chain was confirmed by peers in enough network
    /// groups on this computer (Block 2 A3-1, owner's option (a)): kept
    /// beside the pin, so a wallet folder copied to another computer, whose
    /// keychain has no such record, is checked again there. The value is
    /// keyed from the seed and names this keychain's install.
    pub fn groups_confirmed(&self) -> Result<bool, PinError> {
        Ok(self.store.get(&self.groups_account())?.as_deref() == Some(&*self.groups_value()))
    }

    /// Records [`WalletPins::groups_confirmed`] on this computer.
    pub fn mark_groups_confirmed(&self) -> Result<(), PinError> {
        self.store.set(&self.groups_account(), &self.groups_value())
    }

    fn groups_account(&self) -> String {
        format!("{}-groups", self.account)
    }

    fn groups_value(&self) -> String {
        let mut mac = self.mac();
        mac.update(b"keystead/rollback-pin/groups|");
        mac.update(self.install.as_bytes());
        hex::encode(&mac.finalize().into_bytes()[..16])
    }

    /// This keychain's install ID.
    pub fn install(&self) -> &str {
        &self.install
    }

    pub fn protection(&self) -> Protection {
        self.store.protection()
    }

    /// The pin as it stands.
    pub fn read(&self) -> Result<Pinned, PinError> {
        let Some(value) = self.store.get(&self.account)? else {
            return Ok(Pinned::Nothing);
        };
        if value.len() > MAX_VALUE {
            return Ok(Pinned::Invalid);
        }
        let Ok(stored) = serde_json::from_str::<Stored>(&value) else {
            return Ok(Pinned::Invalid);
        };
        if stored.v != 3
            || !is_id(&stored.install)
            || stored.generations.len() > MAX_FOLDERS
            || stored.generations.iter().any(|(f, _)| !is_id(f))
        {
            return Ok(Pinned::Invalid);
        }
        let generations: BTreeMap<String, u64> = stored.generations.iter().cloned().collect();
        let tags: BTreeMap<String, String> = stored.tags.iter().cloned().collect();
        if generations.len() != stored.generations.len()
            || tags.len() != stored.tags.len()
            || tags
                .iter()
                .any(|(f, t)| !is_id(f) || !is_tag(t) || !generations.contains_key(f))
        {
            return Ok(Pinned::Invalid);
        }
        let pin = Pin {
            generations,
            tags,
            finality: stored
                .finality
                .map(|(target, source)| FinalityMark { target, source }),
            swap_next: stored.swap_next,
            sealed: stored.sealed,
            install: stored.install.clone(),
        };
        let Ok(mac) = hex::decode(&stored.mac) else {
            return Ok(Pinned::Invalid);
        };
        let mut check = self.mac();
        check.update(self.canonical(&pin).as_bytes());
        if check.verify_slice(&mac).is_err() {
            return Ok(Pinned::Invalid);
        }
        Ok(Pinned::Valid(pin))
    }

    /// Raises the pin to `pin` (each floor only rises: a writer holding an
    /// older state can't lower it) and returns what is pinned now.
    ///
    /// Not atomic across processes: two writers at once can lose one's
    /// raise (weaker protection for a moment, never a false rollback: the
    /// safety file keeps its own floors).
    pub fn raise(&self, pin: &Pin) -> Result<Pin, PinError> {
        let merged = match self.read()? {
            Pinned::Valid(current) => current.merge(pin),
            Pinned::Nothing | Pinned::Invalid => Pin::default().merge(pin),
        };
        let mut mac = self.mac();
        mac.update(self.canonical(&merged).as_bytes());
        let stored = Stored {
            v: 3,
            generations: merged
                .generations
                .iter()
                .map(|(f, g)| (f.clone(), *g))
                .collect(),
            tags: merged
                .tags
                .iter()
                .map(|(f, t)| (f.clone(), t.clone()))
                .collect(),
            finality: merged.finality.map(|m| (m.target, m.source)),
            swap_next: merged.swap_next,
            sealed: merged.sealed,
            install: merged.install.clone(),
            mac: hex::encode(mac.finalize().into_bytes()),
        };
        let value =
            serde_json::to_string(&stored).map_err(|e| PinError::Unavailable(e.to_string()))?;
        self.store.set(&self.account, &value)?;
        Ok(merged)
    }

    fn mac(&self) -> Hmac<Sha256> {
        // An HMAC takes a key of any length; 32 bytes always fit.
        <Hmac<Sha256> as Mac>::new_from_slice(self.mac_key.as_ref())
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"))
    }

    /// The bytes the MAC covers: every field, the network and the account,
    /// so a pin can't be moved between wallets or networks. Folder and
    /// install IDs are hex (checked on reading), so `|`, `,` and `=` can't
    /// appear inside a field.
    fn canonical(&self, pin: &Pin) -> String {
        let (has, target, source) = match pin.finality {
            Some(m) => (1, m.target, m.source),
            None => (0, 0, 0),
        };
        let generations: Vec<String> = pin
            .generations
            .iter()
            .map(|(f, g)| format!("{f}={g}"))
            .collect();
        let tags: Vec<String> = pin.tags.iter().map(|(f, t)| format!("{f}={t}")).collect();
        format!(
            "keystead/rollback-pin/v3|{}|{}|{}|{}|{has}|{target}|{source}|{}|{}|{}",
            self.network,
            self.account,
            generations.join(","),
            tags.join(","),
            pin.swap_next,
            u8::from(pin.sealed),
            pin.install
        )
    }
}

/// This keychain's install ID, made the first time.
fn install_id(store: &dyn PinStore) -> Result<String, PinError> {
    if let Some(id) = store.get(INSTALL_ACCOUNT)? {
        if is_id(&id) {
            return Ok(id);
        }
    }
    let id = new_id()?;
    store.set(INSTALL_ACCOUNT, &id)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const F1: &str = "11111111111111111111111111111111";
    const F2: &str = "22222222222222222222222222222222";

    fn pins(store: &Arc<MemoryPins>, seed: u8, network: &str) -> WalletPins {
        WalletPins::new(store.clone(), &[seed; 64], network).unwrap()
    }

    fn pin(folder: &str, generation: u64) -> Pin {
        Pin {
            generations: [(folder.to_string(), generation)].into_iter().collect(),
            tags: BTreeMap::new(),
            finality: Some(FinalityMark {
                target: 9,
                source: 8,
            }),
            swap_next: 3,
            sealed: true,
            install: "a".repeat(32),
        }
    }

    #[test]
    fn a_pin_reads_back_and_only_rises() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let p = pins(&store, 1, "testnet");
        assert_eq!(p.read().unwrap(), Pinned::Nothing);
        p.raise(&pin(F1, 5)).unwrap();
        let Pinned::Valid(read) = p.read().unwrap() else {
            panic!()
        };
        assert_eq!(read.generation(F1), Some(5));
        // A writer with an older state can't lower anything.
        let mut older = pin(F1, 2);
        older.finality = Some(FinalityMark {
            target: 1,
            source: 1,
        });
        older.swap_next = 0;
        older.sealed = false;
        let now = p.raise(&older).unwrap();
        assert_eq!(now.generation(F1), Some(5));
        assert_eq!(
            now.finality,
            Some(FinalityMark {
                target: 9,
                source: 8
            })
        );
        assert_eq!(now.swap_next, 3);
        assert!(now.sealed);
    }

    #[test]
    fn each_folder_keeps_its_own_generation_and_the_floors_are_shared() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let p = pins(&store, 1, "testnet");
        p.raise(&pin(F1, 50)).unwrap();
        let mut other = pin(F2, 20);
        other.finality = Some(FinalityMark {
            target: 30,
            source: 29,
        });
        let now = p.raise(&other).unwrap();
        assert_eq!(now.generation(F1), Some(50));
        assert_eq!(now.generation(F2), Some(20));
        assert_eq!(now.finality.unwrap().target, 30);
    }

    #[test]
    fn at_most_so_many_folders_are_kept_and_the_writers_own_stays() {
        let mut p = Pin::default();
        for i in 0..(MAX_FOLDERS as u64 + 4) {
            let f = format!("{:032x}", i + 1);
            p = p.merge(&Pin {
                generations: [(f, 100 + i)].into_iter().collect(),
                ..Pin::default()
            });
        }
        assert_eq!(p.generations.len(), MAX_FOLDERS);
        // The lowest generations went.
        assert_eq!(p.generation(&format!("{:032x}", 1u64)), None);
        let last = format!("{:032x}", MAX_FOLDERS as u64 + 4);
        assert!(p.generation(&last).is_some());
        // A folder writing at generation 0 isn't the one evicted.
        let low = format!("{:032x}", 999u64);
        let p = p.merge(&Pin {
            generations: [(low.clone(), 0)].into_iter().collect(),
            ..Pin::default()
        });
        assert_eq!(p.generation(&low), Some(0));
    }

    #[test]
    fn the_install_id_is_made_once_per_keychain() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let a = pins(&store, 1, "testnet");
        let b = pins(&store, 2, "testnet");
        assert_eq!(a.install(), b.install());
        assert!(is_id(a.install()));
        let other = Arc::new(MemoryPins::new(Protection::Keychain));
        assert_ne!(pins(&other, 1, "testnet").install(), a.install());
    }

    #[test]
    fn pins_never_mix_across_wallets_or_networks() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let a = pins(&store, 1, "testnet");
        let b = pins(&store, 2, "testnet");
        let a_reg = pins(&store, 1, "regtest");
        assert_ne!(a.account(), b.account());
        assert_ne!(a.account(), a_reg.account());
        a.raise(&pin(F1, 7)).unwrap();
        // Another wallet's pin put in this one's place doesn't verify.
        b.raise(&pin(F1, 1)).unwrap();
        store.put_raw(a.account(), &store.raw(b.account()).unwrap());
        assert_eq!(a.read().unwrap(), Pinned::Invalid);
    }

    #[test]
    fn an_edited_pin_is_invalid() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let p = pins(&store, 1, "testnet");
        p.raise(&pin(F1, 7)).unwrap();
        let raw = store.raw(p.account()).unwrap();
        let seven = format!("[\"{F1}\",7]");
        assert!(raw.contains(&seven), "{raw}");
        store.put_raw(p.account(), &raw.replace(&seven, &format!("[\"{F1}\",1]")));
        assert_eq!(p.read().unwrap(), Pinned::Invalid);
        store.put_raw(p.account(), "not json");
        assert_eq!(p.read().unwrap(), Pinned::Invalid);
        // An install that isn't an ID is refused before the MAC.
        store.put_raw(p.account(), &raw.replace("aaaa", "a|aa"));
        assert_eq!(p.read().unwrap(), Pinned::Invalid);
        // Over an invalid pin, a write starts again from what it is given.
        assert_eq!(p.raise(&pin(F1, 2)).unwrap().generation(F1), Some(2));
    }

    /// Block 2 A3-1, option (a): the network-group check is remembered per
    /// wallet and per computer, and a copied or edited record doesn't pass.
    #[test]
    fn the_group_check_is_remembered_per_wallet_and_computer() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        let p = pins(&store, 1, "testnet");
        assert!(!p.groups_confirmed().unwrap());
        p.mark_groups_confirmed().unwrap();
        // The next session on this computer.
        assert!(pins(&store, 1, "testnet").groups_confirmed().unwrap());
        // Another wallet, or another network, here: not confirmed.
        assert!(!pins(&store, 2, "testnet").groups_confirmed().unwrap());
        assert!(!pins(&store, 1, "mainnet").groups_confirmed().unwrap());
        // Another computer, even holding the same record: its install
        // differs, so the value doesn't match.
        let other = Arc::new(MemoryPins::new(Protection::Keychain));
        let account = format!("{}-groups", p.account());
        other.put_raw(&account, &store.raw(&account).unwrap());
        assert!(!pins(&other, 1, "testnet").groups_confirmed().unwrap());
        // An edited record doesn't pass either.
        store.put_raw(&account, "1");
        assert!(!pins(&store, 1, "testnet").groups_confirmed().unwrap());
    }

    #[test]
    fn an_unavailable_store_says_so() {
        let store = Arc::new(MemoryPins::new(Protection::Keychain));
        store.set_unavailable(true);
        assert!(matches!(
            WalletPins::new(store.clone(), &[1; 64], "testnet"),
            Err(PinError::Unavailable(_))
        ));
    }

    #[test]
    fn file_pins_round_trip_and_refuse_odd_names() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FilePins::new(&dir.path().join("pins")));
        let p = WalletPins::new(store.clone(), &[1; 64], "testnet").unwrap();
        p.raise(&pin(F1, 4)).unwrap();
        let Pinned::Valid(read) = p.read().unwrap() else {
            panic!()
        };
        assert_eq!(read.generation(F1), Some(4));
        assert_eq!(store.protection(), Protection::Fallback);
        assert!(store.get("../escape").is_err());
        assert!(store.get("").is_err());
    }
}
