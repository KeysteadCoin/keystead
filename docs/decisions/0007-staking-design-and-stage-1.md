# 0007 — Staking: design choices and stage 1 (locking and unlocking)

Date: 2026-10-13 · Status: design accepted by the owner; stage 1 implemented

## Decisions for all of phase 4

1. **Voters are chosen by a public draw from the previous block's hash** (Decred's method): exactly five eligible stakes, weighted by amount, computable by everyone. This replaces the earlier "VRF" wording of the project summary.
   - Why not a private VRF draw: with an average committee of five, the committee size becomes random and about one block in eight would have fewer than three possible voters and need re-mining. It would also add a second key type and a new cryptography library.
   - Accepted weakness: a miner can discard a block to re-roll the draw, at the cost of that block's reward.
2. **Missed votes are replaced by block timestamps, not wall-clock time.** Backup voters (the next stakes in the draw) become admissible when the next block's timestamp is at least 30 seconds past the voted block's, one more per further 30 seconds. A rule based on each node's own clock would make nodes disagree and split the chain.
3. **Parameters:** minimum stake 10 KSTD; a stake counts after 1,440 blocks; unstaked coins unlock after 1,440 blocks; epoch 1,440 blocks; checkpoint every epoch at two-thirds of eligible stake. Regtest uses 20 blocks for each delay and for the epoch.
4. **The 1%–35% limit applies to the gross reward.** Stakers receive 99% of it, so a staker's range is 0.99%–34.65%.
5. **Voting is in force only while at least 16 eligible stakes exist**, decided once per epoch from chain data. Below that the chain runs on mining alone and cannot halt for lack of voters.

These settle Open Decisions #1 (vote window, checkpoint interval), #2 (minimum stake, stake age) and #11.

## Stage 1: what was built

- **Output kinds.** Every transaction output is now Pay, Stake or Unbonding (spec §3.4). Transaction version is 2.
- **A stake has its own voting key**, separate from the key that owns the coins. The voting key can never move funds. This is what later lets a user delegate voting to a service node without handing over coins.
- **Unstaking is a two-step exit:** staked coins can only be spent into unbonding outputs, which become spendable after the delay. Staked coins cannot be mixed with others in one transaction, so the delay cannot be dodged.
- **New coins cannot be minted straight into a stake.**
- **Wallet:** stake and unstake transactions; staked and unlocking coins are tracked separately and never counted as spendable; voting keys come from their own hardened account of the recovery phrase (`m/44'/coin'/1'/i'`); a restored wallet finds its stakes and never reuses a voting key.
- **Node:** `getstakeinfo` reports staked and eligible totals.
- **App:** an "Earn by staking" tab, with a plain warning that rewards are not switched on yet.

## Still to build in phase 4

2. Voting: the draw, votes in blocks, the 3-of-5 rule, rejected blocks, the activation rule.
3. Rewards: the per-epoch rate, payouts, the dev and LP share, the Staking Reserve.
4. Finality checkpoints.

Until stage 3, **staking earns nothing**. The app says so on the staking screen.

## Effect on existing chain data

**All existing chain data is invalid again**: the transaction format changed, so the three genesis blocks were re-mined (spec §8). Wallet databases from before are detected and rebuilt automatically from the chain; the encrypted wallet file and its recovery phrase are unaffected.
## Changes after independent review

- **Unstake fees are capped in consensus** (spec §3.4 rule 6). The review found that a staker who also mines could drain a stake out through an oversized fee and collect it as a mining reward after 100 blocks, skipping the 1,440-block delay. The cap is 1,000 base units per byte, 500 times the wallet's normal rate.
- **Voting keys moved to a hardened path.** As first built they were ordinary siblings of the spending keys, so a leaked voting key plus the wallet's public account key would have exposed every spending key. Voting keys are the ones meant to live on always-online machines.
- **Wallet:** a transaction that is dropped before confirming now releases its coins instead of leaving them "pending" forever; a reorg under a pending unstake no longer counts the stake twice; a restored wallet moves past voting keys already in use; addresses used by a pending transaction are reserved.
- **Node RPC:** staked and unlocking coins are no longer reported as spendable, and each coin's kind is shown.

Noted for the voting stage: nothing stops two stakes sharing a voting key, so a vote must name the stake it is for; and anyone can create a stake locked to someone else's address with their own voting key (they give up the coins, so nothing is stolen, but the wallet will show it as the user's stake).