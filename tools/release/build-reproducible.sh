#!/usr/bin/env bash
# Reproducible release build (ADR 0102 #2): kstd-node, kstd-cli, kstd-miner,
# kstd-keytool
# and, with --wallet, the wallet's executable, built so that the same commit
# gives the same bytes on any machine with the same toolchain and target.
#
#   tools/release/build-reproducible.sh [--wallet] [--out DIR]
#
# Run from a clean checkout of the release commit (Git Bash on Windows, or
# any POSIX shell). It prints the SHA-256 of each binary and writes them to
# DIR/SHA256SUMS (DIR defaults to ./target/release-out). What makes the
# build reproducible:
# - the toolchain pinned in rust-toolchain.toml (passed as +<version>);
# - `cargo build --locked`, so Cargo.lock decides every dependency;
# - --remap-path-prefix for the checkout, CARGO_HOME and RUSTUP_HOME, so no
#   machine's paths end up in the binaries (and the same for C and C++
#   dependencies, through the compiler's own path-mapping flag);
# - SOURCE_DATE_EPOCH = the commit's own time, for anything that stamps a
#   date;
# - on Windows, the linker's /Brepro (no link timestamp) and /PDBALTPATH
#   (the debug file named without its folder);
# - on Windows, one fixed set of build paths on every machine: the folder
#   holding the source is mapped as drive K: (`subst`), and the build runs
#   as K:\keystead into K:\target-keystead with its own Cargo home,
#   K:\cargo. OpenSSL (the wallet's SQLCipher) writes its
#   install folder and the C compiler's flags into the binary as text, and
#   no path mapping reaches text: the paths must be the same everywhere.
#   The source folder must be named `keystead`; KEYSTEAD_REPRO_DRIVE picks
#   another free letter.
# docs/testing/reproducible-builds.md says what has been checked and what
# still needs a second machine.
set -euo pipefail

args=("$@")
wallet=0
out=""
while [ $# -gt 0 ]; do
    case "$1" in
        --wallet) wallet=1 ;;
        --out) out="$2"; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

# The source tree is the one this script is in (a checkout, or a `git
# archive` of the release commit, which has no .git).
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

native() {
    # rustc and the C compilers see native paths.
    if command -v cygpath >/dev/null; then cygpath -w "$1"; else printf '%s' "$1"; fi
}

# Windows: start again from the fixed drive (see the header). The paths of
# this machine behind it are kept for the leak check at the end.
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
        if [ -z "${KEYSTEAD_REPRO_FIXED:-}" ]; then
            drive=${KEYSTEAD_REPRO_DRIVE:-K:}
            [ "$(basename "$root")" = keystead ] ||
                { echo "the source folder must be named keystead (it is $(basename "$root"))" >&2; exit 1; }
            parent=$(native "$(dirname "$root")")
            mapped=$(subst | tr -d '\r' | sed -n "s/^${drive}\\\\: => //p")
            if [ -z "$mapped" ]; then
                [ -e "$drive/" ] && { echo "$drive is in use; set KEYSTEAD_REPRO_DRIVE to a free letter" >&2; exit 1; }
                subst "$drive" "$parent"
                # `//d`: Git Bash would turn a lone `/d` into the path D:\.
                trap 'subst "$drive" //d' EXIT
            elif [ "${mapped,,}" != "${parent,,}" ]; then
                echo "$drive is already mapped to $mapped" >&2
                exit 1
            fi
            export KEYSTEAD_REPRO_FIXED=1
            export KEYSTEAD_REPRO_REAL="$(native "$root")|$parent|$(native "${CARGO_HOME:-$HOME/.cargo}")"
            export CARGO_HOME="$drive/cargo"
            unset CARGO_TARGET_DIR
            # Its own Cargo home: the crates the lock file names, fetched
            # fresh (the build itself then needs no network).
            (cd "$drive/keystead" && cargo +"$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)" fetch --locked)
            set +e
            bash "$drive/keystead/tools/release/build-reproducible.sh" "${args[@]}"
            status=$?
            set -e
            exit $status
        fi
        ;;
esac
toolchain=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
[ -n "$toolchain" ] || { echo "no channel in rust-toolchain.toml" >&2; exit 1; }
if [ -e "$root/.git" ] && command -v git >/dev/null; then
    if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
        echo "the checkout has local changes: build a clean commit" >&2
        exit 1
    fi
    SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
fi
: "${SOURCE_DATE_EPOCH:?set SOURCE_DATE_EPOCH (the commit time) outside a git checkout}"
export SOURCE_DATE_EPOCH

cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=$(rustup show home)
src=$(native "$root")
ch=$(native "$cargo_home")
rh=$(native "$rustup_home")

# The build folder sits beside the source, not in it: MSVC applies /pathmap
# to the debug file it writes, too, so a build folder under a mapped path
# makes it write to a folder that doesn't exist (C1090 in CMake's test
# compile). Rust's paths in it are mapped on their own.
# Named so the source path is not a prefix of it (/pathmap matches text).
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$(dirname "$root")/target-$(basename "$root")}"
mkdir -p "$CARGO_TARGET_DIR"
tgt=$(native "$(cd "$CARGO_TARGET_DIR" && pwd)")
case "$tgt" in
    "$src"*)
        echo "CARGO_TARGET_DIR must be outside the source folder, and not start with its path" >&2
        exit 1
        ;;
esac

flags="--remap-path-prefix=$src=/keystead --remap-path-prefix=$tgt=/target --remap-path-prefix=$ch=/cargo --remap-path-prefix=$rh=/rustup"
target=$(rustc +"$toolchain" -vV | sed -n 's/^host: //p')
case "$target" in
    *-windows-msvc)
        flags="$flags -C link-arg=/Brepro -C link-arg=/PDBALTPATH:%_PDB%"
        # MSVC's own path mapping for __FILE__ in C and C++ dependencies.
        # /pathmap only works with /experimental:deterministic: alone it is
        # ignored (warning D9007), and the build user's Cargo path (in
        # RandomX's asserts) and folder-dependent code (zstd, through
        # RocksDB) reached the 0.1.1 binaries (reproducible-builds.md,
        # 2026-11-08).
        cflags="/experimental:deterministic /pathmap:$src=/keystead /pathmap:$ch=/cargo"
        export CFLAGS="${CFLAGS:-} $cflags" CXXFLAGS="${CXXFLAGS:-} $cflags"
        ;;
    *)
        cflags="-ffile-prefix-map=$src=/keystead -ffile-prefix-map=$ch=/cargo"
        export CFLAGS="${CFLAGS:-} $cflags" CXXFLAGS="${CXXFLAGS:-} $cflags"
        # Without its symbol table: the Linux wallet is 70 MB with it and
        # 50 MB without, and its .deb has to stay under the update site's
        # 25 MiB a file (Cloudflare Pages). Windows keeps its symbols in the
        # .pdb, apart from the exe, so it is left alone.
        export CARGO_PROFILE_RELEASE_STRIP=symbols
        ;;
esac
export RUSTFLAGS="$flags"
out=${out:-$root/target/release-out}
mkdir -p "$out"

jobs=${JOBS:-2}
cargo +"$toolchain" build --release --locked -j "$jobs" \
    -p keystead-node -p kstd-miner --bin kstd-node --bin kstd-cli --bin kstd-miner
# The keytool in a build of its own: built together, Cargo would unify the
# dependency features of every package, and wallet-core's could change the
# node's and miner's bytes.
cargo +"$toolchain" build --release --locked -j "$jobs" \
    -p keystead-wallet-core --bin kstd-keytool
bins="kstd-node kstd-cli kstd-miner kstd-keytool"
if [ "$wallet" = 1 ]; then
    # The page's toolchain is pinned like Rust's: Node in .node-version,
    # pnpm in package.json's packageManager. Another version may bundle the
    # same sources into other bytes, so refuse it.
    want_node=$(tr -d ' \r\n' < apps/wallet/.node-version)
    want_pnpm=$(sed -n 's/.*"packageManager": *"pnpm@\([^"]*\)".*/\1/p' apps/wallet/package.json)
    have_node=$(node --version | tr -d 'v\r')
    have_pnpm=$(cd apps/wallet && pnpm --version | tr -d '\r')
    if [ "$have_node" != "$want_node" ] || [ "$have_pnpm" != "$want_pnpm" ]; then
        echo "need Node $want_node and pnpm $want_pnpm, have $have_node and $have_pnpm" >&2
        exit 1
    fi
    # The page first (Vite's output has no dates or paths), then the
    # executable that embeds it. Installers (NSIS/MSI) are not covered: see
    # docs/testing/reproducible-builds.md.
    (cd apps/wallet && pnpm install --frozen-lockfile && pnpm build)
    # custom-protocol: serve the built page, as `tauri build` does.
    cargo +"$toolchain" build --release --locked -j "$jobs" \
        -p keystead-wallet-app --bin keystead-wallet --features tauri/custom-protocol
    bins="$bins keystead-wallet"
fi

exe=""
case "$target" in *-windows-*) exe=".exe" ;; esac

# No path of this machine may be left in a binary, in ASCII or in UTF-16
# (MSVC's wide __FILE__ in asserts): a binary carrying one can't be rebuilt
# byte for byte elsewhere, and it names the build user. Case is ignored
# (Windows paths), and both slash styles are looked for.
# Also as C writes them in a string, every backslash doubled (OpenSSL's
# compiler flags), and the machine's real folders behind the fixed drive.
leaks() {
    local file=$1 p q u16 real=()
    [ -n "${KEYSTEAD_REPRO_REAL:-}" ] && IFS='|' read -r -a real <<< "$KEYSTEAD_REPRO_REAL"
    # Under the fixed drive its own paths are the same on every machine and
    # name nothing of this one: what must not appear is what lies behind it.
    local own=("$src" "$tgt" "$ch")
    [ -n "${KEYSTEAD_REPRO_FIXED:-}" ] && own=()
    for p in "${own[@]}" "$rh" ${USERPROFILE:+"$USERPROFILE"} "${real[@]}"; do
        for q in "$p" "${p//\\//}" "${p//\\/\\\\}"; do
            [ -n "$q" ] || continue
            if LC_ALL=C grep -q -a -i -F -- "$q" "$file"; then
                echo "$q"
            fi
            u16=$(printf '%s' "$q" | LC_ALL=C sed 's/[][\\.^$*+?(){}|/]/\\&/g; s/\(\\\?.\)/\1\\x00/g')
            if LC_ALL=C grep -q -a -i -P -- "$u16" "$file"; then
                echo "$q (UTF-16)"
            fi
        done
    done
}

: > "$out/SHA256SUMS"
leaked=0
for b in $bins; do
    cp "$CARGO_TARGET_DIR/release/$b$exe" "$out/"
    found=$(leaks "$out/$b$exe" | sort -u)
    if [ -n "$found" ]; then
        echo "$b$exe contains this machine's paths:" >&2
        printf '%s\n' "$found" | sed 's/^/  /' >&2
        leaked=1
    fi
    (cd "$out" && sha256sum "$b$exe" >> SHA256SUMS)
done
if [ "$leaked" = 1 ]; then
    echo "not reproducible: build paths were left in the binaries (see above)" >&2
    exit 1
fi
echo "toolchain $toolchain, target $target, SOURCE_DATE_EPOCH $SOURCE_DATE_EPOCH"
cat "$out/SHA256SUMS"
