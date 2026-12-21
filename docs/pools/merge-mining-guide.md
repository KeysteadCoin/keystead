# Running a Keystead mining pool: a guide for pool operators

Keystead (KSTD) has four proof-of-work lanes: **SHA-256d**, **Scrypt**, **RandomX** and **KawPow**. This guide covers each way a pool can mine them, what works with existing pool software today, what doesn't yet, and how to pay your miners.

> **Status.** Keystead mainnet hasn't launched yet. Everything here runs on the public testnet, release 0.2.5 or later (the JSON-RPC compatibility in §8, `--rpc-bind`, and looking a block up by the hash you mined are new in it). Testnet coins have no value. Mainnet values (ports, address prefix) are given for planning; they apply from launch. Parts marked "planned" don't exist yet, and nothing here promises a date.

The exact consensus rules are in Keystead's multi-algo specification (`docs/spec/multi-algo.md` in the source), with the chain ID in ADR 0055, Monero merged mining in ADR 0071 and the block id in ADR 0114. The official pool's own rules are in `docs/design/merged-mining-pool.md`.

## 1. Four lanes, five routes

Each lane targets a quarter of blocks, with its own difficulty retargeted every block. One block arrives about every 60 seconds overall, so each lane gets **one block about every 4 minutes**. Native and merged blocks on a lane share its difficulty and its quarter.

| Route | Lane | Software | Status |
|---|---|---|---|
| §3. Merged under a real parent | SHA-256d (Bitcoin parent), Scrypt (Litecoin parent) | Stock merged-mining pool software, as for Namecoin or Dogecoin | Works on the testnet. KSTD payouts need your own tool (§7). |
| §4. Standalone, with a dummy parent | SHA-256d, Scrypt | Your own parent builder, or stock software adapted to it | Works: the testnet accepts these blocks all the time. |
| §5. Monero merged mining | RandomX | Stock P2Pool with `--merge-mine` | Built in the node, **not yet run live** against P2Pool. |
| §6. Native RandomX | RandomX (CPU) | `kstd-pool` | Third-party mode **planned**, not available yet. |
| §6. Native KawPow | KawPow (GPU) | `kstd-pool` | Third-party mode **planned**, not available yet. |

- No lane may produce more than 40% of the last 100 blocks once at least three lanes are active. Blocks that would break this are invalid. The node's templates respect the rule for you (§3.2, item 3).
- On SHA-256d and Scrypt, Keystead checks only that the parent header's work meets **Keystead's** target. It never checks the parent block's own validity, version bits or chain ID. That is why a dummy parent (§4) works.
- ASICs hash 80-byte headers. Keystead's own header is 217 bytes, so ASICs mine Keystead only through AuxPoW, under a real parent or a dummy one.

## 2. Running the node

Every route needs `kstd-node`, the Keystead full node. Your pool software talks to it over JSON-RPC.

| | Mainnet (from launch) | Testnet |
|---|---|---|
| Start with | `kstd-node` | `kstd-node --network testnet` |
| P2P port | 19333 | 29333 |
| RPC port | 19332 (on 127.0.0.1) | 29332 (on 127.0.0.1) |
| Address prefix | `kstd1…` | `tkstd1…` |

**Node options for pools:**
- `--rpc-password-file <file>`: a fixed RPC password, at least 32 printable characters on one line. The node accepts it as the password of HTTP Basic auth with **any user name**, which is what merged-mining pool software sends, or as `Authorization: Bearer <password>`.
  - Without it, the node writes a fresh token to `.cookie` in its data folder at each start; use that as a Bearer token.
- `--auxpow-algo sha256d|scrypt`: the lane used when a call doesn't name one (Dogecoin's `createauxblock <address>` and Namecoin's `getauxblock`). Default `sha256d`. Set `scrypt` for a Litecoin-parent pool.
- `--aux-address <address>`: the KSTD address that `getauxblock` (no parameters) pays. The node holds no key for it. Without this option, use `createauxblock <address>`.

**The RPC listens on 127.0.0.1 by default.** Run the pool software on the same host as the node, or reach it through an SSH tunnel or similar. Don't expose it with a proxy.

If the pool software runs on another machine of a **private network**, the node can also serve the RPC on one private address, by explicit opt-in:

```
kstd-node --rpc-bind 10.0.0.5 --rpc-allow 10.0.0.0/24 --rpc-password-file /path/to/rpc-password
```

- `--rpc-bind <IP>`: one private address of this machine (in 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10 or fc00::/7), on the same RPC port. The node refuses 0.0.0.0, `::` and public addresses. The RPC stays on 127.0.0.1 as well.
- `--rpc-allow <network>`: who may connect, as `10.0.0.0/24` or one address; give it more than once for several. Required, and it must lie inside the private ranges. Connections from anywhere else are closed before anything is read.
- `--rpc-password-file` is required with it.

> **Warning.** The RPC is plain HTTP. The password crosses the network unencrypted, and whoever has it controls the node. Use `--rpc-bind` only on a private network you control, or over a VPN (WireGuard, Tailscale). Never forward the RPC port from the internet.

There is no `blocknotify` and no long polling: pools poll the node (§3.1).

## 3. SHA-256d and Scrypt, merged under a real parent

Keystead uses the same AuxPoW format as Namecoin and Dogecoin. A pool that already merge-mines either of them, through `createauxblock`/`submitauxblock` or `getauxblock`, adds Keystead as one more aux chain. Your miners keep mining Bitcoin or Litecoin as before.

### 3.1 What to configure

- **The node:** `kstd-node` with `--rpc-password-file`, and `--auxpow-algo scrypt` on a Litecoin-parent pool (§2).
- **The aux chain entry** in your pool software:
  - RPC `127.0.0.1:19332` on mainnet, `127.0.0.1:29332` on the testnet;
  - the password from your file, with any user name;
  - chain ID `0x4B53` (19283);
  - your KSTD payout address (`kstd1…`, or `tkstd1…` on the testnet).
- **The aux merkle tree:** at least 8 slots. Keystead's slot is 5 at tree size 8 and nonce 0 (§10). Check the slots of every other chain you merge; there's no registry of chain IDs.
- **Polling:** ask for a new aux block every few seconds, and at once when `previousblockhash` changes. Keystead's tip moves about once a minute, much more often than Bitcoin's or Litecoin's.

### 3.2 Four things that differ from Namecoin and Dogecoin

Stock software won't handle these by itself. Each needs a setting, a small patch or an operating procedure.

1. **The hash you mine is not the block id.** `createauxblock` gives a `hash` to commit to: the double SHA-256 of the 217-byte Keystead header. Keystead's block id also covers the proof (ADR 0114), so it is known only once the block exists, and it differs from that hash.
   - **Look your block up by the hash you mined:** `getblock <hash from createauxblock>` finds it for about a week of blocks (10,080) after it was mined. The reply's `hash` is the block id and `aux_hash` is the hash you mined.
   - **Don't** decide a block is orphaned by comparing `getblockhash <height>` with the hash you mined: they never match, so every Keystead block would look orphaned.
2. **Stakers can cancel a block's coinbase.** The next block carries five stakers' votes on yours. If at least three of them reject it, for example because it was withheld or built on a minority fork, all of its transactions are cancelled, **its coinbase included**. The block stays in the chain but pays nothing.
   - Before crediting, check that `transactions_cancelled` is `false`, and wait 100 confirmations (§3.4).
   - Nothing like this exists on Namecoin or Dogecoin.
3. **The node may refuse a template for a while.** `createauxblock` then answers with an error (code -1) instead of a block:
   - `waiting for stake votes on the latest block (n of 3 so far)`: the next block needs at least three votes on the tip, and they haven't arrived yet;
   - `algorithm n has 40 of the last 100 blocks while the cap is in force; wait, or mine another`: this lane has its full share for now.
   - **Retry a few seconds later. Don't disable the aux chain** on these errors, as some software does after repeated failures.
4. **The node has no wallet.** It can't pay your miners: there is no `sendmany`, `getbalance`, `validateaddress`, `gettransaction` or `getnewaddress`. See §7.
   - Payment processors that call `validateaddress` on payout addresses will fail against the node. Keystead addresses are bech32: `kstd1…` on mainnet, `tkstd1…` on the testnet.

Everything else is as on Namecoin: JSON-RPC ids and batches, `false` for a refused proof, error -8 for an unknown hash (§8).

### 3.3 Example calls

With `curl`, on the testnet, the password in the file `rpc-password`:

```
curl -s --user pool:$(cat rpc-password) \
  --data-binary '{"id":1,"method":"createauxblock","params":["tkstd1…","scrypt"]}' \
  http://127.0.0.1:29332/

curl -s --user pool:$(cat rpc-password) \
  --data-binary '{"id":2,"method":"submitauxblock","params":["<hash>","<auxpow hex>"]}' \
  http://127.0.0.1:29332/

curl -s --user pool:$(cat rpc-password) \
  --data-binary '{"id":3,"method":"getblock","params":["<hash from createauxblock>"]}' \
  http://127.0.0.1:29332/
```

Or with `kstd-cli`, which finds the node's token by itself: `kstd-cli --network testnet createauxblock tkstd1… scrypt`.

### 3.4 When to credit a block

**Wait 100 blocks (about 100 minutes) before crediting a block, then check:**
1. `getblock <hash you mined>` shows `confirmations` of at least 100. It is 1 for the tip block, as in Bitcoin, and −1 once the block is off the active chain (orphaned);
2. it shows `transactions_cancelled: false`.

Why both:
- **Coinbase maturity is 100 blocks.** Keystead coinbase outputs can't be spent until then, as in Bitcoin.
- **Cancellation** (§3.2, item 2) is decided in the very next block, well within the 100.
- Keystead also has finality checkpoints, which wallets show as "Final". Pools don't need to wait for them: 100 blocks and the two checks above are enough.

## 4. Standalone, with a dummy parent

Keystead never checks that a parent block belongs to any real chain. A pool can build its own parent: a Bitcoin-format coinbase and 80-byte header that carry only Keystead's commitment. ASICs hash it as usual, through standard Bitcoin stratum, and the pool submits any header whose hash meets Keystead's target. The miners earn KSTD only, as there's no parent coin.

### 4.1 What consensus checks

For an AuxPoW block, a node checks only:
1. the parent coinbase's double SHA-256, through `coinbase_branch` at index 0, gives the parent header's merkle root (bytes 36 to 67);
2. the chain tree: `chain_branch` from Keystead's leaf at `chain_index` gives the root `R`;
3. the marker `fa be 6d 6d` appears exactly once in the coinbase's first input script, immediately before `R` (byte-reversed), followed by the tree size and nonce, and the size matches the branch;
4. `chain_index` is Keystead's slot for that size and nonce (§10);
5. the parent header's work meets Keystead's target, read as a little-endian number: double SHA-256 of the 80 bytes on SHA-256d, scrypt (N=1024, r=1, p=1) on Scrypt;
6. the proof's `parent_hash` field is zero (the node's `submitauxblock` sets it for you), and the Keystead header's own nonce is zero (the node's template has it so);
7. the whole proof is at most 101,000 bytes.

Nothing else is checked: not the parent's version, previous-block field, time, bits, chain ID or outputs, nor the coinbase's input outpoint.

### 4.2 Building the parent

**The coinbase** is a Bitcoin transaction in non-witness serialization, with at least one input:
- version `01000000`, one input with any outpoint (all zeros and index `ffffffff`, as a real coinbase, is the usual choice);
- the input script, in this order:
  - optionally a height push, as BIP34 (not checked);
  - the marker `fabe6d6d`;
  - the aux root `R`, byte-reversed;
  - the tree size, u32 little-endian (`08000000` for 8 slots);
  - the tree nonce, u32 little-endian (`00000000`);
  - then anything else you need: extranonce space for your stratum, a pool tag. Keep the whole script within Bitcoin's 100 bytes if ASICs or stock stratum code must handle it;
- one output, for example 0 value to `OP_RETURN` (`6a`), since it pays nothing anywhere.

**The aux tree** with Keystead alone: 8 slots, Keystead's leaf in slot 5, zeros in the other seven. The leaf is the `hash` from `createauxblock` reversed back to the hash function's byte order. `R` is that tree's root, hashed as Bitcoin's merkle tree (double SHA-256 of each pair).

**The header,** 80 bytes, Bitcoin format:
- version: any (`0x20000000` with a version-rolling mask is a common choice);
- previous block: any 32 bytes;
- merkle root: the coinbase's double SHA-256, when the coinbase is the only transaction (empty `coinbase_branch`);
- time and bits: any; Keystead's target, from `createauxblock`'s `target`, is what counts;
- nonce: whatever the miner finds.

**The proof** you submit with `submitauxblock` is Namecoin's serialization (§9): the coinbase, 32 zero bytes, an empty coinbase branch (`00`), index `00000000`, the three-hash chain branch, `chain_index` 5, the header.

### 4.3 A live example

Testnet block **29701**, on the Scrypt lane, has a dummy parent built this way:
- block id `3984f95fc1c448db7b6c90836e8bb8b95493f31e16d60fd0bcb61e73c743548d`;
- the hash that was mined (`aux_hash`) `8ef9f6f21cd2ee98feec9907826e085bec0623892ab1730518dad0eea4e9f7bd`;
- tree size 8, tree nonce 0, slot 5; an empty coinbase branch.

Parent header (80 bytes; bits `1d00ffff`, which nobody checks):

```
00000020a5d39e287bd18fd4040650536712687d4d84be09f72055888f3dbc655fadf9d3
a419769c37500010d00356b167969b78a472c87e3309a3d31ff8e0261d55f35bc2e2226b
ffff001d001c6d24
```

Parent coinbase, spaced by field (the input's outpoint is 32 zero bytes, shortened here):

```
01000000 01 0000…0000 ffffffff
42 020574 fabe6d6d 6b341efeda1cbca300521be3eaf0baeb30640a47e1afb24420b4bba131ff5fba
   08000000 00000000 0000000367000000 2f6b7374642d706f6f6c2f
ffffffff 01 0000000000000000 01 6a 00000000
```

In the script: a height push (29701), the marker, `R` reversed, size 8, nonce 0, eight bytes of extranonce, and the pool tag `/kstd-pool/`. (Proofs from the pool since 2026-12-20 also carry a 4-byte per-sending tag between the extranonce and the pool tag; consensus takes no notice of it.) The coinbase hashes to the header's merkle root, and the header's scrypt hash, read little-endian, is `000000031d4b…`, below the lane's target at that height.

## 5. Monero merged mining through P2Pool

RandomX blocks can carry a Monero merged-mining proof instead of native work. Keystead follows the tag convention P2Pool and Tari use, so stock P2Pool can merge-mine it (ADR 0071).

> **Not yet run live.** The node side is built and tested against real P2Pool blocks, but no live P2Pool has merge-mined Keystead on the testnet yet. Treat this route as untested until a release says otherwise.

- **The node** serves P2Pool's three calls (`merge_mining_get_chain_id`, `merge_mining_get_aux_block`, `merge_mining_submit_solution`) on a separate listener, off unless asked for: `kstd-node --network testnet --merge-mining-rpc 127.0.0.1:<port>`
- **P2Pool** takes the node's listener and your KSTD address through its `--merge-mine` option, next to your usual Monero options. The form of that option differs between P2Pool versions: **check your version's help** (`--help`) for it.
- **The listener takes no token**, because P2Pool can't send one. Only a loopback address is accepted. Another address needs `--merge-mining-insecure`, and then anyone who can reach it can fetch templates and submit solutions. Prefer P2Pool on the same host, or an SSH tunnel.
- **A reverse proxy** on the node's host in front of the listener? Add `--no-mm-local-exempt`, so forwarded callers don't share the local P2Pool's exemption from the shared limits.
- The KSTD from a merge-mined block goes to the address that P2Pool node was given. P2Pool doesn't split it among its miners.
- Centralized Monero pools would need new code: a tag in their miner transaction and these three calls. A proxy for XMRig with solo monerod is planned, not built.

## 6. Native RandomX and KawPow

**Stock Monero and Ravencoin pool software can't mine native Keystead.** The node's template (`getblocktemplate <address> randomx|kawpow`) is a whole block in hex, with Keystead's own 217-byte header:
- the nonce is a u64 at offset 177; `extra` (32 bytes, offset 185) holds the RandomX seed, or KawPow's mix;
- the pool patches the nonce (and the mix) and sends the whole block back with `submitblock <block hex>`;
- addresses are bech32, and there is no wallet RPC (§7).

Per lane:
- **RandomX:** stock XMRig and Monero pool software work on Monero's block-hashing blob, whose layout doesn't match Keystead's header: the nonce isn't where XMRig writes it. Keystead's own miners (the wallet and `kstd-miner`) mine RandomX through Keystead's stratum.
- **KawPow:** stock GPU miners see only the header hash, seed hash, target and height, so they could work behind a stratum server that understands Keystead. Keystead's KawPow header hash is the double SHA-256 of the header with nonce and `extra` zeroed, **not byte-reversed** (unlike Ravencoin), and the epoch is the Keystead height divided by 7,500.

**The planned route for both lanes is Keystead's own pool server,** `kstd-pool`. A third-party mode is planned; it isn't available yet:
- your own pool fee, default 0, paid to your own fee address;
- the consensus outputs, 0.5% to Keystead's dev fund and 0.5% to its liquidity-pool fund, are always in the block: the node's template builds them, whoever runs the pool;
- the official Keystead pool's extra 1% fee is its own off-chain rule and doesn't apply to third-party pools.

Today `kstd-pool` runs on regtest and the testnet only, with the official pool's fee fixed in. Keystead's own miners connect only to the official pool (`kstd-miner`), or, from the wallet, to plain stratum pools on test networks. Mining other pools on mainnet needs wallet and miner changes that aren't released yet.

## 7. Payouts

**Today the node has no wallet RPC, and stock pool software can't pay KSTD by itself.** It has no `sendmany`, `getbalance`, `validateaddress` or `gettransaction`. Your block rewards arrive at the address you gave the node; paying your miners from there is up to you:
- the Keystead desktop wallet can send to many addresses, by hand;
- `kstd-pool pay` pays from `kstd-pool`'s own ledger, so it serves only `kstd-pool` (test networks today).

**Planned: a standalone KSTD payout service** with a Bitcoin-compatible subset of the wallet RPC (`sendmany`, `getbalance`, `validateaddress`, `gettransaction`), so stock pool software can pay KSTD unchanged. It isn't available yet, and has no release date.

Whatever pays out:
- credit only blocks that pass §3.4 (100 confirmations, not cancelled);
- keep the payout key offline or in a separate, locked-down service, never on the stratum host.

## 8. The AuxPoW RPC

JSON-RPC over HTTP, as Bitcoin, Namecoin and Dogecoin serve it:
- Requests are `POST /` with a JSON body `{"method": "...", "params": [...], "id": ...}`.
- Replies are `{"result": ..., "error": null, "id": ...}` with HTTP 200, or `{"result": null, "error": {"code": n, "message": "..."}, "id": ...}` with HTTP 400. Each reply carries its request's `id`.
- **Batches:** a JSON array of up to 16 calls is answered with HTTP 200 by an array of replies in the same order, each with its own `id`, and its own `error` if that call failed.

### 8.1 `createauxblock <address> [algo]`

Dogecoin's form. Builds a block paying `address` and keeps it for a proof.

| Param | Type | |
|---|---|---|
| `address` | string | Your KSTD payout address (`kstd1…` on mainnet, `tkstd1…` on testnet) |
| `algo` | string, optional | `"sha256d"` or `"scrypt"`. Omitted: the node's `--auxpow-algo` |

Reply:

```json
{
  "hash": "9c2e…(64 hex)",
  "chainid": 19283,
  "algo": "sha256d",
  "previousblockhash": "00a1…(64 hex)",
  "coinbasevalue": 494360211,
  "bits": "1c09a3f1",
  "height": 29510,
  "target": "0000…(64 hex)",
  "_target": "0000…(64 hex)"
}
```

| Field | Meaning |
|---|---|
| `hash` | What to commit to in the aux merkle tree, **byte-reversed** as Namecoin and Dogecoin show it. Reverse it to get the leaf (§10). It's the double SHA-256 of the 217-byte Keystead header. It is **not** the final block id (§3.2). |
| `chainid` | `19283` = `0x4B53` ("KS"). The same on every network. |
| `algo` | The lane this block is for. |
| `previousblockhash` | The tip it builds on, byte-reversed as `hash` is. |
| `coinbasevalue` | What the block pays **your** address, in base units (1 KSTD = 100,000,000). Excludes the protocol's dev-fund and liquidity-pool outputs, which the node adds. |
| `bits` | Keystead's compact target for this lane, 8 hex digits. |
| `height` | The height the block would have. |
| `target`, `_target` | The full 256-bit target, little-endian hex (Dogecoin's `_target` name included for software that expects it). The parent header's hash, read as a little-endian number, must be at or below it. |

The node may refuse with an error for a while (§3.2, item 3): retry.

### 8.2 `submitauxblock <hash> <auxpow>`

| Param | Type | |
|---|---|---|
| `hash` | string | The `hash` from `createauxblock`, exactly as returned (byte-reversed) |
| `auxpow` | string | The AuxPoW, hex, in Namecoin's serialization (§9) |

Reply, as Namecoin's and Dogecoin's:
- `true`: the block was accepted.
- `false`: the proof or the block was refused. The reason is written to the node's log.
- An error (code -8, `block hash unknown or expired`) if the node never handed out that hash or has dropped it since (§8.4). Malformed parameters are also an error.

### 8.3 `getauxblock` (Namecoin's form)

- **No parameters:** same as `createauxblock <--aux-address> <--auxpow-algo>`, same reply. If the node was started without `--aux-address`, it refuses and says so.
- **With a hash and a proof,** `getauxblock <hash> <auxpow>`: same as `submitauxblock`.

### 8.4 Kept blocks

- Each block from `createauxblock` is kept until a proof for it is accepted or **the tip moves**. When a new Keystead block arrives, every kept block is dropped, and a late proof gets the `block hash unknown or expired` error.
- The node keeps at most 16 blocks per payout address and 48 in all. The oldest of an address's blocks makes room for its newest, so one pool can't push out another's work.

### 8.5 Other calls a pool uses

| Call | Use |
|---|---|
| `getblockcount` | Current height |
| `getbestblockhash` | Current tip's block id |
| `getblockhash <height>` | Block id at a height on the active chain |
| `getblock <hash>` | A block, by its id **or** by the `hash` `createauxblock` gave you (§3.2): `hash` (its id), `height`, `confirmations`, `in_active_chain`, `aux_hash`, `algo`, `txids`, `transactions_cancelled`, and the raw `hex` |
| `getblockchaininfo` | Sync state |
| `getblocktemplate <address> [algo]`, `submitblock <hex>` | Native mining (§6) |

## 9. The AuxPoW format

Exactly Namecoin's serialization (as in Namecoin's and Dogecoin's `CAuxPow`):

```
parent_coinbase   Bitcoin transaction, no witness data (at most 100,000 bytes)
parent_hash       32 bytes (ignored; the node stores it as zero)
coinbase_branch   compact-size count, then 32-byte hashes (at most 32)
coinbase_index    u32 LE, must be 0
chain_branch      compact-size count, then 32-byte hashes (at most 30)
chain_index       u32 LE
parent_header     80 bytes, Bitcoin header format
```

Valid when:
1. **Parent coinbase.** It has at least one input. `coinbase_branch` links its double SHA-256 to `parent_header`'s merkle root, with Bitcoin's merkle rules. A coinbase serialized with the segwit marker is refused: send it without witness data.
2. **Chain tree.** `chain_branch` links the leaf (§10) to the aux merkle root `R`, with the same merkle rules, and `chain_index < 2^len(chain_branch)`.
3. **Marker.** In the first input's script, the **first** occurrence of `R` written in reverse byte order follows the 4-byte marker `fa be 6d 6d`. The marker appears nowhere else in the script. After `R` come `size` (u32 LE) and `nonce` (u32 LE), with `size == 2^len(chain_branch)`. The old marker-less form isn't accepted.
4. **Slot.** `chain_index` equals Keystead's slot (§10).
5. **Work.** The parent header's hash meets Keystead's target, read as a **little-endian** number: double SHA-256 of the 80 bytes on the SHA-256d lane, scrypt (N=1024, r=1, p=1, as Litecoin) on the Scrypt lane.

The whole proof may be at most 101,000 bytes.

## 10. The aux merkle tree and the slot

**The leaf** is the reverse of the `hash` that `createauxblock` returned: the double SHA-256 of the Keystead header in the byte order the hash function produces. Pool software that already handles Namecoin or Dogecoin reverses it this way.

**The slot** is Namecoin's `getExpectedIndex`, with chain ID `0x4B53`:

```
r = nonce * 1103515245 + 12345      (mod 2^32)
r = r + 0x4B53                      (mod 2^32)
r = r * 1103515245 + 12345          (mod 2^32)
slot = r mod size
```

**Use a tree of at least 8 slots.** Keystead's consensus accepts any power-of-two size, a one-slot tree included, but in trees of 2 or 4 slots Keystead's slot collides with other merge-mined chains for **every** nonce, and changing the nonce can't fix it (ADR 0055):

| Tree size | 2 | 4 | 8 | 16 | 32 | 64 |
|---|---|---|---|---|---|---|
| Keystead's slot at nonce 0 | 1 | 1 | 5 | 5 | 21 | 21 |
| Chains always colliding with it | Namecoin (1), Pepecoin (63), ESF (1,175) | Pepecoin (63), ESF (1,175) | none known | none known | none known | none known |

Two chains collide for every nonce exactly when their chain IDs are equal modulo the tree size. From 8 slots up, Keystead's slot is distinct from Namecoin (1), Dogecoin (98), Syscoin (16), Myriadcoin (90), Pepecoin (63), Bellscoin (16), Elastos (1,224) and Fractal Bitcoin (0x2024). There's no registry of chain IDs, so check any other chain you merge before you add it.

## 11. Testing on the testnet

Use release 0.2.5 or later. The testnet uses the same chain ID and the same calls as mainnet will.

1. **Download the node** (and `kstd-cli`) from https://keysteadcoin.com/download, the "Command-line tools" section:
   - Linux: `https://updates.keysteadcoin.com/testnet/binaries/linux/kstd-node` and `.../linux/kstd-cli`
   - Windows: `https://updates.keysteadcoin.com/testnet/binaries/kstd-node.exe` and `.../kstd-cli.exe`
2. **Verify them** before running. Each file has a minisign signature at the same URL plus `.minisig`:
   `minisign -Vm kstd-node -P RWRiF1DIeqXYPqPZHOcHmLhf85Onbs+cQD9D7N4wreFraIq5zrxFRHdk`
   It must say *Signature and comment signature verified*. The release's hashes are in https://updates.keysteadcoin.com/testnet/SHA256SUMS (signed the same way).
3. **Start the node** and let it sync (a few minutes):
   `kstd-node --network testnet --rpc-password-file /path/to/rpc-password --auxpow-algo sha256d`
   It finds the testnet's seed servers by itself. `kstd-cli --network testnet getblockchaininfo` shows progress.
4. **Get a testnet address.** In the Keystead wallet (testnet build, same download page), open Receive. Or on a server: `kstd-keytool new-key --network testnet --out pool.secret` prints a `tkstd1…` address and writes its secret key to `pool.secret`.
5. **Point your merge-mining at it** as an extra aux chain: RPC `127.0.0.1:29332`, the password from your file (any user name), chain ID `0x4B53`, a tree of at least 8 slots.
6. **Check it works:**
   - `createauxblock <your tkstd1 address> sha256d` returns a block, `chainid` 19283;
   - once your parent work meets the target, `submitauxblock` returns `true` and `getblockcount` goes up by one;
   - `getblock <the hash you mined>` finds it, and the block appears at https://keysteadcoin.com/explorer and on https://keysteadcoin.com/pools under the lane.

**About testnet difficulty.** The parent can be any chain on the lane's algorithm (Bitcoin mainnet, testnet or signet) or a dummy parent (§4), because Keystead checks only the parent header's work against its own target. That target follows the testnet's own hashrate on the lane, set by whoever is mining it at the time. The live figures are on the pools page. On the SHA-256d and Scrypt lanes it takes real ASIC hashrate today: a CPU won't find a block in any useful time.

## 12. Operating responsibly

**You hold your miners' coins.** Between a block and a payout, every coin your miners earned sits in your wallet. That is custody: keep the keys safe, pay on a published schedule, and find out which rules apply to you where you operate. Keystead doesn't run, back, insure or check third-party pools, and can't recover coins a pool loses or keeps.

**Fees:**
- Every block pays 0.5% of its reward to Keystead's dev fund and 0.5% to its liquidity-pool fund. These are consensus outputs: the node builds them, `coinbasevalue` already excludes them, and they aren't your fee. Don't present them as one.
- Your pool fee is yours to set. Show it publicly, with your payout scheme and threshold.
- Keystead itself charges pools nothing. The official Keystead pool's 1% fee applies only to the official pool.

**Don't withhold blocks.** Stakers reject blocks that were withheld or built on a minority fork, and a rejected block pays nothing (§3.2). Submit every block as soon as you find it.

**Getting listed.** Pools that meet these criteria are listed on the pools page (https://keysteadcoin.com/pools):
- working on **mainnet** (testnet pools aren't listed);
- its fee is shown publicly;
- no payment is asked or taken for a listing;
- a listing is not an endorsement. Keystead doesn't check a pool's payouts or how it holds miners' coins.

To be listed, or with questions about this guide, write to pools@keysteadcoin.com with your pool's name, URL, lanes, fee and payout scheme.
