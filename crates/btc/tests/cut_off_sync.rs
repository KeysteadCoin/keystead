//! BTC review B-2: a light-client restore whose sync passes are cut off by a
//! time budget, as the app cuts them (`KyotoNet::sync`, 1.5 s a pass).
//!
//! Before the fix, a pass cut off while the client fetched the blocks its
//! filters matched lost the "filters synced" signal: the fetch resumed only
//! at the next new block, and had to finish inside one budget. A restore
//! with more matched blocks than one budget can fetch never delivered its
//! first update.
//!
//! Ignored by default: they need a regtest Bitcoin Core on 127.0.0.1:18444
//! with the chain from the setup script (190 blocks paying this wallet,
//! 40 of them about 1.6 MB):
//!
//!   cargo test -p keystead-btc --test cut_off_sync print_addresses -- --ignored
//!   (WSL) python3 crates/btc/tests/synctest_chain.py <the addresses file>
//!   cargo test -p keystead-btc --test cut_off_sync -- --ignored --nocapture --test-threads=1

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bdk_kyoto::bip157::tokio;
use keystead_btc::bitcoin::Amount;
use keystead_btc::{
    sync_once, Bip84Account, BtcWallet, KyotoConfig, KyotoSource, StartFrom, TrustedPeer,
};
use keystead_consensus::Network;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A throwaway regtest seed; the setup script pays its first address.
const SEED: [u8; 64] = [0x5a; 64];
/// 150 small blocks and 40 big ones, each paying it 10,000 sat.
const EXPECTED: Amount = Amount::from_sat(190 * 10_000);
/// The app's budget per pass (`apps/wallet/app-core/src/btc.rs`).
const APP_BUDGET: Duration = Duration::from_millis(1_500);
/// The app's sync loop sleeps 2 s between passes; shorter here, as the
/// light client runs on its own task either way.
const GAP: Duration = Duration::from_millis(200);
const LIMIT: Duration = Duration::from_secs(4 * 60);
const NODE: &str = "127.0.0.1:18444";

fn wallet() -> BtcWallet {
    let account = Bip84Account::from_seed(&SEED, Network::Regtest).expect("an account");
    BtcWallet::open_in_memory(&account).expect("a wallet")
}

/// How the test reaches the node: directly, or through a proxy that slows
/// every chunk (a slow peer) or caps the bytes per second (a home line
/// fetching mainnet-size blocks).
#[derive(Clone, Copy)]
enum Line {
    Direct,
    Slow { per_chunk: Duration },
    Capped { bytes_per_sec: u64 },
}

async fn pipe(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    line: Line,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        match line {
            Line::Direct => {}
            Line::Slow { per_chunk } => tokio::time::sleep(per_chunk).await,
            Line::Capped { bytes_per_sec } => {
                tokio::time::sleep(Duration::from_micros(n as u64 * 1_000_000 / bytes_per_sec))
                    .await
            }
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

/// A local proxy to the node over `line`; returns its address.
async fn proxy(line: Line) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let addr = listener.local_addr().expect("its address");
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let Ok(node) = TcpStream::connect(NODE).await else {
                continue;
            };
            let (cr, cw) = client.into_split();
            let (nr, nw) = node.into_split();
            tokio::spawn(pipe(cr, nw, line));
            tokio::spawn(pipe(nr, cw, line));
        }
    });
    addr
}

/// A restore of the test wallet, its passes cut off at `budget`. Returns
/// when the first update arrived, and the wallet.
fn restore(line: Line, budget: Duration) -> (Option<Duration>, BtcWallet) {
    let mut wallet = wallet();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let (first, passes, cut) = rt.block_on(async {
        let peer: SocketAddr = match line {
            Line::Direct => NODE.parse().expect("an address"),
            other => proxy(other).await,
        };
        let config = KyotoConfig {
            start: StartFrom::Restore,
            peers: vec![TrustedPeer::from_socket_addr(peer)],
            peers_only: true,
            required_peers: 1,
        };
        let mut source = KyotoSource::new(&wallet, config).expect("a light client");
        source.start();
        let began = Instant::now();
        let (mut passes, mut cut) = (0u32, 0u32);
        let mut first = None;
        while began.elapsed() < LIMIT {
            passes += 1;
            match tokio::time::timeout(budget, sync_once(&mut wallet, &mut source)).await {
                Ok(Ok(_)) => {
                    first = Some(began.elapsed());
                    break;
                }
                Ok(Err(e)) => panic!("pass {passes}: {e}"),
                Err(_) => cut += 1,
            }
            tokio::time::sleep(GAP).await;
        }
        source.shutdown();
        (first, passes, cut)
    });
    eprintln!(
        "first update {first:?} after {passes} passes ({cut} cut off); tip {}; balance {}",
        wallet.tip_height(),
        found(&wallet)
    );
    (first, wallet)
}

/// Every payment the restore found, deep enough or not.
fn found(wallet: &BtcWallet) -> Amount {
    let b = wallet.balance();
    b.spendable + b.confirming
}

fn delivered_everything(first: Option<Duration>, wallet: &BtcWallet) {
    assert!(first.is_some(), "no update within {LIMIT:?}");
    assert_eq!(found(wallet), EXPECTED, "every payment found");
}

/// Writes the test wallet's first address for the setup script.
#[test]
#[ignore = "setup for the regtest sync tests"]
fn print_addresses() {
    let mut wallet = wallet();
    let path =
        std::env::var("KEYSTEAD_SYNCTEST_ADDRS").unwrap_or_else(|_| "synctest-addrs.txt".into());
    let address = wallet.receive_address().expect("an address").to_string();
    std::fs::write(&path, &address).expect("written");
    eprintln!("wrote {address} to {path}");
}

/// The failure itself: passes far shorter than the matched-block fetch.
/// Fails before the fix (no update ever); after it, the sync carries on
/// between passes and the first update arrives.
#[test]
#[ignore = "needs the regtest chain (see the module comment)"]
fn cut_off_passes_still_deliver_the_first_update() {
    let (first, wallet) = restore(Line::Direct, Duration::from_millis(100));
    delivered_everything(first, &wallet);
}

/// A slow peer: 30 ms on every 16 kB chunk each way, the app's budget.
#[test]
#[ignore = "needs the regtest chain (see the module comment)"]
fn a_slow_peer_still_delivers_the_first_update() {
    let (first, wallet) = restore(
        Line::Slow {
            per_chunk: Duration::from_millis(30),
        },
        APP_BUDGET,
    );
    delivered_everything(first, &wallet);
}

/// Mainnet-size blocks (40 of about 1.6 MB match) over a line capped at
/// 8 MB/s, the app's budget: the fetch takes several budgets.
#[test]
#[ignore = "needs the regtest chain (see the module comment)"]
fn mainnet_size_blocks_with_the_apps_budget() {
    let (first, wallet) = restore(
        Line::Capped {
            bytes_per_sec: 8 * 1024 * 1024,
        },
        APP_BUDGET,
    );
    delivered_everything(first, &wallet);
}

/// The update task (B-2 fix) starts with the light client and ends with it:
/// a started source dropped inside async code (as closing Bitcoin from a
/// Tauri command does) and outside any runtime, with no peer reachable.
/// Needs no network.
#[test]
fn a_started_source_drops_inside_and_outside_async_code() {
    let config = || KyotoConfig {
        start: StartFrom::Restore,
        // Nothing listens on port 1.
        peers: vec![TrustedPeer::from_socket_addr(
            "127.0.0.1:1".parse::<SocketAddr>().expect("an address"),
        )],
        peers_only: true,
        required_peers: 1,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let inside = {
        let _in = rt.enter();
        let mut s = KyotoSource::new(&wallet(), config()).expect("a light client");
        s.start();
        s
    };
    rt.block_on(async move {
        tokio::spawn(async move { drop(inside) })
            .await
            .expect("dropped inside async code");
    });
    let outside = {
        let _in = rt.enter();
        let mut s = KyotoSource::new(&wallet(), config()).expect("a light client");
        s.start();
        s
    };
    drop(outside);
    drop(rt);
}
