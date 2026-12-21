#!/usr/bin/env bash
# Sanitizers over the vendored C/C++ proof-of-work code (ADR 0087; part of
# the pre-testnet gate). Miri can't run foreign code, so:
#   1. AddressSanitizer + UndefinedBehaviorSanitizer on the RandomX, KawPow
#      and shim C/C++ and on the Rust that calls it;
#   2. ThreadSanitizer on the same tests (RandomX builds its dataset on
#      several threads).
# RandomX runs without its JIT here (the `no-jit` feature): code the JIT
# writes at run time is invisible to both sanitizers and trips ASan. The
# JIT itself is covered by the hash vectors and the fuzz runs, not here.
#
# Run under WSL2 Ubuntu in the ~/keystead mirror, never on Windows and
# never over /mnt (see the fuzzing notes): rsync first, e.g.
#   rsync -a --delete --exclude .git --exclude .cargo --exclude target \
#     --exclude data --exclude node_modules --exclude 'fuzz/corpus' \
#     <checkout>/ ~/keystead/
#   bash ~/keystead/tools/ci/sanitizers.sh ~/keystead
# (.cargo holds this PC's Windows-only build settings.) Needs nightly with
# rust-src (`rustup component add rust-src --toolchain nightly`), clang,
# lld and cmake. Uses ~/keystead-san-target, apart from other builds.
set -euo pipefail

ROOT="${1:-$HOME/keystead}"
cd "$ROOT"
TARGET=x86_64-unknown-linux-gnu
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/keystead-san-target}"
# Clang for the C/C++ objects, so they and Rust use the same (LLVM)
# sanitizer runtimes; GCC's libasan would clash with Rust's.
export CC=clang CXX=clang++
# The repo's .cargo/config.toml points CMAKE at the Windows build tools;
# under Linux use the system one.
export CMAKE="${SAN_CMAKE:-cmake}"
CRATES=(-p keystead-pow-algos)
JOBS="${JOBS:-4}"

run() {
    local name="$1" rust_flag="$2" c_flags="$3"
    echo "== $name"
    CFLAGS="$c_flags" CXXFLAGS="$c_flags" \
    RUSTFLAGS="-Zsanitizer=$rust_flag -Clinker=clang -Clink-arg=-fuse-ld=lld $4" \
    RUSTDOCFLAGS="-Zsanitizer=$rust_flag" \
        cargo +nightly test -Zbuild-std --target "$TARGET" -j "$JOBS" "${CRATES[@]}" \
        --features keystead-pow-algos/no-jit --lib --tests -- --test-threads=4
}

# halt_on_error: any report fails the run; detect_leaks off because the
# RandomX cache and dataset are freed by the OS at exit by design.
export ASAN_OPTIONS="halt_on_error=1:detect_leaks=0:abort_on_error=1"
# UBSan traps in place (-fsanitize-trap): its own runtime would duplicate
# the sanitizer_common symbols already in Rust's ASan runtime. A trap is a
# SIGILL at the faulting instruction; run the failing test under gdb for
# the stack.
run "AddressSanitizer + UndefinedBehaviorSanitizer" address \
    "-fsanitize=address,undefined -fsanitize-trap=undefined -fno-omit-frame-pointer -O1 -g" \
    ""

export TSAN_OPTIONS="halt_on_error=1:second_deadlock_stack=1"
run "ThreadSanitizer" thread \
    "-fsanitize=thread -fno-omit-frame-pointer -O1 -g" \
    ""

echo "== sanitizers: no reports"
