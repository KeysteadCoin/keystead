# ADR 0096: The network strip: per-lane rates and the staked share

Date: 2026-10-28 · Status: **decided** (owner, 2026-10-28: approved with additions; the optional trailing `ChainStats` field approved, light mode showing it only when two nodes agree, labelled "reported by nodes").

## Context

The prototype's network strip shows how hard each mining lane is being mined and how much of the supply is staked. The overview had neither. Simple mode will show one plain line ("Mining: all 4 types active · 38% of coins staked"); the per-lane strip is Advanced only. The UI is the owner's; this ADR covers the backend.

## Decision

1. **Per-lane rates from headers, in both modes.** For each of the four algorithms: the work its recent blocks represent (`block_work`, from difficulty) over the time they took, across the same window as its difficulty (61 blocks, 60 gaps; multi-algo §7). Each gap counts at least 1 second (timestamps may run backwards; only the median must advance) and at most 6 lane-spacings (so a stall like testnet's in October doesn't read as nobody mining for an hour after it). Headers are checked by the built-in node or by the light client itself, so the rates are never a server's word, and nothing is added to the light protocol for them. Display only, never consensus.
   - Each lane reports `hashes_per_second` (a whole number as text: SHA-256 figures pass what a JavaScript number holds exactly), `sample_blocks` (the blocks behind the rate; the UI marks fewer than 10 as an estimate) and `blocks_of_last_100`.
   - Lanes are never added together: a hash on one algorithm is no measure of a hash on another. SHA-256 and Scrypt figures are the parent pools' hashrate pointed at Keystead.
   - Worked out once per tip and cached, walking at most 1,000 headers back (light mode stops at its checkpoint).
2. **The shares, of coins issued so far.** `staked_share_bp`: every stake's coins, eligible or not; `voting_share_bp`: the stake that counts for voting at the next block. Both in hundredths of a percent of coins issued so far (minted, not counting the unissued Staking Reserve), rounded down, integer math. Voting stake is the voter period's snapshot, so just after an unstake it can be above the staked share.
3. **`ChainStats` gains an optional trailing `supply` part** (`issued_units`, `staked_units`), present or absent as a whole. A full node fills it from its own chain. A light client agrees on it separately from the other figures: it is kept only when at least two nodes that agree on the rest also give the same supply, so a node can't take away the pool totals by disagreeing on the supply alone. Figures no chain can have (more staked than issued, more issued than the cap) are a lie and the node is dropped, as for the other figures. The overview's `shares_from` says `verified` (full mode), `nodes` ("reported by nodes"), or `unavailable`.
4. **P2P protocol 28.** Peers must match the protocol version exactly, and an older node refuses the longer message as trailing bytes, so the field comes with a version bump: nodes and wallets upgrade together, as for every protocol change on the development networks. The trailing form still matters: a later version can drop or replace the part without touching the fields before it.

## Consequences

- `Overview.network`: `lanes`, `staked_share_bp`, `voting_share_bp`, `shares_from`. `None` only if no header can be read.
- Testnet: the seed servers and every wallet must run protocol 28 together. A wallet on 27 can't talk to a seed on 28, and the reverse.
- Pre-freeze protocol list: this change is on it, with the reminder that every protocol bump after the public testnet starts splits testers until they update.
- Tests: the wire decoding (whole part present, absent, half there, extra bytes); light agreement (two agree on everything; totals agree but supply doesn't; one node alone; totals still need two); impossible supplies refused, and voting stake above the current staked total accepted; lane rates (a steady lane, one block, a 13-day gap at 6×, an out-of-order and a same-second pair at 1 second, the 61-block and 100-block windows); shares (0, all, rounding, nothing issued); the overview in full mode (verified, cached per tip) and in light mode with two nodes ("nodes").
