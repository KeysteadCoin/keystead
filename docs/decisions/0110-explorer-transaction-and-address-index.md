# 0110 — The public explorer's transaction and address index

Date: 2026-11-06 · Status: **decided and built** (owner, 2026-11-06: "confirm (a)").

## The question

**Context (2026-11-01, the public API for keysteadcoin.com, `crates/explorer`):** the API answers blocks by height or hash and transactions still waiting to be mined, from the node's RPC. It can't answer an address (`/address/...`: balance, history) or a transaction already in a block (`/search/<txid>`): the node keeps no address index and no transaction index, and finding either means scanning the chain. Both answer 404 for now, after the input is checked, and the page says nothing was found.

**Options:**
- (a) **An index in `crates/explorer`, built from blocks the API reads over RPC** (txid → block, address → outputs and spends), kept on disk next to the API, followed through reorgs and cancelled blocks (ADR 0008), and rebuilt from the chain if lost. The node stays as it is; only the public server pays for it.
- (b) Optional indexes in the node itself (`-txindex`, `-addressindex`, as Bitcoin Core and Insight do), also usable by the wallet's Advanced-mode Explorer tab (`docs/design/explorer.md`).
- (c) Keep blocks and waiting transactions only until after the public testnet.

**Recommendation: (a)** before the public testnet: explorers are expected to find a payment by its ID, and it keeps index code out of consensus-adjacent node code. **Blocks:** nothing else; the website shows "nothing found" for those lookups until then.

## Decision: (a), an index in `crates/explorer`

The node stays as it is; only the public server pays for the index, and index code stays out of consensus-adjacent node code.

## Built (2026-11-06)

- **`crates/explorer/src/index.rs`:** a SQLite file of every active-chain block's transactions, outputs and spends, read from the node over its existing RPC (`getblockcount`, `getblockhash`, `getblock`). Each block is one SQLite transaction, and no RPC call is made while the file is locked.
- **`kstd-public-api --index <file>`:** a background thread follows the node every 5 seconds, 500 blocks a round while catching up. Without the flag, mined transactions and addresses answer 404, as before.
- **Cancelled blocks (ADR 0008):** a block's transactions cancelled by the next block's votes count for nothing. The flag is set again whenever a child is indexed; the node is asked only when the child carries at least 3 rejecting votes.
- **Reorganisations:** the index walks back from its top to where the node agrees and drops everything above. Deeper than 1,000 blocks (a testnet restarted from the same genesis), it rebuilds from genesis. An index of another format is rebuilt too.
- **Answers (`docs/design/public-api.md`):** `/search/<txid>` gives a mined transaction's height, confirmations, fee and outputs; `/address/<address>` gives the balance, transaction count and latest 50 transactions, each with its net change. An address no transaction touched is 404.
- **Dependencies:** `rusqlite` (the index file) and `hex` (block hex), both already in the workspace.
- **Tests:** `crates/explorer/tests/index.rs` (payments and spends, a cancelled block then the payment mined again, a reorganisation, a shorter chain, catching up in rounds, reopening from disk, the API with and without the index).

## Known gaps

- A stake burned by finality evidence leaves without a spend, so the index still counts it in its owner's balance.
- An address's list shows mined transactions only; one waiting to be mined shows once it is in a block.
- The index can be a few seconds behind the node: a transaction just mined may answer 404 for a moment.

## Consequences

This launch-checklist item is done. Deploying it is one flag on the public server (`--index /var/lib/keystead/testnet/explorer-index.sqlite`, say); the first start indexes the whole chain.
