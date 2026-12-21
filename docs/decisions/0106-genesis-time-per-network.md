# 0106 — A genesis time per network

Date: 2026-11-04 · Status: **decided and built** (owner, 2026-11-04, D4: "Split GENESIS_TIME per network, values unchanged; prove with tests that regtest and testnet genesis hashes are unchanged. Mainnet's value stays a DECISION placeholder.").

## Context

`crates/consensus/src/params.rs` had one `GENESIS_TIME` constant used by all three networks. Choosing mainnet's launch date would have changed the testnet and regtest genesis blocks with it, resetting the public testnet and breaking every vector built on them (found by the genesis check of 2026-10-26).

## Decision

- Three constants, `MAINNET_GENESIS_TIME`, `TESTNET_GENESIS_TIME` and `REGTEST_GENESIS_TIME`, each still 1,791,849,600 (2026-10-13 00:00:00 UTC). No genesis hash changes; no `CHAIN_FORMAT` or protocol change; no chain data needs setting aside.
- Mainnet's value is marked `DECISION #71` (settled in ADR 0109): it is set with the launch date, together with the regenerated fund addresses (a mainnet launch gate) and a new genesis nonce, by the owner.

## Tests

- `genesis_hashes_are_pinned` (unchanged) still passes with all three pinned hashes.
- `each_network_has_its_own_genesis_time` (new): each value is pinned, and a mainnet `Params` with a different genesis time gives a different mainnet genesis while testnet's and regtest's pinned hashes stay as they are.
- The whole consensus suite, including the Python-generated `header_v4` vectors that rebuild all three genesis hashes from their parameters, passes unchanged.
