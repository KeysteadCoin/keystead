//! What a Litecoin peer sends the light client (ADR 0092): whole frames,
//! and the headers and filters inside them. Hostile bytes.
//!
//! The first byte picks a mode: raw frames as they arrive (the magic,
//! length and checksum checks), or a payload framed here with a correct
//! checksum under a chosen command, so mutations reach the decoders and
//! the checks behind them (review of L3, M4: random frames almost never
//! pass the checksum).
//!
//! Properties: never panics. Headers go through the chain's checks (a
//! regtest chain from genesis, so random work can pass); a batch refused
//! leaves the chain as it was. A filter is matched only once its element
//! count is plausible, and matching never panics. The same bytes, read as
//! a header chain kept between runs (the app seals that
//! file, but its reader is bounded anyway), with and without a valid
//! preamble in front, and as a restore's resume point, never panic
//! either.
#![no_main]

use keystead_btc::bitcoin::bip158::BlockFilter;
use keystead_btc::bitcoin::hashes::{sha256d, Hash};
use keystead_btc::bitcoin::p2p::message::NetworkMessage;
use keystead_btc::ltc_sync::filters::plausible_filter;
use keystead_btc::ltc_sync::peer::decode_frame;
use keystead_btc::ltc_sync::store;
use keystead_btc::ltc_sync::{release_checkpoint, HeaderChain, LtcParams};
use keystead_btc::LitecoinNetwork;
use libfuzzer_sys::fuzz_target;

const COMMANDS: [&str; 6] = ["headers", "cfilter", "block", "cfheaders", "version", "tx"];

fn framed(net: LitecoinNetwork, command: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = net.magic().to_bytes().to_vec();
    let mut name = [0u8; 12];
    name[..command.len()].copy_from_slice(command.as_bytes());
    out.extend_from_slice(&name);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&sha256d::Hash::hash(payload).to_byte_array()[..4]);
    out.extend_from_slice(payload);
    out
}

fuzz_target!(|data: &[u8]| {
    let net = LitecoinNetwork::Regtest;
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let (params, release) = (LtcParams::for_network(net), release_checkpoint(net));
    let _ = store::decode(rest, params, &release, u64::MAX / 2);
    // With a valid preamble in front (review of 6.4, L-5): random bytes
    // almost never pass the magic, the network byte and the release's
    // hash, so this is what reaches the checkpoint and header checks. On
    // regtest a random header's work passes half the time.
    let mut kept = store::preamble(net, &release);
    kept.extend_from_slice(rest);
    if let Ok(chain) = store::decode(&kept, params, &release, u64::MAX / 2) {
        assert!(chain.checkpoint().height >= release.height);
    }
    // A restore's resume point (review of 6.4, M-4), its preamble in front
    // and its start read from the bytes. Regtest has no SegWit checkpoint:
    // genesis stands in, so every point is refused in the end (none lies
    // between it and itself), but only after all of it is read.
    let mut resume = store::resume_preamble(net, &release, &release);
    resume.extend_from_slice(rest);
    let start = rest
        .get(..4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let _ = store::decode_resume(&resume, params, &release, &release, start, None);
    let frame = match mode as usize % (COMMANDS.len() + 1) {
        0 => rest.to_vec(),
        i => framed(net, COMMANDS[i - 1], rest),
    };
    let Ok(msg) = decode_frame(net.magic(), &frame) else {
        return;
    };
    match msg {
        NetworkMessage::Headers(headers) => {
            let mut chain = HeaderChain::new(LtcParams::for_network(net), release_checkpoint(net));
            let before = chain.tip_hash();
            if chain.connect(&headers, u64::MAX / 2).is_err() {
                assert_eq!(chain.tip_hash(), before, "a refused batch left a trace");
            }
        }
        NetworkMessage::CFilter(f) => {
            if plausible_filter(&f.filter) {
                let filter = BlockFilter::new(&f.filter);
                let query = [[0u8; 22], [1u8; 22]];
                let _ = filter.match_any(&f.block_hash, query.iter().map(|q| &q[..]));
            }
        }
        NetworkMessage::Block(b) => {
            let _ = b.check_merkle_root() && b.check_witness_commitment();
        }
        _ => {}
    }
});
