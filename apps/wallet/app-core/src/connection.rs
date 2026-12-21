//! How the app reaches the network (ADR 0034): its own full node (the
//! default), or light mode through other people's nodes. Saved in
//! `connection.json` in the network's data folder, beside the wallet
//! folder, and read once at startup; a change applies after a restart.
//!
//! Not secret, and not a security setting the wallet relies on: the light
//! client checks what the nodes send whichever nodes are listed.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::UserError;

pub const CONNECTION_FILE: &str = "connection.json";
/// More nodes than this adds little but connections to keep.
pub const MAX_NODES: usize = 16;
/// "host:port"; longer is no address anyone types.
const MAX_NODE_TEXT: usize = 260;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// The app's own node downloads and checks every block.
    #[default]
    Full,
    /// Headers and filters from other nodes (ADR 0034).
    Light,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Full => "full",
            Mode::Light => "light",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ConnectionSettings {
    pub mode: Mode,
    /// "host:port" each. Light mode's nodes; in full mode, nodes to dial
    /// at startup.
    #[serde(default)]
    pub nodes: Vec<String>,
    /// Full mode: accept connections from other nodes and let them pass
    /// this computer's address on, so new nodes can find it (ADR 0084).
    /// On by default (see the `Default` below); it makes the address public.
    /// A file saved before the setting existed reads as on.
    #[serde(default = "yes")]
    pub accept_connections: bool,
    /// While accepting connections, don't ask the home router to open a
    /// port for them (UPnP, ADR 0113). Off, so asking is the default; it
    /// does nothing while connections aren't accepted.
    #[serde(default)]
    pub upnp_off: bool,
    /// Full mode: count this node in the network page's stats: once a UTC
    /// day it tells a seed server it is online, with a random ID for the
    /// day and its release (docs/design/network-stats.md). On by default
    /// (owner, 2026-12-09); a file saved before the setting existed reads
    /// as on. Advanced mode turns it off.
    #[serde(default = "yes")]
    pub count_in_stats: bool,
}

/// The defaults: this computer's own full node, no list, accepting
/// connections and asking the router for a port (owner 2026-11-20, ADR
/// 0113 addendum; it was off before, ADR 0084), so wallets at home serve
/// the network too. It makes the address public: the Connection settings
/// say so, and turn it off.
impl Default for ConnectionSettings {
    fn default() -> Self {
        ConnectionSettings {
            mode: Mode::default(),
            nodes: Vec::new(),
            accept_connections: true,
            upnp_off: false,
            count_in_stats: true,
        }
    }
}

fn yes() -> bool {
    true
}

impl ConnectionSettings {
    /// The saved settings, or the defaults (full node, no list) when there
    /// are none or the file cannot be read. Falling back to full-node mode
    /// is the safe direction: it trusts no one.
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read(data_dir.join(CONNECTION_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .and_then(|settings| settings.checked().ok())
            .unwrap_or_default()
    }

    /// Checks and saves. The list is tidied (trimmed, duplicates removed).
    pub fn save(self, data_dir: &Path) -> Result<Self, UserError> {
        let settings = self.checked()?;
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(data_dir)
            .and_then(|()| std::fs::write(data_dir.join(CONNECTION_FILE), bytes))
            .map_err(|_| "Could not save the connection settings.".to_string())?;
        Ok(settings)
    }

    pub(crate) fn checked(self) -> Result<Self, UserError> {
        let mut nodes: Vec<String> = Vec::new();
        for text in &self.nodes {
            let node = check_node(text)?;
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        if nodes.len() > MAX_NODES {
            return Err(format!("List at most {MAX_NODES} nodes."));
        }
        if self.mode == Mode::Light && nodes.is_empty() {
            return Err("Light mode needs at least one node to connect to.".into());
        }
        Ok(ConnectionSettings {
            mode: self.mode,
            nodes,
            accept_connections: self.accept_connections,
            upnp_off: self.upnp_off,
            count_in_stats: self.count_in_stats,
        })
    }

    /// The listed nodes' addresses: one per entry, so one name with several
    /// addresses (one operator) never counts as several nodes when the
    /// light client looks for agreement. Names are looked up here, which
    /// can block: call it off the window's thread. An entry that does not
    /// resolve is skipped and returned in the second list. Each found
    /// address comes with its entry: a light wallet pins a node's key by
    /// its entry, not by an address its name happened to resolve to (ADR
    /// 0043).
    pub fn resolve(&self) -> (Vec<(String, SocketAddr)>, Vec<String>) {
        let mut found: Vec<(String, SocketAddr)> = Vec::new();
        let mut failed = Vec::new();
        for node in &self.nodes {
            match node.to_socket_addrs().map(|mut addrs| addrs.next()) {
                Ok(Some(addr)) => {
                    if !found.iter().any(|(_, a)| *a == addr) {
                        found.push((node.clone(), addr));
                    }
                }
                Ok(None) | Err(_) => failed.push(node.clone()),
            }
        }
        (found, failed)
    }
}

/// One node as "host:port": an IP address (IPv6 in brackets) or a name,
/// and a port. Checked by form only; names are looked up at startup.
fn check_node(text: &str) -> Result<String, UserError> {
    let text = text.trim();
    let bad = || {
        format!(
            "\"{}\" is not a node address. Write it as host:port, for example 192.0.2.7:39333.",
            text.chars().take(64).collect::<String>()
        )
    };
    if text.is_empty() || text.len() > MAX_NODE_TEXT {
        return Err(bad());
    }
    if text.parse::<SocketAddr>().is_ok() {
        return Ok(text.to_string());
    }
    let (host, port) = text.rsplit_once(':').ok_or_else(bad)?;
    let port_ok = port.parse::<u16>().is_ok_and(|p| p != 0);
    // A name: letters, digits, '-' and '.', not starting or ending with a
    // dot or dash. (An IP address with a port was handled above.)
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-']);
    if port_ok && host_ok {
        Ok(text.to_string())
    } else {
        Err(bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(mode: Mode, nodes: &[&str]) -> ConnectionSettings {
        ConnectionSettings {
            mode,
            nodes: nodes.iter().map(|s| s.to_string()).collect(),
            accept_connections: false,
            upnp_off: false,
            count_in_stats: true,
        }
    }

    /// Accepting connections, with the router asked, is the default (owner
    /// 2026-11-20, ADR 0113): no file, or one saved before the setting
    /// existed, reads as on; turning it off is kept when saved.
    #[test]
    fn accepting_connections_is_on_unless_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = ConnectionSettings::load(dir.path());
        assert!(fresh.accept_connections && !fresh.upnp_off);
        std::fs::write(
            dir.path().join(CONNECTION_FILE),
            r#"{"mode":"full","nodes":[]}"#,
        )
        .unwrap();
        assert!(ConnectionSettings::load(dir.path()).accept_connections);
        let off = settings(Mode::Full, &[]);
        assert_eq!(off.clone().save(dir.path()).unwrap(), off);
        assert!(!ConnectionSettings::load(dir.path()).accept_connections);
    }

    #[test]
    fn node_addresses_are_checked_by_form() {
        for good in [
            "127.0.0.1:39333",
            "[::1]:39333",
            "node.example.org:39333",
            "a:1",
        ] {
            assert_eq!(check_node(good).unwrap(), good);
        }
        assert_eq!(check_node("  10.0.0.1:5 ").unwrap(), "10.0.0.1:5");
        for bad in [
            "",
            "127.0.0.1",
            "host:0",
            "host:70000",
            ":39333",
            "-host:1",
            "host.:1",
            "ho st:1",
            "http://host:1",
            "::1:39333",
        ] {
            assert!(check_node(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn saved_settings_come_back_tidied() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            ConnectionSettings::load(dir.path()),
            ConnectionSettings::default()
        );
        let saved = settings(Mode::Light, &[" 127.0.0.1:1", "127.0.0.1:1", "b.example:2"])
            .save(dir.path())
            .unwrap();
        assert_eq!(
            saved,
            settings(Mode::Light, &["127.0.0.1:1", "b.example:2"])
        );
        assert_eq!(ConnectionSettings::load(dir.path()), saved);
    }

    #[test]
    fn light_mode_needs_a_node_and_bad_lists_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(settings(Mode::Light, &[]).save(dir.path()).is_err());
        assert!(settings(Mode::Full, &["nope"]).save(dir.path()).is_err());
        let many: Vec<String> = (1..=MAX_NODES + 1)
            .map(|p| format!("10.0.0.1:{p}"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(settings(Mode::Full, &refs).save(dir.path()).is_err());
        // Nothing was written by the refusals.
        assert_eq!(
            ConnectionSettings::load(dir.path()),
            ConnectionSettings::default()
        );
        assert!(settings(Mode::Full, &[]).save(dir.path()).is_ok());
    }

    #[test]
    fn a_damaged_file_means_full_node_mode() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONNECTION_FILE), b"{\"mode\":\"light\"}").unwrap();
        // Light with no nodes cannot run: back to the default.
        assert_eq!(
            ConnectionSettings::load(dir.path()),
            ConnectionSettings::default()
        );
        std::fs::write(dir.path().join(CONNECTION_FILE), b"not json").unwrap();
        assert_eq!(
            ConnectionSettings::load(dir.path()),
            ConnectionSettings::default()
        );
    }
}
