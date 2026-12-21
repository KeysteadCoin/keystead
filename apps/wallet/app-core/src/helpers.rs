//! Delegating stakes to a helper node from the Earn screen (ADR 0075,
//! `docs/spec/delegation.md`; test networks only, owner 2026-11-26).
//!
//! - **The list** comes from the chain's own registry (the built-in
//!   node's), with each node's figures as consensus keeps them: seats and
//!   votes carried this epoch, active, degraded, retiring, commission. They
//!   are verified, not reported by the helper. Ranking (service-nodes.md,
//!   ADR 0016): working nodes first, then the share of votes carried, then low
//!   commission, then small; a founder-run node is labelled and never
//!   ranked above a comparable independent one.
//! - **Delegating** goes through the usual confirm step (no password,
//!   owner 2026-11-26): the stake stays in this wallet and only its block
//!   votes move. wallet-core signs with the stake's own vote key.
//! - **The alert** (`delegation.md` §8, review M5): a record naming one of
//!   this wallet's stakes that this wallet didn't send is told at once, as
//!   a security notice, with the sure way out (unstaking).
//! - Full mode only: staking needs the built-in node (light wallets don't
//!   stake), and so does this.

use std::collections::BTreeMap;

use keystead_common::Amount;
use keystead_consensus::delegation::{
    concentration_cap, MapEntry, MemoryDeleg, NodeKey, NodeState, Pending,
};
use keystead_consensus::stake::eligible_total;
use keystead_consensus::{Network, OutPoint};
use keystead_node::node::lock;
use keystead_wallet_core::link::display_safe;
use keystead_wallet_core::{DelegationStake, PreparedDelegation};
use serde::{Deserialize, Serialize};

use crate::{
    say, AppCore, Approval, Approver, NoticeKind, UserError, NOT_APPROVED_SEND, NOT_SHOWN,
};

/// The founder-run helper nodes on the testnet, by key: labelled as the
/// project's own (service-nodes.md: publicly labelled, no special rules, never
/// ranked above comparable independent nodes). Published in
/// `docs/testnet/helper-nodes.md`.
const TESTNET_FOUNDER_HELPERS: &[(&str, &str)] = &[
    (
        "02c645e3c8d041dca22d2ea1d479859505dae0066c71a9512f36329984bcab689c",
        "Keystead seed 1 (New Jersey)",
    ),
    (
        "03dd97671475b2db777e8a7cadd43005979ffb90741884b1ad95c73e0dfc27123b",
        "Keystead seed 2 (Los Angeles)",
    ),
];

/// Where this wallet remembers the last `seq` it signed for each of its
/// stakes, so a record it didn't sign stands out. Not secret; an edit can
/// only silence or repeat an alert.
const DELEGATIONS_FILE: &str = "delegations.json";

/// One registered helper node, as the chain records it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HelperNodeItem {
    /// The node key, hex: what a delegation names.
    pub key: String,
    /// The founder-run node's name, or the address its record gives
    /// (plain text, made safe), or "" when it gives none.
    pub name: String,
    pub founder_run: bool,
    /// Percent of each delegated vote's reward, two decimals ("5.00").
    pub commission_percent: String,
    /// A commission change waiting, and the block it applies from.
    pub pending_commission_percent: Option<String>,
    pub pending_commission_from: Option<u64>,
    /// "working", "starting" (registered, active from the next epoch),
    /// "degraded" (missed every seat last epoch: earns no commission),
    /// "not working" (below its minimum stake or never active), or
    /// "retiring".
    pub status: String,
    /// This epoch's committee seats for its stakes, and how many of those
    /// votes were carried in a block.
    pub seats: u32,
    pub carried: u32,
    /// Its own stake, and all stake counted against the cap (its own plus
    /// every stake delegated to it or on its way), in KSTD.
    pub self_stake: String,
    pub claimed: String,
    /// The most stake it may be handed (about: the cap is checked against
    /// the period's own figures when a record is mined).
    pub cap: String,
    /// Whether it takes new delegations now.
    pub open: bool,
}

/// One of this wallet's stakes and who signs its block votes.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StakeDelegationItem {
    /// As the staking list's stake ids.
    pub id: String,
    pub amount: String,
    /// The helper signing its votes now (key, hex), or `None`: this wallet.
    pub current: Option<String>,
    /// A change waiting for the next epoch: a helper's key, or "revoke".
    pub pending: Option<String>,
    /// False for a stake whose votes another key signs (not delegable from
    /// here).
    pub delegable: bool,
}

/// What the Earn screen's helper choice shows.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HelperView {
    /// False on mainnet and in light mode; `reason` says why.
    pub available: bool,
    pub reason: Option<String>,
    pub helpers: Vec<HelperNodeItem>,
    pub stakes: Vec<StakeDelegationItem>,
    /// The next epoch boundary, where waiting changes apply, and blocks
    /// until then; changes govern votes about a voter period after it.
    pub next_boundary: u64,
    pub blocks_until_boundary: u64,
}

/// A delegation built and waiting for its confirm step.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct DelegationPreview {
    /// "delegate" or "revoke".
    pub action: String,
    /// The helper's name (or key) for "delegate".
    pub helper: Option<String>,
    pub commission_percent: Option<String>,
    pub stakes: usize,
    pub amount: String,
    pub fee: String,
    /// About when it starts to count, in blocks from now.
    pub blocks_until_effective: u64,
}

fn founder_name(key: &NodeKey) -> Option<&'static str> {
    let hex = hex::encode(key);
    TESTNET_FOUNDER_HELPERS
        .iter()
        .find(|(k, _)| *k == hex)
        .map(|(_, name)| *name)
}

fn bp_percent(bp: u16) -> String {
    format!("{}.{:02}", bp / 100, bp % 100)
}

fn status_of(node: &NodeState) -> &'static str {
    if node.retiring {
        "retiring"
    } else if node.new {
        "starting"
    } else if !node.active {
        "not working"
    } else if node.degraded {
        "degraded"
    } else {
        "working"
    }
}

/// Ranking order: working nodes first; then the share of votes carried
/// (in tenths, so small differences don't decide; no seats yet this epoch
/// counts as unknown, level with the best); then low commission; an
/// independent node before a founder-run one otherwise level; then small;
/// then the key, so the order is stable (review of ADR 0116, L6).
fn rank_key(item: &HelperNodeItem, claimed: Amount) -> (u8, u32, u16, bool, u64, String) {
    let status = match item.status.as_str() {
        "working" => 0,
        "starting" => 1,
        "degraded" => 2,
        "not working" => 3,
        _ => 4,
    };
    let tenths = item
        .carried
        .saturating_mul(10)
        .checked_div(item.seats)
        .unwrap_or(10);
    let commission = (|| {
        let (whole, frac) = item.commission_percent.split_once('.')?;
        Some(whole.parse::<u16>().ok()? * 100 + frac.parse::<u16>().ok()?)
    })()
    .unwrap_or(u16::MAX);
    (
        status,
        u32::MAX - tenths,
        commission,
        item.founder_run,
        claimed.units(),
        item.key.clone(),
    )
}

fn stake_id(stake: &OutPoint) -> String {
    format!("{}:{}", stake.txid, stake.vout)
}

fn parse_key(text: &str) -> Result<NodeKey, UserError> {
    let bytes = hex::decode(text.trim()).map_err(|_| "That helper node's key isn't valid.")?;
    bytes
        .try_into()
        .map_err(|_| "That helper node's key isn't valid.".to_string())
}

/// The last record this wallet signed per stake ("txid:vout"): its `seq`
/// and its target (a key's hex, or "revoke"). With the target, a record of
/// the same `seq` naming another target (someone with the vote key racing
/// this wallet's own, review of ADR 0116, M1) is told too.
#[derive(Serialize, Deserialize, Default)]
struct Signed {
    #[serde(default)]
    signed: BTreeMap<String, (u32, String)>,
}

/// The target a chain entry last asked for: pending, else current.
fn asked_for(entry: &MapEntry) -> Option<String> {
    match entry.pending {
        Some(Pending::To(key)) => Some(hex::encode(key)),
        Some(Pending::Revoke) => Some("revoke".into()),
        None => entry.current.map(hex::encode),
    }
}

/// Sums per node key in one pass over the stakes (review M2): its own
/// stake (§3.1: under its key and not handed on) and its claimed weight
/// (§2.2: its own stake plus stakes whose current or pending target it is).
fn per_node(
    state: &MemoryDeleg,
    stakes: &[keystead_consensus::stake::Stake],
) -> (BTreeMap<NodeKey, Amount>, BTreeMap<NodeKey, Amount>) {
    let mut own: BTreeMap<NodeKey, Amount> = BTreeMap::new();
    let mut claimed: BTreeMap<NodeKey, Amount> = BTreeMap::new();
    let add = |map: &mut BTreeMap<NodeKey, Amount>, key: NodeKey, amount: Amount| {
        let slot = map.entry(key).or_insert(Amount::ZERO);
        *slot = slot.checked_add(amount).unwrap_or(*slot);
    };
    for s in stakes {
        let entry = state.entries.get(&s.outpoint);
        let current = entry.and_then(|e| e.current);
        let pending = entry.and_then(|e| match e.pending {
            Some(Pending::To(key)) => Some(key),
            _ => None,
        });
        if current.is_none() && state.nodes.contains_key(&s.vote_key) {
            add(&mut own, s.vote_key, s.amount);
            add(&mut claimed, s.vote_key, s.amount);
        }
        let mut to: Vec<NodeKey> = current.into_iter().chain(pending).collect();
        to.dedup();
        for key in to {
            add(&mut claimed, key, s.amount);
        }
    }
    (own, claimed)
}

/// A node's name as shown: the founder-run name, or the record's text made
/// safe. An independent node's name naming Keystead is dropped, so the key
/// shows instead (review L2: no look-alike of the founder-run nodes).
fn shown_name(founder: Option<&str>, address: &[u8]) -> String {
    if let Some(name) = founder {
        return name.to_string();
    }
    let text: String = display_safe(&String::from_utf8_lossy(address))
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if text.to_lowercase().contains("keystead") {
        String::new()
    } else {
        text.trim().to_string()
    }
}

impl AppCore {
    fn helpers_refused(&self) -> Option<String> {
        if self.network == Network::Mainnet || self.params.delegation_height == u64::MAX {
            return Some("Helper nodes aren't open on this network yet.".into());
        }
        if self.is_light() {
            return Some(
                "Handing a stake to a helper node needs the built-in node, as staking does. \
                 Turn light mode off in Settings to use it."
                    .into(),
            );
        }
        None
    }

    /// The registered helper nodes and this wallet's stakes' delegations.
    pub fn helper_nodes(&self) -> Result<HelperView, UserError> {
        if let Some(reason) = self.helpers_refused() {
            return Ok(HelperView {
                available: false,
                reason: Some(reason),
                helpers: Vec::new(),
                stakes: Vec::new(),
                next_boundary: 0,
                blocks_until_boundary: 0,
            });
        }
        let node = self.node()?;
        let (height, state, stakes) = {
            let chain = lock(&node.chain);
            (
                chain.height(),
                chain.delegation_state().map_err(say)?,
                chain.stakes().map_err(say)?,
            )
        };
        let p = self.params;
        // About: consensus checks the cap against the governing snapshot's
        // eligible total when the record is mined (review L5).
        let eligible = eligible_total(&stakes, height + 1, p).unwrap_or(Amount::ZERO);
        let cap = concentration_cap(eligible, state.meta.active_count);
        let (own, claimed_by) = per_node(&state, &stakes);
        let mut ranked: Vec<(HelperNodeItem, Amount)> = state
            .nodes
            .iter()
            .map(|(key, node)| {
                let self_stake = own.get(key).copied().unwrap_or(Amount::ZERO);
                let claimed = claimed_by.get(key).copied().unwrap_or(Amount::ZERO);
                let founder = founder_name(key).filter(|_| self.network == Network::Testnet);
                let name = shown_name(founder, &node.address);
                let item = HelperNodeItem {
                    key: hex::encode(key),
                    name,
                    founder_run: founder.is_some(),
                    commission_percent: bp_percent(node.commission),
                    pending_commission_percent: node
                        .pending_commission
                        .map(|c| bp_percent(c.commission)),
                    pending_commission_from: node.pending_commission.map(|c| c.from),
                    status: status_of(node).into(),
                    seats: node.seats,
                    carried: node.carried.min(node.seats),
                    self_stake: self_stake.to_kstd_string(),
                    claimed: claimed.to_kstd_string(),
                    cap: cap.to_kstd_string(),
                    open: !node.retiring && claimed < cap,
                };
                (item, claimed)
            })
            .collect();
        ranked.sort_by_key(|(item, claimed)| rank_key(item, *claimed));
        let by_outpoint: BTreeMap<OutPoint, &keystead_consensus::stake::Stake> =
            stakes.iter().map(|s| (s.outpoint, s)).collect();
        let mine = self.with_wallet(|active| active.wallet.stakes().map_err(say))?;
        let own_keys = self.with_wallet(|active| {
            Ok(mine
                .iter()
                .map(|s| {
                    by_outpoint
                        .get(&s.outpoint)
                        .is_some_and(|c| active.wallet.owns_vote_key(&c.vote_key).unwrap_or(false))
                })
                .collect::<Vec<bool>>())
        })?;
        let stakes_view = mine
            .iter()
            .zip(own_keys)
            .map(|(s, delegable)| {
                let entry = state.entries.get(&s.outpoint);
                StakeDelegationItem {
                    id: stake_id(&s.outpoint),
                    amount: s.amount.to_kstd_string(),
                    current: entry.and_then(|e| e.current).map(hex::encode),
                    pending: entry.and_then(|e| e.pending).map(|p| match p {
                        Pending::To(key) => hex::encode(key),
                        Pending::Revoke => "revoke".into(),
                    }),
                    delegable,
                }
            })
            .collect();
        let next_boundary = (height / p.epoch_length + 1) * p.epoch_length;
        Ok(HelperView {
            available: true,
            reason: None,
            helpers: ranked.into_iter().map(|(item, _)| item).collect(),
            stakes: stakes_view,
            next_boundary,
            blocks_until_boundary: next_boundary.saturating_sub(height),
        })
    }

    /// Builds a delegation of the stakes `ids` to the helper `helper` (its
    /// key, hex), or with `None` takes their votes back. Nothing is sent
    /// until [`AppCore::confirm_delegation`].
    pub fn prepare_delegation(
        &self,
        ids: &[String],
        helper: Option<&str>,
    ) -> Result<DelegationPreview, UserError> {
        if let Some(reason) = self.helpers_refused() {
            return Err(reason);
        }
        self.ready_to_send()?;
        let view = self.helper_nodes()?;
        let target = helper.map(parse_key).transpose()?;
        let chosen_helper = match &target {
            Some(key) => {
                let hex = hex::encode(key);
                let item = view
                    .helpers
                    .iter()
                    .find(|h| h.key == hex)
                    .ok_or("That helper node isn't registered on the network.")?;
                if item.status == "retiring" {
                    return Err("That helper node is retiring and takes no new stakes.".into());
                }
                Some(item.clone())
            }
            None => None,
        };
        let node = self.node()?;
        let (height, state) = {
            let chain = lock(&node.chain);
            (chain.height(), chain.delegation_state().map_err(say)?)
        };
        // Stakes named by a record still waiting for a block (review L3):
        // a second one now would carry the same `seq` and be refused.
        let waiting: std::collections::BTreeSet<OutPoint> = lock(&node.mempool)
            .transactions()
            .iter()
            .filter_map(|tx| keystead_consensus::delegation::tx_records(tx).ok())
            .flatten()
            .filter_map(|r| match r {
                keystead_consensus::delegation::Record::Delegation(d) => Some(d.entries),
                keystead_consensus::delegation::Record::Node(_) => None,
            })
            .flatten()
            .map(|e| e.stake)
            .collect();
        let mut chosen = Vec::with_capacity(ids.len());
        let mut amount = Amount::ZERO;
        for id in ids {
            let item = view
                .stakes
                .iter()
                .find(|s| s.id == *id)
                .ok_or("That stake was not found. It may already be unlocking.")?;
            if !item.delegable {
                return Err(
                    "This stake's votes are signed by another key, so it can't be handed on \
                     from this wallet."
                        .into(),
                );
            }
            let outpoint = parse_outpoint(id)?;
            if waiting.contains(&outpoint) {
                return Err(
                    "A change for this stake is still waiting for a block. Try again once it \
                     is in one, in a minute or two."
                        .into(),
                );
            }
            let goes_to = item.pending.as_deref().or(item.current.as_deref());
            match (&chosen_helper, goes_to) {
                (Some(h), Some(now)) if now == h.key => {
                    return Err(format!("A stake chosen already goes to {}.", shown(h)));
                }
                (None, None | Some("revoke")) => {
                    return Err("A stake chosen already votes from this wallet.".into());
                }
                _ => {}
            }
            let seq = state
                .entries
                .get(&outpoint)
                .map_or(0, |e: &MapEntry| e.seq)
                .saturating_add(1);
            chosen.push(DelegationStake {
                stake: outpoint,
                seq,
            });
            amount = amount
                .checked_add(Amount::parse_kstd(&item.amount).unwrap_or(Amount::ZERO))
                .unwrap_or(amount);
        }
        if let Some(h) = &chosen_helper {
            let claimed = Amount::parse_kstd(&h.claimed).unwrap_or(Amount::ZERO);
            let cap = Amount::parse_kstd(&h.cap).unwrap_or(Amount::ZERO);
            if claimed.checked_add(amount).is_none_or(|after| after > cap) {
                return Err(format!(
                    "{} can take at most {} KSTD more right now (no helper may hold too much \
                     of the stake). Choose fewer stakes, or another helper.",
                    shown(h),
                    cap.checked_sub(claimed)
                        .unwrap_or(Amount::ZERO)
                        .to_kstd_string()
                ));
            }
        }
        self.with_wallet(|active| {
            let prepared = active
                .wallet
                .prepare_delegation(&chosen, target, height)
                .map_err(say)?;
            let preview = DelegationPreview {
                action: if target.is_some() {
                    "delegate"
                } else {
                    "revoke"
                }
                .into(),
                helper: chosen_helper.as_ref().map(shown),
                commission_percent: chosen_helper.as_ref().map(|h| h.commission_percent.clone()),
                stakes: chosen.len(),
                amount: amount.to_kstd_string(),
                fee: prepared.fee.to_kstd_string(),
                // The daily checkpoint it applies at, as the stake's status
                // says it (0.1.8 walkthrough: the two disagreed).
                blocks_until_effective: view.blocks_until_boundary,
            };
            active.prepared_delegation = Some(prepared);
            Ok(preview)
        })
    }

    /// What the confirm step says, from the prepared delegation itself.
    fn delegation_approval(&self, prepared: &PreparedDelegation, helper: Option<&str>) -> Approval {
        let stakes = prepared.stakes.len();
        let which = if stakes == 1 {
            "this stake".to_string()
        } else {
            format!("these {stakes} stakes")
        };
        let fee = prepared.fee.to_kstd_string();
        let message = match (prepared.target, helper) {
            (Some(_), Some(name)) => format!(
                "Hand {which}'s block votes to {name}. Your coins stay in this wallet and \
                 only you can unstake them. {name} signs the votes and keeps its commission \
                 from each vote's reward. You can take the votes back at any time.\n\n\
                 Network fee: {fee} KSTD."
            ),
            _ => format!(
                "Take {which}'s block votes back: this wallet signs them again while it is \
                 open.\n\nNetwork fee: {fee} KSTD."
            ),
        };
        Approval {
            title: if prepared.target.is_some() {
                "Approve handing votes to a helper"
            } else {
                "Approve taking votes back"
            }
            .into(),
            message,
            accept: if prepared.target.is_some() {
                "Hand over votes"
            } else {
                "Take back"
            }
            .into(),
        }
    }

    /// Sends the delegation last prepared, once the user approves it.
    pub fn confirm_delegation(&self, approver: &dyn Approver) -> Result<String, UserError> {
        self.ready_to_send()?;
        let view = self.helper_nodes()?;
        let (approval, approved) = self.with_wallet(|active| {
            let prepared = active
                .prepared_delegation
                .as_ref()
                .ok_or("There is nothing waiting to be confirmed.")?;
            let name = prepared.target.map(|key| {
                let hex = hex::encode(key);
                view.helpers
                    .iter()
                    .find(|h| h.key == hex)
                    .map_or_else(|| short_key(&hex), shown)
            });
            Ok((
                self.delegation_approval(prepared, name.as_deref()),
                prepared.tx().txid(),
            ))
        })?;
        if !self.ask(approver, &approval)? {
            return Err(NOT_APPROVED_SEND.into());
        }
        self.ready_to_send()?;
        self.with_wallet(|active| {
            if active
                .prepared_delegation
                .as_ref()
                .is_none_or(|p| p.tx().txid() != approved)
            {
                return Err(NOT_SHOWN.into());
            }
            let prepared = active
                .prepared_delegation
                .take()
                .ok_or("There is nothing waiting to be confirmed.")?;
            let sent = self.with_source(|source| active.wallet.send_delegation(&prepared, source));
            match &sent {
                Ok(_) => {
                    self.activity.push("Helper node change sent to the network");
                    // Remembered as this wallet's own, so it raises no alert.
                    let mut signed = self.signed_seqs();
                    let target = prepared
                        .target
                        .map_or_else(|| "revoke".to_string(), hex::encode);
                    for stake in &prepared.stakes {
                        let id = stake_id(stake);
                        let seq = state_seq(&prepared, stake);
                        if signed
                            .signed
                            .get(&id)
                            .is_none_or(|(known, _)| seq >= *known)
                        {
                            signed.signed.insert(id, (seq, target.clone()));
                        }
                    }
                    if !self.save_signed_seqs(&signed) {
                        self.activity
                            .push("Couldn't save which helper changes this wallet sent");
                    }
                }
                Err(_) => self
                    .activity
                    .push("A helper node change was refused by the network"),
            }
            Ok(sent.map_err(say)?.to_string())
        })
    }

    pub fn cancel_delegation(&self) {
        if let Some(active) = lock(&self.session).as_mut() {
            active.prepared_delegation = None;
        }
    }

    fn signed_seqs(&self) -> Signed {
        std::fs::read(self.wallet_dir.join(DELEGATIONS_FILE))
            .ok()
            .filter(|b| b.len() <= 1 << 20)
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Written to a temporary file, then moved into place, so a crash
    /// leaves the old file or the new one, never half of one (review L4).
    fn save_signed_seqs(&self, signed: &Signed) -> bool {
        let Ok(bytes) = serde_json::to_vec(signed) else {
            return false;
        };
        let path = self.wallet_dir.join(DELEGATIONS_FILE);
        let temp = self.wallet_dir.join(format!("{DELEGATIONS_FILE}.new"));
        std::fs::write(&temp, bytes).is_ok() && std::fs::rename(&temp, &path).is_ok()
    }

    /// The alert (`delegation.md` §8, review M5): a record on chain naming
    /// one of this wallet's stakes with a `seq` past the last this wallet
    /// signed. Told once per record. The first run starts from what the
    /// chain shows, silently: there is nothing earlier to compare with.
    pub fn delegation_tick(&self) -> Vec<crate::Notice> {
        if self.helpers_refused().is_some() {
            return Vec::new();
        }
        let Ok(node) = self.node() else {
            return Vec::new();
        };
        let Ok(state) = lock(&node.chain).delegation_state() else {
            return Vec::new();
        };
        let Ok(mine) = self.with_wallet(|active| active.wallet.stakes().map_err(say)) else {
            return Vec::new();
        };
        let first_run = !self.wallet_dir.join(DELEGATIONS_FILE).exists();
        let mut signed = self.signed_seqs();
        let mut found = Vec::new();
        let mut changed = first_run;
        for stake in &mine {
            let Some(entry) = state.entries.get(&stake.outpoint) else {
                continue;
            };
            let id = stake_id(&stake.outpoint);
            let (known, target) = signed
                .signed
                .get(&id)
                .cloned()
                .unwrap_or((0, String::new()));
            let asked = asked_for(entry);
            // Past the last this wallet signed; or its own `seq` asking for
            // another target than this wallet's record did (a race won by
            // someone holding the vote key). A node removed or degraded for
            // good clears both without a record: not told.
            let other = entry.seq > known
                || (entry.seq == known
                    && !target.is_empty()
                    && asked.as_ref().is_some_and(|a| *a != target));
            if other {
                if !first_run {
                    found.push((
                        NoticeKind::Security,
                        "A change to your stake's votes you may not have made".to_string(),
                        format!(
                            "Your stake of {} KSTD was just handed to a helper node, or taken \
                             back, by a record this wallet didn't send. If you made it on \
                             another computer, all is well. If not, someone has this stake's \
                             voting key: unstake it, which is the sure way out. Your coins \
                             can't be moved by a voting key.",
                            stake.amount.to_kstd_string()
                        ),
                    ));
                }
                signed
                    .signed
                    .insert(id, (entry.seq, asked.unwrap_or_else(|| "revoke".into())));
                changed = true;
            }
        }
        if changed && !self.save_signed_seqs(&signed) {
            self.activity
                .push("Couldn't save which helper changes this wallet sent");
        }
        self.add_notices(found)
    }
}

fn short_key(hex: &str) -> String {
    format!("helper {}…", &hex[..hex.len().min(12)])
}

fn shown(item: &HelperNodeItem) -> String {
    if item.name.is_empty() {
        short_key(&item.key)
    } else {
        format!("{} · {}…", item.name, &item.key[..item.key.len().min(12)])
    }
}

/// The `seq` `prepared`'s entry for `stake` carries.
fn state_seq(prepared: &PreparedDelegation, stake: &OutPoint) -> u32 {
    keystead_consensus::delegation::tx_records(prepared.tx())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| match r {
            keystead_consensus::delegation::Record::Delegation(d) => Some(d.entries),
            keystead_consensus::delegation::Record::Node(_) => None,
        })
        .flatten()
        .find(|e| e.stake == *stake)
        .map_or(0, |e| e.seq)
}

fn parse_outpoint(id: &str) -> Result<OutPoint, UserError> {
    let bad = || "That stake was not found. It may already be unlocking.".to_string();
    let (txid, vout) = id.split_once(':').ok_or_else(bad)?;
    Ok(OutPoint {
        txid: txid.parse().map_err(|_| bad())?,
        vout: vout.parse().map_err(|_| bad())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        status: &str,
        seats: u32,
        carried: u32,
        commission: &str,
        founder: bool,
    ) -> HelperNodeItem {
        HelperNodeItem {
            key: format!("{status}{seats}{commission}{founder}"),
            name: String::new(),
            founder_run: founder,
            commission_percent: commission.into(),
            pending_commission_percent: None,
            pending_commission_from: None,
            status: status.into(),
            seats,
            carried,
            self_stake: "0".into(),
            claimed: "0".into(),
            cap: "0".into(),
            open: true,
        }
    }

    #[test]
    fn working_reliable_cheap_small_independent_come_first() {
        let claimed = Amount::from_units(1);
        let mut list = [
            item("degraded", 10, 0, "1.00", false),
            item("working", 10, 5, "1.00", false),
            item("working", 10, 10, "5.00", true),
            item("working", 10, 10, "5.00", false),
            item("working", 10, 10, "8.00", false),
        ];
        list.sort_by_key(|i| rank_key(i, claimed));
        let order: Vec<(&str, u32, &str, bool)> = list
            .iter()
            .map(|i| {
                (
                    i.status.as_str(),
                    i.carried,
                    i.commission_percent.as_str(),
                    i.founder_run,
                )
            })
            .collect();
        assert_eq!(
            order,
            [
                ("working", 10, "5.00", false),
                // The founder-run node never above a comparable independent one.
                ("working", 10, "5.00", true),
                ("working", 10, "8.00", false),
                ("working", 5, "1.00", false),
                ("degraded", 0, "1.00", false),
            ]
        );
    }

    #[test]
    fn an_independent_node_cant_pass_for_keysteads_own() {
        assert_eq!(shown_name(None, b"Keystead seed 1 (New Jersey)"), "");
        assert_eq!(shown_name(None, b"my KEYSTEAD helper"), "");
        assert_eq!(
            shown_name(None, "Ridgeline \u{202e}node".as_bytes()),
            "Ridgeline node"
        );
        assert_eq!(
            shown_name(Some("Keystead seed 2"), b"anything"),
            "Keystead seed 2"
        );
    }

    #[test]
    fn a_node_with_no_seats_yet_isnt_ranked_down() {
        let claimed = Amount::from_units(1);
        let fresh = item("working", 0, 0, "5.00", false);
        let steady = item("working", 10, 9, "5.00", false);
        assert!(rank_key(&fresh, claimed) < rank_key(&steady, claimed));
    }

    #[test]
    fn percents_and_keys_read_plainly() {
        assert_eq!(bp_percent(500), "5.00");
        assert_eq!(bp_percent(1_000), "10.00");
        assert_eq!(bp_percent(5), "0.05");
        assert!(parse_key("02ab").is_err());
        assert!(parse_key(TESTNET_FOUNDER_HELPERS[0].0).is_ok());
        assert_eq!(
            founder_name(&parse_key(TESTNET_FOUNDER_HELPERS[1].0).unwrap()),
            Some("Keystead seed 2 (Los Angeles)")
        );
    }
}
