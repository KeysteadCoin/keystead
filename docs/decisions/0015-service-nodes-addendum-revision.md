# 0015 — Service-nodes addendum, second revision

Date: 2026-10-14 · Status: §4.6 accepted by the owner; **§4.4 and §4.5 not adopted, under review** (Open Decision #12). Revises ADR 0003. Full text: `docs/design/service-nodes.md`, `kstd-miner.md`, `monero-merge-mining.md`.

## Accepted

1. **Bootstrap service nodes (§4.6).** The founder may run service nodes at launch with real stake.
   - They are publicly listed and labelled.
   - They have no special rules.
   - They are never ranked above comparable independent nodes.
   - The founder's share of eligible stake is published regularly.
2. **The bootstrap rules already in ADR 0003 are restated** (§4.3): the scaling minimum self-stake and concentration cap, and a plain message when no node has room.
3. **Committed block filters (§4.1)** were already built in ADR 0004; the header is now version 3. **Per-algo cap activation (§4.2)** was already settled and is in spec §10.1.

## Not adopted yet: §4.4 finality checkpoints and §4.5 vote window

The addendum marks both SETTLED, but they conflict with what is built and with ADR 0007:
- **Checkpoints:** ADR 0007 has one per epoch, at two-thirds of eligible stake. §4.4 proposes every 20 blocks, signed by 43 of 64 drawn tickets.
- **Voting:** spec §4.6 and ADRs 0008–0009 admit backups gradually by timestamp, have a one-hour timeout, and let only committee rejects cancel. §4.5 proposes a fixed list of 10, no timeout, and majority-of-counted cancelling.

The independent review found:
- **The §4.4 committee can be ground** by re-mining the checkpoint block (about 245 tries at 50% of stake).
- **§4.4 has no rule for conflicting final checkpoints.**
- **§4.5 brings back miner-made cancellation,** which ADR 0008 fixed.
- **§4.5 can halt the chain** for want of a timeout.
- **§4.5's payout breaks the 35% cap** when more than 5 votes are paid.

These are now part of Open Decision #12, together with the open stage-3 review findings, until the owner decides.

## Recorded for the format freeze (Open Decision #13)

- **Delegating by changing a stake's voting key** would force a 1,440-block unbonding plus 1,440 blocks of stake age.
- **Accrue-and-claim** needs supply-cap accounting for rewards accrued but not yet claimed.

## Effect on existing code and chain data

None. Nothing in this ADR changes a built rule.
