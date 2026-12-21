//! Which network the wallet runs (owner, 2026-12-19: 1.0.0 is the mainnet
//! wallet). Here, not in the Tauri shell, so its tests run with app-core's.

use keystead_consensus::Network;

/// The network for these command-line arguments and `KEYSTEAD_NETWORK`
/// value (owner, 2026-12-19: 1.0.0 is the mainnet wallet):
///
/// - `--testnet`, `--network <name>` or `--network=<name>` on the command
///   line (a launcher or shortcut) wins, then `KEYSTEAD_NETWORK`;
/// - with neither, **mainnet** in a release build and regtest in a
///   development build (ADR 0083);
/// - a choice that names no network (`--network tesnet`, say) gives
///   testnet, never mainnet: a typo must not put someone who asked for a
///   test network on the one with real money.
///
/// Each network keeps its own data folder (`<app data>\<network>`), so a
/// testnet wallet and a mainnet one never share files.
pub fn network_choice(args: &[String], env: Option<&str>, debug: bool) -> Network {
    let mut asked: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--testnet" {
            asked = Some("testnet");
        } else if a == "--network" {
            asked = Some(args.get(i + 1).map(String::as_str).unwrap_or(""));
            i += 1;
        } else if let Some(name) = a.strip_prefix("--network=") {
            asked = Some(name);
        }
        i += 1;
    }
    match asked.or(env.filter(|e| !e.is_empty())) {
        Some(name) => {
            Network::from_name(&name.trim().to_ascii_lowercase()).unwrap_or(Network::Testnet)
        }
        None if debug => Network::Regtest,
        None => Network::Mainnet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 1.0.0 is the mainnet wallet: a release build with no choice runs
    /// mainnet; a development build regtest.
    #[test]
    fn with_no_choice_a_release_runs_mainnet() {
        assert_eq!(network_choice(&[], None, false), Network::Mainnet);
        assert_eq!(network_choice(&[], Some(""), false), Network::Mainnet);
        assert_eq!(network_choice(&[], None, true), Network::Regtest);
        assert_eq!(
            network_choice(&args(&["--other"]), None, false),
            Network::Mainnet
        );
    }

    /// Testnet by explicit choice: a flag (a launcher) or the variable.
    #[test]
    fn testnet_is_an_explicit_choice() {
        for a in [
            args(&["--testnet"]),
            args(&["--network", "testnet"]),
            args(&["--network=testnet"]),
            args(&["--network", "TESTNET"]),
        ] {
            assert_eq!(network_choice(&a, None, false), Network::Testnet, "{a:?}");
        }
        assert_eq!(
            network_choice(&[], Some("testnet"), false),
            Network::Testnet
        );
        // The command line wins over the variable.
        assert_eq!(
            network_choice(&args(&["--testnet"]), Some("mainnet"), false),
            Network::Testnet
        );
        assert_eq!(
            network_choice(&args(&["--network", "mainnet"]), Some("testnet"), false),
            Network::Mainnet
        );
        assert_eq!(
            network_choice(&[], Some("regtest"), false),
            Network::Regtest
        );
    }

    /// A choice that names no network gives testnet, never mainnet.
    #[test]
    fn a_mistyped_choice_never_lands_on_mainnet() {
        assert_eq!(
            network_choice(&args(&["--network", "tesnet"]), None, false),
            Network::Testnet
        );
        assert_eq!(
            network_choice(&args(&["--network"]), None, false),
            Network::Testnet
        );
        assert_eq!(
            network_choice(&args(&["--network="]), None, false),
            Network::Testnet
        );
        assert_eq!(network_choice(&[], Some("mainet"), false), Network::Testnet);
    }
}
