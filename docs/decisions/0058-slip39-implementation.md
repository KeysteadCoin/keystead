# 0058 — SLIP-39: no maintained crate, so the in-house code is an explicit exception

Date: 2026-10-21 · Status: **decided** (owner: "find a maintained crate checked against Trezor's vectors first; in-house only as an explicit exception with an external audit before mainnet; family recovery can wait for that"). Settles Open Decision #14 (wallet safety). Amends ADR 0024, which put SLIP-39 in `crates/wallet-core/src/slip39.rs`.

## The search (2026-10-21, independent research)

No Rust SLIP-39 implementation is both maintained and checked against Trezor's vectors, and none has ever been professionally audited:

| Candidate | State |
|---|---|
| `sssmc39` 0.0.3 (Grin developer) | Last release June 2020, last commit April 2023. Its own README says "untested work-in-progress" and lists an audit as outstanding. Table-based GF(256) on secret bytes, so not constant time. No extendable backups. Never shipped in a wallet. |
| `slip39` 0.1.1 | A wrapper around `sssmc39`, last released 2020, **GPL-3.0** (incompatible with our MIT licence). |
| `slip39-core`, `holvard-core`, `txc` | GitHub-only or internal modules, unaudited by their own statements; one admits secret-indexed table lookups. |
| `sskr`, `bc-shamir` (Blockchain Commons) | Maintained, and the C versions were reviewed in 2021, but **SSKR is a different format**, not SLIP-39. |
| Trezor | The reference is Python (`python-shamir-mnemonic`, which says not to use it for real secrets). The firmware's SLIP-39 logic is MicroPython, with only the GF(256) step in C. No published audit of its SLIP-39 was found. FFI would reach only the smallest part, and would add C and `unsafe` without gaining an audit. |

## Decision

1. **`slip39.rs` is an explicit exception** to "use audited, widely used crates", because none exists. It stays because it is ahead of every candidate:
   - constant-time GF(256) on secret bytes;
   - extendable backups;
   - all 45 of Trezor's official vectors, run in CI;
   - two-way cross-checks against `python-shamir-mnemonic`;
   - zeroized buffers;
   - a cap on hostile iteration exponents;
   - only RustCrypto dependencies (`pbkdf2`, `hmac`, `subtle`).
2. **An external audit before mainnet** of `slip39.rs` and `family.rs`: SLIP-39 conformance, constant-time behaviour and zeroization. It is small, one file plus glue. Firms that audit hardware-wallet firmware fit. The report is published.
3. **Family recovery waits for that audit.** It stays on test networks only (as now); the mainnet build refuses it until the audit is done and its findings fixed.
4. **The search is repeated before the audit is commissioned.** If a maintained crate checked against Trezor's vectors has appeared by then, it is preferred, and the in-house code becomes its cross-check.
5. **Meanwhile:**
   - the official vectors and Keystead's reference vectors run in CI;
   - the opt-in `xcheck.py` cross-check is added to CI, against a pinned `shamir-mnemonic` release.

## Sources

The survey's sources:
- crates.io and GitHub: `sssmc39`, `slip39`, `sskr`, `bc-shamir`;
- `trezor/python-shamir-mnemonic` (README, `vectors.json`);
- `trezor-firmware` (`crypto/shamir.c`, `core/src/trezor/crypto/slip39.py`);
- Blockchain Commons' `SECURITY-REVIEW.md`;
- SLIP-0039 itself.
