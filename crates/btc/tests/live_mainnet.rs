//! Sync timing: how long Bitcoin mainnet takes to sync an empty wallet through
//! the light client, at the app's pace (1.5 s passes, 2 s apart). Read-only:
//! a throwaway seed that never held coins, nothing is sent, peers from DNS
//! seeds (three must agree, as the app requires). Ignored: needs the
//! internet, and a restore downloads gigabytes of filters.
//!
//!   cargo test -p keystead-btc --test live_mainnet -- --ignored --nocapture --test-threads=1

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bdk_kyoto::bip157::tokio;
use keystead_btc::bitcoin::Network as BitcoinNetwork;
use keystead_btc::{sync_once, Bip84Account, BtcWallet, KyotoConfig, KyotoSource, StartFrom};
use keystead_consensus::Network;

const BUDGET: Duration = Duration::from_millis(1_500);
const GAP: Duration = Duration::from_secs(2);
const REPORT_EVERY: Duration = Duration::from_secs(60);

fn run(start: StartFrom, limit: Duration) {
    let account = Bip84Account::from_seed(&[0x6d; 64], Network::Mainnet).expect("an account");
    let mut wallet = BtcWallet::open_in_memory(&account).expect("a wallet");
    assert_eq!(wallet.network(), BitcoinNetwork::Bitcoin);
    let config = KyotoConfig::for_network(BitcoinNetwork::Bitcoin, start);
    let mut source = KyotoSource::new(&wallet, config).expect("a light client");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let began = Instant::now();
    let mut warnings = BTreeMap::new();
    let mut first = None;
    rt.block_on(async {
        source.start();
        let mut next_report = REPORT_EVERY;
        let mut passes = 0u32;
        while began.elapsed() < limit {
            passes += 1;
            if let Ok(result) = tokio::time::timeout(BUDGET, sync_once(&mut wallet, &mut source)).await {
                match result {
                    Ok(health) => {
                        first = Some(began.elapsed());
                        eprintln!(
                            "{start:?}: first update after {:?} ({passes} passes): tip {}, health {health:?}",
                            began.elapsed(),
                            wallet.tip_height()
                        );
                        break;
                    }
                    Err(e) => eprintln!("pass {passes}: {e}"),
                }
            }
            for w in source.take_warnings() {
                *warnings.entry(format!("{w:?}")).or_insert(0u32) += 1;
            }
            if began.elapsed() >= next_report {
                next_report += REPORT_EVERY;
                eprintln!(
                    "{start:?} {:>5}s: progress {:?}",
                    began.elapsed().as_secs(),
                    source.progress()
                );
            }
            tokio::time::sleep(GAP).await;
        }
    });
    source.shutdown();
    let counts: BTreeMap<_, _> = warnings
        .into_iter()
        .filter(|(k, _)| !k.starts_with("TransactionRejected"))
        .collect();
    eprintln!("{start:?}: first update {first:?}; warnings {counts:?}");
    assert!(first.is_some(), "no update within {limit:?}");
    assert!(
        wallet.tip_height() > 900_000,
        "mainnet is past 900,000 blocks"
    );
    assert_eq!(wallet.balance().spendable.to_sat(), 0);
}

/// A new wallet's first sync: headers only, its birthday at the tip.
#[test]
#[ignore = "needs the internet and Bitcoin mainnet peers"]
fn live_mainnet_new_wallet() {
    run(StartFrom::JustCreated, Duration::from_secs(60 * 60));
}

/// A full restore from the SegWit activation block.
#[test]
#[ignore = "needs the internet, mainnet peers, and gigabytes of filters"]
fn live_mainnet_restore() {
    run(StartFrom::Restore, Duration::from_secs(8 * 60 * 60));
}
