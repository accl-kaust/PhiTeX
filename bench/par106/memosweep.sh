#!/bin/bash
# memosweep.sh: bench/par106/memosweep.py on this tree's observe build.
set -u
export CI_WORK=$w/ci
mkdir -p "$CI_WORK" "$w/b/po"
cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$r/summary.txt"; exit 1; }
cp "${CARGO_TARGET_DIR:-target}/release/phitex" "$w/b/po/phitex"
python3 bench/par106/memosweep.py "$w/b/po/phitex" ${LIST:-ci/research.json} ci/research "$r/log" ${PAR:-8} > "$r/summary.txt" 2> "$r/err.txt"
tail -5 "$r/err.txt" >> "$r/summary.txt"
exit 0
