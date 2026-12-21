# 0002 — Networks, address format, and fund multisig

Date: 2026-10-13 · Status: accepted for development; **items marked ⚠ must be revisited before launch**

The owner asked for mainnet parameters and for dev-fund / liquidity-pool multisig addresses to be created alongside regtest. This overrides the earlier "regtest/testnet only, no mainnet" line in the project summary for the purpose of *defining* mainnet. Nothing here launches it.

## Decisions

1. **Three networks**: mainnet, testnet, regtest. Magic bytes `KSTM` / `KSTT` / `KSTR`; address prefixes `kstd` / `tkstd` / `rkstd`; ports in `docs/spec/consensus.md` §8.
2. **Address format**: Bech32m over a version byte and a 32-byte lock hash. The lock hash commits to an m-of-n key set, so single-key and multisig addresses share one format and no script interpreter is needed.
   - Why 32 bytes rather than Bitcoin's 20: a 160-bit hash is only 80-bit collision resistant, which is too weak for multisig, where a co-signer can search for colliding key sets.
3. **Signatures**: secp256k1 ECDSA through libsecp256k1. Signatures commit to the network magic, the txid, the input index, and the coin spent. The txid excludes signatures, so transactions are not malleable.
4. **Dev fund and liquidity pool: 2-of-3 multisig on every network.** Addresses and public keys are in `docs/ADDRESSES.md`.
5. **Regtest fund keys are public and deterministic**, so tests can spend fund outputs.
6. ⚠ **Mainnet and testnet fund keys were generated on the development PC** by `kstd-keytool`, written to `<keys folder>` (outside the repo), never displayed. All three keys of each multisig are in one place, unencrypted, with no backup.
7. ⚠ **Mainnet genesis** uses timestamp 2026-10-13 00:00 UTC and Bitcoin's difficulty-1 limit. Both are placeholders.
8. **In-process block generation is disabled on mainnet.** Mining mainnet blocks before a public launch would contradict the fair-launch promise.

## Why the ⚠ items are not launch-ready

- Keys that have existed on an internet-connected machine can have been copied. For funds that receive 1% of all issuance forever, that risk is not acceptable.
- A multisig only helps if the keys are held separately. Who holds them is still Open Decisions #3 and #7.
- Phase 1 consensus is SHA-256d only, without AuxPoW. At difficulty 1, a single modern Bitcoin ASIC would mine thousands of blocks before LWMA catches up. Mainnet must not launch until multi-algo, PoS voting, and a realistic starting difficulty exist.
- The fair-launch promise requires publishing the genesis timestamp in advance, so the real genesis block has to be re-mined then anyway.

## Effect on existing chain data

None. Any regtest or testnet data created before a later change to these parameters must be deleted.
