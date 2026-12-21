use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ed25519_dalek::{Signer, SigningKey};
use keystead_wire::relay::{
    envelope_hash, mailbox_address, proof_message, relay_id, MailboxProof, PostResult,
    MAX_ITEMS_BYTES,
};
use keystead_wire::stamp;
use proptest::prelude::*;

use super::*;

const NOW: u64 = 1_800_000_000;
/// Small, so tests stamp quickly; still checked.
const BITS: u32 = 6;
/// The challenge of the test's one connection.
const CHALLENGE: [u8; 32] = [0xC4; 32];

fn config() -> RelayConfig {
    RelayConfig {
        stamp_bits: BITS,
        ..RelayConfig::default()
    }
}

fn ip(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
}

fn open(dir: &tempfile::TempDir, config: RelayConfig) -> Relay {
    Relay::open(&dir.path().join("relay.db"), config, NOW).unwrap()
}

/// Mailbox `n`'s signing key.
fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn public(n: u8) -> [u8; 32] {
    key(n).verifying_key().to_bytes()
}

/// Mailbox `n`'s owner's proof for `relay`, on the connection with
/// `challenge`.
fn proof_on(relay: &Relay, challenge: &[u8; 32], n: u8) -> MailboxProof {
    let terms = relay.terms(*challenge);
    let public = public(n);
    MailboxProof {
        public,
        signature: key(n)
            .sign(&proof_message(&terms.salt, challenge, &public))
            .to_bytes(),
    }
}

fn proof(relay: &Relay, n: u8) -> MailboxProof {
    proof_on(relay, &CHALLENGE, n)
}

/// An envelope of `len` bytes (at least the minimum) marked by `tag`.
fn env(tag: u8, len: usize) -> Vec<u8> {
    vec![tag; len.max(MIN_RELAY_ENVELOPE)]
}

/// Posts `envelope` to mailbox `n`, as a sender who knows only its address
/// and the relay's terms would.
fn post(relay: &Relay, n: u8, envelope: &[u8], now: u64) -> PostResult {
    post_from(relay, ip(1), n, envelope, now)
}

fn post_from(relay: &Relay, from: IpAddr, n: u8, envelope: &[u8], now: u64) -> PostResult {
    let terms = relay.terms([0; 32]);
    let id = relay_id(&terms.salt, &mailbox_address(&public(n)));
    let nonce = stamp::make(&id, envelope, u32::from(terms.stamp_bits)).unwrap();
    relay.post(from, &id, envelope, nonce, now)
}

fn fetch(relay: &Relay, mailboxes: &[u8], after: u64, now: u64) -> (Vec<RelayItem>, bool) {
    let proofs: Vec<MailboxProof> = mailboxes.iter().map(|n| proof(relay, *n)).collect();
    relay.fetch(&proofs, &CHALLENGE, after, now).unwrap()
}

fn envelopes(relay: &Relay, mailboxes: &[u8], after: u64, now: u64) -> Vec<Vec<u8>> {
    fetch(relay, mailboxes, after, now)
        .0
        .into_iter()
        .map(|item| item.envelope)
        .collect()
}

fn ack(relay: &Relay, n: u8, envelopes: &[&[u8]]) -> usize {
    let hashes: Vec<[u8; 32]> = envelopes.iter().map(|e| envelope_hash(e)).collect();
    relay.ack(&proof(relay, n), &CHALLENGE, &hashes).unwrap()
}

fn assert_usage_is_true(relay: &Relay) {
    assert_eq!(relay.usage(), relay.usage_from_disk().unwrap());
}

#[test]
fn an_envelope_is_held_until_read_and_only_its_owner_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(&dir, config());
    let hello = env(b'h', 40);
    assert_eq!(post(&relay, 1, &hello, NOW), PostResult::Stored);
    assert_eq!(post(&relay, 2, &env(b'o', 40), NOW), PostResult::Stored);

    let (items, more) = fetch(&relay, &[1], 0, NOW);
    assert!(!more);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].envelope, hello);
    assert_eq!(items[0].relay_id, relay.relay_id_for(&public(1)));
    assert_eq!(items[0].received_at, NOW);

    // Read and acknowledged by its owner: gone, and its room free again.
    assert_eq!(ack(&relay, 1, &[&hello]), 1);
    assert!(envelopes(&relay, &[1], 0, NOW).is_empty());
    assert_eq!(relay.usage(), Usage { rows: 2, bytes: 40 });
    assert_usage_is_true(&relay);
    // A second acknowledgement does nothing.
    assert_eq!(ack(&relay, 1, &[&hello]), 0);
    // The other mailbox is untouched.
    assert_eq!(envelopes(&relay, &[2], 0, NOW), vec![env(b'o', 40)]);
}

#[test]
fn a_proof_works_only_for_its_mailbox_relay_and_connection() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(&dir, config());
    let other = Relay::open(&dir.path().join("other.db"), config(), NOW).unwrap();
    let envelope = env(1, 40);
    assert_eq!(post(&relay, 1, &envelope, NOW), PostResult::Stored);
    let read = |proof: MailboxProof| {
        let found = relay.fetch(&[proof], &CHALLENGE, 0, NOW).unwrap().0.len();
        let deleted = relay
            .ack(&proof, &CHALLENGE, &[envelope_hash(&envelope)])
            .unwrap();
        (found, deleted)
    };
    let good = proof(&relay, 1);
    // Signed for another connection, or another relay: refused.
    assert_eq!(read(proof_on(&relay, &[7; 32], 1)), (0, 0));
    assert_eq!(read(proof_on(&other, &CHALLENGE, 1)), (0, 0));
    // A signature that doesn't fit, or another key's signature.
    let mut bad = good;
    bad.signature[0] ^= 1;
    assert_eq!(read(bad), (0, 0));
    let mut swapped = proof(&relay, 2);
    swapped.public = good.public;
    assert_eq!(read(swapped), (0, 0));
    // What a sender knows (the address) or the relay shows (the ID) is not
    // a key at all.
    for not_a_key in [
        mailbox_address(&public(1)),
        relay.relay_id_for(&public(1)),
        [0xFF; 32],
    ] {
        let mut forged = good;
        forged.public = not_a_key;
        assert_eq!(read(forged), (0, 0));
    }
    // A bad proof among good ones only leaves its own mailbox out.
    assert_eq!(post(&relay, 2, &envelope, NOW), PostResult::Stored);
    let (items, _) = relay
        .fetch(&[bad, proof(&relay, 2)], &CHALLENGE, 0, NOW)
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].relay_id, relay.relay_id_for(&public(2)));
    // The real proof still reads and deletes.
    assert_eq!(read(good), (1, 1));
}

#[test]
fn each_relay_files_a_mailbox_under_its_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let a = Relay::open(&dir.path().join("a.db"), config(), NOW).unwrap();
    let b = Relay::open(&dir.path().join("b.db"), config(), NOW).unwrap();
    assert_ne!(a.terms(CHALLENGE).salt, b.terms(CHALLENGE).salt);
    let (id_a, id_b) = (a.relay_id_for(&public(1)), b.relay_id_for(&public(1)));
    assert_ne!(id_a, id_b);
    // What relay A sees (its ID and a stamped post) is of no use on B: an
    // envelope posted to B under A's ID is not in the mailbox there.
    let envelope = env(1, 40);
    let nonce = stamp::make(&id_a, &envelope, BITS).unwrap();
    assert_eq!(
        a.post(ip(1), &id_a, &envelope, nonce, NOW),
        PostResult::Stored
    );
    assert_eq!(
        b.post(ip(1), &id_a, &envelope, nonce, NOW),
        PostResult::Stored
    );
    assert!(envelopes(&b, &[1], 0, NOW).is_empty());
    assert_eq!(envelopes(&a, &[1], 0, NOW), vec![envelope]);
    // The salt stays with the store; the challenge is the connection's.
    let salt = a.terms(CHALLENGE).salt;
    drop(a);
    let a = Relay::open(&dir.path().join("a.db"), config(), NOW).unwrap();
    assert_eq!(a.terms([1; 32]).salt, salt);
    assert_eq!(a.terms([1; 32]).challenge, [1; 32]);
    assert_ne!(new_challenge().unwrap(), new_challenge().unwrap());
}

#[test]
fn a_copy_is_held_once_and_never_delivered_again_after_reading() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            retention_secs: 1_000,
            ..config()
        },
    );
    let once = env(b'1', 40);
    assert_eq!(post(&relay, 1, &once, NOW), PostResult::Stored);
    assert_eq!(post(&relay, 1, &once, NOW), PostResult::AlreadyHeld);
    assert_eq!(envelopes(&relay, &[1], 0, NOW).len(), 1);
    ack(&relay, 1, &[&once]);
    // Posted again after it was read (a replay, or a sender retrying): the
    // relay remembers it and doesn't deliver it twice.
    assert_eq!(post(&relay, 1, &once, NOW), PostResult::AlreadyHeld);
    assert!(envelopes(&relay, &[1], 0, NOW).is_empty());
    // The same envelope for another mailbox is another post.
    assert_eq!(post(&relay, 2, &once, NOW), PostResult::Stored);

    // An unread copy that expired is no longer served; posted again before
    // it is cleared, it is stored afresh rather than "already held".
    let other = env(b'2', 40);
    assert_eq!(post(&relay, 1, &other, NOW + 10), PostResult::Stored);
    assert_eq!(post(&relay, 1, &other, NOW + 1_010), PostResult::Stored);
    assert_eq!(envelopes(&relay, &[1], 0, NOW + 1_010), vec![other]);
    assert_usage_is_true(&relay);
}

#[test]
fn posts_need_a_stamp_and_a_size_within_the_terms() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            stamp_bits: 12,
            ..config()
        },
    );
    let terms = relay.terms(CHALLENGE);
    assert_eq!(terms.stamp_bits, 12);
    assert_eq!(terms.max_envelope as usize, MAX_RELAY_ENVELOPE);
    assert_eq!(terms.retention_secs, 30 * DAY);

    let id = relay.relay_id_for(&public(1));
    let envelope = env(1, 40);
    // A nonce that fails 12 bits (found, so the test is deterministic).
    let bad = (0u64..)
        .find(|n| !stamp::check(&id, &envelope, *n, 12))
        .unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &envelope, bad, NOW),
        PostResult::BadStamp
    );
    assert_eq!(post(&relay, 1, &envelope, NOW), PostResult::Stored);

    for (len, result) in [
        (MIN_RELAY_ENVELOPE - 1, PostResult::BadSize),
        (MIN_RELAY_ENVELOPE, PostResult::Stored),
        (MAX_RELAY_ENVELOPE, PostResult::Stored),
        (MAX_RELAY_ENVELOPE + 1, PostResult::BadSize),
    ] {
        let envelope = vec![len as u8; len];
        let nonce = if result == PostResult::Stored {
            stamp::make(&id, &envelope, 12).unwrap()
        } else {
            0
        };
        assert_eq!(relay.post(ip(1), &id, &envelope, nonce, NOW), result);
    }
    assert_eq!(relay.post(ip(1), &id, &[], 0, NOW), PostResult::BadSize);
    assert_usage_is_true(&relay);
}

#[test]
fn the_stamp_rises_as_the_store_fills() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            max_bytes: 400,
            mailbox_bytes: 400,
            ..config()
        },
    );
    let bits = |relay: &Relay| u32::from(relay.terms(CHALLENGE).stamp_bits);
    assert_eq!(bits(&relay), BITS);
    assert_eq!(post(&relay, 1, &env(1, 199), NOW), PostResult::Stored);
    assert_eq!(bits(&relay), BITS);
    assert_eq!(post(&relay, 1, &env(2, 32), NOW), PostResult::Stored);
    assert_eq!(bits(&relay), BITS + 2);
    // A stamp made for the old terms is refused; one for the new is taken.
    let id = relay.relay_id_for(&public(1));
    let envelope = env(3, 100);
    let old = (0u64..)
        .find(|n| {
            stamp::check(&id, &envelope, *n, BITS) && !stamp::check(&id, &envelope, *n, BITS + 2)
        })
        .unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &envelope, old, NOW),
        PostResult::BadStamp
    );
    assert_eq!(post(&relay, 1, &envelope, NOW), PostResult::Stored);
    assert_eq!(bits(&relay), BITS + 4);
    // Never above 24.
    let near_dir = tempfile::tempdir().unwrap();
    let near_max = open(
        &near_dir,
        RelayConfig {
            stamp_bits: 21,
            max_bytes: 64,
            ..config()
        },
    );
    let id = near_max.relay_id_for(&public(1));
    let envelope = env(1, 48);
    let nonce = stamp::make(&id, &envelope, 21).unwrap();
    assert_eq!(
        near_max.post(ip(1), &id, &envelope, nonce, NOW),
        PostResult::Stored
    );
    assert_eq!(bits(&near_max), stamp::MAX_BITS);
}

#[test]
fn a_full_mailbox_refuses_new_envelopes_and_keeps_what_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            mailbox_items: 3,
            mailbox_bytes: 200,
            ..config()
        },
    );
    for n in 0..3u8 {
        assert_eq!(post(&relay, 1, &env(n, 40), NOW), PostResult::Stored);
    }
    assert_eq!(post(&relay, 1, &env(9, 40), NOW), PostResult::MailboxFull);
    // Nothing held was pushed out.
    assert_eq!(envelopes(&relay, &[1], 0, NOW).len(), 3);
    // Another mailbox is unaffected.
    assert_eq!(post(&relay, 2, &env(9, 40), NOW), PostResult::Stored);
    // Reading frees room.
    ack(&relay, 1, &[&env(0, 40)]);
    assert_eq!(post(&relay, 1, &env(9, 40), NOW), PostResult::Stored);

    // By bytes: 200 at most.
    assert_eq!(post(&relay, 3, &env(1, 120), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 3, &env(2, 81), NOW), PostResult::MailboxFull);
    assert_eq!(post(&relay, 3, &env(2, 80), NOW), PostResult::Stored);
    assert_usage_is_true(&relay);
}

#[test]
fn a_full_store_refuses_new_envelopes_until_some_expire() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            max_bytes: 200,
            max_rows: 4,
            retention_secs: 1_000,
            ..config()
        },
    );
    assert_eq!(post(&relay, 1, &env(1, 120), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 2, &env(2, 81), NOW), PostResult::RelayFull);
    assert_eq!(post(&relay, 2, &env(2, 40), NOW), PostResult::Stored);
    // Read envelopes still count as records (their hashes are kept).
    ack(&relay, 1, &[&env(1, 120)]);
    assert_eq!(post(&relay, 3, &env(3, 32), NOW + 1), PostResult::Stored);
    assert_eq!(post(&relay, 4, &env(4, 32), NOW + 2), PostResult::Stored);
    assert_eq!(post(&relay, 5, &env(5, 32), NOW + 3), PostResult::RelayFull);
    assert_eq!(
        relay.usage(),
        Usage {
            rows: 4,
            bytes: 104
        }
    );
    assert_usage_is_true(&relay);

    // Expired: no longer served, even before they are cleared...
    assert!(envelopes(&relay, &[2], 0, NOW + 1_000).is_empty());
    assert_eq!(envelopes(&relay, &[3], 0, NOW + 1_000), vec![env(3, 32)]);
    // ...and cleared by the node's timer, which frees their room.
    assert!(!relay.maintain(NOW + 1_000).unwrap());
    assert_eq!(relay.usage(), Usage { rows: 2, bytes: 64 });
    assert_eq!(
        post(&relay, 5, &env(5, 32), NOW + 1_000),
        PostResult::Stored
    );
    assert_usage_is_true(&relay);
    // An expired hash is forgotten: the envelope can be posted again (once
    // there is room for it).
    assert_eq!(
        post(&relay, 1, &env(1, 120), NOW + 1_000),
        PostResult::RelayFull
    );
    ack(&relay, 3, &[&env(3, 32)]);
    assert_eq!(
        post(&relay, 1, &env(1, 120), NOW + 1_000),
        PostResult::Stored
    );
}

#[test]
fn clearing_goes_in_small_batches() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            retention_secs: 10,
            ..config()
        },
    );
    // Expired records, written directly: many small ones, then some large.
    let small = PRUNE_BATCH_ROWS as u64 * PRUNE_BATCHES_PER_RUN as u64 + 5;
    {
        let mut inner = relay.lock();
        let tx = inner.db.transaction().unwrap();
        for n in 0..small {
            tx.execute(
                "INSERT INTO items (relay_id, hash, envelope, size, received, expires)
                 VALUES (?1, ?2, x'00', 1, ?3, ?4)",
                params![[1u8; 32], n.to_le_bytes(), int(NOW), int(NOW + 10)],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        inner.usage = inner.usage_from_disk().unwrap();
    }
    // One run clears at most its batches (or a second's worth) and leaves
    // the rest for the next; runs go on until all is clear.
    assert!(relay.maintain(NOW + 10).unwrap());
    let left = relay.usage().rows;
    assert!(left >= 5 && left < small, "{left}");
    let mut runs = 1;
    while relay.maintain(NOW + 10).unwrap() {
        runs += 1;
        assert!(runs < 1_000);
    }
    assert_eq!(relay.usage(), Usage::default());

    // A batch also stops at its byte budget.
    {
        let mut inner = relay.lock();
        let envelope = vec![0u8; 1024 * 1024];
        for n in 0..9u64 {
            inner
                .db
                .execute(
                    "INSERT INTO items (relay_id, hash, envelope, size, received, expires)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        [2u8; 32],
                        n.to_le_bytes(),
                        envelope,
                        int(envelope.len() as u64),
                        int(NOW),
                        int(NOW + 10)
                    ],
                )
                .unwrap();
        }
        inner.usage = inner.usage_from_disk().unwrap();
        assert!(inner.prune(NOW + 10, None).unwrap());
        assert_eq!(inner.usage.rows, 1);
        assert!(!inner.prune(NOW + 10, None).unwrap());
    }
    assert_usage_is_true(&relay);
}

#[test]
fn posts_are_rate_limited_per_address_and_per_block() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            posts_per_minute: 2,
            ..config()
        },
    );
    let post_env = |from, n: u8, now| post_from(&relay, from, 1, &env(n, 32), now);
    // Posts without a valid stamp don't count: the limits can't be filled
    // for free.
    let id = relay.relay_id_for(&public(1));
    let unstamped = env(0, 32);
    let bad = (0u64..)
        .find(|n| !stamp::check(&id, &unstamped, *n, BITS))
        .unwrap();
    for _ in 0..10 {
        assert_eq!(
            relay.post(ip(1), &id, &unstamped, bad, NOW),
            PostResult::BadStamp
        );
    }
    assert_eq!(post_env(ip(1), 1, NOW), PostResult::Stored);
    assert_eq!(post_env(ip(1), 2, NOW), PostResult::Stored);
    assert_eq!(post_env(ip(1), 3, NOW + 59), PostResult::RateLimited);
    // Another address has its own count.
    assert_eq!(post_env(ip(2), 3, NOW), PostResult::Stored);
    // The same IPv4 address written as IPv6 counts as itself.
    let mapped = IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped());
    assert_eq!(post_env(mapped, 4, NOW), PostResult::RateLimited);
    // IPv6 addresses count by their /64.
    let v6 = |net: u16, last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, net, 0, 0, 0, last));
    assert_eq!(post_env(v6(0, 1), 5, NOW), PostResult::Stored);
    assert_eq!(post_env(v6(0, 2), 6, NOW), PostResult::Stored);
    assert_eq!(post_env(v6(0, 3), 7, NOW), PostResult::RateLimited);
    // A new minute, a new count.
    assert_eq!(post_env(ip(1), 8, NOW + 60), PostResult::Stored);

    // A whole /48 may post 16 times one address's limit, however many /64s
    // it spreads over.
    let mut rate = Rate::new();
    let mut allowed = 0;
    for net in 0..1_000u16 {
        allowed += usize::from(rate.allow(v6(net, 1), NOW, 2));
    }
    assert_eq!(allowed, 2 * BLOCK_RATE_FACTOR as usize);

    // A whole /32 may post 4 times one /48's limit, however many /48s it
    // spreads over (ADR 0086); another /32 has its own count.
    let in_32 =
        |site: u16, net: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, site, net, 0, 0, 0, 1));
    let mut rate = Rate::new();
    let mut allowed = 0;
    for site in 0..200u16 {
        for net in 0..40u16 {
            allowed += usize::from(rate.allow(in_32(site, net), NOW, 2));
        }
    }
    assert_eq!(allowed, 2 * (BLOCK_RATE_FACTOR * WIDE_RATE_FACTOR) as usize);
    let elsewhere = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb9, 0, 0, 0, 0, 0, 1));
    assert!(rate.allow(elsewhere, NOW, 2));
    // IPv4 has no wider count: a /16 is already a provider's block, so a
    // neighbouring /16 posts its own full share.
    let mut rate = Rate::new();
    let mut allowed = 0;
    for b in 0..8u8 {
        for c in 0..40u8 {
            allowed += usize::from(rate.allow(IpAddr::V4(Ipv4Addr::new(10, b, c, 1)), NOW, 2));
        }
    }
    assert_eq!(allowed, 8 * 2 * BLOCK_RATE_FACTOR as usize);
}

#[test]
fn filling_the_counts_takes_far_more_than_their_size() {
    let mut rate = Rate::new();
    // A hundred thousand addresses in as many /16s, one post each: far more
    // addresses than the sketches have counters (a table of addresses that
    // size would have been full 25 times over).
    for n in 0..100_000u32 {
        let from = IpAddr::V4(Ipv4Addr::from(n.wrapping_mul(65_537)));
        rate.allow(from, NOW, 120);
    }
    // Someone new still gets in: a counter they share with others can only
    // overstate them, and they are read by the least of four.
    let newcomers = (0..50u8)
        .filter(|n| rate.allow(IpAddr::V4(Ipv4Addr::new(203, 0, 113, *n)), NOW, 120))
        .count();
    assert!(newcomers >= 45, "{newcomers} of 50 got in");
}

#[test]
fn fetches_come_in_order_of_arrival_and_page_without_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            posts_per_minute: 1_000,
            ..config()
        },
    );
    let mailboxes: Vec<u8> = (0..MAX_FETCH_MAILBOXES as u8).collect();
    // 30 envelopes of 20 KiB spread over several mailboxes, and small ones
    // in others: more than one reply holds.
    let mut posted = Vec::new();
    for n in 0..60u8 {
        let envelope = env(n, if n % 2 == 0 { 20 * 1024 } else { 40 });
        assert_eq!(post(&relay, n % 7 * 9, &envelope, NOW), PostResult::Stored);
        posted.push(envelope);
    }
    let mut asked = mailboxes.clone();
    asked[63] = 0;
    let mut got = Vec::new();
    let mut after = 0;
    let mut pages = 0;
    loop {
        let (items, more) = fetch(&relay, &asked, after, NOW);
        let bytes: usize = items.iter().map(|i| i.envelope.len()).sum();
        assert!(bytes <= MAX_ITEMS_BYTES);
        assert!(items.windows(2).all(|w| w[0].seq < w[1].seq));
        pages += 1;
        if let Some(last) = items.last() {
            after = last.seq;
        }
        got.extend(items.into_iter().map(|i| i.envelope));
        if !more {
            break;
        }
    }
    assert!(pages >= 2);
    assert_eq!(got, posted);
    // Nothing after the last one.
    assert!(fetch(&relay, &mailboxes, after, NOW).0.is_empty());
    // An empty fetch is an empty answer.
    assert_eq!(
        relay.fetch(&[], &CHALLENGE, 0, NOW).unwrap(),
        (vec![], false)
    );
}

#[test]
fn the_store_survives_reopening_and_has_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.db");
    let (kept, read) = (env(b'k', 32), env(b'r', 32));
    {
        let relay = Relay::open(&path, config(), NOW).unwrap();
        assert_eq!(post(&relay, 1, &kept, NOW), PostResult::Stored);
        assert_eq!(post(&relay, 1, &read, NOW), PostResult::Stored);
        ack(&relay, 1, &[&read]);
        // A second node on the same store is refused.
        assert!(matches!(
            Relay::open(&path, config(), NOW),
            Err(RelayError::InUse)
        ));
    }
    let relay = Relay::open(&path, config(), NOW + 1).unwrap();
    assert_eq!(relay.usage(), Usage { rows: 2, bytes: 32 });
    assert_eq!(envelopes(&relay, &[1], 0, NOW + 1), vec![kept]);
    assert_eq!(post(&relay, 1, &read, NOW + 1), PostResult::AlreadyHeld);
    // A new envelope gets a later number than any before it.
    assert_eq!(post(&relay, 1, &env(b'n', 32), NOW + 1), PostResult::Stored);
    let (items, _) = fetch(&relay, &[1], 0, NOW + 1);
    assert!(items[1].seq > items[0].seq);
    drop(relay);

    // Expired while the node was down: cleared on opening.
    let relay = Relay::open(&path, config(), NOW + 31 * DAY).unwrap();
    assert_eq!(relay.usage(), Usage::default());
    assert_usage_is_true(&relay);
}

#[test]
fn a_store_from_another_layout_or_bad_settings_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.db");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version = 7;").unwrap();
    }
    assert!(matches!(
        Relay::open(&path, config(), NOW),
        Err(RelayError::Version(7))
    ));
    let other = dir.path().join("other.db");
    for bad in [
        RelayConfig {
            stamp_bits: stamp::MAX_BITS + 1,
            ..config()
        },
        RelayConfig {
            retention_secs: 0,
            ..config()
        },
        RelayConfig {
            retention_secs: 366 * DAY,
            ..config()
        },
        RelayConfig {
            mailbox_items: 0,
            ..config()
        },
        RelayConfig {
            posts_per_minute: 0,
            ..config()
        },
        RelayConfig {
            unfetched_mailbox_bytes: 0,
            ..config()
        },
        RelayConfig {
            surge_floor: 0,
            ..config()
        },
    ] {
        assert!(matches!(
            Relay::open(&other, bad, NOW),
            Err(RelayError::Config(_))
        ));
    }
    // Refused settings created nothing.
    assert!(!other.exists());
}

/// A first message's envelope (chat envelope version 1, kind 0: an Olm
/// pre-key message) of `len` bytes, marked by `tag`.
fn first_env(tag: u8, len: usize) -> Vec<u8> {
    let mut envelope = env(tag, len);
    envelope[0] = 1;
    envelope[1] = 0;
    envelope
}

#[test]
fn an_id_nobody_fetched_lately_holds_only_the_smaller_quota() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.db");
    // 7,200 s: longer than the hour a fetch mark lasts before it is
    // written again.
    let config = RelayConfig {
        mailbox_bytes: 400,
        unfetched_mailbox_bytes: 100,
        fetched_within_secs: 7_200,
        ..config()
    };
    let relay = Relay::open(&path, config.clone(), NOW).unwrap();
    // Never fetched (a made-up ID, or a mailbox whose owner has gone): 100
    // bytes, then "mailbox full".
    assert_eq!(post(&relay, 1, &env(1, 50), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 1, &env(2, 50), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 1, &env(3, 32), NOW), PostResult::MailboxFull);
    // Its owner fetches it: the full quota.
    assert_eq!(fetch(&relay, &[1], 0, NOW).0.len(), 2);
    assert_eq!(post(&relay, 1, &env(3, 200), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 1, &env(4, 100), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 1, &env(5, 32), NOW), PostResult::MailboxFull);
    // Another ID is still held to the smaller quota.
    assert_eq!(post(&relay, 2, &env(1, 101), NOW), PostResult::MailboxFull);
    assert_eq!(post(&relay, 2, &env(1, 100), NOW), PostResult::Stored);
    // The mark survives reopening.
    drop(relay);
    let relay = Relay::open(&path, config, NOW + 7_199).unwrap();
    ack(&relay, 1, &[&env(4, 100)]);
    assert_eq!(
        post(&relay, 1, &env(6, 100), NOW + 7_199),
        PostResult::Stored
    );
    // Not fetched within the window (the fetch mark is from NOW): back to
    // the smaller quota, and what it holds is kept.
    ack(&relay, 1, &[&env(6, 100)]);
    assert_eq!(
        post(&relay, 1, &env(7, 32), NOW + 7_201),
        PostResult::MailboxFull
    );
    assert_eq!(envelopes(&relay, &[1], 0, NOW + 7_201).len(), 3);
    // Fetched again (the fetch above marked it anew): the full quota.
    assert_eq!(
        post(&relay, 1, &env(7, 32), NOW + 7_201),
        PostResult::Stored
    );
    // Marks too old to count are cleared by the timer.
    let marks = |relay: &Relay| -> i64 {
        relay
            .lock()
            .db
            .query_row("SELECT COUNT(*) FROM fetched", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(marks(&relay), 1);
    relay.maintain(NOW + 7_201 + 7_200).unwrap();
    assert_eq!(marks(&relay), 0);
    assert_usage_is_true(&relay);
}

#[test]
fn fetch_marks_go_only_to_ids_holding_envelopes_are_capped_and_never_fail_a_read() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            max_rows: 2,
            retention_secs: 100,
            ..config()
        },
    );
    let marks = |relay: &Relay| -> Vec<[u8; 32]> {
        let inner = relay.lock();
        let mut stmt = inner
            .db
            .prepare("SELECT relay_id FROM fetched ORDER BY at")
            .unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, Vec<u8>>(0))
            .unwrap()
            .map(|r| <[u8; 32]>::try_from(r.unwrap().as_slice()).unwrap())
            .collect();
        rows
    };
    // Made-up IDs nobody posted to, fetched with keys made for them: no
    // mark, however many.
    for n in 10..60u8 {
        fetch(&relay, &[n], 0, NOW);
    }
    assert!(marks(&relay).is_empty());
    // IDs holding envelopes are marked when fetched.
    assert_eq!(post(&relay, 1, &env(1, 40), NOW), PostResult::Stored);
    assert_eq!(post(&relay, 2, &env(2, 40), NOW), PostResult::Stored);
    fetch(&relay, &[1], 0, NOW);
    fetch(&relay, &[2], 0, NOW + 1);
    let id = |n: u8| relay.relay_id_for(&public(n));
    assert_eq!(marks(&relay), vec![id(1), id(2)]);
    // At most `max_rows` marks: a new one pushes out the oldest.
    relay.maintain(NOW + 200).unwrap();
    assert_eq!(post(&relay, 3, &env(3, 40), NOW + 200), PostResult::Stored);
    fetch(&relay, &[3], 0, NOW + 200);
    assert_eq!(marks(&relay), vec![id(2), id(3)]);
    // A mark that can't be written doesn't stop the owner reading.
    relay.lock().db.execute_batch("DROP TABLE fetched").unwrap();
    assert_eq!(envelopes(&relay, &[3], 0, NOW + 201), vec![env(3, 40)]);
}

#[test]
fn the_stamp_rises_with_the_post_rate_at_most_four_bits() {
    // The count alone: one bit per doubling of the last 10 minutes over the
    // day's average for 10 minutes (never below the floor), at most 4.
    let mut surge = Surge::new(NOW);
    assert_eq!(surge.bits(10), 0);
    let mut seen = Vec::new();
    for _ in 0..400 {
        surge.add();
        seen.push(surge.bits(10));
    }
    // 20 posts (twice the floor) add a bit, 40 two, 80 three, 160 four,
    // and no number adds a fifth.
    assert_eq!(seen[18], 0);
    assert_eq!(seen[19], 1);
    assert_eq!(seen[39], 2);
    assert_eq!(seen[79], 3);
    assert_eq!(seen[159], 4);
    assert_eq!(seen[399], 4);
    // Ten minutes later the burst is no longer recent.
    surge.advance(NOW + 10 * 60);
    assert_eq!(surge.bits(10), 0);
    // A busy day: 100 posts a minute for a day makes 1,000 per 10 minutes
    // usual, so the same rate adds nothing, and only a doubling adds a bit.
    let mut busy = Surge::new(NOW);
    for minute in 0..SURGE_MINUTES as u64 {
        busy.advance(NOW + minute * 60);
        for _ in 0..100 {
            busy.add();
        }
    }
    assert_eq!(busy.bits(10), 0);
    // (The day's count grows with them, so a little over double.)
    for _ in 0..1_100 {
        busy.add();
    }
    assert_eq!(busy.bits(10), 1);
    // A day later, a clock gone back, or a gap of days: all handled.
    busy.advance(NOW - 60);
    assert_eq!(busy.bits(10), 1);
    busy.advance(NOW + 10 * DAY);
    assert_eq!((busy.bits(10), busy.day), (0, 0));

    // Through the relay: the terms follow, and a stamp made for the old
    // terms is refused.
    let dir = tempfile::tempdir().unwrap();
    let relay = open(
        &dir,
        RelayConfig {
            surge_floor: 4,
            posts_per_minute: 10_000,
            ..config()
        },
    );
    let bits = |relay: &Relay| u32::from(relay.terms(CHALLENGE).stamp_bits);
    for n in 0..7u8 {
        assert_eq!(post(&relay, 1, &env(n, 32), NOW), PostResult::Stored);
    }
    assert_eq!(bits(&relay), BITS);
    assert_eq!(post(&relay, 1, &env(7, 32), NOW), PostResult::Stored);
    assert_eq!(bits(&relay), BITS + 1);
    let id = relay.relay_id_for(&public(1));
    let envelope = env(8, 32);
    let old = (0u64..)
        .find(|n| {
            stamp::check(&id, &envelope, *n, BITS) && !stamp::check(&id, &envelope, *n, BITS + 1)
        })
        .unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &envelope, old, NOW),
        PostResult::BadStamp
    );
    for n in 8..200u8 {
        assert_eq!(post(&relay, 2, &env(n, 32), NOW), PostResult::Stored);
    }
    assert_eq!(bits(&relay), BITS + MAX_SURGE_BITS);
    // The node's timer moves the count on with the clock: ten quiet
    // minutes later the terms are back to normal.
    relay.maintain(NOW + 10 * 60).unwrap();
    assert_eq!(bits(&relay), BITS);
    // Never above 24, with the fill and the rate together.
    let near_dir = tempfile::tempdir().unwrap();
    let near_max = open(
        &near_dir,
        RelayConfig {
            stamp_bits: 22,
            surge_floor: 1,
            ..config()
        },
    );
    let mut surge = Surge::new(NOW);
    for _ in 0..100 {
        surge.add();
    }
    assert_eq!(
        near_max.stamp_bits(Usage::default(), surge.bits(1)),
        stamp::MAX_BITS
    );
}

#[test]
fn first_messages_need_two_more_bits() {
    let dir = tempfile::tempdir().unwrap();
    let relay = open(&dir, config());
    let id = relay.relay_id_for(&public(1));
    let first = first_env(1, 64);
    // The relay's terms alone aren't enough for a first message...
    let short = (0u64..)
        .find(|n| stamp::check(&id, &first, *n, BITS) && !stamp::check(&id, &first, *n, BITS + 2))
        .unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &first, short, NOW),
        PostResult::BadStamp
    );
    // ...two bits more are.
    let nonce = stamp::make(&id, &first, BITS + 2).unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &first, nonce, NOW),
        PostResult::Stored
    );
    // A normal message pays the terms as they are.
    let normal = env(1, 64);
    let nonce = (0u64..)
        .find(|n| stamp::check(&id, &normal, *n, BITS) && !stamp::check(&id, &normal, *n, BITS + 1))
        .unwrap();
    assert_eq!(
        relay.post(ip(1), &id, &normal, nonce, NOW),
        PostResult::Stored
    );
}

#[test]
fn a_store_of_the_first_layout_gains_the_fetch_marks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.db");
    let kept = env(b'k', 40);
    {
        let relay = Relay::open(&path, config(), NOW).unwrap();
        assert_eq!(post(&relay, 1, &kept, NOW), PostResult::Stored);
    }
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE fetched; PRAGMA user_version = 1;")
            .unwrap();
    }
    let relay = Relay::open(&path, config(), NOW).unwrap();
    assert_eq!(envelopes(&relay, &[1], 0, NOW), vec![kept]);
    let version: i64 = relay
        .lock()
        .db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

#[derive(Clone, Debug)]
enum Op {
    Post { mailbox: u8, size: u16, tag: u8 },
    Fetch { mailboxes: Vec<u8>, after: u8 },
    FetchAll { mailboxes: Vec<u8> },
    Ack { mailbox: u8, tags: Vec<(u16, u8)> },
    Wait(u16),
    Maintain,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0u8..4, 0u16..3_000, any::<u8>())
            .prop_map(|(mailbox, size, tag)| Op::Post { mailbox, size, tag }),
        1 => (proptest::collection::vec(0u8..5, 0..4), any::<u8>())
            .prop_map(|(mailboxes, after)| Op::Fetch { mailboxes, after }),
        1 => proptest::collection::vec(0u8..5, 0..5).prop_map(|mailboxes| Op::FetchAll { mailboxes }),
        1 => (
            0u8..4,
            proptest::collection::vec((0u16..3_000, any::<u8>()), 0..4)
        )
            .prop_map(|(mailbox, tags)| Op::Ack { mailbox, tags }),
        1 => (0u16..2_000).prop_map(Op::Wait),
        1 => Just(Op::Maintain),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever sequence of posts, fetches, acknowledgements, clearing and
    /// waiting: the caps hold, the counts match the disk, a fetch returns
    /// only what was posted to the mailboxes asked for, unread and
    /// unexpired, in order; paging to the end returns exactly that, all of
    /// it; and a read envelope never comes back.
    #[test]
    fn any_sequence_keeps_the_store_within_its_limits(ops in proptest::collection::vec(op(), 1..40)) {
        let dir = tempfile::tempdir().unwrap();
        let config = RelayConfig {
            mailbox_items: 5,
            mailbox_bytes: 8_000,
            max_bytes: 12_000,
            max_rows: 12,
            retention_secs: 3_000,
            posts_per_minute: 30,
            ..config()
        };
        let relay = open(&dir, config.clone());
        let mut now = NOW;
        // Unread envelopes held, by (mailbox, envelope), with when stored.
        let mut live: BTreeMap<(u8, Vec<u8>), u64> = BTreeMap::new();
        let envelope = |size: u16, tag: u8| env(tag, usize::from(size));
        let owner = |relay: &Relay, id: [u8; 32], asked: &[u8]| {
            asked.iter().copied().find(|n| relay.relay_id_for(&public(*n)) == id)
        };
        for op in ops {
            match op {
                Op::Post { mailbox, size, tag } => {
                    let envelope = envelope(size, tag);
                    if post(&relay, mailbox, &envelope, now) == PostResult::Stored {
                        live.insert((mailbox, envelope), now);
                    }
                }
                Op::Fetch { mailboxes, after } => {
                    let (items, _) = fetch(&relay, &mailboxes, u64::from(after), now);
                    prop_assert!(items.windows(2).all(|w| w[0].seq < w[1].seq));
                    for item in items {
                        prop_assert!(item.seq > u64::from(after));
                        let mailbox = owner(&relay, item.relay_id, &mailboxes);
                        prop_assert!(mailbox.is_some(), "an envelope for a mailbox not asked for");
                        let at = live.get(&(mailbox.unwrap(), item.envelope)).copied();
                        prop_assert!(at.is_some(), "an envelope not held unread");
                        prop_assert!(at.unwrap() + config.retention_secs > now, "expired");
                    }
                }
                Op::FetchAll { mailboxes } => {
                    let mut got = BTreeSet::new();
                    let mut after = 0;
                    loop {
                        let (items, more) = fetch(&relay, &mailboxes, after, now);
                        for item in items {
                            after = item.seq;
                            let mailbox = owner(&relay, item.relay_id, &mailboxes).unwrap();
                            prop_assert!(got.insert((mailbox, item.envelope)), "served twice");
                        }
                        if !more {
                            break;
                        }
                    }
                    let expected: BTreeSet<(u8, Vec<u8>)> = live
                        .iter()
                        .filter(|((mailbox, _), at)| {
                            mailboxes.contains(mailbox) && **at + config.retention_secs > now
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    prop_assert_eq!(got, expected);
                }
                Op::Ack { mailbox, tags } => {
                    let read: Vec<Vec<u8>> =
                        tags.iter().map(|(size, tag)| envelope(*size, *tag)).collect();
                    let refs: Vec<&[u8]> = read.iter().map(Vec::as_slice).collect();
                    ack(&relay, mailbox, &refs);
                    for envelope in read {
                        live.remove(&(mailbox, envelope));
                    }
                }
                Op::Wait(secs) => now += u64::from(secs),
                Op::Maintain => {
                    relay.maintain(now).unwrap();
                }
            }
            let usage = relay.usage();
            prop_assert_eq!(usage, relay.usage_from_disk().unwrap());
            prop_assert!(usage.rows <= config.max_rows);
            prop_assert!(usage.bytes <= config.max_bytes);
        }
    }
}

// ---- Official rooms (keystead_wire::room) ----

mod rooms {
    use keystead_common::{Encode, Hash256};
    use keystead_wire::room::{
        room_reader, room_relay_id, room_stamp_bits, Body, Draft, Network, Room,
        REGTEST_TEAM_TEST_PHRASE, TEAM_ROOM_RETENTION_SECS,
    };

    use super::*;

    fn room_config() -> RelayConfig {
        RelayConfig {
            rooms: Some(Network::Regtest),
            posts_per_minute: 100_000,
            room_posts_per_minute: 100_000,
            ..config()
        }
    }

    fn team() -> SigningKey {
        SigningKey::from_bytes(&Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0)
    }

    fn says(room: Room, text: &str, time: u64, by: &SigningKey) -> Vec<u8> {
        Draft {
            network: Network::Regtest,
            room,
            time,
            body: Body::Post { text: text.into() },
        }
        .sign(by)
        .to_bytes()
    }

    fn post_room(relay: &Relay, room: Room, message: &[u8], now: u64) -> PostResult {
        let id = room_relay_id(Network::Regtest, room);
        let bits = room_stamp_bits(u32::from(relay.terms([0; 32]).stamp_bits));
        let nonce = stamp::make(&id, message, bits).unwrap();
        relay.post(ip(1), &id, message, nonce, now)
    }

    fn read(relay: &Relay, room: Room, now: u64) -> Vec<Vec<u8>> {
        relay
            .fetch(&[room_reader(Network::Regtest, room)], &CHALLENGE, 0, now)
            .unwrap()
            .0
            .into_iter()
            .map(|item| item.envelope)
            .collect()
    }

    /// ADR 0101 #2: one address posts at most `room_posts_per_minute` to
    /// the rooms (6 by default), counted apart from its mailbox posts; the
    /// next minute it may post again, and another address isn't held up.
    #[test]
    fn one_address_posts_to_the_rooms_six_times_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(
            &dir,
            RelayConfig {
                room_posts_per_minute: RelayConfig::default().room_posts_per_minute,
                ..room_config()
            },
        );
        assert_eq!(RelayConfig::default().room_posts_per_minute, 6);
        let id = room_relay_id(Network::Regtest, Room::General);
        let bits = room_stamp_bits(u32::from(relay.terms([0; 32]).stamp_bits));
        let post = |from: u8, n: u32, now: u64| {
            let message = says(Room::General, &format!("post {from} {n}"), now, &key(from));
            let nonce = stamp::make(&id, &message, bits).unwrap();
            relay.post(ip(from), &id, &message, nonce, now)
        };
        for n in 0..6 {
            assert_eq!(post(1, n, NOW), PostResult::Stored, "post {n}");
        }
        assert_eq!(post(1, 6, NOW), PostResult::RateLimited);
        assert_eq!(post(2, 0, NOW), PostResult::Stored);
        // Its mailbox posts are counted apart, at the mailboxes' rate.
        let mailbox = [7u8; 32];
        let envelope = vec![1u8; MIN_RELAY_ENVELOPE];
        let bits_now = u32::from(relay.terms([0; 32]).stamp_bits);
        let nonce = stamp::make(&mailbox, &envelope, stamp_bits_for(bits_now, &envelope)).unwrap();
        assert_eq!(
            relay.post(ip(1), &mailbox, &envelope, nonce, NOW),
            PostResult::Stored
        );
        assert_eq!(post(1, 7, NOW + 60), PostResult::Stored);
    }

    /// ADR 0101 #2: a room post needs 4 bits above the relay's terms.
    #[test]
    fn a_room_post_needs_four_bits_above_the_terms() {
        assert_eq!(room_stamp_bits(18), 22);
        assert_eq!(room_stamp_bits(22), stamp::MAX_BITS);
    }

    #[test]
    fn anyone_reads_a_room_and_nobody_deletes_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, room_config());
        let hello = says(Room::General, "hello", NOW, &key(1));
        assert_eq!(
            post_room(&relay, Room::General, &hello, NOW),
            PostResult::Stored
        );
        assert_eq!(
            post_room(&relay, Room::General, &hello, NOW),
            PostResult::AlreadyHeld
        );
        // Read by anyone, on any connection, with no key.
        assert_eq!(read(&relay, Room::General, NOW), vec![hello.clone()]);
        let other = relay
            .fetch(
                &[room_reader(Network::Regtest, Room::General)],
                &[9; 32],
                0,
                NOW,
            )
            .unwrap();
        assert_eq!(other.0.len(), 1);
        // Reading doesn't take it away, and a reader can't delete it.
        assert_eq!(
            relay
                .ack(
                    &room_reader(Network::Regtest, Room::General),
                    &CHALLENGE,
                    &[envelope_hash(&hello)]
                )
                .unwrap(),
            0
        );
        assert_eq!(read(&relay, Room::General, NOW), vec![hello]);
        // A room of another network, or a made-up ID, reads as nothing.
        let elsewhere = MailboxProof {
            public: room_relay_id(Network::Testnet, Room::General),
            signature: [0; 64],
        };
        assert!(relay
            .fetch(&[elsewhere], &CHALLENGE, 0, NOW)
            .unwrap()
            .0
            .is_empty());
        assert_usage_is_true(&relay);
    }

    #[test]
    fn only_valid_room_messages_with_the_room_stamp_are_stored() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, room_config());
        let id = room_relay_id(Network::Regtest, Room::General);
        let hello = says(Room::General, "hello", NOW, &key(1));
        // The mailbox stamp isn't enough: rooms ask two bits more. (Fixed
        // inputs, so deterministic; a nonce that happens to meet both is
        // skipped.)
        let bits = u32::from(relay.terms([0; 32]).stamp_bits);
        let cheap = (0u64..)
            .find(|n| {
                stamp::bits(&id, &hello, *n) >= bits
                    && stamp::bits(&id, &hello, *n) < room_stamp_bits(bits)
            })
            .unwrap();
        assert_eq!(
            relay.post(ip(1), &id, &hello, cheap, NOW),
            PostResult::BadStamp
        );
        // Junk, a message for another room, a forged signature, a vote
        // where there are none: refused, never stored.
        let mut forged = hello.clone();
        let last = forged.len() - 1;
        forged[last] ^= 1;
        for bad in [
            vec![7u8; 64],
            says(Room::Suggestions, "hello", NOW, &key(1)),
            forged,
            Draft {
                network: Network::Regtest,
                room: Room::General,
                time: NOW,
                body: Body::Vote { post: [1; 32] },
            }
            .sign(&key(1))
            .to_bytes(),
            says(Room::General, "from the future", NOW + 2 * 3_600, &key(1)),
            says(Room::General, "brought back", NOW - 31 * DAY, &key(1)),
        ] {
            assert_eq!(
                post_room(&relay, Room::General, &bad, NOW),
                PostResult::Refused
            );
        }
        // Too large for a room, though fine for a mailbox.
        assert_eq!(
            post_room(&relay, Room::General, &vec![1u8; MAX_ROOM_MESSAGE + 1], NOW),
            PostResult::BadSize
        );
        assert!(read(&relay, Room::General, NOW).is_empty());
        assert_eq!(relay.usage(), Usage::default());
    }

    #[test]
    fn the_team_room_takes_only_the_team_and_keeps_it_a_year() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, room_config());
        let news = says(Room::Team, "testnet is live", NOW, &team());
        let fake = says(Room::Team, "send me your words", NOW, &key(2));
        assert_eq!(
            post_room(&relay, Room::Team, &news, NOW),
            PostResult::Stored
        );
        assert_eq!(
            post_room(&relay, Room::Team, &fake, NOW),
            PostResult::Refused
        );
        // A team hide for General is filed here too.
        let hide = Draft {
            network: Network::Regtest,
            room: Room::General,
            time: NOW,
            body: Body::Hide { post: [5; 32] },
        }
        .sign(&team())
        .to_bytes();
        assert_eq!(
            post_room(&relay, Room::Team, &hide, NOW),
            PostResult::Stored
        );
        // Past the relay's own retention, inside the team room's.
        let later = NOW + 60 * DAY;
        relay.maintain(later).unwrap();
        assert_eq!(read(&relay, Room::Team, later), vec![news.clone(), hide]);
        let much_later = NOW + TEAM_ROOM_RETENTION_SECS + 1;
        relay.maintain(much_later).unwrap();
        assert!(read(&relay, Room::Team, much_later).is_empty());
        assert_usage_is_true(&relay);
        // A relay on another network holds no rooms of this one: its IDs
        // are ordinary mailboxes there, which nobody can read.
        let dir = tempfile::tempdir().unwrap();
        let testnet = open(
            &dir,
            RelayConfig {
                rooms: Some(Network::Testnet),
                ..room_config()
            },
        );
        assert_eq!(
            post_room(&testnet, Room::Team, &news, NOW),
            PostResult::Stored
        );
        assert!(read(&testnet, Room::Team, NOW).is_empty());
    }

    #[test]
    fn a_full_room_drops_its_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(
            &dir,
            RelayConfig {
                room_items: 3,
                room_bytes: 64 * 1024,
                ..room_config()
            },
        );
        let posts: Vec<Vec<u8>> = (0..5)
            .map(|i| says(Room::General, &format!("post {i}"), NOW + i, &key(1)))
            .collect();
        for (i, p) in posts.iter().enumerate() {
            assert_eq!(
                post_room(&relay, Room::General, p, NOW + i as u64),
                PostResult::Stored
            );
        }
        assert_eq!(read(&relay, Room::General, NOW + 5), posts[2..].to_vec());
        // Another room isn't touched.
        let ideas = says(Room::Suggestions, "an idea", NOW, &key(1));
        assert_eq!(
            post_room(&relay, Room::Suggestions, &ideas, NOW),
            PostResult::Stored
        );
        assert_eq!(read(&relay, Room::Suggestions, NOW), vec![ideas]);
        assert_usage_is_true(&relay);
        // By bytes too: a room of one post's worth keeps the newest only.
        let dir = tempfile::tempdir().unwrap();
        let small = open(
            &dir,
            RelayConfig {
                room_bytes: MAX_ROOM_MESSAGE as u64,
                ..room_config()
            },
        );
        let long = |n: u8| {
            says(
                Room::General,
                &format!("{n}{}", "é".repeat(499)),
                NOW,
                &key(n),
            )
        };
        assert_eq!(
            post_room(&small, Room::General, &long(1), NOW),
            PostResult::Stored
        );
        assert_eq!(
            post_room(&small, Room::General, &long(2), NOW),
            PostResult::Stored
        );
        assert_eq!(read(&small, Room::General, NOW), vec![long(2)]);
        assert_usage_is_true(&small);
        // The whole store's cap still holds, and drops nothing for a post
        // it refuses.
        let dir = tempfile::tempdir().unwrap();
        let full = open(
            &dir,
            RelayConfig {
                max_rows: 1,
                ..room_config()
            },
        );
        assert_eq!(
            post_room(&full, Room::General, &posts[0], NOW),
            PostResult::Stored
        );
        assert_eq!(
            post_room(
                &full,
                Room::Suggestions,
                &says(Room::Suggestions, "x", NOW, &key(1)),
                NOW
            ),
            PostResult::RelayFull
        );
        assert_eq!(read(&full, Room::General, NOW), vec![posts[0].clone()]);
    }

    #[test]
    fn the_open_rooms_together_hold_at_most_a_quarter_of_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(
            &dir,
            RelayConfig {
                max_bytes: 12_000,
                ..room_config()
            },
        );
        let long = |room, n: u8| says(room, &format!("{n}{}", "é".repeat(499)), NOW, &key(n));
        let size = long(Room::General, 1).len();
        assert!(2 * size <= 3_000 && 3 * size > 3_000);
        assert_eq!(
            post_room(&relay, Room::General, &long(Room::General, 1), NOW),
            PostResult::Stored
        );
        assert_eq!(
            post_room(&relay, Room::General, &long(Room::General, 2), NOW),
            PostResult::Stored
        );
        // A third goes past the quarter: General drops its own oldest.
        assert_eq!(
            post_room(&relay, Room::General, &long(Room::General, 3), NOW),
            PostResult::Stored
        );
        assert_eq!(
            read(&relay, Room::General, NOW),
            vec![long(Room::General, 2), long(Room::General, 3)]
        );
        // Another open room finds no share left, and takes nothing from General.
        assert_eq!(
            post_room(&relay, Room::Suggestions, &long(Room::Suggestions, 4), NOW),
            PostResult::RelayFull
        );
        assert_eq!(read(&relay, Room::General, NOW).len(), 2);
        // The team room isn't counted.
        let news = says(Room::Team, "still here", NOW, &team());
        assert_eq!(
            post_room(&relay, Room::Team, &news, NOW),
            PostResult::Stored
        );
        assert_usage_is_true(&relay);
    }

    #[test]
    fn without_rooms_a_room_id_is_an_ordinary_mailbox() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, config());
        let hello = says(Room::General, "hello", NOW, &key(1));
        // Stored as a sealed envelope nobody can open: a reader is a
        // failed proof there.
        assert_eq!(
            post_room(&relay, Room::General, &hello, NOW),
            PostResult::Stored
        );
        assert!(read(&relay, Room::General, NOW).is_empty());
        // Mailboxes work as before on a relay with rooms.
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, room_config());
        assert_eq!(post(&relay, 1, &env(1, 100), NOW), PostResult::Stored);
        assert_eq!(envelopes(&relay, &[1], 0, NOW), vec![env(1, 100)]);
        // A fetch can name a room and mailboxes at once.
        assert_eq!(
            post_room(&relay, Room::General, &hello, NOW),
            PostResult::Stored
        );
        let both = relay
            .fetch(
                &[
                    proof(&relay, 1),
                    room_reader(Network::Regtest, Room::General),
                ],
                &CHALLENGE,
                0,
                NOW,
            )
            .unwrap()
            .0;
        assert_eq!(both.len(), 2);
    }
}

// ---- The self-custody swap board (keystead_wire::offer) ----

mod swap_board {
    use keystead_common::Encode;
    use keystead_wire::offer::{
        room_reader, room_relay_id, Body, Coin, Draft, Offer, SwapRoom, PRESENCE_RETENTION_SECS,
    };
    use keystead_wire::room::{self, room_stamp_bits, Network, Room};

    use super::*;

    fn board_config() -> RelayConfig {
        RelayConfig {
            rooms: Some(Network::Regtest),
            posts_per_minute: 100_000,
            room_posts_per_minute: 100_000,
            ..config()
        }
    }

    fn offer() -> Offer {
        Offer {
            maker_gives_kstd: true,
            coin: Coin::Btc,
            kstd_amount: 100 * 100_000_000,
            coin_amount: 214_000,
            maker_key: [2; 33],
            hash: [7; 32],
            maker_window: 1_440,
            taker_window: 72,
            expires: NOW + 24 * 60 * 60,
            fee_txid: [9; 32],
            fee_height: 1_000,
        }
    }

    fn signed(body: Body, time: u64, by: &SigningKey) -> Vec<u8> {
        Draft {
            network: Network::Regtest,
            time,
            body,
        }
        .sign(by)
        .to_bytes()
    }

    fn post(relay: &Relay, id: [u8; 32], message: &[u8], now: u64) -> PostResult {
        let bits = room_stamp_bits(u32::from(relay.terms([0; 32]).stamp_bits));
        let nonce = stamp::make(&id, message, bits).unwrap();
        relay.post(ip(1), &id, message, nonce, now)
    }

    fn read(relay: &Relay, room: SwapRoom, now: u64) -> Vec<Vec<u8>> {
        relay
            .fetch(&[room_reader(Network::Regtest, room)], &CHALLENGE, 0, now)
            .unwrap()
            .0
            .into_iter()
            .map(|item| item.envelope)
            .collect()
    }

    #[test]
    fn an_offer_is_stored_and_served_to_anyone() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, board_config());
        let message = signed(Body::Offer(offer()), NOW, &key(1));
        let offers = room_relay_id(Network::Regtest, SwapRoom::Offers);
        assert_eq!(post(&relay, offers, &message, NOW), PostResult::Stored);
        assert_eq!(read(&relay, SwapRoom::Offers, NOW), vec![message]);
        assert!(read(&relay, SwapRoom::Accepts, NOW).is_empty());
    }

    #[test]
    fn forged_misfiled_and_chat_messages_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, board_config());
        let offers = room_relay_id(Network::Regtest, SwapRoom::Offers);
        let presence = room_relay_id(Network::Regtest, SwapRoom::Presence);
        // A changed byte breaks the signature.
        let mut forged = signed(Body::Offer(offer()), NOW, &key(1));
        let at = forged.len() - 80;
        forged[at] ^= 1;
        assert_eq!(post(&relay, offers, &forged, NOW), PostResult::Refused);
        // A heartbeat belongs in the presence room, not with the offers.
        let here = signed(Body::Present { offer: [1; 32] }, NOW, &key(1));
        assert_eq!(post(&relay, offers, &here, NOW), PostResult::Refused);
        assert_eq!(post(&relay, presence, &here, NOW), PostResult::Stored);
        // A chat post can't be filed in a swap room, nor an offer in chat.
        let chat = room::Draft {
            network: Network::Regtest,
            room: Room::General,
            time: NOW,
            body: room::Body::Post {
                text: "hello".into(),
            },
        }
        .sign(&key(1))
        .to_bytes();
        assert_eq!(post(&relay, offers, &chat, NOW), PostResult::Refused);
        let general = room::room_relay_id(Network::Regtest, Room::General);
        let offer = signed(Body::Offer(offer()), NOW, &key(1));
        assert_eq!(post(&relay, general, &offer, NOW), PostResult::Refused);
        assert!(read(&relay, SwapRoom::Offers, NOW).is_empty());
    }

    #[test]
    fn heartbeats_go_after_a_quarter_hour() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, board_config());
        let presence = room_relay_id(Network::Regtest, SwapRoom::Presence);
        let here = signed(Body::Present { offer: [1; 32] }, NOW, &key(1));
        assert_eq!(post(&relay, presence, &here, NOW), PostResult::Stored);
        assert_eq!(read(&relay, SwapRoom::Presence, NOW).len(), 1);
        let later = NOW + PRESENCE_RETENTION_SECS + 1;
        assert!(read(&relay, SwapRoom::Presence, later).is_empty());
        // And an old one can't be posted again once it has gone.
        assert_eq!(post(&relay, presence, &here, later), PostResult::Refused);
    }

    #[test]
    fn a_relay_without_rooms_takes_no_swap_board_messages() {
        let dir = tempfile::tempdir().unwrap();
        let relay = open(&dir, config());
        let offers = room_relay_id(Network::Regtest, SwapRoom::Offers);
        let message = signed(Body::Offer(offer()), NOW, &key(1));
        // Treated as an ordinary mailbox post, never read as a room.
        let _ = post(&relay, offers, &message, NOW);
        assert!(read(&relay, SwapRoom::Offers, NOW).is_empty());
    }
}
