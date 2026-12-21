//! Groups (ADR 0044), fed hostile input: a live chat store ("me") in a
//! group run by a real contact, with a third real member who is not my
//! contact, and a hostile contact (a raw Olm account that connected
//! properly). Hostile.
//!
//! The first input byte picks how the rest is used:
//! - 0: as a raw envelope, posted to my mailbox for the group, or one of
//!   the hostile contact's groups;
//! - 1: as message content, encrypted by the hostile contact on its real
//!   session with me (so arbitrary group messages reach the group code
//!   from someone who doesn't run the group);
//! - 2: as a roster for the real group, from the hostile contact (built
//!   from the input, naming me as I am, so it gets past decoding);
//! - 3: as the content of a first message to my group mailbox, from a fresh
//!   Olm session started with my fallback key by someone not in the group;
//! - 4: as a join (with the input as its mailbox), a leave, or a change of
//!   relays, from the hostile contact, for a group I run that they were
//!   invited to.
//!
//! Each input also runs my group upkeep (rosters owed or due, sessions
//! started again).
//!
//! vodozemac builds for fuzzing skip Olm's MAC check, so a message can
//! "decrypt" on the wrong session there; the group code tries the next
//! session when what it reads isn't a message.
//!
//! Property: never panics, and nothing an input does breaks the real group:
//! after each one, a message from the other member reads, and mine reaches
//! them. The store persists across inputs.
#![no_main]

use std::sync::Mutex;

use keystead_common::{Decode, Encode, Hash256};
use keystead_messaging::{
    invite, Body, Chat, Envelope, Invite, Payload, Received, RosterMember,
};
use libfuzzer_sys::fuzz_target;
use vodozemac::olm::{Account, Session, SessionConfig};
use vodozemac::Curve25519PublicKey;

const NOW: u64 = 1_791_849_600;

struct State {
    _dir: tempfile::TempDir,
    me: Chat,
    admin: Chat,
    kim: Chat,
    /// The real group, at me and at Kim.
    group_at_me: i64,
    group_at_kim: i64,
    group_id: [u8; 16],
    /// The ID of a group I run, the hostile contact invited to it.
    mine_id: [u8; 16],
    /// My mailbox for the group.
    my_box: [u8; 32],
    hostile: Session,
    hostile_mailbox: [u8; 32],
}

/// A home relay, pinned: mailboxes are named on pinned relays only (ADR
/// 0086 item 12).
fn on_relay(chat: &mut Chat, relay: &str) {
    chat.set_relays(&[relay.to_string()], NOW).unwrap();
    chat.pin_relay(relay, [7; 32]).unwrap();
}

fn seal_payload(session: &mut Session, bytes: &[u8]) -> Vec<u8> {
    let (kind, body) = session.encrypt(bytes).unwrap().to_parts();
    Envelope {
        kind: u8::try_from(kind).unwrap(),
        body,
    }
    .to_bytes()
}

fn connect(inviter: &mut Chat, invitee: &mut Chat) -> (i64, i64) {
    let invite = inviter.new_invite(NOW, 1_000_000).unwrap();
    let (at_invitee, hello) = invitee.accept_invite(&invite, NOW).unwrap();
    let Received::Contact {
        id: at_inviter,
        welcome,
        ..
    } = inviter.receive(&hello.mailbox, &hello.envelope, NOW).unwrap()
    else {
        panic!("setup: no contact")
    };
    invitee
        .receive(&welcome.mailbox, &welcome.envelope, NOW)
        .unwrap();
    (at_inviter, at_invitee)
}

/// Hands every outbox entry to whoever reads its mailbox, until nothing
/// moves.
fn deliver(people: &mut [&mut Chat]) {
    for _ in 0..20 {
        let mut moved = false;
        for i in 0..people.len() {
            for out in people[i].outbox().unwrap() {
                let reader = (0..people.len())
                    .find(|&j| people[j].inboxes(NOW).unwrap().contains(&out.mailbox));
                if let Some(j) = reader {
                    if let Err(keystead_messaging::MessagingError::Later) =
                        people[j].receive(&out.mailbox, &out.envelope, NOW)
                    {
                        continue;
                    }
                }
                people[i].posted(out.id).unwrap();
                moved = true;
            }
        }
        if !moved {
            return;
        }
    }
}

fn setup() -> State {
    let dir = tempfile::tempdir().unwrap();
    let mut me = Chat::create(&dir.path().join("me.db"), &[1; 32]).unwrap();
    let mut admin = Chat::create(&dir.path().join("admin.db"), &[2; 32]).unwrap();
    let mut kim = Chat::create(&dir.path().join("kim.db"), &[3; 32]).unwrap();
    on_relay(&mut me, "m.example:1");
    on_relay(&mut admin, "a.example:1");
    on_relay(&mut kim, "k.example:1");
    let (me_at_admin, _) = connect(&mut admin, &mut me);
    let (kim_at_admin, _) = connect(&mut admin, &mut kim);
    deliver(&mut [&mut me, &mut admin, &mut kim]);
    let before = me.inboxes(NOW).unwrap();
    admin
        .create_group("Real", &[me_at_admin, kim_at_admin], NOW)
        .unwrap();
    deliver(&mut [&mut me, &mut admin, &mut kim]);
    for chat in [&mut me, &mut kim] {
        let group = chat.groups().unwrap()[0].id;
        chat.join_group(group, NOW).unwrap();
    }
    deliver(&mut [&mut me, &mut admin, &mut kim]);
    let my_box = me
        .inboxes(NOW)
        .unwrap()
        .into_iter()
        .find(|m| !before.contains(m))
        .expect("my group mailbox");
    let group_at_me = me.groups().unwrap()[0].id;

    let group_at_kim = kim.groups().unwrap()[0].id;
    // The hostile contact, connecting by the book (as in chat_receive).
    let before = me.inboxes(NOW).unwrap();
    let invite: Invite = me.new_invite(NOW, 1_000_000).unwrap();
    let account = Account::new();
    let mut hostile = account
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(invite.curve25519),
            Curve25519PublicKey::from_bytes(invite.one_time_key),
        )
        .unwrap();
    let curve = account.curve25519_key().to_bytes();
    let ed = *account.ed25519_key().as_bytes();
    let hello = Payload {
        msg_id: [1; 16],
        sent_at: NOW,
        body: Body::Hello {
            ed25519: ed,
            signature: account.sign(invite::hello_message(&curve, &ed)).to_bytes(),
            name: "hostile".into(),
            inviter_ed25519: me.ed25519(),
            inbox: [9; 32],
            // A current wallet's hello names its mailbox's address on at
            // least one relay; an older one's is refused (ADR 0086 item 12).
            relays_version: 0,
            relays: vec!["h.example:1".into()],
            addresses: vec![Hash256::sha256(&[9; 32]).0],
        },
    };
    let envelope = seal_payload(&mut hostile, &hello.to_bytes());
    me.receive(&invite.mailbox, &envelope, NOW).unwrap();
    let hostile_mailbox = me
        .inboxes(NOW)
        .unwrap()
        .into_iter()
        .find(|m| !before.contains(m))
        .expect("the hostile contact's mailbox");
    // A group I run, the hostile contact invited.
    let hostile_id = me
        .contacts()
        .unwrap()
        .iter()
        .find(|c| c.name == "hostile")
        .expect("the hostile contact")
        .id;
    let (mine, _) = me.create_group("Mine", &[hostile_id], NOW).unwrap();
    let mine_id = me
        .groups()
        .unwrap()
        .into_iter()
        .find(|g| g.id == mine)
        .unwrap()
        .group_id;
    for chat in [&me, &admin, &kim] {
        for out in chat.outbox().unwrap() {
            chat.posted(out.id).unwrap();
        }
    }
    // Members know the group's ID; assume the hostile contact learnt it.
    let group_id = me.groups().unwrap()[0].group_id;
    State {
        _dir: dir,
        me,
        admin,
        kim,
        group_at_me,
        group_at_kim,
        group_id,
        mine_id,
        my_box,
        hostile,
        hostile_mailbox,
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);


fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(setup);

    match mode % 5 {
        0 => {
            let Some((&which, envelope)) = rest.split_first() else {
                return;
            };
            // My mailbox for the real group, or any other of mine (groups
            // the hostile contact made for me among them).
            let boxes = state.me.inboxes(NOW).unwrap();
            let mailbox = if which & 1 == 0 {
                state.my_box
            } else {
                boxes[usize::from(which >> 1) % boxes.len()]
            };
            let _ = state.me.receive(&mailbox, envelope, NOW + 1);
        }
        1 => {
            let envelope = seal_payload(&mut state.hostile, rest);
            let _ = state.me.receive(&state.hostile_mailbox, &envelope, NOW + 1);
        }
        2 => {
            // A roster naming me as I am, and others made from the input.
            let mut members = vec![RosterMember {
                curve25519: state.me.curve25519(),
                ed25519: state.me.ed25519(),
                inbox: state.my_box,
                relays: vec![],
                fallback: None,
                addresses: Vec::new(),
            }];
            for (i, chunk) in rest.chunks(32).take(8).enumerate() {
                let mut key = [0u8; 32];
                key[..chunk.len()].copy_from_slice(chunk);
                key[31] = u8::try_from(i).unwrap_or(0);
                members.push(RosterMember {
                    curve25519: key,
                    ed25519: key,
                    inbox: key,
                    relays: vec![],
                    fallback: Some((1, key)),
                    addresses: Vec::new(),
                });
            }
            // The real group's ID, or (high bit set) one made from the input.
            let mut group = state.group_id;
            if rest.first().is_some_and(|b| b & 0x80 != 0) {
                for (g, b) in group.iter_mut().zip(rest) {
                    *g ^= *b;
                }
            }
            let roster = Payload {
                msg_id: [3; 16],
                sent_at: NOW,
                body: Body::GroupRoster {
                    group,
                    epoch: u64::from(rest.first().copied().unwrap_or(0)) + 1,
                    name: "forged".into(),
                    members,
                },
            };
            let envelope = seal_payload(&mut state.hostile, &roster.to_bytes());
            let _ = state.me.receive(&state.hostile_mailbox, &envelope, NOW + 1);
        }
        4 => {
            let body = match rest.first().map(|b| b % 4) {
                // A join in either form: one address, or one per relay
                // (ADR 0086 item 12), both made from the input.
                Some(n @ (0 | 3)) => {
                    let mut inbox = [0u8; 32];
                    for (s, b) in inbox.iter_mut().zip(rest.iter().skip(1)) {
                        *s = *b;
                    }
                    let mut address = inbox;
                    address[0] ^= 0x55;
                    let new_form = n == 3;
                    Body::GroupJoin {
                        group: state.mine_id,
                        inbox,
                        version: u64::from(rest.get(33).copied().unwrap_or(0)),
                        relays: if new_form {
                            vec!["a.example:1".into()]
                        } else {
                            vec![]
                        },
                        addresses: if new_form { vec![address] } else { vec![] },
                    }
                }
                Some(1) => Body::GroupLeave {
                    group: state.mine_id,
                },
                _ => Body::Relays {
                    version: rest
                        .get(1..9)
                        .and_then(|b| b.try_into().ok())
                        .map_or(1, u64::from_le_bytes),
                    relays: vec!["a.example:1".into()],
                    addresses: rest
                        .get(9..41)
                        .and_then(|b| <[u8; 32]>::try_from(b).ok())
                        .into_iter()
                        .collect(),
                },
            };
            let payload = Payload {
                msg_id: [4; 16],
                sent_at: NOW,
                body,
            };
            let envelope = seal_payload(&mut state.hostile, &payload.to_bytes());
            let _ = state.me.receive(&state.hostile_mailbox, &envelope, NOW + 1);
        }
        _ => {
            if let Some((_, fallback)) = state.me.own_fallback().unwrap() {
                let account = Account::new();
                if let Ok(mut session) = account.create_outbound_session(
                    SessionConfig::version_1(),
                    Curve25519PublicKey::from_bytes(state.me.curve25519()),
                    Curve25519PublicKey::from_bytes(fallback),
                ) {
                    let envelope = seal_payload(&mut session, rest);
                    let _ = state.me.receive(&state.my_box, &envelope, NOW + 1);
                }
            }
            // Whatever was decoded is checked, never trusted.
            let _ = Payload::from_bytes(rest);
        }
    }
    let _ = state.me.group_upkeep(NOW + 1 + u64::from(mode) * 1_000);
    // The real group still works, both ways.
    let sent = state
        .kim
        .send_group(state.group_at_kim, Body::Text("still here".into()), NOW + 2)
        .unwrap();
    let mut read = false;
    for out in sent {
        if out.mailbox == state.my_box {
            match state.me.receive(&out.mailbox, &out.envelope, NOW + 3) {
                Ok(Received::GroupMessage { .. }) => read = true,
                other => panic!("the group message no longer reads: {other:?}"),
            }
        }
    }
    assert!(read, "nothing came to my group mailbox");
    let kim_boxes = state.kim.inboxes(NOW).unwrap();
    let back = state
        .me
        .send_group(state.group_at_me, Body::Text("and back".into()), NOW + 4)
        .unwrap();
    let to_kim = back
        .iter()
        .find(|o| kim_boxes.contains(&o.mailbox))
        .expect("my message to Kim");
    match state.kim.receive(&to_kim.mailbox, &to_kim.envelope, NOW + 5) {
        Ok(Received::GroupMessage { .. }) => {}
        other => panic!("my group message no longer reads: {other:?}"),
    }
    // Everything else queued counts as posted, so outboxes never fill.
    for chat in [&state.me, &state.admin, &state.kim] {
        for out in chat.outbox().unwrap() {
            chat.posted(out.id).unwrap();
        }
    }
});
