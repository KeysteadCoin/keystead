//! Inheritance plans in the app (ADR 0051): what the screens show, and
//! the moves they confirm. Keys never come here: the codes are public keys
//! and plan details, and every move is built and signed in wallet-core.

use std::path::{Path, PathBuf};

use keystead_common::address;
use keystead_consensus::Network;
use keystead_wallet_core::inheritance::{min_wait, BLOCKS_PER_DAY};
use keystead_wallet_core::{PreparedSend, StakingMove, Wallet, WalletError};
use serde::Serialize;

use crate::{say, AppCore, SendPreview, StakingPreview, UserError};

/// A wait the owner can choose, in blocks, with its plain name.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct WaitChoice {
    pub blocks: u32,
    pub label: String,
}

/// The plan that is on (or being set up).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct InheritancePlan {
    /// False until the transaction starting it is in a block.
    pub confirmed: bool,
    pub address: String,
    pub wait_blocks: u32,
    pub wait_label: String,
    /// KSTD in the plan (not staked).
    pub covered: String,
    /// KSTD staked in the plan. Their wait restarts only when unstaked
    /// and staked again.
    pub staked: String,
    pub has_stakes: bool,
    /// Spendable KSTD outside the plan; "I'm still here" moves it in.
    pub uncovered: String,
    pub has_uncovered: bool,
    /// KSTD outside the plan still maturing or unlocking: "I'm still here"
    /// moves it in once it is spendable.
    pub uncovered_later: String,
    pub has_uncovered_later: bool,
    /// KSTD staked outside the plan (staked before it started): covered
    /// only once unstaked, unlocked and moved in.
    pub staked_outside: String,
    pub has_staked_outside: bool,
    /// Blocks until the heir could first claim (non-staked coins).
    pub blocks_until_claimable: Option<u64>,
    /// The heir could claim some of it now.
    pub claimable_now: bool,
    /// The same in days, rounded down: what Simple mode says.
    pub days_until_claimable: Option<u64>,
    pub stake_days_until_claimable: Option<u64>,
    /// Time to say "I'm still here".
    pub refresh_due: bool,
    /// For the heir's letter. Public: it moves nothing.
    pub claim_code: String,
}

/// An inheritance this wallet is heir to.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct InheritanceClaim {
    pub index: usize,
    pub wait_label: String,
    /// Not claimable yet.
    pub waiting: String,
    /// Can be claimed now.
    pub claimable: String,
    pub can_claim: bool,
    /// The owner's stakes in the plan.
    pub staked: String,
    pub has_stakes: bool,
    /// The owner's stakes whose wait is over: each can be unstaked, which
    /// keeps it in the plan and starts the wait again.
    pub stakes_ready: usize,
    pub days_until_claimable: Option<u64>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct InheritanceInfo {
    pub plan: Option<InheritancePlan>,
    /// Still at the address of an ended plan.
    pub leftovers: String,
    pub has_leftovers: bool,
    pub claims: Vec<InheritanceClaim>,
    /// Inheritances were forgotten (the safety record was reset): add
    /// their claim codes again.
    pub claims_lost: bool,
    pub wait_choices: Vec<WaitChoice>,
    /// The choice to suggest.
    pub default_wait: u32,
}

/// How long `blocks` is, in plain words.
fn wait_label(blocks: u32) -> String {
    let days = blocks / BLOCKS_PER_DAY;
    match days {
        0 => format!("{blocks} blocks (a test-network wait)"),
        d if d % 365 == 0 => {
            let years = d / 365;
            if years == 1 {
                "1 year".into()
            } else {
                format!("{years} years")
            }
        }
        d if d % 30 == 0 && d < 365 => format!("{} months", d / 30),
        d => format!("{d} days"),
    }
}

fn days(blocks: u64) -> u64 {
    blocks / u64::from(BLOCKS_PER_DAY)
}

/// Rounds of looking without the wallet while it catches up, and how
/// many blocks the finish may be left to read while holding it.
const CATCH_UP_ROUNDS: usize = 10;
const CLOSE_ENOUGH: u64 = 10;

/// What a move is, for the confirmation screen.
const START: &str = "start";
const REFRESH: &str = "refresh";
const END: &str = "end";
const LEFTOVERS: &str = "leftovers";
const CLAIM: &str = "claim";
/// An heir's unstake: confirmed by [`AppCore::confirm_move`] like the
/// rest, but sent as a staking move.
pub(crate) const UNSTAKE: &str = "unstake";

/// A move in plain words, for the approval dialog (pentest F-17).
pub(crate) fn describe_move(kind: &str) -> &'static str {
    match kind {
        START => "Start your inheritance plan",
        REFRESH => "Renew your inheritance plan",
        END => "End your inheritance plan",
        LEFTOVERS => "Move money left behind by an earlier plan",
        CLAIM => "Claim an inheritance",
        _ => "An inheritance plan move",
    }
}

impl AppCore {
    /// Like family recovery, inheritance plans stay on test networks until
    /// audited (ADR 0051).
    pub fn inheritance_allowed(&self) -> Result<(), UserError> {
        if self.network == Network::Mainnet {
            return Err("Inheritance plans are available on test networks only until they have been independently audited.".into());
        }
        Ok(())
    }

    /// The waits on offer: the only ones a plan may be started with.
    fn wait_choices(&self) -> Vec<WaitChoice> {
        let shortest = min_wait(self.params);
        let mut choices: Vec<WaitChoice> = [180, 365, 730, 1825]
            .iter()
            .map(|d| d * BLOCKS_PER_DAY)
            .filter(|b| *b >= shortest)
            .map(|blocks| WaitChoice {
                blocks,
                label: wait_label(blocks),
            })
            .collect();
        if shortest < 180 * BLOCKS_PER_DAY {
            choices.insert(
                0,
                WaitChoice {
                    blocks: shortest,
                    label: wait_label(shortest),
                },
            );
        }
        choices
    }

    /// Plans, inheritances and the waits on offer.
    pub fn inheritance_info(&self) -> Result<InheritanceInfo, UserError> {
        self.inheritance_allowed()?;
        let choices = self.wait_choices();
        self.with_wallet(|active| {
            let wallet = &active.wallet;
            let synced = wallet.synced_height().map_err(say)?;
            let next = synced + 1;
            let plan = wallet.plan_status().map_err(say)?.map(|s| {
                let until = s.claimable_from.map(|h| h.saturating_sub(next));
                InheritancePlan {
                    confirmed: s.confirmed,
                    address: s.address,
                    wait_blocks: s.after,
                    wait_label: wait_label(s.after),
                    covered: s.covered.to_kstd_string(),
                    staked: s.staked.to_kstd_string(),
                    has_stakes: !s.staked.is_zero(),
                    uncovered: s.uncovered.to_kstd_string(),
                    has_uncovered: !s.uncovered.is_zero(),
                    uncovered_later: s.uncovered_later.to_kstd_string(),
                    has_uncovered_later: !s.uncovered_later.is_zero(),
                    staked_outside: s.staked_outside.to_kstd_string(),
                    has_staked_outside: !s.staked_outside.is_zero(),
                    blocks_until_claimable: until,
                    claimable_now: until == Some(0),
                    days_until_claimable: until.map(days),
                    stake_days_until_claimable: s
                        .stakes_claimable_from
                        .map(|h| days(h.saturating_sub(next))),
                    refresh_due: s.refresh_due,
                    claim_code: s.claim_code,
                }
            });
            let leftovers = wallet.plan_leftovers().map_err(say)?;
            let claims = wallet
                .claims()
                .map_err(say)?
                .into_iter()
                .map(|c| InheritanceClaim {
                    index: c.index,
                    wait_label: wait_label(c.after),
                    waiting: c.waiting.to_kstd_string(),
                    claimable: c.claimable.to_kstd_string(),
                    can_claim: !c.claimable.is_zero(),
                    staked: c.staked.to_kstd_string(),
                    has_stakes: !c.staked.is_zero(),
                    stakes_ready: c.unstakable.len(),
                    days_until_claimable: c.claimable_from.map(|h| days(h.saturating_sub(next))),
                })
                .collect();
            Ok(InheritanceInfo {
                plan,
                leftovers: leftovers.to_kstd_string(),
                has_leftovers: !leftovers.is_zero(),
                claims,
                claims_lost: wallet.claims_lost().map_err(say)?,
                default_wait: choices
                    .iter()
                    .find(|c| c.blocks == 365 * BLOCKS_PER_DAY)
                    .or(choices.first())
                    .map_or(0, |c| c.blocks),
                wait_choices: choices,
            })
        })
    }

    /// A code to give someone who is naming this wallet as their heir.
    pub fn heir_code(&self) -> Result<String, UserError> {
        self.inheritance_allowed()?;
        self.with_wallet(|active| active.wallet.heir_code().map_err(say))
    }

    /// Adds an inheritance from the claim code in an owner's letter, and
    /// looks for its coins. For an old plan the looking can take minutes,
    /// which the screen says; the wallet is held only to check the code
    /// first and to keep what was found, so the rest of the app carries on.
    pub fn add_claim(&self, code: &str) -> Result<(), UserError> {
        self.inheritance_allowed()?;
        let mut search = self.with_wallet(|active| active.wallet.start_claim(code).map_err(say))?;
        // A wallet still catching up moves on while this looks: follow it,
        // so the finish has only a few blocks left to read.
        for _ in 0..CATCH_UP_ROUNDS {
            self.with_source(|source| search.search(source))
                .map_err(say)?;
            let tip = self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
            if tip <= search.until().saturating_add(CLOSE_ENOUGH) {
                break;
            }
            search.extend(tip);
        }
        self.with_wallet(|active| {
            self.with_source(|source| active.wallet.finish_claim(search, source))
                .map_err(say)
        })
    }

    /// Starts a plan: shown and confirmed like a payment
    /// ([`AppCore::confirm_send`]).
    pub fn prepare_plan(
        &self,
        heir_code: &str,
        wait_blocks: u32,
    ) -> Result<SendPreview, UserError> {
        self.inheritance_allowed()?;
        // Only a wait that was offered: no plan the heir waits decades on.
        if !self.wait_choices().iter().any(|c| c.blocks == wait_blocks) {
            return Err("Choose one of the waits shown.".into());
        }
        self.prepare_inheritance(START, |w| w.prepare_plan(heir_code, wait_blocks))
    }

    /// "I'm still here".
    pub fn prepare_plan_refresh(&self) -> Result<SendPreview, UserError> {
        self.prepare_inheritance(REFRESH, Wallet::prepare_plan_refresh)
    }

    pub fn prepare_end_plan(&self) -> Result<SendPreview, UserError> {
        self.prepare_inheritance(END, Wallet::prepare_end_plan)
    }

    pub fn prepare_move_leftovers(&self) -> Result<SendPreview, UserError> {
        self.prepare_inheritance(LEFTOVERS, Wallet::prepare_move_leftovers)
    }

    pub fn prepare_claim(&self, index: usize) -> Result<SendPreview, UserError> {
        self.prepare_inheritance(CLAIM, |w| w.prepare_claim(index))
    }

    /// Unstakes one of the owner's stakes in inheritance `index` whose wait
    /// is over. Consensus keeps it at the plan's address, so the owner can
    /// still move it and the heir's wait starts again (ADR 0050). Sent
    /// only by [`AppCore::confirm_move`] naming it.
    pub fn prepare_claim_unstake(&self, index: usize) -> Result<StakingPreview, UserError> {
        self.inheritance_allowed()?;
        self.ready_to_send()?;
        self.with_wallet(|active| {
            let wallet = &active.wallet;
            let claim = wallet
                .claims()
                .map_err(say)?
                .into_iter()
                .find(|c| c.index == index)
                .ok_or("That inheritance was not found.")?;
            let stake = claim
                .unstakable
                .first()
                .ok_or("None of the owner's stakes can be unstaked yet.")?;
            let prepared = wallet.prepare_unstake(stake).map_err(say)?;
            let StakingMove::Unstaked(back) = prepared.action else {
                return Err("could not build the unstake".into());
            };
            let preview = StakingPreview {
                action: UNSTAKE.into(),
                amount: back.to_kstd_string(),
                fee: prepared.fee.to_kstd_string(),
                // Claimable once both the unlock and the heir's new wait
                // are over.
                wait_blocks: wallet.unlock_delay().max(u64::from(claim.after)),
            };
            active.prepared_staking = Some(prepared);
            active.heir_unstake = true;
            Ok(preview)
        })
    }

    /// Prepares a move within the wallet, as [`AppCore::prepare_combine`]
    /// does: any payment shown before and not sent stops counting, and a
    /// staking preview is dropped (both could pick the same coins).
    fn prepare_inheritance(
        &self,
        kind: &'static str,
        make: impl FnOnce(&Wallet) -> Result<PreparedSend, WalletError>,
    ) -> Result<SendPreview, UserError> {
        self.inheritance_allowed()?;
        self.ready_to_send()?;
        self.with_wallet(|active| {
            if let Some(old) = active.prepared.take() {
                active.wallet.cancel_prepared(old).map_err(say)?;
            }
            active.prepared_staking = None;
            active.heir_unstake = false;
            let prepared = make(&active.wallet).map_err(say)?;
            let address = address::encode(self.params.hrp, &prepared.recipient().0).map_err(say)?;
            let mut preview = Self::show(active, prepared, address);
            preview.new_recipient = false;
            preview.inheritance = Some(kind.to_string());
            active.prepared_move = Some(kind);
            Ok(preview)
        })
    }

    /// Writes the heir's letter into `folder` and returns its path. It
    /// holds the claim code (public: it moves nothing) and plain steps; no
    /// recovery words, keys or pieces. An existing file is never replaced.
    pub fn write_inheritance_letter(
        &self,
        heir_name: &str,
        folder: &Path,
    ) -> Result<String, UserError> {
        let (name, plan) = self.letter_ready(heir_name)?;
        let page = letter(name, &plan, self.network.name());
        let path = free_path(folder, name)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, page.as_bytes()))
            .map_err(|_| "The letter could not be saved in that folder.".to_string())?;
        Ok(path.display().to_string())
    }
}

impl AppCore {
    /// Whether a letter can be written, checked before the folder is asked
    /// for: the network, the name, and a confirmed plan.
    pub fn check_letter(&self, heir_name: &str) -> Result<(), UserError> {
        self.letter_ready(heir_name).map(|_| ())
    }

    fn letter_ready<'a>(
        &self,
        heir_name: &'a str,
    ) -> Result<(&'a str, InheritancePlan), UserError> {
        self.inheritance_allowed()?;
        let name = heir_name.trim();
        if name.is_empty()
            || name.chars().count() > 40
            // Not only controls: no character that hides or reorders text
            // (a bidirectional override, say) on the printed letter, the
            // same rule as family-recovery names (pentest F-21).
            || keystead_wallet_core::link::display_safe(name) != name
            || !name.chars().any(char::is_alphanumeric)
        {
            return Err("Enter your heir's first name (up to 40 letters).".into());
        }
        let plan = self
            .inheritance_info()?
            .plan
            .filter(|p| p.confirmed)
            .ok_or("Set up a plan first, and wait until it is in a block.")?;
        Ok((name, plan))
    }
}

/// A file name for the letter that doesn't exist yet in `folder`.
fn free_path(folder: &Path, name: &str) -> Result<PathBuf, UserError> {
    // Only letters, digits and spaces from the name go into the file name.
    let safe: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ')
        .collect();
    for n in 1..100 {
        let file = if n == 1 {
            format!("Keystead inheritance letter - for {safe}.html")
        } else {
            format!("Keystead inheritance letter - for {safe} ({n}).html")
        };
        let path = folder.join(file);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err("That folder already holds many letters. Choose another folder.".into())
}

fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            other => other.to_string(),
        })
        .collect()
}

/// The letter: an inert page (no scripts, no links that load anything).
fn letter(heir: &str, plan: &InheritancePlan, network: &str) -> String {
    let heir = escape(heir);
    let code = escape(&plan.claim_code);
    let wait = escape(&plan.wait_label);
    let network = escape(network);
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>Keystead inheritance letter</title>
<style>body{{font:16px/1.5 Georgia,serif;max-width:40em;margin:2em auto;padding:0 1em}}
code{{font-size:15px;word-break:break-all;display:block;border:1px solid #000;padding:.75em}}</style>
</head><body>
<h1>For {heir}: how to receive my Keystead money</h1>
<p>I have named you in an inheritance plan in my Keystead wallet. Keystead is a digital
currency, and its wallet is a program that runs on a computer.</p>
<p>Any of my money in the plan that sits untouched for <strong>{wait}</strong> can be moved
by you to your own Keystead wallet. Until then, only I can move it. When I confirm in my
wallet that I am still here, the wait starts again for the money it moves (money I have
staked keeps its own wait).</p>
<h2>What to do</h2>
<ol>
<li>Install the Keystead wallet from the official Keystead website, on your own computer.
Never install it from a link someone sends you.</li>
<li>Open the same wallet you used to give me your "heir code". If you made a new one, the
code below will not work for it.</li>
<li>Go to Settings, then Inheritance, then "Add an inheritance", and type the code below
exactly.</li>
<li>Your wallet shows the money and when you can claim it. When the wait is over, press
"Claim". Until you do, I can still move it, so you may see the amount change.</li>
</ol>
<h2>Claim code ({network} network)</h2>
<code>{code}</code>
<h2>Good to know</h2>
<ul>
<li>This letter holds no password, no recovery words and no keys. On its own it cannot move
any money.</li>
<li>Anyone who reads this code can see how much money is in the plan. Keep it private.</li>
<li>No one from Keystead will ever ask you for your recovery words. Anyone who does is
trying to steal from you.</li>
</ul>
</body></html>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_have_plain_names() {
        assert_eq!(wait_label(365 * BLOCKS_PER_DAY), "1 year");
        assert_eq!(wait_label(730 * BLOCKS_PER_DAY), "2 years");
        assert_eq!(wait_label(180 * BLOCKS_PER_DAY), "6 months");
        assert_eq!(wait_label(40), "40 blocks (a test-network wait)");
        assert_eq!(wait_label(100 * BLOCKS_PER_DAY), "100 days");
    }

    #[test]
    fn the_letter_is_inert_and_holds_only_public_things() {
        let plan = InheritancePlan {
            confirmed: true,
            address: "rkstd1address".into(),
            wait_blocks: 365 * BLOCKS_PER_DAY,
            wait_label: "1 year".into(),
            covered: "1".into(),
            staked: "0".into(),
            has_stakes: false,
            uncovered: "0".into(),
            has_uncovered: false,
            uncovered_later: "0".into(),
            has_uncovered_later: false,
            staked_outside: "0".into(),
            has_staked_outside: false,
            blocks_until_claimable: None,
            claimable_now: false,
            days_until_claimable: None,
            stake_days_until_claimable: None,
            refresh_due: false,
            claim_code: "rkstdclaim1code".into(),
        };
        let page = letter("<script>Sam</script>", &plan, "regtest");
        assert!(page.contains("rkstdclaim1code"));
        assert!(page.contains("1 year"));
        assert!(page.contains("&lt;script&gt;Sam"));
        assert!(!page.contains("<script>"));
        assert!(page.contains("default-src 'none'"));
        // No address: the code is all the heir needs.
        assert!(!page.contains("rkstd1address"));
    }

    #[test]
    fn letters_never_replace_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = free_path(dir.path(), "Sam/../x").unwrap();
        assert!(first.ends_with("Keystead inheritance letter - for Samx.html"));
        std::fs::write(&first, "kept").unwrap();
        let second = free_path(dir.path(), "Sam/../x").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "kept");
    }
}
