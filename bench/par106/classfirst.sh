#!/bin/bash
# classfirst.sh: classfirst.py, BASE_REV against this tree. REPS, JS.
set -u
S=$r/summary.txt; . bench/par106/common.sh; export CI_WORK=$w/ci; mkdir -p "$CI_WORK"
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-origin/dev} || exit 1
F="--features phitex-tex/profile,phitex-tex/observe"
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli > "$r/b-$2.txt" 2>&1 && mkdir -p "$w/cfb/$2" "$w/cfb/$2po" && cp "$w/t-$2/release/phitex" "$w/cfb/$2/phitex" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli $F >> "$r/b-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/cfb/$2po/phitex") || { tail "$r/b-$2.txt" >> "$S"; exit 1; }; }
b . new & b "$w/baset" base & wait
[ -x "$w/cfb/newpo/phitex" ] && [ -x "$w/cfb/basepo/phitex" ] || exit 1
python3 bench/par106/classfirst.py "$w/cfb/base/phitex" "$w/cfb/new/phitex" ci/research.json ci/research ${REPS:-7} "$cores" >> "$S" 2> "$r/err.txt" || tail -20 "$r/err.txt" >> "$S"
exit 0
