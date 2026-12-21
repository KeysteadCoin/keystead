# Fuzzing

Fuzz targets for the parsers that read hostile network input (`docs/design/engineering-rules.md`, Security). They are built with `cargo fuzz` (libFuzzer) and the nightly toolchain, and live outside the main workspace so a normal `cargo build` never needs nightly.

| Target | What it reads | Property |
|---|---|---|
| `wire_message` | Every P2P message, framed as on a socket | Never panics; decode → encode → decode gives the same message |
| `consensus_decode` | Blocks, headers, transactions, block filters, votes | Never panics; the encoding is unique (anything that decodes re-encodes to the same bytes) |
| `filter_match` | A hostile block filter matched against queries | Never panics; an honest filter always matches its own items |
| `votes_proof` | A `Votes` reply's merkle proof against a header | Never panics; an honest proof is accepted, and the same proof for other votes is refused |
| `payment_link` | `keystead:` links (pasted, clicked, scanned) | Never panics; a link read, written and read again is the same request |
| `stake_diff` | A light client's derivation of a period's stake root from a node's stakes, stake changes and transactions (header-v4 §4.4) | Never panics; with no changes the stakes carry over as they were |
| `stake_set` | A light client assembling the stake set behind a checkpoint's root from a node's `StakeSet` pages (header-v4 §4.1, §5) | Never panics; an accepted set is in order, within the limit, and rebuilds exactly the root asked for |
| `pow_algos` | The proof-of-work functions (multi-algo.md §3): scrypt, RandomX, KawPow and its pre-check, on hostile headers, nonces, heights and mixes. Builds C++ (cmake and a C++ compiler under WSL2) | Never panics; deterministic; KawPow's pre-check equals the full hash's final hash |
| `sol_history` | A Solana server's `getSignaturesForAddress` page and `getTransaction` result, before two operators' answers are compared | Never panics; an accepted page is within its bound with 64-byte ids; an accepted transaction moves money one way at most, and a failed one is never a plain transfer |
| `exchange_rpc` | The exchange adapter's RPC (`apps/kstd-exchange`): request heads, `Authorization` values, amounts, and bodies whose calls are dispatched against a temporary index and seed, with no node | Never panics; an accepted head's body is within the limit and a batch within its; only the secret opens the door; an amount read is whole base units and reads the same again |
| `public_api_route` | `kstd-public-api`'s request heads and targets: every path, alias and query parameter (`limit`, `before`, `algo`), for testnet and mainnet's "not launched" answers | Never panics; whatever parses is within the target's size and character limits, and its parameters within their bounds |
| `payout_request` | `kstd-payout`'s JSON-RPC requests from pool software: calls and batches, params by position or name, `sendmany`'s amounts object and each amount's JSON text | Never panics; at most 16 calls per batch; every amount within the supply and printing back to itself; no address twice in one `sendmany` |
| `transport_frames` | An encrypted connection's handshake, and its frames after a real one (ADR 0040) | Never panics; nothing made without the keys is ever accepted as plaintext |

## Checking the targets still build

This crate is its own workspace, so `cargo build`, `clippy` and `test` at the root never compile it. After changing an API a target uses (messaging, relay, wire, consensus, the wallets' parsers), type-check them all. It runs on stable, on Windows too, in under a minute, and CI runs it on every push:

```
cargo check --manifest-path fuzz/Cargo.toml --bins --locked
```

If `--locked` fails, a crate here gained a dependency: drop `--locked` once to refresh `fuzz/Cargo.lock`, and commit it if the new entries match versions the main `Cargo.lock` already pins.

## Running

```
rustup toolchain install nightly --profile minimal   # once
cargo install cargo-fuzz --locked                     # once
cargo +nightly fuzz run wire_message -- -max_total_time=300
```

Run from the repository root. Inputs found are kept in `fuzz/corpus/<target>` and crashes in `fuzz/artifacts/<target>`. Both are git-ignored.

Starting inputs that are kept in git live in `fuzz/seeds/<target>`. Pass them as a second folder, for example `cargo +nightly fuzz run payment_link fuzz/corpus/payment_link fuzz/seeds/payment_link`. The payment-link seeds are the published test vectors: random bytes almost never form a valid address checksum, so without them the fuzzer rarely gets past it. **A crash becomes a regular unit test next to the parser before it is fixed.**

On Windows, run it under WSL2 (Ubuntu with `build-essential`, `clang`, `libclang-dev` and `cmake`). Native Windows builds fail for every target: `randomx-rs` builds a cdylib, which can't link under cargo-fuzz's `/include:main`, and every target pulls it in through consensus. Building over `/mnt/<drive>` is slow, so copy the repo into the WSL filesystem first and copy `fuzz/corpus` back afterwards. Linux CI should run each target for a fixed time on every change to `crates/wire`, `crates/consensus` or `crates/light`. That isn't set up yet.

Some targets keep state between inputs (`relay_store`, for one), so a crash file may not reproduce on its own; the inputs before it are in the corpus and the log.

Monero merge-mining proofs get their own target when they are built (phase 5).
