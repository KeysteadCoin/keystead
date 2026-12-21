#!/usr/bin/env bash
# Linux release build: the four tools and the wallet, reproducibly, then the
# wallet's AppImage and .deb, inside the Ubuntu 22.04 root from
# linux-buildroot.sh. Run as root in the machine that holds the root:
#
#   sudo tools/release/build-linux.sh COMMIT [ROOT] [OUT]
#
# COMMIT is the release commit (built from a `git archive` of it, so nothing
# uncommitted gets in); OUT (default /srv/out/<commit>) receives the files and
# SHA256SUMS. JOBS sets compiler jobs (default 4; it doesn't change bytes).
set -euo pipefail

commit=${1:?release commit}
root=${2:-/srv/jammy}
repo=$(cd "$(dirname "$0")/../.." && pwd)
# Run as root over a checkout someone else owns: trust it for these calls only.
g() { git -c safe.directory="$repo" -C "$repo" "$@"; }
short=$(g rev-parse --short=7 "$commit")
out=${3:-/srv/out/$short}
version=$(g show "$commit:apps/wallet/src-tauri/tauri.conf.json" | sed -n 's/^  "version": *"\(.*\)",/\1/p')
epoch=$(g show -s --format=%ct "$commit")
jobs=${JOBS:-4}

[ -x "$root/usr/bin/apt-get" ] || { echo "no build root at $root: run linux-buildroot.sh" >&2; exit 1; }
# The root's mounts go when the machine (or WSL) restarts.
mountpoint -q "$root/proc" || mount -t proc proc "$root/proc"
mountpoint -q "$root/sys" || mount --rbind /sys "$root/sys"
mountpoint -q "$root/dev" || mount --rbind /dev "$root/dev"

# Every path in the root is the same on any machine (/build/<commit>,
# /root/.cargo, /root/.rustup), as the K: drive makes them on Windows: so the
# leak check (KEYSTEAD_REPRO_FIXED) looks for no build path in the binaries,
# only a user's. OpenSSL (the wallet's SQLCipher) writes its
# build folder and compiler flags into the binary as text.
# Every run starts clean (owner, 2026-12-20; mainnet checklist 2.6): a fresh
# copy of the commit and a fresh, empty target folder. A folder left from an
# earlier or interrupted build once gave different bytes for the same commit.
# The output folder must be new or empty, so no earlier file mixes in.
work=/build/$short
rm -rf "${root:?}$work"
if [ -d "$out" ] && [ -n "$(ls -A "$out")" ]; then
    echo "$out is not empty: give a new output folder (or empty it)" >&2
    exit 1
fi
mkdir -p "$root$work/keystead" "$out"
g archive "$commit" | tar -x -C "$root$work/keystead"

chroot "$root" /usr/bin/env -i HOME=/root \
    PATH=/root/.cargo/bin:/opt/node/bin:/usr/local/bin:/usr/bin:/bin \
    SOURCE_DATE_EPOCH="$epoch" JOBS="$jobs" CARGO_BUILD_JOBS="$jobs" \
    KEYSTEAD_REPRO_FIXED=1 \
    CARGO_TARGET_DIR="$work/target-keystead" \
    APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=1 \
    bash -euo pipefail -c "
        cd $work/keystead
        bash tools/release/build-reproducible.sh --wallet --out $work/out
        cd apps/wallet
        # Packages the executable just built, without compiling again
        # (release-build-recipe: never 'tauri build' for a release).
        # NO_STRIP: linuxdeploy would strip it, and the AppImage's copy would
        # no longer be the reproducible one plus Tauri's 3-byte marker.
        pnpm tauri bundle --bundles appimage,deb
    "

b="$root$work"
cp "$b/out/"* "$out/"
cp "$b/target-keystead/release/bundle/appimage/Keystead_${version}_amd64.AppImage" "$out/"
cp "$b/target-keystead/release/bundle/deb/Keystead_${version}_amd64.deb" "$out/"
(cd "$out" && sha256sum "Keystead_${version}_amd64.AppImage" "Keystead_${version}_amd64.deb" >> SHA256SUMS)
echo "commit $commit ($short), version $version, SOURCE_DATE_EPOCH $epoch"
cat "$out/SHA256SUMS"
