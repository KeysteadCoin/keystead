# ADR 0097: Explorer's RandomX label, staking more as a new stake, and games for fun only

Date: 2026-10-29 · Status: **decided** (owner, 2026-10-29: open questions 1 and 3 of `docs/design/WIRING.md`, and the Games screen).

## Context

The wallet's coming-soon screens (`docs/design/WIRING.md`) raised three questions, and the prototype's Games screen had no definition. This ADR settles questions 1 and 3 and the Games screen. Question 2 (whether Rust accepts Meme Markets' Advanced-only token options from both modes or from neither) waits until Meme Markets comes off hold (on hold since 2026-10-26).

## Decision

1. **Explorer labels each RandomX block by its proof.** A RandomX block carries either its own work or a Monero merge-mining proof (multi-algo §8.3; parameters in ADR 0061, proof container in ADR 0068). Monero merge mining is already approved (`docs/design/monero-merge-mining.md`, ADR 0071), so this is a display rule, not a consensus change. The Explorer reads each block's proof and shows **"Native CPU"** or **"Merged with Monero"**. It never assumes either one for the whole lane. The same rule holds for SHA-256 and Scrypt blocks: native work or an AuxPoW proof under its parent chain.
2. **No top-up of an existing stake.** Each stake stays its own lock, as consensus has it now. "Add funds" on Earn means making a new stake, and the screen keeps its "Stake more: make a new stake" wording. There is no consensus change: the 10 KSTD minimum, the 1,440-block age and the Sybil rules apply to each stake as they do today, and a new stake starts its own age.
3. **Games are for fun only, with free chips.** The games are Texas Hold'em, blackjack, crash and quick games, played with chips that have no value.
   - **Chips can't be bought, sold, sent or turned into coins.** A free amount arrives daily. Chips have no on-chain presence: they are a balance kept locally or by the game relay.
   - **Games never touch the wallet's money.** Nothing links a table or a result to a payment: no buy-in, no "settle up", no payment request from a game. Payments in chat stay ordinary wallet use, with no game context.
   - **The terms of use say it outright:** no wagering real money on games.
   - **Real-value play is deferred behind a legal review**, the same way prediction markets were (ADR 0014). It stays off until the owner enables it after that review.

## Consequences

- **Explorer**, when wired: the block data it reads must include which proof a block carries. `getblock` doesn't report it today, so the `explorer_blocks` command (or `getblock`) gains a field such as `proof: "native" | "auxpow" | "monero"`. That is read-only and changes no consensus or wire format.
- **Earn:** nothing changes. Someone adding to their stake gets a second stake beside the first, with its own age, its own seats in the draw and its own unlock. The screen should say that the new stake starts earning once it is 1,440 blocks old.
- **Games, when built** (`WIRING.md`, Games):
  - **Shuffling between players** without a trusted dealer needs mental-poker cryptography, which we may not write ourselves (`docs/design/engineering-rules.md`, Security: "Never roll your own crypto"). Until an audited library exists, tables use a dealer running on the hosting player's app or a game relay, and the screen says so.
  - **Blackjack and crash** use commit-reveal randomness, so each result can be checked.
  - **Tables with friends** run over the existing encrypted chat relays.
  - **No game code may call a send, payment-link or swap path.** A test should guard that boundary.
- **Pending decisions:** `WIRING.md` question 2 stays open there. Games is settled here, so it is not listed among the open decisions.
