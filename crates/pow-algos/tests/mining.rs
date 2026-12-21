//! RandomX for mining (P5-4f): VMs on a shared cache (light mode) and on a
//! shared dataset (fast mode) give exactly the hashes consensus checks with
//! (`RandomX`, light mode, one VM per cache).

use std::sync::Arc;

use keystead_pow_algos::{RandomX, RandomXCache, RandomXDataset, RandomXVm};

const KEY: &[u8] = b"a KSTD seed for the mining tests";

fn inputs() -> Vec<Vec<u8>> {
    (0u8..8).map(|i| vec![i; 217]).collect()
}

#[test]
fn light_mode_vms_on_one_cache_match_consensus() {
    let mut reference = RandomX::new(KEY).unwrap();
    let cache = Arc::new(RandomXCache::new(KEY).unwrap());
    let mut a = RandomXVm::light(Arc::clone(&cache)).unwrap();
    let mut b = RandomXVm::light(cache).unwrap();
    for input in inputs() {
        let want = reference.hash(&input);
        assert_eq!(a.hash(&input), want);
        assert_eq!(b.hash(&input), want);
    }
}

/// Fast mode needs about 2.3 GB, so it isn't run with the workspace's
/// tests (which run many at once): `cargo test -p keystead-pow-algos
/// --test mining -- --ignored`.
#[test]
#[ignore = "needs 2.3 GB; run by hand"]
fn fast_mode_matches_consensus_on_every_thread() {
    let mut reference = RandomX::new(KEY).unwrap();
    let want: Vec<[u8; 32]> = inputs().iter().map(|i| reference.hash(i)).collect();
    // Large pages are used only if this machine allows them; normal pages
    // always. One dataset at a time.
    for large_pages in [true, false] {
        fast_mode_matches(&want, large_pages);
    }
}

fn fast_mode_matches(want: &[[u8; 32]], large_pages: bool) {
    let cache = RandomXCache::new(KEY).unwrap();
    let dataset = Arc::new(RandomXDataset::new(&cache, 8, large_pages).unwrap());
    drop(cache);
    if !large_pages {
        assert!(!dataset.large_pages());
    }
    eprintln!(
        "large pages asked {large_pages}, in use {}",
        dataset.large_pages()
    );
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let dataset = Arc::clone(&dataset);
            handles.push(scope.spawn(move || {
                let mut vm = RandomXVm::fast(dataset).unwrap();
                inputs().iter().map(|i| vm.hash(i)).collect::<Vec<_>>()
            }));
        }
        for h in handles {
            assert_eq!(h.join().unwrap(), want);
        }
    });
}
