# 0053 — Block extension area and activation by signalling (P5-1)

Date: 2026-10-20 · Status: built, independently reviewed, findings fixed. **Amended 2026-10-21:** the three owner questions are answered (below, "Owner's answers"): the extension cap is 64 KiB with two reserved types, thresholds are 70%, and votes carry a signal field. Owner: "go ahead with P5-1" (phase 5 plan, 2026-10-20). Completes the upgrade hooks of ADR 0017 ("a block-level extension area" and "activation by signalling"); the transaction-level hooks were built in ADRs 0047 and 0050. Spec: `docs/spec/consensus.md` §4, §4.1, §4.2 rule 7, §4.3 rule 1, §4.9, §8, §10.7.

## Decision

1. **A block extension area.** `Block = Header | txs | votes | extensions`, each extension `type:u32 | data`.
   - At most 8 extensions and 65,536 data bytes in all (4,096 until the 2026-10-21 amendment), types strictly ascending (one order, no repeats), the same shape as transaction extensions (ADR 0047). They count toward the 1,000,000-byte block limit.
   - Today's rules give no type a meaning. A later soft fork gives one rules of its own.
   - **Committed under the merkle root only when present:** one leaf `Tagged(leaf, Tagged("KSTD/block-ext/v1", list))` after the transactions and before the votes leaf. A block without extensions has exactly the merkle root it had before, so the genesis blocks and their hashes are unchanged, and the votes leaf is still the last leaf (the light client's vote proofs are unchanged).
   - **Node policy:** a node's own templates carry none. A block that carries some is valid and relayed.
2. **Activation by signalling, in the header.** `version`'s low 8 bits stay the header format (3); bits 8 to 28 are 21 signal bits; bits 29 to 31 are reserved for a later change to the scheme itself (as BIP 9 does) and are never signals. The header rule becomes `version & 0xff == 3`.
   - **Why the header, not the extension area:** light clients have only headers, so they can follow a deployment and show the "upgrade required" warning. Signals in the body would be invisible to them.
   - A **deployment** names a bit, `start`, `timeout` and `min_active` (heights, multiples of the window). States per window: defined → started → locked in (≥ threshold of the previous window signalled) → active (from `min_active`), or failed at the timeout. Lock-in is checked before the timeout. Height-based (as BIP 8, without forced lock-in), not time-based, so every node computes the same state from headers alone.
   - **Windows and thresholds:** mainnet 10,080 blocks (a week), testnet 1,440, regtest 144, all at 70% (7,056; 1,008; 101). The first draft had 90% on mainnet and 75% elsewhere; see "Owner's answers".
   - A deployment uses its bit from `start` until the later of `timeout` and `min_active`; deployments sharing a bit may not overlap. Templates signal only while a deployment is started: once locked in, signalling changes nothing.
   - Signalling is never enforced: a block that doesn't signal, or signals a bit no deployment uses, is valid.
   - **Deployments defined: none.** The machinery is in place so the first soft fork needs no format change.
3. **Upgrade warning (node, not consensus).** When at least the threshold of the last complete window signals a bit no deployment this node implements is using, `getblockchaininfo` gains a `warnings` entry ("upgrade required") and the node logs it once per window (a reorganisation that jumps past a window boundary is caught too). The node keeps following the most-work valid chain by its own rules.
4. **Miners and stakers signal.** ADR 0017 asks for "a version-bits threshold over a window of blocks"; the deployment state machine counts miners' header signals. Since the amendment, every vote also carries a signed `signals:u32` ("Owner's answers", 3).

## Before the first deployment (required)

- **Deployment state along each block's own ancestry, cached per window.** `Chain::deployment_state` reads the active chain and walks every window from genesis. That is enough for templates and warnings, but once a deployment's rules are enforced, a block on a side branch must be judged by its own ancestors' signals, or nodes on different tips could disagree during a reorganisation. Cache per (deployment, last block of the previous window), as Bitcoin's `ThresholdConditionCache` does, with a test that a side branch with other signals gets another state.
- **A state-table test vector** computed separately, as for the encoding.
- **Wallet and light client warnings** (below).

## Owner's answers (2026-10-21)

The three questions this ADR left open, with the owner's go ("go ahead, one commit") on the recommendations:

1. **How big may finality data be? 64 KiB.** `MAX_BLOCK_EXTENSION_BYTES` goes from 4,096 to 65,536, still counted toward the 1,000,000-byte block limit, and node templates still carry none. Finality must arrive by soft fork after the freeze, and a soft fork can never raise this cap. A BLS checkpoint record (one 96-byte aggregate plus one bit per staker) is about 12.5 KB at 100,000 stakers. **Reserved types** (documentation only; today's rules give them no meaning): 1 for stakes removed without a spend, such as finality burns (`header-v4.md` §1); 2 for finality data.
2. **Can one hardware class veto upgrades? Not alone: 70% on every network.** With four algorithms targeting a quarter of blocks each, one class refusing caps signalling at 75%, which a 90% threshold turned into a veto. At 70% two classes together still can. Testnet and regtest follow mainnet's share, so tests exercise it. Re-checked in P5-4, where blocks are counted across algorithms.
3. **Do stakers get a say? Yes: a signal field in every vote.** `Vote = stake | block | approve | signals:u32 | sig`, signed under a new tag, `Tagged("KSTD/vote/v2", magic | stake | block | approve | signals)`, so a miner carrying a vote can't change it and no old-format signature verifies.
   - Bit `i` is the deployment using bit `i` (header bit `8 + i`); bits 21 to 31 are reserved. Never enforced.
   - Nothing counts it yet. A deployment that changes staking or voting rules defines a stake condition in its own ADR. **Its denominator is committee seats drawn, never votes carried** (review): the miner chooses which votes to carry, so counting only carried votes would let miners censor stakers' signals by dropping them.
   - Wallets sign `signals = 0` until then.
   - Cost: 4 bytes per vote, at most 20 per block.
   - The votes merkle leaf keeps its tag (`KSTD/votes/v1`): it commits to the list's encoding, which now includes `signals`, and the chain reset discards every block of the old format.

**Review notes (2026-10-21, independent reviewer; no critical or high findings):**
- **The 64 KiB is shared by every extension type.** (2026-10-24, ADR 0081: finality data and burns were built with their own block fields, and types 1 and 2 are released; what follows was the sizing argument while they were planned here.) Finality data (type 2) and burns (type 1) compete for it. A one-bit-per-staker bitfield fills it at about 500,000 stakes, so the finality design must size against that, for example by compressing the bitfield or splitting a checkpoint across blocks. Extension bytes pay no fee. Miners can stuff their own transactions anyway, so this adds little.
- **Two classes can activate without the other two.** With the 40% per-algorithm cap, two algorithms can produce up to 80% of blocks, which is over 70%. That's inherent to 70%; P5-4 re-checks both sides.
- **The miner's space reserve** for the header, votes and coinbase was 1,000 bytes, already too small before this change (about 1,250 at worst). A full mempool could make the node's own block too large. It's now 4,000 bytes, with a test measuring the worst case.
- **The vote pool keeps a stake's first valid vote.** A later, different one is ignored, so peers can't end up holding different votes for one stake.
- **Fuzz corpora** hold old-format votes; they still compile but should be re-seeded.

**Effect on existing data:** the vote encoding is in blocks and in P2P messages, so `CHAIN_FORMAT` 8 → 9 and `PROTOCOL_VERSION` 8 → 9. Regtest and testnet chain data are set aside. Light header stores are unaffected.

**Tests and vectors:**
- the extension cap at 65,536 and 65,537 (unit and node tests);
- the warning at exactly 101 of 144 blocks and not at 100;
- a vote whose signals are changed after signing is refused;
- vote digests for approve, reject, a set bit and testnet, computed by `tests/vectors/voting_fixes.py` (a separate implementation), and the 141-byte encoding.

## Not done here

- **Wallet and light client warnings.** The node reports the warning; the wallet app and the light client don't show it yet. Both can compute it from headers. A follow-up, before the first deployment.
- **Checkpoint signatures** (§4.8, finality draft, not adopted) are not part of the block encoding. The spec's block layout line listed them although no code had them; it now says they come with an adopted finality design.

## Implementation

- **consensus:** `block::BlockExtension`, `Block::extensions`, `extensions_leaf`, `header_format`; `validate::check_block_extensions` (`BlockError::BadExtensions`); the header check reads only the format byte. New module `activation` (`Deployment`, `DeploymentState`, `signals`, `with_signal`, `next_state`, `state_at`, `check_deployments`). `Params` gains `activation_window`, `activation_threshold`, `deployments`.
- **node:** `Chain::deployment_state`, `template_version` (templates signal started and locked-in deployments), `unknown_signals`; the RPC `warnings` field and the once-per-window log line. `CHAIN_FORMAT` 6 → 7 and `PROTOCOL_VERSION` 6 → 7 (the block encoding changed).

## Tests

- **Vectors:** `tests/vectors/block_extensions.json`, computed by a separate Python implementation of the spec: an extension list's encoding and leaf, the merkle root with and without it, and header versions with their format and signal bits.
- **consensus:** the extension limits (8 entries, 65,536 bytes exactly since the amendment, ascending types); the merkle root unchanged without extensions; round-trip; the votes proof with an extension leaf present; state transitions (lock-in at the threshold and not one below, activation at `min_active`, the last window before the timeout still locking in, failure); a property test that states only move forward; every network's parameters pass `check_deployments`, and overlapping or misaligned deployments are refused.
- **node (`tests/activation.rs`):** a test deployment on regtest goes defined → started → locked in → active through the node's own templates, and fails when nobody signals; an unknown bit signalled by most of a window raises the warning while the node's own deployment's bit doesn't; any signal bits are accepted and another header format refused; a block with an extension area is accepted and stored, one over the limits refused.
- **Fuzzing:** `consensus_decode` already decodes whole blocks and checks unique encoding, so it covers the extension area. `votes_proof` now also checks honest proofs with a non-empty extension area. (The saved corpora hold old-format blocks, which now fail to decode: lost seeds, not failures.)

## Review (independent reviewer; nothing in the code as it stood was wrong)

Confirmed: no determinism, overflow or malleability bug; the state machine, header rule, leaf placement, limits and size counting match the spec; encoding is unique (the list is always encoded); decode bounds hold; unknown bits are accepted on every path, the light client included; the vectors were recomputed independently and match. Findings and what was done:
- **High:** the fuzz target `votes_proof` no longer compiled (the fuzz crate is its own workspace): fixed, and extended. The finality size question: owner question 1.
- **Medium:** spec §4.1 still placed a checkpoint-signature leaf after the votes leaf: removed, and any later leaf goes before the votes leaf. The bit-overlap rule ignored locked-in signalling: the busy range now ends at the later of `timeout` and `min_active`, and templates stop signalling once locked in. Active-chain-only state and its cost: required before the first deployment (above). Veto and staker say: owner questions 2 and 3.
- **Low:** no reserved bits (now 29–31, as BIP 9); the log could skip or repeat a window (now tracked); a zero window divided by zero (now safe, and refused by the check); the node tests accepted any error (now they check the reason, and the 4,096-byte limit is tested through block acceptance both ways); the vector generator wasn't committed (now `tests/vectors/block_extensions.py`); a spec wording nit.

## Effect on existing chain data

The block encoding gained a field: regtest and testnet chain data is refused by the chain-format check (`CHAIN_FORMAT` 7) and must be set aside; peers on protocol 6 and 7 don't connect. Genesis blocks, their hashes and every merkle root of a block without extensions are unchanged. There is no mainnet chain. Light-mode header stores are unaffected (headers didn't change).
