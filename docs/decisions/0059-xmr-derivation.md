# 0059 — Monero keys from the recovery phrase

Date: 2026-10-21 · Status: **decided, not built** (owner, 2026-10-21: "Cake/Exodus method, not Ledger's. Users must be able to restore XMR from the 12 words in a free app if Keystead is gone. Confirm Exodus with a published vector"; the export "on screen only, same exception and flow as the recovery phrase … a file only if encrypted"; the restore-height rules agreed). Independently reviewed 2026-10-21 (the derivation re-derived with separate libraries; findings applied, listed under "Review"). **The owner's condition "confirm Exodus with a published vector" is not met: Exodus has published none** (under "Vectors"). The owner kept Cake's scheme, pinned to Cake's code and tests. **Exodus is not named in user-facing text**; "unconfirmed" is recorded here only. Published as `docs/spec/xmr-derivation.md`. Settles the XMR-derivation part of Open Decision #15 (multi-asset details), as ADR 0011 (decision 4) and ADR 0016 (decision 10) require before any XMR code. Design: `docs/design/multi-asset-wallet.md` ("Monero specifics"). Vectors: `tests/vectors/xmr_derivation.py` and `.json`.

## Decision

1. **The Cake Wallet BIP-39 derivation** (Cake's "BIP-39" Monero seeds, `cw_monero/lib/bip39_seed.dart`, which Cake added so that Exodus's XMR users could move over). From the user's one BIP-39 phrase, with no passphrase (ADR 0005):
   1. `seed = PBKDF2-HMAC-SHA512(NFKD(words), "mnemonic", 2048 rounds)`, 64 bytes. This is the seed `wallet-core` already derives (`phrase.rs`).
   2. `k` = the BIP-32 **secp256k1** private key at **`m/44'/128'/0'/0/0`**: 32 bytes, big-endian as BIP-32 serialises it. Coin type 128 is Monero's in SLIP-44.
   3. **Private spend key** `b = sc_reduce32(k)`: those 32 bytes read as a little-endian integer and reduced mod `l`. **No hash.**
   4. **Private view key** `a = sc_reduce32(Keccak-256(b))`. This is Monero's own rule (`account_base::generate`), the same in every wallet.
   5. Public keys `B = bG`, `A = aG` on ed25519. The primary address is Monero's standard encoding of `(B, A)`.
   - **Keccak-256 is the original Keccak** (padding byte `0x01`), as Monero's `cn_fast_hash` uses. It is **not** NIST SHA3-256 (`0x06`); the two give different keys.
   - **`sc_reduce32`:** read the 32 bytes as a little-endian integer and reduce it mod `l = 2^252 + 27742317777372353535851937790883648493`. Output is 32 bytes, little-endian. In Rust this is `curve25519_dalek::Scalar::from_bytes_mod_order`.
   - Ledger's app hashes `k` before the reduction. Leaving that hash out is the whole difference between the two schemes (see Why).
2. **One account: BIP-44 account `0'`.** Keystead never derives XMR at another BIP-44 account. A second account here would be a whole separate Monero wallet, which nothing in the app needs.
3. **The same keys on every Monero network.** Mainnet, stagenet and testnet differ only in the address prefix (18, 24, 53; subaddresses 42, 36, 63), as in every Monero wallet. A Keystead regtest or testnet wallet uses Monero stagenet. It does not use the KSTD rule that test networks get their own coin type (`hd.rs`): Monero has no such rule, and following it would break restore on Ledger.
4. **Subaddresses are Monero's own `(major, minor)` scheme**, computed from the view key by the library, so any Monero wallet finds them:
   - **Major 0** is the user's one XMR account in Simple mode. Every receive gets the next unused **minor ≥ 1** (multi-asset-wallet.md: never reuse). The primary address `(0, 0)` is not offered for receiving in Simple mode; it is shown in the export and in Advanced mode.
   - **Merge-mining payouts** go to a subaddress in major 0, if the payout path accepts one (Open).
   - **Advanced mode** may create further majors ("Monero accounts", as in the Monero GUI). They restore anywhere too.
   - **Stay inside other wallets' lookahead, with margin.** Monero's `wallet2` looks ahead 50 majors and 200 minors by default, counted from the highest index it has seen used, and its boundary is easy to miss by one.
     - Keystead never hands out a minor more than **150** past the highest one that has received funds, and never more than **40** majors.
     - **At the cap,** it reuses the oldest unpaid subaddress rather than issuing a new one. Unpaid requests in Simple mode use up the gap otherwise.
     - A test checks the rule against the library's own lookahead, or `monero-wallet-rpc`.
     - Outside the lookahead, another wallet restoring from the same keys wouldn't see the funds without manual settings.
5. **A creation height is stored for every wallet, so scanning doesn't start from 2014.**
   - **New wallet.** At creation, estimate the Monero height from the clock, the way `wallet2::get_approximate_blockchain_height` does: a release-pinned `(height, timestamp)` plus 120 s per block, minus one week (5,040 blocks) of margin.
     - **A fast clock must never skip funds.** A clock a year ahead would put the estimate about 260,000 blocks past the real tip, and every payment before the chain reached it would be missed. So the estimate is only provisional:
       - at the first sync it is clamped to `min(estimate, daemon tip − 5,040)`;
       - it is never above the release anchor plus the elapsed time the clock can't plausibly exceed;
       - **the clamped value is what's stored.**
     - A slow clock only costs scan time.
     - The height goes in `wallet.db` (it is not a secret), and also into the encrypted safety record, so a deleted database isn't a reason to rescan from the start.
     - A test uses a clock skewed a year either way.
   - **Restore from words.** The app can't tell whether a phrase was ever used elsewhere, and a phrase used for XMR in Cake Wallet ("BIP-39") holds the **same** XMR keys by design. So it asks first: "Have you used these words in another wallet, such as Cake Wallet?"
     - **Yes or not sure:** search everything, from genesis. It's slow, and it says so.
     - **No:** ask "About when did you make this wallet?" (month and year). The default is the first Keystead release that could hold XMR (pinned in the release).
     - **Afterwards:** the scan-from date is always shown, with a one-tap "Search earlier" in Settings.
   - **Polyseed is not used.** Polyseed embeds a birthday, but it is its own 150-bit secret with its own key derivation. It cannot carry a key derived from our BIP-39 phrase, so using it would mean a second phrase, which breaks "one phrase for everything".
6. **The private view key never leaves the device and never crosses Tauri IPC.**
   - It is derived from the phrase in `wallet-core` (Rust) at unlock, held in a zeroizing type, and wiped on lock. In v1 it is never written to disk; it is rederived at each unlock, so scanning runs only while the wallet is unlocked.
   - Scanning is local: the wallet fetches blocks from a remote or the user's own `monerod` and tests outputs itself. Keystead never uses a light-wallet server (the MyMonero/LWS type) that needs the view key.
   - The UI gets only results: balances, subaddresses, transactions and scan progress.
   - The private spend key is derived only to sign or compute key images, then wiped.
7. **Keystead never implements Monero cryptography itself:** point arithmetic, `hash_to_ec`, key derivations, key images, subaddress keys, CLSAG or later ring/membership proofs, Bulletproofs(+), output scanning, the 25-word encoding and Monero base58.
   - **The one approved exception** (owner sign-off of this ADR) is composing steps 3 and 4: `from_bytes_mod_order` on `k` for `b`, then an audited Keccak-256 and `from_bytes_mod_order` for `a` (unless the library derives `a` itself).
   - **A second approved step** (owner, 2026-10-30; ADR 0098, "XMR stage 1"): the account's public spend key `B = b·G` is computed with curve25519-dalek's `EdwardsPoint::mul_base` and handed to monero-oxide through its public `CompressedPoint`, since monero-oxide's own scalar-to-point helpers are outside its supported API.
   - **A third approved step** (owner, 2026-10-30, for XMR stage 2: monero-oxide 0.2.0 has no public key-image function): a received output's key image `KI = (b + key_offset)·Hp(P)`, with `Hp` monero-oxide's public `Point::biased_hash` and the multiplication curve25519-dalek's, so no arithmetic of our own. Before it is computed, `(b + key_offset)·G` must equal the output's key `P`; it is pinned by Monero's own `generate_key_image` vectors (`tests/crypto/tests.txt`) and reviewed separately. Replaced by a library function once monero-oxide publishes one.
   - Steps 1 and 2 use the existing BIP-39 and BIP-32 crates.
   - Nothing else Monero-specific is written in our code.
8. **Never exported:** the raw secp256k1 key `k`, and any public key on the path at or above `m/44'/128'/0'`. The last two levels are not hardened, so an exported account public key plus `k` would give away the account's private key.

## Why

**Nobody shares one standard.** Checked in each project's source on 2026-10-21:

| Wallet | Path and curve | Spend key | Source |
|---|---|---|---|
| **Ledger** (app-monero) | `m/44'/128'/acct'/0/0`, BIP-32 secp256k1 | `sc_reduce32(keccak(k))` | `src/monero_init.c`, `monero_init_private_key` |
| **Coinomi** (its BIP-39 export tool) | `m/44'/128'/acct'/0/i`, BIP-32 secp256k1 | `sc_reduce32(keccak(k))`, the same as Ledger | `coinomi.github.io/tools/bip39`, the "XMR - Monero" branch |
| **Cake Wallet** "BIP-39" seeds, and Exodus | `m/44'/128'/acct'/0/0`, BIP-32 secp256k1 | `sc_reduce32(k)`, no hash | `cw_monero/lib/bip39_seed.dart`, `getLegacySeedFromBip39` |
| **Trezor** | `m/44'/128'/acct'`, SLIP-10 **ed25519**, hardened only | `sc_reduce32(k)` | `core/src/apps/monero/misc.py` (`get_creds`), `xmr/monero.py` (`generate_monero_keys`), `__init__.py` (`CURVE = "ed25519"`, `PATTERN_SEP5`) |
| **Edge** | none: a separate random Monero seed per wallet | n/a | `edge-currency-monero` `src/MoneroTools.ts`, `createPrivateKey` |
| **Polyseed** (Feather, Cake) | none: its own 16-word secret with a birthday | PBKDF2 of the polyseed secret | polyseed spec |
| **Monero itself** | none: the 25 words *are* the spend key | the words decoded, then reduced | `account_base::generate` |

All of them agree on the view key (`sc_reduce32(keccak(b))`) and everything after it.

**Why Cake's scheme (the owner's choice):** if Keystead is gone, a user with only their 12 or 24 words must be able to get their XMR back **in a free app**.
- With this scheme, they install **Cake Wallet** (free, open source, desktop and mobile), choose Monero, restore with a "BIP-39" seed, type the words and get their XMR. **Exodus** (free) derives the same keys for its former XMR users.
- With Ledger's scheme, the same user would need a Ledger device, Coinomi, or Coinomi's offline page to get the 25 words first.
- It reuses what `wallet-core` already has: the `bip39` and `bip32` (secp256k1) crates.
- **What it gives up:** restoring the words on a Ledger device shows *different* XMR. The 25-word export (below) still restores on every wallet, a Ledger one included.
- **It isn't a published standard either.** Cake offers it as a restore option since v4.26 (its docs still list Polyseed as the default for new Monero wallets), and its "BIP-39" restore exists for Exodus's former XMR users, so it is unlikely to change. If Cake ever dropped it, the 25-word export and Keystead itself (open source) still restore the keys.

**Trezor is rejected:** no software wallet found implements it from the words (only Trezor devices do), and it needs a new curve path.

**Safety of the reduction:** `k` is uniform over about `2^256` values and `l ≈ 2^252`, so reducing mod `l` biases `b` by about `2^-125`, which is negligible. Both Ledger's and Cake's schemes rely on it. Without the hash, `b` is `k` reduced, but `k` is never used for anything else (it is secp256k1 key material at Monero's own hardened coin type), and §8 forbids exporting it.

## Export and restore

Advanced mode, "Export Monero keys". **Shown on screen only, with the same exception and the same flow as the recovery phrase** (ADR 0005 decision 14; owner, 2026-10-21):
- **Re-authentication first:** the wallet password, as for showing the recovery phrase.
- **No clipboard:** the words and keys can't be copied, and the app never puts them there.
- **Screenshots blocked where the platform allows** (Windows display affinity, macOS content protection), with a plain note where it can't.
- **Shown only while held open,** and cleared from the UI when the screen closes or the app is locked.
- The spend key crossing IPC for display is the same approved exception as the recovery phrase's, and no wider: no other screen or command gets it.

**A file only if encrypted:** an optional "Save encrypted" writes the same contents sealed under a password the user chooses (Argon2id plus ChaCha20-Poly1305, as for other secrets at rest). Rust opens the save dialog itself, and the UI's Tauri `fs` permissions never cover the chosen path. A plaintext file is never written. The app warns about cloud-synced folders (on Windows, Documents is often synced to OneDrive).

**The view-only export is the default choice.** The full export needs the password again and a plain warning.

The full export holds:
- **the 25-word Monero seed** (English, Monero's `electrum-words` with its checksum word) of `b`. Any Monero wallet restores from it: GUI, CLI, Feather, Cake, Monerujo;
- **the restore height**, since every one of those asks for it;
- **the private spend key and the private view key** (64 hex characters each), for "restore from keys";
- **the primary address**, and the network;
- a **view-only export** (address, view key and restore height only), for a watch-only wallet elsewhere. The view key goes only into a file the user asked for; it never goes to a server.
- **A plain warning:** the 25 words, like the spend key, can spend everything; the recovery phrase also covers every other coin.

**Restoring Keystead XMR elsewhere:**
- from the 25 words or the keys: any Monero wallet;
- **from the 12 words: Cake Wallet** (choose a "BIP-39" Monero restore), free; on mobile and macOS as of October 2026 (see "Vectors");
- **from the 12 or 24 words: Keystead's own offline recovery tool**, shipped with every release (see "Recovery tool");
- not a Ledger device, Coinomi or Trezor from the words (they derive different keys). From the 25-word export, any of them works.

**Restoring into Keystead:** the BIP-39 phrase only. Importing a 25-word seed or keys as an extra XMR account is a possible later feature; it would be a second secret, outside the one phrase, so it is not in v1.

## Recovery tool (plan; owner, 2026-10-21)

A small, offline, open-source tool shipped with every release, so a user can get their XMR without Keystead: the 12 or 24 words in, the 25-word Monero seed and the primary address out.

- **Form:** a single Rust command-line binary, `kstd-xmr-recover`, in `tools/xmr-recovery/` with its own README. It's built reproducibly with the release and signed like it. The same binary runs on Windows, macOS and Linux.
  - Rust rather than Python, so it can use the same audited crates as the wallet, and a user doesn't need to install anything.
- **Offline and local:** no network code at all (no networking crate in its dependency tree, checked by `cargo tree` in CI). The README says to run it on a computer you trust, ideally offline.
- **Input:** the words are read from the keyboard with echo off, never from arguments, so they don't reach shell history. Nothing is written to disk.
- **Output** on screen:
  - the 25-word Monero seed;
  - the primary address;
  - the restore advice: a date before the first XMR payment, or genesis if unsure.

  The private keys only appear with an explicit `--show-keys`.
- **Audited libraries only:**
  - `bip39` and `bip32` (as `wallet-core` uses);
  - RustCrypto `sha3::Keccak256`;
  - `curve25519-dalek` for the reduction and public keys;
  - `monero-oxide`'s `monero-seed` for the 25 words and `monero-wallet` for the address, pinned to audited versions (the same check as under Libraries).

  No Monero cryptography of its own, apart from the composition in Decision §7.
- **Tests:** it reproduces the whole `tests/vectors/xmr_derivation.json` (this scheme's rows) in CI, and refuses a phrase whose BIP-39 checksum fails.
- **Before merge:** a separate reviewer checks four things: key handling (zeroization, no logging, echo off), the dependency tree (no network, pinned versions), the vectors, and the README's instructions.
- **When:** with the XMR wallet work (roadmap phase 8). It must ship in the same release that first holds XMR.

## Libraries

- **Seed and path:** `bip39` 2 and `bip32` 0.5 with `secp256k1`, already in the workspace.
- **Keccak-256:** whatever the Monero library exposes, or RustCrypto `sha3::Keccak256` (the Keccak type, not `Sha3_256`). ETH support needs the same function.
- **Scalars:** `curve25519-dalek` 4, used only through `Scalar::from_bytes_mod_order`. Quarkslab audited the dalek crates in 2019, before version 4; check what has been reviewed since.
- **Everything Monero:** `monero-oxide`, Serai's libraries (`monero-wallet` for keys, addresses, subaddresses, scanning, transaction building and signing; `monero-seed` for the 25 words). The Monero community funded an audit of `monero-serai` and `monero-wallet` (CCS, completed October 2024), and Immunefi ran a bug bounty from September 2025 until it was paused in monero-oxide's 0.2.0 release commit (July 2026; ADR 0098). **Before adopting, check:**
  - which crate versions the audit covered, and that the release we pin is one of them or only differs by reviewed changes;
  - FCMP++ support (below).
- **Fallback:** Monero's own `wallet2` through FFI (`monero_c`, as Cake does). It is heavier and C++, but it is the reference implementation.
- **Not used:** `monero` (monero-rs). It is fine for types and addresses but has no scanning or signing, and no audit was found.

## Vectors

`tests/vectors/xmr_derivation.py` is a separate implementation using the standard library only (Python 3.8+). It contains its own textbook Keccak-f[1600], ed25519 arithmetic, BIP-32 and Monero encodings, for checking only and never for real keys. If `pycryptodome` is installed (pin a current release; 3.20.0 has no wheel for current Python), every Keccak call is also checked against `Crypto.Hash.keccak`. If it isn't, the cross-check is skipped and the script reports that; the output is identical either way. Run `python -I tests/vectors/xmr_derivation.py > tests/vectors/xmr_derivation.json`.

**Before writing anything, the script checks itself against published vectors and stops on any mismatch:**
- **Ledger** `app-monero` `tests/test_crypto.py`, for `abandon … about` (the device seed in `tests/conftest.py`): spend key `3b094ca7…`, view key `0f3fe25d…`, both public keys and the stagenet address `5A8FgbMk…`. This pins the shared steps (BIP-32, Keccak, the reduction, keys and addresses); the rejected Ledger scheme is kept in the JSON for comparison.
- **Trezor** `tests/device_tests/monero/test_getaddress.py` and `test_getwatchkey.py`: addresses and view keys for accounts 0 to 2 of `MNEMONIC12`.
- **Cake** `cw_monero/test/bip39_seed_test.dart`: four 25-word seeds. **This is our scheme**, checked against Cake's own tests.
- **Monero** `tests/functional_tests/wallet.py`: from a spend key, the view key, public keys, the 25 words, the address and subaddresses `(0,1)`, `(1,0)`, `(1,1)`, `(1,2)` and `(2,0)`.
- Also the known answers for Keccak-256, BIP-32 vector 1 and SLIP-10 ed25519 vector 1.

**Outputs, for `abandon … about` (12 words) and `abandon … art` (24 words, entropy all zero):** the BIP-39 seed, `k`, the private and public spend and view keys, the primary address on mainnet, stagenet and testnet, subaddresses `(0,1)`, `(0,2)` and `(1,0)` on mainnet and stagenet, and the 25-word seed. Both phrases are also given under the Ledger and Trezor schemes, so a wrong scheme fails by name.

**Exodus (checked 2026-10-21, independent research): no Exodus-published vector exists.**
- Exodus's Monero code is private (`@exodus/monero-lib` isn't on npm). Its public `hydra` repository has Monero fixtures only for Trezor-held XMR, with no phrase.
- **The evidence for "Exodus = Cake":**
  - Exodus's own support article tells mobile users to restore their 12 words in Cake with "BIP39 (12 words)";
  - Cake added the scheme as "Exodus style bip39" (PR #2131, April 2025). Its test vectors are Cake's own, not Exodus's.
- **The doubts:**
  - nothing from Exodus pins the path or account;
  - Exodus's desktop instructions use the 25-word export instead;
  - a Cake forum thread advised an Exodus user to use the 25 words, unresolved.
- **The only real confirmation** would be restoring an old Exodus wallet that held XMR and comparing the address.
- Cake's four vectors and our `abandon` vectors were reproduced again with separate libraries (`pycryptodome`, `ecdsa`, PyNaCl), which confirms the scheme matches **Cake's** code, not Exodus's.

**Restoring in Cake, as of 2026-10-21:**
- **The option exists:** Cake's current restore list still has "BIP39 (12 words)", with the path hard-coded to account 0.
- **24 words:** the code accepts them, but the form switches to BIP-39 only at 12 words, so a 24-word restore in Cake is unverified. New Keystead wallets use 12 words (ADR 0016).
- **Desktop builds are thinning:** Windows last shipped in v5.9.0 (February 2026), Linux in v6.4.5 (September 2026), and v6.5.0 ships only Android and macOS. In practice the free restore path is Cake on mobile or macOS.
- **No second free app** restores this scheme from the words (Unstoppable's "Cake-style" converter wasn't run). The 25-word export remains the universal route.

**Not cross-checked:** the 24-word vector has no published counterpart. It rests on the same code that reproduces everything above. The Rust tests must match the whole JSON.

## Open

- **Merge-mining to a subaddress.** Check that P2Pool and Monero's `get_block_template` accept a subaddress as the payout. If not, merge-mining pays the primary address, and multi-asset-wallet.md's "fresh subaddress" changes for that one case.
- **FCMP++ and Carrot.** Monero's planned upgrade adds a new address scheme. Our keys are a legacy (25-word-compatible) key set, which the published plans say remains supported. Re-check when it activates, and confirm `monero-oxide` supports it. Any move to new-scheme keys would be its own ADR, and would break "restore from the words in Cake" unless Cake follows.
- **Scanning while locked.** Keeping an encrypted copy of the view key so scanning can run before unlock is not in v1, and would be its own decision.
- **Release-pinned values:** the `(height, timestamp)` anchor for height estimates, and the "first XMR-capable release" default restore date.

## Review (independent reviewer, 2026-10-21)

*The review covered the Ledger-scheme draft. The owner then chose Cake/Exodus; the reviewer had already re-derived the Cake-scheme spend key independently, and the findings below apply to either scheme.*

**Verified:**
- the JSON re-runs byte for byte;
- an independent re-derivation with `pycryptodome` 4.1.0, `ecdsa` 0.19.1 and `pynacl` 1.6.2 (libsodium) reproduces, for `abandon … about`:
  - the spend and view keys and both public keys;
  - the stagenet and mainnet addresses and subaddress `(0,1)`;
  - the Cake-scheme spend key;
- Ledger's `monero_init.c` and `test_crypto.py`, Cake's `bip39_seed.dart`, Trezor's and Monero's tests all say what the ADR cites;
- the address prefixes, separation from other coins' keys, the modulo bias, the view-key handling, the library plan and the Python script's role as a test oracle.

**Findings applied:**
- **High:** a fast clock could make a new wallet skip funds. The height is now clamped against the daemon tip, and the clamped value stored (§5).
- **Medium:**
  - the default restore date could hide XMR already received on a Ledger or Coinomi phrase; the app now asks about other wallets first, and always shows the scan-from date (§5);
  - the export file: a Rust-owned save dialog, no UI read access, a cloud-folder warning, view-only by default (Export and restore);
  - the lookahead now keeps a margin (150 minors, 40 majors), with defined behaviour at the cap (§4);
  - the Cake default claim corrected, and the Ledger-maintenance risk added (Why).
- **Low:**
  - the Keccak-and-reduce composition is named as the one approved exception (§7);
  - `k` and the account public key are never exported (§8);
  - the Coinomi `/0/i` caveat;
  - restoring on a Ledger loads the whole phrase;
  - the `pycryptodome` pin.

## Sources

- Ledger: `github.com/LedgerHQ/app-monero` (branch `develop`): `src/monero_init.c` (`monero_init_private_key`), `src/monero_api.h` (`monero_keccak_F` = `CX_KECCAK`), `tests/conftest.py`, `tests/test_crypto.py`.
- Trezor: `github.com/trezor/trezor-firmware` (branch `main`): `core/src/apps/monero/__init__.py`, `misc.py`, `xmr/monero.py`; `core/embed/upymod/modtrezorcrypto/modtrezorcrypto-monero.h` (`decodeint_into` → `expand256_modm`, which reduces mod `l`); `crypto/monero/xmr.c` (`xmr_fast_hash` = `HASHER_SHA3K`, Keccak); `core/src/apps/common/paths.py` (`PATTERN_SEP5`); `tests/common.py` (`MNEMONIC12`); `tests/device_tests/monero/`.
- Cake Wallet: `github.com/cake-tech/cake_wallet` `cw_monero/lib/bip39_seed.dart`, `cw_monero/test/bip39_seed_test.dart`. Exodus's own move of XMR users to Cake's "BIP-39" restore: `exodus.com/support/en/articles/10862085-monero-xmr-sunset` and `docs.cakewallet.com/tutorials/exodus`.
- Coinomi: `coinomi.github.io/tools/bip39/` (the XMR branch: `ethUtil.sha3` = Keccak-256, then `sc_reduce32`); `coinomi.freshdesk.com/support/solutions/articles/29000039549`. The Coinomi app's own path for its first XMR account was not checked.
- Edge: `github.com/EdgeApp/edge-currency-monero` `src/MoneroTools.ts`.
- Monero: `github.com/monero-project/monero` `src/mnemonics/english.h` (commit `341771ac`), `tests/functional_tests/wallet.py` (commit `8340be5e`), `src/cryptonote_basic/account.cpp`, `src/cryptonote_config.h`.
- monero-oxide audit and bounty: `ccs.getmonero.org/proposals/monero-serai-wallet-audit.html`, `immunefi.com/bug-bounty/monero-oxide/`.
