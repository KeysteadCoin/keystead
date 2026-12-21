# 0046 — Group screens (phase 7, M6c)

Date: 2026-10-18 · Status: built. Owner: "go with your recommendations, start M6c". The screens for the groups of ADR 0044 and 0045. It is interface only: the Rust side is unchanged.

## Decision

- **Starting a group takes three steps:** Chat → New group → a name, then who to ask → Create group.
  - Only contacts who have answered can be picked. With none, the screen says so.
  - The screen says plainly that you run the group, each person you pick is asked, they join when they say yes, and a group holds up to 32 people.
- **Being asked into a group shows on the chat list as a card,** never as a group you're already in. It reads "{admin} asked you into the group {name}. Everyone in it can read what you write there." The answers are **Join** and **No thanks**. No thanks forgets the invite (ADR 0045).
- **The chat list has a "Groups" list** under the people. Each group shows how many are in it and "N new", plus its state when that matters: "Joining…", "Check who's in it", "No longer in it", "Left".
- **A group's screen shows each message with who wrote it.**
  - Someone no longer in it shows as such, and you show as "You".
  - Below the messages: a message box ("Everyone in the group can read what you write here.") and Send.
  - "Who's in it" lists every member with "runs it", "not connected yet", and their safety code, explained as for contacts. It also counts who has been asked, and says who decides who is in.
- **Only the admin sees Remove and Add people.**
  - Removing asks first: "Remove {name}? They'll get nothing more from the group."
  - Adding offers only contacts not in the group.
- **Leaving asks first.** For a member: "Leave {name}? You won't get its messages any more. {admin} can ask you back." For the admin it is **Close the group**: "Everyone in it is told it's closed, and nobody can write in it again."
- **A group you run that came back from a backup** shows an alert. It says the backup may be older than the group's last change, and asks you to check who's in it before anyone hears from you.
  - The member list is open, with Remove beside each member.
  - "Everyone listed should be in it" confirms.
  - Until then there is no message box.
- **Other states, said plainly:**
  - Joining: "Waiting for {admin} to let you in."
  - Removed: "You're no longer in this group: {admin} removed you, or closed it."
  - Left: "You left this group."
  - In each case what was written before stays, and there's no message box.
  - If messages are waiting for a member whose app hasn't connected yet, the screen says how many.
- **The Chat tab's "N new"** counts group messages as well as conversations.
- **Names** (the group's, its admin's and its members') are theirs. They are untrusted, already made safe in Rust, and shown as plain text.

## Tests (Vitest)

- A group is started in three steps:
  - Create stays disabled until it has a name and someone picked;
  - unanswered contacts aren't offered;
  - the new group shows "1, 2 asked", and a message sent appears as yours.
- An invite shows as a card:
  - Join → "Joining…", and the group's screen says it waits for its admin, with no message box;
  - No thanks removes the invite.
- Group messages show who wrote them:
  - the tab counts them as new, and opening the group marks them read;
  - members show "runs it", "not connected yet" and safety codes;
  - only the admin sees Remove.
- The admin:
  - removes after a confirm;
  - adds a contact not in the group;
  - closes after a confirm, after which the screen says you left, with no message box.
- A group back from a backup:
  - shows the alert, with no message box;
  - removing someone and confirming brings the message box back.
- Removed from a group: said plainly, history stays, and there's no message box or Leave button.
