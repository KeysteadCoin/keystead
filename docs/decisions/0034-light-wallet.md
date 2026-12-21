# 0034 — Light wallet

Date: 2026-10-15 · Status: accepted (owner: "go with your recommendations, start L1"). Roadmap phase 2, the last item. L1 built; L2 and L3 to follow, each planned before it starts.

## The decisions

1. **Two modes.** "Full node on this computer" (today's app, the default) and "Light wallet" (ADR 0005: the owner chose both).
2. **A light wallet trusts no server.** It checks everything it can:
   - every header (link, proof of work, difficulty, timestamps, the vote-timeout work rule);
   - every block filter against its header's `filter_root`, which is how a hidden payment is caught (ADR 0004);
   - every downloaded block against its header;
   - a block's votes against its header with a merkle proof.
   
   It follows the chain with the most work across at least 3 peers, and drops any peer that lies.
3. *Changed by header v4 (2026-10-22, see "Changed by header v4" below): the client now counts committee rejects itself, so this applies only below a release's checkpoint.* **What it can't check: whether a block was cancelled by vote.** That needs the voters' stake snapshot, which no header commits to yet (Open Decision #13).
   - **Fewer than 3 rejecting votes:** certainly not cancelled, which is almost every block.
   - **3 or more:** it takes the servers' majority and warns. *Changed in L3 (owner: "go", 2026-10-15):* money in such a block is counted, with a "possibly cancelled" badge and a banner, rather than held back. Holding it back protects nothing a lying majority couldn't fake anyway, and it would leave honest payments stuck with no way to clear them.
4. **Pool totals and the staking rate** need the whole chain. In light mode the wallet shows them when at least 2 servers agree, labelled "Shown by servers, not verified". The verified figures are in full-node mode.
5. **No new stakes in light mode.** A light wallet can't vote (it doesn't know the committee), so a stake would earn nothing. The screen says why ("Switch to full-node mode to earn by staking; helper nodes come later"). Existing stakes can still be unstaked.
6. **Finding servers.** No seed nodes exist before launch. For now the user enters node addresses (regtest, testnet). **A built-in seed list is a launch checklist item.**
7. **Code layout.** A new `crates/light` crate holds the light client: networking and header checks, no keys, no UI. wallet-core stays free of networking; its sync already works against an untrusted `ChainSource`.
8. **Privacy.** A light wallet never sends its addresses. It does reveal which blocks it downloads, so downloads are spread across peers. To show a payment on its way it asks for the queue's IDs, then **fetches every waiting transaction, not just some**: fetching only some would tell the server which ones the wallet cares about. That costs bandwidth when the queue is long; L2 will cap it and say so.
9. **Sending.** P2P gives no clear accepted or refused for a broadcast, so a light-mode send counts as possibly sent. ADR 0031's dropped-payment protection then covers it.

## Slices

- **L1, the node serves light clients (built).**
- **L2, the light client crate.**
- **L3, the app.** L3a, the back end, and L3b, the screens (both built).

## L1: messages a full node serves

**Protocol version 2** (3 since L3a's chain stats). Peers must match exactly; nodes on different versions don't connect, which is fine before launch.

| Request | Reply | Caps |
|---|---|---|
| `GetHeaders(locator)` | `Headers`: the headers after the first active-chain hash in the locator, empty when there are none | locator ≤ 64; ≤ 2,000 headers (≈300 KB) |
| `GetFilters{start, count}` | `Filters{start, filters}`: each with its block hash, for consecutive heights; empty past the tip | count ≤ 500; reply stops at 512 KiB |
| `GetVotes(block)` | `Votes{block, votes, branch, leaves, parent_cancelled}` | votes ≤ 5; branch ≤ 32; no reply for an unknown or abandoned block |
| `GetMempool` | `MempoolTxids`, highest fee rate first (the order blocks take them in) | ≤ 5,000 |
| `GetTxs(ids)` | a `Tx` for each one waiting | ≤ 500 |

**Answers come from the active chain only.** Every request is charged to one per-peer budget, shared with block downloads: 256 MiB read or sent per minute.
- **Each request costs at least 1 KiB up front,** so a flood of cheap or unanswerable ones still runs the budget down.
- **Nothing costly happens once the budget is spent:** no block read, no filter built, no sort of the queue. The node answers nothing, and the client asks again later.
- **Requests are capped at the tip.** Filters asked for past the tip, from any start height (even the largest number), get an empty answer.
- **A block off the active chain** is turned away before any disk read.

The decoder caps every list before allocating, and accepts exactly one encoding of the flag. A malformed request ends the connection, as any malformed message does.

**`parent_cancelled` is the server's word, not proof.** With fewer than 3 rejects it is false, which a light client can confirm by counting. With more, the node reads the verdict it recorded when the block was connected (`Chain::cancelled_parent`, from the block's undo record). It does not run the vote judgement again, which would need a stake snapshot and signature checks.

**The votes proof.** Every block's merkle tree ends with one leaf for its votes, so votes can be shown with an ordinary branch. The consensus crate gains `merkle_branch`, `merkle_root_from_branch`, `Block::votes_proof` and `votes_match_header`. They mirror `merkle_root` exactly, including carrying an unpaired node up rather than duplicating it.
- **No consensus rule changes;** `merkle_root` itself is untouched.
- **Why a proof can't be faked:** leaves, inner nodes, transaction IDs and the votes leaf are all hashed under different tags, so a proof can only ever show that this block's own votes leaf is in its tree. A branch may also fit a slightly different tree size, but that can't change which leaf it proves.

## Independent review of L1 (fixed)

The review found the merkle proofs sound (distinct tags; no leaf-count, inner-node or carry-up trick verifies without a hash collision), every list capped before allocation, and replies within the frame limit. Fixed:
- **A panic on hostile input.** `GetFilters` starting at the largest height overflowed and panicked (overflow checks are on in release builds too). Only that connection's thread died, but network input must never panic. Requests are now capped at the tip.
- **Free work past the budget.** Several handlers did their work before checking the budget: headers and the queue built then dropped, a block read for an over-budget filter request, a side-chain block read for a votes request. Now there is a minimum charge per request, a check before every costly step, and the active-chain check comes before any read.
- **The cancellation verdict** was worked out afresh on request (a snapshot and signature checks under the chain lock, which a peer could repeat to thrash the snapshot cache). It is now read from the recorded verdict, at a fixed extra charge.
- **The queue list** always dropped the same transactions (the highest IDs) beyond 5,000. It now keeps the highest fee rates.
- **The privacy wording** was too strong: fetching waiting transactions reveals nothing only if a wallet fetches all of them. L2 must do that, as decision 8 now says.
- **L2 must also check** that a `Votes` reply names the block it asked about.

## Tests (L1)

- **Consensus:**
  - a property test that every leaf's branch, for trees of 1 to 69 leaves, gives back `merkle_root`, and fails for another leaf or position, an out-of-range index or a wrong-length branch;
  - a block's votes proven against its header for 1 to 8 transactions, with other votes, no votes, a zero leaf count or a tampered branch all refused.
- **Wire format:**
  - every new message round-trips;
  - over-cap lists refused before allocating;
  - a flag of 2 refused;
  - trailing bytes refused;
  - a property test feeding random payloads under every command (0–25), which never panics.
  
  The repo has no `cargo fuzz` setup yet; that remains to be added, with these decoders as its first targets.
- **Serving budget:** capped per window, renewed after, can't wrap; a room check spends nothing.
- **Recorded cancellation verdict:**
  - agrees with the full judgement for a cancelling block and its parent;
  - is withdrawn (`None`) for a cancelling block a reorganisation abandoned;
  - is "not cancelled" for the approving replacement.
- **Integration** (`a_node_serves_light_wallets_what_they_can_check`), as a bare socket client against a real node:
  - headers linking from genesis to the tip, then an empty reply;
  - filters for the named blocks chained into each header's `filter_root`, then an empty reply past the tip;
  - an empty answer for filters from the largest possible height (the overflow case), the connection carrying on;
  - the tip's votes proven against its header;
  - no answer for an unknown block or a side-chain block;
  - the queue's IDs highest fee rate first, and the transaction itself;
  - a 65-hash locator ending the connection, with the node unharmed.

## The limit of a light wallet (read this first)

> **Changed by header v4 (2026-10-22).** Since P5-3 B6 the light client checks every vote and derives every stake root itself, so the hashrate-only attack below no longer works against it. What remains is in "Changed by header v4" below. This section is kept as the record of L1 to L3.

**A light wallet is weaker than a full node in exactly the area staking protects.**
- A full node refuses an on-time block that carries fewer than 3 valid stake votes, and checks every vote's signature and committee seat.
- A light wallet can do neither: it would need the stake snapshot, which no header commits to yet (Open Decision #13).
- It checks proof of work, the vote-timeout work rule (with votes proven against the header), and everything filters and blocks can show.

**So an attacker with majority hashrate and no stake could show a light wallet a chain every full node refuses.** Merge mining makes hashrate comparatively cheap to rent, and resisting that is the PoS layer's purpose.
- **Until a stake-snapshot commitment or finality checkpoints exist:**
  - Simple mode must not suggest light mode is as safe as full-node mode;
  - "Your balance is verified" means "checked against block filters and proof of work", and the app must say so;
  - **large amounts belong on full-node mode.**
- **L3 must show this plainly** when light mode is chosen.

## L2: the light client (`crates/light`)

**Step 1 (committed separately, reviewed):**
- The wire format moved, unchanged, into `crates/wire`, so the light client needs neither the node nor its database engine.
- The consensus crate now states the fork-choice work rule once, `header_work(header, parent, votes)`, and says when votes matter (`work_needs_votes`). The full node's `counted_work` calls it, unchanged.

**`HeaderChain`** stores checked headers in SQLite, not memory, with side branches kept.
- **Every header passes the consensus crate's own checks:** link, version, zero reserved field, difficulty, median time, future limit, proof of work.
- **The work rule:** for a header stamped at least the vote timeout after its parent, the caller must supply the block's vote count, proven against the header; every other header counts from itself.
- **Fork choice is the node's:** most work, then most blocks; an exact tie keeps the chain followed.
- **A batch is all or nothing,** so a node sending one bad header can just be dropped.
- **A header too far ahead of this computer's clock** is a clock problem, not a lie.

**`Peer`** is one connection:
- the handshake;
- a reader thread that answers pings and notes block announcements;
- requests that wait for their reply with a deadline (15 s), setting aside the node's other traffic.

The protocol has no request IDs, so replies with no count (`GetTxs`) are collected until a ping sent after the request comes back.

**`LightSource`** is the wallet's `ChainSource`. The wallet's sync runs on it unchanged.
- **Headers** are brought up to date from every connected node (at most every 3 s, or when a node announces a block), so the most work wins whoever has it.
- **Filters** come in batches of up to 500, each checked against its header before use.
- **Blocks** come from a node chosen at random, each checked against its header.
- **Cancellation** is checked only for blocks the wallet downloaded:
  - fewer than 3 rejects in the next block's proven votes means not cancelled;
  - otherwise it's the nodes' majority, with a tie or no answer counted as cancelled, and the block listed as uncertain;
  - a node claiming a cancellation with fewer than 3 rejects is lying.
- **Waiting payments:** every 30 s at most, it fetches every ID not already held.
  - A payment in a downloaded block leaves the list, so it never counts as both received and on its way.
  - If the queue has never been read, a failure stops the sync rather than handing the wallet an empty list it would read as dropped payments.
- **Sending** goes to every connected node and counts as possibly sent.
- **Nodes that misbehave:** a liar is banned for an hour. A node that fails, stalls or can't be reached rests for a minute, so it doesn't cost every request a timeout.

**Tests:**
- **Header chain:**
  - a valid chain and its locator;
  - switching to a heavier branch, and the fork height;
  - an exact tie;
  - each broken rule refused, keeping nothing of the batch;
  - an orphan;
  - the clock case;
  - the vote-timeout rule both ways;
  - persistence;
  - another network refused.
- **Against real in-process nodes:**
  - a light wallet ending with **exactly the balance and history of a wallet on a full node**, before and after sending a payment through the light client;
  - a payment on its way shown, then counted once when it confirms;
  - the most-work node followed, and a node that overtakes followed in turn;
  - no node reachable.
- **Against a node that lies** (a test node relaying an honest node's answers but tampering with one kind): wrong difficulty, filters hiding everything, blocks with transactions removed, votes not in the block, and a node that stalls.
  - In each case, syncing through the liar alone fails and it is banned (the staller rests).
  - With an honest node added, the wallet finishes with exactly the honest balance.

### Independent review of L2 (fixed)

The review confirmed several things:
- a header batch is all or nothing;
- the window of recent headers is right;
- the tie rule matches the node's;
- filters are cached by block hash and checked against that header, so a reorganisation can't leave a stale one in use;
- a votes reply must name the block asked about;
- only transactions asked for are taken.

Fixed:
- **Cancellation stopped being checked after a restart.** The list of downloaded blocks was kept only in memory, and a block's child usually arrives after the wallet last ran. It is now on disk with the headers, along with those blocks' transaction IDs. A test covers it across a reopen.
- **Unbounded memory per node.** Relayed votes and transactions piled up while idle, and a hostile node could stream large messages.
  - The reader now keeps only reply types, and transactions only while a `GetTxs` is waiting.
  - The queue holds at most 1,024 messages; a node that overfills it is disconnected.
  - A request's deadline holds even while junk keeps arriving.
  - Test: a node flooding 10,000 unasked-for messages.
- **The header store was held across network waits** (votes for late headers, up to 15 s each). Now all headers are checked first, then votes are fetched for the ones that need them, then the store is locked to accept. A forged header is refused before anything is asked about it. This also fixed a liar escaping a ban: a forged first header made it ask for votes that never came.
- **A confirmed payment could count twice** when a lagging or lying node still listed it. Transaction IDs from downloaded blocks are no longer taken from any node's list.
  - wallet-core now also never lists a transaction already confirmed in its history as on its way. This protects full-node mode too.
  - Test: a source that keeps listing a confirmed payment. It fails without the fix.
- **One of the wallet's own waiting payments could be taken as dropped,** and then cancelled by the next send (ADR 0031). This happened when a node's list was cut short or didn't have it yet. A cut-short list now removes nothing, and the wallet's own sends stay listed for 10 minutes. Test: a node whose queue is always empty.
- **No node answering "was it cancelled"** counted as cancelled, which a reorganisation would have to undo. It now fails the sync and retries; a tie still counts as cancelled. Unit test.
- **Smaller fixes:**
  - a node replaying full batches of known headers is dropped;
  - a node that times out while being asked about a cancellation is dropped, so its late reply can't answer a later request;
  - headers are stored and the best chain switched in one transaction.
- **A reorganisation seen through the light client** now has a test: the wallet rolls back and matches a wallet on the heavier chain.

**Known gaps:**
- **Side branches are never pruned.** Cheap headers forking from an early low-difficulty era could fill the disk. This is the same gap the full node has (headers-first sync, finality).
- ~~The 3-or-more-rejects path has unit coverage only.~~ Covered end to end in L3a (below).

## L3a: the app's back end

**One switch, `Backend`, in app-core:** `Full(node)` or `Light(source)`. Every feature goes through it.
- **Chain data** (sync, send, stake moves, the raw view) goes through the same `ChainSource` either way.
- **What needs the built-in node** says so plainly ("This needs full-node mode. You can switch in Settings, under Connection."):
  - mining;
  - new stakes (decision 5; unstaking still works);
  - casting votes (never attempted in light mode);
  - the RPC console;
  - regtest test blocks.
- **The raw view** in light mode looks only where the wallet saw the transaction and in the nodes' queue. It doesn't search back through recent blocks, since each would be a download from someone else's node.
- **The Node tab** in light mode lists the nodes in use, the banned ones, how many blocks are uncertain, and whether a queue list was cut short. Peer heights and the full queue count are blank, not zero.

**Chain-wide figures** (decision 4) come from a new message pair, `GetChainStats` / `ChainStats` (commands 20/21). The reply gives:
- the tip the figures are for;
- the two fund totals;
- the staking rate and voting stake;
- whether voting is on.

How it works:
- The node works them out once per tip (the fund totals scan the coin set) and charges 4 KiB beyond the request minimum.
- The light client shows them only when at least 2 nodes give identical figures for its own best block, and asks again at most every 30 s.
- Overview and the staking screen say where the figures came from: `verified` (built-in node), `nodes` (agreed, unchecked) or `unavailable` (left blank, never a stale or single node's number).

**Connection settings,** in `connection.json` in the network's data folder (beside the wallet folder):
- the mode;
- a node list, at most 16 entries, each `host:port` with an IP or a name;
- names are looked up in the background after startup, one address per entry, retried every minute.

The list is the light client's nodes; in full-node mode it is dialled at startup (`KEYSTEAD_CONNECT` still works for development).
- Light mode needs at least one node.
- A damaged or unusable file falls back to full-node mode, the direction that trusts no one.
- Changes take effect after a restart (`restart_app` locks the wallet first). Light mode keeps its headers in `light/headers.db` and never opens the chain database, so switching back finds the node's chain as it was.

**Back in full-node mode, the wallet waits for the node.** If the built-in node doesn't have the block the wallet last checked (it is behind, e.g. right after light mode), sync waits rather than rolling the wallet back to the node's height.
- The connection shows "syncing" whenever the wallet and chain heights differ, in either direction, so sending also waits.
- A block the node knows but has left is a real reorganisation and is followed as before.

**"Possibly cancelled"** (decision 3, as changed):
- Blocks with 3 or more rejects, and the nodes' answer for each, are kept on disk with the headers. The warning survives a restart, and a later answer replaces an earlier one.
- History items and the Details view carry `possibly_cancelled` for payments in such a block on the best chain. L3b shows the badge and banner.

**A bug found by the end-to-end test, fixed.** L2 kept the IDs of transactions seen in downloaded blocks, so a lying node's queue couldn't make a confirmed payment count twice. It never forgot them. A payment sent back to the queue by a cancelling vote, or by a reorganisation, was then skipped as "already confirmed" and vanished from the wallet entirely.
- Each ID is now kept with its block, and counts as confirmed only while that block is on the best chain and not cancelled.
- L2's table is dropped on open; it never shipped.
- Tests:
  - a unit test across a reorganisation;
  - the end-to-end test below, which failed before the fix.

**Tests:**
- **The 3-or-more-rejects path, end to end** (`a_block_cancelled_by_stakers_is_handled_by_the_nodes_majority`). A voting regtest network where three stakes reject a block paying the light wallet:
  - with honest nodes the payment is waiting again (not confirmed, not lost), and the block is listed as uncertain;
  - a tie between an honest node and a liar counts as cancelled;
  - with two lying nodes outvoting the honest one, the payment counts but the block stays listed as uncertain, and nobody is banned (the client can't tell who lied). **This is the documented limit, now pinned by a test.**
- **Chain-wide figures:** shown when two nodes agree; not shown from one node alone, or when one disagrees.
- **app-core through the light client, against real in-process nodes:**
  - balance and heights;
  - figures unavailable from one node and agreed from two;
  - each full-node-only feature refused with the message;
  - the Node tab's light fields;
  - a payment sent and confirmed;
  - the raw view.
- **The full-mode wait:** the same wallet over an empty node keeps its balance and shows "syncing", refuses to send, and is back to normal once the node catches up.
- **Connection settings:**
  - saved beside the wallet folder, allowed before a wallet exists;
  - the running mode unchanged until restart;
  - addresses checked by form;
  - duplicates removed;
  - light mode with no nodes refused;
  - a damaged file means full-node mode.

### Independent review of L3a (fixed)

The review confirmed several things:
- the wire encoding and the node handler's charging order;
- lock ordering across the session, chain, mempool, light store and stats caches;
- the quorum's comparison (whole figures, our own block);
- the activity log's new lines carry no address, amount or node address;
- the refusals in light mode;
- the full-mode figures are unchanged;
- a fresh or restored wallet never triggers the wait.

Fixed:
- **HIGH: the full-mode wait could last forever.** It waited for one exact block the node might never get: one orphaned while in light mode, one from blocks light mode followed but the node refuses, or one from a regtest chain set aside. Sending was blocked for good, with no message.
  - The wallet now waits only while the node is below the wallet's height and still gaining blocks, and at most 10 minutes after it last did.
  - Otherwise the wallet follows the node (rolling back as before), and the log says so.
  - Test: a node past the wallet's height on another branch is followed at once.
- **Light mode could freeze the window.** Commands ran on the window's thread while the light client waited on the network (up to 15 s per silent node), or behind the wallet lock held by a light sync.
  - Every command now runs off the window's thread.
  - Screens read chain-wide figures from a cache, refreshed by the background sync outside the wallet lock.
  - Still open: a light sync holds the wallet lock for its length, so a command can wait for it (on a worker thread, not the window). Moving the network work out from under that lock is a wallet-core change for later.
- **One name could count as several nodes.** A name with several addresses (one operator) became several "nodes" toward agreement and majorities. Each listed entry now gives one address.
- **A cancellation verdict could outlive the votes behind it.** It was kept by block alone. A reorganisation replacing the child whose votes raised the question left the block flagged, and its payments open to being listed as waiting again. The verdict is now kept with that child and applies only while the child is on the best chain. Unit test.
- **Light-mode wording.**
  - The pool total now says "Shown by nodes, not verified" when it is.
  - The staking screen no longer tells a light-mode user their stakes vote ("keep the app open"). It says they earn nothing in light mode and how to switch.
  - Whether voting is on is "not known" rather than "no" when the figures are unavailable.
- **Name lookups** ran at startup on the window's path, were never retried, and failed silently. They now run in the background and retry every minute. Light mode with no node reachable shows as offline, on regtest too.
- **A damaged light header store stopped the app from starting.** It is now set aside (renamed, not deleted) and a new one started. It holds only what nodes can send again.
- **Impossible figures** are a lie, not a disagreement, and the node is banned:
  - a height that isn't ours;
  - a total above the supply cap;
  - a rate above the 35% clamp;
  - a rate while voting is off.
- **Protocol version 3:** a node without the new messages is never asked for them.
- An index on the best chain's hashes, for the joins above.
- A test that would have passed with the code wrong (an invalid address) now uses a valid one and checks the reason.

**Known gaps (accepted for now):**
- **The chain-wide figures cost the node a full coin-set scan once per block,** and any peer can make it happen (the per-block cache bounds it to once). Fine on development networks. **Before mainnet, keep running fund totals in chain state.**
- **Databases from the L2 build** (development only, never shipped) lose the confirmed-payment guard for blocks downloaded before this version. Delete `light/headers.db` to start clean.
## L3b: the screens

- **Choosing a mode:**
  - before setup, the welcome screen says how the app connects and offers to change it;
  - in Settings, a Connection section says what is running now.
  - Both use one form: full node (recommended) or light mode, with a node list.
  - Light mode carries the warning from "The limit of a light wallet": it can't check the stakers' votes, keep large amounts in full-node mode, and mining and new staking need full-node mode.
  - A single listed node gets a note that the pool totals and the rate won't show.
  - After saving, "Restart now" is offered for a mode change and for a node-list change alike, since both apply after a restart.
- **Status line:** "Light mode · N nodes · …". In full-node mode, a wallet ahead of its node reads "This computer's node is catching up: block X of Y".
- **Figures** from nodes are marked "Shown by nodes, not verified". Unavailable ones say so instead of showing a number.
- **Mine and Earn in light mode** explain why they need full-node mode and how to switch. They offer no button that would fail. Existing stakes can still be unlocked, and their note says they earn nothing in light mode.
- **Node tab in light mode:**
  - the mode;
  - the nodes in use;
  - those set aside;
  - how many blocks were decided on the nodes' word;
  - a cut-short waiting list.
  
  It shows no full-node-only fields.
- **"Possibly cancelled":** a badge on the payment in History and Home, a banner above the list, and a plain explanation in the Details view.
- **Smoke tests** cover each of the above.
### Independent review of L3b (fixed)

The review confirmed several things:
- the mode choice works before a wallet exists;
- the warning shows as soon as light mode is selected;
- nothing anywhere claims a light-mode balance or figure is verified;
- the Node tab's light fields are right;
- the "possibly cancelled" wording matches decision 3 as changed;
- accessible names are unique.

Fixed:
- **HIGH: the always-visible staking rate wasn't marked as the nodes' word, and it advertised a rate light mode can't earn.** In light mode the strip now says "Earning by staking needs full-node mode". Elsewhere, a node-reported rate is marked "shown by nodes, not verified".
- **The dev fund total** (Advanced) is now marked the same way.
- **The Receive tab's "Recently received" list** now has the badge and the banner too.
- **Unstaking errors in light mode were swallowed.** They are now shown.
- **Mine and Earn decided light mode from data that arrives later,** so for a moment they offered full-node forms. The mode is now passed down from startup, and Mine no longer polls a miner that doesn't exist.
- **Advanced mode in light mode** no longer offers the console or test blocks, both of which always fail there. The console explains why.
- **A wallet ahead of the light client's headers** reads "Getting block headers from your nodes", not "This computer's node is catching up".
- **The connection form:**
  - "Restart now" is disabled while the form has unsaved changes;
  - a late load no longer overwrites what the user has started typing;
  - before setup it doesn't mention locking a wallet;
  - the welcome screen says when a saved mode starts after a restart.
- **The empty-wallet Home in light mode** no longer points to mining.
- **The light-mode offline banner** points to the node list.
- **Tests:**
  - a vacuous assertion fixed;
  - the "unavailable" figures modelled (rate, voting state, totals);
  - a real rate in the light fixture;
  - the Receive tab, light-mode offline, and the unstake error covered.
## Changed by header v4 (P5-3 B6 and B7, 2026-10-22)

Header v4 (`docs/spec/header-v4.md` §4) commits each period's stake set in every header, so the light client checks what decisions 2 and 3 said it couldn't:

- **Votes and the voter set.** It derives every period's stake root from the stake-change leaves and the stake transactions behind them, rebuilds each block's committee and checks every carried vote (§4.2 to §4.4). It follows only blocks it has checked.
- **Cancellation (decision 3).** It counts committee rejects itself. The nodes' majority and the "possibly cancelled" badge remain only for blocks below a release's assumed checkpoint, where it holds no stake state. With genesis as the checkpoint, as on every network today, there are none.
- **The limit, now.** A light client that isn't stale or eclipsed is as safe as a full node against hashrate without stake and against minority stake, on any branch up to `stake_age − voter_period` blocks (about 1,300, just under a day) past its fork (§4.6). What it can't protect against:
  - every node it uses being one attacker (eclipse);
  - a private branch that stayed heavier than the honest chain for longer than that, which can show it stakes no full node would accept;
  - after a long time away (staleness, §4.5), stakers' keys sold since; it then needs at least 4 nodes on different networks agreeing, and otherwise labels the blocks from that point "backed by mining only" (their votes are still checked) until a release covers them. A user with fewer than 4 such nodes gets that label after every long absence, so the connection settings say to list 4.
- **Deeper reorganisations wait for the user** (§4.5): ADR 0063.
- **What the wallet says** (B7): the light-mode warning says votes are checked here and states the remaining limit; the status line says "votes checked here" or "backed by mining only since block N"; banners cover a deep split, an unknown rule (update the app), an outdated checkpoint and proof-of-work only; the Node tab has a "Checked here" section. The advice to keep large amounts in full-node mode stays.
- **Unchanged:** decision 4 (pool totals and the staking rate are still the nodes' word in light mode; a checked rate from the derived stake root is a later step, owner 2026-10-22) and decision 5 (no new stakes: the client knows the committee now, but it doesn't download every block, so it can't judge the blocks it would vote on).

## Effect on existing data

None. No consensus rule changes. The P2P protocol version changes (2 in L1, 3 in L3a), so nodes must be upgraded together (development networks only). Light mode's header store is new and local; the full node's chain data is untouched.
