# 0051 — Inheritance plans in the wallet (F1c)

Date: 2026-10-18 · Status: wallet-core built (F1c-a), independently reviewed, findings fixed; app and UI built (F1c-b, "go with your recommendations, start F1c-b"), independently reviewed, findings fixed. Owner: "go with your recommendations, plan F1c" then "start F1c", with the three recommendations accepted: staked plan coins are covered (the heir waits twice for them), the claim code is public information, and an encrypted plan note goes on chain. Builds on ADR 0050. Design: `docs/design/wallet-safety.md` Part 4.

## Decision

1. **A plan is one inheritance policy:** this wallet's plan key, any time, and the heir's key after `after` blocks (`inheritance_policy`, ADR 0050). Plan `n`'s owner key is `m/44'/coin'/0'/3/n`. One address per plan: every coin in the plan is at that address. This is simpler and needs no extended public key in the letter, but anyone who learns the address can see the plan's whole balance. Fresh addresses per payment would need the letter to carry an xpub; that is left for later.
2. **While a plan is on, the wallet's receive address, its change, its new stakes and their rewards all go to the plan's address,** so everything the wallet holds stays covered. Re-review note from ADR 0050: rewards at the plan pass to the heir on their own wait; the app says so.
   - **A plan is on only once its start is in a block** (review). Until then it shows as being set up and takes no money. A start the network drops is forgotten, so money never goes to a plan that a restore, or the heir's letter, would not find. A reorganisation that undoes the start turns the plan off again until the start reconfirms.
   - **A plan stops taking money as soon as its end is sent.** It counts as ended once the end is in a block, and that is also recorded in the safety record. Deleting the end note from the database therefore can't bring the plan back. If the network drops the end, the plan is on again.
   - **If the safety record is reset or damaged, every plan the wallet knows of counts as ended.** The record of which plans had ended is gone, and a plan wrongly thought on would send money where an heir could claim it. The coins stay the wallet's, shown as leftovers, and a new plan can be set up. A new plan never reuses a number already recorded as ended.
   - Each plan number's address row is rebuilt from the notes after every block. A row left behind by a dropped start, retried with another heir, is replaced.
   - If the safety record can't be read at all, every plan counts as ended for that moment, and syncing carries on.
   - A plan address that was paid, but whose start a reorganisation undid and the network then dropped, stays watched. Its coins show but can't be spent from this wallet without the plan's note.
3. **Starting a plan** moves every spendable coin to the plan's address in one transaction, which carries a sealed **plan note** in a data output. **Ending it** moves every spendable coin to an ordinary address, with a note saying the plan ended.
   - **A plan holding stakes can't end until they are unstaked,** because their rewards would keep landing where the heir can claim them. It also can't end while a transaction of the wallet's is still waiting for a block, since a stake still waiting is not among the coins yet.
   - **Leftovers:** anything still at an ended plan's address shows in `plan_leftovers`, and `prepare_move_leftovers` moves it. That covers coins that were unlocking or maturing, and more coins than one move holds (500). **"I'm still here"** moves every spendable coin to the plan's address again: the coins are new, so the heir's wait starts over, and coins outside the plan join it. All three are moves within the wallet: only the fee counts against the sending limit, and no wait applies.
4. **Plan notes** hold the plan's number, the heir's key and key index, the wait, and the owner's height when the plan was made. They are sealed with ChaCha20-Poly1305 (RustCrypto) under a key from the recovery seed: `HKDF-SHA-256(seed, "keystead/plan-note/v1/<network>")`, a random 96-bit nonce, and fixed associated data. A note is 79 bytes, inside the 80-byte data output.
   - **Source of truth:** the wallet's plans are exactly the notes it can open. Notes are kept in `wallet.db` (`plan_notes`) and found again by the scan in this wallet's own transactions. That is how restoring from the recovery phrase brings a plan back. Because only this seed can seal a note, an edit to the database can delete a plan but never add one, and signing re-derives every plan policy from its note before signing (`sign_policy_input` checks the lock).
   - The note shows only that the transaction carries 79 bytes of data. Its contents are private.
5. **Heir codes** (`rkstdheir1…` on regtest) carry one public key and its index on the heir's chain `m/44'/coin'/0'/4/i`.
   - The index is random, below 2^31. No counter is kept that a reset could lose, and two owners never share a key.
   - The code carries its index, so a plan naming this wallet's own heir code is recognised and refused.
6. **Claim codes** (`rkstdclaim1…`), for the heir's letter, carry the owner's plan public key, the heir's key index, the wait, and the height to start looking from. They are public information: they can't move coins, but whoever holds one can see the plan's balance.
   - The heir's wallet keeps its claim codes in the authenticated safety record (`safety.json`). A code edited into the database could otherwise show someone else's coins as money coming to this wallet.
   - **Adding one scans only for the plan's address,** starting a little before the plan's start, and checks every block against its header and filter commitment. Nothing already scanned is undone, so the protection against paying twice (ADR 0031) is never weakened. The claim is kept only if the whole range was read; a failed scan leaves nothing behind, so the code can be added again.
   - If the safety record is reset, the wallet forgets its claims and says so (`claims_lost`), so the heir knows to re-enter the codes from the letters.
7. **Heir's view:** an inheritance's coins are `CoinState::Waiting` until the wait passes. They count only in `Balance::waiting`, never in the total, and are never chosen. After the wait they are `Claimable`: still in no total and never chosen for a payment, because the owner can take them back until they are claimed. `prepare_claim` moves them to the heir's own address. The owner's stakes at the plan count in no total of the heir's either. Coins at an inheritance's address are tracked, so the wallet knows when they are spent, but they are never part of what the heir's wallet sent or received. A transaction touching only those coins shows in the heir's history as an inheritance (`HistoryEntry::inheritance`) and uses none of the heir's sending limit. When the owner pays the heir, with change back to the plan, the heir sees just the gift. A claim shows as money received. An inheritance's address is not one of the heir's own for working out incoming payments or payments to self. Its stakes, unlocking coins and rewards are not listed as the heir's. A dropped claim (which only moved the inheritance to the heir) never blocks other sends (ADR 0031). A staked inheritance coin unstakes back to the plan's address (consensus requires it, ADR 0050), so the heir waits again for it.
8. **Wait limits:** at least 90 days on mainnet and testnet, and always at least twice the unbonding delay (regtest: exactly twice, 40 blocks), so an owner who is alive gets to take back coins the heir unstakes. The reminder starts 30 days before the first coin becomes claimable (regtest: a third of the wait). Stakes are reported apart (`stakes_claimable_from`) and never keep the reminder on, since "I'm still here" can't restart them.
9. **Fees stay exact.** A transaction's size is worked out from the coins it actually spends. A policy input is 185 bytes. A transaction with any policy input is version 3, which adds 4 bytes, plus a version byte on each other input. A transaction over the 100 KB limit is refused before it is offered.

## Implementation

- **wallet-core:**
  - `inheritance.rs`: notes, codes and wait limits.
  - `hd.rs`: `KeyChain::Plan` (3) and `KeyChain::Heir` (4), and `plan_note_key`.
  - `safety.rs`: `claims` and `ended_plans`.
  - `wallet.rs`:
    - API: `heir_code`, `prepare_plan`, `prepare_plan_refresh`, `prepare_end_plan`, `plan_status`, `plan_leftovers`, `prepare_move_leftovers`, `add_claim`, `claims`, `claims_lost`, `prepare_claim`.
    - Scanning: notes are found by the scan, and plan and claim locks go in the address table (claims as rows with `chain = 5`).
    - Signing: policy inputs sign through `sign_policy_input` in version 3 transactions.
    - Routing: receive, change and stake output locks go to the plan's address while a plan is on.
    - Fees: exact sizing via `Inputs`.
  - Schema 4.
- **Tests:**
  - **wallet-core:** notes open only with their key and refuse every bit flip; codes round-trip and refuse typos, other networks, other kinds, invalid points and newer versions; minimum waits.
  - **node `tests/inheritance.rs`, against a real node:**
    - setting up a plan, with an exact fee;
    - a restored wallet finding the plan;
    - the heir's waiting view, history label and early refusal;
    - the reminder and "I'm still here" restarting the wait;
    - the heir's claim one block late, not early;
    - ending the plan, and a restore seeing it ended;
    - stakes and rewards going to the plan, ending refused while a stake is held, the heir's unstake refused before the wait, then staying at the plan and restarting the wait;
    - a dropped start never taking money;
    - a reset safety record asking for claim codes again;
    - exact fees on a mixed refresh.
  - **wallet-core unit tests:** only a confirmed start turns a plan on; an end in progress stops it; deleting an end note doesn't revive a plan; database edits can't redirect a plan's address or add a plan; with conflicting notes, the first one confirmed wins.

## Effect on existing data

The wallet database schema goes to 4: the old tables are dropped and the chain rescanned, as for any schema change. Nothing on chain changes.

## The app (F1c-b)

- **Settings → Inheritance** (test networks only, like family recovery, until audited). The app layer refuses every inheritance call on mainnet too, not only the screen.
  - **Owner:** the honest limits first. The wait runs per coin: only "I'm still here" restarts it for all the money; a payment restarts it only for the coins it uses. Stakes made before the plan stay outside it until unstaked.
  - Then the heir's code, and the wait. The choices are the minimum wait when it is under 6 months (3 months on testnet and mainnet, 40 blocks on regtest), then 6 months, 1 year (the default), 2 years and 5 years. Only a wait on that list is accepted.
  - Then a confirmation with the amount in large type, one sentence saying what happens, the fee, and a warning if the fee is more than a tenth of the amount. A plan being set up says so until it is in a block.
  - **Plan view:** what is covered and staked; when the heir could first claim, or that they can claim now; "I'm still here"; ending the plan; and the heir's letter. Money outside the plan is said in three parts: spendable (a refresh moves it in), maturing or unlocking (a refresh moves it in once spendable), and stakes made before the plan (unstake first). Coins at an ended plan's address are shown only as its leftovers. The confirmation of a refresh says the wait restarts for the money moved, and the letter says staked money keeps its own wait.
  - **Coverage:** KSTD is covered. Bitcoin, Litecoin and Dogecoin are not yet; Monero, Ethereum and others not at all.
- **Home** shows the "I'm still here" reminder when it is due, and says plainly that opening the app does not restart the wait. It is checked again each time the wallet scans a new block, so it appears once a sync catches up and on a wallet left open for weeks. A refresh waiting for a block doesn't bring it back, since the coins it spends no longer count; coins it couldn't move (over the 500-coin limit) keep it on.
- **Heir:**
  - "Show my heir code" (with a copy button) and "Add an inheritance" (from the letter's claim code). Adding one looks through the chain from the plan's start while holding the wallet; the screen says this can take several minutes.
  - Each inheritance shows what is waiting and when it could be claimed, and says that the owner can take it back until it is claimed. Then "Claim".
  - A wallet that forgot its inheritances says so.
- **Every move** (start, refresh, end, leftovers, claim) is built and signed in Rust and shown like a payment, with `SendPreview::inheritance` naming the move. It is confirmed only by `confirm_move(kind)` naming that same move, and `confirm_send` refuses it, so a confirmation never sends something other than what was shown. `cancel_send` drops it. The activity log says "An inheritance plan move was sent". Only amounts, public codes and file paths cross the IPC boundary.
- **The letter** is checked (network, name, confirmed plan) before the folder is asked for, then written by Rust into a folder the user picks, and never replaces an existing file. It is an inert page (a content-security policy that loads nothing) with the heir's name escaped, plain steps, and the claim code. It holds no recovery words, keys or address.
- **History** labels the owner's moves as "Inheritance: the owner moved it".
- **Tests:**
  - app-core, against a real node: refused waits and codes, set up, confirmation only as the move shown, pending, confirmed, receive address, letter contents, ending, and every call refused on mainnet.
  - wallet-core: money outside the plan said apart, and no reminder while the refresh waits for a block.
  - Letter escaping and no-overwrite.
  - Ten Vitest smoke tests: the three-step setup (with a refused code), going back sends nothing, the Home reminder and refresh, the reminder appearing after a later scan, "claim now", money a refresh can't move, ending and leftovers, hidden on mainnet, the heir's code (copied), add and claim, and the letter.

## The heir's unstake

- **wallet-core:** `ClaimStatus::unstakable` lists the owner's stakes in the plan whose wait is over, largest first: the ones `prepare_unstake` accepts. A stake whose unstake is pending isn't listed. Until it is in a block, the heir's unstake is recorded as the scan records it afterwards: an inheritance, with nothing sent or received and no fee. The owner's coins are never part of the heir's balance or sending limit, not even as pending change.
- **App:** under "Staked by the owner", the heir's screen says how many stakes can be unstaked and offers **Unstake**, one stake at a time. The confirmation says it stops the stake earning (ADR 0050's residual cost to a living owner), that the coins stay in the plan where the owner can still take them back, and that the heir's wait starts again. `prepare_claim_unstake(index)` builds it as a staking move. It is confirmed only by `confirm_move("unstake")`, and `confirm_staking` refuses it (and refuses `confirm_move("unstake")` for an ordinary stake or unstake). `cancel_staking` drops it. Refused on mainnet like every inheritance call.
- **Tests:** the node test checks `unstakable` before and after the wait and the pending record. app-core checks refusal before the wait, confirmation only by name, and the coins staying in the plan. A Vitest smoke test checks the button, going back (drops the staking move, not a payment), and confirming.

## Adding an inheritance without holding the wallet

- `add_claim` is three steps: `start_claim` checks the code (holding the wallet), `ClaimSearch::search` reads the chain without the wallet, and `finish_claim` (holding it again) reads the blocks the wallet scanned meanwhile and keeps what was found. In the app only the first and last hold the wallet, so the rest of the app carries on while an old plan is looked for.
- Every block is checked against its header and filter commitment as before. The search stops one block short of the wallet's tip, because whether stakers cancelled a block is known only once the next one exists. The finish reads the rest, and keeps the result only if the blocks read end at the wallet's own tip. If the wallet rolled back meanwhile, the search is refused, nothing is kept, and the code can be added again.
- **The search's last matching block is judged again at the finish (review).** The block on top of it, which said whether it was cancelled, may have been replaced while the search ran. The finish asks again once it has read the block now on top, and refuses if the answer changed. Otherwise the heir could keep coins from a cancelled block, or miss coins a sync had already passed.
- **A wallet still catching up is followed (review).** The app keeps searching without the wallet, up to 10 rounds, until it is within 10 blocks of the wallet's tip, so the finish has little left to read while it holds the wallet.
- What was found is written in one database transaction. If saving the claim to the safety record then fails, only the rows this search wrote are removed. The checks for an inheritance already added or for this wallet's own plan run again at the finish, so two searches for one code keep it once, and a search can't finish on another wallet.
- The search keeps only the unspent coins it found, and rebuilds the list it tests filters against only when that changes.
- **Tested:** blocks paying the plan while the search runs are found, a sync afterwards neither double-counts nor misses, a second search for the same code is refused, and a changed answer for the last block keeps nothing (the code can then be added again). A rollback in the middle of a search has no test of its own.

## Known limits

- **One recovery phrase on two devices**, each starting a plan at the same time, can make two plans with one number. The first to confirm is the plan; the other plan's coins aren't tracked until they are moved. Don't run one wallet on two devices.
- **The reset protection relied on the wallet database** (a flag in `wallet.db`). Closed by ADR 0052 for wallet files of format 2: the wallet file itself now promises a safety file. Format-1 wallets keep the old limit until restored.

## Not decided here

- Fresh addresses per plan payment (would need an xpub in the claim code).
