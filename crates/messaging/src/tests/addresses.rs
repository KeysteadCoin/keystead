//! A mailbox key per relay (ADR 0086 items 12 and 13): people on pretend
//! relays, each with a salt, where an envelope reaches only whoever fetches
//! the address it was posted at on that relay.

use super::*;
use crate::group::GROUP_MOVE_OVERLAP_SECS;

/// A pretend relay's salt.
fn salt(relay: &str) -> [u8; 32] {
    Hash256::sha256(relay.as_bytes()).0
}

/// Someone whose home relays `on` are set and pinned (as a first sync
/// round pins them).
fn on_relays(key: u8, name: &str, on: &[&str]) -> Person {
    let mut p = named(key, name);
    p.chat.set_relays(&relays(on), NOW).unwrap();
    for r in on {
        p.chat.pin_relay(r, salt(r)).unwrap();
    }
    p
}

/// Delivers everyone's outbox as relays would, round after round until
/// nothing moves: each envelope reaches whoever fetches the address it was
/// posted at on that relay, if it is one of their home relays. What can't
/// be read yet stays; copies are left out.
fn by_relay(people: &mut [&mut Person], at: u64) -> Vec<Result<Received, MessagingError>> {
    let mut got = Vec::new();
    for _ in 0..20 {
        let mut moved = false;
        for i in 0..people.len() {
            for out in people[i].chat.outbox().unwrap() {
                // Left where it is while it can't be read yet (a member's
                // first message before the roster naming them), as a relay
                // keeps it.
                let mut later = false;
                assert_eq!(out.relays.len(), out.addresses.len());
                for (relay, address) in out.relays.iter().zip(&out.addresses) {
                    for reader in people.iter_mut() {
                        if !reader.chat.relays().unwrap().contains(relay) {
                            continue;
                        }
                        let proofs = reader
                            .chat
                            .inbox_proofs(relay, &salt(relay), &[0; 32], at)
                            .unwrap();
                        let Some(p) = proofs.iter().find(|p| p.address == *address) else {
                            continue;
                        };
                        match reader.chat.receive(&p.mailbox, &out.envelope, at) {
                            Ok(Received::Duplicate) => {}
                            Err(MessagingError::Later) => later = true,
                            other => got.push(other),
                        }
                    }
                }
                if later {
                    continue;
                }
                moved = true;
                people[i].chat.posted(out.id).unwrap();
            }
        }
        if !moved {
            return got;
        }
    }
    panic!("still delivering after 20 rounds");
}

/// [`by_relay`], where every read must work.
fn deliver(people: &mut [&mut Person], at: u64) -> Vec<Received> {
    by_relay(people, at)
        .into_iter()
        .map(Result::unwrap)
        .collect()
}

/// `inviter` invites `invitee`, who accepts; delivered by relay until
/// connected. Returns each one's ID for the other.
fn connect_by_relay(inviter: &mut Person, invitee: &mut Person, at: u64) -> (i64, i64) {
    let invite = inviter.chat.new_invite(at, 3_600).unwrap();
    let invite = Invite::from_link(&invite.to_link()).unwrap();
    let (inviter_at_invitee, _) = invitee.chat.accept_invite(&invite, at + 1).unwrap();
    deliver(&mut [inviter, invitee], at + 2);
    let invitee_at_inviter = inviter
        .chat
        .contacts()
        .unwrap()
        .iter()
        .find(|c| c.curve25519 == invitee.chat.curve25519())
        .unwrap()
        .id;
    (invitee_at_inviter, inviter_at_invitee)
}

/// The addresses `chat` fetches on `relay` at `at`, by mailbox handle.
fn fetched_on(chat: &Chat, relay: &str, at: u64) -> Vec<([u8; 32], [u8; 32])> {
    chat.inbox_proofs(relay, &salt(relay), &[0; 32], at)
        .unwrap()
        .iter()
        .map(|p| (p.mailbox, p.address))
        .collect()
}

#[test]
fn each_mailbox_has_an_address_per_relay_that_no_other_relay_can_compute() {
    let mut alex = on_relays(1, "Alex", &["a1:1", "a2:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    // The invite names its mailbox's address on each of Alex's relays: two
    // different ones, neither the handle.
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    assert_eq!(invite.addresses.len(), 2);
    assert_ne!(invite.addresses[0], invite.addresses[1]);
    assert!(!invite.addresses.contains(&invite.mailbox));
    let (sam_at_alex, alex_at_sam) = connect_by_relay(&mut alex, &mut sam, NOW);
    let m = text(&mut alex.chat, sam_at_alex, "hi Sam", NOW + 5);
    assert_eq!(m.addresses.len(), 1);
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], NOW + 6)),
        ["hi Sam"]
    );
    let back = text(&mut sam.chat, alex_at_sam, "hi Alex", NOW + 7);
    // Sam posts to Alex's session mailbox at its address on each relay.
    assert_eq!(back.relays, relays(&["a1:1", "a2:1"]));
    let on_a1 = fetched_on(&alex.chat, "a1:1", NOW + 8);
    let on_a2 = fetched_on(&alex.chat, "a2:1", NOW + 8);
    assert!(on_a1.iter().any(|(_, a)| *a == back.addresses[0]));
    assert!(on_a2.iter().any(|(_, a)| *a == back.addresses[1]));
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], NOW + 8)),
        ["hi Alex"]
    );
    // Nothing is fetched at a handle: no older wallet was given one.
    assert!(on_a1.iter().all(|(handle, a)| handle != a));
    // A relay sees the keys in Alex's proofs there (pentest F-23). From
    // them it computes no ID of Alex's on the other relay.
    let ids_on_a2: Vec<[u8; 32]> = on_a2
        .iter()
        .map(|(_, a)| keystead_wire::relay::relay_id(&salt("a2:1"), a))
        .collect();
    for p in alex
        .chat
        .inbox_proofs("a1:1", &salt("a1:1"), &[9; 32], NOW + 8)
        .unwrap()
    {
        let computed = keystead_wire::relay::relay_id(
            &salt("a2:1"),
            &keystead_wire::relay::mailbox_address(&p.proof.public),
        );
        assert!(!ids_on_a2.contains(&computed));
    }
    // A message naming one of Alex's addresses on a relay as the sender's
    // own mailbox is refused: Alex's messages would come back to Alex.
    let record = &alex.chat.session_records("1 = 1", &0).unwrap()[0];
    let mut session = sam
        .chat
        .load_session(&sam.chat.session_records("1 = 1", &0).unwrap()[0])
        .unwrap();
    let theirs = sealed(
        &mut session,
        Body::Relays {
            version: NOW + 100,
            relays: relays(&["s1:1"]),
            addresses: vec![back.addresses[0]],
        },
    );
    assert!(matches!(
        alex.chat.receive(&record.handle(), &theirs, NOW + 9),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
}

/// An older wallet's invite: one address for its mailbox on every relay,
/// none per relay.
fn older_invite(alex: &mut Person) -> Invite {
    let mut invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    invite.addresses.clear();
    invite.signature = alex
        .chat
        .account
        .sign(invite.signed_message().as_slice())
        .to_bytes();
    let invite = Invite::from_link(&invite.to_link()).unwrap();
    assert!(invite.addresses.is_empty());
    invite
}

/// ADR 0086 item 12: since the public testnet the single-address form is
/// no longer read. An older wallet's invite is refused, saying why, and
/// nothing is kept of it.
#[test]
fn an_older_wallets_invite_is_refused() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let invite = older_invite(&mut alex);
    assert!(matches!(
        sam.chat.accept_invite(&invite, NOW + 1),
        Err(MessagingError::OldInvite)
    ));
    assert!(sam.chat.contacts().unwrap().is_empty());
    assert!(sam.chat.session_records("1 = 1", &0).unwrap().is_empty());
    assert!(sam.chat.outbox().unwrap().is_empty());
}

/// ADR 0086 item 12: a hello naming no addresses (an older wallet's) is
/// refused, and leaves no contact, session or welcome behind.
#[test]
fn an_older_wallets_hello_is_refused() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    let invite = Invite::from_link(&invite.to_link()).unwrap();
    // Sam's hello, with its addresses taken out as an older wallet's has
    // none: sealed again on a fresh session to Alex's invite keys.
    let mut session = sam
        .chat
        .account
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(invite.curve25519),
            Curve25519PublicKey::from_bytes(invite.one_time_key),
        )
        .unwrap();
    let ed25519 = sam.chat.ed25519();
    let hello = Payload {
        msg_id: [7; 16],
        sent_at: NOW + 1,
        body: Body::Hello {
            ed25519,
            signature: sam
                .chat
                .account
                .sign(invite::hello_message(&sam.chat.curve25519(), &ed25519))
                .to_bytes(),
            name: "Sam".into(),
            inviter_ed25519: invite.ed25519,
            inbox: [9; 32],
            relays_version: 1,
            relays: relays(&["s1:1"]),
            addresses: Vec::new(),
        },
    };
    let envelope = encrypt(&mut session, &hello).unwrap();
    assert!(matches!(
        alex.chat.receive(&invite.mailbox, &envelope, NOW + 2),
        Err(MessagingError::BadMessage(why)) if why == OLDER_FIRST_MESSAGE
    ));
    assert!(alex.chat.contacts().unwrap().is_empty());
    assert!(alex.chat.session_records("1 = 1", &0).unwrap().is_empty());
    assert!(alex.chat.outbox().unwrap().is_empty());
    // Nothing of the invite was used up: Sam's own hello, naming its
    // addresses, connects the two.
    sam.chat.accept_invite(&invite, NOW + 3).unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 4);
    assert_eq!(alex.chat.contacts().unwrap().len(), 1);
    assert!(sam.chat.contacts().unwrap()[0].confirmed);
}

/// Sam accepts Alex's invite; returns Sam's hello and the address Sam
/// reads the answer at.
fn hello_to(alex: &mut Person, sam: &mut Person) -> (Outgoing, [u8; 32]) {
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    let invite = Invite::from_link(&invite.to_link()).unwrap();
    let (_, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    let record = sam.chat.session_records("1 = 1", &0).unwrap().remove(0);
    (hello, seal::mailbox_address(&record.in_key))
}

/// An older wallet's welcome (no addresses), from `alex` on the session
/// `hello` started.
fn older_welcome(alex: &mut Person, hello: &Outgoing) -> Vec<u8> {
    let envelope = Envelope::from_bytes(&hello.envelope).unwrap();
    let OlmMessage::PreKey(prekey) =
        OlmMessage::from_parts(usize::from(envelope.kind), &envelope.body).unwrap()
    else {
        panic!("a hello starts a session")
    };
    let mut session = alex
        .chat
        .account
        .create_inbound_session(SessionConfig::version_1(), prekey.identity_key(), &prekey)
        .unwrap()
        .session;
    let welcome = Payload {
        msg_id: [5; 16],
        sent_at: NOW + 2,
        body: Body::Welcome {
            name: "Alex".into(),
            inbox: [6; 32],
            relays_version: 1,
            relays: relays(&["a1:1"]),
            addresses: Vec::new(),
        },
    };
    encrypt(&mut session, &welcome).unwrap()
}

/// ADR 0086 item 12: an older wallet's welcome to a new session is
/// refused, and the session and contact are left as they were (still
/// waiting, unconfirmed, unnamed).
#[test]
fn an_older_wallets_welcome_is_refused_and_changes_nothing() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let (hello, mailbox) = hello_to(&mut alex, &mut sam);
    let before = sam.chat.session_records("1 = 1", &0).unwrap();
    assert!(!before[0].legacy);
    let contact = sam.chat.contacts().unwrap().remove(0);
    let welcome = older_welcome(&mut alex, &hello);
    assert!(matches!(
        sam.chat.receive(&mailbox, &welcome, NOW + 3),
        Err(MessagingError::BadMessage(why)) if why == OLDER_FIRST_MESSAGE
    ));
    let after = sam.chat.session_records("1 = 1", &0).unwrap();
    assert_eq!(after.len(), 1);
    assert!(!after[0].welcomed && !after[0].proven && !after[0].legacy);
    assert_eq!(after[0].mailbox_out, before[0].mailbox_out);
    let now = sam.chat.contacts().unwrap().remove(0);
    assert!(!now.confirmed);
    assert_eq!(now.name, contact.name);
    assert_ne!(now.name, "Alex");
}

/// Review (ADR 0086 item 12): a session made before this release, still
/// waiting for an older wallet's welcome, already speaks the older form
/// and still takes it, so that contact isn't stranded.
#[test]
fn a_waiting_older_session_still_takes_an_older_wallets_welcome() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let (hello, mailbox) = hello_to(&mut alex, &mut sam);
    // As the migration marks a session from an older store.
    let mut record = sam.chat.session_records("1 = 1", &0).unwrap().remove(0);
    record.legacy = true;
    record.offered = false;
    sam.chat.save_record(&record).unwrap();
    let welcome = older_welcome(&mut alex, &hello);
    assert!(matches!(
        sam.chat.receive(&mailbox, &welcome, NOW + 3),
        Ok(Received::Welcome { .. })
    ));
    let after = sam.chat.session_records("1 = 1", &0).unwrap();
    assert!(after[0].welcomed && after[0].legacy);
    let contact = sam.chat.contacts().unwrap().remove(0);
    assert!(contact.confirmed);
    assert_eq!(contact.name, "Alex");
}

#[test]
fn mailboxes_are_named_on_pinned_relays_only_and_never_at_the_handle() {
    // No relay pinned yet (none answered): nowhere to name a mailbox, so
    // no invite, rather than one naming the handle.
    let mut alex = named(1, "Alex");
    alex.chat
        .set_relays(&relays(&["a1:1", "a2:1"]), NOW)
        .unwrap();
    alex.chat.save_pins(&[]).unwrap();
    assert!(matches!(
        alex.chat.new_invite(NOW, 3_600),
        Err(MessagingError::RelaysNotReady)
    ));
    // One pinned (the other quiet, perhaps a hostile relay holding up the
    // pins): the invite names that one, at its address there.
    alex.chat.pin_relay("a1:1", salt("a1:1")).unwrap();
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    assert_eq!(invite.relays, relays(&["a1:1"]));
    assert!(!invite.addresses.contains(&invite.mailbox));
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let (_, alex_at_sam) = connect_by_relay(&mut alex, &mut sam, NOW);
    // Nothing of Alex's is read at a handle, on either relay.
    for relay in ["a1:1", "a2:1"] {
        assert!(fetched_on(&alex.chat, relay, NOW + 3)
            .iter()
            .all(|(h, a)| h != a));
    }
    let before = text(&mut sam.chat, alex_at_sam, "on a1", NOW + 3);
    assert_eq!(before.relays, relays(&["a1:1"]));
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], NOW + 3)),
        ["on a1"]
    );
    // Not all pinned: nothing named again yet.
    assert_eq!(alex.chat.announce_if_due(NOW + 4).unwrap(), 0);
    // a2 pinned: Sam is told the session mailbox's address there too, once.
    alex.chat.pin_relay("a2:1", salt("a2:1")).unwrap();
    assert_eq!(alex.chat.announce_if_due(NOW + 4).unwrap(), 1);
    assert_eq!(alex.chat.announce_if_due(NOW + 4).unwrap(), 0);
    let got = deliver(&mut [&mut alex, &mut sam], NOW + 5);
    assert!(got.contains(&Received::Relays {
        contact: alex_at_sam
    }));
    let after = text(&mut sam.chat, alex_at_sam, "on both", NOW + 6);
    assert_eq!(after.relays, relays(&["a1:1", "a2:1"]));
    assert!(!after.addresses.contains(&after.mailbox));
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], NOW + 7)),
        ["on both"]
    );
}

/// Our session mailbox's handle (the first session's).
fn change_handle(chat: &Chat) -> [u8; 32] {
    chat.session_records("1 = 1", &0).unwrap()[0].handle()
}

#[test]
fn a_restore_starts_again_at_each_contacts_address_on_each_relay() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1", "s2:1"]);
    connect_by_relay(&mut alex, &mut sam, NOW);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut again = Person {
        chat: pinned_restore(Chat::restore(
            &dir.path().join("again.db"),
            &[9; 32],
            &keys,
            &sealed,
        ))
        .unwrap(),
        _dir: dir,
    };
    again.chat.pin_relay("a1:1", salt("a1:1")).unwrap();
    // "Again" goes to Sam's mailbox for Alex at its address on each relay,
    // as the backup kept them.
    let out = again.chat.reconnect(NOW + 10).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].relays, relays(&["s1:1", "s2:1"]));
    assert!(out[0].addresses.iter().all(|a| *a != out[0].mailbox));
    let got = deliver(&mut [&mut again, &mut sam], NOW + 11);
    assert!(got
        .iter()
        .any(|r| matches!(r, Received::Contact { again: true, .. })));
}

#[test]
fn a_group_mailbox_moves_when_someone_leaves_and_the_old_one_is_read_for_48_hours() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let mut kim = on_relays(3, "Kim", &["k1:1"]);
    let (sam_at_alex, _) = connect_by_relay(&mut alex, &mut sam, NOW);
    let (kim_at_alex, _) = connect_by_relay(&mut alex, &mut kim, NOW);
    let (g_alex, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex, kim_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 11);
    let ids = |chat: &Chat| chat.groups().unwrap()[0].id;
    let g_sam = ids(&sam.chat);
    let g_kim = ids(&kim.chat);
    sam.chat.join_group(g_sam, NOW + 12).unwrap();
    kim.chat.join_group(g_kim, NOW + 12).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 13);
    let member = |chat: &Chat, group: i64, of: &Chat| -> RosterMember {
        chat.load_group("id = ?1", &group)
            .unwrap()
            .unwrap()
            .member(&of.curve25519())
            .unwrap()
            .clone()
    };
    // Everyone names their group mailbox's address on their relay.
    let sam_before = member(&kim.chat, g_kim, &sam.chat);
    assert_eq!(sam_before.addresses.len(), 1);
    assert_ne!(sam_before.addresses[0], sam_before.inbox);
    let alex_before = member(&kim.chat, g_kim, &alex.chat);
    let hello = alex
        .chat
        .send_group(g_alex, Body::Text("all three".into()), NOW + 14)
        .unwrap();
    assert_eq!(hello.len(), 2);
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 14);
    assert_eq!(
        got.iter()
            .filter(|r| matches!(r, Received::GroupMessage { .. }))
            .count(),
        2
    );

    // Kim is removed: Alex's mailbox moves at once, Sam's as Sam reads the
    // roster, and Sam's answer names where it is now.
    let at = NOW + 100;
    alex.chat
        .remove_from_group(g_alex, &kim.chat.curve25519(), at)
        .unwrap();
    // Before anything is delivered: Alex's roster still has Sam's old
    // address, and what Alex writes now goes there.
    let early = alex
        .chat
        .send_group(g_alex, Body::Text("before Sam moves".into()), at)
        .unwrap();
    assert_eq!(early[0].addresses, sam_before.addresses);
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], at + 1);
    // Sam still reads the old address: the message arrives.
    assert!(got.iter().any(|r| matches!(
        r,
        Received::GroupMessage { message, .. } if message.body == Body::Text("before Sam moves".into())
    )));
    assert!(got
        .iter()
        .any(|r| matches!(r, Received::GroupRemoved { group } if *group == g_kim)));
    // Kim learned only that they are out: not where anyone's mailbox is now.
    let kim_view = kim.chat.load_group("id = ?1", &g_kim).unwrap().unwrap();
    assert_eq!(kim_view.members.len(), 1);
    assert!(kim_view.members[0].addresses.is_empty());
    // Sam's mailbox: fetched at the new address and, for 48 hours, the old.
    let sam_handle = sam_before.inbox;
    let on_s1 = |chat: &Chat, at: u64| -> Vec<[u8; 32]> {
        fetched_on(chat, "s1:1", at)
            .into_iter()
            .filter(|(h, _)| *h == sam_handle)
            .map(|(_, a)| a)
            .collect()
    };
    let now_fetched = on_s1(&sam.chat, at + 2);
    assert_eq!(now_fetched.len(), 2);
    assert!(now_fetched.contains(&sam_before.addresses[0]));
    let sam_new = *now_fetched
        .iter()
        .find(|a| **a != sam_before.addresses[0])
        .unwrap();
    // Alex took Sam's answer; the roster with it goes with the next
    // refresh (at most every 10 minutes).
    let at = at + 10 * 60;
    alex.chat.group_upkeep(at).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], at);
    assert_eq!(
        member(&alex.chat, g_alex, &sam.chat).addresses,
        vec![sam_new]
    );
    assert_eq!(
        member(&sam.chat, g_sam, &alex.chat).inbox,
        alex_before.inbox
    );
    assert_ne!(
        member(&sam.chat, g_sam, &alex.chat).addresses,
        alex_before.addresses
    );
    // Neither new address is anything Kim was ever told.
    assert!(!kim_view
        .members
        .iter()
        .chain([&sam_before, &alex_before])
        .any(|m| m.addresses.contains(&sam_new)));
    let late = alex
        .chat
        .send_group(g_alex, Body::Text("after".into()), at + 1)
        .unwrap();
    assert_eq!(late[0].addresses, vec![sam_new]);
    let got = deliver(&mut [&mut alex, &mut sam, &mut kim], at + 2);
    assert!(got.iter().any(|r| matches!(
        r,
        Received::GroupMessage { message, .. } if message.body == Body::Text("after".into())
    )));
    // 48 hours after Sam moved, the old address is no longer read: what
    // Kim knows of Sam's mailbox leads nowhere.
    let moved_at = NOW + 101;
    assert_eq!(
        on_s1(&sam.chat, moved_at + GROUP_MOVE_OVERLAP_SECS - 1).len(),
        2
    );
    assert_eq!(
        on_s1(&sam.chat, moved_at + GROUP_MOVE_OVERLAP_SECS),
        vec![sam_new]
    );
}

/// `p`'s store, as a store from before ADR 0086 item 12 (no address book),
/// opened again.
fn as_from_before(p: Person, key: u8) -> Person {
    let Person { _dir: dir, chat } = p;
    drop(chat);
    let path = dir.path().join("chat.db");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TABLE mailbox_book; DROP TABLE book_addresses;
             DROP TABLE own_addresses; DROP TABLE exposed_on;",
        )
        .unwrap();
    }
    let chat = Chat::open(&path, &[key; 32]).unwrap();
    Person { _dir: dir, chat }
}

#[test]
fn a_migrated_pair_speaks_the_older_form_then_both_move_to_addresses() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let (sam_at_alex, alex_at_sam) = connect_by_relay(&mut alex, &mut sam, NOW);
    // Both stores from before: every session speaks the older form, and
    // its mailbox is read at its handle on our relays.
    let (mut alex, mut sam) = (as_from_before(alex, 1), as_from_before(sam, 2));
    for (p, relay) in [(&alex, "a1:1"), (&sam, "s1:1")] {
        let record = &p.chat.session_records("1 = 1", &0).unwrap()[0];
        assert!(record.legacy);
        assert!(fetched_on(&p.chat, relay, NOW).contains(&(record.handle(), record.handle())));
    }
    let m = text(&mut alex.chat, sam_at_alex, "still old", NOW + 10);
    assert_eq!(m.addresses, vec![m.mailbox]);
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], NOW + 10)),
        ["still old"]
    );
    // Each offers its addresses (a relays change of the second form, which
    // an older wallet would drop); the other, newer too, answers in kind.
    alex.chat.announce_if_due(NOW + 11).unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 12);
    for p in [&alex, &sam] {
        assert!(!p.chat.session_records("1 = 1", &0).unwrap()[0].legacy);
    }
    // Now each posts to the other's addresses, not the handles.
    let m = text(&mut alex.chat, sam_at_alex, "new now", NOW + 13);
    assert!(!m.addresses.contains(&m.mailbox));
    let back = text(&mut sam.chat, alex_at_sam, "and back", NOW + 13);
    assert!(!back.addresses.contains(&back.mailbox));
    let got = deliver(&mut [&mut alex, &mut sam], NOW + 14);
    assert_eq!(texts_of(&got), ["new now", "and back"]);
    // And the handles stop being read once the grace is over.
    for (p, relay) in [(&alex, "a1:1"), (&sam, "s1:1")] {
        let handle = change_handle(&p.chat);
        let at = |t: u64| fetched_on(&p.chat, relay, t).contains(&(handle, handle));
        assert!(at(NOW + 12 + HANDLE_GRACE_SECS - 1));
        assert!(!at(NOW + 12 + HANDLE_GRACE_SECS));
    }
    // Opened again: nothing goes back.
    let Person { _dir: dir, chat } = alex;
    drop(chat);
    let chat = Chat::open(&dir.path().join("chat.db"), &[1; 32]).unwrap();
    assert!(!chat.session_records("1 = 1", &0).unwrap()[0].legacy);
}

#[test]
fn contacts_updating_days_apart_both_move_to_addresses_and_nothing_is_lost() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let (sam_at_alex, alex_at_sam) = connect_by_relay(&mut alex, &mut sam, NOW);
    let (mut alex, mut sam) = (as_from_before(alex, 1), as_from_before(sam, 2));
    // Day 1: Alex updates and offers; Sam's wallet is still older and drops
    // it.
    alex.chat.announce_if_due(NOW + 10).unwrap();
    for o in alex.chat.outbox().unwrap() {
        alex.chat.posted(o.id).unwrap();
    }
    let alex_handle = change_handle(&alex.chat);
    let alex_reads_handle =
        |chat: &Chat, t: u64| fetched_on(chat, "a1:1", t).contains(&(alex_handle, alex_handle));
    // Days later Alex still reads its handle: Sam hasn't spoken the second
    // form.
    let day5 = NOW + 4 * 24 * 60 * 60;
    assert!(alex_reads_handle(&alex.chat, day5));
    // Day 5: Sam updates and offers. Alex moves, and sends its addresses
    // again (its first offer was dropped); Sam moves on reading them.
    sam.chat.announce_if_due(day5).unwrap();
    deliver(&mut [&mut alex, &mut sam], day5 + 1);
    for p in [&alex, &sam] {
        assert!(!p.chat.session_records("1 = 1", &0).unwrap()[0].legacy);
    }
    // It survives reopening.
    let Person { _dir: dir, chat } = alex;
    drop(chat);
    let mut alex = Person {
        chat: Chat::open(&dir.path().join("chat.db"), &[1; 32]).unwrap(),
        _dir: dir,
    };
    assert!(!alex.chat.session_records("1 = 1", &0).unwrap()[0].legacy);
    // Sam now writes to Alex's address, read after the handle's grace too.
    let late = day5 + 1 + HANDLE_GRACE_SECS;
    assert!(!alex_reads_handle(&alex.chat, late));
    let m = text(&mut sam.chat, alex_at_sam, "after the grace", late);
    assert!(!m.addresses.contains(&m.mailbox));
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], late)),
        ["after the grace"]
    );
    let back = text(&mut alex.chat, sam_at_alex, "and back", late + 1);
    assert!(!back.addresses.contains(&back.mailbox));
    assert_eq!(
        texts_of(&deliver(&mut [&mut alex, &mut sam], late + 1)),
        ["and back"]
    );
}

#[test]
fn rows_for_a_handle_go_with_their_mailbox_and_a_partial_layout_is_completed() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    connect_by_relay(&mut alex, &mut sam, NOW);
    let alex = as_from_before(alex, 1);
    let record = &alex.chat.session_records("1 = 1", &0).unwrap()[0];
    let (id, tag) = (record.id, record.mailbox_tag);
    let rows = |chat: &Chat| -> i64 {
        chat.db
            .query_row(
                "SELECT COUNT(*) FROM exposed_on WHERE tag = ?1",
                params![tag.to_vec()],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(rows(&alex.chat) > 0);
    let tx = alex.chat.db.unchecked_transaction().unwrap();
    alex.chat.delete_session(id).unwrap();
    tx.commit().unwrap();
    assert_eq!(rows(&alex.chat), 0);
    // A store with the address book but not the rest (an earlier draft of
    // the layout) opens, and gains what it lacks.
    let Person { _dir: dir, chat } = alex;
    chat.db.execute_batch("DROP TABLE exposed_on").unwrap();
    drop(chat);
    let chat = Chat::open(&dir.path().join("chat.db"), &[1; 32]).unwrap();
    assert_eq!(rows(&chat), 0);
}

#[test]
fn a_restored_group_reads_its_handle_for_a_while_only() {
    let (alex, _sam, _kim, [g_alex, _, _]) = three_pinned();
    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut again = pinned_restore(Chat::restore(
        &dir.path().join("again.db"),
        &[9; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    let group = again.groups().unwrap()[0].id;
    let handle = again
        .load_group("id = ?1", &group)
        .unwrap()
        .unwrap()
        .inbox();
    let t = NOW + 100;
    again.group_upkeep(t).unwrap();
    let at = |chat: &Chat, when: u64| fetched_on(chat, "a1:1", when).contains(&(handle, handle));
    // Members come back without their addresses: they may post to the
    // handle until they send them again, for 48 hours, not for good.
    assert!(at(&again, t));
    again.group_upkeep(t + HANDLE_GRACE_SECS - 1).unwrap();
    assert!(!at(&again, t + HANDLE_GRACE_SECS));
    let _ = g_alex;
}

/// Alex runs a group with Sam and Kim (each on a pinned relay of their
/// own), everyone linked. Returns them and each one's ID for the group.
fn three_pinned() -> (Person, Person, Person, [i64; 3]) {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    let mut kim = on_relays(3, "Kim", &["k1:1"]);
    let (sam_at_alex, _) = connect_by_relay(&mut alex, &mut sam, NOW);
    let (kim_at_alex, _) = connect_by_relay(&mut alex, &mut kim, NOW);
    let (g_alex, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex, kim_at_alex], NOW + 10)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 11);
    let g_sam = sam.chat.groups().unwrap()[0].id;
    let g_kim = kim.chat.groups().unwrap()[0].id;
    sam.chat.join_group(g_sam, NOW + 12).unwrap();
    kim.chat.join_group(g_kim, NOW + 12).unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 13);
    (alex, sam, kim, [g_alex, g_sam, g_kim])
}

#[test]
fn a_moved_group_mailbox_is_not_read_at_its_handle_after_the_overlap() {
    let (mut alex, mut sam, mut kim, [g_alex, g_sam, _]) = three_pinned();
    let handle = sam
        .chat
        .load_group("id = ?1", &g_sam)
        .unwrap()
        .unwrap()
        .inbox();
    let at_handle = |chat: &Chat, t: u64| fetched_on(chat, "s1:1", t).contains(&(handle, handle));
    // A member on an older wallet (Alex, as Sam's store has the roster):
    // Sam's group mailbox is read at its handle, where they post.
    let older = |chat: &Chat| {
        let mut rec = chat.load_group("id = ?1", &g_sam).unwrap().unwrap();
        for m in &mut rec.members {
            if m.curve25519 != chat.curve25519() {
                m.addresses.clear();
            }
        }
        chat.save_group(&rec).unwrap();
    };
    older(&sam.chat);
    sam.chat.group_upkeep(NOW + 20).unwrap();
    assert!(at_handle(&sam.chat, NOW + 20));
    // Kim leaves the group (removed): Sam's mailbox moves, and even with a
    // member still on an older wallet, its handle is read only through the
    // overlap: Kim knows it.
    alex.chat
        .remove_from_group(g_alex, &kim.chat.curve25519(), NOW + 30)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam, &mut kim], NOW + 31);
    older(&sam.chat);
    sam.chat.group_upkeep(NOW + 32).unwrap();
    assert!(at_handle(&sam.chat, NOW + 32));
    assert!(!at_handle(&sam.chat, NOW + 31 + HANDLE_GRACE_SECS));
    sam.chat.group_upkeep(NOW + 40 + HANDLE_GRACE_SECS).unwrap();
    assert!(!at_handle(&sam.chat, NOW + 40 + HANDLE_GRACE_SECS));
}

#[test]
fn no_address_is_two_mailboxes_across_contacts_and_groups() {
    let (mut alex, mut sam, _kim, [g_alex, _, _]) = three_pinned();
    // Sam's group mailbox's address, as Alex holds it.
    let sam_group = alex
        .chat
        .load_group("id = ?1", &g_alex)
        .unwrap()
        .unwrap()
        .member(&sam.chat.curve25519())
        .unwrap()
        .addresses[0];
    // Sam (hostile) names it as their session mailbox's address with Alex:
    // refused, so Alex never posts conversation copies into it.
    let alex_record = &alex.chat.session_records("1 = 1", &0).unwrap()[0];
    let sam_record = &sam.chat.session_records("1 = 1", &0).unwrap()[0];
    let mut session = sam.chat.load_session(sam_record).unwrap();
    let forged = sealed(
        &mut session,
        Body::Relays {
            version: NOW + 500,
            relays: relays(&["s1:1"]),
            addresses: vec![sam_group],
        },
    );
    assert!(matches!(
        alex.chat.receive(&alex_record.handle(), &forged, NOW + 50),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
    // And the other way: a group member's address that is a contact's
    // session mailbox's (as Alex holds it) is refused in a join.
    let session_address = alex.chat.book(&alex_record.mailbox_out).unwrap().unwrap().2[0];
    let rec = alex.chat.load_group("id = ?1", &g_alex).unwrap().unwrap();
    let sam_inbox = rec.member(&sam.chat.curve25519()).unwrap().inbox;
    assert!(alex
        .chat
        .address_elsewhere(&sam_inbox, &session_address)
        .unwrap());
    let _ = &mut sam;
}

#[test]
fn a_backup_from_before_addresses_marks_its_contacts_as_needing_a_new_invite() {
    let mut alex = on_relays(1, "Alex", &["a1:1"]);
    let mut sam = on_relays(2, "Sam", &["s1:1"]);
    connect_by_relay(&mut alex, &mut sam, NOW);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    // As a backup made before ADR 0086 item 12: no addresses kept.
    let old = resealed(&keys, &sealed, |v| {
        let v = v.as_object_mut().unwrap();
        v.remove("books");
        for c in v["contacts"].as_array_mut().unwrap() {
            c.as_object_mut().unwrap().remove("inbox_book");
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut again = pinned_restore(Chat::restore(
        &dir.path().join("again.db"),
        &[9; 32],
        &keys,
        &old,
    ))
    .unwrap();
    // "Again" can't reach Sam (it would go to a handle Sam doesn't read):
    // nothing is sent, and Sam shows as needing a new invite.
    assert!(again.reconnect(NOW + 10).unwrap().is_empty());
    assert!(again.contacts().unwrap()[0].needs_reconnect);
}

#[test]
fn nothing_names_a_mailbox_before_a_relay_is_pinned() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, _) = connect_by_relay(&mut alex, &mut sam, NOW);
    let (g, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex], NOW + 5)
        .unwrap();
    deliver(&mut [&mut alex, &mut sam], NOW + 6);
    let invited = sam.chat.groups().unwrap()[0].id;
    // Sam's relays changed and none is pinned yet: the answer waits,
    // rather than going without addresses.
    sam.chat.set_relays(&relays(&["z:1"]), NOW + 7).unwrap();
    assert!(matches!(
        sam.chat.join_group(invited, NOW + 8),
        Err(MessagingError::RelaysNotReady)
    ));
    assert!(matches!(
        sam.chat.new_invite(NOW + 8, 600),
        Err(MessagingError::RelaysNotReady)
    ));
    let _ = g;
}

fn texts_of(got: &[Received]) -> Vec<String> {
    got.iter()
        .filter_map(|r| match r {
            Received::Message { message, .. } => match &message.body {
                Body::Text(t) => Some(t.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}
