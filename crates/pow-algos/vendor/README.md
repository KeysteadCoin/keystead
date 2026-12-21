# Vendored: Ravencoin's KawPow reference implementation

- **Source:** `src/crypto/ethash/` of [RavenProject/Ravencoin](https://github.com/RavenProject/Ravencoin), tag `v4.8.0`, commit `22549129888d02e0e08fcdb9f96f3c699167e774`, fetched 2026-10-22, plus the repository's `COPYING`.
- **Layout:** kept under `ravencoin/src/crypto/ethash/` as in Ravencoin, because its files include each other by repository-root paths (`crypto/ethash/...`). Nothing is edited.
- **Integrity:**
  - `ravencoin-SHA256SUMS` lists every file's SHA-256. `build.rs` refuses to build if any listed file differs, if the count isn't 25, or if any other file sits under `ravencoin/`.
  - `ravencoin-GITBLOBS` lists every file's git blob ID. On 2026-10-22 all 25 matched Ravencoin's tree at the pinned commit (GitHub's tree API). To re-check: `git hash-object --no-filters ravencoin/<path>` against `https://api.github.com/repos/RavenProject/Ravencoin/git/trees/22549129888d02e0e08fcdb9f96f3c699167e774?recursive=1`.
  - `.gitattributes` keeps these files byte for byte (no line-ending conversion).
- **Not built:** `lib/ethash/managed.cpp` (Ravencoin's global context cache, which needs Ravencoin's `sync.h`); contexts are owned from Rust instead. `helpers.hpp` isn't used. `progpow_test_vectors.hpp` is read by `tests/vectors.rs` (`include_str!`).
- **Licences:**
  - the ethash/ProgPoW files are Copyright 2018-2019 Pawel Bylica, Apache License 2.0 (each file's header); the full text is `LICENSE-APACHE-2.0` here, as Apache §4(a) requires in distributions;
  - Ravencoin's KawPow changes are under Ravencoin's MIT licence (`ravencoin/COPYING`);
  - also in every binary distribution: RandomX (tevador, BSD-3-Clause) and randomx-rs (Tari, BSD-3-Clause), whose notices ship with the release's third-party notices (launch checklist).
- **Release builds:** randomx-rs's build honours a `RANDOMX_DIR` override that swaps in another RandomX source tree. Release and reproducible builds must run with it unset (launch checklist).
- **Updating:** fetch the new tag's files into a new, empty directory, compare with these, review the diff, then regenerate both manifests. Never edit in place.
