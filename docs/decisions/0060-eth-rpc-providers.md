# 0060 — Ethereum RPC providers and how the wallet checks them

Date: 2026-10-21 · Status: **decided, not built** (owner: "12 draft both", then "ETH: Helios yes, optional, warn-only, version pinned", then "Helios: off by default, Advanced toggle; revisit after a clean testnet run"). Answers the ETH half of Open Decision #15 (multi-asset details). Builds on ADR 0016 item 11 ("3 independent providers, at least 2 must agree, plus an optional own node") and `docs/design/multi-asset-wallet.md` (ETH and USDC).

Independent research (2026-10-21) is summarised under "Why". Items marked *unverified* weren't confirmed from a source and are checked before code.

## Decision

1. **Keyless defaults, run by separate operators.** No API key ships in the app: a key in a desktop binary can be extracted, and its shared quota would be exhausted or revoked. A Keystead proxy that hid a key would see users' IPs and addresses, which "servers are untrusted" rules out.

   | Role | Provider | Why |
   |---|---|---|
   | Reads and proofs | **PublicNode** (Allnodes) | Keyless; states it keeps data and IPs no more than 24 h and doesn't correlate IPs with wallet addresses |
   | Reads and proofs | **dRPC** | Keyless free tier (about 210M compute units a month); an aggregator, so whether it's independent of the others is *unverified* |
   | Reads and proofs | **LlamaRPC** | Keyless; says it hashes IPs at once and collects no addresses |
   | Fallback | **1RPC** (Automata) | A relay running in a TEE that says it keeps no metadata; its upstream may be one of the above |
   | Sending | **Flashbots Protect**, plus one read provider | Says it logs no IP; use the hash-only privacy hint |

   Not used: Cloudflare (its public endpoint is being retired), BlastAPI (shut down), Pocket/Grove (no reliability guarantee). Infura, Alchemy and QuickNode are opt-in only, with the user's own key in Advanced mode.
2. **Check, then verify.**
   - At least **2 of 3** providers must agree on the latest **finalized** block number and hash. Headers reveal nothing about the user, so this costs no privacy.
   - Balances, nonces and USDC `balanceOf` are read **at that block hash**.
   - At least 2 of 3 must agree on each value, which sends each address to at least two providers.
   - **Helios** (item 3) also checks each value by Merkle proof (`eth_getProof`) against the finalized state root, as a warning only.
   - **Disagreement is shown plainly:** "Servers disagree, balance not verified". Simple mode never says "verified" unless verification passed.
3. **Helios: yes, optional and warn-only, version pinned** (owner, 2026-10-21).
   - a16z's Rust Ethereum light client (v0.12.0 in October 2026) checks each value by Merkle proof against a state root it follows from the beacon chain's sync committee.
   - **Optional, off by default:** an Advanced-mode toggle turns it on (owner, 2026-10-21). Nothing depends on it. **Revisit the default after a clean testnet run.**
   - **Warn-only:** the 2-of-3 rule decides what the wallet shows. If Helios disagrees, or can't verify, the wallet shows a warning ("Couldn't verify this balance against Ethereum itself"), and it never blocks or replaces the servers' answer. Because Helios is **unaudited**, a success adds a check but never earns the word "verified" in Simple mode. The wallet says "checked by servers" until an audit exists.
   - **Pinned:** an exact version in `Cargo.lock`, upgraded only deliberately, with its changelog read. Each release also ships a recent beacon checkpoint (under 2 weeks old), like the KSTD checkpoint.
   - **Privacy:** sending each address to one provider only waits for Helios to be audited and promoted from warn-only. Until then, each address goes to at least two providers, as the 2-of-3 rule needs.
4. **The user's own node** (Advanced mode): an execution RPC URL, and an optional beacon-node URL for Helios. When it is set, no query goes to third parties.
5. **USDC history:** `eth_getLogs` over limited block ranges, paged, from one provider per address. Free tiers cap ranges, so history fills in gradually. The user's own node or key lifts that.

## Why

- **Privacy:** a wallet leaks its addresses to whichever provider it asks. Keyless providers with stated short retention, spreading addresses across them, and verifying by proof all reduce that.
- **Independence:** cross-checking only helps if the providers are run by different organisations. dRPC and 1RPC may route to the same upstreams; the check before code is to confirm or replace them.
- **Untrusted servers:** consistent with ADR 0034 for KSTD light mode. A server's word is labelled as such and never presented as verified.

## Before code

- Test that each default supports `eth_getProof`, and how wide an `eth_getLogs` range it serves (*unverified*).
- Confirm dRPC's privacy policy and jurisdiction (its page didn't load).
- Check whether Ankr's public endpoint still works without a key, as a possible fourth.
- An independent review of the verification code, as for key handling.

## Sources

- Helios: github.com/a16z/helios (releases; `rpc.md`).
- PublicNode privacy: publicnode.com/privacy. LlamaNodes privacy practices (llamanodes.notion.site). 1RPC: docs.1rpc.io/web3-relay/overview. dRPC free plan: drpc.org/blog/upcoming-changes-to-drpcs-free-plan-effective-june-1-2025.
- Cloudflare's gateway migration: developers.cloudflare.com/web3/reference/migration-guide. Grove to Pocket: docs.chainstack.com/docs/migrating-from-grove-to-chainstack. Blast API's shutdown: bwarelabs.com (acquired by Alchemy).
- Flashbots Protect: docs.flashbots.net/flashbots-protect/overview.
- Infura, Alchemy and QuickNode pricing and logging pages.
