//! Helper-node mode (`kstd-node --service-node`, ADR 0105,
//! `docs/plans/helper-node.md` step 4): the node holds its own node key
//! (`keystead_wallet_core::service_key`) and, on every tip, signs and relays
//! the block votes of each committee seat whose snapshot leaf names that
//! key as voter: its own self-stake and every stake delegated to it. It
//! approves only the tip its own node accepted, as a wallet does.
//!
//! It keeps the figures the Earn screen's helper-node card shows: how long
//! it has run, how much of that it had a peer, and how many of the votes it
//! signed were carried in a block.
//!
//! Node policy, not consensus: which votes are carried is decided by the
//! chain alone (`docs/spec/delegation.md` §4).

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use keystead_common::Hash256;
use keystead_consensus::{Network, OutPoint};
use keystead_wallet_core::service_key::ServiceKey;

use crate::node::{lock, unix_now, Node};

/// How often the helper looks at the tip for seats to vote.
const TICK: Duration = Duration::from_millis(250);
/// Signed votes remembered for counting which were carried (a few blocks'
/// worth of seats; older ones are counted as not carried).
const REMEMBERED: usize = 1_024;
/// The helper signs only on a live chain: a tip at most this old, as the
/// wallet's finality signer requires (f6 review H3). A node cut off, or fed
/// a private branch that stopped, carries no delegated votes for it
/// (review M1).
const MAX_TIP_AGE_SECS: u64 = 30 * 60;

/// Whether the helper signs now: on a live chain (a tip at most
/// [`MAX_TIP_AGE_SECS`] old) seen through the network. A node with no peer
/// may be cut off on a private branch (review M1), and inbound peers alone
/// could all be one attacker's, so a peer, and an outbound one, is wanted.
/// Not on regtest, which is scripted, often a single node, and worthless:
/// there the helper signs alone, so stakes can vote headless
/// (`docs/testing/regtest-staking.md`).
pub(crate) fn may_sign(network: Network, connected: bool, outbound: bool, tip_age: u64) -> bool {
    let regtest = network == Network::Regtest;
    tip_age <= MAX_TIP_AGE_SECS && (regtest || (connected && outbound))
}

/// What the helper has done since it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    pub node_key: [u8; 33],
    pub started_at: u64,
    /// Looks at the tip, and how many of them found at least one peer.
    pub ticks: u64,
    pub ticks_connected: u64,
    /// Votes signed and taken by the node's own vote pool.
    pub votes_signed: u64,
    /// Of those, the ones a block on the active chain carried.
    pub votes_carried: u64,
}

impl ServiceInfo {
    /// The share of the time it had a peer, in basis points.
    pub fn connected_bp(&self) -> u64 {
        self.ticks_connected
            .saturating_mul(10_000)
            .checked_div(self.ticks)
            .unwrap_or(0)
    }

    /// The share of its signed votes that were carried, in basis points.
    pub fn carried_bp(&self) -> u64 {
        self.votes_carried
            .saturating_mul(10_000)
            .checked_div(self.votes_signed)
            .unwrap_or(0)
    }
}

struct State {
    info: ServiceInfo,
    /// (stake, voted block) of recent signed votes not yet seen carried.
    signed: VecDeque<(OutPoint, Hash256)>,
    /// The tip whose block's votes were last counted.
    counted_tip: Hash256,
}

/// A running helper node.
pub struct ServiceNode {
    key: ServiceKey,
    state: Mutex<State>,
    stopped: AtomicBool,
    /// Its thread, waited for by [`ServiceNode::stop`] (helper review L1):
    /// once stopped, nothing more is signed and the key isn't held.
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl ServiceNode {
    /// Starts signing for `key` on `node`, on a thread of its own, until the
    /// node shuts down or [`ServiceNode::stop`].
    pub fn start(node: &Arc<Node>, key: ServiceKey) -> Arc<ServiceNode> {
        let service = Arc::new(ServiceNode {
            state: Mutex::new(State {
                info: ServiceInfo {
                    node_key: key.public_key(),
                    started_at: unix_now(),
                    ticks: 0,
                    ticks_connected: 0,
                    votes_signed: 0,
                    votes_carried: 0,
                },
                signed: VecDeque::new(),
                counted_tip: lock(&node.chain).tip_hash(),
            }),
            key,
            stopped: AtomicBool::new(false),
            thread: Mutex::new(None),
        });
        let (node, running) = (Arc::clone(node), Arc::clone(&service));
        let handle = thread::Builder::new()
            .name("service-node".into())
            .spawn(move || {
                while !node.is_shutting_down() && !running.stopped.load(Ordering::SeqCst) {
                    running.tick(&node);
                    thread::sleep(TICK);
                }
            });
        *lock(&service.thread) = handle.ok();
        service
    }

    /// Stops signing (the node goes on as an ordinary node).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let handle = lock(&self.thread).take();
        // Never from its own thread (it would wait on itself).
        if let Some(handle) = handle.filter(|h| h.thread().id() != thread::current().id()) {
            let _ = handle.join();
        }
    }

    pub fn info(&self) -> ServiceInfo {
        lock(&self.state).info
    }

    /// One look at the tip: count what its block carried, then sign every
    /// seat due under this key.
    fn tick(&self, node: &Node) {
        let peers = node.peers();
        let connected = !peers.is_empty();
        let outbound = peers.iter().any(|p| !p.inbound && !p.client);
        self.count_carried(node);
        let tip_age = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            chain
                .entry(&tip)
                .map_or(u64::MAX, |e| unix_now().saturating_sub(e.header.time))
        };
        let live = may_sign(node.params.network, connected, outbound, tip_age);
        let wanted = if live {
            node.voters_wanted().ok()
        } else {
            None
        };
        let mut signed = Vec::new();
        if let Some((tip, stakes)) = wanted {
            for stake in &stakes {
                let Some(vote) = self.key.sign_vote(stake, &tip) else {
                    continue;
                };
                if node.submit_vote(vote, None) == Ok(true) {
                    signed.push((vote.stake, tip));
                }
            }
        }
        let mut state = lock(&self.state);
        state.info.ticks += 1;
        state.info.ticks_connected += u64::from(connected);
        state.info.votes_signed += signed.len() as u64;
        state.signed.extend(signed);
        while state.signed.len() > REMEMBERED {
            state.signed.pop_front();
        }
    }

    /// Counts the remembered votes the active chain's new blocks carried.
    fn count_carried(&self, node: &Node) {
        let counted = lock(&self.state).counted_tip;
        let carried: BTreeSet<(OutPoint, Hash256)> = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            if tip == counted {
                return;
            }
            // The blocks since the last count (or only the tip after a
            // reorganisation or a long gap): each carries votes on its
            // parent.
            let mut found = BTreeSet::new();
            let mut cursor = tip;
            for _ in 0..16 {
                if cursor == counted {
                    break;
                }
                let Ok(Some(block)) = chain.block(&cursor) else {
                    break;
                };
                found.extend(block.votes.iter().map(|v| (v.stake, v.block)));
                cursor = block.header.prev_hash;
            }
            lock(&self.state).counted_tip = tip;
            found
        };
        let mut state = lock(&self.state);
        let before = state.signed.len();
        state.signed.retain(|s| !carried.contains(s));
        state.info.votes_carried += (before - state.signed.len()) as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_signs_only_on_a_live_chain_it_sees_through_the_network() {
        let fresh = 60;
        let stale = MAX_TIP_AGE_SECS + 1;
        for net in [Network::Testnet, Network::Mainnet] {
            assert!(may_sign(net, true, true, fresh));
            // Cut off, or inbound peers only, or an old tip: no.
            assert!(!may_sign(net, false, false, fresh));
            assert!(!may_sign(net, true, false, fresh));
            assert!(!may_sign(net, true, true, stale));
        }
        // Regtest: alone too (scripted, single-node, worthless), but still
        // only on a live tip.
        assert!(may_sign(Network::Regtest, false, false, fresh));
        assert!(may_sign(Network::Regtest, true, false, fresh));
        assert!(!may_sign(Network::Regtest, false, false, stale));
    }
}
