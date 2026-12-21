# Finality: written acceptance of the risk (a mainnet launch gate)

Decided by the owner on 2026-11-05 (ADR 0109, option (b)). Drafted from that decision. **Owner's sign-off:** ______________ (date) ______

## What is accepted

Mainnet launches with finality (`docs/spec/finality.md`, revision 8, plus ADR 0109's burn rule) **without an outside proof-of-stake review of its design**. The paid, scoped review starts at launch and must be **finished before finality first switches on** on mainnet (`ever_on`). It is trigger 1's finality step (ADR 0085), brought forward to that deadline.

Until then, the design has had:
- three internal reviews and the reviews of each later revision (spec §12b–§12e);
- an independent review of the burn rule (ADR 0109);
- a public request for comment, posted before genesis;
- the testnet running it.

## Why the risk is bounded

- **Finality is off on mainnet for its first weeks to months.** It switches on only at 16 validators and 100,000 KSTD of active amount, held for 8 epochs; likely between day 21 and day 100 (`docs/plans/finality-before-mainnet.md` §1). While it is off, nothing is final and fork choice is by work.
- **Burns wait for finality** (ADR 0109, option (ii)): evidence burns nothing while `ever_on` is false. A signing bug in a wallet, or a consensus bug in evidence handling, can't destroy anyone's stake before finality has protected anything.
- **The review has a deadline that matters.** A finding that needs a hard fork costs least before `ever_on`: nothing is final, holders are few, and releases ship often.

## What is not covered

- The state transition is committed in every header from genesis: the registry, queues, churn, dormancy, the Unbonding withdrawal rule and the finality parameters. **A finding there is a hard fork even while finality is off.** This acceptance covers that cost.
- A burn that has happened can't be undone without a hard fork. Before `ever_on` none can happen; after it, burns are as specified.
- The finality code's audit stays under trigger 1's second step (ADR 0085). This review is of the design only.

## The emergency switch: a flag-day soft fork

If a flaw is found that a burn or a finalisation could exploit before a fix ships, the response is a **flag-day soft fork** that makes **blocks carrying finality evidence invalid from height H**, and if needed blocks carrying attestations too.

- **It is a soft fork:** it only removes blocks. Old nodes see a chain with no evidence (or no attestations) and compute the same state, so they follow it.
- **It is a flag day,** not ADR 0053 signalling. Signalling takes at least one 10,080-block window, too slow for an emergency. The release names H, at least 1,440 blocks ahead (about a day), and is enforced by miners and stakers running it. The announcement goes out through the signed-announcement channel once it exists (`docs/design/updates-and-vaults.md`); until then through the release notes and the website.
- **What it can't do:** undo a burn already made, or un-finalise a checkpoint. Both need a hard fork.
- **The owner decides** when to use it. It is prepared, not built: a release branch with the rule and its test is written when the review starts, so it can ship within a day.

## Conditions on this acceptance

1. The request for comment is posted before mainnet genesis.
2. The review is commissioned before genesis, to start at launch, with a finish date before the earliest likely `ever_on` (day 21).
3. If the review hasn't finished when finality's switch-on conditions come close, the project says so publicly. The flag-day release is then made ready, and finality's first switch-on waits for it. Doing that means shipping the soft fork that makes attestations invalid. The owner decides.
4. Every finding, and what was done about it, is published.

## Liveness: a large silent share stalls finality (owner, 2026-12-11: keep the fixed rate)

**What happened on testnet.** From about 2026-12-09, a large finality key of 10,000 KSTD (about 58.7% of finality weight; 66% of the non-dormant weight that counted) stopped signing because of a wallet bug (ADR 0120). Finality stood at epoch 1229 (block 24,580). Blocks kept coming. Recovery was expected when that key went dormant, about four days later (2026-12-13), at testnet's 50 KSTD of dormancy credit an epoch. Finality moved on 2026-12-16 at about 18:20 UTC, when epoch 1481 (block 29,620) became final (1482 justified): about 252 epochs and seven days after it stopped. Two things the first estimate left out made it longer:
- **An unstake halved the dormancy credit.** At block 26,672 (2026-12-11, epoch 1334) 3,500 KSTD of that key's stake was unstaked (during a delegation test). While a stake waits in the exit queue, ADR 0078's guard gives dormancy only half of each epoch's churn (25 KSTD on testnet) and the exits the other half. The queue held that stake for about 147 epochs, so dormancy credit came in at half rate for most of the stall.
- **Epochs ran long.** The estimate assumed 27-minute epochs. At times they took about 48 minutes (2026-12-12 to 2026-12-14), and about 31 to 33 minutes near the end, so each epoch's credit came later.

The exit then ended the wait: once the 3,500 KSTD left the key's amount (epoch 1481), the remaining 6,500 KSTD fitted inside the credit already built up, and the key went dormant at once. The model, run with the queue and the exit as they happened, gives about 252 epochs, matching the real stall; the first estimate of 211 epochs was wrong because it assumed an empty exit queue. Without the exit, the half-rate credit would have stretched the stall to about 317 epochs.

**The rule that sets the length.** Finality comes back when the signers hold two-thirds of the weight that counts. Two things shrink a silent key's weight (`finality.md` §2, §6, ADR 0078):
- the inactivity leak: weight × 4,096 / (4,096 + score), where the score rises by 4 each epoch once finality is more than 4 epochs behind;
- dormancy: after 8 silent epochs and a 4-epoch wait, keys leave the count, longest-waiting first, as dormancy credit allows. On mainnet the credit is about one epoch's churn, max(10 KSTD, 0.02% of the active amount), each epoch.

**How long a stall lasts on mainnet**, by the share of finality weight that goes silent at once, at 20-minute epochs (`tools/analysis/finality-stall-model.py`):

| Silent share | One key | 100 equal keys | 10,000 equal keys |
|---|---|---|---|
| 35% | 1.2 days | 0.9 days | 0.8 days |
| 40% | 4.8 days | 2.9 days | 2.9 days |
| 50% | 14.3 days | 8.1 days | 7.9 days |
| 60% | 28.5 days | 14.3 days | 14.2 days |

- **The total doesn't change these numbers.** They are the same at 100,000, 500,000 and 2,000,000 KSTD, because mainnet's churn is a share of the total above 50,000 KSTD, and finality is on only from 100,000 KSTD.
- **One key is the worst case.** Dormancy can't move a key larger than the credit built up, so a single large key waits for the leak alone (the "one key" column matches `finality.md` §11's leak table).
- **The table assumes an empty exit queue.** While any unstake waits in the queue, dormancy gets only half of each epoch's churn (ADR 0078's guard). With the queue busy for the whole stall, the many-key columns grow by about a third (50% silent: about 10 days instead of 8; 60%: about 19 instead of 14). The one-key column doesn't change, because the leak alone ends those stalls.
- **Under a third silent, nothing stalls.** Ordinary absence costs nothing.
- **Testnet is about ten times faster in proportion.** Its 50 KSTD floor is about 0.2% of its weight an epoch, against mainnet's 0.02%. With an empty exit queue the model gives 211 epochs for the testnet stall, the four days first expected; with the exit queue as it was, about 252, which is what the real stall ran (epoch 1229 to 1481, about seven days). The same event on mainnet (61% silent, one key) would last about four weeks.
- **What a stall stops:** "Final" in the wallet, KSTD deposit crediting in the market, and activations. Blocks, payments, block votes and staking rewards go on. Exits are taken from recent history during a stall (`finality.md` §2), so unstaked coins aren't held hostage.

## Why the rate stays fixed

A dormancy rate proportional to the silent weight would end stalls in hours, as the table shows:

| Rate | Stall length, every case above |
|---|---|
| at least 1% of the silent weight an epoch | 0.3–1.6 days |
| at least 5% of the silent weight an epoch | 0.2–0.5 days |

It is rejected because a stall and a partition look the same from the inside. In a network split, each side sees the other side's keys go silent and removes them from its count at the dormancy rate. Once both sides have, both finalise, and they finalise **different** histories. Nobody signed twice, so there's no evidence and nothing to burn. ADR 0080 keeps the churn low so that this takes longer than any partition the operators would fail to notice.

For an even split:

| Rate | Each side finalises alone after |
|---|---|
| Fixed (kept) | about 8 days with many keys, about 14 days with a few large ones |
| 1% of silent weight | about 1 day |
| 5% of silent weight | about 10 hours |

A stall of days is tolerable: no coins are lost and nothing has to be undone. Two final histories are not, because final means never reverted. The fixed rate is the right trade, so the defences against long stalls are operational ones.

**Note for the outside review.** ADR 0080 gives about 17 days for an even split. That figure counts dormancy alone. With the leak as well, the model gives about 8 days, which is under the weak-subjectivity period (about 10.5 days). This doesn't change the choice between a fixed and a proportional rate, but the reviewers should see it with the `leak_base` question (`finality.md` §11, §13).

## The defences against long stalls

1. **An alert below 75% signing share.** The seeds and the public API watch the share of finality weight that signed each epoch. Below 75%, the operators are alerted. That leaves about 8 points above two-thirds; before its stall, testnet sat at 66.5–67%, so one wallet tipped it.
2. **Signing-path changes are proven on testnet first.** A release that touches finality signing, the wallet's watch, or the peers the watch depends on runs on testnet before any mainnet release. It passes only if the signing share holds through a release cycle, checked against a list of the signers expected.
3. **Staged rollout.** Such a release reaches mainnet in stages: the founder's and helper nodes first, then the in-app update for everyone, with the signing share watched between stages. Any drop stops the rollout.
4. **The wallet says plainly when it isn't signing.** If a key can't sign (it's waiting for peers to confirm the tip, waiting for its watch, or no peer or seed is reachable), the Earn screen and the node log say so, and why. A wallet that stops signing must never look the same as one that signs.
5. **Enough always-on finality weight at launch.** The founder's always-on keys plus helper nodes hold enough weight that no single other wallet can stall finality alone. That weight is published with the founder's share of eligible stake (`docs/design/service-nodes.md`).

## Liveness: owner's sign-off

**Owner's sign-off (fixed rate, the defences above):** ______________ (date) ______
