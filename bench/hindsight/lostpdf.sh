#!/bin/bash
# lostpdf.sh: whether "the pages' writers ran before every page had finished"
# comes with this branch or its base: amsldoc's edits on each commit
# of COMMITS, a session at each -j of JS after another on one cache. REPS, TRIES.
S=$r/summary.txt; mkdir -p "$w/b"
say() { echo "$*" | tee -a "$S"; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8
for c in $COMMITS; do
  rm -rf "$w/wt-$c"; git worktree prune; git worktree add -q --detach "$w/wt-$c" "$c" || { say "$c no worktree"; continue; }
  (cd "$w/wt-$c" && CARGO_TARGET_DIR=$w/t-lost cargo build -q --release -p phitex-cli) > "$r/build-$c.txt" 2>&1 || { say "$c build failed"; tail -5 "$r/build-$c.txt"; continue; }
  mkdir -p "$w/b/$c"; cp "$w/t-lost/release/phitex" "$w/b/$c/phitex"
  for t in $(seq ${TRIES:-5}); do
    # (each session goes on from the cache the one before it saved)
    rm -rf "$w/cache-l"
    for j in ${JS:-1 8 16}; do
      rm -rf "$w/wd-l"; cp -rL bench/amsldoc "$w/wd-l"; o=$r/$c-$t-$j.txt
      PHITEX_CACHE_DIR=$w/cache-l python3 bench/hindsight/edits.py "$w/b/$c/phitex" "$w/wd-l" amsldoc.tex $j ${REPS:-3} > "$o" 2>&1
      say "${c:0:9} try $t -j$j: builds $(grep -c ' ms ' "$o"), failed $(grep -c 'ok False' "$o"), wrong PDF after taking back $(grep -c DIFFERS "$o"); first failure: $(grep -m1 'ok False' "$o" | cut -d' ' -f1,2)"
    done
  done
done
exit 0
