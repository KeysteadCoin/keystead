//! Against the real stagenet nodes: run by hand, never in CI (it needs the
//! internet and outside servers).
//!
//! `cargo test -p keystead-xmr --test live_stagenet -- --ignored --nocapture`

use keystead_xmr::{
    default_nodes, fee_rate, gone, parse_address, plan_payment, publish, sign_planned, ChainSource,
    MoneroNetwork, Node, Priority, ScanState, Step, XmrAccount, XmrKeys,
};

#[test]
#[ignore = "talks to the real Monero stagenet nodes"]
fn scans_the_newest_blocks_with_two_operators_agreeing() {
    let nodes: Vec<Node> = default_nodes(MoneroNetwork::Stagenet)
        .iter()
        .map(|n| Node::public(n, MoneroNetwork::Stagenet).expect("a stagenet node"))
        .collect();
    let sources: Vec<&dyn ChainSource> = nodes.iter().map(|n| n as &dyn ChainSource).collect();
    let tip = sources
        .iter()
        .find_map(|s| s.tip().ok())
        .expect("a node answers");
    // The BIP-39 test phrase's account (ADR 0059's vectors).
    let seed = bip39::Mnemonic::parse(
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
    )
    .unwrap()
    .to_seed("");
    let keys = XmrKeys::from_seed(&seed).unwrap();
    let mut state = ScanState::new(tip.saturating_sub(60));
    let mut scanned = 0;
    for _ in 0..20 {
        match state.step(&keys, &sources).unwrap() {
            Step::Scanned { from, to } => {
                println!("scanned {from}..={to}");
                scanned += to - from + 1;
            }
            Step::UpToDate { tip } => {
                println!("up to date at {tip}");
                break;
            }
            other => println!("{other:?}"),
        }
    }
    assert!(scanned > 0);
    println!(
        "outputs {}, balance {:?}",
        state.outputs.len(),
        state.balance()
    );
}

/// What sending asks of the nodes, answered by the real ones: a fee rate
/// two operators agree on, the whole chain's output distribution (the
/// largest answer, under its own cap) the same from two operators, and a
/// transaction no node has called gone.
#[test]
#[ignore = "talks to the real Monero stagenet nodes"]
fn sending_s_questions_are_answered_by_two_operators() {
    let nodes: Vec<Node> = default_nodes(MoneroNetwork::Stagenet)
        .iter()
        .map(|n| Node::public(n, MoneroNetwork::Stagenet).expect("a stagenet node"))
        .collect();
    let sources: Vec<&dyn ChainSource> = nodes.iter().map(|n| n as &dyn ChainSource).collect();
    let rate = fee_rate(&sources, Priority::Normal).expect("two operators give close fee rates");
    println!("fee per weight {}", rate.per_weight());
    let tip = sources.iter().find_map(|s| s.tip().ok()).unwrap();
    let at = tip.saturating_sub(20);
    let mut answers = Vec::new();
    for s in &sources {
        match s.output_distribution(at) {
            Ok(d) => {
                println!("{}: {} entries, last {:?}", s.operator(), d.len(), d.last());
                answers.push(d);
            }
            Err(e) => println!("{}: {e}", s.operator()),
        }
        if answers.len() == 2 {
            break;
        }
    }
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0], answers[1]);
    for s in &sources {
        println!("{} knows_tx: {:?}", s.operator(), s.knows_tx(&[0x5a; 32]));
    }
    assert!(gone(&sources, &[0x5a; 32], None));
}

/// Two throwaway stagenet wallets for [`pays_between_two_wallets`]: their
/// phrases go only to `.env.xmr-live` at the repository root (git-ignored,
/// never printed); their addresses are printed, A's to fund from a
/// stagenet faucet. An existing file is kept.
#[test]
#[ignore = "makes the live wallets; run by hand"]
fn make_live_wallets() {
    let path = live_file();
    if !path.exists() {
        let nodes = nodes();
        let sources = refs(&nodes);
        let tip = sources
            .iter()
            .find_map(|s| s.tip().ok())
            .expect("a node answers");
        let phrase = || {
            let mut entropy = [0u8; 16];
            rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut entropy);
            bip39::Mnemonic::from_entropy(&entropy).unwrap().to_string()
        };
        let text = format!(
            "KEYSTEAD_XMR_LIVE_A={}\nKEYSTEAD_XMR_LIVE_B={}\nKEYSTEAD_XMR_LIVE_FROM={}\n",
            phrase(),
            phrase(),
            tip.saturating_sub(20)
        );
        std::fs::write(&path, text).unwrap();
    }
    let live = Live::read();
    println!("A (fund this): {}", live.address(&live.a));
    println!("B: {}", live.address(&live.b));
    println!("scanning from block {}", live.from);
}

/// XMR stage 4's live check: wallet A pays 0.005 XMR to wallet B through the
/// real nodes; A sees its payment spent in a block and B sees the money
/// come in. Needs `.env.xmr-live` ([`make_live_wallets`]) and A funded.
#[test]
#[ignore = "pays real stagenet XMR between two wallets; run by hand"]
fn pays_between_two_wallets() {
    const AMOUNT: u64 = 5_000_000_000;
    let live = Live::read();
    let nodes = nodes();
    let sources = refs(&nodes);
    let a_keys = XmrKeys::from_seed(&live.a).unwrap();
    let b_keys = XmrKeys::from_seed(&live.b).unwrap();
    let mut a = ScanState::new(live.from);
    let mut b = ScanState::new(live.from);
    catch_up(&mut a, &a_keys, &sources);
    println!("A: {:?}", a.balance());
    assert!(
        a.balance().spendable >= AMOUNT + AMOUNT / 5,
        "fund A ({}) with at least 0.006 stagenet XMR and wait 10 blocks",
        live.address(&live.a)
    );
    let to = parse_address(&live.address(&live.b), MoneroNetwork::Stagenet).unwrap();
    let rate = fee_rate(&sources, Priority::Normal).unwrap();
    println!("fee per weight {}", rate.per_weight());
    let plan = plan_payment(&mut a, &sources, AMOUNT, Priority::Normal).unwrap();
    let signed = sign_planned(&a_keys, plan, &to, AMOUNT).unwrap();
    println!("signed {} (fee {})", hex::encode(signed.hash), signed.fee);
    keystead_xmr::mark_pending(&mut a, &signed, 0).unwrap();
    let took = publish(&sources, &signed.bytes()).unwrap();
    println!("taken by {took:?}");
    assert!(!took.is_empty());
    assert!(!gone(&sources, &signed.hash, None), "the nodes have it");
    // Mined in a block or two (two minutes each), then B's 10-block lock
    // doesn't matter: seen is enough here.
    for round in 0..30 {
        std::thread::sleep(std::time::Duration::from_secs(60));
        catch_up(&mut a, &a_keys, &sources);
        catch_up(&mut b, &b_keys, &sources);
        let spent = a
            .outputs
            .iter()
            .any(|o| o.spent.is_some_and(|(tx, _)| tx == signed.hash));
        let got: u64 = b.outputs.iter().map(|o| o.amount).sum();
        println!("minute {}: A spent {spent}, B got {got}", round + 1);
        if spent && got == AMOUNT {
            println!("A now {:?}, B {:?}", a.balance(), b.balance());
            return;
        }
    }
    panic!("not seen in a block within 30 minutes");
}

/// Wallet A's and B's balances, as the scan finds them now.
#[test]
#[ignore = "reads the live wallets' balances; run by hand"]
fn live_wallet_balances() {
    let live = Live::read();
    let nodes = nodes();
    let sources = refs(&nodes);
    for (name, seed) in [("A", &live.a), ("B", &live.b)] {
        let keys = XmrKeys::from_seed(seed).unwrap();
        let mut state = ScanState::new(live.from);
        catch_up(&mut state, &keys, &sources);
        println!(
            "{name}: {:?} at block {:?}, {} outputs",
            state.balance(),
            state.verified_tip(),
            state.outputs.len()
        );
    }
}

fn nodes() -> Vec<Node> {
    default_nodes(MoneroNetwork::Stagenet)
        .iter()
        .map(|n| Node::public(n, MoneroNetwork::Stagenet).expect("a stagenet node"))
        .collect()
}

fn refs(nodes: &[Node]) -> Vec<&dyn ChainSource> {
    nodes.iter().map(|n| n as &dyn ChainSource).collect()
}

fn catch_up(state: &mut ScanState, keys: &XmrKeys, sources: &[&dyn ChainSource]) {
    for _ in 0..500 {
        match state.step(keys, sources) {
            Ok(Step::UpToDate { .. }) => return,
            Ok(_) => {}
            Err(e) => {
                println!("scan: {e}");
                return;
            }
        }
    }
}

fn live_file() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env.xmr-live")
}

struct Live {
    a: [u8; 64],
    b: [u8; 64],
    from: u64,
}

impl Live {
    fn read() -> Live {
        let text = std::fs::read_to_string(live_file()).expect("run make_live_wallets first");
        let get = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_else(|| panic!("{key} missing"))
                .trim()
                .to_string()
        };
        let seed = |key: &str| bip39::Mnemonic::parse(get(key)).unwrap().to_seed("");
        Live {
            a: seed("KEYSTEAD_XMR_LIVE_A"),
            b: seed("KEYSTEAD_XMR_LIVE_B"),
            from: get("KEYSTEAD_XMR_LIVE_FROM").parse().unwrap(),
        }
    }

    fn address(&self, seed: &[u8; 64]) -> String {
        XmrAccount::from_seed(seed)
            .unwrap()
            .primary_address(MoneroNetwork::Stagenet)
    }
}

/// Mainnet's pinned public nodes (PENDING #87, option (d)): each
/// reached over HTTPS with its pinned key, two operators agreeing on a
/// recent block; the same node with a wrong pin is refused. Read-only: no
/// keys, no coins.
#[test]
#[ignore = "talks to the real Monero mainnet nodes"]
fn mainnet_pinned_nodes_answer_and_a_wrong_pin_is_refused() {
    use keystead_xmr::NodeInfo;
    let list = default_nodes(MoneroNetwork::Mainnet);
    let nodes: Vec<Node> = list
        .iter()
        .map(|n| Node::public(n, MoneroNetwork::Mainnet).expect("a pinned node"))
        .collect();
    let mut tips = Vec::new();
    for n in &nodes {
        match n.tip() {
            Ok(tip) => {
                println!("{}: tip {tip}", n.operator());
                tips.push((n, tip));
            }
            Err(e) => println!("{}: {e}", n.operator()),
        }
    }
    assert!(tips.len() >= 2, "two operators answer over pinned HTTPS");
    let low = tips.iter().map(|(_, t)| *t).min().unwrap() - 10;
    let a = tips[0].0.block_hash(low).unwrap();
    let b = tips[1].0.block_hash(low).unwrap();
    assert_eq!(a, b, "two operators agree on block {low}");

    // A wrong pin, as after a renewal with a new key: refused without the
    // fallback; accepted through the node's real Let's Encrypt chain with
    // it (owner, 2026-12-18).
    let wrong = NodeInfo {
        pins: &[[0x42; 32]],
        fallback: keystead_xmr::node::Fallback::None,
        ..list[0].clone()
    };
    let refused = Node::public(&wrong, MoneroNetwork::Mainnet).unwrap();
    let err = refused.tip().expect_err("a key not pinned is refused");
    println!("wrong pin, no fallback: {err}");
    let renewed = NodeInfo {
        fallback: keystead_xmr::node::Fallback::LetsEncrypt,
        ..wrong
    };
    let kept = Node::public(&renewed, MoneroNetwork::Mainnet).unwrap();
    let tip = kept
        .tip()
        .expect("a Let's Encrypt chain for the node's own name passes");
    println!("wrong pin, Let's Encrypt fallback: tip {tip}");
}

/// Restore timing on mainnet (Block 3): how fast the wallet scans real
/// mainnet blocks through the pinned nodes, two operators agreeing, with
/// the BIP-39 test phrase's view key (it owns nothing). Read-only. Prints
/// blocks a second and what a restore from a week, a month and a year back
/// would take at that pace. `XMR_TIME_BLOCKS` sets how many (default 2,000).
#[test]
#[ignore = "talks to the real Monero mainnet nodes; run by hand"]
fn mainnet_scan_timing() {
    let nodes: Vec<Node> = default_nodes(MoneroNetwork::Mainnet)
        .iter()
        .map(|n| Node::public(n, MoneroNetwork::Mainnet).expect("a pinned node"))
        .collect();
    let sources: Vec<&dyn ChainSource> = nodes.iter().map(|n| n as &dyn ChainSource).collect();
    let tip = sources
        .iter()
        .find_map(|s| s.tip().ok())
        .expect("a node answers");
    let blocks: u64 = std::env::var("XMR_TIME_BLOCKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000);
    let seed = bip39::Mnemonic::parse(
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
    )
    .unwrap()
    .to_seed("");
    let keys = XmrKeys::from_seed(&seed).unwrap();
    let start = tip.saturating_sub(blocks);
    let mut state = ScanState::new(start);
    let began = std::time::Instant::now();
    let mut scanned = 0u64;
    while scanned < blocks {
        match state.step(&keys, &sources) {
            Ok(Step::Scanned { from, to }) => scanned += to - from + 1,
            Ok(Step::UpToDate { .. }) => break,
            Ok(other) => println!("{other:?}"),
            Err(e) => panic!("scan: {e}"),
        }
    }
    let secs = began.elapsed().as_secs_f64();
    let rate = scanned as f64 / secs;
    println!("mainnet: {scanned} blocks from {start} in {secs:.0} s, {rate:.1} blocks/s");
    for (what, n) in [
        ("a week", 5_040.0),
        ("a month", 21_600.0),
        ("a year", 262_800.0),
    ] {
        println!(
            "restore from {what} back: about {:.0} minutes",
            n / rate / 60.0
        );
    }
    assert!(scanned > 0);
}
