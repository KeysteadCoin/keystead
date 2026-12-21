//! Advanced mode's Node tab (ADR 0032): an in-memory log of what the app
//! did, and a read-only RPC console on the embedded node.
//!
//! The log is written only by the app itself, in fixed wording. It never
//! holds an address, an amount, a transaction ID, a password, a key, a
//! recovery word or an error's own text, and nothing that points at this
//! wallet's transactions on chain (which blocks matched it, which it voted
//! on). It does show when things happened. It lives in memory only, holds
//! at most [`MAX_LOG_LINES`], and is cleared when the wallet locks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use keystead_node::node::{lock, unix_now, Node};
use keystead_node::rpc::call_in_process;
use serde::Serialize;
use serde_json::Value;

use crate::UserError;

/// Lines kept; the oldest go first.
pub const MAX_LOG_LINES: usize = 500;
/// Longest console line accepted.
pub const MAX_CONSOLE_INPUT: usize = 1_000;
/// Most parameters a console command takes.
pub const MAX_CONSOLE_PARAMS: usize = 8;
/// Longest console reply shown; a bigger one is cut, and says so.
pub const MAX_CONSOLE_OUTPUT: usize = 64 * 1024;

/// The node commands the console runs: only ones that read. Anything that
/// sends, mines, connects or stops is refused, so the Send screen, with
/// every safety rule, stays the only way money leaves the wallet. An
/// allowlist, so a command added to the node later is not exposed by
/// accident.
pub const CONSOLE_COMMANDS: &[&str] = &[
    "getblockchaininfo",
    "getblockcount",
    "getbestblockhash",
    "getblockhash",
    "getblock",
    "getblockfilter",
    "gettxout",
    "getrawmempool",
    "getpeerinfo",
    "getnodekey",
    "getstakeinfo",
    "getfundinfo",
];

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Unix seconds.
    pub time: u64,
    pub text: String,
}

/// The app's event log. Text goes in only through the `AppCore` methods
/// that write it, each in fixed wording.
#[derive(Default)]
pub struct ActivityLog {
    lines: Mutex<VecDeque<LogLine>>,
}

impl ActivityLog {
    pub fn push(&self, text: impl Into<String>) {
        let mut lines = lock(&self.lines);
        if lines.len() >= MAX_LOG_LINES {
            lines.pop_front();
        }
        lines.push_back(LogLine {
            time: unix_now(),
            text: text.into(),
        });
    }

    /// Oldest first.
    pub fn lines(&self) -> Vec<LogLine> {
        lock(&self.lines).iter().cloned().collect()
    }

    pub fn clear(&self) {
        lock(&self.lines).clear();
    }
}

/// What the last sync that found something did.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncSummary {
    /// Unix seconds.
    pub time: u64,
    pub height: u64,
    /// Blocks whose filters were checked.
    pub blocks_checked: u64,
    /// Blocks downloaded because their filter matched.
    pub blocks_downloaded: u64,
    /// Blocks undone by a reorganisation.
    pub blocks_undone: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PeerItem {
    pub id: u64,
    pub address: String,
    /// They connected to us.
    pub inbound: bool,
    /// A light wallet or chat app, not a node (ADR 0048).
    pub client: bool,
    /// Their best block when they connected; `None` in light mode, where
    /// the app does not ask.
    pub height_at_connect: Option<u64>,
    /// The key the other side proved on our encrypted connection (ADR
    /// 0040), as a fingerprint: a node's identity (when we connected to it,
    /// or a light wallet's node), or, for one that connected to us, its key
    /// for this connection (a node dialling out, or a wallet, makes a new one
    /// each time). Public: nothing secret.
    pub key: String,
}

/// A public key as the Node tab shows it (the same as `kstd-node` prints).
pub use keystead_transport::fingerprint;

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RelayKey {
    pub relay: String,
    pub key: Option<String>,
}

/// Light mode: a node, as named in Settings, that showed another key than
/// the one pinned (ADR 0043), with the key it showed.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct KeyChangedNode {
    pub node: String,
    pub key: String,
}

/// Light mode's own checking of stakes and votes (header-v4 §4).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StakeCheck {
    /// "verified": every block followed had its votes and stake root
    /// checked here; "work_only": followed after a long time away without
    /// enough independent nodes agreeing (from `work_only_from`), until a
    /// release covers it (§4.5).
    pub label: &'static str,
    pub work_only_from: Option<u64>,
    /// "up_to_date", "heavier_pending" (a heavier branch is waiting for
    /// checks, up to `pending_height`), or "needs_approval" (see
    /// `approval`).
    pub branch: &'static str,
    pub pending_height: Option<u64>,
    pub approval: Option<ForkApproval>,
    /// A period's stake root couldn't be matched with every proof present
    /// (from this height): the chain may follow a rule this version
    /// doesn't know, so the app should be updated (§4.4).
    pub upgrade_from: Option<u64>,
    /// The release's starting checkpoint is over 90 days old (§4.1).
    pub checkpoint_outdated: bool,
    /// Where checking started, if not genesis: the release's checkpoint.
    pub started_from: Option<u64>,
}

/// A reorganisation the user must approve before the client follows it
/// (header-v4 §4.5).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ForkApproval {
    /// The followed block where the branch parts (hex).
    pub fork: String,
    pub fork_height: u64,
    /// The branch's checked tip (hex): approval is for this branch up to
    /// here.
    pub tip: String,
    pub tip_height: u64,
    /// "too_deep" (more than `blocks` below the followed tip) or
    /// "too_far_past_fork" (`blocks` past the fork, where stakes created
    /// on the branch can't be checked).
    pub reason: &'static str,
    pub blocks: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// "full" or "light" (ADR 0034).
    pub mode: &'static str,
    pub network: String,
    pub chain_height: u64,
    pub best_block_hash: String,
    /// Unix seconds.
    pub best_block_time: u64,
    pub wallet_height: u64,
    /// Transactions waiting in the node's queue; `None` in light mode, which
    /// fetches only the wallet's own.
    pub waiting_transactions: Option<usize>,
    pub peers: Vec<PeerItem>,
    /// This node's identity on encrypted connections, which others pin
    /// (full mode only: a light wallet has none to show).
    pub own_key: Option<String>,
    /// Our chat home relays, each with the key its node proved when first
    /// seen (pinned; `None` until then): to compare with what the relay's
    /// operator reads out (`kstd-node` prints it at start).
    pub relay_keys: Vec<RelayKey>,
    /// Light mode: nodes set aside for an hour after sending bad data.
    pub banned_nodes: Vec<String>,
    /// Light mode: nodes that showed another key than the one pinned on
    /// their first connection (ADR 0043), not used until trusted.
    pub key_changed_nodes: Vec<KeyChangedNode>,
    /// Light mode: blocks below the release's checkpoint whose
    /// cancellation was the nodes' word, not checked here (header-v4 §4.2;
    /// their payments show as "possibly cancelled"). Every block above it
    /// is checked by the client itself, so with genesis as the checkpoint
    /// this is always 0.
    pub uncertain_blocks: usize,
    /// Light mode: a node's list of waiting transactions was cut short, so
    /// an incoming payment may not show until it is in a block.
    pub queue_incomplete: bool,
    /// Light mode: what the client checked about stakes and votes itself,
    /// and which branch it follows (header-v4 §4.4, §4.5). `None` in full
    /// mode, which checks everything anyway.
    pub stake_check: Option<StakeCheck>,
    pub last_sync: Option<SyncSummary>,
    /// Why the last sync failed, if it did. Shown on the tab, never logged.
    pub last_sync_error: Option<String>,
}

/// Runs one console line, `method param param …`, on the embedded node.
/// Parameters are read as JSON where they parse (numbers, `true`) and as
/// text otherwise, like `kstd-cli`.
pub fn run_console(node: &Arc<Node>, line: &str) -> Result<String, UserError> {
    if line.chars().count() > MAX_CONSOLE_INPUT {
        return Err(format!(
            "That command is too long (at most {MAX_CONSOLE_INPUT} characters)."
        ));
    }
    let mut words = line.split_whitespace();
    let Some(method) = words.next() else {
        return Err("Type a command, for example getblockchaininfo.".into());
    };
    if !CONSOLE_COMMANDS.contains(&method) {
        // Never echo the input back: show the list instead.
        return Err(format!(
            "That command is not available here. The console only reads from the node; \
             payments go through Send money. Available: {}.",
            CONSOLE_COMMANDS.join(", ")
        ));
    }
    let params: Vec<Value> = words
        .map(|word| serde_json::from_str(word).unwrap_or_else(|_| Value::String(word.into())))
        .collect();
    if params.len() > MAX_CONSOLE_PARAMS {
        return Err(format!("At most {MAX_CONSOLE_PARAMS} parameters."));
    }
    let reply = call_in_process(node, method, &params).map_err(|e| e.message)?;
    let text = serde_json::to_string_pretty(&reply).map_err(|e| e.to_string())?;
    Ok(cap_output(text))
}

/// Cuts a reply to [`MAX_CONSOLE_OUTPUT`] bytes, on a character boundary,
/// and says so.
fn cap_output(mut text: String) -> String {
    if text.len() > MAX_CONSOLE_OUTPUT {
        let mut cut = MAX_CONSOLE_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (cut: the reply is longer than 64 KB)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_replies_are_cut_on_a_character_boundary() {
        assert_eq!(cap_output("short".into()), "short");
        // A three-byte character straddles the limit.
        let text = format!("{}€€", "x".repeat(MAX_CONSOLE_OUTPUT - 1));
        let cut = cap_output(text);
        assert!(cut.starts_with(&"x".repeat(MAX_CONSOLE_OUTPUT - 1)));
        assert!(!cut.contains('€'));
        assert!(cut.ends_with("(cut: the reply is longer than 64 KB)"));
    }

    #[test]
    fn the_log_keeps_only_the_newest_lines() {
        let log = ActivityLog::default();
        for i in 0..MAX_LOG_LINES + 10 {
            log.push(format!("line {i}"));
        }
        let lines = log.lines();
        assert_eq!(lines.len(), MAX_LOG_LINES);
        assert_eq!(lines[0].text, "line 10");
        assert_eq!(
            lines.last().unwrap().text,
            format!("line {}", MAX_LOG_LINES + 9)
        );
    }
}
