#!/bin/bash
# mutant-one.sh FILE SED TEST [ENV...]: one unit test of the defuse crate with
# one line changed, all it says shown.
set -u; f=$1 sub=$2 t=$3; shift 3; R=$PWD; mkdir -p "$r"
s=$w/src-one; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"; cd "$s"
sed -i "$sub" "crates/core/defuse/src/$f"; diff "$R/crates/core/defuse/src/$f" "crates/core/defuse/src/$f"
env CARGO_TARGET_DIR=$w/t-mut "$@" cargo test -q --release -p phitex-defuse --lib -- --nocapture "$t" 2>&1 | tail -60 | tee "$r/summary.txt"
