//! The engine against relays in memory: the real relay store, behind a
//! connector that can take relays down or make them misbehave.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use keystead_messaging::{Body, Invite};
use keystead_relay::{Relay, RelayConfig};
use tempfile::TempDir;

use keystead_messaging::backup;
use keystead_wire::stamp;

use super::*;

const NOW: u64 = 1_800_000_000;

/// How a relay misbehaves.
#[derive(Clone, Default)]
struct Faults {
    down: bool,
    /// Fetches return nothing (it drops what it holds).
    drops: bool,
    /// Every item is returned twice.
    repeats: bool,
    /// One bit of every envelope returned is flipped.
    tampers: bool,
    /// Junk is returned too: under a real mailbox, and under an ID nobody
    /// asked about.
    invents: bool,
    /// Acknowledgements are lost.
    loses_acks: bool,
    /// Its terms show another relay's salt and challenge.
    echoes: Option<String>,
    /// Its terms understate the stamp it asks for.
    understates_stamp: bool,
    /// The key its node proves on the encrypted connection (ADR 0040);
    /// `None`: no encrypted connection (as most tests here).
    node_key: Option<[u8; 32]>,
    /// Every post is answered so, and nothing is stored.
    answers: Option<PostResult>,
}

/// A relay in memory and how it misbehaves.
type TestRelay = (Arc<Relay>, Arc<Mutex<Faults>>);

#[derive(Clone)]
struct Net {
    relays: Arc<BTreeMap<String, TestRelay>>,
    clock: Arc<AtomicU64>,
    /// Proofs each relay received, to check none was signed for another.
    seen_proofs: Arc<Mutex<Vec<(String, MailboxProof)>>>,
    /// Connections opened, by relay.
    connects: Arc<Mutex<BTreeMap<String, usize>>>,
    /// Every post's answer, and whether it was a first message.
    posts: Arc<Mutex<Vec<(bool, PostResult)>>>,
    _dir: Arc<TempDir>,
}

impl Net {
    fn new(names: &[&str]) -> Net {
        let names: Vec<(&str, u32)> = names.iter().map(|n| (*n, 4)).collect();
        Net::with_stamps(&names)
    }

    /// Relays asking for the given stamps.
    fn with_stamps(names: &[(&str, u32)]) -> Net {
        let dir = tempfile::tempdir().unwrap();
        let relays = names
            .iter()
            .map(|(name, bits)| {
                let relay = Relay::open(
                    &dir.path().join(format!("{name}.db")),
                    RelayConfig {
                        stamp_bits: *bits,
                        posts_per_minute: 10_000,
                        ..RelayConfig::default()
                    },
                    NOW,
                )
                .unwrap();
                (
                    name.to_string(),
                    (Arc::new(relay), Arc::new(Mutex::new(Faults::default()))),
                )
            })
            .collect();
        Net {
            relays: Arc::new(relays),
            clock: Arc::new(AtomicU64::new(NOW)),
            seen_proofs: Arc::new(Mutex::new(Vec::new())),
            connects: Arc::new(Mutex::new(BTreeMap::new())),
            posts: Arc::new(Mutex::new(Vec::new())),
            _dir: Arc::new(dir),
        }
    }

    fn faults(&self, name: &str) -> std::sync::MutexGuard<'_, Faults> {
        self.relays[name].1.lock().unwrap()
    }

    fn held(&self, name: &str) -> u64 {
        self.relays[name].0.usage().bytes
    }
}

struct MemLink {
    name: String,
    net: Net,
    challenge: [u8; 32],
}

impl MemLink {
    fn relay(&self) -> &Relay {
        &self.net.relays[&self.name].0
    }

    fn faults(&self) -> Faults {
        self.net.faults(&self.name).clone()
    }

    fn now(&self) -> u64 {
        self.net.clock.load(Ordering::Relaxed)
    }

    fn down(&self) -> Result<(), SyncError> {
        if self.faults().down {
            Err(SyncError::Network(format!("{} is down", self.name)))
        } else {
            Ok(())
        }
    }
}

impl RelayLink for MemLink {
    fn node_key(&self) -> Option<[u8; 32]> {
        self.faults().node_key
    }

    fn terms(&mut self) -> Result<Option<RelayTerms>, SyncError> {
        self.down()?;
        let faults = self.faults();
        if let Some(other) = &faults.echoes {
            // Passes on what the other relay shows a connection of its own.
            let victim = &self.net.relays[other].0;
            self.challenge = [0xEE; 32];
            return Ok(Some(victim.terms(self.challenge)));
        }
        let mut terms = self.relay().terms(self.challenge);
        if faults.understates_stamp {
            terms.stamp_bits = 0;
        }
        Ok(Some(terms))
    }

    fn post(&mut self, id: [u8; 32], envelope: &[u8], nonce: u64) -> Result<PostResult, SyncError> {
        self.down()?;
        if let Some(answer) = self.faults().answers {
            return Ok(answer);
        }
        let result = self.relay().post(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            &id,
            envelope,
            nonce,
            self.now(),
        );
        self.net
            .posts
            .lock()
            .unwrap()
            .push((keystead_wire::relay::is_first_message(envelope), result));
        Ok(result)
    }

    fn fetch(
        &mut self,
        proofs: Vec<MailboxProof>,
        after: u64,
    ) -> Result<(Vec<RelayItem>, bool), SyncError> {
        self.down()?;
        let faults = self.faults();
        {
            let mut seen = self.net.seen_proofs.lock().unwrap();
            for proof in &proofs {
                seen.push((self.name.clone(), *proof));
            }
        }
        if faults.drops {
            return Ok((vec![], false));
        }
        let (mut items, more) = self
            .relay()
            .fetch(&proofs, &self.challenge, after, self.now())
            .unwrap();
        if faults.tampers {
            for item in &mut items {
                let last = item.envelope.len() - 1;
                item.envelope[last] ^= 1;
            }
        }
        if faults.repeats {
            items.extend(items.clone());
        }
        if faults.invents {
            if let Some(real) = items.first().map(|i| i.relay_id) {
                items.push(RelayItem {
                    relay_id: real,
                    seq: 1,
                    received_at: 0,
                    envelope: vec![1, 1, 4, 0, 9, 9, 9, 9],
                });
            }
            items.push(RelayItem {
                relay_id: [0xAB; 32],
                seq: 1,
                received_at: 0,
                envelope: vec![1; 40],
            });
        }
        Ok((items, more))
    }

    fn ack(&mut self, proof: MailboxProof, hashes: Vec<[u8; 32]>) -> Result<(), SyncError> {
        self.down()?;
        if !self.faults().loses_acks {
            self.relay().ack(&proof, &self.challenge, &hashes).unwrap();
        }
        Ok(())
    }
}

impl Connector for Net {
    fn connect(&mut self, endpoint: &str, _named: Named) -> Result<Box<dyn RelayLink>, SyncError> {
        *self
            .connects
            .lock()
            .unwrap()
            .entry(endpoint.to_string())
            .or_default() += 1;
        if !self.relays.contains_key(endpoint) {
            return Err(SyncError::Network(format!("no relay at {endpoint}")));
        }
        if self.faults(endpoint).down {
            return Err(SyncError::Network(format!("{endpoint} is down")));
        }
        let mut challenge = [0u8; 32];
        getrandom::getrandom(&mut challenge).unwrap();
        Ok(Box::new(MemLink {
            name: endpoint.to_string(),
            net: self.clone(),
            challenge,
        }))
    }
}

/// Someone with a chat store, its sync engine, and home relays.
struct Person {
    _dir: TempDir,
    chat: Chat,
    sync: ChatSync<Net>,
}

fn person(net: &Net, key: u8, relays: &[&str]) -> Person {
    let dir = tempfile::tempdir().unwrap();
    let mut chat = Chat::create(&dir.path().join("chat.db"), &[key; 32]).unwrap();
    let relays: Vec<String> = relays.iter().map(|r| r.to_string()).collect();
    chat.set_relays(&relays, NOW).unwrap();
    Person {
        _dir: dir,
        chat,
        sync: ChatSync::new(net.clone()),
    }
}

impl Person {
    fn sync(&mut self, net: &Net) -> SyncReport {
        let now = net.clock.load(Ordering::Relaxed);
        self.sync.sync(&mut self.chat, now).unwrap()
    }

    fn texts_from(&self, contact: i64) -> Vec<String> {
        self.chat
            .messages(contact, 100)
            .unwrap()
            .into_iter()
            .filter(|m| !m.outgoing)
            .filter_map(|m| match m.body {
                Body::Text(t) => Some(t),
                _ => None,
            })
            .collect()
    }
}

/// Syncs until the outbox is empty, moving the clock to each held-back
/// entry's time. Returns how many were posted, in how many rounds.
fn drain(net: &Net, person: &mut Person) -> (usize, usize) {
    let (mut posted, mut rounds) = (0, 0);
    loop {
        let report = person.sync(net);
        posted += report.posted;
        rounds += 1;
        match report.next_post_at {
            Some(next) => net.clock.store(next, Ordering::Relaxed),
            None if person.chat.outbox().unwrap().is_empty() => return (posted, rounds),
            None => {
                net.clock.fetch_add(1, Ordering::Relaxed);
            }
        };
        assert!(rounds < 20, "the outbox never empties");
    }
}

fn texts(report: &SyncReport) -> Vec<String> {
    report
        .received
        .iter()
        .filter_map(|r| match r {
            Received::Message { message, .. } => match &message.body {
                Body::Text(t) => Some(t.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Alex invites Sam; each syncs until the two are connected. Returns the
/// contact IDs (Alex's for Sam, Sam's for Alex).
fn connect(net: &Net, alex: &mut Person, sam: &mut Person) -> (i64, i64) {
    // A first round each, as the app runs when chat starts: their relays'
    // salts are pinned, so the invite and hello name each mailbox's address
    // on each relay (ADR 0086 item 12), and nothing is named again later.
    alex.sync(net);
    sam.sync(net);
    let invite: Invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    let (alex_at_sam, _) = sam.chat.accept_invite(&invite, NOW).unwrap();
    // Sam posts the hello; Alex reads it and posts the welcome; Sam reads it.
    let report = sam.sync(net);
    assert_eq!(report.posted, 1, "{:?}", report.problems);
    let report = alex.sync(net);
    let sam_at_alex = match report.received.as_slice() {
        [Received::Contact { id, .. }] => *id,
        other => panic!("{other:?} {:?}", report.problems),
    };
    // The welcome, then Alex's fallback key (ADR 0041).
    assert_eq!(report.posted, 2, "{:?}", report.problems);
    let report = sam.sync(net);
    assert!(matches!(
        report.received.as_slice(),
        [Received::Welcome { .. }, Received::Keys { .. }]
    ));
    // Sam's fallback key goes in the same round; Alex reads it.
    assert_eq!(report.posted, 1, "{:?}", report.problems);
    let report = alex.sync(net);
    assert!(matches!(
        report.received.as_slice(),
        [Received::Keys { .. }]
    ));
    (sam_at_alex, alex_at_sam)
}

#[test]
fn two_people_connect_and_talk_through_relays() {
    let net = Net::new(&["r1", "r2", "r3"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let mut sam = person(&net, 2, &["r3"]);
    let (sam_at_alex, alex_at_sam) = connect(&net, &mut alex, &mut sam);

    alex.chat
        .send(sam_at_alex, Body::Text("hi Sam".into()), NOW + 1)
        .unwrap();
    assert_eq!(alex.sync(&net).posted, 1);
    assert_eq!(texts(&sam.sync(&net)), ["hi Sam"]);
    sam.chat
        .send(alex_at_sam, Body::Text("hi Alex".into()), NOW + 2)
        .unwrap();
    sam.sync(&net);
    // Posted to both of Alex's relays; read once (the other is a copy).
    let report = alex.sync(&net);
    assert_eq!(texts(&report), ["hi Alex"]);
    assert_eq!(report.unreadable, 0);
    // Everything read was acknowledged: the relays hold nothing now.
    for relay in ["r1", "r2", "r3"] {
        assert_eq!(net.held(relay), 0, "{relay}");
    }
    assert!(alex.chat.outbox().unwrap().is_empty());
    assert!(sam.chat.outbox().unwrap().is_empty());
}

/// ADR 0086 item 13: relays ask two more bits of a first message (one
/// that starts an Olm session: a hello, a welcome's session's first
/// messages, a group link's), and the engine stamps it so the first time:
/// no post comes back "bad stamp".
#[test]
fn first_messages_are_stamped_two_bits_harder_the_first_time() {
    let net = Net::with_stamps(&[("r1", 6), ("r2", 6)]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    sam.chat
        .send(alex_at_sam, Body::Text("hi".into()), NOW + 1)
        .unwrap();
    sam.sync(&net);
    assert_eq!(texts(&alex.sync(&net)), ["hi"]);
    let posts = net.posts.lock().unwrap().clone();
    assert!(
        posts.iter().any(|(first, _)| *first),
        "no first message posted"
    );
    assert!(posts.iter().any(|(first, _)| !*first));
    assert!(
        posts
            .iter()
            .all(|(_, result)| *result != PostResult::BadStamp),
        "{posts:?}"
    );
}

/// A relay refusing a post is said in plain words on the Chat screen,
/// never as the answer's code name ("MailboxFull"), and the message waits.
#[test]
fn a_relay_refusing_a_post_is_said_in_plain_words() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    for (answer, says) in [
        (PostResult::MailboxFull, "mailbox there is full"),
        (PostResult::RateLimited, "too many messages"),
        (PostResult::RelayFull, "relay is full"),
        (PostResult::Failed, "a problem on the relay"),
    ] {
        net.faults("r1").answers = Some(answer);
        sam.chat
            .send(alex_at_sam, Body::Text("hi".into()), NOW + 1)
            .unwrap();
        let report = sam.sync(&net);
        let said = report
            .problems
            .iter()
            .find(|p| p.starts_with("r1: "))
            .unwrap_or_else(|| panic!("{:?}", report.problems));
        assert!(said.contains(says), "{said}");
        assert!(!said.contains(&format!("{answer:?}")), "{said}");
        assert_eq!(report.posted, 0);
    }
    // Every answer has words of its own.
    for answer in [
        PostResult::MailboxFull,
        PostResult::RelayFull,
        PostResult::BadStamp,
        PostResult::BadSize,
        PostResult::RateLimited,
        PostResult::NotRelay,
        PostResult::Failed,
    ] {
        assert!(!post_problem(answer).contains(&format!("{answer:?}")));
    }
    // The relay takes posts again: what waited goes.
    net.faults("r1").answers = None;
    drain(&net, &mut sam);
    assert_eq!(texts(&alex.sync(&net)), ["hi", "hi", "hi", "hi"]);
}

#[test]
fn one_relay_down_or_dropping_everything_loses_nothing() {
    let net = Net::new(&["r1", "r2", "r3"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let mut sam = person(&net, 2, &["r3"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    net.faults("r1").down = true;
    sam.chat
        .send(alex_at_sam, Body::Text("while r1 is down".into()), NOW + 1)
        .unwrap();
    // r2 holds it; r1 didn't answer, which doesn't count as answering
    // (ADR 0086 item 13): it stays to be posted to r1 again.
    let report = sam.sync(&net);
    assert_eq!((report.posted, report.unsent), (0, 1));
    assert!(report.problems.iter().any(|p| p.contains("r1")));
    assert_eq!(texts(&alex.sync(&net)), ["while r1 is down"]);
    // r1 back, but now it drops everything it is asked for.
    {
        let mut faults = net.faults("r1");
        faults.down = false;
        faults.drops = true;
    }
    // Tried again on the normal schedule (once r1's rest is over), and
    // sent once both hold it.
    assert_eq!(sam.sync(&net).posted, 0);
    net.clock.fetch_add(BACKOFF_SECS.0, Ordering::Relaxed);
    assert_eq!(sam.sync(&net).posted, 1);
    assert!(sam.chat.outbox().unwrap().is_empty());
    sam.chat
        .send(alex_at_sam, Body::Text("r1 drops this".into()), NOW + 2)
        .unwrap();
    sam.sync(&net);
    assert_eq!(texts(&alex.sync(&net)), ["r1 drops this"]);
}

#[test]
fn repeated_tampered_and_invented_envelopes_change_nothing() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    {
        let mut faults = net.faults("r1");
        faults.repeats = true;
        faults.invents = true;
    }
    sam.chat
        .send(alex_at_sam, Body::Text("once".into()), NOW + 1)
        .unwrap();
    sam.sync(&net);
    let report = alex.sync(&net);
    // Read once; the repeat is a copy; the junk on a real mailbox can't be
    // read (and is dropped); the junk under an unknown ID is ignored.
    assert_eq!(texts(&report), ["once"]);
    assert_eq!(report.unreadable, 1);
    assert_eq!(alex.texts_from(1), ["once"]);
    // A relay that flips bits: unreadable, dropped, nothing stored.
    {
        let mut faults = net.faults("r1");
        *faults = Faults::default();
        faults.tampers = true;
    }
    sam.chat
        .send(alex_at_sam, Body::Text("tampered".into()), NOW + 2)
        .unwrap();
    sam.sync(&net);
    let report = alex.sync(&net);
    assert!(texts(&report).is_empty());
    assert_eq!(report.unreadable, 1);
    // (What was acknowledged is the hash of what arrived, so the relay
    // keeps its own altered copy: its business, not ours.)
    assert_eq!(alex.texts_from(1), ["once"]);
}

#[test]
fn a_crash_before_posting_or_before_acknowledging_loses_nothing() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    // Sam sends while the relay is down; the app restarts (a new engine).
    net.faults("r1").down = true;
    sam.chat
        .send(alex_at_sam, Body::Text("kept".into()), NOW + 1)
        .unwrap();
    assert_eq!(sam.sync(&net).unsent, 1);
    sam.sync = ChatSync::new(net.clone());
    net.faults("r1").down = false;
    assert_eq!(sam.sync(&net).posted, 1);
    // Alex reads it but the acknowledgement is lost (as if the app stopped
    // first): the next round reads it again as a copy, and deletes it.
    net.faults("r1").loses_acks = true;
    assert_eq!(texts(&alex.sync(&net)), ["kept"]);
    assert!(net.held("r1") > 0);
    net.faults("r1").loses_acks = false;
    alex.sync = ChatSync::new(net.clone());
    let report = alex.sync(&net);
    assert!(report.received.is_empty() && report.unreadable == 0);
    assert_eq!(net.held("r1"), 0);
    assert_eq!(alex.texts_from(1), ["kept"]);
}

#[test]
fn a_relay_showing_another_ones_identity_gets_no_proof() {
    let net = Net::new(&["r1", "evil", "r3"]);
    // Alex's two home relays: one passes on the other's salt and challenge.
    net.faults("evil").echoes = Some("r1".into());
    let mut alex = person(&net, 1, &["r1", "evil"]);
    let report = alex.sync(&net);
    assert_eq!(
        report
            .problems
            .iter()
            .filter(|p| p.contains("same identity"))
            .count(),
        2
    );
    // No proof was signed for either of them, and no mailbox can be named
    // on them (ADR 0086 item 12): neither is pinned.
    assert!(net.seen_proofs.lock().unwrap().is_empty());
    assert!(matches!(
        alex.chat.new_invite(NOW, 3_600),
        Err(MessagingError::RelaysNotReady)
    ));
    // An honest second relay is read as usual: the invite's mailbox at its
    // address on each relay.
    let mut kim = person(&net, 3, &["r1", "r3"]);
    assert!(kim.sync(&net).problems.is_empty());
    kim.chat.new_invite(NOW, 3_600).unwrap();
    let report = kim.sync(&net);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(net.seen_proofs.lock().unwrap().len(), 2);
}

#[test]
fn copies_for_several_mailboxes_go_out_apart() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    // Their relays pinned first, so nothing is named again later.
    alex.sync(&net);
    sam.sync(&net);
    // Sam scans two of Alex's codes before Alex answers: two sessions.
    let one = alex.chat.new_invite(NOW, 3_600).unwrap();
    let two = alex.chat.new_invite(NOW, 3_600).unwrap();
    let (alex_at_sam, _) = sam.chat.accept_invite(&one, NOW).unwrap();
    sam.chat.accept_invite(&two, NOW).unwrap();
    // The two hellos go to two mailboxes: the second waits.
    let report = sam.sync(&net);
    assert_eq!(report.posted, 1);
    let at = report.next_post_at.expect("the other hello waits");
    assert!((NOW + SPACING_SECS.0..=NOW + SPACING_SECS.1).contains(&at));
    // Not before its time; then it goes.
    assert_eq!(sam.sync(&net).posted, 0);
    net.clock.store(at, Ordering::Relaxed);
    assert_eq!(sam.sync(&net).posted, 1);
    // Alex reads both hellos; the two welcomes go apart too.
    net.clock.store(at + 1, Ordering::Relaxed);
    let (posted, rounds) = drain(&net, &mut alex);
    // Each welcome, then Alex's fallback key on each session (ADR 0041).
    assert_eq!(posted, 4);
    assert!(rounds >= 2);
    // Sam's message waits on both sessions until the welcomes come, then
    // goes on each, apart.
    let now = net.clock.load(Ordering::Relaxed);
    sam.chat
        .send(alex_at_sam, Body::Text("hi".into()), now)
        .unwrap();
    let (posted, rounds) = drain(&net, &mut sam);
    // Also Sam's fallback key on each session, once its welcome came.
    assert_eq!(posted, 4);
    assert!(rounds >= 2);
    let report = alex.sync(&net);
    assert_eq!(texts(&report), ["hi"]);
}

/// Rounds for each person in turn, until nothing more moves.
fn settle(net: &Net, people: &mut [&mut Person]) {
    for _ in 0..6 {
        for p in people.iter_mut() {
            drain(net, p);
        }
    }
}

#[test]
fn a_groups_copies_go_out_closer_together_than_contacts_messages() {
    let net = Net::new(&["r1", "r2", "r3"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    let mut kim = person(&net, 3, &["r3"]);
    let (sam_at_alex, _) = connect(&net, &mut alex, &mut sam);
    let (kim_at_alex, _) = connect(&net, &mut alex, &mut kim);
    let now = net.clock.load(Ordering::Relaxed);
    let (group, _) = alex
        .chat
        .create_group("Miners", &[sam_at_alex, kim_at_alex], now)
        .unwrap();
    settle(&net, &mut [&mut alex, &mut sam, &mut kim]);
    for p in [&mut sam, &mut kim] {
        let invited = p.chat.groups().unwrap().remove(0).id;
        let now = net.clock.load(Ordering::Relaxed);
        p.chat.join_group(invited, now).unwrap();
    }
    settle(&net, &mut [&mut alex, &mut sam, &mut kim]);
    for p in [&alex, &sam, &kim] {
        let g = p.chat.groups().unwrap().remove(0);
        assert!(
            g.members.len() == 3 && g.members.iter().all(|m| m.linked),
            "{g:?}"
        );
    }
    // One message, two members: the second copy waits a little, not as
    // long as a contact's would.
    let at = net.clock.load(Ordering::Relaxed);
    alex.chat
        .send_group(group, Body::Text("hi".into()), at)
        .unwrap();
    let report = alex.sync(&net);
    assert_eq!(report.posted, 1);
    let next = report.next_post_at.expect("the other copy waits");
    assert!((at + GROUP_SPACING_SECS.0..=at + GROUP_SPACING_SECS.1).contains(&next));
    net.clock.store(next, Ordering::Relaxed);
    assert_eq!(alex.sync(&net).posted, 1);
}

#[test]
fn a_stamp_that_rose_is_met_on_the_next_try() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    connect(&net, &mut alex, &mut sam);
    // r1 says it asks for nothing, but asks for 4 bits.
    net.faults("r1").understates_stamp = true;
    let alex_at_sam = sam.chat.contacts().unwrap()[0].id;
    sam.sync = ChatSync::new(net.clone());
    sam.chat
        .send(alex_at_sam, Body::Text("stamped".into()), NOW + 1)
        .unwrap();
    // The first post is refused for its stamp; the terms are asked again
    // (still understated), and the next try uses two bits more, then four.
    let report = sam.sync(&net);
    assert_eq!(report.posted, 1, "{:?}", report.problems);
    assert_eq!(texts(&alex.sync(&net)), ["stamped"]);
}

#[test]
fn a_message_with_nowhere_to_go_waits() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r2"]);
    let mut sam = person(&net, 2, &["r1"]);
    alex.sync(&net);
    sam.sync(&net);
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    sam.chat.accept_invite(&invite, NOW).unwrap();
    // The relay Alex's invite names is gone: the hello stays.
    net.faults("r2").down = true;
    let report = sam.sync(&net);
    assert_eq!((report.posted, report.unsent), (0, 1));
    assert!(report.problems.iter().any(|p| p.contains("r2")));
    assert_eq!(sam.chat.outbox().unwrap().len(), 1);
    // Alex's own relay that is gone is reported, not fatal.
    assert!(alex.sync(&net).problems.iter().any(|p| p.contains("r2")));
}

fn proofs_seen_by(net: &Net, relay: &str) -> usize {
    net.seen_proofs
        .lock()
        .unwrap()
        .iter()
        .filter(|(r, _)| r == relay)
        .count()
}

#[test]
fn a_new_relay_is_trusted_only_once_all_have_answered() {
    let net = Net::new(&["r1", "evil"]);
    // r1 is down on the first run; evil shows r1's identity meanwhile.
    net.faults("r1").down = true;
    net.faults("evil").echoes = Some("r1".into());
    let mut alex = person(&net, 1, &["r1", "evil"]);
    let report = alex.sync(&net);
    assert!(report
        .problems
        .iter()
        .any(|p| p.contains("once all your relays")));
    assert_eq!(net.seen_proofs.lock().unwrap().len(), 0);
    assert!(alex.chat.relay_pins().unwrap().is_empty());
    // r1 answers: both show one identity; neither is trusted.
    net.faults("r1").down = false;
    alex.sync = ChatSync::new(net.clone());
    let report = alex.sync(&net);
    assert!(report.problems.iter().any(|p| p.contains("same identity")));
    assert_eq!(net.seen_proofs.lock().unwrap().len(), 0);
    assert!(alex.chat.relay_pins().unwrap().is_empty());
}

/// Second review of ADR 0086: one relay dead from the start mustn't keep
/// the others unpinned, or no invite could ever be made. Over encrypted
/// connections (a node key of its own) a relay is pinned as it answers;
/// without, all must answer first (the test above).
#[test]
fn a_dead_relay_does_not_keep_one_with_a_node_key_unpinned() {
    let net = Net::new(&["r1", "r2"]);
    net.faults("r1").down = true;
    net.faults("r2").node_key = Some([7; 32]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    alex.sync(&net);
    let pins: Vec<String> = alex
        .chat
        .relay_pins()
        .unwrap()
        .into_iter()
        .map(|(r, _)| r)
        .collect();
    assert_eq!(pins, ["r2"]);
    // So an invite can be made, naming the relay that answered.
    let invite = alex.chat.new_invite(NOW, 3_600).unwrap();
    assert_eq!(invite.relays, ["r2"]);
    // A relay showing a pinned one's node key is still refused.
    let net2 = Net::new(&["r1", "r2", "r3"]);
    net2.faults("r1").down = true;
    net2.faults("r2").node_key = Some([7; 32]);
    net2.faults("r3").node_key = Some([7; 32]);
    let mut kim = person(&net2, 3, &["r1", "r2", "r3"]);
    kim.sync(&net2);
    assert!(kim.chat.relay_pins().unwrap().is_empty());
}

#[test]
fn a_relay_turning_on_another_cannot_stop_us_reading_it() {
    let net = Net::new(&["r1", "evil"]);
    let mut alex = person(&net, 1, &["r1", "evil"]);
    // Both honest at first: both pinned, then both read.
    alex.sync(&net);
    assert_eq!(alex.chat.relay_pins().unwrap().len(), 2);
    alex.chat.new_invite(NOW, 3_600).unwrap();
    alex.sync(&net);
    assert_eq!(proofs_seen_by(&net, "r1"), 1);
    // evil starts showing r1's identity, even across reconnects and after
    // the app restarts: only evil is refused; r1 is still read.
    net.faults("evil").echoes = Some("r1".into());
    for _ in 0..3 {
        alex.sync = ChatSync::new(net.clone());
        let report = alex.sync(&net);
        assert!(report
            .problems
            .iter()
            .any(|p| p.starts_with("evil: shows a different identity")));
        assert!(!report.problems.iter().any(|p| p.starts_with("r1:")));
    }
    assert_eq!(proofs_seen_by(&net, "r1"), 4);
    assert_eq!(proofs_seen_by(&net, "evil"), 1);
    // Taken off the list and added back, a relay is seen afresh.
    alex.chat.set_relays(&["r1".to_string()], NOW + 10).unwrap();
    assert_eq!(alex.chat.relay_pins().unwrap().len(), 1);
}

#[test]
fn a_relay_that_is_down_is_tried_once_per_round_and_then_left_alone() {
    let net = Net::new(&["r1", "r2", "dead"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut kim = person(&net, 3, &["r2"]);
    let mut sam = person(&net, 2, &["dead"]);
    let (_, alex_at_kim) = connect(&net, &mut alex, &mut kim);
    // Alex accepted an invite of Sam's (whose relay is dead), and has many
    // messages queued for Sam, and one for Kim.
    sam.sync(&net);
    let invite = sam.chat.new_invite(NOW, 3_600).unwrap();
    let (sam_at_alex, _) = alex.chat.accept_invite(&invite, NOW).unwrap();
    net.faults("dead").down = true;
    for n in 0..20 {
        alex.chat
            .send(sam_at_alex, Body::Text(format!("{n}")), NOW + 1)
            .unwrap();
    }
    let kim_at_alex = alex
        .chat
        .contacts()
        .unwrap()
        .into_iter()
        .find(|c| c.id != sam_at_alex)
        .unwrap()
        .id;
    alex.chat
        .send(kim_at_alex, Body::Text("for Kim".into()), NOW + 1)
        .unwrap();
    let before = net
        .connects
        .lock()
        .unwrap()
        .get("dead")
        .copied()
        .unwrap_or(0);
    let report = alex.sync(&net);
    // The dead relay was tried once, not once per message; Kim's message
    // went (contacts take turns).
    assert_eq!(net.connects.lock().unwrap()["dead"], before + 1);
    assert_eq!(report.posted, 1);
    assert_eq!(texts(&kim.sync(&net)), ["for Kim"]);
    // Next round, within the wait: not tried at all.
    alex.sync(&net);
    assert_eq!(net.connects.lock().unwrap()["dead"], before + 1);
    // After the wait, tried again (and the wait grows).
    net.clock.store(NOW + BACKOFF_SECS.0 + 1, Ordering::Relaxed);
    alex.sync(&net);
    assert_eq!(net.connects.lock().unwrap()["dead"], before + 2);
    let _ = alex_at_kim;
}

#[test]
fn posts_never_use_the_connection_that_carried_our_proofs() {
    let net = Net::new(&["r1"]);
    // Both on one relay: Alex's posts to Sam go to the relay that also
    // holds Alex's mailboxes.
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r1"]);
    let (sam_at_alex, _) = connect(&net, &mut alex, &mut sam);
    let before = net.connects.lock().unwrap()["r1"];
    alex.chat
        .send(sam_at_alex, Body::Text("hi".into()), NOW + 1)
        .unwrap();
    alex.sync(&net);
    // One connection for posting, opened and closed in the round (the fetch
    // connection is kept).
    assert_eq!(net.connects.lock().unwrap()["r1"], before + 1);
    alex.chat
        .send(sam_at_alex, Body::Text("again".into()), NOW + 2)
        .unwrap();
    alex.sync(&net);
    assert_eq!(net.connects.lock().unwrap()["r1"], before + 2);
    assert_eq!(texts(&sam.sync(&net)), ["hi", "again"]);
}

// ---- M2d: the backup kept on relays ----

#[test]
fn a_backup_saved_on_our_relays_restores_on_a_new_device() {
    let net = Net::new(&["r1", "r2", "r3"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let mut sam = person(&net, 2, &["r3"]);
    alex.chat.set_name("Alex").unwrap();
    sam.chat.set_name("Sam").unwrap();
    connect(&net, &mut alex, &mut sam);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let first = alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    assert_eq!(first.saved_on, 2, "{:?}", first.problems);
    let one_backup = net.held("r1");
    // A second backup replaces the first on each relay.
    let second = alex.sync.save_backup(&alex.chat, &keys, NOW + 2).unwrap();
    assert!(second.counter > first.counter);
    assert_eq!(net.held("r1"), one_backup);
    // Alex's computer is lost: the recovery words and the relays find it.
    let mut fresh = net.clone();
    let relays = vec!["r1".to_string(), "r2".to_string()];
    let found = find_backup(&mut fresh, &relays, &keys).unwrap();
    assert_eq!(found.read_from, 2);
    let best = found.backup.expect("a backup");
    assert_eq!(best.counter, second.counter);
    let dir = tempfile::tempdir().unwrap();
    let restored =
        Chat::restore(&dir.path().join("chat.db"), &[5; 32], &keys, &best.sealed).unwrap();
    // The salts the restore saw are pinned, so the first sync trusts them.
    for (endpoint, salt) in &found.pins {
        restored.pin_relay(endpoint, *salt).unwrap();
    }
    assert_eq!(restored.relay_pins().unwrap().len(), 2);
    assert_eq!(restored.ed25519(), alex.chat.ed25519());
    assert_eq!(restored.contacts().unwrap()[0].name, "Sam");
    assert_eq!(restored.relays().unwrap(), relays);
    // Finding it deleted nothing.
    assert_eq!(net.held("r1"), one_backup);
    // Someone else's recovery words find nothing.
    let other = find_backup(&mut fresh, &relays, &BackupKeys::from_seed(&[43; 64])).unwrap();
    assert!(other.backup.is_none());
}

#[test]
fn a_relay_withholding_the_newest_backup_is_outvoted() {
    let net = Net::new(&["r1", "r2"]);
    let alex = person(&net, 1, &["r1", "r2"]);
    let mut alex = alex;
    let keys = BackupKeys::from_seed(&[42; 64]);
    alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    // r1 is down for the next one: it keeps only the older backup.
    net.faults("r1").down = true;
    let newer = alex.sync.save_backup(&alex.chat, &keys, NOW + 2).unwrap();
    assert_eq!(newer.saved_on, 1);
    net.faults("r1").down = false;
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert_eq!(found.backup.unwrap().counter, newer.counter);
}

#[test]
fn a_restore_reads_nothing_unless_every_relay_named_answers_as_itself() {
    let net = Net::new(&["r1", "r2", "evil"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    // One relay down: nothing is read (no proof is signed).
    net.faults("r2").down = true;
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert!(found.backup.is_none() && found.read_from == 0);
    net.faults("r2").down = false;
    // A relay showing another's identity: nothing is read either.
    net.faults("evil").echoes = Some("r1".into());
    let before = net.seen_proofs.lock().unwrap().len();
    let found = find_backup(&mut net.clone(), &["r1".into(), "evil".into()], &keys).unwrap();
    assert!(found.backup.is_none());
    assert!(found.problems.iter().any(|p| p.contains("same identity")));
    assert_eq!(net.seen_proofs.lock().unwrap().len(), before);
}

/// Posts `chunk` straight into Alex's backup mailbox on `relay`, as someone
/// who learned its address would.
fn post_into_slot(net: &Net, relay: &str, keys: &BackupKeys, chunk: &[u8]) -> PostResult {
    let store = &net.relays[relay].0;
    let salt = store.terms([0; 32]).salt;
    let id = relay_id(&salt, &keys.slot_address(&salt));
    let nonce = stamp::make(&id, chunk, 4).unwrap();
    store.post(
        IpAddr::V4(Ipv4Addr::new(10, 9, 9, 9)),
        &id,
        chunk,
        nonce,
        NOW,
    )
}

#[test]
fn junk_in_the_backup_mailbox_spoils_nothing_and_is_cleared() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let saved = alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    assert_eq!(saved.saved_on, 2);
    // Someone posts chunks claiming to be part of it (same ID, another
    // count; made without the keys) into one relay's backup mailbox.
    let real = backup::split(&[1; 300], [3; 16], &[9; 32]).unwrap();
    for chunk in &real {
        assert!(post_into_slot(&net, "r1", &keys, chunk).delivered());
    }
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert_eq!(found.backup.unwrap().counter, saved.counter);
    // Filled to the brim with junk: the next save clears it and succeeds.
    let mut n = 0u32;
    while post_into_slot(
        &net,
        "r2",
        &keys,
        &[n.to_le_bytes().as_slice(), &[7; 60]].concat(),
    )
    .delivered()
    {
        n += 1;
    }
    let again = alex.sync.save_backup(&alex.chat, &keys, NOW + 2).unwrap();
    assert_eq!(again.saved_on, 2, "{:?}", again.problems);
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert_eq!(found.backup.unwrap().counter, again.counter);
}

#[test]
fn a_relay_asking_too_much_work_doesnt_starve_the_others() {
    let net = Net::with_stamps(&[("r1", 4), ("r2", 4), ("hard", 24)]);
    let mut alex = person(&net, 1, &["hard", "r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let saved = alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    assert_eq!(saved.saved_on, 2);
    assert!(saved.problems.iter().any(|p| p.starts_with("hard:")));
    // Nothing half-posted there.
    assert_eq!(net.held("hard"), 0);
}

#[test]
fn a_backup_not_yet_saved_everywhere_is_finished_later_as_it_was() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    alex.sync.sync(&mut alex.chat, NOW).unwrap();
    net.faults("r2").down = true;
    let first = alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    assert_eq!(first.saved_on, 1);
    net.faults("r2").down = false;
    net.clock.store(NOW + BACKOFF_SECS.0 + 2, Ordering::Relaxed);
    let then = alex
        .sync
        .save_backup(&alex.chat, &keys, NOW + BACKOFF_SECS.0 + 2)
        .unwrap();
    // The same backup, now on both.
    assert_eq!((then.counter, then.saved_on), (first.counter, 2));
    assert_eq!(net.held("r1"), net.held("r2"));
}

#[test]
fn a_chat_started_fresh_outranks_the_one_it_replaced_on_every_relay() {
    let net = Net::new(&["r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    // The wallet's first chat, on both relays.
    let mut old = person(&net, 1, &["r1", "r2"]);
    old.chat.set_name("Old").unwrap();
    let first = old.sync.save_backup(&old.chat, &keys, NOW + 1).unwrap();
    assert_eq!(first.saved_on, 2);
    // Started fresh on another device, saved on r1 only.
    let dir = tempfile::tempdir().unwrap();
    let mut chat = Chat::create_numbered(&dir.path().join("chat.db"), &[9; 32], 2).unwrap();
    chat.set_relays(&["r1".to_string()], NOW).unwrap();
    chat.set_name("New").unwrap();
    let mut fresh = Person {
        _dir: dir,
        chat,
        sync: ChatSync::new(net.clone()),
    };
    let saved = fresh.sync.save_backup(&fresh.chat, &keys, NOW + 2).unwrap();
    assert_eq!(saved.saved_on, 1, "{:?}", saved.problems);
    // The old device saves again, later by its clock: r1 now holds the
    // newer chat, which is left alone (and nothing of the old one is
    // added); r2 takes it.
    let r1 = net.held("r1");
    let again = old.sync.save_backup(&old.chat, &keys, NOW + 1_000).unwrap();
    // Done with: r1 isn't tried again (nor every round) for this backup.
    assert_eq!((again.saved_on, again.complete), (1, true));
    assert_eq!(old.sync.newer_identity(), Some(2));
    assert!(
        again
            .problems
            .iter()
            .any(|p| p.starts_with("r1:") && p.contains("another chat")),
        "{:?}",
        again.problems
    );
    assert_eq!(net.held("r1"), r1);
    // A restore from both takes the fresh one, though the old one's
    // counter is higher, and says another was there.
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    let best = found.backup.unwrap();
    assert_eq!(best.identity_number, 2);
    assert_eq!(best.identity, Some(fresh.chat.ed25519()));
    assert!(again.counter > best.counter);
    assert!(found.other_identity);
    // From r1 alone: only the fresh one, nothing else to tell.
    let found = find_backup(&mut net.clone(), &["r1".into()], &keys).unwrap();
    assert_eq!(found.backup.unwrap().identity_number, 2);
    assert!(!found.other_identity);
    // The fresh chat's next save on r2 replaces the old one there.
    fresh
        .chat
        .set_relays(&["r1".to_string(), "r2".to_string()], NOW + 3)
        .unwrap();
    let both = fresh.sync.save_backup(&fresh.chat, &keys, NOW + 3).unwrap();
    assert_eq!(both.saved_on, 2, "{:?}", both.problems);
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert_eq!(found.backup.unwrap().identity_number, 2);
    assert!(!found.other_identity);
    // The old device's owner keeps using it after all: numbered above the
    // fresh one, its next backup replaces the fresh one's everywhere.
    assert_eq!(old.chat.outrank(2).unwrap(), 3);
    old.sync.forget_pending();
    assert_eq!(old.sync.newer_identity(), None);
    let kept = old.sync.save_backup(&old.chat, &keys, NOW + 1_001).unwrap();
    assert_eq!(kept.saved_on, 2, "{:?}", kept.problems);
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    let best = found.backup.unwrap();
    assert_eq!(
        (best.identity_number, best.identity),
        (3, Some(old.chat.ed25519()))
    );
    // Outranking never lowers the number.
    assert_eq!(old.chat.outrank(1).unwrap(), 3);
}

#[test]
fn two_chats_numbered_alike_leave_each_others_backup_alone() {
    let net = Net::new(&["r1"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    let mut one = person(&net, 1, &["r1"]);
    let mut two = person(&net, 2, &["r1"]);
    assert_eq!(
        one.sync
            .save_backup(&one.chat, &keys, NOW + 1)
            .unwrap()
            .saved_on,
        1
    );
    let held = net.held("r1");
    // Another identity, also number 1 (say, two first chats made on two
    // devices): it doesn't replace the first one's backup, and says so.
    let rival = two.sync.save_backup(&two.chat, &keys, NOW + 2).unwrap();
    assert_eq!((rival.saved_on, rival.complete), (0, true));
    assert!(rival.problems.iter().any(|p| p.contains("another chat")));
    assert_eq!(two.sync.newer_identity(), Some(1));
    assert_eq!(net.held("r1"), held);
    // Its own next backup still replaces its own.
    assert_eq!(
        one.sync
            .save_backup(&one.chat, &keys, NOW + 3)
            .unwrap()
            .saved_on,
        1
    );
}

#[test]
fn reading_messages_never_touches_the_backup() {
    let net = Net::new(&["r1", "r2"]);
    let mut alex = person(&net, 1, &["r1"]);
    let mut sam = person(&net, 2, &["r2"]);
    connect(&net, &mut alex, &mut sam);
    let keys = BackupKeys::from_seed(&[42; 64]);
    alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    let held = net.held("r1");
    let report = alex.sync(&net);
    assert_eq!(report.unreadable, 0);
    assert_eq!(net.held("r1"), held);
}

#[test]
fn a_relay_is_read_only_while_its_node_shows_the_key_first_seen() {
    let net = Net::new(&["r1", "r2"]);
    net.faults("r1").node_key = Some([1; 32]);
    let mut alex = person(&net, 1, &["r1"]);
    // First seen: its salt and its node's key are pinned.
    let report = alex.sync(&net);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    alex.chat.new_invite(NOW, 3_600).unwrap();
    assert_eq!(
        alex.chat.relay_key_pins().unwrap(),
        vec![("r1".to_string(), [1; 32])]
    );
    // Someone in between (or a new server) shows another key with the same
    // salt: not read, and nothing is signed for it.
    net.faults("r1").node_key = Some([2; 32]);
    let before = net.seen_proofs.lock().unwrap().len();
    alex.sync = ChatSync::new(net.clone());
    let report = alex.sync(&net);
    assert!(
        report.problems.iter().any(|p| p.contains("different key")),
        "{:?}",
        report.problems
    );
    assert_eq!(net.seen_proofs.lock().unwrap().len(), before);
    // Nor a connection with no key at all, once one is pinned.
    net.faults("r1").node_key = None;
    alex.sync = ChatSync::new(net.clone());
    assert!(alex
        .sync(&net)
        .problems
        .iter()
        .any(|p| p.contains("different key")));
    // The right key again: read as before.
    net.faults("r1").node_key = Some([1; 32]);
    alex.sync = ChatSync::new(net.clone());
    assert!(alex.sync(&net).problems.is_empty());
    // A relay pinned before keys were (a store from before encrypted
    // connections) gets its key pinned when next seen.
    net.faults("r2").node_key = None;
    alex.chat
        .set_relays(&["r1".to_string(), "r2".to_string()], NOW + 1)
        .unwrap();
    alex.sync = ChatSync::new(net.clone());
    alex.sync(&net);
    assert_eq!(alex.chat.relay_pins().unwrap().len(), 2);
    assert_eq!(alex.chat.relay_key_pins().unwrap().len(), 1);
    net.faults("r2").node_key = Some([3; 32]);
    alex.sync = ChatSync::new(net.clone());
    assert!(alex.sync(&net).problems.is_empty());
    assert_eq!(alex.chat.relay_key_pins().unwrap().len(), 2);
    // A relay left off the list loses its key pin with its salt pin.
    alex.chat.set_relays(&["r2".to_string()], NOW + 2).unwrap();
    assert_eq!(
        alex.chat.relay_key_pins().unwrap(),
        vec![("r2".to_string(), [3; 32])]
    );
}

#[test]
fn a_restore_returns_the_keys_its_relays_proved() {
    let net = Net::new(&["r1", "r2"]);
    net.faults("r1").node_key = Some([1; 32]);
    net.faults("r2").node_key = Some([2; 32]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let keys = BackupKeys::from_seed(&[42; 64]);
    alex.sync.save_backup(&alex.chat, &keys, NOW + 1).unwrap();
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert!(found.backup.is_some());
    assert_eq!(
        found.key_pins,
        vec![("r1".to_string(), [1; 32]), ("r2".to_string(), [2; 32])]
    );
    // A later save on a relay whose key changed is refused there.
    net.faults("r2").node_key = Some([9; 32]);
    alex.chat.set_name("Alex").unwrap();
    let saved = alex.sync.save_backup(&alex.chat, &keys, NOW + 2).unwrap();
    assert!(saved.saved_on < 2, "{:?}", saved.problems);
}

#[test]
fn a_key_pinned_without_its_salt_still_has_to_match() {
    // A restore that pinned a relay's key but not its salt.
    let net = Net::new(&["r1"]);
    net.faults("r1").node_key = Some([2; 32]);
    let mut alex = person(&net, 1, &["r1"]);
    alex.chat.pin_relay_key("r1", [1; 32]).unwrap();
    let report = alex.sync(&net);
    assert!(
        report.problems.iter().any(|p| p.contains("different key")),
        "{:?}",
        report.problems
    );
    assert!(alex.chat.relay_pins().unwrap().is_empty());
    assert_eq!(net.seen_proofs.lock().unwrap().len(), 0);
}

#[test]
fn two_relays_showing_one_node_key_are_neither_trusted() {
    // Two names for one server (or someone passing one off as the other):
    // different salts, one node key.
    let net = Net::new(&["r1", "r2"]);
    net.faults("r1").node_key = Some([4; 32]);
    net.faults("r2").node_key = Some([4; 32]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let report = alex.sync(&net);
    assert_eq!(
        report
            .problems
            .iter()
            .filter(|p| p.contains("same identity"))
            .count(),
        2,
        "{:?}",
        report.problems
    );
    assert!(alex.chat.relay_pins().unwrap().is_empty());
    assert_eq!(net.seen_proofs.lock().unwrap().len(), 0);
    // Nor is a restore read from them.
    let keys = BackupKeys::from_seed(&[42; 64]);
    let found = find_backup(&mut net.clone(), &["r1".into(), "r2".into()], &keys).unwrap();
    assert!(found.problems.iter().any(|p| p.contains("same identity")));
    assert_eq!(found.read_from, 0);
}

/// Fills the mailbox at `address` on `relay` (its address there) with junk
/// (large envelopes, then small ones) until it takes no more. Returns how
/// many it took.
fn fill_mailbox(net: &Net, relay: &str, address: &[u8; 32], from: usize) -> usize {
    let r = &net.relays[relay].0;
    let id = relay_id(&r.terms([0; 32]).salt, address);
    let mut stored = 0;
    for size in [21 * 1024, 64] {
        for n in 0.. {
            let mut envelope = vec![0x5a; size];
            envelope[..8].copy_from_slice(&((from + stored + n) as u64).to_le_bytes());
            let bits = stamp_bits_for(u32::from(r.terms([0; 32]).stamp_bits), &envelope);
            let nonce = stamp::make(&id, &envelope, bits).unwrap();
            let sender = IpAddr::V4(Ipv4Addr::new(10, 7, 0, 1));
            if r.post(
                sender,
                &id,
                &envelope,
                nonce,
                net.clock.load(Ordering::Relaxed),
            ) != PostResult::Stored
            {
                stored += n;
                break;
            }
        }
    }
    stored
}

/// Pentest F-23: an entry left the outbox once any one relay held it, and a
/// relay that answered "mailbox full" wasn't tried again, so one hostile
/// relay saying "stored" while keeping the others full made messages
/// vanish. Now it stays until most of the recipient's relays (or every one
/// that answered) hold it, those that refused are tried again, and after
/// [`PARTIAL_RETRY_SECS`] it counts as sent.
#[test]
fn a_message_stays_until_most_of_the_recipients_relays_hold_it() {
    let net = Net::new(&["r1", "r2", "r3"]);
    let mut alex = person(&net, 1, &["r1", "r2"]);
    let mut sam = person(&net, 2, &["r3"]);
    let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
    sam.chat
        .send(alex_at_sam, Body::Text("one".into()), NOW + 10)
        .unwrap();
    // Alex's mailbox's address on r2 (a key per relay, ADR 0086 item 12).
    let out = &sam.chat.outbox().unwrap()[0];
    let mailbox = out.addresses[out.relays.iter().position(|r| r == "r2").unwrap()];
    assert!(fill_mailbox(&net, "r2", &mailbox, 0) > 100);
    // r1 takes it, r2 is full: not sent yet.
    let report = sam.sync(&net);
    assert_eq!(
        (report.posted, report.unsent),
        (0, 1),
        "{:?}",
        report.problems
    );
    assert_eq!(sam.chat.outbox().unwrap().len(), 1);
    // Alex reads it from r1, and clears the junk on r2; Sam's next round
    // puts it on r2 too, and it leaves the outbox. Alex knows the copy.
    assert_eq!(texts(&alex.sync(&net)), vec!["one".to_string()]);
    let report = sam.sync(&net);
    assert_eq!(report.posted, 1, "{:?}", report.problems);
    assert!(sam.chat.outbox().unwrap().is_empty());
    assert!(texts(&alex.sync(&net)).is_empty());
    // A relay that stays full: tried again until PARTIAL_RETRY_SECS have
    // passed since r1 took it, then given up on.
    let at = net.clock.load(Ordering::Relaxed);
    sam.chat
        .send(alex_at_sam, Body::Text("two".into()), at)
        .unwrap();
    fill_mailbox(&net, "r2", &mailbox, 1_000_000);
    assert_eq!(sam.sync(&net).posted, 0);
    net.clock
        .store(at + PARTIAL_RETRY_SECS - 1, Ordering::Relaxed);
    assert_eq!(sam.sync(&net).posted, 0);
    net.clock.store(at + PARTIAL_RETRY_SECS, Ordering::Relaxed);
    assert_eq!(sam.sync(&net).posted, 1);
    assert!(sam.chat.outbox().unwrap().is_empty());
}

/// Pentest 2026-10, section 10: end-to-end checks for F-22 and F-23,
/// behind the non-default `pentest` feature (`cargo test -p
/// keystead-chat-sync --features pentest -- pentest --nocapture`). They
/// were written to show each attack working; since the fixes, each asserts
/// the defence holds.
#[cfg(feature = "pentest")]
mod pentest {
    use super::*;
    use keystead_messaging::payload::Envelope;
    use vodozemac::olm::{Account, SessionConfig};

    /// A first-contact (PreKey) Olm message from a throwaway account, as
    /// any stranger can make one, sealed as a chat envelope.
    fn stranger_first_message(n: usize) -> Vec<u8> {
        let stranger = Account::new();
        let mut target = Account::new();
        target.generate_one_time_keys(1);
        let otk = *target.one_time_keys().values().next().unwrap();
        let mut session = stranger
            .create_outbound_session(SessionConfig::version_1(), target.curve25519_key(), otk)
            .unwrap();
        let (kind, body) = session
            .encrypt(vec![b'x'; 16_000 + n % 7])
            .unwrap()
            .to_parts();
        keystead_common::Encode::to_bytes(&Envelope {
            kind: kind as u8,
            body,
        })
    }

    /// Posts `count` envelopes made by `make` to `id` on `relay`, stamped as
    /// it asks. Returns how many it stored.
    fn post_junk(
        net: &Net,
        relay: &str,
        id: [u8; 32],
        count: usize,
        make: impl Fn(usize) -> Vec<u8>,
    ) -> usize {
        let r = &net.relays[relay].0;
        let mut stored = 0;
        for n in 0..count {
            let envelope = make(n);
            let bits = stamp_bits_for(u32::from(r.terms([0; 32]).stamp_bits), &envelope);
            let nonce = stamp::make(&id, &envelope, bits).unwrap();
            let from = IpAddr::V4(Ipv4Addr::new(10, 9, (n / 200) as u8, 1));
            match r.post(
                from,
                &id,
                &envelope,
                nonce,
                net.clock.load(Ordering::Relaxed),
            ) {
                PostResult::Stored => stored += 1,
                _ => break,
            }
        }
        stored
    }

    /// The relay IDs, on `relay`, of every mailbox whose proof `seen_on`
    /// has received: what a relay learns from its users' fetches.
    fn ids_learned(net: &Net, seen_on: &str, relay: &str) -> Vec<[u8; 32]> {
        let r = &net.relays[relay].0;
        let mut ids: Vec<[u8; 32]> = net
            .seen_proofs
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == seen_on)
            .map(|(_, p)| r.relay_id_for(&p.public))
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// A text among what was read: in a conversation, or in a group (the
    /// first version of this check looked at conversations only, so its
    /// "the group message never arrived" held whatever happened).
    fn got_text(report: &SyncReport, text: &str) -> bool {
        texts(report).iter().any(|t| t == text)
            || report.received.iter().any(|r| match r {
                Received::GroupMessage { message, .. } => {
                    matches!(&message.body, Body::Text(t) if t == text)
                }
                _ => false,
            })
    }

    /// F-22, the defence: junk first-contact messages on a group member's
    /// mailbox are left there only a few at a time; the rest are
    /// acknowledged, so after the member syncs the mailbox takes posts
    /// again and a real group message to them arrives.
    #[test]
    fn pentest_group_mailbox_junk_is_cleared_and_the_group_message_arrives() {
        let net = Net::new(&["r1", "r2", "r3"]);
        let mut alex = person(&net, 1, &["r1"]);
        let mut sam = person(&net, 2, &["r2"]);
        let mut kim = person(&net, 3, &["r3"]);
        let (sam_at_alex, _) = connect(&net, &mut alex, &mut sam);
        let (kim_at_alex, _) = connect(&net, &mut alex, &mut kim);
        let now = net.clock.load(Ordering::Relaxed);
        let (group, _) = alex
            .chat
            .create_group("Miners", &[sam_at_alex, kim_at_alex], now)
            .unwrap();
        settle(&net, &mut [&mut alex, &mut sam, &mut kim]);
        for p in [&mut sam, &mut kim] {
            let invited = p.chat.groups().unwrap().remove(0).id;
            let now = net.clock.load(Ordering::Relaxed);
            p.chat.join_group(invited, now).unwrap();
        }
        settle(&net, &mut [&mut alex, &mut sam, &mut kim]);
        // Sam's mailboxes on r2, from the keys in Sam's fetch proofs.
        let ids = ids_learned(&net, "r2", "r2");
        let filled: Vec<usize> = ids
            .iter()
            .map(|id| post_junk(&net, "r2", *id, 400, stranger_first_message))
            .collect();
        let held_after_fill = net.held("r2");
        for _ in 0..8 {
            sam.sync(&net);
            net.clock.fetch_add(60, Ordering::Relaxed);
        }
        let held_after_syncs = net.held("r2");
        // Which of Sam's mailboxes still refuse a post?
        let still_full: Vec<bool> = ids
            .iter()
            .map(|id| post_junk(&net, "r2", *id, 1, |n| stranger_first_message(n + 9_999)) == 0)
            .collect();
        // A real group message from Alex to Sam now.
        let at = net.clock.load(Ordering::Relaxed);
        alex.chat
            .send_group(group, Body::Text("after the junk".into()), at)
            .unwrap();
        for _ in 0..6 {
            let report = alex.sync(&net);
            if let Some(next) = report.next_post_at {
                net.clock.store(next, Ordering::Relaxed);
            }
        }
        let got = (0..4).any(|_| got_text(&sam.sync(&net), "after the junk"));
        println!(
            "PENTEST F-22: Sam has {} mailboxes on r2; junk stored per mailbox {filled:?}; r2 held {held_after_fill} bytes after the fill and {held_after_syncs} after 8 of Sam's syncs; still full per mailbox {still_full:?}; Sam got Alex's group message afterwards = {got}",
            ids.len()
        );
        assert!(
            filled.iter().any(|n| *n > 100),
            "the junk didn't fill a mailbox to begin with"
        );
        assert!(
            still_full.iter().all(|f| !*f),
            "a mailbox stayed full: the junk was never cleared"
        );
        // What may stay: up to 64 envelopes per mailbox kept for later
        // (messaging's `MAX_LATER_PER_MAILBOX`, each from a new key here),
        // for 48 hours. Everything past that is acknowledged.
        let per_envelope = held_after_fill / (filled.iter().sum::<usize>() as u64).max(1);
        assert!(
            held_after_syncs <= ids.len() as u64 * 64 * per_envelope,
            "the junk was not acknowledged"
        );
        assert!(got, "the group message did not get through");
    }

    /// F-23, the defence: a home relay that drops what it holds (r1) sees
    /// the keys in Alex's fetch proofs there, but each of Alex's mailboxes
    /// has a key of its own on each relay (ADR 0086 item 12), so the IDs it
    /// computes for r2 are nobody's: filling them blocks nothing, and Sam's
    /// message reaches Alex through r2 at once. Someone who does know a
    /// mailbox's address on r2 (anyone Alex gave it to) can still keep it
    /// full; then Sam's message stays in Sam's outbox, tried on r2 each
    /// round, until r2 has room, since r1 alone saying it holds it isn't
    /// enough.
    #[test]
    fn pentest_a_hostile_home_relay_cannot_make_a_message_vanish() {
        let net = Net::new(&["r1", "r2", "r3"]);
        let mut alex = person(&net, 1, &["r1", "r2"]);
        let mut sam = person(&net, 2, &["r3"]);
        let (_, alex_at_sam) = connect(&net, &mut alex, &mut sam);
        // Alex fetches once more, so r1 has seen every mailbox proof.
        alex.sync(&net);
        net.faults("r1").drops = true;
        let learned = ids_learned(&net, "r1", "r2");
        // Alex's mailboxes' real IDs on r2.
        let r2_salt = net.relays["r2"].0.terms([0; 32]).salt;
        let real: Vec<[u8; 32]> = alex
            .chat
            .inbox_proofs("r2", &r2_salt, &[0; 32], net.clock.load(Ordering::Relaxed))
            .unwrap()
            .iter()
            .map(|p| relay_id(&r2_salt, &p.address))
            .collect();
        let computed = learned.iter().filter(|id| real.contains(id)).count();
        let junk = |n: usize| {
            let mut e = vec![0x5a; 21 * 1024];
            e[..8].copy_from_slice(&(n as u64).to_le_bytes());
            e
        };
        // Large junk, then small junk until the mailbox takes no more, so
        // no room is left for even a short message.
        let top_up = |id: &[u8; 32], from: usize| {
            post_junk(&net, "r2", *id, 400, |n| junk(n + from))
                + post_junk(&net, "r2", *id, 1_000, |n| {
                    (from + n).to_le_bytes().repeat(8)
                })
        };
        let held_before = net.held("r2");
        let filled: Vec<usize> = learned.iter().map(|id| top_up(id, 0)).collect();
        let junk_held = net.held("r2") - held_before;
        sam.chat
            .send(alex_at_sam, Body::Text("not lost".into()), NOW + 10)
            .unwrap();
        let first = sam.sync(&net);
        let got_at_once = got_text(&alex.sync(&net), "not lost");
        println!(
            "PENTEST F-23 (defence, key per relay): r1 learned {} keys from Alex's fetches; {computed} of the IDs it computed on r2 are Alex's real mailboxes there; junk stored on them {filled:?} (an ID nobody reads holds at most 1 MiB); Sam's message posted = {}, reached Alex at once = {got_at_once}",
            learned.len(),
            first.posted
        );
        assert!(!learned.is_empty(), "r1 saw no proofs");
        assert_eq!(computed, 0, "r1 computed a real mailbox ID on r2");
        assert!(
            junk_held <= learned.len() as u64 * 1024 * 1024,
            "an ID nobody reads took more than 1 MiB"
        );
        assert_eq!(first.posted, 1, "{:?}", first.problems);
        assert!(got_at_once, "the message didn't arrive through r2");

        // Someone who knows Alex's mailbox's address on r2 keeps it full.
        sam.chat
            .send(alex_at_sam, Body::Text("still not lost".into()), NOW + 20)
            .unwrap();
        let out = &sam.chat.outbox().unwrap()[0];
        let address = out.addresses[out.relays.iter().position(|r| r == "r2").unwrap()];
        let id = relay_id(&r2_salt, &address);
        top_up(&id, 100_000);
        let report = sam.sync(&net);
        assert_eq!(report.posted, 0, "{:?}", report.problems);
        assert_eq!(report.unsent, 1);
        assert!(report
            .problems
            .iter()
            .any(|p| p.contains("held by 1 of its 2")));
        assert_eq!(sam.chat.outbox().unwrap().len(), 1, "Sam gave up on it");
        assert!(!got_text(&alex.sync(&net), "still not lost"));
        // Refilled after each of Alex's rounds: it waits in Sam's outbox.
        for round in 1..=3 {
            top_up(&id, 200_000 * round);
            assert_eq!(sam.sync(&net).posted, 0);
            assert_eq!(sam.chat.outbox().unwrap().len(), 1);
            assert!(!got_text(&alex.sync(&net), "still not lost"));
        }
        // Once r2 has room when Sam tries (Alex's round acknowledged the
        // junk there), it goes, and Alex reads it.
        let report = sam.sync(&net);
        assert_eq!(report.posted, 1, "{:?}", report.problems);
        assert!(sam.chat.outbox().unwrap().is_empty());
        let got = (0..2).any(|_| got_text(&alex.sync(&net), "still not lost"));
        assert!(got, "the message never arrived");
    }
}
