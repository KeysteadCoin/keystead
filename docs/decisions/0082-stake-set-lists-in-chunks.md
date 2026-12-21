# 0082 — Every list behind the stake root is committed in chunks, and light clients check each page as it arrives

Date: 2026-10-24 · Status: **decided** (owner, 2026-10-24: "chunk every list", option 3 widened). A consensus-format change before the format freeze.

## Context

The question came from the review of the checkpoint finality state: the stake root committed the finality state's five lists each as one flat hash, so a light client starting from an assumed checkpoint could only tell a lie after downloading every page (up to its limits, some 640 MB). Checking the code for the fix showed the same was true of the stakes outside the drawn set (one flat hash, up to about 2.2 million stakes, some 475 MB) and of the service-node registry's three lists. Chunking only the finality lists would have moved the attack to the stakes.

## Decisions

1. **Chunked lists.** Every flat list the stake root commits is committed as `chunked(T, items) = Tagged(T, count:u32 | chunk …)`, each chunk the tagged hash of a run of 1,024 items' encodings (`consensus.md` §4.10). That covers the rest (`stake-rest/v2`), the registry's nodes, delegations and tombstones (`sn-nodes/v1`, `sn-pending/v2`, `sn-tombs/v2`, inside `sn-registry/v2`) and the finality state's five lists (`ffg-*/v2`). The root, the stake leaf and `ffg_state` keep their layouts and tags.
2. **The drawn set is unchanged.** Its sum tree pairs adjacent nodes and carries an unpaired one up, so each node at the level where each node covers 1,024 leaves is the top of that run of leaves alone; a client checks the drawn set run by run against those nodes.
3. **An index first** (protocol 26: `GetStakeSetIndex` / `StakeSetIndex`). It carries the root's preimage, the drawn set's run tops, each list's count and chunk hashes, the registry's epoch figures and the finality state's other fields. The light client checks it against the root before fetching any page. The pages drop the fields that were repeated on each of them (minted total, epoch figures, the finality state's head, the root's `ffg` field).
4. **Each page checked as it arrives.** Lists arrive in order, each begun only once the one before is whole, and each run of 1,024 items is checked against the index as soon as it is whole. A lie shows within a chunk of where it is told. At the end the client still rebuilds the whole root.
5. **Validators are not pruned** (the question's option 2): left for the outside proof-of-stake reviewer. A finality state over what the client holds is now known from the index, before any page.

## Consequences

- New genesis blocks (the empty root's hash changes): new nonces for mainnet and testnet, new pinned hashes. `CHAIN_FORMAT` 24; old node data is refused, as before every format change. Testnet and regtest chains start again.
- The vectors' separate Python implementation (`tests/vectors/`) computes the chunked lists itself; `stake_root.json` gains chunk-boundary cases (0, 1, 1,023, 1,024, 1,025, 2,048, 2,049, 3,000 items).
- The index is at most a few hundred KB at the client's limits (about 10,000 chunk hashes). Nodes store it with the set's first page, so it is pruned with the pages.
- Tests: `chunks` unit tests (boundaries, a checker catching a lie at its chunk), `the_chunk_tops_rebuild_the_top`, the light client's `a_wrong_stake_is_caught_at_its_chunk` and its finality-state test (a changed validator caught on the page that completes its chunk, a wrong index refused before any page), and the light integration lies `WrongFfgState` (a page) and `WrongSetIndex` (the index), each banned.
- Docs: `consensus.md` §2 and §4.10, `delegation.md` §5, `finality.md` §14, `header-v4.md` §5.
