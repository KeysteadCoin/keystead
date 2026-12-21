//! What relays and contacts send, fed to a live chat store that has an open
//! invite, a real contact, and a hostile contact (a raw Olm account that
//! connected properly). Hostile.
//!
//! The first input byte picks how the rest is used:
//! - 0: as a raw envelope, posted to the open invite's mailbox, the hostile
//!   contact's, or one nobody gave out;
//! - 1: as message content, encrypted by the hostile contact on its real
//!   session (so it gets past Olm and reaches payload decoding, names,
//!   history);
//! - 2: as the name, mailbox address and target of a properly signed
//!   hello to the open invite from a new person (so contacts and sessions
//!   get added);
//! - 3: as the content of a first message to the open invite, from a fresh
//!   Olm session (so it reaches the hello checks).
//!
//! Property: never panics, and nothing an input does breaks the real
//! conversation: after each one, messages still read in both directions.
//! The store persists across inputs (so whole sequences are explored); a
//! crash may need the inputs before it to reproduce.
#![no_main]

use std::sync::Mutex;

use keystead_common::{Decode, Encode, Hash256};
use keystead_messaging::{invite, Body, Chat, Envelope, Invite, Payload, Received};
use libfuzzer_sys::fuzz_target;
use vodozemac::olm::{Account, Session, SessionConfig};
use vodozemac::Curve25519PublicKey;

const NOW: u64 = 1_791_849_600;

struct State {
    _dir: tempfile::TempDir,
    me: Chat,
    them: Chat,
    /// The real contact's ID for me, on their side, and theirs on mine.
    me_at_them: i64,
    them_at_me: i64,
    open: Invite,
    hostile: Session,
    hostile_mailbox: [u8; 32],
}

fn seal_payload(session: &mut Session, bytes: &[u8]) -> Vec<u8> {
    let (kind, body) = session.encrypt(bytes).unwrap().to_parts();
    Envelope {
        kind: u8::try_from(kind).unwrap(),
        body,
    }
    .to_bytes()
}

fn session_to(account: &Account, invite: &Invite) -> Session {
    account
        .create_outbound_session(
            SessionConfig::version_1(),
            Curve25519PublicKey::from_bytes(invite.curve25519),
            Curve25519PublicKey::from_bytes(invite.one_time_key),
        )
        .unwrap()
}

fn setup() -> State {
    let dir = tempfile::tempdir().unwrap();
    let mut me = Chat::create(&dir.path().join("me.db"), &[1; 32]).unwrap();
    let mut them = Chat::create(&dir.path().join("them.db"), &[2; 32]).unwrap();
    // Home relays, pinned: mailboxes are named on pinned relays only (ADR
    // 0086 item 12).
    for (chat, relay) in [(&mut me, "m.example:1"), (&mut them, "t.example:1")] {
        chat.set_relays(&[relay.to_string()], NOW).unwrap();
        chat.pin_relay(relay, [7; 32]).unwrap();
    }
    // The real contact.
    let invite = me.new_invite(NOW, 1_000_000).unwrap();
    let (me_at_them, hello) = them.accept_invite(&invite, NOW).unwrap();
    let Received::Contact {
        id: them_at_me,
        welcome,
        ..
    } = me.receive(&hello.mailbox, &hello.envelope, NOW).unwrap()
    else {
        panic!("setup: no contact")
    };
    them.receive(&welcome.mailbox, &welcome.envelope, NOW).unwrap();
    // The hostile contact, connecting by the book. Its mailbox at me is the
    // one that appears when its hello is read.
    let before = me.inboxes(NOW).unwrap();
    let invite = me.new_invite(NOW, 1_000_000).unwrap();
    let account = Account::new();
    let mut hostile = session_to(&account, &invite);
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
    let open = me.new_invite(NOW, 1_000_000).unwrap();
    State {
        _dir: dir,
        me,
        them,
        me_at_them,
        them_at_me,
        open,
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
    let invite_box = state.open.mailbox;
    match mode % 4 {
        0 => {
            let Some((&which, envelope)) = rest.split_first() else {
                return;
            };
            let mailbox = [invite_box, state.hostile_mailbox, [7; 32]][usize::from(which) % 3];
            let _ = state.me.receive(&mailbox, envelope, NOW + 1);
        }
        1 => {
            let envelope = seal_payload(&mut state.hostile, rest);
            let _ = state.me.receive(&state.hostile_mailbox, &envelope, NOW + 1);
        }
        2 => {
            let account = Account::new();
            let mut session = session_to(&account, &state.open);
            let curve = account.curve25519_key().to_bytes();
            let ed = *account.ed25519_key().as_bytes();
            let mut inbox = [0u8; 32];
            for (s, b) in inbox.iter_mut().zip(rest) {
                *s = *b;
            }
            let name: String = String::from_utf8_lossy(rest.get(32..).unwrap_or_default())
                .chars()
                .take(64)
                .collect();
            let inviter = if rest.first().is_some_and(|b| b & 1 == 1) {
                state.me.ed25519()
            } else {
                ed
            };
            let hello = Payload {
                msg_id: [2; 16],
                sent_at: NOW,
                body: Body::Hello {
                    ed25519: ed,
                    signature: account.sign(invite::hello_message(&curve, &ed)).to_bytes(),
                    name,
                    inviter_ed25519: inviter,
                    inbox,
                    relays_version: 0,
                    relays: vec!["n.example:1".into()],
                    addresses: vec![Hash256::sha256(&inbox).0],
                },
            };
            let envelope = seal_payload(&mut session, &hello.to_bytes());
            if let Ok(Received::Contact { .. }) = state.me.receive(&invite_box, &envelope, NOW + 1)
            {
                // That invite is used; open another (used ones don't count
                // towards the limit).
                state.open = state.me.new_invite(NOW, 1_000_000).unwrap();
            }
        }
        _ => {
            let mut session = session_to(&Account::new(), &state.open);
            let envelope = seal_payload(&mut session, rest);
            let _ = state.me.receive(&invite_box, &envelope, NOW + 1);
            // Whatever was decoded is checked, never trusted.
            let _ = Payload::from_bytes(rest);
        }
    }
    // The real conversation still works.
    let real = state
        .them
        .send(state.me_at_them, Body::Text("still here".into()), NOW + 2)
        .unwrap()
        .remove(0);
    match state.me.receive(&real.mailbox, &real.envelope, NOW + 3) {
        Ok(Received::Message { .. }) => {}
        other => panic!("the real message no longer reads: {other:?}"),
    }
    state.them.posted(real.id).unwrap();
    let back = state
        .me
        .send(state.them_at_me, Body::Text("and back".into()), NOW + 4)
        .unwrap()
        .remove(0);
    match state.them.receive(&back.mailbox, &back.envelope, NOW + 5) {
        Ok(Received::Message { .. }) => {}
        other => panic!("the reply no longer reads: {other:?}"),
    }
    // Everything else queued (welcomes to new contacts) counts as posted,
    // so the outbox never fills over a long run.
    for chat in [&state.me, &state.them] {
        for out in chat.outbox().unwrap() {
            chat.posted(out.id).unwrap();
        }
    }
});
