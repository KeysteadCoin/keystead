# Plan: "Run a helper node" (service node mode) — needs the owner's sign-off

Status: **built on test networks**, except running a helper from inside the
wallet. Steps 1, 3 and 4 were built 2026-11-04 (ADR 0105), and step 6
(delegating from the wallet) and the operator's registration tool on
2026-11-26 (ADR 0116). Step 2 is done with `kstd-keytool stake --voter`.
Step 5's "Your helper node" screens, for a wallet that runs a helper
itself, wait. The plan below is as written on 2026-10-31.

## Where things stand

- **The Node screen ("Run a node")** is already wired end to end: `node_info`
  (height, best block, waiting transactions, peers, own key, relays, the last
  sync and its error, light mode's checks), `logs`, the console, and Settings'
  "Accept connections" (`connection_settings`). Nothing on it is sample data,
  so nothing needed wiring.
- **The prototype's "Run a node"** is "+ Run a helper node" on Earn
  (`screens/Stake.tsx`: "Your helper node · Coming soon", a disabled button)
  and its setup page ("What you need to run a helper node"). That is the
  service node of `docs/design/service-nodes.md`.
- **Consensus is built** (P5-5, ADR 0075, `docs/spec/delegation.md`):
  `NodeRecord` (register, update, retire) and `DelegationRecord` as
  transaction extensions, the registry, the delegation map, self-stake and
  activity, degraded nodes, the concentration cap, commission paid per vote
  in the coinbase. `crates/consensus/src/delegation.rs`; the node's mempool
  and chain check the records.

## What is missing, in order

1. **A node key** (secp256k1, the `node_key` of `NodeRecord`). *Key handling:
   owner's sign-off.* Proposal: derived from the recovery seed on its own
   hardened path (e.g. `m/44'/KSTD'/0'/3'/n'`, next to the stake keys), so a
   restore brings the node back; never exported; signs only `node_msg`
   (`KSTD/sn-record/v1`) and, as the voter, block votes for delegated stakes.
   Decide: seed-derived or a separate key file (a separate file lets a node
   run on a server without the seed, which is the safer shape for an
   always-on machine).
2. **Self-stake.** At least `min_self_stake` (`clamp(0.05% × minted, 100,
   10,000) KSTD`): ordinary Stake outputs whose `vote_key` is the node key.
   The wallet already makes stakes; it needs "stake with this vote key".
   *Key handling.*
3. **Register.** Build the `NodeRecord` (action 0, `seq` from the chain,
   `expires` within one epoch, `reward_lock` = a wallet address,
   `commission` ≤ 10%, `services` bits, `address` ≤ 64 bytes), anchored on a
   transaction's first input, signed by the node key. *Signing: owner's
   sign-off.* The unsigned record and its checks can be built and tested
   without a key.
4. **Node mode** (`kstd-node --service-node`, or the wallet's own node):
   - read the registry and the governing snapshot each period; for every
     committee seat whose leaf names the node key as voter, sign and relay
     the vote as solo staking does today (the voting code exists);
   - keep the services it advertises: chat relay (built), light-wallet
     serving (built, ADR 0034), checkpoint/finality signing (each stake signs
     finality with its **own** key, owner 2026-10-23; the node never signs
     finality for delegators, so it can never get their coins burned);
   - expose uptime and carried-vote share for the screen.
5. **The wallet's screens** (already designed): Earn's "Your helper node"
   card (name, stake, delegators, votes carried, fees, commission, uptime,
   share of eligible stake against the cap, services, status "Registering ·
   live after the next checkpoint"), the setup page, update commission
   (ADR 0057's delay for increases), retire.
6. **Delegating to a node** (the other side, Earn's "Helper node" choice):
   list registered nodes from chain state (commission, carried share, total
   claimed weight against the cap, founder-run label), rank them (uptime, low
   commission, not large), build the `DelegationRecord` signed by the stake's
   `vote_key`. *Signing: owner's sign-off.* Revocation the same way, and the
   wallet says it reaches votes about an epoch and a period later.

## Decisions for the owner

- The node key: seed-derived (restores with the phrase) or a separate key
  file (a server never holds the seed). Recommendation: a separate key file
  for `kstd-node --service-node`, seed-derived only when the wallet itself
  runs the node; both sign the same records.
- Whether the wallet's built-in node may run as a helper node at all, or
  only `kstd-node` on an always-on machine (the screen says "Have a computer
  that's always on?"). Recommendation: both, with the wallet's version
  warning plainly that it stops earning when the computer sleeps.
- Founder-run nodes at launch: published list and labels (`docs/design/service-nodes.md`).

## Tests to add when built

Unsigned record building against `delegation.md` §2's rules (seq, expires,
commission cap, address length); a regtest network where a node registers,
receives a delegation, votes for it, is paid its commission, degrades when
offline 3 epochs and its delegations revert; the wallet refusing to delegate
past the concentration cap.
