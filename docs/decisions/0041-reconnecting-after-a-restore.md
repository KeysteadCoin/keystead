# 0041 — Chats reconnect themselves after a restore (phase 7, M5)

Date: 2026-10-18 · Status: M5a, M5b and M5c built. Owner: "go with your recommendations, start M5a" on the M5 plan.

## The goal

After a wallet is restored, every chat contact shows "Needs a new invite" today, and each person has to swap invites again: the worst Simple-mode friction left in chat (ADR 0038's deferred item 9). The backup keeps each contact's name and identity keys, but not where to reach them nor a key to start a new session with.

## Decisions

1. **Olm's fallback keys,** as Matrix uses them (vodozemac `Account::generate_fallback_key`). No new cryptography:
   - each person keeps a fallback key: a one-time key that may be used more than once;
   - a contact who lost their sessions (restored) starts a new Olm session with it and their identity key, as with an invite's one-time key;
   - Olm keeps the current fallback key and the one before, so a session started just before a change still opens.
2. **Each person tells each contact their fallback key,** inside the existing encrypted session (`Body::Keys { version, fallback }`): after a welcome (both sides), and whenever it is replaced. A key only replaces one with an older version (Olm reads messages in any order). Not part of the conversation: never kept in the history, on either side, and the app can't send one.
3. **Replaced every 30 days** (`FALLBACK_ROTATE_SECS`), checked before each sync round. Each contact with a session is told, and remembered as told: one who can't be told yet (their outbox full) is told on a later round, never skipped for good. A key "made" in the future (a clock that was ahead) is due at once. Versions are the sender's clock: one more than a week ahead of the reader's is ignored, so nobody can freeze another's copy of their key.
4. **Backup version 3** keeps, for each contact: their home relays (with the list's version), their mailbox for us (on the session that last worked), and their fallback key; and our own fallback key's public half, version and age. Versions 1 and 2 still restore, with none of it (their contacts still need an invite). The private half of our fallback key is in the identity the backup already keeps (vodozemac's dehydrated device carries the current fallback key).
5. **The trade-off (accepted):** a session started from a fallback key has weaker forward secrecy for its first message than one started from a single-use key: whoever later gets the fallback key's private half (from the device, or the recovery words and a backup) can read first messages sent to it. That covers only the "it's me again" message of a reconnect (M5b), until the reply; the key is replaced after use (M5b) and every 30 days. Matrix accepts the same. Anyone with the recovery words can already take over the chat identity itself.

## M5a: the chat core (built, `crates/messaging`)

- `Chat::own_fallback`: our current fallback key and its version, made (once) before anything is received, and kept in the store (`meta`, sealed). `rotate_fallback_if_due` replaces it when due and tells every contact with a session not yet told; the app calls it before each sync round, saves the backup again after a replacement, and says so if it fails.
- `Body::Keys` (message type 6): sent after our welcome, and after their welcome reaches us, on the session that now works; received, it updates the contact's key if newer (`Received::Keys`; the app saves the backup again).
- Each contact's fallback key, and (restored) their mailbox for us, are kept in a new table, `reconnect`, sealed per contact and bound to the contact's identity: stores from before need no change (the table is made when they are next opened). `contact_fallback` and `contact_inbox` read them.
- Backup version 3, as above; a version 3 backup with damaged relays, mailbox or key is refused whole. A backup made from a restored store before any session keeps what it had.
- **On restore,** our own fallback key is kept only if the identity brought back can open a session started with it (tried on a copy), and it is replaced on the first round after (it sat in a backup, perhaps an older one). Contacts still holding it can use it as the previous key.

**Tests:**
- each side learns the other's fallback key while connecting; not kept in either history; the app can't send one;
- replaced only when due, contacts told, a newer key never replaced by an older one delivered late; the current and previous keys open a new session, the one before them doesn't; kept across reopening;
- backup version 3 brings back each contact's relays, mailbox and fallback key, and our own fallback key, which still opens a session started with it; a backup of the restored store keeps it all; a version 2 backup restores with none of it; damaged relays are refused;
- the message round-trips through the payload format; existing tests count the extra message after each welcome;
- a contact whose outbox is full is told of a new key on a later round, while others are told at once, and nobody twice;
- a version far ahead of the reader's clock is ignored; a key "made" in the future is renewed at once, with a version contacts accept;
- our key survives closing; a restore checks it against the identity and renews it on the first round; a backup naming a key the identity can't answer drops it;
- a backup at its largest (three 100-character relays, mailbox, key and longest name for each contact) still holds at least 250 contacts.

### Independent review of M5a (fixed)

Nothing critical or high. Confirmed: vodozemac keeps exactly the current and previous fallback keys, and its dehydrated device carries the current one, so a restored identity opens sessions started with it; marking keys published touches nothing else (invites mark theirs at once); the public key is read before it is marked; a `Keys` message can only set the key of the contact whose session it came on; it is never kept in history; backup version 3 parsing is strict and versions 1 and 2 ignore the new fields; the new table made on opening is harmless.

Fixed:
- **(Medium)** one contact's full outbox stopped every rotation notice, silently, for 30 days: contacts are now told one by one, remembered as told, and retried each round; a failure is said;
- **(Medium)** a key "made" in the future froze rotation until that time: it is due at once;
- **(Low)** a version far ahead could freeze a contact's copy of a key (or a later restore of theirs): ignored, and our own version starts again from now; a restored key is checked against the identity, and renewed on the first round; `Debug` of what we keep per contact hides the mailbox; tests for each, and for the backup's room.

## M5b: starting again (built)

Owner: "go with your recommendations, commit M5a and start M5b".

**The restored side** (`Chat::reconnect`, called by the app before each sync round):
- for each confirmed contact with no session here, and with their fallback key, their mailbox for us and their relays (from a version 3 backup): a new Olm session from their identity key and fallback key (Olm refuses a key that gives no shared secret), and `Body::Again` (type 7: our name, our mailbox for this session, our relays) posted to their mailbox on their relays;
- as with an invite, that one message goes to their mailbox for us; anything we write next waits for their welcome, which names their mailbox for this session, so nothing else goes to the old one;
- each contact is tried once: the pending session means it isn't tried again. A contact without all three (an older backup) still needs an invite.

**Their side** (in `receive`, on their mailbox for us):
- the existing session reads it first; only if that fails, and the first message names our current or previous fallback key (`prev_fallback` is now kept), is it taken as "again";
- accepted only from the identity we already know for the contact whose mailbox it came to, and only if confirmed; on a copy of the account; nothing changes unless it checks out and says "again";
- each first message once: who started it and its base key are remembered (`reconnect_seen`, for three key lifetimes), so a replay starts nothing, even after the envelope is forgotten;
- answered as a hello is: a new session (the old ones stay until this one works), our welcome and our fallback key; the contact's name and relays updated; the app's notice says they started a new conversation;
- the fallback key it used is then replaced (it stays as the one before for a while), and every contact told.

**Tests:**
- a restored wallet starts again with a contact: tried once, a message written meanwhile waits and then arrives on the new session, both talk, the key used is replaced and the restored side learns the new one;
- a copy of "again" is a copy; once forgotten, it still starts nothing (its base key was used);
- a stranger with the fallback key and the mailbox, saying "again" in their own name, changes nothing;
- a key replaced twice since the backup, or a version 2 backup: no way back without an invite;
- both restored at once: the old mailbox went with the old store (see Known limits);
- "again" never travels on a working session, and the app can't send one;
- app: after a restore, the chat starts again with Sam on its own, Sam's notice, and messages both ways over a real relay.

## M5c: what the app shows (built)

Owner: "go with your recommendations, start M5c".

- **Each contact says where starting again stands** (`Contact::reconnecting`, the time it was started; the app's `ChatContact::reconnecting` and `no_answer`):
  - "Reconnecting…" in the list, and in the conversation: "Reconnecting with Sam. This happens on its own the next time their app is open; messages you write now go then." Writing works meanwhile (it waits);
  - after 3 days without an answer (`RECONNECT_PATIENCE_SECS`): "No answer yet", and in the conversation that their app may be gone or changed since the backup, with **Add someone** and **Stop waiting**;
  - **Stop waiting** (offered while reconnecting too, not only after 3 days) cancels the pending session: the contact then shows "Needs a new invite", and chat doesn't try again by itself (only contacts with no session at all are tried). A late answer on the cancelled session still works, and what was written meanwhile then goes; the note says that is the only way it goes.
- **Started at once:** bringing chats back starts again with each contact straight away, so the list never shows them as needing an invite in between.
- **What counts as "reconnecting"** is a session marked as started again (`SessionRecord::again`), so a fresh invite used after a restore, or a contact that was never restored, is never shown as reconnecting.
- **The contact's side:** "Sam is back: They started your chat again from a new install." (`Received::Contact::again`), instead of a new connection's notice. It says only what the app knows.
- **Bringing chats back** says chat starts again with each contact on its own, and that some may need a new invite, which the list shows.

**Tests:**
- messaging: while waiting, the contact is reconnecting since when it was started, and not after the welcome; given up on, it needs an invite and isn't tried again; the "again" is reported as such;
- app-core: after a restore, the contact is reconnecting, then "no answer" three days on; the other side's notice is "Alex is back";
- Vitest: after bringing chats back, one contact reconnecting and one needing an invite, and the conversation says so, can be written in, and can stop waiting; a contact with no answer offers an invite, says what happens to what was written, and stops waiting.
- messaging: a restored contact using a fresh invite isn't "reconnecting"; a record from M5a reads as never started again; a second "again" the same day is left for later and read a day on.

### Independent review of M5 as a whole (fixed)

Nothing critical or high. Confirmed: no state wedges a contact (an invite either way always works); a late answer on a cancelled session revives it; nothing secret reaches the interface; the new meaning of "needs an invite" breaks nothing (only the interface reads it, and the message box now hides where a message could only fail).

Fixed:
- **(Medium)** while reconnecting, nothing could be cancelled, so a third invite was refused for up to 3 days: Stop waiting is offered while reconnecting;
- **(Medium)** a second "again" the same day (a second device, or restoring twice) was dropped for good, and the app later blamed their app: it is now left on the relay and read once the day is up;
- **(Medium)** stores written by M5a's build couldn't read their own reconnect records (one field longer since): the shorter record reads as never started again;
- **(Low)** "reconnecting" showed for a fresh invite after a restore, or for a contact never restored: it is now marked on the session started again; "is back" claimed a restore it can't know of; the restore screen's wording; what happens to messages after Stop waiting; contacts shown as needing an invite until the first round after a restore: started at once.

## What M5b had to get right (from the M5a review), and how

- Only our current or previous fallback key, only from a known, confirmed contact, on a copy of the account: done (`accept_again`). No signature was added: Olm's handshake already proves the sender's identity key, which must be that contact's.
- Replays: each first message's base key is remembered (with who started it) while the key it used can still open sessions; the time it says is not checked (nothing relies on it).
- A first message on an existing session's mailbox: the session reads it first; only if that fails is it tried as "again".
- An unusable key: Olm refuses it when starting the session.
- The key is replaced after use.

### Independent review of M5b (fixed)

Nothing critical or high. Confirmed: the identity binding (Olm's handshake proves the sender's identity key, which must be the contact's whose mailbox it came to, and confirmed); trying the session first is safe (a failed decrypt changes nothing, and an established session's messages never reach the "again" path); the restored side sends nothing else to the old mailbox; the trial account and one transaction leave nothing half done; only the contact learns the new mailbox and relays.

Fixed:
- **(Medium)** a hostile contact could send "again" after "again" (base keys cost nothing), each one making a session, replacing our key (dropping the one before, which another contact's backup may hold) and telling everyone: now one per contact per day (`AGAIN_WINDOW_SECS`);
- **(Medium)** if replacing the key after use failed, the used key stayed current until it was 30 days old while the record of used base keys expired after 90 days, so a late replay could be accepted: the key is now marked due on failure, and used base keys are remembered while the key they used is current or previous (cleared when it is replaced away), not by a clock;
- **(Low)** one contact's trouble (their outbox full) stopped reconnecting everyone after them: each contact is now tried on its own, and again next round;
- **(Low)** this ADR described a signature and a time check that aren't there.
- Tests: "again" with the key before; a second the same day refused, nothing growing, and one a day on accepted; the real contact's "again" read only at their own mailbox; refused from an unconfirmed contact, and when naming one of our own mailboxes; an unanswered one cancelled, never retried by itself, and an invite still working.
## Known limits

- **When both restore, neither reconnects with the other** (at once, or one from a backup made before hearing of the other's restore): each one's mailbox for the other went with their old store (mailbox keys aren't in the backup), so each "again" goes unread. An invite still works.
- **Two devices on the same recovery words** (both restored from one backup, or one restored while the other is still in use) split the conversation: whichever wrote last gets the contact's replies, and the contact is told "is back" though nothing was lost. One device per wallet is the supported use (ADR 0039).
- **A second restore within a day** reaches the contact only once the day is up (its "again" waits on the relay meanwhile).
- **"No answer yet" after 3 days** is by this computer's clock.
- **One attempt per contact:** if no answer comes (their key changed twice since the backup, their app gone), the contact waits until an invite is used (after 3 days the app suggests an invite).
- **"Again" can arrive while the old session still works** (only the real contact can send it): both stay until the old one is pruned as usual.
- **Their mailbox for us may be gone** (pruned on their side since the backup): "again" is then unread, and the contact waits for an answer that won't come (after 3 days the app suggests an invite).
- **A message to the old mailbox from before their restore is lost:** it was for sessions the restore can't bring back.

- **A contact who never sent us a fallback key** (connected before M5, and not since) can't be reached without an invite until they do. Every new session sends one, and the first replacement (within 30 days of updating) tells every contact.
- **Builds from before M5a can't read the new message type:** they report each one as unreadable. Fine while in development.
- **The backup holds at least 250 contacts at their largest** (three 100-character relays each), and fails whole beyond what fits in 256 KiB: a cap on contacts, or trimming, is for later.
- **The previous fallback key isn't in the backup** (vodozemac's dehydrated device keeps only the current one): a contact who restores before hearing of our newest key, and uses the one before, needs an invite.

## Effect on existing data

- The chat store gains a `reconnect` table and a `reconnect_seen` table (both made on first opening), and `own_fallback` and `prev_fallback` entries. A reconnect record from M5a's build (one field shorter) still reads. A session record gains a flag (started again), in a spare bit of its flags byte: older records read as not.
- Backups are written as version 3; older versions still restore.
- Nothing in consensus or the chain.
