# Block explorer

Merged from the `EXPLORER.md` addendum on 2026-10-14. Decision: ADR 0012. Open questions: Open Decision #17.

## Review notes (2026-10-14)

- **The node has no transaction index today.** "tx-by-hash (via block location)" must be built; it is not something the node already has.
- **Light mode cannot verify finality or votes yet.** Re-running the checkpoint or voter draw needs the epoch's stake snapshot, and nothing in the header commits to it. Until a snapshot commitment exists (Open Decision #13), finality and votes in light mode are labelled "Shown by server, not verified".
- **Public notes on dev-fund payments** need a data output in KSTD transactions (Open Decision #13), or must live off-chain.
- Vote and checkpoint displays ("ranked ticket list", "47/64") follow whatever Open Decision #12 settles.


## Status: CONFIRMED design · not yet implemented

## Summary
A block explorer built into the wallet, so users never have to trust a third-party website to see what's on the chain. It's built as a shared `explorer` crate that powers both the wallet's Explorer tab and a public web explorer.

**Explorer code is read-only.** It never signs, holds keys, or builds transactions. It must not depend on `wallet-core`'s key-handling modules.

## Data sources by wallet mode

| Mode | Source | Trust |
|---|---|---|
| **Full node** | Local chain database, plus optional local indexes | Fully verified. Queries never leave the machine, so it's more private than any web explorer. |
| **Light wallet** | Service nodes, through the light-wallet API | Partly verified (see below) |

**Light-wallet verification rules:**
- **Verified:** block headers (header chain + PoW + finality checkpoints), and "this transaction is in this block" (Merkle proof against the header).
- **Verified for the user's own addresses only:** completeness of history, via committed block filters (`service-nodes.md` §4.1).
- **Not verifiable:** the complete history or balance of *someone else's* address, and aggregate stats computed by the server.
- Anything unverified is labeled in the UI: **"Shown by server, not verified."** Never show unverified data as if it were verified.
- **Privacy note in the UI:** looking up another address in light mode tells the server which address you're interested in. Show a one-line notice the first time, and spread queries across several service nodes.

## Indexes (full node)
- **Built in (always on):** block-by-height, block-by-hash, and tx-by-hash (via block location). Nodes need these anyway.
- **Optional "Enable explorer index" toggle** (off by default): address → transactions index and address balance index. Show the estimated disk cost before enabling, and build it in the background with progress shown.
- Indexes are rebuilt deterministically after reorgs. Explorer views of non-final blocks show a "may change" marker.
- Indexes live in a separate database from consensus data. Deleting or corrupting the explorer index must never affect node validation.

## What the explorer shows

**Standard**
- Blocks: height, hash, time, size, tx count, fees, miner reward outputs
- Transactions: inputs, outputs, fee, confirmations, block, finality status
- Addresses: balance and history (full node with index, or the user's own addresses in light mode)
- Mempool: pending tx count and fee levels (from the node's local mempool, labeled as "this node's view")

**Keystead-specific**
- **Mining lanes:** which algo mined each block (SHA-256 / Scrypt / RandomX / KawPow), whether it was merge-mined (AuxPoW / Monero-merged / native), live share per lane vs the 25% target, and per-algo difficulty
- **Staker votes:** the ranked ticket list for each block, which tickets voted, and approve/reject outcome. Mark blocks that were rejected by vote.
- **Finality:** latest finalized checkpoint, signatures collected (e.g. 47/64), and a "finality lagging" warning if checkpoints are failing
- **Staking:** current epoch APR, staked % of supply, Staking Reserve balance, eligible staker count
- **Service nodes:** registry, commission, delegated stake, degraded status, and the founder-operated label and share (`service-nodes.md` §4.6)
- **Dev fund & LP fund:** balances and **every payment in and out**, front and center on the network stats page. Link each outgoing payment to its public note, if one exists.
- **Supply:** issued so far vs the 21M cap, current subsidy, and next halving countdown (block height and estimated date)
- **Liquidity pool proof:** the latest proof-of-reserves/liabilities root posted on-chain, with a "verify my balance" button for the user's own account (`liquidity-pool-and-market.md`)
- **Prediction markets** (once enabled, `prediction-markets.md`): open markets, pool sizes, and resolutions

## Wallet UX
**Simple mode:**
- No Explorer tab.
- Each of the user's own transactions gets a **Details** view in plain words: "Sent 25 KSTD to … · Confirmed · Final" (or "Confirming, about N minutes"), with the block number and a "Show in explorer" button that's hidden in Simple mode.

**Advanced mode:**
- Full **Explorer** tab: search box (block height, block hash, tx hash, address), recent blocks, mempool, and network stats pages.
- Clicking any address, block, or tx anywhere in the wallet opens it in the explorer.

## Public web explorer
- The same `explorer` crate powers a public web explorer run by the project, backed by a full node with all indexes on.
- The web explorer is read-only and has no wallet functionality, logins, or connect-wallet buttons. This keeps phishing clones easy to spot: if a page asks for a seed phrase, it's fake.
- Publish its official URL in the wallet and release notes. The wallet links only to the official explorer.

## Security
- Treat all search input as untrusted: parse it strictly into one of four types (height, block hash, tx hash, address) and reject anything else. No free-text queries reach the database.
- Light-mode responses are hostile input: bound sizes, verify proofs before display, and time out slow servers.
- Never render server-provided text as HTML (labels, notes, memo fields). Escape everything.
- No automatic external links. Any link that leaves the wallet shows the full URL and asks for confirmation.

## Placement
```
crates/explorer/     # read-only query layer, indexes, light-mode verification
apps/wallet/         # Explorer tab (Advanced) + Details view (Simple)
apps/explorer-web/   # thin public web front end over crates/explorer
```

## Testing
- Index rebuild after a reorg matches a fresh full rebuild exactly.
- Light mode: a server returning a fake tx (bad Merkle proof) or fake header is rejected and the user sees an error, not the fake data.
- Unverifiable data always carries the "not verified" label in light mode.
- Search input fuzzing: no panic or crash on any input.
- Dev/LP fund page: totals equal the sum of all coinbase dev/LP outputs plus pool fee inflows, minus multisig spends.

## Open questions (ask before implementing)
1. Ship the address index toggle in v1, or full-node-only explorer without address lookup first?
2. Who hosts the public web explorer at launch, and where?
3. Should Simple mode ever get a lightweight "network stats" page (supply, APR, halving countdown)?
