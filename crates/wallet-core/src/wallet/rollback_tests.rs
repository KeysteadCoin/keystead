//! ADR 0086 #17: the wallet folder put back as a whole, against the pin
//! outside it ([`crate::rollback`]).

use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::rollback::{MemoryPins, PinStore, Pinned, Protection, WalletPins};

const PASSWORD: &str = "a password";

fn fast() -> KdfParams {
    KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    }
}

fn keychain() -> Arc<MemoryPins> {
    Arc::new(MemoryPins::new(Protection::Keychain))
}

fn store(pins: &Arc<MemoryPins>) -> Arc<dyn PinStore> {
    pins.clone()
}

/// Every file in `from`, copied over `to` (emptied first): the whole folder
/// put back as it was.
fn put_back(from: &Path, to: &Path) {
    std::fs::remove_dir_all(to).unwrap();
    copy_dir(from, to);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Tighter settings, a finality vote and a swap counter: what a rollback
/// would want to undo.
fn advance(wallet: &mut Wallet) {
    let tight = SafetySettings {
        daily_limit: Some(Amount::from_units(5)),
        large_send: Some(Amount::from_units(2)),
    };
    wallet.change_safety(tight, None).unwrap();
    let mut state = wallet.safety_state().unwrap();
    state.raise_finality_mark(40, 39);
    state.raise_swap_next(6);
    wallet.save_safety(&state).unwrap();
}

fn wallet_pins(pins: &Arc<MemoryPins>, phrase: &RecoveryPhrase) -> WalletPins {
    WalletPins::new(store(pins), phrase.seed().as_ref(), "regtest").unwrap()
}

fn pinned(pins: &Arc<MemoryPins>, phrase: &RecoveryPhrase) -> crate::rollback::Pin {
    let p = wallet_pins(pins, phrase);
    match p.read().unwrap() {
        Pinned::Valid(pin) => pin,
        other => panic!("no valid pin: {other:?}"),
    }
}

#[test]
fn the_first_run_pins_the_wallet_on_this_keychain() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (wallet, phrase) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert_eq!(wallet.pin_protection(), Some(Protection::Keychain));
    assert!(!wallet.pin_trouble());
    let pin = pinned(&pins, &phrase);
    let state = wallet.safety.load().unwrap().unwrap();
    let folder = state.folder().expect("a folder ID once pinned");
    assert_eq!(pin.generation(folder), Some(state.generation()));
    assert_eq!(state.pinned_on(), Some(pin.install.as_str()));
    // Opened again: nothing found, nothing paused.
    drop(wallet);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert_eq!(wallet.safety_state().unwrap().paused_until, None);
}

/// The attack 6.1 documented: the whole folder put back from an older copy.
/// The folder's own pin goes back with it; the keychain's doesn't.
#[test]
fn a_whole_folder_put_back_is_a_reset_with_the_floors_kept() {
    let dir = tempfile::tempdir().unwrap();
    let saved = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    drop(wallet);
    copy_dir(dir.path(), saved.path());

    let mut wallet =
        Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    advance(&mut wallet);
    drop(wallet);

    put_back(saved.path(), dir.path());
    // Without the pin outside the folder, the old copy is taken as it is.
    {
        let blind = Wallet::open(dir.path(), Network::Regtest, PASSWORD).unwrap();
        assert_eq!(blind.safety_state().unwrap().paused_until, None);
        assert_eq!(blind.safety_state().unwrap().finality_mark(), None);
    }
    put_back(saved.path(), dir.path());

    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
    let state = wallet.safety_state().unwrap();
    assert!(
        state.paused_until.is_some(),
        "the old copy was taken as it was"
    );
    // Never below what this computer pinned: no contradicting finality
    // vote, no swap counter used twice.
    let mark = state.finality_mark().unwrap();
    assert_eq!((mark.target, mark.source), (40, 39));
    assert!(state.swap_next() >= 7);
    // The reset stands: opened again, it is not found again, and the pause
    // is still there.
    drop(wallet);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert!(wallet.safety_state().unwrap().paused_until.is_some());
}

/// A restore from the recovery phrase is never a rollback, on a new
/// computer or this one, and takes the pin's floors.
#[test]
fn a_restore_from_the_phrase_is_taken_and_keeps_the_floors() {
    let first = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, phrase) = Wallet::create_pinned(
        first.path(),
        Network::Regtest,
        PASSWORD,
        fast(),
        store(&pins),
    )
    .unwrap();
    advance(&mut wallet);
    let pin = pinned(&pins, &phrase);
    drop(wallet);

    // This computer, a new folder: the pin is ahead of a fresh file.
    let again = tempfile::tempdir().unwrap();
    let restored = Wallet::restore_pinned(
        again.path(),
        Network::Regtest,
        &phrase,
        PASSWORD,
        fast(),
        store(&pins),
    )
    .unwrap();
    assert_eq!(restored.rolled_back(), None);
    let state = restored.safety_state().unwrap();
    assert_eq!(state.paused_until, None, "a restore isn't paused");
    let mark = state.finality_mark().unwrap();
    assert_eq!((mark.target, mark.source), (40, 39));
    assert!(state.swap_next() >= 7);
    // A folder of its own in the pin, beside the first one's.
    let pinned_now = pinned(&pins, &phrase);
    let folder = restored
        .safety
        .load()
        .unwrap()
        .unwrap()
        .folder()
        .unwrap()
        .to_string();
    assert_eq!(pinned_now.generation(&folder), Some(state.generation()));
    assert_eq!(pinned_now.generations.len(), pin.generations.len() + 1);
    drop(restored);
    // And it opens as itself afterwards.
    let reopened =
        Wallet::open_pinned(again.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(reopened.rolled_back(), None);

    // Another computer: no pin at all.
    let elsewhere = tempfile::tempdir().unwrap();
    let other = keychain();
    let restored = Wallet::restore_pinned(
        elsewhere.path(),
        Network::Regtest,
        &phrase,
        PASSWORD,
        fast(),
        store(&other),
    )
    .unwrap();
    assert_eq!(restored.rolled_back(), None);
    assert_eq!(restored.safety_state().unwrap().paused_until, None);
    assert!(matches!(
        wallet_pins(&other, &phrase).read().unwrap(),
        Pinned::Valid(_)
    ));
}

/// A folder brought from another computer (its keychain never held this
/// wallet) is taken, and pinned here.
#[test]
fn a_folder_from_another_computer_is_taken_and_pinned_here() {
    let dir = tempfile::tempdir().unwrap();
    let there = keychain();
    let (mut wallet, phrase) = Wallet::create_pinned(
        dir.path(),
        Network::Regtest,
        PASSWORD,
        fast(),
        store(&there),
    )
    .unwrap();
    advance(&mut wallet);
    drop(wallet);
    let here = keychain();
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&here)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert_eq!(wallet.safety_state().unwrap().paused_until, None);
    let pin = pinned(&here, &phrase);
    assert_eq!(
        wallet.safety.load().unwrap().unwrap().pinned_on(),
        Some(pin.install.as_str())
    );
}

/// The pin deleted from the very keychain the folder says it was pinned on:
/// read as a rollback, not as a first run.
#[test]
fn a_pin_deleted_from_this_keychain_is_a_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, phrase) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    advance(&mut wallet);
    let account = wallet_pins(&pins, &phrase).account().to_string();
    drop(wallet);
    pins.remove(&account);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::PinMissing));
    assert!(wallet.safety_state().unwrap().paused_until.is_some());
    // A garbled pin reads the same way.
    drop(wallet);
    pins.put_raw(&account, "garbage");
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::PinMissing));
}

/// No keychain: the wallet opens on its folder's own pin, and says the
/// protection isn't there this session. A keychain that stops taking
/// writes mid-session never stops a save.
#[test]
fn without_a_keychain_the_wallet_still_opens_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    pins.set_unavailable(true);
    let (wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    assert!(wallet.pin_trouble());
    assert_eq!(wallet.pin_protection(), None);
    drop(wallet);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert!(wallet.pin_trouble());

    // Available at the open, then failing: the change is still saved.
    pins.set_unavailable(false);
    drop(wallet);
    let mut wallet =
        Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert!(!wallet.pin_trouble());
    pins.set_unavailable(true);
    advance(&mut wallet);
    assert!(wallet.pin_trouble());
    assert!(wallet.safety_state().unwrap().finality_mark().is_some());
}

/// A stale writer can't lower the pin: the floors only rise.
#[test]
fn the_pin_only_rises() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, phrase) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    advance(&mut wallet);
    let high = pinned(&pins, &phrase);
    // An old state of this folder saved again (a second process holding
    // it, say).
    let folder = wallet
        .safety
        .load()
        .unwrap()
        .unwrap()
        .folder()
        .unwrap()
        .to_string();
    let mut old = SafetyState::default();
    old.set_folder(&folder);
    old.set_generation(1);
    wallet.raise_rollback_pin(&old);
    let now = pinned(&pins, &phrase);
    assert_eq!(now.generations, high.generations);
    assert_eq!(now.finality, high.finality);
    assert_eq!(now.swap_next, high.swap_next);
}

/// 6.1's format 3 is pinned: a wallet file from before its history was
/// encrypted, put back, is sealed again before any store opens.
#[cfg(feature = "at-rest")]
#[test]
fn a_wallet_file_put_back_from_before_sealing_is_sealed_again() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (wallet, phrase) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    assert!(wallet.history_sealed());
    assert!(pinned(&pins, &phrase).sealed);
    drop(wallet);
    let keystore_path = dir.path().join(KEYSTORE_FILE);
    keystore::rewrite_as_format(&keystore_path, PASSWORD, Network::Regtest, 2);
    // The pin says sealed: the file is sealed again before the database
    // opens, and the folder counts as gone back.
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert!(wallet.history_sealed());
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
    drop(wallet);
    let unlocked = keystore::open(&keystore_path, PASSWORD, Network::Regtest).unwrap();
    assert!(unlocked.history_sealed, "format 3 on disk again");
}

/// A wallet from before this change (never pinned anywhere) opens as
/// before, unpaused, and is pinned on its first unlock, its sealed flag
/// with it. (6.1's migration of plain stores, through the app, is tested in
/// app-core with pins in place.)
#[test]
fn a_wallet_from_before_pins_opens_and_is_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, phrase) =
        Wallet::create(dir.path(), Network::Regtest, PASSWORD, fast()).unwrap();
    advance(&mut wallet);
    let sealed = wallet.history_sealed();
    drop(wallet);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    let state = wallet.safety_state().unwrap();
    assert_eq!(state.paused_until, None);
    let pin = pinned(&pins, &phrase);
    assert_eq!(pin.sealed, sealed);
    assert_eq!(pin.finality, state.finality_mark());
    assert_eq!(state.pinned_on(), Some(pin.install.as_str()));
}

/// The whole folder from before 6.1 (format-2 wallet file, plain database)
/// put back where the pin says the history was encrypted: refused, with
/// nothing changed on disk (review M2). A restore from the words still
/// works.
#[cfg(feature = "at-rest")]
#[test]
fn a_whole_folder_from_before_encryption_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (wallet, phrase) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    let keys = wallet.at_rest().clone();
    drop(wallet);
    // As 0.1.8 left it: the database plain, the wallet file format 2.
    let db = dir.path().join(DB_FILE);
    let plain = dir.path().join("plain.db");
    crate::at_rest::decrypt_for_tests(&keys, &db, &plain);
    std::fs::rename(&plain, &db).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("{DB_FILE}{suffix}")));
    }
    let keystore_path = dir.path().join(KEYSTORE_FILE);
    keystore::rewrite_as_format(&keystore_path, PASSWORD, Network::Regtest, 2);
    let before = std::fs::read(&keystore_path).unwrap();

    let refused = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins));
    assert!(matches!(
        refused,
        Err(WalletError::RolledBackBeforeEncryption)
    ));
    assert_eq!(
        std::fs::read(&keystore_path).unwrap(),
        before,
        "nothing changed"
    );
    assert!(crate::at_rest::is_plain_sqlite(&db).unwrap());

    let again = tempfile::tempdir().unwrap();
    let restored = Wallet::restore_pinned(
        again.path(),
        Network::Regtest,
        &phrase,
        PASSWORD,
        fast(),
        store(&pins),
    )
    .unwrap();
    assert_eq!(restored.rolled_back(), None);
}

/// Two folders of one wallet on one computer (a restore kept beside the
/// original): each keeps its own generation, so switching between them
/// resets neither (review M3). The floors stay shared.
#[test]
fn two_folders_of_one_wallet_dont_reset_each_other() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, phrase) =
        Wallet::create_pinned(a.path(), Network::Regtest, PASSWORD, fast(), store(&pins)).unwrap();
    let other = Wallet::restore_pinned(
        b.path(),
        Network::Regtest,
        &phrase,
        PASSWORD,
        fast(),
        store(&pins),
    )
    .unwrap();
    drop(other);
    for _ in 0..3 {
        advance(&mut wallet);
    }
    drop(wallet);
    for _ in 0..2 {
        for dir in [&b, &a] {
            let w =
                Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
            assert_eq!(w.rolled_back(), None);
            assert_eq!(w.safety_state().unwrap().paused_until, None);
            // B takes A's finality floor.
            assert_eq!(
                w.safety_state().unwrap().finality_mark().unwrap().target,
                40
            );
        }
    }
}

/// The same wallet's safety file from another computer, dropped into this
/// folder with a higher generation: not taken as it is, but treated as a
/// reset with sending paused (review M4).
#[test]
fn a_safety_file_from_another_computer_dropped_in_is_a_reset() {
    let here_dir = tempfile::tempdir().unwrap();
    let there_dir = tempfile::tempdir().unwrap();
    let here = keychain();
    let there = keychain();
    let (mut wallet, phrase) = Wallet::create_pinned(
        here_dir.path(),
        Network::Regtest,
        PASSWORD,
        fast(),
        store(&here),
    )
    .unwrap();
    // Tight here.
    advance(&mut wallet);
    drop(wallet);
    // Loose there, and saved many times.
    let mut elsewhere = Wallet::restore_pinned(
        there_dir.path(),
        Network::Regtest,
        &phrase,
        PASSWORD,
        fast(),
        store(&there),
    )
    .unwrap();
    for _ in 0..10 {
        let state = elsewhere.safety_state().unwrap();
        elsewhere.save_safety(&state).unwrap();
    }
    let _ = &mut elsewhere;
    drop(elsewhere);
    std::fs::copy(
        there_dir.path().join("safety.json"),
        here_dir.path().join("safety.json"),
    )
    .unwrap();
    let wallet =
        Wallet::open_pinned(here_dir.path(), Network::Regtest, PASSWORD, store(&here)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
    let state = wallet.safety_state().unwrap();
    assert!(state.paused_until.is_some());
    // The reset's settings (as for any reset, pentest F-18): the defaults,
    // or the dropped-in copy's where stricter, never looser than those. The
    // tighter ones here went with the file it replaced.
    assert_eq!(state.settings, SafetyState::after_reset().settings);
}

/// A folder put back without its safety file, under a valid pin: a
/// rollback, and the floors are kept (review L5).
#[test]
fn a_folder_put_back_without_its_safety_file_is_a_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    advance(&mut wallet);
    drop(wallet);
    std::fs::remove_file(dir.path().join("safety.json")).unwrap();
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
    let state = wallet.safety_state().unwrap();
    assert!(state.paused_until.is_some());
    assert_eq!(state.finality_mark().unwrap().target, 40);
}

/// A copy taken just before the last save: one generation behind is enough.
#[test]
fn one_generation_behind_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let saved = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    advance(&mut wallet);
    drop(wallet);
    copy_dir(dir.path(), saved.path());
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    let state = wallet.safety_state().unwrap();
    wallet.save_safety(&state).unwrap();
    drop(wallet);
    put_back(saved.path(), dir.path());
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
}

/// A crash after the safety file was saved and before the keychain took
/// the pin: the file is ahead of the pin, which is taken as it is.
#[test]
fn a_crash_before_the_keychain_write_is_not_a_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    // The keychain misses the last save (as a crash between the two would).
    pins.set_unavailable(true);
    advance(&mut wallet);
    drop(wallet);
    pins.set_unavailable(false);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert_eq!(wallet.safety_state().unwrap().paused_until, None);
}

/// After the store fails once in a session, it isn't called again: a hung
/// keychain would otherwise stall every save by its timeout (review M1).
#[test]
fn a_failed_store_is_not_called_again_that_session() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (mut wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    pins.set_unavailable(true);
    advance(&mut wallet);
    assert!(wallet.pin_trouble());
    let calls = pins.calls();
    for _ in 0..5 {
        let state = wallet.safety_state().unwrap();
        wallet.save_safety(&state).unwrap();
    }
    // Sealing the history is pinned too (a build with encryption).
    #[cfg(feature = "at-rest")]
    wallet.mark_history_sealed(PASSWORD).unwrap();
    assert_eq!(pins.calls(), calls, "no more calls after the failure");
}

/// Re-review N1: a reset (here after the safety file was deleted) keeps
/// this folder's ID, so a copy of the folder from before it, put back
/// later, is still caught.
#[test]
fn a_copy_from_before_a_reset_is_still_caught() {
    for how in ["deleted", "dropped in"] {
        let dir = tempfile::tempdir().unwrap();
        let saved = tempfile::tempdir().unwrap();
        let there_dir = tempfile::tempdir().unwrap();
        let pins = keychain();
        let (wallet, phrase) =
            Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
                .unwrap();
        drop(wallet);
        copy_dir(dir.path(), saved.path());
        // The reset: the safety file deleted, or another computer's put in.
        let file = dir.path().join("safety.json");
        if how == "deleted" {
            std::fs::remove_file(&file).unwrap();
        } else {
            let elsewhere = Wallet::restore_pinned(
                there_dir.path(),
                Network::Regtest,
                &phrase,
                PASSWORD,
                fast(),
                store(&keychain()),
            )
            .unwrap();
            drop(elsewhere);
            std::fs::copy(there_dir.path().join("safety.json"), &file).unwrap();
        }
        let mut wallet =
            Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
        assert_eq!(wallet.rolled_back(), Some(Rollback::Older), "{how}");
        advance(&mut wallet);
        drop(wallet);
        put_back(saved.path(), dir.path());
        let wallet =
            Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
        assert_eq!(
            wallet.rolled_back(),
            Some(Rollback::Older),
            "{how}: copy taken"
        );
        let state = wallet.safety_state().unwrap();
        assert_eq!(state.finality_mark().unwrap().target, 40, "{how}");
    }
}

/// Re-review N2: the keychain's first write for a folder fails (a timeout,
/// a crash): the file isn't marked as pinned here, so the next unlock,
/// with the keychain answering, isn't taken for a deleted pin.
#[test]
fn a_failed_first_keychain_write_is_not_a_deleted_pin() {
    let dir = tempfile::tempdir().unwrap();
    let pins = keychain();
    // This keychain already has its install ID (another wallet made it).
    WalletPins::new(store(&pins), &[9; 64], "regtest").unwrap();
    pins.set_read_only(true);
    let (wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    assert!(wallet.pin_trouble());
    assert_eq!(wallet.safety.load().unwrap().unwrap().pinned_on(), None);
    drop(wallet);
    pins.set_read_only(false);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), None);
    assert_eq!(wallet.safety_state().unwrap().paused_until, None);
    // Now pinned, and marked so.
    let install = WalletPins::new(store(&pins), &[9; 64], "regtest")
        .unwrap()
        .install()
        .to_string();
    assert_eq!(
        wallet.safety.load().unwrap().unwrap().pinned_on(),
        Some(install.as_str())
    );
}

/// Re-review N3: a computer that switches between its keychain and the
/// fallback folder (Linux without the Secret Service now and then) isn't
/// taken for another computer at each switch.
#[test]
fn switching_between_this_computers_two_stores_is_not_a_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let keychain_store = keychain();
    let fallback = Arc::new(MemoryPins::new(Protection::Fallback));
    let (wallet, phrase) = Wallet::create_pinned(
        dir.path(),
        Network::Regtest,
        PASSWORD,
        fast(),
        store(&keychain_store),
    )
    .unwrap();
    drop(wallet);
    let k = wallet_pins(&keychain_store, &phrase).install().to_string();
    // The app tells each store the other's install ID.
    fallback.set_other_local_installs(vec![k.clone()]);
    for _ in 0..2 {
        let w = Wallet::open_pinned(
            dir.path(),
            Network::Regtest,
            PASSWORD,
            fallback.clone() as Arc<dyn PinStore>,
        )
        .unwrap();
        assert_eq!(w.rolled_back(), None);
        let p = WalletPins::new(fallback.clone(), phrase.seed().as_ref(), "regtest")
            .unwrap()
            .install()
            .to_string();
        keychain_store.set_other_local_installs(vec![p]);
        drop(w);
        let w = Wallet::open_pinned(
            dir.path(),
            Network::Regtest,
            PASSWORD,
            store(&keychain_store),
        )
        .unwrap();
        assert_eq!(w.rolled_back(), None);
        assert_eq!(w.safety_state().unwrap().paused_until, None);
    }
}

/// Third review N-a: the database and the safety file both deleted, then a
/// copy of the folder from before put back. The folder found its ID again
/// by its path, so the copy is still caught.
#[test]
fn a_folder_that_lost_its_database_too_keeps_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let saved = tempfile::tempdir().unwrap();
    let pins = keychain();
    let (wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&pins))
            .unwrap();
    let id = wallet.db_folder().unwrap().unwrap();
    drop(wallet);
    copy_dir(dir.path(), saved.path());
    std::fs::remove_file(dir.path().join("safety.json")).unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("{DB_FILE}{suffix}")));
    }
    let mut wallet =
        Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older));
    assert_eq!(
        wallet.db_folder().unwrap().as_deref(),
        Some(id.as_str()),
        "same ID"
    );
    advance(&mut wallet);
    drop(wallet);
    put_back(saved.path(), dir.path());
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&pins)).unwrap();
    assert_eq!(wallet.rolled_back(), Some(Rollback::Older), "copy taken");
}

/// Block 2 A3-1, option (a): the network-group check passed on this
/// computer is remembered across sessions; the same folder on another
/// computer, or a wallet without a keychain, has to pass it again.
#[test]
fn the_group_check_is_remembered_on_this_computer_only() {
    let dir = tempfile::tempdir().unwrap();
    let here = keychain();
    let (wallet, _) =
        Wallet::create_pinned(dir.path(), Network::Regtest, PASSWORD, fast(), store(&here))
            .unwrap();
    assert!(!wallet.groups_confirmed_here());
    wallet.mark_groups_confirmed_here();
    assert!(wallet.groups_confirmed_here());
    drop(wallet);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&here)).unwrap();
    assert!(wallet.groups_confirmed_here());
    drop(wallet);
    let elsewhere = keychain();
    let wallet =
        Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&elsewhere)).unwrap();
    assert!(!wallet.groups_confirmed_here());
    drop(wallet);
    let none = keychain();
    none.set_unavailable(true);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&none)).unwrap();
    assert!(!wallet.groups_confirmed_here());
    wallet.mark_groups_confirmed_here();
    drop(wallet);
    none.set_unavailable(false);
    let wallet = Wallet::open_pinned(dir.path(), Network::Regtest, PASSWORD, store(&none)).unwrap();
    assert!(!wallet.groups_confirmed_here());
}
