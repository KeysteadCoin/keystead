# 0035 — Many small coins, payments to yourself in History, fuzzing

Date: 2026-10-16 · Status: accepted (owner: "go with your recommendations, start H1"). A hardening slice between phase 2 and the phase 5 plan.

## 1. A payment never needs more coins than fit

**The problem.** A home miner or staker gets one coin per reward, so a wallet ends up holding hundreds or thousands of them. Automatic coin choice had no limit. A payment that needed more than about 700 coins went over the network's 100 KB transaction limit (or, beyond 2,000, the input limit), and the network refused it after the user had confirmed.

**The decisions:**
- **Automatic coin choice uses at most 500 coins** (`MAX_CHOSEN_COINS`, the cap coin control already had; about 72 KB). Coins of dropped payments that must be spent again (ADR 0031) count toward it.
- **When the money is there but in too many pieces,** the payment is refused before anything is signed or counted against the limit. The message says how much fits now, and offers to combine small coins (`TooManySmallCoins { can_send }`).
- **Combining small coins** (`Wallet::prepare_combine`) spends up to 500 of the smallest spendable coins into one coin at a fresh change address of this wallet.
  - It is shown and confirmed like a payment: "Combine small coins", the fee stated, "Combine now".
  - It also spends any coins of dropped payments (ADR 0031), like every spend.
- **The money stays in the wallet, so only the fee counts against the sending limit.**
  - The 24-hour wait doesn't apply, since the address is our own.
  - A paused or reset safety record still refuses it, like any spend.
  - This is the one place the safety record counts less than the value moved. It is safe because no output leaves the wallet: the transaction is built here with a single output to our own change address. Nothing from outside chooses where it goes.
- **The Send screen offers it only when it helps:** when there are more spendable coins than one payment can hold (`Overview.combine_suggested`).

**Not chosen:** combining automatically in the background. That spends a fee without the user asking, and it links the coins together on chain.

## 2. Payments to yourself in the History list

The list showed a confirmed payment to yourself as 0, the net amount after its value came back. It now uses the Details view's reading (ADR 0029): "Sent to yourself", what moved, no minus sign. When that amount isn't known (taken back out of its block), it says so instead of showing a number. `HistoryItem` gains `to_self`, and `amount` becomes optional, as in Details.

## 3. Fuzzing

The security rules required fuzzed parsers, and the repo had none. `fuzz/` now holds `cargo fuzz` targets (see `fuzz/README.md`):
- every P2P message, with a decode-encode round trip;
- blocks, headers, transactions, filters and votes, checking that each has exactly one encoding;
- hostile block filters;
- vote proofs.

They need the nightly toolchain and run outside the main workspace. Each target ran for 5 minutes on this PC when added, with AddressSanitizer and no crashes:

| Target | Inputs tried |
|---|---|
| `wire_message` | 8.0 million |
| `consensus_decode` | 15.0 million |
| `filter_match` | 0.8 million |
| `votes_proof` | 22.8 million (12.6 million more with the honest-proof check) |
| `payment_link` | 4.6 million (added after review) |

Linux CI runs are still to be set up.

## Independent review (fixed)

The review found that combining can't send money out of the wallet in normal use: there is one output, to our own address, and no change. It also found that the limit and the 24-hour wait can't be got around by combining. Fixed:
- **While a combine waited for a block, the whole amount looked gone.** The balance dropped by it, and the daily limit counted it, so no payment fitted. A payment to our own address now records its amount as coming back, as staking moves already did. Test: balance and limit checked before the block.
- **An address edited in `wallet.db` could receive a combine,** or any change or incoming payment. The database isn't encrypted. Every fresh address is now derived again from the keys and checked against the stored one, and a mismatch is refused. This also closes the older change-address path. Unit test.
- **Dust could keep the combine offer showing while every combine failed.** Anyone can send hundreds of 1-unit coins cheaply. Coins worth less than ten times their own input fee are now left out of both the offer and the combine. Test with 600 such coins.
- **A restored wallet showed a confirmed combine's amount as unknown.** It now uses what the transaction paid us. Test.
- **The combine review:**
  - the combined amount is now in large type;
  - the fee has its own line with the fiat slot;
  - the notice about cancelling a dropped payment (ADR 0031) is now shown;
  - the high-fee warning is kept;
  - the result screen no longer promises "send it all".
- **Smaller fixes:**
  - more than 500 must-respend coins are refused, not built into an oversize transaction;
  - the "too many small coins" message fits staking too;
  - a combine drops a previewed stake;
  - one query is cached.
- **Fuzzing:**
  - `votes_proof` now also checks that an honest proof is accepted and a proof for other votes refused;
  - a new `payment_link` target, seeded from the published vectors.

**Found by the new `payment_link` target, and fixed with the owner's approval** ("go with your recommendations"): spec §3 trimmed a note *before* removing hidden characters. A note such as "␁   hi" was therefore shown as "   hi", while a writer trims it to "hi", so readers and writers disagreed. The spec now trims again after cleaning (§3 step 4), and so does `link::parse`. The published vectors are unchanged (none had the case). There is a unit test, and a property test that a note read, written and read again is unchanged. The fuzz target checks exact equality.

## Tests

- **wallet-core against a node** (`a_wallet_with_many_small_coins_can_combine_them_and_pay`): with 521 spendable rewards:
  - a payment of nearly everything is refused with how much fits;
  - combining builds one 500-input transaction inside the size limit, which the node accepts;
  - afterwards the total is down by exactly the fee;
  - only the fee counted against the 1,000 KSTD daily limit.
- **app-core:** the overview suggests combining; the preview shows 500 coins, isn't "new recipient", and confirms; the suggestion goes away; the History row reads "to yourself" with the amount.
- **History:** a confirmed payment to yourself is listed with what moved, on the sending computer and after a restore. With the old reading the test fails ("0").
- **UI:** the combine offer, review and result; no offer with few coins; the list row for a payment to yourself, including an unknown amount.

## Effect on existing data

None. No consensus or file-format changes. A payment the old code would have built from more than 500 coins is now refused with the explanation, where before it was refused by the network.
