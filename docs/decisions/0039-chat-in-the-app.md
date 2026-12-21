# 0039 — Chat in the wallet app (phase 7, M3)

Date: 2026-10-17. Status: accepted (owner: "go with your recommendations, start the M3 plan"). Builds on ADR 0037 (the chat core) and ADR 0038 (relays, the sync engine, the backup on relays).

## Decisions

1. **The chat keys come from the wallet; the seed never leaves `wallet-core`.**
   - `Wallet::chat_keys` derives two keys by HKDF-SHA-256 over the seed, as the safety store's key is made, with the network named in each label:
     - `keystead/chat-store/v1/<network>`: 32 bytes, sealing the chat store;
     - `keystead/chat-backup/v1/<network>`: 64 bytes, what the chat backup's keys come from (`BackupKeys::from_seed`).
   - Both come back with the recovery words. Each network has its own chat identity.
   - Neither is ever shown or sent to the interface, and their debug output shows nothing.
2. **One chat store per wallet**, in `<network>/chat/<tag>/chat.db`. The tag is a hash of the store key.
   - A store left by another wallet, or another network, is never in the way, and nothing has to be deleted (`chat.db` refuses to replace a file, and deleting needs the owner's OK).
3. **Chat opens with the wallet and closes with it,** under one lifecycle lock that creating, restoring, unlocking and locking all take (so they never interleave).
   - A new wallet creates its chat store.
   - Unlocking, or restoring on a device that already has this wallet's chat, opens it, once nothing else in the unlock can fail. Unlocking again (a double click) keeps the open chat.
   - A restored wallet with no chat here waits for its chats to be brought back from relays, or started fresh (M3b).
   - Locking locks the wallet at once and closes chat once a round in progress ends (its keys go, and its file is free). Notices from a round that ran into a lock are dropped.
   - A round that panics (a bug reached by hostile input) stops chat with a plain message, rather than the app.
   - A chat store that can't be opened doesn't stop the wallet opening: the reason is shown on the Chat tab (another copy of the app has it open; a drive without links, such as FAT32 or exFAT).
4. **Chat has a lock of its own,** never held together with the wallet's. A chat round does network work, as the light sync does under the wallet's lock, so neither waits on the other.
5. **Chat syncs on a thread of its own** in the shell.
   - Each second it checks whether a round is due: every 30 seconds, or sooner when the engine says a message waits. A sent message goes on the next second.
   - The backup is saved on the first round after unlocking, after a change worth keeping (a new contact, an answer, our or a contact's name or relays), and at least weekly. A save that reached only some relays is finished on later rounds.
6. **Chat relays:**
   - A new chat starts with the nodes the user already named (ADR 0038, decision 1), up to 3.
   - In full-node mode there may be none, and the Chat tab asks for them.
   - On regtest, relays a contact names may be local (`Any`). On any other network they must be public (`PublicOnly`).
7. **Notifications** have a new kind, Chat, with its own setting (on by default; off, chat raises none, in the app or on the desktop). They say who wrote ("New message — From Sam"; several in a round: "3 new messages"), that someone connected, or that they answered. **Never what anyone wrote.** A name in a notification is one line, with `<`, `>` and `&` removed (some desktops read notification text as markup).
8. **What crosses to the interface:**
   - names (one line) and message text (line by line), cleaned for display as payment-link notes are: no hidden or direction-changing characters;
   - invite links (public keys and addresses only);
   - safety codes.
   - Never a key, any of our mailboxes' keys, or the seed. (An invite carries the address of its first message's mailbox: posting there is what it is for.)
   - An invite from someone already a contact names them, so the app can warn: "You already chat with Sam. Use this new code only if Sam sent it."

## M3a: the app's Rust side (built)

- `wallet-core`: `HdRoot::chat_keys`, `Wallet::chat_keys`, `ChatKeys`.
- `app-core` (`chat.rs`): `ChatSession` (the store, the sync engine with the TCP connector, the backup keys, when the next round and backup are due), and these methods on `AppCore`:
  - `chat_status`;
  - `chat_tick` (a round if due; returns notices);
  - `chat_set_name`, `chat_set_relays`;
  - `chat_contacts` (name, confirmed, waiting, pending, safety code), `chat_messages`;
  - `chat_send_text`, `chat_new_invite`, `chat_accept_invite`, `chat_cancel_pending`.
- The shell: those as Tauri commands, and the chat thread.
- **Tests:**
  - the chat keys come from the phrase, differ by network, and are neither the seed nor each other;
  - two wallets connect, chat both ways and see the same safety code through a relay node on this machine;
  - a message's notice names the sender, never the text;
  - chat closes on lock and comes back on unlock, with its history;
  - the backup is saved on the relay;
  - an invite from a contact is named;
  - chat says plainly what it needs (relays, a valid link, a restored wallet's chats);
  - each wallet has its own chat folder, and a wallet restored on the same device finds its own;
  - unlocking twice keeps chat; nothing is raised once locked;
  - one notice per contact per round, none with chat notices off, and a name made of line breaks and markup arriving as one plain line;
  - the app stays shareable between threads (the shell needs it).

### Independent review of M3a (fixed)

Nothing critical or high. Confirmed: the chat keys' derivation is separate from every other use of the seed and bound to the network; nothing returned to the interface holds a key, our mailboxes' keys or the seed, and no message text is logged; `session` and `chat` are never held together; notices carry names only.

Fixed:
- **(Medium)**
  - a failed unlock could leave chat open and syncing while the wallet looked locked: chat now opens last;
  - unlocking twice killed a working chat with "open elsewhere": an open chat is kept;
  - locking waited behind a chat round with the wallet still unlocked: the wallet now locks first;
  - notices from a round that ran into a lock appeared after it: the lifecycle lock and a generation number stop them;
  - a contact's name could put line breaks or markup into a desktop notification: names are one line, and markup characters are removed.
- **(Low)**
  - lifecycle calls could interleave: now under one lock;
  - the copy of the store key hashed for the folder name is wiped reliably;
  - storage errors no longer always blame FAT32;
  - a panic in a round no longer silently ends chat syncing;
  - one notice per contact per round, with names read once;
  - backups after answers and relay changes, and partial saves finished;
  - wording (the backup keys' source, what crosses to the interface);
  - tests for each.

## M3b: bringing chats back, and older copies (built)

**Bringing chats back** after a restore on another device (`chat_restore`), with the relays the user names (1 to 3):
- The newest backup is looked for (ADR 0038, M2d) with no lock held during the network work. The store is then built under the lifecycle lock, for the wallet still open.
- The relays' identities the search saw are pinned for the relays on the restored list, so the first round trusts what the restore did.
- Contacts come back needing a new invite each to talk again.
- Nothing found, or a relay that didn't answer, is said plainly. Once chat is set up it can't be brought back over itself.
- **Starting fresh** (`chat_start_fresh`) makes a new chat identity instead. The Chat tab offers both whenever the wallet is open and has no chat here (`ChatStatus::can_set_up`).

**Older copies put back** (ADR 0037's limit "an old copy of the store can be put back"):
- The chat store counts its openings, and the wallet keeps a copy of the count in its encrypted safety file (`chat_generation`), outside the chat file.
- Opening an existing store whose count is behind the wallet's copy is refused: it is an older copy, and using it would make Olm reuse message keys. The app says so plainly.
- The refused file is set aside (renamed `chat.db.older-<time>`, with its logs, never deleted), so chats can be brought back from relays or started fresh in its place.
- Otherwise the count goes up, and the wallet's copy follows. It goes up again when the wallet is locked or the app closes, so a copy taken while chat was open is behind once chat closes.
- A store the app has just made (new, brought back, or fresh) starts above the wallet's copy, and the copy follows it.
- A safety file that can't be read stops chat opening (it never skips the check).
- **This guards against accidents** (a file backup or sync tool putting back an older `chat.db`), not against someone with write access to the data folder. What it doesn't catch is under Known limits.

**Tests:**
- the open count rises and stays with the file;
- an older copy put back is refused, set aside and explained, after which chat starts fresh, can't be started twice, and opens normally afterwards;
- a wallet restored on another device brings its chats back from its relay: name, relays and contacts (needing new invites), after a relay holding nothing is reported plainly. It can't be brought back over itself, and badly named relays are refused before anything is looked for;
- a copy taken while chat was open, put back after locking, is refused;
- a store started fresh starts above the wallet's count;
- a chat file held by another copy of the app offers nothing to set up (it isn't missing);
- setting aside never replaces a file set aside before, and takes its logs along.

### Independent review of M3b (fixed)

Nothing critical. Confirmed: no key or seed crosses to the interface; nothing is deleted; the restore does its network work with no lock held.

Fixed:
- **(High)** a copy taken while chat was open was accepted, since the count rose only on opening: it now rises on lock and on closing the app too.
- **(Medium)**
  - a failed write of the wallet's copy could later refuse a good store: a new store now starts above the wallet's copy;
  - a restore that finished after the wallet was switched could install chat for the wrong wallet: it is checked against the wallet still open;
  - this ADR claimed more than the guard does: now worded as protection against accidents, with its gaps listed.
- **(Low)** setting aside twice in a second could replace the first file; `can_set_up` was offered when the file existed but was held; an unreadable safety file skipped the check; the relay address policy was duplicated; the counter's name clashed with the notice counter (now `chat_epoch`); "already exists" now reads plainly; tests for each.

## M3c: the Chat tab (built)

Owner: "go with your recommendations" on the M3c plan (asking for money and unread counts in; the automatic "paid" message deferred).

**Rust side:**
- **Unread counts.** Each contact has a read mark: the row number of the last message looked at, kept in the store's `meta` table as `read/<contact>` (in the clear, like the message rows themselves; no schema change). Sending a message marks the conversation read. `Chat::mark_read`, `Contact::unread`.
- **Asking for money** (`chat_request_payment`): a payment request in KSTD, paid to this wallet's receive address. The address is taken in Rust, never from the interface, and, like the Receive screen, only once the recovery phrase is confirmed. The note is at most 80 characters.
- **Paying a request:** a request is marked `payable` only when it is from them, in KSTD, to an address valid on this network, for an amount above zero. Pay only fills the Send form, as a payment link does: the payment still goes through the review and every safety rule (first-send warning, limits, waits).
- **Invites as QR codes** (`ChatInvite::qr`), and a scanner for them (`scan_chat_invite`), which returns the link only if it reads as an invite. The payment scanner turns invites away, and the chat scanner turns away anything else, without repeating what the code says.

**The Chat tab:**

| Flow | Steps from home |
|---|---|
| Write to someone | Chat → the person → write and Send |
| Invite someone | Chat → Add someone → Make an invite (QR code, or copy) |
| Use an invite | Chat → Add someone → paste and Connect, or scan |
| Pay a request | Chat → the person → Pay (then the send review) |
| Ask for money | Chat → the person → Ask for money |

- Setting up: when this wallet has no chat here, the tab offers to bring chats back from relays or to start fresh. Starting fresh asks once more, saying what it means. Chat with no relays asks for them; a chat with no name asks for one.
- An invite from someone already a contact is named after it is used: "You already chat with Sam. Use this new invite only if Sam sent it", with Cancel it (`chat_cancel_pending`).
- Each person shows "Waiting for them", "Needs a new invite" (brought back from a backup) or how many messages are new. The tab shows the total ("Chat (2 new)").
- Safety code, behind "Check safety code", with what to do with it.
- Amounts show with their fiat value (`Money`), as everywhere else.
- **Settings:** chat name and relays (Chat), and chat notifications on or off (Notifications). A chat notification opens the Chat tab.
- The screens ask Rust every 3 seconds, one call at a time, so calls never pile up behind a slow chat round.

**Tests:**
- Rust: unread counts clear on reading and on answering, and our own messages are never unread; a request for money goes to our own address, is refused before the recovery phrase is confirmed, for zero, or with an overlong note, arrives payable, and is never payable to its sender; the invite's QR code reads back through the chat scanner and is turned away by the payment scanner (and an address by the chat scanner).
- Interface (Vitest, against a fake of the Rust side), one per flow: connecting with a pasted invite and writing (three steps each), the safety code; making an invite; scanning one; the warning for an invite from an existing contact; paying a request through the send review, with the tab's unread count; a request that can't be paid; asking for money; bringing chats back (nothing found, then found); starting fresh only after confirming, then choosing a name; choosing relays; a chat notification opening the tab, switching chat notifications off, and changing relays in Settings.

### Independent review of M3c (fixed)

Nothing critical or high. Confirmed: nothing new crossing to the interface holds a key; Pay only fills the Send form, whose review and safety rules are unchanged; our own requests always carry our own address, taken in Rust, and only once the recovery phrase is confirmed; contacts' words are shown as text only; both scanners take turns and never repeat what a code says.

Fixed:
- **(Medium)**
  - a contact's "paid" message looked like proof of payment: it now reads "Sam says they paid… Check History to see whether it has arrived", and a transaction ID shows only if it looks like one;
  - chat calls waiting for chat's lock during a round sat on the async workers other commands need: they now run on the blocking pool.
- **(Low)**
  - a request's amount showed whatever words a contact put there: only an amount that reads as one is shown, written our way, otherwise "the amount can't be read";
  - one damaged read mark broke the whole contact list: it now counts that conversation as unread;
  - unbroken long names and amounts could overflow: they wrap;
  - the Send form called a chat request "a payment link": it now names it ("Filled in from Sam's request in chat");
  - a request could in theory take one wallet's address through another's chat across a lock or switch: it now holds the lifecycle lock;
  - tests: what is payable (another network, another coin, lower-case coin, unreadable or zero amount, our own), what is shown for odd amounts and transaction IDs, requests marking a conversation read, a damaged mark.

## Which chat a restore brings back (built)

Owner: "go with your recommendations, commit M3c then fix the backup identity". This resolves the M3c open question: after Start fresh, the old chat's backup could come back. The backup's keys and its mailbox on each relay come from the recovery seed, so every chat identity of one wallet saves to the same place, and the newest backup by counter (the clock) won.

- **Each chat identity of a wallet has a number** (Chat::identity_number, kept in the store's meta table): 1 for the first (and for stores and backups made before numbering), higher for one started fresh.
- **The backup (version 2) names its identity's number and Ed25519 key.** A restore takes the highest number, then the highest counter (FoundBackup::rank). A restore checks that the key named is the one inside, and refuses the backup otherwise. Version 1 backups still restore, as number 1. The chunk format and the keys are unchanged.
- **Starting fresh** (chat_start_fresh(relays)) first looks on the relays named, or else on the nodes the user named, with no lock held. Every relay searched must be read, or it doesn't start fresh, and it says why. The new chat's number is one above the highest it finds, and at least 2, so it outranks the first chat even when no relay is known to search. The new chat uses the relays named and pins the identities the search saw. Its first backup goes out on the first round, and replaces the old chat's backup on those relays.
- **Saving never removes another chat's backup.** A relay holding a backup with a higher number than ours, or the same number but another key, keeps it and gets nothing of ours. That relay counts as done for this backup, so it isn't fetched again every round. The device says so, and the Chat tab offers **Keep using this chat** (asking once more). That numbers this chat above the other (Chat::outrank, chat_keep_this_chat), so its next backup replaces the other's and a restore brings it back. Nothing changes without the user's choice.
- **A restore that also saw another chat's backup says so:** "Your relays also hold a backup of another chat of this wallet, one replaced by starting fresh. The latest one was brought back."
- **Parsing:** a backup is found (and ranked) only if estore would read it the same way: version 1, or version 2 with a number and a key. An unknown version, or one without a number, can't outrank one that restores.
- The Chat tab's Start fresh uses the relays typed above it, if any, and says what happens to the old backup there.

### Independent review of the identity numbering (fixed)

Nothing critical or high. Confirmed: a relay can only replay or withhold sealed backups, and numbering leaves it less sway over which chat comes back than before; lock discipline holds (search with no lock, then lifecycle, chat_epoch and the session checked again, the open-count floor kept, number, relays and pins set before the session is reachable); nothing new crosses to the interface or is logged.

Fixed:
- **(Medium)**
  - a fresh start whose search failed silently took 2, possibly below an existing chat: it now refuses unless every relay searched was read;
  - a device outranked by another chat had no way back, and refetched the relay every round: refused relays count as done for that backup, and Keep using this chat outranks the other on the user's say;
  - two chats numbered alike replaced each other's backups: a backup of the same number with another key is now left alone, and the device says so.
- **(Low)** a backup estore would refuse (unknown version, no number) could outrank one it would take: both now read backups the same way.
- Tests for each: a fresh start with a relay down; keeping the old chat (outranking, then restored); two chats numbered alike; refused backups never found.

**Tests:**
- messaging: a fresh chat's backup wins over the old one's even with a far later counter; restored, it keeps its number and key, also after reopening; a backup naming another key than it holds, or version 2 without a number, is refused; a version 1 backup is found and restores as number 1.
- chat-sync: across two relays, the old chat's later save leaves the newer chat's backup alone, and says so. A restore from both takes the fresh chat despite the old one's higher counter, and reports the other; a restore from the fresh chat's relay alone reports nothing. The fresh chat's next save replaces the old one's backup elsewhere.
- app-core: end to end with two relays: start fresh refuses a badly named relay, numbers itself 2 after finding the old backup, and uses the relay named. The old device's later save is refused there and says so. A third device brings back the fresh chat and mentions the other.
- Vitest: starting fresh passes the relays typed.

## The automatic "paid" message (built)

Owner: "go with your recommendations, start the automatic paid message".

- **Pay remembers which request it pays.** Each message carries its ID (`ChatMessage::id`, hex). Pay hands the contact and that ID to the Send form along with the address and amount.
- **Once the payment is sent, they are told** (`chat_tell_paid`). This happens only if the payment went to the address they asked to be paid at. Rust checks the payment against their request first, in this wallet's own records:
  - the request is theirs (incoming), in KSTD, for an amount above zero;
  - the transaction is a payment sent from this computer (not to ourselves), to that address, for at least the amount asked.
  Then it sends `Body::Paid` with the request's ID and the transaction ID. Each request is answered once, and one payment answers one request; a second try is refused.
- **Request IDs are theirs to choose,** so one counts only for the first request from them that carries it. A later request reusing it is never shown as answered, can't be paid from chat, and can't be answered ("repeats an earlier one").
- **The transaction ID tells them nothing new:** as the one paid, they can find the transaction anyway (and through it our inputs and change).
- **What the user sees:**
  - The review says "Once it is sent, Sam is told in chat that you paid, with the transaction."
  - The Sent screen says Sam was told, or why not ("That payment doesn't match their request…").
  - In chat, an answered request shows "You told Sam you paid this. History shows whether it went through." in place of Pay.
  - Sam still sees it as their word ("Alex says they paid… Check History").
- **Changing the address, or lowering the amount,** on the Send form turns the message off, and the review says nothing of it. So does reviewing a scheduled payment instead, which may be for something else.

**Tests:**
- Rust: less than asked, an unknown transaction, an odd or unknown message ID, and someone's own request are all refused. The right payment tells them once (a second try is refused). Pay goes away, our "paid" message carries the transaction, and theirs shows it.
- Vitest: the review and the Sent screen say Sam is told, and the request shows paid back in chat. A changed address, or a lower amount, sends without telling them.

### Independent review of the paid message (fixed)

Nothing critical or high. Confirmed: a contact can't make the wallet vouch for someone else's transaction, a smaller payment, a payment to ourselves or another coin; the amount compared is what the one recipient got; no lock is held across another (session and chat never together); nothing sensitive is logged or crosses to the interface.

Fixed:
- **(Medium)**
  - a contact reusing a paid request's ID made a new request show as paid: answers now count for the first request with an ID only, and reused ones can't be paid or answered;
  - "You paid this" outlived a payment the network dropped: it now says we told them, and that History says whether it went through;
  - the review promised to tell them when the amount was lowered: it now checks the amount too (in base units), and compares addresses ignoring case;
  - tests: enough but to someone else, a payment to ourselves, a second request claiming the same payment, a request reusing an ID, a lowered amount.
- **(Low)** one payment could answer several requests: refused; a scheduled payment reviewed while paying from chat could answer the request: chat is dropped then; the Send form now keys on contact and message; the scan for the request is bounded at 1,000 messages (about 16 MB at most); comments.

## Still to come

- Nothing planned for M3.

## Known limits

- **No auto-lock.** The app has none, so chat stays open as long as the wallet does.
- **A chat round holds chat's lock,** so a screen asking for messages during a slow round (relays time out after 5 to 15 seconds) waits for it, and so does closing chat on lock (the wallet itself locks at once).
- **The display cleaning of names and text** (shared with payment-link notes) limits stacked combining marks only in the common blocks, and lets some invisible fillers through, so a name can look blank or be padded. No explicit direction trick survives. Tightening it is separate work.
- **One copy of the app per data folder.** A second gets "chat is open elsewhere".
- **Which chat comes back is decided by identity number, then counter.** A fresh start numbers itself above what it can find on the relays it searches:
  - A fresh start sees only the relays named (or the nodes named). If the chat it replaces lived only on other relays, the new one may number alike or lower. A restore naming both sets then brings back the higher-numbered one and says another was there. Keep using this chat, on the device the user wants, settles it.
  - Two devices running different chats of one wallet each leave the other's backup alone where it outranks or rivals theirs, and say so, until the user keeps one. Where only one of them saves, a restore naming only those relays brings that one back.
  - The number and key sit inside the sealed backup: only someone with the recovery words can set them, and anyone with them can already replace the backup.
- **"Told them you paid" is what our side records,** not that the payment went through: a payment the network drops still shows it (History says otherwise), and Pay doesn't come back. Pay them again from Send.
- **A request older than the last 1,000 messages** can't be answered from chat.
- **The paid message is only for a payment sent straight away.** A request paid with a payment that must first wait 24 hours (large, to a new address) isn't linked to it: tell them in chat once it goes. Nor is a payment the wallet doesn't know it made (a restored wallet's history has no recipients), and the check takes their requested amount as written in KSTD.
- **Read marks** are in the clear (like the message rows): they show how far each conversation has been read, and, right after sending, that the last message was ours.
- **Marking read** marks everything stored when the call arrives, which can include a message that arrived a moment before it was drawn (it appears within 3 seconds, the thread being open).
- **A request uses the wallet's current receive address,** the one the Receive screen shows, until it is paid: people asked for money before it is paid see the same address.
- **Asking for money** is a form behind a button: the person, Ask for money, then fill and send.
- **What the older-copy guard misses:**
  - both `chat.db` and `safety.json` put back together, or `safety.json` deleted (then there is nothing to check against);
  - a deliberate edit of the count in `chat.db` (it is in the sealed store's plain metadata);
  - a copy taken while chat was open, followed by a crash or power loss before the count rose on close.
- **A file set aside still holds the old chat secrets** (sealed with the chat store key). It is never deleted without the owner, so it stays until they remove it.
