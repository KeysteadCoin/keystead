# 0025 — Family recovery screens: paper pieces written by Rust

Date: 2026-10-14 · Status: accepted and built (owner: "go with your recommendations"). Builds on ADR 0024 (the SLIP-39 core). Design: `docs/design/wallet-safety.md` Part 3.

## Exceptions to "secrets never cross into the UI" (owner-approved)

1. **Pieces go from Rust straight to files.**
   - Rust opens the folder picker itself (`tauri-plugin-dialog`, the one new dependency) and writes one printable page per person.
   - Only file paths come back to the UI. The words are never shown on screen and never cross IPC.
2. **Typed pieces go into Rust only**, on the practice and recover screens. This is the same direction and rules as typing recovery words on restore.
3. **Rebuilt words are shown once.** When recovering with your people, the rebuilt recovery words are shown once to write down, under the existing backup-screen exception. They then go to the normal restore step.

## Decisions

- **Testnet only** until the external audit (ADR 0024). On mainnet the screens are hidden, and every app-core call refuses.
- **The printed page** is self-contained HTML:
  - large type, the piece's words numbered, and plain instructions;
  - "any N together", "never type these into a website", and "only give it back to the person who gave it to you";
  - no scripts, links or remote resources, enforced by a Content-Security-Policy of `default-src 'none'`;
  - the holder's name HTML-escaped.
  HTML rather than PDF avoids another dependency.
- **File names** keep letters, digits, spaces, `-` and `_` only, so a name can never become a path.
- **Writing the pages:**
  - Pages are created with `create_new`, so existing files are never overwritten.
  - If any page fails, those already written are removed: nothing is left half done.
- **The password is required to make pieces.** Pieces are as powerful as the recovery words. The UI clears the password field afterwards.
- **The record** (split, names, "given" ticks, files still on disk) is kept in the **encrypted** safety file (ADR 0016 #37), because the names are personal. No piece is ever stored.
- **"Delete the files"** removes only the pages this app wrote, and says that deleting is not a secure wipe on most disks.
- **Practice recovery** compares the rebuilt phrase with this wallet through its first receive key, so no password is needed. Nothing is kept or moved.
- **The honest limits are shown before making pieces and when making new ones:**
  - "Any N of your people, acting together, can take everything, with no warning."
  - "Making new pieces does not cancel old ones."
  - The wallet warns while any piece hasn't been ticked as given out.
- **Slow work runs off the UI thread** (Tauri async commands with `spawn_blocking`): making pieces stretches the password, and combining stretches the pieces.
- **Typed pieces** use one box per piece, not one box per word as in the plan. Each word is checked as you type against the public SLIP-39 list, and a misspelt word is named by its number. Up to 5 pieces can be entered.
- **Never locked in:** `tools/family-recovery/recover.py` rebuilds the recovery words from pieces using only Trezor's `shamir-mnemonic` 0.3.0 and the standard `mnemonic` 0.21.
  - It is tested against Keystead-made pieces (`tests/vectors/slip39/keystead_family.json`), which a Rust test also pins.
  - It reads pieces from the keyboard, so they don't end up in shell history.

## Independent review (all findings fixed)

No piece crosses IPC outbound, and the page, file names, mainnet gate and dialog threading were confirmed sound. Fixed:
- **Make new pieces keeps old pages tracked:** pages from an earlier set that are still on disk stay listed, so "Delete the files" still finds them. Old pieces keep working, which the screen says.
- **Complete rollback:** a page that fails mid-write is removed, as are all pages if the record can't be saved. No page is left behind with no record.
- **Folder warning:** "Choose a folder only you can open, ideally a USB stick you unplug afterwards. Avoid folders that sync to the internet (such as OneDrive, Dropbox or iCloud) and folders other people use." Together, the pages are the whole secret.
- **Shown once means once:** "Back" from the password step after "Recover with my people" leaves restore instead of putting the rebuilt words in the word boxes. Practice clears the typed pieces after the check.
- **Memory:** the page is built in one pre-sized buffer that is wiped when dropped.
- **Hostile input:**
  - At most 5 typed pieces of at most 1,000 bytes are accepted from the UI before any work.
  - Names may not contain invisible or direction-changing characters.
  - Folder paths must be valid Unicode, so a path can always be found again.
  - "Delete the files" deletes only files that still start like a Keystead page.
- **Responsiveness:** the password is stretched before taking the wallet lock, so the rest of the app isn't held up. Errors from a crashed background task show a plain message without internal details.
- **New tests:** rollback mid-run, old pages kept tracked, replaced files left alone, hidden characters in names, the piece cap, every command refused on mainnet, and the Back path.

**Still manual:** running `recover.py` against the fixture needs Python, which the Rust/Node test suite does not have. It was run by hand. The Rust side of the same fixture is pinned by `family_fixture_still_rebuilds`.

## Not in this slice

- Delivery over encrypted chat (phase 7) and holder-side storage of pieces.
- Mainnet, which needs the external audit.

## Effect on existing data

None on chain data. The safety file gains an optional `family` field, and older files read as having none.
