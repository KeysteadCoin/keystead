# ADR 0122: The wallet's local history encrypted at rest (SQLCipher and sealed files)

**Status:** decided (owner, 2026-11-28), built and reviewed 2026-11-28 (key handling, separate review). A mainnet release gate, now done. Wallet storage only: no wire or consensus change.

## Why

The wallet's local history files were plain on disk: KSTD's `wallet.db` (addresses, coins and history; SQLite), Bitcoin's `btc.db` and Litecoin's `ltc.db` (BDK's SQLite store: public descriptors and transactions), `sol_history.json`, and Monero's scan state. None holds a spending key, and all can be rebuilt from the recovery phrase and the chains, but anyone with the wallet folder could read which payments are this wallet's and change what History lists. Monero's scan state is the most sensitive of them: it keeps each output's amount and mask and, for outputs a payment chose decoys for, which ring member is real. Only `wallet.json`, `safety.json` and `swaps.sealed` were encrypted.

Options considered: (a) encrypt them all together under one key from the at-rest key, SQLCipher for the SQLite stores and the `sealed.rs` format for the JSON files; (b) seal each file under its own seed-derived key, as `safety.json` is; (c) leave them plain and say so in the docs.

## Decision (owner, 2026-11-28): option (a)

1. **SQLCipher over the SQLite stores:** `wallet.db`, and BDK's `btc.db` and `ltc.db` (checked first: BDK's store opens under SQLCipher). Each is keyed with a raw 32-byte key, so SQLCipher's own passphrase KDF is skipped.
2. **`sealed.rs` for the JSON stores:** `sol_history.json` and the XMR scan state are sealed whole (XChaCha20-Poly1305, an atomic replace), not moved into SQLite. Later JSON histories (`eth_history.json`) follow the same rule.
3. **One key source.** Every key comes from one at-rest root with its own HKDF label (`keystead/at-rest/v1`, HKDF-SHA256), and each file's key is expanded from that root with its own label and the network. Both the SQLCipher stores and the sealed files derive from the same keystore secret: one secret to protect, not two. As built, the root is derived from the unlocked wallet's recovery seed, as `safety.json` and `swaps.sealed` are, so a password change re-keys nothing. History is readable only while the wallet is unlocked, which is already when it is shown.
4. **Migration on the first unlock.** A wallet from before this change has plain files. Until its wallet file says its history is sealed (**keystore format 3**, the mark), a plain store is encrypted where it lies: copied into a new encrypted file, checked against the original table by table, then put in its place. Once the wallet file is format 3, a plain store is never taken as history; it is set aside.
5. **One change, one review.** The separate review (key handling) covers the sealed files as well as the SQLCipher stores.

## Versions and supply chain

- **rusqlite 0.43** everywhere, so **SQLCipher 4.20 on SQLite 3.54.1** (RUSTSEC-2026-0459 clear). Only one SQLite can be linked, so BDK's `bdk_chain` is patched to take rusqlite 0.43 (`third_party/bdk_chain`, recorded in `third_party/README.md`).
- **`sqlcipher-src`** (the SQLCipher amalgamation crate, pinned `=420.0.0`) was checked against the upstream signed `v4.20.0` tag: the tag's signature is good, and the amalgamation built from it is byte-identical to the crate's, so the source is reproducible from upstream (`third_party/README.md`).
- SQLCipher's crypto is OpenSSL built from source. **Windows builds need a native Perl** (`OPENSSL_SRC_PERL`). Release builds with OpenSSL built in were checked reproducible (`docs/testing/reproducible-builds.md`).
- The `at-rest` feature of `keystead-wallet-core` turns SQLCipher on; the wallet app always enables it. The node, pool and exchange binaries built on their own don't.

## Known limits

- Someone who can write to the folder and holds an older copy of this wallet's own files can put them back; freshness is not checked here. The rollback pins in the OS keychain catch it where it matters (safety settings, floors, the format), and older history stores only lack what a rescan brings back.
- What a store held in plain before migration may remain in freed disk sectors, shadow copies and backups, and a store set aside as damaged stays beside it unencrypted until the user deletes it.
- A plain store is migrated with `trusted_schema` off and refused if it holds a trigger or view, so nothing a planted file defines runs.

## Follow-up (not a gate)

Drop `third_party/bdk_chain` and its `[patch]` lines (workspace and fuzz) once a `bdk_chain` release takes rusqlite 0.40 or later.

## Where

`crates/wallet-core/src/at_rest.rs` (keys, SQLCipher, migration), `crates/wallet-core/src/sealed.rs`, `crates/wallet-core/src/keystore.rs` (format 3), `crates/wallet-core/src/wallet.rs`, `crates/btc/src/wallet.rs` (BDK's store keyed before use), `apps/wallet/app-core` (the JSON histories and the XMR scan state).
