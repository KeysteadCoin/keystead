# 0013 — Wallet safety, recovery and everyday UX

Date: 2026-10-14 · Status: Parts 1, 2, 5 and 6 (UX) accepted by the owner (`WALLET_SAFETY.md`, marked CONFIRMED). **Part 3 (family recovery) and Part 4 (inheritance) remain proposals**, and so does the KSTD public payment message. Full design: `docs/design/wallet-safety.md`.

## Decisions

1. **Safety rules live in `wallet-core`**, the same in both modes.
2. **Setup.** Password, recovery phrase, a backup check that must pass before receiving, then preferences. Restore accepts 12 or 24 words.
3. **Spending safety:**
   - a daily limit across all coins;
   - a 24-hour wait on large sends to new addresses, stored as an encrypted intent and signed only when the wait ends;
   - looser settings take 24 hours and need the password; stricter ones apply at once;
   - warnings about address poisoning and money requests from people who aren't contacts.
4. **Honesty.** None of this protects against someone holding the recovery words, and the UI says so.
5. **Everyday UX:**
   - Home shows two lines: in the wallet, and in the market and pools.
   - An Activity list with filters.
   - Notifications are generated on the device; no push server.
   - Chat payments always open the normal send review.
   - One place for taxes and reports, built locally.
6. **Payment messages:**
   - Private messages go over end-to-end chat, to contacts only.
   - "Note for me" stays local.
   - Public messages are Advanced-only, on chains that support them.
   - Received text is rendered as plain text, with control and bidirectional-override characters stripped.
7. **Signed messages and payment links** use each chain's existing standard. KSTD gets a domain-tagged format in the spec. A link never skips the send review.

## Review findings recorded with the decision

- **Differences from what is built (ADR 0005):**
  - New wallets use 24 words, not 12.
  - The backup check is typed. Multiple choice is guessed 1 time in 27.
  - Both questions are part of Open Decision #14.
- **Storage.**
  - New sensitive state (intents, notes, limits, timers) must not go in `wallet.db`, which holds no secrets.
  - Limit and timer state needs tamper protection.
- **Secrets crossing into the UI.** Printed recovery pieces and the Advanced key export are further exceptions to "secrets never cross the IPC boundary". Each must be recorded the way ADR 0005 records the phrase.
- **Family recovery:**
  - Re-splitting does **not** revoke old pieces; the design doc is corrected.
  - Pieces made from BIP39 entropy look empty in Trezor tooling.
  - Recovery requests look like phishing, so holders confirm out of band.
- **Inheritance on KSTD needs a new spend condition** (Open Decision #13). A KSTD-native relative lock has no 45-day limit.

## Still open

- Open Decision #14, plus #13 for the KSTD time lock and the data output.
- Parts 3 and 4 need sign-off as designs.
  - Family recovery is key handling and gets an independent review.
  - Inheritance needs a consensus change.

## Effect on existing code and chain data

None yet. Moving new wallets to 12 words, or changing the backup check, would affect only wallets created afterwards.
