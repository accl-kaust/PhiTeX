#!/usr/bin/env bash
# The frontends' engine (crates/wasm/live) and their latexdiff
# (crates/wasm/diff) built for the browser into one directory, as the
# frontends take them (PhiTeX-frontends' tools/build/build.sh, or its
# PHITEX_WASM_DIR):
#   core.wasm   the live core, wasm32-wasip1-threads (its threads the host's
#               workers on one shared memory)
#   core1.wasm  the same crate for wasm32-wasip1: one thread, Firefox's
#               (an extension there gets no shared memory)
#   diff.wasm   phitex-diff for Compare, wasm32-unknown-unknown
# The formats a core reads at a first open are made and checked by the
# frontends' build, which runs these cores in its own host.
#
#   scripts/wasm-live.sh [OUT_DIR]   # default build/wasm-live
#
# Needs the pinned toolchain's wasm32-wasip1-threads and wasm32-wasip1
# targets (rust-toolchain.toml lists only wasm32-unknown-unknown, so the
# cluster's read-only images need no sync): `rustup target add
# wasm32-wasip1-threads wasm32-wasip1 --toolchain nightly-2026-08-08` once.
#
# Release builds with fat LTO and one codegen unit (a keystroke's build
# 3-7% faster than thin LTO with 16 units: Grail in core1.wasm on Node,
# 46.4/44.6 ms against 43.1/43.6; the cores build in 2.3 min instead of
# 0.6), panic=abort; the core a reactor
# (`_initialize` run once by the host), SIMD on: every browser and Node has
# wasm SIMD, and hayro, vello_cpu and zlib are scalar without it.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-build/wasm-live}
# (cargo's target directory: CARGO_TARGET_DIR when set, as a sandbox sets it)
tdir=${CARGO_TARGET_DIR:-target}
mkdir -p "$out"
fast=(--config 'profile.release.lto="fat"' --config 'profile.release.codegen-units=1' --config 'profile.release.debug=false' --config 'profile.release.panic="abort"')
reactor="-Zwasi-exec-model=reactor -C target-feature=+simd128"
# (the two cores side by side, the single-threaded one in a target
# directory of its own (one cargo would hold the other's lock): each
# one's fat-LTO link is a single thread, so together they take the time of
# one and a half; 338 s one after the other, 225 s together on 4 cores,
# acclnode11)
t1=$tdir/wasm-live-1
# (both target directories made before either cargo starts: a cargo makes a
# missing one as a temporary directory beside it, renamed into place, and
# the one-thread cargo's, inside the other's, raced that cargo's making of
# its parent: "No such file or directory ... wasm-live-1qZ9gwo" on a runner
# with no cached target, gate run 48872985959)
mkdir -p "$tdir" "$t1"
CARGO_TARGET_WASM32_WASIP1_THREADS_RUSTFLAGS="$reactor" \
  cargo build --release "${fast[@]}" -p phitex-wasm-live --target wasm32-wasip1-threads &
p0=$!
CARGO_TARGET_DIR=$t1 CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS="$reactor" \
  cargo build --release "${fast[@]}" -p phitex-wasm-live --target wasm32-wasip1 &
p1=$!
e0=0 e1=0
wait $p0 || e0=$?
wait $p1 || e1=$?
[ $e0 = 0 ] && [ $e1 = 0 ] || { echo "wasm-live: the cores' builds failed (threads: exit $e0, one thread: exit $e1)" >&2; exit 1; }
cp "$tdir/wasm32-wasip1-threads/release/core.wasm" "$out/core.wasm"
cp "$t1/wasm32-wasip1/release/core.wasm" "$out/core1.wasm"
# (small: size over speed, one codegen unit)
cargo build --release --config 'profile.release.opt-level="s"' --config 'profile.release.lto=true' \
  --config 'profile.release.codegen-units=1' --config 'profile.release.debug=false' --config 'profile.release.panic="abort"' \
  --config 'profile.release.strip=true' -p phitex-wasm-diff --target wasm32-unknown-unknown
cp "$tdir/wasm32-unknown-unknown/release/phitex_wasm_diff.wasm" "$out/diff.wasm"
ls -la "$out"
