# 0057 — Service nodes: the commission delay and the top-up grace

Date: 2026-10-21 · Status: **decided, not built** (owner: "commission delay 7 epochs, at least the unstaking period; top-up grace 3 epochs, unless ADR 0049 gives a reason otherwise"). Changes two values in ADR 0049, for Open Decision #8 (service-node parameters). Spec: `consensus.md` §10.3 (service nodes, not built).

## Decision

1. **A commission increase takes effect after `max(7 epochs, the unstaking period)`**, counted from the end of the epoch it is announced in.
   - With today's parameters the unstaking period (`unbonding_delay`) is 1,440 blocks, one epoch on mainnet and testnet, so the delay is 7 epochs (about a week).
   - The rule is written so that a later change to `unbonding_delay` can never make the delay shorter than it.
   - **A decrease** still takes effect at the next epoch (ADR 0049).
2. **The top-up grace is 3 epochs** (about 3 days) after the minimum self-stake rises. Until then the node keeps its eligibility; after it, a node below the minimum stops being eligible until it tops up.

## Why

- **The commission delay protects delegators.** A node could raise its commission right after attracting delegations. The delegator must have time to notice and leave. Revoking a delegation takes effect at the next epoch, but a delegator who also wants their coins free must unstake, which takes the unstaking period. So the delay is at least that long. ADR 0049's 3 epochs covered only revocation.
- **ADR 0049 gave no reason for a 7-epoch top-up.** Its 7 epochs was only "about a week". A shorter grace is safe:
  - the minimum self-stake (`clamp(0.05% × issued supply, 100, 10,000)` KSTD) rises slowly, at most by the growth of issued supply in one epoch;
  - a node operator sees the rise coming, since it is computed from chain data;
  - new stake needs `stake_age` (one epoch) to become eligible, which 3 epochs covers.

## Unchanged from ADR 0049 and 0016

- the self-stake and concentration-cap formulas (confirmed again by the owner on 2026-10-21);
- the 10% commission cap and the degraded-node thresholds;
- no service fee beyond commission;
- no market relay duty.

## Effect

None on code or chain data yet: service nodes aren't built. `consensus.md` §10.3 and Open Decision #8's summary are updated.
