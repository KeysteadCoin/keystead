# 0064 — Light client: reorganisations deeper than the states it keeps

Date: 2026-10-22 · Status: accepted (owner: "A now, C if testnet shows honest deep reorgs"). Spec: `docs/spec/header-v4.md` §4.4, §4.5, §5. Related: ADR 0063 ("Limits").

## Context

The light client keeps period states back to `light_max_reorg + 2 × voter_period` below its checked tip (1,151 + 288 = 1,439 blocks on mainnet). A branch that forks deeper than that can't be checked at all, because the client holds no stake state at the fork. Nodes can't fill the gap: they prune their `StakeSet` pages past `light_max_reorg` (header-v4 §5), though they keep `StakeDiff` pages for their active chain. Such a branch shows as "a heavier branch is waiting for checks". The wallet stays on its own checked chain, and the stuck banner says to update the app. Approving a deep reorganisation (ADR 0063) is possible only between 1,151 and about 1,439 blocks deep.

## Decision

**A, now: keep today's behaviour.** A release with a newer checkpoint covers such a branch, and the 90-day checkpoint-age warning and the stuck banner tell the user to update. No code and no extra storage.

**C, if testnet shows honest deep reorganisations happen:** the client keeps one older anchor state (for example about 2 days back) and derives forward along the new branch from it, using the `StakeDiff` pages nodes already keep. Everything is still checked, as now. The cost is one extra period state on disk (small normally; about 320 MB at the theoretical maximum stake count) and a deeper prune floor.

**Not B** (nodes keeping `StakeSet` pages longer so a client re-bootstraps at the fork). The client would take the fork's root as the branch's own headers commit it, which a deep attacker branch also does. That gives up "derive every root" (§4.4) for exactly the branches this case is about.

## Why

- An honest reorganisation more than a day deep is already a network emergency that needs a release; the release's checkpoint is the safe way through it.
- C keeps every check and costs little, but it is code and storage for a case not yet seen. Testnet decides whether it's needed.

## Consequences

- A light wallet on the losing side of an honest split deeper than about 1,439 blocks stays on its own chain until the user updates the app. The banners say so.
- Revisit after the public testnet's first months, with the deepest reorganisation seen on record.
