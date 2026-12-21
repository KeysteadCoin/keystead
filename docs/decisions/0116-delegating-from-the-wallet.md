# 0116: Delegating a stake to a helper node from the wallet (testnet)

Status: built on test networks, 2026-11-26.
Date: 2026-11-26

## Problem

Helper nodes (ADR 0075, 0105) were built on the node side. Testers still couldn't hand a stake to one without the CLI. No tool registered a node on chain, and the Earn screen's helper choice said "Coming soon".

## Decision (owner, 2026-11-26)

1. **Both seeds are founder-run helpers**, at **5%** commission, paid to the owner's address. They are registered on chain and labelled "Founder-run" in the app from a short list of keys (testnet only), used for the label and never for ranking. The list is published in `docs/testnet/helper-nodes.md`.
2. **Verified figures only.** The app shows what the chain keeps per node: this epoch's seats and votes carried, working, starting, degraded, not working or retiring, commission and any pending change, its own stake, and the stake counted against the cap. A helper's self-reported uptime (`getserviceinfo`) is not shown.
3. **No password.** Delegating goes through the usual confirm step and the native approval dialog, like staking. It moves no coins but the fee.

## What was built

- **wallet-core `prepare_delegation` / `send_delegation`:**
  - one version 3 transaction with a `DelegationRecord` of 1 to 7 entries;
  - each entry is signed by the stake's own vote key, re-derived from the recovery phrase, over `deleg_msg` (`KSTD/delegate/v1`): the network, the transaction's first input, the stake, the target, `seq` and `expires`;
  - `seq` is one past the chain's last for the stake, and `expires` is the tip plus a voter period;
  - only this wallet's own unspent stakes whose vote key it derives can be named;
  - the only output is change (the plan's address while a plan is on);
  - mainnet is refused (`delegation_height` is `u64::MAX` there).
- **app-core (`helpers.rs`):**
  - the list, from the built-in node's registry;
  - ranking: working first, then the share of votes carried (in tenths), then low commission, then small; an independent node goes before an otherwise level founder-run one;
  - prepare, confirm and cancel, with checks before signing: the helper registered and not retiring, the concentration cap with the period's eligible total and active count, and the stake not already going there;
  - the alert (`delegation.md` §8, review M5): a record on chain with a `seq` past the last this wallet signed raises a security notice saying unstaking is the sure way out. The wallet keeps the last `seq` per stake in `delegations.json`. The first run starts silently from the chain.
- **Earn screen:** "How it earns" is a choice between "While the app is open" and "Helper node", as in the prototype. Under "Helper node" each helper shows its name, label, fee, status and votes carried. Choosing one opens the review screen. A waiting change says when it moves, and the fee line names the helper's percent. Full mode only, as staking is.
- **`kstd-keytool node-record`:** register, update or retire, signed by the node's key file (`ServiceKey`) and paid from a key file's coins. With `--anchor` and `--signed-record` it works in two steps, so the node key and the paying key never share a machine.
- **`getservicenodes`:** the registry over RPC, for operators.

## Known limits

- The node key file can be encrypted (Argon2 and the sealed format; `kstd-keytool new-node-key`, `encrypt-node-key`; ADR 0109 #75). Test networks still accept a plain file; mainnet refuses one, and refuses any helper start until `delegation_height` is set (ADR 0105 addendum).
- `delegations.json` isn't encrypted. An edit can silence or repeat an alert, but it can't sign anything.
- Light wallets can't delegate yet.
- The cap shown is computed from the next block's eligible total, close to the governing snapshot's; consensus checks the exact one when the record is mined.

## Review (2026-11-26, by a reviewer who wrote none of it)

No critical or high findings. The reviewer checked:
- the domain tag `KSTD/delegate/v1` is apart from `KSTD/sighash/*` and `KSTD/vote/v2`;
- the vote key is matched to the stake's own on-chain key;
- an edited `wallet.db` can't misuse a key (consensus checks against the real stake's key);
- nothing secret reaches the UI or the logs;
- the records follow §2;
- mainnet is refused twice.

Fixed before commit:
- **M1, the alert missing the race it is for.** The wallet now remembers each stake's last record as its `seq` and its target. A record with the same `seq` asking for another target is told too.
- **M2, `getservicenodes` working under the chain lock.** It now copies the state, drops the lock, and sums in one pass. The app's list does the same.
- **L1:** the fee counts a version byte per input.
- **L2:** an independent node's name that mentions Keystead isn't shown (its key is), and every helper shows its short key beside its name, in the list and the approval dialog.
- **L3:** a second change while one waits for a block is refused in plain words.
- **L4:** `delegations.json` is written to a temporary file and moved into place, and a failed save is logged.
- **L6:** a node with no seats yet this epoch isn't ranked down, and the founder-run tie-break comes before size.
- **L5, partly fixed:** own stake now leaves out stakes handed on, as consensus counts it. The cap stays an estimate, labelled so in the code; consensus has the last word.
