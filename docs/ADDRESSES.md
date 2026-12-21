# Dev fund and liquidity pool addresses

Every block's coinbase must pay **0.5%** of (PoW reward + fees) to the dev fund and **0.5%** to the liquidity pool, at exactly these addresses. A block that does not is invalid (`docs/spec/consensus.md` §7).

Each address is a **2-of-3 multisig**: any two of the three listed keys must sign to spend. An address is the Bech32m encoding of the lock hash, and the lock hash is `Tagged("KSTD/lock/v0", threshold || sorted pubkeys)`, so anyone can recompute every address below from the public keys.

The values here are hard-coded in `crates/consensus/src/params.rs`. Changing them is a consensus change.

> **Status: launch keys.** The mainnet keys below were made offline at the launch key ceremony on 2026-12-20 (`kstd-keytool fund-keys --network mainnet --threshold 2 --keys 3`, on an offline laptop booted from a live USB) and checked with `verify-ceremony` (OUT stick fingerprint `011076789ccc1265`, confirmed by the owner). They replace the development keys this file listed before.

## Mainnet (`kstd`)

### Dev fund — 2-of-3

| | |
|---|---|
| Address | `kstd1qp0889yjdqj7tvd0sk4a0wnndwzcz54vu33uxrpq3as64z0w4c0l7gpa5f4` |
| Lock hash | `5e7394926825e5b1af85abd7ba736b858152ace463c30c208f61aa89eeae1fff` |
| Pubkey 0 | `0268299ef9ba6b986131d854a2b2552bdfd6c4ded2ab7f0d4095bdd7640bfb073c` |
| Pubkey 1 | `02a8e6e9cdd835a4ff772c149d0f3f6f83040ca1e86009a2d6f5500a027a163593` |
| Pubkey 2 | `038237ea1ff37abb619ac5e787fb2b978a8ead9e8366fed68f24e21bfa3759eb21` |

### Liquidity pool — 2-of-3

| | |
|---|---|
| Address | `kstd1qr38a5036egryl9s84c75vrshztnvgnjpghyqzpf4z6afmkhm8jrc7fz8ac` |
| Lock hash | `e27ed1f1d650327cb03d71ea3070b8973622720a2e400829a8b5d4eed7d9e43c` |
| Pubkey 0 | `02a71e8eb7954b1ee00e2bc3234c5f86c16513a317258e86ac4fb0be8107eedd6a` |
| Pubkey 1 | `02cf95c319f7fd93bc183698bb624315c3a5ded6003b8cab9ae0db8f06ce01bb53` |
| Pubkey 2 | `033b11fce79217db35f814cc1d5e7e051b94329133bb1437fc9b09ada1d94e80ba` |

## Testnet (`tkstd`)

### Dev fund — 2-of-3

| | |
|---|---|
| Address | `tkstd1qz7scpzpm7jmsnzyn59lv6raprhlnxjln305d730xlyx9krl8q79y0z33ke` |
| Lock hash | `bd0c0441dfa5b84c449d0bf6687d08eff99a5f9c5f46fa2f37c862d87f383c52` |
| Pubkey 0 | `02c03d37ed08923621e86916fb2286817292a768b9fc7121b6dadc859797808388` |
| Pubkey 1 | `03249f1b0d49115ca2189ada8cb0d557d74a00d18578c7e5c53c0a2ca6137d7a12` |
| Pubkey 2 | `037ab76fc8f221254709bf71409c1fdf5dcd819fb378c28e064e289a0724327f61` |

### Liquidity pool — 2-of-3

| | |
|---|---|
| Address | `tkstd1qq832s6v65tj2ms8k4hv2tskfgkt34userlf052dsqqdn5xk5ghtwnr65j8` |
| Lock hash | `0f15434cd517256e07b56ec52e164a2cb8d790c8fe97d14d8000d9d0d6a22eb7` |
| Pubkey 0 | `0208a311ed5a8e6ce42856e1ea8eeab1b29806249849009b43650fb74207732132` |
| Pubkey 1 | `0271096f4fe482833fc2a76de07395089ccb47d2269b3c422b6653585f59e7181b` |
| Pubkey 2 | `02a573ab647a42dafbcbcd014e634fabcd927a9934a4ce24140e341709c910ea4d` |

## Regtest (`rkstd`)

Regtest coins are worthless, so these keys are **public on purpose**: anyone can derive them and test spending fund outputs. Secret key `i` (1 to 3) is `SHA256("keystead regtest <fund> key <i>")` with `<fund>` being `dev-fund` or `liquidity-pool`. A test (`regtest_dev_fund_is_the_documented_two_of_three_multisig`) proves these keys produce the addresses below and can spend with two signatures.

### Dev fund — 2-of-3

| | |
|---|---|
| Address | `rkstd1qzyu87tmh67uht2muvvak655ztehn5whqc2dfqf27ymdph2qrv77srt4m84` |
| Lock hash | `89c3f97bbebdcbad5be319db6a9412f379d1d70614d4812af136d0dd401b3de8` |
| Pubkey 0 | `024169755e0d273fe82cfea86d8f6435d8e158773d0b026b49c44fedf568e117d3` |
| Pubkey 1 | `036ee76073fbfeb55db8f9ebfbb37bf20d5223b839d560013a8509ce4f41ee96ed` |
| Pubkey 2 | `0385e59be6daf121c599e9e83752d78625f52e07666ef15fbc57d5f0d0287af75b` |

### Liquidity pool — 2-of-3

| | |
|---|---|
| Address | `rkstd1qrguedwx22kl6973qc06efns63t65z7uthc20vc6gwms3xgga2xy5z9f09x` |
| Lock hash | `d1ccb5c652adfd17d1061faca670d457aa0bdc5df0a7b31a43b7089908ea8c4a` |
| Pubkey 0 | `02009d06f8f51af71ff362f6c08a1236ff675e8c6d26f2321fae97489a76a8680f` |
| Pubkey 1 | `0286d799321f979a2702be733e2c2c40863d0ddf74bef4426e22afadc64a2eac09` |
| Pubkey 2 | `034262d8344a4b04ac6a2ff54349772d72d4c97c4b1d79bd575ebedd096b506418` |

## Where the secret keys are

| Network | Location |
|---|---|
| Mainnet | Three storage sticks, KS-A, KS-B and KS-C, kept in three separate places: each holds one dev-fund key and one LP-fund key, gpg-encrypted (AES-256) under that stick's own passphrase, kept apart from it. Any two sticks rebuild each fund; one alone can't spend. Never on a networked computer, **not in the repo** |
| Testnet | `<keys folder>\testnet\` — six `.secret` files, plain hex, **not in the repo** |
| Regtest | Derived from the public formula above; no files |

The secret files were written by `kstd-keytool fund-keys` straight from the operating system's random number generator. They were never printed to a terminal or a log. Mainnet's were made in RAM on the offline laptop and written only to the three sticks, each encrypted and decrypted back to check it, before the laptop was powered off. Testnet's are the only copies and are not backed up.

## Before mainnet launch

Done at the launch key ceremony (2026-12-20): the mainnet keys were made on an offline machine (1), each key is on a different stick for a different place (2), and each is encrypted at rest (4). Still open:

- **Who holds them** (Open Decisions #3 and #7): the 2-of-3 threshold is set; the key holders are still undecided.
- **The development keys** that this file listed before, in `<keys folder>\mainnet\`, are no longer used anywhere: delete them (the owner, by hand).
