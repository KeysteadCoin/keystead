//! Groups (ADR 0044): three people, each with their own chat store, an admin
//! who knows the other two, and a pretend relay that hands each envelope to
//! whoever reads its mailbox.

use super::*;

/// Hands everything in each person's outbox to whoever reads its mailbox,
/// round after round, until nothing moves. What can't be read yet
/// ([`MessagingError::Later`]) stays where it is. Returns what each read
/// made of it.
fn deliver_any(people: &mut [&mut Person], at: u64) -> Vec<Result<Received, MessagingError>> {
    let mut got = Vec::new();
    for _ in 0..20 {
        let mut moved = false;
        for i in 0..people.len() {
            for out in people[i].chat.outbox().unwrap() {
                let reader = (0..people.len())
                    .find(|&j| people[j].chat.inboxes(at).unwrap().contains(&out.mailbox));
                if let Some(j) = reader {
                    match people[j].chat.receive(&out.mailbox, &out.envelope, at) {
                        Err(MessagingError::Later) => continue,
                        result => got.push(result),
                    }
                }
                people[i].chat.posted(out.id).unwrap();
                moved = true;
            }
        }
        if !moved {
            return got;
        }
    }
    panic!("still delivering after 20 rounds");
}

/// [`deliver_any`], where every read must work.
fn deliver(people: &mut [&mut Person], at: u64) -> Vec<Received> {
    deliver_any(people, at)
        .into_iter()
        .map(Result::unwrap)
        .collect()
}

/// The ID of the one group `chat` is invited to, and says yes to it.
fn join(chat: &mut Chat, at: u64) -> i64 {
    let group = chat
        .groups()
        .unwrap()
        .into_iter()
        .find(|g| g.state == GroupState::Invited)
        .expect("an invite")
        .id;
    chat.join_group(group, at).unwrap();
    group
}

fn mailbox_of(chat: &Chat, group: i64) -> [u8; 32] {
    chat.load_group("id = ?1", &group).unwrap().unwrap().inbox()
}

fn contact_id(chat: &Chat, of: &Chat) -> i64 {
    chat.contacts()
        .unwrap()
        .iter()
        .find(|c| c.curve25519 == of.curve25519())
        .unwrap()
        .id
}

/// Seals a body the app can't send (a test's, or a hostile contact's).
fn raw_send(chat: &mut Chat, contact: i64, body: Body, at: u64) -> Outgoing {
    let tx = chat.db.unchecked_transaction().unwrap();
    let mut out = chat.seal_and_queue(contact, body, at).unwrap();
    tx.commit().unwrap();
    for o in chat.outbox().unwrap() {
        chat.posted(o.id).unwrap();
    }
    out.remove(0)
}

/// Alex runs a group with Sam and Kim, who are Alex's contacts but not
/// each other's, and both said yes. Returns the three people and each one's
/// ID for the group.
fn three_in_a_group() -> (Person, Person, Person, [i64; 3]) {
    let (mut alex, mut sam, mut kim) = (named(1, "Alex"), named(2, "Sam"), named(3, "Kim"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let (kim_at_alex, _) = connect(&mut alex.chat, &mut kim.chat);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 8);
    let (group, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex, kim_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 11);
    let ids = [
        group,
        join(&mut sam.chat, NOW + 12),
        join(&mut kim.chat, NOW + 12),
    ];
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 13);
    (alex, sam, kim, ids)
}

/// The text of each group message among `got`, with who wrote it.
fn group_texts(got: &[Received]) -> Vec<([u8; 32], String)> {
    got.iter()
        .filter_map(|r| match r {
            Received::GroupMessage { message, .. } => match &message.body {
                Body::Text(text) => Some((message.sender, text.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn a_group_talks_and_members_who_are_strangers_link_up() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, g_kim]) = three_in_a_group();
    // Everyone sees the same three people, every session working.
    for (chat, admin) in [(&alex.chat, true), (&sam.chat, false), (&kim.chat, false)] {
        let group = &chat.groups().unwrap()[0];
        assert_eq!(group.name, "Miners");
        assert_eq!(group.state, GroupState::Joined);
        assert_eq!(group.admin, admin);
        assert_eq!(group.members.len(), 3);
        assert!(group.members.iter().all(|m| m.linked), "{group:?}");
        assert_eq!(group.invited, 0);
        assert_eq!(group.waiting, 0);
    }
    // Kim and Sam aren't contacts: each knows the other by the name they
    // gave on their session, and Alex as the admin (a contact).
    let kim_sees = kim.chat.groups().unwrap().remove(0);
    let sam_there = kim_sees
        .members
        .iter()
        .find(|m| m.curve25519 == sam.chat.curve25519())
        .unwrap();
    assert_eq!((sam_there.name.as_str(), sam_there.contact), ("Sam", None));
    let alex_there = kim_sees.members.iter().find(|m| m.admin).unwrap();
    assert_eq!(alex_there.name, "Alex");
    assert_eq!(alex_there.ed25519, alex.chat.ed25519());
    assert!(alex_there.contact.is_some());
    assert_eq!(kim_sees.admin_contact, alex_there.contact);

    // Each one writes; the other two read it, from them.
    let people = [
        (alex.chat.curve25519(), "From Alex"),
        (sam.chat.curve25519(), "From Sam"),
        (kim.chat.curve25519(), "From Kim"),
    ];
    let sent = alex
        .chat
        .send_group(g_alex, Body::Text("From Alex".into()), NOW + 20)
        .unwrap();
    // One envelope per member, each to their own mailbox: no ciphertext
    // posted twice.
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0].mailbox, sent[1].mailbox);
    assert_ne!(sent[0].envelope, sent[1].envelope);
    assert!(sent.iter().all(|o| o.contact == -g_alex));
    sam.chat
        .send_group(g_sam, Body::Text("From Sam".into()), NOW + 21)
        .unwrap();
    kim.chat
        .send_group(g_kim, Body::Text("From Kim".into()), NOW + 22)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 23);
    let mut texts = group_texts(&got);
    texts.sort();
    let mut expected: Vec<([u8; 32], String)> = people
        .iter()
        .flat_map(|(who, text)| [(*who, text.to_string()), (*who, text.to_string())])
        .collect();
    expected.sort();
    assert_eq!(texts, expected);

    // Each history: all three, ours marked; only others' count as unread.
    for (chat, group, me) in [
        (&alex.chat, g_alex, people[0].0),
        (&sam.chat, g_sam, people[1].0),
        (&kim.chat, g_kim, people[2].0),
    ] {
        let history = chat.group_messages(group, 10).unwrap();
        assert_eq!(history.len(), 3);
        assert!(history.iter().all(|m| m.outgoing == (m.sender == me)));
        assert_eq!(chat.groups().unwrap()[0].unread, 2);
        chat.mark_group_read(group).unwrap();
        assert_eq!(chat.groups().unwrap()[0].unread, 0);
    }
    // Setting up the group left nothing in anyone's conversations.
    for chat in [&alex.chat, &sam.chat, &kim.chat] {
        for c in chat.contacts().unwrap() {
            assert!(chat.messages(c.id, 10).unwrap().is_empty());
        }
    }
}

#[test]
fn joining_takes_a_yes_and_a_no_is_kept() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    deliver(&mut [&mut alex, &mut sam], NOW + 8);
    let mailboxes = sam.chat.inboxes(NOW + 9).unwrap();
    let (g_alex, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex], NOW + 10)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam], NOW + 11);
    // Invited: nothing answered, no mailbox read, nobody in it yet.
    let invite = sam.chat.groups().unwrap().remove(0);
    assert!(got.contains(&Received::GroupInvited { group: invite.id }));
    assert_eq!(invite.state, GroupState::Invited);
    assert_eq!(invite.name, "Miners");
    assert!(invite.members.is_empty());
    assert_eq!(sam.chat.inboxes(NOW + 11).unwrap(), mailboxes);
    assert!(sam.chat.outbox().unwrap().is_empty());
    assert_eq!(alex.chat.groups().unwrap()[0].invited, 1);
    assert!(sam
        .chat
        .send_group(invite.id, Body::Text("x".into()), NOW + 12)
        .is_err());
    // No: forgotten here, and Alex is told.
    sam.chat.leave_group(invite.id, NOW + 12).unwrap();
    assert!(sam.chat.groups().unwrap().is_empty());
    let got = deliver(&mut [&mut alex, &mut sam], NOW + 13);
    assert!(got.contains(&Received::GroupUpdated { group: g_alex }));
    assert_eq!(alex.chat.groups().unwrap()[0].invited, 0);
    // Asked again: asked, not joined.
    alex.chat
        .add_to_group(g_alex, &[sam_at_alex], NOW + 14)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 15);
    assert_eq!(sam.chat.groups().unwrap()[0].state, GroupState::Invited);
    // At most three invites wait from one contact.
    for n in 0..2 {
        alex.chat
            .create_group(&format!("More {n}"), &[sam_at_alex], NOW + 16)
            .unwrap();
    }
    deliver(&mut [&mut alex, &mut sam], NOW + 17);
    assert_eq!(sam.chat.groups().unwrap().len(), 3);
    let (_, fourth) = alex
        .chat
        .create_group("One too many", &[sam_at_alex], NOW + 18)
        .unwrap();
    assert!(matches!(
        sam.chat
            .receive(&fourth[0].mailbox, &fourth[0].envelope, NOW + 19),
        Err(MessagingError::BadMessage("too many group invites"))
    ));
    assert_eq!(sam.chat.groups().unwrap().len(), 3);
}

#[test]
fn leaving_sticks_until_asked_and_answered_again() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, _]) = three_in_a_group();
    let first_mailbox = mailbox_of(&sam.chat, g_sam);
    sam.chat.leave_group(g_sam, NOW + 20).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 21);
    assert!(!sam.chat.inboxes(NOW + 21).unwrap().contains(&first_mailbox));
    let sam_at_alex = contact_id(&alex.chat, &sam.chat);
    alex.chat
        .add_to_group(g_alex, &[sam_at_alex], NOW + 22)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 23);
    // Asked back: not in until Sam says yes, and then on a new mailbox.
    assert_eq!(sam.chat.groups().unwrap()[0].state, GroupState::Invited);
    assert_eq!(kim.chat.groups().unwrap()[0].members.len(), 2);
    join(&mut sam.chat, NOW + 24);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 25);
    assert_ne!(mailbox_of(&sam.chat, g_sam), first_mailbox);
    assert_eq!(kim.chat.groups().unwrap()[0].members.len(), 3);
    let kim_group = kim.chat.groups().unwrap()[0].id;
    kim.chat
        .send_group(kim_group, Body::Text("hi again".into()), NOW + 26)
        .unwrap();
    sam.chat
        .send_group(g_sam, Body::Text("back".into()), NOW + 26)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 27);
    assert_eq!(group_texts(&got).len(), 4);
}

#[test]
fn a_group_is_known_by_its_admin_and_id_together() {
    let (mut alex, mut sam, mut kim) = (named(1, "Alex"), named(2, "Sam"), named(3, "Kim"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let (_, kim_at_sam) = connect(&mut kim.chat, &mut sam.chat);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 8);
    let (g_alex, _) = alex
        .chat
        .create_group("Real", &[sam_at_alex], NOW + 10)
        .unwrap();
    let id = alex.chat.groups().unwrap()[0].group_id;
    // Kim, who knows the ID, invites Sam to a "group" with it first.
    let sam_at_kim = contact_id(&kim.chat, &sam.chat);
    let squat = raw_send(
        &mut kim.chat,
        sam_at_kim,
        Body::GroupInvite {
            group: id,
            name: "Fake".into(),
        },
        NOW + 11,
    );
    sam.chat
        .receive(&squat.mailbox, &squat.envelope, NOW + 12)
        .unwrap();
    // Alex's invite is still Alex's, and works.
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 13);
    let groups = sam.chat.groups().unwrap();
    assert_eq!(groups.len(), 2);
    let real = groups
        .iter()
        .find(|g| g.admin_contact == Some(contact_id(&sam.chat, &alex.chat)))
        .unwrap();
    assert_eq!(real.name, "Real");
    sam.chat.join_group(real.id, NOW + 14).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 15);
    assert_eq!(alex.chat.groups().unwrap()[0].members.len(), 2);
    let _ = (g_alex, kim_at_sam);
}

#[test]
fn messages_written_before_a_session_works_wait_and_then_arrive() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    deliver(&mut [&mut alex, &mut sam], NOW + 8);
    let (group, _) = alex
        .chat
        .create_group("Two of us", &[sam_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 11);
    join(&mut sam.chat, NOW + 11);
    // Alex reads the answer and sends the roster; nothing from Alex can
    // reach Sam in the group yet, so it waits, sealed, in Alex's store.
    for out in sam.chat.outbox().unwrap() {
        alex.chat
            .receive(&out.mailbox, &out.envelope, NOW + 12)
            .unwrap();
        sam.chat.posted(out.id).unwrap();
    }
    let early = alex
        .chat
        .send_group(group, Body::Text("early".into()), NOW + 13)
        .unwrap();
    assert!(early.is_empty());
    assert_eq!(alex.chat.groups().unwrap()[0].waiting, 1);
    // Once the session works, it goes, and reads.
    let got = deliver(&mut [&mut alex, &mut sam], NOW + 14);
    assert_eq!(
        group_texts(&got),
        vec![(alex.chat.curve25519(), "early".to_string())]
    );
    assert_eq!(alex.chat.groups().unwrap()[0].waiting, 0);
}

#[test]
fn someone_removed_gets_nothing_more_and_can_send_nothing() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, g_kim]) = three_in_a_group();
    // Kim writes, but it is still on its way when Kim is removed.
    let late = kim
        .chat
        .send_group(g_kim, Body::Text("still here?".into()), NOW + 20)
        .unwrap();
    assert_eq!(late.len(), 2);
    for out in kim.chat.outbox().unwrap() {
        kim.chat.posted(out.id).unwrap();
    }
    let kim_group_box = mailbox_of(&kim.chat, g_kim);

    alex.chat
        .remove_from_group(g_alex, &kim.chat.curve25519(), NOW + 21)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 22);
    assert!(got.contains(&Received::GroupRemoved { group: g_kim }));
    assert_eq!(kim.chat.groups().unwrap()[0].state, GroupState::Removed);
    // Kim no longer reads the group's mailbox, and can't write to it.
    assert!(!kim.chat.inboxes(NOW + 22).unwrap().contains(&kim_group_box));
    assert!(matches!(
        kim.chat
            .send_group(g_kim, Body::Text("hello?".into()), NOW + 23),
        Err(MessagingError::GroupClosed)
    ));
    for chat in [&alex.chat, &sam.chat] {
        let group = &chat.groups().unwrap()[0];
        assert_eq!(group.members.len(), 2);
        assert!(group
            .members
            .iter()
            .all(|m| m.curve25519 != kim.chat.curve25519()));
    }
    // What Sam writes now goes to Alex alone: nothing sealed for Kim.
    let sent = sam
        .chat
        .send_group(g_sam, Body::Text("just us".into()), NOW + 24)
        .unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].mailbox, mailbox_of(&alex.chat, g_alex));
    // Kim's message from before, arriving late at either of them: their
    // session with Kim is gone, so it isn't read.
    for (chat, group) in [(&mut sam.chat, g_sam), (&mut alex.chat, g_alex)] {
        let mailbox = mailbox_of(chat, group);
        let to = late.iter().find(|o| o.mailbox == mailbox).unwrap();
        assert!(matches!(
            chat.receive(&to.mailbox, &to.envelope, NOW + 25),
            Err(MessagingError::BadMessage("decrypt"))
        ));
    }
}

#[test]
fn leaving_tells_the_admin_and_an_admin_leaving_closes_the_group() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, g_kim]) = three_in_a_group();
    kim.chat
        .send_group(g_kim, Body::Text("before".into()), NOW + 19)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 19);
    sam.chat.leave_group(g_sam, NOW + 20).unwrap();
    assert_eq!(sam.chat.groups().unwrap()[0].state, GroupState::Left);
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 21);
    assert!(got.contains(&Received::GroupUpdated { group: g_alex }));
    assert_eq!(kim.chat.groups().unwrap()[0].members.len(), 2);
    assert!(sam
        .chat
        .send_group(g_sam, Body::Text("x".into()), NOW + 22)
        .is_err());
    // The admin leaving closes it for everyone.
    alex.chat.leave_group(g_alex, NOW + 23).unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 24);
    assert!(got.contains(&Received::GroupRemoved { group: g_kim }));
    assert_eq!(alex.chat.groups().unwrap()[0].state, GroupState::Left);
    assert_eq!(kim.chat.groups().unwrap()[0].state, GroupState::Removed);
    // History stays, for those who left and those removed.
    for (chat, group) in [(&sam.chat, g_sam), (&kim.chat, g_kim), (&alex.chat, g_alex)] {
        let history = chat.group_messages(group, 10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].body, Body::Text("before".into()));
    }
}

#[test]
fn only_the_admin_says_who_is_in() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, _]) = three_in_a_group();
    // Sam and Kim become contacts; Sam then forges a roster for Alex's
    // group, without Alex in it, and one with Alex in it but Sam's word.
    let (kim_at_sam, sam_at_kim) = connect(&mut sam.chat, &mut kim.chat);
    deliver(&mut [&mut sam, &mut kim], NOW + 14);
    let group_id = sam.chat.groups().unwrap()[0].group_id;
    let members = sam
        .chat
        .load_group("id = ?1", &g_sam)
        .unwrap()
        .unwrap()
        .members
        .clone();
    for members in [
        members
            .iter()
            .filter(|m| m.curve25519 != alex.chat.curve25519())
            .cloned()
            .collect::<Vec<_>>(),
        members,
    ] {
        let forged = Body::GroupRoster {
            group: group_id,
            epoch: 99,
            name: "Mine now".into(),
            members,
        };
        let out = raw_send(&mut sam.chat, kim_at_sam, forged, NOW + 15);
        assert!(matches!(
            kim.chat.receive(&out.mailbox, &out.envelope, NOW + 16),
            Err(MessagingError::BadMessage("roster from someone else"))
        ));
    }
    // A second answer from Kim with another mailbox: refused; with the same
    // one, the roster is owed to Kim and goes with the next round, once.
    let alex_at_kim = kim.chat.groups().unwrap()[0].admin_contact.unwrap();
    let g_kim = kim.chat.groups().unwrap()[0].id;
    let other = Body::GroupJoin {
        group: group_id,
        inbox: [9; 32],
        version: 0,
        relays: vec![],
        addresses: vec![],
    };
    let out = raw_send(&mut kim.chat, alex_at_kim, other, NOW + 17);
    assert!(matches!(
        alex.chat.receive(&out.mailbox, &out.envelope, NOW + 18),
        Err(MessagingError::BadMessage("already in the group"))
    ));
    let again = Body::GroupJoin {
        group: group_id,
        inbox: mailbox_of(&kim.chat, g_kim),
        version: 0,
        relays: vec![],
        addresses: vec![],
    };
    let out = raw_send(&mut kim.chat, alex_at_kim, again, NOW + 18);
    assert_eq!(
        alex.chat
            .receive(&out.mailbox, &out.envelope, NOW + 19)
            .unwrap(),
        Received::Duplicate
    );
    assert!(alex.chat.outbox().unwrap().is_empty());
    let resent = alex.chat.group_upkeep(NOW + 20).unwrap();
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0].contact, contact_id(&alex.chat, &kim.chat));
    for o in alex.chat.outbox().unwrap() {
        alex.chat.posted(o.id).unwrap();
    }
    assert!(alex.chat.group_upkeep(NOW + 21).unwrap().is_empty());
    // Only the admin changes who is in.
    assert!(matches!(
        sam.chat
            .remove_from_group(g_sam, &kim.chat.curve25519(), NOW + 22),
        Err(MessagingError::NotGroupAdmin)
    ));
    assert!(matches!(
        sam.chat.add_to_group(g_sam, &[kim_at_sam], NOW + 22),
        Err(MessagingError::NotGroupAdmin)
    ));
    // The app sends text, nothing the core sends by itself; no group
    // message goes on a contact's session.
    let kim_at_alex = contact_id(&alex.chat, &kim.chat);
    assert!(alex
        .chat
        .send(kim_at_alex, Body::GroupLeave { group: group_id }, NOW + 23)
        .is_err());
    assert!(alex
        .chat
        .send_group(
            g_alex,
            Body::Paid {
                request_id: [1; 16],
                txid: "ab".repeat(32)
            },
            NOW + 23
        )
        .is_err());
    let link_hello = Body::LinkHello {
        group: group_id,
        name: "x".into(),
    };
    let out = raw_send(&mut kim.chat, sam_at_kim, link_hello, NOW + 24);
    assert!(matches!(
        sam.chat.receive(&out.mailbox, &out.envelope, NOW + 25),
        Err(MessagingError::BadMessage("unexpected group session"))
    ));
    // Everyone still sees the group as Alex made it.
    for chat in [&alex.chat, &sam.chat, &kim.chat] {
        let group = &chat.groups().unwrap()[0];
        assert_eq!(group.name, "Miners");
        assert_eq!(group.members.len(), 3);
    }
}

#[test]
fn an_older_roster_arriving_late_changes_nothing_and_someone_added_back_talks() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, _]) = three_in_a_group();
    // Two changes; Sam reads the second roster before the first.
    alex.chat
        .remove_from_group(g_alex, &kim.chat.curve25519(), NOW + 20)
        .unwrap();
    let first: Vec<Outgoing> = alex.chat.outbox().unwrap();
    for out in &first {
        alex.chat.posted(out.id).unwrap();
    }
    // Kim learns of it (the roster to Kim is delivered).
    let kim_box = kim.chat.inboxes(NOW + 21).unwrap();
    for out in first.iter().filter(|o| kim_box.contains(&o.mailbox)) {
        kim.chat
            .receive(&out.mailbox, &out.envelope, NOW + 21)
            .unwrap();
    }
    let kim_at_alex = contact_id(&alex.chat, &kim.chat);
    alex.chat
        .add_to_group(g_alex, &[kim_at_alex], NOW + 21)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 22);
    join(&mut kim.chat, NOW + 22);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 22);
    assert_eq!(sam.chat.groups().unwrap()[0].members.len(), 3);
    let sam_box = mailbox_of(&sam.chat, g_sam);
    let sam_contact_box = sam.chat.inboxes(NOW + 23).unwrap();
    let to_sam: Vec<&Outgoing> = first
        .iter()
        .filter(|o| sam_contact_box.contains(&o.mailbox) && o.mailbox != sam_box)
        .collect();
    assert_eq!(to_sam.len(), 1);
    assert_eq!(
        sam.chat
            .receive(&to_sam[0].mailbox, &to_sam[0].envelope, NOW + 23)
            .unwrap(),
        Received::Duplicate
    );
    assert_eq!(sam.chat.groups().unwrap()[0].members.len(), 3);
    // Kim, added back on a new mailbox, reads Sam, and Sam reads Kim: the
    // session made for Kim's old mailbox was made again.
    let g_kim = kim.chat.groups().unwrap()[0].id;
    sam.chat
        .send_group(g_sam, Body::Text("welcome back".into()), NOW + 24)
        .unwrap();
    kim.chat
        .send_group(g_kim, Body::Text("thanks".into()), NOW + 24)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 25);
    let texts = group_texts(&got);
    assert!(texts.contains(&(sam.chat.curve25519(), "welcome back".into())));
    assert!(texts.contains(&(kim.chat.curve25519(), "thanks".into())));
    assert_eq!(texts.len(), 4);
}

#[test]
fn a_roster_that_could_not_be_sent_goes_again() {
    let (mut alex, mut sam, mut kim, [g_alex, ..]) = three_in_a_group();
    // Kim's outbox at Alex is full, messages and what is about groups alike
    // (Kim's relays haven't taken anything). Messages piling up alone
    // wouldn't hold up a roster: those have a queue of their own (F-25).
    let kim_at_alex = contact_id(&alex.chat, &kim.chat);
    loop {
        match alex
            .chat
            .send(kim_at_alex, Body::Text("x".into()), NOW + 20)
        {
            Ok(_) => {}
            Err(MessagingError::OutboxFull) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let group_id = alex.chat.groups().unwrap()[0].group_id;
    loop {
        let tx = alex.chat.db.unchecked_transaction().unwrap();
        let queued = alex.chat.seal_and_queue(
            kim_at_alex,
            Body::GroupEpoch {
                group: group_id,
                epoch: 1,
            },
            NOW + 20,
        );
        tx.commit().unwrap();
        match queued {
            Ok(_) => {}
            Err(MessagingError::OutboxFull) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let waiting: Vec<i64> = alex.chat.outbox().unwrap().iter().map(|o| o.id).collect();
    alex.chat
        .remove_from_group(g_alex, &sam.chat.curve25519(), NOW + 21)
        .unwrap();
    // Only Sam was told; Kim is owed it, and gets it once there is room.
    let told = alex
        .chat
        .outbox()
        .unwrap()
        .into_iter()
        .filter(|o| !waiting.contains(&o.id))
        .count();
    assert_eq!(told, 1);
    assert!(alex.chat.group_upkeep(NOW + 22).unwrap().is_empty());
    for id in waiting {
        alex.chat.posted(id).unwrap();
    }
    assert_eq!(alex.chat.group_upkeep(NOW + 23).unwrap().len(), 1);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 24);
    assert_eq!(kim.chat.groups().unwrap()[0].members.len(), 2);
}

#[test]
fn one_member_out_of_reach_never_stops_the_group_and_is_reached_later() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, g_kim]) = three_in_a_group();
    // Of Sam and Kim, `low` starts their session. Both forget it, and
    // `high` replaces its fallback key twice without Alex hearing: `low`
    // starts again from a key `high` no longer has.
    let sam_low = sam.chat.curve25519() < kim.chat.curve25519();
    let ((low, g_low), (high, g_high)) = if sam_low {
        ((&mut sam, g_sam), (&mut kim, g_kim))
    } else {
        ((&mut kim, g_kim), (&mut sam, g_sam))
    };
    let group_id = low.chat.groups().unwrap()[0].group_id;
    let (low_key, high_key) = (low.chat.curve25519(), high.chat.curve25519());
    for (p, other) in [(&mut *low, high_key), (&mut *high, low_key)] {
        let tag = p.chat.member_tag(&group_id, &other);
        p.chat
            .db
            .execute(
                "DELETE FROM group_links WHERE member_tag = ?1",
                params![tag.to_vec()],
            )
            .unwrap();
    }
    let _ = g_high;
    for n in 1..=2u64 {
        high.chat
            .rotate_fallback_if_due(NOW + n * (FALLBACK_ROTATE_SECS + 10))
            .unwrap();
    }
    for o in high.chat.outbox().unwrap() {
        high.chat.posted(o.id).unwrap();
    }
    let later = NOW + 3 * FALLBACK_ROTATE_SECS;
    let starts = low.chat.group_upkeep(later).unwrap();
    let high_box = mailbox_of(&high.chat, g_high);
    let start = starts.iter().find(|o| o.mailbox == high_box).unwrap();
    assert!(matches!(
        high.chat.receive(&start.mailbox, &start.envelope, later),
        Err(MessagingError::BadMessage("not our fallback key"))
    ));
    for o in low.chat.outbox().unwrap() {
        low.chat.posted(o.id).unwrap();
    }
    // `low` writes more than can wait for `high`: every message still goes
    // to Alex, and the oldest 200 wait for `high`.
    let alex_box = mailbox_of(&alex.chat, g_alex);
    for i in 0..205 {
        let sent = low
            .chat
            .send_group(g_low, Body::Text(format!("{i}")), later + 1)
            .unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].mailbox, alex_box);
        for o in sent {
            low.chat.posted(o.id).unwrap();
        }
    }
    assert_eq!(low.chat.groups().unwrap()[0].waiting, 200);
    // `high`'s next key reaches Alex, whose roster then names it; `low`
    // starts again from it, and what waited arrives.
    high.chat
        .rotate_fallback_if_due(later + FALLBACK_ROTATE_SECS)
        .unwrap();
    let at = later + FALLBACK_ROTATE_SECS + 10;
    deliver(&mut [&mut alex, &mut sam, &mut kim], at);
    alex.chat.group_upkeep(at + 1).unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], at + 2);
    assert_eq!(group_texts(&got).len(), 200);
    let (low, high) = if sam_low {
        (&sam.chat, &kim.chat)
    } else {
        (&kim.chat, &sam.chat)
    };
    assert_eq!(low.groups().unwrap()[0].waiting, 0);
    assert!(high.groups().unwrap()[0].members.iter().all(|m| m.linked));
}

#[test]
fn a_session_from_someone_not_in_the_roster_waits_and_a_replay_is_refused() {
    let (_alex, mut sam, mut kim, [_, g_sam, g_kim]) = three_in_a_group();
    let sam_inbox = mailbox_of(&sam.chat, g_sam);
    let (_, sam_fallback) = sam.chat.own_fallback().unwrap().unwrap();
    // A stranger (not in the roster) starting a session at Sam's group
    // mailbox: kept for later, in case a roster naming them is on its way.
    let stranger = Account::new();
    let mut session = stranger
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(sam.chat.curve25519()),
            Curve25519PublicKey::from_bytes(sam_fallback),
        )
        .unwrap();
    let group_id = sam.chat.groups().unwrap()[0].group_id;
    let hello = sealed(
        &mut session,
        Body::LinkHello {
            group: group_id,
            name: "Mallory".into(),
        },
    );
    assert!(matches!(
        sam.chat.receive(&sam_inbox, &hello, NOW + 20),
        Err(MessagingError::Later)
    ));
    // The member who starts sessions starts one again; the other takes it
    // in place of the one before.
    let sam_low = sam.chat.curve25519() < kim.chat.curve25519();
    let ((low, g_low), (high, g_high)) = if sam_low {
        ((&mut sam, g_sam), (&mut kim, g_kim))
    } else {
        ((&mut kim, g_kim), (&mut sam, g_sam))
    };
    let high_inbox = mailbox_of(&high.chat, g_high);
    low.chat
        .db
        .execute("DELETE FROM group_links WHERE grp = ?1", params![g_low])
        .unwrap();
    let starts = low.chat.group_upkeep(NOW + 30).unwrap();
    let first = starts.iter().find(|o| o.mailbox == high_inbox).unwrap();
    assert_eq!(
        high.chat
            .receive(&first.mailbox, &first.envelope, NOW + 31)
            .unwrap(),
        Received::GroupLinked { group: g_high }
    );
    // Replayed once the copy is forgotten and that session gone (a relay
    // keeping it past our memory of it): refused.
    high.chat.db.execute("DELETE FROM seen", []).unwrap();
    high.chat
        .db
        .execute("DELETE FROM group_links WHERE grp = ?1", params![g_high])
        .unwrap();
    assert!(matches!(
        high.chat.receive(&first.mailbox, &first.envelope, NOW + 32),
        Err(MessagingError::BadMessage("session already started"))
    ));
}

#[test]
fn a_members_new_relays_reach_the_others_through_the_roster_at_most_every_ten_minutes() {
    let (mut alex, mut sam, mut kim, [_, g_sam, g_kim]) = three_in_a_group();
    set_pinned(&mut sam.chat, &["new.example:9333".to_string()], NOW + 20).unwrap();
    // Sam's answer goes to the admin again, with the group mailbox's
    // address there (ADR 0086 item 12), with Sam's next upkeep.
    sam.chat.group_upkeep(NOW + 20).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 21);
    // Due, but the last roster went less than ten minutes ago.
    assert!(alex.chat.group_upkeep(NOW + 22).unwrap().is_empty());
    let at = NOW + 13 + ROSTER_REFRESH_SECS;
    assert_eq!(alex.chat.group_upkeep(at).unwrap().len(), 2);
    deliver(&mut [&mut alex, &mut sam, &mut kim], at + 1);
    let kim_copy = kim.chat.load_group("id = ?1", &g_kim).unwrap().unwrap();
    assert_eq!(
        kim_copy.member(&sam.chat.curve25519()).unwrap().relays,
        vec!["new.example:9333".to_string()]
    );
    // Nothing changed since: nothing more.
    assert!(alex
        .chat
        .group_upkeep(at + 2 * ROSTER_REFRESH_SECS)
        .unwrap()
        .is_empty());
    // Kim writes to Sam on Sam's new relay.
    let sent = kim
        .chat
        .send_group(g_kim, Body::Text("there?".into()), at + 3)
        .unwrap();
    let sam_inbox = mailbox_of(&sam.chat, g_sam);
    let to_sam = sent.iter().find(|o| o.mailbox == sam_inbox).unwrap();
    assert_eq!(to_sam.relays, vec!["new.example:9333".to_string()]);
}

#[test]
fn groups_carry_on_after_reopening_the_store() {
    let (mut alex, mut sam, mut kim, [g_alex, ..]) = three_in_a_group();
    let path = sam._dir.path().join("chat.db");
    drop(std::mem::replace(
        &mut sam.chat,
        pinned_new(Chat::create(&sam._dir.path().join("other.db"), &[9; 32])).unwrap(),
    ));
    sam.chat = Chat::open(&path, &[2; 32]).unwrap();
    alex.chat
        .send_group(g_alex, Body::Text("still there".into()), NOW + 20)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 21);
    assert_eq!(group_texts(&got).len(), 2);
    let g_sam = sam.chat.groups().unwrap()[0].id;
    sam.chat
        .send_group(g_sam, Body::Text("yes".into()), NOW + 22)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 23);
    assert_eq!(group_texts(&got).len(), 2);
}

#[test]
fn a_group_holds_32_people_and_its_largest_roster_fits_one_envelope() {
    let mut alex = named(1, "Alex");
    // 32 contacts (made directly: only the count matters before sending).
    let tx = alex.chat.db.unchecked_transaction().unwrap();
    let mut contacts = Vec::new();
    for i in 0..32u8 {
        let c = alex
            .chat
            .upsert_contact(&[i + 1; 32], &[i + 1; 32], "", true, NOW)
            .unwrap();
        contacts.push(c.id);
    }
    tx.commit().unwrap();
    assert!(matches!(
        alex.chat.create_group("Too many", &contacts, NOW),
        Err(MessagingError::GroupFull)
    ));
    // The largest roster: 32 people, each with three relays of the longest
    // name, sealed as the first message of an Olm session (the larger
    // kind), fits a relay envelope and reads back.
    let relays: Vec<String> = (0..3)
        .map(|i| format!("{i}{}", "r".repeat(payload::MAX_RELAY_CHARS - 1)))
        .collect();
    let members: Vec<RosterMember> = (0..payload::MAX_GROUP_MEMBERS as u8)
        .map(|i| RosterMember {
            curve25519: [i; 32],
            ed25519: [i; 32],
            inbox: [i; 32],
            relays: relays.clone(),
            fallback: Some((u64::MAX, [i; 32])),
            addresses: Vec::new(),
        })
        .collect();
    let roster = Body::GroupRoster {
        group: [7; 16],
        epoch: u64::MAX,
        name: "\u{10348}".repeat(payload::MAX_GROUP_NAME_CHARS),
        members: members.clone(),
    };
    let (a, b) = (Account::new(), {
        let mut b = Account::new();
        b.generate_one_time_keys(1);
        b
    });
    let otk = *b.one_time_keys().values().next().unwrap();
    let mut session = a
        .create_outbound_session(SessionConfig::version_1(), b.curve25519_key(), otk)
        .unwrap();
    let envelope = sealed(&mut session, roster);
    assert_eq!(Envelope::from_bytes(&envelope).unwrap().kind, 0);
    assert!(envelope.len() <= keystead_wire::relay::MAX_RELAY_ENVELOPE);
    // One more member is refused.
    let mut too_many = members;
    too_many.push(RosterMember {
        curve25519: [200; 32],
        ed25519: [200; 32],
        inbox: [200; 32],
        relays: vec![],
        fallback: None,
        addresses: Vec::new(),
    });
    let payload = Payload {
        msg_id: [1; 16],
        sent_at: NOW,
        body: Body::GroupRoster {
            group: [7; 16],
            epoch: 1,
            name: String::new(),
            members: too_many,
        },
    };
    assert!(Payload::from_bytes(&payload.to_bytes()).is_err());
}

const ROSTER_REFRESH_SECS: u64 = 10 * 60;

// ---- M6b: groups in the backup (ADR 0045) ----

const DAY: u64 = 24 * 60 * 60;

/// [`three_in_a_group`], each with a home relay (what reconnecting after a
/// restore needs, ADR 0041).
fn three_on_relays() -> (Person, Person, Person, [i64; 3]) {
    let (mut alex, mut sam, mut kim) = (named(1, "Alex"), named(2, "Sam"), named(3, "Kim"));
    for (p, r) in [(&mut alex, "a:1"), (&mut sam, "s:1"), (&mut kim, "k:1")] {
        set_pinned(&mut p.chat, &[r.to_string()], NOW).unwrap();
    }
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let (kim_at_alex, _) = connect(&mut alex.chat, &mut kim.chat);
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 8);
    let (group, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex, kim_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 11);
    let ids = [
        group,
        join(&mut sam.chat, NOW + 12),
        join(&mut kim.chat, NOW + 12),
    ];
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 13);
    (alex, sam, kim, ids)
}

/// `who`'s backup (under keys from `key`).
fn backup_of(who: &Person, key: u8) -> Vec<u8> {
    who.chat.backup(&BackupKeys::from_seed(&[key; 64])).unwrap()
}

/// A backup restored into a new store: the person it becomes.
fn restore_from(sealed: &[u8], key: u8) -> Person {
    let keys = BackupKeys::from_seed(&[key; 64]);
    let dir = tempfile::tempdir().unwrap();
    let chat = pinned_restore(Chat::restore(
        &dir.path().join("chat.db"),
        &[key; 32],
        &keys,
        sealed,
    ))
    .unwrap();
    Person { _dir: dir, chat }
}

/// What the app does before each sync (reconnecting, group upkeep), then
/// delivery, for each time in `at`.
fn rounds(people: &mut [&mut Person], at: &[u64]) -> Vec<Received> {
    let mut got = Vec::new();
    for now in at {
        for p in people.iter_mut() {
            p.chat.reconnect(*now).unwrap();
            p.chat.group_upkeep(*now).unwrap();
        }
        got.extend(deliver(people, *now));
    }
    got
}

fn group_record(chat: &Chat, group: i64) -> crate::group::GroupRecord {
    chat.load_group("id = ?1", &group).unwrap().unwrap()
}

#[test]
fn a_member_restored_from_a_backup_rejoins_starting_every_session_itself() {
    let (mut alex, sam, kim, _) = three_on_relays();
    // The one with the higher key is restored: its session with the other
    // is one it would never start but for the restore.
    let sam_high = sam.chat.curve25519() > kim.chat.curve25519();
    let (high, mut low) = if sam_high { (sam, kim) } else { (kim, sam) };
    let mut high = restore_from(&backup_of(&high, 9), 9);
    let g_low = low.chat.groups().unwrap()[0].id;
    // Back as joining (no roster yet), reading its old group mailbox.
    let back = high.chat.groups().unwrap().remove(0);
    assert_eq!(
        (back.state, back.name.as_str()),
        (GroupState::Joining, "Miners")
    );
    let at = NOW + 100;
    rounds(
        &mut [&mut alex, &mut high, &mut low],
        &[at, at + DAY, at + 2 * DAY],
    );
    let back = high.chat.groups().unwrap().remove(0);
    assert_eq!(back.state, GroupState::Joined);
    assert_eq!(back.members.len(), 3);
    assert!(back.members.iter().all(|m| m.linked), "{back:?}");
    // Every member has a session: starting them all is over.
    assert!(!group_record(&high.chat, back.id).relinking());
    // Both ways, with the member who isn't a contact.
    let later = at + 4 * DAY;
    low.chat
        .send_group(g_low, Body::Text("hi".into()), later)
        .unwrap();
    high.chat
        .send_group(back.id, Body::Text("hi all".into()), later)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut high, &mut low], later + 1);
    let texts = group_texts(&got);
    assert!(texts.contains(&(low.chat.curve25519(), "hi".into())));
    assert_eq!(
        texts
            .iter()
            .filter(|(who, text)| *who == high.chat.curve25519() && text == "hi all")
            .count(),
        2
    );
}

#[test]
fn a_member_removed_after_their_backup_is_told_once_restored() {
    let (mut alex, sam, mut kim, [g_alex, ..]) = three_on_relays();
    let old = backup_of(&sam, 2);
    alex.chat
        .remove_from_group(g_alex, &sam.chat.curve25519(), NOW + 20)
        .unwrap();
    let mut sam_then = sam;
    deliver(&mut [&mut alex, &mut sam_then, &mut kim], NOW + 21);
    let mut sam = restore_from(&old, 2);
    let at = NOW + 100;
    rounds(&mut [&mut alex, &mut sam, &mut kim], &[at, at + DAY]);
    // Not left waiting to join: told they are out, and told nothing more.
    let back = sam.chat.groups().unwrap().remove(0);
    assert_eq!(back.state, GroupState::Removed);
    assert!(back.members.iter().all(|m| m.admin));
}

#[test]
fn an_admin_restored_from_an_old_backup_on_a_clock_behind_checks_first_then_wins() {
    let (alex, mut sam, mut kim, [g_alex, g_sam, g_kim]) = three_on_relays();
    let old = backup_of(&alex, 1);
    // Days later (by Alex's clock then), Kim is removed: Sam holds that
    // roster's epoch.
    let mut alex_then = alex;
    let later = NOW + 3 * DAY;
    alex_then
        .chat
        .remove_from_group(g_alex, &kim.chat.curve25519(), later)
        .unwrap();
    deliver(&mut [&mut alex_then, &mut sam, &mut kim], later);
    let held = group_record(&sam.chat, g_sam).epoch();
    assert!(held >= later);
    // Restored from the backup before that, on a computer whose clock is
    // behind: the group is as the backup had it, Kim in it, and held.
    let mut alex = restore_from(&old, 1);
    let back = alex.chat.groups().unwrap().remove(0);
    assert!(back.needs_check && back.admin);
    assert_eq!(back.members.len(), 3);
    let behind = NOW + 200;
    rounds(&mut [&mut alex, &mut sam, &mut kim], &[behind, behind + 60]);
    // Held: nothing went to the members (Sam still sees two, with no new
    // sessions from Alex), and nothing can be written to it.
    assert_eq!(sam.chat.groups().unwrap()[0].members.len(), 2);
    assert_eq!(group_record(&sam.chat, g_sam).epoch(), held);
    assert!(matches!(
        alex.chat
            .send_group(back.id, Body::Text("x".into()), behind),
        Err(MessagingError::GroupNeedsCheck)
    ));
    // The user checks, removing Kim again, and confirms.
    alex.chat
        .remove_from_group(back.id, &kim.chat.curve25519(), behind + 70)
        .unwrap();
    alex.chat.confirm_group(back.id, behind + 80).unwrap();
    // Its first roster is older than Sam's: Sam says which it holds, and
    // the next one goes past it.
    rounds(
        &mut [&mut alex, &mut sam, &mut kim],
        &[behind + 90, behind + 90 + DAY, behind + 90 + 2 * DAY],
    );
    assert!(group_record(&sam.chat, g_sam).epoch() > held);
    assert_eq!(kim.chat.groups().unwrap()[0].state, GroupState::Removed);
    for chat in [&alex.chat, &sam.chat] {
        let group = &chat.groups().unwrap()[0];
        assert_eq!(group.members.len(), 2);
        assert!(group.members.iter().all(|m| m.linked), "{group:?}");
    }
    let at = behind + 4 * DAY;
    sam.chat
        .send_group(g_sam, Body::Text("still here".into()), at)
        .unwrap();
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], at + 1);
    assert_eq!(
        group_texts(&got),
        vec![(sam.chat.curve25519(), "still here".to_string())]
    );
    let _ = g_kim;
}

#[test]
fn an_epoch_far_ahead_from_a_member_is_not_believed() {
    let (mut alex, mut sam, _kim, [g_alex, g_sam, _]) = three_on_relays();
    let before = group_record(&alex.chat, g_alex).epoch();
    let group_id = sam.chat.groups().unwrap()[0].group_id;
    let alex_at_sam = sam.chat.groups().unwrap()[0].admin_contact.unwrap();
    let far = Body::GroupEpoch {
        group: group_id,
        epoch: u64::MAX - 1,
    };
    let out = raw_send(&mut sam.chat, alex_at_sam, far, NOW + 20);
    assert_eq!(
        alex.chat
            .receive(&out.mailbox, &out.envelope, NOW + 21)
            .unwrap(),
        Received::Duplicate
    );
    assert_eq!(group_record(&alex.chat, g_alex).epoch(), before);
    let _ = g_sam;
}

#[test]
fn an_answer_that_was_lost_is_sent_again_the_next_day() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    deliver(&mut [&mut alex, &mut sam], NOW + 8);
    alex.chat
        .create_group("Two", &[sam_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 11);
    join(&mut sam.chat, NOW + 12);
    // The answer is lost on the way.
    for out in sam.chat.outbox().unwrap() {
        sam.chat.posted(out.id).unwrap();
    }
    assert!(sam.chat.group_upkeep(NOW + 60).unwrap().is_empty());
    assert_eq!(sam.chat.group_upkeep(NOW + 12 + DAY).unwrap().len(), 1);
    deliver(&mut [&mut alex, &mut sam], NOW + 13 + DAY);
    assert_eq!(sam.chat.groups().unwrap()[0].state, GroupState::Joined);
}

/// A backup with its groups part changed by `edit` (opened, as JSON), and
/// sealed again.
fn regrouped(
    keys: &BackupKeys,
    sealed: &[u8],
    edit: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    resealed(keys, sealed, |v| {
        let blob = hex::decode(v["groups"].as_str().unwrap()).unwrap();
        let plain = seal::open(&keys.container, BACKUP_GROUPS_AAD, &blob).unwrap();
        let mut groups: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        edit(&mut groups);
        let bytes = serde_json::to_vec(&groups).unwrap();
        v["groups"] =
            hex::encode(seal::seal(&keys.container, BACKUP_GROUPS_AAD, &bytes).unwrap()).into();
    })
}

/// A change made to a backup's groups part.
type Edit = dyn Fn(&mut serde_json::Value);

#[test]
fn a_backups_groups_are_checked_before_anything_is_written() {
    let (alex, _sam, _kim, _) = three_on_relays();
    let keys = BackupKeys::from_seed(&[1; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut n = 0;
    let mut restore = |backup: Vec<u8>| {
        n += 1;
        let path = dir.path().join(format!("{n}.db"));
        let result = pinned_restore(Chat::restore(&path, &[1; 32], &keys, &backup));
        (result, path)
    };
    let edits: Vec<Box<Edit>> = vec![
        Box::new(|g| *g = "x".into()),
        Box::new(|g| g[0]["inbox_key"] = "ab".into()),
        Box::new(|g| g[0]["epoch"] = "soon".into()),
        Box::new(|g| g[0]["extra"] = 1.into()),
        Box::new(|g| g[0]["name"] = "n".repeat(payload::MAX_GROUP_NAME_CHARS + 1).into()),
        // The same group twice.
        Box::new(|g| {
            let one = g[0].clone();
            g.as_array_mut().unwrap().push(one);
        }),
        // A member twice.
        Box::new(|g| {
            let m = g[0]["members"][0].clone();
            g[0]["members"].as_array_mut().unwrap().push(m);
        }),
        // A mailbox key used by two groups.
        Box::new(|g| {
            let mut other = g[0].clone();
            other["group"] = hex::encode([9u8; 16]).into();
            g.as_array_mut().unwrap().push(other);
        }),
        // More than 100 groups, each different.
        Box::new(|g| {
            let one = g[0].clone();
            let many: Vec<serde_json::Value> = (0..=MAX_GROUPS as u32)
                .map(|i| {
                    let mut x = one.clone();
                    x["group"] =
                        hex::encode([i.to_le_bytes(), [0; 4], [0; 4], [0; 4]].concat()).into();
                    x["inbox_key"] = hex::encode(
                        [
                            i.to_le_bytes(),
                            [1; 4],
                            [1; 4],
                            [1; 4],
                            [1; 4],
                            [1; 4],
                            [1; 4],
                            [1; 4],
                        ]
                        .concat(),
                    )
                    .into();
                    x["members"] = serde_json::Value::Array(Vec::new());
                    x
                })
                .collect();
            *g = many.into();
        }),
    ];
    for edit in edits {
        let (result, path) = restore(regrouped(&keys, &sealed, &*edit));
        assert!(matches!(result, Err(MessagingError::Corrupt(_))));
        // Refused before anything was written.
        assert!(!path.exists());
    }
    // A group run by someone the backup doesn't know, or one of ours that
    // doesn't list us at our mailbox: left out, the rest restored.
    let (stranger, _) = restore(regrouped(&keys, &sealed, |g| {
        g[0]["admin"] = hex::encode([9u8; 32]).into()
    }));
    assert!(stranger.unwrap().groups().unwrap().is_empty());
    let own = hex::encode(alex.chat.curve25519());
    let (unlisted, _) = restore(regrouped(&keys, &sealed, |g| {
        g[0]["members"]
            .as_array_mut()
            .unwrap()
            .retain(|m| m["curve"] != own.as_str())
    }));
    let unlisted = unlisted.unwrap();
    assert!(unlisted.groups().unwrap().is_empty());
    assert_eq!(unlisted.contacts().unwrap().len(), 2);
    // No mailbox key is ever in the backup's own JSON: only sealed.
    let inner = seal::open(&keys.container, BACKUP_AAD, &sealed).unwrap();
    let key = hex::encode(
        group_record(&alex.chat, alex.chat.groups().unwrap()[0].id).inbox_key_for_test(),
    );
    assert!(!String::from_utf8_lossy(&inner).contains(&key));
}

#[test]
fn groups_take_only_the_room_contacts_leave_and_the_backup_is_always_saved() {
    // Contacts at their largest, filling most of the backup.
    let contacts: Vec<BackupContact> = (0..200u32)
        .map(|n| {
            let relay = |r: u8| format!("{n:05}{r}{}:9333", "h".repeat(89));
            let mut curve = [1u8; 32];
            curve[..4].copy_from_slice(&n.to_le_bytes());
            BackupContact {
                curve,
                ed25519: [2; 32],
                name: "n".repeat(payload::MAX_NAME_CHARS),
                added: NOW,
                confirmed: true,
                relays: (NOW, vec![relay(1), relay(2), relay(3)]),
                reconnect: ReconnectInfo {
                    fallback: Some((NOW, [3; 32])),
                    inbox: Some([4; 32]),
                    told: 0,
                    last_again: 0,
                },
                inbox_book: (0, Vec::new(), Vec::new()),
            }
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let chat = Chat::build(
        &dir.path().join("chat.db"),
        &[1; 32],
        Account::new(),
        FIRST_IDENTITY,
        "",
        &(0, Vec::new()),
        &contacts,
        None,
        &[],
    )
    .unwrap();
    for n in 1..=40u8 {
        chat.test_group(n, 31).unwrap();
    }
    let keys = BackupKeys::from_seed(&[1; 64]);
    let chunks = chat.backup_chunks(&keys, NOW).unwrap();
    assert!(chunks.groups_left_out > 0);
    let sealed = chat.backup(&keys).unwrap();
    assert!(sealed.len() <= backup::MAX_BACKUP_BYTES);
    // With no contacts, more of them fit, within the groups' own cap.
    let alone = named(1, "Alex");
    for n in 1..=40u8 {
        alone.chat.test_group(n, 31).unwrap();
    }
    let (kept, left_out) = alone.chat.backup_groups(usize::MAX).unwrap();
    assert!(left_out < chunks.groups_left_out);
    assert!(kept.len() <= crate::group::GROUP_BACKUP_BYTES);
}

/// A first message to `chat`'s mailbox for its one group from a stranger
/// (a throwaway identity, not in the roster), as anyone who learned the
/// mailbox can make one.
fn stranger_link_hello(chat: &Chat) -> Vec<u8> {
    link_hello_from(&Account::new(), chat)
}

/// A first message to `chat`'s mailbox for its one group from `from`'s
/// identity key, on a new session each time.
fn link_hello_from(from: &Account, chat: &Chat) -> Vec<u8> {
    let (_, fallback) = chat.own_fallback().unwrap().unwrap();
    let mut session = from
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(chat.curve25519()),
            Curve25519PublicKey::from_bytes(fallback),
        )
        .unwrap();
    let group = chat.groups().unwrap()[0].group_id;
    sealed(
        &mut session,
        Body::LinkHello {
            group,
            name: "Mallory".into(),
        },
    )
}

/// Pentest F-22: first messages from strangers on a group mailbox were all
/// left on the relay to read later, and never acknowledged, so junk kept
/// the mailbox full for 30 days. Now only a few are left, and not for long;
/// the rest are refused (and so acknowledged by the sync engine). Here each
/// comes from a new identity key, so the mailbox's overall bound applies.
#[test]
fn a_stranger_leaves_only_a_few_first_messages_for_later_and_not_for_long() {
    let (_alex, mut sam, _kim, [_, g_sam, _]) = three_in_a_group();
    let inbox = mailbox_of(&sam.chat, g_sam);
    let max = usize::try_from(crate::MAX_LATER_PER_MAILBOX).unwrap();
    let junk: Vec<Vec<u8>> = (0..max + 4)
        .map(|_| stranger_link_hello(&sam.chat))
        .collect();
    let at = NOW + 20;
    for (i, envelope) in junk.iter().enumerate() {
        let result = sam.chat.receive(&inbox, envelope, at);
        if i < max {
            assert!(
                matches!(result, Err(MessagingError::Later)),
                "{i}: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(MessagingError::BadMessage(_))),
                "{i}: {result:?}"
            );
        }
    }
    // One left for later is still left (it takes no second place), until it
    // has waited long enough; then it is refused too, and its place frees.
    assert!(matches!(
        sam.chat.receive(&inbox, &junk[0], at + 60),
        Err(MessagingError::Later)
    ));
    let done = at + crate::LATER_KEPT_SECS;
    assert!(matches!(
        sam.chat.receive(&inbox, &junk[0], done),
        Err(MessagingError::BadMessage(_))
    ));
    assert!(matches!(
        sam.chat
            .receive(&inbox, &stranger_link_hello(&sam.chat), done),
        Err(MessagingError::Later)
    ));
}

/// Review of F-22: with one cap per mailbox, junk from one stranger held
/// every place, so a new member's real first message (sent before Sam has
/// the roster naming them) was refused, acknowledged and lost. Now one
/// identity key holds only a few places; another's first message is still
/// kept for later.
#[test]
fn junk_from_one_stranger_does_not_crowd_out_a_new_members_first_message() {
    let (_alex, mut sam, _kim, [_, g_sam, _]) = three_in_a_group();
    let inbox = mailbox_of(&sam.chat, g_sam);
    let per_sender = usize::try_from(crate::MAX_LATER_PER_SENDER).unwrap();
    let mallory = Account::new();
    let at = NOW + 20;
    for i in 0..usize::try_from(crate::MAX_LATER_PER_MAILBOX).unwrap() + 4 {
        let result = sam
            .chat
            .receive(&inbox, &link_hello_from(&mallory, &sam.chat), at);
        if i < per_sender {
            assert!(
                matches!(result, Err(MessagingError::Later)),
                "{i}: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(MessagingError::BadMessage(_))),
                "{i}: {result:?}"
            );
        }
    }
    // A new member, not yet in the roster Sam holds: left for later, not lost.
    let newcomer = Account::new();
    let first = link_hello_from(&newcomer, &sam.chat);
    assert!(matches!(
        sam.chat.receive(&inbox, &first, at + 1),
        Err(MessagingError::Later)
    ));
    // And Mallory still gets no more.
    assert!(matches!(
        sam.chat
            .receive(&inbox, &link_hello_from(&mallory, &sam.chat), at + 2),
        Err(MessagingError::BadMessage(_))
    ));
}

/// Pentest F-25: a member's `GroupEpoch` made the admin send the roster to
/// everyone, each time, in the message queue, so ~160 of them filled the
/// admin's outbox. Now each is answered to its sender alone, only for an
/// epoch past the admin's, in a small queue of its own; the rest of the
/// group gets the new epoch with the next refresh, at most every ten
/// minutes.
#[test]
fn a_members_epochs_are_answered_to_them_alone_in_a_queue_of_their_own() {
    let (mut alex, mut sam, kim, [g_alex, ..]) = three_in_a_group();
    for o in alex.chat.outbox().unwrap() {
        alex.chat.posted(o.id).unwrap();
    }
    let group_id = sam.chat.groups().unwrap()[0].group_id;
    let alex_at_sam = sam.chat.groups().unwrap()[0].admin_contact.unwrap();
    let (sam_at_alex, kim_at_alex) = (
        contact_id(&alex.chat, &sam.chat),
        contact_id(&alex.chat, &kim.chat),
    );
    let at = NOW + 20;
    for n in 0..60u64 {
        let epoch = group_record(&alex.chat, g_alex).epoch() + 1 + n;
        let out = raw_send(
            &mut sam.chat,
            alex_at_sam,
            Body::GroupEpoch {
                group: group_id,
                epoch,
            },
            at,
        );
        assert_eq!(
            alex.chat.receive(&out.mailbox, &out.envelope, at).unwrap(),
            Received::Duplicate
        );
    }
    let queued = alex.chat.outbox().unwrap();
    assert!(queued.iter().all(|o| o.contact == sam_at_alex));
    assert_eq!(
        queued.len(),
        usize::try_from(crate::MAX_CONTROL_PER_CONTACT).unwrap()
    );
    // The epoch Alex holds now, said again: nothing.
    let held = group_record(&alex.chat, g_alex).epoch();
    let out = raw_send(
        &mut sam.chat,
        alex_at_sam,
        Body::GroupEpoch {
            group: group_id,
            epoch: held,
        },
        at,
    );
    alex.chat.receive(&out.mailbox, &out.envelope, at).unwrap();
    assert_eq!(alex.chat.outbox().unwrap().len(), queued.len());
    // Alex still writes to both.
    alex.chat
        .send(kim_at_alex, Body::Text("hi Kim".into()), at + 1)
        .unwrap();
    alex.chat
        .send(sam_at_alex, Body::Text("hi Sam".into()), at + 1)
        .unwrap();
    // Kim gets the new epoch with the next refresh: not before ten minutes
    // since the last roster went to everyone (at NOW + 13), however many
    // epochs Sam sends.
    let to_kim = |out: &[Outgoing]| out.iter().filter(|o| o.contact == kim_at_alex).count();
    assert_eq!(to_kim(&alex.chat.group_upkeep(at + 2).unwrap()), 0);
    let refresh = NOW + 13 + ROSTER_REFRESH_SECS;
    assert_eq!(to_kim(&alex.chat.group_upkeep(refresh).unwrap()), 1);
    assert_eq!(to_kim(&alex.chat.group_upkeep(refresh + 1).unwrap()), 0);
}
