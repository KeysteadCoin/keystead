# 0104 — Day-one coins: KSTD and BTC

Date: 2026-11-04 · Status: **decided** (owner, 2026-11-04, D2: "Day-one coins: KSTD and BTC. LTC, SOL, ETH/USDC, XMR and DOGE ship one release at a time after their blockers clear. Record it; don't change wallet code tonight."). Narrows the launch scope of ADR 0011, 0091 and 0098; doesn't change their designs.

## Decision

1. **The first mainnet release holds KSTD and BTC.** BTC is on for mainnet only after its separate review and a signet run; if those aren't done by launch, the first release is KSTD alone and BTC is the first update.
2. **The others follow one release at a time**, each when its blockers clear, in this order unless one is ready sooner:

   | Coin | Blockers before mainnet (as of 2026-11-04) |
   |---|---|
   | LTC | restore from before the release checkpoint; headers kept between runs; a release keeps or moves its checkpoint so no wallet is left below it (LTC step L3); its review |
   | SOL | mainnet providers chosen (at least two operators), the review (ADR 0091) |
   | ETH / USDC | ADR 0060's mainnet providers and Flashbots route re-checked; ETH sent to addresses holding code (refused for now; whether to allow it is open decision #48) and the warning when the wallet's own account is delegated to a contract (EIP-7702); the review (ADR 0098) |
   | XMR | pinned HTTPS, onion nodes or the user's own node before any sending (ADR 0098); history at rest encrypted (ADR 0122; built since); the review |
   | DOGE | a mainnet data source with two operators, or its own light client (ADR 0098); a receive-only first release; the review |

3. **Each coin's switch stays as built:** refused on mainnet in wallet-core and app-core until a release turns it on. Nothing in the wallet changed with this decision (2026-11-04).
4. **Atomic swaps are not on day one.** They wait for the HTLC pinning watcher (ADR 0117-swap-deadline-gap-and-mempool-watch) and a mainnet hash-lock height.

## Why

Every coin is a separate body of new code that handles real money: its own derivation, sync and signing, and its own servers to trust. Launching them one at a time means a problem in one coin's code reaches only the users of that coin, and each review can be done properly. It also keeps the project's "one app instead of seven" premise as a direction rather than a day-one promise: say so plainly in launch materials ("more coins in coming releases").

## Consequences

- The mainnet launch checklist marks each coin's items as blocking only that coin.
- The inheritance screen's coverage line and Home show only the coins that are on.
