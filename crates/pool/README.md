# kstd-pool: running a Keystead mining pool

On regtest and testnet `kstd-pool` runs as the official pool unless told otherwise (ADR 0099, ADR 0105). On mainnet every command needs `--mode official` or `--mode independent` (`docs/plans/kstd-payout-service.md` §4; the official pool on mainnet from launch, Q10), and payouts there are signed only with an encrypted payout key. Pool balances are custody: the official pool holds them before trigger 2's review (ADR 0085), a risk the owner accepted. BTC and LTC payouts stay on test networks for now: their keys are still plain files.

## Running your own pool

Anyone can run `kstd-pool` for their own miners in **independent mode**. Keystead doesn't run, check or back third-party pools.

```
kstd-pool serve --network mainnet --mode independent --name "My pool" \
                --address <payout key's address> --fee-address <your fee address> --fee-bp 100 \
                --lane randomx:1000 --lane kawpow:1000 --cookie <node data folder>/.cookie \
                --ledger pool-ledger.json
kstd-pool plan  --network mainnet --mode independent --ledger pool-ledger.json --fee-address <your fee address> \
                --address <payout key's address>
```

- `--fee-bp` is your fee in basis points, 0 to 1,000 (10%), default 0. Each block's fee is `floor(reward × fee-bp / 10,000)`; the rest goes to the miners by their work, each part rounded down, and every unit rounding leaves goes to your fee. With no shares in the window, the whole reward goes to your fee.
- `--fee-address` is required, even at fee 0, since it takes the rounding dust. It must be an address of the pool's network, and not the pool's own `--address`: the fee has to leave the address that holds miners' balances, or reconciliation can't tell them apart. `plan` takes the pool's `--address` too, so this is checked there as well. Every `plan` pays what you are owed to it as one output, beside the miners'.
- An independent pool pays nothing to the dev fund or the liquidity-pool fund. Their 0.5% / 0.5% is already in every block's coinbase, which the node's template builds; only the official pool's extra 1% is left out.
- For the parent coins on the ASIC lanes, `--btc-fee-address` and `--ltc-fee-address` (with the same `--fee-bp`) take the place of `--dev-address` and `--lp-address`; `parent plan` needs the one for its coin.
- `--name` names the pool in its stats. In independent mode a name containing "Keystead official" (in any case) is refused.
- The ledger file records its mode when it is made, and a pool started in the other mode refuses it: a pool never switches mode mid-ledger. Ledgers from before the modes are the official pool's.
- On mainnet the payout key must be encrypted (`kstd-payout init`, or `kstd-payout import` for an existing plain key); its password comes from `KSTD_PAYOUT_KEY_PASSWORD` (read once, then removed) or a prompt.

At every start an independent pool prints this notice, and serves it in `/stats` as `notice` (with `mode`, `official: false`, `name` and `fee_bp`):

> This is an independent Keystead pool. Keystead does not run, check or back it. The pool's operator holds miners' coins until they are paid, and is responsible for paying them. Pool fee: N.NN% to <fee address>. Every block still pays the protocol's 0.5% dev fund and 0.5% liquidity-pool outputs, as all Keystead blocks do.

As the operator you hold other people's coins until you pay them. That may carry legal obligations where you live: find out before you open the pool to anyone else.

## The payout key

The pool's address is the address of a **hot payout key** you make on the pool machine yourself. From the repository:

```
cargo run -p keystead-wallet-core --bin kstd-keytool -- new-key --network testnet --out payout.secret
```

It prints the address. Use it as `--address` for `serve`. Keep the file on the pool machine only, readable by the pool's account alone, and keep only a small balance there: everything the pool owes miners sits at that address until it is paid. The funds' 0.5% / 0.5% goes to their consensus multisig locks; the pool never holds a fund key.

## Day to day

```
kstd-pool serve   --network testnet --address <payout key's address> --lane randomx:1000 --lane kawpow:1000 \
                  --cookie <node data folder>/.cookie --ledger pool-ledger.json
kstd-pool plan    --network testnet --ledger pool-ledger.json            # reserves plan N (stop serve first)
kstd-pool pay     --network testnet --ledger pool-ledger.json --plan N --key payout.secret --cookie <...>
kstd-pool paid    --network testnet --ledger pool-ledger.json --plan N --cookie <...>  # once it is in a block
kstd-pool unsend  --network testnet --ledger pool-ledger.json --plan N --cookie <...>  # it never went through
kstd-pool release --network testnet --ledger pool-ledger.json --plan N   # a plan never sent, or unsent
kstd-pool reconcile --network testnet --ledger pool-ledger.json --key payout.secret --cookie <...>
```

`pay` records the plan as sent, with its transaction and the coins it spends, and saves the ledger **before** handing it to the node. A sent plan is never sent again or released: `paid` accepts it only once the node shows its coins spent and nothing waiting, and `unsend` only once the node shows it waiting nowhere with every coin still unspent. Nothing else is paid while a sent plan isn't recorded.

`pay` first checks that the payout address holds at least everything the ledger owes: matured balances, the funds' fees, and plans waiting. If it doesn't, nothing is signed, and the ledger and the chain must be reconciled by hand before any payout. Then it signs one batch: every miner's output, less its share of the network fee by amount (ADR 0099 #3), the two fund outputs in full, and change back to the payout address. The batch must be exactly the plan: every output once, for exactly its amount, at most one change output, and inputs equal to outputs plus the fee. The fee rate is capped at 1,000 base units a byte, and the fee at 1% of what the miners are owed in the plan.

`reconcile` prints what the payout address holds (spendable and immature) against what the ledger owes, and fails on a shortfall. Run it after each batch.

The threshold is 10 KSTD and the schedule is every 6 hours (ADR 0099). The schedule is yours to run, for example from cron.

### The daily limit

`pay` refuses a batch that would take what was sent in the last 24 hours past **5,500 KSTD** (`--daily-limit <KSTD>` to change it), and prints an `ALERT:` line once the day's sends reach 80% of it. The record of what was sent is its own file beside the payout key (`<key>.sends.json`, or `--send-log`), not the ledger: the pool server's account writes the ledger, and must not be able to clear the record. A batch is counted before it is sent and stays counted for the day even if `unsend` later shows it never went through.

`payout-auto.sh` releases a refused batch and pays it in a later round, once older sends age out. Two refusals need a person, and stop the round:

- **A batch alone over the limit** (after payouts were stuck a while, say). Check it with `kpool plan` and the reconciliation, then pay that one batch by hand, with a higher limit for this run only, with the hourly round held off: `sudo systemctl stop kstd-payout.timer kstd-pool`, `sudo kpool plan ...`, `sudo kpool pay ... --plan N --daily-limit <KSTD>` (it asks for the key's password; never put the password on the command line, where `ps` and the shell's history keep it), then `sudo systemctl start kstd-pool kstd-payout.timer`. That batch counts for the next 24 hours, so the automatic rounds refuse, with an alert each hour, until it ages out.
- **A send recorded in the future**: the server's clock was wrong when it was sent, or is now. Fix the clock (`timedatectl`), then check the record's times before removing a wrong one.

The limit is `kstd-pool pay`'s alone: `kstd-pool consolidate` (coins merged back into the same address) and `kstd-payout serve` (stock pool software) aren't counted by it; `kstd-payout` has its own daily limit. On the mainnet server only the hourly round spends from the key. Alerts go to the webhook the server's `pool` phase asked for (`kstd-alert-post`), once the pool is running again after the round.

## ASIC lanes (SHA-256d and Scrypt)

SHA-256 and Scrypt mining machines (Antminer, Whatsminer, Bitaxe, L-series and others) connect to a port of their own and speak Bitcoin's stratum, unchanged. They hash a parent header that carries KSTD's block (merged mining, `docs/plans/asic-lanes.md`). A share that meets KSTD's target becomes a block, which the node takes through `submitauxblock`. Shares and payouts work as on the other lanes: one PPLNS window per algorithm, the same 1% fee and the same ledger.

```
kstd-pool serve --network testnet --address <payout key's address> \
                --lane randomx:1000 --lane kawpow:1000 \
                --asic-lane sha256d:3334:65536 --asic-lane scrypt:3335:65536 \
                --cookie <node data folder>/.cookie --ledger pool-ledger.json --stats 0.0.0.0:3380
```

`--asic-lane <algo>:<port>:<start difficulty>` takes the difficulty in the lane's own units: Bitcoin's for SHA-256d and Litecoin's for Scrypt, which are 65,536 times larger. Each session starts there. Vardiff then aims at a share every 12 seconds, moving at most 4× at a time, never below 1/1,024th of the start. `--asic-host` sets the address the ASIC ports listen on (default `0.0.0.0`). An algorithm is either a KSTD lane (`--lane`) or an ASIC lane, never both.

A machine is set up with:

| Field | Value |
|---|---|
| URL | `stratum+tcp://<pool host>:3334` (SHA-256) or `:3335` (Scrypt) |
| User | the miner's KSTD address, optionally `.<worker name>` |
| Password | anything (`x`): not used |

#### Parent payout addresses

A machine's login proves nothing about who holds the KSTD address in it: anyone can log in as anyone. So where the pool pays a miner's BTC and LTC is never taken from a login (a review of part B found that a password carrying addresses let anyone redirect another miner's coins). It comes only in a message signed with the KSTD address's key, posted to the `--stats` port:

```
POST /miner/<KSTD address>/addresses
{"btc": "<address>" | null, "ltc": "<address>" | null, "time": <seconds since 1970>, "signature": "<hex>"}
```

The signed text is `keystead_wallet_core::message::pool_payout_addresses`, in plain words:

```
Keystead pool payout addresses
Network: testnet
Pool: tkstd1... (the pool's own KSTD address, from its /stats)
Keystead address: tkstd1...
Bitcoin: tb1... (or none)
Litecoin: tltc1... (or none)
Time: 1794200000
```

signed as any Keystead signed message (`docs/spec/signed-messages.md`). Naming the pool means the message can't be taken to another Keystead pool. The pool checks the signature against the KSTD address, each address against its coin's network, and that the time is later than the miner's last message (so an old one can't be replayed) and at most 10 minutes ahead of its clock. It takes registrations only from miners it knows (shares in the last ten minutes, or anything in either ledger), at most one per miner a minute, and 30 a minute from each kind of miner (first-time, registered before, and owed something), since each one rewrites the parent ledger; kept apart, a few addresses re-registering can't crowd out new miners or miners the pool owes. An old message is refused before it counts against the miner's minute, so a replay can't keep the miner from changing addresses. A registration it can't save is refused and undone. The pool's address must be configured in lowercase, the form wallets take. `none` clears that coin's address. The answer is `{"token": "<64 hex>"}`; the pool keeps only its SHA-256. The wallet's Mine screen does all of this behind "Link my addresses", after the user approves the exact text. A ledger saved before addresses had to be signed loses its unsigned ones when read.

`GET /miner/<KSTD address>` answers what the pool holds for that miner in KSTD (maturing, owed and in a payout, in base units; KSTD payouts are on chain to that address anyway). The parent coins' figures, and whether an address is on file, come only with the miner's token in an `X-Keystead-Token` header: otherwise anyone could match a miner's exact BTC or LTC amount to an output of the pool's payout transaction, and so tie their KSTD address to a Bitcoin or Litecoin one. The address itself is never shown. Anything else gets a 404; a body over 2 KiB, a 413.

Version rolling (ASICBoost, BIP310) is offered with the mask `1fffe000`. Up to 64 connections are taken from one address, since a farm often sits behind one router.

### Real parents: BTC testnet4 and LTC testnet

Without more options the parent is **standalone**: the pool makes the parent coinbase and header itself, and machines earn KSTD only. With a parent node on this machine, the SHA-256d lane merge-mines **BTC testnet4** and the Scrypt lane **LTC testnet**, so one share can earn a parent block too:

```
kstd-pool serve ... --asic-lane sha256d:3334:65536 --asic-lane scrypt:3335:65536     --btc-rpc http://127.0.0.1:48332/ --btc-cookie /var/lib/bitcoind/testnet4/.cookie --btc-address <the pool's BTC key address>     --ltc-rpc http://127.0.0.1:19332/ --ltc-cookie /var/lib/litecoind/testnet4/.cookie --ltc-address <the pool's LTC key address>
```

- Make each payout key on the pool machine first, as for KSTD: `kstd-pool parent key --coin btc --network testnet --out btc-payout.secret` (and `--coin ltc`). It prints the address for `--btc-address`/`--ltc-address`, and refuses to write over an existing file.
- A parent node on the wrong chain, still catching up, or not answering leaves its lane mining KSTD alone until it is back. KSTD is never dropped.
- Every parent block found goes to the parent node, never withheld. Its reward is split as on the KSTD lanes (1%: 0.5% dev fund, 0.5% LP fund, the rest by the lane's window) into `pool-ledger.parents.json` beside the KSTD ledger, and is credited after 100 parent blocks.
- Miners give their parent payout addresses in the stratum password: `btc=<address>,ltc=<address>`. An address that doesn't check out for its coin's network refuses the login, saying why. Without one, a miner's balance in that coin is held until it is given.

Payouts, one coin at a time (stop `serve` first, as for the KSTD commands):

```
kstd-pool parent plan      --coin btc --network testnet --ledger pool-ledger.json [--dev-address A --lp-address A]
kstd-pool parent pay       --coin btc --network testnet --ledger pool-ledger.json --plan N --key btc-payout.secret                            --parent-rpc http://127.0.0.1:48332/ --parent-cookie <the node's .cookie>
kstd-pool parent paid      ... --plan N --parent-rpc ... --parent-cookie ...   # once it is in a block
kstd-pool parent unsend    ... --plan N --parent-rpc ... --parent-cookie ...   # it never went through
kstd-pool parent release   ... --plan N                                        # a plan never sent at all
kstd-pool parent reconcile ... --key btc-payout.secret --parent-rpc ... --parent-cookie ...
kstd-pool parent merge     ... --key btc-payout.secret --parent-rpc ... --parent-cookie ...   # when pay says "at most 500 coins"
```

The rules are the KSTD payouts': `pay` checks the pool's address holds everything the parent ledger owes in that coin, and records the plan as sent before the node sees it. `paid` needs the node to show its coins spent and nothing waiting; `unsend` needs it gone from the mempool with every coin unspent. The network fee comes out of the miners' outputs by amount; the fee rate is capped at 1,000 per virtual byte and the fee at 5% of the miners' outputs; signing is rust-bitcoin's (P2WPKH, BIP143).

After the review of part B:
- **A plan sent once is only ever sent again, never released.** `unsend` keeps the coins and txid of its transaction, and the next `pay` spends exactly those coins again, so the two transactions conflict and at most one can be mined, even if the first still sits in other nodes' mempools. If the first is mined after all, `paid` records the plan: it needs every coin the plan's sends share to be spent, none of its sends waiting, and the send that was mined at least 6 blocks deep (found in the last 2,016 blocks, so the node needs no transaction index), so a parent-chain reorg can't undo a payout the ledger has let go of.
- **Change is never left short.** Coins are added until the change is none or at least 1,000 units. If no coin is left to add, change under 1,000 goes to the network fee only when the LP fund's unpaid part covers it, and `paid` takes it off that part: the LP fund bears up to 999 units of loss, rather than being paid the dust as `fee::split`'s rounding is (ADR 0111). This happens only when the plan has no LP output (no LP address on that chain yet, or an LP part under 1,000); otherwise the batch is refused. Either way, what leaves the address equals what leaves the ledger.
- **A fund's part under 1,000 units stays owed** until it grows, rather than failing the batch.
- **`reconcile` reports both ways.** A shortfall stops payouts. A surplus is printed for the operator to explain. A sent plan whose coins are gone from the chain's coin set (mined, not yet recorded `paid`) isn't counted as still held.
- **Merging small coins** (2026-11-20, as KSTD's `consolidate`): one batch spends at most 500 coins, and a pool that finds many parent blocks holds many small rewards. When everything spendable would cover a plan but the largest 500 coins don't, `pay` says so, and `parent merge` (with no plan for that coin waiting) merges the 500 smallest spendable coins into one back to the pool's address. Its network fee is charged to that coin's miners by balance (rounded down, the remainder from the largest), never the funds, and recorded with the merge before it is sent, so a retry never charges again. The next `pay` or `merge` settles it first: still waiting stops there; every coin spent means it was mined; none spent and not waiting means it never went through, and each miner gets back exactly what they were charged. While it waits, `reconcile` counts its fee as still on chain.
- **A coinbase is known as one even when the node doesn't say** (2026-11-20): Litecoin Core 0.21's coin scan has no `coinbase` field, which made immature LTC block rewards count as spendable. A coin under 100 blocks old without the field is asked of `gettxout`; one it can't answer for is taken as a coinbase.
- **The ledger is checked when read:** each plan adds up to its total and is filed under its own number, plan numbers never wrap, and found blocks are capped even while they mature.
- **The key file** is created owner-only on Windows too, as wallet-core's own key files are. Until the owner gives the dev and LP fund addresses on each chain (DECISION #7), the funds' parts stay owed and are kept as change. Default thresholds: 0.001 BTC and 0.01 LTC.

## `kstd-payout`: paying KSTD from stock pool software

Pools that merge-mine KSTD with stock software (NOMP-family, yiimp and similar) need a wallet RPC to pay their miners; `kstd-node` keeps no wallet. `kstd-payout` answers the Bitcoin Core wallet calls such software makes, over your own node, with your pool's one hot payout key (plan: `docs/plans/kstd-payout-service.md` §2).

**Setup**

```
kstd-payout init   --network testnet --key /var/lib/kstd-payout/payout.key   # prints the address
# or keep an existing plain key's address:
kstd-payout import --network testnet --plain payout.secret --key /var/lib/kstd-payout/payout.key
```

Make the printed address your pool's coinbase address (what `createauxblock <address>` pays). The key file is encrypted (Argon2id, XChaCha20-Poly1305); mainnet refuses a plain one. Remove the plain file yourself once the encrypted one works.

**Running it** (systemd: its own user, no core dumps, the password from a credential):

```
[Service]
User=kstd-payout
LimitCORE=0
LoadCredential=payout-password:/etc/kstd-payout/password
ExecStart=/bin/sh -c 'KSTD_PAYOUT_KEY_PASSWORD="$(cat $CREDENTIALS_DIRECTORY/payout-password)" exec /usr/local/bin/kstd-payout serve --network testnet --key /var/lib/kstd-payout/payout.key --data /var/lib/kstd-payout --node-cookie /var/lib/keystead/testnet/.cookie'
```

The password is read once and removed from the process's environment (on Linux, the copy the process started with stays readable in `/proc/<pid>/environ` by the same user and root, so run the service under its own account). Without it, `serve` asks at the terminal.

**Pointing pool software at it:** the RPC is on 127.0.0.1 port 19340 (mainnet), 29340 (testnet) or 39340 (regtest), HTTP Basic auth:
- the password is the cookie in `<data>/.cookie` (`__cookie__:<hex>`, Bitcoin Core's format), rewritten at each start; or give `--rpc-password-file` (at least 32 characters) for software configured once, with `--rpc-user` to pin the user name;
- the same endpoint forwards the node's read and mining calls (`getblockchaininfo`, `getblockcount`, `getbestblockhash`, `getblockhash`, `getblock`, `getblocktemplate`, `submitblock`, `createauxblock`, `submitauxblock`, `getauxblock`), so one daemon entry per coin works; nothing else is forwarded;
- `--rpc-bind <private IP> --rpc-allow <net>` also listens on a private address, as the node's option does: plain HTTP, a private network or VPN only.

**What it answers, and what differs from Bitcoin Core**
- `validateaddress`, `getbalance`, `sendmany`, `sendtoaddress`, `gettransaction`; `walletpassphrase` answers -15 (unencrypted wallet), as Core does; key export, import and signing methods are refused by name.
- Amounts are KSTD with 8 decimals, the same scale as BTC, read exactly from their JSON text (an exponent such as `9.9e-7` is accepted, as Core accepts it; a ninth decimal is refused). Addresses are Bech32m (`kstd1…`, `tkstd1…`); another network's address is invalid.
- Coins are spent at 2 confirmations or more (past the next block's cancellation vote); coinbases at 100.
- `gettransaction` on a coinbase says `immature`, `generate`, or **`orphan` when the next block's stakers cancelled the block**, so stock software handles cancelled blocks without knowing about them. A payout whose block was cancelled shows 0 confirmations again and is rebroadcast.
- **Repeat detection:** a `sendmany` with exactly the same outputs, `subtractfeefrom` and comment as one sent in the last hour (`--repeat-window`, 0 turns it off) or still unconfirmed returns that payout's txid and pays nothing. This protects against a retry after a lost reply. A pool that really pays the same addresses the same amounts twice within the window gets one payment: use the comment to tell rounds apart.
- Limits: 500 outputs and 500 inputs per call; at most `--daily-limit` (default 2,500 KSTD) sent in any 24 hours, changed only by restarting; fees at `--fee-rate` (default 1 base unit per byte), at most `--max-fee` per transaction.
- `replaceable`, `conf_target` and `estimate_mode` are refused rather than ignored.

**Safety**
- Keep only a hot balance on the payout address; there is no cold path.
- Everything is journaled before it is broadcast (`<data>/journal.sqlite`): a crash can't turn one payout into two.
- If a coin leaves the address without a payout `kstd-payout` sent (the key used elsewhere, or a second payout tool on the same key), sending halts. `kstd-payout status` says why; after checking, `kstd-payout resume --network <n> --data <folder>`.
- Sends are refused while `kstd-payout` isn't keeping up with the node (`kstd_status` shows `following`).
- A busy pool's address collects many small coinbases; a payout spends at most 500 coins. Stop `serve`, then `kstd-payout consolidate --network <n> --key <file> --data <folder> [--coins 200]` merges the smallest into one.
- One `kstd-payout` per data folder. Don't stake from the payout address.

Keystead doesn't run, check or back any pool's payouts.
