# 0008 — Stake voting (phase 4, stage 2)

> The ⚠ choices below were confirmed by the owner in ADR 0017, which also replaces the suspension rule and changes rewards and fork choice.

Date: 2026-10-13 · Status: implemented; the three choices marked ⚠ were made during implementation and need the owner's confirmation

Full rules: `docs/spec/consensus.md` §4.6. Design basis: ADR 0007.

## What was built

- **Votes in blocks.** A block carries up to five votes on its parent, committed under the merkle root. Block version is 3.
- **The draw.** Voters are ordered by weighted draws seeded by the hash of the block being voted on.
- **The rule.** When voting is active a block needs at least three valid votes on its parent, in voting order.
- **Backups by timestamp.** One more rank may vote per 30 seconds between the two blocks' timestamps.
- **Per-epoch voter snapshots**, stored with the first block of each epoch.
- **Cancelling a rejected block**, and restoring it if the cancelling block is reorganised away.
- **Node:** a pool of votes for the current tip, relayed between peers; block templates that carry votes and report "waiting for votes" until three have arrived.
- **Wallet and app:** the wallet signs votes with a stake's voting key; while the app is open it votes to approve the node's best block for every stake that is due.

## ⚠ Choices made during implementation

1. **The draw is seeded by the block being voted on, not the one before it.** The project summary said "the previous block's hash", which reads either way from the point of view of the block carrying the votes. Seeding by the voted block means the voters are not known until the block exists, which makes them harder to bribe or knock offline in advance. This is what Decred does.
2. **A cancelled block loses everything, including its dev-fund and liquidity-pool outputs.** The project summary said those two outputs survive. They cannot do so soundly: each includes 0.5% of the block's fees, and cancelling the block's transactions un-pays those fees, so the outputs would be coins nobody paid for. Instead the block's unissued subsidy goes to the Staking Reserve, which keeps total issuance exactly on schedule.
3. **A timeout.** If a block's child is stamped 10 minutes (since lengthened to one hour, see below) or more after it, the child may carry fewer than three votes. Without this, enough voters going offline at once would stop the chain permanently, because backups only help if somebody is online. The cost to an attacker of using the timeout to skip voting is a tenfold slowdown in their private chain, which honest mining outruns.

## Other things worth knowing

- **Voting needs the wallet open.** The voting keys are in the wallet. A standalone `kstd-node` cannot vote, and cannot mine on a chain where voting is active unless some wallet is supplying votes.
- **Wallets always vote to approve.** A node only makes a block its tip after validating it fully, so there is nothing an honest wallet would reject. Reject votes exist in the rules and are tested, but nothing casts them yet.
- **No reward and no penalty for voting yet.** Rewards are stage 3.
- **A vote names its stake**, so one voting key shared by two stakes cannot have a vote replayed from one to the other.
- **A block that cancels its parent is mined empty** (coinbase only), because queued transactions may depend on the block being cancelled.
- **The wallet scans a block again when its successor changes**, since whether a block's transactions count depends on the votes in the block after it.

## Effect on existing chain data

**All existing chain data is invalid again**: the block format changed, so the genesis blocks were re-mined (spec §8). The app sets an outdated regtest chain aside automatically; wallet files are unaffected.
## Revised after independent review

The review found no consensus split and confirmed the cancel-and-restore accounting in every case it traced. It did find that the rules themselves were too easy to game. Changes made:

1. **The timeout is now one hour, not ten minutes.** A miner controls both timestamps: it can back-date a block to the median of recent blocks (about five minutes) and stamp the next as far ahead as nodes accept (six minutes). With a ten-minute timeout that slack let the first two blocks of any private branch skip voting entirely. At one hour, skipping the vote costs an attacker roughly a sixtyfold slowdown. A parameter test now requires the timeout to be at least four times the timestamp slack.
2. **Only the committee can cancel, and it takes three of the five.** Before, the verdict was a majority of whichever votes the next miner chose to carry, so `{reject, reject, approve}` cancelled a block that five voters approved, and after the timeout a single reject from any backup did. Now a miner can leave rejects out, but cannot manufacture a cancellation. Backup votes still count toward the three-vote minimum.
3. **A block that cancels its parent may contain only its coinbase.** Otherwise it could carry a payment conflicting with one it had just undone, reversing a confirmed payment without any reorganisation.

Also fixed: voter snapshots are now built from a stake index instead of scanning every coin (cheap dust outputs could otherwise have made each epoch boundary arbitrarily slow); the voting order for the current tip is computed once and cached, and peers sending junk votes are dropped; votes are re-offered to peers every 30 seconds; the wallet undoes a cancelled block before reading the next one.

## Known weaknesses, not yet addressed

- **Dead stakes slow the chain to one block per hour.** If fewer than three of the first voters are online, every block waits out the timeout, and nothing removes absent stakes from the next epoch's voter set. Staking pays nothing yet, so there is little reason to keep a wallet open. This needs a rule for inactive stakes (for example dropping stakes that miss their committee slots, or switching voting off for an epoch after repeated timeouts), designed together with rewards and the service-node "degraded" rules. **Until that exists, voting should not be relied on outside test networks.**
- **Rejecting pays stakers, slightly.** A cancelled block's subsidy goes to the Staking Reserve, which is paid to stakers. With three committee rejects required this is hard to exploit, but the incentive points the wrong way.
- **The unbonding delay equals the epoch length exactly.** That is enough today. Once missing a vote carries a penalty, the delay will need a margin.
- **A miner can censor a rejection** by leaving reject votes out and carrying approvals (or backups) instead. Cancelling was made deliberately hard; the cost is that it is also easy to avoid.
- **Transactions in a cancelled block that depend on each other** are only partly re-queued, because the mempool does not accept chains of unconfirmed transactions.
- **A light wallet would have to trust its server about cancellations.** The embedded node is fine. A light backend must fetch the next block's votes with their merkle branch.