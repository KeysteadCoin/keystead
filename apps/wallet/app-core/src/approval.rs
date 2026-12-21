//! How the native approval dialog is asked (pentest F-17, ADR 0086 item
//! 11): when it is shown, how long an answer must take to count, and
//! when the app refuses to ask at all.
//!
//! The dialog itself is the desktop shell's ([`ApprovalDialog`]); the rules
//! are here, so tests can drive them with a fake dialog and a fake clock.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use keystead_node::node::lock;

use crate::{Approval, UserError};

/// An approval given sooner than this after the dialog appeared is not
/// taken as one (review M3): a key already being pressed when it opened
/// (Enter or Space, typed for the page) would otherwise answer it unread.
pub const APPROVAL_MIN_DELAY: Duration = Duration::from_secs(1);

/// The same for the second ask, after a too-quick approval (ADR 0086):
/// longer, since the first was answered without being read.
pub const APPROVAL_AGAIN_DELAY: Duration = Duration::from_secs(3);

/// How long the dialog waits for Enter and Space to be let go before it is
/// shown. Bounded: a key held this long is not someone typing, and the
/// request is then refused ([`KEY_HELD`]) rather than shown under a held
/// key, where auto-repeat would answer it once the guard ran out.
pub const KEY_RELEASE_WAIT: Duration = Duration::from_secs(2);

/// How often the keys are checked while waiting for them.
const KEY_POLL: Duration = Duration::from_millis(20);

/// Said when a key stayed held down past [`KEY_RELEASE_WAIT`].
pub const KEY_HELD: &str = "This was refused because a key was held down when it would have \
                            asked you. Take your hands off the keyboard and try again.";

/// Said above a dialog asked again after an approval that came too fast.
pub const ASKED_AGAIN: &str = "That was answered too quickly to have been read. Read it, then \
                               answer again: an answer in the next 3 seconds isn't taken.";

/// The native dialog, as the desktop shell shows it.
pub trait ApprovalDialog {
    /// True while Enter or Space is held down. Where the system can't say
    /// (macOS and Linux for now: no key-state call without a new
    /// dependency), false: only the timing guard applies there.
    fn confirm_key_down(&self) -> bool;
    /// Waits, between key checks.
    fn wait(&self, how_long: Duration);
    /// Shows the dialog (`again`: asked once more, saying why), waits for
    /// an answer, and returns whether the user approved and how long the
    /// dialog was on screen, timed from when it was shown.
    fn show(&self, approval: &Approval, again: bool) -> (bool, Duration);
}

/// Asks through `dialog`, and takes only an unhurried approval: the dialog
/// is shown only once Enter and Space are both up, and an approval sooner
/// than [`APPROVAL_MIN_DELAY`] after it appeared is asked once more,
/// where one sooner than [`APPROVAL_AGAIN_DELAY`] counts as a cancel. For a
/// dialog that can't be told to focus its cancel button. An error
/// ([`KEY_HELD`]) when a key stays held, as nothing was asked.
pub fn careful_approval(
    dialog: &dyn ApprovalDialog,
    approval: &Approval,
) -> Result<bool, UserError> {
    for (again, min_delay) in [(false, APPROVAL_MIN_DELAY), (true, APPROVAL_AGAIN_DELAY)] {
        if !keys_released(dialog) {
            return Err(KEY_HELD.into());
        }
        let (approved, took) = dialog.show(approval, again);
        if !approved {
            return Ok(false);
        }
        if took >= min_delay {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Waits up to [`KEY_RELEASE_WAIT`] for Enter and Space to be up.
fn keys_released(dialog: &dyn ApprovalDialog) -> bool {
    let mut waited = Duration::ZERO;
    while dialog.confirm_key_down() {
        if waited >= KEY_RELEASE_WAIT {
            return false;
        }
        dialog.wait(KEY_POLL);
        waited += KEY_POLL;
    }
    true
}

/// The first pause after a cancelled approval (ADR 0086 item 11).
pub const FIRST_PAUSE: Duration = Duration::from_secs(5);
/// The longest pause: each cancel in a row doubles it up to this.
pub const LONGEST_PAUSE: Duration = Duration::from_secs(5 * 60);

/// Said when a request comes while another approval is open.
pub const ONE_AT_A_TIME: &str =
    "Another approval is already open. Answer that one first, then try again.";

/// One approval dialog at a time, and a growing pause after each cancel
/// (ADR 0086 item 11): a script in the page can't stack dialogs, or keep
/// putting one up until a tired user approves. An approval, or a restart
/// (the gate lives only in memory), ends the pause.
pub(crate) struct ApprovalGate {
    first_pause: Duration,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    open: bool,
    /// Cancels in a row since the last approval.
    cancels: u32,
    paused_until: Option<Instant>,
}

impl ApprovalGate {
    pub(crate) fn new(first_pause: Duration) -> Self {
        ApprovalGate {
            first_pause,
            state: Mutex::new(GateState::default()),
        }
    }

    /// The pause after `cancels` cancels in a row (at least 1).
    fn pause(&self, cancels: u32) -> Duration {
        let doublings = cancels.saturating_sub(1).min(16);
        self.first_pause
            .saturating_mul(1u32 << doublings)
            .min(LONGEST_PAUSE)
    }

    /// Asks through `ask`, if no approval is open and no pause is running
    /// at `now()`. True only if approved. An error from `ask` (refused
    /// before anything was shown) is passed on and counts as no cancel.
    pub(crate) fn ask(
        &self,
        now: impl Fn() -> Instant,
        ask: impl FnOnce() -> Result<bool, UserError>,
    ) -> Result<bool, UserError> {
        {
            let mut state = lock(&self.state);
            if state.open {
                return Err(ONE_AT_A_TIME.into());
            }
            if let Some(until) = state.paused_until {
                let left = until.saturating_duration_since(now());
                if !left.is_zero() {
                    return Err(paused_text(left));
                }
            }
            state.open = true;
        }
        // Closed again even if `ask` panics, or every later request would
        // be refused until a restart.
        let open = Open(self);
        let approved = ask()?;
        let mut state = lock(&self.state);
        if approved {
            state.cancels = 0;
            state.paused_until = None;
        } else {
            state.cancels = state.cancels.saturating_add(1);
            state.paused_until = Some(now() + self.pause(state.cancels));
        }
        drop(state);
        drop(open);
        Ok(approved)
    }
}

/// Marks the gate closed when dropped.
struct Open<'a>(&'a ApprovalGate);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).open = false;
    }
}

/// "Approval paused for N seconds after a cancelled request", N rounded up.
fn paused_text(left: Duration) -> UserError {
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    format!(
        "Approval paused for {seconds} second{} after a cancelled request.",
        if seconds == 1 { "" } else { "s" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A dialog that answers from a list, with Enter or Space held for the
    /// first `held` key checks.
    struct Fake {
        held: Cell<usize>,
        answers: RefCell<Vec<(bool, Duration)>>,
        /// What happened, in order: "wait", "show", "again".
        seen: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn new(held: usize, answers: Vec<(bool, Duration)>) -> Self {
            Fake {
                held: Cell::new(held),
                answers: RefCell::new(answers.into_iter().rev().collect()),
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl ApprovalDialog for Fake {
        fn confirm_key_down(&self) -> bool {
            let held = self.held.get();
            self.held.set(held.saturating_sub(1));
            held > 0
        }
        fn wait(&self, _: Duration) {
            self.seen.borrow_mut().push("wait");
        }
        fn show(&self, _: &Approval, again: bool) -> (bool, Duration) {
            self.seen
                .borrow_mut()
                .push(if again { "again" } else { "show" });
            self.answers.borrow_mut().pop().unwrap()
        }
    }

    fn approval() -> Approval {
        Approval {
            title: "Send money".into(),
            message: "Send 1 KSTD".into(),
            accept: "Send".into(),
        }
    }

    fn answers(held: usize, list: Vec<(bool, Duration)>) -> (bool, Vec<&'static str>) {
        let fake = Fake::new(held, list);
        let approved = careful_approval(&fake, &approval()).unwrap();
        (approved, fake.seen.into_inner())
    }

    /// Review M3 and ADR 0086: an approval given before the dialog could be
    /// read isn't taken: it is asked once more, with a longer guard, and a
    /// second too-quick one is a cancel.
    #[test]
    fn a_too_quick_approval_is_asked_again_and_then_refused() {
        let slow = Duration::from_millis(1500);
        let quick = Duration::from_millis(50);
        let long = Duration::from_millis(3200);
        assert_eq!(answers(0, vec![(true, slow)]), (true, vec!["show"]));
        assert_eq!(answers(0, vec![(false, slow)]), (false, vec!["show"]));
        assert_eq!(answers(0, vec![(false, quick)]), (false, vec!["show"]));
        assert_eq!(
            answers(0, vec![(true, APPROVAL_MIN_DELAY)]),
            (true, vec!["show"])
        );
        assert_eq!(
            answers(0, vec![(true, quick), (true, long)]),
            (true, vec!["show", "again"])
        );
        // The second ask waits 3 s: 1.5 s is still too quick there.
        assert_eq!(
            answers(0, vec![(true, quick), (true, slow)]),
            (false, vec!["show", "again"])
        );
        assert_eq!(
            answers(0, vec![(true, quick), (true, APPROVAL_AGAIN_DELAY)]),
            (true, vec!["show", "again"])
        );
        assert_eq!(
            answers(0, vec![(true, quick), (false, long)]),
            (false, vec!["show", "again"])
        );
    }

    /// ADR 0086: the dialog is shown only once Enter and Space are up; a
    /// key held past the bounded wait refuses without showing it.
    #[test]
    fn the_dialog_waits_for_enter_and_space_to_be_let_go() {
        let slow = Duration::from_millis(1500);
        assert_eq!(
            answers(3, vec![(true, slow)]),
            (true, vec!["wait", "wait", "wait", "show"])
        );
        let polls = usize::try_from(KEY_RELEASE_WAIT.as_millis() / KEY_POLL.as_millis()).unwrap();
        let fake = Fake::new(polls + 1, vec![(true, slow)]);
        assert_eq!(
            careful_approval(&fake, &approval()),
            Err(KEY_HELD.to_string())
        );
        let seen = fake.seen.into_inner();
        assert!(!seen.contains(&"show"));
        assert_eq!(seen.len(), polls);
        // Checked again before the second ask.
        assert_eq!(
            answers(
                0,
                vec![(true, Duration::ZERO), (true, Duration::from_secs(4))]
            ),
            (true, vec!["show", "again"])
        );
    }

    /// A clock the test moves by hand.
    struct Clock(Cell<Instant>);
    impl Clock {
        fn now(&self) -> Instant {
            self.0.get()
        }
        fn pass(&self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }

    /// ADR 0086: after each cancel, a pause of 5 s doubling to at most
    /// 5 minutes; an approval ends it.
    #[test]
    fn each_cancel_pauses_approvals_longer_until_one_is_approved() {
        let gate = ApprovalGate::new(FIRST_PAUSE);
        let clock = Clock(Cell::new(Instant::now()));
        let now = || clock.now();
        assert_eq!(gate.ask(now, || Ok(false)), Ok(false));
        assert_eq!(
            gate.ask(now, || Ok(true)),
            Err("Approval paused for 5 seconds after a cancelled request.".into())
        );
        clock.pass(Duration::from_millis(4500));
        assert_eq!(
            gate.ask(now, || Ok(true)),
            Err("Approval paused for 1 second after a cancelled request.".into())
        );
        clock.pass(Duration::from_millis(500));
        // Cancelled again: 10 s, then 20 s, ... up to 5 minutes.
        let mut expect = 10;
        for _ in 0..8 {
            assert_eq!(gate.ask(now, || Ok(false)), Ok(false));
            assert_eq!(
                gate.ask(now, || Ok(true)),
                Err(format!(
                    "Approval paused for {expect} seconds after a cancelled request."
                ))
            );
            clock.pass(Duration::from_secs(expect));
            expect = (expect * 2).min(300);
        }
        assert_eq!(gate.pause(40), LONGEST_PAUSE);
        // An approval resets it: the next cancel pauses 5 s again.
        assert_eq!(gate.ask(now, || Ok(true)), Ok(true));
        assert_eq!(gate.ask(now, || Ok(false)), Ok(false));
        assert_eq!(
            gate.ask(now, || Ok(true)),
            Err("Approval paused for 5 seconds after a cancelled request.".into())
        );
    }

    /// ADR 0086: a second request while a dialog is open is refused, and
    /// the gate opens again once it is answered, even by a panic.
    #[test]
    fn only_one_approval_is_open_at_a_time() {
        let gate = ApprovalGate::new(FIRST_PAUSE);
        let inner = RefCell::new(None);
        assert_eq!(
            gate.ask(Instant::now, || {
                *inner.borrow_mut() = Some(gate.ask(Instant::now, || Ok(true)));
                Ok(true)
            }),
            Ok(true)
        );
        assert_eq!(inner.into_inner(), Some(Err(ONE_AT_A_TIME.into())));
        assert_eq!(gate.ask(Instant::now, || Ok(true)), Ok(true));
        // Refused before asking: passed on, and no pause follows.
        assert_eq!(
            gate.ask(Instant::now, || Err(KEY_HELD.into())),
            Err(KEY_HELD.to_string())
        );
        assert_eq!(gate.ask(Instant::now, || Ok(true)), Ok(true));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = gate.ask(Instant::now, || panic!("dialog failed"));
        }));
        assert!(panicked.is_err());
        assert_eq!(gate.ask(Instant::now, || Ok(true)), Ok(true));
    }
}
