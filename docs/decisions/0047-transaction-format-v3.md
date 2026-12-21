# 0047 — Transaction format version 3: extensions, data outputs, extension outputs (F1a)

Date: 2026-10-18 · Status: built, independently reviewed, findings fixed. Owner: "go with your recommendations, start F1a" (ADR 0017 items 12 and the upgrade hooks; limits as recommended: 8 extensions and 1 KB, one 80-byte data output per transaction, unknown kinds refused by node policy). Spec: `docs/spec/consensus.md` §3, §3.2, §3.3, §3.5, §4.5.

## Decision

1. **Transaction version 3 adds an extensions list** after `lock_time` in the stripped encoding, so the txid covers it, and every signature with it. Each extension is `type:u32 | data`.
   - At most 8 per transaction, with at most 1,024 data bytes in all.
   - Types are strictly ascending, so none appears twice and there is one order.
   - Version 2's encoding is unchanged, and it carries no extensions. Its encoding has no room for them, so each transaction has one encoding. Output kinds aren't tied to a version, though: a version 2 transaction may create data and extension outputs too.
   - A coinbase may be version 3 with extensions, under the same limits, so a later upgrade can give them a use there.
   - Versions other than 2 and 3 are refused.
   - No type has a meaning yet. A later soft fork gives one its rules.
2. **Output kind 3 is the data output.** It holds up to 80 bytes and no coin: amount 0, an all-zero lock, one per transaction, and never in a coinbase.
   - It never enters the coin set.
   - An input naming one is invalid.
   - It is not an item of the block filter.
3. **Output kinds 4–255 are extension outputs,** reserved for later upgrades. Each carries a payload of up to 64 bytes for the rules that will give it a meaning.
   - Until then, today's rules let anyone spend one. The witness must be well formed, but it isn't matched to the lock and no signature is checked.
   - Its amount counts like any other coin, but it is no part of an address's balance, a fund's total or proof of reserves. Those count only coins held under their lock (`TxOut::is_held`).
   - **Upgrade limit:** a later rule for an extension kind can only add checks within today's witness form: a well-formed spend condition and exactly `threshold` signatures. Anything more must travel in the transaction's extensions.
4. **Node policy, not consensus:** nothing that no upgrade has given rules is relayed or mined. This covers a transaction with any extension, one that creates an extension output, and one that spends an extension output. A block containing one is still valid, as Bitcoin treats its reserved upgrade versions. Nobody's coins are put where anyone could take them before an upgrade activates.
5. **The wallet never counts an extension output as its own,** since anyone may spend it. A data output is no coin at all. A stored one would be `Unusable`: in no total, never chosen.
6. **Data and extension outputs carry private fields** (`DataBytes`, `ExtensionOutput`), made only through constructors that check the limits. Every value then has one encoding, even one built in our own code.
7. **Coming next (F1b):** the typed spend condition, which covers inheritance and a versioned condition. **With the header work (phase 5):** the block extension area, activation by signalling, the stake-snapshot root, the algorithm ID and the AuxPoW container.

## Implementation

- **consensus:**
  - `TxExtension` and `TX_VERSION_EXTENSIONS`, with limits in `tx.rs`;
  - `OutputKind::Data` and `OutputKind::Extension`, kept as fixed arrays so outputs stay `Copy`, with constructors that enforce the limits;
  - `check_tx` (versions, extensions, data outputs), `check_tx_inputs` (no spending a data output; no witness check for extension outputs), `spendable_at` and the filter items;
  - new errors `BadExtensions`, `BadDataOutput` and `SpendsData`.
- **node:** `MempoolError::NonStandard` and the policy above. The RPC names the kinds "data" and "extension".
- **wallet-core:** the scan skips extension outputs. **app-core and UI:** the raw-transaction view names the two kinds.

**Tests:**
- **Vectors (`tests/vectors/tx_format.json`):** written out field by field:
  - a data output and an extension output, both ways;
  - one transaction as version 3 (two extensions) and as version 2, with their stripped encodings, and the txid as the tagged hash of the stripped encoding;
  - two encodings over the limits, which are refused.
- **consensus:**
  - a data output carries a note, is valid in a block, never becomes a coin, isn't in the filter, and disconnecting restores the coin set exactly;
  - a data output with an amount, with a lock, twice, at 81 bytes, spent, or in a coinbase is refused, while 80 bytes is fine;
  - extensions: 8 of 128 bytes and none at all are fine; 9, 1,025 bytes, out of order, a type twice, any on version 2, and version 4 are refused; changing one invalidates the signature;
  - extension outputs: kinds below 4 aren't extensions and the payload is capped; anyone spends one with a made-up signature, but the witness form is still checked;
  - a property test: any version 3 transaction with extensions, a data output and an extension output reads back as itself and passes, and random bytes never make checking panic.
- **node:**
  - a data output is relayed, mined and paid, and never becomes a coin;
  - a transaction with an extension, or creating an extension output, isn't relayed but is valid in a block;
  - spending an extension output isn't relayed, but anyone may do it in a block, and the coins move.
- **Fuzz:** `consensus_decode` reads transactions, so it now covers the new formats.

## Review (independent reviewer; all fixed)

- **Medium**
  - **Extension outputs counted toward fund totals and balances.** Anyone mining a block could add a coin anyone may spend to the liquidity pool's lock, inflate its always-visible total and proof of reserves, and take it back later. **Fixed:** fund totals, `getbalance` and `listunspent` count only held coins. Tested at the node.
- **Low**
  - **Values with junk could be built in memory.** **Fixed** with private fields.
  - **The wallet labelled these outputs "Staked".** **Fixed** with an `Unusable` state.
  - **This ADR's wording on version 2, coinbase extensions and the upgrade limit.** **Fixed** here and in the spec.
  - **Weak property tests.** The random-bytes half rarely got past the first fields. **Fixed:** mutated encodings of version 2 and 3 transactions, any byte included, must re-encode exactly when they read.
  - **No reorg test.** **Added:** a block creating and one spending an extension output are taken away cleanly, and neither returns to the mempool.

## Effect on existing chain data

None. Version 2 transactions and output kinds 0–2 encode exactly as before, so existing regtest and testnet chains, wallets and stored coins are unchanged. A node from before this change refuses blocks containing version 3 transactions or the new kinds, which is a hard fork. That is acceptable before launch: no mainnet exists, and every node is rebuilt from this tree.
