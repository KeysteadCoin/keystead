# 0066 — Founder-run miners on all four algorithms at launch

Date: 2026-10-22 · Status: accepted (owner: "Q6: A. Confirmed"). Spec: `docs/spec/multi-algo.md` §6.4, §12 question 6.

## Context

An algorithm nobody mines honestly is a free lane: an attacker who mines it alone on a private branch counts against an honest chain that has nothing there, under every work rule tested (`multi-algo.md` §6.3–§6.4, `tools/multialgo-sim`). From block 20,160 stake voting closes this, because a branch without stake gets no work (`header-v4.md` §4.2, ADR 0054). Before then the chain runs on proof of work alone, and at launch there may be no merged-mining pools and no GPU miners. A one-lane chain also costs honest miners 8% of their work under the cap escape's literal wording (§7).

## Decision

1. **The founder runs all four algorithms from genesis:** merged SHA-256 and Scrypt through the official pool, RandomX on the built-in miner, KawPow on a GPU rig. The goal is to guard against a one-lane runaway, not to win blocks.
2. **Published:** each founder miner's payout addresses, and its earnings, reported regularly (as founder service nodes are labelled, `docs/design/service-nodes.md`).
3. **Commitment:** every founder lane runs until at least block 20,160, when stake voting starts.
4. **Redundancy:** a UPS for the founder machines, and a backup machine ready for the RandomX and KawPow lanes, so a single failure doesn't take a lane down. A lane that goes down is restarted at once; an algorithm left idle stays hard for a long time (`multi-algo.md` §7), so a long gap is costly.
5. **Release checkpoints** ship often until block 20,160.

## Consequences

- An attacker then has to out-mine the founder's lanes (at least `subset3`, about 2× on three algorithms) instead of mining an empty lane for almost nothing.
- **Fair launch:** the founder's miners earn early emission. Publishing their addresses and earnings keeps that visible; it is no premine (genesis still pays nothing), but it is founder mining, and the launch announcement must say so.
- Operational: monitoring and alerts on each founder lane belong in the launch checklist.
- Revisit at block 20,160, or earlier if independent miners hold every lane.
