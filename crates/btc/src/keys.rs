//! BIP84 keys from the wallet's recovery seed.
//!
//! One recovery phrase covers every asset (multi-asset-wallet.md, ADR
//! 0011). wallet-core turns the BIP-39 phrase into its 64-byte seed; this
//! module takes that seed and derives the native SegWit account
//! `m/84'/coin'/0'` (coin 0 on mainnet, 1 on test networks), exactly as
//! BIP84 specifies, so the same 12 words restore these coins in any BIP84
//! wallet.
//!
//! Two halves, kept apart on purpose:
//! - [`Bip84Account`] is public: the account xpub and the master key's
//!   fingerprint. It is what the BDK wallet stores and syncs with, so the
//!   wallet file never holds a private key.
//! - [`AccountSigner`] holds the account's private key only for as long as
//!   one signing takes, is redacted in `Debug`, and wipes itself on drop.

use bitcoin::bip32::{ChainCode, ChildNumber, DerivationPath, Fingerprint, KeySource, Xpriv, Xpub};
use bitcoin::psbt::{GetKey, KeyRequest};
use bitcoin::secp256k1::{Secp256k1, Signing};
use bitcoin::{NetworkKind, PrivateKey};
use keystead_consensus::Network;

use crate::network::{bitcoin_network, coin_type_of, Coin};

/// Length of a BIP-39 seed: what wallet-core's recovery phrase produces.
pub const SEED_LEN: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("could not derive a Bitcoin key from the recovery seed")]
    Derivation,
}

/// BIP84 purpose number.
const PURPOSE: u32 = 84;
/// Only account 0 is used, as in every mainstream BIP84 wallet; restoring
/// elsewhere then needs no account discovery.
const ACCOUNT: u32 = 0;

/// Bitcoin's `m/84'/coin'/0'` for this network.
pub fn account_path(network: Network) -> DerivationPath {
    account_path_of(Coin::Bitcoin, network)
}

/// `m/84'/coin'/0'` for `coin` on this network.
pub fn account_path_of(coin: Coin, network: Network) -> DerivationPath {
    DerivationPath::from(vec![
        ChildNumber::Hardened { index: PURPOSE },
        ChildNumber::Hardened {
            index: coin_type_of(coin, network),
        },
        ChildNumber::Hardened { index: ACCOUNT },
    ])
}

fn network_kind(network: Network) -> NetworkKind {
    NetworkKind::from(bitcoin_network(network))
}

/// An extended private key that wipes its secret and chain code on drop.
///
/// `Xpriv` is `Copy`, so the library may make copies we cannot reach (for
/// example inside `derive_priv`); this wipes the copies we own. The same
/// limit applies to wallet-core's keys and is noted in the design doc.
struct SecretXpriv(Xpriv);

impl Drop for SecretXpriv {
    fn drop(&mut self) {
        self.0.private_key.non_secure_erase();
        self.0.chain_code = ChainCode::from([0u8; 32]);
    }
}

/// Derives the account key, wiping the master key before returning.
fn derive_account(
    seed: &[u8; SEED_LEN],
    network: Network,
    coin: Coin,
) -> Result<(SecretXpriv, Fingerprint), KeyError> {
    let secp = Secp256k1::signing_only();
    let master = SecretXpriv(
        Xpriv::new_master(network_kind(network), seed).map_err(|_| KeyError::Derivation)?,
    );
    let fingerprint = master.0.fingerprint(&secp);
    let account = SecretXpriv(
        master
            .0
            .derive_priv(&secp, &account_path_of(coin, network))
            .map_err(|_| KeyError::Derivation)?,
    );
    Ok((account, fingerprint))
}

/// The public half of the wallet's BIP84 account. Holds no secret: safe to
/// store, log and pass to the interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bip84Account {
    network: Network,
    coin: Coin,
    master_fingerprint: Fingerprint,
    xpub: Xpub,
}

impl Bip84Account {
    /// The Bitcoin account.
    pub fn from_seed(seed: &[u8; SEED_LEN], network: Network) -> Result<Self, KeyError> {
        Self::from_seed_for(seed, network, Coin::Bitcoin)
    }

    /// The account for `coin` (Bitcoin or Litecoin).
    pub fn from_seed_for(
        seed: &[u8; SEED_LEN],
        network: Network,
        coin: Coin,
    ) -> Result<Self, KeyError> {
        let (account, master_fingerprint) = derive_account(seed, network, coin)?;
        let secp = Secp256k1::signing_only();
        Ok(Bip84Account {
            network,
            coin,
            master_fingerprint,
            xpub: Xpub::from_priv(&secp, &account.0),
        })
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn coin(&self) -> Coin {
        self.coin
    }

    pub fn master_fingerprint(&self) -> Fingerprint {
        self.master_fingerprint
    }

    /// The account xpub (`xpub?` on mainnet, `tpub?` on test networks).
    pub fn xpub(&self) -> &Xpub {
        &self.xpub
    }

    pub fn path(&self) -> DerivationPath {
        account_path_of(self.coin, self.network)
    }

    /// The receive (`/0/*`) and change (`/1/*`) output descriptors, public
    /// keys only, with the key origin so a signer can find its keys. These
    /// are also the standard BTC descriptor export (multi-asset-wallet.md).
    pub fn descriptors(&self) -> (String, String) {
        let one = |chain: u32| {
            format!(
                "wpkh([{}/{PURPOSE}'/{}'/{ACCOUNT}']{}/{chain}/*)",
                self.master_fingerprint,
                coin_type_of(self.coin, self.network),
                self.xpub,
            )
        };
        (one(0), one(1))
    }
}

/// Signs for the BIP84 account, and nothing else.
///
/// It answers a PSBT's key request only for `m/84'/coin'/0'/{0,1}/i` under
/// this seed's master fingerprint, so a PSBT naming any other path (another
/// asset's keys, a hardened index) gets no signature.
pub(crate) struct AccountSigner {
    account: SecretXpriv,
    master_fingerprint: Fingerprint,
    path: DerivationPath,
}

impl std::fmt::Debug for AccountSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountSigner(<redacted>)")
    }
}

impl AccountSigner {
    /// The Bitcoin signer (tests; the wallet always names its coin).
    #[cfg(test)]
    pub(crate) fn from_seed(seed: &[u8; SEED_LEN], network: Network) -> Result<Self, KeyError> {
        Self::from_seed_for(seed, network, Coin::Bitcoin)
    }

    /// The signer for `coin`'s account: it answers only that account's
    /// paths, so on mainnet a Litecoin signer never signs with a Bitcoin
    /// key. (On test networks both coins use coin type 1, so their test
    /// keys are the same: see [`crate::network::coin_type_of`].)
    pub(crate) fn from_seed_for(
        seed: &[u8; SEED_LEN],
        network: Network,
        coin: Coin,
    ) -> Result<Self, KeyError> {
        let (account, master_fingerprint) = derive_account(seed, network, coin)?;
        Ok(AccountSigner {
            account,
            master_fingerprint,
            path: account_path_of(coin, network),
        })
    }

    /// The private key at `chain/index` under the account, if the request
    /// is for one of this account's receive or change keys.
    pub(crate) fn key_for<C: Signing>(
        &self,
        source: &KeySource,
        secp: &Secp256k1<C>,
    ) -> Result<Option<PrivateKey>, KeyError> {
        let (fingerprint, full) = source;
        if *fingerprint != self.master_fingerprint {
            return Ok(None);
        }
        let full: &[ChildNumber] = full.as_ref();
        let prefix: &[ChildNumber] = self.path.as_ref();
        let rest = match full.strip_prefix(prefix) {
            Some(rest) => rest,
            None => return Ok(None),
        };
        match rest {
            [ChildNumber::Normal { index: chain }, ChildNumber::Normal { .. }]
                if *chain == 0 || *chain == 1 =>
            {
                let child = SecretXpriv(
                    self.account
                        .0
                        .derive_priv(secp, &DerivationPath::from(rest.to_vec()))
                        .map_err(|_| KeyError::Derivation)?,
                );
                Ok(Some(child.0.to_priv()))
            }
            _ => Ok(None),
        }
    }
}

impl GetKey for AccountSigner {
    type Error = KeyError;

    fn get_key<C: Signing>(
        &self,
        key_request: KeyRequest,
        secp: &Secp256k1<C>,
    ) -> Result<Option<PrivateKey>, Self::Error> {
        match key_request {
            KeyRequest::Bip32(source) => self.key_for(&source, secp),
            // BDK fills in BIP-32 origins for every input it builds; any
            // other request is not for this wallet.
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::base58;
    use bitcoin::{Address, CompressedPublicKey};
    use std::str::FromStr;

    /// The BIP84 test vectors' mnemonic ("abandon" x11, "about").
    const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn seed() -> [u8; SEED_LEN] {
        bip39::Mnemonic::parse(MNEMONIC).unwrap().to_seed("")
    }

    /// BIP84 writes extended keys with SLIP-132 `zpub`/`zprv` version bytes;
    /// rust-bitcoin uses `xpub`/`xprv`. Same key, different 4-byte prefix.
    fn swap_version(s: &str, version: [u8; 4]) -> String {
        let mut raw = base58::decode_check(s).unwrap();
        raw[..4].copy_from_slice(&version);
        base58::encode_check(&raw)
    }

    #[test]
    fn bip84_official_test_vectors() {
        let seed = seed();
        let account = Bip84Account::from_seed(&seed, Network::Mainnet).unwrap();
        // Account 0 xpub, m/84'/0'/0'.
        let zpub = "zpub6rFR7y4Q2AijBEqTUquhVz398htDFrtymD9xYYfG1m4wAcvPhXNfE3EfH1r1ADqtfSdVCToUG868RvUUkgDKf31mGDtKsAYz2oz2AGutZYs";
        let expected = Xpub::from_str(&swap_version(zpub, [0x04, 0x88, 0xB2, 0x1E])).unwrap();
        assert_eq!(*account.xpub(), expected);

        // Account 0 xprv.
        let zprv = "zprvAdG4iTXWBoARxkkzNpNh8r6Qag3irQB8PzEMkAFeTRXxHpbF9z4QgEvBRmfvqWvGp42t42nvgGpNgYSJA9iefm1yYNZKEm7z6qUWCroSQnE";
        let expected = Xpriv::from_str(&swap_version(zprv, [0x04, 0x88, 0xAD, 0xE4])).unwrap();
        let (derived, _) = derive_account(&seed, Network::Mainnet, Coin::Bitcoin).unwrap();
        assert_eq!(derived.0, expected);

        // The three addresses: private key, public key, address.
        let signer = AccountSigner::from_seed(&seed, Network::Mainnet).unwrap();
        let secp = Secp256k1::new();
        let cases = [
            (
                "m/84'/0'/0'/0/0",
                "KyZpNDKnfs94vbrwhJneDi77V6jF64PWPF8x5cdJb8ifgg2DUc9d",
                "0330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c",
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            ),
            (
                "m/84'/0'/0'/0/1",
                "Kxpf5b8p3qX56DKEe5NqWbNUP9MnqoRFzZwHRtsFqhzuvUJsYZCy",
                "03e775fd51f0dfb8cd865d9ff1cca2a158cf651fe997fdc9fee9c1d3b5e995ea77",
                "bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g",
            ),
            (
                "m/84'/0'/0'/1/0",
                "KxuoxufJL5csa1Wieb2kp29VNdn92Us8CoaUG3aGtPtcF3AzeXvF",
                "03025324888e429ab8e3dbaf1f7802648b9cd01e9b418485c5fa4c1b9b5700e1a6",
                "bc1q8c6fshw2dlwun7ekn9qwf37cu2rn755upcp6el",
            ),
        ];
        for (path, wif, pubkey, address) in cases {
            let source = (
                account.master_fingerprint(),
                DerivationPath::from_str(path).unwrap(),
            );
            let key = signer.key_for(&source, &secp).unwrap().unwrap();
            assert_eq!(key.to_wif(), wif);
            let pk = CompressedPublicKey::from_private_key(&secp, &key).unwrap();
            assert_eq!(pk.to_string(), pubkey);
            let addr = Address::p2wpkh(&pk, bitcoin::Network::Bitcoin);
            assert_eq!(addr.to_string(), address);
        }
    }

    #[test]
    fn descriptors_carry_the_key_origin() {
        let account = Bip84Account::from_seed(&seed(), Network::Mainnet).unwrap();
        let (receive, change) = account.descriptors();
        let fp = account.master_fingerprint().to_string();
        assert_eq!(fp, "73c5da0a"); // the BIP-32 fingerprint of this seed
        assert!(receive.starts_with("wpkh([73c5da0a/84'/0'/0']xpub"));
        assert!(receive.ends_with("/0/*)"));
        assert!(change.ends_with("/1/*)"));
        let test = Bip84Account::from_seed(&seed(), Network::Regtest).unwrap();
        assert!(test
            .descriptors()
            .0
            .starts_with("wpkh([73c5da0a/84'/1'/0']tpub"));
    }

    #[test]
    fn signer_refuses_paths_outside_the_account() {
        let seed = seed();
        let account = Bip84Account::from_seed(&seed, Network::Regtest).unwrap();
        let signer = AccountSigner::from_seed(&seed, Network::Regtest).unwrap();
        let secp = Secp256k1::new();
        let fp = account.master_fingerprint();
        let ask = |fp: Fingerprint, path: &str| {
            signer
                .key_for(&(fp, DerivationPath::from_str(path).unwrap()), &secp)
                .unwrap()
        };
        assert!(ask(fp, "m/84'/1'/0'/0/5").is_some());
        assert!(ask(fp, "m/84'/1'/0'/1/5").is_some());
        // Mainnet coin type on a test network, another account, another
        // purpose, a third chain, a hardened leaf, too short, too long.
        for path in [
            "m/84'/0'/0'/0/0",
            "m/84'/1'/1'/0/0",
            "m/44'/1'/0'/0/0",
            "m/84'/1'/0'/2/0",
            "m/84'/1'/0'/0/0'",
            "m/84'/1'/0'/0",
            "m/84'/1'/0'/0/0/0",
        ] {
            assert!(ask(fp, path).is_none(), "{path}");
        }
        // Another seed's fingerprint.
        assert!(ask(Fingerprint::from([1, 2, 3, 4]), "m/84'/1'/0'/0/0").is_none());
        assert_eq!(format!("{signer:?}"), "AccountSigner(<redacted>)");
    }

    #[test]
    fn test_networks_never_share_keys_with_mainnet() {
        let seed = seed();
        let main = Bip84Account::from_seed(&seed, Network::Mainnet).unwrap();
        let test = Bip84Account::from_seed(&seed, Network::Testnet).unwrap();
        assert_ne!(main.xpub().public_key, test.xpub().public_key);
        assert_eq!(
            Bip84Account::from_seed(&seed, Network::Regtest)
                .unwrap()
                .xpub()
                .public_key,
            test.xpub().public_key
        );
    }
}
