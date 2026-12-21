# 0063 — Light mode: approving a deep reorganisation

Date: 2026-10-22 · Status: accepted (owner: "go with your recommendations", B7 plan). Spec: `docs/spec/header-v4.md` §4.5. Related: ADR 0034 ("Changed by header v4").

## Context

Header-v4 §4.5 says a light client doesn't reorganise, without the user's action, more than `light_max_reorg` blocks below its checked tip (1,151 on mainnet and testnet, 10 on regtest), or onto a tip more than `stake_age − voter_period` blocks past the fork. Past those depths the stakes that signed the votes may have unstaked and their keys can be bought, or stakes created on the branch can't be checked. The client stops at its checked tip and reports the branch (`BranchStatus::NeedsApproval`). Something has to let the user act.

## Decision

1. **Only Advanced mode shows the approval,** on the Node tab, after typing "follow the other branch". The form shows the split height, the other branch's newest block, the number of blocks undone (or run past the split), both hashes, and says when to approve: only if the user knows the network moved there, from the project's announcements or their own full node. This is a UI rule, like every mode difference (`docs/design/engineering-rules.md`, Component boundaries: a mode changes only what's shown): `approve_light_fork` itself doesn't check the mode. A new split starts a fresh form, so words typed for one never approve another.
2. **Simple mode can't approve.** Its banner says the wallet has stopped at block N, that payments to the user shouldn't be counted on until this is settled, to update the app or turn on Advanced mode, and not to let anyone talk them into approving it.
3. **An approval names the fork and the tip shown** (`approve_light_fork(fork, tip)`). The fork must be the one waiting; the tip may be older than the branch's newest block (it grows while the user reads). It covers that branch only up to a tip it has reached, is never satisfied by the fork block itself, and is used once: the reorganisation it approves clears it, while ordinary follows (extensions, reorganisations within the limits) leave it waiting. It is held in memory only: after a restart the user approves again.
4. **Nothing is approved by default or by a timer,** and the client keeps following blocks that extend its own checked tip meanwhile (they are never limited, §4.5).

## Why

- **A Simple-mode user can't judge which side is honest,** and a deep split is the moment an attacker, who controls the user's nodes or has bought old stake keys, would coach them into the wrong one. A typed confirm in Advanced mode slows that down without stopping an informed user.
- **Updating the app is the normal way out.** A release ships a newer checkpoint, which covers an honest deep reorganisation without asking anyone.

## Limits

- **An honest deep reorganisation beyond the period states the client keeps** can't be checked at all: the wallet stays on its own chain until a release covers it (ADR 0064).
- **The typed words don't prove understanding.** They are a speed bump, like the typed backup check.
- **No password is asked** (B7 review suggestion, not taken): an approval moves no money, and a user coached into approving knows their password anyway. The wallet must be unlocked.
