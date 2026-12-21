//! Upgrade activation by signalling (spec §4.9, ADR 0053).
//!
//! Miners set a signal bit in the header's `version` when they are ready
//! for an upgrade, and a [`Deployment`] activates once enough blocks of a
//! window of `activation_window` blocks signal it. The state depends only
//! on header versions, so a light client can follow it too. No deployments
//! are defined yet: this is the hook the first soft fork will use.

use crate::params::Params;

/// Signal bits available to deployments: bits 8 to 28 of `version`. Bits
/// 29 to 31 are reserved for a later change to the scheme itself, as in
/// BIP 9, and are never signals.
pub const SIGNAL_BITS: u8 = 21;

/// An upgrade that activates by signalling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deployment {
    pub name: &'static str,
    /// Signal bit 0 to 20: bit `8 + bit` of the header's `version`.
    pub bit: u8,
    /// Heights, each a multiple of `activation_window`: signalling counts
    /// from the window at `start`; a window at or past `timeout` that
    /// hasn't locked in fails it; the rules apply from no earlier than the
    /// window at `min_active`.
    pub start: u64,
    pub timeout: u64,
    pub min_active: u64,
}

/// A deployment's state for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeploymentState {
    Defined,
    Started,
    LockedIn,
    /// The deployment's rules apply to every block of the window.
    Active,
    Failed,
}

/// Whether a header `version` signals `bit`.
pub fn signals(version: u32, bit: u8) -> bool {
    bit < SIGNAL_BITS && version & (1 << (8 + u32::from(bit))) != 0
}

/// `version` with `bit` signalled.
pub fn with_signal(version: u32, bit: u8) -> u32 {
    if bit < SIGNAL_BITS {
        version | (1 << (8 + u32::from(bit)))
    } else {
        version
    }
}

/// The state of window `k` (heights `k × W …`), given the state of window
/// `k − 1` and how many blocks of window `k − 1` signalled the bit.
pub fn next_state(
    deployment: &Deployment,
    previous: DeploymentState,
    window: u64,
    signalled: u64,
    params: &Params,
) -> DeploymentState {
    let start_height = window.saturating_mul(params.activation_window);
    match previous {
        DeploymentState::Defined if start_height >= deployment.start => DeploymentState::Started,
        DeploymentState::Defined => DeploymentState::Defined,
        // Lock-in is checked before the timeout: a window that reaches the
        // threshold locks in even when it is the last one.
        DeploymentState::Started if signalled >= params.activation_threshold => {
            DeploymentState::LockedIn
        }
        DeploymentState::Started if start_height >= deployment.timeout => DeploymentState::Failed,
        DeploymentState::Started => DeploymentState::Started,
        DeploymentState::LockedIn if start_height >= deployment.min_active => {
            DeploymentState::Active
        }
        DeploymentState::LockedIn => DeploymentState::LockedIn,
        DeploymentState::Active => DeploymentState::Active,
        DeploymentState::Failed => DeploymentState::Failed,
    }
}

/// The state for the block at `height`, on the chain where `version_at(h)`
/// is the header version at height `h` (every `h` below `height`'s window).
/// Walks every window from the first, so callers that ask often should
/// cache by window.
pub fn state_at(
    deployment: &Deployment,
    height: u64,
    params: &Params,
    version_at: impl Fn(u64) -> Option<u32>,
) -> DeploymentState {
    let window_len = params.activation_window;
    let mut state = DeploymentState::Defined;
    // `check_deployments` refuses a zero window; never divide by one.
    let windows = height.checked_div(window_len).unwrap_or(0);
    for window in 1..=windows {
        let first = (window - 1) * window_len;
        let signalled = (first..first + window_len)
            .filter(|h| version_at(*h).is_some_and(|v| signals(v, deployment.bit)))
            .count() as u64;
        state = next_state(deployment, state, window, signalled, params);
    }
    state
}

/// Checks a network's deployments against the rules of spec §4.9.
pub fn check_deployments(params: &Params) -> Result<(), &'static str> {
    let w = params.activation_window;
    if w == 0 || params.activation_threshold == 0 || params.activation_threshold > w {
        return Err("activation threshold must be within one window");
    }
    for d in params.deployments {
        if d.bit >= SIGNAL_BITS {
            return Err("deployment bit out of range");
        }
        if !d.start.is_multiple_of(w)
            || !d.timeout.is_multiple_of(w)
            || !d.min_active.is_multiple_of(w)
        {
            return Err("deployment heights must be multiples of the window");
        }
        if d.start >= d.timeout || d.min_active < d.start {
            return Err("deployment heights out of order");
        }
    }
    // A bit is busy from `start` until the later of `timeout` and
    // `min_active`: a deployment can stay locked in past its timeout, and
    // miners that still signal then must not count for another one.
    let busy_until = |d: &Deployment| d.timeout.max(d.min_active);
    for (i, a) in params.deployments.iter().enumerate() {
        for b in &params.deployments[i + 1..] {
            if a.bit == b.bit && a.start < busy_until(b) && b.start < busy_until(a) {
                return Err("two deployments share a bit at the same time");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Network, Params};
    use proptest::prelude::*;

    fn params(deployments: &'static [Deployment]) -> Params {
        Params {
            activation_window: 10,
            activation_threshold: 8,
            deployments,
            ..Network::Regtest.params().clone()
        }
    }

    const D: Deployment = Deployment {
        name: "test",
        bit: 5,
        start: 20,
        timeout: 60,
        min_active: 50,
    };

    /// Versions for a chain where window `k` has `per_window[k]` signalling
    /// blocks (the first ones of the window).
    fn chain(per_window: &[u64], window: u64) -> impl Fn(u64) -> Option<u32> + '_ {
        move |h| {
            let k = usize::try_from(h / window).ok()?;
            let signalling = per_window.get(k).copied().unwrap_or(0) > h % window;
            Some(if signalling { with_signal(3, D.bit) } else { 3 })
        }
    }

    #[test]
    fn signal_bits_sit_above_the_header_format() {
        assert!(signals(3 | 1 << 8, 0));
        assert!(signals(3 | 1 << 28, 20));
        // Bits 29 to 31 are reserved, never signals.
        assert!(!signals(3 | 1 << 29, 21));
        assert!(!signals(3 | 1 << 31, 23));
        assert_eq!(with_signal(3, 5), 3 | 1 << 13);
        assert_eq!(with_signal(3, 21), 3);
        assert_eq!(crate::block::header_format(with_signal(3, 20)), 3);
    }

    #[test]
    fn locks_in_at_the_threshold_and_activates_at_min_active() {
        let p = params(&[]);
        // Window 2 (heights 20–29) is the first counted; 8 of 10 signal.
        let mut per = vec![10, 10, 8];
        let at = |h, per: &[u64]| state_at(&D, h, &p, chain(per, 10));
        // Signals before `start` don't count.
        assert_eq!(at(19, &per), DeploymentState::Defined);
        assert_eq!(at(20, &per), DeploymentState::Started);
        assert_eq!(at(30, &per), DeploymentState::LockedIn);
        assert_eq!(at(49, &per), DeploymentState::LockedIn);
        assert_eq!(at(50, &per), DeploymentState::Active);
        assert_eq!(at(500, &per), DeploymentState::Active);
        // One short of the threshold: still started, then failed at timeout.
        per[2] = 7;
        assert_eq!(at(30, &per), DeploymentState::Started);
        assert_eq!(at(59, &per), DeploymentState::Started);
        assert_eq!(at(60, &per), DeploymentState::Failed);
    }

    #[test]
    fn the_last_window_before_the_timeout_can_still_lock_in() {
        let p = params(&[]);
        // Window 5 (50–59) is the last counted; the timeout is at 60.
        let per = [0, 0, 0, 0, 0, 9];
        assert_eq!(
            state_at(&D, 60, &p, chain(&per, 10)),
            DeploymentState::LockedIn
        );
        let per = [0, 0, 0, 0, 0, 0, 9];
        assert_eq!(
            state_at(&D, 70, &p, chain(&per, 10)),
            DeploymentState::Failed
        );
    }

    proptest! {
        /// Once active or failed, a deployment stays so; it is never active
        /// before `min_active`, and never locks in before `start`.
        #[test]
        fn states_only_move_forward(per in proptest::collection::vec(0u64..=10, 12)) {
            let p = params(&[]);
            let mut seen_final: Option<DeploymentState> = None;
            for h in (0..120).step_by(10) {
                let s = state_at(&D, h, &p, chain(&per, 10));
                if let Some(f) = seen_final {
                    prop_assert_eq!(s, f);
                }
                if matches!(s, DeploymentState::Active | DeploymentState::Failed) {
                    seen_final = Some(s);
                }
                if s == DeploymentState::Active {
                    prop_assert!(h >= D.min_active);
                }
                if matches!(s, DeploymentState::LockedIn | DeploymentState::Active) {
                    prop_assert!(h > D.start);
                }
            }
        }
    }

    #[test]
    fn a_zero_window_never_divides_by_zero() {
        let p = Params {
            activation_window: 0,
            ..params(&[])
        };
        assert_eq!(
            state_at(&D, 1_000, &p, |_| Some(3)),
            DeploymentState::Defined
        );
        assert!(check_deployments(&p).is_err());
    }

    #[test]
    fn every_network_has_valid_deployments() {
        for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            check_deployments(network.params()).unwrap();
        }
    }

    #[test]
    fn bad_deployments_are_refused() {
        static OVER: [Deployment; 2] = [
            D,
            Deployment {
                name: "other",
                start: 40,
                timeout: 80,
                ..D
            },
        ];
        assert!(check_deployments(&params(&OVER)).is_err());
        static ODD: [Deployment; 1] = [Deployment { start: 25, ..D }];
        assert!(check_deployments(&params(&ODD)).is_err());
        static BIT: [Deployment; 1] = [Deployment { bit: 21, ..D }];
        assert!(check_deployments(&params(&BIT)).is_err());
        static LATER: [Deployment; 1] = [Deployment {
            name: "later",
            start: 60,
            timeout: 100,
            min_active: 80,
            ..D
        }];
        // The same bit after the first one's timeout is fine.
        static SEQ: [Deployment; 2] = [D, LATER[0]];
        assert!(check_deployments(&params(&SEQ)).is_ok());
        // But not while the first could still be locked in.
        static LATE_ACTIVE: [Deployment; 2] = [
            Deployment {
                min_active: 80,
                ..D
            },
            LATER[0],
        ];
        assert!(check_deployments(&params(&LATE_ACTIVE)).is_err());
    }
}
