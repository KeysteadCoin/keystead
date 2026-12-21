# HTLC pinning and KSTD↔BTC swaps

Status: **design note, owner-requested (ADR 0093, 2026-10-27).** Swaps stay on regtest until what this note asks for is built and reviewed. It answers the "Suspected" finding in `docs/security/pentest-2026-10-wallets.md`.

## The attack

The usual order (ADR 0088, `atomic-swaps.md`): the maker locks first with the longer timeout, the taker locks second with the shorter one, the maker claims the taker's lock (revealing the secret), and the taker uses the secret to claim the maker's lock.

The pinning attack works against **the side whose lock is on Bitcoin and who learns the secret from a Bitcoin claim**: the taker who gave BTC for the maker's KSTD.

1. The maker broadcasts a valid claim of our BTC lock, carrying the secret, at a low fee rate.
2. They hang a large, low-fee-rate child on it (or several). BIP125 rule 3 makes a replacement pay more absolute fee than the whole package, so our refund, valid once our timeout passes, can't replace it at any reasonable cost. Nodes keep such a package for up to two weeks (`mempoolexpiry` 336 hours).
3. Our light client sees transactions only once mined (compact filters, `crates/btc/src/watch.rs`). The secret sits in the mempool, invisible to us.
4. Once the maker's own KSTD lock passes its timeout, they refund their KSTD. Then they let the claim confirm, or bump it. We learn the secret too late: they keep our BTC and their KSTD.

The other directions are not exposed the same way:
- **Our claim of their BTC lock:** before their timeout only the secret plus our key can spend it, so nobody can pin a competing spend. Fee spikes are handled by RBF (`btc_swap_bump`).
- **KSTD locks:** KSTD has no BIP125 package rules of its own design yet, and our full node or light client sees the KSTD mempool. Revisit if KSTD relay policy adds package rules.

## What to build before swaps leave regtest

1. **Watch the mempool for spends of our own BTC locks, from more than one source.** Any transaction that spends one of our lock outpoints through the claim path carries the secret in its witness: take it and claim the KSTD at once. This is the main defence: pinning only works while the secret is hidden.
   - **Sources:**
     - Transaction announcements (`inv`) from the light client's own peers, if bdk_kyoto/bip157 can pass them through.
     - At least two independent Esplora-style mempool APIs, queried per outpoint (`/tx/:txid/outspend/:vout`).
     - In Advanced mode, the user's own Bitcoin node.
   - **Trust:** a reported spend is checked locally. It must spend our outpoint, and its preimage must hash to our hash. So a lying source can't do harm; it can only stay silent.
   - **Cost:** asking an API about an outpoint tells it which addresses we watch. See ADR 0117-swap-deadline-gap-and-mempool-watch.
2. **Margins sized for detection, not mining.** A taker giving BTC locks only while the maker's KSTD lock has at least 18 of its 24 hours left (`taker_min_remaining`, §4), and the maker claims only before the last quarter of our window (`maker_claim_margin`). Add a third rule: the gap between **our BTC refund height** and **the maker's KSTD refund height** must cover:
   - the mempool check interval;
   - a KSTD claim reaching finality (it is credited only then);
   - slack for being offline.

   Proposal: at least 6 hours, checked when terms are agreed. Refuse terms that give less. Tuned on signet.
3. **Our own claims and refunds pay their way in.** Build them as version-3 (TRUC, BIP 431) transactions where peers relay them (Bitcoin Core 28 and later), so a counterparty can't attach a large child to them. Keep a change or anchor output we control, so we can fee-bump with CPFP (one parent, one child package relay) as well as RBF. Where TRUC isn't relayed, fall back to today's RBF bumps.
4. **Say what can't be promised.** The swap screen says plainly when the mempool check isn't working (sources down, or turned off), in the same way as the price note. A taker giving BTC is then warned before locking.
5. **Tests.**
   - A regtest scenario with a real `bitcoind`: a pinned low-fee claim plus a large child. Our wallet must see the claim through the mempool watch and claim the KSTD before the maker's refund.
   - A test where every mempool source is silent, so the warning shows.

## Not chosen

- **Longer timeouts alone.** They would have to outlast mempool expiry (two weeks) to help, and every swap would lock coins that long.
- **Refusing to be a BTC-giving taker.** It would close the risk, but half the market's swaps would need a maker on Bitcoin's side. Keep it as the fallback if item 1 can't be built well.
- **Covenant-based HTLCs** (forcing the claim's version or fee). Not possible on Bitcoin today without a soft fork.
