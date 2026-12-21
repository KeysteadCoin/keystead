//! Mempool services' answers as the swap watcher reads them (HTLC pinning,
//! ADR 0117): Esplora JSON and hex, and a node's JSON-RPC. Hostile bytes.
//!
//! The input is split at 0xff bytes into answers, handed out in turn to
//! whatever the sources ask. Properties: never panics; a secret is only
//! ever reported if it is a preimage of the watched contract's hash.
#![no_main]

use std::sync::Mutex;

use keystead_btc::bitcoin::hashes::Hash;
use keystead_btc::bitcoin::{Network, OutPoint, Txid};
use keystead_btc::mempool::{
    parse_esplora_outspend, parse_rpc_mempool, parse_rpc_spending_txid, parse_rpc_tx_hex,
    parse_tx_hex,
};
use keystead_btc::{
    CoreRpc, Esplora, Htlc, HtlcKey, HtlcParams, HtlcSecret, HtlcTimelock, MempoolError,
    MempoolSource, MempoolTarget, MempoolTransport, MempoolWatch,
};
use libfuzzer_sys::fuzz_target;

struct Replay(Mutex<(Vec<Vec<u8>>, usize)>);

impl Replay {
    fn next(&self) -> Result<Vec<u8>, MempoolError> {
        let mut state = self.0.lock().map_err(|_| MempoolError::Unreachable)?;
        let (parts, i) = &mut *state;
        if parts.is_empty() {
            return Err(MempoolError::Unreachable);
        }
        let out = parts[*i % parts.len()].clone();
        *i += 1;
        Ok(out)
    }
}

impl MempoolTransport for Replay {
    fn get(&self, _: &str) -> Result<Vec<u8>, MempoolError> {
        self.next()
    }

    fn post_json(&self, _: &str, _: &[u8], _: Option<&str>) -> Result<Vec<u8>, MempoolError> {
        self.next()
    }
}

fn htlc() -> Htlc {
    let secret = HtlcSecret::from_slice(&[0x5e; 32]).expect("32 bytes");
    Htlc::new(
        HtlcParams {
            hash: secret.hash(),
            claim: HtlcKey::from_bytes(&[0x11; 32])
                .expect("a key")
                .public_key(),
            refund: HtlcKey::from_bytes(&[0x22; 32])
                .expect("a key")
                .public_key(),
            timelock: HtlcTimelock::AfterHeight(200),
        },
        Network::Regtest,
    )
    .expect("a contract")
}

fuzz_target!(|data: &[u8]| {
    let _ = parse_esplora_outspend(data);
    let _ = parse_tx_hex(data);
    let _ = parse_rpc_spending_txid(data);
    let _ = parse_rpc_tx_hex(data);
    let _ = parse_rpc_mempool(data);

    let parts: Vec<Vec<u8>> = data.split(|&b| b == 0xff).map(<[u8]>::to_vec).collect();
    let sources: Vec<Box<dyn MempoolSource>> = vec![
        Box::new(Esplora::new(
            "https://e.test/api",
            Replay(Mutex::new((parts.clone(), 0))),
        )),
        Box::new(CoreRpc::new(
            "http://127.0.0.1:18443",
            None,
            Replay(Mutex::new((parts, 1))),
        )),
    ];
    let watch = MempoolWatch::new(sources);
    let h = htlc();
    let target = MempoolTarget {
        htlc: h.clone(),
        outpoint: OutPoint::new(Txid::from_byte_array([7; 32]), 0),
    };
    let report = watch.check(&[target]);
    assert!(report.answered <= report.asked);
    for (_, secret) in report.secrets {
        assert_eq!(secret.hash(), h.params().hash);
    }
});
