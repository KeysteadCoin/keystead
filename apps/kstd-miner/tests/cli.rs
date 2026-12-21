//! Runs the real `kstd-miner` binary: its exit codes, its refusal to start
//! with a bad address, and a solo-mined block on a regtest node.

use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use keystead_common::address;
use keystead_consensus::{LockHash, Network, Params};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;

const ADDRESS: &str = "rkstd1qzyu87tmh67uht2muvvak655ztehn5whqc2dfqf27ymdph2qrv77srt4m84";

fn miner() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kstd-miner"));
    // The developer's own settings must not leak into the tests.
    for name in [
        "KSTD_MINER_CONFIG",
        "KSTD_ADDRESS",
        "KSTD_NETWORK",
        "KSTD_RPC_URL",
        "KSTD_RPC_TOKEN",
        "KSTD_DATADIR",
        "KSTD_THREADS",
        "KSTD_MAX_TEMPERATURE",
        "KSTD_LOG_FORMAT",
    ] {
        command.env_remove(name);
    }
    // A scratch working directory, so no stray kstd-miner.toml is picked up.
    command.current_dir(std::env::temp_dir());
    command
}

#[test]
fn bench_runs_and_reports_a_rate() {
    let output = miner()
        .args(["bench", "--threads", "1", "--seconds", "1", "--light"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("H/s"));
}

#[test]
fn refuses_to_start_with_a_bad_payout_address() {
    for address in [
        "not-an-address",
        "kstd1qzlqtmc449nec4mx8pvkcq90r4rza0fyen6zdw0we60cze6vkww7cyg8ank",
    ] {
        let output = miner()
            .args(["solo", "--address", address, "--rpc-token", "t"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{address}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("payout address"));
    }
    // And with none at all.
    let output = miner().args(["solo", "--rpc-token", "t"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn exits_with_code_3_when_the_node_is_not_there() {
    let output = miner()
        .args([
            "solo",
            "--address",
            ADDRESS,
            "--rpc-token",
            "t",
            // A port nothing listens on.
            "--rpc-url",
            "http://127.0.0.1:9/",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot use the node"));
}

/// Pentest F-34: a node on another computer is refused before anything is
/// sent to it (its token would go out in the clear), unless allowed.
#[test]
fn refuses_a_remote_node_unless_allowed() {
    let output = miner()
        .args([
            "solo",
            "--address",
            ADDRESS,
            "--rpc-token",
            "t",
            // TEST-NET-1: never routed, so nothing is ever reached.
            "--rpc-url",
            "http://192.0.2.1:39332/",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    // Whitespace collapsed: the text may be wrapped.
    let words = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let stderr = words(&output.stderr);
    assert!(stderr.contains("--rpc-allow-remote"), "{stderr}");
    assert!(stderr.contains("SSH tunnel"), "{stderr}");
    // The help shows the tunnel.
    let help = miner().args(["solo", "--help"]).output().unwrap();
    assert!(words(&help.stdout).contains("ssh -N -L"));
}

#[test]
fn init_writes_a_config_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kstd-miner.toml");
    let run = || {
        miner()
            .args(["init", "--path"])
            .arg(&path)
            .output()
            .unwrap()
    };
    assert!(run().status.success());
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("address ="));
    // Never overwrites an existing file.
    assert_eq!(run().status.code(), Some(2));
}

#[test]
fn solo_mines_a_block_on_a_regtest_node() {
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let addr = rpc::serve(
        node.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "secret".into(),
    )
    .unwrap();

    let mut child = miner()
        .args([
            "solo",
            "--address",
            ADDRESS,
            "--rpc-token",
            "secret",
            "--rpc-url",
            &format!("http://{addr}/"),
            "--threads",
            "1",
            "--log-format",
            "json",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    while lock(&node.chain).height() < 1 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let height = lock(&node.chain).height();
    let _ = child.kill();
    let _ = child.wait();
    node.request_shutdown();
    assert!(height >= 1, "the miner found no block in 30 seconds");

    // The reward went to the address given, in full: no miner fee. (The
    // test address is regtest's dev-fund address, so it also collects that
    // fund's 0.5%, hence "at least".)
    let chain = lock(&node.chain);
    let payout = LockHash(address::decode(Network::Regtest.params().hrp, ADDRESS).unwrap());
    let paid: u64 = chain
        .utxos_for(&payout)
        .unwrap()
        .iter()
        .map(|(_, e)| e.output.amount.units())
        .sum();
    assert!(paid >= height * 346_104_452);
}

/// End to end at a real difficulty, on the RandomX lane `kstd-miner` mines
/// (ADR 0067): regtest's rules, but one hash in 256 meets RandomX's target
/// (regtest's own is one in two, where a miner hashing the wrong bytes
/// still wins half the time). The real binary must get three blocks
/// accepted; with the nonce misplaced, each would pass only by a 1-in-256
/// chance. RandomX runs in light mode here, so the target stays modest.
#[test]
fn solo_mines_blocks_a_node_accepts_at_a_real_difficulty() {
    let params: &'static Params = Box::leak(Box::new(Params {
        pow_limit_bits: 0x1f00_ffff,
        pow_limits: [0x1f00_ffff, 0x1f00_ffff, 0x2000_ffff, 0x1f00_ffff],
        ..Network::Regtest.params().clone()
    }));
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let addr = rpc::serve(
        node.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "secret".into(),
    )
    .unwrap();

    let mut child = miner()
        .args([
            "solo",
            "--address",
            ADDRESS,
            "--rpc-token",
            "secret",
            "--rpc-url",
            &format!("http://{addr}/"),
            "--threads",
            "1",
            "--log-format",
            "json",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // About 65,536 tries a block at ~100 kH/s in a debug build, plus
    // regtest's 5 s between blocks: about 15 s for three.
    let deadline = Instant::now() + Duration::from_secs(120);
    while lock(&node.chain).height() < 3 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let height = lock(&node.chain).height();
    let _ = child.kill();
    let _ = child.wait();
    node.request_shutdown();
    assert!(
        height >= 3,
        "kstd-miner got {height} blocks accepted in 120 s"
    );
    let chain = lock(&node.chain);
    let mut engines = keystead_consensus::multi::PowCache::default();
    for h in 1..=height {
        let header = chain
            .block(&chain.hash_at(h).unwrap())
            .unwrap()
            .unwrap()
            .header;
        assert_eq!(header.algo, keystead_consensus::multi::RANDOMX);
        assert_eq!(header.bits, 0x2000_ffff);
        let seed = chain.native_seed(&header.prev_hash, h).unwrap();
        assert!(
            keystead_consensus::multi::check_pow(&header, h, &seed, &mut engines, params).is_ok()
        );
    }
}

/// The GPU lane end to end (ADR 0067, 0073): `kstd-miner solo --gpu 0`
/// against a real regtest node, which accepts KawPow blocks found on the
/// GPU (it checks them with Ravencoin's reference). Passes with a note
/// where there's no OpenCL GPU.
#[test]
fn solo_with_the_gpu_lane_gets_kawpow_blocks_accepted() {
    if keystead_miner::opencl::gpus().is_empty() {
        eprintln!("no OpenCL GPU here: skipped");
        return;
    }
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let addr = rpc::serve(
        node.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "secret".into(),
    )
    .unwrap();
    let mut child = miner()
        .args([
            "solo",
            "--address",
            ADDRESS,
            "--rpc-token",
            "secret",
            "--rpc-url",
            &format!("http://{addr}/"),
            "--threads",
            "1",
            "--gpu",
            "0",
            "--log-format",
            "json",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let kawpow_blocks = || {
        let chain = lock(&node.chain);
        (1..=chain.height())
            .filter(|&h| {
                chain
                    .block(&chain.hash_at(h).unwrap())
                    .unwrap()
                    .unwrap()
                    .header
                    .algo
                    == keystead_consensus::multi::KAWPOW
            })
            .count()
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    while kawpow_blocks() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
    }
    let found = kawpow_blocks();
    let _ = child.kill();
    let _ = child.wait();
    node.request_shutdown();
    assert!(
        found >= 2,
        "the GPU lane got {found} KawPow blocks accepted in 120 s"
    );
}
