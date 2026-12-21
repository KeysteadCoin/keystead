//! Against the real Sepolia providers: run by hand, never in CI (it needs
//! the internet and three outside servers).
//!
//! `cargo test -p keystead-eth --test live_sepolia -- --ignored --nocapture`

use keystead_eth::{parse_address, EthChain, EthRpc, Https};

#[test]
#[ignore = "talks to the real Sepolia providers"]
fn the_default_providers_agree_on_a_balance() {
    let rpc = EthRpc::public(EthChain::Sepolia, Https::default());
    // MetaMask's first account for the BIP-39 test phrase.
    let me = parse_address("0x9858EfFD232B4033E47d90003D41EC34EcaEda94")
        .unwrap()
        .address;
    let b = rpc.balances(&me).unwrap();
    println!("{b:?}");
    assert!(b.agreeing >= 2);
}

#[test]
#[ignore = "talks to the real Sepolia providers"]
fn fees_and_contracts_are_read_from_two_servers() {
    let rpc = EthRpc::public(EthChain::Sepolia, Https::default());
    let quote = rpc.fee_quote().unwrap();
    println!("{quote:?}");
    assert!(quote.fees(keystead_eth::Speed::Medium).is_ok());
    assert!(rpc.is_contract(&EthChain::Sepolia.usdc_contract()).unwrap());
    // The test phrase's second account: an ordinary one.
    let friend = parse_address("0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0")
        .unwrap()
        .address;
    assert!(!rpc.is_contract(&friend).unwrap());
    // Its first account was delegated to a contract (EIP-7702) by someone
    // holding the public test phrase (seen 2026-10-30).
    let me = parse_address("0x9858EfFD232B4033E47d90003D41EC34EcaEda94")
        .unwrap()
        .address;
    println!("{:?}", rpc.code(&me).unwrap());
}
