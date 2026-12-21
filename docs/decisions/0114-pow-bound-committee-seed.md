# 0114 — Seed committees and the finality shuffle from proof-of-work output

Date: 2026-11-22 · Status: **accepted**: the owner chose option 1 (the block id covers its proof) on 2026-11-22, and the specification at the end passed three independent reviews (the last: ready to implement). Not yet built. Consensus change. Confirmed High, external report.

## Review (independent, 2026-11-22): the decision below needs a change first

The root cause, the pre-filtering variant on native lanes and the absence of free knobs in proof-of-work output were all confirmed. One critical flaw, though:

- **C1. The proof isn't part of the block's identity.** A block is named by `header.hash()` alone (`block.rs:71-74`). On the merged lanes, one header can have many valid proofs (`multi.rs:480`: "the same header may come back with a valid proof"); a merge-mining pool routinely finds several parent solutions for one KSTD header before its job refreshes. A node keeps the first copy it sees and drops later ones by hash (`chain.rs:2013-2030`). Seeded by the proof's output, two nodes holding the same block with different proofs draw different committees for it. The next block's votes then pass on one and fail on the other: a permanent split, without any attacker. Today's header-hash seed doesn't have this problem.
  - **So the block's identity must cover its proof** (the open decision below). A "lowest output wins" tie-break is worse: a better proof released later could flip a committee after the fact.
- **H1. Testnet "no reset" is unproven for finality.** The block-vote draw is never read while voting is off (`vote.rs:551-557`, `chain.rs:2930`, `:3193`, `:2856-2862`), but attestations are valid and counted while finality is off (`finality.md` §2; `ffg_state.rs:907-990`), and testnet stakes may already have attestations in blocks. So use an activation height on testnet, or show that no testnet block carries an attestation.
- **M1.** Light clients started from a checkpoint never check proofs below it: release checkpoints must ship the `work_hash` values they need (the first finality seed's block, and the voted block at the start).
- **M2.** The light client's RandomX checks are deferred (`light/src/headers.rs:368-376`) and the PoW interface returns a bool: the interface must return the output, and a batch must not need a RandomX block's `work_hash` before its deferred check runs. The node's RandomX cache stores no output either (`chain.rs:831-860`).
- **L1.** Store the output; recomputing it in an index rebuild costs about an initial sync. **L2.** KawPow's `out` is the full `final_hash`, not the cheap pre-check. **L3.** Tests to add: two proofs for one header, a light client from a checkpoint, testnet attestations replayed, a mixed RandomX batch.

## Open decision: block identity

1. **(Recommended) The block id covers its proof:** `id = Tagged("KSTD/block-id/v1", header_hash || out)`. `prev_hash`, vote digests, the block index, relay de-duplication and finality checkpoints all use `id`; the merged-mining commitment (the AuxPoW leaf, the Monero tag) stays the plain `header_hash`, which keeps it from being circular. Two proofs for one header are then two different blocks, competing like any fork, and the seed is `id` itself. Cost: every place that names a block changes meaning; it's a format change past the freeze (ADR 0017, ADR 0053); and testnet's existing chain can't keep its block ids (a reset, or a switch at a height).
2. **Two seeds:** keep `header.hash()` as the id, seed the draw with `header.hash()` on native SHA-256d only, and for every other lane require that a block's proof be unique by rule, for example a child naming its parent's proof. That moves the choice of proof to the next miner and leaves the committee unknown until then. Rejected in this review's light, but listed for completeness.
3. **Not now:** document the weakness, quantify it, and fix it with a post-launch hard fork. Not recommended: the project calls the voting bound its security promise (ADR 0018), and a hard fork after genesis is far costlier.

## The problem

Two draws decide who votes:

- **The block-vote committee** (`docs/spec/consensus.md`, "Voting order"; `vote.rs` `Snapshot::ranking`): the 5 committee members and their backups for block `N` are drawn by `Tagged("KSTD/vote-draw/v1", B || i)`, with `B` block `N`'s header hash, `header.hash() = SHA-256d(header)`.
- **The finality shuffle** (`finality.md` §3; `ffg_state.rs` `FfgState::seed`): epoch `e`'s committees are shuffled by `Tagged("KSTD/ffg/seed", hash of the checkpoint block of e − 1 || e)`, again a header hash.

The security claim (the project's "PoS validation" rules, `docs/spec/consensus.md`; whitepaper): *stakers cannot influence the hash; a miner can re-roll it only by throwing away a block.* The simulation behind the voting design's numbers (`docs/design/voting-fixes-options.md` §7.3: a third of the stake with about 1.4× the honest hashrate to carry one's own votes on a private branch) assumes exactly that: each re-roll costs a block's work.

**It doesn't hold.** `header.hash()` is a cheap SHA-256d of the header, and on most lanes it is not the proof-of-work output:

| Lane, proof | What the work is | Is `header.hash()` the work? |
|---|---|---|
| SHA-256d, native | `SHA-256d(header)` | **yes**: re-rolling costs work |
| Scrypt, native | `scrypt(header)` | no |
| RandomX, native | `RandomX(header)` | no |
| KawPow, native | `kawpow(header without nonce and mix, nonce)` | no |
| SHA-256d, AuxPoW | `SHA-256d(parent header)`, which commits to `header.hash()` | no |
| Scrypt, AuxPoW | `scrypt(parent header)` | no |
| RandomX, Monero proof | `RandomX(Monero hashing blob)`, which commits to `header.hash()` | no |

So a staker-miner can choose the committee at almost no cost:

- **Merge-mined lanes** (the report): the KSTD header is fixed before any parent work. Its hash is free to grind through the coinbase payout address, the transaction order and the timestamp's slack (about 11 minutes); the header's nonce and `extra` are forced to zero there, but those knobs are unlimited. At a million SHA-256d tries a second, the attacker picks a header whose draw seats at least 3 of its own stakes, then spends parent work once.
- **Native Scrypt, RandomX and KawPow lanes** (found while writing this ADR): the same, by pre-filtering. For each candidate nonce, compute the cheap `SHA-256d(header)` first and run the expensive work only on candidates whose draw is favourable. Every block found then has a favourable committee, at the same expected work as any block.
- **The finality shuffle**: the same root, at the epoch's checkpoint block. Weaker (it orders slots within an epoch; it doesn't decide who votes), but the same fix applies.

**Consequence.** With 3 of a block's 5 seats, a staker-miner's own blocks can't be cancelled (rejection needs 3 of the 5): censorship, a minority fork and withholding become immune to the stakers' check, the property block voting exists for. And on every lane but native SHA-256d, re-rolling the draw costs nothing like a block's work.

## Decision (proposed)

**Every draw is seeded by the block's proof-of-work output: the exact value compared against the target.** Nobody knows it before doing the work, and doing the work is the only way to get another. Re-rolling then costs a whole block's work on every lane, which is what the claim, the whitepaper and the §7.3 numbers assume.

*(Superseded by the specification below: the seed is `Tagged("KSTD/work/v1", commitment || algo || out)`, without the block hash or id.)* The proof-of-work output `out`, the 32 raw bytes compared against the target:

| Proof | `out` |
|---|---|
| Native SHA-256d | `SHA-256d(header)` (equal to `block_hash`) |
| Native Scrypt | `scrypt_1024_1_1(header)` |
| Native RandomX | `RandomX_{extra}(header)` |
| Native KawPow | the final hash, with the mix in `extra` verified as today |
| AuxPoW, SHA-256d parent | `SHA-256d(parent header)` |
| AuxPoW, Scrypt parent | `scrypt_1024_1_1(parent header)` |
| Monero proof | `RandomX_{extra}(hashing blob)` |

Each is already computed by the consensus check (`multi::check_proof`, `check_pow`, `AuxPow::check`); the check returns it instead of a bool. `block_hash` is folded in so the seed always names its block (a proof can back only one KSTD block anyway, the chain-ID slot rule).

- **Block-vote draw:** `d = Tagged("KSTD/vote-draw/v1", W || i:u32)` with `W = work_hash(N)` in place of `B`. Everything else in "Voting order" is unchanged. Votes still sign the block hash `B`.
- **Finality shuffle:** `Tagged("KSTD/ffg/seed", work_hash(checkpoint block of e − 1) || e)`. Still fixed an epoch ahead.
- **Every use follows:** the committee check (`vote.rs`), vote rewards (`reward.rs`), delegation's seat counting (`delegation.rs`), the absent-staker rule, and the node's and wallet's "who should vote now" (`node.rs`, `miner.rs`), all through one function, so no path can be left on the old seed.

**Withholding stays possible, as it always was:** a miner who finds a block with a bad draw can discard it. That costs the block's work and reward; it is the bound the design was built and simulated on.

## Light clients (the main design question)

**Committing `work_hash` into the header is impossible**, not just unnecessary: the work is computed over the header (or over a parent that commits to it), so the header can't hold its own output. Committing it in the *next* header would only move the problem: light clients would have to trust a value they can't check.

**It isn't needed either.** Light clients already receive every header with its proof (`ProvenHeader`) and run the full proof-of-work check on it (`light/src/headers.rs` `check_header`: Scrypt, KawPow and RandomX included, RandomX batched by seed, multi-algo §8.4). They compute `out` today and discard it. So: the check returns `out`, and the light client stores `work_hash` with each header, as the full node stores it in its block index. Where a light client verifies votes (`light/src/votes.rs`) or finality committees, it seeds the draw from the stored value.

**No header change and no new wire data.** Light clients store one more 32-byte value per header.

## Alternatives considered

1. **Seed from a cheap hash of the proof** (the parent header's SHA-256d, the hashing blob's hash): rejected. It is cheap wherever the parent's work isn't SHA-256d, so pre-filtering works as before.
2. **A RANDAO-style seed** (an accumulation of stakers' reveals across the epoch): no miner influence at all, but it needs unique signatures (the BLS finality keys, not the ECDSA vote keys), adds a reveal to every vote, and has its own last-revealer bias. Worth revisiting for the finality shuffle after mainnet. Not needed to restore the stated bound.
3. **Seed from an older block's work** (`N − k`): the committee becomes known `k` blocks early, which invites bribery and targeted denial of service on its members. Rejected.
4. **Seed from the child's work:** circular (the child carries the votes the draw decides). Rejected.
5. **Commit the seed in the header:** impossible (see Light clients).

## Determinism and compatibility

- The value is a deterministic function of data every validator already checks, with no new input. Every network computes it the same way.
- **Native SHA-256d** keeps exactly today's cost to re-roll; its seed bytes change because of the tag (the rule is one uniform formula, so no lane gets a special case).
- Storage: the node's block index and the light client's header store each gain the 32-byte value, and both formats bump.
- **Activation.** A hard fork on any chain where a committee was ever drawn.
  - Mainnet: from genesis. It must land before genesis.
  - Testnet: no block has ever been checked against a committee if voting and finality have never been in force there. On 2026-11-22: `voting_active` false, 3 stakes against 16 needed, `finalized_height` 0. If the implementation confirms that no rule reads the draw while voting is off, the existing chain stays valid under the new rule. It then needs a coordinated upgrade (every node and a wallet release) before 16 stakes are eligible, not a chain reset. Otherwise, a reset.
  - The format bumps make nodes resync their index from their own blocks; light clients rebuild their header store.

## Tests (part of the change)

- On a merge-mined block, **changing the payout address, the transaction order or the timestamp invalidates the proof** (the parent commits to the header), so no change to the KSTD block can alter the draw without new work. A second valid parent solution for the same KSTD header changes the draw.
- On native Scrypt, RandomX and KawPow blocks: the draw depends on the work output, not on `SHA-256d(header)`. Two headers with the same cheap hash prefix and different nonces draw differently only through their outputs, and the seed can't be computed without running the work.
- Native SHA-256d: `out` equals the header hash.
- Light and full node agree on `work_hash` for every proof kind.
- The finality shuffle seed uses the checkpoint block's `work_hash`.
- Property test: `ranking` with `work_hash` seeds keeps its existing properties (weighted, deterministic, without replacement).
- Multi-node regtest: voting and finality run on blocks of all four lanes and both merged proofs with the new seed.

## Consequences

Restores the "a miner can only re-roll by throwing away blocks" bound on all four lanes and both merged proofs. It also fixes the native-lane variant the report didn't cover. The spec text changes in `consensus.md` ("Voting order") and `finality.md` §3. The project summary's wording "drawn pseudo-randomly from the previous block's hash" becomes "from the previous block's proof-of-work output". Needs the independent consensus review, the fuzz targets that touch the proof checks re-run, and the pre-genesis security gate.

## Specification (option 1, owner 2026-11-22)

Supersedes "Decision (proposed)" above where they differ.

### Header format 5

A block whose header format (`header_format(version)`, the low 8 bits) is **5** follows the rules below. Format 4 keeps today's rules. Per network:
- **Mainnet and regtest:** format 5 from height 1. *(Built that way, 2026-11-22: every genesis stays format 4, so no genesis, mined nonce, genesis hash or finality signing domain changes. A genesis has no proof that could vary, so nothing is lost, and review item M3 falls away.)*
- **Testnet:** format 4 below `id_switch_height`, format 5 from it on, a consensus rule both ways. The height is set in the release that carries this, with margin for testers to update. History keeps the rules it was made with, including any attestation already in a testnet block (review H1), and the chain isn't reset.

### Block id

- `commitment(header) = SHA-256d(header)`: today's `header.hash()`, renamed. It's what native work covers and what the merged proofs commit to (the AuxPoW chain-tree leaf, the Monero merge-mining tag). Unchanged, so it can't become circular.
- `id(block) = Tagged("KSTD/block-id/v1", commitment(header) || SHA-256(pow_proof bytes))` for format 5, and `commitment(header)` for format 4. The proof's own encoding, tag included: a native proof is the single byte `0x00`.
- Cheap: no proof-of-work engine is needed to name a block. Two proofs for one header are **two different blocks** that compete like any fork, and every node agrees which one each id is.
- **Everything that names a block uses `id`:** `prev_hash`; the block index and the active chain; P2P inventory, `getdata`, header locators and relay de-duplication; vote digests (`Vote::digest`'s `block`); finality checkpoints and vote data (`source_hash`, `target_hash`); evidence; the compact filter key (the parent's id, through `prev_hash`); light clients' header store; RPC and the explorer (`hash` fields); the pool's record of found blocks.
- **Merged-mining interfaces keep `commitment`:** `createauxblock`/`getauxblock` hand out the hash to commit (the commitment), `submitauxblock` names the template by it, and P2Pool's `merge_mining_get_aux_block` the same. Their callers don't change.
- **Canonical proofs** (second review C1). The id is taken over the decoded proof re-encoded (`pow_proof.to_bytes()`), never over the bytes as received. Every proof field must be bound by the work or fixed. The AuxPoW `parent_hash` field is ignored by the check today (`auxpow.rs:37-38`), which leaves 32 free bytes, so in a format-5 block it **must be zero** (a validity rule). `from_namecoin` and the aux-block RPCs zero it. Everything else is already bound or canonical: fixed-length fields, minimal Monero varints with no trailing bytes, and the coinbase and branches covered by the parent header or the hashing blob. Without this rule, one parent solution would give unlimited sibling blocks, each with its own id.

### Seeds

- `work(block)`: the proof-of-work output, the exact value compared against the target. The table under "Decision (proposed)" gives it per proof; for KawPow it's the full `final_hash` (review L2). `check_proof`/`check_pow`/`AuxPow::check` and the PoW engine interface return it (`randomx_meets` becomes `randomx_hash`; review M2). Computed once while the block is checked and stored with its index entry (review L1).
- `seed(block) = Tagged("KSTD/work/v1", commitment(header) || algo:u8 || work)` for format 5; `commitment(header)` for format 4 (today's seed). **Not the id** (second review C1): the work already binds the header, and anything in the proof that the work doesn't bind must not reach the seed.
- **The block-vote draw** for voted block `N`: `Tagged("KSTD/vote-draw/v1", seed(N) || i:u32)`. Votes still sign `id(N)`.
- **The finality shuffle for epoch `e`:** `Tagged("KSTD/ffg/seed", seed(checkpoint block of e − 1) || e)`.
- Every user of the draw goes through one function taking the voted block's stored `seed`: the committee check, vote rewards, delegation seats, the absent-staker rule, the node's "who votes now", and the wallet.

### Light clients

- They store `(id, seed)` with each checked header. `seed` comes from the work output their full check already computes. Their RandomX checks are batched (multi-algo §8.4 A), so the output is kept when the batch's deferred check runs, and **nothing in a batch that needs a RandomX block's seed (its votes, its attestations) is checked before that** (review M2).
- **Started from a release checkpoint** (below which no proof is checked; review M1): the checkpoint ships the `seed` of every block it needs. That covers the checkpoint block (its votes are in the next block) and the checkpoint block of the epoch before its own (the first finality shuffle). The client fetches and checks the proofs of any other block before it needs that block's seed.

### Protocol

- `PROTOCOL_VERSION` 29 → 30. A 0.1.x node or wallet can't follow format 5, so it should be disconnected before the switch rather than stall at it.
- Chain store format 25 → 26 (index entries gain `id` and `seed`); light store bump. Testnet nodes rebuild their index from their own blocks, recomputing each block's work once (an initial sync's worth of work).

### Tests (adds to the list above)

- **Two valid proofs for one header** (AuxPoW, and Monero): two ids, two seeds, both blocks valid, and a node holding one doesn't drop the other as "already known".
- A re-encoded proof is refused.
- **Testnet switch:**
  - format 4 below the height, format 5 from it, each refused on the wrong side;
  - a chain crossing the switch keeps old blocks' ids and seeds;
  - a pre-switch attestation stays valid.
- A light client started from a checkpoint draws the same committees as a full node.
- A light batch mixing RandomX blocks and their children's votes.
- A merged block's payout address, transaction order or timestamp changed without new work: the proof fails. A new valid parent solution for the same header gives a new id and a new seed.
- On native Scrypt, RandomX and KawPow blocks, the seed is a function of the work output.
- Multi-node regtest: voting and finality run across all four lanes and both merged proofs.

### Scope

Every crate that names a block: consensus, node, light, wire, wallet-core, wallet-app/app-core, pool, explorer, miner, and the fuzz harnesses. Nearly every rename is mechanical (`hash()` → `id()` where a block is meant, `commitment()` where merged mining or native work is meant). The rule changes are in `block.rs` (id, format 5), `multi.rs`/`auxpow.rs`/`monero.rs` (work output), `vote.rs`/`reward.rs`/`delegation.rs`/`ffg_state.rs` (seeds), `validate.rs` (the format switch) and `params.rs` (`id_switch_height`). Consensus code: sequential, with an independent review, then fuzz, sanitizers and the pentest suites before it ships.

### Second review's changes (2026-11-22), folded in above or here

- **Bare headers (H1).** Headers-first presync sends headers without proofs (`GetHeadersBare`/`HeadersBare`, `wire/src/lib.rs:405-413`; ADR 0074), so it can't name format-5 blocks. `HeadersBare` carries a 32-byte **proof digest** (`SHA-256(pow_proof.to_bytes())`) with each header, and presync tracks `(header, id)` for linkage and locators. A wire change: part of protocol 30. The other messages that name blocks use the id: `Justified{tip}`, `GetVotes`, `GetFinalityData`, `FinalityData.block` (`wire/src/lib.rs:428-450`).
- **Native RandomX key (H2).** The key is "the hash of the block at `seed_height`" (`multi.rs:286-296`, `chain.rs:1808-1810`). It is that block's **id**: its commitment while it's format 4, the new id once format 5. The node, the light client and the miner use the same function. Tested across the testnet switch.
- **The node's proof cache (M1).** `ProofChecks::proven` and `randomx_passed` (`chain.rs:821-870`) skip work on a hit, so they keep the work output too. Every path that accepts a proof yields the output, or the index entry would get no seed.
- **Checkpoint seeds (M2).** A light client started at a checkpoint in epoch `e` derives committees for epochs `e − 1` and `e` (`light/src/derive.rs:641-650`). So `AssumedCheckpoint` (`params.rs:257-268`) gains the seeds of the checkpoint blocks at heights `(e − 1)·L` and `(e − 2)·L`, and of the checkpoint block itself (its votes are in the next block). These are below the client's start, so it never fetches their proofs: it trusts the seeds from the release, as it already trusts the checkpoint's hash.
- **The finality signing domain (M3).** `ffg_root` uses the genesis block's id (`params.rs`). Every genesis stays format 4 (see "Header format 5"), so that id is its commitment, the same hash as before, and the finality signing domain doesn't change on any network.
- **Names (L1).** `BlockHeader::hash()` is renamed `commitment()`, and the old name goes away, so the compiler finds every use. `id()` exists only where the proof is at hand: `Block`, `ProvenHeader`, index entries, presync's `(header, id)`.
- **Users pasting the wrong hash (L2).** Pool screens show the commitment. The explorer looks a commitment up to its id or ids and says which it is.
- **Tests (L3), in addition to those above:**
  - a nonzero AuxPoW `parent_hash` is refused in a format-5 block;
  - presync across the switch;
  - native RandomX keying across the switch;
  - a proof-cache hit still yields the seed;
  - a light client started at epoch `e` checks attestations that target `e − 1`.

## Implementation notes (2026-11-22)

Where the code differs from the specification above, and why.

- **No checkpoint seeds (M2 above, light clients item 2).** A light client checks the proof of every header from genesis (`light/src/headers.rs`, `accept_now`) and never prunes headers. Starting from an assumed checkpoint only skips deriving stake sets below it, not checking proofs. So every header it holds has its own seed, worked out from its work, and `AssumedCheckpoint` gains no seed fields. If a later release lets light clients skip proofs below a checkpoint, the checkpoint must ship these seeds then.
- **Proof cache (second review M1).** `ProofChecks::proven` stays a set of digests. Only presync skips a check on a hit, and presync needs no seed. Accepting a block always runs its proof check, taking a RandomX output already worked out from `randomx_passed`, which now keeps the output. So every index entry gets its seed from a real output, never a remembered verdict.
- **Light store format 13 → 14.** Rows are keyed by id. Each keeps the proof's digest (the existing `proof_hash`) and a `seed`. The seed is written in the same transaction as its header, once that header's deferred RandomX check has run. Nothing reads a seed inside that transaction: votes and derivations run after the batch is committed (review M2).
- **Fuzz harness (gate run, 2026-11-22).** The `auxpow` target still expected Namecoin's encoding to round-trip byte for byte. `from_namecoin` has dropped `hashBlock` since stage 1, so a saved input with a nonzero one failed. The harness now expects those 32 bytes back as zeros. Parsing random bytes never reaches the check's success path, the one that produces the draw seed's input, because it needs matching hashes. So the target gained a build mode: it constructs proofs from fuzzer-chosen fields and asserts that `check_proof` accepts exactly the well-formed ones whose work meets the target, that the work output is the parent header's SHA-256d or scrypt, that a format-5 seed and id are bound to that work and encoding, and that a nonzero `parent_hash` is refused in format 5 and ignored in format 4. Commit 731c79c also carries an unrelated decision, the testnet switch height.
- **Mixed-version rollout.** In 0.1.6, as first built, a protocol-30 node couldn't connect to a protocol-29 one at all, because the transport's handshake bound the protocol version. Testers would have dropped off the old network as their wallets updated, not at the switch height. Now 30 talks to 29 until the switch.
  - **The handshake:** the prologue binds `HANDSHAKE_PROTOCOL`, frozen at 29.
  - **The version field:** 0.1.5 drops any peer whose `Version.protocol` isn't exactly 29, so every `Version` still says 29 there. The sender's real protocol is carried in the top 32 bits of the nonce: a 16-bit marker 0x4B50, then the protocol. 0.1.5 reads the nonce only to detect a connection to itself, and the low 32 bits stay random for that (`wire::version_nonce`, `announced_protocol`). The message is inside the authenticated session, so it can't be downgraded in transit. A 0.1.5 nonce that happens to look marked, about once in 2^32 connections, makes that peer fail its first bare-headers exchange and get dropped.
  - **Bare headers:** a 29 peer gets `HeadersBare` as plain headers, never past the last format-4 height. Headers it sends are read with a zero digest, which a format-4 id ignores, and a format-5 header from it is refused.
  - **The switch:** once a node's tip + 1 reaches `proof_bound_id_height`, it drops its 29 peers and refuses new ones, and a light client does the same. 29 chat apps are dropped and refused too (owner, 2026-11-22): nothing on 29 keeps a way to reach the chain or a wallet past the switch.
  - **Later:** once no 29 node is left, a release can put its real protocol back in the field and drop the marker.
  - **Tests:** `node/tests/mixed_version.rs` runs nodes on 29 and 30, all four lanes plus AuxPoW and Monero proofs, across a switch at height 50. `light/tests/mixed_version.rs` does the same for light clients. The 29 nodes there are today's code in a test-only 29 mode (`Node::new_as_protocol_29`), not the 0.1.5 binary. So `tools/ci/mixed-release-regtest.sh` runs the real binaries: 0.1.5 built from 167c6f1, 0.1.6 with the hidden, regtest-only `--regtest-id-switch-height 30`. It passed on 2026-11-22: blocks crossed both ways, fresh nodes of each release synced from the other, block 29 was format 4 and block 30 format 5, 0.1.6 nodes dropped and then refused 0.1.5 peers, a 0.1.5 branch was ignored, and a fresh 0.1.6 node synced past the switch. Run it again for each later switch.
  - **Dropped means gone** (found by the chat check). On Windows, shutting a socket down doesn't wake a blocked read, so a dropped peer that kept its end open stayed in the peer table. A dropped peer is now taken out of the table at once, as an evicted one already was. And nothing a disconnected peer sends is acted on, even bytes already buffered: the read loop stops first (`Outbox::is_closed`). This covers every drop and eviction, not only the switch.

## Addendum (2026-12-16): a newer peer is spoken to at ours

**What happened.** 0.2.0 to 0.2.4 accepted a peer only if its announced protocol fell in `MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION`. A peer *newer* than the node was refused, silently, in the handshake. When 0.2.4 moved to protocol 31, the 0.2.0 seeds (30) refused every 0.2.4 node and wallet, and the testnet split by version until all three servers were moved to 0.2.4 the same night.

**The rule from 0.2.5 (`wire::negotiated_protocol`).** Both the node and the light client speak the lower of the two protocols. A peer older than `MIN_PROTOCOL_VERSION` is refused; a peer newer than us is never refused for being newer, and is spoken to at ours.

**What every later protocol bump must do.** Old nodes now accept a newer peer and expect it to speak their protocol. So the newer release:

- frames every message for each peer's agreed protocol (`Message::frame_for` / `write_for`), for every protocol from its own `MIN_PROTOCOL_VERSION` up, for nodes and for light and chat clients alike;
- gates any new message or changed layout on `peer.protocol` (as `STATS_PROTOCOL` gates `Stats` and `CheckReach`);
- raises `MIN_PROTOCOL_VERSION` instead, in the same release, if it can't speak an older protocol any more. The older node is then refused by the newer one, cleanly, at the handshake.

A layout change that isn't gated would not be refused any more: the old node would accept the session and drop it later on a decode error, over and over. Check this for every bump, as part of the mixed-release run above (`tools/ci/mixed-release-regtest.sh`).

**What it doesn't fix.** 0.2.0 to 0.2.4 keep the old check. A bump to 32 while any of them still runs would split them off again. So 0.2.5 keeps `PROTOCOL_VERSION` at 31. Bump only once those releases are gone, or carry the new protocol the way 30 was carried past 0.1.5 (the field kept at 29, the real protocol in the nonce).

**Seen by operators.** `getpeerinfo` shows the agreed protocol as `protocol`, and what the peer announced as `announced_protocol`, so a newer peer stays visible.
