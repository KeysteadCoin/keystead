# Release checkpoints

Every release ships a recent checkpoint and minimum chain work in its network's parameters: `assumed_checkpoint` (header-v4 §4.1) and `min_chain_work` (ADR 0072), in `crates/consensus/src/params.rs`. A node refuses a branch that leaves the checkpoint (`crates/node/src/presync.rs`), and header sync ignores a chain with less work than the minimum. Light clients start from the checkpoint. A mainnet launch gate; ADR 0066 #5.

## Cadence

- **Until block 20,160** (stake voting starts, ADR 0036/0042): a new checkpoint in **every release, and at least weekly**, even without other changes. Before 20,160 the chain runs on proof of work alone, so a recent checkpoint is what stops a private branch from rewriting old history (ADR 0066).
- **After 20,160:** one with every release.

## Producing one

On a fully synced node of the network being released (the seed node, for example):

```
kstd-cli --network mainnet getreleasecheckpoint            # the default height
kstd-cli --network mainnet getreleasecheckpoint 20160      # a chosen height
kstd-cli --network mainnet --snippet getreleasecheckpoint  # only the Rust to paste
```

- **Height:** always the first block of a voter period (a multiple of 144 on mainnet and testnet). The default is the latest one that is **final**; while nothing is final yet, the latest one at least **100 blocks below the tip**. A height that is neither final nor 100 deep is refused, and so is one off a period start or above the tip.
- **`final`** in the reply says whether the height is covered by a finalized checkpoint. Prefer a final one whenever finality exists.
- **The reply** gives the height, block hash, the stake root governing that period (the one fixed at the period before's first block, as `getstakeroot <height − 144>` reports it), the coins the block's coinbase issued, the chain work at that block (also used as `min_chain_work`), and `rust_snippet`: both fields written exactly as `params.rs` writes them.
- **Cross-check** on a second node run by someone else, or at least on both seed nodes: the replies must be identical. A mismatch means one of them is on another branch; stop and find out why.

## Putting it in a release

`crates/consensus/src/params.rs` is a consensus file: **the owner makes this edit**, not an automated tool or another contributor. Replace the network's `assumed_checkpoint: None,` and `min_chain_work: U512([0; 8]),` lines (or the previous release's values) with the snippet, then run the consensus and node tests (`cargo test -p keystead-consensus`, `cargo test -p keystead-node --test presync`) before building the release. Record the height and hash in the release notes, so anyone can check them against their own node.
