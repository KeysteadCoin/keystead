//! Dogecoin through the wallet (ADR 0098 #9-#12; phase 8, DOGE stage 1):
//! the account's first address. Payments, under the one dollar limit, come
//! with signing; the seed never leaves this crate.

use keystead_btc::{DogeAccount, DogeChain, DogecoinNetwork};

use super::{Wallet, WalletError};

fn doge_err(e: impl std::fmt::Display) -> WalletError {
    WalletError::Doge(e.to_string())
}

impl Wallet {
    /// The first receive address of `m/44'/3'/0'` on this network's
    /// Dogecoin network, holding no private key. Refused on mainnet until
    /// DOGE's review.
    pub fn doge_address(&self) -> Result<String, WalletError> {
        let network = DogecoinNetwork::for_keystead(self.params.network).map_err(doge_err)?;
        let account = self
            .root
            .with_seed(DogeAccount::from_seed)
            .map_err(doge_err)?;
        account
            .address(DogeChain::Receive, 0, network)
            .map_err(doge_err)
    }
}

#[cfg(test)]
mod tests {
    use keystead_consensus::Network;

    use crate::keystore::KdfParams;
    use crate::phrase::RecoveryPhrase;
    use crate::Wallet;

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    /// The BIP-39 test phrase gives the vectors' first account
    /// (`tests/vectors/doge_bip44.json`), written for Dogecoin's testnet on
    /// both of Keystead's test networks; mainnet is refused.
    #[test]
    fn the_first_address_comes_from_the_recovery_phrase() {
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        for network in [Network::Testnet, Network::Regtest] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = Wallet::restore(dir.path(), network, &phrase, "a password", FAST).unwrap();
            assert_eq!(
                wallet.doge_address().unwrap(),
                "naxvmcKgLi92MJkVvNBGVPooeJKY4wHDxY"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let wallet =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert!(wallet.doge_address().is_err());
    }
}
