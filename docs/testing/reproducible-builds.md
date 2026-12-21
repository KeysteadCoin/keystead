# Reproducible release builds

ADR 0102 #2 (before the public testnet), and a mainnet launch gate. The script is `tools/release/build-reproducible.sh`; the toolchain is pinned in `rust-toolchain.toml` (1.99.0).

## Build a release yourself

Anyone can rebuild a release from the public repository and check that the binaries we publish come from that source, byte for byte. Releases are built with `tools/release/build-reproducible.sh` (Windows) and `tools/release/build-linux.sh` (Linux).

**Windows** (x64, Git Bash). You need:
- Git for Windows;
- Visual Studio Build Tools with the C++ workload: MSVC 14.51, Windows SDK 10.0.26100, and its bundled CMake;
- LLVM, for `libclang`;
- Strawberry Perl: the wallet's OpenSSL is configured with a native Perl, and Git's own Perl fails;
- Rust through `rustup`. `rust-toolchain.toml` pins the version (1.99.0), and `rustup` installs it;
- for the wallet: Node 24.19.0 and pnpm 12.11.2. The script refuses other versions.

```
git clone -c core.autocrlf=false <public repository URL> keystead
cd keystead
git checkout <release tag or commit>
export LIBCLANG_PATH="<LLVM>\bin"
export CMAKE="<Build Tools>\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"
export OPENSSL_SRC_PERL="<Strawberry Perl>\perl\bin\perl.exe"
bash tools/release/build-reproducible.sh --wallet --out ../out
```

- **Clone with `core.autocrlf=false`.** A checkout with Windows line endings changes the bytes of files compiled into the binaries.
- **Keep the folder name `keystead`.** The script maps the folder above it as drive `K:` and builds as `K:\keystead`, so the paths compiled into the binaries are the same on every machine. Set `KEYSTEAD_REPRO_DRIVE` if `K:` is taken.
- `SOURCE_DATE_EPOCH` comes from the commit's own time, which is why the checkout must be clean.
- The script prints `SHA256SUMS` for `kstd-node`, `kstd-cli`, `kstd-miner`, `kstd-keytool` and the wallet's executable. Compare them with the hashes of the release's files (on the download page): the command-line tools must match exactly. Each released file has its own signature, and `SHA256SUMS` is signed too (`SHA256SUMS.sig` and `SHA256SUMS.minisig`, from the release key): verify the sums file's signature first, then check files against it.
- **The installers:** the executable inside the installer differs from the one you built in exactly 3 bytes, Tauri's bundle-type marker (`cmp -l` shows them). Every other byte must match.

**Linux** (x86_64), in an Ubuntu 22.04 root made by `tools/release/linux-buildroot.sh` (WSL works):

```
sudo tools/release/build-linux.sh <release commit>
```

It builds from a `git archive` of that commit and writes the files and their `SHA256SUMS` to `/srv/out/<commit>`. The wallet inside the `.deb` is the built file plus the same 3 marker bytes.

The rest of this page records how the releases so far were built and checked.

## How to build a release

From a `git archive` of the release commit (or a clean checkout made with `core.autocrlf=false`, see below), in Git Bash on Windows. **From commit `a4ecbcc` on (the wallet's SQLCipher), the source folder must be named `keystead`**: on Windows the script maps the folder above it as drive `K:` (`subst`) and builds as `K:\keystead` into `K:\target-keystead` with its own Cargo home `K:\cargo` (fetched fresh, `cargo fetch --locked`), then removes the mapping. `KEYSTEAD_REPRO_DRIVE` picks another free letter. See 2026-11-28 below for why.

```
mkdir -p <empty folder>/keystead
git -c core.autocrlf=false archive <commit> | tar -x -C <empty folder>/keystead
cd <empty folder>/keystead
export SOURCE_DATE_EPOCH=$(git -C <the repo> log -1 --format=%ct <commit>)   # only outside a checkout
export LIBCLANG_PATH=... CMAKE=...                                         # as in .cargo/config.toml
bash tools/release/build-reproducible.sh [--wallet] --out <folder>
```

It prints `SHA256SUMS` for `kstd-node`, `kstd-cli`, `kstd-miner` (and with `--wallet`, the wallet's executable).

### Checking 0.1.1 on a second machine

0.1.1 is `9694ac8`'s source built with the **fixed** build script from `e0a0670`: the script in `9694ac8` itself predates the fix. You need Windows with MSVC Build Tools 14.51 (Windows SDK 10.0.26100), Node 24.19.0, pnpm 12.11.2 and Rust 1.99.0. Record your versions next to your hashes.

```
git -c core.autocrlf=false archive 9694ac8 | tar -x -C <empty folder>
git show e0a0670:tools/release/build-reproducible.sh > <that folder>/tools/release/build-reproducible.sh
cd <that folder>
export SOURCE_DATE_EPOCH=1794151127
export LIBCLANG_PATH=... CMAKE=...
bash tools/release/build-reproducible.sh --wallet --out <folder>
```

The four hashes must equal the 2026-11-08 table below. The script refuses to finish if any binary still holds this machine's paths.

## Checked on 2026-11-04 (one machine)

Two builds of commit `1c6ce02`, from two extracted copies in different folders (`target/repro/a/keystead` and `target/repro/b/k2`) with separate target folders, on this PC (Windows 10, MSVC Build Tools 18, Rust 1.99.0 from `rustup`), gave **identical bytes**:

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `52cf65b5501379b80b0cf072130fc60db6d442cebf1e9398a932f03e25bc69e8` |
| `kstd-cli.exe` | `74c7cf92e9d2575302c2b537c1cfacb3d403da1d414c1f8dfd8b181dcacae9f8` |
| `kstd-miner.exe` | `52293d5bc6d1a21b86a9c4b2af28abd32a19a79e6e32b69de236621686684127` |

Neither build's folder, the user's name nor the Cargo or rustup folders appear anywhere in the binaries (searched). Each build took 12 minutes with 2 jobs.

## Checked on 2026-11-07 (one machine, with the wallet)

The same check with `--wallet`, on commit `a4acf6d` (which pins Node 24.19.0 in `apps/wallet/.node-version` and pnpm 12.11.2 in `package.json`'s `packageManager`; the script refuses other versions). Two `git archive` copies in `<work folder>\a\keystead` and `<work folder>\b\k2`, separate target folders, built one after the other (29 and 41 minutes with 2 jobs), gave **identical bytes** for all four:

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `50d3cde3b1c21927f3adf2e3df385eff32106c86a206828954fed942bc932c08` |
| `kstd-cli.exe` | `c8692338f8eb12a0cf4deffad1106c35e8bf8783d770deea29d3352c4a403572` |
| `kstd-miner.exe` | `cea3fc608956ac854e75c87746500ff56d341e378556d4183a97cc22f5df2528` |
| `keystead-wallet.exe` | `2d6a206d937d0d5943ad775e68f0a7e298118453e4d8bd69f062b5354373d226` |

Searched again: no build folder, user name, `node_modules` or unmapped Cargo path in any of them. (The node, cli and miner contain `AppData\Roaming` as text: the node's default data folder, not a build path.) *Correction, 2026-11-08: that search was ASCII only; see below.*

## Checked on 2026-11-08: release 0.1.1 (`9694ac8`). Not reproducible yet

The same check on the 0.1.1 commit, `SOURCE_DATE_EPOCH` 1794151127. Two `git archive` copies, `<work folder>\v011\a\keystead` and `<work folder>\v011\b\k2`, with separate target folders, were built one after the other with `--wallet` (30 and 29 minutes). The two came out **byte-identical** to each other:

| Binary | SHA-256 (builds a and b) | The release build in `rel-0.1.1\keystead` |
|---|---|---|
| `kstd-node.exe` | `9138f2006288443d8398c133e1eb50ec30d939eb712f6aeade4a54a283a00ba9` | `3af6ff7ecc9ca8bed88500fc92f9dbf5776a812ee274dac4c5dd96ad98e44031`, **differs** |
| `kstd-cli.exe` | `4223c863acd5938973601d8f93d3630f1d461639a62c063fde82eb9907d6bc15` | `5df0434ce14c8074045bf30650d724a1c15830852720f94208186a6ed5a6c05e`, **differs** |
| `kstd-miner.exe` | `36401541f4221f4ccf902ebc295502d1fbe3a80eb319fe0069e1551773cd9c79` | the same |
| `keystead-wallet.exe` | `820d4521620ead528bf3033ea40b930ea9eb649badc0879b11cf11f40ccc8fea` | `da9e0a9ff1e705da62db29b41a66d55dcc11c9598dc6fbdda3fa3a36f6000ac9`, **differs** |

But the release build of the **same commit**, made the same morning in a third folder with the same script, differs for the node, the cli and the wallet. Two problems:

1. **C code differs between folders.** The binaries differ in about 200 bytes of one zstd function (`zstd_v04`, zstd's legacy decoder, linked through RocksDB; not in the miner, which has no RocksDB), plus the PE timestamp that `/Brepro` derives from the content. The compiler emitted `movl %ecx,%eax` in one build and `movq %rcx,%rax` in the other. The C flags are the same in both builds apart from the folder in `/pathmap`, and MSVC **ignores** `/pathmap` (warning D9007: it needs `/experimental:deterministic`). Compiling `zstd_v04.c` alone in two folders gave the same machine code either way, so the exact trigger isn't pinned down. With `/experimental:deterministic` added, the whole object files were identical across folders, against different ones without it.
2. **The user's name is in every binary.** The same ignored `/pathmap` leaves RandomX's C++ `assert` paths in UTF-16, for example `C:\Users\<user>\.cargo\registry\src\…\randomx-rs-1.6.0\RandomX\src\randomx.cpp`, in all four binaries. So builds match only under the same Windows user and Cargo folder. The 2026-11-07 search was ASCII only and missed it.

So **0.1.1's binaries as first built can't be called reproducible**, and that release build's hashes aren't the ones to publish (fixed below). The fix: add `/experimental:deterministic` next to `/pathmap` in `tools/release/build-reproducible.sh`, and map `CARGO_HOME` for C code too. Then build in three folders of different path lengths, one of them under another Windows user, compare, and only then rebuild the release. The fix changes every hash.

### Fixed and checked again, 2026-11-08: reproducible

`tools/release/build-reproducible.sh` now:
- passes `/experimental:deterministic` with `/pathmap` (`2106fae`), so MSVC applies the mapping;
- puts the build folder beside the source (`target-<source folder>`), with its own Rust path mapping (`e0a0670`), because MSVC maps the path of the debug file it writes too, and CMake's test compile failed (C1090) with the build folder under a mapped path;
- **fails the build** if a binary contains the source folder, the build folder, `CARGO_HOME`, `RUSTUP_HOME` or the user profile path, in ASCII or UTF-16, either slash style, any case.

0.1.1's source (`9694ac8`, with the fixed script), `SOURCE_DATE_EPOCH` 1794151127, built three times one after the other, with `--wallet`, from `git archive` copies whose paths are of different lengths:
1. `<work folder>\v011d\a\keystead`
2. `<work folder>\v011d\a-much-longer-folder-name\second`
3. `<another folder>\c`, with its own `CARGO_HOME` (`<another folder>\cargo-alt`, fetched fresh), standing in for another Windows user

All three are **byte-identical**:

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `bda38e76e22214e9ffb7edd810873a9d87c94fe5bc115d062742b92fdb83e8c9` |
| `kstd-cli.exe` | `4df7dd18fccd5ae9785041c3ee0277a442d5348f1d71703e1560753e1ac6d9b7` |
| `kstd-miner.exe` | `52bc9a9c7db8a805c2c66be1e608788b865e3bc5a75fdd1bad838d1051cca475` |
| `keystead-wallet.exe` | `14074d1e54f09826d3a894bb0c4cdf0547f571baee6880781b58690d785a948e` |

The leak check passed in each build. A separate scan found no user name, no build folder, no `C:\Users` and no `node_modules`, in ASCII or UTF-16. Not yet tried: a real second Windows account, and another PC. The installer made earlier in `rel-0.1.1` predates the fix: these are the hashes the rebuilt 0.1.1 must have.

**0.1.1 rebuilt with the fixed script** (`<work folder>\rel-0.1.1b`, 2026-11-08), for the private protocol-29 testnet restart: the same four hashes. The wallet executable inside the installers is byte-identical to `keystead-wallet.exe` above. The installers themselves aren't reproducible; their hashes, before signing:

| File | SHA-256 |
|---|---|
| `Keystead_0.1.1_x64-setup.exe` | `fa4bfb585f365a57589eb3a45819dd3797e7fd2ee32a67841c40d2027bd6f68a` |
| `Keystead_0.1.1_x64_en-US.msi` | `89f79d3f821d43fdf95f6a6248bc5f87a1b07ad0b6d983fe41b6c75f3aafb176` |

## Release 0.1.2 (`3bc80f5`), built 2026-11-12

Release commit `3bc80f55e89c1e27c4ba43167400e630a6d9dc64`, `SOURCE_DATE_EPOCH` 1794450402, Rust 1.99.0, `x86_64-pc-windows-msvc`, Node 24.19.0, pnpm 12.11.2. Built with `tools/release/build-reproducible.sh --wallet` from a `git archive` copy at `<work folder>\rel-0.1.2\keystead` (on another drive than earlier releases; they showed the source path doesn't change the bytes). The leak check passed. One build so far: a second build, or a second machine, hasn't compared these hashes yet.

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `c7aa0bbf9e45a5e82110d1d91eab58811939d8aac7ade30c9cb69442fed6776b` |
| `kstd-cli.exe` | `0509b1b63600a7d7dc8442003dfbc2e15f50357c075a395556a5f58eff289d62` |
| `kstd-miner.exe` | `966ba5830cc9b1dbde6a4fbb0a39b955ba16112d6431acbed3771505b86e5075` |
| `keystead-wallet.exe` | `62a54a546394ff7c9e80aa8931ecf36a75d0f8943cec387bd2e34b11802dcecc` |

The installers came from `pnpm tauri build` in the same tree, with the same flags. Tauri rebuilt the wallet executable and got the same bytes. *Correction (2026-11-13):* the executable inside the installers is that file with Tauri's bundle-type marker filled in, 3 bytes (`__TAURI_BUNDLE_TYPE_VAR_UNK` becomes `..._NSS` in the NSIS installer), so the installed `keystead-wallet.exe` hashes `aee80cbe830f6f7a63896c3b9c938e24d5c9c17c086da57dd9ed6495adf7e7a2`, not the hash above. To check an installed exe, put `UNK` back at the marker and compare. The installers themselves aren't reproducible. Their hashes, before signing:

| File | SHA-256 |
|---|---|
| `Keystead_0.1.2_x64-setup.exe` | `50747822c48c13a29aa2e68086ed67d4f64ac61b25b855db77121e82a3bb5e6a` |
| `Keystead_0.1.2_x64_en-US.msi` | `43e5fdcd1d98c9562f866cc06db390ad2962d6ea20f249593e1ce703957a1adf` |

## Release 0.1.3 (`f32c1cc`), built 2026-11-13

Release commit `f32c1cc90145fb3059e6edf7b0aeeb19382527ea`, `SOURCE_DATE_EPOCH` 1794582089, the same toolchain, script and folder layout as 0.1.2 (`<work folder>\rel-0.1.3`). Built twice with the script; both builds gave these four hashes. The leak check passed.

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `3df1617dbf3637629352042312307c70a1654b6c449fcee8ef3c61064d394655` |
| `kstd-cli.exe` | `565ff209187a9709e826118103a453d161e28cca5b87342c635eaf771b03ce83` |
| `kstd-miner.exe` | `8cf52bbcbdbfa1d3137c55e4309374e54cff294c4b73b59cb8459f644ccc6ff7` |
| `keystead-wallet.exe` | `2968e5d31c77553642255b3aa54d36cba0d3a7b039bc49dff1d7de094e507e3d` |

**`pnpm tauri build` didn't reproduce it this time.** Its own full rebuild (it rebuilds every crate: its environment differs from the script's) compiled zstd's legacy decoder, `zstd_v04.c` (from `zstd-sys`, through RocksDB), into different machine code: 209 bytes of `.text` near `ZBUFFv04_freeDCtx`, plus the PE and debug-directory hashes that `/Brepro` derives from the content. Rust code was unaffected. The cause isn't found yet; the script's own environment gave the same object twice. So the installers were made with `pnpm tauri bundle` from the script's executable, which packages without compiling. The executable inside them is `2968e5d3…` with the 3-byte marker filled in (`a418db4b2016d777b6e5002619cd4247f557beeeb9155b415693174ac3c38136` in the NSIS installer). **For later releases: build with the script, then `pnpm tauri bundle`, never `pnpm tauri build`.** Installer hashes, before signing:

| File | SHA-256 |
|---|---|
| `Keystead_0.1.3_x64-setup.exe` | `ba0a4e621ee57b5d005ee36008d3ab46f893855b8783858da29a45555df267f0` |
| `Keystead_0.1.3_x64_en-US.msi` | `59778139d7fc7e49b228f22753b22f535ebdc9a3c2d844edff3eae6d45b8bd09` |

## Release 0.1.4 (`c656763`), built 2026-11-19
Release commit `c656763b7d161454ae8790dadda4ddeee9211fdf`, `SOURCE_DATE_EPOCH` 1795050294, the same toolchain, script and layout as 0.1.3 (`<work folder>\rel-0.1.4`). One build with the script; the leak check passed. Installers by `pnpm tauri bundle`.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `9bdcf52e2005cbf0f7766737975768a2e2e4d24ab1450009bc0723c1ddaa2c6d` |
| `kstd-cli.exe` | `565ff209187a9709e826118103a453d161e28cca5b87342c635eaf771b03ce83` (the same as 0.1.3's: nothing it builds changed) |
| `kstd-miner.exe` | `76fd36eeda524c284f191bc580847225d0ab6e1e6f21850a7095c57fa3847561` |
| `keystead-wallet.exe` | `b8e4b06ae15a121a0dff68f1e78cb787a3c69bf6fddfee5409ea6eae90c01a81` |
The executable inside the NSIS installer differs from it in exactly the 3 marker bytes (`UNK` -> `NSS`, `cmp -l`): `581405e1df817cd801962eb5af498bd8d72fc8352bb578b2ca44966c6aeed0a0`. Installer hashes, before signing:
| File | SHA-256 |
|---|---|
| `Keystead_0.1.4_x64-setup.exe` | `16606aa1cfc236629b25ad92712295c62aa61ad5c29a83b046787a7bac4e04b1` |
| `Keystead_0.1.4_x64_en-US.msi` | `12333505daa7386623d71e0f9d7656e8149c677421728151c4900f8df6ace179` |

## Release 0.1.5 (`167c6f1`), built 2026-11-20
Release commit `167c6f1c1bf56969b4a7c6533f564d1a0a13d62e`, `SOURCE_DATE_EPOCH` 1795140316, the same toolchain, script and layout as 0.1.4 (`<work folder>\rel-0.1.5`). The first run was stopped by low memory; the second, with `CARGO_BUILD_JOBS=6` (which doesn't change the output), finished and the leak check passed. Installers by `pnpm tauri bundle`.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `9366c1ef79a63ac40470475b5a611bec4725bbdbb555de8c6546ade97f7403b9` |
| `kstd-cli.exe` | `eb592cb65e979a090d52d854bb51875ad2b5690325960e855eb4a8f634f2f72b` |
| `kstd-miner.exe` | `4ecad0036ace224cb7cee08068cd2b813c94f3268a64dfa96e8306bdc35cc775` |
| `keystead-wallet.exe` | `3e0ee1c0a63ec50b63092a4349d54332981f410bd4e25c9df34a67859d7d597f` |
The executable inside the NSIS installer differs from it in exactly the 3 marker bytes (`UNK` -> `NSS`, `cmp -l`): `d3f17ccd867ab73383d71a27f9c8fda2616ebdc705f4863ac6c4e40d6b004e54`. Installer hashes, before signing (signing doesn't change the file: the signature is a separate `.sig`):
| File | SHA-256 |
|---|---|
| `Keystead_0.1.5_x64-setup.exe` | `5b39b14badf9c079f30e4b6c4595f5e99c971ff1ded82c828969e6a43c5ca81f` (the same as the published download) |
| `Keystead_0.1.5_x64_en-US.msi` | `5f36ce56b7a0fac0a9d8871036180fbdfcf01494fbbbd8c85df0504e0a914ed5` |

## Command-line tools (`187a9e2`), built 2026-11-22
The four command-line tools rebuilt from commit `187a9e2` (after 0.1.5; adds `kstd-keytool`, its `stake` subcommand and regtest helper nodes voting alone), `SOURCE_DATE_EPOCH` 1795304649, the same toolchain and script without `--wallet` (`<work folder>\tools-187a9e2`); the keytool is built in a `cargo build` of its own. Leak check passed. These replace 0.1.5's tools on the download page; the wallet stays 0.1.5. `kstd-miner.exe` came out byte for byte the 0.1.5 one (its code didn't change), a cross-check of reproducibility across two commits.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `08396101fb6c1953a40bad32ff3183b87fff2133ea835e0c6575dd182c7a0b16` |
| `kstd-cli.exe` | `5f3b69906d60621fc07ed511767ea4e69439c1df77d299ca5459b99d1a587022` |
| `kstd-miner.exe` | `4ecad0036ace224cb7cee08068cd2b813c94f3268a64dfa96e8306bdc35cc775` (the same as 0.1.5's) |
| `kstd-keytool.exe` | `60c0bd1905fe833b3fd0eefadd3b530780d6445dbd5a37607227c5657764fa7e` |

## Command-line tools (`8a684da`), built 2026-11-22
Rebuilt from `8a684da` (headless finality signing: `kstd-node --finality-seed`, `kstd-keytool new-finality-seed`), `SOURCE_DATE_EPOCH` 1795307659, the same script with `JOBS=3` (the first run, with 6, was stopped for low memory; the job count doesn't change the output), `<work folder>\tools-8a684da`. Leak check passed. The download page's walk-through, run with exactly these binaries, reached a final checkpoint (150, at height 165). They replace `187a9e2`'s on the download page; `kstd-miner.exe` is again byte for byte the 0.1.5 one.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `a85f205a73b77482cede25c14093e3cfb5010b4616dfb50789c97b9bac0af420` |
| `kstd-cli.exe` | `7b3786180407c18aff0deff152400207dea15e00dc26618a4ba5f8a032dbdff9` |
| `kstd-miner.exe` | `4ecad0036ace224cb7cee08068cd2b813c94f3268a64dfa96e8306bdc35cc775` (the same as 0.1.5's) |
| `kstd-keytool.exe` | `53949d51a76c1f7bb54f6a8375dcdfaaccc367ffff67c1ff43e20ac26622226b` |

## Release 0.1.7 (`dd9271a`), built 2026-11-25
Release commit `dd9271a1dbaf1f6c4771976233846022497b1970`, `SOURCE_DATE_EPOCH` 1795631295, Rust 1.99.0, Node 24.19.0, pnpm 12.11.2, the same script as 0.1.5. The first with Linux builds. A first build at `506363f` was replaced before signing (it lacked `crash.log` and the Swap/Trade change): **build `dd9271a`**, not `506363f`, to reproduce the published wallet. The eight command-line tools came out byte for byte the same from both commits (their code didn't change between them); the wallets differ.

**Windows** (`x86_64-pc-windows-msvc`), from a `git archive` copy at `<work folder>\rel-0.1.7-r2\keystead` with `JOBS=3`, then `pnpm tauri bundle`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `8ceea84c3c561f3063ace95db874c52c7cd4eccfbe1e31488152f1c68a0be7fa` |
| `kstd-cli.exe` | `0d91f0b99218c01edeed893cdc21b70e304192e8ec2fe51e00cf2e9b0e83a851` |
| `kstd-miner.exe` | `e88d2addb8f296239f03cf904b37cc2e0bc16ac5133aa4e9d22615bbbe055685` |
| `kstd-keytool.exe` | `35cd678c8724c2e7622103fa494cb04a43d543fa2f30f302e778e04ae8be92ea` |
| `keystead-wallet.exe` | `c00952a3b7c664e2e65482eb1223ed6a70a8aac51ead29c8e504e712923ab919` |
The executable inside the NSIS installer differs from it in exactly the 3 marker bytes (`cmp -l`): `b2c66106a8fa61a90906892006eb8a79951eea004785c1ba98650f4f1211357f`. Installers, before signing:
| File | SHA-256 |
|---|---|
| `Keystead_0.1.7_x64-setup.exe` | `9fcf80e9c7d6ef389020cb9c85aab436847a111fcc9b33b41db1e70dbc73699f` (the same as the published download) |
| `Keystead_0.1.7_x64_en-US.msi` | `68811897a9539f9a33d232f396c2395aef5d92fdda817b4959a8b5d6bf650bea` |

**Linux** (`x86_64-unknown-linux-gnu`), `tools/release/build-linux.sh dd9271a` in the Ubuntu 22.04 root (WSL), `JOBS=3`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node` | `758cb767588f71530411a2ff9fd1deaf38310539bf8cfcdd2d18c4032a8ce9bf` |
| `kstd-cli` | `dcac794be1d20341256ac39c178d6d5c6eb2b33b6e49171b25550fd3886e21f9` |
| `kstd-miner` | `69ca8eb0e266e12c0a9f876dc529d3115dfcf6509ccfb6c7de03bf55c232bed8` |
| `kstd-keytool` | `000fd446a98bde6abaa4fc401cc4ba6fd4d7ab2c8c12f568fd329a0f5ecf7aec` |
| `keystead-wallet` | `ded91e7f30f1588ba2649c7ecdff4cf75405681a7468041abab47a589660fb56` |
The wallet inside the `.deb` (`usr/bin/keystead-wallet`) is that file plus the 3 marker bytes: `61d539b16191503fb28a7a681fcc7bed38a2c293f2700e7149887c1f6bf5400d`. Packages:
| File | SHA-256 |
|---|---|
| `Keystead_0.1.7_amd64.deb` | `818acf203d8f9695ddc061547c89affbc899df11f310a3c798f20e7f9b256190` (the same as the published download) |
| `Keystead_0.1.7_amd64.AppImage` | `e21ba890aff062cb15e5a1a9edd39f55bcd6550b5ebb3b40ec3712951014b8df` (not published: over the update site's 25 MiB a file) |

## Release 0.1.8 (`7cda95f`), built 2026-11-26
Release commit `7cda95fadad03bf06b921757057cc55cf941b5c4`, `SOURCE_DATE_EPOCH` 1795723974, Rust 1.99.0, Node 24.19.0, pnpm 12.11.2, the same scripts as 0.1.7. Self-custody swaps and helper nodes.

**Windows** (`x86_64-pc-windows-msvc`), from a `git archive` copy at `<work folder>\rel-0.1.8\keystead` with `JOBS=3`, then `pnpm tauri bundle`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `ee3b7a243e75d59f94662a94d09ad6e55f9da8d94e9d838cffc1e2b9a54f2f39` |
| `kstd-cli.exe` | `4acaa6bc019c64f1e1bc8dfbc9ea50a8225144d16aa849d32afbf7134d1e0ef4` |
| `kstd-miner.exe` | `7fdb75a558852cc014c2bd156770fc32ef75570a443df1e5be634e0ae36595d8` |
| `kstd-keytool.exe` | `3fa965e241ab98c652e3d93405010052b26fd0570e1af8b5023fadba4bb18774` |
| `keystead-wallet.exe` | `7d2bf957fd2c735297972f309246c7685a98a9760e590b16a292d664d3cdb99f` |
The executable inside the NSIS installer differs from it in exactly the 3 marker bytes (`cmp -l`): `5b596dc491d758275de08f947a0ed385df167491c571eeeccba4f4083b9c9a83`. Installers, before signing:
| File | SHA-256 |
|---|---|
| `Keystead_0.1.8_x64-setup.exe` | `4fe2f3a2c08fd5ec4865c28cd7fa1bba692b612aa2b7fc729aee36d50a88a0e9` |
| `Keystead_0.1.8_x64_en-US.msi` | `882707115df02bd57db86ac31eee1e4d073f3615cdb6bdc01d396d85e6904c83` |

**Linux** (`x86_64-unknown-linux-gnu`), `tools/release/build-linux.sh 7cda95f` in the Ubuntu 22.04 root (WSL), `JOBS=3`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node` | `1884e5be85e1822ee0c8481a9771dc9123f92d081d89b9977029bb2a385b0ea7` |
| `kstd-cli` | `891f01215ad65d0a0ab340dd96b20594d10f15d522fadb4999c41130a1897fed` |
| `kstd-miner` | `d789714f146eff054dd19809b24439efca89c406086fa90ac1598b351002ac0f` |
| `kstd-keytool` | `e4c0af9ae23cd046652d775cb9ddef5f33b9a12d29fbafb56f91229ab15effbf` |
| `keystead-wallet` | `016a5d8830501456d9252dd001da4f3e1eba4a72062b1ed1f1c53133e18dc81c` |
The wallet inside the `.deb` (`usr/bin/keystead-wallet`) is that file plus the 3 marker bytes: `b9df6e28f980a0e2161c49c56082d943d86c82daa94a0a3958ceb99e6c1386b6`. Packages:
| File | SHA-256 |
|---|---|
| `Keystead_0.1.8_amd64.deb` | `387b342bd8dd672c5c0cb2cb5ba94aaced770c3aa8564a97ba0e24b81db9bcc3` |
| `Keystead_0.1.8_amd64.AppImage` | `8b112dfe86bb942228300b6fd40325f707efe52bef2910913f92e6307b6b35a7` (not published: over the update site's 25 MiB a file) |

## Release 0.2.0 (`721f5af`), built 2026-11-28 (Windows) and 2026-11-30 (Linux)
Release commit `721f5af`, `SOURCE_DATE_EPOCH` 1795902722, Rust 1.99.0, pnpm 12.11.2. History encrypted at rest and rollback pins. The first releases with OpenSSL built in (below): Windows on the fixed `K:` paths, Linux with `KEYSTEAD_REPRO_FIXED=1` passed into the build root (whose paths are the same on every machine).

**Windows** (`x86_64-pc-windows-msvc`), from a `git archive` copy at `<work folder>\rel-0.2.0\keystead` on `K:`, `JOBS=2`, then `pnpm tauri bundle`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `d12199bba2363739fe698bd472736f4dfcccb33bb7e373443563c7f40dab39f9` |
| `kstd-cli.exe` | `e2145fdafb93dca7b0b8e7d8053fcfd07e844e7ffbabb6ac5b8e4972a94b769c` |
| `kstd-miner.exe` | `357d7e0ddbfb00172f80f4074e49985f7aa444da6855dea6d56a0525151347b5` |
| `kstd-keytool.exe` | `cb906b2a1187243e5782801a5967c2fa099243650b0e938fe8100ebc36af90b4` |
| `keystead-wallet.exe` | `ebd3dbebe5ae4c5090d371bde1265a9937dc319be72dd4f4e2144ce9ab87b08e` |
The executable inside the NSIS installer differs from it in exactly the 3 marker bytes (`cmp -l`): `a0f339eca0ac9606a3fa042a16f066661ded76edd7aa245a22ada61e04eb3132`. Installers, before signing:
| File | SHA-256 |
|---|---|
| `Keystead_0.2.0_x64-setup.exe` | `10e6bbb03b91c7aa2101c4872bd0cdf60c4d2b913cdf03cf60b4ceaa8e2e9ac3` |
| `Keystead_0.2.0_x64_en-US.msi` | `cece6a901807333635a0ac3555ddb505d6e1cb8d43edb1776588791d324ba90f` |

**Linux** (`x86_64-unknown-linux-gnu`), `tools/release/build-linux.sh 721f5af` in the Ubuntu 22.04 root (WSL), `JOBS=2`. Leak check passed.
| Binary | SHA-256 |
|---|---|
| `kstd-node` | `f9eabf21345e597cb3b579d951f3dbb6ea854e65473a33882c6d28216f5326b3` |
| `kstd-cli` | `7ecd5c9f82d146fafd59681c631a6f6b68e72c19b50ed202b2734d1a479d4a2d` |
| `kstd-miner` | `f65dcf2b743787eeee1447ff520a07eaf38f22ed8cb2583f1fd51ad1fc207650` |
| `kstd-keytool` | `cec51e0f7bbf059d291ec8b121facd811ae29ce0ebe8394a4d564ea6efaf487f` |
| `keystead-wallet` | `4406861357172ac253e98299bfeccd26aa5a434adf6a304386931c97b9dc9c16` |
The wallet inside the `.deb` (`usr/bin/keystead-wallet`) is that file plus the 3 marker bytes: `6d4b7c6794643d6d1be0e582c63f454108ebd78e928c8f17c03b1265becd523c`. Packages:
| File | SHA-256 |
|---|---|
| `Keystead_0.2.0_amd64.deb` | `e0fe16434561a165f53217029a567c53f83bf03c6531c6686eba16826ac829c4` |
| `Keystead_0.2.0_amd64.AppImage` | `07a39e8861242e3fd029cfe6d6450e74f3453a09fcf50792ec6a46497433fac7` (not published: over the update site's 25 MiB a file) |

## Checked on 2026-11-28: with OpenSSL built in (`a4ecbcc`)

From `a760a9d` the wallet links SQLCipher with a vendored OpenSSL (`openssl-src`). OpenSSL writes text into the binary that no compiler path mapping reaches: its configure-time compiler flags (with the source folder and, through the Cargo registry path, the user name, every backslash doubled as in a C string) and its `OPENSSLDIR`, `ENGINESDIR` and `MODULESDIR` (under the build folder). The first build of `a4ecbcc` with the old script carried all of these; the leak check missed the doubled-backslash form. Fix, in `tools/release/build-reproducible.sh`: on Windows every build runs under the same paths (`K:\keystead`, `K:\target-keystead`, `K:\cargo`, above), and the leak check also looks for doubled backslashes and for this machine's real folders behind the mapped drive (the mapped paths themselves are the same everywhere, so are no longer counted). OpenSSL's build date follows `SOURCE_DATE_EPOCH`.

`a4ecbcc` (with that script), `SOURCE_DATE_EPOCH` 1795839677, `--wallet`, `JOBS=2`, built three times one after the other from `git archive` copies at:
1. `<work folder>\m4\a\keystead`
2. `<work folder>\m4\a-much-longer-folder-name\keystead`
3. `<another drive>\kr\keystead`

each with its own fresh Cargo home. All three are **byte-identical**, and the leak check passed in each (about 21 minutes each):

| Binary | SHA-256 |
|---|---|
| `kstd-node.exe` | `e9c6d0bd9d135ea9ec045dab650af54e6e7ab1cb87294ef7bc19c2467f9e73b2` |
| `kstd-cli.exe` | `c4a1d25cc1fcd6eb6aefb934339eadee05988a1dabae0058340842c0c82c1f20` |
| `kstd-miner.exe` | `bbff88e8b8e20d2a8ea4512af9a9c3bdbd77b04e49ce81b4153ed5cd4e4e8092` |
| `kstd-keytool.exe` | `d9282929415c011f7bde4fe046228ac6cc5dc436b98b0666539c4b35589222a1` |
| `keystead-wallet.exe` | `43b65d9e4f04aefa8df94b11698217f28b8948d453bf88d76f462b57581f8ad9` |

The same PC, user, MSVC and rustup install for all three: a second machine (2.2) is still the open check. Windows builds with OpenSSL also need a native Perl (`OPENSSL_SRC_PERL`, e.g. Strawberry Perl); MSYS's Perl fails OpenSSL's configure.

## Still to do

- **A second machine** (the owner's): another Windows PC with the same MSVC Build Tools version builds the same commit and compares these hashes. What could still differ there, and wasn't tested:
  - a different MSVC toolset or Windows SDK version (the C and C++ dependencies: RocksDB, RandomX, the KawPow shim, blst): record the versions with each release;
  - line endings: a checkout made with `core.autocrlf=true` has CRLF files, and anything read with `include_str!` (vectors, word lists) then has different bytes. Always build from `git archive` or a checkout with `core.autocrlf=false`;
  - a different `LIBCLANG_PATH` or `CMAKE` version (bindgen and cmake run at build time).
- **The installers** (NSIS and MSI) embed their own timestamps and aren't reproducible as they are: publish the executable's hash next to the installer's, and compare the executable. (The wallet executable itself is done, above.)
- **Linux builds** (from 0.1.7): built by `tools/release/build-linux.sh` in an Ubuntu 22.04 root made by `tools/release/linux-buildroot.sh` (so they need glibc 2.35 or later), with `-ffile-prefix-map` and the symbol table stripped (`CARGO_PROFILE_RELEASE_STRIP=symbols`, so the `.deb` fits the update site's 25 MiB a file). Two builds of `e1bb35b` in that root gave the same bytes for all five binaries. The `.deb` and AppImage carry file dates, like the Windows installers: compare the executables inside them (the `.deb`'s is the reproducible one plus Tauri's 3-byte marker). Still untested on a second machine.
- **macOS builds:** the script uses `-ffile-prefix-map` there, untested.
- **Signing:** a code signature changes the bytes. Compare the hashes before signing, and publish both.
