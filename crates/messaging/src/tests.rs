//! Two people, each with their own chat store, exchanging messages through
//! a pretend relay (just passing envelopes by hand).

use super::*;
use tempfile::TempDir;

const NOW: u64 = 1_791_849_600;

struct Person {
    _dir: TempDir,
    chat: Chat,
}

fn person(key: u8) -> Person {
    let dir = tempfile::tempdir().unwrap();
    let mut chat = Chat::create(&dir.path().join("chat.db"), &[key; 32]).unwrap();
    // A home relay, pinned (as a first sync round pins it): mailboxes are
    // named on pinned relays only (ADR 0086 item 12).
    set_pinned(&mut chat, &[format!("p{key}.example:1")], NOW).unwrap();
    Person { _dir: dir, chat }
}

/// A new store made in a test, with a home relay pinned (as a first sync
/// round pins it).
fn pinned_new(made: Result<Chat, MessagingError>) -> Result<Chat, MessagingError> {
    made.map(|mut chat| {
        set_pinned(&mut chat, &["c.example:1".to_string()], NOW).unwrap();
        chat
    })
}

/// A store restored in a test, its home relays pinned (as the app pins
/// what the restore's search saw).
fn pinned_restore(made: Result<Chat, MessagingError>) -> Result<Chat, MessagingError> {
    made.inspect(|chat| {
        for r in chat.relays().unwrap() {
            chat.pin_relay(&r, test_salt(&r)).unwrap();
        }
    })
}

/// A pretend relay's salt.
fn test_salt(relay: &str) -> [u8; 32] {
    Hash256::sha256(relay.as_bytes()).0
}

/// [`Chat::set_relays`] for relays that are pinned already (as relays a
/// sync round has seen): their salts come from their names.
fn set_pinned(chat: &mut Chat, rs: &[String], now: u64) -> Result<usize, MessagingError> {
    if !rs.is_empty() && payload::valid_relays(rs) {
        let pins: Vec<(String, [u8; 32])> = rs.iter().map(|r| (r.clone(), test_salt(r))).collect();
        chat.save_pins(&pins)?;
    }
    chat.set_relays(rs, now)
}

fn named(key: u8, name: &str) -> Person {
    let p = person(key);
    p.chat.set_name(name).unwrap();
    p
}

/// The inviter reads a first message; returns their new contact's ID,
/// whether it was known, and the automatic welcome to deliver.
fn take_hello(chat: &mut Chat, hello: &Outgoing, at: u64) -> (i64, bool, Outgoing) {
    match chat.receive(&hello.mailbox, &hello.envelope, at).unwrap() {
        Received::Contact {
            id, known, welcome, ..
        } => (id, known, welcome),
        other => panic!("expected a contact, got {other:?}"),
    }
}

/// Alex invites Sam; Sam accepts; Alex reads Sam's hello and Sam reads
/// Alex's welcome. Returns the two contact IDs (Alex's for Sam, Sam's for
/// Alex).
fn connect(alex: &mut Chat, sam: &mut Chat) -> (i64, i64) {
    let invite = alex.new_invite(NOW, DEFAULT_INVITE_SECS).unwrap();
    // The invite travels as a link (or QR code).
    let invite = Invite::from_link(&invite.to_link()).unwrap();
    let (sam_side, hello) = sam.accept_invite(&invite, NOW + 5).unwrap();
    assert!(alex.inboxes(NOW + 6).unwrap().contains(&hello.mailbox));
    let (id, known, welcome) = take_hello(alex, &hello, NOW + 6);
    assert!(!known);
    assert_eq!(
        sam.receive(&welcome.mailbox, &welcome.envelope, NOW + 7)
            .unwrap(),
        Received::Welcome { contact: sam_side }
    );
    (id, sam_side)
}

/// Sends a text where one session is in use (one envelope).
fn text(chat: &mut Chat, contact: i64, words: &str, at: u64) -> Outgoing {
    let mut out = chat.send(contact, Body::Text(words.into()), at).unwrap();
    assert_eq!(out.len(), 1);
    out.remove(0)
}

fn read(chat: &mut Chat, out: &Outgoing, at: u64) -> StoredMessage {
    match chat.receive(&out.mailbox, &out.envelope, at).unwrap() {
        Received::Message { message, .. } => *message,
        other => panic!("expected a message, got {other:?}"),
    }
}

fn says(chat: &mut Chat, out: &Outgoing, at: u64, words: &str) {
    assert_eq!(read(chat, out, at).body, Body::Text(words.into()));
}

/// An outbound Olm session from a raw account (an attacker's, or a test's)
/// to one of `invite`'s keys.
fn raw_session(account: &Account, invite: &Invite) -> Session {
    account
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(invite.curve25519),
            Curve25519PublicKey::from_bytes(invite.one_time_key),
        )
        .unwrap()
}

/// A hello signed by `signer`, naming `inbox` as their mailbox, with one
/// address for it on one relay (as a current wallet's names; ADR 0086 item
/// 12).
fn signed_hello(signer: &Account, curve: &[u8; 32], inviter: [u8; 32], inbox: [u8; 32]) -> Body {
    let ed = *signer.ed25519_key().as_bytes();
    Body::Hello {
        ed25519: ed,
        signature: signer.sign(invite::hello_message(curve, &ed)).to_bytes(),
        name: "Mallory".into(),
        inviter_ed25519: inviter,
        inbox,
        relays_version: 0,
        relays: relays(&["m.example:1"]),
        addresses: vec![address_of(&inbox)],
    }
}

/// A made-up address for mailbox `inbox` on a relay: distinct per mailbox
/// and never the mailbox's own handle.
fn address_of(inbox: &[u8; 32]) -> [u8; 32] {
    Hash256::sha256(inbox).0
}

/// An `Outgoing` made by hand (an attacker's, or a test's).
fn outgoing(mailbox: [u8; 32], envelope: Vec<u8>) -> Outgoing {
    Outgoing {
        id: 0,
        contact: 0,
        mailbox,
        relays: vec![],
        envelope,
        addresses: Vec::new(),
    }
}

fn sealed(session: &mut Session, body: Body) -> Vec<u8> {
    let payload = Payload {
        msg_id: [1; 16],
        sent_at: NOW,
        body,
    };
    encrypt(session, &payload).unwrap()
}

#[test]
fn unread_counts_clear_on_reading_and_on_answering() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    let unread = |chat: &Chat| chat.contacts().unwrap()[0].unread;
    assert_eq!(unread(&sam.chat), 0);
    for (i, words) in ["one", "two"].iter().enumerate() {
        let m = text(&mut alex.chat, sam_at_alex, words, NOW + 10 + i as u64);
        says(&mut sam.chat, &m, NOW + 20, words);
    }
    // Our own messages are never unread.
    assert_eq!(unread(&alex.chat), 0);
    assert_eq!(unread(&sam.chat), 2);
    sam.chat.mark_read(alex_at_sam).unwrap();
    assert_eq!(unread(&sam.chat), 0);
    let m = text(&mut alex.chat, sam_at_alex, "three", NOW + 30);
    says(&mut sam.chat, &m, NOW + 31, "three");
    assert_eq!(unread(&sam.chat), 1);
    // Answering marks what came before as read.
    let back = text(&mut sam.chat, alex_at_sam, "hi", NOW + 32);
    assert_eq!(unread(&sam.chat), 0);
    says(&mut alex.chat, &back, NOW + 33, "hi");
    assert_eq!(unread(&alex.chat), 1);
    // Asking for money marks the conversation read too.
    let m = text(&mut alex.chat, sam_at_alex, "four", NOW + 34);
    says(&mut sam.chat, &m, NOW + 35, "four");
    let request = Body::PaymentRequest {
        request_id: [3; 16],
        coin: "KSTD".into(),
        amount: "1".into(),
        address: "x".into(),
        note: String::new(),
    };
    sam.chat.send(alex_at_sam, request, NOW + 36).unwrap();
    assert_eq!(unread(&sam.chat), 0);
    // Marking a contact with no messages, or none at all, changes nothing.
    sam.chat.mark_read(999).unwrap();
    // A damaged mark counts everything unread; the list still opens.
    sam.chat
        .db
        .execute(
            "UPDATE meta SET value = x'01' WHERE key = ?1",
            params![format!("read/{alex_at_sam}")],
        )
        .unwrap();
    assert_eq!(unread(&sam.chat), 6);
}

#[test]
fn two_people_connect_and_talk_both_ways() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);

    // Both see each other by name, confirmed, with the same safety code.
    let alex_sees = &alex.chat.contacts().unwrap()[0];
    assert_eq!(alex_sees.name, "Sam");
    assert_eq!(alex_sees.ed25519, sam.chat.ed25519());
    let sam_sees = &sam.chat.contacts().unwrap()[0];
    assert_eq!(sam_sees.name, "Alex");
    assert_eq!(sam_sees.ed25519, alex.chat.ed25519());
    assert!(alex_sees.confirmed && sam_sees.confirmed);
    assert_eq!(
        safety_code(&alex.chat.ed25519(), &alex_sees.ed25519),
        safety_code(&sam.chat.ed25519(), &sam_sees.ed25519)
    );

    let m1 = text(&mut alex.chat, sam_at_alex, "Hi Sam", NOW + 10);
    says(&mut sam.chat, &m1, NOW + 11, "Hi Sam");
    let m2 = text(&mut sam.chat, alex_at_sam, "Hi Alex", NOW + 12);
    says(&mut alex.chat, &m2, NOW + 13, "Hi Alex");

    // A payment request and its "paid" confirmation are structured.
    let request = Body::PaymentRequest {
        request_id: [9; 16],
        coin: "KSTD".into(),
        amount: "1.5".into(),
        address: "rkstd1qqrswpc8qurswpc8qurswpc8qurswpc8qurswpc8qurswpc8qurswvjg72p".into(),
        note: "Dinner".into(),
    };
    let m3 = sam
        .chat
        .send(alex_at_sam, request.clone(), NOW + 14)
        .unwrap()
        .remove(0);
    assert_eq!(read(&mut alex.chat, &m3, NOW + 15).body, request);
    let paid = Body::Paid {
        request_id: [9; 16],
        txid: "ab".repeat(32),
    };
    let m4 = alex
        .chat
        .send(sam_at_alex, paid.clone(), NOW + 16)
        .unwrap()
        .remove(0);
    assert_eq!(read(&mut sam.chat, &m4, NOW + 17).body, paid);

    // The largest message goes through end to end.
    let big = "\u{10348}".repeat(payload::MAX_TEXT_CHARS);
    let m5 = text(&mut alex.chat, sam_at_alex, &big, NOW + 18);
    says(&mut sam.chat, &m5, NOW + 19, &big);

    // Each side's history, in order, with its own messages marked; the
    // automatic welcome is not in it.
    let history = alex.chat.messages(sam_at_alex, 50).unwrap();
    assert_eq!(history.len(), 5);
    assert!(history[0].outgoing && !history[1].outgoing);
    // Hello and welcome are the core's own; the app can't send them.
    assert!(alex
        .chat
        .send(
            sam_at_alex,
            Body::Welcome {
                name: "x".into(),
                inbox: [0; 32],
                relays_version: 0,
                relays: vec![],
                addresses: Vec::new(),
            },
            NOW
        )
        .is_err());
}

#[test]
fn messages_out_of_order_and_a_missed_one_still_read() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    let first = text(&mut alex.chat, sam_at_alex, "one", NOW + 10);
    says(&mut sam.chat, &first, NOW + 10, "one");
    let a = text(&mut sam.chat, alex_at_sam, "a", NOW + 11);
    let b = text(&mut sam.chat, alex_at_sam, "b", NOW + 12);
    let c = text(&mut sam.chat, alex_at_sam, "c", NOW + 13);
    says(&mut alex.chat, &c, NOW + 14, "c");
    says(&mut alex.chat, &a, NOW + 15, "a");
    let _never = b;
    assert_eq!(alex.chat.messages(sam_at_alex, 50).unwrap().len(), 3);
}

#[test]
fn messages_sent_before_the_welcome_wait_for_it_and_then_arrive() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (alex_at_sam, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    // Sam writes straight away: Alex's mailbox for the conversation isn't
    // known yet, so the message waits (only the hello is ready to post).
    let early = sam
        .chat
        .send(alex_at_sam, Body::Text("early".into()), NOW + 2)
        .unwrap();
    assert!(early.is_empty());
    assert_eq!(sam.chat.outbox().unwrap(), vec![hello.clone()]);
    assert_eq!(sam.chat.messages(alex_at_sam, 10).unwrap().len(), 1);
    // The welcome names Alex's mailbox; the message is ready, addressed to
    // it, and reads.
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 4);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 5)
        .unwrap();
    // (Then Sam's fallback key, ADR 0041, on the session that now works.)
    let ready = sam.chat.outbox().unwrap();
    assert_eq!(ready.len(), 3);
    assert_eq!(ready[0], hello);
    assert!(alex
        .chat
        .inboxes(NOW + 6)
        .unwrap()
        .contains(&ready[1].mailbox));
    says(&mut alex.chat, &ready[1], NOW + 6, "early");
    // Posted: out of the outbox.
    for posted in ready {
        sam.chat.posted(posted.id).unwrap();
    }
    assert!(sam.chat.outbox().unwrap().is_empty());
}

#[test]
fn a_copy_tampering_and_strangers_are_refused() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    let m = text(&mut alex.chat, sam_at_alex, "once", NOW + 10);
    says(&mut sam.chat, &m, NOW + 11, "once");
    // The same envelope again (a relay delivering twice, or a replay): known
    // as a copy before anything is decrypted, and nothing new is stored.
    assert_eq!(
        sam.chat.receive(&m.mailbox, &m.envelope, NOW + 12).unwrap(),
        Received::Duplicate
    );
    assert_eq!(sam.chat.messages(alex_at_sam, 50).unwrap().len(), 1);
    // A flipped bit anywhere: refused.
    let next = text(&mut alex.chat, sam_at_alex, "next", NOW + 13);
    let mut tampered = next.envelope.clone();
    let i = tampered.len() - 3;
    tampered[i] ^= 1;
    assert!(sam
        .chat
        .receive(&next.mailbox, &tampered, NOW + 14)
        .is_err());
    // The untampered one still reads afterwards.
    says(&mut sam.chat, &next, NOW + 15, "next");
    // A mailbox nobody gave out.
    let stray = text(&mut alex.chat, sam_at_alex, "stray", NOW + 16);
    assert!(matches!(
        sam.chat.receive(&[7; 32], &stray.envelope, NOW + 16),
        Err(MessagingError::BadMessage("unknown mailbox"))
    ));
}

#[test]
fn a_message_sent_twice_is_kept_once() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Alex's app sends the same message (same ID) twice, each time freshly
    // encrypted: both decrypt, the second is recognised as a copy.
    let record = alex
        .chat
        .session_records("s.contact = ?1", &sam_at_alex)
        .unwrap()
        .pop()
        .unwrap();
    let mut session = alex.chat.load_session(&record).unwrap();
    let payload = Payload {
        msg_id: [5; 16],
        sent_at: NOW + 10,
        body: Body::Text("once".into()),
    };
    let first = encrypt(&mut session, &payload).unwrap();
    let second = encrypt(&mut session, &payload).unwrap();
    alex.chat.save_session(&record, &session).unwrap();
    assert!(matches!(
        sam.chat.receive(&record.mailbox_out, &first, NOW + 11),
        Ok(Received::Message { .. })
    ));
    assert_eq!(
        sam.chat
            .receive(&record.mailbox_out, &second, NOW + 12)
            .unwrap(),
        Received::Duplicate
    );
    assert_eq!(sam.chat.messages(alex_at_sam, 50).unwrap().len(), 1);
}

#[test]
fn an_invite_works_once_and_only_until_it_expires() {
    let (mut alex, mut sam, mut kim) = (person(1), person(2), person(3));
    let invite = alex.chat.new_invite(NOW, 60).unwrap();
    // Expired before anyone uses it.
    assert!(matches!(
        sam.chat.accept_invite(&invite, NOW + 60),
        Err(MessagingError::InviteExpired)
    ));
    // Accepted in time, but delivered after expiry: Alex refuses it.
    let (_, late) = sam.chat.accept_invite(&invite, NOW + 59).unwrap();
    assert!(matches!(
        alex.chat.receive(&late.mailbox, &late.envelope, NOW + 61),
        Err(MessagingError::InviteExpired)
    ));
    // A fresh invite: the first to answer gets in, a second answer doesn't.
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, from_sam) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    let (_, from_kim) = kim.chat.accept_invite(&invite, NOW + 2).unwrap();
    take_hello(&mut alex.chat, &from_sam, NOW + 3);
    assert!(matches!(
        alex.chat
            .receive(&from_kim.mailbox, &from_kim.envelope, NOW + 4),
        Err(MessagingError::InviteUsed)
    ));
    assert_eq!(alex.chat.contacts().unwrap().len(), 1);
    // Our own invite can't be accepted by ourselves.
    let own = alex.chat.new_invite(NOW, 600).unwrap();
    assert!(matches!(
        alex.chat.accept_invite(&own, NOW),
        Err(MessagingError::OwnInvite)
    ));
}

#[test]
fn at_most_fifty_invites_are_open() {
    let mut alex = person(1);
    for _ in 0..MAX_OPEN_INVITES {
        alex.chat.new_invite(NOW, 600).unwrap();
    }
    assert!(matches!(
        alex.chat.new_invite(NOW, 600),
        Err(MessagingError::TooManyInvites)
    ));
    // Once they expire, new ones can be made.
    alex.chat.new_invite(NOW + 600, 600).unwrap();
    assert_eq!(alex.chat.account.stored_one_time_key_count(), 1);
}

#[test]
fn first_messages_that_decrypt_but_are_wrong_do_not_use_up_the_invite() {
    let (mut alex, mut sam, mallory) = (person(1), person(2), Account::new());
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let mailbox = invite.mailbox;
    let alex_ed = alex.chat.ed25519();
    for (body, why) in [
        (Body::Text("hi".into()), "first message must say hello"),
        // Signed over another identity key than the session's.
        (
            signed_hello(&mallory, &[0; 32], alex_ed, [3; 32]),
            "hello signature",
        ),
        // Meant for someone else's signing key.
        (
            signed_hello(
                &mallory,
                &mallory.curve25519_key().to_bytes(),
                [9; 32],
                [3; 32],
            ),
            "hello for another identity",
        ),
    ] {
        let envelope = sealed(&mut raw_session(&mallory, &invite), body);
        assert!(matches!(
            alex.chat.receive(&mailbox, &envelope, NOW + 1),
            Err(MessagingError::BadMessage(reason)) if reason == why
        ));
    }
    // A normal (not first) message to the invite's mailbox.
    let normal = Envelope {
        kind: 1,
        body: vec![3; 40],
    }
    .to_bytes();
    assert!(alex.chat.receive(&mailbox, &normal, NOW + 1).is_err());
    assert!(alex.chat.contacts().unwrap().is_empty());
    // The invite is still open, and the real answer still gets in.
    let (_, real) = sam.chat.accept_invite(&invite, NOW + 2).unwrap();
    let (_, known, _) = take_hello(&mut alex.chat, &real, NOW + 3);
    assert!(!known);
}

#[test]
fn a_tampered_first_message_does_not_use_up_the_invite() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    let mut forged = hello.envelope.clone();
    let i = forged.len() - 2;
    forged[i] ^= 1;
    assert!(alex.chat.receive(&hello.mailbox, &forged, NOW + 2).is_err());
    take_hello(&mut alex.chat, &hello, NOW + 3);
}

#[test]
fn an_existing_store_is_never_replaced_and_opens_in_one_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let chat = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
    let ed = chat.ed25519();
    // While it is open, nothing else can open it.
    assert!(matches!(
        Chat::open(&path, &[1; 32]),
        Err(MessagingError::InUse)
    ));
    drop(chat);
    let reopened = Chat::open(&path, &[1; 32]).unwrap();
    assert!(matches!(
        Chat::open(&path, &[1; 32]),
        Err(MessagingError::InUse)
    ));
    drop(reopened);
    // Creating or restoring over it is refused; the identity is unchanged.
    assert!(matches!(
        pinned_new(Chat::create(&path, &[1; 32])),
        Err(MessagingError::Exists)
    ));
    let keys = BackupKeys::from_seed(&[1; 64]);
    let backup = person(2).chat.backup(&keys).unwrap();
    assert!(matches!(
        pinned_restore(Chat::restore(&path, &[1; 32], &keys, &backup)),
        Err(MessagingError::Exists)
    ));
    assert_eq!(Chat::open(&path, &[1; 32]).unwrap().ed25519(), ed);
    // Opening a store that isn't there is an error, and creates nothing.
    let missing = dir.path().join("missing.db");
    assert!(matches!(
        Chat::open(&missing, &[1; 32]),
        Err(MessagingError::Db(_))
    ));
    assert!(!missing.exists());
}

#[test]
fn a_restore_that_fails_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let keys = BackupKeys::from_seed(&[1; 64]);
    let alex = named(1, "Alex");
    let good = alex.chat.backup(&keys).unwrap();
    // A backup that decrypts but has a damaged contact.
    let inner = seal::open(&keys.container, BACKUP_AAD, &good).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&inner).unwrap();
    value["contacts"] = serde_json::json!([{ "curve25519": "zz", "ed25519": "00", "name": "x" }]);
    let bad = seal::seal(
        &keys.container,
        BACKUP_AAD,
        &serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        pinned_restore(Chat::restore(&path, &[5; 32], &keys, &bad)),
        Err(MessagingError::Corrupt(_))
    ));
    assert!(!path.exists());
    // The failed attempt left no draft behind, and other files beside the
    // path (here, one named like an old draft) are never touched.
    let names = |dir: &Path| -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        all.sort();
        all
    };
    assert!(names(dir.path()).is_empty());
    std::fs::write(with_suffix(&path, ".new"), b"someone else's").unwrap();
    let restored = pinned_restore(Chat::restore(&path, &[5; 32], &keys, &good)).unwrap();
    assert_eq!(restored.ed25519(), alex.chat.ed25519());
    assert_eq!(restored.name().unwrap(), "Alex");
    drop(restored);
    assert_eq!(names(dir.path()), ["chat.db", "chat.db.new"]);
    assert_eq!(
        std::fs::read(with_suffix(&path, ".new")).unwrap(),
        b"someone else's"
    );
}

#[test]
fn accepting_an_invite_twice_sends_the_same_first_message() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    // The QR code is scanned twice.
    let (id1, first) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    let (id2, again) = sam.chat.accept_invite(&invite, NOW + 2).unwrap();
    assert_eq!(
        (id1, first.mailbox, &first.envelope),
        (id2, again.mailbox, &again.envelope)
    );
    let (_, _, welcome) = take_hello(&mut alex.chat, &first, NOW + 3);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 3)
        .unwrap();
    // Posted twice: the second is a copy, and the conversation works.
    assert_eq!(
        alex.chat
            .receive(&again.mailbox, &again.envelope, NOW + 4)
            .unwrap(),
        Received::Duplicate
    );
    let m = text(&mut sam.chat, id1, "still fine", NOW + 5);
    says(&mut alex.chat, &m, NOW + 6, "still fine");
}

#[test]
fn someone_who_saw_the_invite_cannot_find_the_conversation() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    // All the invite shows is its mailbox's address.
    let seen = [invite.mailbox];
    let (sam_side, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    assert_eq!(hello.mailbox, seen[0]);
    let (alex_side, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 2);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 2)
        .unwrap();
    // After the first message, neither side uses a mailbox the invite
    // could name.
    let m1 = text(&mut sam.chat, sam_side, "a", NOW + 3);
    let m2 = text(&mut alex.chat, alex_side, "b", NOW + 4);
    let mut used = vec![m1.mailbox, m2.mailbox, welcome.mailbox];
    used.extend(alex.chat.inboxes(NOW + 5).unwrap());
    used.extend(sam.chat.inboxes(NOW + 5).unwrap());
    for mailbox in used {
        assert!(!seen.contains(&mailbox));
    }
    says(&mut alex.chat, &m1, NOW + 5, "a");
    says(&mut sam.chat, &m2, NOW + 5, "b");
}

#[test]
fn a_contact_cannot_take_over_another_invite_or_conversation() {
    let (mut alex, mut kim) = (person(1), person(3));
    let mallory = Account::new();
    let curve = mallory.curve25519_key().to_bytes();
    let alex_ed = alex.chat.ed25519();
    let first = alex.chat.new_invite(NOW, 600).unwrap();
    let second = alex.chat.new_invite(NOW, 600).unwrap();
    // Mallory answers the first invite naming the second one's mailbox as
    // hers (so Alex's messages to her would land in Alex's own mailbox):
    // refused, and the first invite isn't used up.
    let envelope = sealed(
        &mut raw_session(&mallory, &first),
        signed_hello(&mallory, &curve, alex_ed, second.mailbox),
    );
    assert!(matches!(
        alex.chat.receive(&first.mailbox, &envelope, NOW + 1),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
    assert!(alex.chat.inboxes(NOW + 1).unwrap().contains(&first.mailbox));
    // Kim's answer to the second invite still gets in.
    let (_, from_kim) = kim.chat.accept_invite(&second, NOW + 2).unwrap();
    let (kim_at_alex, _, _) = take_hello(&mut alex.chat, &from_kim, NOW + 3);

    // Naming the mailbox of Alex's conversation with Kim is refused too.
    let kim_box = alex
        .chat
        .session_records("s.contact = ?1", &kim_at_alex)
        .unwrap()
        .pop()
        .map(|s| seal::mailbox_address(&s.in_key))
        .unwrap();
    let third = alex.chat.new_invite(NOW, 600).unwrap();
    let envelope = sealed(
        &mut raw_session(&mallory, &third),
        signed_hello(&mallory, &curve, alex_ed, kim_box),
    );
    assert!(matches!(
        alex.chat.receive(&third.mailbox, &envelope, NOW + 4),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
    assert!(alex.chat.inboxes(NOW + 5).unwrap().contains(&third.mailbox));
    // An honest answer to the first invite still gets in.
    let envelope = sealed(
        &mut raw_session(&mallory, &first),
        signed_hello(&mallory, &curve, alex_ed, [7; 32]),
    );
    take_hello(&mut alex.chat, &outgoing(first.mailbox, envelope), NOW + 6);
}

#[test]
fn crossed_invites_still_reach_each_other() {
    let (mut alex, mut sam) = (person(1), person(2));
    // Both scan each other's code at the same moment.
    let from_alex = alex.chat.new_invite(NOW, 600).unwrap();
    let from_sam = sam.chat.new_invite(NOW, 600).unwrap();
    let (sam_at_alex, alex_hello) = alex.chat.accept_invite(&from_sam, NOW + 1).unwrap();
    let (alex_at_sam, sam_hello) = sam.chat.accept_invite(&from_alex, NOW + 1).unwrap();
    let (id, known, alex_welcome) = take_hello(&mut alex.chat, &sam_hello, NOW + 2);
    assert_eq!((id, known), (sam_at_alex, true));
    let (id, known, sam_welcome) = take_hello(&mut sam.chat, &alex_hello, NOW + 2);
    assert_eq!((id, known), (alex_at_sam, true));
    sam.chat
        .receive(&alex_welcome.mailbox, &alex_welcome.envelope, NOW + 3)
        .unwrap();
    alex.chat
        .receive(&sam_welcome.mailbox, &sam_welcome.envelope, NOW + 3)
        .unwrap();
    // Messages get through both ways, whichever session each side picks.
    for i in 0..3 {
        let a = text(&mut alex.chat, sam_at_alex, "to Sam", NOW + 10 + i);
        says(&mut sam.chat, &a, NOW + 10 + i, "to Sam");
        let s = text(&mut sam.chat, alex_at_sam, "to Alex", NOW + 10 + i);
        says(&mut alex.chat, &s, NOW + 10 + i, "to Alex");
    }
}

#[test]
fn hellos_from_two_invites_read_in_reverse_order_still_work() {
    let (mut alex, mut sam) = (person(1), person(2));
    let one = alex.chat.new_invite(NOW, 600).unwrap();
    let two = alex.chat.new_invite(NOW, 600).unwrap();
    let (alex_at_sam, hello_one) = sam.chat.accept_invite(&one, NOW + 1).unwrap();
    let (_, hello_two) = sam.chat.accept_invite(&two, NOW + 2).unwrap();
    let (sam_at_alex, _, welcome_two) = take_hello(&mut alex.chat, &hello_two, NOW + 3);
    let (_, known, welcome_one) = take_hello(&mut alex.chat, &hello_one, NOW + 4);
    assert!(known);
    for w in [welcome_one, welcome_two] {
        sam.chat.receive(&w.mailbox, &w.envelope, NOW + 5).unwrap();
    }
    let a = text(&mut alex.chat, sam_at_alex, "hi", NOW + 6);
    says(&mut sam.chat, &a, NOW + 6, "hi");
    let s = text(&mut sam.chat, alex_at_sam, "hey", NOW + 7);
    says(&mut alex.chat, &s, NOW + 7, "hey");
}

#[test]
fn a_new_invite_from_a_contact_loses_nothing_in_flight() {
    let (mut alex, mut sam, mut kim) = (person(1), person(2), person(3));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Eve hands Sam an invite of Alex's that Kim already used.
    let used = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, kim_hello) = kim.chat.accept_invite(&used, NOW + 1).unwrap();
    take_hello(&mut alex.chat, &kim_hello, NOW + 2);
    // Alex's message is on its way when Sam scans it.
    let in_flight = text(&mut alex.chat, sam_at_alex, "in flight", NOW + 3);
    let (_, sam_hello) = sam.chat.accept_invite(&used, NOW + 4).unwrap();
    assert!(matches!(
        alex.chat
            .receive(&sam_hello.mailbox, &sam_hello.envelope, NOW + 5),
        Err(MessagingError::InviteUsed)
    ));
    // Sam still polls the old mailbox, reads the message, and still sends on
    // the session that works.
    assert!(sam
        .chat
        .inboxes(NOW + 6)
        .unwrap()
        .contains(&in_flight.mailbox));
    says(&mut sam.chat, &in_flight, NOW + 6, "in flight");
    let reply = text(&mut sam.chat, alex_at_sam, "got it", NOW + 7);
    says(&mut alex.chat, &reply, NOW + 8, "got it");
}

#[test]
fn reconnecting_through_a_new_invite_switches_once_answered() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Alex sends a new invite (say, after a restore); Sam accepts it. Once
    // Alex's welcome arrives on the new session, Sam sends on it.
    let fresh = alex.chat.new_invite(NOW + 10, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&fresh, NOW + 11).unwrap();
    let (_, known, welcome) = take_hello(&mut alex.chat, &hello, NOW + 12);
    assert!(known);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 13)
        .unwrap();
    let m = text(&mut sam.chat, alex_at_sam, "new session", NOW + 14);
    let new_session = alex
        .chat
        .session_records("s.contact = ?1", &sam_at_alex)
        .unwrap()
        .into_iter()
        .find(|s| seal::mailbox_address(&s.in_key) == m.mailbox)
        .unwrap();
    assert_eq!(new_session.active, NOW + 12);
    says(&mut alex.chat, &m, NOW + 15, "new session");
}

#[test]
fn an_invite_re_signed_by_someone_else_leads_nowhere() {
    let (mut alex, mut sam, mallory) = (person(1), person(2), Account::new());
    // Mallory copies Alex's invite but signs it with Mallory's own key.
    let genuine = alex.chat.new_invite(NOW, 600).unwrap();
    let mut forged = genuine.clone();
    forged.ed25519 = *mallory.ed25519_key().as_bytes();
    forged.signature = mallory.sign(forged.signed_message().as_slice()).to_bytes();
    let (_, hello) = sam.chat.accept_invite(&forged, NOW + 1).unwrap();
    // Sam's contact isn't confirmed; Alex refuses the hello.
    assert!(!sam.chat.contacts().unwrap()[0].confirmed);
    assert!(matches!(
        alex.chat.receive(&hello.mailbox, &hello.envelope, NOW + 2),
        Err(MessagingError::BadMessage("hello for another identity"))
    ));
    // Alex's real invite (sent another way) replaces the unproven pairing,
    // and Alex's welcome confirms it.
    let (sam_side, real) = sam.chat.accept_invite(&genuine, NOW + 3).unwrap();
    let (_, _, welcome) = take_hello(&mut alex.chat, &real, NOW + 4);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 5)
        .unwrap();
    let contacts = sam.chat.contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].id, sam_side);
    assert_eq!(contacts[0].ed25519, alex.chat.ed25519());
    assert!(contacts[0].confirmed);
    // Now proven, the pairing no longer gives way: a forged invite claiming
    // Alex's identity key with another signing key is refused outright.
    let mut again = alex.chat.new_invite(NOW + 10, 600).unwrap();
    again.ed25519 = *mallory.ed25519_key().as_bytes();
    again.signature = mallory.sign(again.signed_message().as_slice()).to_bytes();
    assert!(matches!(
        sam.chat.accept_invite(&again, NOW + 11),
        Err(MessagingError::IdentityChanged)
    ));
}

#[test]
fn the_inviter_refuses_a_known_identity_with_a_new_signing_key() {
    let (mut alex, mut sam) = (person(1), person(2));
    connect(&mut alex.chat, &mut sam.chat);
    // A hello from Sam's identity key (only Sam's account can make one)
    // presenting another signing key.
    let invite = alex.chat.new_invite(NOW + 10, 600).unwrap();
    let other = Account::new();
    let envelope = sealed(
        &mut raw_session(&sam.chat.account, &invite),
        signed_hello(&other, &sam.chat.curve25519(), alex.chat.ed25519(), [4; 32]),
    );
    assert!(matches!(
        alex.chat.receive(&invite.mailbox, &envelope, NOW + 11),
        Err(MessagingError::IdentityChanged)
    ));
}

#[test]
fn stored_messages_cannot_be_moved_or_turned_around() {
    let (mut alex, mut sam, mut kim) = (person(1), person(2), person(3));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let (kim_at_alex, _) = connect(&mut alex.chat, &mut kim.chat);
    text(&mut alex.chat, sam_at_alex, "for Sam", NOW + 10);
    let msg_id = alex.chat.messages(sam_at_alex, 10).unwrap()[0].msg_id;
    let body: Vec<u8> = alex
        .chat
        .db
        .query_row("SELECT body FROM messages", [], |r| r.get(0))
        .unwrap();
    // Someone with the file but not the key moves it to Kim's thread.
    let db = &alex.chat.db;
    db.execute("UPDATE messages SET contact = ?1", params![kim_at_alex])
        .unwrap();
    assert!(matches!(
        alex.chat.messages(kim_at_alex, 10),
        Err(MessagingError::Crypto)
    ));
    db.execute("UPDATE messages SET contact = ?1", params![sam_at_alex])
        .unwrap();
    assert_eq!(alex.chat.messages(sam_at_alex, 10).unwrap().len(), 1);
    // ... or turns it into one Alex received: the received direction's
    // index, with the same sealed body.
    let mut id_data = sam.chat.curve25519().to_vec();
    id_data.push(0);
    id_data.extend_from_slice(&msg_id);
    let flipped = alex.chat.keys.tag("message", &id_data);
    db.execute(
        "UPDATE messages SET tag = ?1, body = ?2",
        params![flipped.to_vec(), body],
    )
    .unwrap();
    assert!(matches!(
        alex.chat.messages(sam_at_alex, 10),
        Err(MessagingError::Crypto)
    ));
    // Sessions or names swapped between the two contacts don't open.
    db.execute_batch("UPDATE sessions SET contact = 3 - contact;")
        .unwrap();
    assert!(matches!(
        alex.chat.inboxes(NOW),
        Err(MessagingError::Crypto)
    ));
    db.execute_batch(
        "UPDATE sessions SET contact = 3 - contact;
         UPDATE contacts SET name = (SELECT name FROM contacts c2 WHERE c2.id = 3 - contacts.id);",
    )
    .unwrap();
    assert!(matches!(alex.chat.contacts(), Err(MessagingError::Crypto)));
}

#[test]
fn expired_invites_are_pruned_with_their_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let mut alex = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
    let mut sam = person(2);
    let short = alex.new_invite(NOW, 60).unwrap();
    alex.new_invite(NOW, 6_000).unwrap();
    // An invite of Sam's that Alex accepted, kept for repeats until it
    // expires.
    let theirs = sam.chat.new_invite(NOW, 60).unwrap();
    alex.accept_invite(&theirs, NOW + 1).unwrap();
    let (_, late) = sam.chat.accept_invite(&short, NOW + 2).unwrap();
    assert_eq!(alex.account.stored_one_time_key_count(), 2);
    alex.prune(NOW + 61).unwrap();
    assert_eq!(alex.account.stored_one_time_key_count(), 1);
    let count = |chat: &Chat, table: &str| -> i64 {
        chat.db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&alex, "invites"), 1);
    assert_eq!(count(&alex, "accepted"), 0);
    // A first message for the pruned invite starts nothing.
    assert!(alex
        .receive(&late.mailbox, &late.envelope, NOW + 62)
        .is_err());
    // And it stays pruned after reopening.
    drop(alex);
    let mut alex = Chat::open(&path, &[1; 32]).unwrap();
    assert_eq!(alex.account.stored_one_time_key_count(), 1);
    // The open invite, and the session with Sam from accepting theirs.
    assert_eq!(alex.inboxes(NOW + 62).unwrap().len(), 2);
    // A damaged invite row doesn't stop pruning (or new invites).
    alex.db
        .execute("UPDATE invites SET sealed = x'00', expires = 0", [])
        .unwrap();
    alex.new_invite(NOW + 100, 60).unwrap();
}

#[test]
fn no_keys_or_mailboxes_are_readable_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (alex_path, sam_path) = (dir.path().join("alex.db"), dir.path().join("sam.db"));
    let mut alex = pinned_new(Chat::create(&alex_path, &[1; 32])).unwrap();
    let mut sam = pinned_new(Chat::create(&sam_path, &[2; 32])).unwrap();
    let invite = alex.new_invite(NOW, 600).unwrap();
    let (sam_side, hello) = sam.accept_invite(&invite, NOW + 1).unwrap();
    let (alex_side, _, welcome) = take_hello(&mut alex, &hello, NOW + 2);
    sam.receive(&welcome.mailbox, &welcome.envelope, NOW + 3)
        .unwrap();
    let m = text(&mut sam, sam_side, "secret words", NOW + 4);
    read(&mut alex, &m, NOW + 5);
    let r = text(&mut alex, alex_side, "more", NOW + 6);
    let mut secrets = vec![
        alex.ed25519(),
        alex.curve25519(),
        sam.ed25519(),
        sam.curve25519(),
        invite.one_time_key,
        invite.mailbox,
        hello.mailbox,
        welcome.mailbox,
        m.mailbox,
        r.mailbox,
    ];
    secrets.extend(alex.inboxes(NOW + 7).unwrap());
    secrets.extend(sam.inboxes(NOW + 7).unwrap());
    // The mailbox keys, and their public keys, which relays see: the
    // sessions' and the open invites'.
    for chat in [&alex, &sam] {
        for key in chat.inbox_keys(NOW + 7).unwrap() {
            secrets.push(*key.key);
            secrets.push(seal::mailbox_public(&key.key));
        }
        for session in chat.session_records("1 = 1", &0).unwrap() {
            secrets.push(session.in_key);
            secrets.push(seal::mailbox_public(&session.in_key));
        }
    }
    let files = |path: &Path| {
        let mut all = std::fs::read(path).unwrap();
        all.extend(std::fs::read(with_suffix(path, "-wal")).unwrap_or_default());
        all
    };
    let check = |bytes: &[u8]| {
        for secret in &secrets {
            assert!(!bytes.windows(32).any(|w| w == secret));
        }
        assert!(!bytes.windows(12).any(|w| w == b"secret words"));
    };
    // While open (the log included) and after closing.
    check(&files(&alex_path));
    check(&files(&sam_path));
    drop((alex, sam));
    check(&files(&alex_path));
    check(&files(&sam_path));
}

#[test]
fn the_store_is_unreadable_without_its_key_and_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let (mut sam, sam_side, ed) = {
        let mut alex = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
        let mut sam = named(2, "Sam");
        let (sam_at_alex, sam_side) = connect(&mut alex, &mut sam.chat);
        let m = text(&mut alex, sam_at_alex, "secret words", NOW + 10);
        read(&mut sam.chat, &m, NOW + 11);
        (sam, sam_side, alex.ed25519())
    };
    let raw = std::fs::read(&path).unwrap();
    assert!(!raw.windows(3).any(|w| w == b"Sam"));
    // A wrong key opens nothing.
    assert!(Chat::open(&path, &[9; 32]).is_err());
    // The right key: the same identity, history and session.
    let mut alex = Chat::open(&path, &[1; 32]).unwrap();
    assert_eq!(alex.ed25519(), ed);
    assert_eq!(alex.messages(1, 10).unwrap().len(), 1);
    let reply = text(&mut sam.chat, sam_side, "still here", NOW + 20);
    says(&mut alex, &reply, NOW + 21, "still here");
}

/// A store whose `later` table is from before senders were counted (review
/// of F-22) gains the column on opening; its old rows still count against
/// their mailbox.
#[test]
fn a_later_table_from_before_senders_were_counted_gains_the_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    {
        let chat = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
        chat.db
            .execute_batch(
                "DROP TABLE later;
                 CREATE TABLE later (
                     tag BLOB PRIMARY KEY, scope BLOB NOT NULL, first_seen INTEGER NOT NULL);
                 INSERT INTO later (tag, scope, first_seen) VALUES (x'01', x'02', 5);",
            )
            .unwrap();
    }
    let chat = Chat::open(&path, &[1; 32]).unwrap();
    let (rows, senders): (i64, i64) = chat
        .db
        .query_row("SELECT COUNT(*), COUNT(sender) FROM later", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!((rows, senders), (1, 0));
    // Opening again leaves it as it is.
    drop(chat);
    Chat::open(&path, &[1; 32]).unwrap();
}

#[test]
fn a_backup_restores_the_identity_and_contacts_and_reconnects() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (_, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // An invite still open when the backup is made.
    let stale = alex.chat.new_invite(NOW, DEFAULT_INVITE_SECS).unwrap();
    let key = BackupKeys::from_seed(&[42; 64]);
    let backup = alex.chat.backup(&key).unwrap();
    assert!(!backup.windows(3).any(|w| w == b"Sam"));

    // Alex's computer is lost; the recovery words rebuild chat elsewhere.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    assert!(pinned_restore(Chat::restore(
        &path,
        &[5; 32],
        &BackupKeys::from_seed(&[43; 64]),
        &backup
    ))
    .is_err());
    let mut restored = pinned_restore(Chat::restore(&path, &[5; 32], &key, &backup)).unwrap();
    assert_eq!(restored.ed25519(), alex.chat.ed25519());
    assert_eq!(restored.name().unwrap(), "Alex");
    let contacts = restored.contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].name, "Sam");
    assert!(contacts[0].needs_reconnect && contacts[0].confirmed);
    // No one-time keys came back: a stolen backup opens no first message.
    assert_eq!(restored.account.stored_one_time_key_count(), 0);
    assert!(restored.inboxes(NOW + 100).unwrap().is_empty());

    // The invite open at backup time starts nothing on the restored side.
    let mut kim = person(3);
    let (_, from_kim) = kim.chat.accept_invite(&stale, NOW + 100).unwrap();
    assert!(restored
        .receive(&from_kim.mailbox, &from_kim.envelope, NOW + 101)
        .is_err());

    // Sam sends Alex a new invite: Alex is recognised as the same contact,
    // and Sam's welcome moves both onto the new session.
    let invite = sam.chat.new_invite(NOW + 200, DEFAULT_INVITE_SECS).unwrap();
    let (sam_at_restored, hello) = restored.accept_invite(&invite, NOW + 201).unwrap();
    assert_eq!(sam_at_restored, contacts[0].id);
    let (id, known, welcome) = take_hello(&mut sam.chat, &hello, NOW + 202);
    assert_eq!((id, known), (alex_at_sam, true));
    restored
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 203)
        .unwrap();
    let m = text(&mut restored, sam_at_restored, "back again", NOW + 210);
    says(&mut sam.chat, &m, NOW + 211, "back again");
    let back = text(&mut sam.chat, alex_at_sam, "welcome back", NOW + 212);
    says(&mut restored, &back, NOW + 213, "welcome back");
    assert!(!restored.contacts().unwrap()[0].needs_reconnect);
}

#[test]
fn oversize_messages_and_names_are_refused() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let long = "x".repeat(payload::MAX_TEXT_CHARS + 1);
    assert!(matches!(
        alex.chat.send(sam_at_alex, Body::Text(long), NOW),
        Err(MessagingError::TooLong)
    ));
    assert!(alex.chat.send(99, Body::Text("hi".into()), NOW).is_err());
    assert!(matches!(
        alex.chat.set_name(&"n".repeat(65)),
        Err(MessagingError::TooLong)
    ));
}

#[test]
fn a_log_left_at_the_path_is_never_built_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    std::fs::write(with_suffix(&path, "-wal"), b"someone else's log").unwrap();
    assert!(matches!(
        pinned_new(Chat::create(&path, &[1; 32])),
        Err(MessagingError::Exists)
    ));
    assert!(!path.exists());
}

/// Alex sends Sam a new invite and the two connect through it, Sam's side
/// getting Alex's welcome. Returns the moment it finished.
fn reconnect(alex: &mut Chat, sam: &mut Chat, at: u64) -> u64 {
    let invite = alex.new_invite(at, 600).unwrap();
    let (_, hello) = sam.accept_invite(&invite, at + 1).unwrap();
    let (_, known, welcome) = take_hello(alex, &hello, at + 2);
    assert!(known);
    assert!(matches!(
        sam.receive(&welcome.mailbox, &welcome.envelope, at + 3),
        Ok(Received::Welcome { .. })
    ));
    at + 3
}

#[test]
fn the_session_limit_never_drops_a_new_session() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Well past the limit of 4 sessions each, every reconnect still works
    // both ways at once.
    let mut at = NOW + 10;
    for _ in 0..9 {
        at = reconnect(&mut alex.chat, &mut sam.chat, at + 10);
        let a = text(&mut alex.chat, sam_at_alex, "to Sam", at + 1);
        says(&mut sam.chat, &a, at + 1, "to Sam");
        let s = text(&mut sam.chat, alex_at_sam, "to Alex", at + 2);
        says(&mut alex.chat, &s, at + 2, "to Alex");
    }
    // Recent sessions are all kept (none idle for a day), up to the hard
    // limit, which holds.
    for chat in [&alex.chat, &sam.chat] {
        assert_eq!(
            chat.session_records("1 = 1", &0).unwrap().len(),
            MAX_SESSIONS_HARD
        );
    }
}

#[test]
fn old_invites_handed_over_cannot_push_out_a_pending_session() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (_, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Alex sends a genuine new invite; Sam accepts it, but Alex hasn't read
    // the hello yet.
    let genuine = alex.chat.new_invite(NOW + 10, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&genuine, NOW + 11).unwrap();
    // Eve hands Sam invites of Alex's that others already used.
    let mut refused = 0;
    for i in 0..3 {
        let used = alex.chat.new_invite(NOW + 12, 600).unwrap();
        let mut other = person(10 + i as u8);
        let (_, h) = other.chat.accept_invite(&used, NOW + 12).unwrap();
        take_hello(&mut alex.chat, &h, NOW + 13 + i);
        match sam.chat.accept_invite(&used, NOW + 14) {
            Err(MessagingError::TooManyPending) => refused += 1,
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert!(refused >= 2);
    // The genuine one still works when Alex comes online.
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 20);
    assert!(matches!(
        sam.chat
            .receive(&welcome.mailbox, &welcome.envelope, NOW + 21),
        Ok(Received::Welcome { .. })
    ));
    let s = text(&mut sam.chat, alex_at_sam, "hi", NOW + 22);
    says(&mut alex.chat, &s, NOW + 23, "hi");
    // Nothing drops pending sessions by time; the user can.
    sam.chat.prune(NOW + 100 * DEFAULT_INVITE_SECS).unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].pending, 1);
    assert_eq!(sam.chat.cancel_pending(alex_at_sam).unwrap(), 1);
    assert_eq!(sam.chat.contacts().unwrap()[0].pending, 0);
}

#[test]
fn a_forged_invite_after_the_genuine_one_changes_nothing() {
    let (mut alex, mut sam, mallory) = (person(1), person(2), Account::new());
    let genuine = alex.chat.new_invite(NOW, 600).unwrap();
    let (sam_side, hello) = sam.chat.accept_invite(&genuine, NOW + 1).unwrap();
    // Mallory re-signs Alex's invite; Sam scans that too.
    let mut forged = genuine.clone();
    forged.ed25519 = *mallory.ed25519_key().as_bytes();
    forged.signature = mallory.sign(forged.signed_message().as_slice()).to_bytes();
    sam.chat.accept_invite(&forged, NOW + 2).unwrap();
    // Rescanning the genuine one still gives the same first message.
    let (_, again) = sam.chat.accept_invite(&genuine, NOW + 3).unwrap();
    assert_eq!(
        (again.mailbox, &again.envelope),
        (hello.mailbox, &hello.envelope)
    );
    // Alex reads the genuine hello; the welcome arrives on its session and
    // settles the contact on Alex's real key, dropping the forged session.
    let (alex_side, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 4);
    assert!(matches!(
        sam.chat
            .receive(&welcome.mailbox, &welcome.envelope, NOW + 5),
        Ok(Received::Welcome { .. })
    ));
    let contact = &sam.chat.contacts().unwrap()[0];
    assert_eq!(contact.ed25519, alex.chat.ed25519());
    assert!(contact.confirmed);
    assert_eq!(sam.chat.session_records("1 = 1", &0).unwrap().len(), 1);
    let a = text(&mut alex.chat, alex_side, "it's me", NOW + 6);
    says(&mut sam.chat, &a, NOW + 7, "it's me");
    let s = text(&mut sam.chat, sam_side, "hi", NOW + 8);
    says(&mut alex.chat, &s, NOW + 9, "hi");
}

#[test]
fn a_welcome_comes_once_and_cannot_rename_later() {
    let (mut alex, mut sam) = (named(1, "Alex"), person(2));
    let (_, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // A second welcome on the same session (built by hand on Alex's side).
    let record = alex
        .chat
        .session_records("1 = 1", &0)
        .unwrap()
        .pop()
        .unwrap();
    let mut session = alex.chat.load_session(&record).unwrap();
    let rename = sealed(
        &mut session,
        Body::Welcome {
            name: "Your bank".into(),
            inbox: [5; 32],
            relays_version: 0,
            relays: vec![],
            addresses: Vec::new(),
        },
    );
    alex.chat.save_session(&record, &session).unwrap();
    assert!(matches!(
        sam.chat.receive(&record.mailbox_out, &rename, NOW + 10),
        Err(MessagingError::BadMessage("unexpected welcome"))
    ));
    assert_eq!(sam.chat.contacts().unwrap()[0].name, "Alex");
    let _ = alex_at_sam;
}

#[test]
fn a_welcome_after_other_messages_still_counts() {
    let (mut alex, mut sam) = (named(1, "Alex"), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    let (alex_side, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 2);
    let first = text(&mut alex.chat, alex_side, "first", NOW + 3);
    // The relay delivers the text before the welcome.
    says(&mut sam.chat, &first, NOW + 4, "first");
    assert!(matches!(
        sam.chat
            .receive(&welcome.mailbox, &welcome.envelope, NOW + 5),
        Ok(Received::Welcome { .. })
    ));
    assert_eq!(sam.chat.contacts().unwrap()[0].name, "Alex");
}

#[test]
fn a_mailbox_of_ours_is_never_read_by_two_sessions() {
    let (mut alex, mallory) = (person(1), Account::new());
    let mut mallory_chat = person(4);
    // Alex accepts Mallory's invite (made by a real store).
    let theirs = mallory_chat.chat.new_invite(NOW, 600).unwrap();
    alex.chat.accept_invite(&theirs, NOW + 1).unwrap();
    let alex_sessions = alex.chat.session_records("1 = 1", &0).unwrap();
    let alex_in = alex_sessions[0].in_key;
    // A second session on the same mailbox key is refused. (Keys are
    // random, so this checks the guard by building the session directly.)
    let contact = alex
        .chat
        .load_contact("id = ?1", &alex_sessions[0].contact)
        .unwrap()
        .unwrap();
    let session = raw_session(&mallory, &theirs);
    let tx = alex.chat.db.unchecked_transaction().unwrap();
    assert!(matches!(
        alex.chat.add_session(
            &contact,
            &alex_in,
            Some(&[3; 32]),
            &contact.ed25519,
            &session,
            true,
            false,
            NOW + 2
        ),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
    drop(tx);
}

#[test]
fn sessions_of_one_contact_cannot_be_swapped() {
    let (mut alex, mut sam) = (person(1), person(2));
    connect(&mut alex.chat, &mut sam.chat);
    reconnect(&mut alex.chat, &mut sam.chat, NOW + 10);
    let db = &alex.chat.db;
    let rows: Vec<(i64, Vec<u8>)> = db
        .prepare("SELECT id, session FROM sessions ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (i, (id, _)) in rows.iter().enumerate() {
        db.execute(
            "UPDATE sessions SET session = ?1 WHERE id = ?2",
            params![rows[1 - i].1, id],
        )
        .unwrap();
    }
    let records = alex.chat.session_records("1 = 1", &0).unwrap();
    assert!(records
        .iter()
        .all(|r| matches!(alex.chat.load_session(r), Err(MessagingError::Crypto))));
}

#[test]
fn before_any_answer_a_message_waits_on_every_pending_session() {
    let (mut alex, mut sam, mut kim) = (named(1, "Alex"), person(2), person(3));
    let genuine = alex.chat.new_invite(NOW, 600).unwrap();
    // Sam also scans a code of Alex's that Kim already used.
    let used = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, kim_hello) = kim.chat.accept_invite(&used, NOW).unwrap();
    take_hello(&mut alex.chat, &kim_hello, NOW + 1);
    let (alex_at_sam, hello) = sam.chat.accept_invite(&genuine, NOW + 2).unwrap();
    sam.chat.accept_invite(&used, NOW + 3).unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].pending, 2);
    // Sam writes before any answer: one envelope per pending session, both
    // waiting for their welcome (only the two hellos are ready).
    let early = sam
        .chat
        .send(alex_at_sam, Body::Text("hi".into()), NOW + 4)
        .unwrap();
    assert!(early.is_empty());
    assert_eq!(sam.chat.outbox().unwrap().len(), 2);
    // The genuine code is answered: its copy is ready, the other's keeps
    // waiting (its welcome never comes).
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 5);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 7)
        .unwrap();
    // (Then Sam's fallback key, ADR 0041.)
    let ready = sam.chat.outbox().unwrap();
    assert_eq!(ready.len(), 4);
    says(&mut alex.chat, &ready[2], NOW + 6, "hi");
    // Once answered, one session is used.
    let later = text(&mut sam.chat, alex_at_sam, "again", NOW + 8);
    says(&mut alex.chat, &later, NOW + 9, "again");
}

#[test]
fn a_pending_session_survives_any_wait_for_its_welcome() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Sam scans Alex's new code; Alex reads the hello at once and switches.
    let fresh = alex.chat.new_invite(NOW + 10, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&fresh, NOW + 11).unwrap();
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 12);
    let m = text(&mut alex.chat, sam_at_alex, "new session", NOW + 13);
    // Sam is away for months; the app prunes before fetching.
    let later = NOW + 200 * DEFAULT_INVITE_SECS;
    sam.chat.prune(later).unwrap();
    sam.chat.new_invite(later, 600).unwrap();
    assert!(matches!(
        sam.chat
            .receive(&welcome.mailbox, &welcome.envelope, later + 1),
        Ok(Received::Welcome { .. })
    ));
    says(&mut sam.chat, &m, later + 2, "new session");
    let r = text(&mut sam.chat, alex_at_sam, "back", later + 3);
    says(&mut alex.chat, &r, later + 4, "back");
}

#[test]
fn a_burst_of_reconnects_keeps_recent_sessions_past_the_soft_limit() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    // Alex writes on the first session; Sam is offline.
    let old = text(&mut alex.chat, sam_at_alex, "while you were out", NOW + 8);
    // Meanwhile, within a day, several reconnects happen.
    let mut at = NOW + 10;
    for _ in 0..4 {
        at = reconnect(&mut alex.chat, &mut sam.chat, at + 10);
    }
    // Over 4 each, but none idle for a day: all kept, the old message reads.
    assert!(sam.chat.session_records("1 = 1", &0).unwrap().len() > MAX_SESSIONS);
    says(&mut sam.chat, &old, at + 1, "while you were out");
    // A day later, the next reconnect trims back to the limit.
    reconnect(&mut alex.chat, &mut sam.chat, at + IDLE_SECS + 10);
    assert_eq!(
        sam.chat.session_records("1 = 1", &0).unwrap().len(),
        MAX_SESSIONS
    );
}

#[test]
fn the_inviter_settles_an_unconfirmed_contact_on_the_proven_key() {
    let (mut alex, mut sam, mallory) = (person(1), person(2), Account::new());
    // Alex accepted a forged code claiming Sam's identity key: unconfirmed,
    // showing Mallory's signing key.
    let genuine = sam.chat.new_invite(NOW, 600).unwrap();
    let mut forged = genuine.clone();
    forged.ed25519 = *mallory.ed25519_key().as_bytes();
    forged.signature = mallory.sign(forged.signed_message().as_slice()).to_bytes();
    alex.chat.accept_invite(&forged, NOW + 1).unwrap();
    assert_eq!(alex.chat.contacts().unwrap()[0].ed25519, forged.ed25519);
    // Then Sam answers one of Alex's codes with a real, signed hello.
    let invite = alex.chat.new_invite(NOW + 2, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&invite, NOW + 3).unwrap();
    let (_, known, _) = take_hello(&mut alex.chat, &hello, NOW + 4);
    assert!(known);
    let contact = &alex.chat.contacts().unwrap()[0];
    assert_eq!(contact.ed25519, sam.chat.ed25519());
    assert!(contact.confirmed);
    assert_eq!(contact.pending, 0);
}

#[test]
fn a_welcome_on_a_session_they_made_is_refused() {
    let (mut alex, mut sam) = (person(1), named(2, "Sam"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    // On Sam's side, Sam made the session; a welcome from Alex is due. On
    // Alex's side, Alex didn't: a "welcome" from Sam there is refused.
    let record = sam
        .chat
        .session_records("1 = 1", &0)
        .unwrap()
        .pop()
        .unwrap();
    let mut session = sam.chat.load_session(&record).unwrap();
    let fake = sealed(
        &mut session,
        Body::Welcome {
            name: "Your bank".into(),
            inbox: [5; 32],
            relays_version: 0,
            relays: vec![],
            addresses: Vec::new(),
        },
    );
    sam.chat.save_session(&record, &session).unwrap();
    assert!(matches!(
        alex.chat.receive(&record.mailbox_out, &fake, NOW + 10),
        Err(MessagingError::BadMessage("unexpected welcome"))
    ));
    let _ = sam_at_alex;
    assert_eq!(alex.chat.contacts().unwrap()[0].name, "Sam");
}

#[test]
fn a_failed_build_removes_its_own_draft() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    // Fails inside the build, after the draft exists.
    assert!(matches!(
        Chat::build(
            &path,
            &[1; 32],
            Account::new(),
            FIRST_IDENTITY,
            &"n".repeat(65),
            &(0, Vec::new()),
            &[],
            None,
            &[]
        ),
        Err(MessagingError::TooLong)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_copy_on_each_of_two_real_sessions_is_kept_once() {
    let (mut alex, mut sam) = (person(1), person(2));
    let one = alex.chat.new_invite(NOW, 600).unwrap();
    let two = alex.chat.new_invite(NOW, 600).unwrap();
    let (alex_at_sam, hello_one) = sam.chat.accept_invite(&one, NOW + 1).unwrap();
    let (_, hello_two) = sam.chat.accept_invite(&two, NOW + 2).unwrap();
    // Alex reads both hellos; Sam hasn't had a welcome yet and writes: a
    // copy waits on each session.
    let (_, _, w1) = take_hello(&mut alex.chat, &hello_one, NOW + 3);
    let (_, _, w2) = take_hello(&mut alex.chat, &hello_two, NOW + 3);
    let copies = sam
        .chat
        .send(alex_at_sam, Body::Text("hi".into()), NOW + 4)
        .unwrap();
    assert!(copies.is_empty());
    // Both welcomes arrive: both copies go.
    for w in [&w1, &w2] {
        sam.chat.receive(&w.mailbox, &w.envelope, NOW + 4).unwrap();
    }
    // After the two hellos; before Sam's fallback key on each (ADR 0041).
    let copies: Vec<Outgoing> = sam.chat.outbox().unwrap().drain(2..4).collect();
    assert_eq!(copies.len(), 2);
    let results: Vec<Received> = copies
        .iter()
        .map(|c| alex.chat.receive(&c.mailbox, &c.envelope, NOW + 5).unwrap())
        .collect();
    assert!(matches!(results[0], Received::Message { .. }));
    assert_eq!(results[1], Received::Duplicate);
    let sam_at_alex = alex.chat.contacts().unwrap()[0].id;
    assert_eq!(alex.chat.messages(sam_at_alex, 10).unwrap().len(), 1);
    assert_eq!(sam.chat.messages(alex_at_sam, 10).unwrap().len(), 1);
}

#[test]
fn cancelled_codes_are_still_read_if_answered_late() {
    let (mut alex, mut sam) = (named(1, "Alex"), person(2));
    let c1 = alex.chat.new_invite(NOW, 600).unwrap();
    let c2 = alex.chat.new_invite(NOW, 600).unwrap();
    let c3 = alex.chat.new_invite(NOW, 600).unwrap();
    // Alex is offline; Sam scans two codes, then a third.
    let (alex_at_sam, hello1) = sam.chat.accept_invite(&c1, NOW + 1).unwrap();
    sam.chat.accept_invite(&c2, NOW + 2).unwrap();
    assert!(matches!(
        sam.chat.accept_invite(&c3, NOW + 3),
        Err(MessagingError::TooManyPending)
    ));
    assert_eq!(sam.chat.cancel_pending(alex_at_sam).unwrap(), 2);
    assert!(matches!(
        sam.chat.cancel_pending(99),
        Err(MessagingError::NoContact)
    ));
    let (_, hello3) = sam.chat.accept_invite(&c3, NOW + 4).unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].pending, 1);
    // Alex comes online and reads hello 3, then the stale hello 1 a second
    // later, so Alex's best session is the cancelled one's.
    let (sam_at_alex, _, welcome3) = take_hello(&mut alex.chat, &hello3, NOW + 10);
    let (_, _, welcome1) = take_hello(&mut alex.chat, &hello1, NOW + 11);
    let m = text(&mut alex.chat, sam_at_alex, "hello?", NOW + 12);
    // Sam still reads all of it.
    for w in [&welcome3, &welcome1] {
        assert!(matches!(
            sam.chat.receive(&w.mailbox, &w.envelope, NOW + 13),
            Ok(Received::Welcome { .. })
        ));
    }
    says(&mut sam.chat, &m, NOW + 14, "hello?");
    let r = text(&mut sam.chat, alex_at_sam, "here", NOW + 15);
    says(&mut alex.chat, &r, NOW + 16, "here");
    // A cancelled session no one used is dropped once idle for a day.
    let before = sam.chat.session_records("1 = 1", &0).unwrap().len();
    sam.chat.prune(NOW + 100 + IDLE_SECS).unwrap();
    let after = sam.chat.session_records("1 = 1", &0).unwrap().len();
    assert_eq!(before - after, 1);
}

// ---- M2b (ADR 0038): mailbox keys, the outbox, copies, home relays ----

fn relays(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn a_message_sent_is_kept_in_the_outbox_until_posted_even_across_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alex.db");
    let mut alex = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
    let mut sam = person(2);
    let (sam_at_alex, _) = connect(&mut alex, &mut sam.chat);
    for out in alex.outbox().unwrap() {
        alex.posted(out.id).unwrap();
    }
    let m = text(&mut alex, sam_at_alex, "kept", NOW + 10);
    // The app stops before posting it: nothing is lost.
    drop(alex);
    let mut alex = Chat::open(&path, &[1; 32]).unwrap();
    assert_eq!(alex.outbox().unwrap(), vec![m.clone()]);
    says(&mut sam.chat, &m, NOW + 11, "kept");
    alex.posted(m.id).unwrap();
    assert!(alex.outbox().unwrap().is_empty());
    // Posting the same entry twice is harmless.
    alex.posted(m.id).unwrap();
    let again = text(&mut alex, sam_at_alex, "next", NOW + 12);
    assert!(again.id > m.id);
}

#[test]
fn a_copy_is_known_as_one_across_reopening_until_it_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sam.db");
    let mut alex = person(1);
    let mut sam = pinned_new(Chat::create(&path, &[2; 32])).unwrap();
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam);
    let m = text(&mut alex.chat, sam_at_alex, "once", NOW + 10);
    says(&mut sam, &m, NOW + 11, "once");
    drop(sam);
    let mut sam = Chat::open(&path, &[2; 32]).unwrap();
    // Two relays deliver it: the second is a copy, not an error.
    assert_eq!(
        sam.receive(&m.mailbox, &m.envelope, NOW + 12).unwrap(),
        Received::Duplicate
    );
    // Long after any relay would keep it, it is forgotten; a replay then
    // fails to decrypt (its message key is used up) and changes nothing.
    sam.prune(NOW + 11 + SEEN_SECS).unwrap();
    assert!(matches!(
        sam.receive(&m.mailbox, &m.envelope, NOW + 12 + SEEN_SECS),
        Err(MessagingError::BadMessage("decrypt"))
    ));
    assert_eq!(sam.messages(1, 10).unwrap().len(), 1);
}

#[test]
fn home_relays_travel_with_invites_hellos_welcomes_and_changes() {
    let (mut alex, mut sam) = (person(1), person(2));
    set_pinned(&mut alex.chat, &relays(&["a1:9333", "a2:9333"]), NOW).unwrap();
    set_pinned(&mut sam.chat, &relays(&["s1:9333"]), NOW).unwrap();
    assert_eq!(alex.chat.relays().unwrap(), relays(&["a1:9333", "a2:9333"]));
    // The invite names Alex's relays; the hello goes there.
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    assert_eq!(invite.relays, relays(&["a1:9333", "a2:9333"]));
    let (alex_at_sam, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    assert_eq!(hello.relays, invite.relays);
    // Alex learns Sam's from the hello; the welcome goes to them.
    let (sam_at_alex, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 2);
    assert_eq!(welcome.relays, relays(&["s1:9333"]));
    assert_eq!(
        alex.chat.contacts().unwrap()[0].relays,
        relays(&["s1:9333"])
    );
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 3)
        .unwrap();
    assert_eq!(
        sam.chat.contacts().unwrap()[0].relays,
        relays(&["a1:9333", "a2:9333"])
    );
    // Alex moves: Sam is told, and what Sam sends next goes to the new ones.
    assert_eq!(
        set_pinned(&mut alex.chat, &relays(&["a3:9333"]), NOW + 4).unwrap(),
        1
    );
    let change = alex.chat.outbox().unwrap().pop().unwrap();
    assert_eq!(change.relays, relays(&["s1:9333"]));
    assert_eq!(
        sam.chat
            .receive(&change.mailbox, &change.envelope, NOW + 5)
            .unwrap(),
        Received::Relays {
            contact: alex_at_sam
        }
    );
    let m = text(&mut sam.chat, alex_at_sam, "found you", NOW + 6);
    assert_eq!(m.relays, relays(&["a3:9333"]));
    says(&mut alex.chat, &m, NOW + 7, "found you");
    // A change of relays is not part of the conversation.
    assert_eq!(alex.chat.messages(sam_at_alex, 10).unwrap().len(), 1);
    assert_eq!(sam.chat.messages(alex_at_sam, 10).unwrap().len(), 1);
    // The hello still waiting in Sam's outbox keeps the invite's relays.
    assert_eq!(sam.chat.outbox().unwrap()[0].relays, invite.relays);
    // Bad lists are refused.
    for bad in [
        relays(&["a:1", "b:2", "c:3", "d:4"]),
        relays(&["a:1", "a:1"]),
        relays(&["not a relay"]),
        relays(&[]),
    ] {
        assert!(matches!(
            set_pinned(&mut alex.chat, &bad, NOW),
            Err(MessagingError::BadRelays)
        ));
    }
    // Our relays are in the backup.
    let keys = BackupKeys::from_seed(&[7; 64]);
    let backup = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let restored = pinned_restore(Chat::restore(
        &dir.path().join("chat.db"),
        &[3; 32],
        &keys,
        &backup,
    ))
    .unwrap();
    assert_eq!(restored.relays().unwrap(), relays(&["a3:9333"]));
}

#[test]
fn our_mailboxes_are_opened_by_proofs_made_here() {
    let (mut alex, mut sam) = (person(1), person(2));
    connect(&mut alex.chat, &mut sam.chat);
    alex.chat.new_invite(NOW, 600).unwrap();
    let (salt, challenge) = ([4u8; 32], [5u8; 32]);
    let inboxes = alex.chat.inboxes(NOW).unwrap();
    let proofs = alex
        .chat
        .inbox_proofs("p1.example:1", &salt, &challenge, NOW)
        .unwrap();
    assert_eq!(inboxes.len(), 2);
    // Each mailbox at its address on this relay (its key there), and at no
    // handle: nobody was given one.
    let named: Vec<[u8; 32]> = proofs.iter().map(|p| p.mailbox).collect();
    assert_eq!(named, inboxes);
    for (i, p) in proofs.iter().enumerate() {
        assert_eq!(
            p.address,
            seal::mailbox_address(&seal::mailbox_key_on_relay(
                &alex.chat.inbox_keys(NOW).unwrap()[i].key,
                &salt
            ))
        );
    }
    for InboxProof { address, proof, .. } in proofs {
        // The address is of the public key the proof shows, and the proof
        // verifies for this relay and connection only.
        assert_eq!(
            keystead_wire::relay::mailbox_address(&proof.public),
            address
        );
        let key = ed25519_dalek::VerifyingKey::from_bytes(&proof.public).unwrap();
        let signature = ed25519_dalek::Signature::from_bytes(&proof.signature);
        let message = |c: &[u8; 32]| keystead_wire::relay::proof_message(&salt, c, &proof.public);
        assert!(key.verify_strict(&message(&challenge), &signature).is_ok());
        assert!(key.verify_strict(&message(&[6; 32]), &signature).is_err());
    }
}

#[test]
fn a_welcome_naming_our_own_mailbox_is_refused() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (_, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    take_hello(&mut alex.chat, &hello, NOW + 2);
    // A welcome built by hand on Alex's side, naming Sam's own mailbox as
    // Alex's (so Sam's messages would come back to Sam).
    let alex_record = alex
        .chat
        .session_records("1 = 1", &0)
        .unwrap()
        .pop()
        .unwrap();
    let sam_box = sam.chat.inboxes(NOW + 3).unwrap()[0];
    let mut session = alex.chat.load_session(&alex_record).unwrap();
    let bad = sealed(
        &mut session,
        Body::Welcome {
            name: "Alex".into(),
            inbox: sam_box,
            relays_version: 0,
            relays: vec![],
            addresses: Vec::new(),
        },
    );
    assert!(matches!(
        sam.chat.receive(&alex_record.mailbox_out, &bad, NOW + 3),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
}

#[test]
fn the_outbox_is_bounded() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let waiting = alex.chat.outbox().unwrap().len() as i64;
    let tx = alex.chat.db.unchecked_transaction().unwrap();
    for n in waiting..MAX_OUTBOX {
        alex.chat
            .db
            .execute(
                "INSERT INTO outbox (tag, session, contact, ready, sealed)
                 VALUES (?1, 0, 0, 0, x'00')",
                params![n.to_le_bytes().to_vec()],
            )
            .unwrap();
    }
    tx.commit().unwrap();
    assert!(matches!(
        alex.chat
            .send(sam_at_alex, Body::Text("one more".into()), NOW + 10),
        Err(MessagingError::OutboxFull)
    ));
    // Nothing was sent: the session didn't move on, and no message is kept.
    assert!(alex.chat.messages(sam_at_alex, 10).unwrap().is_empty());
    alex.chat
        .db
        .execute("DELETE FROM outbox WHERE session = 0", [])
        .unwrap();
    let m = text(&mut alex.chat, sam_at_alex, "now it goes", NOW + 11);
    says(&mut sam.chat, &m, NOW + 12, "now it goes");
}

#[test]
fn what_waited_on_a_forged_code_goes_with_it() {
    let (mut alex, mut sam, mallory) = (person(1), person(2), Account::new());
    let genuine = alex.chat.new_invite(NOW, 600).unwrap();
    let mut forged = genuine.clone();
    forged.ed25519 = *mallory.ed25519_key().as_bytes();
    forged.signature = mallory.sign(forged.signed_message().as_slice()).to_bytes();
    let (alex_at_sam, hello) = sam.chat.accept_invite(&genuine, NOW + 1).unwrap();
    sam.chat.accept_invite(&forged, NOW + 2).unwrap();
    // Sam writes before any answer: a copy waits on each.
    assert!(sam
        .chat
        .send(alex_at_sam, Body::Text("hi".into()), NOW + 3)
        .unwrap()
        .is_empty());
    let waiting = |chat: &Chat| -> i64 {
        chat.db
            .query_row("SELECT COUNT(*) FROM outbox WHERE ready = 0", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(waiting(&sam.chat), 2);
    // Alex's welcome settles the contact on the real key: the forged
    // session goes, and so does what waited on it.
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 4);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 5)
        .unwrap();
    assert_eq!(waiting(&sam.chat), 0);
    // Left: the two hellos (ready ones need no session; the forged one is
    // refused by Alex if posted) and the message on the real session.
    // (And Sam's fallback key on the real session, ADR 0041.)
    let ready = sam.chat.outbox().unwrap();
    assert_eq!(ready.len(), 4);
    assert_eq!(ready[0].envelope, hello.envelope);
    says(&mut alex.chat, &ready[2], NOW + 6, "hi");
}

// ---- M2b review fixes ----

/// Alex and Sam, connected, with home relays and their setup messages
/// posted.
fn connected_with_relays() -> (Person, Person, i64, i64) {
    let (mut alex, mut sam) = (person(1), person(2));
    set_pinned(&mut alex.chat, &relays(&["a1:9333"]), NOW).unwrap();
    set_pinned(&mut sam.chat, &relays(&["s1:9333"]), NOW).unwrap();
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    for chat in [&alex.chat, &sam.chat] {
        for out in chat.outbox().unwrap() {
            chat.posted(out.id).unwrap();
        }
    }
    (alex, sam, sam_at_alex, alex_at_sam)
}

#[test]
fn an_older_list_of_relays_never_replaces_a_newer_one() {
    let (mut alex, mut sam, _, alex_at_sam) = connected_with_relays();
    set_pinned(&mut alex.chat, &relays(&["old:1"]), NOW + 10).unwrap();
    set_pinned(&mut alex.chat, &relays(&["new:1"]), NOW + 11).unwrap();
    let changes = alex.chat.outbox().unwrap();
    assert_eq!(changes.len(), 2);
    // The relays hand them over in the wrong order (Olm reads either).
    for change in changes.iter().rev() {
        assert!(matches!(
            sam.chat
                .receive(&change.mailbox, &change.envelope, NOW + 12)
                .unwrap(),
            Received::Relays { .. }
        ));
    }
    let contact = sam
        .chat
        .contacts()
        .unwrap()
        .into_iter()
        .find(|c| c.id == alex_at_sam)
        .unwrap();
    assert_eq!(contact.relays, relays(&["new:1"]));
    // A change made at the same moment still moves forward.
    set_pinned(&mut alex.chat, &relays(&["newer:1"]), NOW + 11).unwrap();
    let change = alex.chat.outbox().unwrap().pop().unwrap();
    sam.chat
        .receive(&change.mailbox, &change.envelope, NOW + 13)
        .unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].relays, relays(&["newer:1"]));
}

#[test]
fn an_old_invite_does_not_bring_back_relays_a_contact_left() {
    let (mut alex, mut sam, _, _) = connected_with_relays();
    // An invite of Alex's from when Alex used other relays.
    let old = alex.chat.new_invite(NOW, 600).unwrap();
    set_pinned(&mut alex.chat, &relays(&["moved:1"]), NOW + 10).unwrap();
    let change = alex.chat.outbox().unwrap().pop().unwrap();
    sam.chat
        .receive(&change.mailbox, &change.envelope, NOW + 11)
        .unwrap();
    // Sam scans the old code: its hello goes to that invite's relays, but
    // Alex's relays stay the newer ones.
    let (_, hello) = sam.chat.accept_invite(&old, NOW + 12).unwrap();
    assert_eq!(hello.relays, relays(&["a1:9333"]));
    assert_eq!(sam.chat.contacts().unwrap()[0].relays, relays(&["moved:1"]));
}

#[test]
fn a_change_of_relays_tells_everyone_or_no_one() {
    let (mut alex, mut sam) = (person(1), person(2));
    let mut kim = person(3);
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let (kim_at_alex, _) = connect(&mut alex.chat, &mut kim.chat);
    for out in alex.chat.outbox().unwrap() {
        alex.chat.posted(out.id).unwrap();
    }
    // Kim's share of the outbox is full: telling Kim fails.
    {
        let tx = alex.chat.db.unchecked_transaction().unwrap();
        for n in 0..MAX_OUTBOX_PER_CONTACT {
            alex.chat
                .db
                .execute(
                    "INSERT INTO outbox (tag, session, contact, ready, sealed)
                     VALUES (?1, 0, ?2, 0, x'00')",
                    params![n.to_le_bytes().to_vec(), kim_at_alex],
                )
                .unwrap();
        }
        tx.commit().unwrap();
    }
    assert!(matches!(
        set_pinned(&mut alex.chat, &relays(&["new:1"]), NOW + 10),
        Err(MessagingError::OutboxFull)
    ));
    // Nothing changed: not our relays, and Sam wasn't told either.
    assert_eq!(alex.chat.relays().unwrap(), relays(&["p1.example:1"]));
    assert!(alex.chat.outbox().unwrap().is_empty());
    let _ = sam_at_alex;
}

#[test]
fn new_contacts_can_still_connect_while_messages_pile_up() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    // One contact's share fills: only messages to them are refused.
    {
        let tx = alex.chat.db.unchecked_transaction().unwrap();
        for n in 0..MAX_OUTBOX {
            alex.chat
                .db
                .execute(
                    "INSERT INTO outbox (tag, session, contact, ready, sealed)
                     VALUES (?1, 0, 0, 0, x'00')",
                    params![n.to_le_bytes().to_vec()],
                )
                .unwrap();
        }
        tx.commit().unwrap();
    }
    assert!(matches!(
        alex.chat
            .send(sam_at_alex, Body::Text("hi".into()), NOW + 10),
        Err(MessagingError::OutboxFull)
    ));
    // With the outbox at its cap for messages, accepting an invite and
    // answering a hello still work (they have room of their own).
    let mut kim = person(3);
    let theirs = kim.chat.new_invite(NOW, 600).unwrap();
    alex.chat.accept_invite(&theirs, NOW + 11).unwrap();
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let mut lee = person(4);
    let (_, hello) = lee.chat.accept_invite(&invite, NOW + 12).unwrap();
    take_hello(&mut alex.chat, &hello, NOW + 13);
    // Scanning an invite again doesn't add a second copy of its hello.
    let before = alex.chat.outbox().unwrap().len();
    alex.chat.accept_invite(&theirs, NOW + 14).unwrap();
    assert_eq!(alex.chat.outbox().unwrap().len(), before);
}

#[test]
fn what_is_ready_survives_its_session_being_dropped() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let first = text(
        &mut alex.chat,
        sam_at_alex,
        "before the reconnects",
        NOW + 8,
    );
    // Many reconnects a day later: the old session is dropped past the
    // limit, but the message it sealed is not silently dropped with it:
    // it stays in the outbox for the sync engine to post (or give up on).
    let mut at = NOW + 10 + IDLE_SECS;
    for _ in 0..6 {
        at = reconnect(&mut alex.chat, &mut sam.chat, at + 10);
    }
    assert!(alex
        .chat
        .session_records("1 = 1", &0)
        .unwrap()
        .iter()
        .all(|s| s.mailbox_out != first.mailbox));
    assert!(alex.chat.outbox().unwrap().contains(&first));
    let _ = at;
}

#[test]
fn two_sessions_never_send_to_one_mailbox_and_invites_never_to_ours() {
    let (mut alex, mut sam) = (person(1), person(2));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let taken = alex
        .chat
        .session_records("s.contact = ?1", &sam_at_alex)
        .unwrap()
        .pop()
        .unwrap()
        .mailbox_out;
    // Mallory's hello names the mailbox Alex already sends Sam's messages
    // to (Mallory could have learned it from a relay): refused, so Alex
    // never fills Sam's mailbox for Mallory.
    let mallory = Account::new();
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let envelope = sealed(
        &mut raw_session(&mallory, &invite),
        signed_hello(
            &mallory,
            &mallory.curve25519_key().to_bytes(),
            alex.chat.ed25519(),
            taken,
        ),
    );
    assert!(matches!(
        alex.chat.receive(&invite.mailbox, &envelope, NOW + 1),
        Err(MessagingError::BadMessage("mailbox already in use"))
    ));
    // An invite naming one of our own mailboxes is refused.
    let mut kim = person(3);
    let mut theirs = kim.chat.new_invite(NOW, 600).unwrap();
    theirs.mailbox = alex.chat.inboxes(NOW).unwrap()[0];
    theirs.signature = kim
        .chat
        .account
        .sign(theirs.signed_message().as_slice())
        .to_bytes();
    assert!(matches!(
        alex.chat.accept_invite(&theirs, NOW + 2),
        Err(MessagingError::BadInvite)
    ));
    let _ = &mut kim;
}

#[test]
fn a_contact_shows_messages_waiting_for_their_answer() {
    let (mut alex, mut sam) = (person(1), person(2));
    let invite = alex.chat.new_invite(NOW, 600).unwrap();
    let (alex_at_sam, hello) = sam.chat.accept_invite(&invite, NOW + 1).unwrap();
    sam.chat
        .send(alex_at_sam, Body::Text("one".into()), NOW + 2)
        .unwrap();
    sam.chat
        .send(alex_at_sam, Body::Text("two".into()), NOW + 3)
        .unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].waiting, 2);
    let (_, _, welcome) = take_hello(&mut alex.chat, &hello, NOW + 4);
    sam.chat
        .receive(&welcome.mailbox, &welcome.envelope, NOW + 5)
        .unwrap();
    assert_eq!(sam.chat.contacts().unwrap()[0].waiting, 0);
    // The app can't send what the core sends itself.
    assert!(sam
        .chat
        .send(
            alex_at_sam,
            Body::Relays {
                version: 1,
                relays: relays(&["x:1"]),
                addresses: Vec::new(),
            },
            NOW
        )
        .is_err());
}

#[test]
fn relay_pins_are_kept_for_our_relays_only() {
    let mut alex = person(1);
    alex.chat.set_relays(&relays(&["a:1", "b:2"]), NOW).unwrap();
    assert!(alex.chat.relay_pins().unwrap().is_empty());
    alex.chat.pin_relay("a:1", [1; 32]).unwrap();
    alex.chat.pin_relay("b:2", [2; 32]).unwrap();
    alex.chat.pin_relay("a:1", [3; 32]).unwrap();
    assert_eq!(
        alex.chat.relay_pins().unwrap(),
        vec![("b:2".to_string(), [2; 32]), ("a:1".to_string(), [3; 32])]
    );
    // Not one of ours: refused.
    assert!(matches!(
        alex.chat.pin_relay("c:3", [4; 32]),
        Err(MessagingError::BadRelays)
    ));
    // A relay taken off the list loses its pin.
    alex.chat
        .set_relays(&relays(&["b:2", "c:3"]), NOW + 1)
        .unwrap();
    assert_eq!(
        alex.chat.relay_pins().unwrap(),
        vec![("b:2".to_string(), [2; 32])]
    );
}

// ---- M2d: the backup kept on relays ----

#[test]
fn the_newest_backup_found_is_restored_and_counts_on() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let keys = BackupKeys::from_seed(&[42; 64]);
    set_pinned(&mut alex.chat, &relays(&["a:1"]), NOW).unwrap();
    let first = alex.chat.backup_chunks(&keys, NOW).unwrap();
    let (old_counter, old_id, old) = (first.counter, first.id, first.chunks);
    connect(&mut alex.chat, &mut sam.chat);
    let second = alex.chat.backup_chunks(&keys, NOW).unwrap();
    let (counter, id, new) = (second.counter, second.id, second.chunks);
    // Taken at the same moment, the later one still counts higher.
    assert!(counter > old_counter && id != old_id);
    // A relay holding both (and junk): the newer one wins.
    let mut found: Vec<Vec<u8>> = old.iter().chain(new.iter()).cloned().collect();
    found.push(b"junk that is not a chunk".to_vec());
    let best = Chat::best_backup(&keys, &found).unwrap();
    assert_eq!((best.counter, best.id), (counter, id));
    let sealed = best.sealed;
    let dir = tempfile::tempdir().unwrap();
    let restored = pinned_restore(Chat::restore(
        &dir.path().join("chat.db"),
        &[5; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    assert_eq!(restored.contacts().unwrap()[0].name, "Sam");
    assert_eq!(restored.relays().unwrap(), relays(&["a:1"]));
    // The restored store's next backup counts on from it.
    assert!(restored.backup_chunks(&keys, NOW).unwrap().counter > counter);
    // Only the newer one withheld: the older one is what is found.
    let older = Chat::best_backup(&keys, &old).unwrap();
    assert_eq!((older.counter, older.id), (old_counter, old_id));
    // Under someone else's recovery words, nothing opens.
    assert!(Chat::best_backup(&BackupKeys::from_seed(&[43; 64]), &found).is_none());
}

/// `sealed` opened, changed by `edit`, and sealed again (as only someone
/// with the recovery words could).
fn resealed(
    keys: &BackupKeys,
    sealed: &[u8],
    edit: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    let inner = seal::open(&keys.container, BACKUP_AAD, sealed).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&inner).unwrap();
    edit(&mut value);
    seal::seal(
        &keys.container,
        BACKUP_AAD,
        &serde_json::to_vec(&value).unwrap(),
    )
    .unwrap()
}

#[test]
fn a_chat_started_fresh_outranks_the_one_it_replaced_whatever_the_clocks() {
    let keys = BackupKeys::from_seed(&[42; 64]);
    let old = named(1, "Old");
    assert_eq!(old.chat.identity_number().unwrap(), FIRST_IDENTITY);
    let dir = tempfile::tempdir().unwrap();
    let fresh = pinned_new(Chat::create_numbered(
        &dir.path().join("chat.db"),
        &[2; 32],
        2,
    ))
    .unwrap();
    fresh.set_name("New").unwrap();
    // The old identity's backup carries the later counter (its clock was
    // ahead, or it saved after): the fresh one still wins.
    let new = fresh.backup_chunks(&keys, NOW).unwrap();
    let late = old.chat.backup_chunks(&keys, NOW + 1_000_000).unwrap();
    assert_eq!((new.identity_number, late.identity_number), (2, 1));
    let found: Vec<Vec<u8>> = late
        .chunks
        .iter()
        .chain(new.chunks.iter())
        .cloned()
        .collect();
    let all = Chat::found_backups(&keys, &found);
    assert_eq!(all.len(), 2);
    let best = Chat::best_backup(&keys, &found).unwrap();
    assert_eq!((best.id, best.identity_number), (new.id, 2));
    assert_eq!(best.identity, Some(fresh.ed25519()));
    // Restored, it keeps its number (and so its rank) and its identity.
    let there = tempfile::tempdir().unwrap();
    let restored = pinned_restore(Chat::restore(
        &there.path().join("chat.db"),
        &[5; 32],
        &keys,
        &best.sealed,
    ))
    .unwrap();
    assert_eq!(restored.identity_number().unwrap(), 2);
    assert_eq!(restored.ed25519(), fresh.ed25519());
    assert_eq!(
        restored.backup_chunks(&keys, NOW).unwrap().identity_number,
        2
    );
    // The number survives closing and opening.
    drop(restored);
    let reopened = Chat::open(&there.path().join("chat.db"), &[5; 32]).unwrap();
    assert_eq!(reopened.identity_number().unwrap(), 2);
}

#[test]
fn a_backup_naming_another_identity_than_it_holds_is_refused() {
    let keys = BackupKeys::from_seed(&[42; 64]);
    let alex = named(1, "Alex");
    let sealed = alex.chat.backup(&keys).unwrap();
    let other = hex::encode(named(2, "Sam").chat.ed25519());
    let lying = resealed(&keys, &sealed, |v| v["ed25519"] = other.clone().into());
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        pinned_restore(Chat::restore(
            &dir.path().join("a.db"),
            &[5; 32],
            &keys,
            &lying
        )),
        Err(MessagingError::Corrupt(_))
    ));
    // Version 2 without its number: refused too.
    let unnumbered = resealed(&keys, &sealed, |v| {
        v.as_object_mut().unwrap().remove("identity_number");
    });
    assert!(pinned_restore(Chat::restore(
        &dir.path().join("b.db"),
        &[5; 32],
        &keys,
        &unnumbered
    ))
    .is_err());
    // What a restore would refuse is never found, so it can't outrank a
    // backup that would restore: no number, or an unknown version.
    let future = resealed(&keys, &sealed, |v| v["version"] = 5.into());
    for refused in [&unnumbered, &future] {
        let chunks = backup::split(refused, [2; 16], &keys.chunk).unwrap();
        assert!(Chat::found_backups(&keys, &chunks).is_empty());
    }
    assert!(pinned_restore(Chat::restore(
        &dir.path().join("d.db"),
        &[5; 32],
        &keys,
        &future
    ))
    .is_err());
    // A version 1 backup (from before identities were numbered) is the
    // first identity's, and restores.
    let first = resealed(&keys, &sealed, |v| {
        let o = v.as_object_mut().unwrap();
        o.remove("identity_number");
        o.remove("ed25519");
        o.insert("version".into(), 1.into());
    });
    let found = Chat::found_backups(&keys, &backup::split(&first, [1; 16], &keys.chunk).unwrap());
    assert_eq!(
        (found[0].identity_number, found[0].identity),
        (FIRST_IDENTITY, None)
    );
    let restored = pinned_restore(Chat::restore(
        &dir.path().join("c.db"),
        &[5; 32],
        &keys,
        &first,
    ))
    .unwrap();
    assert_eq!(restored.identity_number().unwrap(), FIRST_IDENTITY);
    assert_eq!(restored.ed25519(), alex.chat.ed25519());
}

#[test]
fn a_tampered_or_forged_backup_is_passed_over() {
    let alex = named(1, "Alex");
    let keys = BackupKeys::from_seed(&[42; 64]);
    let first = alex.chat.backup_chunks(&keys, NOW).unwrap();
    let (old_counter, old) = (first.counter, first.chunks);
    let mut new = alex.chat.backup_chunks(&keys, NOW + 10).unwrap().chunks;
    // A relay flips a bit in the newer one: it doesn't open, the older does.
    let last = new[0].len() - 1;
    new[0][last] ^= 1;
    let found: Vec<Vec<u8>> = old.iter().chain(new.iter()).cloned().collect();
    assert_eq!(
        Chat::best_backup(&keys, &found).unwrap().counter,
        old_counter
    );
    // A forged set (made without the keys) is passed over too: its chunks
    // don't check out, and even with the chunk key it wouldn't open.
    let forged = backup::split(&[0xEE; 500], [9; 16], &[1; 32]).unwrap();
    let found: Vec<Vec<u8>> = old.iter().chain(forged.iter()).cloned().collect();
    assert_eq!(
        Chat::best_backup(&keys, &found).unwrap().counter,
        old_counter
    );
    let forged = backup::split(&[0xEE; 500], [9; 16], &keys.chunk).unwrap();
    let found: Vec<Vec<u8>> = old.iter().chain(forged.iter()).cloned().collect();
    assert_eq!(
        Chat::best_backup(&keys, &found).unwrap().counter,
        old_counter
    );
}

#[test]
fn the_open_count_rises_and_stays_with_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let chat = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
    assert_eq!(chat.generation().unwrap(), 0);
    assert_eq!(chat.bump_generation().unwrap(), 1);
    assert_eq!(chat.bump_generation().unwrap(), 2);
    drop(chat);
    let chat = Chat::open(&path, &[1; 32]).unwrap();
    assert_eq!(chat.generation().unwrap(), 2);
    // Raised to at least a floor, and always by one at least.
    assert_eq!(chat.raise_generation(10).unwrap(), 10);
    assert_eq!(chat.raise_generation(5).unwrap(), 11);
}

// ---- M5a: fallback keys, for starting again without an invite (ADR 0041) ----

/// Hands everything in `from`'s outbox to `to` (copies of what was read
/// already are known as such). Returns what was new.
fn deliver_all(from: &Chat, to: &mut Chat, at: u64) -> Vec<Received> {
    let mut got = Vec::new();
    for out in from.outbox().unwrap() {
        if let Ok(r) = to.receive(&out.mailbox, &out.envelope, at) {
            if r != Received::Duplicate {
                got.push(r);
            }
        }
        from.posted(out.id).unwrap();
    }
    got
}

/// A session started with `fallback` (someone's fallback key) and their
/// identity key, as a restored contact would start one: true when the
/// owner of `account` can open it.
fn opens_with_fallback(account: &mut Account, identity: [u8; 32], fallback: [u8; 32]) -> bool {
    let stranger = Account::new();
    let mut session = stranger
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(identity),
            Curve25519PublicKey::from_bytes(fallback),
        )
        .unwrap();
    let OlmMessage::PreKey(first) = session.encrypt(b"again").unwrap() else {
        panic!("a first message");
    };
    account
        .create_inbound_session(
            SessionConfig::version_1(),
            stranger.curve25519_key(),
            &first,
        )
        .is_ok()
}

#[test]
fn each_side_learns_the_others_fallback_key_and_keeps_only_the_newest() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    // Both made a fallback key while connecting, and sent it.
    let (alex_key, sam_key) = (
        alex.chat.own_fallback().unwrap().unwrap(),
        sam.chat.own_fallback().unwrap().unwrap(),
    );
    assert_ne!(alex_key.1, sam_key.1);
    let got = deliver_all(&alex.chat, &mut sam.chat, NOW + 8);
    assert_eq!(
        got,
        vec![Received::Keys {
            contact: alex_at_sam
        }]
    );
    let got = deliver_all(&sam.chat, &mut alex.chat, NOW + 8);
    assert_eq!(
        got,
        vec![Received::Keys {
            contact: sam_at_alex
        }]
    );
    assert_eq!(
        sam.chat.contact_fallback(alex_at_sam).unwrap(),
        Some(alex_key)
    );
    assert_eq!(
        alex.chat.contact_fallback(sam_at_alex).unwrap(),
        Some(sam_key)
    );
    // Not kept in the history; nor can the app send one.
    assert!(sam.chat.messages(alex_at_sam, 10).unwrap().is_empty());
    assert!(alex
        .chat
        .send(
            sam_at_alex,
            Body::Keys {
                version: 1,
                fallback: [9; 32]
            },
            NOW
        )
        .is_err());

    // Not due yet: nothing changes.
    assert!(!alex.chat.rotate_fallback_if_due(NOW + 100).unwrap());
    assert!(alex.chat.outbox().unwrap().is_empty());
    // Due: a new one, newer, and Sam is told.
    let later = NOW + FALLBACK_ROTATE_SECS + 10;
    assert!(alex.chat.rotate_fallback_if_due(later).unwrap());
    let second = alex.chat.own_fallback().unwrap().unwrap();
    assert!(second.0 > alex_key.0 && second.1 != alex_key.1);
    let tell_second = alex.chat.outbox().unwrap();
    assert_eq!(tell_second.len(), 1);
    // Not in our own history either.
    assert!(alex.chat.messages(sam_at_alex, 10).unwrap().is_empty());
    for out in &tell_second {
        alex.chat.posted(out.id).unwrap();
    }
    // A third, then the relays hand them over the wrong way round.
    assert!(alex
        .chat
        .rotate_fallback_if_due(later + FALLBACK_ROTATE_SECS)
        .unwrap());
    let third = alex.chat.own_fallback().unwrap().unwrap();
    deliver_all(&alex.chat, &mut sam.chat, later + FALLBACK_ROTATE_SECS + 1);
    sam.chat
        .receive(
            &tell_second[0].mailbox,
            &tell_second[0].envelope,
            later + FALLBACK_ROTATE_SECS + 2,
        )
        .unwrap();
    assert_eq!(sam.chat.contact_fallback(alex_at_sam).unwrap(), Some(third));

    // Olm keeps the current key and the one before: a session started with
    // the one before still opens, the first one no longer does.
    let identity = alex.chat.curve25519();
    assert!(opens_with_fallback(
        &mut alex.chat.account,
        identity,
        third.1
    ));
    assert!(opens_with_fallback(
        &mut alex.chat.account,
        identity,
        second.1
    ));
    assert!(!opens_with_fallback(
        &mut alex.chat.account,
        identity,
        alex_key.1
    ));
    // Kept across closing and opening.
    assert_eq!(alex.chat.own_fallback().unwrap(), Some(third));
}

#[test]
fn a_backup_keeps_what_it_takes_to_start_again_with_each_contact() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    set_pinned(&mut alex.chat, &relays(&["a1:9333"]), NOW).unwrap();
    set_pinned(&mut sam.chat, &relays(&["s1:9333", "s2:9333"]), NOW).unwrap();
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    deliver_all(&sam.chat, &mut alex.chat, NOW + 8);
    let sam_key = sam.chat.own_fallback().unwrap().unwrap();
    let alex_key = alex.chat.own_fallback().unwrap().unwrap();
    let inbox = alex.chat.contact_inbox(sam_at_alex).unwrap();
    assert!(inbox.is_some());

    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut restored = pinned_restore(Chat::restore(
        &dir.path().join("a.db"),
        &[5; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    let sam_back = restored.contacts().unwrap()[0].id;
    // Sam's relays, Sam's mailbox for us and Sam's fallback key: enough to
    // start a session with Sam and say so, without an invite.
    assert_eq!(
        restored.contacts().unwrap()[0].relays,
        relays(&["s1:9333", "s2:9333"])
    );
    assert_eq!(restored.contact_inbox(sam_back).unwrap(), inbox);
    assert_eq!(restored.contact_fallback(sam_back).unwrap(), Some(sam_key));
    // Our own fallback key comes back too, and still opens a session
    // started with it (a contact who restored at the same time).
    assert_eq!(restored.own_fallback().unwrap(), Some(alex_key));
    let identity = restored.curve25519();
    assert!(opens_with_fallback(
        &mut restored.account,
        identity,
        alex_key.1
    ));
    // A backup made from the restored store, before any session, keeps it
    // all still.
    let again = restored.backup(&keys).unwrap();
    let third = pinned_restore(Chat::restore(
        &dir.path().join("b.db"),
        &[6; 32],
        &keys,
        &again,
    ))
    .unwrap();
    let id = third.contacts().unwrap()[0].id;
    assert_eq!(third.contact_inbox(id).unwrap(), inbox);
    assert_eq!(third.contact_fallback(id).unwrap(), Some(sam_key));

    // A version 2 backup (from before) restores, with none of it.
    let older = resealed(&keys, &sealed, |v| {
        let o = v.as_object_mut().unwrap();
        o.insert("version".into(), 2.into());
        o.remove("own_fallback");
    });
    let old = pinned_restore(Chat::restore(
        &dir.path().join("c.db"),
        &[7; 32],
        &keys,
        &older,
    ))
    .unwrap();
    let id = old.contacts().unwrap()[0].id;
    assert_eq!(old.contact_fallback(id).unwrap(), None);
    assert_eq!(old.contact_inbox(id).unwrap(), None);
    assert!(old.contacts().unwrap()[0].relays.is_empty());
    assert_eq!(old.own_fallback().unwrap(), None);
    // A version 3 backup with damaged contact relays is refused whole.
    let bad = resealed(&keys, &sealed, |v| {
        v["contacts"][0]["relays"] = serde_json::json!(["not a relay"]);
    });
    assert!(pinned_restore(Chat::restore(
        &dir.path().join("d.db"),
        &[8; 32],
        &keys,
        &bad
    ))
    .is_err());
}

#[test]
fn a_contact_whose_outbox_is_full_is_told_of_a_new_key_later_and_others_at_once() {
    let (mut alex, mut sam, mut kim) = (named(1, "Alex"), named(2, "Sam"), named(3, "Kim"));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    let (kim_at_alex, alex_at_kim) = connect(&mut alex.chat, &mut kim.chat);
    // (Alex's outbox, the fallback key for each, goes to whoever reads it.)
    deliver_all(&alex.chat, &mut sam.chat, NOW + 8);
    // Kim has been away: Alex's outbox for Kim is full.
    let mut n = 0;
    while alex
        .chat
        .send(kim_at_alex, Body::Text(format!("{n}")), NOW + 9)
        .is_ok()
    {
        n += 1;
    }
    assert!(n >= 400, "{n}");
    // A new key: Sam is told at once; Kim's notice can't be queued.
    let later = NOW + FALLBACK_ROTATE_SECS + 10;
    assert!(alex.chat.rotate_fallback_if_due(later).unwrap());
    let new_key = alex.chat.own_fallback().unwrap().unwrap();
    let to_sam: Vec<Outgoing> = alex
        .chat
        .outbox()
        .unwrap()
        .into_iter()
        .filter(|o| o.contact == sam_at_alex)
        .collect();
    assert_eq!(to_sam.len(), 1);
    sam.chat
        .receive(&to_sam[0].mailbox, &to_sam[0].envelope, later)
        .unwrap();
    assert_eq!(
        sam.chat.contact_fallback(alex_at_sam).unwrap(),
        Some(new_key)
    );
    alex.chat.posted(to_sam[0].id).unwrap();
    // Kim's outbox empties; the next round tells Kim (and only Kim).
    for out in alex.chat.outbox().unwrap() {
        alex.chat.posted(out.id).unwrap();
    }
    assert!(!alex.chat.rotate_fallback_if_due(later + 60).unwrap());
    let told = alex.chat.outbox().unwrap();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].contact, kim_at_alex);
    kim.chat
        .receive(&told[0].mailbox, &told[0].envelope, later + 60)
        .unwrap();
    assert_eq!(
        kim.chat.contact_fallback(alex_at_kim).unwrap(),
        Some(new_key)
    );
    alex.chat.posted(told[0].id).unwrap();
    // Nobody is told twice.
    assert!(!alex.chat.rotate_fallback_if_due(later + 120).unwrap());
    assert!(alex.chat.outbox().unwrap().is_empty());
}

#[test]
fn clocks_far_ahead_neither_freeze_a_key_nor_its_renewal() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    deliver_all(&alex.chat, &mut sam.chat, NOW + 8);
    let known = sam.chat.contact_fallback(alex_at_sam).unwrap();
    // A key whose version is far ahead of the reader's clock is ignored.
    alex.chat
        .seal_and_queue(
            sam_at_alex,
            Body::Keys {
                version: u64::MAX,
                fallback: [9; 32],
            },
            NOW + 9,
        )
        .unwrap();
    deliver_all(&alex.chat, &mut sam.chat, NOW + 9);
    assert_eq!(sam.chat.contact_fallback(alex_at_sam).unwrap(), known);
    // A key "made" in the future (a clock that was ahead) is renewed now,
    // with a version from now, which contacts accept.
    let (version, key, _) = alex.chat.own_fallback_record().unwrap().unwrap();
    alex.chat
        .set_own_fallback(version, &key, NOW + 10 * FALLBACK_ROTATE_SECS)
        .unwrap();
    assert!(alex.chat.rotate_fallback_if_due(NOW + 20).unwrap());
    deliver_all(&alex.chat, &mut sam.chat, NOW + 21);
    assert_eq!(
        sam.chat.contact_fallback(alex_at_sam).unwrap(),
        alex.chat.own_fallback().unwrap()
    );
}

#[test]
fn our_fallback_key_survives_closing_and_a_restore_checks_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let mut chat = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
    assert!(chat.rotate_fallback_if_due(NOW).unwrap());
    let key = chat.own_fallback().unwrap().unwrap();
    drop(chat);
    let mut chat = Chat::open(&path, &[1; 32]).unwrap();
    assert_eq!(chat.own_fallback().unwrap(), Some(key));
    let identity = chat.curve25519();
    assert!(opens_with_fallback(&mut chat.account, identity, key.1));
    // Restored, it comes back, and is renewed on the first round (it sat in
    // a backup, perhaps an older one).
    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = chat.backup(&keys).unwrap();
    let mut back = pinned_restore(Chat::restore(
        &dir.path().join("b.db"),
        &[2; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    assert_eq!(back.own_fallback().unwrap(), Some(key));
    assert!(back.rotate_fallback_if_due(NOW + 5).unwrap());
    // A backup naming a key the identity inside can't answer: dropped, and
    // a new one made on the first round.
    let wrong = resealed(&keys, &sealed, |v| {
        v["own_fallback"]["key"] = hex::encode([7u8; 32]).into();
    });
    let mut other = pinned_restore(Chat::restore(
        &dir.path().join("c.db"),
        &[3; 32],
        &keys,
        &wrong,
    ))
    .unwrap();
    assert_eq!(other.own_fallback().unwrap(), None);
    assert!(other.rotate_fallback_if_due(NOW + 5).unwrap());
}

#[test]
fn a_backup_holds_hundreds_of_contacts_at_their_largest() {
    // The worst case per contact: three relays of 100 characters, their
    // mailbox (with its address on each relay) and fallback key, a name of
    // the longest.
    let contacts: Vec<BackupContact> = (0..180u32)
        .map(|n| {
            let relay = |r: u8| format!("{n:05}{r}{}:9333", "h".repeat(89));
            BackupContact {
                curve: [
                    (n % 256) as u8,
                    (n / 256) as u8,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                    1,
                ],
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
                // Their mailbox's address on each of their relays (ADR
                // 0086 item 12), the relays being theirs as usual.
                inbox_book: (
                    NOW,
                    vec![relay(1), relay(2), relay(3)],
                    vec![[5; 32], [6; 32], [7; 32]],
                ),
            }
        })
        .collect();
    assert!(contacts.iter().all(|c| payload::valid_relays(&c.relays.1)));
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
    let keys = BackupKeys::from_seed(&[42; 64]);
    let sealed = chat.backup(&keys).unwrap();
    let per_contact = sealed.len() / contacts.len();
    // At the largest, the cap still holds this many contacts: about 190
    // since each keeps its mailbox's address on every relay (ADR 0086 item
    // 12; about 250 before). Real relay names are far shorter.
    let room = backup::MAX_BACKUP_BYTES / per_contact;
    assert!(room >= 180, "{per_contact} bytes each: room for {room}");
    assert!(chat.backup_chunks(&keys, NOW).is_ok());
}

// ---- M5b: starting again after a restore, without an invite (ADR 0041) ----

/// Alex and Sam connected (with relays), each knowing the other's fallback
/// key; then Alex's backup, restored into a new store. Returns Alex
/// restored, Sam, Sam's ID for Alex, and Alex-restored's ID for Sam.
fn restored_alex(seed: u8) -> (Chat, Person, i64, i64, TempDir) {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    set_pinned(&mut alex.chat, &relays(&["a1:9333"]), NOW).unwrap();
    set_pinned(&mut sam.chat, &relays(&["s1:9333"]), NOW).unwrap();
    let (_, alex_at_sam) = connect(&mut alex.chat, &mut sam.chat);
    deliver_all(&alex.chat, &mut sam.chat, NOW + 8);
    deliver_all(&sam.chat, &mut alex.chat, NOW + 8);
    let keys = BackupKeys::from_seed(&[seed; 64]);
    let sealed = alex.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let again = pinned_restore(Chat::restore(
        &dir.path().join("again.db"),
        &[9; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    let sam_back = again.contacts().unwrap()[0].id;
    (again, sam, alex_at_sam, sam_back, dir)
}

#[test]
fn a_restored_wallet_starts_again_with_each_contact_without_an_invite() {
    let (mut alex, mut sam, alex_at_sam, sam_back, _dir) = restored_alex(42);
    assert!(alex.contacts().unwrap()[0].needs_reconnect);
    let sam_key_before = sam.chat.own_fallback().unwrap().unwrap();
    // Alex says "again", to Sam's mailbox for Alex.
    let out = alex.reconnect(NOW + 100).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].relays, relays(&["s1:9333"]));
    // Tried once: the contact now waits for Sam's answer, and isn't tried again.
    let c = &alex.contacts().unwrap()[0];
    assert!(!c.needs_reconnect);
    assert_eq!(c.reconnecting, Some(NOW + 100));
    assert!(alex.reconnect(NOW + 101).unwrap().is_empty());
    // What Alex writes meanwhile waits for Sam's welcome.
    assert!(alex
        .send(sam_back, Body::Text("back".into()), NOW + 102)
        .unwrap()
        .is_empty());
    // Sam accepts it from the Alex Sam knows (and can say Alex is back),
    // and answers.
    let Received::Contact {
        id,
        known,
        again,
        welcome,
    } = sam
        .chat
        .receive(&out[0].mailbox, &out[0].envelope, NOW + 103)
        .unwrap()
    else {
        panic!("a contact");
    };
    assert_eq!((id, known, again), (alex_at_sam, true, true));
    // The key Alex used is replaced, and Sam's contacts told.
    let sam_key_now = sam.chat.own_fallback().unwrap().unwrap();
    assert!(sam_key_now.0 > sam_key_before.0);
    assert_eq!(
        alex.receive(&welcome.mailbox, &welcome.envelope, NOW + 104)
            .unwrap(),
        Received::Welcome { contact: sam_back }
    );
    assert_eq!(alex.contacts().unwrap()[0].reconnecting, None);
    // Alex's waiting message now goes, on the new session; and both talk.
    let mut got = deliver_all(&alex, &mut sam.chat, NOW + 105);
    got.retain(|r| matches!(r, Received::Message { .. }));
    assert_eq!(got.len(), 1);
    let m = text(&mut sam.chat, alex_at_sam, "welcome back", NOW + 106);
    says(&mut alex, &m, NOW + 107, "welcome back");
    // Alex learns Sam's new key, from Sam's welcome round.
    deliver_all(&sam.chat, &mut alex, NOW + 108);
    assert_eq!(alex.contact_fallback(sam_back).unwrap(), Some(sam_key_now));
}

#[test]
fn again_is_read_once_and_only_from_the_contact_it_claims() {
    let (mut alex, mut sam, _, _, _dir) = restored_alex(42);
    let out = alex.reconnect(NOW + 100).unwrap();
    take_hello(&mut sam.chat, &out[0], NOW + 101);
    // The same envelope again: a copy.
    assert_eq!(
        sam.chat
            .receive(&out[0].mailbox, &out[0].envelope, NOW + 102)
            .unwrap(),
        Received::Duplicate
    );
    // Even once the copy is forgotten, the first message starts nothing
    // more: its base key was used.
    sam.chat.db.execute("DELETE FROM seen", []).unwrap();
    assert!(matches!(
        sam.chat
            .receive(&out[0].mailbox, &out[0].envelope, NOW + 103),
        Err(MessagingError::BadMessage(_))
    ));
}

#[test]
fn a_stranger_with_the_fallback_key_and_the_mailbox_gets_nowhere() {
    let (_, mut sam, alex_at_sam, _, _dir) = restored_alex(42);
    let (_, sam_key) = sam.chat.own_fallback().unwrap().unwrap();
    // Someone learns Sam's mailbox for Alex and Sam's fallback key, and
    // says "again" in their own name.
    let mailbox = sam.chat.inboxes(NOW + 100).unwrap()[0];
    let stranger = Account::new();
    let mut session = stranger
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(sam.chat.curve25519()),
            Curve25519PublicKey::from_bytes(sam_key),
        )
        .unwrap();
    let again = Payload {
        msg_id: [1; 16],
        sent_at: NOW,
        body: Body::Again {
            name: "Alex".into(),
            inbox: [7; 32],
            relays_version: NOW,
            relays: relays(&["evil:1"]),
            addresses: Vec::new(),
        },
    };
    let envelope = encrypt(&mut session, &again).unwrap();
    assert!(matches!(
        sam.chat.receive(&mailbox, &envelope, NOW + 101),
        Err(MessagingError::BadMessage(_))
    ));
    // Nothing about Alex changed.
    let alex = &sam.chat.contacts().unwrap()[0];
    assert_eq!(alex.id, alex_at_sam);
    assert_eq!(alex.relays, relays(&["a1:9333"]));
    assert!(sam.chat.outbox().unwrap().is_empty());
}

#[test]
fn a_key_too_old_or_a_backup_too_old_leaves_an_invite_as_the_way() {
    // Sam replaced the key twice since Alex's backup: Olm no longer has it.
    let (mut alex, mut sam, _, _, _dir) = restored_alex(42);
    for n in 1..=2 {
        sam.chat
            .rotate_fallback_if_due(NOW + n * (FALLBACK_ROTATE_SECS + 10))
            .unwrap();
    }
    let at = NOW + 3 * FALLBACK_ROTATE_SECS;
    let out = alex.reconnect(at).unwrap();
    assert!(sam
        .chat
        .receive(&out[0].mailbox, &out[0].envelope, at)
        .is_err());
    // Alex's side waits for an answer that won't come; an invite still works.
    assert!(!alex.contacts().unwrap()[0].needs_reconnect);

    // A version 2 backup (from before) has nothing to start again with.
    let (mut alex2, mut sam2) = (named(1, "Alex"), named(2, "Sam"));
    set_pinned(&mut alex2.chat, &relays(&["a1:9333"]), NOW).unwrap();
    set_pinned(&mut sam2.chat, &relays(&["s1:9333"]), NOW).unwrap();
    connect(&mut alex2.chat, &mut sam2.chat);
    deliver_all(&sam2.chat, &mut alex2.chat, NOW + 8);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let older = resealed(&keys, &alex2.chat.backup(&keys).unwrap(), |v| {
        v.as_object_mut()
            .unwrap()
            .insert("version".into(), 2.into());
    });
    let dir = tempfile::tempdir().unwrap();
    let mut old = pinned_restore(Chat::restore(
        &dir.path().join("o.db"),
        &[9; 32],
        &keys,
        &older,
    ))
    .unwrap();
    assert!(old.reconnect(NOW + 100).unwrap().is_empty());
    assert!(old.contacts().unwrap()[0].needs_reconnect);
}

#[test]
fn when_both_restore_at_once_neither_mailbox_is_read() {
    let (mut alex, sam, _, _, _dir) = restored_alex(42);
    // Sam restores too, from a backup made now.
    let keys = BackupKeys::from_seed(&[43; 64]);
    let sealed = sam.chat.backup(&keys).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut sam_again = pinned_restore(Chat::restore(
        &dir.path().join("s.db"),
        &[8; 32],
        &keys,
        &sealed,
    ))
    .unwrap();
    let out = alex.reconnect(NOW + 100).unwrap();
    // Sam's old mailbox for Alex went with Sam's old store: unknown here.
    assert!(sam_again
        .receive(&out[0].mailbox, &out[0].envelope, NOW + 101)
        .is_err());
}

#[test]
fn again_never_travels_on_a_working_session() {
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let (sam_at_alex, _) = connect(&mut alex.chat, &mut sam.chat);
    let body = Body::Again {
        name: "Alex".into(),
        inbox: [3; 32],
        relays_version: 1,
        relays: relays(&["a:1"]),
        addresses: Vec::new(),
    };
    // The app can't send one, and one on a session is refused.
    assert!(alex.chat.send(sam_at_alex, body.clone(), NOW + 9).is_err());
    let out = alex
        .chat
        .seal_and_queue(sam_at_alex, body, NOW + 9)
        .unwrap();
    assert!(matches!(
        sam.chat
            .receive(&out[0].mailbox, &out[0].envelope, NOW + 10),
        Err(MessagingError::BadMessage(_))
    ));
}

/// An "again" envelope made by `from` (an identity's account), started with
/// `to`'s identity key and fallback key, naming `inbox` as its mailbox.
fn again_envelope(from: &Account, to: [u8; 32], fallback: [u8; 32], inbox: [u8; 32]) -> Vec<u8> {
    again_naming(from, to, fallback, inbox, vec![address_of(&inbox)])
}

/// [`again_envelope`] naming `addresses` for the mailbox (none: an older
/// wallet's).
fn again_naming(
    from: &Account,
    to: [u8; 32],
    fallback: [u8; 32],
    inbox: [u8; 32],
    addresses: Vec<[u8; 32]>,
) -> Vec<u8> {
    let mut session = from
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(to),
            Curve25519PublicKey::from_bytes(fallback),
        )
        .unwrap();
    encrypt(
        &mut session,
        &Payload {
            msg_id: [1; 16],
            sent_at: NOW,
            body: Body::Again {
                name: "Alex".into(),
                inbox,
                relays_version: NOW,
                relays: relays(&["a2:9333"]),
                addresses,
            },
        },
    )
    .unwrap()
}

/// ADR 0086 item 12: an older wallet's "again" (no addresses) is refused
/// and recorded nowhere, so it doesn't use up the contact's "again" for the
/// day: the updated wallet's, the same minute, is read.
#[test]
fn an_older_wallets_again_is_refused_and_an_updated_one_is_read() {
    let (mut alex, mut sam, alex_at_sam, _, _dir) = restored_alex(42);
    let out = alex.reconnect(NOW + 100).unwrap();
    let mailbox = out[0].mailbox;
    let sessions = |sam: &Person| {
        sam.chat
            .session_records("s.contact = ?1", &alex_at_sam)
            .unwrap()
            .len()
    };
    let before = sessions(&sam);
    let (_, sam_key) = sam.chat.own_fallback().unwrap().unwrap();
    let older = again_naming(
        &alex.account,
        sam.chat.curve25519(),
        sam_key,
        [8; 32],
        Vec::new(),
    );
    assert!(matches!(
        sam.chat.receive(&mailbox, &older, NOW + 101),
        Err(MessagingError::BadMessage(why)) if why == OLDER_FIRST_MESSAGE
    ));
    assert_eq!(sessions(&sam), before);
    let (id, known, _) = take_hello(&mut sam.chat, &out[0], NOW + 102);
    assert_eq!((id, known), (alex_at_sam, true));
}

#[test]
fn again_works_with_the_key_before_and_once_a_day_per_contact() {
    // Sam replaced the key once since Alex's backup: the one before works.
    let (mut alex, mut sam, alex_at_sam, _, _dir) = restored_alex(42);
    sam.chat
        .rotate_fallback_if_due(NOW + FALLBACK_ROTATE_SECS + 10)
        .unwrap();
    let at = NOW + FALLBACK_ROTATE_SECS + 20;
    let out = alex.reconnect(at).unwrap();
    let (id, known, _) = take_hello(&mut sam.chat, &out[0], at);
    assert_eq!((id, known), (alex_at_sam, true));
    let sessions = sam
        .chat
        .session_records("s.contact = ?1", &alex_at_sam)
        .unwrap()
        .len();
    // Another "again" from the real Alex (a new base key) the same day (a
    // second device, or a second restore): not read yet, and nothing grows;
    // left on the relay ("later"), not dropped.
    let mailbox = out[0].mailbox;
    let (_, now_key) = sam.chat.own_fallback().unwrap().unwrap();
    let second = again_envelope(&alex.account, sam.chat.curve25519(), now_key, [8; 32]);
    assert!(matches!(
        sam.chat.receive(&mailbox, &second, at + 60),
        Err(MessagingError::Later)
    ));
    assert_eq!(
        sam.chat
            .session_records("s.contact = ?1", &alex_at_sam)
            .unwrap()
            .len(),
        sessions
    );
    // A day on, the same envelope is read.
    let next = at + AGAIN_WINDOW_SECS + 1;
    assert!(matches!(
        sam.chat.receive(&mailbox, &second, next).unwrap(),
        Received::Contact { known: true, .. }
    ));
}

#[test]
fn again_counts_only_from_the_contact_whose_mailbox_it_came_to() {
    let (alex, mut sam, _, _, _dir) = restored_alex(42);
    // Sam also chats with Kim.
    let mut kim = named(3, "Kim");
    set_pinned(&mut kim.chat, &relays(&["k1:9333"]), NOW).unwrap();
    connect(&mut sam.chat, &mut kim.chat);
    let before = sam.chat.inboxes(NOW + 50).unwrap();
    let (_, sam_key) = sam.chat.own_fallback().unwrap().unwrap();
    // The real Alex's "again", posted to every mailbox of Sam's: only the
    // one for Alex reads it; Kim's (and the others) refuse it, first in line
    // or not.
    let mut before = before;
    before.reverse();
    let envelope = again_envelope(&alex.account, sam.chat.curve25519(), sam_key, [7; 32]);
    let mut accepted = 0;
    for mailbox in &before {
        // (Once read, the same envelope elsewhere is only a copy.)
        if let Ok(Received::Contact { .. }) = sam.chat.receive(mailbox, &envelope, NOW + 51) {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 1);
}

#[test]
fn again_is_refused_from_an_unconfirmed_contact_or_naming_our_own_mailbox() {
    // Sam scanned Alex's invite, and Alex never answered: Alex is
    // unconfirmed on Sam's side.
    let (mut alex, mut sam) = (named(1, "Alex"), named(2, "Sam"));
    let invite = alex.chat.new_invite(NOW, DEFAULT_INVITE_SECS).unwrap();
    sam.chat.accept_invite(&invite, NOW).unwrap();
    sam.chat.rotate_fallback_if_due(NOW).unwrap();
    let (_, sam_key) = sam.chat.own_fallback().unwrap().unwrap();
    let mailbox = sam.chat.inboxes(NOW + 1).unwrap()[0];
    let envelope = again_envelope(&alex.chat.account, sam.chat.curve25519(), sam_key, [7; 32]);
    assert!(matches!(
        sam.chat.receive(&mailbox, &envelope, NOW + 2),
        Err(MessagingError::BadMessage(_))
    ));

    // Confirmed, but naming one of Sam's own mailboxes as its own.
    let (alex, mut sam, _, _, _dir) = restored_alex(42);
    let (_, sam_key) = sam.chat.own_fallback().unwrap().unwrap();
    let ours = sam.chat.inboxes(NOW + 50).unwrap();
    let envelope = again_envelope(&alex.account, sam.chat.curve25519(), sam_key, ours[0]);
    assert!(matches!(
        sam.chat.receive(&ours[0], &envelope, NOW + 51),
        Err(MessagingError::BadMessage(_))
    ));
}

#[test]
fn an_unanswered_again_can_be_cancelled_and_an_invite_still_works() {
    let (mut alex, mut sam, _, sam_back, _dir) = restored_alex(42);
    assert_eq!(alex.reconnect(NOW + 100).unwrap().len(), 1);
    // No answer comes; Alex gives up on it: never tried again by itself,
    // and the contact shows as needing an invite again.
    alex.cancel_pending(sam_back).unwrap();
    assert!(alex.reconnect(NOW + 200).unwrap().is_empty());
    let c = &alex.contacts().unwrap()[0];
    assert!(c.needs_reconnect);
    assert_eq!(c.reconnecting, None);
    // An invite from Sam brings them back together.
    let invite = sam.chat.new_invite(NOW + 300, DEFAULT_INVITE_SECS).unwrap();
    let (sam_again, hello) = alex.accept_invite(&invite, NOW + 301).unwrap();
    assert_eq!(sam_again, sam_back);
    let (_, known, welcome) = take_hello(&mut sam.chat, &hello, NOW + 302);
    assert!(known);
    assert_eq!(
        alex.receive(&welcome.mailbox, &welcome.envelope, NOW + 303)
            .unwrap(),
        Received::Welcome { contact: sam_back }
    );
}

#[test]
fn a_restored_contact_using_a_fresh_invite_is_not_reconnecting() {
    // Alex restored and, before reconnect runs, uses a fresh invite of
    // Sam's: waiting for Sam, but not "starting again".
    let (mut alex, mut sam, _, sam_back, _dir) = restored_alex(42);
    let invite = sam.chat.new_invite(NOW + 50, DEFAULT_INVITE_SECS).unwrap();
    alex.accept_invite(&invite, NOW + 51).unwrap();
    let c = &alex.contacts().unwrap()[0];
    assert_eq!(c.id, sam_back);
    assert_eq!(c.reconnecting, None);
    assert!(!c.needs_reconnect);
}

#[test]
fn a_reconnect_record_from_before_reads_as_never_started_again() {
    let info = ReconnectInfo {
        fallback: Some((5, [1; 32])),
        inbox: Some([2; 32]),
        told: 3,
        last_again: 0,
    };
    let older = &info.encode()[..ReconnectInfo::LEN - 8];
    assert_eq!(ReconnectInfo::decode(older).unwrap(), info);
    assert!(ReconnectInfo::decode(&info.encode()[..20]).is_err());
}

mod addresses;
mod group;

/// Stores from before the pentest's fixes (no `later` table, no outbox
/// `control` column) gain them on opening, and what they had queued stays
/// and counts as messages, as it did.
#[test]
fn a_store_from_before_the_pentest_fixes_opens_and_keeps_its_outbox() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let mut sam = named(2, "Sam");
    let sam_at_alex = {
        let mut alex = pinned_new(Chat::create(&path, &[1; 32])).unwrap();
        let (sam_at_alex, _) = connect(&mut alex, &mut sam.chat);
        for o in alex.outbox().unwrap() {
            alex.posted(o.id).unwrap();
        }
        text(&mut alex, sam_at_alex, "queued before", NOW + 10);
        sam_at_alex
    };
    {
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute_batch("ALTER TABLE outbox DROP COLUMN control; DROP TABLE later;")
            .unwrap();
    }
    let mut alex = Chat::open(&path, &[1; 32]).unwrap();
    let queued = alex.outbox().unwrap();
    assert_eq!(queued.len(), 1);
    says(&mut sam.chat, &queued[0], NOW + 11, "queued before");
    text(&mut alex, sam_at_alex, "and after", NOW + 12);
    assert_eq!(alex.outbox().unwrap().len(), 2);
    // Opening again changes nothing.
    drop(alex);
    assert_eq!(
        Chat::open(&path, &[1; 32]).unwrap().outbox().unwrap().len(),
        2
    );
}
