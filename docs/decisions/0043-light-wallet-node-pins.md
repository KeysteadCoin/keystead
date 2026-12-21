# 0043 — A light wallet pins the nodes it uses (phase 7)

Date: 2026-10-18 · Status: built and reviewed (findings fixed). Owner: "go with your recommendations, start the light wallet pinning". This closes the gap that ADR 0040's review left open. Only chat relays were pinned, so anyone in the network path who could stand in for a light wallet's node could see everything the wallet asked for.

## Decision

- **Each node named in Settings is pinned by its Settings entry**, as typed (`node.example.org:39333` or an IP). The pin is the key the node proves on its first encrypted connection (ADR 0040), and the node is used only while it shows that same key.
  - Pins live in the light client's header store, in the `node_keys` table. The table is created the next time an older store is opened, so there's no format change. Only public keys are stored.
  - Pins don't follow addresses. When a name resolves somewhere new, it's still checked against its own pin. When a lookup fails, the pin is kept, so the node is never treated as new.
- **A node that shows another key isn't used.** It's listed as "key changed", together with the key it showed.
  - It isn't connected to again until the app restarts. After a restart it's checked again before any request is sent.
  - Its answers would still be checked (headers, filters, blocks). What the pin protects is privacy: which addresses the wallet asks about.
- **The user decides:**
  - **Trust its new key** (Node tab, Advanced mode, after a confirm). The tab shows the exact key the node presented, and that exact key is pinned. It is never "whatever the node shows next". If the node then shows yet another key, it's set aside again.
    - This is for when the node's operator says its key changed (for example after a reinstall, ADR 0040) and reads out the same key (`kstd-node` prints it).
    - The trust command carries the key as it was shown. If the node has since shown another key, the command is refused.
  - **Removing a node** from Settings forgets its pin and its warning. If it's added back, it's pinned again on first connection.
- **Saying so:**
  - When no node can be used because a key changed, the sync error and the send error both say: "a node you use shows a different key than before, so it isn't used (someone may be in between); see the Node tab".
  - Simple mode shows a banner: "A node you use looks different than before, so the wallet stopped using it to keep you safe. Ask its operator, or turn on Advanced mode to review it on the Node tab."

## Implementation

- **`crates/light`:**
  - `HeaderChain` gains `node_key`, `pin_node_key`, `forget_node_key` and `keep_node_keys`.
  - `LightSource::set_nodes(entry, address)` keeps pins. `keep_pins_for(saved entries)` is the only path that forgets them.
  - `check_key` runs on each new connection:
    - it first rechecks that the entry is still listed, which closes the race with a Settings change;
    - on the first connection it pins the key;
    - on a mismatch it disconnects and records the entry and the shown key in `key_changed`;
    - if our own storage fails, the node is put in resting, so it's never used unchecked and doesn't trigger a retry storm.
  - A connection is kept only while the entry its key was checked for still names its address.
  - `key_changed()` and `trust_new_key(entry, key)` (returns false unless that exact key is the one listed).
- **app-core:**
  - `connection.rs` resolves each entry into an (entry, address) pair.
  - `NodeInfo::key_changed_nodes` is a list of `{node, key}`, with the key as a fingerprint.
  - `Overview::key_changed_nodes` is a count, used by the banner.
  - `trust_node_key(node, key)` requires an open wallet and light mode, and only accepts a node that is listed with that exact key.
- **Shell:** at start, `keep_pins_for(settings.nodes)`, then `set_nodes` with what resolved.
- **UI:**
  - The Node tab shows a warning per node, with the key it shows now, "Trust its new key", and a confirm.
  - The Simple-mode banner.
- **Test doubles:** lying nodes keep one key, as real nodes do. `NewKeyEachTime` gives a new key on every connection and counts its connections.

**Tests:**
- **light:**
  - a node is pinned on first use, and the pin survives reopening the store;
  - a node that shows a new key isn't used, is listed with the key it showed, the error says why, and no new connection is made when asked again;
  - trusting with a wrong key or a wrong entry is refused;
  - trusting pins exactly the key shown, and the next new key is refused again;
  - a node that keeps its key is used every time;
  - a pinned entry that failed to resolve and then comes back is still refused (fail closed);
  - the same address under another entry is pinned on its own;
  - removing a node forgets its pin, and when added back it's pinned again on first connection, while other entries keep theirs.
- **app-core:** in light mode, nothing is listed as changed and the overview count is 0. Trusting a node that isn't listed is refused.
- **Vitest:**
  - the warning names the node, says someone may be in between, and shows the key;
  - trusting needs a confirm and passes exactly that node and key;
  - Simple mode shows the banner.

## Review (independent reviewer; all fixed)

- **High:** pins were keyed by resolved address, and a failed lookup forgot them. A node behind a name could be re-pinned to whoever answered next. **Fixed:** pins are keyed by Settings entry, and only removing a node from Settings forgets its pin.
- **Medium:**
  - "Trust" pinned whatever key came next, unseen. **Fixed:** the exact key shown is pinned.
  - Simple mode said nothing. **Fixed:** a banner.
  - Tests were missing. **Fixed:** added as listed above.
- **Low:**
  - A Settings change racing a connection. **Fixed:** the entry is rechecked.
  - A storage failure caused a retry storm. **Fixed:** the node is put in resting.
  - The send error didn't mention the key change. **Fixed.**
  - This ADR's accuracy. **Fixed.**
- **Found while fixing:** a connection checked against one entry's pin was kept when another entry came to name its address. **Fixed:** connections are kept per entry.

## Known limits

- **The first connection is trust on first use.** If someone is in between on the very first connection, their key gets pinned. Compare the key with the node's operator to be sure.
- **Two entries resolving to the same address** use the first entry's pin. The second entry isn't connected separately.
- **The header store isn't encrypted,** so it shows which nodes you use and their keys. It already shows which chain you follow.

## Effect on existing data

The light client's header store gains a `node_keys` table the first time it's opened. Nodes already in Settings are pinned on their next connection. Nothing in consensus changes.