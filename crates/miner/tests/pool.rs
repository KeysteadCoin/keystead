//! The miner against a real pool server (`keystead_pool`, in process, on a
//! fake chain): the engine mines a pool job at its share target, hands back
//! share after share in its own nonce range, and keeps going on the same
//! job. Blocks here are far harder than shares, so none is found.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use keystead_common::{address, Amount, Hash256};
use keystead_consensus::multi::SHA256D;
use keystead_consensus::{Block, LockHash, Network, TxOut};
use keystead_miner::engine::{Miner, MinerConfig};
use keystead_miner::pool::PoolWork;
use keystead_miner::work::WorkSource;
use keystead_miner::FixedEnvironment;
use keystead_pool::chain::PoolChain;
use keystead_pool::server::{Config, Pool};

const POOL: LockHash = LockHash([7; 32]);

struct Chain {
    submitted: Mutex<Vec<Block>>,
}

impl PoolChain for Chain {
    fn tip(&self) -> Result<(Hash256, u64), String> {
        Ok((Hash256([1; 32]), 1))
    }
    fn template(&self, _: &str, algo: u8) -> Result<(Block, u64), String> {
        let mut block = Network::Regtest.params().genesis_block();
        block.header.prev_hash = Hash256([1; 32]);
        block.header.algo = algo;
        // Far harder than any share: no block here.
        block.header.bits = 0x0300_0001;
        block.txs[0].outputs = vec![TxOut::pay(Amount::from_units(500_000_000), POOL)];
        Ok((block, 2))
    }
    fn submit(&self, block: &Block) -> Result<(), String> {
        self.submitted.lock().unwrap().push(block.clone());
        Ok(())
    }
    fn hash_at(&self, _: u64) -> Result<Option<Hash256>, String> {
        Ok(None)
    }
    fn voided(&self, _: &Hash256) -> Result<bool, String> {
        Ok(false)
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A pool on a fake chain, serving plain stratum, or TLS with a throwaway
/// key ([`data`]).
fn start_pool(tls: bool) -> (Arc<Pool>, Arc<Chain>, String) {
    let params = Network::Regtest.params();
    let chain = Arc::new(Chain {
        submitted: Mutex::new(Vec::new()),
    });
    let pool = Pool::new(
        Config {
            network: Network::Regtest,
            pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
            // A share difficulty giving a few shares a second on one CPU
            // thread, under the pool's 50-a-second limit.
            lanes: [(SHA256D, 100_000u64)].into_iter().collect(),
            asic_lanes: Default::default(),
            window_factor: 2,
            max_connections: 4,
            ledger_path: None,
            name: None,
            // The official pool.
            independent: None,
        },
        chain.clone(),
    )
    .unwrap();
    assert_eq!(pool.refresh_jobs().len(), 1);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let serving = Arc::clone(&pool);
    if tls {
        let (config, fingerprint) =
            keystead_pool::tls::load(&data("tls-test.crt"), &data("tls-test.key")).unwrap();
        assert_eq!(fingerprint, hex::encode(test_pin()));
        std::thread::spawn(move || serving.serve_tls(listener, config));
    } else {
        std::thread::spawn(move || serving.serve(listener));
    }
    (pool, chain, addr)
}

/// Throwaway TLS keys for these tests, made once per run in a temporary
/// folder (never in the repository): the pool's certificate and key, and a
/// second key that isn't the certificate's.
fn data(name: &str) -> std::path::PathBuf {
    static KEYS: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let made =
            rcgen::generate_simple_self_signed(vec!["keystead-pool-test".to_string()]).unwrap();
        std::fs::write(dir.path().join("tls-test.crt"), made.cert.pem()).unwrap();
        std::fs::write(
            dir.path().join("tls-test.key"),
            made.signing_key.serialize_pem(),
        )
        .unwrap();
        let other = rcgen::KeyPair::generate().unwrap();
        std::fs::write(dir.path().join("tls-other.key"), other.serialize_pem()).unwrap();
        dir
    })
    .path()
    .join(name)
}

/// The test certificate's SHA-256, by the miner's own function (the pool's
/// loader computes it separately, and they must agree).
fn test_pin() -> keystead_miner::tls::Fingerprint {
    use rustls::pki_types::pem::PemObject;
    let der = rustls::pki_types::CertificateDer::from_pem_file(data("tls-test.crt")).unwrap();
    keystead_miner::tls::fingerprint_of(&der)
}

/// Mines on `work` until the pool has taken five shares.
fn mine_five_shares(pool: &Pool, chain: &Chain, work: &Arc<PoolWork>) {
    wait_until("a job from the pool", || work.connected());
    // Its own range: the top bits are the session's prefix.
    assert_ne!(work.nonce_base(), 0);
    let block = work.template(LockHash([0; 32]), SHA256D).unwrap();
    assert!(work.share_target(&block).is_some());

    let miner = Miner::start(
        Arc::clone(work) as Arc<dyn WorkSource>,
        Arc::new(FixedEnvironment::default()),
        MinerConfig {
            algo: SHA256D,
            randomx_fast: false,
            randomx_large_pages: false,
            threads: 1,
            finder: LockHash([0; 32]),
            min_block_interval: Duration::ZERO,
            pause_on_battery: false,
            max_temperature: f32::MAX,
        },
    );
    // Many shares on the one job: the engine carries on after each.
    wait_until("shares the pool took", || {
        work.stats()
            .accepted
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 5
    });
    let status = miner.status();
    miner.stop();
    assert!(status.shares_sent >= 5, "{status:?}");
    assert_eq!(status.blocks_found, 0);
    assert_eq!(
        work.stats()
            .rejected
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(pool.stats.shares.load(std::sync::atomic::Ordering::Relaxed) >= 5);
    assert!(chain.submitted.lock().unwrap().is_empty());
}

fn payout() -> String {
    address::encode(Network::Regtest.params().hrp, &[9; 32]).unwrap()
}

#[test]
fn the_miner_hands_a_pool_share_after_share_in_its_own_nonce_range() {
    let (pool, chain, addr) = start_pool(false);
    let work = Arc::new(PoolWork::connect(&addr, &payout(), "test-rig", SHA256D));
    mine_five_shares(&pool, &chain, &work);
}

#[test]
fn over_tls_pinned_to_the_pools_key_shares_flow_the_same() {
    let (pool, chain, addr) = start_pool(true);
    let work = Arc::new(PoolWork::connect_tls(
        &addr,
        test_pin(),
        &payout(),
        "test-rig",
        SHA256D,
    ));
    mine_five_shares(&pool, &chain, &work);
}

#[test]
fn a_pool_with_another_key_is_never_mined_for() {
    // Standing in for someone on the network path answering with their own
    // key: the pinned miner never gets a job, never logs in.
    let (pool, _chain, addr) = start_pool(true);
    let mut wrong = test_pin();
    wrong[0] ^= 1;
    let work = PoolWork::connect_tls(&addr, wrong, &payout(), "test-rig", SHA256D);
    wait_until("the refusal", || work.last_error().is_some());
    assert!(!work.connected());
    let error = work.last_error().unwrap();
    assert!(error.contains("securely"), "{error}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!work.connected());
    assert_eq!(
        pool.stats.shares.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn a_plain_connection_to_the_tls_port_gets_nothing() {
    let (_pool, _chain, addr) = start_pool(true);
    let work = PoolWork::connect(&addr, &payout(), "test-rig", SHA256D);
    wait_until("the connection to fail", || work.last_error().is_some());
    assert!(!work.connected());
}

#[test]
fn the_pinned_certificate_without_its_key_is_refused() {
    // Someone on the path can copy the pool's certificate (it's public) but
    // not its key: a server presenting that certificate and signing with
    // another key must fail the handshake, not just a wrong fingerprint.
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    #[derive(Debug)]
    struct Impostor(Arc<rustls::sign::CertifiedKey>);
    impl rustls::server::ResolvesServerCert for Impostor {
        fn resolve(
            &self,
            _: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            Some(Arc::clone(&self.0))
        }
    }
    let cert = CertificateDer::from_pem_file(data("tls-test.crt")).unwrap();
    let other = PrivateKeyDer::from_pem_file(data("tls-other.key")).unwrap();
    let signer = rustls::crypto::ring::sign::any_supported_type(&other).unwrap();
    let impostor = Impostor(Arc::new(rustls::sign::CertifiedKey::new(
        vec![cert],
        signer,
    )));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(impostor)),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw = Arc::clone(&answered);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut tls = rustls::StreamOwned::new(
                rustls::ServerConnection::new(Arc::clone(&config)).unwrap(),
                stream,
            );
            let mut line = [0u8; 64];
            // Anything decrypted here would be the miner's login.
            if matches!(std::io::Read::read(&mut tls, &mut line), Ok(n) if n > 0) {
                saw.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let work = PoolWork::connect_tls(&addr, test_pin(), &payout(), "test-rig", SHA256D);
    wait_until("the refusal", || work.last_error().is_some());
    assert!(work.last_error().unwrap().contains("securely"));
    assert!(!work.connected());
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !answered.load(std::sync::atomic::Ordering::SeqCst),
        "the login reached the impostor"
    );
}

#[test]
fn a_tls_handshake_that_never_starts_is_cut_off() {
    use std::io::Read;
    let (_pool, _chain, addr) = start_pool(true);
    let mut silent = std::net::TcpStream::connect(&addr).unwrap();
    silent
        .set_read_timeout(Some(keystead_pool::server::HANDSHAKE_TIMEOUT * 2))
        .unwrap();
    let began = Instant::now();
    let mut buf = [0u8; 16];
    // The pool closes it: end of stream, or a reset.
    let n = silent.read(&mut buf).unwrap_or(0);
    assert_eq!(n, 0);
    assert!(began.elapsed() < keystead_pool::server::HANDSHAKE_TIMEOUT * 2);
}
