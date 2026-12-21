# 0117: Bitcoin restores newest-first; a Litecoin speed-up before mainnet

Status: decided. §2 is built (see its "Built" note); §1 is not built yet.
Date: 2026-12-02 (owner). Settles open questions #81 and #82.

## 1. Bitcoin restores: newest-first, no typed birthday (#81)

**Problem.** A restore with no sealed birthday scans every block from SegWit's activation, mainnet height 481,824. That happens on another device, or after the wallet folder is lost.

Measured on mainnet on 2026-12-01 (`crates/btc/tests/live_mainnet.rs`, an empty wallet at the app's pace on about 40 Mbit/s):
- A full restore took **2,234 s, about 37 minutes**, and downloaded **about 12 GB**.
- A new wallet's first sync took 134 s and 141 s.
- On a slow line, a full restore takes hours.

A birthday the user types in can be too late. Every coin received before it would then be silently missing.

**Decision (owner, 2026-12-02): build the newest-first restore after launch. Don't build a typed-in birthday in any form (options (a)–(c) of #81).**
- **How it works.** First scan a recent stretch and show its results. Then, in the background, scan back to the SegWit floor under a plain "still checking older history; amounts may change" note. Nothing is skipped, only reordered.
- **Work.** bip157 0.7.0's `Requester::rescan_from` already allows it. bdk_kyoto 0.18.1 needs a small patch, either vendored in `third_party/` as `bdk_chain` is, or sent upstream as a new sync policy.
  - The patch adds a headers-only start at the SegWit floor and a public way to build an `UpdateSubscriber`.
  - Then two passes in `KyotoSource`.
  - Then the History note.
  - Then a regtest test with payments before and after the split.
  - About 1–2 days, plus a separate review, since this is sync code that decides what the wallet sees.
- **While the backfill runs:**
  - The balance can only be lower than the truth.
  - Only coins already found can be spent.
- **Not a launch gate.** Until it ships, the restore screen says a Bitcoin restore can take up to a few hours and about 12 GB, and that the coins are safe meanwhile (built in the same pre-mainnet wallet work).

## 2. A Litecoin speed-up before mainnet (#82)

**Problem.** A Litecoin payment that no peer ever accepts never confirms, and its coins stay locked: Litecoin has no speed-up and no way to give up on a payment. This can happen when the fee is below every peer's minimum, or when the payment is evicted from mempools. The pre-mainnet review's B-1 fix made it a little more likely, because a broadcast that timed out now counts as sent so that a payment is never made twice.

**Decision (owner, 2026-12-02): option (a).**
- **What.** A Litecoin speed-up (RBF, BIP125) reusing Bitcoin's mechanism: the same replacement rules, sealed send record and approval step. There's no "give up" action: replacing a payment can't pay twice, and giving up can.
- **Branch and review.** It's built on its own branch, `gate/6.3-ltc-speed-up`, with a separate review.
- **When.** It must ship before mainnet: Litecoin's day-one release has it.

**Built (2026-12-04, commits `218b0b5` and `d64a235`, on main),** with a separate review.
- **One mechanism for both coins.** `bump_btc_send` in `crates/wallet-core/src/wallet/btc.rs` serves Bitcoin and Litecoin. It reads the recorded address as that coin's, so a Bitcoin address is refused for a Litecoin payment. It needs the original to be sealed as signed under that coin's dollar count, keeps the recipient and amount, and counts only the extra fee, at that coin's price, with no new-address wait. Litecoin on mainnet stays refused.
- **Its own sealed records.** In the app (`apps/wallet/app-core/src/ltc.rs`, `swaps.rs`), Litecoin payments have their own list of sealed send records, apart from Bitcoin's, so neither coin's speed-up can touch the other's payments. `speed_up_ltc_send` opens the same approval step as Bitcoin's, named in LTC. A broadcast that timed out counts as sent (B-1). A speed-up that is turned down, or fails to go out, gives its dollar count back.
- **The screen.** History on the Litecoin page offers "Speed up" on this wallet's unconfirmed Litecoin payments (Tauri command `speed_up_ltc_send`, `apps/wallet/src/screens/Bitcoin.tsx`).
- **Replaceable from the start.** Every Litecoin payment is signed as replaceable (BIP125), BDK's default. A test checks this on the original payment as well as on the speed-up.
- **No "give up" action,** as decided.
- **Tests:** wallet-core `a_litecoin_payment_is_sped_up_as_recorded`; app-core `a_litecoin_payment_is_sped_up_from_history`; the UI test "speeds up a Litecoin payment from its page, as Bitcoin's (ADR 0117)".
- **Still to check:**
  - On Litecoin testnet, with a real Litecoin Core node, that a 25% fee raise relays and opt-in replacement is accepted (review L-3).
  - Coins of a payment being approved aren't reserved, so a speed-up could pick the same coin (review L-4, Bitcoin's too, rare).
  - Litecoin payments sent before this build have no sealed record, so they can't be sped up (review N-1). Tell testers in the release notes.
