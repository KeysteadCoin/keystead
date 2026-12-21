//! The `kstd-miner` config file, written from settings. One writer, used by
//! `kstd-miner init` and by the wallet's "export my settings" (ADR 0016 #7),
//! so the two can never drift apart.

use std::fmt::Write as _;

/// Settings to put in a config file. `None` leaves the line as a commented
/// example.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigFile {
    pub address: Option<String>,
    pub network: String,
    pub threads: Option<usize>,
    pub pause_on_battery: bool,
    pub max_temperature: f32,
}

/// A TOML string value, quoted and escaped.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl ConfigFile {
    /// The commented config file text.
    pub fn to_toml(&self) -> String {
        let mut out = String::from(
            "# kstd-miner settings.\n\
             # Order of precedence: this file, then environment variables (KSTD_...),\n\
             # then command-line flags. Flags win.\n\n\
             # Where your mining rewards are paid. Required. The miner never needs your\n\
             # private keys or wallet file, only this address.\n",
        );
        let _ = writeln!(
            out,
            "address = {}",
            quoted(self.address.as_deref().unwrap_or(""))
        );
        let _ = writeln!(
            out,
            "\n# mainnet, testnet, or regtest\nnetwork = {}",
            quoted(&self.network)
        );
        out.push_str(
            "\n# The node to mine against (solo mining). Leave rpc_url out to use\n\
             # 127.0.0.1 and the network's standard RPC port.\n\
             # rpc_url = \"http://127.0.0.1:39332/\"\n\n\
             # The node's RPC token. Leave out to read it from the node's data directory\n\
             # (by default the node's own: this account's application data folder).\n\
             # rpc_token = \"\"\n\
             # datadir = \"/path/to/node/data\"\n\n\
             # Processor threads to mine with: a number, or \"cores\" for one per\n\
             # physical core (best on a machine given over to mining). Leave out for\n\
             # half of what you have.\n",
        );
        match self.threads {
            Some(threads) => {
                let _ = writeln!(out, "threads = {threads}");
            }
            None => out.push_str("# threads = 4\n"),
        }
        let _ = writeln!(
            out,
            "\n# Safety. Mining pauses on battery power and above this temperature (C).\n\
             pause_on_battery = {}\nmax_temperature = {:.1}",
            self.pause_on_battery, self.max_temperature
        );
        out.push_str(
            "\n# \"text\" or \"json\"\nlog_format = \"text\"\n\n\
             # Read-only status for rig watchdogs, on this computer only. Pause and\n\
             # resume need api_token (at least 16 characters).\n\
             # api = \"127.0.0.1:4068\"\n\
             # api_token = \"\"\n",
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_quoted_safely() {
        assert_eq!(quoted("plain"), "\"plain\"");
        assert_eq!(quoted("a\"b\\c\nd"), "\"a\\\"b\\\\c\\u000Ad\"");
        let text = ConfigFile {
            address: Some("rkstd1abc".into()),
            network: "regtest".into(),
            threads: Some(3),
            pause_on_battery: false,
            max_temperature: 80.0,
        }
        .to_toml();
        assert!(text.contains("address = \"rkstd1abc\"\n"));
        assert!(text.contains("threads = 3\n"));
        assert!(text.contains("pause_on_battery = false\nmax_temperature = 80.0\n"));
    }

    proptest::proptest! {
        /// Whatever the values, the file parses as TOML and gives them back
        /// unchanged: no quote, newline or control character can break out.
        #[test]
        fn always_valid_toml(address in "\\PC*|[\"\\\\\n\r\t\u{7f}]{0,8}", network in ".{0,20}", threads in proptest::option::of(1usize..256)) {
            let text = ConfigFile {
                address: Some(address.clone()),
                network: network.clone(),
                threads,
                pause_on_battery: true,
                max_temperature: 85.0,
            }
            .to_toml();
            let parsed: toml::Table = toml::from_str(&text).unwrap();
            proptest::prop_assert_eq!(parsed["address"].as_str(), Some(address.as_str()));
            proptest::prop_assert_eq!(parsed["network"].as_str(), Some(network.as_str()));
            proptest::prop_assert_eq!(parsed.get("threads").and_then(|t| t.as_integer()), threads.map(|t| t as i64));
        }
    }
}
