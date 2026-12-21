# 0068 — Multi-algorithm proof of work adopted (multi-algo.md revision 3)

Date: 2026-10-22 · Status: accepted (owner: "review is good, go ahead and build everything with the multi algo switched on"; confirmed that the outside expert review of revision 3 passed). Spec: `docs/spec/multi-algo.md` revision 3. Roadmap phase 5, P5-4c.

## Decision

1. **`multi-algo.md` revision 3 is adopted**, including §6.1's work rule (each block's difficulty relative to the median of its algorithm's last 101 blocks, times the geometric mean of all four references, fading when an algorithm stops, clamped at one block's worth), after the outside expert review the owner required (ADR 0066's context, §12 question 9).
2. **P5-4c builds all of it with multi-algorithm mining on, on every network:** the proof container and header rules (§2), the four proof-of-work checks (§3, with `keystead-pow-algos` from P5-4b), the native RandomX seed (§8.1), per-algorithm LWMA, the cap and its escape (§7, ADR 0056), and the work rule (§6.1). Merged proofs (AuxPoW §5, Monero §8.2–§8.3) follow in P5-4d and P5-4e.
3. **One reset:** a new genesis per network if the header bytes change, a `CHAIN_FORMAT` and protocol-version bump; regtest and testnet data set aside (there is no public testnet and no mainnet).

## Consequences

- `consensus.md` §4, §4.4, §5 and §10.1–10.2 are rewritten with the code, and the change gets the independent review consensus code always gets.
- The required tests of §13 for these parts: the halting tests (one algorithm for 5,000 blocks, then the others join; two leave; all but one leave; the fake-timestamp cases), the work-rule vectors from a separate implementation, and the simulator re-run against the implemented rule.
- The expert's notes, if any, are to be added here when the owner shares them.
