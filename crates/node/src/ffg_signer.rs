//! Headless finality signing (`kstd-node --finality-seed`, test networks):
//! on every tip, signs each configured finality key's vote when one is
//! due, as the wallet app does for its own stakes while open
//! (`finality.md` §4, §12). Each key, its signing protection, the floor at
//! each start and the watch for the key signing elsewhere are
//! wallet-core's (`keystead_wallet_core::ffg_signer`), one record file per
//! key; this module only drives them from the node and hands the signed
//! votes to the node's own attestation pool, which relays them.
//!
//! Signs only on a live chain, by the helper's rule ([`may_sign`]): a tip
//! at most 30 minutes old, seen through an outbound peer (on regtest, a
//! single scripted node may sign alone). Each watch begins at the first
//! live look, so it never starts inside old blocks while catching up.
//!
//! Node policy, not consensus: which votes count is decided by the chain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use keystead_consensus::ffg::Attestation;
use keystead_wallet_core::ffg_signer::{FileSigner, Signing};

use crate::first_watch::Step;

use crate::node::{lock, unix_now, Node};
use crate::service::may_sign;

/// How often the signer looks at the tip.
const TICK: Duration = Duration::from_millis(500);

/// One key's signer and what has been said about it.
struct Key {
    signer: FileSigner,
    /// Its watch has begun (at the first live look).
    watching: bool,
    /// What was last said, so the log says each change once.
    said: Option<Signing>,
    last_signed: Option<u64>,
    /// The random wait after the current target's slot, in blocks: drawn
    /// once per target ([`signing_delay`]).
    delay: Option<(u64, u64)>,
    /// What was last said about waiting for the chain to be confirmed
    /// (ADR 0120), so each change is said once.
    said_gate: Option<String>,
    /// The operator's word that this seed never signed applies (no
    /// [`used_marker`] beside it at start): where to write that marker
    /// before its first watch, so the word holds only once.
    fresh: Option<PathBuf>,
}

/// The marker written beside a seed file when a node first watches it under
/// `--finality-seed-never-signed`: the operator's word is true only until the
/// first vote, and the signing record lives in the data folder, so a wiped
/// or moved data folder with the flag still given must wait again (review of
/// the flag, Medium). The marker sits with the seed, which outlives them.
pub fn used_marker(seed: &Path) -> PathBuf {
    let mut name = seed.file_name().unwrap_or_default().to_os_string();
    name.push(".used");
    seed.with_file_name(name)
}

/// Writes the marker durably (file and folder synced), as the record is
/// saved, so a power cut can't keep the record and lose the marker.
fn write_marker(marker: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(marker)?;
    f.write_all(
        b"This finality seed has been used by a node: --finality-seed-never-signed no longer applies to it.
",
    )?;
    f.sync_all()?;
    // Folders can't be opened for syncing on Windows; the file's own sync
    // is what there is.
    #[cfg(unix)]
    if let Some(dir) = marker.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// A random wait before signing a finality vote, in blocks after its slot:
/// up to half its inclusion window, as the wallet app waits (`finality.md`
/// §4 rule 2, §12; review H1). If one key signs on two nodes by mistake,
/// one usually sees the other's vote first and stops before signing,
/// instead of both signing in step until their views differ once and they
/// double vote.
fn signing_delay(interval: u64) -> u64 {
    let half = interval / 2;
    let mut bytes = [0u8; 8];
    // No randomness to be had: sign at once rather than not at all.
    if getrandom::getrandom(&mut bytes).is_err() || half == 0 {
        return 0;
    }
    u64::from_le_bytes(bytes) % half
}

/// Whether a key's chain still waits to be confirmed before its watch
/// (ADR 0079 #3, ADR 0120): a record made now, or one whose long watch
/// hasn't ended, unless the operator says the seed has never signed
/// anywhere (`--finality-seed-never-signed`, honoured once per seed:
/// [`used_marker`]). The wait guards a floor taken from an eclipsing peer's
/// branch below votes the key signed elsewhere; a seed just made by
/// `kstd-keytool new-finality-seed` has no such votes, as a wallet created
/// on this computer has none. Regtest never waits
/// ([`Node::confirms_before_watch`]).
fn unconfirmed(awaits_confirmation: bool, never_signed: bool) -> bool {
    awaits_confirmation && !never_signed
}

/// A running finality signer, for one or more keys.
pub struct FinalitySigner {
    keys: Mutex<Vec<Key>>,
    signed: Mutex<u64>,
    stopped: AtomicBool,
}

impl FinalitySigner {
    /// Starts signing for each of `signers`' keys on `node`, on a thread of
    /// its own, until the node shuts down or [`FinalitySigner::stop`].
    /// A key given with `Some(marker)` (the operator's word that its seed
    /// never signed, and no marker yet) starts its first watch without
    /// waiting for the chain to be confirmed ([`unconfirmed`]),
    /// writing the marker first.
    pub fn start(
        node: &Arc<Node>,
        signers: Vec<(FileSigner, Option<PathBuf>)>,
    ) -> Arc<FinalitySigner> {
        let running = Arc::new(FinalitySigner {
            keys: Mutex::new(
                signers
                    .into_iter()
                    .map(|(signer, fresh)| Key {
                        signer,
                        watching: false,
                        said: None,
                        last_signed: None,
                        delay: None,
                        said_gate: None,
                        fresh,
                    })
                    .collect(),
            ),
            signed: Mutex::new(0),
            stopped: AtomicBool::new(false),
        });
        let (node, me) = (Arc::clone(node), Arc::clone(&running));
        let spawned = thread::Builder::new()
            .name("finality-signer".into())
            .spawn(move || {
                while !node.is_shutting_down() && !me.stopped.load(Ordering::SeqCst) {
                    // A panic is logged and the next look goes on (review
                    // L4): it can only cost votes, never sign a wrong one,
                    // since every vote is recorded before it is signed.
                    let looked =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.tick(&node)));
                    if looked.is_err() {
                        eprintln!("finality signer: a look failed; trying again");
                    }
                    thread::sleep(TICK);
                }
            });
        if let Err(e) = spawned {
            eprintln!("finality signer: NOT RUNNING: couldn't start its thread: {e}");
        }
        running
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// Votes signed and taken by the node's pool so far, all keys.
    pub fn signed(&self) -> u64 {
        *lock(&self.signed)
    }

    fn tick(&self, node: &Node) {
        let peers = node.peers();
        let connected = !peers.is_empty();
        let outbound = peers.iter().any(|p| !p.inbound && !p.client);
        let looked = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            let age = chain
                .entry(&tip)
                .map_or(u64::MAX, |e| unix_now().saturating_sub(e.header.time));
            chain
                .justified_epoch()
                .map(|justified| (chain.height(), age, justified))
        };
        let (height, tip_age, justified) = match looked {
            Ok(v) => v,
            Err(e) => {
                eprintln!("finality signer: {e}");
                return;
            }
        };
        if !may_sign(node.params.network, connected, outbound, tip_age) {
            return;
        }
        let epoch = height / node.params.ffg.checkpoint_interval;
        let mut keys = lock(&self.keys);
        for key in keys.iter_mut() {
            match self.tick_key(node, key, height, epoch, justified) {
                Ok(true) => *lock(&self.signed) += 1,
                Ok(false) => {}
                // Nothing was signed for this key; the next look tries
                // again.
                Err(e) => eprintln!(
                    "finality signer {}: {e}",
                    &hex::encode(key.signer.public_key())[..16]
                ),
            }
        }
    }

    /// One key's look: the watch, what the node saw it sign, and its duty.
    /// Whether a vote was signed and taken.
    fn tick_key(
        &self,
        node: &Node,
        key: &mut Key,
        height: u64,
        epoch: u64,
        justified: u64,
    ) -> Result<bool, String> {
        let public = key.signer.public_key();
        let name = hex::encode(public)[..16].to_string();
        // A record made now is a key with no past here, like a restored
        // wallet's: its floor comes from this node's chain, so off regtest
        // that chain is first confirmed (ADR 0079 #3; review M1), or an
        // eclipsing peer's branch could set a floor below votes the key
        // signed before: by peers in enough network groups, or by the
        // release's seeds and then the long watch (ADR 0120). The record
        // remembers it, so a restart during the long watch waits again.
        let unconfirmed = unconfirmed(key.signer.awaits_confirmation(), key.fresh.is_some());
        let long = key.signer.is_long_watch();
        match crate::first_watch::step(node, unconfirmed, key.watching, long) {
            Step::Wait(waiting) => {
                let text = crate::first_watch::log_text(waiting);
                if key.said_gate.as_deref() != Some(text.as_str()) {
                    println!("finality signer {name}: {text}");
                    key.said_gate = Some(text);
                }
                return Ok(false);
            }
            Step::StopLong => {
                eprintln!(
                    "finality signer {name}: long watch stopped: a peer shows a conflicting \
                     branch of the chain; it begins again once no peer does"
                );
                key.watching = false;
                key.said = None;
                return Ok(false);
            }
            Step::BeginUsual | Step::BeginLong if key.watching => {}
            begin @ (Step::BeginUsual | Step::BeginLong) => {
                // The word is spent before the watch can sign anything:
                // written first, so a crash after a vote can't leave the
                // seed unmarked. If it can't be written, this key waits as
                // any new record.
                if let Some(marker) = key.fresh.take() {
                    write_marker(&marker).map_err(|e| {
                        format!(
                            "writing {}: {e}; this key now waits for the chain to be confirmed",
                            marker.display()
                        )
                    })?;
                }
                if begin == Step::BeginLong {
                    key.signer
                        .begin_long_watch(epoch, justified)
                        .map_err(|e| e.to_string())?;
                    println!(
                        "finality signer {name}: {} seed servers confirm the chain (peers in \
                         {} network groups weren't found): first a long watch for this key \
                         signing elsewhere, at least {} epochs with a vote due",
                        crate::node::CONFIRMING_SEEDS,
                        crate::node::CONFIRMING_GROUPS,
                        keystead_wallet_core::wallet::LONG_WATCH_EPOCHS,
                    );
                } else {
                    key.signer
                        .begin_watch(epoch, justified)
                        .map_err(|e| e.to_string())?;
                }
                key.watching = true;
                key.said_gate = None;
            }
            Step::Go => {}
        }
        let seen = node.seen_votes(&public);
        if key.signer.observe(&seen).map_err(|e| e.to_string())? {
            eprintln!(
                "finality signer {name}: STOPPED: this finality key signed a vote somewhere \
                 else; no more votes from here (signing twice would burn its stakes)"
            );
        }
        let duty = node.finality_duty(&public).map_err(|e| e.to_string())?;
        if let Some(duty) = &duty {
            key.signer.note_duty(duty.data.target_epoch);
        }
        let now = key.signer.signing(epoch);
        if key.said != Some(now) {
            match now {
                Signing::Watching(until) => println!(
                    "finality signer {name}: watching for this key signing elsewhere, until epoch {until} at the soonest"
                ),
                Signing::On => println!("finality signer {name}: signing"),
                Signing::Stopped => {}
            }
            key.said = Some(now);
        }
        let Some(duty) = duty else {
            return Ok(false);
        };
        if key.signer.signing(epoch) != Signing::On {
            return Ok(false);
        }
        // The long watch ran in full: the chain counts as confirmed for
        // this record from now on (ADR 0120), saved before any vote.
        if key.signer.is_long_watch() && key.signer.awaits_confirmation() {
            key.signer.finish_long_watch().map_err(|e| e.to_string())?;
            println!("finality signer {name}: long watch over; later starts use the usual watch");
        }
        // The random wait after the slot, drawn once per target, never past
        // the epoch's last block: the vote is offered only while the tip is
        // in its target epoch.
        let interval = node.params.ffg.checkpoint_interval;
        let target = duty.data.target_epoch;
        let wait = match key.delay {
            Some((t, d)) if t == target => d,
            _ => {
                let d = signing_delay(interval);
                key.delay = Some((target, d));
                d
            }
        };
        let last = (target + 1).saturating_mul(interval).saturating_sub(1);
        if height < duty.data.slot_height.saturating_add(wait).min(last) {
            return Ok(false);
        }
        let Some(sig) = key
            .signer
            .sign(&duty.data, epoch)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let attestation = Attestation {
            committee: duty.committee,
            data: duty.data,
            bits: crate::attest::bits_for(duty.size, &[duty.position]),
            sig,
        };
        // A vote can lose a race with the next block, or be held already.
        if node.submit_attestation(attestation, None) != Ok(true) {
            return Ok(false);
        }
        if key.last_signed != Some(duty.data.target_epoch) {
            println!(
                "finality signer {name}: signed epoch {} (source {})",
                duty.data.target_epoch, duty.data.source_epoch
            );
            key.last_signed = Some(duty.data.target_epoch);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::{unconfirmed, used_marker};
    use std::path::Path;

    #[test]
    fn only_an_unconfirmed_record_waits_unless_never_signed() {
        // A new record (or one in its long watch) waits, by default.
        assert!(unconfirmed(true, false));
        // The operator's word that the seed never signed lifts it.
        assert!(!unconfirmed(true, true));
        // A confirmed record never waits.
        assert!(!unconfirmed(false, false));
    }

    #[test]
    fn a_written_marker_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let marker = used_marker(&dir.path().join("f1.seed"));
        assert!(!marker.exists());
        super::write_marker(&marker).unwrap();
        assert!(marker.exists());
        // A folder that isn't there fails, so the key waits instead.
        assert!(super::write_marker(&dir.path().join("no/f2.seed.used")).is_err());
    }

    #[test]
    fn the_marker_sits_beside_the_seed() {
        assert_eq!(
            used_marker(Path::new("/v/f1.seed")),
            Path::new("/v/f1.seed.used")
        );
    }
}
