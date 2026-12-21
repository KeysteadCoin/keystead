# 0076 — Dormancy and returns wait for empty queues

Date: 2026-10-23 · Status: **superseded by ADR 0078** (its rule's saved credit could be spent in one burst of exits, and its wait had no bound; both found by the review of revision 8). Originally **decided** (owner: "#12: option 1", 2026-10-23). Settles the open question found by the f3 build review (H2). Written into `docs/spec/finality.md` revision 8, §2.

## Problem

Revision 7 drained validators going dormant from "what's left" of the exit credit, and returns from dormancy from what's left of the activation credit, every epoch. A validator cycling dormant → return → dormant takes its weight out of the exit credit whenever the credit reaches it, so the credit never builds up to a larger exit waiting at the head of the queue, and those coins never unlock. Returns can block activations the same way.

## Decision (option 1 of 3)

- Validators go dormant only once the exit queue is empty; returns happen only once the activation queue is empty. Exits and activations always come first, so dormancy and returns can never hold anyone's coins or stake back.
- A credit is capped (`min(credit, churn)`) only when nothing waits on it: its queue empty, and no dormancy or return waiting for it (review H1). Before, a validator larger than two epochs of churn could never go dormant or return.

Rejected: the literal reading (option 2: faster dormancy, open to the lock-up) and spending only credit above the queue head's amount (option 3: both walks move, but more rules and its own review).

## Consequences

Dormancy (owner decision F1) is slower while many people unstake at once: offline validators keep counting in the total until the exit queue clears, so justification needs two-thirds of a total that still includes them. A single wave delays it by the exit queue ahead of the validator, at one epoch's churn each: `ffg_state.rs`'s test `a_mass_unstake_delays_dormancy_until_the_exit_queue_clears` measures it (six 10 KSTD unstakes at 10 KSTD of churn an epoch delay an offline validator's dormancy from epoch 18 to 22, the epoch after the last exit), and the exits themselves are never held back. On mainnet's figures (`churn_min` against the active amount) a large unstake wave can delay dormancy by many epochs.

**Correction after the revision 8 review (M4):** that is not the worst case. Dormancy waits for an *empty* exit queue, so a steady flow of exits, or one very large stake at the head of the queue, can hold it back without bound; finality would then stall and recover only through the inactivity leak. Returns from dormancy have the same exposure behind a steady flow of new stake, which keeps honest validators out of the totals while newcomers activate. Whether to add a guard was left open (since settled by ADR 0078); until then this is a known trade-off, listed for the outside reviewer (`finality.md` §13 item 9).

**Also from that review (H1):** the cap rule above lets credit build up while a large validator waits, and an exit or activation wave can then spend the whole build-up in one epoch, beyond the churn bound that §8 and §9 rely on. Left open then; settled by ADR 0078. No format change beyond what f3 already built.
