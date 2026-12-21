# 0075 — Vote delegation and service-node records

Date: 2026-10-23 · Status: **decided** (owner decided the four choices below and approved `docs/spec/delegation.md` revision 3: "go ahead", 2026-10-23). Settles the delegation part of Open Decision #13 (format-freeze items) and changes the payout in `consensus.md` §10.3.

## Decisions (owner, 2026-10-23)

1. **Delegators are paid per vote in the coinbase,** not by accrue-and-claim. The committee draw already picks individual stakes, so a delegated stake stays its own draw entry and each paid vote pays its own stake, with the node's commission (after the 0.5% / 0.5%) as one more output. A block pays at most 5 votes, so at most 5 commission outputs. This removes the accumulator, claim transactions, the accumulator's fixed-point scale, claim dust and the question of unclaimed rewards against the 21M cap. Cost: delegators are paid in lumps, as solo stakers are.
2. **A delegation and its revocation are signed by the stake's `vote_key`,** the key that already holds the stake's voting rights and can never move coins. Spending keys never sign anything delegation-related.
3. **In force on regtest and testnet from the start; mainnet's `delegation_height` is set before launch.** The rules must ship before the freeze either way: accepting a node's signature on a delegator's behalf would be a hard fork later.
4. **A node is degraded for an epoch when none of its votes was carried in the epoch before** (at least 4 seats), replacing ADR 0016's "6 of the last 10 seats, recovered after 3 in a row". The next block's miner chooses which votes to carry and loses nothing by carrying a backup instead (ADR 0017 item 2), so under 6-of-10 a rival miner could degrade any node, and after 3 epochs strip its delegations, for free (review H2). Under "none carried", only every miner together can do that, as with absence. Cost: a node that votes only now and then isn't degraded; its delegators are still paid only for votes carried.

## Design choices in the draft (for review)

- Records are transaction extensions (types 2 and 3): fee-paying, relayed, committed by the txid. Each signature commits to the transaction's first input, a per-stake (or per-node) sequence number and an expiry within one epoch, so a held-back record can't be mined after a later one (review H1).
- Changes take effect at the next epoch boundary, through the snapshot fixed there (as §10.3 settled for revocation).
- A degraded node stays in the draw (its stakes keep their seats), which answers §10.3's open question of how a degraded node gets seats to recover in.
- The concentration cap binds delegations only. A `vote_key` in a Stake output can already name anyone, so self-stake can't be capped.
- The stake leaf gains the voter key, commission and node reward lock; the stake root gains a registry commitment and the minted total, so light clients can check votes and bootstrap from a checkpoint (review H3).
- Grace below the minimum self-stake only when the minimum rises (ADR 0057); any node inactive 3 epochs in a row, never-active ones included, leaves the registry.

## Consequences

`CHAIN_FORMAT`, P2P protocol and light store format bump; regtest and testnet data are set aside. The project summary's service-node section changes from accrue-and-claim to per-vote payment (diff shown to the owner before commit).
