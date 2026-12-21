# Listing KSTD: the `kstd-exchange` hot-wallet adapter

Status: **draft (M6, 2026-11-27)**: the seed, the address index, the deposit scanner, the
methods, withdrawals and the JSON-RPC server (`run`) are built; `call`, `scan` and the address
commands do the same work once from the command line. Tested beside real regtest networks
(real finality from staking wallets; a reorganisation over P2P) and with a fuzz target
(`fuzz/fuzz_targets/exchange_rpc.rs`). The separate key-handling review's findings, and those of
a re-review of the fixes, are fixed. Nothing here ships yet.
Post-mainnet track. Method names below are the planned interface.

## Who holds what

`kstd-exchange` is a program **the exchange runs, on its own machine, with its own seed.**
Keystead ships the tool; it never sees, holds or can recover an exchange's keys or coins. Lose
the seed and the coins are gone; leak it and they can be taken. Back it up like any hot wallet.

It sits beside a `kstd-node` the exchange also runs:

```
exchange backend ──JSON-RPC (127.0.0.1)──> kstd-exchange ──node RPC (127.0.0.1)──> kstd-node ── KSTD network
                                             (keys, signing,                           (no keys)
                                              deposit index)
```

The node holds no spending keys. All keys and signing are in `kstd-exchange`, using the same
key and signing code as the Keystead desktop wallet.

## Running it

```
kstd-exchange init   --network mainnet --datadir <dir>        # new seed, prints its 12 words once
kstd-exchange import --network mainnet --datadir <dir>        # an existing phrase (asked, not echoed)
kstd-exchange run    --network mainnet --datadir <dir> \
    --node-rpc 127.0.0.1:19332 --node-cookie <node datadir>/.cookie \
    [--password-file <file>] [--rpc-port 19340] [--rpc-password-file <file>] [--fee-rate 2] \
    [--max-fee-rate 10] [--max-withdrawal <KSTD>] [--max-daily <KSTD>] [--walletnotify <cmd>] \
    [--blocknotify <cmd>] [--scan-interval 5] [--deposit-lookahead 1000] [--allow-no-idempotency-key]
```

- **The data folder** must be this account's only (on Windows,
  `icacls <dir> /inheritance:r /grant:r "%USERNAME%:(OI)(CI)F"`; on Unix, `chmod 700`): the
  adapter refuses one others can open, before writing anything in it. Its files are named per
  network: `<network>-exchange-seed.json` (the keystore), `<network>-exchange.db` (the address
  index and the withdrawals' records: no keys) and `<network>-exchange.cookie` (the RPC token).
- **The seed** is a 12-word BIP-39 phrase (128 bits, the desktop wallet's length; ADR 0016), made
  by `init` or typed into `import` (not echoed). It is stored encrypted (Argon2id, then
  XChaCha20-Poly1305: the desktop wallet's keystore), under a password of at least 16
  characters, in a file whose own access list names only this account (checked at every start:
  a keystore copied in with other permissions is refused, with the command that fixes it). A
  mistyped word in `import` is reported by its place, never echoed. `init` writes the phrase to
  standard output once and nothing else there. `run` asks for the password at start, or reads it from `--password-file` so the
  service can restart unattended. That file must be readable by the service's account only
  (it is refused otherwise, with the command that fixes it; on Windows its own access list must
  be set, not inherited), and is only as safe as the machine: anyone who can read both it
  and the keystore can spend.
- **Withdrawal caps** are on by default and changed only by a restart with the password:
  a most per withdrawal, a most per 24 hours (amounts and fees together) and a most fee rate
  (`settxfee` can't go above it). A call over any is refused, with nothing sent. They limit what
  a compromised exchange backend (not the machine) can take.
- **An idempotency key is required on mainnet** (`--allow-no-idempotency-key` turns that off):
  a withdrawal whose answer never reached the backend may still have gone out, and only the
  same key, sent again, is certain not to pay twice.
- **One data folder, one service.** `call` and `scan` can be run beside `run`: every write is a
  database transaction, so they wait for each other and the caps hold across them. `run`
  records its caps in the data folder, and any other process applies the stricter of its own
  and those (a `call` with the defaults can't send more than `run` allows).
- **Networks:** `mainnet`, `testnet` (to rehearse the integration) and `regtest`.

## Ports

| | mainnet | testnet | regtest |
|---|---|---|---|
| `kstd-node` P2P | 19333 | 29333 | 39333 |
| `kstd-node` RPC (127.0.0.1) | 19332 | 29332 | 39332 |
| `kstd-exchange` RPC (127.0.0.1) | 19340 | 29340 | 39340 |
| Public explorer API (`kstd-public-api`) | 127.0.0.1:3390 behind a proxy | same | same |

Both RPCs listen on 127.0.0.1 only and take `Authorization: Bearer <token>` (a per-start token
in a cookie file, or a fixed password from a file): the node's in its data folder's `.cookie`,
the adapter's in `<network>-exchange.cookie`.

**Keep the node's port the node's.** If the node is down, any program on the machine could
listen on its port and receive the adapter's next call, node token included. The adapter
checks what answers: the network's genesis block, each block linking to the one before it,
each block's id, and a final height that never goes down; anything else stops it. A program
that can do that much on the machine is already a compromise of it.

## Addresses

An address is **Bech32m** over `version || lock hash`, prefix `kstd` (mainnet), `tkstd`
(testnet) or `rkstd` (regtest); version 0. A deposit address's lock hash commits to one key:

1. **Seed:** BIP-39, the phrase with **no passphrase** (`PBKDF2-HMAC-SHA512`, 2,048 rounds,
   salt `"mnemonic"`).
2. **Key:** BIP-32 from that seed, path **`m/44'/coin'/0'/0/i`** for the `i`-th deposit address
   (`m/44'/coin'/0'/1/i` for the adapter's change). `coin` is **1263752260** (`0x4B535444`,
   "KSTD") on mainnet and **1** on testnet and regtest. Compressed public key, 33 bytes.
3. **Spend condition:** `01` (threshold 1) `01000000` (one key, little-endian u32) then the
   33-byte key: 38 bytes.
4. **Lock hash:** tagged SHA-256, `SHA256(SHA256(tag) || SHA256(tag) || condition)` with tag
   `KSTD/lock/v0`.
5. **Address:** Bech32m(prefix, `00 || lock hash`).

The receive chain is non-hardened, so a watch-only setup from the account's extended public key
is possible; the adapter doesn't offer one yet.

**Test vectors:** `docs/exchange/address-vectors.json`, two BIP-39 test phrases, mainnet and
testnet, deposit indices 0–2 and change 0, with every intermediate value (key, condition, lock
hash, address). They were made with the desktop wallet's own code and re-derived independently by
`tools/exchange/check_address_vectors.py` (standard-library Python, its own secp256k1, BIP-32 and
Bech32m; no Keystead code): `python check_address_vectors.py address-vectors.json` must print
`16 of 16 match`. The first:

| | |
|---|---|
| phrase | `abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about` |
| path (mainnet) | `m/44'/1263752260'/0'/0/0` |
| public key | `023da1d496b1d4bf64a32e50aff927d030f4ede53f8be94ef47558b5b514886e17` |
| condition | `0101000000023da1d496b1d4bf64a32e50aff927d030f4ede53f8be94ef47558b5b514886e17` |
| lock hash | `03b31c37e4f845772ef408de2f344c5b15157be538bfd530ab81ab9d4a05e6a9` |
| address | `kstd1qqpmx8phunuy2aew7sydute5f3d329tmu5utl4fs4wq6h822qhn2jmsjjj2` |

**Amounts** have 8 decimals (1 KSTD = 100,000,000 base units), as bitcoin's.

## When a deposit is safe to credit: finality, not a block count

KSTD has **finality**: stakers sign checkpoints, and history at or below the final checkpoint is
never rewritten (short of a third of the stake being provably burned for double-signing).
`getblockchaininfo` gives the node's `final_height`.

- **Credit a deposit in the block at height `b` once `final_height ≥ b + 1`.** On the testnet
  that has been about 60–90 blocks (1 to 1½ hours) behind the tip.
- **A block count alone is not safe.** The block after a block carries stake votes that can
  **cancel all of a block's transactions** (they return to the mempool). The adapter checks every
  block's `transactions_cancelled` and never credits a cancelled one.
- **If finality stalls,** deposits are **held** and the adapter says so: `finality_stalled` in
  `getblockchaininfo`, and a line in its log when the stall starts and when it ends. It does not
  fall back to counting blocks. The only fallback is opt-in: `--fallback-depth 1440` (about a
  day) marks such deposits for manual review, still not credited by itself.
- **The final height never goes down.** A node saying a lower one, or none (another node, one
  still loading, one to look at), stops the adapter; nothing credited is ever un-credited. Nor
  is a node still catching up read at all.

**How the bitcoind-style methods show it:** `confirmations` is **0 until the block is final**,
then the real count. So tooling that credits at "1 or more confirmations" credits at finality,
unchanged. The real block count is in `blocks_deep`, and `final` says it outright.

## RPC reference (planned)

JSON-RPC 1.0/2.0 over HTTP POST, bitcoind's method names, parameter order and error codes where
they apply. Amounts in KSTD as JSON numbers with 8 decimals (as bitcoind), or `"amount_units"`
integers beside them.

| Method | What it does | Differences from bitcoind |
|---|---|---|
| `getblockchaininfo` | the node's own answer (height, tip, `final_height`, warnings) | adds `adapter_scanned_height`, `adapter_final_height` (as of the last scan) and `finality_stalled` |
| `getnewaddress [label]` | next deposit address, recorded with its label (account) | no address types: there is one |
| `validateaddress addr` | `isvalid`, `ismine`, `address`, `network` | no `scriptPubKey`; adds `lock_hash` |
| `getbalance` | credited (final) balance | `minconf` ignored: credit is finality |
| `getunconfirmedbalance` | seen, not yet final | |
| `listunspent [minconf]` | the wallet's coins | `confirmations` per the rule above |
| `listtransactions [label] [count] [skip]` | deposits and (under `"*"`) withdrawals, category `send` | adds `final`, `blocks_deep`, `status` (pending, credited, cancelled, review); a cancelled one shows `confirmations: -1` (bitcoind's conflicted) |
| `listsinceblock [blockhash]` | deposits in blocks after a block, for polling | `lastblock` is at most the **final** block, and below every deposit not yet credited (one in the final block itself, a mined one still maturing, one cancelled in a block whose cancellation can still change): pass it next time and each is listed again until it is credited. It is `null` when such a deposit sits in the first block the adapter read: call again without a block hash. `removed` is always empty: nothing at or below `lastblock` can change, and a deposit above it that a reorganisation drops is simply no longer listed (it was never credited) |
| `gettransaction txid` | one deposit's or withdrawal's details | as above; a withdrawal's `status` is sent, mined, final or failed, and `confirmations` stays 0 until final |
| `sendtoaddress addr amount [comment] [comment_to] [subtractfeefromamount] … [idempotency_key]` | build, sign, send | refused over the caps; `idempotency_key` (named parameter; required on mainnet): the same key returns the first call's txid instead of paying twice, and is refused for a different payment (other payees, amounts or who pays the fee); `replaceable`, `conf_target`, `estimate_mode`, `avoid_reuse`, `fee_rate`, `verbose` accepted and ignored |
| `sendmany "" {addr: amount, …} [minconf] [comment] [subtractfeefrom] … [idempotency_key]` | one transaction, up to 200 payees | as above; an address named twice is refused |
| `settxfee rate` | fee rate for later withdrawals, until the next start | base units per byte (default 2; the network's floor is 1; at most `--max-fee-rate`), not per kB |
| `abandontransaction txid` | gives up a withdrawal the node refuses for good, freeing its coins | only one in no block and not in the node's mempool; a copy still waiting somewhere else could yet be mined, so only when sure. Its idempotency key stays bound (a retry under it is refused), it still counts against the daily cap, and if it is mined after all it shows as mined |

`walletnotify` runs a command when a deposit is first seen, when it is credited, and when a
withdrawal is sent; `blocknotify` when the tip changes; `%s` is the txid or block hash (hex
only), as bitcoind's. Off unless set. They run one after another on their own thread (through
`cmd /C` on Windows, `sh -c` elsewhere, the command line exactly as given), each stopped after
60 s, and are hints: `listsinceblock` is the record, so poll it as well.

**The server.** JSON-RPC 1.0 and 2.0 and batches (at most 100 calls), parameters by position
or by name. As bitcoind: a 1.0 error is HTTP 500 (404 for an unknown method), a 2.0 reply
always 200. On 127.0.0.1 only; the secret (the per-start token in
`<network>-exchange.cookie`, or the `--rpc-password-file` password, at least 16 characters)
as `Authorization: Bearer <secret>` or as Basic auth's password with any user name
(`__cookie__` works); a wrong one waits 250 ms. One request per connection, a head of at most
8 KiB within 3 s and a body of at most 1 MiB with a `Content-Length`, all within 10 s; 64
connections at once. (Any program on the machine can open connections; these bounds keep a slow
one from holding the RPC for long, not a determined one out.)
Calls run one at a time (two withdrawals never choose the same coins), and so does each scan
pass (at most 200 blocks, one database transaction): every 5 s once caught up, back to back
while behind, with calls let in between passes. A withdrawal not yet in a block is
sent again every 10 minutes.

**What the scanner records and how it reads the node.** It reads blocks in height order
(`getblockhash`, `getblock`, decoding each block and checking its id), keeping each block's hash.
Each block must follow the one read before it: if the node changes branch in the middle of a
pass, the pass stops there and the next one rolls back to the fork. Each pass is one database
transaction: all of it is recorded or none (a node restarting midway leaves nothing half read).
A block replaced above the final height is rolled back and the deposit drops out (it is listed
again once mined again); a disagreement **at or below** the final height stops the adapter,
because final history doesn't change. Only plain payments to our addresses are deposits (a stake
or unbonding output naming one isn't). Each block above the last known final height that holds
a deposit, or a spend of ours, is read again every pass until final, because its cancellation is
known only once the next block exists. A mined coin also waits for its maturity (100 blocks).
A first scan starts 10 blocks below the tip if no address has been given out yet, and from
genesis if one has (it may already have been paid).

**Restoring from the seed.** The index derives addresses ahead of the last one used on each
chain (1,000 deposit addresses, `--deposit-lookahead`; 100 change addresses), watched but not
given out, and derives further as coins arrive. So after importing a seed that was used before,
into a new data folder, `scan --rescan-from <height of first use>` (or 0) finds every coin on
an address within that many of the last one used, change included. If more consecutive deposit
addresses than that were given out and never paid, raise `--deposit-lookahead` for the rescan.
Labels are not on chain, so a restored index has none.

**Withdrawals.** Only credited coins are spent (final, not cancelled, matured), largest first,
up to 500 in one transaction, and none held by another withdrawal still in flight; change goes
to a new change address. Before signing, each input is checked against the node (`gettxout`:
unspent, the amount and lock recorded) and each key is derived again and must give the coin's
recorded lock; a signature also commits to the coin it spends. Caps, set at start: at most
`--max-withdrawal` (default 1,000 KSTD) in one call, `--max-daily` (default 10,000 KSTD,
amounts and fees) over any 24 hours and a fee rate of at most `--max-fee-rate`, raised only by
a restart with the password. Everything up to the send (the checks, the change address, the
record and the coins it holds) is one database transaction: a withdrawal that fails before it
is sent leaves nothing behind, not even a used change address. It is recorded **before** it is
sent: if the node refuses it, nothing went out, and its coins (and its idempotency key) are free
again and its signed copy dropped; if the node can't be reached, it is kept and sent again until
it is in a block. One whose coin another transaction spent (the same seed used elsewhere) can
never be mined: it is marked failed and its other coins freed (its idempotency key stays bound,
as for an abandoned one: only the node's refusal proves nothing went out). Amounts are read exactly from
their decimal text (at most 8 decimals), never through a float. A fee over 0.1 KSTD is refused
as a mistake.

**Not provided:** `dumpprivkey`, `importprivkey` and other key export or import over RPC (the
seed is set up with `init`/`import` only), and `encryptwallet` (it is always encrypted).

## The public explorer API

`https://api.keysteadcoin.com/<network>/v1/` (read-only; or run `kstd-public-api` yourself):
`/summary`, `/block/<height|hash>`, `/tx/<txid>` (with `confirmations`, `final`, `cancelled`),
`/address/<address>`, `/supply` and `/supply/total` (coins issued, plain text, for listing
sites). Useful to check a deposit from outside your own node.

## Fees

A withdrawal pays `fee rate × size` (base units per byte). Default 2, the desktop wallet's;
the network relays from 1. A one-input, two-output payment is about 240 bytes
(16 overhead, 143 an input, 41 an output): 0.0000048 KSTD at the default.
