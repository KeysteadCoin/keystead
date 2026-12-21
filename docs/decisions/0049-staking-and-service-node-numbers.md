# 0049 — Staking basics and service-node numbers (Open Decisions #2 and #8)

Date: 2026-10-18 · Status: accepted by the owner ("yes to the decisions you asked me to make"), on the recommendations given that day. Settles Open Decision #2, and what remained of #8 after ADR 0016.

## Open Decision #2: staking basics

- **Minimum stake: 10 KSTD.** Already built, and unchanged. A bigger minimum would mostly shut out small holders. Splitting a stake into many outputs gains little (ADR 0017 item 6), and the minimum bounds the stake count anyway.
- **Stake age: 1,440 blocks** (one day, on mainnet and testnet). Already built, and unchanged.
- **At least 16 stakes before voting counts** (`min_voting_stakes`). Already built, and unchanged.
- **The early-capture risk** at the start of voting (block 20,160, ADR 0042) is met by the founder's publicly listed bootstrap stake and the regularly published stake share, both accepted in ADR 0015, rather than by a larger minimum.

No code changes: these are the values in `params.rs`.

## Open Decision #8: the service-node numbers left after ADR 0016

ADR 0016 already settled the 10% commission cap, the degraded-node thresholds, no service fee beyond commission in v1, and no market relay duty.

- **Minimum self-stake:** `clamp(0.05% × issued supply, 100 KSTD, 10,000 KSTD)`, recomputed each epoch. Issued supply means every coin created so far, not the unissued Staking Reserve.
- **Concentration cap:** `max(5%, 200% ÷ active service nodes)` of eligible stake, self-stake plus delegated.
- **Commission changes:**
  - an increase takes effect 3 epochs (about 3 days) after the epoch it is announced in, so delegators have time to leave (revoking takes effect at the next epoch);
  - a decrease takes effect at the next epoch.
- **Top-up grace period:** 7 epochs (about a week) after the minimum self-stake rises.

These are in spec §10.3. Service nodes and delegation are not built yet. They are the next consensus work in phase 4 and are planned (and reviewed) before any code.

## Effect on existing code and chain data

None. #2 confirms the values already in force; #8 is recorded for when service nodes are built.
