//! Reachability (owner, 2026-12-09): a node asks one of its seed servers to
//! connect back to it; the seed tries only the address the connection comes
//! from, within its rate limits, and answers; a node known unreachable
//! doesn't announce itself, and a seed only takes an address that worked.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use keystead_node::netstats::SeedCounter;
use keystead_node::node::{unix_now, Family, Node};

fn localhost() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

/// A seed server that counts (and so answers reach checks).
fn seed(dir: &Path) -> (Arc<Node>, SocketAddr) {
    let seed = new_node();
    let counter = SeedCounter::new(
        dir.to_path_buf(),
        Box::new(|_| Some("US".into())),
        unix_now(),
    )
    .unwrap();
    assert!(seed.count_stats(counter));
    let addr = seed.listen(localhost()).unwrap();
    (seed, addr)
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let l = TcpListener::bind(localhost()).unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    port
}

#[test]
fn a_reachable_node_is_told_so_and_only_then_announced() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = seed(dir.path());
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    assert_eq!(a.reachable(), None);
    a.connect(seed_addr).unwrap();
    wait_for("the seed's answer", || a.reachable().is_some());
    assert_eq!(a.reachable(), Some(true));
    // Announced once the seed said yes: the seed knows it now.
    wait_for("the seed to take the address", || {
        seed.known_addresses() >= 1
    });
}

#[test]
fn an_unreachable_node_is_told_so_and_never_announced() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = seed(dir.path());
    let b = new_node();
    // It says it listens on a port where nothing does.
    b.set_advertise(Some(closed_port()));
    b.note_seeds(&[seed_addr]);
    b.connect(seed_addr).unwrap();
    // One "no" isn't believed yet (review M1): still not known, and not
    // announced to the seed that said it.
    std::thread::sleep(Duration::from_secs(7));
    assert_eq!(b.reachable(), None);
    assert_eq!(
        seed.known_addresses(),
        0,
        "an address that didn't work was taken"
    );
    // The second "no", on a new connection once the retry is due (another
    // minute in the same group: the seed's limit is waited out here by a
    // fresh seed instead).
    let dir2 = tempfile::tempdir().unwrap();
    let (seed2, seed2_addr) = self::seed(dir2.path());
    b.note_seeds(&[seed2_addr]);
    b.reach_retry_now();
    b.connect(seed2_addr).unwrap();
    wait_for("the second answer", || b.reachable().is_some());
    assert_eq!(b.reachable(), Some(false));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(seed2.known_addresses(), 0);
    // Another connection later: still not announced (known unreachable,
    // and not asked again within the hour).
    b.connect(seed_addr).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(seed.known_addresses(), 0);
}

/// The rate limit: one dial-back per network group a minute. A second node
/// from the same /16 (both here are on 127.0.0.1) gets no answer.
#[test]
fn a_second_check_from_the_same_group_within_a_minute_gets_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (_seed, seed_addr) = seed(dir.path());
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the first answer", || a.reachable().is_some());
    let c = new_node();
    let own_c = c.listen(localhost()).unwrap();
    c.set_advertise(Some(own_c.port()));
    c.note_seeds(&[seed_addr]);
    c.connect(seed_addr).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(c.reachable(), None, "answered within the group's minute");
}

/// Review M2: a question the seed never answers (here: rate-limited) is
/// given up on, and the node announces itself as before.
#[test]
fn an_unanswered_question_falls_back_to_announcing() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = seed(dir.path());
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the first answer", || a.reachable().is_some());
    let before = seed.known_addresses();
    // Pings both ways, as in the wallet and kstd-node: what the waiting
    // node's check runs on.
    seed.start_keepalive();
    let c = new_node();
    c.start_keepalive();
    let own_c = c.listen(localhost()).unwrap();
    c.set_advertise(Some(own_c.port()));
    c.note_seeds(&[seed_addr]);
    c.connect(seed_addr).unwrap();
    // Checked as messages come in: the seed's ping every 30 s at most.
    let deadline = std::time::Instant::now() + Duration::from_secs(75);
    while seed.known_addresses() <= before && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        seed.known_addresses() > before,
        "never announced after no answer"
    );
    assert_eq!(c.reachable(), None);
}

/// A node that isn't a counting seed doesn't dial anyone back.
#[test]
fn only_a_counting_seed_answers() {
    let plain = new_node();
    let plain_addr = plain.listen(localhost()).unwrap();
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[plain_addr]);
    a.connect(plain_addr).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(a.reachable(), None);
}

// IPv6 (ADR 0121): reachability is found and announced per address family.
// These need IPv6 loopback; a computer without it skips them.

fn localhost_v6() -> SocketAddr {
    "[::1]:0".parse().unwrap()
}

/// A counting seed listening over IPv6 only, or `None` without IPv6.
fn seed_v6(dir: &Path) -> Option<(Arc<Node>, SocketAddr)> {
    let seed = new_node();
    let counter = SeedCounter::new(
        dir.to_path_buf(),
        Box::new(|_| Some("US".into())),
        unix_now(),
    )
    .unwrap();
    assert!(seed.count_stats(counter));
    match seed.listen_v6(localhost_v6()) {
        Ok(addr) => Some((seed, addr)),
        Err(e) => {
            eprintln!("skipped: no IPv6 loopback here ({e})");
            None
        }
    }
}

#[test]
fn a_node_reachable_over_ipv6_is_told_so_for_ipv6_and_only_then_announced() {
    let dir = tempfile::tempdir().unwrap();
    let Some((seed, seed_addr)) = seed_v6(dir.path()) else {
        return;
    };
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.listen_v6(localhost_v6()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the seed's answer", || {
        a.reachable_over(Family::V6).is_some()
    });
    assert_eq!(a.reachable_over(Family::V6), Some(true));
    // Nothing was found about IPv4, which the seed never dialled.
    assert_eq!(a.reachable_over(Family::V4), None);
    // Reachable over either family: reachable.
    assert_eq!(a.reachable(), Some(true));
    wait_for("the seed to take the address", || {
        seed.known_addresses() >= 1
    });
}

/// A node without an IPv6 listener neither asks nor announces itself over
/// an IPv6 connection: before ADR 0121 it announced its IPv4 port there,
/// which the seed would have paired with its IPv6 address.
#[test]
fn a_node_not_listening_over_ipv6_never_asks_or_announces_over_it() {
    let dir = tempfile::tempdir().unwrap();
    let Some((seed, seed_addr)) = seed_v6(dir.path()) else {
        return;
    };
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(a.reachable_over(Family::V6), None);
    assert_eq!(
        seed.known_addresses(),
        0,
        "announced over IPv6 without listening"
    );
}

/// Owner, 2026-12-10: over IPv6 a node announces itself only after a seed
/// said yes. A question left unanswered (here: the group's minute) falls
/// back to announcing over IPv4 (review M2), never over IPv6.
#[test]
fn an_unanswered_question_over_ipv6_never_announces() {
    let dir = tempfile::tempdir().unwrap();
    let Some((seed, seed_addr)) = seed_v6(dir.path()) else {
        return;
    };
    let a = new_node();
    let own = a.listen(localhost()).unwrap();
    a.listen_v6(localhost_v6()).unwrap();
    a.set_advertise(Some(own.port()));
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the first answer", || {
        a.reachable_over(Family::V6).is_some()
    });
    wait_for("the first address", || seed.known_addresses() >= 1);
    let before = seed.known_addresses();
    seed.start_keepalive();
    let c = new_node();
    c.start_keepalive();
    let own_c = c.listen(localhost()).unwrap();
    c.listen_v6(localhost_v6()).unwrap();
    c.set_advertise(Some(own_c.port()));
    c.note_seeds(&[seed_addr]);
    c.connect(seed_addr).unwrap();
    // Past the answer's wait and a ping (every 30 s at most) that would
    // have triggered the IPv4 fallback.
    std::thread::sleep(Duration::from_secs(45));
    assert_eq!(c.reachable_over(Family::V6), None);
    assert_eq!(
        seed.known_addresses(),
        before,
        "announced over IPv6 without a yes"
    );
}
