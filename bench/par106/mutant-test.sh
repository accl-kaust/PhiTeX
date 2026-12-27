#!/bin/bash
# mutant-test.sh FILE SED TEST LOOPS: a test of the defuse suite, here and with
# one line of src/FILE changed: how often each fails, and what the first says.
set -u; f=$1 sub=$2 t=$3 n=$4; R=$PWD; mkdir -p "$r"; export CARGO_TARGET_DIR=$w/t-mut
for x in "" "$sub"; do s=$w/src-one; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"; cd "$s"
  [ -n "$x" ] && { sed -i "$x" "crates/core/defuse/src/$f"; diff "$R/crates/core/defuse/src/$f" "crates/core/defuse/src/$f"; }
  b=$(cargo test --release -p phitex-defuse --test tests --no-run 2>&1 | sed -n 's/^ *Executable .*(\(.*\))$/\1/p'); k=0
  for i in $(seq "$n"); do timeout 200 "$b" --exact "$t" > "$r/o.txt" 2>&1 || { k=$((k + 1)); [ $k = 1 ] && grep -a "panicked" -A3 "$r/o.txt"; }; done
  echo "${x:-as it is}: $k of $n failed"; cd "$R"; done | tee "$r/summary.txt"
