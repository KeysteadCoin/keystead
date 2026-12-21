//! A finality signer outside the wallet app, for test networks (`kstd-node
//! --finality-seed`): signs one finality key's votes (`finality.md` §4)
//! from a seed file (`kstd-keytool stake --new-finality-seed`), so stakes
//! made without the app can be tested through finality.
//!
//! It keeps the wallet's rules (`Wallet::sign_finality_vote`,
//! `begin_finality_watch`, `observe_finality_votes`; `finality.md` §8, §12),
//! with its record in a small file of its own instead of the wallet's
//! database:
//! - **Signing protection.** Never two votes for one target, never a
//!   target at or below one already signed (unless it is the same vote
//!   again), never a source below one already used: so it can never double
//!   or surround vote, which would burn the stakes. The vote is recorded,
//!   and the record written to disk, before it is signed.
//! - **A floor at every start.** New votes need a later target than the
//!   live chain's epoch at start and a source no lower than its justified
//!   epoch, so a record lost or put back from a copy can't let it
//!   contradict a vote it signed before.
//! - **A watch.** Nothing is signed until [`watch_epochs`] epochs with a
//!   vote due have passed since the start (2 plus a random 0 to 2, as the
//!   wallet). A vote for this key from the watch's start on that this
//!   signer didn't sign means the key signs somewhere else: signing stops
//!   for good, until the record's `stopped` is cleared by hand.
//!
//! Not on mainnet. The seed and the key never leave this process; the
//! record holds only epochs and public vote data.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use keystead_common::{Decode, Encode};
use keystead_consensus::bls::{FfgKey, FfgSig};
use keystead_consensus::ffg::VoteData;
use keystead_consensus::{Network, Params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::finality::FinalityKey;
use crate::hd::coin_type;
use crate::wallet::{DOPPELGANGER_EPOCHS, DOPPELGANGER_EXTRA_MAX, LONG_WATCH_EPOCHS};

/// A seed file larger than this isn't one (64 hex digits and a newline).
const MAX_SEED_FILE: u64 = 256;
/// A record file larger than this isn't one.
const MAX_RECORD_FILE: u64 = 1024 * 1024;
/// Recent votes kept in the record: far more than the epochs the node
/// remembers seeing (`attest::SEEN_EPOCHS`), which is all the watch needs.
const KEPT_VOTES: usize = 64;
const RECORD_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum FfgSignerError {
    #[error("finality signing outside the wallet is for test networks only")]
    Mainnet,
    #[error("{0}")]
    Io(String),
    #[error(
        "{0} isn't a finality seed (at least 64 hex digits, as `kstd-keytool stake --new-finality-seed` writes)"
    )]
    NotASeed(String),
    #[error("the signing record {0} can't be read: {1}")]
    BadRecord(String, String),
    #[error(
        "the signing record {0} belongs to another network or key: give the record of this seed"
    )]
    OtherKey(String),
    #[error("the system's random number generator failed")]
    Rng,
}

fn io(what: &str, path: &Path, e: std::io::Error) -> FfgSignerError {
    FfgSignerError::Io(format!("{what} {}: {e}", path.display()))
}

/// The finality key a seed derives on `network`: EIP-2333 at the wallet's
/// path for account 0 (`FinalityKey::derive`), so `kstd-keytool stake` and
/// this signer agree. `None` for a seed shorter than 32 bytes.
pub fn key_from_seed(seed: &[u8], network: Network) -> Option<FinalityKey> {
    FinalityKey::derive(seed, coin_type(network), 0)
}

/// The finality key from the seed file at `path` (hex, at least 32 bytes).
pub fn read_seed(path: &Path, network: Network) -> Result<FinalityKey, FfgSignerError> {
    // Room for the whole file up front, so reading never reallocates and
    // leaves copies of the seed behind (review L3).
    let mut text = Zeroizing::new(String::with_capacity(MAX_SEED_FILE as usize + 1));
    fs::File::open(path)
        .map_err(|e| io("opening", path, e))?
        .take(MAX_SEED_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|_| FfgSignerError::NotASeed(path.display().to_string()))?;
    if text.len() as u64 > MAX_SEED_FILE {
        return Err(FfgSignerError::NotASeed(path.display().to_string()));
    }
    let seed = Zeroizing::new(
        hex::decode(text.trim())
            .map_err(|_| FfgSignerError::NotASeed(path.display().to_string()))?,
    );
    key_from_seed(&seed, network)
        .ok_or_else(|| FfgSignerError::NotASeed(path.display().to_string()))
}

/// What the signer remembers across starts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    version: u32,
    network: String,
    /// The finality key, hex.
    pubkey: String,
    /// The highest target and source ever signed, or floored at a start.
    max_target: Option<u64>,
    max_source: Option<u64>,
    /// The latest votes signed, by target: hex of the vote data.
    signed: BTreeMap<u64, String>,
    /// The key was seen signing elsewhere: no more votes from here.
    stopped: bool,
    /// The chain this record's floor came from isn't confirmed yet (ADR
    /// 0079 #3, ADR 0120): set when the record is made, cleared when a
    /// usual watch begins (peers in enough network groups confirmed it, or
    /// the operator's word that the seed never signed) or when the long
    /// watch ends. Kept on disk, so a restart during the long watch waits
    /// again instead of skipping it. Absent in older records: those passed
    /// the rule of their day.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unconfirmed: bool,
}

/// Whether the signer signs in an epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signing {
    /// Watching for the key signing elsewhere, at the soonest until this
    /// epoch.
    Watching(u64),
    On,
    /// The key signed somewhere else: stopped for good.
    Stopped,
}

/// One finality key's signer, with its record on disk.
pub struct FileSigner {
    key: FinalityKey,
    public: FfgKey,
    params: &'static Params,
    path: PathBuf,
    record: Record,
    /// The watch: the epoch it began, how many epochs it lasts, and the
    /// target epochs with a vote due seen since.
    watch_from: Option<u64>,
    watch_len: u64,
    /// The usual watch's length, drawn at open ([`watch_epochs`]); the long
    /// watch adds [`LONG_WATCH_EPOCHS`] − [`DOPPELGANGER_EPOCHS`] to it.
    usual_len: u64,
    /// The current watch is the long one (ADR 0120).
    long: bool,
    duties: u64,
    last_duty: Option<u64>,
    /// The record was made at this start ([`FileSigner::is_new`]).
    new: bool,
    /// A change [`FileSigner::observe`] couldn't save yet (a stop): saved
    /// again at every look until it is (review L1).
    unsaved: bool,
}

impl std::fmt::Debug for FileSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the key.
        f.debug_struct("FileSigner")
            .field("public", &hex::encode(self.public))
            .field("record", &self.path)
            .finish()
    }
}

/// Epochs a watch lasts: the wallet's 2, plus a random 0 to 2 drawn per
/// start (ADR 0112).
pub fn watch_epochs() -> Result<u64, FfgSignerError> {
    let mut byte = [0u8; 1];
    getrandom::getrandom(&mut byte).map_err(|_| FfgSignerError::Rng)?;
    Ok(DOPPELGANGER_EPOCHS + u64::from(byte[0]) % (DOPPELGANGER_EXTRA_MAX + 1))
}

impl FileSigner {
    /// The signer for the seed at `seed`, its record at `record` (made if
    /// missing). Refused on mainnet, and for a record of another key.
    pub fn open(seed: &Path, record: &Path, network: Network) -> Result<Self, FfgSignerError> {
        if network == Network::Mainnet {
            return Err(FfgSignerError::Mainnet);
        }
        let key = read_seed(seed, network)?;
        Self::with_key(key, record, network, watch_epochs()?)
    }

    fn with_key(
        key: FinalityKey,
        path: &Path,
        network: Network,
        watch_len: u64,
    ) -> Result<Self, FfgSignerError> {
        if network == Network::Mainnet {
            return Err(FfgSignerError::Mainnet);
        }
        let public = key.public_key();
        let pubkey = hex::encode(public);
        let record = match fs::File::open(path) {
            Ok(file) => {
                let mut text = String::new();
                file.take(MAX_RECORD_FILE + 1)
                    .read_to_string(&mut text)
                    .map_err(|e| io("reading", path, e))?;
                let bad = |why: String| FfgSignerError::BadRecord(path.display().to_string(), why);
                if text.len() as u64 > MAX_RECORD_FILE {
                    return Err(bad("too large".into()));
                }
                let record: Record = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
                if record.version != RECORD_VERSION {
                    return Err(bad(format!("version {}", record.version)));
                }
                if record.network != network.name() || record.pubkey != pubkey {
                    return Err(FfgSignerError::OtherKey(path.display().to_string()));
                }
                record
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Record {
                version: RECORD_VERSION,
                network: network.name().to_string(),
                pubkey,
                unconfirmed: true,
                ..Record::default()
            },
            Err(e) => return Err(io("opening", path, e)),
        };
        let new = !path.exists();
        Ok(FileSigner {
            key,
            public,
            params: network.params(),
            path: path.to_path_buf(),
            record,
            new,
            unsaved: false,
            watch_from: None,
            watch_len,
            usual_len: watch_len,
            long: false,
            duties: 0,
            last_duty: None,
        })
    }

    pub fn public_key(&self) -> FfgKey {
        self.public
    }

    /// Writes the record: to a new file beside it, flushed, then renamed
    /// over it, so a crash leaves the old record or the new, never none.
    fn save(&self) -> Result<(), FfgSignerError> {
        let text = serde_json::to_vec_pretty(&self.record)
            .map_err(|e| FfgSignerError::Io(format!("writing the signing record: {e}")))?;
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".new");
        let tmp = PathBuf::from(tmp);
        let _ = fs::remove_file(&tmp);
        let mut file =
            crate::private_file::create_new_private(&tmp).map_err(|e| io("creating", &tmp, e))?;
        file.write_all(&text)
            .and_then(|()| file.sync_all())
            .map_err(|e| io("writing", &tmp, e))?;
        drop(file);
        fs::rename(&tmp, &self.path).map_err(|e| io("replacing", &self.path, e))?;
        // The rename itself made durable too (review L2): on Unix a power
        // cut could otherwise bring the older record back. (The floor at
        // the next start would still cover it.) Windows makes the rename
        // durable with the file's own flush.
        #[cfg(unix)]
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(|e| io("syncing", dir, e))?;
        }
        Ok(())
    }

    /// Whether the record was made now: nothing was signed with this key
    /// from this data folder before, or its record was lost. A node then
    /// waits for its chain to be confirmed before the floor is taken from
    /// it (ADR 0079 #3, as a restored wallet does; review M1).
    pub fn is_new(&self) -> bool {
        self.new
    }

    /// Whether this key's chain still waits to be confirmed before a watch
    /// (ADR 0079 #3, ADR 0120): a record made now, or one whose long watch
    /// hasn't ended yet.
    pub fn awaits_confirmation(&self) -> bool {
        // A record made now starts unconfirmed.
        self.record.unconfirmed
    }

    /// Ends the long watch's wait (ADR 0120): once it has run in full with
    /// signing due to begin, the chain counts as confirmed for this record,
    /// and later starts use the usual watch. Saved now.
    pub fn finish_long_watch(&mut self) -> Result<(), FfgSignerError> {
        if !self.record.unconfirmed {
            return Ok(());
        }
        self.record.unconfirmed = false;
        if let Err(e) = self.save() {
            self.record.unconfirmed = true;
            return Err(e);
        }
        Ok(())
    }

    fn raise(&mut self, target: u64, source: u64) {
        self.record.max_target = Some(self.record.max_target.map_or(target, |t| t.max(target)));
        self.record.max_source = Some(self.record.max_source.map_or(source, |s| s.max(source)));
    }

    /// Starts the watch at every start, on a live chain, before any vote:
    /// `epoch` is the chain's epoch now, `justified` its justified epoch.
    /// The floor goes into the record first; if it can't be written,
    /// nothing changes and the error is returned.
    pub fn begin_watch(&mut self, epoch: u64, justified: u64) -> Result<(), FfgSignerError> {
        self.begin_watch_of(epoch, justified, false)
    }

    /// [`FileSigner::begin_watch`], with the long watch (ADR 0120): for a
    /// new record when the release-pinned seeds, not peers in enough
    /// network groups, confirmed the chain. The caller begins it again if a
    /// dialled peer shows a conflicting branch before it ends.
    pub fn begin_long_watch(&mut self, epoch: u64, justified: u64) -> Result<(), FfgSignerError> {
        self.begin_watch_of(epoch, justified, true)
    }

    /// Whether the current watch is the long one (ADR 0120).
    pub fn is_long_watch(&self) -> bool {
        self.long
    }

    fn begin_watch_of(
        &mut self,
        epoch: u64,
        justified: u64,
        long: bool,
    ) -> Result<(), FfgSignerError> {
        // A long watch begun again in this process (after a conflict ended
        // the last one) draws its extra afresh, as each watch does
        // (ADR 0112); the first uses the draw made at open.
        let usual_len = if long && self.watch_from.is_some() {
            watch_epochs()?
        } else {
            self.usual_len
        };
        let before = self.record.clone();
        self.raise(epoch, justified);
        // A usual watch is begun only on a confirmed chain (or the
        // operator's word): the record no longer waits. The long watch
        // keeps it waiting until it ends.
        if !long {
            self.record.unconfirmed = false;
        }
        if let Err(e) = self.save() {
            self.record = before;
            return Err(e);
        }
        self.watch_from = Some(epoch);
        self.long = long;
        self.usual_len = usual_len;
        self.watch_len = if long {
            self.usual_len + (LONG_WATCH_EPOCHS - DOPPELGANGER_EPOCHS)
        } else {
            self.usual_len
        };
        self.duties = 0;
        self.last_duty = None;
        Ok(())
    }

    /// Notes a vote due for `target_epoch` (each target counts once).
    pub fn note_duty(&mut self, target_epoch: u64) {
        let Some(from) = self.watch_from else {
            return;
        };
        if target_epoch < from || self.last_duty.is_some_and(|last| target_epoch <= last) {
            return;
        }
        self.duties += 1;
        self.last_duty = Some(target_epoch);
    }

    /// Whether it signs in `epoch`.
    pub fn signing(&self, epoch: u64) -> Signing {
        if self.record.stopped {
            return Signing::Stopped;
        }
        match self.watch_from {
            Some(from) if epoch >= from + self.watch_len && self.duties >= self.watch_len => {
                Signing::On
            }
            Some(from) => Signing::Watching(
                (from + self.watch_len).max(epoch + self.watch_len.saturating_sub(self.duties)),
            ),
            None => Signing::Watching(epoch + self.watch_len),
        }
    }

    /// Takes the votes the node saw this key sign. One this signer didn't
    /// sign, from the watch's start on, stops signing for good (`true` the
    /// first time); older ones only raise the floor.
    pub fn observe(&mut self, seen: &[VoteData]) -> Result<bool, FfgSignerError> {
        let Some(from) = self.watch_from else {
            return Ok(false);
        };
        let mut changed = false;
        let mut newly_stopped = false;
        for vote in seen {
            let bytes = hex::encode(vote.to_bytes());
            match self.record.signed.get(&vote.target_epoch) {
                Some(ours) if *ours == bytes => {}
                _ if vote.target_epoch >= from => {
                    if !self.record.stopped {
                        self.record.stopped = true;
                        newly_stopped = true;
                        changed = true;
                    }
                }
                _ => {
                    let (t, s) = (self.record.max_target, self.record.max_source);
                    self.raise(vote.target_epoch, vote.source_epoch);
                    changed |= (t, s) != (self.record.max_target, self.record.max_source);
                }
            }
        }
        if changed || self.unsaved {
            // A stop stays in force in memory either way; until it is on
            // disk too, every look tries again.
            self.unsaved = true;
            self.save()?;
            self.unsaved = false;
        }
        Ok(newly_stopped)
    }

    /// Signs `data` in `epoch` if signing is on and the protection allows:
    /// the same vote again, or a later target with a source no lower than
    /// any before. The record is written before the signature is made.
    pub fn sign(&mut self, data: &VoteData, epoch: u64) -> Result<Option<FfgSig>, FfgSignerError> {
        if self.signing(epoch) != Signing::On {
            return Ok(None);
        }
        let bytes = data.to_bytes();
        let root = self.params.ffg_root("vote", &bytes);
        let encoded = hex::encode(&bytes);
        match self.record.signed.get(&data.target_epoch) {
            // The same vote again (deterministic): safe to give out.
            Some(signed) if *signed == encoded => return Ok(Some(self.key.sign(&root))),
            Some(_) => return Ok(None),
            None => {}
        }
        if self
            .record
            .max_target
            .is_some_and(|t| data.target_epoch <= t)
            || self
                .record
                .max_source
                .is_some_and(|s| data.source_epoch < s)
        {
            return Ok(None);
        }
        let before = self.record.clone();
        self.raise(data.target_epoch, data.source_epoch);
        self.record.signed.insert(data.target_epoch, encoded);
        while self.record.signed.len() > KEPT_VOTES {
            self.record.signed.pop_first();
        }
        if let Err(e) = self.save() {
            self.record = before;
            return Err(e);
        }
        Ok(Some(self.key.sign(&root)))
    }

    /// The votes in the record, oldest first (tests and logs).
    pub fn signed_votes(&self) -> Vec<VoteData> {
        self.record
            .signed
            .values()
            .filter_map(|h| hex::decode(h).ok())
            .filter_map(|b| VoteData::from_bytes(&b).ok())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use keystead_common::Hash256;
    use keystead_consensus::bls::verify;

    use super::*;

    fn vote(source: u64, target: u64) -> VoteData {
        VoteData {
            slot_height: target * 20 + 3,
            source_epoch: source,
            source_hash: Hash256([source as u8; 32]),
            target_epoch: target,
            target_hash: Hash256([target as u8 + 100; 32]),
        }
    }

    fn key() -> FinalityKey {
        key_from_seed(&[9; 32], Network::Regtest).unwrap()
    }

    fn signer(dir: &Path) -> FileSigner {
        FileSigner::with_key(key(), &dir.join("record.json"), Network::Regtest, 2).unwrap()
    }

    /// A signer past its watch: started at epoch 10 (justified 9), with
    /// duties at 10 and 11.
    fn ready(dir: &Path) -> FileSigner {
        let mut s = signer(dir);
        s.begin_watch(10, 9).unwrap();
        s.note_duty(10);
        s.note_duty(11);
        s
    }

    #[test]
    fn nothing_is_signed_until_the_watch_has_passed() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = signer(dir.path());
        // Not begun: never.
        assert_eq!(s.sign(&vote(9, 12), 12).unwrap(), None);
        s.begin_watch(10, 9).unwrap();
        assert_eq!(s.signing(10), Signing::Watching(12));
        s.note_duty(10);
        // The same target twice counts once; one before the watch, not at all.
        s.note_duty(10);
        s.note_duty(9);
        assert_eq!(s.sign(&vote(9, 12), 12).unwrap(), None);
        s.note_duty(11);
        assert_eq!(s.signing(12), Signing::On);
        let sig = s.sign(&vote(9, 12), 12).unwrap().unwrap();
        let root = Network::Regtest
            .params()
            .ffg_root("vote", &vote(9, 12).to_bytes());
        assert!(verify(&s.public_key(), &root, &sig));
    }

    #[test]
    fn the_protection_refuses_double_and_surround_votes() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ready(dir.path());
        // At or below the floor (target 10 at start): refused.
        assert_eq!(s.sign(&vote(9, 10), 12).unwrap(), None);
        // Below the floor's source (9): refused.
        assert_eq!(s.sign(&vote(8, 12), 12).unwrap(), None);
        assert!(s.sign(&vote(9, 12), 12).unwrap().is_some());
        // The same vote again: the same signature, safe.
        assert!(s.sign(&vote(9, 12), 12).unwrap().is_some());
        // Another vote for target 12 (a double vote): refused.
        let mut other = vote(9, 12);
        other.target_hash = Hash256([1; 32]);
        assert_eq!(s.sign(&other, 12).unwrap(), None);
        // A lower target, or a source going back (either could surround):
        // refused.
        assert_eq!(s.sign(&vote(9, 11), 12).unwrap(), None);
        assert!(s.sign(&vote(11, 13), 13).unwrap().is_some());
        assert_eq!(s.sign(&vote(10, 14), 14).unwrap(), None);
        assert!(s.sign(&vote(11, 14), 14).unwrap().is_some());
        assert_eq!(s.signed_votes().len(), 3);
    }

    #[test]
    fn the_record_survives_a_restart_and_the_floor_rises_again() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = ready(dir.path());
            assert!(s.sign(&vote(9, 12), 12).unwrap().is_some());
        }
        let mut s = signer(dir.path());
        // Restarted at epoch 12 (justified 10): the floor is now (12, 10),
        // and target 12's vote is remembered, so only it can be given again.
        s.begin_watch(12, 10).unwrap();
        s.note_duty(12);
        s.note_duty(13);
        assert!(s.sign(&vote(9, 12), 14).unwrap().is_some());
        assert_eq!(
            s.sign(&vote(10, 12), 14).unwrap(),
            None,
            "another vote at 12"
        );
        assert_eq!(
            s.sign(&vote(9, 13), 14).unwrap(),
            None,
            "below the source floor"
        );
        assert!(s.sign(&vote(10, 13), 14).unwrap().is_some());
        // A record of another key is refused.
        let other = key_from_seed(&[8; 32], Network::Regtest).unwrap();
        let wrong =
            FileSigner::with_key(other, &dir.path().join("record.json"), Network::Regtest, 2);
        assert!(matches!(wrong, Err(FfgSignerError::OtherKey(_))));
        // So is mainnet.
        let main = FileSigner::with_key(key(), &dir.path().join("m.json"), Network::Mainnet, 2);
        assert!(matches!(main, Err(FfgSignerError::Mainnet)));
    }

    #[test]
    fn a_record_made_now_is_new_until_it_has_been_written() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = signer(dir.path());
        assert!(s.is_new());
        s.begin_watch(10, 9).unwrap();
        assert!(dir.path().join("record.json").exists());
        // Started again from the record it wrote: not new.
        assert!(!signer(dir.path()).is_new());
    }

    /// ADR 0120: a new record waits for its chain to be confirmed; the long
    /// watch keeps it waiting across a restart, only its full run ends the
    /// wait, and a usual watch (peers in enough groups) ends it at once.
    #[test]
    fn the_long_watch_keeps_a_new_record_waiting_until_it_has_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = signer(dir.path());
        assert!(s.awaits_confirmation());
        s.begin_long_watch(10, 9).unwrap();
        assert!(s.is_long_watch());
        // Its length: the long watch's epochs plus the usual draw's extra
        // (2 here, so none).
        for target in 10..10 + LONG_WATCH_EPOCHS - 1 {
            s.note_duty(target);
        }
        let end = 10 + LONG_WATCH_EPOCHS;
        assert!(matches!(s.signing(end), Signing::Watching(_)));
        s.note_duty(10 + LONG_WATCH_EPOCHS - 1);
        assert_eq!(s.signing(end), Signing::On);
        // A restart before it ends: still waiting (the flag is on disk).
        drop(s);
        let mut s = signer(dir.path());
        assert!(!s.is_new());
        assert!(s.awaits_confirmation());
        // Run in full and finished: confirmed, also after a restart.
        s.begin_long_watch(50, 49).unwrap();
        s.finish_long_watch().unwrap();
        assert!(!s.awaits_confirmation());
        drop(s);
        let s = signer(dir.path());
        assert!(!s.awaits_confirmation());

        // A usual watch begun on a new record (peers in 4 groups, or the
        // operator's word) ends the wait at once.
        let other = tempfile::tempdir().unwrap();
        let mut s = signer(other.path());
        s.begin_watch(10, 9).unwrap();
        assert!(!s.is_long_watch());
        assert!(!s.awaits_confirmation());
        drop(s);
        assert!(!signer(other.path()).awaits_confirmation());
    }

    /// Records written before ADR 0120 have no flag: they passed the rule of
    /// their day and don't wait.
    #[test]
    fn an_older_record_without_the_flag_doesnt_wait() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = signer(dir.path());
        s.begin_watch(10, 9).unwrap();
        let path = dir.path().join("record.json");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("unconfirmed"));
        drop(s);
        assert!(!signer(dir.path()).awaits_confirmation());
    }

    #[test]
    fn a_vote_signed_elsewhere_stops_signing_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ready(dir.path());
        assert!(s.sign(&vote(9, 12), 12).unwrap().is_some());
        // Its own vote, seen: fine. An old one from before the watch: only
        // the floor.
        assert!(!s.observe(&[vote(9, 12), vote(9, 8)]).unwrap());
        // One for target 13 it didn't sign: the key signs elsewhere.
        assert!(s.observe(&[vote(9, 13)]).unwrap());
        assert!(!s.observe(&[vote(9, 13)]).unwrap(), "reported once");
        assert_eq!(s.signing(14), Signing::Stopped);
        assert_eq!(s.sign(&vote(9, 14), 14).unwrap(), None);
        // And after a restart.
        let mut again = signer(dir.path());
        again.begin_watch(14, 12).unwrap();
        assert_eq!(again.signing(20), Signing::Stopped);
    }
}
