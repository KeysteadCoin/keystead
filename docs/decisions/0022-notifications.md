# 0022 — Desktop notifications

Date: 2026-10-14 · Status: accepted and built (owner: "go with your recommendations"). Design: `docs/design/wallet-safety.md` Part 5, Notifications.

## Decisions

1. **Raised by the wallet itself, from Rust only.**
   - The background sync thread compares each sync with the last (`AppCore::check_events`) and raises desktop notifications through `tauri-plugin-notification` v2.
   - That plugin is the new dependency: the Tauri team's official plugin. Doing this per operating system ourselves would be far more than 50 lines.
   - The web page is given **no** notification permission, so nothing in the UI layer can send one.
   - There is no push server, so nobody else learns when the user gets paid.
2. **No amounts by default.**
   - Notifications can appear on a locked screen or while the screen is shared, so they say "You received a payment. Open Keystead to see it."
   - Showing amounts is an opt-in setting.
3. **What is notified:**
   - **Money received:** on by default. A payment is told once, when first seen, as "on its way" or "received".
   - **Mining and staking rewards:** off by default.
   - **Security, always on and impossible to switch off:**
     - a scheduled payment is ready;
     - safety settings are being made looser, and again when that takes effect (not if it is cancelled first);
     - sending is paused after the safety record was reset.
4. **Each event once.**
   - Within a session, a watcher remembers what was told.
   - Across sessions, `wallet.db` keeps the newest transaction time already told (`notices_seen_until`). It is not a security record.
   - At unlock, what arrived while the wallet was closed is summed up in one notice, and history from before that is never re-told.
   - A pending loosening or a pause still in force is told again in each new session, on purpose.
5. **In-app list.**
   - A Notifications button in the top bar shows the unread count. Opening the list marks everything read.
   - The list lives in memory and is cleared when the wallet locks.
   - It shows the design's statement: "Keystead never sends a notification asking for your recovery words or password."
6. **Settings → Notifications:** switches for money received, rewards and amounts. Security is shown as always on. The choices are stored in the plain `preferences.json`.

## Known limits

- **Only while unlocked:** notifications appear only while the wallet is unlocked, because that is when it syncs. A locked wallet cannot read its encrypted safety record.
- **Windows dev builds:** toast notifications from an uninstalled build may appear under another app's name or not at all. Installed, signed builds use the app's own identity.
- **Detection window:** detection looks at the newest 200 history entries.

## Effect on existing data

None on chain data. One new `wallet.db` meta key, `notices_seen_until`. Preferences gain three fields that default sensibly when missing.
