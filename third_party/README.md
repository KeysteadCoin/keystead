# Third-party code carried here

Each entry is a released crate with a published upstream fix applied that
hasn't been released yet. Remove it, and its `[patch.crates-io]` line in
the workspace `Cargo.toml`, once a release includes the fix.

## monero-daemon-rpc 0.2.0, plus monero-oxide commit 8fdfa94

- **What:** the crates.io release `monero-daemon-rpc` 0.2.0 (MIT, from
  github.com/monero-oxide/monero-oxide), with exactly the change of upstream
  commit `8fdfa9454eb2ab41f2aa2d0008d90422e9df5fcd` (2026-10-28, "fixed
  amount field being a u64 instead of a u8", #209) applied to
  `src/bin_rpc/mod.rs`: the `amount` field of the `get_outs.bin` and
  `get_output_distribution.bin` requests is sent as a 64-bit integer, as
  monerod expects. Four lines; nothing else differs from the release.
- **Why:** XMR sending (stage 3) asks nodes for decoy outputs through those
  two requests, which 0.2.0 encodes wrongly. Owner, 2026-10-30: pin the
  fix (ADR 0098). Taking the crate from git would bring its sibling crates
  from git too, as a second copy of the library's types; patching this one
  crate keeps every other `monero-*` crate on the reviewed 0.2.0.
- **Until:** a monero-oxide release with the fix.

## monero-seed

Monero's 25-word seed encoding (`electrum-words`), for the XMR export and
`kstd-xmr-recover` (ADR 0059, ADR 0098). The crate published on
crates.io as `monero-seed` 0.0.1 is an empty placeholder; the real code
(version 0.1.0, by monero-oxide's maintainer) lives only in
<https://github.com/monero-oxide/monero-wallet-util>, unpublished. This is
its `seed/` directory at commit
`011f90d73f79bd96cc29f524e3a55d2cf9a5d7b1` (2026-07-26), byte for byte,
with two changes:

- `Cargo.toml`: its `[lints] workspace = true` and its git-only
  `[dev-dependencies]` are removed, since it is built outside its own
  workspace and its tests aren't built here.
- `src/lib.rs`, **one patch** (review, 2026-10-30): in `seed_to_bytes`, a
  three-word group of hostile words can decode to more than `u32::MAX`, and
  `u32::try_from(..).unwrap()` then panicked. It now refuses the seed
  (`SeedError::InvalidSeed`), as Monero's C++ does. To report upstream.

SHA-256: upstream `src/lib.rs` 335493fb2afc693e6bdaf80a2f845a1abc5be28bb9541c10de233b0331af9a98,
patched `src/lib.rs` 0675ae08130715e3189ca7c1d31c7ba39dbd1309447e9ad3fab7cc64c17e4529; `src/tests.rs` 3d143ea32a1939a434174c573d449631c4163867f60b58d56f4ae154c82c4cba (upstream);
`src/words/en.rs` 6d4846d16ebfddd59db09c20b72bbb919e7db76f34f04ac9a1a1e2edf36620af (upstream). A `rustfmt.toml` here (and in
`monero-daemon-rpc/`) turns formatting off, so `cargo fmt --all` never
rewrites vendored code: it once reformatted these files.

Read in full before use (2026-10-30): Monero's algorithm exactly, no I/O,
no `unsafe`, secrets in `Zeroizing`. It was not in Cypher Stack's audit;
Keystead's vectors (`tests/vectors/xmr_derivation.json`, Monero's own
functional-test seed among them) pin every word, an independent Python
check reproduced them, and it had its own separate review. Replace with a
published, audited release when one exists.

## bdk_chain 0.23.4, rusqlite requirement raised to 0.43

- **What:** the crates.io release `bdk_chain` 0.23.4 (MIT OR Apache-2.0,
  from github.com/bitcoindevkit/bdk), checked against `Cargo.lock`'s
  checksum (`17dc15a2…`), with one line changed in `Cargo.toml`: the
  optional `rusqlite` dependency `0.31.0` → `0.43.0`. No source file
  differs (`diff -r` against the release shows only that line). Its
  `u64` columns build because the workspace turns on rusqlite's
  `fallible_uint`, which gives `u64` the same checked conversion 0.31 had.
- **Why:** the history-at-rest review's M4 (ADR 0122) and RUSTSEC-2026-0459. Only one SQLite can
  be linked into a process, and BDK's store kept every crate on rusqlite
  0.31: libsqlite3-sys 0.28, SQLite 3.45.0, and for the wallet's encrypted
  stores SQLCipher 4.5.3 on SQLite 3.39.4. With 0.43 (libsqlite3-sys
  0.40) the plain SQLite is 3.54.1 and SQLCipher is 4.20 on 3.54.1. No
  BDK release, nor its main branch on 2026-11-28, uses a newer rusqlite
  (`bdk_wallet` 3.2.1 still takes `bdk_chain` ^0.23.3, which pins
  `rusqlite` ^0.31.0). The store's SQL is unchanged, so its files need no
  migration.
- **Files:** `Cargo.toml.orig` is the release's own, untouched (it still
  says 0.31.0; cargo reads `Cargo.toml`). The release's `Cargo.lock` is
  left out: cargo ignores it for a path dependency, and it pinned the old
  SQLite. BDK's own tests need rusqlite's `fallible_uint`, as the workspace
  gives it: `cargo test -p bdk_chain --features rusqlite`, run from the
  workspace so the feature is on.
- **Remove when:** a `bdk_chain` release takes rusqlite 0.40 or later.

## sqlcipher-src 420.0.0 (not carried here): checked against Zetetic's release

`libsqlite3-sys` 0.40 takes the SQLCipher amalgamation from the crate
`sqlcipher-src` (pinned `=420.0.0`), a repackaging by one maintainer rather
than Zetetic's own. Checked independently on 2026-11-28, not through the
packager's scripts or the key copy in its repository:

- **Signature.** SQLCipher's tag `v4.20.0`, fetched from
  github.com/sqlcipher/sqlcipher, is a signed annotated tag on commit
  `355d4db92d3404e71faa8088d071a71d767807f4`. `gpg --verify` (the tag's
  signature over its text, git left out): good signature from subkey
  `2646E8ECC00DAF4C2F67DBCD19A0457D05EA8350` of primary key
  `D92204901CD8BFDF63A2D9F952E8883F1591F4CE`, Stephen Lombardo
  <sjlombardo@zetetic.net>, neither revoked nor expired. The key came from
  keys.openpgp.org by fingerprint (it shows an address only once its owner
  confirms it). Zetetic's site publishes no fingerprint, so as a second
  check: the same primary key signs SQLCipher's tags v4.5.3 (2022-12-19),
  v4.6.0 (2024-05-21) and v4.10.0 (2025-08-03), a long-standing release
  key, not a recent one.
- **Contents.** From that commit (`git -c core.autocrlf=false archive`:
  Git for Windows' line-ending conversion changes SQLite's source check
  and so the amalgamation's header), `nmake /f Makefile.msc sqlite3.c`
  (MSVC, SQLite's bundled Jim Tcl; nothing installed) made `sqlite3.c`,
  `sqlite3.h` and `sqlite3ext.h`. With the Windows build's CRLF line ends
  removed, each is byte-identical to the crate's `sqlcipher/sqlcipher.c`
  (SHA-256 `8cd2347d18886fee4651153fabeeeffb7cec008700987dab1c00261febc4220f`),
  `sqlite3.h` and `sqlite3ext.h`. `SQLITE_SOURCE_ID` is
  `2026-10-16 14:45:20 555e07ef…e8e6alt1` in both.
- **Not checked:** the crate's libtomcrypt sources, which `libsqlite3-sys`
  never compiles (its SQLCipher build uses OpenSSL).
- **On a bump:** repeat both steps for the new tag; a different signing key
  is a stop, not a note.
