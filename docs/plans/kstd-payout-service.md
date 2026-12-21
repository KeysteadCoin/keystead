# Plan: a KSTD payout service for stock pool software, kstd-pool for third parties, and pool choice

Status: **accepted (owner, 2026-12-16)**: the plan as written, with every recommendation in §6 now the decision (Q10 answered differently: the official pool runs on mainnet from launch). Nothing here is built. It turns the owner's three pool decisions of 2026-12-16 into work:

- **(3)** A standalone KSTD payout service with a Bitcoin-compatible wallet RPC subset (`sendmany`, `getbalance`, `validateaddress`, `gettransaction`), so stock pool software (NOMP-family, yiimp and similar) pays KSTD unchanged. The operator's own key, encrypted at rest, never logged; a separate key-handling review.
- **(1)** Third parties may run `kstd-pool` on mainnet, with their own fee (default 0) and fee address. The consensus 0.5% dev / 0.5% LP coinbase outputs are unchanged; only the official pool's extra off-chain 1% is not applied.
- **(2)** Pool choice (DECISION #89): a signed pool list in Simple mode; any pool URL with a pinned TLS fingerprint in Advanced mode and `kstd-miner`. Recorded in ADR 0124.

Order: (3) and the pool operator guide first, then (1), then (2). None blocks genesis; the aim is (3) ready before T-72h.

Nothing here touches consensus, genesis, fund addresses or `docs/spec/`. The owner's questions are marked **Q*n*** and collected in §6, each now decided (owner, 2026-12-16); the reasoning is kept.

Read with: `docs/plans/pool-payouts.md` (kstd-pool's own payouts), ADR 0099 (PPLNS, threshold, who pays a batch's fee), ADR 0105 (testnet payouts and the hot key), ADR 0109 #75 (the helper node's encrypted key file), ADR 0118 (TLS stratum), `docs/design/merged-mining-pool.md`, and the pool operator guide (`docs/pools/merge-mining-guide.md`, on its own branch).

---

## 1. Why (3) is needed

A pool that already merge-mines Namecoin or Dogecoin can add KSTD as one more aux chain (`createauxblock`/`submitauxblock`, chain ID `0x4B53`). What it can't do today is **pay its miners**: `kstd-node` keeps no wallet, so there is no `sendmany`, `validateaddress` or `gettransaction`. Stock payment processors call exactly these. The only signers today are `kstd-pool pay` (tied to kstd-pool's own ledger) and the desktop wallet. Without a payout tool, an independent merged-mining pool on mainnet would have to write its own KSTD transaction code, which is the riskiest thing to leave to each operator.

## 2. The payout service (3)

### 2.1 Name and where it lives

- Binary: **`kstd-payout`**.
- Placement (**Q1**). Options:
  - **(a) A second binary in `crates/pool`** (`src/bin/kstd-payout.rs`, with its library code in `src/payout_service/`). Reuses `chain.rs`'s node client (`RpcChain`: `listunspent`, `gettxout`, `getmempoolentry`, `sendrawtransaction`, already hardened against malformed replies) and `payout.rs`'s batch builder. `pool` already owns "payouts" in the component table, and already depends on `wallet-core` for signing.
  - (b) A new crate `crates/payout`. Cleaner dependency set, but it would copy or move the node client and the batch builder.
  - (c) A binary in `wallet-core`. Wrong layer: `wallet-core` has no network server and shouldn't get one.
  - **Decided (owner, 2026-12-16): (a).** The smallest change, one batch builder for both payout paths, and no new crate.
- **No new cryptography.** Signing is `wallet-core`'s `sign_input` with its `SecretKey` (secp256k1, wiped on drop), as `kstd-pool pay` does. The key file reuses the helper node's encrypted format (Argon2id → HKDF-SHA256 → XChaCha20-Poly1305, `service_key.rs`, ADR 0109 #75) under its own magic and label (§2.6). No new dependency is expected; SQLite (`rusqlite`, already in the workspace) is the journal (§2.10).

### 2.2 Process model

Options:

| | Model | For | Against |
|---|---|---|---|
| **A** | **Thin service over `kstd-node`'s RPC**: coins from `listunspent`, inclusion from `getblock`, broadcast with `sendrawtransaction`. The node on the same host (loopback), as the pool software's own node. | Everything it needs exists in the node today. Validation stays in the node. Same model as `kstd-pool pay`, already reviewed. Small. | Trusts the operator's own node (as stock software trusts its daemon). The node has no txid index, so the service follows blocks itself (§2.9). |
| B | Embedded full node (as the desktop wallet runs one) | No second process | A second chain copy on the pool host beside the node the pool software needs anyway; heavy; much more code in the key-holding process |
| C | Light client (block filters, as the wallet's light mode) | No full node | Pools run a full node anyway for templates; filter sync adds code and a second source of truth |

**Decided (owner, 2026-12-16): A.** The node must be the operator's own, on the same host (loopback) or reached by `--rpc-bind` on a private network. The service checks at start that the node is on the configured network (`getblockchaininfo`), as `kstd-pool` does.

Node methods the service relies on: `listunspent <address>` (with `kind`, `coinbase`, `height`, `spendable`), `gettxout`, `getmempoolentry`, `getblockcount`, `getblockhash`, `getblock` (`txids`, `transactions_cancelled`, `confirmations`), `sendrawtransaction`, `getfinalityinfo` (for the optional `final` field). No node change is required.

**Pass-through (Q3).** Stock software usually has **one daemon endpoint per coin**, used both for templates/aux blocks and for wallet calls. Options: (a) operators point wallet calls at `kstd-payout` and mining calls at `kstd-node` (possible in yiimp, awkward or impossible in many NOMP forks); (b) `kstd-payout` forwards a fixed allow-list of read and mining methods to the node: `getblockchaininfo`, `getblockcount`, `getbestblockhash`, `getblockhash`, `getblock`, `getblocktemplate`, `submitblock`, `createauxblock`, `submitauxblock`, `getauxblock`. Nothing else is forwarded (never `stop`, `addnode`, `generatetoaddress`, `sendrawtransaction` from outside, or anything added to the node later). **Decided (owner, 2026-12-16): (b)**, the allow-list fixed in code and tested.

### 2.3 Network and ports

- `--network mainnet|testnet|regtest` (mainnet allowed: these are the operator's own coins; Keystead doesn't run it). Mainnet requires an encrypted key file (§2.6).
- Its own RPC port (**Q13**): decided (owner, 2026-12-16) **19340 / 29340 / 39340** (mainnet / testnet / regtest). Checked against the ports in use: node RPC 19332/29332/39332, P2P 19333/29333/39333, and Litecoin testnet's 19335.
- `--node-rpc URL` (default `http://127.0.0.1:<node RPC port>`), `--node-cookie PATH` or `--node-password-file PATH` (the node's `--rpc-password-file`).

### 2.4 Auth and transport

- **Loopback by default** (127.0.0.1 and ::1).
- **`--rpc-bind <private IP> --rpc-allow <net>...`**: the node's opt-in, with the node's own check (`check_private_rpc`: private ranges only, never 0.0.0.0, `::` or public; an allow-list required). Connections from elsewhere are closed before a byte is read. Plain HTTP, with the same warning as the node's guide: a private network or a VPN only.
- **HTTP Basic**, as Bitcoin Core: user and password. Two ways to set them:
  - a **cookie** written at each start to the data folder as `__cookie__:<64 hex>` (Core's format, so software that reads Core's cookie works), created private (`private_file::create_new_private`);
  - `--rpc-password-file` (at least 32 printable characters) for software configured once. With it, any user name is accepted, as the node does; **`--rpc-user`** optionally pins the user.
  - `Authorization: Bearer <secret>` accepted too, as the node does.
- Secrets compared in constant time. A failed attempt waits 250 ms before the reply (Core does the same), and failures are counted per source address.
- **The HTTP server.** The node's RPC server is the hardened one (pentest F-1/F-2: head limits, token before body, bounded body, connection budgets). Options (**Q12**): (a) extract its framing, auth and allow-list into `crates/common` as a preparatory step, the node's RPC and pentest tests unchanged and green, then use it in both; (b) copy the needed parts into the service. **Decided (owner, 2026-12-16): (a)**, one hardened server rather than two; done as its own commit before any service code, so the node's behaviour is checked to be unchanged.
- Limits: request head 8 KiB within 1 s; body at most **256 KiB** (a 500-output `sendmany` is about 40 KiB) within 30 s, `Content-Length` required; JSON-RPC batches of at most 16 calls (as the node). At most 4 connections served at once.

### 2.5 The RPC methods

JSON-RPC 1.0/2.0 as Bitcoin Core serves it: `POST /` (and `POST /wallet/<name>`, any name, for software that adds Core's wallet path), body `{"jsonrpc"?, "id", "method", "params"}`, params as an array **or** an object (named parameters, as Core). Replies `{"result", "error", "id"}`.

HTTP status (**Q9**): as Core, 200 on success, **500** with the error body on an RPC error, 404 for an unknown method, 401 for bad auth. (The node answers errors with 400; the service follows Core because stock software is written against Core.)

Error codes as Core: `-32700` parse error, `-32600` invalid request, `-32601` method not found, `-1` misc, `-3` wrong type, `-4` wallet error, `-5` invalid address or non-wallet transaction, `-6` insufficient funds, `-8` invalid parameter, `-25` refused by the node. Messages are plain text, at most 200 characters, never containing a secret.

#### Amounts

- **JSON numbers in KSTD with 8 decimals**, as Core does for BTC (1 KSTD = 100,000,000 base units, the same scale as satoshis).
- **Parsed exactly from the JSON text, never through a float**: the number's token is read as text (serde_json's `RawValue`, or `arbitrary_precision`) and converted to `Amount` base units by integer parsing. A string such as `"0.5"` is accepted, as Core does. Refused (`-3`): negative, zero for an output, more than 8 decimals, exponents, values above the 21,000,000 KSTD cap, anything not a plain decimal.
- **Written exactly**: replies print amounts as JSON numbers with exactly 8 decimals from integer arithmetic (raw JSON), never via `f64`. A property test checks parse(format(x)) == x for every amount.

#### `validateaddress "address"`

```json
{"isvalid": true, "address": "kstd1…", "scriptPubKey": "<hex>", "isscript": false,
 "iswitness": true, "witness_version": 0, "witness_program": "<64 hex>", "ismine": true, "iswatchonly": false}
```

- Valid means Bech32m, this network's prefix (`kstd`, `tkstd`, `rkstd`), version 0 and a 32-byte lock hash (`keystead_common::address::decode`). Another network's prefix is `isvalid: false` (with `error`: "address is for a different network"); a pool can then never pay a testnet address on mainnet.
- `ismine` is true only for the service's own address. NOMP-family processors check `ismine` on the pool address at start; this makes that check meaningful.
- **Faked fields:** `scriptPubKey` and `witness_program` are the 32-byte lock hash in hex (KSTD has no script); `iswitness: true`, `witness_version: 0` so software that branches on segwit treats it as a modern address. `isscript` is false even for a multisig lock (a lock hash doesn't reveal its condition). Omitted: `pubkey`, `hdkeypath`, `labels`.
- Invalid input returns `{"isvalid": false}` (not an error), as Core. Input over 128 characters is refused before decoding.

#### `getbalance ( "*" minconf include_watchonly )`

- Returns what `sendmany` could spend now: the address's **spendable plain-payment coins** (`kind == "pay"`, matured per the node, confirmed at least `minconf` and at least the service's floor, §2.8), **minus coins locked by a payout not yet confirmed**. Stakes, unbonding coins, data and extension outputs never count.
- The first parameter must be absent, `"*"` or `""` (Core's dummy); `minconf` default 0 as Core, but the floor of §2.8 applies anyway; `include_watchonly` accepted and ignored (no watch-only).
- Nothing beyond the number is returned (stock software uses it as is); `kstd_status` (§2.12) shows the immature and locked amounts.

#### `sendmany "" {"address": amount, ...} ( minconf "comment" ["address", ...] replaceable conf_target "estimate_mode" fee_rate verbose )`

- `dummy` must be `""` (Core's rule; `"*"` refused as Core does).
- **Duplicate addresses in the object are refused** (`-8`, "Invalid parameter, duplicated address"), as Core. This needs a parser that sees duplicate keys: `serde_json::Map` keeps the last silently, so the object is read as an ordered list of pairs. A test sends `{"a":1,"a":2}`.
- Every address validated as in `validateaddress`; at least 1 and at most **500 outputs** per call (**Q7**); the whole transaction at most `MAX_TX_SIZE` (100,000 bytes) and 500 inputs, else `-4` "Transaction too large" (the pool splits its batch, as with Core).
- `minconf` (default 1): inputs need at least `max(minconf, floor)` confirmations (§2.8).
- `comment`: kept in the journal only, never in the transaction. At most 256 characters, control and bidirectional characters stripped.
- `subtractfeefrom`: **Core's semantics exactly**: the fee is divided equally among the listed outputs, the remainder (at most one base unit each) taken from the first listed ones; any listed output that would fall to zero or below refuses the whole call (`-6`, "The transaction amount is too small to pay the fee"). Each listed address must be one of the outputs (`-8` otherwise). Without it, the fee comes from the change, as Core. (kstd-pool's own rule, fee by amount per ADR 0099 #3, is not used here: stock software books payouts assuming Core's behaviour.)
- `replaceable`, `conf_target`, `estimate_mode`: accepted when absent or null; an explicit value is refused (`-8`, "not supported by kstd-payout") rather than silently ignored. `fee_rate` (Core: sat/vB) maps directly to **base units per byte** and is honoured within the caps below. `verbose`: when true, returns `{"txid", "fee_reason": "fixed"}`.
- Fee: `--fee-rate` base units per byte (default: the node's minimum relay fee, 1 per byte), at most 1,000 per byte (kstd-pool's cap), and at most `--max-fee` per transaction (default 0.1 KSTD). Over a cap: `-4`, nothing signed.
- Returns the txid (64 hex).
- Calls are serialized: one `sendmany` signs at a time.

#### `gettransaction "txid" ( include_watchonly verbose )`

Answers for three kinds of transaction; anything else is `-5` "Invalid or non-wallet transaction id", as Core:

1. **Payouts the service sent** (`category: "send"`):
   ```json
   {"amount": -12.50000000, "fee": -0.00000312, "confirmations": 3,
    "blockhash": "…", "blockheight": 41022, "blockindex": 7, "blocktime": 1797000000,
    "txid": "…", "time": 1797000000, "timereceived": 1797000000, "comment": "…",
    "bip125-replaceable": "no", "trusted": true,
    "details": [{"address": "kstd1…", "category": "send", "amount": -2.5, "vout": 0, "fee": -0.00000312, "abandoned": false}],
    "hex": "…", "final": false}
   ```
   `amount` is the total paid to others (change excluded), negative as Core shows sends.
2. **Coinbases paying the service's address**: `category` is `"immature"` until 100 confirmations, then `"generate"`, and **`"orphan"` if the block is off the active chain or its transactions were cancelled by stakers** (`transactions_cancelled`). This is how NOMP-family processors decide a block's fate (they call `gettransaction` on the block's coinbase txid), so stock software then handles KSTD's cancellation correctly without knowing about it.
3. **Other payments received** by the address: `category: "receive"`.

Confirmations: as Core (1 in the tip block; 0 waiting; **-1 when conflicted**: a coin it spends was spent by another transaction). A payout whose block was cancelled is back in the mempool and shows 0 again (§2.9). Extra field **`final`**: true once a finality checkpoint covers its block (absent before finality is active). Unknown extra fields are ignored by Core clients.

`verbose` (Core's `decoded`) is not supported (refused if true); `include_watchonly` ignored.

#### Methods not offered (**Q4**)

- `sendtoaddress`: used by some stacks (MPOS-style) for single payouts. **Decided (owner, 2026-12-16): add it** as `sendmany` with one output (same checks, same journal), a few lines more. It was not in the owner's first list; the owner accepted it with the plan.
- `getnewaddress`, `getaddressinfo`, `listunspent`, `listtransactions`, `listsinceblock`, `getwalletinfo`, `getinfo`, `settxfee`: not offered until a real stack is found to need one in the compatibility test (§2.13). `walletpassphrase` / `walletlock`: answer `-15` ("running with an unencrypted wallet"), as Core does for an unencrypted wallet, which NOMP-family software tolerates; the key is unlocked at start (§2.6). `dumpprivkey`, `dumpwallet`, `importprivkey`, `signmessage`, `signrawtransactionwithwallet`: **never**, refused by name in a test.

### 2.6 The key

**One key, one address.** The pool's coinbase address (what templates pay) is the service's address. Change returns to it. No HD wallet and no seed on the server.

Making it:
- `kstd-payout init --network <n> --key payout.key`: a new random key (`SecretKey::generate`), written **encrypted**; the password asked twice at the terminal (echo off). Prints the address.
- `kstd-payout import --network <n> --plain payout.secret --key payout.key`: encrypts an existing plain key file (`kstd-keytool new-key`, as the testnet pool's), so a pool can keep its address. Removing the plain file is the operator's job; the command says so.
- No import from a recovery phrase, and no key ever in an RPC reply or argument.

The file (key-handling review):
- **The helper node's encrypted format** (`service_key.rs`, ADR 0109 #75): Argon2id with the keystore's settings (64 MiB, 3 passes), HKDF-SHA256, XChaCha20-Poly1305, the header (version, network, Argon2 settings, salt) in the associated data, bounded read (256 bytes), plain files refused on mainnet, password at least 8 characters.
- **Its own magic and label** (`"KSTD-PK"`, `KSTD/payout-key/v1`), so a payout key file never loads as a node key or the reverse. A node key can sign only votes and node records by design (ADR 0105); a payout key must never pass as one, and a node key must never be able to spend.
- Implementation: the file code in `service_key.rs` becomes a small generic module (`wallet-core/src/key_file.rs`) taking the magic and label; `ServiceKey` and a new `PayoutKey` (moved from `crates/pool/src/payout.rs` into `wallet-core`, which owns key handling) both use it. The existing known-answer vector for node key files must still pass unchanged; a second vector is added for payout key files. `kstd-pool pay` then uses the same `PayoutKey`, so a third-party kstd-pool on mainnet (§4) gets an encrypted key too.

Unlocking at start (**Q5**). Options:

| | Way | For | Against |
|---|---|---|---|
| a | Terminal prompt (echo off) | Password never on disk | No unattended restart |
| b | Environment variable `KSTD_PAYOUT_KEY_PASSWORD`, read once and then removed from the process (the helper node's pattern) | Works under systemd (`LoadCredential=` or an `EnvironmentFile` readable only by root) | The password is on the server's disk somewhere |
| c | `--password-file` | Explicit | Same as (b), and a flag that tempts world-readable files |
| d | OS keychain | Desktop-friendly | Servers rarely have one; untested on Linux servers |

**Decided (owner, 2026-12-16): (a) and (b)**, exactly as `kstd-node --service-node` does (one code path, `password_from_env_or_terminal`), with the guide showing a systemd unit using `LoadCredential=`. Honest about what it buys: on an unattended server the encryption protects the key file in backups, copies and stolen disks without the credential; it does not protect against someone who controls the running server. That is why the address should hold only a hot balance (§2.11).

Memory and logs:
- The password is `Zeroizing`, dropped right after the key is opened; the key lives only inside `PayoutKey` (no `Display`, a `Debug` that prints the address only, wiped on drop).
- Never logged: the key, the password, the RPC password or cookie, any `Authorization` header. A test runs every command and RPC method with a known key and password and checks neither appears in stdout, stderr or the log.
- The guide recommends disabling core dumps for the service (`LimitCORE=0`) and running it under its own user, with the key file readable by that user alone (created private).

### 2.7 Coin selection and change

- Spendable inputs: `kind == "pay"` **only**, `spendable` per the node (coinbases matured at 100), at the confirmation floor (§2.8), not locked by a pending payout. **Stake, unbonding, data and extension outputs are never selected**, even if the node were to call them spendable; a test lists each kind and checks none is spent.
- Largest first, ties by outpoint (deterministic; the same rule as `kstd-pool pay`), at most 500 inputs and `MAX_TX_SIZE`. The fee is iterated to the final size (as `build_payout` does).
- One change output back to the service's address when above zero.
- **Never spends unconfirmed coins**, including its own change: a second `sendmany` before the first confirms uses other confirmed coins, or answers `-6` insufficient funds. Pools retry on their next round.
- `kstd-payout consolidate [--coins N]`: merges the smallest coins into one (pools collect many small coinbases). Run by the operator, never automatically.
- The builder is checked against consensus' own input rules in tests (`check_tx_inputs`), as `kstd-pool pay` is.

### 2.8 KSTD specifics: maturity, cancellation, reorgs, stake

- **Coinbases**: spendable only once matured (100 blocks), which the node's `spendable` already enforces. A block's stakers can cancel its coinbase only in the next block, long before maturity.
- **Confirmation floor for other coins: 2** (**Q8**). A block's transactions can be cancelled by the votes in the **next** block (ADR 0008), so a coin with two confirmations is past that. Deeper reorganisations are majority-hashrate events; finality covers them once active. `minconf` can raise the floor, never lower it.
- **Payouts in a cancelled block** return to the mempool (the node puts them back); the service sees `transactions_cancelled` on the block it recorded, sets the payout back to 0 confirmations and keeps rebroadcasting it (§2.9). Its inputs stay locked.
- **Reorgs**: the service records the block hash and height for every transaction it tracks and re-checks them each poll (`getblockhash(height) == recorded hash`); on a change it rescans from the fork point.
- **The address may hold stake** (an operator staking from the pool address). Stakes are never spent and never counted in `getbalance`. The guide advises against staking from the payout address.

### 2.9 Following the chain

Every 5 seconds (and right after each send):
1. `getblockcount`; for each new block, `getblock` (bounded reply, as `RpcChain`): its `txids` against pending payouts; its coinbase against the service's address.
2. `listunspent <address>`: the current coins, compared with the last snapshot.
3. Pending payouts: still in the mempool (`getmempoolentry`), in a block, or neither. Neither, with every input still unspent: **rebroadcast** the same signed bytes (same txid; can't pay twice). Neither, with an input spent by something else: **conflicted** (`confirmations: -1`), an alert, and that payout is never re-signed automatically.
4. **Unknown spends**: a coin that left the address without being an input of a journaled payout means the key was used elsewhere. All sending stops (`-4` "payouts halted: a coin was spent outside kstd-payout; see kstd_status"), with an alert, until the operator runs `kstd-payout resume` after checking. Running two payout tools on one key (for example `kstd-pool pay` and `kstd-payout`) is caught this way; a lock file in the data folder stops two `kstd-payout` processes on one folder.

### 2.10 Double-pay protection and crash recovery

The journal is a SQLite file in the data folder (WAL, `synchronous=FULL`, created private): payouts, their signed bytes, inputs, outputs, comments, state, and the coins and coinbases seen.

- **Write-ahead**: a payout is signed, written to the journal with its inputs locked and fsynced, **then** broadcast. A crash between the two leaves a journaled, unbroadcast transaction, broadcast at the next start. Same bytes, same txid, same inputs: it can never become two payments.
- A lost reply after broadcast is the dangerous case for stock software: it may call `sendmany` again with the same outputs. Options (**Q6**):
  - (a) Nothing extra (Core's behaviour; the second call pays again);
  - (b) **Repeat detection**: a call whose outputs, `subtractfeefrom` and comment exactly match a payout sent in the last `--repeat-window` (default 1 hour) or still unconfirmed returns **that payout's txid** and pays nothing, logged as a repeat;
  - (c) A KSTD-only idempotency key: software would need changes.
  
  **Decided (owner, 2026-12-16): (b)**, window configurable, `0` turning it off. Its cost: a pool that really pays exactly the same addresses exactly the same amounts twice within the window gets one payment and one repeated txid, which its own books would show as paid twice. Fixed-amount schemes could hit this, so the guide names it.
- On start: the journal is opened, every pending payout re-checked against the chain (§2.9 step 3), locks restored, and only then does the RPC listen.

### 2.11 Limits (**Q7**)

- Per call: at most 500 outputs, 500 inputs, `MAX_TX_SIZE`.
- **A rolling 24-hour cap** on what is sent (excluding change), `--daily-limit`, default **2,500 KSTD** (about half of a day's whole PoW issuance across all four lanes, so a pool on one lane never reaches it in normal running). Over it: `-4` "daily limit reached", nothing signed, an alert. Raised only by restarting with a new value (a running service can't be talked into more).
- Fee caps as in §2.5.
- The guide tells operators to keep only a hot balance on the address; there is no cold path in the service.

### 2.12 Reconciliation, status and logging

- `kstd_status` (an extra RPC method, read-only) and `kstd-payout status` print: the address; spendable, immature, locked and staked amounts; pending, conflicted and recent payouts; sent in the last 24 hours against the cap; whether sending is halted and why; the node's height and the last block seen.
- **Reconciliation** each poll: the chain's coins for the address = the last snapshot − inputs of journaled payouts + their change + new coins received. Any coin gone that no journaled payout spent halts sending (§2.9 step 4). The pool's books (what it owes miners) are the pool software's; the service reconciles what it can see: that every coin leaving the address left through it.
- Logging to stderr (for journald), one line per event: start (address, network, node height), each payout (txid, number of outputs, total, fee, repeat or new), confirmations reached (1, 100, final), conflicts, halts, refused calls (method and reason, no parameters with secrets). Miners' addresses are in the journal, not in the log.
- Alerts: a non-zero `kstd_status.alerts` list and a log line at `error`; an optional `--alert-command` run with a short fixed message (no secrets) for operators who wire it to mail or chat.

### 2.13 Tests

- **Unit**: amount parsing and formatting (exact, refusals, the property round trip); `validateaddress` for each network's prefix and malformed input; duplicate keys in `sendmany`; `subtractfeefrom` against Core's documented examples; coin selection never picking stake/unbonding/data/extension or unconfirmed coins; fee caps; daily cap; repeat detection on and off; error codes and HTTP statuses; the pass-through allow-list (forwarded and refused methods); auth (cookie, password file, Basic, Bearer, wrong user when pinned, bad password delay); key file vectors and wrong-magic refusal both ways; secrets never in output.
- **Crash tests**: kill between journal write and broadcast; between broadcast and reply; restart with a payout pending, confirmed, conflicted, in a cancelled block.
- **Regtest integration** (multi-node harness): a node, `kstd-payout`, and a **stock-pool-like client script** that calls exactly what a NOMP-family processor does at start and per round (`validateaddress` on the pool address and on miners', `getbalance`, `gettransaction` on found blocks' coinbases, `sendmany` with and without `subtractfeefrom`, `gettransaction` on the payout), with Basic auth and the cookie. Cases: a payout confirms; a coinbase cancelled by reject votes shows `orphan`; a payout's block cancelled and the payout reconfirmed; a reorg; a second key spending a coin (halt); a lost reply followed by a retry (one payment).
- **Real stock software, once**: a testnet run with one NOMP-family merged-mining fork and yiimp's payment code, if they can be set up without changes, recorded in the guide; any method they need beyond §2.5 comes back to the owner (Q4).
- **Fuzz** (`cargo fuzz`, in the WSL setup): the HTTP head and body parser (shared with the node after Q12), the JSON-RPC request decoder (arrays, objects, named params, batches), the amount parser, and the `sendmany` parameter decoder.
- `cargo fmt`, `clippy -D warnings`, `cargo test -p keystead-pool -p keystead-wallet-core`, the node's RPC tests and its pentest regression (`--features pentest`) after the server extraction.

### 2.14 Reviews

- **Key-handling review** (separate agent that didn't write it): the key file module and both its users, the password path, memory hygiene, the no-secrets-in-output test, and the refusal of key-export methods.
- **Payout review**, as custody code: double-pay paths (write-ahead, rebroadcast, repeat detection, conflicts), coin selection, amount parsing, fee and cap arithmetic, the unknown-spend halt, and the pass-through allow-list. Findings reported, not fixed by the reviewer.

### 2.15 Docs

- `crates/pool/README.md`: a `kstd-payout` section (init or import, systemd unit, the stock-software settings: endpoint, cookie or password, the 100-block wait).
- The pool operator guide (§8 "Fees and payouts"): "Pay your miners with `kstd-payout`", its methods and what differs from Core (amount scale is the same; addresses Bech32m; `orphan` covers cancelled blocks; repeat detection), and §6's crediting rules unchanged.
- No claims that Keystead runs, checks or backs any pool's payouts.

### 2.16 Work breakdown

| # | Step | Size |
|---|---|---|
| P1 | Extract the node's hardened HTTP JSON-RPC server (framing, auth, allow-list) into `crates/common`; node unchanged, its RPC and pentest tests green (Q12) | M, 1.5–2 days |
| P2 | `wallet-core::key_file` (generic encrypted key file); `PayoutKey` moved to `wallet-core`; `kstd-pool pay` on it; vectors | M, 1–1.5 days |
| P3 | Batch builder generalized: any output list, Core's `subtractfeefrom`, fee/size/input caps, kind filter | M, 1 day |
| P4 | Chain follower and SQLite journal: coins, own payouts, coinbases, cancellation, reorgs, rebroadcast, conflicts, unknown-spend halt | L, 2–3 days |
| P5 | RPC layer: exact amounts, duplicate-key-safe params, the four methods and `sendtoaddress` (Q4), `kstd_status`, error codes, pass-through allow-list | M–L, 2 days |
| P6 | `kstd-payout` CLI: `init`, `import`, `serve`, `status`, `consolidate`, `resume`; repeat window, daily cap, alert command | S, 0.5–1 day |
| P7 | Tests: unit, property, crash, regtest integration with the stock-like client | M–L, 2 days |
| P8 | Fuzz targets and a run | S, 0.5 day |
| P9 | README and guide sections | S, 0.5–1 day |
| P10 | Key-handling and payout reviews, fixes | M, 1–2 days |
| P11 | Testnet run with real stock software (NOMP-family fork, yiimp) | M, 1–2 days, partly waiting on setup |

Total about **13–17 working days**. P1–P3 can run in parallel with P4 once P2's interface is fixed. P10 must finish before the guide tells anyone to use it on mainnet.

---

## 3. What stays the same

- The node keeps no wallet; `kstd-payout` is a separate process with the only key.
- `kstd-pool pay` stays the official pool's payout path (ADR 0105), with its own ledger and ADR 0099's fee rule.
- No consensus, spec, genesis or fund-address change.

---

## 4. kstd-pool for third parties (1)

### 4.1 Modes and flags

- **`--mode official|independent`**. Test networks default to `official` (today's behaviour, unchanged). **Mainnet requires the mode to be given.**
  - `official` on mainnet is allowed from launch (owner, 2026-12-16; **Q10**, ADR 0105's addendum of that date). The official pool then holds miners' balances, which is custody, before trigger 2's review (ADR 0085), which still runs on its own trigger; the owner accepts that risk. On mainnet it pays every hour, to each miner owed at least 10 KSTD, 0.001 BTC or 0.01 LTC (Q10).
  - `independent` on mainnet is allowed, with the notice below.
- `--fee-bp <0..=1000>` (default **0**; at most 10% as a sanity cap, **Q11**) and **`--fee-address <KSTD address>`**, required in independent mode even at fee 0 (it also takes the rounding dust, §4.2). Refused if it is the pool's own `--address`: the fee must leave the address that holds miners' balances, or reconciliation can't tell them apart.
- Parent coins: `--btc-fee-address`, `--ltc-fee-address` (same `--fee-bp`), replacing `--dev-address`/`--lp-address` in independent mode. Merged coins later follow the same rule.
- `--name "<pool name>"` for `/stats`; a name containing "Keystead official" (any case) is refused in independent mode.
- Independent mode never pays the dev or LP fund from the pool: their 0.5% / 0.5% is already in every block's coinbase, which the node's template builds.

### 4.2 Code changes

- `fee.rs`: a `FeePolicy` enum.
  - `Official`: today's `split`, byte-for-byte (0.5% dev, 0.5% LP, rounded down, dust to LP).
  - `Independent { bp }`: `fee = floor(reward × bp / 10,000)`, miners by weight rounded down, **all dust to the operator's fee**. With no shares, the miners' part goes to the operator's fee too (as it goes to LP today).
  - The three call sites (`server.rs`, `server/asic.rs` twice) take the policy from config instead of calling `fee::split`.
- `ledger.rs` / `parent_ledger.rs`: an `operator_owed` balance beside `dev_owed`/`lp_owed`; a plan's fund outputs are the dev/LP locks in official mode and one operator output in independent mode. **The ledger file records its mode** when created, and refuses to load under the other mode (no switching mid-ledger). Old ledgers load as official.
- `payout.rs` / `parent_payout.rs`: the mainnet refusals are lifted for both modes (Q10); mainnet needs the encrypted `PayoutKey` (§2.6), in either mode.
- `kstd-pool.rs`: `network()` accepts mainnet; the flags above; the notice.
- `/stats`: `fee_bp` from config, `official: false`, `name`, `mode`.
- README: a "Running your own pool" section.

### 4.3 Startup notice

Printed at every start in independent mode (stderr, and served in `/stats` as `notice`):

> This is an independent Keystead pool. Keystead does not run, check or back it. The pool's operator holds miners' coins until they are paid, and is responsible for paying them. Pool fee: N.NN% to <fee address>. Every block still pays the protocol's 0.5% dev fund and 0.5% liquidity-pool outputs, as all Keystead blocks do.

The README and guide repeat it, and add that holding other people's coins may carry legal obligations where the operator lives.

### 4.4 Tests

- Property: independent split adds up exactly for any reward, weights and `bp` in range; the fee is exactly `floor(reward × bp / 10,000)` plus dust; no miner above its proportion. Fee 0 too.
- The official split unchanged: the existing tests and a fixed vector pass as they are.
- Mainnet refused without `--mode`, refused with a plain key file, accepted in either mode with an encrypted one; `--fee-address` required, refused when it equals `--address`, checked for network.
- A ledger made in one mode refuses the other; an old ledger loads as official.
- Parent coins: independent split and plan outputs (operator address, no dev/LP).
- The notice appears at start and in `/stats`.

### 4.5 Work breakdown

| # | Step | Size |
|---|---|---|
| T1 | `FeePolicy`, call sites, property tests | S–M, 1 day |
| T2 | Ledger and parent ledger: operator balance, plan outputs, mode recorded | M, 1 day |
| T3 | Flags, mainnet gate, encrypted key (after P2), `/stats`, notice | S, 0.5–1 day |
| T4 | README, guide; review (fee arithmetic is pool payout code) | S, 0.5–1 day |

About **3–4 days**, after P2.

### 4.6 Parent-coin payout fees (owner, 2026-12-16)

Required **before the official pool's mainnet BTC and LTC payouts start**; lower priority than the payout service (§2) and third-party mode (§4.1–§4.5).

- **A live fee estimate** for `kstd-pool parent pay`: the rate from `estimatesmartfee` on the pool's own BTC or LTC node, used only within the existing caps (`MAX_FEE_RATE` and the 5% fee-share cap, `MAX_FEE_SHARE_BP`, `crates/pool/src/parent_payout.rs`). `--fee-rate` stays as an override within the same caps.
- **A bump command** for a stuck BTC or LTC payout batch: a replacement by fee (the batches already signal replaceability), paying the same miners' outputs at a higher rate, still within both caps, the fee charged as the batch's is (ADR 0099 #3). The ledger records the replacement against the same plan, so only one of the two can be marked paid (approved by the owner, 2026-12-16). Reconciliation tests, both ways: the ORIGINAL transaction confirms after a replacement was broadcast, and the replacement confirms; in each, exactly one payout is counted and on-chain balances reconcile with the ledger.

| # | Step | Size |
|---|---|---|
| F1 | Fee estimate from the parent node, clamped to the caps; `parent bump` (replace by fee) with the ledger recording the replacement; tests on regtest BTC/LTC, including reconciliation when the original confirms after the replacement was broadcast and when the replacement confirms (one payout counted, balances reconcile); review (pool payout code) | M, 1–1.5 days |

---

## 5. Pool choice (2)

Recorded in **ADR 0124**: a signed pool list (its own key per network) for Simple mode; any pool URL with a pinned certificate fingerprint in Advanced mode and `kstd-miner`; a plain connection allowed with a clear warning; the official pool's built-in details unchanged; a "Recommended" tag for the smaller pools of each lane, computed from the chain only, with Simple mode's first start pre-selected on a Recommended pool and `kstd-miner` printing them at start (owner, 2026-12-16). Work, in short:

| # | Step | Size |
|---|---|---|
| L1 | `wallet-core::pool_list`: format, verify-then-parse, checks, sequence; `kstd-keytool pool-list new-key / sign` | M, 1–1.5 days |
| L2 | Wallet: fetch with the announcements check, keep the last good list, Simple-mode picker with lane shares and the Recommended tag (blocks counted from the chain, cancelled blocks left out, light mode through filters), first-start pre-selection, the community-pool notice, mainnet gate lifted | M, 2 days (before the tag; to be re-estimated with it) |
| L3 | Advanced mode and `kstd-miner`: any URL, fingerprint field and flag, plain warning; `kstd-miner` fetches the list and prints the lane's Recommended pools at start | M, 1–1.5 days (before the printout; to be re-estimated with it) |
| L4 | Site `/pools` and the public API's `/pools` from the same list; tests; review | S–M, 1 day |

About **5–6 days**, after (1).

---

## 6. Questions for the owner (decided 2026-12-16)

Each was put with a recommendation; the owner accepted the plan as is on 2026-12-16, so each recommendation is now the decision (owner, 2026-12-16). Q10 is answered by the owner's own decision of that date. None blocks starting P1–P3.

1. **Q1 — Where `kstd-payout` lives.** Decided (owner, 2026-12-16): a second binary in `crates/pool`, reusing its node client and batch builder.
2. **Q2 — Process model.** Decided (owner, 2026-12-16): a thin service over the operator's own `kstd-node` RPC (option A), loopback by default.
3. **Q3 — Forwarding node methods.** Decided (owner, 2026-12-16): forward a fixed allow-list of read and mining methods, so stock software needs one endpoint per coin.
4. **Q4 — Methods beyond the four.** Decided (owner, 2026-12-16): add `sendtoaddress` (one-output `sendmany`) now; anything else only when a real stack needs it; key-export methods never.
5. **Q5 — Unlocking the key.** Decided (owner, 2026-12-16): terminal prompt or an environment variable read once and removed (the helper node's way), with a systemd `LoadCredential=` example; no password-file flag.
6. **Q6 — Repeated `sendmany` after a lost reply.** Decided (owner, 2026-12-16): repeat detection (same outputs, fee option and comment within 1 hour or while unconfirmed returns the earlier txid), configurable, `0` to turn off.
7. **Q7 — Limits.** Decided (owner, 2026-12-16): 500 outputs per call and a rolling 24-hour cap defaulting to 2,500 KSTD, changed only by restart.
8. **Q8 — Confirmation floor for spending non-coinbase coins.** Decided (owner, 2026-12-16): 2 (past the next block's cancellation vote); coinbases at the consensus 100.
9. **Q9 — HTTP status codes.** Decided (owner, 2026-12-16): Bitcoin Core's (500 on RPC errors), not the node's 400.
10. **Q10 — The official pool on mainnet.** Decided (owner, 2026-12-16): **the official pool is active on mainnet at launch**, payouts and outside miners' balances included, as are any third-party pools that join; no timeout or lockout. This changes ADR 0105 #7, which held the official pool's mainnet payouts until trigger 2's review (recorded in ADR 0105's addendum of 2026-12-16). As a consequence, the official pool holds miners' balances, which is custody, before trigger 2's market and custody review and legal review (ADR 0085); **the owner accepts that custody risk**, and the review still runs on its own trigger. To limit what is held, the official pool pays out **every hour**, to each miner whose balance has reached the minimum payout: **10 KSTD**, and for the parent coins their existing minimums, **0.001 BTC** and **0.01 LTC** (kstd-pool's parent defaults). That is the official pool's mainnet payout schedule and thresholds. Testnet's schedule is unchanged (every 3 hours, ADR 0099's addendum). XMR is unaffected (P2Pool pays miners directly; the pool holds none). The merged coins keep their documented configurable minimum per coin, with no numbers set here. (Asked earlier: whether the official pool should stay off mainnet until then, or run with the founder's own mining only.)
11. **Q11 — Independent fee cap and dust.** Decided (owner, 2026-12-16): `--fee-bp` at most 1,000 (10%), dust to the operator's fee address, `--fee-address` always required in independent mode.
12. **Q12 — The RPC server.** Decided (owner, 2026-12-16): extract the node's hardened server into `crates/common` first (node behaviour unchanged, its tests and pentest regression green), not a second copy.
13. **Q13 — Ports.** Decided (owner, 2026-12-16): 19340 / 29340 / 39340 for `kstd-payout`.
14. **The pool-list questions** are in ADR 0124 (its own key per network; Simple mode's default and order; list lifetime; `kstd-miner` without the list; fingerprint format). Decided (owner, 2026-12-16) as recommended there, except: the list carries a "Recommended" tag for smaller pools, Simple mode's first start is pre-selected on a Recommended pool (the official pool when none qualifies), and `kstd-miner` keeps the official pool as default but fetches the list to print the Recommended pools at start (ADR 0124, "Simple mode", "The Recommended tag" and "kstd-miner").
