# 0055 — AuxPoW chain ID 0x4B53

Date: 2026-10-21 · Status: **decided** (owner: "approve 0x4B53 and record it in an ADR"). Settles the chain-ID part of Open Decision #18 (the merged-mining pool) and `multi-algo.md` §12 question 5. Spec: `docs/spec/multi-algo.md` §5 and §10 (draft; this value is fixed whatever else changes there). Genesis parameter: changing it after launch is a hard fork.

## Decision

Keystead's AuxPoW chain ID is **`0x4B53`** (decimal 19,283; ASCII "KS"), the same on every network. The network magic already separates mainnet, testnet and regtest, as for Namecoin and Dogecoin.

- **Where it's used:** only in the merged-mining slot formula, Namecoin's `getExpectedIndex` (`multi-algo.md` §5 rule 4). It is not put in Keystead's own block version: there, bits 8 to 28 are upgrade signals (ADR 0053).
- **The aux-block RPC** reports it as `chainid`, so pool software doesn't have to derive it (with P5-4).

## Why it's safe

The rule for collisions: two Namecoin-style chains share a slot in a tree of size `2^h` for **every** nonce when their IDs are equal mod `2^h`, and for **no** nonce otherwise. The nonce can't separate them; only a larger tree can.

**IDs checked from each coin's source** (2026-10-20 and 2026-10-21; BELLS and FB added the same day):

| Chain | Format | Chain ID | Shares KSTD's slot in trees of size |
|---|---|---|---|
| Namecoin | Namecoin | 1 | 1, 2 |
| Dogecoin | Namecoin | 98 (0x62) | 1 |
| Pepecoin (PEP) | Namecoin (Dogecoin fork) | 63 (0x3F) | 1, 2, 4 |
| Elastos (ELA) | Namecoin | 1,224 (0x4C8) | 1 |
| Bellscoin (BELLS) | Namecoin, Scrypt parent | 16 (0x10) | 1 |
| Fractal Bitcoin (FB) | Namecoin, BTC parent | 8,228 (0x2024) | 1 |
| Syscoin | Namecoin | 16 (testnet 8) | 1 |
| Myriadcoin | Namecoin | 90 | 1 |
| ESF (weaker source) | Namecoin | 1,175 | 1, 2, 4 |
| Hathor (HTR) | own scheme: `Hath` + 32-byte hash in the parent coinbase | none | never (not in the tree) |

**No known chain uses `0x4B53`.** There is no registry, so this is a search, not proof.

**For the official pool's coin sets** (`docs/design/merged-mining-pool.md` §1.1; pool fee in its §3.1 and ADR 0099):
- **Scrypt lane {KSTD, DOGE, PEP, BELLS}:** every slot is distinct from a tree of size **8** (slots 5, 0, 1, 6 at nonce 0; the slots move with the nonce, but whether two chains collide depends only on their IDs modulo the tree size). The pool must use at least 8; at 4, KSTD and PEP collide.
- **SHA-256 lane {KSTD, ELA, FB}:** distinct from a tree of size **8** (slots 5, 6, 2 at nonce 0); ELA and FB collide at 2 and 4.
  - FB refuses more than one merged-mining header in a coinbase, so every Namecoin-style chain on the lane shares one tree.
  - HTR doesn't use the tree. Its commitment sits alongside it in the same BTC coinbase, which the pool must build itself. The bytes `Hath` mustn't appear earlier in the coinbase (Hathor's own rule).
  - FB is merge-minable on about one block in three (its code targets 90 s for merged blocks against 30 s overall).
- Adding NMC, SYS and XMY as well would need size 16.

**Parents can't trip it.** BTC and LTC parents with version rolling (BIP 320) carry a "chain ID" (version >> 16) in `0x2000`–`0x3FFF`. A strict-chain-ID check, refusing a parent with our own ID, can therefore never refuse an honest parent.

## Caveats and follow-ups

- **ELA's value comes from v0.8.5 and a 2025 fork,** because its official repository now returns 404. Its 2018 release used chain ID 1, so the value has changed before. **Re-check the live value before the pool enables ELA.** If ELA had moved to an ID equal to `0x4B53` mod 2, the SHA-256 lane would need a tree of 4.
- **BELLS:** take parameters from `BellsChain/bellscoin`. `Nintondo/bellscoin` is a stale Dogecoin fork that still shows `0x62`. BELLS and Syscoin both use 16, so they can never share a parent block; they don't need to, since BELLS is on the Scrypt lane and Syscoin isn't planned.
- **No Ravencoin merged mining** (owner, 2026-10-21). The KawPow lane stays native only: no RVN-parent proofs. RVN has no AuxPoW of its own; using it as a parent would have no precedent, would need a second KawPow cache at RVN's epoch with a self-declared height to guard, and would let RVN's far larger hashrate take the home-GPU lane.
- **The Monero side doesn't use this ID.** RandomX merged mining identifies Keystead by its 32-byte `unique_id` (`multi-algo.md` §8), and P2Pool's nonce search separates the chains.
- **With P5-4:**
  - a vector table of KSTD's slot for tree sizes 1–64 next to NMC, DOGE, PEP, BELLS, ELA, FB, SYS and MYR;
  - a pool config check that refuses a tree size at which enabled coins collide (`docs/design/merged-mining-pool.md` §2.3, §6).

## Sources

- Pepecoin: `github.com/pepecoinppc/pepecoin` `src/chainparams.cpp` (`nAuxpowChainId = 0x003f`) and `src/auxpow.cpp`.
- Bellscoin: `github.com/BellsChain/bellscoin` `src/kernel/chainparams.cpp` (`nAuxpowChainId = 16`).
- Fractal Bitcoin: `github.com/fractal-bitcoin/fractal` (branch `fractal-29.x`) `src/primitives/pureheader.h` (`AUXPOW_CHAIN_ID = 0x2024`), `src/auxpow.cpp`, `src/pow.cpp`.
- Ravencoin: `github.com/RavenProject/Ravencoin` `src/primitives/block.h` (no AuxPoW).
- Dogecoin, Namecoin, Syscoin, Myriadcoin: their `chainparams.cpp`.
- Elastos: `github.com/elastos/Elastos.ELA` v0.8.5 via the Go module proxy (`auxpow/auxpow.go`, `AuxPowChainID = 1224`); `github.com/mollkeith/Elastos.ELA` (same value).
- Hathor: `github.com/HathorNetwork/hathor-core` `hathor/transaction/aux_pow.py` and `hathor/merged_mining/coordinator.py`.
- Namecoin's `CAuxPow::getExpectedIndex` (`namecoin-core` `src/auxpow.cpp`).
