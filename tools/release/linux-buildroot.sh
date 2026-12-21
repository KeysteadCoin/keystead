#!/usr/bin/env bash
# The Linux release build environment: an Ubuntu 22.04 (jammy) root, so the
# binaries need only glibc 2.35 and run on Ubuntu 22.04+, Debian 12, Mint 21+
# and the like (a build on a newer system would refuse to start on them).
# Made with debootstrap inside any Debian/Ubuntu (WSL2 works), as root:
#
#   sudo tools/release/linux-buildroot.sh [ROOT]     (default /srv/jammy)
#
# Then build in it with tools/release/build-linux.sh. Re-running only adds
# what is missing. The toolchains are the pinned ones: Rust from
# rust-toolchain.toml, Node from apps/wallet/.node-version, pnpm from
# package.json's packageManager.
set -euo pipefail

root=${1:-/srv/jammy}
repo=$(cd "$(dirname "$0")/../.." && pwd)
# A Windows checkout has CRLF line ends: drop the CR before reading.
rust=$(tr -d '\r' < "$repo/rust-toolchain.toml" | sed -n 's/^channel *= *"\(.*\)"/\1/p')
node=$(tr -d ' \r\n' < "$repo/apps/wallet/.node-version")
pnpm=$(tr -d '\r' < "$repo/apps/wallet/package.json" | sed -n 's/.*"packageManager": *"pnpm@\([^"]*\)".*/\1/p')

command -v debootstrap >/dev/null || apt-get install -y debootstrap
if [ ! -x "$root/usr/bin/apt-get" ]; then
    debootstrap --variant=minbase jammy "$root" http://archive.ubuntu.com/ubuntu
fi
cat > "$root/etc/apt/sources.list" <<'EOF'
deb http://archive.ubuntu.com/ubuntu jammy main universe
deb http://archive.ubuntu.com/ubuntu jammy-updates main universe
deb http://security.ubuntu.com/ubuntu jammy-security main universe
EOF
cp /etc/resolv.conf "$root/etc/resolv.conf"

mounted() { mountpoint -q "$root/$1"; }
mounted proc || mount -t proc proc "$root/proc"
mounted sys || mount --rbind /sys "$root/sys"
mounted dev || mount --rbind /dev "$root/dev"

in_root() { chroot "$root" /usr/bin/env -i HOME=/root PATH=/root/.cargo/bin:/opt/node/bin:/usr/local/bin:/usr/bin:/bin bash -lc "$1"; }

# Tauri 2's Linux needs (tauri.app, "Prerequisites"), the C/C++ toolchain
# RocksDB and RandomX build with, clang for bindgen, and the tools the
# AppImage and .deb bundlers call.
in_root "export DEBIAN_FRONTEND=noninteractive; apt-get update -q && apt-get install -y -q --no-install-recommends \
    ca-certificates curl xz-utils file git build-essential pkg-config cmake clang libclang-dev \
    libssl-dev libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev \
    patchelf xdg-utils desktop-file-utils squashfs-tools fakeroot dpkg-dev"

in_root "command -v rustup >/dev/null || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none"
in_root "rustup toolchain install $rust --profile minimal"

if ! in_root "node --version" 2>/dev/null | grep -qx "v$node"; then
    tmp=$(mktemp -d)
    curl -sSfo "$tmp/node.tar.xz" "https://nodejs.org/dist/v$node/node-v$node-linux-x64.tar.xz"
    curl -sSfo "$tmp/SHASUMS256.txt" "https://nodejs.org/dist/v$node/SHASUMS256.txt"
    (cd "$tmp" && grep " node-v$node-linux-x64.tar.xz\$" SHASUMS256.txt | sed 's/node-v.*/node.tar.xz/' | sha256sum -c -)
    rm -rf "$root/opt/node" && mkdir -p "$root/opt/node"
    tar -xJf "$tmp/node.tar.xz" -C "$root/opt/node" --strip-components=1
    rm -rf "$tmp"
fi
in_root "npm install -g --no-fund --no-audit pnpm@$pnpm >/dev/null && pnpm --version"
in_root "node --version; rustc +$rust --version; ldd --version | head -1"
