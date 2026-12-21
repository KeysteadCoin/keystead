# 0056 — The 40% cap: when it applies, and a slow-block escape

Date: 2026-10-21 · Status: **decided, not built** (owner: "4a yes; measure the escape from the parent timestamp, add a fake-timestamp test, write an ADR"). Changes the project's "Mining & chain security" rule and settles `multi-algo.md` §12 question 2. Spec: `docs/spec/multi-algo.md` §7 (draft; built with multi-algo in P5-4).

## The problem

The cap as the project summary first stated it: "No single algo may produce more than 40% of the last 100 blocks", active "when at least 3 algos have each produced at least 1 block in the last 1,000 blocks". The first independent review of `multi-algo.md` found two flaws:
- **One cheap block switches it on.** A single block on a third algorithm, mined at that algorithm's minimum difficulty, activates the cap for 1,000 blocks.
- **It can halt the chain.** If algorithms leave while the cap is on, the ones left can't produce more than 40% each. With two left (80% between them), or one (40%), most blocks become invalid and the chain stops until the 1,000-block window clears, which it never does if nothing can be mined.

## Decision

1. **When the cap is in force.** For a block `X`, look at its 100 ancestors (`X` itself not counted; genesis excluded). The cap is in force when **at least 3 algorithms each have at least 10 blocks** among them. Cancelled and timed-out blocks count like any other.
2. **The rule** (unchanged): while it is in force, a block `X` of algorithm `a` is invalid if more than 40 of `X` and its 99 ancestors are algorithm `a`, unless it takes the escape.
3. **The escape.** A block is exempt from the cap when its timestamp is at least `cap_escape_secs` = **600 s after its parent's timestamp**. It is measured between the two header timestamps, never against a node's clock, so every node agrees. **An escape block adds no work** to its chain in fork choice.

## Why

- **Switching on takes real participation.** 10 of every 100 blocks on a third algorithm, with that algorithm's own difficulty rising as it does, not one cheap block.
- **The chain can't halt.** If algorithms leave, a block can always come at least every 10 minutes through the escape. After about 60 such blocks (about 10 hours at worst), the window no longer shows three algorithms in use, the cap switches off, and normal blocks resume.
- **The escape gives an attacker nothing.** An escape block adds no work, so using it to dodge the cap on a private branch doesn't help that branch win fork choice. It is the same principle as late blocks adding no work (ADR 0054).
- **Why the parent's timestamp.** It is the only reference every node shares. A miner can stamp a block up to `max_future_secs` ahead of real time, but a fake timestamp only makes the escape block weightless, and the next block's LWMA sees the stretched gap.

## Effects

- The "Mining & chain security" rule changes (`docs/spec/multi-algo.md` §7): activation becomes "3 algorithms with at least 10 blocks each in the last 100", and the escape is added.
- **Its required test still stands:** one algorithm for 5,000 blocks, then the other three join; the chain never halts, and the cap switches on as defined.
- **New parameter:** `cap_escape_secs` = 600 on every network (`multi-algo.md` §10).

## Tests (with P5-4)

- **The three scenarios:**
  - one algorithm for 5,000 blocks, then all four;
  - four algorithms, then two leave;
  - three algorithms, then all but one leave.

  In each, the chain never halts, the cap switches on and off exactly as defined, and no non-escape block breaks it once active.
- **The activation boundary:** 9 blocks of a third algorithm among 100 doesn't activate the cap; 10 does.
- **Fake timestamps (owner's requirement):**
  - an escape block stamped exactly 599 s after its parent is refused when it breaks the cap, and one at 600 s is accepted;
  - a block whose parent carries a timestamp far in the future (within `max_future_secs`) can't take the escape by measuring from anything but the parent;
  - escape blocks stamped ahead of real time add no work, so a branch of them never outweighs one honest block;
  - median-time-past and `max_future_secs` still bound every escape block's timestamp.
- **Vectors:** the cap's in-force flag and verdicts for a fixed sequence of algorithms and gaps, from a separate implementation.
