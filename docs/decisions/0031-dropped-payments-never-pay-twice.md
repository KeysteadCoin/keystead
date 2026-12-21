# 0031 — A dropped payment can never be paid twice

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations, start the double-payment fix"). Found by the independent review of ADR 0030.

## The bug

When one of the wallet's own transactions leaves the network's queue without confirming, the wallet treats it as dropped, frees its coins and removes it from history. This happens when the node restarts, its queue is full (low fees go first), or a reorganisation makes the transaction invalid.

But leaving *this node's* queue is not leaving the network. Another node may still hold the transaction and relay it later. If the user meanwhile pays again from different coins, **both payments can confirm and the recipient is paid twice.**

**Confirmed before the fix** by a temporary test: after the wallet lost sight of a 1 KSTD payment, a second 1 KSTD payment from other coins was accepted and both confirmed, so the recipient received 2 KSTD. Hand-picked coins (ADR 0030) make this easy; automatic choice hits it whenever a different coin is now the largest.

## Decision

1. **Remember a dropped transaction's coins.** When the wallet frees them it also records them (a `dropped` table, rebuilt as empty on a rescan).
2. **The next transaction spends one of them again.**
   - Every payment, scheduled payment or stake built afterwards includes at least one spendable coin from each dropped transaction that isn't settled yet.
   - Automatic choice puts those coins first; a hand-picked set gets them added (and the 500-coin cap counts only the user's picks).
   - **Which coin:** one shared by several dropped transactions first (a replacement that was itself dropped), then the smallest. This adds as little as possible and shows the least on chain.
   - The two transactions then spend the same coin, so **at most one can ever confirm**. If the old one confirms first, the new one is invalid; if the new one does, the old one never can.
3. **If a dropped transaction can't be cancelled yet, nothing is sent.** If none of its coins is spendable right now (for example a reward a reorganisation made immature again), the payment is refused with a plain reason, rather than built without the protection.
   - **Exception, a dropped unstake:** its coin is the stake itself. Only an unstake can spend a stake, so nothing can pay twice alongside it, and it is skipped.
4. **When it's settled.**
   - While any of its coins is spent, in a block or by a transaction still waiting, it is covered and nothing is added.
   - Its record is deleted only once that spend is **1,000 blocks deep**, the deepest reorganisation the wallet follows. Until then a reorganisation, or a block rejected by staker vote, can undo the spend and the protection is still there.
5. **The user is told.**
   - **The review:** "This payment also uses money from an earlier one that the network dropped, so only one of the two can ever go through. If the earlier one goes through first after all, this one fails instead, and nothing more leaves your wallet."
   - **The Details view of a dropped payment** no longer says "nothing was sent". It says three things:
     - the money is shown back in the wallet;
     - until the next payment it could still go through if someone on the network sends it on;
     - the next payment uses some of the same money, so only one of the two can ever go through.
   - **If sending fails** because the dropped payment is back in the network's queue, the error says so, that nothing more left the wallet, and to check History before sending again.

## Why this way

- **Not "keep the coins locked"**: the money would look stuck after a genuine drop, often for good.
- **Not an automatic cancelling transaction** (paying the coins back to the wallet straight away): that costs a fee every time and can itself be dropped. It also acts without the user.
- **Spending the coin again with the next real transaction** costs at most one extra input. It is what experienced wallets do by hand.

**Costs:**
- **Privacy:** the next transaction is linked to the dropped one's coins. That linkage would exist anyway if the dropped transaction ever confirmed.
- **Coin control:** a hand-picked set can get one more coin than chosen. Paying twice is worse, and the review says so.

## Limits

The records live in this computer's wallet database. These start with none, so a payment dropped earlier and still held somewhere on the network is not covered:
- **a wallet restored from the recovery phrase**, here or on another computer;
- **a database reset**, after a layout change or a test network reset.

**Out of scope (existing):**
- **A failed broadcast records nothing.** Today the wallet broadcasts to its own node, which either takes a payment or refuses it outright, so a refused one never reached the network. A light wallet sending through servers will need to treat an unclear broadcast as possibly sent; that belongs to the light-wallet work.
- **The daily limit counts a dropped payment and its replacement both,** for 24 hours. It errs on the strict side.

## Independent review (fixed)

- **A record was deleted after one confirmation.** A reorganisation or a block rejected by vote could undo that spend: replacement C of dropped A confirms, A's record is deleted, C's block is undone and C is dropped too, and the next payment then covers only C. A could confirm alongside it. Records are now kept until the spend is 1,000 blocks deep, and a test reproduces the scenario. It fails under the old rule.
- **A dropped transaction with no spendable coin was silently skipped.** It is now refused, except a dropped unstake, which can't pay twice.
- **Extra inputs:** overlapping dropped transactions forced a coin each, and the largest. Now a shared coin and then the smallest is chosen.
- **The coin cap:** 500 hand-picked coins plus an added one no longer reports "choose at most 500".
- **The send error** now explains a conflict with a returning dropped payment.
- **Wording:** "cancels it for good" was only true once the new payment confirms; now "only one of the two can ever go through".

## Tests

- **Node integration** (`a_payment_sent_again_after_a_drop_can_never_pay_twice`):
  - the network still holds the payment while the wallet considers it dropped;
  - a payment from hand-picked other coins gets one of the dropped payment's coins added and is refused by the network as a conflict;
  - automatic choice includes one too;
  - after the original confirms, the recipient holds exactly 1 KSTD, and later payments add nothing.
  
  It fails without the fix. A temporary test before the fix showed the recipient actually paid twice.
- **Node integration** (`a_reorg_cannot_undo_the_protection_against_paying_twice`):
  - A is lost on the way;
  - replacement C (hand-picked coin plus one of A's) confirms;
  - a reorganisation undoes C's block and C is dropped too;
  - the next payment covers both (`cancels_dropped` = 2) and includes one of A's coins;
  - staking also includes one.
  
  It fails under the delete-after-one-confirmation rule.
- **Unit test** (`respending_covers_every_dropped_transaction_with_little`):
  - nothing dropped, nothing added;
  - the smallest coin;
  - a shared coin covering two;
  - one each for unrelated ones;
  - a maturing coin passed over;
  - a dropped unstake skipped;
  - a group with nothing spendable refused.
- **UI smoke tests:** the review note; the Details view's honest wording for a dropped payment.

## Effect on existing data

A new wallet table, created empty on first open. Nothing else changes. No consensus change.
