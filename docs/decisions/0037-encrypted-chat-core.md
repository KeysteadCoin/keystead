# 0037 — Encrypted chat: the core (phase 7, M1)

Date: 2026-10-16. Status: accepted (owner: "so do recommended for these your questions", then "go with your recommendations, start M1"). Settles **Open Decision #6** (the chat identity).

> **Changed by ADR 0038 (M2b):** mailboxes now have keys only their owner holds, and the invite, hello and welcome carry mailbox addresses (and home relays) instead of a shared secret and seed. Messages sent before a welcome wait for it in an outbox. Copies are recognised before decrypting. The stamp moved to `keystead-wire`.
>
> **Changed by ADR 0086 items 12 and 13 (built 2026-10-25, see ADR 0038):** a mailbox has a key of its own on each relay, derived with that relay's salt, so every message naming a mailbox (invite version 3, hello, welcome, relays change, again) carries its address on each home relay. Older wallets' single-address forms are still read, and answered in kind, until the public testnet starts.

## Decisions

1. **Library: vodozemac** (Matrix's Rust implementation of Olm).
   - It was audited by Least Authority in 2022, it is used in production by Element, and it is Apache-2.0, which is compatible with our MIT licence.
   - libsignal was not chosen because it is AGPL-licensed.
   - OpenMLS was not chosen because it is less proven for one-to-one chat.
   - Olm **version 1** is used, the standard one in production. vodozemac keeps version 2 behind an experimental feature, which we don't enable. Version 1 truncates each message's MAC to 8 bytes, as all deployed Olm does.
2. **Identity (Open Decision #6): a dedicated chat identity, never used on-chain,** so a chat contact can't be linked to the user's funds.
   - vodozemac only creates identity keys at random. Deriving them ourselves would mean writing our own crypto, so it is not done.
   - Instead, the identity and the contact list are **backed up**, sealed under keys derived from the wallet's 64-byte BIP39 seed (`HKDF`, tags `KSTD/chat-backup/v1/container` and `.../identity`; never from a password, since HKDF is not a password hash). The identity uses vodozemac's own dehydrated-device format (MSC3814), with its one-time keys removed first.
   - Restoring from the recovery words brings the identity back, so contacts still recognise the user. Where the backup is kept is M2's job (relays).
3. **Contacts come only from invites; there is no directory.**
   - An invite is a QR code or a `keystead:chat?i=…` link holding:
     - the inviter's two identity keys;
     - a one-time key;
     - a random 32-byte secret;
     - an expiry;
     - an Ed25519 signature over all of the above.
   - **An invite works once, and only until it expires** (one day by default).
   - A first message is accepted **only** for one of our own invites that is open, unused and unexpired. Old one-time keys (for example from a backup) and replayed first messages therefore start nothing.
   - Whoever answers first gets in. Anyone who sees an invite could use it, so the app shows a **safety code** (12 groups of 5 digits from both signing keys, the same on both sides) for people to compare.
4. **A mailbox per session and direction.**
   - The first message goes to a mailbox named by the invite's secret.
   - It carries (encrypted) a fresh random seed, and the session's two mailboxes come from that seed, under different HKDF labels from the invite's mailbox. Only the two people know them, so someone who only saw the invite can neither watch nor post to the conversation. A seed can never name an invite's mailbox, and a seed whose mailboxes are already in use is refused.
   - Relays see only random-looking IDs for each conversation. **That alone doesn't stop them linking one person's conversations** (pentest 2026-10, F-26): a person's home relays see one connection fetch all their mailboxes, and every first message (to an invite, a group member, or an "again") carries the sender's identity key in the clear, as Olm's first messages do. See Known limits.
5. **Spam:** a proof-of-work stamp over the mailbox and the envelope (relays choose the difficulty; M2). Strangers can't open a session at all.

## What was built (`crates/messaging`)

**Storage:** SQLite, with every secret sealed by ChaCha20-Poly1305 under a key derived from the store key: the identity, sessions, invites, contacts' keys and mailboxes, names, and messages (with their direction and times).
- Each sealed value has a fresh random nonce, with the record's identity as associated data. A message's associated data names its contact (by the index of their identity key) and the message, so a stored message can't be moved to another conversation or turned around.
- Records are found by a **blind index**: HMAC-SHA256, under a second derived key, of the public key, mailbox or message ID. The file shows no public key, one-time key or mailbox.
- **One store, one writer.** The file is opened with an exclusive lock, so a second window or program gets "chat is open elsewhere". Two writers could each advance a session, and saving a stale copy would make Olm reuse a message key.
- **Every operation is one transaction.** A session advanced by a message is saved together with that message.
- **An identity is never replaced.** `create` and `restore` refuse if anything exists at the path. `open` never creates a file, and reports storage errors as such, never as "no identity".
- **A new store is built beside its path,** under a name no other attempt uses (`<path>.new.<random>`), and put in place only once complete. `restore` checks the whole backup first. A failed attempt leaves nothing behind and can be retried.
- **Nothing at the path is ever replaced:**
  - the store is put in place with a hard link, which, unlike a rename, never replaces an existing file;
  - a store or a stray log (`-wal`, `-journal`) already at the path is refused;
  - the only file ever removed is the attempt's own draft: when it fails, or its second name once the store is in place. Nothing else beside the path is touched;
  - the switch back to a single-file journal is checked before the store is put in place;
  - on Unix the directory is flushed after the link, so the move survives a crash.
- **Drives without hard links** (FAT32, exFAT, some network drives) are refused with an error. The wallet's data folder is on the system drive, so this is not expected to matter.
- **If the store can't be opened once in place** (it is complete), the error is reported, and a retry reports "already exists": the app should then open it.
- Freed pages are overwritten (`secure_delete`), and the write-ahead log is folded back on open and close, so old sessions and used keys don't linger.
- vodozemac's own pickle encryption derives its IV from the key, so it isn't used. The pickles are serialised and sealed by us.
- The store key comes from the wallet (wired in M3), so chat locks with the wallet.

**Messages** (strict binary encoding, capped before allocating, UTF-8 checked):
- **Hello:** the first message of a session. It carries:
  - the sender's signing key, signed together with their session key;
  - the name they give themselves (untrusted);
  - the signing key they were given as the inviter's. The inviter refuses the hello if it isn't theirs, so an invite someone re-signed with their own key leads nowhere;
  - the seed of the session's mailboxes.
- **Welcome:** the inviter's automatic answer to a hello, with their name. Receiving it confirms the contact. It is accepted once per session, and only on a session we made, so it can't be used to rename someone later. It is not kept in the history.
- **Text:** at most 4,000 characters.
- **Payment request:** coin, amount, address and an 80-character note. On the receiving side it only ever opens the normal send review.
- **Paid:** the request ID and the transaction ID.

Every message has a random ID, and copies are dropped. Text is returned as written. The app cleans it for display, as it does payment-link notes (M3). Debug output of messages shows only their type, never their content.

**Several sessions per contact**, as Matrix clients keep. Two people can end up with more than one session:
- their invites crossed (each scanned the other's code);
- one sent a new invite while the old session still works (after a restore, or because someone handed over an old invite).

All sessions are kept, each with its own mailboxes, and all are polled, so a message is always read with the session it was sent on and nothing in flight is lost. Sending uses the session that most recently read a message from them, so a new session takes over only once it has worked; a new invite that leads nowhere changes nothing.
- **About 4 per contact.** Beyond that, the least recently used session that has worked is dropped, but only once it has been idle for a day, so one the other side may still be sending on survives a burst of reconnects. Hard limit 8. A new session and a pending one (not yet answered) are never dropped this way.
- **At most 2 pending per contact.** A third is refused ("two earlier codes for this person are still waiting for an answer; cancel them to use a new one"), rather than pushing out one whose answer may be on its way. Nothing drops pending sessions by time. The user can set them aside with `cancel_pending`: a cancelled session is no longer counted or sent on, but is still read, in case its answer was on its way (the other side may already be sending on it). It is dropped only once another session with that contact works and it has been idle for a day. `Contact::pending` tells the app how many are waiting.
- **Before any session has worked, a message goes on every pending one** (one envelope each), since we can't yet tell which code was real. The other side keeps one copy. Envelopes on a forged session can be read by nobody.
- **Each session records the signing key its invite or hello named.** While a contact is unconfirmed, sessions may name different keys (one of them from a forged invite). The first session that works decides: only the real holder of the identity key can answer on a session, and they refuse a hello that names someone else's signing key. The contact is then confirmed with that key, and sessions for any other key are dropped.
- **A mailbox is never shared** by two sessions, in either direction, nor with an invite.

**The API:**
- `Chat::create`, `open`, `restore` and `backup`;
- `name` and `set_name`, the name we give ourselves (sent in hellos and welcomes, and kept in the backup);
- `new_invite` (at most 50 open at once), `accept_invite` (accepting the same invite again returns the same first message while its session exists) and `prune`;
- `send` and `receive`, which turn messages into sealed envelopes and back (`send` returns one envelope per session it used: normally one);
- `cancel_pending`, which drops the unanswered codes of a contact;
- `inboxes`, the mailboxes to fetch from: sessions first, then invites, and the app should fetch in that order (so messages on their way are read before a first message adds a session);
- `contacts` and `messages`.

There is no networking and no UI in this crate.

**Hardening:**
- **A forged first message can't burn an invite.** It is decrypted with a copy of the identity, and the real one-time key is used up only after the hello checks out.
- **Accepting an invite twice** (a QR code scanned twice) returns the same first message, so the two sides never end up on different sessions.
- **Contacts are confirmed.** A contact we added by accepting their invite is unconfirmed until their welcome (or any message) arrives. Until then its signing key is unproven and gives way, with its sessions, to another invite for the same identity key. Once confirmed, a different signing key for that identity key is refused with "identity changed" on both sides, a separate error so the app can warn.
- **Expired invites are pruned**, together with their one-time keys (vodozemac's `low-level-api` feature, used only for `remove_one_time_key`).
- **The stamp** refuses a difficulty above 24 bits instead of running it, since relays are untrusted.
- Secrets are serialised into buffers reserved up front and wiped after. `Invite`'s secret is wiped on drop and left out of its debug output, and the hello's mailbox seed is wiped once used.
- An envelope's body is capped at 20 KiB (the largest message is about 16 KB).

**Tests:**
- connecting (hello, then welcome), then messages both ways, payment requests and "paid" confirmations, and the largest message end to end;
- messages sent before the inviter has read the hello;
- crossed invites, two invites from the same person with the hellos read in reverse order, a new invite with a message in flight, and switching to a new session once it works;
- first messages that decrypt but are wrong (not a hello, a bad signature, a hello for another identity), a normal message to an invite's mailbox, and a mailbox seed chosen to collide;
- an invite re-signed by someone else, and "identity changed" on both sides;
- an existing store never replaced, opened in one place at a time, and a failed restore leaving nothing behind;
- stored messages, sessions and names that can't be moved between contacts or turned around;
- pruning (including after reopening, and with a damaged row), and the 50-invite cap;
- no key, mailbox or text readable in the file or its log, while open and after closing;
- messages out of order, and a missed one;
- copies, tampered envelopes, unknown mailboxes;
- expiry: before acceptance and before delivery;
- an invite used once only (a second answer refused);
- one's own invite refused;
- the store unreadable without its key (no plaintext on disk), and surviving reopening;
- backup and restore: same identity, contacts back as "needs reconnect", an invite open at backup time refused afterwards, reconnecting through a new invite recognised as the same contact;
- oversize messages and names refused before sending;
- property tests for message encoding;
- the sealing and key-separation unit tests;
- the stamp.

**Fuzz targets:**
- `chat_decode`: envelopes, payloads, invites and invite links.
- `chat_receive`: a live store with an open invite, a real contact and a hostile contact. Inputs go in as raw envelopes, as message content encrypted on the hostile contact's real session (reaching payload decoding and storage), and as first messages to the open invite (reaching the hello checks). After each one, the real conversation must still work. The store persists across inputs, so a crash may need the inputs before it to reproduce.

## Known limits (for M2 and M3)

- **After a restore, conversations need a new invite between the two people.** Sessions aren't in the backup, and there is no published one-time key to start one with. M2 can add published keys so a restored device can reconnect by itself.
- **No message history in the backup.** Matrix and Signal behave the same way by default.
- **Relays see** which mailboxes are fetched and posted to, and when. Mailboxes are per conversation, but **relays can link one person's conversations**: a home relay sees the same connection fetch all of them, and each first message shows its sender's identity key. (Since ADR 0086 item 12 a mailbox's key differs from relay to relay, so relays comparing notes no longer match a mailbox by its key, except one an older wallet's contact posts to, which is fetched at its one address everywhere.) They can't read anything, and can't link the chat identity to the wallet's funds (decision 2). Hiding this needs a sealed-sender layer for first messages, Tor or a mixnet: an open decision for the owner (pentest 2026-10, F-26). Hiding timing is out of scope for M1.
- **Relays must drop copies by envelope hash** (M2). A stamp is bound to its mailbox and envelope, but not to a time.
- **Replays are errors, not silence.** A copy of a message whose key Olm has used up fails to decrypt, and a copy of a first message gets "invite already used". Relays deliver at least once, so the app (M3) shows neither.
- **What the file still shows** without the key: how many contacts, sessions, invites and messages there are; which messages and sessions belong to the same contact, and their order; the sizes of the sealed values; and invite expiry times (kept in the clear for pruning).
- **An old copy of the store can be put back.** Restoring `chat.db` from a file backup (or someone with write access swapping old values in) rolls sessions back. Our next messages would then reuse Olm message keys, and the other side would fail to read them. Nothing in the file can detect this on its own. A generation counter checked against something kept outside the file would. **Partly resolved in M3b (ADR 0039):** the app refuses an older copy accidentally put back, with the gaps listed there. The app still should not include `chat.db` in its own file backups.
- **Until a new session works, messages go on the old one.** After a restore, the restored side has only the new session, so the other side's messages are unreadable to it until the welcome arrives (normally seconds later).
- **A forged invite can change what an unconfirmed contact shows** (the signing key shown, so the safety code differs) until the real one answers. It can't confirm anything or remove the real pending session.
- **A contact can change the name they give themselves** with a new hello (a new invite between the two). Renames aren't shown in the history yet; M3 should show them.
- **One damaged record** (an invite, session or contact that won't decrypt) makes `inboxes` or `contacts` report an error rather than skip it. Damage is reported, not hidden.
- **Fan-out links mailboxes for a relay.** Before any answer, a message goes on every pending session at once; a relay seeing two envelopes posted together can guess the mailboxes belong to one conversation. The app (M2) should post the copies at different moments.
- **Drafts left by a crash** (`<path>.new.<random>`) are not cleaned up: a build removes only its own draft, and a crash or a killed process skips that. Each holds an identity sealed under the store key. Rare, and nothing is ever deleted that the code didn't just make; the app could offer to clear them.
- **The app should warn** when an invite comes from someone who is already a contact ("You already chat with Alex. Use this new code only if Alex sent it."). M3.

## Independent reviews (2026-10-16), all fixed

A separate crypto review found nothing critical: no way to read or forge someone's messages, and no way to start a session without an open invite. What it found, and what was done:

- **High:** `create` or `restore` could replace an existing identity, and `open` turned any storage error into "no identity". Both now refuse an existing file, and `open` reports errors as they are.
- **Medium:**
  - stored messages could be moved between conversations or turned around: their associated data now names the contact and the direction;
  - accepting an invite twice broke the conversation: acceptance is now idempotent;
  - keys, mailboxes and one-time keys were readable on disk: they are now sealed, with a blind index;
  - anyone who saw an invite knew the conversation's mailboxes for good: they now come from a seed inside the first message;
  - no transactions, and two writers could roll back a session: there are now per-operation transactions and an exclusive lock.
- **Low:**
  - the stamp could loop forever on a hostile difficulty: capped at 24 bits;
  - an invite carrying someone else's identity key could poison a contact: contacts stay unconfirmed until a reply, and the hello names the inviter's signing key;
  - one-time keys were never removed and went into the backup: pruned, and stripped from the backup;
  - the backup key accepted any bytes: it now takes the 64-byte seed, with two subkeys;
  - old secrets could linger in freed pages: `secure_delete` and a checkpoint;
  - unwiped copies were left by growing buffers, and `Invite`'s `Debug` printed its secret: both fixed;
  - the envelope cap was 64 KiB: now 20 KiB;
  - mailboxes of contacts without a session were polled: no longer.
- **Tests:**
  - the forged-first-message test only flipped a byte, which Olm already refuses. New tests build first messages that decrypt correctly but say the wrong thing;
  - the duplicate test never reached the copy check. It now re-encrypts the same message.
  - New tests cover every fix above.

A second review, of those fixes, again found nothing critical, and no way to get a forged pairing confirmed. Its findings were about sessions and mailboxes falling out of step, which loses messages silently:
- **High:** crossed invites left both sides confirmed but posting to mailboxes the other never polled. Fixed by keeping several sessions per contact.
- **Medium:**
  - accepting any invite from an existing contact (even a used one handed over by someone else) dropped the working session and its mailbox at once, losing messages in flight. Fixed the same way: the old session is kept, polled, and used until the new one works.
  - a contact could take over another of our open invites by choosing its secret as their mailbox seed: invite and session mailboxes now use different labels, invites are looked up first, and colliding seeds are refused.
  - a failed restore left a file that blocked every retry: the store is now built beside its path and moved into place, and the backup is checked first.
- **Low:**
  - confirmation waited for the other person to type something: the inviter now answers every hello with an automatic welcome (which also carries their name, so both sides see it);
  - one damaged invite row stopped pruning for good: such rows are now skipped and deleted;
  - which contact an accepted invite belongs to was stored in the clear: it is now looked up from the invite;
  - message text and the mailbox seed could reach debug output, and an invite's secret wasn't wiped: fixed;
  - an unbounded number of open invites could outgrow the reserved buffers: at most 50.
  - Rollback of an old copy of the store is now listed under Known limits.
- **Tests:** a duplicated test, a "reopening" test that didn't reopen, a disk check that missed the open log and the invitee's file, and a direction-flip claim with no test. All fixed, and the fuzz target now encrypts its inputs on real sessions so it gets past Olm.

A third review, of the multi-session design, again found nothing critical:
- **High:**
  - at the 4-session limit, the session just made by accepting an invite was the one dropped, while the inviter switched to it: messages lost both ways, including after a restore. Now a new or pending session is never dropped, and a third pending one is refused with an error.
  - a forged invite accepted after the genuine one deleted the genuine pending session, and rescanning the genuine invite couldn't repair it. Now each session keeps the signing key it was made for, nothing is deleted on a mere claim, and the first session to work decides. Rescanning returns the stored first message only if its session still exists for that key.
- **Medium:** the store was moved into place with a rename, which replaces an existing file, and leftover drafts were deleted. Now it is a hard link (never replaces), leftovers are moved aside, stray logs at the path are refused, and the directory is flushed on Unix.
- **Low:**
  - a contact could rename themselves with a welcome at any time: now once per session, on sessions we made, and still accepted if it arrives after other messages;
  - mailbox collisions were checked in one direction only: now both;
  - a restore set our name after the store was in place: now part of the build;
  - signed invite data, session mailboxes, `Outgoing` and `Contact` could reach memory or debug output unwiped: fixed.
- **Tests:** eviction past the limit, pending-session flooding, genuine → forged → genuine, welcome out of order and repeated, reversed mailbox collisions, same-contact session swaps and stray logs are now tested. The fuzz target now also sends validly signed hellos and checks delivery both ways.

A fourth review, of those changes, again found nothing critical, and confirmed no forged pairing can be confirmed. It reproduced two more silent losses:
- **High:**
  - the weekly drop of unanswered sessions could remove one whose welcome was on its way (the other side had already switched to it). Now nothing is dropped by time; the user can cancel.
  - before any answer, messages went on the newest pending session, which could be a dead one. Now they go on every pending session.
- **Medium:**
  - FAT32 and exFAT have no hard links, and each failed attempt left an identity behind. Now each attempt removes its own draft when it fails, and the error says why.
  - two codes that went nowhere could block a genuine one for a week. Now the user cancels them (`cancel_pending`), and the error says so.
- **Low:**
  - two builds racing on Unix could move each other's draft: now each uses its own name, and nothing beside the path is moved;
  - the journal switch wasn't checked: now it is;
  - eviction could drop a session the other side was still sending on during a burst of reconnects: the limit is now soft for a day;
  - `prune` changed the identity in memory before its transaction: now it works on a copy.

A fifth review, of those changes, found nothing critical or high:
- **Medium:** cancelling deleted the pending sessions, so the other side could end up sending on one nobody read any more. Now cancelling only sets them aside: still read, no longer counted or sent on, dropped once another session works and they have been idle for a day.
- **Low:**
  - a first message read before waiting messages could drop a session they were on: `inboxes` now lists sessions first, and the app fetches in that order;
  - `cancel_pending` on an unknown contact now reports "no such contact";
  - drafts left by a crash, and fan-out linking mailboxes for a relay, are listed under Known limits.
- **Tests:** the failed-restore test never reached the draft cleanup, the session-limit test never reached the hard limit, and fan-out was never tested across two real sessions. All three are now tested.

## Effect on existing data

None. This is a new crate and a new dependency (vodozemac 0.11, with its `low-level-api` feature), with no consensus change. `hmac` was already a workspace dependency.
