# 0011 — Multi-asset self-custody

Date: 2026-10-14 · Status: design accepted by the owner (the 2026-10-14 multi-asset design addendum, marked CONFIRMED, since merged into `docs/design/multi-asset-wallet.md` and `docs/design/liquidity-pool-and-market.md`, ADR 0069); nothing implemented. Full design: `docs/design/multi-asset-wallet.md`.

## Decisions

1. **Core premise: one app instead of seven.** The wallet holds the user's main coins as well as KSTD.
2. **Assets:** KSTD, BTC, ETH, XMR, LTC, DOGE, and USDC on Ethereum. This settles the coin set in Open Decision #4.
3. **Self-custody only.** These coins are held under the user's own keys in this wallet. They touch custody only when the user chooses to trade.
4. **One recovery phrase covers every asset.** Each chain uses its own standard derivation: BIP84 for BTC and LTC, BIP44 for DOGE and ETH. The XMR derivation must be fixed in its own ADR, with test vectors, before any code.
5. **Other chains' cryptography comes only from audited libraries.** Monero's is never written by us. The Monero private view key never leaves the device.
6. **Sync per chain:**
   - compact filters for BTC and LTC;
   - several cross-checked servers for ETH and DOGE;
   - local view-key scanning for XMR;
   - the user's own node as an Advanced-mode option.
7. **Advanced mode exports each chain's keys in its standard format.**
8. **The local ASIC proxy (DOGE, LTC and BTC payouts to the wallet) is in scope.** Its timing is Open Decision #10. DOGE is a full wallet asset.

## Review findings recorded with the decision

- **The local ASIC proxy cannot merge-mine on an ordinary third-party pool,** because the pool builds the parent coinbase. It works solo against the user's own node, with a pool that adds KSTD, or with Stratum v2 custom jobs. The design doc is corrected.
- **No Monero derivation from a BIP39 seed is shared across wallets.** Ledger and Trezor differ in path depth and possibly in the reduction step (unverified). Pick one documented scheme, and always offer the 25-word Monero seed as an export.
- **Display currencies other than USD** need an exchange-rate source.

## Still open

- The XMR derivation, ETH data providers, historical prices and on-ramp timing: Open Decision #15.
- Which assets ship first, and whether USDT is included: #4.
- The phrase length for new wallets: #14.

## Effect on existing code and chain data

None yet. The KSTD derivation (`m/44'/coin'/...`, ADR 0005) is unchanged. When other chains are added, existing recovery phrases gain the new accounts automatically.
