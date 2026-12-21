# 0115: The self-custody swap board (offers, accepts, presence, posting fee)

Status: built on test networks for 0.1.8 (KSTD↔BTC; KSTD↔LTC in progress); its own security review is due before mainnet (below).
Date: 2026-11-25

## Problem

Self-custody swaps (ADR 0088, 0090) needed the two sides to swap keys, a hash and lock times by hand. The 0.1.8 design (`docs/design/self-custody-swap-ui.md`) puts an open offer board in the Swap screen: anyone posts an offer, anyone takes it with one button, and the wallets run the swap. The owner set the anti-spam rules (2026-11-25): one live offer per wallet, a week at most, and a small KSTD posting fee to the dev fund, tunable, 0.01 KSTD by default.

## Decision

1. **Three public rooms on the chat relays, apart from the chat channels** (`crates/wire/src/offer.rs`): offers (kept a week), accepts (a day) and presence (15 minutes). Heartbeats are the most frequent message. In a room of their own they can never push an offer out of a full room. Relays store them under their own room IDs (another hash domain), with the open chat rooms' stamp, rate limits and share of the store (`open_rooms` in `crates/relay`). Seed relays need this release to hold the board.
2. **One gate.** `offer::check` is the only way a board message is accepted, the same on relays and in wallets:
   - size, then format, network and room, then time;
   - then an offer's amounts (1 to 2⁴⁸−1 base units), expiry (after posting, at most a week) and lock windows. The first window is 1 hour to 3 days; the second is above zero and at most half the first in time, the rule `start_swap` holds a swap to;
   - a fee setting must be signed by a team key and be at most 1 KSTD;
   - then the Ed25519 signature.
3. **A key per offer and per accept, never reused.** An offer names a swap key that later shows on chain. One key across offers would link a wallet's swaps to each other. The chat room key must never sign one, or it would link chat to coins. Offer keys live in the sealed swap records and sign only board messages.
4. **Anti-spam, as owner-confirmed (2026-11-25).**
   - **One live offer per wallet** is the posting wallet's own rule. Nobody else can check it, because each offer has a key of its own.
   - **The posting fee is the limit others can check.** An offer names a KSTD transaction in a block. That transaction pays the existing dev fund address at least the fee and carries `fee_commitment(offer key)` in a 32-byte data output, so one payment backs one offer key. The board never keeps "the first offer naming a payment": an offer copying a real offer's fee reference fails the commitment instead of pushing the real one out.
   - **Wallets check the fee against the chain**, full or light, through `ChainSource`: the block at that height, not voided by stakers, holding that transaction (`pays_offer_fee` in wallet-core). Results are cached, and at most 20 new checks run per screen refresh.
   - **The fee is tunable without a release.** Default 0.01 KSTD (`default_fee`). The newest `Fee` message signed by a team key in the offers room replaces it. An offer is held to the fee in force at its own time, so raising the fee never hides offers already paid for.
   - At today's price the fee is a speed bump, not a defense. If the board is abused, the next step is a refundable bond: a minimum unspent coin per offer.
5. **Lock windows** are standard: 24 hours for the first lock and 11 for the second, in each chain's blocks.
   - Maker gives KSTD: 1,440 KSTD blocks, then 66 BTC or 264 LTC blocks.
   - Maker gives the coin: 144 BTC or 576 LTC blocks, then 660 KSTD blocks.
   - 11 hours, not 12, leaves 2 hours of headroom: `start_swap` measures the first lock's window from the maker's own tip at confirm, so with exactly half, one block landing between accept and confirm failed the confirm (review of 0.1.8, #6). The confirm's own check (`accept_fits`) now applies the same half-the-first rule, so an accept shown as fine is one the confirm takes.

   An offer carries windows, not deadlines. A coin lock's deadline is an absolute height that can't be fixed until someone accepts.
6. **Accept and confirm** (owner: the maker confirms, within 10 minutes).
   - **The taker accepts.** The taker's wallet works the coin lock's height out from its own tip and starts the swap as taker. That is approved, and nothing is locked until the maker's lock is final. Then it posts the accept.
   - **The maker confirms** within `CONFIRM_SECS` (10 minutes). Its wallet checks the accept against its own tips: the KSTD wait exactly, the coin height within 3 BTC or 12 LTC blocks. Then it starts the swap as maker, which locks first, and posts "taken".
   - **A taker not chosen** has its swap end with nothing locked, as soon as its wallet sees "taken" for another accept, or a withdrawal. Otherwise it gives up waiting 40 minutes' worth of the first chain's blocks after accepting.
7. **Presence.** A maker's wallet posts "still here" every 5 minutes while its offer is live, and counts as online for 12 minutes after. Accept is refused for an offline maker. This is a convenience, not safety: the maker locks first, so an offline maker never puts a taker's coins at risk. It only saves takers from accepts that would never start.
8. **Litecoin's numbers** (owner, 2026-11-25: 12 blocks is fine): an LTC lock counts as settled at 12 confirmations (`LTC_SWAP_DEPTH`, about 30 minutes, as Bitcoin's 3 × 10 minutes); a taker's LTC height may be up to 12 blocks off the maker's own reckoning when the maker confirms (3 for BTC); a restored LTC contract is watched from 1,728 blocks (3 days) before its timeout.
   - **The coin of the other side's lock** is in bits 1-2 of a recovery note's first byte (0 BTC, 1 LTC; bit 3 reserved), so a note in a KSTD lock says which chain to watch. `NOTE_VERSION` stays 1: every note written before has those bits clear and reads as BTC. The published vectors (`tests/vectors/swap_note.json`) keep their 6 valid notes byte for byte; the old invalid vector "role 2" is a valid LTC note under this layout and was replaced by invalid "coin 2", "coin 3" and "bit 3" vectors.
9. **The swap counter.** An offer's swap key and hash come from a swap counter, held by the offer from posting. `reserve_swap_keys` never hands that counter to another swap, including one reserved in the same session. Otherwise a second swap could share the offer's key and secret.

## Who can end up "Lost"

With ADR 0088's margins, mostly the taker. A taker offline after the maker claims (which reveals the secret), until the maker's refund opens, can lose. A maker who goes offline is refunded. The app's keep-open warnings are loudest on the taker's progress screen for that reason.

## Known limits (for the review)

- **Griefing:** a taker can accept and never lock. The maker's coins are then locked for the first lock's window (24 hours) at no cost to the taker. The maker's confirm puts a person in the way; that's all.
- **The free option:** the taker can wait, within the margins, to see whether the price moves before locking. This is inherent to hash-locked swaps.
- **Privacy:** presence posts show when a maker's wallet is online. A relay sees the same network address for a wallet's board messages and its mailboxes (as for the chat rooms, `room.rs`).
- **Light wallets** download the fee's block once per offer to check it.

## Review of 0.1.8 (2026-11-25, by a reviewer who wrote none of it)

No path to a counterparty taking coins was found. Fixed before release:

1. **High, a watcher deadlock.** A lock guard held through an `if` condition took `ltc` then `swaps`, against the documented btc → swaps → ltc order. It could freeze the swap watcher, and a frozen watcher is how a taker loses coins. Each "is it open?" is now read into a local first.
2. **High, the board could be starved.** Offers naming a fee block past the tip were checked again on every refresh, oldest first, within a budget of 20. Now:
   - a height more than 10 blocks past the tip is refused;
   - an unknown fee is retried after a minute;
   - checks go newest first.
3. **Medium, unpruned maps that refused new entries when full.** Heartbeats, withdrawals, "taken" notes and accepts now count only for offers held (heartbeats only from the offer's own key) and go with them. Expired offers are pruned each read. Early withdrawals drop their oldest when full.
4. **Medium, eviction ignored the fee.** A full board now drops unpaid offers before ones whose fee was checked (`mark_paid`).
5. **Medium, accept squatting.** Accepts are kept only inside the confirm window, and the newest push out the oldest.
6. **Medium, half the feature failed.** The confirm failed whenever a block landed between accept and confirm. The fix is the 11-hour second window (§5), with the same rule checked in `accept_fits`.
7. **Low, short give-ups and stale accepts.** A taker now gives up after 2 hours of the first chain's blocks (12 BTC blocks, not 4). An accept is dated when it is sent, not when the approval opened.
8. **Low, the fee in force.** It is read at the fee block's own time, which the poster can't backdate. A fee counts for good only 3 blocks deep (regtest at once). Coinbase transactions never count.
9. **Low, a forged early withdrawal.** It could replace the real one. Early withdrawals are now kept per offer and signer.
10. **Low, a second publish.** A failed save could publish a second offer under the same key. The offer's time and ID are now saved before it goes out (signing is deterministic, so a retry sends the same offer). The fee's block is looked up in the last 5,000 history entries, not 500.
11. **Low (privacy), counter reuse.** An ended offer's counter could be handed out again. Counters of earlier offers are now never reused (`retired_counters`).
12. **Info, future-dated times.** Times up to an hour ahead count as now, for heartbeats and accepts.

**Left as known limits:**
- **Relays keep the newest 5,000 messages per room, unpaid or not.** Junk can push paid offers out of a relay (wallets keep paid ones). Relays can't check fees without the chain.
- **A team fee setting is kept a week like any offers-room message.** Unless the team signs it again, wallets fall back to the default. Re-sign it weekly while it differs from the default.
- **Accept spam is now bounded but not stopped:** fresh keys can still fill an offer's 20 slots within each confirm window, at a stamp each.
- **The fee payment's inputs and change link each offer to the maker's KSTD coins.**

## Security review scope (before mainnet, like C1/C2)

- **The board:** `crates/wire/src/offer.rs`, the relay's swap rooms, `crates/chat-sync/src/swap_board.rs` (its bounds against a hostile relay) and fuzzing of `offer::check`.
- **The wallet's side** (`apps/wallet/app-core/src/offers.rs`):
  - the fee check, and the confirm's height checks;
  - counter handling, and accepts ending with nothing locked;
  - offer keys in the sealed records.
- **wallet-core:** `prepare_offer_fee` and `pays_offer_fee`, and (with Litecoin) the LTC contract, claims, refunds and bumps, the note's coin bits and restoring v1 notes.
- **The swap engine** (`apps/wallet/app-core/src/swaps.rs`): the LTC paths, deadlines with 150-second blocks, and the restore scan across three chains.
- The griefing and free-option limits above, and whether 10 minutes to confirm is enough.

## Testing

- **Wire format:** every kind round-trips; wrong room and network, forgeries, future and old messages, amounts, expiries and windows are all refused; hostile and corrupted bytes never pass.
- **Relay:** swap-room posts are stored and served; misfiled, forged and chat messages are refused; heartbeats expire.
- **Board:** one offer per key; a copied fee reference doesn't push the real offer out; withdrawals and "taken" count only from the offer's key, even when they arrive first; presence goes stale; accepts are bounded; the newest team fee wins and the fee of an offer's own time applies; a flooding relay crowds out only itself.
- **End to end on regtest** (`swap_flow_tests`):
  - an offer posted (fee in a block, fee checked by others), accepted by two takers and confirmed for one, swapped by itself on both sides, while the other taker's swap ends with nothing locked;
  - a withdrawn offer leaving the board.
