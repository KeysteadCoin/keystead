# 0029 — Transaction Details view

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations"). Roadmap phase 2. Design: `docs/design/explorer.md` (Wallet UX) and `docs/design/wallet-safety.md` Part 5.

## Decisions

1. **Every history row opens a Details view.** This covers the History tab and Home's recent activity.
   - Rows are buttons, so the keyboard works.
   - Back or Esc returns to the list with focus on the same row, and choosing another tab closes the view.
2. **Plain words.** A headline for each kind of transaction:
   - "You sent 25 KSTD";
   - "You moved … to another of your own addresses";
   - "You received …";
   - "… is on its way to you";
   - "You earned … by mining";
   - "You earned … for your stakes' votes";
   - "You moved … into staking";
   - "You took … out of staking".
   
   Below the headline: the amount in large type, the status ("Waiting for confirmation" or "Confirmed · in block N"), when a reward becomes spendable, the date, and, where they apply, who was paid, "Paid to your address", the network fee and the total that left the wallet.
3. **Advanced mode** also shows the confirmation count and the full transaction ID with a Copy button. The data is the same in both modes; only what is shown differs.
4. **Facts from Rust, words in the UI.** `transaction_details(txid)` returns facts only, read from the wallet's own database. The transaction ID is parsed strictly (64 hex characters). Nothing is written, no key is touched, and no network request is made.
5. **It stays current.** The view re-reads every 2 seconds, so a confirmation shows up without any action. If a payment that was on its way disappears (the sender dropped or replaced it), the view says so and that nothing left the wallet.

## What it deliberately does not show

- **"Final".** Finality checkpoints are not built yet (paused for an outside expert review). "Confirmed" must not claim more than it means. "Final" is added when checkpoints ship. *(2026-10-24: built. Details says "Final" once a final checkpoint covers the block and the wallet has scanned past it, and "Final in about N minutes" until then; History has a Final badge; "Confirmed" is never shown for money not spendable yet.)*
- **A "from" address on received payments.** The paying side's addresses are often an exchange's or change addresses, and showing one invites "I'll send it back there". Only the receiving wallet's own address is shown.
- **"Show in explorer".** There is no Explorer tab yet, and the wallet must not link to an outside website until an official explorer exists. It comes with the Explorer tab, in Advanced mode only.
- **The block hash.** The wallet keeps only recent block hashes, so older ones are not on this computer. The block number is enough here; the hash belongs in the Explorer.

## Payments found while restoring

The wallet records who was paid only when the payment is made from this install. A payment found while syncing a restored wallet shows "Recipient: Not recorded on this computer."

The `history.recipient` column is deliberately not filled in during sync. The new-recipient warning and the spending-safety "paid before" check read that column, so filling it would quietly let a restored wallet skip those checks for old recipients. If the recipient is ever wanted there, it goes in a separate display-only column, planned on its own.

## Payments to yourself

A payment counts as one to yourself when the recipient is one of the wallet's addresses, or when its whole value came back to the wallet. The second case catches one found by a restored wallet, which never recorded the recipient.

A confirmed payment to yourself counts its coins as received, so the history list's net amount is zero. Details shows what actually moved instead:
- **In a block:** the coins that landed at the recipient. If the recipient isn't recorded, the coins at the wallet's receiving addresses (change goes to separate change addresses).
- **Sent from here and not yet in a block:** the ordinary amount, which is right because only the change counts as coming back.
- **Taken back out of its block** by a reorganisation or a block rejected by vote: the wallet's record then counts every coin as coming back, so how much was payment and how much was change is unknown until it is in a block again. Details shows "You moved money to another of your own addresses" with no figure, never "0".

Details always says only the network fee left the wallet, and never shows a "total".

The History list itself still shows such a payment as 0. Fixing that is a separate change.

## A payment you sent that the network dropped

If a payment sent from this wallet leaves the network's queue before any block, the wallet deletes its record and the coins become spendable again. A Details view that was showing it then says: "This payment did not go through". The network dropped it before it reached a block, so nothing was sent and the money is back in the wallet.

## Independent review (all findings fixed)

- **A payment to yourself showed "0 KSTD"** after a reorganisation or a block rejected by vote: now no figure, as above.
- **A restored wallet showed a payment to yourself as "You sent 0 KSTD"**, with a misleading total: now recognised by its whole value coming back.
- **One UI test was flaky** when run alone (a row read before the list had loaded).
- **A dropped payment you sent got a vague message:** now a plain one.
- **Smaller points:**
  - one read at a time, so an older answer can't overwrite a newer one;
  - focus falls back to the page heading when the row has left Home's short list;
  - "Copied" resets after a moment;
  - the view starts fresh for each transaction;
  - no block element inside the row button.

The review confirmed the change is read-only, never writes `history.recipient` (so the new-recipient and spending-safety checks are unchanged), reaches no key material, and parses transaction IDs strictly.

## Tests

- **Rust** (`details_say_what_happened_to_each_transaction`):
  - malformed and unknown IDs;
  - a payment before and after its block (recipient, fee, total, block number);
  - the payee's view while it is on its way and after (paid-to address);
  - a mining reward's maturity;
  - a payment to yourself before and after confirmation, with no total;
  - staking and unstaking (fee, no total);
  - a restored wallet: recipient not recorded, and a payment to yourself still recognised with its amount.
- **Node integration test** (`details_of_a_payment_to_yourself_never_show_zero_after_a_reorg`): a payment to yourself confirmed, taken out of its block by a reorganisation (no figure, never zero), then confirmed again.
- **UI smoke tests:**
  - plain words with no "final" anywhere, and no ID in Simple mode;
  - Back and Esc returning focus to the row;
  - received and reward views;
  - opening from Home, and closing when another tab is chosen;
  - the Advanced-only ID and confirmations;
  - a payment on its way that disappears;
  - a payment you sent that did not go through;
  - a payment to yourself whose amount isn't known, never shown as zero.

## Effect on existing data

None. No schema change, and nothing is written. No consensus change.
