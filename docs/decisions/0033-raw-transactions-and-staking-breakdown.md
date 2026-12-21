# 0033 — Raw transactions and staking breakdown (Advanced mode)

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations, start slice C"). Roadmap phase 2, Advanced mode slice C, the last of three (A: Send controls, ADR 0030; B: Node tab, ADR 0032).

## Decisions

1. **Raw transaction view, in a transaction's Details (Advanced mode only).** "Show the raw transaction" reveals:
   - the size, version and lock time;
   - **what it spends:** each coin as `txid:vout`, marked "your coin" with its amount when it was the wallet's (other people's coin amounts are not stored here);
   - **what it pays:** each output's amount, address and kind (payment, stake, unlocking), marked "yours" for the wallet's own addresses, and a stake's reward address;
   - the whole transaction as hex, with "Copy hex" and "Save as a file".
2. **Read from this computer only.** It looks in three places, in order: the block at the height the wallet recorded, the node's queue, then the newest 10 blocks. The wallet's record can lag the node by a moment (just confirmed, or moved by a reorganisation or a rejected block). A match on the transaction ID is always the same transaction, wherever it's found. Nothing is fetched from anywhere else. If it isn't found, the view says to try again in a moment.
3. **Only the wallet's own transactions**, the ones its history knows. It is not a lookup for any transaction; the Explorer tab will be that.
4. **Only transactions already sent or received.** A signed payment that was never sent is never shown or exported, so the daily limit can't be bypassed by preparing a payment, exporting it, cancelling and broadcasting elsewhere (ADR 0030). The review screen shows a decoded summary, not the signed hex.
5. **Saving:** Rust asks where to save with the system dialog, suggesting `<txid>.hex`, then writes the hex itself. Closing the dialog saves nothing. Everything in the file is already public on the chain.
6. **Staking breakdown, on Earn by staking (Advanced mode only):**
   - each stake's ID, the block that locked it and the first block it counts from;
   - the network's total voting stake;
   - the yearly rate;
   - votes by the wallet's stakes since it was opened;
   - the stake age and unlock delay in blocks.

## Independent review

**No blocking issues.** The review confirmed the key guarantee by reading the code: a transaction reaches the history the view relies on only after a successful broadcast. Prepared payments, scheduled ones, failed broadcasts and dropped payments are never shown. A test now checks the prepared case directly. Fixed:
- **Stale records missed the transaction:** for a moment after it confirms, or after a reorganisation or rejected block. It now also looks in the queue and the newest blocks.
- **A stake's reward address wasn't marked as the wallet's** when it is.
- **Staking read the rate twice,** under two chain locks, so the rate and network stake could disagree. It now reads it once. The network stake says when voting has not begun.
- **Screen readers** now hear "Copied." and "Saved.": the status line stays mounted.
- **"Copy hex"** clears an earlier error.
- **Lookups** use a single-transaction lookup in the node's queue instead of copying all of it.
- **Test gaps:**
  - a prepared but unsent payment never shown or saved;
  - the payee's view ("not your coin");
  - a payment found before the payee's wallet caught up;
  - a stake output with its reward address marked as the wallet's.

## Advanced mode is now complete for phase 2

| Advanced mode's rules ask for | Where |
|---|---|
| Fee control, coin control | Send (ADR 0030) |
| Raw tx view and export | Details (this ADR) |
| RPC console, logs, peer list, sync details | Node tab (ADR 0032) |
| Staking breakdown | Earn by staking (this ADR) |
| Miner thread count | Mine (earlier) |

**Still to come:**
- **Miner settings beyond threads** (algorithm, intensity, pool URL, worker name) wait for multi-algorithm mining (phase 5) and pools (phase 6). *(2026-10-24: the GPU lane with its intensity, and the CPU lane switched apart from it, are built; pool URL and worker name wait for phase 6.)*
- **The Explorer tab** waits for its open decision (#17).

## Tests

- **app-core** (`the_raw_view_decodes_the_wallets_own_transactions`):
  - a payment waiting in the queue: inputs all the wallet's with amounts, the recipient output with its address and amount, the change marked as the wallet's;
  - the hex decodes back to the same txid;
  - the same hex once it is in a block;
  - a mining reward shown as spending nothing;
  - an unknown ID gives nothing and a malformed one an error;
  - saving writes the hex, and saving an unknown one fails.
- **Staking assertions** in the existing tests: the block locked in and counting from; the network voting stake equals the three test stakes.
- **UI smoke tests:**
  - the raw view absent in Simple mode, and its inputs, outputs, hex, size, save and hide in Advanced;
  - the staking breakdown absent in Simple mode and shown in Advanced.

## Effect on existing data

None. Nothing new is stored. No consensus change.
