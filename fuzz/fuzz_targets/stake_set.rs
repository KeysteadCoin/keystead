//! A light client assembling the stake set behind an assumed checkpoint's
//! root from a node's index and `StakeSet` pages (header-v4 §4.1, §5;
//! ADR 0082), all chosen by the sender.
//!
//! Two modes:
//! - hostile: stakes, pages and (or) the index from the input;
//! - large: an honest set past several chunks (drawn stakes, rest stakes,
//!   tombstones and banned keys, up to about 3,000 each), split into pages
//!   at sizes from the input, with at most one item changed.
//!
//! Properties:
//! - never panics, whatever the index and pages;
//! - a set it accepts is in order (drawn, then the rest, each strictly
//!   ascending), within the limit, and rebuilds exactly the root asked for;
//! - in large mode, the honest pages are accepted, and a changed item is
//!   refused no later than the page that completes its chunk.
#![no_main]

use keystead_common::{Amount, Decode, Hash256, Reader};
use keystead_consensus::chunks::{ChunkedList, CHUNK_ITEMS};
use keystead_consensus::delegation::{registry_lists, MemoryDeleg};
use keystead_consensus::ffg_state::{FfgHead, FfgLists, FfgState};
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::{chunk_tops, leaf_hash, RootExtras, StakeRoot, REST_TAGS};
use keystead_consensus::{LockHash, OutPoint};
use keystead_light::stakes::SetPages;
use keystead_wire::{ChunkTop, FinalityPart, RegistryPart, SetIndex};
use libfuzzer_sys::fuzz_target;

const MAX: usize = 256;
const LARGE_MAX: usize = 8_192;

/// The index an honest node would serve: `drawn` and `rest` sorted.
fn honest_index(
    drawn: &[Stake],
    rest: &[Stake],
    active: bool,
    registry: &MemoryDeleg,
    ffg: &FfgState,
) -> Option<(Hash256, SetIndex)> {
    let registry = registry_lists(registry);
    let (registry_hash, registry_count) = registry.root();
    let extras = RootExtras {
        minted: 0,
        registry: registry_hash,
        registry_count,
        ffg: ffg.commitment(),
    };
    let root = StakeRoot::compute(drawn, rest, active, extras)?;
    let leaves: Vec<(Hash256, u64)> = drawn
        .iter()
        .map(|s| (leaf_hash(s), s.amount.units()))
        .collect();
    let index = SetIndex {
        preimage: root,
        drawn: chunk_tops(&leaves)?
            .into_iter()
            .map(|(hash, sum)| ChunkTop { hash, sum })
            .collect(),
        rest: ChunkedList::of(REST_TAGS, rest.iter().map(|s| leaf_hash(s).0)),
        registry,
        ffg_head: ffg.head(),
        ffg: ffg.chunk_lists(),
    };
    Some((root.hash(), index))
}

fn stake(n: u32) -> Stake {
    Stake {
        outpoint: OutPoint {
            txid: Hash256::sha256(&n.to_le_bytes()),
            vout: 0,
        },
        amount: Amount::from_units(10 + u64::from(n)),
        lock: LockHash([1; 32]),
        vote_key: [2; 33],
        reward_lock: LockHash([3; 32]),
        height: 7,
        voter_key: [2; 33],
        commission: 0,
        node_reward_lock: LockHash([0; 32]),
        ffg_key: [1; 48],
        deposit_sig: [2; 96],
    }
}

fn hostile(r: &mut Reader<'_>, data: &[u8]) {
    let Ok(pages) = r.u8() else {
        return;
    };
    let mut all = Vec::new();
    for _ in 0..pages % 8 {
        let (Ok(drawn), Ok(rest)) = (r.vec::<Stake>(64), r.vec::<Stake>(64)) else {
            return;
        };
        all.push((drawn, rest));
    }
    let (drawn, rest): (Vec<Stake>, Vec<Stake>) = all
        .iter()
        .fold((Vec::new(), Vec::new()), |(mut d, mut s), (pd, pr)| {
            d.extend(pd);
            s.extend(pr);
            (d, s)
        });
    // An index built honestly from the pages' stakes (which the pages may
    // or may not match), or one from the input for a root from the input.
    let (root, index) = match r.u8() {
        Ok(choice @ (0 | 1)) => {
            let mut d = drawn.clone();
            d.sort_unstable_by_key(|s| s.outpoint);
            let mut s = rest.clone();
            s.sort_unstable_by_key(|s| s.outpoint);
            let found = honest_index(
                &d,
                &s,
                choice == 1,
                &MemoryDeleg::default(),
                &FfgState::genesis(),
            );
            match found {
                Some(found) => found,
                None => return,
            }
        }
        _ => {
            let Ok(index) = SetIndex::decode(r) else {
                return;
            };
            let root = if r.u8() == Ok(0) {
                index.preimage.hash()
            } else {
                Hash256::sha256(data)
            };
            (root, index)
        }
    };
    let Ok(mut set) = SetPages::new(index, &root, MAX) else {
        return;
    };
    for (d, s) in all {
        if set
            .add(d, s, RegistryPart::default(), FinalityPart::default())
            .is_err()
        {
            return;
        }
    }
    if let Ok(fetched) = set.finish() {
        assert_eq!(fetched.root.hash(), root);
        let (d, s) = (fetched.drawn, fetched.rest);
        assert!(d.len() + s.len() <= MAX);
        assert!(d.windows(2).all(|w| w[0].outpoint < w[1].outpoint));
        assert!(s.windows(2).all(|w| w[0].outpoint < w[1].outpoint));
        assert_eq!((d, s), (drawn, rest));
    }
}

/// One item of a page, in the order pages carry them.
#[derive(Clone)]
enum Item {
    Drawn(Stake),
    Rest(Stake),
    Tomb([u8; 33], u32),
    Banned([u8; 48]),
}

fn large(r: &mut Reader<'_>) {
    let (Ok(nd), Ok(nr), Ok(nt), Ok(nb), Ok(page), Ok(change)) =
        (r.u32(), r.u32(), r.u32(), r.u32(), r.u32(), r.u32())
    else {
        return;
    };
    let (nd, nr, nt, nb) = (nd % 3_000, nr % 3_000, nt % 3_000, nb % 3_000);
    let page = (page % 2_048) as usize + 1;
    let mut drawn: Vec<Stake> = (0..nd).map(stake).collect();
    drawn.sort_unstable_by_key(|s| s.outpoint);
    let mut rest: Vec<Stake> = (nd..nd + nr).map(stake).collect();
    rest.sort_unstable_by_key(|s| s.outpoint);
    let mut registry = MemoryDeleg::default();
    for n in 0..nt {
        let mut key = [3u8; 33];
        key[1..5].copy_from_slice(&n.to_be_bytes());
        registry.tombs.insert(key, n);
    }
    let banned: Vec<[u8; 48]> = (0..nb)
        .map(|n| {
            let mut key = [0u8; 48];
            key[..4].copy_from_slice(&n.to_be_bytes());
            key
        })
        .collect();
    let lists = FfgLists {
        banned: banned.clone(),
        ..FfgLists::default()
    };
    let Some(ffg) = FfgState::from_parts(FfgHead::default(), lists) else {
        return;
    };
    let Some((root, index)) = honest_index(&drawn, &rest, true, &registry, &ffg) else {
        return;
    };
    let mut items: Vec<Item> = drawn.iter().copied().map(Item::Drawn).collect();
    items.extend(rest.iter().copied().map(Item::Rest));
    items.extend(registry.tombs.iter().map(|(k, s)| Item::Tomb(*k, *s)));
    items.extend(banned.iter().copied().map(Item::Banned));
    // At most one item changed: `change` past the end changes nothing.
    let changed = (change as usize) < items.len();
    let at = change as usize;
    if changed {
        items[at] = match items[at].clone() {
            Item::Drawn(mut s) => {
                s.amount = Amount::from_units(s.amount.units() ^ 1);
                Item::Drawn(s)
            }
            Item::Rest(mut s) => {
                s.height ^= 1;
                Item::Rest(s)
            }
            Item::Tomb(k, s) => Item::Tomb(k, s ^ 1),
            Item::Banned(mut k) => {
                k[47] ^= 1;
                Item::Banned(k)
            }
        };
    }
    let Ok(mut set) = SetPages::new(index, &root, LARGE_MAX) else {
        panic!("an honest index was refused");
    };
    // Where the changed item's chunk (or the drawn set's run) completes:
    // its list's offset, then the end of its run within that list.
    let lens = [drawn.len(), rest.len(), registry.tombs.len(), banned.len()];
    let caught_by = changed.then(|| {
        let (mut list, mut offset) = (0, at);
        while offset >= lens[list] {
            offset -= lens[list];
            list += 1;
        }
        let start: usize = lens[..list].iter().sum();
        let end_of_run = (offset / CHUNK_ITEMS + 1) * CHUNK_ITEMS;
        start + end_of_run.min(lens[list]) - 1
    });
    for (n, chunk) in items.chunks(page).enumerate() {
        let mut part = (
            Vec::new(),
            Vec::new(),
            RegistryPart::default(),
            FinalityPart::default(),
        );
        for item in chunk {
            match item {
                Item::Drawn(s) => part.0.push(*s),
                Item::Rest(s) => part.1.push(*s),
                Item::Tomb(k, s) => part.2.tombs.push(keystead_consensus::delegation::Keyed(*k, *s)),
                Item::Banned(k) => part.3.lists.banned.push(*k),
            }
        }
        let result = set.add(part.0, part.1, part.2, part.3);
        let last_item = n * page + chunk.len() - 1;
        match caught_by {
            None => assert!(result.is_ok(), "honest page {n} refused"),
            Some(by) if last_item < by => assert!(result.is_ok(), "refused too early"),
            Some(_) => {
                assert!(result.is_err(), "a changed item passed its chunk");
                return;
            }
        }
    }
    let fetched = set.finish();
    assert!(!changed, "a changed item was accepted");
    let fetched = fetched.expect("an honest set was refused");
    assert_eq!(fetched.root.hash(), root);
    assert_eq!((fetched.drawn, fetched.rest), (drawn, rest));
}

fuzz_target!(|data: &[u8]| {
    let mut r = Reader::new(data);
    match r.u8() {
        Ok(0) => large(&mut r),
        Ok(_) => hostile(&mut r, data),
        Err(_) => {}
    }
});
