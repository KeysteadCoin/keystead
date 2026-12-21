# BTC wallet (`crates/btc`)

Decisions: ADR 0011 (multi-asset self-custody), ADR 0016 #13 (BTC first), ADR 0069 #14 (no Electrum), ADR 0088 (BDK, compact filters, the swap HTLC). Parent design: `multi-asset-wallet.md`.

## Status: library built and reviewed once; wired into wallet-core and the app (ADR 0090 "Built")

The crate `keystead-btc` holds Bitcoin keys, the wallet, light sync and the swap HTLC. It has no UI code. wallet-core signs every Bitcoin transaction (`wallet/btc.rs`), only after its spending-safety sign-off in dollars: a payment is planned unsigned here (`plan_send`, `plan_bump`, exact fee known), counted, then signed (`sign_planned`) or given up (`cancel_planned`). The app (`app-core/src/btc.rs`) runs the light client and shows the wallet. Nothing here replaces those rules.

## Dependencies (pinned exactly)

| Crate | Version | Why |
|---|---|---|
| `bdk_wallet` (feature `rusqlite`) | =3.2.0 | Descriptor wallet, coin selection, PSBTs, change, and its own SQLite store. Shares the workspace's rusqlite 0.43, through `bdk_chain` patched in `third_party/` (its release pins 0.31). |
| `bdk_kyoto` | =0.18.1 | BDK's BIP157/158 light client (Kyoto, through `bip157` 0.7.0). Pre-1.0 and unaudited. |
| `bitcoin` | =0.32.102 | rust-bitcoin, the version BDK 3.2 uses: addresses, transactions, BIP-32, sighashes. |
| `miniscript` | =12.3.7 | Builds the HTLC script, checks it is sound, and builds its witnesses. |
| dev: `bitcoin` + `bitcoinconsensus` | =0.32.102 / 0.105.0+25.1 | Tests only: Bitcoin Core's script interpreter checks that every spend the crate signs is valid. Never shipped. |
| dev: `bip39` | workspace | Turns the BIP84 vector's mnemonic into its seed. |

`hex_lit` (pulled in by every `bitcoin` 0.32 build) is licensed MITNFA, a permissive MIT variant; `deny.toml` allows it for that one crate.

## Keys and derivation

- Input: the 64-byte BIP-39 seed wallet-core already makes from the recovery phrase (no passphrase). This crate never parses phrases.
- Path: BIP84, `m/84'/0'/0'` on Keystead mainnet, `m/84'/1'/0'` on testnet and regtest. Account 0 only. Receive keys `/0/i`, change `/1/i`.
- Descriptors: `wpkh([fp/84'/c'/0']xpub?/0/*)` and `?/1/*)`, where `fp` is the master key's fingerprint. These are also the BTC descriptor export of `multi-asset-wallet.md`.
- Verified against BIP84's own test vectors: the account xprv and xpub, and the private key, public key and address of `0/0`, `0/1` and `1/0`.
- `Bip84Account` is public data only (fingerprint and xpub). The wallet file stores only that.
- `AccountSigner` exists only while one send is signed. It answers a PSBT's key request only for `m/84'/c'/0'/{0,1}/i` under this seed's fingerprint. It is redacted in `Debug`. On drop it wipes its secret key and chain code; the master key is wiped as soon as the account key is derived.
- Limit: rust-bitcoin's `Xpriv` and `PrivateKey` are `Copy`. Copies made inside the library (during derivation and inside `Psbt::sign`) cannot be wiped by us. wallet-core's keys have the same limit.

## Networks

| Keystead | Bitcoin |
|---|---|
| mainnet | bitcoin |
| testnet | `TESTNET_BITCOIN_NETWORK` = **signet** (ADR 0089) |
| regtest | regtest |

Signet is the recommended choice because its blocks are signed by a known set, so the chain is stable and faucets work. testnet3 has block storms and testnet4 has few compact-filter peers.

## Fees (`fee.rs`)

- **Rate bounds:** `MIN_FEE_RATE` 1 sat/vB and `MAX_FEE_RATE` 1,000 sat/vB, for every payment and every HTLC spend.
- **Absolute guard:** `fee_limit(amount) = min(amount, max(100,000 sat, 2% of amount))`, in integer satoshis, rounded down.
  - The fee may never exceed the amount sent.
  - Up to 5,000,000 sat sent, a fee up to 100,000 sat is allowed.
  - Above that, up to 2%.
  - The check runs on the PSBT's exact fee **before signing**, so a refused payment is never signed.
  - For an HTLC spend the "amount" is what the spend pays out, value minus fee.
- **Override:** `HighFee::Allow` skips the guard. It is only for a choice the user has confirmed with the fee shown in large type.
  - Example: the review's case, 1,000 sat sent at 1,000 sat/vB, costs ~141,000 sat in fees and is refused without the override.
- **Estimate (ADR 0090 #10):** `estimate_fee_rate(&recent_block_avgs, min_relay)` is pure: the median of the first 6 rates given (newest first; for an even count the upper middle value), raised to the peers' minimum relay rate when that is higher, clamped to 1–1,000 sat/vB. The relay rate is what peers claim (BIP133 `feefilter`), so it counts only up to 2× the block median (at least 1 sat/vB), or up to 5 sat/vB with no block data: one hostile peer's huge feefilter cannot drag a claim to the ceiling. With no block data it returns the minimum (`max(min(min_relay, 5 sat/vB), 1 sat/vB)`): a guessed higher default could overpay badly, and an underpriced claim or refund is bumped. `sync::estimate_fee(&mut source)` fetches the inputs through the `FeeSource` trait and returns `FeeEstimate { rate, blocks }`; `blocks == 0` means the fallback was used, and the app should say the fee is a guess.
  - `KyotoSource` implements `FeeSource` with bip157's `Requester`: `chain_tip` and `get_header` for the last 6 block hashes, `average_fee_rate` for each (it downloads the whole block, checks its merkle root, and takes `(coinbase − subsidy) / weight`), each with a 20 s timeout (a block that does not come is left out), and `broadcast_min_feerate` (the highest BIP133 `feefilter` among connected peers).
  - On regtest bip157 subtracts the mainnet subsidy schedule, so the block averages read as zero and the estimate is the minimum. Fine for tests.
- **Bumping (RBF):** `next_bump(prev) = clamp(max(⌈prev × 1.25⌉, prev + 1 sat/vB))`, in integer sat/kwu. At 1,000 sat/vB it returns 1,000 sat/vB itself, which is not a bump, so the replacement is refused. The absolute guard applies to every bumped spend when it is built, so bumping stops at the guard unless the user allows more.

## API (`keystead_btc`)

- `Bip84Account::from_seed(&[u8; 64], Network)`, with `xpub()`, `master_fingerprint()`, `path()` and `descriptors()`.
- `bitcoin_network(Network)`.
- `parse_address(&str, bitcoin::Network)` checks the checksum and the network. The errors are `KeysteadAddress` (a KSTD address of any network), `Invalid` (ETH, other chains, typos) and `WrongNetwork { expected }`.
- `BtcWallet`:
  - `open(path, &account)` and `open_in_memory(&account)`. An existing file must hold this account's descriptors and network, or the call returns `WrongWallet`.
  - `receive_address()` gives the first unused receive address.
  - `balance() -> BtcBalance { spendable, unconfirmed_incoming, unconfirmed_change, immature }`. `spendable` (confirmed coins only) is the headline balance. Maturing mining rewards are `immature` and are never spent.
  - `transactions()` lists unconfirmed transactions first, then the newest. Each carries `Confirmed { height, block_time, confirmations }` or `Unconfirmed { last_seen }`.
  - `build_send(&seed, to, Amount, FeeRate, HighFee) -> SignedSend { tx, to, amount, fee }` spends confirmed coins only. The errors are `FeeRateOutOfRange`, `FeeTooHigh { fee, limit }`, `InsufficientFunds`, `BelowDustLimit`, `WrongSeed` and `Address`. It does not broadcast.
  - `build_send_with_data(.., data: Option<&[u8]>)` is `build_send` plus one zero-value `OP_RETURN` output of at most `MAX_DATA_LEN` = 80 bytes (an 83-byte script, Bitcoin Core's long-standing standard limit; more is refused with `DataTooLong` before anything is signed). A swap's lock carries its encrypted recovery note this way (ADR 0090 #4). `data_outputs(&tx)` reads the payloads back (each `OP_RETURN` followed by one push, or none); they are untrusted bytes.
  - `bump_send(&seed, txid, new_rate, HighFee)` replaces an unconfirmed payment of this wallet through BDK's `build_fee_bump`: the same recipients, amounts and data output, a higher fee taken from the change (or another confirmed coin). `new_rate` must be at least `next_bump` of the old rate (`BumpTooSmall { minimum }`); a confirmed payment (`AlreadyConfirmed`), a non-replaceable one (`NotReplaceable`) and an unknown txid (`NotInWallet`) are refused. The fee guard applies, measured on what goes to others. After broadcasting, `record_broadcast` makes the replacement win and the original drop out.
  - `checkpoint_at_or_below(height)` gives the block a swap watch starts from (below).
  - `record_broadcast(tx, seen_at)`, `apply_update(Update)` and `tip_height()`. An update that does not connect to the wallet's chain is refused (`WalletError::Update`) and changes nothing. A reorg that drops a payment's block takes its confirmation back. Both are tested.
- Amounts are `bitcoin::Amount` (satoshis) everywhere. There are no floats.

### Persistence

BDK's own SQLite persister uses one file per wallet and network, at a path the caller chooses. It holds the public descriptors, the transactions and the chain tip, and **no private keys**. It does hold the xpub, which reveals every address and the whole BTC history to anyone who can read the file (see Not done yet).

## Sync

### The trait and the source

- `trait ChainSource { next_update(); next_chain_update(); broadcast(&tx); health(); }` (`next_chain_update` defaults to the wallet's update alone; see Watching contracts).
  - `sync_once(wallet, source)` applies one update and returns `SyncHealth`.
  - `broadcast(wallet, source, tx, now)` hands a transaction to the source.
  - Tests use a fake source and open no connection.
- `KyotoSource` (`bdk_kyoto`) syncs headers plus BIP158 filters from ordinary Bitcoin peers. Filters are matched locally, and only matching blocks are downloaded. There is no Electrum or Esplora.
  - `new()` connects to nothing.
  - `start()` must run inside a Tokio runtime. Before it, both calls return `NotStarted`.
  - Dropping the source shuts the client down.

### Where a sync starts (`StartFrom`)

| Start | When | What it does |
|---|---|---|
| `JustCreated` | The recovery words were generated **in this session** | Headers only; nothing can have been paid to them yet. |
| `LastSync` | The wallet has synced before (tip > 0) | Carries on from its last block. |
| `Restore` | Any other case: restored words, or words not known to be new | Scans filters from `restore_checkpoint(network)`. |
| `RestoreFrom { height, hash }` | Advanced | Scans from a block the user knows is before the words' first use. |

- `StartFrom::choose(wallet, phrase_created_now)` picks the start. When unsure, the caller passes `false`: a needless restore costs time, while a skipped one hides coins.
  - Example: an existing KSTD user whose words were also used in Sparrow is restored, not treated as new.
- `restore_checkpoint` on mainnet is block **481,823**, the block before segwit activated. No BIP84 coin can exist earlier. Its hash is `000000000000000000cbeff0b533f8e1189cf09dfbebf57a8ebe349362811b80`.
  - The hash was checked on 2026-10-26 against bip157 0.7.0's own `segwit_activation` checkpoint, and against blockstream.info and mempool.space.
  - On signet, testnet and regtest the restore starts at genesis.
- A restore checks `RECOVERY_SCRIPTS` = 1,000 addresses per chain, and never fewer than the wallet's lookahead.
  - 1,000 is Bitcoin Core's keypool size and Kyoto's suggestion.
  - False filter matches cost about 0.25% extra blocks.
  - A mainnet restore scans roughly 470,000 filters, which is slow; the app must show progress.

### Peers and trust

- `KyotoConfig::for_network` sets `required_peers` to **3 on mainnet** and 2 on signet/testnet.
  - Mainnet with discovered peers refuses fewer than 3 (`TooFewPeers`).
  - Signet keeps 2 because few public signet nodes serve filters, and 3 often stalls sync. Two still detects one lying peer, and the coins have no value.
  - With `peers_only`, the user names their own nodes, and one is enough.
  - `peers_only` with no peers listed is refused (`NoPeers`).
- **What a light client can promise:**
  - On mainnet, headers carry proof of work, so peers cannot show a payment that is not in the real chain: they would have to mine it.
  - They can hide one. Kyoto takes filter headers once `required_peers` agree, and on disagreement it only disconnects. So the wallet **may be shown less than the truth, never more** (on mainnet).
- **Disagreement is a status, not a log line.**
  - A filter-header conflict sets `SyncHealth::PeersDisagree` for the life of the source.
  - The app shows "Bitcoin peers disagree: your BTC balance may be incomplete", and suggests the user's own node.
- **Warnings carry no peer text.** `take_warnings()` returns `LightClientWarning` values, a typed enum.
  - bip157's free-text errors become `PeerMisbehaved`.
  - The one conflict text, a constant in bip157, becomes `FilterHeaderConflict`. That string must be re-checked whenever the bip157 pin moves.
  - The kept list is bounded at 1,000.
- **Signet (Keystead testnet):** bip157 does not check signet's block signature. A peer can therefore forge "confirmed" blocks there. These are test coins only, but swap testing on testnet proves less than it would on mainnet.

## HTLC (swaps)

### Script

Descriptor:

```
wsh(andor(pk(CLAIM),sha256(H),and_v(v:pk(REFUND),LOCK)))
LOCK = after(height)   (absolute, recommended)  |  older(blocks)  (relative)
```

Witness script (checked byte for byte by a test):

```
<CLAIM> OP_CHECKSIG OP_NOTIF
    <REFUND> OP_CHECKSIGVERIFY <LOCK> OP_CHECKLOCKTIMEVERIFY   (or OP_CHECKSEQUENCEVERIFY)
OP_ELSE
    OP_SIZE 32 OP_EQUALVERIFY OP_SHA256 <H> OP_EQUAL
OP_ENDIF
```

- Claim witness: `[secret, claim_sig, script]`. Refund witness: `[refund_sig, <empty>, script]`.
- `HtlcSecret::from_slice` refuses any length but 32. It is redacted and zeroized, and `HtlcKey` is likewise redacted and wiped.
- `Htlc::new` refuses identical keys and locks outside 1..500,000,000 (heights only) or 1..65,535 blocks. Miniscript's `sanity_check` then confirms that every path needs a signature and that the script is non-malleable.

### Funding

`funding_in(&tx, expected) -> HtlcFunding` finds the one output paying the contract's exact `script_pubkey` and checks that it holds exactly the agreed value. It refuses:
- `NotFunded`: no output pays the contract.
- `AmbiguousFunding`: two outputs pay it.
- `FundingMismatch { expected, found }`: the value is not the agreed one.

Only `funding_in` makes an `HtlcFunding`, so a spend is always signed for the value the chain states. A spend signed for any other value fails, as a test shows.

### Spends

- `claim(&funding, to, fee_rate, high_fee, &secret, &key)` and `refund(&funding, to, fee_rate, high_fee, &key)` each build one input and one output.
- They refuse:
  - `SecretMismatch`: the secret's hash is not the contract's.
  - `WrongKey`: the key is not the contract's claim or refund key.
  - `WrongFunding`: the funding belongs to another contract.
  - `ValueTooSmall`: dust after fees.
  - `FeeTooHigh`: over the fee limit, without the override.
  - A destination on another network, and fee rates out of range.
- The fee is priced on the largest possible witness. Signatures are low-R ECDSA with `SIGHASH_ALL`.
- **Bumping:** `bump_claim(&prev, &funding, new_rate, high_fee, &secret, &key)` and `bump_refund(&prev, &funding, new_rate, high_fee, &key)` rebuild an unconfirmed claim or refund: the same input, the destination taken from `prev`'s one output, the same nLockTime and nSequence (they come from the contract, so a refund keeps its timelock; every spend's sequence signals RBF). They refuse `NotAReplacement` (`prev` is not a one-input, one-output spend of `funding`), `BumpTooSmall { minimum }` (below `next_bump` of `prev`'s rate, or less than `prev`'s fee plus 1 sat/vB of the new size, BIP125 rules 3 and 4), and everything `claim`/`refund` refuse, including the fee guard. Tested with `bitcoinconsensus` under both lock kinds, bumped twice.

### When the refund can be mined (`refund_first_block`)

- **`after(h)`:** the refund carries nLockTime = h. A transaction is final only in a block whose height is **greater** than its nLockTime (Bitcoin Core `IsFinalTx`), and CLTV requires nLockTime ? h. So the earliest block is **h + 1**, and the refund enters mempools once the tip is at h.
- **`older(n)`:** the refund carries nSequence = n. By BIP 68 (Core's `CalculateSequenceLocks`) it can first be mined at **F + n**, where F is the height of the funding's block. The result is `None` until the funding confirms.

**Recommendation: absolute `after()`.** BIP 199 and the established swap tools use it, because the deadline is fixed before either side funds. A relative lock starts only when the funding confirms. It is offered because Keystead's own spend conditions have only relative locks (Open Decision #13).

### Secret extraction

`extract_secret(&tx) -> Option<HtlcSecret>` scans every input whose witness ends in this contract's script for a 32-byte item that hashes to `H`. It returns that secret, or `None` for refunds, unrelated transactions and other contracts.

### Tests

The tests use Bitcoin Core's interpreter (`bitcoinconsensus`, all pre-taproot rules including CLTV and CSV). It covers script rules, not mempool policy.
- Valid: a claim with the right secret, under both lock kinds, and a refund at the lock.
- Invalid:
  - a swapped preimage;
  - a 33-byte preimage, which only `OP_SIZE` stops;
  - a refund one block early, for each lock kind;
  - a refund with a final nSequence;
  - a refund with a wrong key, or no signature;
  - a spend signed for a value the funding output does not hold.

### For swaps: what the swap layer must check

M4 is deferred to the swap wiring step: counterparty funding verification, watching the HTLC, and acting on a revealed secret. When that is built, it must check:

1. **The counterparty's contract is the agreed one.** Rebuild the `Htlc` from the agreed hash, keys and lock, and compare the descriptor or `script_pubkey` exactly. Never trust an address or script the other side sends.
2. **Exact funding.** `funding_in(tx, agreed_amount)`, so the right script holds exactly the agreed value in a single output.
3. **Depth.** The funding transaction is confirmed to the agreed depth, as seen through a source whose `health()` is `Ok`. Prefer the user's own node (`peers_only`) for swaps: a light client can hide a payment, though on mainnet it cannot invent one.
4. **Time left.** At the moment of acting, check how many blocks remain before the refund opens: `refund_first_block(funding_height) - tip`. The deadlines must be ordered with margin. The side that reveals the secret must have its claim mined before its own refund opens. The other side's refund must open well after that, so the counterparty has time to see the secret and claim.
5. **Watching for the secret.** Watch the counterparty's claim of our contract, and take the secret with `extract_secret(&claim_tx)`, which is built and tested. Then claim on the other chain before its refund opens.

### Watching contracts (`watch.rs`, ADR 0090 #4)

Neither swap lock is an address of the BIP84 wallet, so the wallet's filters never match them. Each watched contract gets its own watch-only BDK wallet over the one descriptor `Htlc::descriptor()` (checked to give exactly the contract's `script_pubkey`), and bdk_kyoto syncs all of them with the wallet through one light client (`build_with_wallets`): the same peers, filter-header checks and `SyncHealth`.

- `HtlcWatchList::new(network)`, `watch(htlc, start)`, `unwatch(&htlc)`, `get(&htlc)`, `iter()`, `apply_update(id, update)` and `record_broadcast(&tx, seen_at)` (our own lock, claim or refund shows before it is mined; each contract keeps it only if it pays or spends that contract). At most `MAX_WATCHED_HTLCS` = 256; another network is refused (`WrongNetwork`), and so is a start block not on this network's chain (`BadStart`).
- `WatchedHtlc` queries:
  - `funding(expected) -> Result<Option<WatchedFunding { funding, height }>>`: the earliest transaction for which `funding_in` accepts the agreed amount. If only wrong payments were seen, the earliest one's error. `height: None` means not confirmed (recorded by us, or its block reorged away); the swap counts only confirmed fundings, to its depth.
  - `spends() -> Vec<WatchedSpend { tx, height }>` (earliest first) and `secret()`, which runs `extract_secret` on them.
  - `tip_height()`.
- **Start:** `watch` takes the block to start from, from `BtcWallet::checkpoint_at_or_below(height)`. It must be at or before the funding's block: a spend is matched only against funding outputs the watch has seen. Use the block before the swap was set up.
- **In memory only.** A watch holds nothing that is not on the chain or in the swap records. On start the app rebuilds the list from its encrypted swap records, and the light client rescans from the earliest start. Swaps last hours or days, so the rescan is short, and nothing new has to be stored or encrypted.
- **Sync:** `KyotoSource::new_watching(&wallet, &watch, config)` builds the multi-wallet client (with nothing watched it is `KyotoSource::new`). bdk_kyoto fixes its wallet set when built, so after `watch`/`unwatch` the app drops the source and builds a new one: it reconnects and rescans from about 7 blocks before the earliest start. bdk_kyoto syncs several wallets only "from the last checkpoint", so watching needs `StartFrom::LastSync` (`WatchNeedsSyncedWallet` otherwise): a restore or a first sync runs alone first. Updates come through `ChainSource::next_chain_update` (`ChainUpdate { wallet, watched }`) and `sync_once_watching(&mut wallet, &mut watch, &mut source)`. A watching source refuses plain `next_update` (`SyncError::Watching`) instead of dropping the contracts' updates.
- **Limit: blocks only.** Compact-filter sync learns of a transaction once it is mined. The counterparty's claim, and the secret in it, is seen at its first confirmation, not while it waits in mempools. The swap's deadlines must leave room for that (the side that learns the secret needs time after the claim confirms).

## Not done yet

- **Passing whether the phrase was created this session** (for `StartFrom::choose`): the app passes `false` (a needless restore costs time; a skipped one hides coins).
- Done: wiring into wallet-core (signing there, after the dollar sign-off), swap keys (`m/44'/coin'/0'/6'/n'`, ADR 0090 #3), the swap protocol's checks (M4: the watcher in `app-core/src/swaps.rs`), and the bump schedule (3 blocks, sooner near a deadline).
- **Encrypting the BTC wallet file** (it holds the xpub, so the full history), or keeping it inside the wallet's encrypted store.
- **A live Kyoto run:** no test touches the network. Sync against signet and regtest peers (restore from the checkpoint, reorgs, a peer serving wrong filters) needs an integration run before testers use it.
- **CPFP, coin control, labels and the descriptor export file.** (Fee estimation, RBF bumping, data outputs and contract watching are built; see above.)
- **Review:** key-handling code; a first separate review found no Critical or High issues. `bdk_kyoto` and `bip157` are pre-1.0 and unaudited, so their correctness (filter-header checks across peers) is trusted, not verified here.
