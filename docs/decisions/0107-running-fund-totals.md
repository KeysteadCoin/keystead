# 0107 — Running fund and stake totals in chain state

Date: 2026-11-04 · Status: **built** (2026-11-04, a mainnet launch gate; closes ADR 0034's known gap "The chain-wide figures cost the node a full coin-set scan once per block ... Before mainnet, keep running fund totals in chain state").

## Context

`Node::chain_stats` (the `ChainStats` reply light clients and the wallet's overview read: the dev fund's and LP fund's coins, the staked total) scanned the whole coin set twice per new tip, once per fund, plus the stake index. Any peer could trigger it once per block. On a chain years old the coin set has millions of entries.

## Decision

- `Chain` keeps `FundTotals { dev_fund, lp, staked }` in the `Meta` column (`fund-totals`), changed in **the same atomic write** as the coin set: for each coin a commit changes, the totals lose what the coin held before (read from the store before the write) and gain what it holds after. Only coins a fund *holds* count (an extension output naming a fund's lock is anyone's to spend, ADR 0047, as before); `staked` is every locked stake, as `Chain::stakes()` summed.
- `chain_stats` reads the running totals; it still caches per tip because the staking rate reads the voter snapshot.
- **No format change.** Node bookkeeping only: nothing committed (no root, header or hash) changes, no `CHAIN_FORMAT` or protocol bump. A store from before has no `fund-totals` key and gets it from one scan when it is first opened (about 0.1 s at 200,000 coins), so the seeds' chain data needs no setting aside.
- The old path stays as `Chain::fund_totals_by_scan` for checks and tests.

## Tests

- Every node test that checks `utxo_total` (the supply invariant), every block mined by the voting tests (`mine_plain`, `mine_next`), every block of the finality tests' world, and every `mine_blocks` call now also asserts the running totals equal a full scan. That covers reorganisations, cancelled blocks and blocks that cancel their parent, restored stakes, unstaking, burns by finality evidence and their reorganisation away, restarts, and a dev-fund multisig spend. The burn tests also compare the totals between the two nodes.
- `state_survives_a_restart` deletes the key from a real RocksDB store and reopens: the scan gives the same totals, and they keep up afterwards.
- `regtest_dev_fund_is_the_documented_two_of_three_multisig`: after the fund's coin is spent, the dev total is exactly what it was plus the fee's 0.5% (the new block's share replaces the spent one).
- Mutation check: with the subtraction of a coin's old value removed, 4 of the chain-state tests fail.
- Node suite: 275 passed, 0 failed.

## Benchmark

`measure_fund_totals` (ignored; release build, RocksDB, 200,000 synthetic coins, 1% each for the two funds): **old path 253 ms per block, running totals 20 ns**; the one-time migration scan on open 109 ms.

## Separate review (2026-11-04)

No critical or high. Every `Utxo`/`Stakes` write was confirmed to go through `Chain::commit`'s overlay, plans can't go stale between planning and commit, and the per-coin rule matches the old scan exactly. Fixed:
- **M1:** the migration ran before the wrong-network check, so opening an old store as the wrong network saved totals worked out with the wrong fund locks. It now runs after the `WrongChain` check (`state_survives_a_restart` opens as testnet first and checks nothing was saved).
- **M2:** an older build running on the same store would move the chain on without the totals. They are now saved with the tip they belong to; at any other tip, opening scans again (`drifted_fund_totals_are_worked_out_again`).
- **M3:** totals that failed to add up stopped every commit with `Corrupt`. They are display figures, so the block is now written and a scan sets them right (the same test spends a fund coin against totals wrongly set to zero).
- **L1:** the rule-6 test (`choosefinal`, the deepest reorganisation a node makes) now checks the totals, and that both nodes agree on them.
- Left: L3 is a note only (the scan path counts stakes from the coin set; the stake index equals it, which `assert_stake_index_is_exact` checks).
