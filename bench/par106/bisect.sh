#!/bin/bash
# bisect.sh "TEST..." REV...: tests of the latex target on each commit, REPS
# times each: how many failed.
set -u
S=$r/summary.txt; ts=$1; shift; up=$PWD/upstream
git clone -q --shared . "$w/bis"; [ -e "$w/bis/upstream" ] || ln -s "$up" "$w/bis/upstream"
revs=$(for c in "$@"; do git rev-parse $c; done); cd "$w/bis"; export CARGO_TARGET_DIR=$w/tb
for c in $revs; do
  git checkout -q --detach $c; b=$(cargo test --profile fastdev -p phitex-tex --test latex --no-run 2>&1 | tee "$r/b-${c:0:9}.txt" | sed -n 's/.*Executable.*(\(.*\))/\1/p'); [ -n "$b" ] || { echo "${c:0:9} no build" >> "$S"; continue; }
  for t in $ts; do n=0; for i in $(seq ${REPS:-6}); do (cd crates/engines/tex && CARGO_TARGET_TMPDIR=$w/tb/tmp timeout 300 "$b" $t > "$r/${c:0:9}-$t-$i.txt" 2>&1) || n=$((n+1)); done; echo "${c:0:9} $t: $n of ${REPS:-6} failed" >> "$S"; done
done
exit 0
