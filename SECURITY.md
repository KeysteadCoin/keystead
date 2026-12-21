# Keystead security and bug bounty

> **Status: active on the public testnet.** Reports are accepted now; testnet findings are paid in mainnet KSTD after launch (see §5), and mainnet reward amounts take effect at mainnet launch. Still being finalized: the safe-harbor wording (§6) is pending legal review, and the PGP key and GitHub private-reporting channel are being set up — until then, **security@keysteadcoin.com** is the live contact.

Keystead holds people's money. If you find a way to break it, we want to hear from you before anyone else does, and we'll pay you for it.

---

## 1. How to report

- **Report privately.** Don't open a public issue, post on Bitcointalk or social media, or tell anyone else until the bug is fixed.
- **Where:** email **security@keysteadcoin.com**. Once the project's PGP key is published, its address will be listed in `https://keysteadcoin.com/.well-known/security.txt`; encrypt to it from then on. GitHub's private vulnerability reporting opens when the source code is published.
- **What to send:**
  - what's wrong, and which component and version (commit hash or release);
  - the steps to reproduce it, ideally a script or test that runs on **regtest or testnet**;
  - what an attacker could do with it;
  - an address to pay the reward to (any supported coin), and a name or handle for the hall of fame if you want credit.
- **Pseudonymous reports are welcome.** You don't need to give your real name.

## 2. What happens next

| Step | Target time |
|---|---|
| We confirm we received it | 3 days |
| First assessment (is it real, how severe) | 10 days |
| Fix released, or a plan with a date | Critical: as fast as possible · High: 30 days · Medium/Low: next regular release |
| Reward paid | Within 14 days after the fix ships |
| Public write-up (with your credit, if you want it) | After the fix has been out long enough for nodes and wallets to update |

If a bug is being actively exploited, we may move faster and publish less detail at first.

## 3. Scope

**In scope:**
- **Consensus:** anything that splits the chain, lets someone create coins beyond the schedule, breaks the 21,000,000 cap, bypasses the reward splits (99 / 0.5 / 0.5), breaks staker voting or finality, or lets a minority rewrite history.
- **Mining:** multi-algorithm work, the 40% cap and escape, AuxPoW and Monero merged-mining proofs, difficulty adjustment.
- **Node and P2P:** remote crashes, memory or disk exhaustion, peer-ban bypasses, and denial of service from a single cheap peer.
- **Wallet (desktop and phone):** key or recovery-phrase leakage, keys crossing into the UI layer, signing something the user didn't approve, wrong amounts or addresses on confirmation screens, staking double-sign protection failing, and family recovery or inheritance flaws.
- **Light wallet:** following an invalid chain, accepting forged stake roots, votes or finality.
- **Encrypted chat:** reading or forging messages, or linking a chat identity to wallet funds.
- **Official pool and merge-mining listener** (once live): stolen shares or payouts, and fee-split bypass.
- **Market, pools and custody** (once live): theft or loss of pooled funds, ledger and on-chain balances drifting apart without the reconciliation halt catching it, withdrawal-limit bypass, and price manipulation beyond the published guard bands.
- **Cryptography:** misuse of the libraries we rely on (secp256k1, ed25519, BLS/blst, ChaCha20-Poly1305, Argon2, BIP-39/32, SLIP-39) and the RandomX, KawPow and scrypt bindings.

**Out of scope:**
- Attacks that need majority hashrate **and** majority stake. That's the design's stated security limit, not a bug. If you can do it with **less**, that **is** in scope.
- Social engineering, phishing or physical attacks on Keystead users, contributors or infrastructure.
- Spam or volume-based denial of service that needs real resources proportional to the damage.
- Bugs in third-party software (Bitcoin, Litecoin, Monero, wallets, exchanges) unless Keystead's use of it is what's wrong. Report those upstream, though we'll still credit how it affects Keystead.
- Findings from automated scanners without a demonstrated, working impact.
- Missing best practices with no concrete attack (for example "should use a newer TLS setting").
- Anything already listed as a known limit in the whitepaper (`https://keysteadcoin.com/whitepaper`) or, once the source is public, in its specification (`docs/spec/`) and decision records (`docs/decisions/`), unless you show it's worse than documented. Until then, if you aren't sure whether something is a known limit, ask.
- Meme Markets tokens and projects listed on the market: the tokens themselves aren't Keystead's code. Bugs in **Keystead's** Meme Markets rules (anti-sniping, curve, locked pools) **are** in scope.

## 4. Rules

- **Test on regtest or testnet only.** Never run attacks against mainnet or against other people's nodes, wallets or funds.
- **Don't access, move or keep anyone else's coins or data.** If proving a bug would require it, stop and report with what you have; we'll verify it together.
- **Don't degrade the network for others.** No sustained denial of service on public infrastructure, even on testnet.
- **One bug per report.** Chains of bugs that only work together count as one report at the severity of the combined impact.
- **First valid report wins.** Duplicates of an open report aren't paid, but are credited if they add something new.
- **Give us reasonable time to fix it** before going public (see §2). If we stop responding, tell us you're about to publish; we'd rather hear it than read it.

## 5. Rewards

Paid in **KSTD**. Amounts are set by severity and actual impact, not by the effort it took. Every reward comes from the **dev fund** (and, while it is small, the founder's own mined KSTD), so these are the launch amounts: **they grow as the dev fund grows,** and this table is updated publicly when they do. Because they are in KSTD, their value rises with the coin's.

| Severity | Examples | Mainnet (launch amounts) |
|---|---|---|
| **Critical** | Inflation or cap bypass; theft of keys, staked or pooled funds; a chain split; rewriting finalized history; remote code execution | **750 KSTD**. Once the market holds real deposits: 5% of the funds at risk, at least 750 and at most 2,500 KSTD |
| **High** | A single cheap peer crashes nodes; wallet signs without user approval; light wallet follows an invalid chain; double-sign protection bypassed | **250 KSTD** |
| **Medium** | Bounded DoS; information leaks that don't expose keys; reconciliation gaps the halt still catches | **75 KSTD** |
| **Low** | Minor issues with a real but small impact | **15 KSTD** + hall of fame |

**Testnet bugs count.** Finding problems before mainnet is exactly the point. Valid testnet reports are recorded publicly when they're confirmed and paid at **half the mainnet amount, in mainnet KSTD**, after launch. No KSTD exists before then, so nothing can be paid sooner.

**The yearly budget.** Rewards are paid from at most **a quarter of the dev fund's income** each year, about 2,300 KSTD in the first years (the fund earns about 9,200 KSTD a year from mining, plus fees). If a payout is larger than what's in the fund, it's paid in instalments from the fund's income as it arrives, finishing within 90 days, and the schedule is published. A reward is never cancelled for lack of funds; it only waits.

**Where the money comes from:** the **dev fund multisig**, by the published dev-fund rules. **Every payout is published** with its transaction ID (reporter named only if they agree), so anyone can check it was paid.

## 6. Safe harbor

*This section is pending legal review.*

If you follow §4 in good faith, we will:
- consider your research authorized for the purposes of this program;
- not pursue or support legal action against you for it;
- work with you to understand and fix the problem, and credit you if you want.

This doesn't cover breaking the law in other ways, accessing other people's funds or data, or extortion (demanding payment for not disclosing).

## 7. Hall of fame

With thanks to the researchers who have studied Keystead and disclosed responsibly. Confirmed and informative reports are credited here (by name, handle or "anonymous," as the reporter chooses).

- **Dwentzart** — a merge-mining RPC that could be bound to a routable interface without a warning (KSTD-01, Low), alongside a black-box assessment that found 13 further attack surfaces correctly handled.
- **Doni Prambudi** — a detailed review of the anti-domination lane cap and of the dev/LP fund accounting (both informative; they led us to document the cap's escape rule and the coinbase-level fund collection more clearly).
- **Zim Osuji** — a high-severity flaw in the per-block staker committee, where a miner could influence which stakers voted on its own blocks and so neutralize the voting check. Fixed in 0.1.6 (ADR 0114): the committee is now drawn from the block's proof-of-work, so the selection can't be ground for free.
- **Zim Osuji** — the main site was served over plain HTTP with no HSTS, and the standalone command-line tools shipped unsigned, so a network-position attacker could have served a modified download that still passed the site's own checks. Fixed by forcing HTTPS, adding HSTS, and publishing minisign signatures for every binary.
- **Devlnation** — an independent, well-documented report of the same main-site and API transport gap (plain HTTP, no HSTS), received just after it was fixed.
- **freeday** — the site called Keystead open source and pointed researchers to security contacts and documents that weren't public yet (F-1). Fixed: the security policy is now on the site, the email contact is the live one, and the site says the source code publishes at mainnet launch.
- **freeday** — the whitepaper still said the per-block staker committee is drawn from the previous block's hash, after 0.1.6 (ADR 0114) changed it to the block's own proof-of-work (F-2). Fixed in the whitepaper and its PDF.
- **squ11z1** — the official pool's stats (`/stats`) and connection details were served over plain HTTP, so they could be spoofed (High). Fixed (ADR 0118): the pool's details now ship in the release, its stats are served over HTTPS, and stratum runs over TLS pinned to the pool's key.
- **Pixel** — a stale build-commit label on the download page (Low): the wallet installer cards for 0.2.4 showed the commit of an older release, while the command-line tools section showed the right one. Fixed: every version, commit and hash on the download page is now generated from the release manifest that also produces the signed SHA256SUMS, and the site build refuses to publish a page whose commit doesn't match the release.

---

## Notes for the maintainer (remove before publishing)

- **Domain:** keysteadcoin.com. Publish `/.well-known/security.txt` (RFC 9116) with the contact, the PGP key's URL and an expiry date. Keep WHOIS privacy, registrar lock and app-based two-factor on the registrar account: a hijacked domain is the easiest way to hand people a fake wallet.
- **Contact setup:** use a project identity, not a personal one. GitHub private vulnerability reporting needs no personal email. A PGP key published in the repo and on the website lets researchers verify it's really Keystead.
- **Budget honestly:** the amounts above are sized to the dev fund (about 9,200 KSTD a year from mining in the first four years, ADR 0085 Values #3): one Critical is about a month of the fund's income. A small, reliably paid bounty builds more trust than a big one that isn't honored.
- **The market changes the stakes.** Once real money sits in the pools, a critical bug is worth far more to an attacker than to a bounty hunter. The Critical tier's share-of-funds-at-risk model (5%, capped at 2,500 KSTD) is a start; raise the cap as the fund grows, and keep the deposit limits in step with it.
- **Testnet IOUs:** keep a public list of confirmed testnet reports and what each is owed, so the after-launch payments are verifiable.
- **Safe harbor without a paid lawyer:** start from the open-source disclose.io safe-harbor terms, which many projects use as written, and have it reviewed when the dev fund can pay for legal work.
- **Taxes:** payouts may be reportable income for you and the reporter. Ask an accountant.
- **Response capacity:** as a solo developer, the timelines in §2 must be ones you can actually keep. Lengthen them rather than miss them.
