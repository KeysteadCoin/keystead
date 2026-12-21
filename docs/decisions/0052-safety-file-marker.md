# 0052 — A safety-file marker the database can't forge

Date: 2026-10-20 · Status: built, independently reviewed, findings fixed. Owner: "go ahead, leave v1 wallets and no pause on restore". Closes the reset-protection limit in ADR 0051 and the same gap in the 24-hour send pause (ADR 0019). Design: `docs/design/wallet-safety.md` Part 2.

## The gap

`safety.json` holds the sending limit, its running total, waits, scheduled sends, ended plans and inheritances, encrypted under a key from the recovery phrase. If it disappears from a wallet that had one, sending pauses for 24 hours and every plan counts as ended, so deleting it never loosens anything at once.

Until now, "a wallet that had one" was a flag in `wallet.db`, which holds no secrets and can be rebuilt. Someone talked into deleting both files got a wallet that looked new: no pause, and the safety record's protection of ended plans was gone.

## Decision

1. **The marker is the wallet file's format version.** `wallet.json` format 2 promises that a safety file has been beside it since it was written. The version is now part of the authenticated data (`keystead-keystore-v{version}|network|kdf settings`), so editing a format-2 file back to format 1 makes decryption fail, as editing the network or KDF settings already did. No separate field: the version already carries the promise, and one fewer field means one fewer thing to get wrong.
   - Why inside `wallet.json`: a separate marker file could be deleted along with `safety.json`. The wallet file can't be deleted without losing the wallet, and its header is sealed by the password.
   - No new cryptography: the same XChaCha20-Poly1305 and Argon2id, with the version added to the associated data.
2. **New and restored wallets write format 2 and their safety file at once**, in `Wallet::init`, rather than on first use, so the promise holds from the start. A crash between writing `wallet.json` and `safety.json` leaves a new, empty wallet that pauses sending for a day: harmless.
3. **`load_safety` treats a missing or damaged safety file as a reset when the wallet file is format 2**, or when the database flag says there was one. The flag is still set (at creation too), as a second check and for format-1 files.
4. **Format-1 wallets are left as they are** (owner's choice). They open, and keep relying on the database flag. Only regtest and testnet wallets exist; every wallet created or restored from now on is format 2. Rewriting an existing key file was the one risky step this avoids.
5. **A restore without a usable safety file starts unpaused** (owner's choice). Whoever has the recovery words can use any wallet, so a pause after a restore would protect little and would make an honest restore after a broken computer wait a day. A safety file of the same wallet already in the folder is kept, settings and any pause included.

## Not covered (known limits)

- **An old copy of the whole folder.** An old `wallet.json` with its old `safety.json` opens with the old settings (say, a looser limit, or a plan not yet recorded as ended there). Stopping that needs state kept off the device. An ended plan's end note is on chain, so a rescan still finds it.
- **A lone old format-1 `wallet.json` of the same wallet** (a backup from before, still opened by a password the user knows) put in place of the current one, with the database and safety file deleted, opens unmarked and unpaused. Close to the case above, but only the wallet file is old.
- **Format-1 wallets** keep the old gap until they are restored from their words.
- **Someone with the recovery words** can restore anywhere; none of the safety rules stop them (wallet-safety.md).
- **That includes the user being coached.** A scammer can say "delete the wallet folder and restore with your words". The restore starts unpaused with default settings: a stricter limit, a pending wait and any ended plan not yet seen on chain are gone (end notes on chain come back on rescan). This was weighed when choosing no pause on restore (decision 5); the app's warnings about anyone asking for the recovery words are the defence here.

## Implementation

- `keystore.rs`: `FORMAT_VERSION = 2`, versions 1 and 2 accepted, later ones refused; `associated_data(version, …)`; `keystore::open` returns `Unlocked { phrase, safety_marked }` (`unlock` still returns the phrase).
- `wallet.rs`: `Wallet::safety_marked`, set from the file at open and `true` on create and restore; `init` writes the safety file and the database flag; `load_safety` checks the marker first.

## Tests

- keystore: a new file is marked; relabelled as format 1 it no longer opens; format 3 is refused; a format-1 file still opens, unmarked. The format-1 file is sealed with the old associated data spelled out in the test, not built by the new code.
- wallet-core: a new wallet writes its safety file at once, and a restore over the same folder keeps it. A format-1 wallet relies on its database flag: no flag, defaults; flag and no file, a pause; both gone, defaults (the known limit).
- node (`spending_safety_is_enforced_before_signing`): deleting `safety.json` and `wallet.db` together still pauses sending. Checked to fail without the marker.
- An independent review found nothing significant; its six low findings (ADR wording and limits, pinning the format-1 bytes, tests for the format-1 path and for create and restore) were all taken.

## Effect on existing data

None on chain. Existing format-1 wallet files open unchanged. Wallets created by this version can't be opened by older builds (they refuse format 2), which only matters on the development networks.

## Amendment (ADR 0086, 2026-10-25)

After a detected rollback, each setting takes the stricter of the restored copy's value and the default (the lower limit, the longer wait, on rather than off), plus the 24-hour pause, instead of the defaults alone. Not built yet.
