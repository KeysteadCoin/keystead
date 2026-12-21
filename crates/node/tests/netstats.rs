//! The network page's node count end to end, between in-process nodes
//! (docs/design/network-stats.md): a node tells its seed servers, and no
//! one else, once a UTC day; a seed counts without keeping addresses; and
//! a node seen by several seeds counts once.

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::netstats::DayCounts;
use keystead_node::netstats::{day_file, day_of, SeedCounter};
use keystead_node::node::{unix_now, Node};

fn localhost() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

/// A seed server that counts into `dir`, placing everyone in the US.
fn counting_seed(dir: &Path) -> (Arc<Node>, SocketAddr) {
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

/// What `seed` has counted today, read back from its file.
fn counted(seed: &Node, dir: &Path) -> DayCounts {
    seed.save_stats();
    DayCounts::from_bytes(&std::fs::read(day_file(dir, day_of(unix_now()))).unwrap()).unwrap()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_node_tells_its_seed_and_no_other_peer() {
    let (seed_dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (seed, seed_addr) = counting_seed(seed_dir.path());
    // Another node that would count, but isn't one of A's seeds.
    let (other, other_addr) = counting_seed(other_dir.path());
    let a = new_node();
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    a.connect(other_addr).unwrap();
    wait_for("the seed's count", || {
        counted(&seed, seed_dir.path()).total.estimate() == 1
    });
    let at_seed = counted(&seed, seed_dir.path()).report();
    assert_eq!(at_seed.nodes, 1);
    assert_eq!(at_seed.releases[0].0, keystead_node::netstats::RELEASE);
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        counted(&other, other_dir.path()).total.is_empty(),
        "told a peer that isn't a seed"
    );
}

#[test]
fn a_visit_gives_todays_note_and_closes() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = counting_seed(dir.path());
    let a = new_node();
    a.note_seeds(&[seed_addr]);
    a.visit_seed_for_stats(seed_addr);
    wait_for("the seed's count", || {
        counted(&seed, dir.path()).total.estimate() == 1
    });
    // The visit was only for that: the connection closes.
    wait_for("the visit to close", || a.peers().is_empty());
}

#[test]
fn no_stats_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = counting_seed(dir.path());
    let a = new_node();
    a.set_stats_enabled(false);
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the connection", || !seed.peers().is_empty());
    std::thread::sleep(Duration::from_millis(500));
    assert!(counted(&seed, dir.path()).total.is_empty());
}

/// A node connected to two seeds tells each (once each), with the same ID
/// all day, whatever address each sees it from: merged, it counts once.
#[test]
fn a_node_seen_by_two_seeds_counts_once() {
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (s1, a1) = counting_seed(d1.path());
    let (s2, a2) = counting_seed(d2.path());
    let a = new_node();
    a.note_seeds(&[a1, a2]);
    a.connect(a1).unwrap();
    a.connect(a2).unwrap();
    // A second connection to a seed already told sends nothing new.
    a.connect(a1).unwrap();
    wait_for("seed 1's count", || {
        counted(&s1, d1.path()).total.estimate() == 1
    });
    wait_for("seed 2's count", || {
        counted(&s2, d2.path()).total.estimate() == 1
    });
    let mut merged = counted(&s1, d1.path());
    merged.merge(&counted(&s2, d2.path()));
    assert_eq!(merged.report().nodes, 1, "counted once across both seeds");
    // Another node makes two.
    let b = new_node();
    b.note_seeds(&[a2]);
    b.visit_seed_for_stats(a2);
    wait_for("seed 2 to count b", || {
        counted(&s2, d2.path()).total.estimate() == 2
    });
    merged.merge(&counted(&s2, d2.path()));
    assert_eq!(merged.report().nodes, 2);
}

/// Nothing a counting seed writes holds a sender's address.
#[test]
fn no_address_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = counting_seed(dir.path());
    let a = new_node();
    a.note_seeds(&[seed_addr]);
    a.visit_seed_for_stats(seed_addr);
    wait_for("the seed's count", || {
        counted(&seed, dir.path()).total.estimate() == 1
    });
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(!bytes.windows(4).any(|w| w == [127, 0, 0, 1]));
        assert!(!String::from_utf8_lossy(&bytes).contains("127.0.0.1"));
    }
}

/// A node restarted the same day sends the ID it kept in its data folder,
/// so the seed counts it once (owner, 2026-12-10); a throwaway node with
/// nowhere to keep it counts again.
#[test]
fn a_restart_the_same_day_counts_once() {
    let (seed_dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (seed, seed_addr) = counting_seed(seed_dir.path());
    let book = data.path().join("peers.dat");
    let a = new_node();
    a.start_discovery(Some(book.clone()), false);
    a.note_seeds(&[seed_addr]);
    a.connect(seed_addr).unwrap();
    wait_for("the seed's count", || {
        counted(&seed, seed_dir.path()).total.estimate() == 1
    });
    assert!(data
        .path()
        .join(keystead_node::netstats::DAY_ID_FILE)
        .exists());
    a.request_shutdown();
    wait_for("the seed to see A go", || seed.peers().is_empty());

    let restarted = new_node();
    restarted.start_discovery(Some(book.clone()), false);
    restarted.note_seeds(&[seed_addr]);
    restarted.connect(seed_addr).unwrap();
    wait_for("the restarted node's connection", || {
        !seed.peers().is_empty()
    });
    std::thread::sleep(Duration::from_millis(1_000));
    assert_eq!(
        counted(&seed, seed_dir.path()).report().nodes,
        1,
        "a restart the same day counted twice"
    );

    // Another node (nothing kept) makes two: the seed was counting.
    let b = new_node();
    b.note_seeds(&[seed_addr]);
    b.connect(seed_addr).unwrap();
    wait_for("the seed to count b", || {
        counted(&seed, seed_dir.path()).total.estimate() == 2
    });
    for node in [&seed, &restarted, &b] {
        node.request_shutdown();
    }
}
