//! Where a `kstd-node` keeps its data by default (ADR 0086 item 10), so
//! the node, `kstd-cli` and `kstd-miner` (which reads the node's RPC
//! token from it) all look in the same place.
//!
//! The per-user application data folder, never the working directory: a
//! folder under the working directory (the old `./data/<network>`) on a
//! non-system drive often lets every account on the PC read it (pentest
//! F-1). Here rather than in the node crate because `kstd-miner` needs it
//! and depends only on this one.
//!
//! - Windows: `%APPDATA%\Keystead\node\<network>`
//! - macOS: `~/Library/Application Support/Keystead/node/<network>`
//! - Linux and the rest: `$XDG_DATA_HOME/keystead/node/<network>`, or
//!   `~/.local/share/keystead/node/<network>`
//!
//! Read from the environment with `std::env` only: the rules are a few
//! lines per platform, not worth a dependency.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The folder a node on `network` (its name: `regtest`, `testnet`,
/// `mainnet`) uses when given no `--datadir`, or `None` if this account's
/// home or application data folder can't be found.
pub fn default_node_dir(network: &str) -> Option<PathBuf> {
    base(|name| std::env::var_os(name)).map(|b| b.join("node").join(network))
}

/// The folder nodes used by default before ADR 0086, relative to the
/// working directory: still read if given with `--datadir`, never moved.
pub fn legacy_node_dir(network: &str) -> PathBuf {
    Path::new("data").join(network)
}

#[cfg(windows)]
fn base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    windows_base(env)
}

#[cfg(target_os = "macos")]
fn base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    macos_base(env)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    xdg_base(env)
}

/// An absolute path from the variable `name`; an empty or relative one is
/// ignored, as the XDG rules say, rather than read against the working
/// directory.
fn absolute(env: &impl Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env(name)?);
    path.is_absolute().then_some(path)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    absolute(&env, "APPDATA")
        .or_else(|| absolute(&env, "USERPROFILE").map(|p| p.join("AppData").join("Roaming")))
        .map(|p| p.join("Keystead"))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    absolute(&env, "HOME").map(|p| {
        p.join("Library")
            .join("Application Support")
            .join("Keystead")
    })
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn xdg_base(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    absolute(&env, "XDG_DATA_HOME")
        .or_else(|| absolute(&env, "HOME").map(|p| p.join(".local").join("share")))
        .map(|p| p.join("keystead"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// An environment holding only `vars`.
    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: BTreeMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |name| vars.get(name).cloned()
    }

    /// A path that is absolute on the platform the test runs on.
    fn root(rest: &str) -> String {
        if cfg!(windows) {
            format!(r"C:\{rest}")
        } else {
            format!("/{rest}")
        }
    }

    #[test]
    fn windows_uses_appdata_then_the_profile() {
        let appdata = root("Users/a/AppData/Roaming");
        assert_eq!(
            windows_base(env(&[("APPDATA", &appdata), ("USERPROFILE", &root("x"))])),
            Some(PathBuf::from(&appdata).join("Keystead"))
        );
        let profile = root("Users/a");
        assert_eq!(
            windows_base(env(&[("USERPROFILE", &profile)])),
            Some(PathBuf::from(&profile).join("AppData/Roaming/Keystead"))
        );
        assert_eq!(windows_base(env(&[("APPDATA", "relative")])), None);
        assert_eq!(windows_base(env(&[])), None);
    }

    #[test]
    fn macos_uses_application_support() {
        let home = root("Users/a");
        assert_eq!(
            macos_base(env(&[("HOME", &home)])),
            Some(PathBuf::from(&home).join("Library/Application Support/Keystead"))
        );
        assert_eq!(macos_base(env(&[("HOME", "")])), None);
    }

    #[test]
    fn linux_uses_xdg_data_home_then_local_share() {
        let xdg = root("data");
        let home = root("home/a");
        assert_eq!(
            xdg_base(env(&[("XDG_DATA_HOME", &xdg), ("HOME", &home)])),
            Some(PathBuf::from(&xdg).join("keystead"))
        );
        // A relative XDG_DATA_HOME is ignored, as the spec says.
        assert_eq!(
            xdg_base(env(&[("XDG_DATA_HOME", "rel"), ("HOME", &home)])),
            Some(PathBuf::from(&home).join(".local/share/keystead"))
        );
        assert_eq!(xdg_base(env(&[])), None);
    }

    #[test]
    fn the_network_folder_is_under_node() {
        if let Some(dir) = default_node_dir("regtest") {
            assert!(dir.ends_with(Path::new("node").join("regtest")), "{dir:?}");
            assert!(dir.is_absolute());
        }
        assert_eq!(legacy_node_dir("testnet"), Path::new("data/testnet"));
    }
}
