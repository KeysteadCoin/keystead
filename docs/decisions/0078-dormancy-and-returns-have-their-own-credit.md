# 0078 — Dormancy and returns have credits of their own

Date: 2026-10-23 · Status: **decided** (owner: "#14 option 1, #15 option 1 ... built together as one format change before adopting revision 8", 2026-10-23). Settles the two questions (ADR 0076's H1 and M4) raised by the separate review of `finality.md` revision 8. Replaces ADR 0076's rule; written into revision 8, §2, §11 and §14.

## Problems

- **#14 (review H1):** under ADR 0076, while a large validator waited to go dormant (or return), its queue's credit was never capped, and exits (or activations) took credit first. A wave of them arriving then spent the whole build-up in one epoch, beyond the churn bound that accountable safety (§8) and the weak-subjectivity period (§9) assume. Anyone with a large key could set it up by going offline.
- **#15 (review M4):** dormancy waited for an empty exit queue, and returns for an empty activation queue, so a steady flow of exits or new stake could hold them back without bound.

## Decision (option 1 for both)

- Returns from dormancy spend only a `return_credit`, and validators going dormant only a `dormancy_credit`. A queue's leftover passes to its moves' credit once the queue is empty, and the queue's own credit is then 0. A move's credit is capped at one epoch's churn when no move waits on it.
- **Guard:** once a validator (not burned) has waited `move_wait_epochs` (4) epochs to go dormant or return, that move's credit gets, before the queue's, the smaller of half the epoch's churn and what the validators due still need beyond the credit they have.
- The committed finality state gains `return_credit`, `dormancy_credit` and each validator's `wait` (format change, new genesis blocks).

## Consequences

- Credit saved for a waiting move is never spent by exits or activations (test `credit_saved_for_a_large_dormancy_never_bursts_exits`: under ADR 0076's rule eight exits left in one epoch, now one an epoch).
- A steady flow can't hold a move back for good (test `steady_exits_cant_hold_dormancy_back`: without the guard an offline validator waited 19 epochs behind the queue, with it 4 plus two of half churn).
- During a single unstake wave, dormancy no longer waits at all if the idle queue left credit (test `a_mass_unstake_neither_holds_dormancy_back_nor_speeds_up`).
- Exits and activations lose up to half their churn while a move has waited long, but no more than the waiting validators still need. With E1, offline delegated stake is expected: on mainnet's churn a 10% offline share takes about 1,000 epochs (14 days) to drain, and an exit wave meanwhile can run at as little as half speed, about doubling withdrawal waits. Never starvation: a queue always gets at least half its churn. Listed for the outside reviewer (`finality.md` §13 item 9).
- Moves are walked longest waiting first (then by index), so validators that keep becoming due can't spend a large waiter's credit before it every epoch (found by the review of this ADR's build).
