#!/bin/bash
# hang.sh TEST: a defuse test (release, probes in) LOOPS times, PAR at once, each
# ended after LIMIT s; what a run that never ends said of itself (PHITEX_ENDLESS).
set -u
export CARGO_TARGET_DIR=$w/t-hang; mkdir -p "$r"
cargo test --release -p phitex-defuse --features profile --test tests --no-run > "$r/build.txt" 2>&1 || { grep -A12 "^error" "$r/build.txt" | head -60; exit 1; }
b=$(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$r/build.txt" | grep '/tests-' | head -1)
one() { PHITEX_ENDLESS=1 timeout "${LIMIT:-60}" "$b" "$1" --nocapture --test-threads=1 > "$r/$2.txt" 2>&1; e=$?; [ $e = 0 ] && rm -f "$r/$2.txt" || echo "loop $2: exit $e"; }
for i in $(seq "${LOOPS:-200}"); do one "$1" "$i" & while [ "$(jobs -rp | wc -l)" -ge "${PAR:-8}" ]; do wait -n; done; done > "$r/bad.txt"; wait
echo "$1: ${LOOPS:-200} loops, $(wc -l < "$r/bad.txt") bad"; head -5 "$r/bad.txt"
for f in $(ls "$r"/[0-9]*.txt 2>/dev/null | head -${SHOW:-3}); do echo "== $f"; grep -v "^thread\|panicked\|^note\|a value no run" "$f" | cut -c1-200 | head -${LINES_:-60}; done
