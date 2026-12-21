# Helper nodes on the testnet

A helper node signs block votes for stakes handed to it, so they earn while your computer is off. Your coins never leave your wallet. Only you can unstake them, and you can take the votes back at any time. Each stake still signs finality with your own key, so a helper can never get your stake burned (ADR 0075, 0105, 0116).

## The founder-run helpers

These two are run by the Keystead team. The app labels them "Founder-run". They follow the same rules as any helper and are never ranked above a comparable independent one.

| Name in the app | Machine | Node key | Commission |
|---|---|---|---|
| Keystead seed 1 (New Jersey) | seed1, 162.35.175.139 | `02c645e3c8d041dca22d2ea1d479859505dae0066c71a9512f36329984bcab689c` | 5% |
| Keystead seed 2 (Los Angeles) | seed2, 162.35.171.77 | `03dd97671475b2db777e8a7cadd43005979ffb90741884b1ad95c73e0dfc27123b` | 5% |

Both carry their own stake under their key (2 × 1,365 + 6 × 10 KSTD each), above the 100 KSTD minimum. The registration itself is on chain, so every wallet finds them there. This page and the app's label only say who runs them.

## Handing a stake to a helper (in the app)

1. Open **Earn** and choose the stake.
2. Under **How it earns**, choose **Helper node** and pick a helper. Each one shows its fee, whether it is working, and how many of its votes this epoch reached a block. Those figures come from the chain, not from the helper.
3. Check the review screen and approve.

The change applies at the next daily checkpoint (an epoch boundary, every 1,440 blocks). It governs votes about a voter period later. Taking the votes back works the same way: choose **While the app is open**.

The app needs its built-in node for this, as staking does. If a record naming one of your stakes appears that this wallet didn't send, the app raises a security notice. Someone else would need that stake's voting key to make one, and unstaking is the sure way out.

## Running one (operators)

1. Make an encrypted key file: `kstd-keytool new-node-key --network testnet --out node.key`. It asks for a password twice (at least 8 characters), or takes it from `KSTD_SERVICE_KEY_PASSWORD`, and prints the node key. (A plain file from `kstd-keytool new-key` still works on the testnet; see "The key file" below.)
2. Stake under its key (at least 100 KSTD): `kstd-keytool stake --voter <node key> ...`.
3. Run `kstd-node --network testnet --relay --service-node node.key`. It asks for the password at start, or takes it from `KSTD_SERVICE_KEY_PASSWORD`. Never run one key file on two machines: both would sign.
4. Register it with a record carried in a transaction. `--reward-address` must be an address of a wallet, never the node key's own address (the one `new-node-key` or `new-key` printed): such a record is refused, because commission paid there could be spent by whoever has the helper's key file. The check sees only that one address: don't name any other address the node key can spend alone either (a 1-of-n multisig with it, say).
   ```
   kstd-keytool node-record --network testnet --action register --node-key node.key \
     --key payer.secret --coins coins.json --height <getblockcount> \
     --commission 5 --reward-address <tkstd1...> --name "My helper"
   kstd-cli --network testnet sendrawtransaction <hex>
   ```
   If the node key and the paying key are on different machines, use two steps. Where the node key is, add `--anchor <txid:vout>` (a coin of the payer's) and leave out `--key` and `--coins`: it prints the signed record. Where the payer's key is, give that as `--signed-record <hex>` and leave out `--node-key`.
5. Check it with `kstd-cli --network testnet getservicenodes`. It is "new" until the next epoch boundary, then active.

Update and retire use `--action update` or `retire`, with `--seq` set one past the node's last record.

### The key file

The node key file is the helper's whole identity: whoever has it can sign the votes of every stake handed to it and the node's records (never a payment). Keep it encrypted (ADR 0109 #75):

- **Encrypted file** (`new-node-key`, or `encrypt-node-key` for an existing plain file): Argon2id and XChaCha20-Poly1305, as the wallet's own files, bound to its network, so a testnet file can't be used on mainnet. **Mainnet takes only this kind**, and starts no helper at all until delegation opens there (its `delegation_height` is set before mainnet; until then `kstd-node --service-node` stops with "helper nodes can't run on mainnet until delegation opens"; ADR 0105). Making the key file ahead of time works.
- **The password at start:** `kstd-node` reads it from the environment variable `KSTD_SERVICE_KEY_PASSWORD`, then removes it from its own environment; with no such variable it asks at the terminal, with echo off. On a server started by systemd, give it from a root-only `EnvironmentFile=` (mode 600, owned by root), not with `Environment=` in the unit file (`systemctl show` prints that), the shell history or a command line; run the node as its own user. Removing the variable doesn't wipe it: on Linux the process's starting environment stays readable in `/proc/<pid>/environ` by the same user and root while the node runs, so anyone who can read that can also read the key file's password. (`kstd-node` has no password-file or systemd-credential option yet.) With neither, the node stops with "the node key file is encrypted" instead of starting. `kstd-keytool node-record` takes the password the same way.
- **Plain file** (`new-key`, 64 hex digits): **test networks only**, a documented exception, since an always-on server can't type a password at each restart. Mainnet refuses it.
- **Moving to an encrypted file:** `kstd-keytool encrypt-node-key --network testnet --plain node.secret --out node.key` writes a new file with the same key and leaves `node.secret` as it is. Restart the helper with `--service-node node.key`, check that it signs, then delete `node.secret` and any copies of it yourself: the tool never deletes it.

## Known limits on the testnet

- **A plain node key file is still accepted on the testnet** (see "The key file" above). Mainnet takes only an encrypted one (ADR 0109 #75), and only once delegation opens there (ADR 0105).
- Light wallets can't delegate yet: like staking, it needs the built-in node.
- The figures shown are this epoch's. A helper's uptime as it reports it isn't shown, because it can't be checked.
