//! Ethereum servers' answers as the wallet reads them. Hostile bytes.
//!
//! The input is split at 0xff bytes into answers; each server's answer to
//! each method is picked by the server and the method, so one input can
//! pass the chain-id check (`"0xaa36a7"`) and still give other answers to
//! finalized blocks, balances at a block hash, nonces, USDC's `balanceOf`
//! and the newest balances. Properties: never panics; what it reads as
//! spendable is never more than the finalized balance.
#![no_main]

use keystead_eth::{parse_address, EthChain, EthRpc, RpcError, Transport};
use libfuzzer_sys::fuzz_target;

struct Replay(Vec<Vec<u8>>);

impl Transport for Replay {
    fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError> {
        let method = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["method"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let pick =
            url.len() * 31 + method.len() * 7 + method.bytes().map(usize::from).sum::<usize>();
        Ok(self.0[pick % self.0.len()].clone())
    }
}

fuzz_target!(|data: &[u8]| {
    let parts: Vec<Vec<u8>> = data.split(|&b| b == 0xff).map(<[u8]>::to_vec).collect();
    let rpc = EthRpc::public(EthChain::Sepolia, Replay(parts));
    let me = parse_address("0x9858EfFD232B4033E47d90003D41EC34EcaEda94")
        .expect("a valid address")
        .address;
    if let Ok(b) = rpc.balances(&me) {
        assert!(b.spendable_eth() <= b.eth);
        if let (Some(spendable), Ok(usdc)) = (b.spendable_usdc(), &b.usdc) {
            assert!(spendable <= *usdc);
        }
    }
});
