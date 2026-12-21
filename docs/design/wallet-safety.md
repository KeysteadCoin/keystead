# Wallet safety, recovery and everyday UX

Merged from the `WALLET_SAFETY.md` addendum on 2026-10-14. Decision: ADR 0013. Open questions: Open Decision #14 (and #13 for the two consensus pieces).

## Review notes (2026-10-14)

- **Settled since the merge (ADR 0016):** new wallets get **12** words (restore accepts 12 or 24), and the backup check stays **typed**; the multiple-choice check below is not adopted. ADR 0016 also fixes the default limits, the scheduled-send behaviour, the family-recovery format and where safety state is stored.
- **Differences from what is built (ADR 0005):**
  - New wallets use **24** words, not 12 (Open Decision #14).
  - The backup check has the user **type** three words. The multiple-choice check below is guessed 1 time in 27 and tests recognition, not recall; use more positions and choices, or keep typing.
- **Secrets crossing into the UI.** The recovery phrase already crosses the IPC boundary on the create, backup and restore screens (ADR 0005 exception). Printed recovery pieces and the Advanced key export are further exceptions, and each needs to be recorded the same way.
- **Where new state lives.** ADR 0005 keeps `wallet.db` free of secrets. Encrypted notes, scheduled-send intents, the daily total and the loosening timestamps belong in storage encrypted under the wallet key. The limit and timer state also needs tamper protection (authenticated, not just encrypted).
- **Family recovery (Part 3):**
  - Corrected below: re-splitting does **not** make old pieces useless. Any 2 old pieces still rebuild the same phrase; a new split only stops old and new pieces being mixed. The only real revocation is moving the funds to a new phrase.
  - Pieces made from BIP39 entropy, restored in Trezor tooling, show an empty wallet. Label them loudly.
  - A recovery request arrives from a new chat identity, because the old device is gone, so it looks exactly like phishing. Holders confirm out of band before sending a piece.
- **Inheritance (Part 4):** the "45 days" limit is an artifact of Bitcoin's 16-bit relative-lock encoding. A KSTD-native lock can count blocks in a `u32` (about 8,000 years), so KSTD would not need roll-forward dates. Adding any time lock is a format-freeze item (Open Decision #13).
- **KSTD signed messages (6.3):** KSTD has no script, so "BIP-322-style" means a domain-tagged message hash, e.g. `Tagged("KSTD/msg/v1", magic | lock | message)`, signed under the address's spend condition (a multisig address needs a threshold of signatures). A distinct tag rules out collision with transaction and vote signatures.
- **Home's two lines** must keep the existing rule that the headline is what can be spent now. The "in your wallet" line shows spendable money, with not-yet-spendable money shown separately inside it.
- **Daily limits need a price**, and none exists until the market does (Open Decision #14).
- **The prototype** applies safety-setting changes immediately (this doc says it must not), and it has a "Games" entry that no design doc covers.


## Status
| Part | Status |
|---|---|
| 1. First-run setup | CONFIRMED design |
| 2. Spending safety | CONFIRMED design, open questions at the end |
| 3. Family recovery | **PROPOSED — needs sign-off** (key handling) |
| 4. Inheritance plan | **PROPOSED — needs sign-off** (touches consensus script rules) |
| 5. Everyday UX (home, activity, notifications, settings, chat payments, taxes, empty/error states) | CONFIRMED design |
| 6. Payment messages and signed messages | CONFIRMED UX · the public KSTD message **needs consensus sign-off** |

The clickable prototype (`docs/design/wallet-prototype.dc.html`) shows all of this. **The prototype is a picture of the UX, not a spec.** Where this file and the prototype disagree, this file wins.

## Ground rules for everything in this file
- **Safety rules live in `wallet-core`, not the UI.** A mode changes only what's shown, never what's allowed (`engineering-rules.md`, Component boundaries). Limits and waits apply the same in Simple and Advanced.
- **Be honest about the limits.** These protections guard against pressure, mistakes, and someone getting onto this computer. **They do not protect against someone who has the recovery words**, because those words work in any other wallet. The UI must never imply otherwise.
- **Never roll our own crypto.** Use the audited crates listed in `engineering-rules.md` (Security). Where this file needs something new (Shamir sharing), it names a standard, and choosing the crate is an open question.
- Keys, seeds and recovery pieces never cross the Tauri IPC boundary into the UI. The UI asks `wallet-core` to do things; it never holds secrets. The only approved exception is showing and typing the recovery phrase on the create, backup and restore screens (ADR 0005, decision 14). Printed recovery pieces are approved (ADR 0025): Rust writes each page straight to a file the user chose, readable only by the user's own account, and only the file paths come back, so no piece crosses the boundary. Showing a piece on screen and the Advanced key export are **not yet approved** exceptions; where possible, Rust writes them straight to a file or printer too.

---

# Part 1 — First-run setup

Extends the project's "Seed backup (Simple mode)" rule (ADR 0013).

**Create path (4 steps):**
1. **Password.** At least 8 characters, typed twice. It encrypts the wallet on this computer (Argon2-derived key, per `engineering-rules.md`, Security). Explain it in plain words: the password protects this computer, and the recovery phrase brings money back anywhere.
2. **Recovery phrase.** 12 BIP39 words, shown in a numbered grid. Show a plain warning: never type these into a website or give them to anyone, "even someone who says they're from Keystead." The user ticks "I wrote all 12 words down on paper" before going on.
3. **Check the words.** The user picks the right word for 3 random positions from 3 choices each. Draw the wrong choices from the BIP39 list, and include words from other positions in the same phrase, which catches copying them in the wrong order. **The user can't receive funds until this passes** (ADR 0013).
4. **Preferences.** Simple or Advanced, light wallet or full node, display currency, text size. Everything can be changed later in Settings.

**Restore path (3 steps):** recovery words (12 or 24, checksum-verified, with each word autocompleted from the BIP39 list) → password → preferences.
- Restoring brings back every asset on the phrase (`multi-asset-wallet.md`).
- Monero asks for the wallet's creation date so it can choose a restore height and scan quickly.
- **Error messages:** wrong word count, a word that isn't on the BIP39 list (name which one), and a failed checksum ("One of the words is wrong or out of order"). Never say which word is wrong based on the checksum. It can't tell.

**After setup:** a "You're all set" screen recommends setting up family recovery (Part 3). A newly created wallet lands on the empty Home state (Part 5).

**Recovery phrase check-up:** the same word check, offered from Settings and by a yearly reminder. It never shows the words again; it only asks for them. A pass records the date. Store the date only, not which words were asked.

---

# Part 2 — Spending safety

Protects people who are being rushed or scammed, especially older users.

## Daily sending limit
- One limit across all coins, counted in the display currency. Options: $500 / $1,000 (default) / $5,000 / no limit.
- A send that would take the day's total over the limit is refused before review, with a plain message saying how much is left today and where to change the limit.
- **As built (ADR 0019): the limit covers any 24 hours, not the calendar day**, because a calendar day could be reset by changing the time zone or the clock. The running total is stored encrypted in `safety.json`, not the wallet database. A missing `safety.json` pauses sending for 24 hours; the encrypted wallet file promises one exists (ADR 0052), so deleting the database as well doesn't avoid the pause.
- **Price source for the fiat value:** the Keystead market's own pool prices for the assets it lists. Use the last known price when offline, and say "price from <time>". No external price oracle in `wallet-core`.

## 24-hour wait on large sends to new addresses
- Applies when **both** are true: the address has never been sent to before from this wallet, and the value is over the "counts as large" threshold. Until the market gives a price it is counted in KSTD: 50 / 100 (default, ADR 0086) / 250 / 500 / 1,000 KSTD, or off.
- **As built (ADR 0019): an address counts as already paid only after a confirmed payment to it that is at least 24 hours old**, so a scammer's "send a small test payment first" does not let the large one skip the wait.
- The review screen says so before confirming ("Safety wait: 24 hours… If someone is rushing you to send, that is a warning sign"), and the confirm button reads "Schedule send" instead of "Send".
- **Don't pre-sign.** Store the send intent (coin, amount, address, fee policy) encrypted. Sign only when the wait ends. A pre-signed transaction sitting on disk could be stolen and broadcast early.
- When the wait ends: notify the user. If the app is unlocked, show a final one-tap confirmation. If it's locked, ask at the next unlock. See open question 1.
- Cancel any time during the wait from Send, Activity, or the notification. Cancelling deletes the intent and restores the day's limit.

## Changing the settings
- **Making things stricter applies immediately. Making things looser takes 24 hours** and needs the password. This covers raising or removing the limit, turning off the wait, and raising the threshold. A notification fires when the change is requested and again when it takes effect. This stops a scammer on the phone from walking the user through "just turn off the limit."
- The prototype applies changes immediately. The real app must not.
- An older copy of the safety settings file put back on its own counts as a reset (sending paused for 24 hours), never as the settings it holds (pentest F-18): each save is numbered, and the number is pinned, authenticated, in the wallet database. Known limits: the pin catches the file put back alone, not the pin rolled back with it. Every pin ever written stays valid and lives in the same folder, so the settings **can be put back to any earlier pinned state** by restoring an earlier file together with its pin (or the whole wallet folder). And if the pin row is deleted, a file from before numbering existed is taken as it is. Neither is detected, since nothing outside the folder remembers; the history floor still limits what a rollback gains.

## Scam warnings (on by default)
- **Chat money requests** from someone who isn't a saved contact get a warning banner on the request card.
- **Address poisoning:** warn when a pasted address mostly matches a saved or recently used address at its ends (6 or more of its first 6 and last 6 characters, place by place, so the first 4 and last 4, or 3 and 4, always warn) but isn't the same address. This is a common attack.
- **First send to any new address:** keep the existing "check the first and last characters" warning (`ux-guide.md` §5).

## Limits of this design (say them in the docs, not hidden)
- Anyone with the recovery words can bypass all of this in another wallet.
- Malware that captures the password while the user is typing it can schedule sends. The 24-hour loosening delay and the notifications are the defense.
- The limit relies on prices, so a manipulated thin market could undercount value. Add a sanity cap: if the market price moves more than 50% in 24h, use the lower of the old and new values for limit checks.

---

# Part 3 — Family recovery (PROPOSED)

**Goal:** if the user loses their paper, people they trust can help them get back in, and no single person can take the money.

## How it works
- The wallet's secret is split into **3 pieces, any 2 of which rebuild it** (default). 3-of-5 is an option.
- Each piece goes to a trusted contact **over encrypted chat** (`messaging` crate, Phase 7). The contact's own Keystead app stores it encrypted at rest. Printing a piece on paper is offered as an alternative for people not on Keystead.
- **Recovery:** on a new install, the user picks "Recover with my people." Two contacts each send their piece over chat. The pieces are recombined **on the user's device only** and turned back into the user's recovery words, which the user is told to write down again.
- **Practice recovery:** contacts confirm their piece. Recombination happens only on the owner's device, which compares a hash against the stored wallet fingerprint and then discards the result. Nothing moves.

## The standard, and a problem to decide (open question 2)
Use **Shamir's Secret Sharing in the SLIP-39 format** (Trezor's published standard with test vectors). Don't invent a sharing scheme.

**Catch:** SLIP-39 normally treats the rebuilt secret as a BIP32 seed directly. Our users already have a **BIP39** phrase, and BIP39 derives its seed differently. Two ways to handle it:
- **(a) Recommended:** split the **BIP39 entropy** with SLIP-39. When the pieces are combined, Keystead turns the entropy back into the original 12 words. The user's phrase stays the same and keeps working in any BIP39 wallet. The drawback: the pieces are only meaningful to Keystead, or to a tool that knows to convert entropy back into words. Document this in the ADR and publish a small open-source recovery script so users aren't locked in.
- **(b)** Create new wallets as SLIP-39-native (Trezor-compatible). Pieces then work in Trezor tooling, but existing BIP39 users can't use family recovery without moving their funds to a new wallet.

## Honest limits (must appear in the UI)
- **Any 2 of your 3 people, acting together, can take everything, with no warning.** The UI says: "Choose people who wouldn't team up against you." Recommend people who don't know each other well.
- Shamir can't offer a notice period. A notice period would need an online service or on-chain time locks (Part 4).
- If a contact loses their phone and has no backup, their piece is gone. The app warns when fewer than 3 pieces are confirmed, and offers to re-split.
- **Re-splitting does not revoke old pieces.** Any 2 old pieces still rebuild the same recovery phrase; a new split only prevents old and new pieces being mixed. To shut a holder out for good, move the funds to a new recovery phrase and split that. The UI says this plainly.

## Security rules
- The pieces are as sensitive as the seed. They never leave `wallet-core` unencrypted, except inside the end-to-end-encrypted message to the contact.
- Never log pieces, and never show a piece in a notification preview.
- The contact's app shows "You're holding a recovery piece for <name>" and offers no way to use it except sending it back to that person on request, which the holder confirms.

---

# Part 4 — Inheritance plan (KSTD: built, ADR 0050 and 0051; test networks only until audited)

**Goal:** if the user's coins sit untouched for a long time, a chosen person (the "heir") can claim them, and no one can take them earlier.

## Mechanism: a time-locked backup key on chain
Coins are held at addresses with two spending paths:
- **The owner's key, any time.**
- **The heir's key, only after a waiting period** with no spending.

On Bitcoin this is the standard miniscript policy `or(pk(owner), and(pk(heir), older(N)))`. The heir's key comes from the heir's own wallet: they share a public key, never a secret.

## Data-grounded problem: relative time locks are short on a 60-second chain
- Bitcoin's relative lock (`older`/CSV) is capped at 65,535 blocks or 65,535 × 512 seconds.
  - **Block-based on Bitcoin (10-min blocks):** about 455 days.
  - **Block-based on KSTD (60-second blocks):** about **45 days**, which is too short for inheritance.
  - **Time-based (512-second units):** about **388 days** on any chain.
- So the prototype's "1 year / 2 years / 6 months" options **can't all be done with relative locks.** Options:
  - Use **time-based** relative locks, with a cap of about 1 year.
  - Or use **absolute locks** (CLTV, a fixed date). These have no length cap, but the wallet has to roll the date forward by re-spending before it arrives.
- **Recommendation:** absolute locks, rolled forward automatically. When the user opens the app within the last 30 days before the date, the app offers a one-tap "I'm still here", which re-spends to a fresh address with a new date. It costs one network fee per coin per period. **Correct the prototype text:** opening the app doesn't reset the timer by itself. The refresh transaction does.
- **KSTD (built, ADR 0050):** KSTD's own policies count the wait in blocks as a `u32` (about 8,000 years at 60 seconds), relative to when each coin was made. No absolute date and no roll-forward is needed: every spend by the owner makes new coins, which restarts the heir's wait by itself. A coin the owner never moves still needs an "I'm still here" re-spend before the wait runs out, which the app can offer the same way. The absolute-lock recommendation above stays for BTC, LTC and DOGE.

## What each chain supports
| Asset | Supported? | Notes |
|---|---|---|
| KSTD | **Yes (built, ADR 0050, 0051).** | Native two-branch policy: owner any time, heir after N blocks (`docs/spec/consensus.md` §3.6). Wallet support: ADR 0051. Staked coins are covered, but the heir waits twice for them (unstaking restarts the wait). |
| BTC | Yes (miniscript, CLTV/CSV) | Well-supported. Use an audited miniscript crate. |
| LTC | Yes (CLTV and CSV are active) | Same approach as BTC. |
| DOGE | **Verify before promising.** CLTV is active. Confirm CSV status on current Dogecoin Core. |
| XMR | **No.** Monero has no script time locks of this kind. | Covered by Part 3 recovery pieces only. |
| ETH / USDC | **Not in v1.** It would need a smart-contract wallet, which is a large extra surface to audit. | Covered by Part 3 only. |

The UI must show, per coin, which ones the plan covers. Never show one blanket "inheritance on" switch that implies all coins are covered.

## Other rules
- The heir gets a printable **inheritance letter**: plain-language steps, what Keystead is, and where to download it. **No words, keys, or pieces in the letter.**
- The heir's key has full control after the date. Tell the owner this plainly.
- Ship this last. It's the most complex part of this file and the least urgent.

---

# Part 5 — Everyday UX

## Home
- **Total split into two lines** with distinct markers:
  - "In your wallet $X · only your keys can move it"
  - "In the Keystead market and pools $Y · held by Keystead until you withdraw"
  
  This is the custody boundary from `multi-asset-wallet.md`, made visible. Never merge the two into one number without the split shown.
- The pools card opens Pools, which keeps Pools reachable from Simple mode.
- **Activity list** for the user's own history across all coins, the market, and pools. Filters: All / Received / Sent / Mining / Staking / Trades / Pools.
  - Each row shows: title, when, status in plain words, amount, and fiat value.
  - Tapping a row shows the plain-words Details view from `explorer.md`, with "Show in explorer" in Advanced only.
  - Scheduled sends appear with "Waiting 24 hours · can cancel".

## Sidebar
- **Simple:** Home, Send and receive, Earn, Mine, Trade, Chat, then Notifications (with an unread count) and Settings.
- **Advanced** adds Pools, Explorer, and the Predict and Games entries marked coming soon.
- The status line shows sync and connection state in plain words, colored for offline or stuck.

## Send review (all sends)
- Shows: the amount in large type, the fiat value, one sentence on exactly what will happen, recipient name and address, the network fee in coin and fiat, the total leaving the wallet, and when it arrives.
- Chain-specific notes: "USD Coin runs on Ethereum, so the fee is paid in a little ETH"; Monero unlocks after 10 blocks; KSTD is final at the next checkpoint.
- Password to approve, then a result screen: "Sent", or "Scheduled for tomorrow" with Cancel.
- **The approval itself comes from Rust, not the page** (pentest F-17): pressing Send opens a native dialog, written from the signed payment (amount, address, fee, total, any new-address or look-alike warning), and only its Send button sends. Message signing works the same way, showing the exact text. A script in the page can ask for a payment but never approve one.
- Refuse before review, with a reason, in these cases: offline, sync stuck, insufficient balance including the fee, not enough ETH for USDC gas, over the daily limit.

## Notifications
- **Generated locally by the wallet.** No push server in v1, so nobody else learns when the user gets paid.
- Types: money received, rewards (each one / daily summary / off), price alerts, chat (shows who wrote, never the text), security (always on: new device, password change, large or scheduled sends, safety-setting changes).
- **Keystead never sends a notification asking for the recovery phrase or password.** State this on the Notifications screen.

## Chat and money
- DMs have **Send money** and **Request** buttons.
- A payment request is a structured message (amount, coin, request ID) defined in the `messaging` protocol. It is not free text.
- "Review and pay" opens the **normal send review** with every Part 2 rule applied. **Never one-tap pay, never auto-pay.**
- Paid requests show "Paid ✓" on both sides. The payer's app posts a confirmation message that includes the transaction ID.
- Requests from people who aren't saved contacts get the scam warning (Part 2).

## Settings sections
- Security
- Family and recovery (Part 3/4)
- Spending safety (Part 2)
- Privacy and connection (light/full node, Tor, own node, crash reports off by default)
- Display (mode, theme, text size, high contrast, currency)
- Notifications
- Taxes and reports
- Your keys (Advanced only: per-chain exports from `multi-asset-wallet.md`, password-gated, shown once, never copied automatically)
- Updates (version, signature status, ask-first or automatic, signature always checked before install)

## Accessibility
- Text size is applied app-wide: Normal / Large / Larger. Buttons scale with text.
- High contrast darkens secondary text and strengthens borders in both themes.
- Both settings are offered during setup, not buried in Settings.

## Taxes and reports (one place)
- One screen with yearly totals:
  - mining income, staking income, pool fees earned
  - number of trades, realized gains and losses
  - network fees paid
- **Downloads:** "Tax report for <year> (CSV)" and "Full history (CSV)". Both are built **on this computer and never uploaded.** They cover self-custody, the market, and pools.
- Fiat value at the time of each event. **Historical price source is a data dependency** (open question 4): the market's own trade history covers listed pairs, but self-custody receipts from before an asset was listed need another source.
- Show "This is not tax advice; check the rules where you live." Don't claim compatibility with specific tax software until it has been tested.

## Empty and error states
- **New empty wallet:** "Your wallet is ready. It is empty for now." Three ways to start: receive, start mining, swap crypto you have. "Recovery phrase checked ✓" is visible.
- **Offline:** banner with the last-synced time. Sending, trading and staking changes are paused. "Your money is safe; it lives on the blockchain, not in this app."
- **Sync stuck:** banner showing the block height and how far behind. The app tries other nodes automatically. Sending is paused because the balance may be stale.
- **Empty filters and years:** say what's missing in plain words, never show a blank box.

---

# Part 6 — Payment messages and signed messages

Two separate features, both optional checkboxes:
- **A message attached to a payment** ("Rent for October").
- **A signature** proving a message came from the owner of an address.

## 6.1 Messages on a payment (Send)
"Add a message to this payment" checkbox, max 80 characters. The user picks who can read it:

| Mode | Where it lives | Available when |
|---|---|---|
| **Private: only they can read it** (default when available) | Sent over end-to-end encrypted chat (`messaging`), referencing the payment's transaction ID. **Nothing extra goes on any blockchain.** | The recipient is a saved contact who has a Keystead chat identity. |
| **Just a note for me** | Stored encrypted in this wallet's database only. Shown in Activity and in the tax export. | Always. |
| **Public: on the blockchain** (Advanced only) | Written into the transaction itself. Readable by anyone, forever. | KSTD (see consensus note), BTC, LTC, DOGE. Not XMR, ETH or USDC. |

**Rules**
- **No private delivery to strangers.** Delivering a private message to a bare address would need a public directory mapping addresses to chat identities. That would link chat identities to funds, which contradicts Open Decision #6. So private messages go only to contacts the user has already connected with. For anyone else the wallet offers "note for me", and in Advanced, public.
- **Public messages:** a hard 80-byte cap, and a red-flag warning: "Anyone can read this, forever. It can't be deleted or edited. Never put names, addresses, account numbers or anything private in a public message."
  - BTC, LTC and DOGE use a standard `OP_RETURN` output (80 bytes is the standard relay limit).
  - The UI shows the higher fee in the review.
- **KSTD public messages need a consensus rule** for a size-capped, unspendable data output (an `OP_RETURN` equivalent). **This is a consensus change, so it needs your sign-off**. Recommendations:
  - cap at 80 bytes
  - one per transaction
  - counted in the fee by size
  - never enters the UTXO set
  - pruneable by nodes
  
  If it isn't approved, KSTD offers only private and note modes.
- **Display safety:** received messages are untrusted input. Render them as plain text only, never as HTML or links (same rule as `explorer.md`). Strip control and bidirectional-override characters, which can be used to disguise text.
- **Scam warnings (Part 2)** also scan incoming payment messages. Example: a tiny payment with a message like "refund pending, call support" gets a warning label. This is the dust-plus-memo phishing pattern seen on other chains.
- Messages appear in the review screen, the Activity details, and the chat thread. The prototype shows the private message posted into the DM.

## 6.2 Signatures on payment messages
- "Sign it with my address so they know it's from me" checkbox. On by default for private and public modes; hidden for "note for me".
- The signature is made with the key of an address the payment spends from, over a domain-separated payload: chain ID, transaction ID, message text. Because the transaction ID is included, a signature can't be lifted onto a different payment.
  - Private mode: the signature travels in the chat message.
  - Public mode: it's left out (the transaction's own input signatures already prove who sent it, and the message sits in that same transaction).
- The recipient's wallet shows "Signed by <contact name> ✓", or "Signed by the owner of <address>" if the address isn't saved. If the check fails, it shows "Signature doesn't match", never a silent pass.
- **Monero:** there are no per-address input signatures to reuse. Use Monero's standard **payment proof** (`get_tx_proof` / `check_tx_proof`) instead. Present it the same way in the UI.

## 6.3 Sign and verify a message (Receive)
- "Sign or verify a message" opens two tabs:
  - **Sign with my address:** prove ownership of the selected receive address without moving money. Useful for an exchange, a buyer, or a dispute.
  - **Verify someone else:** paste the address, the message and the signature, then get a clear pass or fail. A pass names the address-book label if the address is saved.
- Use each chain's existing standard. **Don't invent formats:**

| Asset | Standard |
|---|---|
| BTC, LTC | BIP-322 (generic signed message). Also accept legacy `signmessage` signatures for verifying only. |
| DOGE | Dogecoin legacy signed message (`signmessage` / `verifymessage`) |
| ETH, USDC | EIP-191 `personal_sign` |
| XMR | Monero wallet `sign` / `verify` (spend-key signature) |
| KSTD | **Write into the spec:** BIP-322-style, with a Keystead domain tag so a KSTD signature can never be valid as a signature on any other chain. Test vectors required. |

- Show a warning on the Sign tab: "Only sign words you wrote yourself… A signature can't move money, but it can be used to claim you agreed to something."
- **Never sign anything that parses as a transaction** or as an EIP-712 typed-data approval through this tool. Refuse with a plain message. It's for human-readable text only.
- Signing happens in `wallet-core` (Rust). The UI sends the text and receives the signature; the key never leaves Rust.

## 6.4 Payment request with a note (Receive)
- "Ask for an amount and add a note" builds a standard payment link and QR:
  - KSTD: `keystead:<addr>?amount=…&message=…` (scheme to define in the spec)
  - BTC/LTC/DOGE: BIP-21 style
  - ETH/USDC: EIP-681
  - XMR: `monero:` URI with `tx_description`
- **The note travels in the link, not on the blockchain.** Say so in the UI.
- Optional "Let them reply to me in Keystead chat" checkbox adds the user's chat address to the link. Off by default. When on, explain that anyone holding the link can connect the chat name to that address (Open Decision #6).
- When the payer's wallet opens such a link, it pre-fills amount, address and note. **It still goes through the full review screen and all Part 2 safety rules.** A link can never skip review.

---

## Testing (in addition to `engineering-rules.md`, Testing)
- **Setup:** can't receive until the word check passes; a wrong order fails; restore rejects bad checksums and wrong counts; Monero restore height is respected.
- **Spending limits:** a property test over random sequences of sends, cancels, and day boundaries shows the daily total never exceeds the limit; cancelling restores it exactly.
- **24-hour wait:** no signed transaction exists on disk before the wait ends; cancel always prevents broadcast; restarting the app keeps the intent; the wait triggers only for new addresses over the threshold.
- **Loosening delay:** the change doesn't apply before 24h even across restarts or clock changes. Use a monotonic stored timestamp, and refuse if the system clock goes backwards.
- **Address poisoning:** the warning fires on a matching prefix and suffix, and not on the exact same address.
- **Family recovery:** SLIP-39 official test vectors pass; any 2 of 3 pieces rebuild the same 12 words; 1 piece reveals nothing; pieces from a new split cannot be combined with old ones (any 2 old pieces still rebuild the phrase); pieces never appear in logs. Add fuzz tests on piece parsing.
- **Inheritance:** on regtest, the heir can't spend before the lock and can after; the owner can always spend; a refresh moves funds and resets the lock. Test each supported chain separately.
- **Chat payments:** a request always opens the review screen; the safety rules apply; a malformed request message is rejected.
- **Tax export:** totals reconcile with the ledger and on-chain history (same as `multi-asset-wallet.md`).
- **Payment messages:**
  - Private messages never produce any on-chain data.
  - Public messages over 80 bytes are refused before signing.
  - Received messages with HTML, links, control or bidi-override characters render as inert plain text.
  - Fuzz the message parser.
- **Signatures:**
  - Official test vectors pass for BIP-322, EIP-191, Dogecoin and Monero message signing.
  - A KSTD signature fails verification on any other chain, and the reverse.
  - A payment-message signature moved to another transaction ID fails.
  - The signing tool refuses transaction-shaped and EIP-712 input.
- **Payment links:** every supported URI scheme round-trips; a link always lands on the review screen, never on a direct send.
- **UI smoke tests** for each Simple-mode flow above (`engineering-rules.md`, Testing).

## Open questions (ask before implementing)
1. **When a scheduled send's 24-hour wait ends:** send automatically if the app is unlocked, or always ask once more? Recommendation: ask once more. It's the strongest protection against scams, at the cost of one extra tap.
2. **Family recovery format:** (a) SLIP-39 over BIP39 entropy (recommended), or (b) SLIP-39-native wallets? Also, which audited SLIP-39 crate, or should we bind Trezor's reference implementation?
3. **Inheritance:**
   - ~~Does KSTD consensus include CLTV/CSV-equivalent opcodes?~~ Settled for KSTD: native policies with a `u32` block wait (ADR 0050).
   - For BTC/LTC/DOGE: absolute locks with auto-refresh (recommended), or time-based relative locks capped at about 1 year?
4. **Historical price data for tax reports** on assets before they were listed in the Keystead market: which source, and is it fetched by the user's app directly (privacy) or bundled?
5. **Default limit values:** settled: 1,000 KSTD a day and 100 KSTD "counts as large" (ADR 0016, lowered by ADR 0086), counted in KSTD until the market gives a price.
6. **KSTD public payment messages:** approve a consensus data output (80-byte cap, one per transaction, unspendable, pruneable)? Or launch with private and note-only messages and add it later? Recommendation: decide before the header and transaction format freeze (`service-nodes.md` Part 4; Open Decision #13). Adding a new output type after launch is harder.
7. **KSTD payment link scheme:** confirm `keystead:` as the URI scheme and register it with the OS installers.
