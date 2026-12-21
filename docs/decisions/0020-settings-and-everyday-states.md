# 0020 — Settings screen and everyday states (phase 2, slice 3)

Date: 2026-10-14 · Status: built; the choices below were the owner-approved plan ("go with your recommendations"). Design: `docs/design/wallet-safety.md` Parts 1, 2 and 5. Builds on ADR 0016 and ADR 0019.

## Choices

1. **Safety presets are in KSTD** until the market gives a price (ADR 0016 #35).
   - Sending limit: 100 / **1,000** / 5,000 KSTD in any 24 hours, or no limit.
   - Large payment: 250 / **500** / 1,000 KSTD, or never wait.
   - A value that is not a preset is still shown and kept.
   - Stricter applies at once. Looser needs the password and takes 24 hours, as in ADR 0019, and the screen offers to cancel a pending loosening.
2. **"Stuck" means no new block for 30 minutes** (30 block intervals) while the node has peers. **"Offline" means no peers.**
   - While offline or stuck, the app refuses to prepare or confirm a payment, schedule one, send a scheduled one, or prepare or confirm a stake or unstake. It gives a plain reason and says the money is safe. A payment refused at confirm stays prepared, so it can still be cancelled.
   - Each of those first syncs the wallet with the node, and refuses while the wallet is still catching up, so nothing is built from stale coins.
   - The stuck message also suggests checking the computer's clock, since a clock running more than 30 minutes fast looks the same.
   - Regtest has no peers and makes blocks only on request, so it is never offline or stuck.
   - The check lives in `app-core`, not `wallet-core`, because it depends on the embedded node. A light wallet (later) will need its own equivalent.
3. **Recovery-phrase check-up** (Settings → Security).
   - The password unlocks the phrase in Rust. The user types 3 requested words, which Rust compares. The words are never shown.
   - Only the date of a pass is kept, in `wallet.db`, never which words were asked. Creating a wallet (after the backup check) and restoring one also record it.
   - The unlocked phrase stays in memory only during the check-up. It is wiped when the check-up passes or is cancelled, when Settings is left, and when the wallet locks.
   - A wrong answer can be retried. That gives nothing beyond what the password already gives, since the password decrypts the phrase.
   - **IPC:** the words the user types cross from the UI into Rust, the same way as on the backup-check screen. The check-up is a new screen where that happens, so it extends the recovery-phrase exception (ADR 0005; `docs/design/engineering-rules.md`, Security) from create, backup and restore to this check-up. Nothing crosses from Rust to the UI. The UI clears the typed words after a pass or a cancel.
4. **High contrast** is a display preference (`preferences.json`), offered during setup and in Settings, as the design asks.
5. **Settings replaces the top bar's text-size control.** The Advanced switch stays in the top bar for quick access.
6. **A safety record the wallet cannot read** shows a banner. This is the slice 1 review's deferred item.

## Testing note

Regtest is never offline or stuck, so the refusal paths are tested through the pure `connection_state` function and the UI banners, not end to end. A multi-node testnet test can cover them later.

## Not in this slice

- Desktop notifications. They need a Tauri plugin (a new dependency), so they get their own slice.
- Fiat amounts, taxes, chat, market and pools lines.

## Effect on existing data

None on chain data. Existing wallets have no check-up date until their next check-up.
