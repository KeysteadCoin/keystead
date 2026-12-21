# 0044 — Group chat: the core (phase 7, M6a)

Date: 2026-10-18 · Status: built, independently reviewed, findings fixed. Owner: "go with your recommendations, start M6a" (plan: groups, one admin, up to 50 people, Megolm), then "fix the review findings then commit". The build differs from the plan in three ways, explained below: **pairwise Olm instead of Megolm**, **32 people instead of 50**, and **joining needs a yes**.

## Decision

1. **Every group message is sealed for each member on an Olm session of its own** (vodozemac, as for contacts; never our own protocol). Megolm isn't used.
   - **Relays could link the members under Megolm.** Our relays give every person their own mailbox, so a message is posted once per member either way. With Megolm, each copy would be the same ciphertext, so a relay could see that the mailboxes belong to one group. With pairwise Olm, every copy differs.
   - **Removing someone is simpler.** They just get nothing more. There's no group key to replace.
   - **Pairwise sessions also heal after a key leak** (the double ratchet's post-compromise security).
   - **Little is lost.** Megolm saves work only when a server fans one ciphertext out, and ours don't.
   - **Megolm could be added later** on top of these same pairwise sessions.
2. **One admin: whoever made the group.** Only their roster says who is in.
   - A group is known by its admin and its ID together. Someone else who knows the ID can't take it over.
   - The admin invites contacts of theirs over their contact sessions.
   - **Joining takes the invitee's yes** (`join_group`). They then answer with a new mailbox of theirs for the group. Saying no (`leave_group` on an invite) tells the admin and forgets the invite.
   - An invite to a group you left or were removed from asks again. It never rejoins you by itself.
   - At most 3 invites can wait from one contact, and 50 in all.
3. **The admin sends everyone the roster.** It lists each person's identity keys, group mailbox (since ADR 0086 item 12, with its address on each of their home relays, as their answer named them), home relays and fallback key (ADR 0041), as the admin knows them.
   - Each roster has an epoch. An older one arriving late is ignored, and one from anyone but the admin is refused.
   - A roster that no longer names you means you were removed, the invite was withdrawn, or the group closed.
   - **A roster that can't be sent to someone is owed to them** and sent again each round until it goes. This covers removals and closings too, so everyone learns of them.
4. **Members need not be each other's contacts.** Each pair of members has a session of its own, called a **link**.
   - **Who starts a link:** normally the member whose identity key sorts first, using the other's fallback key from the roster. If the roster has no fallback key for the second member, the second member starts it instead.
   - **If both start one anyway** (their rosters differed), the session started by the lower key stands on both sides. An older first message never replaces a newer session.
   - **A link of ours is started again** when it stays unanswered for a day, when the roster names another fallback key for that member, or when the member's mailbox changes (for example, removed and added back).
   - **A first message is accepted only from someone in the current roster.** If they aren't in it yet, it is left on the relay to read once a newer roster arrives. The same first message is accepted only once.
   - **Until a link works, messages to that member wait** in the store, sealed: up to 200 per member, and beyond that they aren't kept for them. One member out of reach never stops the message going to everyone else.
5. **At most 32 people, admin included,** and at most 100 groups joined at once. The roster travels in one message and must fit one relay envelope (21 KB). At the longest names, relays and keys, 32 members fit and 50 wouldn't.
6. **Leaving and closing.**
   - When a member leaves, the admin is told and sends the new roster.
   - When the admin removes someone, everyone left gets the new roster, and so does the person removed, so they know (since ADR 0086 item 13, a roster naming only the admin, without addresses).
   - **Since ADR 0086 item 13, when someone leaves (removed, or left), every member's group mailbox moves** to a key derived from the new epoch, so what the person who left knew of it leads nowhere once the old one is no longer read (48 hours later). See below.
   - If the admin leaves, the group closes. Everyone, including anyone still invited, is told they are out.
   - History stays after leaving.
7. **Keeping rosters current.** When a member's relays or fallback key change (or the admin's own), the roster is due again. It goes with the next round's upkeep, but only for a real change, and at most every 10 minutes.
8. **v1 is text only.**

## Implementation

- **`payload.rs`:** message types 8–12 (`GroupInvite`, `GroupJoin`, `GroupRoster`, `GroupLeave`, `LinkHello`) and `RosterMember`. Decoding caps 1–32 members, allows no identity or mailbox twice, and caps names. `Debug` shows no content.
- **`group.rs` (new)**
  - The store gains 4 tables when it is next opened. Records are sealed and found by blind index.
  - API: `create_group`, `add_to_group`, `remove_from_group`, `join_group`, `leave_group`, `send_group`, `group_upkeep`, `groups`, `group_messages`, `mark_group_read`.
  - `Received` gains `GroupInvited`, `GroupUpdated`, `GroupRemoved`, `GroupLinked` and `GroupMessage`.
- **`lib.rs`**
  - A group's mailbox is read in `receive`.
  - Group messages arriving on a contact session are sealed back on that session's state in memory.
  - A contact's newer relays or fallback key, or our own fallback key being replaced, mark the rosters of groups we run as due.
  - `send` refuses everything the core sends by itself.
  - Outbox entries for a group carry minus the group's ID as their `contact`, capped at 2,000 per group.
- **app-core:** the history renderer knows the new types (they are never shown). The sync round calls `group_upkeep`. The screens come in M6b/c.

**Tests** (15 group tests, plus payload tests):
- Strangers link up, each reads the others with the right sender, and every copy has its own mailbox and ciphertext.
- Joining takes a yes. Saying no is kept, and being asked again asks again. A 4th waiting invite from one contact is refused.
- Leaving sticks until you're asked and say yes again, and then you rejoin on a new mailbox.
- A group with the same ID from someone else is a different group.
- Messages written before a link works wait, then arrive.
- Someone removed:
  - gets nothing more;
  - no longer reads the group's mailbox;
  - can't send;
  - finds their late message refused by both other members.
- Leaving tells the admin, and closing tells everyone. History stays for all three.
- These are refused:
  - forged rosters, with or without the admin in them;
  - a second answer with another mailbox (with the same mailbox, the roster is owed and sent once);
  - non-admins adding or removing people;
  - group messages sent on a contact session or through `send`.
- An older roster is ignored. Someone added back talks both ways (links are remade for their new mailbox).
- A roster that couldn't be sent goes later.
- One member out of reach (their key replaced twice):
  - doesn't stop the group;
  - has at most 200 messages kept for them;
  - is reached again once their new key reaches the admin, and gets all 200 waiting messages.
- A first message from a stranger waits, and a replayed one is refused.
- New relays reach the others, at most every 10 minutes and only once.
- Groups carry on after the store is reopened.
- A 33rd person is refused, and the largest roster fits.

**Fuzz target `chat_group`:**
- What it feeds a store that is a member of a real group:
  - raw envelopes to its group mailboxes;
  - any content from a hostile contact;
  - forged rosters;
  - strangers' first messages;
  - hostile joins, leaves and relay changes to a group it runs;
  - upkeep at shifted times.
- **Property:** the real group still works both ways after every input.
- **Result:** 8,000 runs with no failures.
- **What it found:** vodozemac skips Olm's MAC check in builds for fuzzing (`cfg(fuzzing)`). There, a message on a group mailbox could "decrypt" on the wrong member's session and come out as noise. Normal builds always check the MAC. The group code now moves on to the next session when what it reads isn't a message, so it is correct in both.

## Review (independent reviewer; all fixed or recorded)

- **High**
  - One member without a working link stopped all sending once 200 messages waited for them, and a link was never retried. **Fixed:**
    - an unreachable member is skipped;
    - links are retried after a day, and when the roster brings a new key;
    - new fallback keys reach the admin's roster.
  - Links weren't remade when a member's mailbox changed (removed and added back). **Fixed:** each link records the mailbox it was made for.
- **Medium**
  - Rosters for removal and closing were dropped when a member couldn't be told. **Fixed:** they are owed until sent.
  - Every Relays message caused a full roster broadcast. **Fixed:** only for a real change, at most every 10 minutes.
  - Invites were joined automatically, and leaving didn't stick. **Fixed:** joining needs a yes, saying no is kept, and waiting invites are capped.
  - A group ID could be claimed by another contact first. **Fixed:** groups are keyed by admin and ID together.
- **Low**
  - Waiting messages for someone removed before they were linked were kept. **Fixed:** cleared.
  - Duplicate answers made the roster go out again each time. **Fixed:** owed, sent once.
  - Invitees weren't told when the admin closed the group. **Fixed:** they are.
  - The `Later` path, fallback-key linkage, and checks on mailboxes across groups are recorded under Known limits.
- **Test gaps:** the vacuous history and removal assertions now check real values, and each finding above has a test.

## Known limits

- **The admin vouches for members who aren't your contacts.** Every member sees the whole roster, and safety codes can be compared.
- **A sender can send different text to different members.**
- **A link's first message shows the sender's identity key and the recipient's fallback key to the relay, once.** The fallback key is the same across all of someone's groups and contacts, so a relay seeing those first messages can link that person's mailboxes, and with them a group's members.
- **First messages from people not in the roster stay on the relay** only a few at a time (4 per claimed sender key and 64 in all per mailbox, so one stranger's junk can't crowd out a new member's first message) and for at most two days; the rest are acknowledged and dropped, so strangers can't keep a group mailbox full (pentest 2026-10, F-22). A real member's first message dropped this way comes again: their session is started again within a day.
- **A member removed from a group still knows the other members' group mailboxes and relays** for 48 hours: each member's mailbox moves when someone leaves (ADR 0086 item 13), and the old one is still read that long. What they post there meanwhile is read as unreadable and acknowledged (or, as a first message, kept only as above). In a group with a member on an older wallet, everyone's mailbox is also read at its handle (where that member posts), but only until the mailbox first moves, and then 48 hours more: the person who left knows the handle. So **members on older wallets can't reach the others once someone has left the group**; they must update (the older forms go when the public testnet starts). **The older forms must be gone before the public testnet starts.**
- **A member's mailbox is checked against our own mailboxes and sessions,** not against members' mailboxes in other groups. A clash only misdirects sealed envelopes.
- **The sync engine spaces out each group's copies** like any message to a new mailbox, so a big group delivers slowly (M6b).
- **Groups aren't in the chat backup yet** (M6b, backup v4).
- **A 32-person group is only tested at the size limit and roster size,** not end to end with 32 stores.

## ADR 0086 items 12 and 13 (built 2026-10-25)

The details are in ADR 0038 (its section on ADR 0086). For groups:
- **The join** (`GroupJoin`, second form) names the member's mailbox, their home relays, the mailbox's address on each, and a version. A member sends it again, newer, when their relays change (so the admin no longer takes a member's relays from their contact record, except an older wallet's), or when their mailbox moves, or when a roster names them without where their mailbox is now (after a restore, say): at most every 10 minutes for the last. The admin takes a newer one from a member already in the group, and the roster goes to everyone with the next refresh (at most every 10 minutes).
- **Roster entries** carry each member's addresses; a member's answer naming an address of ours, or another member's, is refused. Members post to each other at those addresses.
- **When someone leaves**, the admin's mailbox moves at once (its own entry in that roster has the new addresses), and each member's moves as it reads the roster that drops them, after which it answers the admin again. Each member reads where its mailbox was for its full 48 hours (`GROUP_MOVE_OVERLAP_SECS`), however many leave meanwhile (up to 32 earlier places, a group's size). Links aren't remade: the mailbox's handle stays.
- **Older wallets:** an admin on an older wallet gets joins and sends rosters in the first form; a member on one gets the roster without addresses and posts to handles, so the others' mailboxes in that group are read at their handles too, on the relays they name, until a mailbox moves (then 48 hours more, and not again).
- **No address is two mailboxes'** across kinds: a group member's addresses are noted with the contacts' sessions' (`book_addresses`), so a contact can't name a member's address as their session mailbox's, nor a roster or a join a contact's session address (review finding).
- **Records:** a group record gains, at its end, where its mailbox moved and when, the members' addresses, and the versions of answers (a record from before reads as never moved, with no addresses). The groups part of the backup is unchanged (it keeps no addresses, nor where a mailbox moved): after a restore, members send their addresses again when a roster names them without. Until then they may post to each other's handles, which are read for 48 hours from the first round after the restore, not for good (second review); a mailbox that had moved before the restore is read at its first key again until the members' new answers reach the admin.

## Effect on existing data

Chat stores gain 4 empty tables when next opened. Nothing else changes. Nothing in consensus.
