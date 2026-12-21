# 0092 — Litecoin syncs by compact block filters, with our own client

Date: 2026-10-27 · Status: **decided** (owner, 2026-10-27: "sound good", on the recommended option (a)). Phase 8, LTC step L3.

## Context

`multi-asset-wallet.md` says LTC syncs like BTC, by compact block filters (BIP157/158), so no server learns the wallet's addresses or can hide a coin. The BTC light client (`bdk_kyoto` on the `bip157` crate) can't be used for Litecoin as it is: it checks every header with Bitcoin's SHA-256 proof of work and is built for Bitcoin's networks; Litecoin's headers use scrypt.

A one-off count (2026-10-27; a version handshake and `getaddr` only): of 647 Litecoin nodes tried, 33 answered and **16 signal compact block filters**, each in a different /16 network, all Litecoin Core 0.21.x. Only a fifth of the 3,063 addresses learned were tried. Three of Litecoin's five DNS seeds no longer resolve.

## Decision

1. **Our own compact-filter light client for Litecoin**, not a fork of `bip157` and not Electrum servers:
   - headers checked with Litecoin's rules, the proof of work with scrypt from `crates/pow-algos` (already used for merged mining);
   - Litecoin's network magic, ports and DNS seeds, plus a checkpoint shipped with each release;
   - BIP157 filter headers checked across several peers, and BIP158 filters matched with rust-bitcoin's `bip158` code; blocks fetched without MWEB data;
   - it feeds the same `ChainSource` interface as BTC (`ChainSource::coin` = Litecoin), so the wallet side (L2) is unchanged.
2. **Safety rules carry over from BTC:** peers that disagree on filter headers are flagged plainly ("your LTC balance may be incomplete"), and with too few filter peers the app says so rather than showing a balance as complete. All P2P input is hostile: bounded allocations, capped messages, fuzzed parsers (`docs/design/engineering-rules.md`, Security).
3. **Your own litecoind** as a peer in Advanced mode, as for BTC.
4. **Fallback (not built now):** if filter-serving peers ever become too scarce, several Electrum-LTC servers with 2-of-3 agreement (option (c)), with the privacy cost said plainly.
5. Litecoin testnet only, behind a switch, until the separate review and a testnet run, like BTC.

## Not changed

Consensus. The wallet side (keys, addresses, wallet files, signing: L1, L2).
