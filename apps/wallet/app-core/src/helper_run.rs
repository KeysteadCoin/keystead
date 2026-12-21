//! Creating and running a helper node from the wallet (owner, 2026-12-09;
//! `docs/design/helper-node-ui.md` Screen 2, `helper-create-mock.html`).
//!
//! - **Expectations first:** a helper earns only while it runs; it needs a
//!   machine that stays on and a self-stake of at least the chain's minimum
//!   (about `clamp(0.05% of the coins issued, 100, 10,000)` KSTD). The
//!   minimum and the concentration cap come from the chain.
//! - **Two transactions, each through the usual approval:** the self-stake
//!   (an ordinary stake of this wallet whose block votes the helper's key
//!   signs), then the register record (signed by the helper's key, paid by
//!   this wallet). A register counts stake of any age; the helper turns
//!   active once that stake is old enough, at an epoch boundary.
//! - **Where it runs:** on this computer (the key kept in the wallet's
//!   encrypted database, helper mode on while the app is open and the
//!   wallet unlocked), or on a server (a sealed key file with the
//!   operator's password, ADR 0109 #75; the wallet opens it only to sign
//!   a record and never exports a plain key).
//! - **No registration fee** and **no chat-relay bundling** (owner,
//!   2026-12-09). Commission: the operator's own choice, 0% to the
//!   consensus cap of 10%, never filled in for them.
//! - Mainnet: nothing until delegation opens there (ADR 0116), and the
//!   screen says when (planned at block 20,160).
//!
//! The key never crosses to the page: only its public half, as hex.

use std::path::{Path, PathBuf};

use keystead_common::{address, Amount};
use keystead_consensus::delegation::{min_self_stake, NodeAction, NodeKey};
use keystead_consensus::{LockHash, Network};
use keystead_node::node::lock;
use keystead_wallet_core::service_key::ServiceKey;
use keystead_wallet_core::{commission_bp, HelperTerms, PreparedNodeRecord};
use serde::{Deserialize, Serialize};

use crate::{
    say, AppCore, Approval, Approver, Reachability, UserError, NOT_APPROVED_SEND, NOT_SHOWN,
};

/// What this wallet remembers about its helper (not secret: the key is in
/// the encrypted database, or the operator's sealed file).
const HELPER_FILE: &str = "helper.json";
/// Mainnet's planned opening for helpers, while its `delegation_height`
/// isn't set yet (before mainnet; ADR 0036's stake-voting start).
pub const MAINNET_HELPERS_PLANNED_AT: u64 = 20_160;
/// ADR 0057: a commission increase waits this many epochs (or the
/// unstaking period, if longer). Mirrors consensus' rule, which decides.
const COMMISSION_DELAY_EPOCHS: u64 = 7;

/// Where the helper runs.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunsOn {
    /// This computer, while the app is open.
    ThisComputer,
    /// A server running `kstd-node --service-node` with a sealed key file.
    Server,
}

/// What a wallet that lost its helper's key is told (review M1).
const KEY_LOST: &str = "This wallet doesn't hold the key your helper node was registered with \
     (it was restored, or made again, in this folder). The helper can't run or be changed \
     from here; its delegators' votes are missed until it is replaced.";

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelperFile {
    runs_on: RunsOn,
    /// Public node key, hex.
    node_key: String,
    /// The sealed key file, for a server helper (the wallet opens it only
    /// to sign a record).
    key_file: Option<PathBuf>,
    /// Where commission is paid (lock hash, hex): a fresh address of this
    /// wallet by default, so what arrives there is the commission.
    payout_lock: Option<String>,
}

/// This wallet's own helper, as the dashboard shows it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MyHelper {
    pub key: String,
    pub runs_on: RunsOn,
    /// "staking" (self-stake sent or waiting to be old enough), "ready to
    /// register", or the chain's status: "starting", "working",
    /// "degraded", "not working", "retiring".
    pub stage: String,
    pub registered: bool,
    pub name: String,
    pub commission_percent: Option<String>,
    pub pending_commission_percent: Option<String>,
    pub pending_commission_from: Option<u64>,
    /// ✓ verified from the chain.
    pub self_stake: String,
    pub delegations: u32,
    pub delegated: String,
    pub seats: u32,
    pub carried: u32,
    pub claimed: String,
    pub cap: String,
    /// Commission received at the helper's payout address, when that's an
    /// address of this wallet (counted from blocks this wallet checked).
    pub commission_earned: Option<String>,
    /// Reported by this computer's own node (not verifiable by others).
    pub running_here: bool,
    pub uptime_secs: Option<u64>,
    pub had_peer_percent: Option<u32>,
    pub votes_signed: Option<u64>,
    pub reachable: Option<bool>,
    /// The record number the next record must carry.
    pub next_seq: u32,
}

/// What the "Run a helper node" screen shows.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HelperSetup {
    pub available: bool,
    pub reason: Option<String>,
    /// Mainnet before delegation opens: the block helpers open at, and
    /// about how many seconds until then (60 s a block).
    pub opens_at: Option<u64>,
    pub opens_in_secs: Option<u64>,
    pub min_self_stake: String,
    pub cap: String,
    pub active_helpers: u32,
    /// What this wallet can stake now.
    pub spendable: String,
    pub reachability: Reachability,
    pub mine: Option<MyHelper>,
}

/// A record built and waiting for its confirm step.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HelperRecordPreview {
    /// "register", "update" or "retire".
    pub action: String,
    pub name: Option<String>,
    pub commission_percent: Option<String>,
    pub fee: String,
    /// For a commission change: the block it applies from (a rise waits,
    /// ADR 0057; a cut applies at the next epoch boundary).
    pub commission_from: Option<u64>,
}

fn bp_text(bp: u16) -> String {
    format!("{}.{:02}", bp / 100, bp % 100)
}

/// The first epoch boundary at or after `height`.
fn boundary_at_or_after(height: u64, epoch: u64) -> u64 {
    height.div_ceil(epoch).saturating_mul(epoch)
}

/// When a commission change in a record mined at `height` applies:
/// consensus' rule (ADR 0057), mirrored for the preview.
pub fn commission_from(height: u64, old_bp: u16, new_bp: u16, epoch: u64, unbonding: u64) -> u64 {
    if new_bp <= old_bp {
        return boundary_at_or_after(height.saturating_add(1), epoch);
    }
    let end = (height - height % epoch).saturating_add(epoch);
    let delay = COMMISSION_DELAY_EPOCHS.saturating_mul(epoch).max(unbonding);
    boundary_at_or_after(end.saturating_add(delay), epoch)
}

impl AppCore {
    fn helper_file(&self) -> Option<HelperFile> {
        std::fs::read(self.wallet_dir.join(HELPER_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }

    pub(crate) fn save_helper_file(&self, file: &HelperFile) -> Result<(), UserError> {
        let bytes = serde_json::to_vec_pretty(file).map_err(say)?;
        std::fs::write(self.wallet_dir.join(HELPER_FILE), bytes)
            .map_err(|_| "Couldn't save the helper's settings.".to_string())
    }

    /// Why this wallet can't run a helper now, if it can't.
    fn helper_refused(&self) -> Option<(String, Option<u64>)> {
        if self.is_light() {
            return Some((
                "A helper node needs the built-in node. Turn light mode off in Settings to run one."
                    .into(),
                None,
            ));
        }
        let height = self
            .node()
            .ok()
            .map(|n| lock(&n.chain).height())
            .unwrap_or(0);
        let opens = match self.params.delegation_height {
            u64::MAX if self.network == Network::Mainnet => MAINNET_HELPERS_PLANNED_AT,
            u64::MAX => return Some(("Helper nodes aren't open on this network.".into(), None)),
            h => h,
        };
        if height.saturating_add(1) < opens || self.params.delegation_height == u64::MAX {
            return Some((
                format!("Helper nodes open at block {opens}. Until then nothing can be registered or run."),
                Some(opens),
            ));
        }
        None
    }

    /// The "Run a helper node" screen: expectations, the chain's minimum and
    /// cap, this computer's reachability, and this wallet's helper if any.
    pub fn helper_setup(&self) -> Result<HelperSetup, UserError> {
        let reachability = self.reachability();
        let refused = self.helper_refused();
        let spendable = self
            .with_wallet(|a| Ok(a.wallet.balance().map_err(say)?.spendable))
            .unwrap_or(Amount::ZERO)
            .to_kstd_string();
        let (min, active) = match self.node() {
            Ok(node) => {
                let chain = lock(&node.chain);
                let minted = chain.totals().minted;
                let state = chain.delegation_state().map_err(say)?;
                (
                    min_self_stake(minted).to_kstd_string(),
                    state.meta.active_count,
                )
            }
            Err(_) => ("100".to_string(), 0),
        };
        let view = self.helper_nodes().ok();
        let cap = view
            .as_ref()
            .and_then(|v| v.helpers.first().map(|h| h.cap.clone()))
            .unwrap_or_else(|| "—".into());
        let height = self
            .node()
            .ok()
            .map(|n| lock(&n.chain).height())
            .unwrap_or(0);
        let opens_at = refused.as_ref().and_then(|r| r.1);
        Ok(HelperSetup {
            available: refused.is_none(),
            reason: refused.as_ref().map(|r| r.0.clone()),
            opens_at,
            opens_in_secs: opens_at.map(|at| at.saturating_sub(height).saturating_mul(60)),
            min_self_stake: min,
            cap,
            active_helpers: active,
            spendable,
            reachability,
            mine: self.my_helper(view.as_ref())?,
        })
    }

    fn my_helper(
        &self,
        view: Option<&crate::helpers::HelperView>,
    ) -> Result<Option<MyHelper>, UserError> {
        let Some(file) = self.helper_file() else {
            return Ok(None);
        };
        let node = self.node()?;
        let key_bytes: NodeKey = hex::decode(&file.node_key)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or("The helper's settings are damaged.")?;
        let (state, stakes) = {
            let chain = lock(&node.chain);
            (
                chain.delegation_state().map_err(say)?,
                chain.stakes().map_err(say)?,
            )
        };
        let registered = state.nodes.get(&key_bytes);
        let item = view.and_then(|v| v.helpers.iter().find(|h| h.key == file.node_key));
        let self_stake: Amount = Amount::checked_sum(
            stakes
                .iter()
                .filter(|s| s.vote_key == key_bytes)
                .map(|s| s.amount),
        )
        .unwrap_or(Amount::ZERO);
        let delegations: Vec<_> = state
            .entries
            .values()
            .filter(|e| e.current == Some(key_bytes))
            .collect();
        let delegated = Amount::checked_sum(
            state
                .entries
                .iter()
                .filter(|(_, e)| e.current == Some(key_bytes))
                .filter_map(|(o, _)| stakes.iter().find(|s| s.outpoint == *o).map(|s| s.amount)),
        )
        .unwrap_or(Amount::ZERO);
        // A wallet restored or made anew in this folder doesn't hold the
        // key this helper was registered under (review M1): said plainly,
        // and nothing runs.
        let key_here = file.runs_on != RunsOn::ThisComputer
            || self
                .with_wallet(|a| a.wallet.helper_node_key().map_err(say))
                .ok()
                .flatten()
                .is_some_and(|k| k == key_bytes);
        let stage = match (registered, item) {
            _ if !key_here => "key missing".into(),
            (Some(_), Some(item)) => item.status.clone(),
            (Some(_), None) => "starting".into(),
            (None, _) if self_stake.is_zero() => "staking".into(),
            (None, _) => "ready to register".into(),
        };
        let info = node.service_info();
        // Counted where the chain says commission is paid, not where the
        // form first suggested (review M2).
        let commission_earned = registered
            .map(|n| hex::encode(n.reward_lock.0))
            .or_else(|| file.payout_lock.clone())
            .and_then(|hex| self.received_at(&hex));
        Ok(Some(MyHelper {
            key: file.node_key.clone(),
            runs_on: file.runs_on,
            stage,
            registered: registered.is_some(),
            name: item.map(|i| i.name.clone()).unwrap_or_default(),
            commission_percent: registered.map(|n| bp_text(n.commission)),
            pending_commission_percent: registered
                .and_then(|n| n.pending_commission.map(|c| bp_text(c.commission))),
            pending_commission_from: registered.and_then(|n| n.pending_commission.map(|c| c.from)),
            self_stake: self_stake.to_kstd_string(),
            delegations: delegations.len() as u32,
            delegated: delegated.to_kstd_string(),
            seats: registered.map_or(0, |n| n.seats),
            carried: registered.map_or(0, |n| n.carried.min(n.seats)),
            claimed: item
                .map(|i| i.claimed.clone())
                .unwrap_or_else(|| "0".into()),
            cap: item.map(|i| i.cap.clone()).unwrap_or_else(|| "—".into()),
            commission_earned,
            running_here: info.is_some(),
            uptime_secs: info.map(|i| keystead_node::node::unix_now().saturating_sub(i.started_at)),
            had_peer_percent: info
                .filter(|i| i.ticks > 0)
                .map(|i| (i.ticks_connected.saturating_mul(100) / i.ticks) as u32),
            votes_signed: info.map(|i| i.votes_signed),
            reachable: self.reachability().reachable,
            next_seq: registered.map_or(1, |n| n.seq.saturating_add(1)),
        }))
    }

    /// Everything this wallet has received at `lock_hex` (the helper's
    /// payout address), from blocks it checked itself; `None` when that
    /// address isn't this wallet's.
    fn received_at(&self, lock_hex: &str) -> Option<String> {
        let lock: [u8; 32] = hex::decode(lock_hex).ok()?.try_into().ok()?;
        self.with_wallet(|a| {
            a.wallet
                .received_at(&LockHash(lock))
                .map_err(say)
                .map(|t| t.map(|a| a.to_kstd_string()))
        })
        .ok()
        .flatten()
    }

    /// Step 1: the self-stake, voted by the helper's key. For "on this
    /// computer" the key is this wallet's own helper key (made now if
    /// need be); for "on a server" the sealed key file at `key_file`,
    /// opened with `password` (made there first if it doesn't exist).
    /// Staged for the usual stake confirm step.
    pub fn prepare_helper_stake(
        &self,
        amount_text: &str,
        runs_on: RunsOn,
        key_file: Option<&Path>,
        password: Option<&str>,
    ) -> Result<crate::StakingPreview, UserError> {
        if let Some((reason, _)) = self.helper_refused() {
            return Err(reason);
        }
        let amount = Amount::parse_kstd(amount_text)
            .ok_or("Enter the self-stake as a number, for example 150")?;
        let node = self.node()?;
        let minimum = min_self_stake(lock(&node.chain).totals().minted);
        if amount < minimum {
            return Err(format!(
                "A helper's self-stake is at least {} KSTD.",
                minimum.to_kstd_string()
            ));
        }
        if runs_on == RunsOn::ThisComputer && self.reachability().reachable == Some(false) {
            // Said on the screen before this step too; here it can't be
            // missed. Registering is still the user's choice.
            self.activity
                .push("Helper set up on a computer other nodes can't reach");
        }
        // The one place a key for "this computer" is made (review M1).
        let key = match runs_on {
            RunsOn::ThisComputer => self.with_wallet(|a| a.wallet.helper_key().map_err(say))?,
            RunsOn::Server => self.helper_signer(runs_on, key_file, password)?,
        };
        let node_key = key.public_key();
        self.ready_to_send()?;
        let preview = self.with_wallet(|active| {
            let prepared = active
                .wallet
                .prepare_helper_stake(amount, node_key)
                .map_err(say)?;
            let preview = crate::StakingPreview {
                action: "helper stake".into(),
                amount: amount.to_kstd_string(),
                fee: prepared.fee.to_kstd_string(),
                wait_blocks: active.wallet.stake_age(),
            };
            active.prepared_staking = Some(prepared);
            active.heir_unstake = false;
            Ok(preview)
        })?;
        let payout_lock = self
            .helper_file()
            .and_then(|f| f.payout_lock)
            .or_else(|| self.fresh_payout_lock().ok());
        let file = HelperFile {
            runs_on,
            node_key: hex::encode(node_key),
            key_file: key_file.map(Path::to_path_buf),
            payout_lock,
        };
        // Kept only once the stake is sent (helper review M4): a review the
        // user cancels leaves no half-made helper behind.
        self.with_wallet(|active| {
            let txid = active
                .prepared_staking
                .as_ref()
                .map(|p| p.tx().txid())
                .ok_or("The stake wasn't prepared.")?;
            active.pending_helper_file = Some((txid, file));
            Ok(())
        })?;
        Ok(preview)
    }

    /// A fresh address of this wallet for the helper's commission (hex
    /// lock), so what arrives there is the commission.
    fn fresh_payout_lock(&self) -> Result<String, UserError> {
        self.with_wallet(|a| {
            let addr = a.wallet.request_address().map_err(say)?.address;
            let lock = address::decode(self.params.hrp, &addr).map_err(say)?;
            Ok(hex::encode(lock))
        })
    }

    /// The helper's payout address, as text (for the form's default).
    pub fn helper_payout_address(&self) -> Option<String> {
        let hex = self.helper_file()?.payout_lock?;
        let lock: [u8; 32] = hex::decode(hex).ok()?.try_into().ok()?;
        address::encode(self.params.hrp, &lock).ok()
    }

    /// The helper's key, as a signer: this wallet's own, or the sealed
    /// file's (made at `key_file` with `password` if it isn't there).
    fn helper_signer(
        &self,
        runs_on: RunsOn,
        key_file: Option<&Path>,
        password: Option<&str>,
    ) -> Result<ServiceKey, UserError> {
        match runs_on {
            RunsOn::ThisComputer => self
                .with_wallet(|a| a.wallet.existing_helper_key().map_err(say))?
                .ok_or_else(|| KEY_LOST.to_string()),
            RunsOn::Server => {
                let path = key_file.ok_or("Choose where to save the helper's key file.")?;
                let password = password.ok_or("Enter the key file's password.")?;
                if path.exists() {
                    ServiceKey::load_with_password(path, self.network, || {
                        Ok(zeroize::Zeroizing::new(password.to_string()))
                    })
                    .map_err(say)
                } else {
                    ServiceKey::create_encrypted(path, self.network, password).map_err(say)
                }
            }
        }
    }

    /// Step 2 (and later changes): a register, update or retire record,
    /// signed by the helper's key and paid by this wallet. Staged for
    /// [`AppCore::confirm_helper_record`].
    pub fn prepare_helper_record(
        &self,
        action: &str,
        name: Option<&str>,
        commission: Option<&str>,
        payout: Option<&str>,
        password: Option<&str>,
    ) -> Result<HelperRecordPreview, UserError> {
        if let Some((reason, _)) = self.helper_refused() {
            return Err(reason);
        }
        let file = self
            .helper_file()
            .ok_or("Lock the helper's self-stake first.")?;
        let action = match action {
            "register" => NodeAction::Register,
            "update" => NodeAction::Update,
            "retire" => NodeAction::Retire,
            _ => return Err("Unknown helper change.".into()),
        };
        let node = self.node()?;
        let (height, existing, tomb) = {
            let chain = lock(&node.chain);
            let key: NodeKey = hex::decode(&file.node_key)
                .ok()
                .and_then(|b| b.try_into().ok())
                .ok_or("The helper's settings are damaged.")?;
            let state = chain.delegation_state().map_err(say)?;
            (
                chain.height(),
                state.nodes.get(&key).cloned(),
                state.tombs.get(&key).copied(),
            )
        };
        // After a retire or a removal, consensus wants the tombstone's
        // number plus one (helper review M3).
        let seq = existing
            .as_ref()
            .map(|n| n.seq)
            .or(tomb)
            .unwrap_or(0)
            .saturating_add(1);
        let terms = match action {
            NodeAction::Retire => None,
            _ => {
                let commission = commission.unwrap_or("").trim();
                if commission.is_empty() {
                    return Err("Choose a commission from 0% to 10%.".into());
                }
                let bp = commission_bp(commission).map_err(say)?;
                // An update restates every field (delegation spec §2):
                // what isn't given is kept as registered, never reset to
                // the form's defaults (helper review M2).
                let registered = existing.as_ref().filter(|_| action == NodeAction::Update);
                let payout = match (payout, registered) {
                    (Some(text), _) => {
                        LockHash(address::decode(self.params.hrp, text.trim()).map_err(|_| {
                            "That payout address isn't a Keystead address of this network."
                        })?)
                    }
                    (None, Some(node)) => node.reward_lock,
                    (None, None) => {
                        let text = self
                            .helper_payout_address()
                            .ok_or("Choose where your commission is paid.")?;
                        LockHash(address::decode(self.params.hrp, &text).map_err(say)?)
                    }
                };
                let name = match (name, registered) {
                    (Some(n), _) => n.trim().to_string(),
                    (None, Some(node)) => String::from_utf8_lossy(&node.address).into_owned(),
                    (None, None) => String::new(),
                };
                Some(HelperTerms {
                    name,
                    commission_bp: bp,
                    payout,
                })
            }
        };
        let signer = self.helper_signer(file.runs_on, file.key_file.as_deref(), password)?;
        if hex::encode(signer.public_key()) != file.node_key {
            return Err("That key file isn't this helper's.".into());
        }
        self.ready_to_send()?;
        let commission_change_from = match (&existing, &terms) {
            (Some(node), Some(t))
                if action == NodeAction::Update && t.commission_bp != node.commission =>
            {
                Some(commission_from(
                    height + 1,
                    node.commission,
                    t.commission_bp,
                    self.params.epoch_length,
                    self.params.unbonding_delay,
                ))
            }
            _ => None,
        };
        self.with_wallet(|active| {
            let prepared = active
                .wallet
                .prepare_node_record(&signer, action, terms.as_ref(), seq, height)
                .map_err(say)?;
            let preview = HelperRecordPreview {
                action: match action {
                    NodeAction::Register => "register",
                    NodeAction::Update => "update",
                    NodeAction::Retire => "retire",
                }
                .into(),
                name: terms.as_ref().map(|t| t.name.clone()),
                commission_percent: terms.as_ref().map(|t| bp_text(t.commission_bp)),
                fee: prepared.fee.to_kstd_string(),
                commission_from: commission_change_from,
            };
            active.prepared_node_record = Some(prepared);
            Ok(preview)
        })
    }

    /// Sends the staged record after the user approves it in the app's own
    /// window.
    pub fn confirm_helper_record(&self, approver: &dyn Approver) -> Result<String, UserError> {
        self.ready_to_send()?;
        let (approval, approved) = self.with_wallet(|active| {
            let prepared: &PreparedNodeRecord = active
                .prepared_node_record
                .as_ref()
                .ok_or("There is nothing waiting to be confirmed.")?;
            let what = match prepared.action {
                NodeAction::Register => "Register your helper node",
                NodeAction::Update => "Change your helper node's terms",
                NodeAction::Retire => "Retire your helper node",
            };
            // The terms come from the signed record itself, never from the
            // page (helper review M5): a page can't swap the payout address
            // under a generic dialog.
            let terms = match prepared.record() {
                Some(r) if r.action != NodeAction::Retire => {
                    let payout = address::encode(self.params.hrp, &r.reward_lock.0)
                        .unwrap_or_else(|_| hex::encode(r.reward_lock.0));
                    format!(" Commission {}%, paid to {payout}.", bp_text(r.commission))
                }
                _ => String::new(),
            };
            Ok((
                Approval {
                    title: what.into(),
                    message: format!(
                        "{what}.{terms} The network fee is {} KSTD; no coins move otherwise.",
                        prepared.fee.to_kstd_string()
                    ),
                    accept: "Send".into(),
                },
                prepared.tx().txid(),
            ))
        })?;
        if !self.ask(approver, &approval)? {
            return Err(NOT_APPROVED_SEND.into());
        }
        self.ready_to_send()?;
        self.with_wallet(|active| {
            if active
                .prepared_node_record
                .as_ref()
                .is_none_or(|p| p.tx().txid() != approved)
            {
                return Err(NOT_SHOWN.into());
            }
            let prepared = active
                .prepared_node_record
                .take()
                .ok_or("There is nothing waiting to be confirmed.")?;
            let txid = self
                .with_source(|source| active.wallet.send_node_record(&prepared, source))
                .map_err(say)?;
            self.activity.push("Helper node record sent to the network");
            Ok(txid.to_string())
        })
    }

    /// Keeps helper mode in step: on while this wallet's helper runs on
    /// this computer, is registered and not retiring, and the wallet is
    /// unlocked; off otherwise. Called from the background loop.
    pub fn helper_tick(&self) {
        let Ok(node) = self.node() else {
            return;
        };
        // On while there is anything for the key to vote: the helper is
        // registered (retiring too: its delegators are voted through it
        // until it leaves at the boundary), or a stake voted by its key
        // still exists (the self-stake, until it is unstaked). Stopping
        // sooner would miss those votes.
        let wanted = self.helper_refused().is_none()
            && self.helper_file().is_some_and(|f| {
                f.runs_on == RunsOn::ThisComputer
                    && hex::decode(&f.node_key)
                        .ok()
                        .and_then(|b| <NodeKey>::try_from(b).ok())
                        .is_some_and(|k| {
                            let chain = lock(&node.chain);
                            let registered = chain
                                .delegation_state()
                                .is_ok_and(|s| s.nodes.contains_key(&k));
                            registered
                                || chain
                                    .stakes()
                                    .is_ok_and(|s| s.iter().any(|st| st.vote_key == k))
                        })
            });
        // Only while the wallet is unlocked (helper review H1), and only
        // with the key the helper was registered under (review M1: a
        // restored or new wallet in this folder has none, and never makes
        // one here).
        let key = if wanted {
            self.with_wallet(|a| a.wallet.existing_helper_key().map_err(say))
                .ok()
                .flatten()
                .filter(|k| {
                    self.helper_file()
                        .is_some_and(|f| hex::encode(k.public_key()) == f.node_key)
                })
        } else {
            None
        };
        let running = node.service_info().is_some();
        match key {
            Some(key) if !running => {
                node.start_service(key);
                self.activity.push("Helper node started on this computer");
            }
            None if running => self.helper_stop(),
            _ => {}
        }
    }

    /// Stops helper mode on this computer, if it runs (the wallet locked,
    /// or the helper retired).
    pub(crate) fn helper_stop(&self) {
        if let Ok(node) = self.node() {
            if node.service_info().is_some() {
                node.stop_service();
                self.activity.push("Helper node stopped on this computer");
            }
        }
    }

    /// Whether helper mode runs on this computer now (for the tray).
    pub fn helper_running_here(&self) -> bool {
        self.node().is_ok_and(|n| n.service_info().is_some())
    }

    /// The server's setup steps, with this helper's key file and port.
    pub fn helper_server_steps(&self) -> Option<String> {
        let file = self.helper_file()?;
        let key_file = file.key_file?;
        let name = key_file.file_name()?.to_string_lossy().into_owned();
        let network = self.network.name();
        let port = self.params.default_p2p_port;
        Some(format!(
            "1. Copy {name} to the server (it stays encrypted; its password unlocks it).\n\
             2. Install kstd-node from keysteadcoin.com/download and check its signature.\n\
             3. Open TCP port {port} in the server's firewall (for example: sudo ufw allow {port}/tcp).\n\
             4. Put the password in a root-only file: echo 'KSTD_SERVICE_KEY_PASSWORD=...' | sudo tee /etc/keystead/helper.env; sudo chmod 600 /etc/keystead/helper.env\n\
             5. Run it as a service with EnvironmentFile=/etc/keystead/helper.env and:\n   \
                kstd-node --network {network} --service-node /path/to/{name}\n\
             6. Never run the same key file on two machines: both would sign."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commission_cut_applies_at_the_next_boundary_and_a_rise_waits() {
        let (epoch, unbond) = (1_440, 1_440);
        // Mined at 2,000: the next boundary is 2,880.
        assert_eq!(commission_from(2_000, 500, 300, epoch, unbond), 2_880);
        assert_eq!(commission_from(2_000, 500, 500, epoch, unbond), 2_880);
        // A rise: the epoch ends at 2,880, then 7 epochs.
        assert_eq!(
            commission_from(2_000, 300, 500, epoch, unbond),
            2_880 + 7 * 1_440
        );
        // A longer unstaking period wins.
        assert_eq!(
            commission_from(2_000, 300, 500, epoch, 20_000),
            2_880 + 20_160
        );
    }
}
