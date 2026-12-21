//! Litecoin's network and addresses (phase 8: LTC).
//!
//! Litecoin shares Bitcoin's keys, BIP84 and SegWit scripts, so the account
//! is [`crate::Bip84Account`] with [`Coin::Litecoin`] (coin type 2 on
//! mainnet, 1 on test networks) and a payment's output script is the same
//! bytes as on Bitcoin. Only how an address is written differs: bech32 with
//! `ltc` / `tltc` / `rltc`, and base58 with Litecoin's own version bytes.
//! rust-bitcoin knows only Bitcoin's prefixes, so they are handled here,
//! with the bech32 and base58 code rust-bitcoin itself is built on.
//!
//! Litecoin syncs through its own compact-filter light client
//! ([`crate::ltc_sync`], ADR 0092). On Keystead mainnet it stays refused
//! until [`LTC_MAINNET_ENABLED`] is turned on in the code.

use std::str::FromStr;

use bitcoin::bech32::{segwit, Fe32, Hrp};
use bitcoin::hashes::Hash;
use bitcoin::{
    base58, BlockHash, PubkeyHash, ScriptBuf, ScriptHash, WitnessProgram, WitnessVersion,
};
use keystead_consensus::Network;

use crate::network::Coin;

// DECISION (a mainnet gate): Litecoin on Keystead mainnet. Off until the
// owner's dust tests on Litecoin mainnet pass (a small receive, a send and
// a speed-up with real litecoin, after 6.4's restore and kept headers are
// reviewed). Turning this one constant on is all it takes: wallet-core's
// account and swap check and the app's switch all ask `ltc_network_for`.
// Mainnet's peer rule (three agreeing strangers), DNS seeds, checkpoints
// and price sources are already in place.
pub const LTC_MAINNET_ENABLED: bool = false;

/// Litecoin isn't open on this Keystead network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LtcNetworkError {
    #[error("Litecoin isn't available on the main network yet")]
    NotOnMainnetYet,
}

/// The Litecoin network for a Keystead network, if Litecoin may run there:
/// mainnet is refused while [`LTC_MAINNET_ENABLED`] is off.
pub fn ltc_network_for(network: Network) -> Result<LitecoinNetwork, LtcNetworkError> {
    ltc_network_with(network, LTC_MAINNET_ENABLED)
}

/// [`ltc_network_for`] with the switch given (tests of both settings).
pub fn ltc_network_with(
    network: Network,
    mainnet_on: bool,
) -> Result<LitecoinNetwork, LtcNetworkError> {
    match network {
        Network::Mainnet if !mainnet_on => Err(LtcNetworkError::NotOnMainnetYet),
        other => Ok(LitecoinNetwork::for_keystead(other)),
    }
}

/// The Litecoin network a Keystead network uses: mainnet with mainnet only,
/// so no development build can touch real litecoin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LitecoinNetwork {
    Mainnet,
    /// Litecoin's public test network (testnet4 in Litecoin Core).
    Testnet,
    Regtest,
}

impl LitecoinNetwork {
    pub fn for_keystead(network: Network) -> Self {
        match network {
            Network::Mainnet => LitecoinNetwork::Mainnet,
            Network::Testnet => LitecoinNetwork::Testnet,
            Network::Regtest => LitecoinNetwork::Regtest,
        }
    }

    /// The hash of the network's first block, which a wallet's chain is
    /// anchored to (BDK's `genesis_hash`, since rust-bitcoin only knows
    /// Bitcoin's). Pinned by a test that rebuilds each from its header;
    /// their scrypt work was checked against the target as well.
    pub fn genesis_hash(self) -> BlockHash {
        let hex = match self {
            LitecoinNetwork::Mainnet => {
                "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2"
            }
            LitecoinNetwork::Testnet => {
                "4966625a4b2851d9fdee139e56211a0d88575f59ed816ff5e6a63deb4e3e29a0"
            }
            LitecoinNetwork::Regtest => {
                "530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9"
            }
        };
        // Constant, valid 64-digit hex: parsing can't fail.
        BlockHash::from_str(hex).unwrap_or_else(|_| BlockHash::all_zeros())
    }

    /// The bech32 prefix of SegWit addresses (BIP-173 as Litecoin uses it).
    pub fn hrp(self) -> Hrp {
        // Constant, valid prefixes: parsing can't fail.
        let text = match self {
            LitecoinNetwork::Mainnet => "ltc",
            LitecoinNetwork::Testnet => "tltc",
            LitecoinNetwork::Regtest => "rltc",
        };
        Hrp::parse_unchecked(text)
    }

    /// Base58 version bytes: pay-to-pubkey-hash and pay-to-script-hash
    /// (`L`/`M` on mainnet, `m`-`n`/`Q` on the test networks). The old `3`
    /// (and test `2`) script-hash prefix Litecoin once shared with Bitcoin
    /// is refused: a Bitcoin address pasted here would pass as Litecoin, so
    /// Litecoin retired it for exactly that reason. The test networks'
    /// pay-to-pubkey-hash byte (0x6f, `m`/`n`) is Bitcoin's too and can't be
    /// told apart; test coins only (see [`crate::network::coin_type_of`]).
    fn base58_versions(self) -> (u8, u8) {
        match self {
            LitecoinNetwork::Mainnet => (0x30, 0x32),
            LitecoinNetwork::Testnet | LitecoinNetwork::Regtest => (0x6f, 0x3a),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LitecoinAddressError {
    #[error("this is a Keystead (KSTD) address, not a Litecoin address")]
    KeysteadAddress,
    #[error("this is a Bitcoin address, not a Litecoin address")]
    BitcoinAddress,
    #[error("not a valid Litecoin address (wrong format or checksum)")]
    Invalid,
    #[error("this Litecoin address is for another network")]
    WrongNetwork,
}

/// The address of `script` on `network`, for showing and sharing. `None`
/// for a script with no standard address (a data output).
pub fn ltc_address(script: &ScriptBuf, network: LitecoinNetwork) -> Option<String> {
    if let Some(version) = script.witness_version() {
        let program = &script.as_bytes()[2..];
        let fe = Fe32::try_from(version.to_num()).ok()?;
        return segwit::encode(network.hrp(), fe, program).ok();
    }
    let (p2pkh, p2sh) = network.base58_versions();
    if script.is_p2pkh() {
        let mut data = vec![p2pkh];
        data.extend_from_slice(&script.as_bytes()[3..23]);
        return Some(base58::encode_check(&data));
    }
    if script.is_p2sh() {
        let mut data = vec![p2sh];
        data.extend_from_slice(&script.as_bytes()[2..22]);
        return Some(base58::encode_check(&data));
    }
    None
}

/// Parses `text` as a Litecoin address on `network` and returns the output
/// script it pays. Whitespace around it is ignored; a Keystead or Bitcoin
/// address, another Litecoin network's, or a typo is refused, each with its
/// own reason (multi-asset-wallet.md: refuse cross-chain sends).
pub fn parse_ltc_address(
    text: &str,
    network: LitecoinNetwork,
) -> Result<ScriptBuf, LitecoinAddressError> {
    let text = text.trim();
    if is_keystead_address(text) {
        return Err(LitecoinAddressError::KeysteadAddress);
    }
    if let Ok((hrp, version, program)) = segwit::decode(text) {
        let ours = [
            LitecoinNetwork::Mainnet,
            LitecoinNetwork::Testnet,
            LitecoinNetwork::Regtest,
        ];
        return match ours.iter().find(|n| n.hrp() == hrp) {
            Some(n) if *n == network => {
                let version = WitnessVersion::try_from(version.to_u8())
                    .map_err(|_| LitecoinAddressError::Invalid)?;
                let program = WitnessProgram::new(version, &program)
                    .map_err(|_| LitecoinAddressError::Invalid)?;
                Ok(ScriptBuf::new_witness_program(&program))
            }
            Some(_) => Err(LitecoinAddressError::WrongNetwork),
            None if ["bc", "tb", "bcrt"].contains(&hrp.to_lowercase().as_str()) => {
                Err(LitecoinAddressError::BitcoinAddress)
            }
            None => Err(LitecoinAddressError::Invalid),
        };
    }
    let data = base58::decode_check(text).map_err(|_| LitecoinAddressError::Invalid)?;
    let (version, hash) = match data.as_slice() {
        [version, hash @ ..] if hash.len() == 20 => (*version, hash),
        _ => return Err(LitecoinAddressError::Invalid),
    };
    let (p2pkh, p2sh) = network.base58_versions();
    if version == p2pkh {
        let hash = PubkeyHash::from_slice(hash).map_err(|_| LitecoinAddressError::Invalid)?;
        return Ok(ScriptBuf::new_p2pkh(&hash));
    }
    if version == p2sh {
        let hash = ScriptHash::from_slice(hash).map_err(|_| LitecoinAddressError::Invalid)?;
        return Ok(ScriptBuf::new_p2sh(&hash));
    }
    // Bitcoin's `1...` and `3...` (and the test networks' `2...`): refused
    // as Bitcoin's, since sending to one could pay the wrong chain.
    if [0x00, 0x05, 0xc4].contains(&version) {
        return Err(LitecoinAddressError::BitcoinAddress);
    }
    let any_litecoin = [
        LitecoinNetwork::Mainnet,
        LitecoinNetwork::Testnet,
        LitecoinNetwork::Regtest,
    ]
    .iter()
    .any(|n| {
        let (pkh, sh) = n.base58_versions();
        version == pkh || version == sh
    });
    Err(if any_litecoin {
        LitecoinAddressError::WrongNetwork
    } else {
        LitecoinAddressError::Invalid
    })
}

fn is_keystead_address(text: &str) -> bool {
    Network::ALL
        .iter()
        .any(|n| keystead_common::address::decode(n.params().hrp, text).is_ok())
}

/// Litecoin's coin, for [`crate::Bip84Account::from_seed_for`].
pub const COIN: Coin = Coin::Litecoin;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{AccountSigner, Bip84Account, SEED_LEN};
    use bitcoin::bip32::DerivationPath;
    use bitcoin::block::{Header, Version};
    use bitcoin::secp256k1::Secp256k1;
    use bitcoin::{CompactTarget, CompressedPublicKey, TxMerkleNode};

    /// `tests/vectors/ltc_bip84.json`, from a separate Python
    /// implementation that first reproduces BIP84's Bitcoin vectors.
    const VECTORS: &str = include_str!("../../../tests/vectors/ltc_bip84.json");

    fn seed(mnemonic: &str) -> [u8; SEED_LEN] {
        bip39::Mnemonic::parse(mnemonic).unwrap().to_seed("")
    }

    /// Litecoin's mainnet gate: mainnet waits for the switch; the test networks
    /// never do.
    #[test]
    fn mainnet_is_refused_until_the_switch_is_on() {
        let expected = if LTC_MAINNET_ENABLED {
            Ok(LitecoinNetwork::Mainnet)
        } else {
            Err(LtcNetworkError::NotOnMainnetYet)
        };
        assert_eq!(ltc_network_for(Network::Mainnet), expected);
        for on in [false, true] {
            assert_eq!(
                ltc_network_with(Network::Testnet, on),
                Ok(LitecoinNetwork::Testnet)
            );
            assert_eq!(
                ltc_network_with(Network::Regtest, on),
                Ok(LitecoinNetwork::Regtest)
            );
        }
        assert_eq!(
            ltc_network_with(Network::Mainnet, false),
            Err(LtcNetworkError::NotOnMainnetYet)
        );
        assert_eq!(
            ltc_network_with(Network::Mainnet, true),
            Ok(LitecoinNetwork::Mainnet)
        );
    }

    #[test]
    fn litecoin_bip84_vectors() {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let seed = seed(v["mnemonic"].as_str().unwrap());
        let secp = Secp256k1::new();
        for (name, keystead) in [
            ("mainnet", Network::Mainnet),
            ("testnet", Network::Testnet),
            ("regtest", Network::Regtest),
        ] {
            let net = LitecoinNetwork::for_keystead(keystead);
            let part = &v[name];
            assert_eq!(net.hrp().as_str(), part["hrp"].as_str().unwrap());
            let account = Bip84Account::from_seed_for(&seed, keystead, COIN).unwrap();
            let signer = AccountSigner::from_seed_for(&seed, keystead, COIN).unwrap();
            let coin = part["coin_type"].as_u64().unwrap();
            assert_eq!(account.path().to_string(), format!("84'/{coin}'/0'"));
            for case in part["addresses"].as_array().unwrap() {
                let path = DerivationPath::from_str(case["path"].as_str().unwrap()).unwrap();
                let key = signer
                    .key_for(&(account.master_fingerprint(), path), &secp)
                    .unwrap()
                    .unwrap();
                let pk = CompressedPublicKey::from_private_key(&secp, &key).unwrap();
                assert_eq!(pk.to_string(), case["pubkey"].as_str().unwrap(), "{name}");
                let script = ScriptBuf::new_p2wpkh(&pk.wpubkey_hash());
                let address = case["address"].as_str().unwrap();
                assert_eq!(ltc_address(&script, net).unwrap(), address, "{name}");
                assert_eq!(parse_ltc_address(address, net).unwrap(), script, "{name}");
            }
        }
    }

    /// Each network's genesis hash rebuilt from its header (Litecoin Core's
    /// chainparams: one coinbase, the same merkle root on every network).
    #[test]
    fn genesis_hashes_match_their_headers() {
        let merkle = TxMerkleNode::from_str(
            "97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9",
        )
        .unwrap();
        for (net, time, bits, nonce) in [
            (
                LitecoinNetwork::Mainnet,
                1_317_972_665,
                0x1e0f_fff0,
                2_084_524_493,
            ),
            (
                LitecoinNetwork::Testnet,
                1_486_949_366,
                0x1e0f_fff0,
                293_345,
            ),
            (LitecoinNetwork::Regtest, 1_296_688_602, 0x207f_ffff, 0),
        ] {
            let header = Header {
                version: Version::ONE,
                prev_blockhash: BlockHash::all_zeros(),
                merkle_root: merkle,
                time,
                bits: CompactTarget::from_consensus(bits),
                nonce,
            };
            assert_eq!(header.block_hash(), net.genesis_hash(), "{net:?}");
        }
        assert_ne!(
            LitecoinNetwork::Mainnet.genesis_hash(),
            bitcoin::constants::genesis_block(bitcoin::Network::Bitcoin).block_hash()
        );
    }

    /// On mainnet a Litecoin signer answers only Litecoin's account: never
    /// Bitcoin's keys from the same phrase, and the reverse. On the test
    /// networks both coins use coin type 1, so the keys are the same (the
    /// standard for test coins); this pins that too, so a change is seen.
    #[test]
    fn litecoin_and_bitcoin_keys_never_mix_on_mainnet() {
        let seed = seed("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about");
        for test in [Network::Testnet, Network::Regtest] {
            assert_eq!(
                Bip84Account::from_seed(&seed, test).unwrap().xpub(),
                Bip84Account::from_seed_for(&seed, test, COIN)
                    .unwrap()
                    .xpub(),
                "{test:?}"
            );
        }
        let secp = Secp256k1::new();
        let ltc = AccountSigner::from_seed_for(&seed, Network::Mainnet, COIN).unwrap();
        let btc = AccountSigner::from_seed(&seed, Network::Mainnet).unwrap();
        let fp = Bip84Account::from_seed(&seed, Network::Mainnet)
            .unwrap()
            .master_fingerprint();
        let ask = |s: &AccountSigner, path: &str| {
            s.key_for(&(fp, DerivationPath::from_str(path).unwrap()), &secp)
                .unwrap()
        };
        assert!(ask(&ltc, "m/84'/2'/0'/0/0").is_some());
        assert!(ask(&ltc, "m/84'/0'/0'/0/0").is_none());
        assert!(ask(&btc, "m/84'/2'/0'/0/0").is_none());
        assert_ne!(
            Bip84Account::from_seed(&seed, Network::Mainnet)
                .unwrap()
                .xpub(),
            Bip84Account::from_seed_for(&seed, Network::Mainnet, COIN)
                .unwrap()
                .xpub()
        );
    }

    #[test]
    fn other_chains_networks_and_typos_are_refused() {
        let main = LitecoinNetwork::Mainnet;
        let good = "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh";
        assert!(parse_ltc_address(&format!("  {good}\n"), main).is_ok());
        assert_eq!(
            parse_ltc_address(good, LitecoinNetwork::Testnet),
            Err(LitecoinAddressError::WrongNetwork)
        );
        // Bitcoin's own addresses: bech32 (either case) and legacy.
        for btc in [
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "BC1QCR8TE4KR609GCAWUTMRZA0J4XV80JY8Z306FYU",
            "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
        ] {
            assert_eq!(
                parse_ltc_address(btc, main),
                Err(LitecoinAddressError::BitcoinAddress),
                "{btc}"
            );
        }
        // A Keystead address of each network.
        for network in Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(
                parse_ltc_address(&kstd, main),
                Err(LitecoinAddressError::KeysteadAddress)
            );
        }
        // A one-character typo, Ethereum, empty, two addresses.
        for bad in [
            "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wj",
            "0x52908400098527886E0F7030069857D2E4169EE7",
            "",
            "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh",
        ] {
            assert_eq!(
                parse_ltc_address(bad, main),
                Err(LitecoinAddressError::Invalid),
                "{bad}"
            );
        }
    }

    /// Legacy `L` and `M` addresses, as exchanges still hand out, round-trip
    /// on mainnet and are refused on the test networks. The old `3` prefix,
    /// shared with Bitcoin, is refused as a Bitcoin address.
    #[test]
    fn legacy_addresses_round_trip() {
        let hash = [9u8; 20];
        let p2pkh = ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array(hash));
        let p2sh = ScriptBuf::new_p2sh(&ScriptHash::from_byte_array(hash));
        let l = ltc_address(&p2pkh, LitecoinNetwork::Mainnet).unwrap();
        let m = ltc_address(&p2sh, LitecoinNetwork::Mainnet).unwrap();
        assert!(l.starts_with('L') && m.starts_with('M'), "{l} {m}");
        assert_eq!(
            parse_ltc_address(&l, LitecoinNetwork::Mainnet).unwrap(),
            p2pkh
        );
        assert_eq!(
            parse_ltc_address(&m, LitecoinNetwork::Mainnet).unwrap(),
            p2sh
        );
        let mut old = vec![0x05];
        old.extend_from_slice(&hash);
        let three = base58::encode_check(&old);
        assert!(three.starts_with('3'));
        assert_eq!(
            parse_ltc_address(&three, LitecoinNetwork::Mainnet),
            Err(LitecoinAddressError::BitcoinAddress)
        );
        assert_eq!(
            parse_ltc_address(&l, LitecoinNetwork::Testnet),
            Err(LitecoinAddressError::WrongNetwork)
        );
        // A data output has no address.
        assert_eq!(
            ltc_address(
                &ScriptBuf::new_op_return([1u8; 4]),
                LitecoinNetwork::Mainnet
            ),
            None
        );
    }
}
