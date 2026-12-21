# 0003 — Service nodes, standalone miner, Monero merge mining

Date: 2026-10-13 · Status: design accepted by the owner; nothing implemented. Full design: `SERVICE_NODES.md` (merged on 2026-10-14 into `docs/design/service-nodes.md`, `kstd-miner.md` and `monero-merge-mining.md`; see ADR 0015).

## Decisions

1. **Staking rewards pay the same 0.5% dev fund / 0.5% liquidity pool split as PoW rewards and fees.** This applies to every staking reward and is enforced in consensus.
2. **Service nodes instead of a masternode tier.** No new reward pool; nodes earn a consensus-capped commission on delegated rewards, taken after the dev/LP split.
3. **Delegation transfers voting rights only**, never spending rights.
4. **A standalone `kstd-miner` CLI** shares `crates/miner` with the wallet. It has no dev fee and never handles private keys.
5. **RandomX blocks may be merge-mined with Monero.** The accepted cost: Monero hashrate raises RandomX difficulty for casual CPU miners.

## Effect on existing code and chain data

None today. Phase 1 has no staking payouts, no RandomX, and no miner code. The staking budget currently accrues to the unissued Staking Reserve (ADR 0001), so the split applies when that budget is first paid out.

All three features need a block-format change (staking payouts, registration and delegation transactions, merge-mining proofs), so they are hard forks relative to `docs/spec/consensus.md` and must land before any public network.

## Revision, same day

The owner revised the design in response to review. Settled:

6. **Delegators are paid by accrue-and-claim** (a per-node reward accumulator plus claim transactions), not per-block outputs. Staking dev/LP amounts are added to the existing coinbase fund outputs.
7. **Proof of service is two-layer.** Only missed committee votes are consensus input; probe reports only rank wallet recommendations.
8. **Committed block filters** (`filter_root`) go in the block header, with a reserved field for a later UTXO-set commitment, so light wallets can detect a server hiding coins. This must land before the header format is frozen.
9. **Merge-mining tag uses a fixed chain-ID slot**, so one Monero proof cannot back two KSTD blocks.
10. **Monero seeds are validated from the KSTD chain alone:** valid for K blocks after first use, at most 2 at once. KSTD nodes run no Monero client.
11. **Bootstrap rules:** minimum self-stake is `clamp(0.05% × circulating supply, 100, 10,000) KSTD`; the concentration cap is `max(5%, 200% / active nodes)`; the 40% per-algo cap is active only once 3 algos are producing blocks.

## Open before implementation

Tracked as Open Decisions #8 to #11 (since settled in ADRs 0007, 0016, 0049, 0057 and 0061): the bracketed service-node and merge-mining parameters, miner scope, whether the APR clamp is gross or net of the 1% split, and how PoS voting starts when no stake exists.
