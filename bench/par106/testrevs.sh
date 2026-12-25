#!/bin/bash
# testrevs.sh CRATE TEST_FILE TEST N REV...: one test N times in each of the
# revisions, alternating, release; how often each failed.
set -u
R=$PWD; S=$r/summary.txt; mkdir -p "$r"; crate=$1 file=$2 t=$3 n=$4; shift 4
declare -A bin bad
for rev in "$@"; do
  s=$w/src-$rev; rm -rf "$s"; mkdir -p "$s"; git archive "$rev" | tar -x -C "$s"; ln -s "$R/upstream" "$s/upstream"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-tl-$rev cargo test --release -p "$crate" --test "$file" --no-run) > "$r/build-$rev.txt" 2>&1 || { tail -20 "$r/build-$rev.txt"; exit 1; }
  bin[$rev]=$(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$r/build-$rev.txt" | tail -1); case ${bin[$rev]} in /*) ;; *) bin[$rev]=$s/${bin[$rev]} ;; esac
  bad[$rev]=0
done
for i in $(seq "$n"); do for rev in "$@"; do
  (cd "$w/src-$rev/crates/engines/tex" && "${bin[$rev]}" --exact "$t") > "$w/tl.txt" 2>&1 || { bad[$rev]=$((bad[$rev] + 1)); cp "$w/tl.txt" "$r/$rev-$i.txt"; }
done; done
for rev in "$@"; do echo "$t at $rev: ${bad[$rev]} of $n failed" | tee -a "$S"; done
