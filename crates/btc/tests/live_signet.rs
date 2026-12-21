//! The light client's signet run, the parts that need no coins: a light-client sync
//! from scratch against the real signet (Keystead's seed2 node plus
//! discovered peers), timed, with the client's warnings counted (BTC review
//! B-2: the sync budget cancelling matched-block fetches shows up as
//! `ChannelDropped`). Ignored by default: it needs the internet.
//!
//!   cargo test -p keystead-btc --test live_signet -- --ignored --nocapture
//!
//! A throwaway seed that was never funded: nothing to find, so a restore
//! fetches only false-positive blocks.

use std::time::{Duration, Instant};

use bdk_kyoto::bip157::tokio;
use keystead_btc::bitcoin::Network as BitcoinNetwork;
use keystead_btc::{
    sync_once, Bip84Account, BtcWallet, KyotoConfig, KyotoSource, StartFrom, TrustedPeer,
};
use keystead_consensus::Network;

/// seed2's signet node (`apps/wallet/app-core/src/btc.rs`, SIGNET_SEED_PEERS).
const SEED2: &str = "162.35.171.77:38333";

fn run(start: StartFrom, budget: Option<Duration>, limit: Duration) {
    let account = Bip84Account::from_seed(&[0x6c; 64], Network::Testnet).expect("an account");
    let mut wallet = BtcWallet::open_in_memory(&account).expect("a wallet");
    assert_eq!(wallet.network(), BitcoinNetwork::Signet);
    let mut config = KyotoConfig::for_network(BitcoinNetwork::Signet, start);
    config.peers = vec![TrustedPeer::from_socket_addr(
        SEED2.parse::<std::net::SocketAddr>().expect("an address"),
    )];
    let mut source = KyotoSource::new(&wallet, config).expect("a light client");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let began = Instant::now();
    let mut first = None;
    let mut passes = 0u32;
    let mut cancelled = 0u32;
    let mut warnings = Vec::new();
    rt.block_on(async {
        source.start();
        while began.elapsed() < limit {
            passes += 1;
            let pass = sync_once(&mut wallet, &mut source);
            let result = match budget {
                // As the app does: each pass cut off at its budget.
                Some(b) => match tokio::time::timeout(b, pass).await {
                    Ok(r) => Some(r),
                    Err(_) => {
                        cancelled += 1;
                        None
                    }
                },
                None => Some(pass.await),
            };
            warnings.extend(source.take_warnings());
            match result {
                Some(Ok(health)) => {
                    if first.is_none() {
                        first = Some(began.elapsed());
                        eprintln!(
                            "first update after {:?}: tip {}, health {health:?}",
                            began.elapsed(),
                            wallet.tip_height()
                        );
                        break;
                    }
                }
                Some(Err(e)) => eprintln!("pass {passes}: {e}"),
                None => {}
            }
        }
    });
    source.shutdown();
    let mut counts = std::collections::BTreeMap::new();
    for w in &warnings {
        *counts.entry(format!("{w:?}")).or_insert(0u32) += 1;
    }
    eprintln!(
        "start {start:?}, budget {budget:?}: first update {first:?} after {passes} passes \
         ({cancelled} cut off); tip {}; warnings {counts:?}",
        wallet.tip_height()
    );
    assert!(first.is_some(), "no update within {limit:?}");
    assert!(
        wallet.tip_height() > 200_000,
        "signet is past 200,000 blocks"
    );
    assert_eq!(wallet.balance().spendable.to_sat(), 0);
}

/// A wallet whose words were just made: headers only.
#[test]
#[ignore = "needs the internet and signet peers"]
fn live_signet_new_wallet() {
    run(
        StartFrom::JustCreated,
        Some(Duration::from_millis(1_500)),
        Duration::from_secs(20 * 60),
    );
}

/// A restore, as the app starts every new Bitcoin wallet today (B-2), with
/// the app's 1.5-second budget per pass.
#[test]
#[ignore = "needs the internet and signet peers"]
fn live_signet_restore_with_the_apps_budget() {
    run(
        StartFrom::Restore,
        Some(Duration::from_millis(1_500)),
        Duration::from_secs(40 * 60),
    );
}

/// The same restore, never cut off: the control for B-2.
#[test]
#[ignore = "needs the internet and signet peers"]
fn live_signet_restore_uncut() {
    run(StartFrom::Restore, None, Duration::from_secs(40 * 60));
}
