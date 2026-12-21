# Service nodes and chain-wide consensus proposals

Merged from the `SERVICE_NODES.md` addendum (Parts 1 and 4) on 2026-10-14. Settled consensus rules are specified in `docs/spec/consensus.md` §10; where this file and the spec disagree, the spec wins. Decisions: ADRs 0003 and 0015. Bracketed parameters: Open Decision #8.

## Review notes (2026-10-14)

- **§4.4 (finality checkpoints) and §4.5 (vote window) are proposals under review, not settled** (Open Decision #12). They conflict with what is built (spec §4.6, ADRs 0007–0009), and the independent review found serious problems with both; see the note at the top of each section.
- **"VRF"** in this file means the public weighted draw from a block hash that is built (ADR 0007), not a private VRF.
- **Delegation and the built stake format.** A stake's voting key is part of its output, and a Stake coin can only be spent into Unbonding. Delegating by changing the key would cost 1,440 blocks of unbonding plus 1,440 of stake age, which contradicts "switch anytime". How delegation avoids that is a format-freeze item (Open Decision #13).
- **Accrue-and-claim.** If kept, define the accumulator's fixed-point scale and where claim dust goes, and count accrued-but-unclaimed rewards against the supply cap, or the cap invariant breaks. Because the built draw picks individual stakes, a commission could instead be one extra coinbase output per vote. Decide with #8 and #13.
- **§4.1 is built** (header version 3, spec §4.5). **§4.2 is settled** and in spec §10.


# Part 1 — Service Nodes

## Status: CONFIRMED design · not yet implemented

## ⚠ Consensus change that affects existing code
This addendum **changes a project consensus rule** (now in `docs/spec/consensus.md`; ADR 0009). The dev/LP split (0.5% / 0.5%) now applies to **all staking rewards**, not only PoW block rewards and fees. This holds whether or not service nodes are built yet.
- At the next stopping point, check whether any staking reward code already exists. If it does, flag where the split has to be added.
- When merging, add this row to the project's "Consensus rules" table: `Staking reward split | 99% staker · 0.5% dev fund · 0.5% liquidity pool`.
- Add property tests showing that every reward path (PoW, fees, solo staking, delegated staking) pays exactly 0.5% / 0.5% within the documented rounding.

## Summary
Keystead does **not** use a Dash-style masternode tier. Its always-online infrastructure comes from **service nodes**: staking nodes with a higher self-stake that stay online, accept **vote delegation**, and run network services.

Service nodes add **no new reward pool**. They are paid from the existing PoS staking budget through a commission on delegators' rewards, plus optional service fees.

**Why no masternode tier:** a separate collateral class would mean a third reward split from a 21M cap, would favor large holders, and would carry pump-and-dump associations and securities-like optics. It would also duplicate the PoS voting system we already have.

## Problems this solves
| Problem | Service-node role |
|---|---|
| Desktop stakers go offline, but blocks need ≥3 of 5 staker votes | Vote on behalf of delegators |
| Finality checkpoints need reliable, online stake | Sign checkpoints |
| DMs to offline users | Store-and-forward encrypted message relay |
| Non-technical users shouldn't sync a full chain | Serve light wallets (headers, proofs, tx broadcast) |
| Market order matching / relay | Host relay endpoints (pending the market design decision) |

## Consensus rules
| Parameter | Value (proposed; the bracketed ones need confirmation) |
|---|---|
| Minimum self-stake | **Scales with circulating supply:** `clamp(0.05% × circulating_supply, 100 KSTD, 10,000 KSTD)`, recomputed each epoch from chain data. It starts at 100 KSTD and reaches 10,000 KSTD once ~20M KSTD circulates. Already-registered nodes keep their eligibility if the minimum rises, but they must top up within [N] epochs. |
| Registration | On-chain registration tx: node pubkey, network address, commission rate, service flags |
| Max commission | **10%** of delegators' staking rewards, enforced in consensus |
| Commission changes | Take effect after a delay of [N] epochs, so delegators can leave first |
| Delegation | Delegates **voting rights only**. Funds never leave the delegator's wallet, and the delegator can revoke at any time; revocation takes effect at the next epoch. |
| Ticket selection | A service node's tickets carry its self-stake plus delegated stake. Selection uses the existing VRF committee. |
| Rewards | Votes earn the normal per-block staking reward, which comes from the existing staking budget. The 1–35% APR clamp still applies. |
| **Staking reward split (ALL staking)** | Applies to every staking reward: solo stakers, a service node's self-stake, and delegators. **0.5% → dev fund** and **0.5% → liquidity pool** come off the gross reward first. These amounts are **added to the two existing coinbase dev/LP outputs**, not paid as extra outputs, so each block still has exactly one dev output and one LP output. Use integer fixed-point math only and document the rounding. |
| **Reward payout: accrue-and-claim** | Delegator rewards are **never paid as per-block outputs**; a busy node could otherwise need thousands of outputs per block. Instead: (1) After the dev/LP cut and the node's commission, the delegated share is added to the node's **reward-per-unit-stake accumulator**, a consensus state value updated each block the node votes. (2) Each delegation records the accumulator value at delegation time. (3) A delegator collects with a **claim transaction**: `owed = stake × (accumulator_now − accumulator_at_last_claim)`. Claims pay normal tx fees and never expire. (4) Changing or revoking a delegation settles what's owed first. The node's commission and self-stake share are paid to its reward address as one coinbase output per vote. Solo stakers (≤5 per block) keep direct coinbase outputs. |
| Concentration cap | **Scales with node count:** `cap = max(5%, 200% / active_service_nodes)` of total eligible stake (self + delegated). This always leaves room for 100% of stake to be delegated: with 10 nodes the cap is 20%, and from 40 nodes up it's 5%. Delegations above the cap are refused, and the wallet steers the user to another node. |
| Slashing | No slashing of principal in v1. Bad behavior costs rewards and removal from delegation eligibility. |

## Proof of service (PoSe): two layers
**Consensus layer: on-chain evidence only.** Probe reports are **never** consensus input, because a prober can falsely claim a competitor is down.
- The only consensus-enforced service failure is **missed committee votes**, which are provable from the chain: the VRF selected the node's ticket and no vote appeared.
- A node that misses [Y] of its last [W] selected votes is marked **degraded** in consensus. It earns no commission, and its tickets drop out of selection until it votes successfully [Z] times in a row. Delegators' stake auto-reverts to "not delegated" after [N] degraded epochs, so it isn't stuck earning nothing.

**Wallet layer: probes inform recommendations only.**
- Wallets and service nodes probe relay and light-wallet endpoints. The results only affect the wallet's **recommendation ranking**, never rewards or eligibility.
- A node is down-ranked only when several independent probers agree. One bad report changes nothing.

## Service requirements (not consensus — enforced by PoSe and the wallet's recommendation list)
- **Uptime:** 24/7, with a public IP or a reachable relay.
- **Chat relay:** stores only end-to-end encrypted blobs; can't read content. Messages expire after [30] days. Per-identity storage quotas prevent spam.
- **Light-wallet server:** serves headers, Merkle proofs, UTXO lookups, and tx broadcast. Never sees keys, and logs no per-user queries.
- **Version:** must run a node version within [N] releases of the current one.

## Wallet UX
**Simple mode:**
- Staking screen choice:
  - "Earn while the app is open"
  - "**Earn even when your computer is off** — pick a helper node to vote for you"
- Choosing the second option shows 3 recommended nodes, ranked by uptime, low commission, and **not** already large. Recommendations spread stake across nodes to avoid centralization.
- Plain-language note: "Your coins never leave your wallet. The helper only votes. You can switch anytime."
- Show the fee breakdown before confirming: "1% network fee (dev fund + liquidity pool) + helper's X% fee." Solo staking shows "1% network fee" the same way.

**Advanced mode:**
- The full node list with commission, uptime history, total delegated stake, and services offered.
- Manual pick, splitting delegation across several nodes, and revoking.
- Instructions and a config screen for running your own service node.

## Security notes
- Delegation signatures must be scoped to voting **only**. A delegation key or signature that could authorize spending is a critical bug.
- A service node voting maliciously, for example rejecting valid blocks, can only affect votes from its own tickets. The concentration cap limits how many those can be.
- Chat relay and light-wallet servers are untrusted by design. A Merkle proof shows a coin **exists**, but by itself it can't show that a server didn't **leave a coin out**. Light wallets therefore depend on the committed block filters in Part 4: the wallet checks each block's filter against the header commitment and downloads every block that matches its addresses, so a server can't hide funds without getting caught. Until Part 4 ships, the wallet must not claim it fully verifies its balance.
- Distribute light-wallet connections across several service nodes so that no single node sees all of a user's addresses.

## Open questions (ask before implementing)
1. Final max commission; confirm the scaling formulas for minimum self-stake and the concentration cap.
2. Consensus degradation thresholds Y / W / Z / N.
3. Should service nodes earn a small extra fee share (e.g. from chat relay or light-wallet usage), or only commission?
4. Is market relay a service-node duty? This depends on Open Decision #5 (market type).


---

# Part 4 — Chain-wide consensus fixes

Covers: 4.1 committed block filters (**built**), 4.2 per-algo cap activation (**settled**, spec §10), 4.3 bootstrap rules (settled), 4.4 finality checkpoints (**proposed, under review**), 4.5 vote window (**proposed, under review**), 4.6 bootstrap service nodes (**settled**).


## 4.1 Committed block filters in the header (light-wallet honesty)
**Problem:** the header commits to transactions, not to the set of unspent coins. A light-wallet server can prove a coin exists, but a wallet can't detect a coin the server **left out**.

**Decision:** commit a **compact block filter** for every block in the header, in the style of Bitcoin's BIP157/158 Golomb-coded filters. Each filter covers every output script and every spent outpoint in the block.
- Add a `filter_root` field: a hash chain over all filter hashes, `filter_header(n) = H(filter_hash(n) || filter_header(n-1))`, committed in block `n`'s header.
- **Light-wallet flow:** sync headers, then fetch filters from any server and check each one against `filter_root`. Download in full every block whose filter matches the wallet's addresses and verify it against the tx root. A server that lies has to forge a filter, which fails the header check. False positives cost only bandwidth.
- Fetch filters and matched blocks from **several** service nodes, so no one server learns which blocks the wallet cares about.
- **Reserve a versioned header field for a future UTXO-set commitment** (e.g. utreexo or an MMR). It's not built now, but reserving it avoids a second header-format change later.

**Why filters rather than a UTXO commitment now:** filters are a proven design and simple to build. They need no consensus-maintained accumulator, and they fully close the hidden-funds gap for light wallets. A UTXO commitment would also enable fast-sync, but it's a much bigger build and can come later through the reserved field.

**Wallet copy:** Simple mode may say "Your balance is verified" only when filter verification is on and has completed.

## 4.2 Per-algo block cap only applies once algos are active (bootstrap liveness)
**Problem:** the project rule "no single algo may produce more than 40% of the last 100 blocks" **halts the chain** early on, when only one or two algos have miners. For example, if only CPU miners exist at launch, block 41 can never be valid.

**Decision:** this **changes the project's "Mining & chain security" rule** (now `docs/spec/multi-algo.md`):
- The 40%-of-last-100 cap applies only when **at least 3 algos have each produced at least 1 block in the last 1,000 blocks**. While inactive, LWMA per-algo difficulty still targets 25% each, and **PoS committee votes plus finality checkpoints** protect the chain.
- Activation is computed from the chain alone, so every node agrees.
- A short gap is tolerated: one algo stalling for under 1,000 blocks doesn't turn the cap off.
- Add a test that runs a regtest chain with one algo for 5,000 blocks and then adds the other three. The chain must never halt, and the cap must activate on schedule.

## 4.3 Related bootstrap rules (summary, defined in Part 1)
- Service-node minimum self-stake scales with circulating supply (starting at 100 KSTD).
- The concentration cap is `max(5%, 200% / active_service_nodes)`, so "earn while your computer is off" never turns users away for lack of node capacity.
- If no service node can accept a delegation, Simple mode says so plainly: "No helper nodes have room right now. You can still earn while the app is open." Never fail silently.

## 4.4 Finality checkpoints (NOT ADOPTED as written — see ADR 0017 and spec §10.4)

> **Resolved by ADR 0017:** checkpoints every 20 blocks, with the committee seeded from the previous final checkpoint and the epoch snapshot, and a fork-choice preference instead of hard invalidity.
>
> **Review note (2026-10-14).** This conflicts with ADR 0007 and spec §10 (one checkpoint per epoch, signed by two-thirds of all eligible stake). The independent review found:
> - **The committee can be ground.** It is seeded by the checkpoint block's own hash, so a miner can re-mine that block until the draw suits it. Holding 43 of 64 seats takes about 245 tries with 50% of stake, about 99,000 with 40%, and about 42 million with 33%. For a large merge-mining pool, KSTD blocks are cheap.
> - **Blocking finality** needs only 22 of 64 seats: 45% of the time with 33% of stake.
> - **No rule for two conflicting final checkpoints.** "Invalid whatever its PoW" splits the network for good, and a newly syncing node has no rule to choose.
> - **Light wallets can't verify a checkpoint** without a committed stake snapshot.
> - **64 draws need at least 64 stakes**, but voting switches on at 16.
>
> Proposed direction:
> - seed the committee from the previous final checkpoint and the epoch snapshot;
> - prefer the latest checkpoint in fork choice rather than making conflicting chains invalid;
> - define the conflict rule;
> - commit a snapshot root in the header.

This **fills in the project's "PoS validation of mined blocks" rule** ("every [N] blocks, a supermajority of stake signs a checkpoint") and settles the checkpoint interval in Open Decision #1.

| Parameter | Value |
|---|---|
| Interval | Every **20 blocks** (~20 min at 60 s blocks) |
| Committee | **64 tickets**, drawn by VRF from eligible stake, seeded from the checkpoint block's hash (same VRF as block voting, larger draw). Service nodes sign for their delegators' tickets. |
| Threshold | **43 of 64** signatures (≥ 2/3) make the checkpoint final |
| Signing window | Signatures accepted for [W] blocks after the checkpoint height and included in any block in that window |
| Rule | Nodes never reorg past a finalized checkpoint. A competing chain that conflicts with one is invalid, whatever its PoW. |

**If a checkpoint misses the threshold:** the chain keeps running normally (PoW plus per-block staker votes). That checkpoint is simply skipped, and the next one, 20 blocks later, finalizes everything before it. Deposits waiting on finality stay "Confirming." If [M] checkpoints in a row fail, nodes raise a "finality lagging" warning in logs, the RPC, and the wallet's Advanced mode.

**Equivocation:** a ticket that signs two different blocks at the same checkpoint height is provable by anyone submitting both signatures. In v1 (no slashing of principal), the offending stake forfeits all staking rewards for [E] epochs and is barred from block-vote and checkpoint committees for that time. If the ticket belongs to a service node, the node is marked degraded too.

**Rewards:** checkpoint signers share a small slice of the staking budget, for example [S]% of each checkpoint interval's staking rewards. The 0.5% dev / 0.5% LP split applies as with all staking rewards.

**What uses finality:**
- KSTD deposits to the liquidity pool and ledger (`liquidity-pool-and-market.md`)
- Prediction-market resolution (`prediction-markets.md`)
- Light wallets showing "final" vs "pending" on received payments

**Tests:**
- Multi-node regtest: checkpoints finalize every 20 blocks with honest signers.
- An attacker with majority hashrate builds a longer chain that conflicts with a finalized checkpoint. All honest nodes reject it.
- Only 40 of 64 signers online: the checkpoint is skipped, the chain keeps going, and the next checkpoint finalizes once signers return.
- Equivocation evidence is accepted, and the penalty applies deterministically on every node.

## 4.5 Per-block vote window (NOT ADOPTED — ADR 0017 keeps the built rules; see spec §10.5)

> **Review note (2026-10-14).** This would replace built rules (spec §4.6, ADRs 0008 and 0009): admitting backups gradually by block timestamps, the one-hour timeout, suspension, and cancelling only by 3 committee rejects. Today a block carries at most 5 votes, and ranks are numbered 0–4. The independent review found:
> - **Miners can cancel blocks again.** "Majority among counted votes", with any of 10 ranks allowed at once, lets a miner cancel its parent with 3 rejects from tickets it controls. This is the bug ADR 0008 fixed. A 33% staker holds 3 of the 10 seats 69% of the time.
> - **The chain can halt.** With no timeout, 8 or more of the 10 are offline 31% of the time at 33% live stake, and 68% at 20%. At 0% live stake the chain halts for good.
> - **Paying every included vote breaks the cap.** With a fifth of the pool per vote, 7 votes pay 140% of the pool and break the 35% cap.
>
> Proposed direction: keep the built gating, timeout and committee-only cancelling, pay at most 5 votes, and fix the suspension weakness through fork choice instead.

This **refines the project's "PoS validation of mined blocks" rule** (5 tickets, ≥3 of 5 votes, "next ticket fills in") and settles the vote window in Open Decision #1. With 4.4, Open Decision #1 is fully settled.

**Consensus rule (verified by every node):**
- For each block N, the VRF draws a **ranked list of 10 tickets**, weighted by eligible stake. Ranks 1–5 are primary voters and ranks 6–10 are backups.
- Block N+1 is valid only if it contains **≥ 3 valid votes for block N**, from tickets in that ranked list.
- **At most 5 votes count** toward approve/reject. If more than 5 are included, the 5 best-ranked count.
- Only tickets whose votes are included earn the vote reward.
- Majority approve or reject among the counted votes decides block N, as before.

**Timing (node software policy, NOT consensus):**

| Time after block N arrives | Honest miner behavior |
|---|---|
| 0–10 s | Wait for votes from primaries (ranks 1–5) |
| 10–20 s | Accept backup votes (ranks 6–10) to fill missing slots |
| > 20 s | Build block N+1 with the votes in hand, if ≥ 3 |

Timing must never be a validity rule. Nodes can't agree on exact arrival times, and a time-based rule would split the chain. Consensus only checks the ranked list and the ≥3 count.

**Known limitation (accepted):** a miner could leave out a primary's vote and use a backup ticket it controls. Nobody can prove the primary's vote arrived in time, so consensus can't punish this. The effect is limited to shifting one vote reward. A single substituted vote can't approve an invalid block, because 3 counted votes are still required and honest voters reject invalid blocks. Decred accepts the same tradeoff.

**Liveness:** the chain stalls only if 8 or more of the 10 ranked tickets fail to vote. If a stall happens, honest miners keep waiting for votes and don't build blocks without them, and the wallet's Advanced mode shows "waiting for stakers."

**Tests:**
- Multi-node regtest with 0–7 of the 10 ranked tickets offline: blocks always advance.
- 8 of 10 offline: block N+1 can't be built until enough voters return, and the chain resumes without manual intervention.
- Block containing 7 valid votes: exactly the 5 best-ranked count, and only included voters are paid.
- Votes from tickets outside the ranked list are rejected.

## 4.6 Bootstrap service nodes (disclosure rule)
At launch, the owner may run a few always-online service nodes with real stake, to keep blocks voted and checkpoints finalizing while the network is small.

Rules:
- **Public disclosure:** list each owner-operated node's registration key and address on the project site and in release notes, labeled as operated by the project founder.
- **Same rules as everyone:** no special consensus privileges, the same concentration cap, the same penalties. They're ordinary service nodes with a public label.
- **Stake-based, not node-count-based:** liveness comes from the share of stake that's always online, not how many nodes run. Running extra nodes without extra stake doesn't help, and splitting stake across many nodes gives no advantage in the draw.
- **Wind-down:** the wallet's recommendation list never ranks owner-operated nodes above independent ones with similar uptime and commission, so delegation spreads out naturally. Publish the founder's share of total eligible stake regularly.
