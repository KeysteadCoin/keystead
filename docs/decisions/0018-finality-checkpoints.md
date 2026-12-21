# 0018 — Finality checkpoints

Date: 2026-10-14 · **Status: the one-round design below was NOT ADOPTED** (owner: "go with your recommendation, option 1"); it was replaced by Casper FFG, `docs/spec/finality.md` revision 8, built for the public testnet (see the addenda; `consensus.md` §4.8). Nothing in the one-round design is implemented, and its draft rules have been removed from `consensus.md`.

## Why this design was not adopted

A second independent review of the revised design (below) found:
- **Critical: one round of signing is not safe finality.** An attacker with majority hashrate and enough stake to vote its own blocks keeps a private branch. Honest signers sign checkpoint `C` on it; the attacker then releases a heavier honest-looking branch, honest nodes reorganise, and they sign a later checkpoint there. The attacker then includes the signatures it already holds in its private branch. Both branches end with final checkpoints at different heights, and nobody signed twice, so nothing is provable. Established designs need two rounds (Casper FFG: justify, then finalise when the next checkpoint is justified on top; or Tendermint-style locking) together with rules that make contradicting oneself provable (double vote, surround vote).
- **High: a stalled finality cannot recover.** The committee stays tied to old stake, so if over a third of it leaves, finality cannot resume without a hard fork. After the unbonding delay, keys of stake that has left (worthless to their owners) could finalise a fork.
- **High:** the assumed-checkpoint rule as written would stop a node syncing from genesis.
- **Medium:** fork choice depended on node policy, and the 86-double-signed-seats guarantee does not hold for branches that diverged inside a window.

**Direction (owner's choice, option 1):** adapt an established protocol, Casper FFG, rather than invent one. The design will be written as a full specification for an outside reviewer experienced in proof-of-stake consensus before mainnet.

**Signatures (owner's choice, B1): every stake signs, with BLS aggregation as in Ethereum.**
- New dependency: `blst`.
- A BLS key per stake, derived by EIP-2333, with a proof of possession checked when the stake is created.
- The stake output gains the key, which changes the transaction format before the freeze.

Rejected:
- a bounded set of about 128 signers (needs delegation, and concentrates finality);
- a sampled committee (weakens FFG's accountable safety to a probability).

**Draft specification: `docs/spec/finality.md`**, for internal and outside review.

**After the third review (owner: "go with your recommendations, b and pause"):**
- **N4(b) replaces N4(a): fork choice is by highest justified checkpoint, then work** (Ethereum's EIP-1011).
  - N4(a) let a heavier branch with lower justification become active. Honest signers then had to choose between being burned for contradicting their votes and being leaked away, so a hashrate majority could capture finality.
  - The project's security promise now reads:
    - final history cannot be reverted unless a third of finality stake provably double-signs and is burned;
    - recent history can be reorganised by two-thirds of finality stake or by majority hashrate.
- **Finality is paused** until an outside expert in proof-of-stake consensus has reviewed `docs/spec/finality.md` (revision 4).
  - Three independent internal reviews each found design-level problems, which is not enough assurance for this component.
  - The remaining agreed fixes are listed in its §12b.
  - Work moves to phase 2 wallet-safety items, which do not touch consensus.
  - Market deposit crediting and the wallet's "Final" label wait for finality.

**After the second review (owner: "go with your recommendation, a"; later replaced by N4(b)):**
- **N4(a): stake does not override proof of work on its own.** Justification ranks a chain first only if that chain has at least half the work of the heaviest chain since they diverged; otherwise work decides. This keeps "a rewrite needs majority hashrate and majority stake".
- Pure Ethereum ordering (justification always first) was rejected: early on, two-thirds of a 10,000 KSTD finality set is cheap to acquire.

**After the first review of the FFG draft (owner: "go with your recommendations"):**
- **D1: provable finality double-signing burns the stake.** A double or surround vote, proven by the signer's own signatures, burns the stake. This is the one exception to "no slashing of principal in v1". Burned coins are destroyed and never reissued.
- **D2: unstaking is tied to finality.** Unstaked coins can be spent only after:
  - the exit is final;
  - the stake has left the finality set;
  - an evidence window (`withdrawal_delay`) has passed.

  This is a change to `consensus.md` §3.4 rule 4.
- **D3: validators are finality keys, one per wallet account,** with weight equal to the sum of their stakes.
  - Each key is registered by a deposit signature that binds it to the stake's owner, so keys cannot be copied.
  - Each validator signs once per epoch in an Ethereum-style committee, which keeps per-block data small at any number of stakes.
- **Fixes from the review:**
  - no finality below a minimum validator set (an empty set used to finalise everything);
  - the registry reads only history whose bodies are fixed;
  - Ethereum's exact justification state and finalisation rules;
  - Altair-style inactivity scores, applied to weight;
  - unrealised justification in fork choice;
  - a published weak-subjectivity period;
  - bounded branch evaluation;
  - BLS checks and domains;
  - finality participation required for block-vote rewards.

---

The design as it stood before this decision follows.

Earlier status: design accepted by the owner, revised after an independent review of the spec ("go with your recommendations", twice). Design basis: ADR 0017 item 9.

## Decisions

1. **Interval: a checkpoint every 20 blocks** (`checkpoint_interval`; 5 on regtest), signed only while voting is active.
2. **Sign only when buried.** Signatures for checkpoint `C` are carried in blocks `C + 2` to `C + 20` (`checkpoint_depth`, `checkpoint_window`).
   - Honest signers wait for depth, so an ordinary one-block race is never mistaken for double-signing.
3. **Committee: 256 seats, drawn by stake weight with replacement. Final at 171 seats** (two-thirds).
   - Revised from 64 / 43, under which a 45% staker would have held two-thirds of the seats about once every 49 days.
   - At 256 / 171 that falls to about one checkpoint in 10^12.
   - Honest liveness: about 86% of checkpoints with 70% of stake online, and about 99.8% with 75%.
   - Up to about 36 KB of signatures per checkpoint, spread over 18 blocks.
4. **Seed: the chain's latest final checkpoint as of the block one interval before `C`.** It is fixed an interval ahead. The miner of that block, or the last signers before it, keep a choice between two known seeds; that is documented.
5. **Committee source: the voter snapshot governing votes on that final checkpoint.**
   - Every branch containing it shares it, so two conflicting final checkpoints always prove that at least 86 seats signed twice.
   - Until a real final checkpoint exists (the bootstrap), the checkpoint block's own voter snapshot is used.
6. **Signatures use the stake's existing voting key**; there is no new key type.
   - They are carried in a new list in each block, committed under the merkle root by an extra leaf present only when the list is non-empty.
   - Genesis keeps its hash.
7. **What "final" means:** a final checkpoint at `C` fixes every block up to `C`, and the contents of every block below `C`.
   - The wallet and the market treat block `b` as final once a checkpoint at `b + 1` or above is final, because block `C`'s own contents are decided by its child's votes.
8. **Fork choice:**
   - Never make active a chain lacking the release's **assumed checkpoint** or the node's own latest final checkpoint. **Finality is never reverted.**
   - Otherwise order by final height, then work, then length.
   - A competing branch's finality is learned by validating it without writing, only for bounded branches that carry signatures and fork above both checkpoints. Results are cached, and invalid branches are marked invalid.
9. **Weak subjectivity: each release ships a recent final checkpoint** (height and hash) in its network parameters.
   - This is the standard defence against long-range attacks: forks built from old history using keys of stake that has since been unstaked.
   - Nodes trust the release for that one starting point, which is published with the release.
   - Genesis is used until launch.
10. **Conflicting final checkpoints:** a node keeps its own, raises a loud alert, and leaves the choice to its operator through a node command.
11. **No extra reward for signers** (ADR 0017).
12. **Equivocation penalty, later stage:** the stake earns nothing and sits out committees for 10 voter periods. There is no slashing of principal.

## Review findings that shaped the revision

- **The first draft drew the committee from the checkpoint block's own voter snapshot.** On a private fork, an attacker with about 33–45% of stake mines at near-normal speed using its own backup votes. At a voter-period boundary the absence rule then removes every honest stake from that fork's snapshot, without any timeouts. The attacker's stake would own the committee, and "highest final wins" would pull honest nodes over. A snapshot shared by both branches (decision 5) closes this.
- **The first draft signed checkpoints at depth 0,** which turns natural orphan races into double-signing. That is fixed by decision 2.
- **A final block's own contents could still change** after it was final. Decision 7 says exactly what finality covers.
- **The seed was choosable by whoever completed the previous checkpoint's signatures.** It is now taken one interval earlier (decision 4), with the remaining choice documented.
- **Fork choice was order-dependent and open to denial of service.** It is now a defined order with bounded, cached validation (decision 8), plus the alert and operator command (decision 10).

## Known limits

- **Bootstrap:** until the honest chain has its first real final checkpoint, a private fork could finalise first and win. Ship an assumed checkpoint as soon as one exists after launch.
- **Stale committees when finality stalls:** if finality stalls for a long time, the committee still comes from the old final checkpoint's snapshot, including stake that has since unstaked. Weak subjectivity bounds how far back that reaches.
- **Committees are known an interval or two ahead,** so members could be targeted.
- **In a near-total staker outage, checkpoints stop finalising too** (ADR 0017).
- **Light wallets cannot check a committee** until a stake-snapshot commitment is in the header (format-freeze item, ADR 0017).

## Effect on existing chain data

The block encoding gains a list, so stored blocks from before this change cannot be read. The chain-format number is bumped, and old data is refused with a clear error. Genesis hashes do not change.

## Addendum, 2026-10-23: finality on the public testnet

Owner: "testnet should have finality so we can make sure the system works before mainnet goes live"; then "build now, review before mainnet".

- **Finality is built now, on `docs/spec/finality.md` revision 5,** and runs on the public testnet. The outside proof-of-stake expert review moves to **before mainnet** (as for `header-v4.md`). If it changes the block format, the testnet resets once.
- **E1. Finality is signed by each stake's own finality key, whatever its block votes do.** A stake delegated to a service node (ADR 0075) still signs finality with its owner's key; its weight leaks (never its coins) while the owner's wallet is offline. A node can never get a delegator's coins burned, keeping "delegation covers voting rights only". A delegated stake's block-vote reward does not depend on its finality votes (spec §7).
- **E2. Light clients check finality themselves,** as they check block votes: they track the finality registry and verify attestations, so "Final" means the same in light and full mode.

## Addendum 2, 2026-10-23: owner decisions after the review of revision 5

- **F1. Silent finality keys are dropped from the finality set** (weight only, never coins) after `ffg_dormant_epochs` epochs without a timely vote, and rejoin by voting again, both limited by churn. With E1, delegated stake is often offline for finality by design; without this, finality would stall, recover through the leak, and stall again.
- **F2. The divergence rule.** In fork choice, two branches are compared by justification only when they share the validator registry their justifications rest on (they diverged at or above both justified epochs' fixed-history frontiers); otherwise by work. This closes the private-fork exposure after an off period, not just at launch.
- **F3. A full-node wallet offline longer than the weak-subjectivity period warns and follows** the best chain, offering to load a checkpoint from a newer release, rather than refusing to sync.
