# Plan: the testnet reset for "burns wait for finality" (ADR 0109)

Status: **plan, for the owner.** It applies once the branch `consensus/burns-wait-for-ever-on` is reviewed and merged. Nothing here has been done.

## What changes for a running network

| Item | Before | After | Effect |
|---|---|---|---|
| Finality state, committed by the stake root | `ever_on:u8` | `first_on`: `0`, or `1 \| epoch:u64` | A chain where finality **never** switched on encodes byte for byte as before. On a chain where it **did**, every stake root from the first state with `first_on` set changes, so new nodes refuse that block and everything after it. |
| Evidence validity | valid from the first stake | only once `first_on` is set, for votes targeting `first_on − 1` or later | A block carrying earlier evidence is now invalid. That is a restriction, so on its own it would be a soft fork. |
| Genesis blocks | — | unchanged on all three networks | `genesis_hashes_are_pinned` passes unchanged. |
| `PROTOCOL_VERSION` | 28 | 29 | Old and new nodes don't peer (peers must match exactly). |
| `CHAIN_FORMAT` (node store) | 24 | 25 | An old store is refused (`OutdatedData`), never misread. |
| Light client `STORE_FORMAT` | 12 | 13 | An old light store is refused and rebuilt from headers. |

So whether the public testnet must restart from genesis depends on one fact: **has finality ever switched on there?**

## Step 0: check the testnet (owner, 1 minute)

On seed1: `kstd-cli getblockchaininfo` and read `final_height`. Above 0 means finality has finalised, so it switched on. **0 doesn't prove it never did:** it can be on without having finalised anything yet (review, 2026-11-05). In that case, look at the finality state in the stake root, or simply assume Case A. Both cases end in the same restart below.

## Case A: finality has switched on (expected)

The current testnet chain is invalid under the new rules from the block whose stake root first commits `first_on`. **Restart from the same genesis.**

1. **Release:** build from the merge commit with `tools/release/build-reproducible.sh`, as for any release. Publish the hashes.
2. **Announce first** (website, testers' channel), at least a day ahead: "The testnet restarts on <date>: testnet coins and stakes start again from zero. Your wallet and recovery phrase are unchanged; your addresses stay the same. Update to <version>." Testnet bugs found so far stay on the bounty record (`SECURITY.md` §5).
3. **Seeds** (seed1 NJ, seed2 LA), each in turn:
   - stop `kstd-node`;
   - **move** the testnet chain folder aside (rename it, for example `chain.before-2026-11-reset`). Don't delete it: the owner removes it later;
   - install the new binary and start it. Seed1 resumes mining from genesis on all its lanes;
   - check `getblockchaininfo`: protocol 29 in `getpeerinfo`, height rising.
4. **Testers' wallets: nothing to do (owner, 2026-11-06, option (a)).** On testnet, `open_chain` sets the chain aside by itself when its stored format is exactly 24, the old testnet's (`TESTNET_RESET_FROM`, `apps/wallet/app-core/src/lib.rs`), as `chain.before-reset-<time>`. The wallet file stays untouched, and the wallet rescans by itself, as on regtest. Any other mismatch is still the `OutdatedData` error, and mainnet never sets data aside. Test: `the_old_testnet_chain_is_set_aside_by_itself`.
5. **Finality comes back:**
   - stakes have to be created again (4 validators and 1,000 KSTD on testnet, held for 8 epochs);
   - founder stakes first, so testers see it finalise within the first day;
   - check that `final_height` rises.
6. **Pool and helper nodes:**
   - `kstd-pool` ledgers on testnet refer to the old chain, so start a new ledger file (move the old one aside);
   - helper-node records have to be registered again.

## Case B: finality has never switched on

Every committed root on the testnet is unchanged, and no block before now can carry evidence that the new rule refuses. Only an evidence piece included before finality switched on would make a block invalid; check for one with `kstd-cli` on seed1 before relying on this. The chain itself survives, but the store and protocol bumps still force every node to sync again:
- upgrade **one seed** while the other still runs. The upgraded one sets its store aside, and needs a source on protocol 29 to sync from, which it doesn't have yet;
- so in practice Case B is also a fresh start, unless the old blocks are copied across with a one-off export and import tool, which doesn't exist (about a day's work to write and test).

**Recommendation:** treat both cases as Case A. A testnet restart is cheap now (few testers, no value at stake), and the finality spec already allowed one reset before mainnet.

Nothing else needs doing: the evidence pool and the vote pool's caches live in memory and start empty.

## Mainnet

No effect: mainnet has no chain yet. Genesis is unchanged, so `DECISION #71` and the key ceremony are unaffected.

## Checks after the reset

- Both seeds on protocol 29, in sync, and mining.
- After the stakes are created again: finality switches on (`final_height` > 0).
- One evidence test on the restarted testnet, optional: the founder's spare test key double-signs before and after the switch-on. Before, nothing is included; after, the burn appears in the explorer.
