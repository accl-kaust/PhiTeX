#!/bin/bash
# repeat.sh TARGET TEST N: one test of phitex-tex N times by BASE_REV's
# tree and by this one, in turn: how often each fails.
set -u
S=$r/summary.txt; git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q "$BASE_REV" || exit 1
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo test --release --no-run -p phitex-tex --test "$3" > "$r/build-$2.txt" 2>&1; sed -n 's/.*Executable.*(\(.*\))/\1/p' "$r/build-$2.txt" | tail -1); }
n=$(b . new "$1"); o=$(b "$w/baset" base "$1"); echo "new $n base $o" >> "$S"
declare -A bad=([new]=0 [base]=0)
for i in $(seq "$3"); do for v in base new; do
  if [ $v = new ]; then d=$PWD x=$n; else d=$w/baset x=$o; fi
  case $x in /*) ;; *) x=$d/$x ;; esac
  (cd "$d/crates/engines/tex" && "$x" "$2" --exact --test-threads=1) > "$r/one.txt" 2>&1 || { bad[$v]=$((bad[$v]+1)); cp "$r/one.txt" "$r/fail-$v-$i.txt"; }
done; done
grep '^test ' "$r/one.txt" >> "$S"
echo "$2: of $3 runs, base ${bad[base]} failed, new ${bad[new]} failed" >> "$S"; cat "$S"
