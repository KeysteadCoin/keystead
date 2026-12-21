# 0050 — Policies (inheritance) and witness versions (F1b)

Date: 2026-10-18 · Status: built, independently reviewed, findings fixed (decisions 4 and 7 changed by the review, with the owner's go-ahead: "go with your recommendations, fix the review findings then commit"). Owner: "go with your recommendations, plan F1b" then "start F1b" (ADR 0017 item 11, the typed spend condition, and the versioned spend condition among its upgrade hooks; `docs/design/wallet-safety.md` Part 4). Spec: `docs/spec/consensus.md` §3, §3.2, §3.3, §3.6, §9, §10.6, §10.7.

## Decision

1. **A policy is 1 to 4 branches, any one of which may spend.** A branch is an ordinary m-of-n spend condition plus a wait, `after:u32`, counted in blocks from when the coin was made (0: any time).
   - `branch_hash = Tagged("KSTD/branch/v1", after | condition)`.
   - The lock is `Tagged("KSTD/lock/v1", count:u8 | branch hashes in order)`. A policy address is an ordinary address; nobody can tell it from a single key's until it is spent.
   - A spend reveals only the branch used, its place, and the other branches' hashes.
   - **Inheritance** is two branches: the owner's key with no wait, and the heir's after N blocks (`wallet_core::inheritance_policy`).
2. **The wait is relative, and a `u32`** (about 8,000 years at 60-second blocks). Bitcoin's 16-bit relative lock would cap it near 45 days on our block time, which is why `wallet-safety.md` recommended absolute dates with refreshes. KSTD needs neither: any spend by the owner makes new coins, which restarts the wait. A coin the owner never touches needs an "I'm still here" re-spend before the wait ends; the app offers that in F1c.
3. **Signatures commit to the branch.** Branch spends sign `Tagged("KSTD/sighash/v2", … | index:u8)`, so the owner's signature can't be carried to a branch with the same keys and a shorter wait. The branch hash commits to `after`, so the wait can't be edited either. Direct spends keep sighash v1, so nothing already signed changes.
4. **Version 3 witnesses start with a witness version byte.** 0 is direct (today's witness); 1 is a policy branch; **2–255 are reserved** for soft forks.
   - A reserved witness carries a **program** (at most 1,024 bytes) and **data** (at most 16 items, 4,096 bytes in all), with an empty condition and no signatures. It opens the lock `Tagged("KSTD/lock/v{n}", program)`. Nothing else is checked, so a later upgrade can only add rules, like Bitcoin's unknown witness versions.
   - **Why the split (review):** the lock is fixed when the coin is made. If everything in the witness were hashed into it, nothing could change from spend to spend, and since a soft fork can only add rules, no future version could ever carry a signature. The data sits outside the lock, so an upgrade can put signatures and other per-spend proofs there.
   - **Node policy, not consensus:** a node neither relays nor mines a spend with a reserved witness. A block containing one is valid. No wallet pays to such a lock, and a spend of one is never relayed, so nobody's coins are taken before an upgrade activates.
   - This is the "versioned spend condition" upgrade hook of ADR 0017. It works within witnesses, so unlike extension outputs (ADR 0047) it is not limited to today's witness form.
5. **Version 2 transactions are unchanged,** and carry direct witnesses only (their encoding has no version byte). Spending a policy coin needs version 3.
6. **Policy coins are ordinary coins otherwise:** every kind rule applies, and coinbase maturity applies on top of a wait. The wait is not checked for extension coins, which have no witness check at all.
7. **A branch with a wait unstakes only back to its own lock (review).** Voting never spends a Stake coin, so the heir's wait keeps running while a living owner stakes. Without this rule the heir could unstake the owner's coins to themselves once the wait passed. Now every output of such an unstake must keep the Stake coin's lock. The Unbonding coins are new, so the wait starts again, and the owner can take them back first, **provided the wait is longer than the unbonding delay** (1,440 blocks on mainnet). The app must offer only waits of months or more (F1c). A branch with no wait (the owner's) unstakes anywhere. The app should still remind a staking owner to refresh before the wait ends (F1c).
   - **Residual cost (re-review):** once a stake is `after` blocks old, the heir can force it to unbond even while the owner votes: the owner loses staking income for the unbonding delay, and a heir who mines can keep a padded unstake's fee (at most `1,000 × size`, about 1 KSTD at the 100 KB limit). It is one shot per coin, since the heir must wait the full `after` again.
   - Staking rewards paid to a policy lock are ordinary new coins and pass to the heir on their own wait. F1c should not set `reward_lock` to the policy without saying so. Any later transaction that uses a Stake coin without spending it (delegation, registration, claims) needs the same care.

## Effect on existing chain data

This changes the version 3 encoding built in ADR 0047 the same day: a version 3 witness now starts with its version byte. Only regtest data from that day can hold version 3 transactions, and the wallet makes none yet; delete regtest data from before this change. Version 2 transactions, their txids, and every signature on them are unchanged. The `tx_v3` vector in `tests/vectors/tx_format.json` gained the `00` byte.

## Implementation

- **consensus (`tx.rs`):** `Branch`, `Policy` (`new`, `lock_hash`, `path`), `SpendPath` (`Direct`, `Branch`, `Reserved`), the `path` field on `Witness` with `Witness::direct`, `Witness::lock_hash`, versioned witness encoding, and `Tx::sighash_branch`. **`validate.rs`:** the structure rules in `check_tx`, the wait and the unstake rule in `check_tx_inputs`, and lock and signature checks by path. New errors `BadWitness`, `TooSoon` and `UnstakeLeavesPolicy`. The direct witness form, which leaves out the path, is no longer a public `Encode`/`Decode`: it is `Witness::encode_direct`/`decode_direct`, so a branch witness can't be written by accident in a form that reads back as direct (message signing uses it, and supports single-key addresses only).
- **node:** the mempool refuses reserved witnesses as `NonStandard` and uses the witness's lock for its cheap check.
- **wallet-core:** `inheritance_policy` (refuses a plan with no wait or with the owner as heir) and `sign_policy_input` (version 3 only, lock checked before signing). No wallet scanning, storage or UI yet: F1c.

**Tests:**
- **Vectors (`tests/vectors/policy.json`):** hand-written branch preimages for a two-branch policy (the heir's with a wait of 525,600), the version 1 witness's prefix and suffix around its condition, and a reserved witness with a program and data. The branch hashes and both locks were computed by a separate Python implementation of spec §2 and §3.6. The test checks the encoding byte for byte and decodes it back.
- **Consensus rules (`tests/chain.rs`):**
  - the owner spends at once; the heir is refused one block early and allowed on time;
  - a branch posing with another wait, a branch moved to another place, and a direct witness on a policy coin are refused;
  - with two identical branches (so the lock check passes either way), a signature made for one is refused in the other, as are a direct-form signature in a branch witness and another network's signature;
  - a branch with a wait unstakes only back to its policy's lock, still not before the wait; the owner's branch unstakes anywhere;
  - bad branch places, too many branches, and policy witnesses on version 2 are refused;
  - reserved witnesses open only their own program's lock and version; their data is free but bounded (16 items, 4 KB); they carry no keys or signatures;
  - a property test that the wait is exact, and that a policy spend's bytes, however edited, re-encode exactly when they still decode.
- **Node (`tests/policy.rs`):**
  - a policy coin is relayed and mined; the heir's spend is refused by relay and in a block until on time, then relayed and mined;
  - a reserved spend is refused by relay but valid in a block;
  - a reorganisation takes a policy coin and its spend away cleanly, and both are valid again on the new chain;
  - a reorganisation that mines the policy coin later makes a pending heir spend too early, and the mempool drops it.
- **wallet-core:** signing each branch, the version 3 requirement, a wrong key, a missing branch, another policy's coin, and degenerate plans.

## Not decided here

- How the app shows, creates and watches inheritance plans (F1c), including the "I'm still here" reminder and the heir's letter.
- Any rules for a reserved witness version. Each is a soft fork with its own ADR. **Requirement:** a version made standard must sign over all of its `data`. Data is outside the txid, so otherwise anyone could swap or pad it (changing the wtxid and size, which enables fee-rate pinning and mempool disagreement). Today this is safe: blocks commit to wtxids, and reserved spends are never relayed.
