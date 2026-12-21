# 0016 — Owner accepts the recommendations on the addenda's non-consensus questions

Date: 2026-10-14 · Status: accepted (owner: "take your recommendations"). These are the questions numbered 16–46 in the addenda review. Questions 1–15 (consensus rules and the format freeze) are **not** covered here; they wait for the owner's explicit sign-off (Open Decisions #12 and #13).

## Service nodes (Open Decision #8, in part)

1. **Commission cap:** 10% of delegators' rewards, enforced in consensus.
2. **Degraded nodes:**
   - A node is degraded after missing 6 of its last 10 committee seats.
   - It recovers after 3 votes in a row.
   - Its delegations revert after 3 degraded epochs.
   - How a degraded node gets seats to recover in is designed with delegation (Open Decision #13), because a node out of the draw cannot vote.
3. **No service fee beyond commission in v1.**
4. **Market relay is not a service-node duty.** The market is custodial, so there is nothing to relay.

Still open under #8: the minimum self-stake and concentration-cap formulas, the commission-change delay, and the top-up grace period.

## Miner (Open Decision #10)

5. Stratum v2 comes later; CUDA comes after OpenCL.
6. `kstd-mm-proxy` ships after the core RandomX miner.
7. The wallet's miner tab offers "export my settings to a `kstd-miner` config".
8. GPU dual mining stays deferred.
9. **The local ASIC proxy** supports only:
   - solo mining against the user's own parent-chain node;
   - pools that merge-mine KSTD themselves.

   It ships after the pool server (phase 6). The UI never promises parent-chain income on a pool that doesn't support KSTD.

## Multi-asset (Open Decisions #4 and #15)

10. **XMR keys:**
    - Use one documented hardware-wallet derivation (coin type 128), chosen and pinned with test vectors in its own ADR, after checking how Ledger and Trezor actually differ.
    - Always offer the standard 25-word Monero seed as an export.
11. **ETH and USDC data:** 3 independent RPC providers, at least 2 must agree, plus an optional own node. Which providers is still open.
12. **USDC only at launch;** no USDT.
13. **Shipping order:** BTC and LTC first, then ETH/USDC, DOGE, and XMR last.
14. **Fiat on-ramp:** the legal review happens before phase 9.
15. **Display currency:** USD only, priced through USDC, until an exchange-rate source is chosen.

## Market (Open Decision #16)

16. **Swap fee:** 0.30% per pool hop. *(Replaced by ADR 0065: 0.40%, of which 0.30% to depositors and 0.10% protocol fee.)*
17. **Loyalty tiers:** 30, 90 and 180 days, at 1.25×, 1.5× and 2×.
18. **Depositor fee discount:** 0.20% instead of 0.30%, scaled to share size. *(ADR 0065: it applies to the 0.30% depositors' part only; the 0.10% protocol fee is always paid.)*
19. **Waits:** a 24-hour withdrawal wait and a 24-hour fee warm-up. *(ADR 0069: the withdrawal wait is removed (its item 25); the fee warm-up stays.)*
20. **Large swaps:** a price-impact warning at 5%, and a hard limit at 20%.
21. **Circuit breaker:** trips at 10% divergence from the median of external markets.
22. **LP-fund tranches** go into the pools monthly, in small amounts. Who decides them stays with Open Decision #7.
23. **First pools:** KSTD/BTC, KSTD/USDC, BTC/USDC.
24. **Limit orders:** default expiry 30 days, at most 50 open orders per user.
25. **The KSTD bonus-rewards flag** stays off; its legal review happens before mainnet.

## Explorer (Open Decision #17)

26. **The address index ships in v1** as an opt-in toggle.
27. **The project hosts the public explorer.** Where is decided near launch.
28. **No network-stats page in Simple mode** in v1.

## Wallet safety (Open Decision #14)

29. **When a scheduled send's 24-hour wait ends,** the wallet always asks once more.
30. **Family recovery uses SLIP-39 over the BIP39 entropy:**
    - pieces are labelled clearly as Keystead pieces;
    - holders confirm a recovery request outside the app before sending a piece;
    - the crate is chosen only after an audit check, and the feature is deferred if none passes.

    Part 3 is key handling and gets an independent review when it is built.
31. **Default limits:** $1,000 a day; a send of $500 or more counts as large. *(Amended by ADR 0086: the large-send default is 100 KSTD for new wallets; the code counts KSTD, not dollars.)*
32. **Payment-link scheme:** `keystead:`, registered by the installers.
33. **New wallets get 12-word recovery phrases.** Restore still accepts 12 or 24 words, and existing 24-word wallets are unaffected. This revises ADR 0005 decision 1 for new wallets only.
34. **The backup check stays typed** (the user types the requested words). The multiple-choice check is not adopted.
35. **Before a market price exists,** the daily limit is counted in KSTD, and the app says so.
36. **Historical prices for tax reports** are fetched by the app directly from a public source, only when the user opts in.
37. **Encrypted notes, scheduled-send intents and limit and timer state** live in a separate file:
    - encrypted under the wallet key;
    - tamper-protected (authenticated);
    - never in `wallet.db`.

## Effect on existing code and chain data

- Items 33 and 34 are built (phase 2, slice 2, 2026-10-14). New wallets get 12 words (128 bits of OS randomness, the BIP-39 standard length); the keystore already stored either length. Existing 24-word wallets keep working, and restore takes 12 or 24. The typed check asks for 3 words.
- **Setup flow built with it:** password, then the words (with the tick box and the warning against anyone, even someone who says they're from Keystead), then the typed check, then display preferences (Simple or Advanced, text size; light wallet and display currency show as "coming later"). Restore runs words, then password, then preferences, with one autocompleted box per word.
- **What crosses the IPC boundary:** only the public BIP-39 word list is new. A restore check sends the typed phrase to Rust one step before the restore itself; that is the existing restore-screen exception (ADR 0005), and nothing is kept. Preferences are display choices in a plain `preferences.json`. They change what is shown, never what is allowed. Both can be changed later from the wallet's top bar.
- **Upgrade:** a wallet made before this has no `preferences.json`, so its owner sees the preferences step once after unlocking. The file is per folder, not per wallet: one left behind by a deleted wallet skips the step for the next, which costs only display defaults.
- Item 1 and item 2's values go into spec §10.3; they take effect when service nodes are built.
