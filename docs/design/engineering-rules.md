# Keystead engineering rules

Project-wide rules for all code in this repository. They apply to every crate and app. Where a rule has a design doc or ADR of its own, that document gives the detail; consensus values themselves live in `docs/spec/consensus.md`, and the specs in `docs/spec/` are the source of truth over code comments.

Sections: Security · Determinism · Code style · Testing · Review · Mining is always opt-in · Component boundaries · Dependencies and open decisions in code.

## Security

- **Never roll your own crypto.** Use audited crates: `secp256k1`/`k256`, `ed25519-dalek`, `chacha20poly1305`, `argon2`, and `bip39`/`bip32` equivalents. Anything custom needs an explicit, recorded exception. So far: `slip39.rs` (ADR 0058, audited under the post-launch reviews of ADR 0085), and Solana's SLIP-0010 key derivation in `crates/sol/src/keys.rs` (ADR 0091: about 30 lines on the audited `hmac`, `sha2` and `ed25519-dalek`, chosen over the one maintained crate, with SLIP-0010's official vectors and a separate review). Related, though not our own design: `third_party/monero-seed`, Monero's seed-word encoding vendored from its unpublished upstream with one local patch (a hostile seed is refused instead of panicking; see `third_party/README.md`).
- Messaging uses an established end-to-end protocol (libsignal or Matrix's vodozemac), never a custom design (ADR 0037).
- Other chains' cryptography comes only from audited libraries. Monero cryptography (ring signatures, Bulletproofs, key derivation) is never written in-house, and the Monero private view key never leaves the device (`docs/design/multi-asset-wallet.md`).
- Private keys and seeds stay encrypted at rest (Argon2-derived key) and never cross the Tauri IPC boundary into the UI layer. Signing happens in Rust.
- Never log keys, seeds, decrypted messages, or full RPC auth.
- **Treat all P2P input as hostile.** Bound every allocation, cap message sizes, and fuzz the parsers (`cargo fuzz`). The same applies to light-wallet responses, other chains' servers, merge-mining proofs and explorer search input.
- Render received text (payment messages, memos, labels, anything a server sends) as plain text only. Never render it as HTML or links, and strip control and bidirectional-override characters.
- Recovery pieces (family recovery) are as sensitive as the seed. Signing tools sign human-readable text only, never anything that parses as a transaction or typed-data approval.
- Custody code doubles its tests: every deposit and withdrawal path gets reconciliation tests (on-chain balance == ledger balance).
- No code path may hold or automatically use a cold-reserve key (`docs/design/liquidity-pool-and-market.md`).
- A delegation key or signature that could authorize spending is a critical bug: delegation covers voting rights only (`docs/spec/delegation.md`).
- No secrets in the repository. Use `.env` locally and keep it out of git.

## Determinism

Rules for all consensus code:

- **No floating point anywhere in consensus.** Reward splits, staking rates and difficulty use integer or fixed-point math in base units. Document the rounding, and send dust to a defined recipient.
- Consensus output must be identical on every platform and compiler. No system time beyond the block-timestamp rules, no randomness, and no unordered-map iteration.
- Every consensus change ships with test vectors, property tests, and a note on how it affects existing chain data.
- The same integer fixed-point rule applies to the market's AMM and fee math.

## Code style

- `rustfmt` and `clippy -D warnings` are the source of truth.
- Use typed errors (`thiserror`) in libraries and `anyhow` only in binaries. No `unwrap()`/`expect()` outside tests, except with a comment proving it can't fail.
- Use newtypes for amounts (`Amount(u64)` in base units). Never use raw `u64` or floats for money.
- Fixed-point helpers live in `crates/common`; they are not re-implemented per crate.
- Comments explain *why*. The spec explains *what*.

## Testing

- New logic gets a test. Bug fixes get a test that fails before the fix.
- Consensus: unit tests, test vectors in `tests/vectors/`, and property tests (`proptest`) for reward and fee splits and staking math, including the 1% and 35% clamp edges. Every reward path (PoW, fees, solo staking, delegated staking) gets a property test proving the exact 0.5% dev fund / 0.5% LP fund split within the documented rounding.
- Integration tests run multi-node regtest networks: reorgs, forks, and a staker going offline mid-epoch.
- The wallet UI gets a smoke test for each Simple-mode flow.

## Review

Consensus, custody, cryptography, key-handling, and market (AMM and fee) changes are reviewed by someone who did not write the code. The review checks for determinism, overflow, rounding, and mismatches with the spec, and reports its findings rather than fixing them.

## Mining is always opt-in

Wallets with built-in miners get flagged by antivirus software as cryptojackers. Keystead's mining is therefore always opt-in: it never starts automatically, never runs hidden, and always shows a clear on/off state. `kstd-miner` has no dev fee, ever (`docs/design/kstd-miner.md`).

## Component boundaries

| Component | Responsibility |
|---|---|
| `node` | P2P networking, mempool, block validation, chain storage, RPC |
| service node (a `node` mode) | Registration, delegated voting, checkpoint signing, chat relay, light-wallet serving. Same binary, extra duties. |
| `consensus` | Block and transaction rules, multi-algo PoW and AuxPoW, PoS, reward and fee splits, difficulty |
| `explorer` | Read-only query layer and optional indexes behind the wallet's Explorer tab and the public web explorer (`apps/explorer-web`). Never signs, holds keys, or depends on key-handling code. |
| `miner` | CPU and GPU mining, solo and pool (stratum client). The one mining core shared by the wallet and `kstd-miner`. |
| `kstd-miner` (app) | Headless CLI miner: argument parsing, config, TUI/logs, read-only local API. No hashing or stratum logic of its own. |
| `pool` | Stratum server, share accounting, payouts, the official pool's 1% fee split |
| `wallet-core` | Keys, HD derivation, signing, transaction building, staking, for KSTD and every self-custody asset. Spending-safety rules (limits, waits) live here, not in the UI. No UI code. |
| `wallet-app` | Desktop UI: Simple and Advanced modes. Both modes use the same `wallet-core`; a mode changes only what is shown, never what is allowed. |
| `custody` | Deposit addresses per supported asset, hot-to-cold sweep, batched withdrawals, reconciliation |
| `market` | Custodial AMM: pools, shares, swaps and routing, limit and stop orders, fee accounting, circuit breaker |
| `messaging` | End-to-end encrypted chat and DMs, payment requests, private payment messages |

## Dependencies and open decisions in code

- A dependency is added only when it clearly beats about 50 lines of in-house code, with the reason recorded. Well-maintained, widely used crates are preferred.
- A value that waits on an open decision is a named placeholder constant or config value marked `// DECISION #n`. The decision, once made, is recorded as an ADR in `docs/decisions/`.
