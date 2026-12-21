# Keystead consensus specification

Status: **draft, development only.** This document is the source of truth; where code and spec disagree, the code is wrong.

Scope: what `crates/consensus` enforces today, the formats that freeze when the public testnet starts (Open Decision #13). Staking outputs are specified in §3.4, block voting in §4.6, staking rewards in §4.7, finality in §4.8 (whose rules are in `finality.md`, revision 8), four proof-of-work algorithms with AuxPoW and Monero merge mining in §4 and §4.3 (`multi-algo.md`), and delegation in §3.5 and §4.7 (`delegation.md`, revision 3). §10 lists what is settled, and which of it is built. Changing any format here after the freeze is a hard fork; new rules arrive by soft fork through the hooks of §10.7.

All integers are unsigned. All arithmetic is integer; division rounds down. "Invalid" means the block or transaction must be rejected.

## 1. Units

- 1 KSTD = 100,000,000 base units. Amounts are `u64` base units.
- `MAX_SUPPLY` = 21,000,000 KSTD = 2,100,000,000,000,000 units.

## 2. Encoding

- `u8`, `u32`, `u64`: fixed width, little-endian.
- List: `u32` count, then the items.
- A value must consume its whole buffer; trailing bytes are invalid.
- Hashes and lock hashes: 32 raw bytes.

### Hash functions

- `SHA256d(x)` = `SHA256(SHA256(x))`.
- `Tagged(tag, x)` = `SHA256(SHA256(tag) || SHA256(tag) || x)`, with `tag` as ASCII bytes.

| Use | Function |
|---|---|
| Block hash / proof of work | `SHA256d(header)` |
| txid | `Tagged("KSTD/txid/v1", stripped tx)` |
| wtxid | `Tagged("KSTD/wtxid/v1", full tx)` |
| Lock hash | `Tagged("KSTD/lock/v0", spend condition)`; a policy's `Tagged("KSTD/lock/v1", ...)`; a reserved witness version n's `Tagged("KSTD/lock/v{n}", program)` (§3.6), including a hash-locked coin's `Tagged("KSTD/lock/v2", program)` (§3.7) |
| Policy branch | `Tagged("KSTD/branch/v1", ...)` (§3.6) |
| Signature message | `Tagged("KSTD/sighash/v1", ...)`; a policy branch's `Tagged("KSTD/sighash/v2", ...)` (§3.3); a hash-locked coin's `Tagged("KSTD/sighash/v3", ...)` (§3.7) |
| Merkle leaf / node | `Tagged("KSTD/merkle/leaf", ...)` / `Tagged("KSTD/merkle/node", ...)` |
| Votes leaf | `Tagged("KSTD/votes/v1", list<Vote>)` |
| Extension leaf | `Tagged("KSTD/block-ext/v1", list<BlockExtension>)` (§4.1) |
| Stake-change leaf | `Tagged("KSTD/stake-change/v2", StakeChange)` (§4.1) |
| Stake root | `Tagged("KSTD/stake-leaf/v3", ...)`, `Tagged("KSTD/stake-node/v1", ...)`, `Tagged("KSTD/stake-rest/v2", ...)` with chunks `stake-rest-chunk/v1`, `Tagged("KSTD/stake-root/v3", ...)` (§4.10) |
| Chunked list | `chunked(T, items) = Tagged(T, count:u32 \| chunk …)`, each chunk `Tagged(T's name with "-chunk" before the version, then "/v1", item …)` over a run of 1,024 items (§4.10) |
| Vote message | `Tagged("KSTD/vote/v2", ...)` |
| Voter draw | `Tagged("KSTD/vote-draw/v1", ...)` |
| Finality leaves | `Tagged("KSTD/ffg-attestations/v1", list<Attestation>)`, `Tagged("KSTD/ffg-evidence/v1", list<Evidence>)` (§4.1) |
| Finality signing roots | `ffg_root(kind, data) = Tagged("KSTD/ffg/" + kind, magic:4 \| genesis_hash:32 \| fork_version:u32 \| data)`, kinds `vote` and `deposit` (§3.4, `finality.md` §1); the committee shuffle seed is `Tagged("KSTD/ffg/seed", ...)` (`finality.md` §3) |
| Finality state | `Tagged("KSTD/ffg-state/v1", ...)` and its chunked lists `ffg-validators/v2`, `ffg-stakes/v2`, `ffg-unbonding/v2`, `ffg-proven/v2`, `ffg-banned/v2` (`finality.md` §14) |
| Delegation | records `Tagged("KSTD/sn-record/v1", ...)`, `Tagged("KSTD/delegate/v1", ...)`; registry `sn-node/v1` (a node's leaf), chunked lists `sn-nodes/v1`, `sn-pending/v2`, `sn-tombs/v2`, and `sn-registry/v2` (`delegation.md`) |
| Monero chain id | `Tagged("KSTD/monero-chain/v1", magic)` (§4.3 rule 8) |
| Filter key | `Tagged("KSTD/filter-key/v1", prev_hash)` |
| Filter hash | `Tagged("KSTD/filter/v1", filter)` |
| Filter root | `Tagged("KSTD/filter-header/v1", filter hash \|\| parent filter root)` |

## 3. Transactions

```
Tx (stripped) = version:u32 | inputs: list<OutPoint> | outputs: list<TxOut> | lock_time:u32
                [ | extensions: list<Extension> ]     (version 3 only)
Tx (full)     = stripped | one Witness per input, in input order
OutPoint      = txid:32 | vout:u32
Extension     = type:u32 | data: list<u8>            (ADR 0047)
TxOut         = amount:u64 | lock:32 | OutputKind
OutputKind    = 0x00                                  (Pay)
              | 0x01 | vote_key:33 | reward_lock:32
                     | ffg_key:48 | deposit_sig:96       (Stake)
              | 0x02                                  (Unbonding)
              | 0x03 | bytes: list<u8>                (Data, at most 80 bytes)
              | code:u8 (0x04..=0xff) | payload: list<u8>   (Extension, at most 64 bytes)
SpendCondition= threshold:u8 | pubkeys: list<33 bytes>
Witness       = SpendCondition | sigs: list<IndexedSig>                 (version 2)
              | 0x00 | SpendCondition | sigs: list<IndexedSig>          (version 3, direct)
              | 0x01 | index:u8 | after:u32 | others: list<32 bytes>
                     | SpendCondition | sigs: list<IndexedSig>          (version 3, policy branch)
              | v:u8 (0x02..=0xff) | program: list<u8> | data: list<list<u8>>   (version 3, reserved)
IndexedSig    = key_index:u8 | sig:64        (compact ECDSA r||s)
```

The leading byte of a version 3 witness is its **witness version** (§3.6, ADR 0050). `others` holds at most 3 entries. A reserved `program` holds at most 1,024 bytes, and its `data` at most 16 items of at most 4,096 bytes in all; longer encodings are refused.

A transaction with zero inputs is a **coinbase**.

### 3.1 Spend conditions (addresses)

An output is locked to the hash of an m-of-n spend condition. A single-key address is 1-of-1.

A condition is well-formed when `1 <= threshold <= n <= 15`, the public keys are in strictly ascending byte order (so no duplicates, and one encoding per key set), and **every** key is a valid compressed secp256k1 point. Keys that do not sign a given spend are checked too, so a multisig cannot hide a key that could never sign.

### 3.2 Context-free transaction rules

1. `version` is 2 or 3. A version 2 transaction carries no extensions (its encoding has none). A version 3 transaction carries at most 8, with at most 1,024 data bytes in all, their types strictly ascending. Types 2 and 3 are delegation records (§3.5, `delegation.md` §2): each must decode exactly and pass its form rules, and neither may appear in a coinbase. No other type has a meaning; node policy (not consensus) refuses to relay or mine a transaction carrying one (§3.5).
2. At most 2,000 inputs and 2,000 outputs; full encoding at most 100,000 bytes.
3. Sum of outputs does not overflow and is `<= MAX_SUPPLY`.
4. Non-coinbase only:
   - at least one output; no output amount is zero, except a Data output's, which must be zero (§3.5);
   - at most one Data output, and its lock is 32 zero bytes;
   - no outpoint appears twice in the inputs;
   - every witness of version 0 or 1 has a well-formed condition and exactly `threshold` signatures, with strictly ascending `key_index` values, each `< n`;
   - a version 1 witness has `index <= len(others)` (so at most 4 branches in all); a reserved witness (version 2 to 255) has an empty condition (threshold 0, no keys), no signatures, a program of at most 1,024 bytes, and data of at most 16 items and 4,096 bytes in all (§3.6);
   - a version 2 transaction's witnesses are all direct (its encoding has no witness version);
   - the `vote_key` of every Stake output is a valid compressed secp256k1 point, and its `ffg_key` passes BLS KeyValidate (`finality.md` §1).

### 3.3 Input rules (need the UTXO set)

For a non-coinbase transaction in a block at height `H`:

1. `lock_time <= H`.
2. Every input's outpoint is unspent.
3. A coinbase output created at height `h` is spendable only when `H - h >= 100`.
4. The witness opens the spent output's lock (not checked for an Extension coin, §3.5): for a direct witness, the condition hashes to it (§3.1); for a policy branch or a reserved version, as in §3.6.
5. Every signature verifies (secp256k1 ECDSA, low-S only) against `pubkeys[key_index]` over (not checked for an Extension coin, §3.5):

   `Tagged("KSTD/sighash/v1", magic:4 | txid:32 | input_index:u32 | spent TxOut)` for a direct witness;
   `Tagged("KSTD/sighash/v2", magic:4 | txid:32 | input_index:u32 | spent TxOut | index:u8)` for a policy branch, `index` being the branch's place in the policy.

   `magic` is the network's magic bytes, so signatures do not transfer between networks. The txid covers every input outpoint and every output. A reserved witness has no signatures in its witness fields; a hash-locked spend carries its own in its data (§3.7).
6. Sum of inputs `>=` sum of outputs. The difference is the **fee**.
6a. A policy branch with wait `after` spends a coin created at height `h` only when `H - h >= after` (§3.6; not checked for an Extension coin). If it spends a Stake coin and `after > 0`, every output's lock equals that coin's lock (§3.6).
6b. From `hashlock_height`, a witness of version 2 meets the rules of §3.7 (not checked for an Extension coin).
7. The staking rules of §3.4.

### 3.4 Staking outputs

Every output has a kind. All kinds are owned through `lock` and spent with the same witness; the kind adds rules.

- **Pay**: an ordinary coin.
- **Stake**: coins locked for staking. `vote_key` is the key that will sign this stake's block votes (or delegate them, §3.5); it is separate from the keys behind `lock` and can never move the coins. `reward_lock` is where the stake's rewards will be paid. `ffg_key` is the BLS key that signs its finality votes, always its owner's own (`finality.md` §2, owner decision E1), and `deposit_sig` is that key's signature over `ffg_root("deposit", ffg_key:48 | lock:32 | reward_lock:32 | amount:u64)`, which proves possession of the key and binds it to this stake.
- **Unbonding**: coins leaving staking.

Rules, for a non-coinbase transaction in a block at height `H`:

1. A Stake output's amount is `>= min_stake`.
2. If any input spends a Stake coin, then **every** input spends a Stake coin and **every** output is Unbonding. (Staked coins leave only through unbonding, and cannot be mixed with other coins to dodge the delay.)
3. Otherwise no output may be Unbonding.
4. An Unbonding coin created at height `h` is spendable only when `H - h >= unbonding_delay`, and not before its withdrawable epoch in the finality state (a finality epoch, `height / checkpoint_interval`, not a staking epoch), which stays unset, so the coin waits, until the exit queue has processed the stakes it came from (`finality.md` §2). After that it is spent like a Pay coin.
5. Unstaking is allowed at any time, including before the stake has aged.
6. A transaction that spends Stake coins pays a fee of at most `min(1,000 × (its full encoded size in bytes), 250,000 × (its number of inputs))` base units (the per-input part: pentest F-31, ADR 0087, so padding a transaction can't raise the cap past 0.0025 KSTD per stake). Without this cap a staker who also mines could move a stake out as a fee and collect it as an ordinary mining reward after 100 blocks, skipping the unbonding delay.
7. Every new Stake output's `deposit_sig` verifies; every Stake coin one transaction spends carries the same `ffg_key`; and no Stake output may use a finality key that evidence has burned (`finality.md` §2, §8).

A stake is an unspent Stake output. It is **eligible** at height `H` when `H >= h + stake_age`, where `h` is the height that created it. Heights are grouped into epochs of `epoch_length` blocks, epoch 0 starting at genesis, and each epoch into voter periods of `voter_period` blocks (which divides `epoch_length`). The eligible set decides who votes on blocks (§4.6) and who is paid for it (§4.7). The voter set, and with it the staking rate (§4.7), is retaken every voter period.

The output kind is part of the output's encoding, so it is covered by the txid, by signatures (which commit to the spent output), and by the UTXO set.

### 3.5 Data outputs, extensions and extension outputs (ADR 0047)

- **Data output** (kind `0x03`): up to 80 bytes and no coin. Amount 0, lock 32 zero bytes, at most one per transaction, never in a coinbase (§7: coinbase outputs are Pay). It never enters the UTXO set and is never spendable (an input naming one is invalid), and it is not an item of the block filter (§4.5).
- **Extensions** (version 3): see §3.2 rule 1. The txid covers them, so every signature does too. A coinbase may be version 3 and carry extensions under the same limits, so a later upgrade can give them a use there; today's rules give them none there. **Types in use:** 2, a service-node record (`NodeRecord`), and 3, a delegation record (`DelegationRecord`), from `delegation_height` (§8): their encodings, signatures (`KSTD/sn-record/v1` by the node key, `KSTD/delegate/v1` by the stake's `vote_key`) and effects on consensus state are `delegation.md` §2–§4. **Reserved type** (no meaning yet): 1 for an asset issue (ADR 0062).
- **Node policy (records):** a node relays and mines delegation records once they hold on its tip (`delegation.md` §8); any other extension is held back as below.
- **Output kinds and versions are independent:** a version 2 transaction may create Data and Extension outputs too. Only the extensions list needs version 3.
- **Extension output** (kinds `0x04` to `0xff`): reserved for later upgrades, which give a kind rules of its own by soft fork. Until then an Extension coin is spent with no check of its witness beyond its form (§3.2 rule 4): the condition need not hash to its lock, and no signature is verified. Its amount counts like any other, and it is spendable on the same terms as a Pay coin. A later rule can only *add* checks within today's witness form (a well-formed spend condition and exactly `threshold` signatures), with anything more carried in extensions. **Reserved kind** (no meaning yet): `0x04` for an asset output, payload `asset_id:32 | amount:u64` (ADR 0062).
- **Not held:** an Extension coin is anyone's to spend until an upgrade gives it rules, so it is no part of an address's balance or a fund's total (node and wallet accounting, not consensus).
- **Node policy (not consensus):** a node neither relays nor mines a transaction that carries any extension, creates an Extension output, or spends one, so nobody's coins are put where anyone could take them before an upgrade activates. A block containing one is valid.

### 3.6 Policies and witness versions (ADR 0050)

A **policy** is 1 to 4 **branches**, any one of which may spend the coin. A branch is a spend condition (§3.1) and a wait `after:u32`, in blocks (0: any time). Inheritance is two branches: the owner's condition with no wait, and the heir's with a wait of N blocks.

```
branch_hash = Tagged("KSTD/branch/v1", after:u32 | SpendCondition)
policy lock = Tagged("KSTD/lock/v1", count:u8 | branch_hash_0 | … | branch_hash_{count-1})
```

A coin is locked to a policy by paying to its lock, like any other address. Spending it reveals only the branch used: a version 1 witness gives that branch's condition and `after`, its place `index`, and the other branches' hashes in order (`others`). The lock is recomputed by inserting this branch's hash at `index` among `others`.

The wait counts from the height that **created the coin** (a relative lock). Any spend by an earlier branch makes new coins, so an owner who keeps using the coins keeps restarting the heir's wait by itself; no absolute date needs refreshing. Policy coins are otherwise ordinary: every kind rule of §3.4 applies, and coinbase maturity applies on top of a wait.

**Staked policy coins.** Voting never spends a Stake coin, so a branch's wait keeps running while the owner stakes. A branch with `after > 0` may unstake a Stake coin only if **every output keeps that coin's lock**. The Unbonding coins are new, so the wait starts again from their creation. When the wait is longer than `unbonding_delay`, a living owner can take them back first through a branch without a wait; otherwise both may spend once the delay ends. A branch with no wait unstakes to any lock. The same reasoning applies to any transaction that uses a Stake coin without spending it (delegation records, §3.5): such rules must not let an active owner look inactive.

A branch signature commits to the branch's place (sighash v2, §3.3 rule 5), so it cannot be moved to another branch with the same keys and a shorter wait. Branch hashes commit to `after`, so the wait cannot be changed either.

**Witness versions.** In version 3 transactions each witness starts with a version byte: 0 is direct (§3.1), 1 a policy branch, and 2 to 255 are **reserved** for upgrades. A reserved witness carries a `program` and `data`. It opens the lock `Tagged("KSTD/lock/v{v}", program)`, `{v}` being the version in decimal; nothing else is checked. The data is not part of the lock, so it can change from spend to spend: it is where an upgrade puts signatures or other per-spend proofs. A later soft fork gives a version rules of its own. **Node policy (not consensus):** a node neither relays nor mines a transaction with a reserved witness, so nobody's coins can be taken before an upgrade activates. A block containing one is valid.

Version 2 transactions are unchanged; spending a policy coin needs version 3.

Witness version 2 has rules of its own from `hashlock_height` (§3.7); versions 3 to 255 stay reserved.

### 3.7 Hash-locked coins (witness version 2, ADR 0088)

A coin either of two parties can take: one by revealing a secret, the other after a wait. It is the KSTD side of an atomic swap; the other chain's side (a Bitcoin-style hash time-locked script) locks to the same hash, so claiming on one chain reveals the secret that claims on the other.

```
program = hash:32 | claim: SpendCondition | refund_after:u32 | refund: SpendCondition
lock    = Tagged("KSTD/lock/v2", program)                 (as every reserved version, §3.6)
data    = [ 0x00 ] | secret:32 | list<IndexedSig>         (claim: three items)
        | [ 0x01 ] | list<IndexedSig>                     (refund: two items)
```

Each data item is a `list<u8>` (§3.6); the signatures item holds a `list<IndexedSig>` encoding (§3.1), at most 15 entries.

**Rules,** for an input whose witness is version 2, spending a coin that isn't an Extension coin, in a block at height `H >= hashlock_height`:

1. The program decodes exactly, with nothing left over, and both conditions are well formed (§3.1). Otherwise no spend of the coin is valid. Like every reserved program it is at most 1,024 bytes (§3.2 rule 4); a program is `46 + 33 × (keys in both conditions)` bytes, so the two sides hold at most 29 keys between them, and a coin paid to a larger program can never be spent. Wallets check a proposed lock against this before paying to it.
2. The data is one of the two forms above exactly: no other item count, first item, secret length, or bytes after the signature list.
3. **Claim:** `SHA256(secret) == hash` (single SHA-256, as Bitcoin's `OP_SHA256`). The secret is exactly 32 bytes, as swap scripts on the other chains require (`OP_SIZE 32`), so a secret one chain accepts is never refused by the other.
4. **Refund:** the coin, created at height `h`, has `H - h >= refund_after` (a relative wait, as a policy branch's, §3.6). If it spends a Stake coin and `refund_after > 0`, every output's lock equals that coin's lock (§3.6).
5. The chosen side's condition has exactly `threshold` signatures, key indexes strictly ascending and each below the number of keys, and every one verifies (§3.3 rule 5) over

   `Tagged("KSTD/sighash/v3", magic:4 | txid:32 | input_index:u32 | spent TxOut | way:u8)`, `way` being `0x00` for a claim and `0x01` for a refund,

   so a signature for one way is no use for the other, and none moves to or from a direct or policy spend.

Every kind rule of §3.4 applies to the coin as to any other. Below `hashlock_height`, version 2 is reserved as in §3.6: its program opens the lock and nothing else is checked. These rules only add checks, so their activation is a soft fork. **Node policy:** from `hashlock_height`, a node relays and mines version 2 spends (they are checked in full); versions 3 to 255 are still refused.

**Values:** `hashlock_height` is 0 on every network: regtest, testnet and mainnet (checklist 1.6, ADR 0088 §7). No coin is ever funded under the reserved rule; when swaps open on mainnet is the wallet's decision, not a height.

Swap protocols, their timeouts and finality waits are wallet rules, not consensus (ADR 0088).

## 4. Blocks

Header v4 (`header-v4.md` §1):

```
Header = version:u32 | prev_hash:32 | merkle_root:32 | filter_root:32 | stake_root:32
       | reserved:32 | time:u64 | bits:u32 | algo:u8 | nonce:u64 | extra:32
                                                                    (217 bytes)
Block  = Header | pow_proof: PowProof | txs: list<Tx> | votes: list<Vote>
       | extensions: list<BlockExtension>
       | attestations: list<Attestation> | evidence: list<Evidence>
                     (at most 5 votes, 8 extensions, 64 attestations, 4 evidence)
PowProof = 0x00                                 (native: the header's own work)
         | 0x01 | AuxPow                        (merged: SHA-256d and Scrypt only)
         | 0x02 | MoneroProof                   (merged with Monero: RandomX only)
AuxPow = parent_coinbase: bytes (≤ 100,000) | parent_hash:32
       | coinbase_branch: list<32> (≤ 32) | coinbase_index:u32
       | chain_branch: list<32> (≤ 30)    | chain_index:u32
       | parent_header: 80 bytes                 (a whole proof ≤ 101,000 bytes)
MoneroProof = monero_header: bytes (≤ 256) | coinbase: bytes (≤ 100,000)
       | tx_count: u64 | tx_branch: list<32> (≤ 32)
       | aux_index: u32 | aux_count: u32 | aux_branch: list<32> (≤ 32)
                                                 (a whole proof ≤ 101,000 bytes)
Vote   = stake: OutPoint | block:32 | approve:u8 (0 or 1) | signals:u32 | sig:64
BlockExtension = type:u32 | data: bytes
VoteData    = slot_height:u64 | source_epoch:u64 | source_hash:32
            | target_epoch:u64 | target_hash:32
Attestation = committee:u32 | VoteData | bits: list<u8> | sig:96
IndexedVote = keys: list<48 bytes> (1 to 64, ascending) | VoteData | sig:96
Evidence    = first: IndexedVote | second: IndexedVote | pops: list<key:48 | pop:96> (≤ 128)
```

`stake_root` is the stake root of the block's voter period (§4.10, §4.3 rule 9). `reserved` is held for a future UTXO-set commitment. `algo` names the block's proof-of-work algorithm (`multi-algo.md` §1, ADR 0068): 0 SHA-256d, 1 Scrypt, 2 RandomX, 3 KawPow. `extra` is RandomX's seed or KawPow's mix, and 32 zero bytes for SHA-256d and Scrypt. The nonce is not the header's last field: `extra` follows it.

**The proof container** (`multi-algo.md` §2). `pow_proof` shows the header's work was done; it isn't covered by a format-4 block's hash (a format-5 block's id covers it, below), and it doesn't count toward the block's size. The native proof (`0x00`), AuxPoW (`0x01`, `multi-algo.md` §5) and Monero proofs (`0x02`, `multi-algo.md` §8.3) are defined. In a block, `AuxPow` and `MoneroProof` use this encoding (u32 lengths, each capped before anything is allocated; `parent_coinbase` is the parent's coinbase in Bitcoin serialization, as a byte string). The whole-proof cap of 101,000 bytes is measured on this encoding, tag byte included, and is a validity rule however the block arrives. The aux-block RPC takes the same fields in Namecoin's serialization instead, as pool software sends them, and P2Pool's merge-mining interface takes a whole Monero block; both are converted to this encoding and held to the same cap. A block rejected only because its proof failed must not have its hash marked invalid: the same header may come back with a valid proof.

**Block id and header format 5 (ADR 0114).** A header's `commitment` is `SHA-256d(header)`: what native SHA-256d work covers and what the merged proofs commit to (the AuxPoW leaf, the Monero tag), and the id of a **format-4** block. A **format-5** block's id covers its proof: `id = Tagged("KSTD/block-id/v1", commitment ‖ SHA-256(pow_proof))`, the proof in this encoding (re-encoded after decoding, never the bytes as received). So two proofs of one header are two blocks. `prev_hash`, votes, finality checkpoints and every place that names a block use the id; the merged-mining interfaces keep the commitment. A format-5 AuxPoW proof's `parent_hash` must be zero (the check never reads it, so it would otherwise give new ids for free). Each block's format is fixed by its height (§4.3 rule 2): format 5 from `proof_bound_id_height` (mainnet and regtest 1, testnet set with its switch release), format 4 below it; every genesis is format 4.

`version` holds two things (ADR 0053): its low 8 bits are the header format (4, or 5 from `proof_bound_id_height`, ADR 0114), and bits 8 to 28 are 21 **signal bits** for upgrades (§4.9). Signal bit `b` (0 to 20) is bit `8 + b` of `version`. Bits 29 to 31 are reserved for a later change to the signalling scheme itself; they are not signal bits, and like signals they never make a block invalid.

`attestations` and `evidence` are finality's data (§4.8, `finality.md` §3, §4, §8): BLS aggregate votes on checkpoints, and proof of a double or surround vote. Their rules are `finality.md`'s; §4.2 rule 9 lists those checked without chain state. They count toward the block's 1,000,000 bytes.

### 4.1 Merkle root

Leaves are `Tagged(leaf, wtxid)` for each transaction in order, then **one stake-change leaf** (below), then, **only when the block carries extensions** (§4.2 rule 7), one leaf `Tagged(leaf, Tagged("KSTD/block-ext/v1", list<BlockExtension>))`, then **the attestations leaf** `Tagged(leaf, Tagged("KSTD/ffg-attestations/v1", list<Attestation>))` and **the evidence leaf** `Tagged(leaf, Tagged("KSTD/ffg-evidence/v1", list<Evidence>))`, both present in every block even when empty (so each tail leaf's place names its kind, `finality.md` §3), followed by **one leaf for the votes**: `Tagged(leaf, Tagged("KSTD/votes/v1", list<Vote>))`, present even when the block carries no votes. **The votes leaf is always the last leaf:** any leaf a later change adds goes before it, so a light client's proof of a block's votes keeps its shape. Each level pairs adjacent nodes as `Tagged(node, left || right)`; an unpaired last node moves up **unchanged** (it is not duplicated). Proof of work therefore covers the votes and the extensions, and a block's votes can be shown to a light client with an ordinary merkle branch. Within header v4, a block without extensions has no extension leaf at all; the stake-change leaf is always present.

**The stake-change leaf** (`header-v4.md` §1) is computed from the block, not carried in its encoding:

```
StakeChange = spent: list<OutPoint> | created: list<OutPoint> | records: list<txid:32>
leaf        = Tagged(leaf, Tagged("KSTD/stake-change/v2", StakeChange))
```

- `spent` lists every input of every non-coinbase transaction that has at least one Unbonding output. Under §3.4 rules 2 and 3 such a transaction spends only stakes, so `spent` needs no UTXO lookup and rule 2 of §4.2 stays context-free.
- `created` lists every Stake output, as `(txid, vout)`. Coinbase outputs are never stakes (§7).
- `records` lists, in block order, the txid of every non-coinbase transaction carrying a type 2 or 3 extension (a delegation record, §3.5), so a light client learns of every record (`delegation.md` §5).
- `spent` and `created` are sorted by outpoint, ascending: `txid` as 32 bytes, then `vout` as a number. Their order doesn't depend on where transactions sit in the block.
- All three lists may be empty; the leaf is then the hash of three zero counts (12 bytes).
- Each list holds at most `MAX_STAKE_CHANGES` = 27,000 entries (§4.2 rule 8).
- Stakes removed without a spend never go in this leaf. Finality's burns follow from the block's evidence (`finality.md` §8), which every node and light client applies; any later kind would come through the extension area (§4.2 rule 7) by soft fork (ADR 0081).

Test vectors: `tests/vectors/header_v4.json` (`header_v4.py`).

### 4.2 Context-free block rules

1. At least one transaction; full encoding, without `pow_proof`, at most 1,000,000 bytes.
2. `merkle_root` matches.
3. (Removed, ADR 0081: `reserved` takes any value until a soft fork defines it.)
4. `filter_root` matches (§4.5). This needs the parent's `filter_root`, which is in the parent's header.
5. The first transaction is a coinbase and no other is.
6. Every transaction passes §3.2.
7. **The extension area** (ADR 0053): at most 8 extensions, their `data` at most 65,536 bytes in all, and their types strictly ascending (so none appears twice, and there is one order). The current rules give no type a meaning and check nothing else about them; a later soft fork gives a type rules of its own (§4.9). The cap can never be raised by a soft fork, so it is sized for finality data (ADR 0053). **Reserved types** (no meaning yet): 3 for per-block asset settlement (ADR 0062). Types 1 and 2, once held for burns and finality data, are released: finality has its own block fields (ADR 0081). The extensions count toward the 1,000,000-byte limit of rule 1. **Node policy (not consensus):** a node's own block templates carry no extensions. A block that carries some is valid and is relayed.
8. Each list of the stake-change leaf (§4.1) holds at most 27,000 entries. Only a block that breaks other rules could exceed this; the cap is there so a reader of the leaf can check a list's count before allocating.
9. **Finality data without chain state** (`finality.md` §4, §8): at most `max_attestations_per_block` attestations, in ascending (not strictly) `(target_epoch, committee, data)` order, with no two identical (the same key with different bits is allowed); at most `max_evidence_per_block` pieces of evidence, each of the right shape (each vote names 1 to `max_evidence_signers` keys in ascending order, the two votes conflict, they share a key, the inline proofs ascend and are for named keys); and the BLS budget: attestations + 2 × evidence + inline proofs + new Stake outputs `≤ max_bls_per_block`.

### 4.3 Header rules

For a block at height `h` whose parent is `P`, in this order (cheapest first: no proof-of-work hashing until everything before it passes; `multi-algo.md` §2):

1. `prev_hash == id(P)` (ADR 0114: the commitment while `P` is format 4).
2. `version & 0xff` is the format due at `h` (ADR 0114: 5 from `proof_bound_id_height`, 4 below; any signal bits, §4.9); `algo` is 0 to 3; `extra` is zero for SHA-256d and Scrypt; `reserved` may hold any value (ADR 0081).
3. `bits` equals the required difficulty of the block's algorithm (§5).
4. `time >` the median `time` of the last 11 ancestors (fewer near genesis; the upper median for even counts).
5. `time <= now + max_future_secs`, where `now` is the validating node's clock. This is the only wall-clock input to consensus; a block failing it may become valid later and is not marked invalid.
6. **The cap** (`multi-algo.md` §7, ADR 0056). The cap is in force when at least 3 algorithms each have at least 10 blocks among the block's last 100 ancestors (genesis not counted). While it is, a block whose algorithm would have more than 40 of the 100 (the block and its 99 ancestors) is invalid, **unless it takes the escape**: its `time` is at least `cap_escape_secs` after `time(P)`.
7. **The seed** (RandomX, before any RandomX work). The **native seed** is the id of the block at `seed_height(h)` (ADR 0114: its commitment while it is format 4) on this block's chain, where `seed_height(h) = 0` if `h <= 2,112`, else `(h − 65) & ~2,047` (Monero's schedule, `multi-algo.md` §8.1). A native proof's `extra` is the native seed. A Monero proof's `extra` is the native seed, or a **merged seed** the merged-seed rule allows at `h` (§10.2): one live at `h`, or an introduction, allowed when no other merged seed was introduced at a height `i` with `h − i ≤ G`. Which seeds are live is decided from headers alone (every RandomX header whose `extra` isn't its native seed names a merged seed, cancelled blocks included).
8. **The proof** (`multi-algo.md` §3), with `T` the target encoded by `bits`, no easier than the algorithm's limit (§8):
   - SHA-256d: `SHA256d(header)`, read big-endian, `<= T`;
   - Scrypt: `scrypt(P = header, S = header, N = 1024, r = 1, p = 1, 32 bytes)`, read little-endian, `<= T`;
   - RandomX: `RandomX(key = extra, input = header)`, read little-endian, `<= T`;
   - KawPow: with `header_hash = SHA256d(header with nonce and extra zeroed)` in the order produced (not reversed, unlike Ravencoin), Ravencoin's KawPow at block number `h` gives `(mix, final)`; `mix == extra` and `final`, read big-endian, `<= T`. The final hash computed from the claimed mix alone is checked against `T` first.
   - **AuxPoW** (`0x01`): only for SHA-256d and Scrypt blocks, and the header's `nonce` is zero; then `multi-algo.md` §5's rules 1–5 with `chain_id = 0x4B53` (ADR 0055) and the block's commitment (ADR 0114) as the leaf: the parent coinbase at index 0 of the parent header's Merkle tree, the chain tree, the marker once and immediately before the first occurrence of the chain root (reversed), the tree size and nonce after it, KSTD's slot, and the parent header's SHA-256d (algo 0) or scrypt (algo 1), read little-endian, `<= T`. Refused as well: a proof over its caps (the coinbase 100,000 bytes, the coinbase branch 32 hashes, the chain branch 30, the whole proof 101,000); a `parent_coinbase` that is in segwit serialization, has no inputs, has a non-canonical length, or holds bytes after the transaction (in the RPC's Namecoin form, the transaction's end is found by parsing it); and the legacy marker-less form. Unlike Namecoin, a segwit-serialized coinbase is refused, so pools submit it stripped of witness data. In a format-5 block the proof's `parent_hash` must be zero (ADR 0114).
   - **Monero** (`0x02`): only for RandomX blocks, and the header's `nonce` is zero; then `multi-algo.md` §8.3's rules 1–4 with the block's commitment (ADR 0114) as the leaf and `unique_id = Tagged("KSTD/monero-chain/v1", magic)`:
     - the coinbase parses as a Monero miner transaction of the one accepted shape (version 2, one generating input, outputs to a key or a tagged key, RingCT type 0, nothing after it); its `tx_extra` parses field by field (padding, public key, nonce of at most 255 bytes, merge mining, additional public keys, Minergate; any other field refuses it) and holds exactly one merge-mining tag, whose size byte fits its contents exactly and whose tree size is minimally encoded;
     - `aux_count` is the tag's chain count (1 to 256) and `aux_index` is KSTD's slot, `u32_le(SHA256(unique_id ‖ aux_nonce:u32 LE ‖ "m")[0..4]) mod aux_count` (0 for one chain); `aux_branch`, in the shape that `(aux_index, aux_count)` gives in Monero's tree (pairs combined from the end of the list first), leads from the block hash to the tag's root;
     - `tx_branch`, in the shape `tx_count` gives with the coinbase at index 0 (`1 ≤ tx_count ≤ 2^20`), leads from the coinbase's hash (version 2: Keccak of the prefix's hash, the RingCT base's hash and 32 zero bytes) to the transaction root;
     - `RandomX(key = extra, input = monero_header ‖ root ‖ varint(tx_count))`, read little-endian, `<= T`.

     A Monero hard fork that changes the miner transaction's shape needs a matching KSTD update (`multi-algo.md` §11).
9. **`stake_root`** equals the hash of the stake root fixed at the first block of the block's voter period (§4.10). For a block that opens a period, that is its own root, computed after its votes on `P` take effect (so a cancellation of `P` counts) and before its own transactions. For genesis's period it is the empty root. This needs the chain state, so it is checked when the block is connected, not from the header alone.

### 4.4 Fork choice

The active chain is the valid chain with the most cumulative work, counted in at least 320 bits. A block's work is `multi-algo.md` §6.1's: its difficulty relative to its algorithm's reference, scaled by the geometric mean of all four algorithms' references, at most that mean. With `F(B) = floor(2^256 / (target(B) + 1))`:

```
R_b  = max( M_b − floor(M_b × decay_b / 75), REF0_b )     # REF0_b if b has no block at all
M_b  = lower median of the F of algorithm b's last ≤ 101 blocks (among the block and its
       ancestors, any depth, genesis excluded), padded with REF0_b to 101 values
decay_b = 0 if age_b <= 25, else min(age_b − 25, 75)       # age_b: blocks since b's latest
REF0_b  = F of algorithm b's limit
G    = isqrt(isqrt(R_0 × R_1) × isqrt(R_2 × R_3))
work = min( floor(G × F(block) / R_algo), G )
```

**Two exceptions add no work at all**, whatever the block carries:
- **the escape:** `time(block) − time(parent) >= cap_escape_secs` (`multi-algo.md` §7, the literal wording, ADR 0056), in every period;
- **the vote timeout:** `time(block) − time(parent) >= vote_timeout_secs` (ADR 0054) where the parent's voter period can have voters (§4.6, ADR 0036). Since the escape is shorter, every such block already adds no work by the escape.

Votes such a block carries are still checked, still pay voters, still scale its subsidy and can still cancel its parent; only their effect on work is gone. Work is a function of headers alone, for full nodes and light clients alike.

**Finality comes first (`finality.md` §9).**
- A node never makes active a chain that lacks its own finalized checkpoint or the network's **assumed checkpoint** (shipped with each release; genesis until one is set). **Finality is never reverted.**
- Among the chains that remain, the one whose tip has the higher **unrealised justified epoch** wins, but only between branches sharing the registry their justifications rest on; then work, then length (below); on an exact tie the chain seen first stays, and at start-up the smaller tip hash.
- A competing branch with no more work than the tip is evaluated only within `fork_eval_depth` blocks and with at least `fork_eval_min_work_bp` of the node's own work over the same heights (node policy, with network parameters); a heavier branch is always evaluated.
- A branch finalising a checkpoint that conflicts with the node's own is never followed by itself: the node keeps its chain, raises a loud alert, gathers the evidence, and leaves the choice to its operator (`finality.md` §9 rule 6).

Between chains of equal work, the one with more blocks wins; on an exact tie the chain seen first stays. Length decides only when work is equal. That is what lets the chain advance through blocks that add no work, and lets nodes that saw competing ones converge, as in plain longest-chain mining. Such a branch grows by at most one block per `cap_escape_secs` of timestamp, so hashrate cannot make one grow faster.

### 4.5 Block filter commitment

Every header commits to a compact filter of its block, so a light wallet can detect a server that hides a coin from it. The construction is the Golomb-coded set of Bitcoin's BIP158 with the same parameters, `P = 19` and `M = 784931`.

**Items.** The set (duplicates removed) of:
- the 32-byte lock of every output of every transaction, coinbase included, except Data outputs (§3.5);
- `txid:32 | vout:u32` (36 bytes) for every input of every transaction.

**Key.** Let `K = Tagged("KSTD/filter-key/v1", prev_hash)`. `k0`, `k1` = bytes 0..8 and 8..16 of `K`, each read as a little-endian `u64`. (BIP158 keys by the block's own hash; here the filter is committed inside that hash, so the parent's is used. It is hashed first because its leading bytes are proof-of-work zeros.)

**Encoding.** With `N` items and `F = N * M`:
1. Map each item to `floor(SipHash-2-4(k0, k1, item) * F / 2^64)`.
2. Sort the values ascending. Equal values are kept.
3. For each value, take the difference `d` from the previous value (the first from 0). Write `d >> P` one-bits, a zero-bit, then the low `P` bits of `d`, most significant first.
4. Bits fill bytes from the most significant bit; unused bits of the last byte are zero.

```
Filter = N:u32 | data: list<u8>
```

**Commitment.** `filter_root = Tagged("KSTD/filter-header/v1", Tagged("KSTD/filter/v1", Filter) || parent.filter_root)`, with 32 zero bytes standing in for the parent of genesis. Because the roots are chained, one header commits to every filter before it.

A block whose `filter_root` differs is invalid. The filter of the genesis block is empty (`N = 0`, no data).

Light-wallet use (not consensus): fetch a block's filter from any server, recompute the root from it and the previous header's `filter_root`, and compare with the header. Then download in full every block whose filter matches a lock or outpoint the wallet cares about. A filter never misses an item it contains; it wrongly matches about once in 784,931 lookups.

### 4.6 Stake voting

Every block is voted on by stakes, and the votes on block `N` are carried in block `N+1`.

**Voter snapshot, fixed a period early** (`header-v4.md` §2, built in P5-3 step B2). At the first block of each voter period (height `E`, a multiple of `voter_period`), the voter set of the **next** period, the one starting at `E + voter_period`, is fixed: every stake in the UTXO set as it stands *after* applying `E`'s votes on its parent and *before* `E`'s own transactions, that is eligible at `E + voter_period` (§3.4: stake age counted to that height), less the absent stakes (below). So every block of a period knows its voters a whole period ahead.
- **When it is final.** The set is fixed when `E` is connected. If `E + 1`'s votes later cancel `E`'s transactions, nothing changes, because `E`'s transactions were never part of it.
- **Empty periods.** A period whose start can't have voters (epoch 0, or below `voting_start_height`, ADR 0036) has an empty set; the test is keyed to the **target** period's start, not to `E`. The first two periods are empty too, since their snapshot would be fixed at or before genesis. The chain runs on mining alone until the first period boundary at or after `voting_start_height`. Stakes may be created earlier, and their age counts.
- **Spent stakes stay drawn.** A stake spent after its snapshot point stays in the set, drawable and paid, for up to two periods (the rest of the period `E` opens, and the next). Its coins stay locked at least that long: `unbonding_delay ≥ 2 × voter_period + 1` is a parameter test.
- **New stakes vote at the same height as with a period's own snapshot,** because `stake_age > voter_period` (also a parameter test): a stake eligible for a period always existed when that period's snapshot was fixed.
- **Absence takes effect a period later:** judged on the period that ended at `E − 1`, it removes stakes from the period starting at `E + voter_period`.

**Outpoint order** (here and in the drawing order) compares `txid` as 32 bytes lexicographically, then `vout` as a number. Note that this is **not** the byte order of the 36-byte encoding once `vout ≥ 256`.

Votes on a block use the voter set fixed for that block's voter period (at the first block of the period before). Voting is **active** for a voter period when the period can have voters (past epoch 0 and at or after `voting_start_height`) and at least `min_voting_stakes` stakes are **eligible** for it, counted **before** absent stakes are left out (ADR 0054). Absence never changes whether a period is active; the snapshot records the answer, since the stakes left in it can no longer tell.

**Absent stakes sit out a voter period.** When the snapshot is fixed at `E` (for the period starting at `E + voter_period`), and voting was active in the period that just ended and is active in the target period, look back over that period (heights `E - voter_period` to `E - 1`, each block `M` together with the votes its child carried). For every block `M` there, count each committee member (ranks 0 to 4 of `M`, or fewer if the snapshot is smaller) as having one **seat**, and count a **carried vote** for every stake whose vote the child of `M` carried, at any rank (a backup vote is attendance too). A stake with zero carried votes is left out of the new snapshot if it has at least `absence_min_slots` seats, or if at least `absence_min_slots_after_timeout` of its seats were on blocks `M` that waited out the timeout (the child of `M` carried fewer than 3 votes). The second bar counts only seats on timed-out blocks: there no three votes could be found for a whole timeout, which a miner cannot fake on the honest chain without giving up its subsidy and its block's work. During a real outage, though, the miner of a block that has already waited out the timeout can leave out a vote it has, at the cost of a fifth of its PoW subsidy per vote left out, and so sit out an online stake whose only seat in the period that was (for one period). It is not penalised otherwise, and is back in the snapshot after (it is judged only on periods in which it was a voter). The bar is "none carried at all" because the miner of the next block chooses which votes to carry: one miner can make a stake miss one slot, but only every miner together can make it miss all of them.

**Absence is capped (ADR 0054).** The absent stakes are walked in this order: most seats on timed-out blocks (seats on blocks `M` whose child carried fewer than 3 votes), then most seats, then outpoint order. Each is left out only if, with it, the weight left out stays at most a third of the eligible weight (`left_out × 3 <= eligible_total`, in base units) and at least `min_voting_stakes` stakes stay in; otherwise it stays in, and the walk goes on to the next. Eligible weight and count are taken before anything is left out. So on a private branch a staker holding a share `s` of one snapshot holds at most about `1.5 s` of the next, and an active period can always produce 3 votes.

Block `N` is **in force** when voting is active for `N`. Only blocks in force are voted on and pay voters. (An earlier rule suspended voting after repeated timeouts; it was removed because it let hashrate without stake skip voting for most of an epoch. Blocks that wait out the timeout add no work instead, §4.4, and absent stakes are left out of the next snapshot.)

**Voting order.** For a voted block with draw seed `S`, the snapshot is put in order by repeated weighted draws without replacement. The draw seed (ADR 0114) of a format-5 block is `Tagged("KSTD/work/v1", commitment ‖ algo:u8 ‖ W)`, with `W` its proof's work output, the exact value compared against the target (SHA-256d or scrypt of the header or of the AuxPoW parent header, RandomX of the header or of the Monero hashing blob, KawPow's full final hash): nobody knows it before doing the work, so re-rolling the draw costs a block's work on every lane. A format-4 block's draw seed is its commitment. Votes still sign the block's id. For rank `i = 0, 1, 2, ...`: let `d = Tagged("KSTD/vote-draw/v1", S || i:u32)`; read the first 16 bytes of `d` as a big-endian integer and reduce it modulo the total amount of the stakes not yet drawn; walk those stakes in outpoint order, summing amounts, and take the first stake at which the running sum exceeds that value.

Ranks 0 to 4 are the committee. Further ranks are backups: with `g = time(N+1) - time(N)` (zero if negative), the first `min(snapshot size, 5 + floor(min(g, vote_timeout_secs) / vote_step_secs))` ranks are **admissible** (at most 125 with the parameters of §8; the gap counts only up to the timeout, ADR 0054). These are header timestamps, never a node's clock.

**A vote** is valid for block `N+1` when:
- `vote.block == hash(N)`;
- `vote.stake` is an admissible rank for `N`;
- `vote.sig` is a valid ECDSA signature by that stake's **voter key** over `Tagged("KSTD/vote/v2", magic:4 | stake:36 | block:32 | approve:1 | signals:u32)`: its own `vote_key`, or, while its block votes are delegated to an active service node that isn't retiring, that node's key (`delegation.md` §3; the snapshot's stake leaf records which, §4.10).

A vote by a stake whose finality key was burned is invalid from the block after the burn (`finality.md` §8).

`signals` is the staker's upgrade signals (§4.9). Any value is valid; it is signed so that the miner carrying the vote can't change it.

**Block rule.** For block `N+1` with parent `N`:
1. If `N` is not in force, `votes` must be empty.
2. Otherwise `votes` holds at most 5 votes, all valid, in strictly ascending rank (so no stake votes twice).
3. It holds at least 3, unless `g >= vote_timeout_secs`, in which case any number from 0 to 5 is allowed. The timeout must be much longer than the slack a miner has in choosing the two timestamps (`max_future_secs` plus about six block times); a parameter test enforces a factor of four.

**Outcome.** If at least 3 of the carried votes are rejects from the **committee** (ranks 0 to 4), block `N` is **cancelled**: none of its transactions take effect, including its coinbase. Rejects from backups are valid votes and count toward the minimum of 3, but never toward cancelling. (The miner of `N+1` chooses which votes to carry. Counting only committee rejects, with a fixed threshold, means that choice can hide a rejection but can never create one.)

A block that cancels its parent must contain exactly one transaction, its coinbase.

When `N` is cancelled:

- its coins are removed from the UTXO set and the coins it spent are restored, before block `N+1`'s coinbase is applied;
- it keeps its place in the chain, and the votes *it* carried about `N-1` still stand;
- the mining subsidy it would have issued is added to the Staking Reserve instead (§6).

Fewer than 3 committee rejects, or no votes at all, leaves `N` standing.

If block `N+1` is itself later removed by a reorganisation, `N`'s transactions take effect again, exactly as first applied (including the staking rewards its coinbase paid, §4.7).

### 4.7 Staking rewards

Voters are paid in the coinbase of the block that carries their votes. Rewards follow the votes actually carried, so a stake earns only by voting.

For block `N+1` carrying votes on an in-force parent `N`, with `S` the total amount in `N`'s voter snapshot (so the rate is recomputed every voter period, and the clamp holds for the stake actually voting), `B` the staking budget of height `N+1` (§6) and `R` the Staking Reserve before `N+1` (if `N+1` cancels `N`, after adding everything `N`'s coinbase issued: its PoW share plus the staking rewards it paid. `N`'s unpaid staking budget is already in the reserve and is not added again):

```
Y          = floor(31,536,000 / target_spacing)       # blocks per year
per_block(p) = floor(S * p / (100 * Y))               # one block at p% a year
cap   = per_block(35)
floor = per_block(1)
pool  = cap                  if B > cap
      = min(floor, B + R)    if B < floor             # topped up from the reserve
      = B                    otherwise
pool  = 0                    if S == 0
gross    = floor(pool / 5)                            # one committee seat
fund_fee = floor(gross * 5 / 1000)                    # each of dev and LP
net      = gross - 2 * fund_fee                       # to the stake
```

If `N` is not in force, or `N+1` carries no votes, or `net == 0`, nothing is paid. Otherwise every carried **committee** vote (rank 0 to 4, approve or reject) is paid, except one that finality leaves **unpaid** (below), `net` in the order the votes appear: `net − c` to its stake's `reward_lock` and, when `c > 0`, `c` to the voting node's `node_reward_lock` as the node's commission, with `c = floor(net × min(commission, 1,000) / 10,000)` and `commission` (basis points; 0 for an undelegated stake or a degraded node) from the stake's leaf (`delegation.md` §4, ADR 0075). The commission is taken after the 0.5% and 0.5% fund fees. The dev fund and liquidity pool each receive `fund_fee` per paid vote on top of their usual share (§7). Votes are in ascending rank, so the committee's votes are the first `k` votes. Backup votes count toward the minimum of 3 but are not paid, so a miner gains nothing by carrying its own backups instead of the committee's votes.

**Unpaid for missed finality** (`finality.md` §7). A carried committee vote is unpaid when, read on the finality state at `N+1`'s snapshot point (so `E` is `N+1`'s finality epoch): finality is on; the stake is **under the rule**, its snapshot leaf having `voter_key == vote_key` (its block votes not signed by a service node); its validator was active throughout epoch `E − 2` (activated by it, not exited before its end) and not dormant in it; and its finality vote for `E − 2` was not counted. An unpaid vote still counts toward the minimum of 3 and toward `v` (§7), but gets no output and no `fund_fee`, and its `gross` stays unissued, exactly as a vote not carried.

The clamp is on the **gross** reward: 35% (or 1%) is a yearly rate on stake that votes in every one of its seats. A full committee of 5 votes uses the whole pool; fewer votes leave the unpaid part unissued. Rounding in every step is down; the dust stays unissued (in the reserve).

Accounting for block `N+1` with `paid = gross × votes paid` and `pow_issued` its PoW subsidy after scaling (§7), and `unissued = pow - pow_issued`:
- `minted += pow_issued + paid`;
- if `paid <= B + unissued`, the reserve gains `B + unissued - paid`; otherwise the reserve pays `paid - B - unissued`.

A cancelled block's coinbase is voided whole, including the voter rewards it paid; those coins return to the reserve with the rest of its issuance (§6).

### 4.8 Finality

Finality is Casper FFG over this proof of work, as specified in **`finality.md` revision 8**, whose rules are part of this specification (ADRs 0018, 0077, 0078, 0080). In brief:
- every staking account's finality key (`ffg_key`, §3.4) signs once per epoch of `checkpoint_interval` blocks; votes are aggregated with BLS (`blst`) into the block's `attestations`;
- the finality state (validators, their weights and queues, justification, the finalized checkpoint, burns) is a function of the chain, and the stake root commits it at each voter period's first block (`ffg`, §4.10);
- a checkpoint is justified at two-thirds of finality weight, and final when the next is justified on top of it; a block at height `b` is final once a checkpoint at `b + 1` or above is final (`finality.md` §10);
- `evidence` of a double or surround vote, proven by the signers' own signatures, burns, for every key named in both votes, every unspent Stake output and every Unbonding output not yet withdrawable (`finality.md` §8): they leave the UTXO set, the burned total is tracked in the finality state, the keys can never stake again, and a burned stake's block votes are invalid from the next block;
- fork choice puts justification before work (§4.4).

Finality's reward rule (`finality.md` §7) leaves a carried committee vote unpaid when its stake missed its finality vote two epochs before (§4.7).

### 4.9 Upgrade activation by signalling (ADR 0053)

New rules arrive by soft fork (§10.7): an upgrade can only add restrictions, so a block valid under the new rules is valid under the old. Miners signal readiness in the header, and a **deployment** activates once enough blocks of a window signal it. The state depends only on headers, so light clients can follow it too.

**Windows.** Window `k` is heights `k × W … (k + 1) × W − 1`, with `W = activation_window` (§8). A block "signals bit `b`" (0 to 20) when bit `8 + b` of its `version` is set.

**A deployment** names `bit` (0 to 20), `start`, `timeout` and `min_active`: heights that are multiples of `W`, with `start < timeout` and `min_active ≥ start`. A deployment uses its bit from `start` until the later of `timeout` and `min_active`. Two deployments may share a bit only if those ranges do not overlap.

**States,** one per deployment per window. Window 0 is `DEFINED`. For window `k ≥ 1`, from the state of window `k − 1`:

| From | To |
|---|---|
| `DEFINED` | `STARTED` if `k × W ≥ start`; otherwise `DEFINED` |
| `STARTED` | `LOCKED_IN` if at least `activation_threshold` blocks of window `k − 1` signal `bit`; otherwise `FAILED` if `k × W ≥ timeout`; otherwise `STARTED` |
| `LOCKED_IN` | `ACTIVE` if `k × W ≥ min_active`; otherwise `LOCKED_IN` |
| `ACTIVE` | `ACTIVE` |
| `FAILED` | `FAILED` |

Lock-in is checked before the timeout, so a window that reaches the threshold locks in even when it is the last one. A deployment's rules apply to every block in a window whose state is `ACTIVE`, and never before.

**Signalling is not enforced.** A block that doesn't signal, or signals a bit no deployment uses, is valid.

**Stakers signal too (ADR 0053).** Every vote carries `signals:u32`: bit `i` is the staker's signal for the deployment using bit `i` (header bit `8 + i`); bits 21 to 31 are reserved for a later change to the scheme. Like header signals it is never enforced. These rules count only miners' signals. A deployment that changes staking or voting rules also defines, in its own ADR, a stake condition (for example a share of the window's committee seats whose carried vote has the bit set), so stakers can't be overruled by miners alone. **The denominator is committee seats drawn, never votes carried:** the miner chooses which votes to carry, so a vote left out counts as not signalling, and miners can't dilute stakers' share by dropping votes. Wallets sign `signals = 0` until such a deployment exists.

**Deployments in this version:** none. The mechanism is in place so that the first soft fork needs no further format change.

**Node behaviour (not consensus):**
- A node's block templates signal the bit of every deployment it implements whose state for the template's window is `STARTED`. Once locked in, signalling changes nothing, so it stops.
- **Upgrade warning.** When at least `activation_threshold` blocks of the last complete window signal a bit that no deployment this node implements is using then, rules this node doesn't know may be about to apply. The node warns ("upgrade required") in `getblockchaininfo`'s `warnings` and in its log. A node keeps following the most-work valid chain by its own rules; it doesn't stop.

### 4.10 Stake root (committed by the header)

Built in P5-3 steps B3 and B4 (`header-v4.md` §3), with delegation (v2) and finality (v3) added. Full nodes compute it at each period's first block, store it, serve it (`getstakeroot`), and require every header in the period to carry its hash (§4.3 rule 9). Light clients derive and check it.

**What it commits to.** At the first block `E` of each voter period, from the same UTXO set as the voter snapshot (§4.6: after `E`'s votes on its parent, before `E`'s own transactions), **every unspent Stake output**, in two groups:
- **the drawn set:** the stakes eligible at `E + voter_period`, less those left out for absence. These are the next period's voters. Where voting isn't active for that period (not possible, or too few eligible stakes), nothing is left out, and the drawn set is every eligible stake;
- **the rest:** every other unspent stake. That is stakes not yet old enough, and eligible stakes sitting out for absence.

The first period's first block is genesis; its root is the empty one.

```
leaf(s)    = Tagged("KSTD/stake-leaf/v3", outpoint:36 | height:u32 | amount:u64 | lock:32
                                          | vote_key:33 | reward_lock:32 | voter_key:33
                                          | commission:u16 | node_reward_lock:32
                                          | ffg_key:48 | deposit_sig:96)
node(L, R) = Tagged("KSTD/stake-node/v1", hash(L) | sum(L):u64 | hash(R) | sum(R):u64)
             sum(leaf) = amount;  sum(node) = sum(L) + sum(R)
rest       = chunked("KSTD/stake-rest/v2", leaf hash …)                  # in outpoint order
root       = Tagged("KSTD/stake-root/v3", top | total:u64 | count:u32 | active:u8
                                          | rest:32 | rest_count:u32 | minted:u64
                                          | registry:32 | registry_count:u32 | ffg:32)
```

- **The leaf is the whole output** (a light client checking an unstaking spend rebuilds the spent output exactly): the Stake output's amount, `lock`, `vote_key`, `reward_lock`, `ffg_key` and `deposit_sig`, and the height of the block that created it; then who votes for it at the snapshot point: `voter_key` (its own `vote_key`, or its active service node's key), that node's `commission` (0 for an undelegated stake or a degraded node) and `node_reward_lock` (32 zero bytes when undelegated) (`delegation.md` §5).
- **`minted`** is every coin issued up to the snapshot point; **`registry`** and **`registry_count`** commit the service-node registry, its pending delegations and tombstones (`delegation.md` §5); **`ffg`** is the finality state's commitment at the snapshot point (`finality.md` §14).
- **The drawn set is a Merkle sum tree in outpoint order** (§4.6), paired as in §4.1: adjacent pairs, and an unpaired last node moves up unchanged. `top`, `total` and `count` describe it. An empty set has `top` = 32 zero bytes, `total` = 0 and `count` = 0.
- **`active`** is 1 when voting is active for the period. That is decided by the eligible stakes before absence (ADR 0054), so it can't be derived from `count`.
- **`rest`** and **`rest_count`** commit to every other unspent stake, in outpoint order.
- **Chunked lists** (ADR 0082, owner 2026-10-24). Every flat list the root commits (the rest here, the registry's three lists, the finality state's five) is committed in runs of 1,024 items, so a light client checks each `StakeSet` page as it arrives instead of only after the last (`header-v4.md` §5):

  ```
  chunked(T, items) = Tagged(T, count:u32 | chunk_0 | chunk_1 | …)
  chunk_i           = Tagged(T_chunk, item_{1024 i} | … | item_{1024 i + 1023})   # the last run may be shorter
  ```

  `T_chunk` is `T` with `-chunk` before its version, at version 1 (`KSTD/stake-rest/v2` → `KSTD/stake-rest-chunk/v1`). An item is its encoding as the list defines it; there are no separators, since every item of a list has a fixed or self-delimiting encoding. An empty list is `Tagged(T, 0:u32)`. The drawn set needs no change: with pairing as here, each node of its tree at the level where each node covers 1,024 leaves is the top of that run of leaves alone, so a client checks the drawn set run by run against those nodes and recomputes `top` and `total` from them.
- **Sums** are checked `u64`. Totals are below the 21M cap.

**A branch for the leaf at `index`** of the drawn set. Its shape is derived from `(index, count)` by the pairing. Each level gives the sibling's hash and sum, or nothing where the node moves up unpaired. Checking it recomputes `top`, requires the computed sum to equal `total`, and gives the stake's offset: the sum of its left siblings, which places it on the draw's number line.

Test vectors: `tests/vectors/stake_root.json`, from a separate implementation (`stake_root.py`).

## 5. Difficulty (LWMA-1, per algorithm)

Targets use Bitcoin's compact `bits` encoding. Negative, zero, and overflowing encodings are invalid. Each algorithm has its own difficulty and its own limit (§8; `multi-algo.md` §7).

Regtest: every block uses its algorithm's limit.

Otherwise, for a block of algorithm `a`, with spacing `T = algo_spacing` (240 s: four algorithms make 60 s overall) and window `N = 60`: take the last `n + 1` blocks of algorithm `a` among the block's **ancestors**, at any depth, genesis excluded, `B_0 .. B_n` oldest first (`n ≤ N`). If fewer than `start_hold` exist (11 on mainnet, 2 on the test networks), the required target is algorithm `a`'s starting bits, or its limit if the starting bits would be easier (`multi-algo.md` §7, §10; the test networks' starting bits are their limits). On mainnet, through a lane's 61st block, the result below is then held within 4× of the lane's previous block's target (`multi-algo.md` §7, the warm-up step limit). Then:

```
prev = time(B_0); L = 0; S = 0
for i in 1..=n:
    t    = max(time(B_i), prev + 1)        # force timestamps monotonic
    L   += min(t - prev, 6T) * i           # recent blocks weigh more
    prev = t
    S   += target(B_i)
next = S * L / (n * T * n*(n+1)/2)         # single 512-bit division
next = clamp(next, 1, limit_a)
bits = compact(next)                       # truncates to 3 significant bytes
```

Both the division and the compact encoding round the target down (harder).

## 6. Emission

- Genesis (height 0) creates no coins. Its only transaction has no inputs and no outputs.
- Block subsidy at height `h >= 1`: `499,429,223 >> (h / 2,102,400)` units, and 0 once the shift reaches 64. (`499,429,223 = floor(MAX_SUPPLY / (2 * 2,102,400))`.)
- Split of the subsidy:
  - `pow = floor(subsidy * 70 / 100)` — paid through the coinbase, scaled by the votes the block carries when its parent was voted on (§7).
  - `staking = subsidy - pow` — the staking budget (it receives the rounding dust).
- The staking budget is issued only as voter rewards (§4.7). Whatever a block does not pay out (unpaid staking budget, and the part of its PoW share its votes did not earn) accrues to the Staking Reserve, a running total that counts against the cap; when the 1% floor needs more than the budget, the difference is drawn from it. No transaction output represents the reserve.
- A block cancelled by vote (§4.6) issues nothing: everything its coinbase paid (PoW share and voter rewards) goes to the Staking Reserve.
- Coins burned by finality evidence (§4.8) leave circulation but change neither `minted` nor the reserve: **circulating supply is `minted − burned`** (`finality.md` §8).
- Invariant: `minted + staking reserve <= MAX_SUPPLY` at every height. Every block adds exactly its subsidy to that sum, cancelled or not; a draw on the reserve moves value from one term to the other.

## 7. Coinbase

For a block at height `H` with total fees `F`, let `total = pow_issued(H) + F`, where:

```
pow_issued(H) = pow(H)                                   if the parent is not in force (§4.6)
              = floor(pow(H) * min(v, c) / c)            otherwise
v = votes the block carries;  c = min(5, size of the parent's snapshot)
pow_issued(H) = 0                                        if the parent is in force and c = 0
```

(The last line is a guard: absence keeps at least `min_voting_stakes` stakes in an active period, so `c` is never zero there. ADR 0054.)

So a miner on a voted parent earns its full subsidy only by carrying every vote it could; a block that waited out the timeout with no votes issues none of it. Fees are never scaled. The part not issued goes to the Staking Reserve (§6). Then:

```
dev    = floor(total * 5 / 1000)
lp     = floor(total * 5 / 1000)
finder = total - dev - lp            # receives the rounding dust
```

The coinbase is valid only if:

1. `lock_time == H`. (Makes every coinbase txid unique. Heights above `2^32 - 1` are therefore not representable.)
2. It has at least two outputs.
3. Output 0 pays exactly `dev + k × fund_fee` to the network's dev-fund lock, where `k` is the number of votes paid (§4.7: carried committee votes less any unpaid; 0 when none are).
4. Output 1 pays exactly `lp + k × fund_fee` to the network's liquidity-pool lock.
5. Then, for each of the `k` paid committee votes the block carries (among its first votes, the committee's), in vote order: one output paying `net − c` to that stake's `reward_lock`, and, only when `c > 0`, one more paying `c` to its node's `node_reward_lock` (§4.7).
6. The outputs after those all have non-zero amounts and sum to exactly `finder`. (There are none when `finder == 0`.)
7. Every output is of kind Pay, except the launch beacon in rule 8.
8. **Launch beacon (ADR 0126).** On a network with a launch beacon (mainnet: drand quicknet round 35109412, published at the genesis time), the coinbase of block 1, and of no other block, ends with one more output after those of rules 3 to 6: a Data output with amount zero and the all-zero lock, holding exactly the 48-byte drand signature for that round, which must verify: BLS12-381, the signature on G1 and the drand chain's group key on G2, message `SHA-256(round as u64 big-endian)`, hash-to-curve per RFC 9380 with tag `BLS_SIG_BLS12381G1_XMD:SHA-256_SSWU_RO_NUL_` (drand's `bls-unchained-g1-rfc9380`). Rules 2 to 7 apply to the outputs before it. A block 1 without it, with it elsewhere, with a coin or a lock on it, or with a signature that doesn't verify is invalid. Networks without a beacon (testnet, regtest) have no such output; there, as in every other block, a Data output in a coinbase breaks rule 7.

Paying a fund or a voter too little, too much, or to a different lock is invalid. Claiming less than `finder` is also invalid, so supply always equals the schedule exactly.

Outputs with amount zero (only possible for outputs 0 and 1 when `total < 200`) are not added to the UTXO set.

## 8. Network parameters

| | mainnet | testnet | regtest |
|---|---|---|---|
| Magic | `KSTM` | `KSTT` | `KSTR` |
| Address prefix | `kstd` | `tkstd` | `rkstd` |
| P2P / RPC port | 19333 / 19332 | 29333 / 29332 | 39333 / 39332 |
| PoW limit (bits): SHA-256d | `1d00ffff` | `1e00ffff` | `207fffff` |
| Scrypt | `1e0fffff` | `1e0fffff` | `207fffff` |
| RandomX | `1f00ffff` | `1f00ffff` | `207fffff` |
| KawPow | `1f00ffff` | `1f00ffff` | `207fffff` |
| Retargeting | LWMA per algorithm | LWMA per algorithm | none |
| `algo_spacing` (per algorithm) | 240 s | 240 s | 240 s |
| `cap_escape_secs` | 600 | 600 | 600 |
| Halving interval | 2,102,400 | 2,102,400 | 150 |
| `max_future_secs` | 360 | 360 | 7,200 |
| Coinbase maturity | 100 | 100 | 100 |
| `epoch_length` | 1,440 | 1,440 | 20 |
| `min_stake` | 10 KSTD | 10 KSTD | 10 KSTD |
| `stake_age` | 1,440 | 1,440 | 20 |
| `unbonding_delay` | 1,440 | 1,440 | 31 (at least `2 × voter_period + 1`, header-v4 §2) |
| `voter_period` | 144 | 144 | 10 |
| `min_voting_stakes` | 16 | 16 | 3 |
| `voting_start_height` | 20,160 (14 epochs; voting from 20,160, ADR 0042) | 2,016 | 0 |
| `vote_step_secs` | 30 | 30 | 30 |
| `vote_timeout_secs` | 3,600 | 3,600 | 3,600 |
| `absence_min_slots` | 4 | 4 | 4 |
| `absence_min_slots_after_timeout` | 1 | 1 | 1 |
| `delegation_height` | 20,160, `voting_start_height` (`DECISION #13`, owner 2026-11-28; checklist 1.5) | 0 | 0 |
| `fork_version` (in finality's signing roots) | 1 | 1 | 1 |
| Finality parameters | `finality.md` §11 | `finality.md` §11 | `finality.md` §11 |
| `activation_window` | 10,080 (a week) | 1,440 | 144 |
| `activation_threshold` | 7,056 (70%) | 1,008 (70%) | 101 (70%, rounded up) |
| Assumed checkpoint | genesis | genesis | genesis |
| Launch beacon (§7 rule 8, ADR 0126) | drand quicknet round 35109412 (chain `52db9ba7…e971`, group key `83cf0f28…e45a`, genesis 1692803367, period 3 s), published at 1798131600 | none | none |
| Genesis time | 1798131600 (2026-12-24 17:00:00 UTC) | 1791849600 | 1791849600 |
| Genesis nonce | 387171213 | 10378553 | 1 |

Genesis hashes:

- mainnet `00000000578af6519795d1ac2238882c4fb73dca5c11a4f1d6efa6a49ccba3b1`
- testnet `00000004a25022ef21958fb96dbb8b9d913ba8c2058cdb44e03d64aedb5c44fb`
- regtest `1948d490fdec791a9b7a21f0b4da12966353951c61d9fa30579066a89cf946ad`

Dev-fund and liquidity-pool locks: see `docs/ADDRESSES.md`.

Addresses are Bech32m over `0x00 || lock hash` with the network prefix. Address encoding is not consensus.

## 9. Test vectors

`tests/vectors/reward_split.json` holds hand-computed coinbase-split and subsidy vectors. `tests/vectors/staking.json` holds hand-written encodings of each output kind (the Stake output with its finality key and deposit signature, §3.4). Finality's vectors (`ffg_block`, `ffg_state`) and delegation's (`registry`) are listed in `finality.md` and `delegation.md`. `tests/vectors/voting.json` pins a voting order and the vote message digests (produced by the implementation). `tests/vectors/staking_rewards.json` holds staking pool and per-vote pay vectors for each branch of the clamp, computed from §4.7 by a separate calculation. `tests/vectors/tx_format.json` holds hand-written encodings of a Data output, an Extension output, and one transaction as version 3 (with two extensions) and as version 2, with their stripped encodings, and two encodings over the limits that must be refused (ADR 0047). `tests/vectors/policy.json` holds hand-written branch-hash preimages, the version 1 witness prefix and suffix for a two-branch inheritance policy, and a reserved witness encoding, with the branch hashes and locks computed by a separate Python implementation of §2 and §3.6 (ADR 0050). `tests/vectors/block_filter.json` pins a block filter, its hash, and the genesis filter root; those values were produced by the implementation and then reproduced byte for byte by a separate Python implementation of §4.5 written during review (own SipHash, Golomb coder and tagged hashes). `tests/vectors/block_extensions.json` holds an extension area's encoding and leaf, the merkle root of a block with and without it, and header versions with their format and signal bits, computed by a separate Python implementation of §2, §4.1, §4.2 rule 7 and §4.9 (ADR 0053). `tests/vectors/header_v4.json` holds 217-byte header encodings and hashes (including headers with a non-zero `algo` or `extra`, which decode but are refused by §4.3 rule 2, and one with a non-zero `reserved`, which is accepted: any value, ADR 0081), stake-change leaves with their outpoint order, and a merkle root carrying that leaf, computed by a separate Python implementation (`header_v4.py`) of §4 and §4.1. `tests/vectors/stake_root.json` holds stake roots and branches from a separate implementation of §4.10 (`stake_root.py`). `tests/vectors/hashlock.json` holds a hash-locked coin's program, lock, claim and refund witnesses and both signature messages, from a separate implementation of §3.7 (`hashlock.py`, ADR 0088). `crates/consensus/tests/vectors.rs` checks the implementation against these files. (The generator for `block_extensions.json` is committed beside it as `block_extensions.py`.)

## 10. Settled changes, and what is built

What is decided (see the ADRs listed and `docs/design/service-nodes.md`) and whether it is built. Values marked *proposed* are open decisions and are not final.

### 10.1 Header and proof of work

- **UTXO-set commitment** in the header's `reserved` field: not built. Until a soft fork defines it, the field takes any value (ADR 0081), so defining it only adds a rule.
- **Built (P5-4c, ADR 0068):** the four algorithms with native proofs, per-algorithm LWMA (§5), the cap and its escape (§4.3 rule 6), the work rule (§4.4), the native RandomX seed (§4.3 rule 7), and the proof container (§4). The regtest tests run one algorithm for 5,000 blocks and then all four, and four algorithms then two then one: the chain never halts, and the cap switches on and off as defined.
- **Built (P5-4d):** AuxPoW proofs (`0x01`, Namecoin/Dogecoin-compatible, §4.3 rule 8), checked against real Namecoin and Dogecoin blocks; `Headers` messages carrying each header's proof, capped at 4,000,000 bytes, and block messages at the block's cap plus the proof's (`multi-algo.md` §2).
- **Built (P5-4e, ADR 0071):** Monero proofs (`0x02`, §4.3 rule 8), checked against real Monero blocks and P2Pool's format; the merged-seed rule (§4.3 rule 7, §10.2); P2Pool's merge-mining interface in the node.

### 10.2 Monero merge mining (ADR 0003)

- A RandomX block may prove its work with a Monero merge-mining proof instead of native work: the Monero block header, the Monero coinbase transaction carrying the merge-mining tag, the Merkle branch for that coinbase, and KSTD's branch in the aux tree; the RandomX seed used is the one the header names (`extra`). Native and merged RandomX blocks share one difficulty and one 25% block share. Every other rule applies unchanged.
- The tag follows the existing Monero merge-mining convention (Tari, P2Pool), never a new format.
- **Fixed slot:** KSTD has a constant chain ID set at genesis. When the tag is a Merkle root over several chains, KSTD's leaf must sit at the one slot computed from the chain ID, a nonce and the tree size (Namecoin-style). A proof with the KSTD hash anywhere else is invalid. If the convention followed defines no slot function, one is defined here and recorded in an ADR.
- **Seed rule, from the KSTD chain alone.** Validity never depends on a node's view of Monero, and KSTD nodes run no Monero client. A merged seed is **live** at `h` while its latest introduction was fewer than `K` blocks before, its latest use fewer than `U` blocks before, and it hasn't been evicted since. A block may use a live merged seed, or introduce one that isn't live unless another seed was introduced `G` blocks before it or fewer; when `S` merged seeds are live, an introduction evicts the one whose latest use is oldest. Each block's seed state is a function of its ancestors' headers, so a reorganisation needs nothing but the other branch's states. A node that lacks a seed's RandomX cache builds it; a cache miss never refuses a block. The values and the least-recently-used eviction are in `multi-algo.md` §8.2 (`K = 6,144`, `U = 360`, `S = 3`, `G = 128`; ADR 0061, replacing ADR 0017's).
- Validation recomputes the Monero hashing blob from the proof, checks the coinbase Merkle branch, checks that the tag commits to **this** KSTD block's commitment (its header's SHA-256d, ADR 0114), and checks the RandomX hash under the seed the header names (`extra`).
- Native RandomX blocks keep KSTD's own seed schedule.
- Proofs are hostile input: the coinbase size and Merkle branch depth are capped, and the parser is fuzzed.
- *Review requirement, depends on the header design (Open Decision #13):* if proofs are not covered by the block hash, a block rejected for a bad proof must not have its hash marked invalid. *(ADR 0114: for format 4. A format-5 block's id covers its proof, so a bad proof is a different block's, and the header may still come back with a valid one under another id.)*

### 10.3 Service nodes and delegation

**Built** (P5-5, ADR 0075; `delegation.md` revision 3): service-node records and delegation records as transaction extensions 2 and 3 (§3.5), the registry and delegation map in consensus state, delegated stakes' block votes signed by their node's key (§4.6), and delegators paid per vote in the coinbase with the node's commission as its own output (§4.7, §7), replacing ADR 0003's accrue-and-claim. Settled numbers: commission at most 10%, taken after the 0.5% / 0.5% split (ADR 0016); minimum self-stake `clamp(0.05% × minted, 100, 10,000) KSTD` and the concentration cap `max(5%, 200% / active nodes)` (ADR 0049); a commission increase waits the later of 7 epochs and `unbonding_delay` (ADR 0057); a node is degraded for an epoch when it had at least 4 seats in the epoch before and none of its votes was carried, earns no commission while degraded, and its delegations revert after 3 degraded epochs (ADR 0075). No slashing of principal for missed votes.

Service-node duties beyond voting (chat relay, light-wallet serving) are node software, not consensus; a service node never signs finality for its delegators, each stake signs with its own key (owner decision E1).

### 10.4 Finality

**Built** for the public testnet (§4.8, `finality.md` revision 8): attestations and evidence in blocks, the finality state committed by the stake root, burns, the exit queue, fork choice by justification. The outside proof-of-stake review comes before mainnet; if it changes the format, the testnet resets once.

### 10.5 Voting changes (built)

The stage-3b changes in ADR 0017 are now part of §4.4, §4.6, §4.7, §6 and §7.

### 10.6 Format-freeze items (ADR 0017)

Each is specified in full and reviewed before the format freezes:
- **A stake-snapshot root in the header:** built (header v4, §4.10, §4.3 rule 9).
- **A typed spend condition** with policy branches and a relative lock counted in blocks (`u32`): built (§3.6, ADR 0050).
- **A data output:** built (§3.5, ADR 0047).
- **Delegation records** and service-node registration: built (§3.5, `delegation.md`; no claim transactions, ADR 0075).
- **Finality votes and equivocation evidence** in blocks: built as `attestations` and `evidence` (§4, §4.8).

### 10.7 Upgrade hooks (ADR 0017)

Later features are added by soft fork, not hard fork, through extension points reserved before the format freezes:
- **Transaction extensions** and **extension output kinds:** built (§3.2, §3.5, ADR 0047).
- **Hash-locked coins:** built as witness version 2 (§3.7, ADR 0088), for atomic swaps; on from height 0 on regtest and testnet, off on mainnet until a height is set.
- **A versioned spend condition:** built as witness versions 2 to 255 (§3.6, ADR 0050). Current rules check only that the program opens the lock; upgraded rules give a version meaning, with per-spend proofs in its data. Node policy refuses to relay or mine their use before activation.
- **A block extension area:** built (§4.2 rule 7, §4.1, ADR 0053).
- **Activation by signalling:** built (§4.9, ADR 0053). No deployments are defined yet.

A soft fork can only add restrictions. Changes to emission, the dev and LP coinbase amounts, block size, proof of work or the header layout still need a hard fork.
