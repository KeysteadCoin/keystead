# 0030 — Fee and coin control (Advanced mode)

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations"). Roadmap phase 2, Advanced mode slice A (of A: Send controls, B: Node tab, C: raw transactions and staking breakdown).

## Decisions

1. **Fee rate.** In Advanced mode the Send form offers:
   - **Low:** 1 base unit per byte, the network minimum. The screen says plainly that when the network is busy the payment may wait, or be dropped and not sent at all; nodes drop the lowest rates first when their queue is full, and the wallet then takes the coins back.
   - **Normal:** 2, the wallet's default, and what Simple mode always uses.
   - **High:** 5. It goes ahead of lower fees, not ahead of everything.
   - **Custom:** a whole number from 1 to 1,000.
   
   wallet-core refuses anything outside 1–1,000. The upper bound guards against a mistyped fee, not a market price; it is 500 times the default.
2. **Coin control.** "Choose which coins to spend" lists the wallet's coins:
   - spendable ones first, largest first;
   - then rewards still maturing and unstaked coins still unlocking, which can't be ticked and say when they can be.
   
   **Exactly the ticked coins are spent**, and anything left over comes back as change. The UI states the privacy cost in one line: spending coins together shows they belong to the same person.
3. **wallet-core checks every choice.** A chosen coin must be one of the wallet's own spendable coins:
   - unspent;
   - not used by a payment still waiting for a block;
   - not staked, unlocking or maturing.
   
   Anything else is refused, as are the same coin twice or more than 500 coins (about 72 KB of inputs, inside the 100 KB transaction limit). A coin ID from the UI is matched against the wallet's own list, never looked up elsewhere.
4. **Every safety rule applies the same.** The choices feed the same `prepare_send` path:
   - the daily limit counts the total including the chosen fee;
   - large payments to new addresses still wait 24 hours;
   - look-alike and new-address warnings still show;
   - a payment is counted when prepared and given back if cancelled.
5. **A payment that must wait 24 hours keeps no choices.** It is built when the wait ends, by which time a fee or coin chosen a day earlier may no longer make sense. The wait screen says so, and the final review shows the fee and coins used.
6. **The review shows what was chosen.**
   - In Advanced mode it shows the fee rate actually paid (a little above the chosen rate when change too small to be worth an output joins the fee) and whether the coins were picked by hand.
   - In any mode, a fee above a tenth of the amount gets a warning in large type.
7. **Choices apply only while they are shown.** Turning Advanced mode off drops them for the next review, so no hidden setting lingers. Simple mode never passes them; the Rust API is the same for both modes.
8. **Arithmetic.** wallet-core uses integer base units throughout. The UI's "coins chosen" total uses BigInt, never floating point.

## Why not export the signed payment

Not in this slice, and not planned as a simple button. Exporting a signed but unsent payment, then cancelling it, would hand the limit back while the signed payment still exists. Repeating that would defeat the daily limit. Offline signing needs its own design, in which an exported payment stays counted and its coins are marked spent.

## Independent review

**Nothing critical.** The review found no way to sign something the safety rules refuse, to reuse a waiting payment's coins, or to make the fee larger than the review shows. It recomputed the size estimate from the encoding: exact, so a payment at 1 per byte meets the relay minimum exactly. Fixed:
- **"Low" understated its risk** ("may wait longer"); the wording is now honest. "High" overpromised ("goes first").
- **The coin list from the UI is now counted** before it is parsed, not only in wallet-core.
- **Test gaps filled:**
  - an unlocking coin refused;
  - many inputs at the minimum rate with leftover joining the fee, accepted by the node;
  - a property test that coin choice accounts for every base unit (amount + fee + change = coins, fee at least rate × size, never dust change);
  - the high-fee warning in Simple mode.

Accepted as they are:
- **Errors come in a different order with choices set.** Not-enough-money from hand-picked coins, or a bad rate, is reported before the 24-hour-wait offer. It fails safe.
- **A chosen fee is part of the total the large-send rule checks.** A Low fee moves that threshold by a few hundred base units, and a High one can push a borderline send into the wait. Also fails safe.

**Follow-ups, not in this slice:**
1. **A dropped payment could be paid twice (suspicion, existing behaviour).** When the network drops one of the wallet's waiting payments, the wallet frees its coins at once. If a peer still holds the payment and later relays it after the user has sent again with different coins, both could confirm.
   - **Proposed fix:** a payment sent again after being dropped reuses at least one of the same coins, so at most one of the two can ever confirm. It belongs with the Details view's "did not go through" message, which also tells the user they can send again.
   - It applies at any fee rate, but Low makes drops likelier.
2. **Automatic coin choice has no input cap (existing).** A wallet with very many tiny coins could build a payment over the 100 KB limit, which the node refuses. A clear message, or capping automatic choice at 500 inputs, is a small separate change.

## Tests

- **Node integration** (`fee_and_coin_choices_are_checked_by_the_wallet`):
  - the fee equals the rate times the real encoded size, at 2 and 1,000;
  - 0 and 1,001 are refused;
  - a payment at 1 per byte is accepted by the node's relay check;
  - exactly the chosen coins are spent, in order, with the right change;
  - refused coins: one used by a waiting payment, a maturing reward, a stake, an unlocking coin, a coin that isn't the wallet's, a duplicate, 501 coins, too little money (reporting what the chosen coins hold);
  - many inputs at 1 per byte with leftover under the dust size joining the fee: the real size matches the estimate and the node accepts it;
  - the chosen fee pushes a payment over the daily limit when the default fee doesn't.
- **Property test** (`settling_accounts_for_every_base_unit`): every base unit accounted for, fee at least rate × size, no dust change.
- **app-core** (`advanced_send_choices_show_on_the_review`):
  - coin list order and statuses;
  - review fields for the default, a high fee and chosen coins;
  - malformed coin IDs, and 501 IDs refused before parsing;
  - a maturing coin and a zero rate refused;
  - choices dropped for a payment that must wait.
- **UI smoke tests:**
  - nothing offered or passed in Simple mode;
  - fee and coins passed and summarised;
  - the exact total of the chosen coins;
  - a custom rate out of range stopped before the wallet;
  - the high-fee warning, in Advanced mode and on a tiny payment in Simple mode;
  - the wait note;
  - choices dropped when Advanced mode is turned off.

## Effect on existing data

None. No schema change, and nothing new is stored. Simple mode's payments are built exactly as before. No consensus change.
