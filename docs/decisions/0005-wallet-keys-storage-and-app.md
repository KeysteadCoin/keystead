# 0005 — Wallet: keys, storage, chain access, and the desktop app

Date: 2026-10-13 · Status: accepted (owner chose React, "both the full node and light wallet", project on E:, and a "price not available yet" placeholder)

## Decisions

### Keys
1. **Recovery phrase: 24 words, BIP-39 English, no passphrase.** 12-word phrases are accepted when restoring. Crate: `bip39`. *Revised by ADR 0016: new wallets will get 12 words; restore still accepts both.*
2. **Key derivation: BIP-32 / BIP-44**, path `m/44'/coin'/0'/chain/index`, chain 0 for receiving and 1 for change. Crate: `bip32`.
3. ⚠ **Coin type.** Testnet and regtest use 1 (the SLIP-44 test value). Mainnet uses `0x4B535444` ("KSTD" in ASCII) as a placeholder. Keystead has no registered SLIP-44 number; one must be registered and set **before launch**, because changing it later changes every user's addresses.
4. **Lookahead of 20 addresses per chain.** A restored wallet finds its money unless more than 20 addresses in a row were handed out and never paid.
5. **A receive address is reused until it is paid**, then the wallet moves to the next one.

### Storage
6. **`wallet.json`** holds the phrase's entropy encrypted with XChaCha20-Poly1305 under an Argon2id key (64 MiB, 3 passes; settings stored in the file and authenticated). A wrong password and a damaged file are indistinguishable. Crates: `argon2`, `chacha20poly1305`.
7. **`wallet.db`** (SQLite) holds addresses, coins and history. It contains no secrets and can be rebuilt from the phrase and the chain.
8. **Password minimum: 8 characters.** There is no password reset; the recovery phrase is the reset.

### Chain access
9. **One interface, two backends.** The wallet asks a `ChainSource` only for headers, block filters, matching blocks, and broadcast. It verifies each filter against the header's `filter_root` and downloads every matching block, whoever the source is.
   - Built now: the **embedded full node** backend.
   - Not built yet: the **light backend** (several untrusted servers). It also needs proof-of-work header verification in the wallet, filter and header messages over P2P, and headers-first sync in the node.
10. **Fee: 2 base units per byte** (twice the relay minimum), fixed for now. Change under 1,000 units is added to the fee instead of creating an output.
11. **Unconfirmed payments** mark their coins as spent immediately; the expected change is shown as part of the balance.

### App
12. **Tauri 2 + React + TypeScript**, built with Vite, tested with Vitest and Testing Library.
13. **Logic lives in its own crate, `apps/wallet/app-core`**, free of UI types, with its own tests. The Tauri crate in `apps/wallet/src-tauri` holds only one-line command pass-throughs, so the logic can be tested without compiling Tauri.
14. **The recovery phrase is the one secret that crosses into the interface**, because the user has to read it to write it down and type it to restore. This is a necessary exception to "seeds never cross the IPC boundary". It is limited to the create, backup and restore screens; the phrase is dropped from memory once the backup quiz is passed. Private keys and the password-derived key never cross.
15. **Backup check: three random words** must be re-entered before the wallet will show a receive address. Restoring from a phrase counts as confirmed.
16. **Fiat values: every amount has a fiat slot that reads "price not available yet"** until the market provides a price.
17. **Development builds run on regtest** unless `KEYSTEAD_NETWORK` says otherwise. On regtest, Advanced mode has a "Create 10 test blocks" button; it is refused on other networks.

## Not done in phase 2

- QR **scanning** for address entry (the receive side shows a QR code). Needs camera access.
- Advanced mode's fee control, coin control, raw transaction view, RPC console, logs and peer list. Advanced currently shows sync details, confirmations and transaction ids.
- Abandoning a payment that never confirms.
- A way to view the recovery phrase again after the backup is confirmed.
- Restricting wallet file permissions on Windows.
- Code signing and installers.

## Effect on existing chain data

None. No consensus rule changed.
