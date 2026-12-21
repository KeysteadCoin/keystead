# 0019 — Spending safety in wallet-core (phase 2, slice 1)

Date: 2026-10-14 · Status: built; both choices below confirmed by the owner ("go with your recommendations"). Design: `docs/design/wallet-safety.md` Part 2. Settings: ADR 0016.

## What was built

**Where the rules live.** Every rule is in `wallet-core`, applied the same in every mode.
- **Checked before signing.** `prepare_send` refuses to sign a payment the rules forbid, and counts an allowed one against the limit as soon as it is signed. A signed payment counts whether or not it is ever broadcast, until `cancel_prepared` gives it back; a failed broadcast gives it back automatically. Sending or cancelling uses the prepared payment up, so it cannot be given back after it was sent.
- **No forgery.** A prepared payment cannot be built or altered outside the crate (read-only fields), and nor can a prepared staking transaction.

**Sending limit.** At most 1,000 KSTD leaves the wallet in **any 24 hours** (default).

**Safety wait.** A payment to an address that is not known waits 24 hours when it, together with everything else sent to that address in the last 24 hours, comes to 100 KSTD or more by default (new wallets since ADR 0086; earlier wallets keep their saved threshold, 500 unless changed). Splitting a payment to the same address does not avoid the wait; splitting it across different addresses is stopped only by the daily limit.
- It is stored as an encrypted, **unsigned** intent, and is held against the limit while it waits.
- When the wait is over, the user confirms once more; only then is it signed and sent.
- It can be cancelled at any time, which releases the hold.

**Changing settings.** Stricter settings apply at once. Looser ones need the wallet password and take effect 24 hours later. A change that is partly stricter applies the stricter part now.

**Time.** The wallet keeps the latest synced block's time inside the encrypted state.
- **The window** runs on `min(computer clock, chain time + 2 hours)`. Payments are recorded at no earlier than the chain time.
- **Waits** end only when both clocks have reached them, and are started from the later of the two.
- Before the first sync nothing can be signed or scheduled ("the wallet has not synced yet"). Every sync sets the chain time, including one that finds no new blocks.
- Moving the computer's clock either way therefore cannot reset the limit or end a wait early. A clock running ahead can shorten the window by at most the 2-hour slack, to 22 hours.

**Storage: `safety.json`.**
- **Encryption:** XChaCha20-Poly1305 under a key derived from the recovery phrase's seed with HKDF-SHA-256 (new dependencies: `hkdf` and `sha2`, both RustCrypto), bound to the network, written atomically.
- **Deleted or damaged file:** if it disappears from a wallet that had one, or cannot be read, **sending pauses until 24 hours after the next block the wallet syncs** (by both clocks), so neither loosens anything at once, even with the computer's clock set back first. Syncing never depends on it. Creating a new wallet removes a file that belongs to a different wallet; a file the same recovery phrase can open is kept.
- **History floor:** the 24-hour total is never less than what the wallet's history shows leaving it (sent minus received, per transaction) within the same chain-anchored window. A rescan rebuilds that history from the chain, but only for transactions in blocks; a payment still waiting to be mined is not in a rebuilt history.

**Address poisoning.** The send review warns when the recipient matches an address the wallet knows (one of ours, or one we have paid) in the four characters after the fixed version character and in the last four, but is a different address.

**App.**
- A large payment to a new address shows "This payment needs a safety wait" and offers "Schedule (wait 24 hours)".
- The Send screen lists scheduled payments, each with Cancel, and "Review and send" once ready.

## Choices confirmed by the owner

1. **"Any 24 hours" instead of "the local calendar day"** (`wallet-safety.md`). The first build used the calendar day. The review showed that changing the time-zone offset or the computer's clock reset it over and over. A rolling 24 hours cannot be reset that way, and it is stricter.
2. **"Known address" means a confirmed payment at least 24 hours old.** The encrypted safety file must record a payment to the address broadcast at least 24 hours ago (by both clocks), and the wallet's history must show a confirmed payment to it; editing the database alone cannot make an address known. The design doc says "an address never sent to before". Taken literally, a scammer's script ("send 1 KSTD first as a test, then the rest") makes the large payment skip the wait. With this rule the test payment does not unlock it.

## Known limits

- **Rolling the file back:** restoring an older copy of `safety.json` on its own now counts as a reset (pentest F-18: each save is numbered and the number pinned in `wallet.db`). Not detected: an earlier file put back together with its earlier pin (every pin stays valid), or the whole folder put back, which can return the settings to any earlier pinned state; and, with the pin row deleted, a file from before numbering existed. The history floor limits what this gains.
- **Deleting both files:** deleting both `safety.json` and `wallet.db` (which forces a full rescan) restores the default settings without the pause. The history floor still applies after the rescan, to mined payments only.
- **A false block time from the node:** the chain clock only moves forward, so a node reporting a far-future block time makes waits run long and keeps new payments counted. This fails closed: it blocks sending and never loosens it.
- **Safety-file errors during sync** are ignored so syncing keeps working; until they clear, the chain clock does not move and waits do not end. Not yet shown to the user (slice 3).
- **Unclear broadcast failure:** if the network received a payment but the wallet saw an error, the amount is given back. The history floor counts it again once a sync sees it.
- **Clock slack:** a clock running ahead shortens the window to as little as 22 hours (the 2-hour slack).
- **Sync needed:** waits need the wallet to have synced past their end; an offline wallet keeps waiting.
- **The recovery words bypass all of it.** Anyone with the recovery words, or with the password plus the wallet file (which give the words), can use another wallet. The interface must never imply otherwise.

## Effect on existing data

None on chain data. Existing wallets get default settings on first use, with no pause. A wallet whose `safety.json` disappears after that pauses sending for 24 hours.

## Addendum (owner, 2026-12-05; Block 2 A2-b): splitting across new addresses

The Part A check found that "large" was added up per address, so splitting a payment across several new addresses avoided the wait: at the defaults, 99.99 KSTD to each of 10 new addresses plus about $199 of BTC to each of 5 sent about 1,000 KSTD and $1,000 a day with no wait.

**Now:** a payment to an address that is not known waits when it, together with everything sent in the last 24 hours to addresses not yet known, reaches the threshold. The KSTD bucket and the dollar bucket (every other coin, ADR 0090) are each added up on their own.
- Payments to known addresses don't count toward the total, and aren't held up by it.
- A payment signed off as known (the dev fund's swap-offer fee, the wallet's own address when combining coins, an inheritance's own fee) doesn't count toward it either: each spend records whether it was. Spends saved before this change count as new, which only counts more, and only for their 24 hours.
- A scheduled payment that waited out its 24 hours doesn't count toward the next one's total.
- A sum too large to add up counts as large.

"Splitting it across different addresses is stopped" above was wrong until this addendum: it held only for the same address. Code: `SafetyState::rule` and `usd_rule` (`crates/wallet-core/src/safety.rs`). Tests: `many_new_addresses_add_up_to_one_large_payment`, `other_coins_new_addresses_add_up_too`, and `splitting_a_large_payment_does_not_avoid_the_wait`, whose old "another address is judged on its own" step now fails on the old rule.
