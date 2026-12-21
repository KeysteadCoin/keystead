# 0032 — The Node tab (Advanced mode)

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations, start slice B"). Roadmap phase 2, Advanced mode slice B (after A: Send controls, ADR 0030; before C: raw transactions and staking breakdown).

## Decisions

1. **A "Node" tab, in Advanced mode only.** It closes if Advanced mode is turned off while it is open. It refreshes every 2 seconds and shows:
   - **Sync details:** network, best block (height, time, hash), the block the wallet has checked up to, transactions waiting for a block (this node's view), and the last sync that found something (filters checked, blocks downloaded, blocks undone by a reorganisation).
   - **Peers:** number, address, who connected to whom, and their block when they connected.
   - **Log:** what the app has done.
   - **Console:** read-only commands on the embedded node.
2. **The log is written only by the app, in fixed wording.**
   - **Contents:**
     - syncs that found something (to which block, how many filters checked);
     - reorganisations;
     - a sync failing (once until it changes);
     - peers connecting and leaving, by number;
     - the wallet created, restored or opened;
     - mining started, stopped, paused and resumed;
     - payments and staking moves sent or refused.
   - **Never in it:** an address, an amount, a password, a key, recovery words, message text, or anything that points at the wallet's money on the public chain:
     - **no transaction ID** (the Details view has it);
     - **no count of downloaded blocks** (a download means the block matched the wallet);
     - **no vote lines** (the block voted on and the number of stakes would point at the stakes; the staking screen counts votes);
     - **no error's own text** (it can carry a file path with the user's name; the Node tab shows it instead);
     - **peers by number only**, with their addresses on the tab.
   - **It does show when things happened.** The screen says so, and says to share it only with someone you trust.
   - **Kept in memory only:** the last 500 lines, cleared when the wallet locks and unavailable while it is locked, so another wallet opened in the same run never sees it. "Copy the log" puts it on the clipboard.
3. **The console only reads,** through an allowlist:
   - **Allowed:** `getblockchaininfo`, `getblockcount`, `getbestblockhash`, `getblockhash`, `getblock`, `getblockfilter`, `gettxout`, `getrawmempool`, `getpeerinfo`, `getstakeinfo`, `getfundinfo`, and (ADR 0040) `getnodekey`.
   - **Refused,** with the list of what is available and without repeating the input: everything else, including `sendrawtransaction`, `submitblock`, `getblocktemplate`, `generatetoaddress`, `addnode` and `stop`. The Send screen, with every safety rule, stays the only way money leaves the wallet.
   - **An allowlist, so a command added to the node later is not exposed by accident.**
   - **In-process:** commands run through `rpc::call_in_process` on the embedded node. No network port is opened and no token is involved.
   - **Input** parses like `kstd-cli`: JSON where it parses, text otherwise. It is capped at 1,000 characters and 8 parameters.
   - **Output** is pretty JSON, cut at 64 KB with a note, shown as text and never as HTML.
   - **It needs the wallet open.** Only the command's name is logged, never its parameters. History stays on screen and is never saved.

4. **The tab's commands run off the window's thread** (async Tauri commands). It polls every 2 seconds, and a console read can wait on the chain lock while a block is being connected.

## Independent review

**Nothing in the allowlist changes state:** no sending, mining, connecting or stopping. Parsing can't panic or reach another method; the match is exact. No lock-order problem.

Fixed:
- **The log could still lead to the user's money.** It held transaction IDs, the count of blocks that matched the wallet, and vote lines. "Safe to share" overstated it. All are now out, and the wording is honest about timing.
- **Commands ran on the window's thread;** now async.
- **The log outlived the session** (visible after locking and opening another wallet); now cleared on lock and unavailable while locked.
- **Sync error text** (possibly a file path) is no longer logged; it is shown on the tab.
- **The console output was a live region** that could read out 64 KB of JSON; now a plain region.
- **The input limit** counts characters, as the message says.
- **Test gaps:**
  - every allowed command leaves the tip, the queue and the peers unchanged (also guards against a side effect added to the node later);
  - other cases and hidden characters in a command name refused;
  - a long reply cut on a character boundary;
  - the mining lines;
  - the log cleared on lock.

## Not in this slice

- **Advanced miner settings** (algorithm, intensity, pool URL, worker name): one algorithm exists until phase 5 and pools come in phase 6. The thread count is already in Advanced mode.
- **Adding a peer by hand:** `addnode` stays refused in the console; a proper "connect to a node" setting belongs with the light-wallet and own-node work.

## Tests

- **app-core** (`the_node_tab_logs_plainly_and_its_console_only_reads`):
  - plain log lines with no address, amount, txid or download count;
  - mining start and stop lines;
  - every allowed command leaving the node unchanged;
  - node info;
  - console reads, with numeric and text parameters;
  - refusals of every state-changing command, of other cases and hidden characters, and the node still running after `stop` is refused;
  - empty, too-long and too-many-parameter input;
  - only command names logged;
  - no console and no log while locked, and an empty log for the next session.
- **Unit:** the log keeps only the newest 500 lines; a long reply is cut on a character boundary.
- **UI smoke tests:**
  - not offered in Simple mode;
  - sync details, peers and the log (newest first) shown, with what it never contains stated, and copied;
  - console output and refusals;
  - the tab closing when Advanced mode is turned off.

## Effect on existing data

None. Nothing is stored. No consensus change. The node crate gains one public function that runs a method in-process; it does not filter, so each caller chooses its methods.
