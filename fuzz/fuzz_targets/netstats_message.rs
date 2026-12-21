//! The network count's P2P note (protocol 31, docs/design/network-stats.md)
//! as a seed server takes it: framed and decoded, its release checked, and
//! recorded into a day's counts, which are then written and read back.
//!
//! Property: nothing panics; a decoded `Stats` re-encodes to the same
//! message; the release a seed keeps is a plain `d.d.d` or "other"; and a
//! day's counts read back exactly as written.
#![no_main]

use keystead_common::netstats::{country_key, release_key, DayCounts, OTHER};
use keystead_common::Hash256;
use keystead_wire::Message;
use libfuzzer_sys::fuzz_target;

const MAGIC: [u8; 4] = *b"KSTR";

fuzz_target!(|data: &[u8]| {
    // The first two bytes stand in for the sender's country lookup.
    let (country, payload) = match data {
        [a, b, rest @ ..] => (String::from_utf8_lossy(&[*a, *b]).into_owned(), rest),
        _ => return,
    };
    let mut frame = Vec::with_capacity(13 + payload.len());
    frame.extend_from_slice(&MAGIC);
    frame.push(47);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&Hash256::sha256d(payload).0[..4]);
    frame.extend_from_slice(payload);
    let Ok(message) = Message::read_from_peer(&mut frame.as_slice(), MAGIC, 31) else {
        return;
    };
    let Message::Stats { day_id, release } = &message else {
        panic!("command 47 decoded as something else: {message:?}");
    };
    let again = Message::read_from(&mut message.frame_for(MAGIC, 31).unwrap().as_slice(), MAGIC)
        .expect("a decoded Stats re-encodes");
    assert_eq!(again, message);

    let kept = release_key(release);
    assert!(
        kept == OTHER || kept.split('.').count() == 3,
        "release kept as {kept:?}"
    );
    let code = country_key(Some(&country));
    let mut day = DayCounts::new(20_000);
    day.record(day_id, &code, &kept);
    day.record_founder(day_id, &kept);
    let back = DayCounts::from_bytes(&day.to_bytes()).expect("a day's counts read back");
    assert_eq!(back, day);
    let _ = day.report();
});
