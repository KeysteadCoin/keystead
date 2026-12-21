# 0014 — Prediction markets: deferred

Date: 2026-10-14 · Status: proposed by the owner and **deferred** until after launch and security testing (`PREDICTION_MARKETS.md`). Full design: `docs/design/prediction-markets.md`.

## Decided

1. **Nothing is built** until the owner says to start.

## Proposed rules (from the addendum, confirmed when the feature starts)

2. **Markets resolve only from Keystead's own chain data,** from a fixed list of templates. Outside prices, sports, elections and any other real-world event are permanently out of scope.
3. **Forbidden templates:**
   - markets that pay out when the network is harmed;
   - markets on anything insiders control;
   - markets defined by fees or raw transaction counts.
4. **Legal gate:** off on mainnet behind a flag, until a review by a lawyer familiar with CFTC rules. Market participation gets a KYC and region hook.

## Review finding

A reserved transaction "extension field" would not let this ship without a hard fork:
- the transaction version must be exactly 2;
- unknown output kinds are rejected;
- market state and fee folding change consensus anyway.

The recommendation is a planned hard fork with an activation height. Whether to reserve anything is listed under Open Decision #13.

## Effect on existing code and chain data

None.
