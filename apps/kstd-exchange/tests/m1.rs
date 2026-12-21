//! M1: the published address vectors through the adapter's own derivation,
//! and the seed, the index and the two first methods end to end.

use keystead_consensus::Network;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{HdRoot, RecoveryPhrase};
use kstd_exchange::addresses::{derive, Chain};
use kstd_exchange::methods::{self, Ctx};
use kstd_exchange::status::Policy;
use kstd_exchange::{seed, state::State};

/// Deliberately weak key stretching so tests are quick.
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const PASSWORD: &str = "a long enough test password";

fn network(name: &str) -> Network {
    Network::from_name(name).unwrap()
}

/// Every vector of `docs/exchange/address-vectors.json`, whose values a
/// separate implementation re-derives (`tools/exchange/check_address_vectors.py`).
#[test]
fn the_published_vectors_come_out_of_the_adapter() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/exchange/address-vectors.json"
    );
    let vectors: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(vectors.len(), 16);
    for v in vectors {
        let net = network(v["network"].as_str().unwrap());
        let root = HdRoot::new(
            &RecoveryPhrase::parse(v["phrase"].as_str().unwrap()).unwrap(),
            net,
        );
        let path = v["path"].as_str().unwrap();
        let mut parts = path.rsplit('/');
        let index: u32 = parts.next().unwrap().parse().unwrap();
        let chain = Chain::from_number(parts.next().unwrap().parse().unwrap()).unwrap();
        let d = derive(&root, chain, index).unwrap();
        assert_eq!(hex::encode(d.pubkey), v["pubkey"], "{path}");
        assert_eq!(hex::encode(d.lock.0), v["lock_hash"], "{path}");
        assert_eq!(d.address, v["address"], "{path}");
    }
}

fn ctx<'a>(state: &'a State, root: Option<&'a HdRoot>, net: Network) -> Ctx<'a> {
    Ctx {
        state,
        root,
        network: net,
        policy: Policy::for_network(net),
        limits: kstd_exchange::withdraw::Limits::default(),
        node: None,
        now: 1,
    }
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

#[test]
fn a_seed_is_made_once_unlocked_with_its_password_and_never_replaced() {
    let tmp = private_dir();
    let net = Network::Regtest;
    let dir = tmp.path().join(net.name());
    std::fs::create_dir_all(&dir).unwrap();
    // A short password is refused for a hot wallet.
    assert!(seed::init(&dir, net, "short pass", FAST).is_err());
    let phrase = seed::init(&dir, net, PASSWORD, FAST).unwrap();
    assert_eq!(phrase.word_count(), 12);
    // Never replaced, by init or import.
    assert!(seed::init(&dir, net, PASSWORD, FAST)
        .unwrap_err()
        .to_string()
        .contains("never replaces"));
    let words = phrase.words().join(" ");
    assert!(seed::import(&dir, net, &words, PASSWORD, FAST).is_err());
    // Wrong password, and the wrong network, refused.
    assert!(seed::unlock(&dir, net, "another long password!").is_err());
    assert!(seed::unlock(&dir, Network::Testnet, PASSWORD).is_err());
    let root = seed::unlock(&dir, net, PASSWORD).unwrap();
    let expected = HdRoot::new(&phrase, net);
    assert_eq!(
        derive(&root, Chain::Deposit, 5).unwrap(),
        derive(&expected, Chain::Deposit, 5).unwrap()
    );
}

#[test]
fn an_imported_phrase_gives_its_vector_addresses() {
    let tmp = private_dir();
    let net = Network::Testnet;
    let dir = tmp.path().join(net.name());
    std::fs::create_dir_all(&dir).unwrap();
    let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    assert!(seed::import(&dir, net, "not a phrase", PASSWORD, FAST).is_err());
    seed::import(&dir, net, words, PASSWORD, FAST).unwrap();
    let root = seed::unlock(&dir, net, PASSWORD).unwrap();
    let state = State::open(&dir, &root).unwrap();
    // The vectors' testnet deposit addresses, in order, as getnewaddress gives them.
    let a0 = methods::getnewaddress(&ctx(&state, Some(&root), net), "user-17").unwrap();
    let a1 = methods::getnewaddress(&ctx(&state, Some(&root), net), "user-18").unwrap();
    assert_eq!(
        a0,
        "tkstd1qquzrxlz4c5jf3tfc6q8pn86gj78s7ygha2jf7scz02tp380eanrgkpjcac"
    );
    assert_eq!(
        a1,
        "tkstd1qpghgxmpm00zd5fg9lh6nsyxak76fgyrwf0ts6429gst8000mn6lxvucypx"
    );

    // validateaddress: ours with its label; someone else's; another
    // network's; garbage.
    let v = methods::validateaddress(&ctx(&state, None, net), a1.as_str().unwrap()).unwrap();
    assert_eq!(
        (v["isvalid"].as_bool(), v["ismine"].as_bool()),
        (Some(true), Some(true))
    );
    assert_eq!(v["label"], "user-18");
    let other = methods::validateaddress(
        &ctx(&state, None, net),
        "tkstd1qrguxqw3ktmqhz3lc2z373clweuqqmwwtwqv5wqs0uem92679cnhc82uzm9",
    )
    .unwrap();
    assert_eq!(
        (other["isvalid"].as_bool(), other["ismine"].as_bool()),
        (Some(true), Some(false))
    );
    let mainnet = methods::validateaddress(
        &ctx(&state, None, net),
        "kstd1qqpmx8phunuy2aew7sydute5f3d329tmu5utl4fs4wq6h822qhn2jmsjjj2",
    )
    .unwrap();
    assert_eq!(mainnet["isvalid"], false);
    assert!(mainnet["error"].as_str().unwrap().contains("mainnet"));
    assert_eq!(
        methods::validateaddress(&ctx(&state, None, net), "nonsense").unwrap()["isvalid"],
        false
    );

    // A label with a control character is refused, and nothing is used up.
    assert!(methods::getnewaddress(&ctx(&state, Some(&root), net), "bad\nlabel").is_err());
    assert_eq!(state.addresses(Chain::Deposit).unwrap().len(), 2);

    // The index, reopened, carries on from the next index; and a database
    // of another seed is refused.
    drop(state);
    let state = State::open(&dir, &root).unwrap();
    let a2 = methods::getnewaddress(&ctx(&state, Some(&root), net), "").unwrap();
    assert_eq!(
        a2,
        "tkstd1qpzvrayy345e5y0g67tst9hhxlhm0s5hmthq4yjc88c7edfu44s9w6e7wu5"
    );
    let other_root = HdRoot::new(&RecoveryPhrase::generate().unwrap(), net);
    assert!(State::open(&dir, &other_root)
        .unwrap_err()
        .to_string()
        .contains("another seed"));
    // Read without the seed, and refused for another network.
    assert_eq!(
        State::open_index(&dir, net, false)
            .unwrap()
            .addresses(Chain::Deposit)
            .unwrap()
            .len(),
        3
    );
    assert!(State::open_index(&dir, Network::Mainnet, false).is_err());
}

/// A mistyped recovery word is reported by its place, never echoed (the
/// words are the seed, and errors reach logs; review M6).
#[test]
fn a_mistyped_recovery_word_is_named_by_its_place_only() {
    let tmp = private_dir();
    let dir = tmp.path().join("ex");
    std::fs::create_dir_all(&dir).unwrap();
    let typo = "legal winner thank year wave sausage worth usefull legal winner thank yellow";
    let err = seed::import(&dir, Network::Regtest, typo, PASSWORD, FAST)
        .unwrap_err()
        .to_string();
    assert!(err.contains("word 8"), "{err}");
    assert!(!err.contains("usefull") && !err.contains("useful"), "{err}");
}

/// A keystore others can open is refused at unlock, with the fix, even in a
/// private folder (one moved in keeps its own access list; review M6).
#[test]
fn a_keystore_others_can_open_is_refused() {
    let tmp = private_dir();
    let net = Network::Regtest;
    let dir = tmp.path().join("ex");
    std::fs::create_dir_all(&dir).unwrap();
    seed::init(&dir, net, PASSWORD, FAST).unwrap();
    let path = seed::keystore_path(&dir, net);
    assert!(keystead_wallet_core::private_file::is_private(&path).unwrap());
    // The same bytes, as a file without an access list of its own (as one
    // copied or moved in from elsewhere might be).
    let elsewhere = tempfile::tempdir().unwrap();
    let copy = elsewhere.path().join("copy.json");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&copy, &path).unwrap();
    // (On Unix a copy keeps the 0600 mode, so there it stays private.)
    #[cfg(windows)]
    assert!(!keystead_wallet_core::private_file::is_private(&path).unwrap());
    if keystead_wallet_core::private_file::is_private(&path).unwrap() {
        return;
    }
    let err = seed::unlock(&dir, net, PASSWORD)
        .err()
        .expect("refused")
        .to_string();
    assert!(err.contains("can be opened by other accounts"), "{err}");
}
