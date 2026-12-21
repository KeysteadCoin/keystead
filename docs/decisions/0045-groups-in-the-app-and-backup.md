# 0045 — Groups in the app, the backup and the sync engine (phase 7, M6b)

Date: 2026-10-18 · Status: built, independently reviewed, findings fixed. Owner: "go with your recommendations, start M6b", then "fix the review findings then commit". Builds on ADR 0044 (the group core).

## Decision

1. **Groups are in the chat backup (version 4).** Only groups you are in or joining are kept, compactly:
   - **A group someone else runs:** its ID, admin, name, epoch, and the key of your mailbox for it.
   - **A group you run:** the same, plus each member's identity key and mailbox, and who is invited. Members' relays and fallback keys come from the contacts the backup keeps. Members no longer among your contacts are left out of it.
   - **The groups part is sealed on its own** inside the backup, under the backup's key, with its own associated data. It is written into a buffer that is wiped and read back into typed fields. A mailbox key is never in the backup's own JSON, nor in an unwiped string.
   - **Groups only get the room the rest of the backup leaves,** up to 64 KB. The rest is measured first, so groups can never push the backup over its 256 KB. Groups run by others go first (they are small), then your own. Whatever doesn't fit is left out, and every save, new or carried on, says how many.
   - **Group message history isn't kept,** as for conversations.
2. **After a restore, a group someone else runs comes back as "joining".**
   - Once the reconnect with its admin works (ADR 0041), your answer goes to the admin again, every day until the roster comes. A normal join that went unanswered is also asked again daily.
   - If you were removed, or left, after that backup, the admin answers with a roster naming only themselves. You see that you're out, and learn nothing about who is in.
3. **After a restore, a group you run is held until you check who is in it.** The backup may be older than its last change: someone removed since would be put back, and someone added since dropped.
   - While held, nothing goes to its members: no roster, no session, and no message (the app says "check who is in this group first").
   - You may remove people meanwhile. Confirming (`confirm_group`) sends the roster at a new epoch, including to anyone removed, and starts the sessions.
4. **Either way, every session with a member is started again,** whichever key sorts first. This continues until each member that can be reached has one, for at most 7 days. Members with no fallback key in the roster can't be reached, and don't hold it open.
5. **A roster's epoch is the time** (or one more than the last, if that is later).
   - If the admin's clock is behind the one that stamped the last roster (a restore onto another computer), a member who holds a newer epoch answers the older roster with it (`GroupEpoch`, message type 13). The admin's next roster goes past it.
   - An epoch more than 7 days ahead of the admin's clock isn't believed, so a hostile member can't freeze the group. An admin whose clock is more than 7 days behind still loses (see Known limits).
6. **A group message's copies are spaced 1–4 seconds apart,** instead of the 2–30 seconds for contacts (ADR 0038). A 32-person group then hears from a member in about a minute instead of about 8.
7. **The app layer** (screens come in M6c):
   - Commands: `chat_groups`, `chat_group_messages`, `chat_group_mark_read`, `chat_create_group`, `chat_group_add`, `chat_group_remove`, `chat_group_confirm`, `chat_group_join`, `chat_group_leave` (also says no to an invite), `chat_group_send_text`.
   - Members are named to the interface by a hash of their identity key, never the key itself, with a safety code each. A group held after a restore shows `needs_check`.
   - Notices:
     - "{admin} invited you to {group}";
     - "You're no longer in {group}";
     - "New message" / "In {group}": one per group per round, never what was written.
   - Group and admin names are cleaned like contact names: one line, no markup, and never empty.
   - Each sync round runs the group upkeep.

## Implementation

- **messaging**
  - `group.rs`: `WireGroup`/`WireMember` (typed, borrowed, no unknown fields), `BackupGroup::parse`, `backup_groups(budget)`, `restore_groups`, `confirm_group`, the `hold` flag and `relink_until`, `GroupEpoch` handling, the daily re-ask, and the answer to an unknown join.
  - `lib.rs`:
    - backup version 4 with the groups part sealed apart;
    - `ByteCount` sizes the rest first;
    - the `GroupNeedsCheck` error.
  - `payload.rs`: `GroupEpoch`.
- **chat-sync:** `GROUP_SPACING_SECS` for a group's entries (negative `contact`). The "don't fit" problem is reported on every save.
- **app-core:** the types, the commands (including confirm), notices, backup triggers, and plain words for each reason the group core gives. **Shell:** the ten commands.

**Tests:**
- **messaging:**
  - a member restored from a backup rejoins, starting sessions it would otherwise leave to the other side (the higher key is the one restored), and stops once each member has one;
  - a member removed after their backup is told they're out once restored;
  - an admin restored from an older backup, on a clock behind the last roster:
    - is held, and nothing reaches the members;
    - can't send;
    - removes again, confirms, and is answered with the epoch held;
    - wins, and its group talks again;
  - an epoch far ahead from a member isn't believed;
  - a lost answer goes again after a day;
  - each kind of damaged groups part refuses the restore and leaves no file behind: wrong types, a bad key, a bad epoch, an unknown field, a name too long, the same group twice, a member twice, a mailbox key twice, more than 100 different groups;
  - groups of an unknown admin, or of ours not listing us, are left out;
  - no mailbox key appears in the backup's own JSON;
  - 200 contacts at their largest plus 40 full groups: the backup is saved, under 256 KB, saying how many groups were left out.
- **chat-sync:** a group message's second copy waits 1–4 seconds.
- **app-core:**
  - the whole path through a real relay;
  - each reason the group core gives reads in plain words (so a reworded reason fails a test rather than falling through);
  - hostile group names in notices.
- **Fuzz `chat_group`:** 4,600 runs, no failures.

## Review (independent reviewer; all fixed or recorded)

- **Medium**
  - A restored admin's roster could lose to the live one when its clock was behind, so the group froze and removals stopped. **Fixed:** members answer with the epoch they hold (`GroupEpoch`, within 7 days).
  - An older backup restored the wrong members (someone removed put back, someone added dropped). **Fixed:** a restored group you run is held until you check it.
  - Groups could push the backup over 256 KB, so nothing was saved, and the error blamed contacts. **Fixed:** groups get only the room left.
- **Low**
  - The restart-every-session mode could stay on forever. **Fixed:** it ends once each reachable member has a session, or after 7 days.
  - A restored member removed since stayed "joining". **Fixed:** they're told.
  - Wrong text for removing yourself. **Fixed,** with a test for every reason.
  - The mailbox key sat in an unwiped JSON tree. **Fixed:** sealed apart, written into a wiped buffer, read back typed.
  - The restore made fewer checks than a join. **Fixed:** typed fields (a bad number is refused), and mailboxes checked once across all groups.
  - Group timing is recognisable to relays. **Recorded** below.
- **Test gaps:** each gap above is now tested.
- **ADR mismatches:** the "don't fit" note now appears on every save, and §1–3 now match the code.

## Known limits

- **An admin restored on a clock more than 7 days behind the last roster** still loses until real time catches up. Members ignore the old rosters, and the admin isn't told. Set the computer's clock.
- **Sessions after a restore start afresh,** so messages sent on the old ones meanwhile are lost.
- **A restored member is asked back by the admin's contact session.** If that can't be reconnected (ADR 0041's limits), the group stays "joining". Leaving it is always possible.
- **What relays can see:**
  - Spacing copies 1–4 seconds apart hides less than 2–30 seconds. A relay watching closely can tell a group message apart by its rhythm, and the number of copies shows the group's size.
  - Members on the same relay could be linked.
  - That is the trade made for a usable group.
- **Groups that don't fit the backup aren't kept,** and every save says so.

## Effect on existing data

Backups made from now on are version 4. Versions 1–3 still restore (with no groups). Group records change layout (`hold`, `relink_until`). Stores from M6a were never released, so nothing needs converting. Rosters carry time-based epochs, always higher than the counters before. Nothing in consensus.
