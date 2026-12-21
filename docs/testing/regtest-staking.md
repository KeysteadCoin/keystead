# Stakes, voting and finality on regtest, without the wallet app

For headless testing of staking, block voting and finality. Uses three command-line tools from the download page or a build: `kstd-node`, `kstd-cli` and `kstd-keytool`.

Regtest's numbers (`crates/consensus/src/params.rs`):
- **Stakes:** at least **10 KSTD**, eligible after **20 blocks**.
- **Block voting:** in force once **3** stakes are eligible (from height 0) in the stake snapshot, which is fixed at the start of the previous 10-block voter period, so voting starts one to two periods after the stakes become eligible: about 30–40 blocks after they are mined.
- **Finality** (`REGTEST_FFG`): checkpoints every **5 blocks**; it runs once at least **3 finality validators** (distinct finality keys) with at least **30 KSTD** are active. A checkpoint is justified at two thirds of their weight and final when the next one is justified on top of it.
- Mining rewards mature after 100 blocks.

## How the pieces fit

- `kstd-keytool new-key` makes the key that pays for and owns the stakes, and one for a **helper node** (`kstd-node --service-node`, ADR 0105), which signs the stakes' block votes.
- `kstd-keytool new-finality-seed` makes a **finality key's seed file**. Each finality key is one finality validator, so make three.
- `kstd-node --finality-seed <file>` (once per seed) signs those keys' **finality votes** headlessly, with the wallet's protections (`crates/wallet-core/src/ffg_signer.rs`): never two votes that contradict each other (a double or surround vote would burn the stakes), a floor at every start, and a watch of 2 to 4 epochs with a vote due before its first vote, stopping for good if the key is seen signing anywhere else. Each key's record is `finality-signer-<first 16 hex digits of the key>.json` in the node's data folder. It waits a random time after each vote's slot (up to half the 5-block window: 0 or 1 blocks on regtest), as the app does, so one key accidentally signing on two nodes is usually caught before both sign.
- `kstd-keytool stake` builds and signs the transaction that makes the stakes, offline: it reads the paying address's coins from a file (`kstd-cli listunspent`) and prints the transaction in hex for `kstd-cli sendrawtransaction`. Each stake's vote key is the helper's (`--voter`); its finality key comes from a `--finality-seed` (one per stake here, so three validators).
- On regtest the helper and the finality signer sign even with no peers (a single scripted node), still only on a live tip.

## Walk-through (Git Bash, or any POSIX shell)

```bash
D=./regtest-staking            # a fresh folder for the chain and the keys
mkdir -p $D && cd $D
cli() { kstd-cli --network regtest --datadir node "$@"; }

kstd-keytool new-key --network regtest --out helper.secret | tee helper.txt
kstd-keytool new-key --network regtest --out payer.secret  | tee payer.txt
for n in 1 2 3; do kstd-keytool new-finality-seed --network regtest --out f$n.seed; done
VOTER=$(sed -n 's/^pubkey: *//p' helper.txt)
ADDR=$(sed -n 's/^address: *//p' payer.txt)

# The node, signing the helper's block votes and the three finality keys'
# votes (leave it running).
kstd-node --network regtest --datadir node --no-listen --no-discovery \
  --service-node helper.secret \
  --finality-seed f1.seed --finality-seed f2.seed --finality-seed f3.seed \
  > node.log 2>&1 &
sleep 5

# Coins: 110 blocks to the payer, so the first 10 rewards are mature.
cli generatetoaddress 110 "$ADDR" > /dev/null

# Three stakes of 10 KSTD, voted by the helper, one finality key each.
cli listunspent "$ADDR" > coins.json
kstd-keytool stake --network regtest --key payer.secret --coins coins.json \
  --voter "$VOTER" --finality-seed f1.seed --finality-seed f2.seed \
  --finality-seed f3.seed --count 3 --amount 10 > stake.hex
cli sendrawtransaction "$(cat stake.hex)"

# Blocks ONE AT A TIME (once voting is in force a block needs 3 votes on
# its parent, and the signers take a moment) until a checkpoint is final:
# voting after about 30-40 blocks, finality some 30-60 blocks later.
for i in $(seq 200); do
  cli generatetoaddress 1 "$ADDR" > /dev/null; sleep 1
  cli getblockchaininfo | grep -qE '"final_height": [1-9]' && break
done
cli getstakeinfo | grep voting_active            # true
cli getblockchaininfo | grep -E '"height"|final_height'
grep "finality signer" node.log | tail -6        # "signed epoch N (source M)"
```

The stakes earn vote rewards at the payer's address. The same steps work in PowerShell with `kstd-cli --network regtest --datadir node ...` written out each time, reading the `address:` and `pubkey:` lines from `new-key`'s output by hand.

## Things to know

- **Mine one block per call once voting is on.** `generatetoaddress N` with N > 1 builds each block at once, before the helper has signed the last one's votes, and fails with "waiting for stake votes on the latest block" (the blocks it mined before that are kept). A one-second pause between single blocks is enough.
- **Send the stake transaction to a running node and mine a block before stopping it.** The mempool isn't kept across a restart.
- **Each finality key on one node only.** The signer stops for good if it sees its key's vote it didn't sign (the record's `"stopped": true`); the wallet does the same. Never copy a seed to a second node, and keep each seed with its record: a seed signing from two places can get its stakes burned. A lost record is covered by the floor at the next start (no vote for the current epoch or before); the node's own earlier vote for the current epoch may then look like another computer's and stop the key for good, which is safe but needs a new seed.
- **One seed for every stake** (`--finality-seed` once with `--count 3`) gives one finality validator, and regtest's finality needs three: block voting runs, checkpoints don't become final.
- More stakes: `--count` up to 50 per transaction. For more, mine a block so the first transaction is in, save `listunspent` again (an old `coins.json` names coins already spent) and run `stake` again. `stake --new-finality-seed` makes the seed files on the spot, if you didn't make them first (then restart the node with them, after a block).
- The fee is 2 base units a byte by default (`--fee-rate`); the tool refuses to pay more than 1 KSTD.
- Unstaking needs the paying key (the stakes are owned by its address); the keytool doesn't build that transaction.
- **Testnet** works the same way (`--network testnet`), with coins you hold at the paying key's address. There, voting starts at height 2,016 and needs 16 eligible stakes, finality needs 4 validators and 1,000 KSTD, and the helper and the finality signer sign only with an outbound peer. A finality key with no record yet waits, before its first floor, for peers in 4 network groups to confirm the chain, as a restored wallet does (ADR 0079). A server that can't dial that many (the testnet's own servers share one /16) can start seeds it has just made with `--finality-seed-never-signed`: a seed that has never signed has no earlier vote a wrong floor could contradict, as a wallet created on that computer has none. It holds once per seed: the first watch writes `<seed>.used` beside the seed file, and a seed with that file waits as usual, so a wiped data folder (which loses the record) is still safe with the flag left on; a seed moved to another machine takes its `.used` file with it. Never use it for a seed that has signed before, and keep each seed on one node only. Everything here refuses mainnet.
