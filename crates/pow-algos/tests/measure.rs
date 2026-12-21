//! Hash rates on this machine, one thread each, for multi-algo.md §10's
//! difficulty floors and §8.4's light-client costs. A measurement, not a
//! check: `cargo test --release -p keystead-pow-algos --test measure -- --ignored --nocapture`.
//!
//! RandomX here is light mode (verification); mining uses fast mode, which
//! the miner measures in P5-4f. KawPow here is the CPU reference (what a
//! verifier runs); GPU mining rates come with the GPU miner (P5-4f).

use std::time::{Duration, Instant};

use keystead_pow_algos::{kawpow_final, scrypt_1024_1_1, KawPowContext, RandomX};

fn rate(name: &str, mut f: impl FnMut(u64)) {
    let start = Instant::now();
    let mut n = 0u64;
    while start.elapsed() < Duration::from_secs(5) {
        f(n);
        n += 1;
    }
    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "{name}: {:.1} per second ({n} in {secs:.1} s)",
        n as f64 / secs
    );
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_hash_rates() {
    let mut header = [0u8; 80];
    rate("scrypt (N=1024, r=1, p=1)", |n| {
        header[76..80].copy_from_slice(&(n as u32).to_le_bytes());
        std::hint::black_box(scrypt_1024_1_1(&header));
    });

    let built = Instant::now();
    let mut vm = RandomX::new(b"measure key").unwrap();
    eprintln!(
        "RandomX cache built in {:.2} s",
        built.elapsed().as_secs_f64()
    );
    rate("RandomX light mode", |n| {
        std::hint::black_box(vm.hash(&n.to_le_bytes()));
    });

    let built = Instant::now();
    let context = KawPowContext::new(0).unwrap();
    eprintln!(
        "KawPow epoch 0 context built in {:.2} s",
        built.elapsed().as_secs_f64()
    );
    rate("KawPow light verification (CPU)", |n| {
        std::hint::black_box(context.hash(1, &[7; 32], n).unwrap());
    });
    rate("KawPow pre-check (final from mix)", |n| {
        std::hint::black_box(kawpow_final(1, &[7; 32], &[9; 32], n).unwrap());
    });
}
