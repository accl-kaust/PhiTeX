#!/bin/bash
# times.sh MODULE: each test of a module of the defuse suite alone, with its time.
export CARGO_TARGET_DIR=$w/t-test; mkdir -p "$r"
cargo test --release -p phitex-defuse --no-run > "$r/build.txt" 2>&1 || { tail -40 "$r/build.txt"; exit 1; }
b=$(sed -n 's/^ *Executable .*(\(.*tests-.*\))$/\1/p' "$r/build.txt" | tail -1)
for t in $("$b" --list 2>/dev/null | sed -n "s/^\($1.*\): test$/\1/p"); do a=$(date +%s%N); timeout 300 "$b" --exact "$t" ${SHOW:+--nocapture} > "$r/out.txt" 2>&1; e=$?; echo "$(( ($(date +%s%N) - a) / 1000000 )) ms exit $e $t"; grep -aE "panicked|said|node" -A2 "$r/out.txt" | head -${SHOW:-4}; done | tee "$r/summary.txt"
