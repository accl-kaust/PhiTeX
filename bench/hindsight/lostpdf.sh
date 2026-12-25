#!/bin/bash
# lostpdf.sh: whether "the pages' writers ran before every page had finished"
# comes with this branch or its base: amsldoc's edits at -j16 on each commit
# of COMMITS, each session with a cache of its own. JS, REPS, TRIES.
S=$r/summary.txt; mkdir -p "$w/b"
say() { echo "$*" | tee -a "$S"; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8
for c in $COMMITS; do
  rm -rf "$w/wt-$c"; git worktree prune; git worktree add -q --detach "$w/wt-$c" "$c" || { say "$c no worktree"; continue; }
  (cd "$w/wt-$c" && CARGO_TARGET_DIR=$w/t-lost cargo build -q --release -p phitex-cli) > "$r/build-$c.txt" 2>&1 || { say "$c build failed"; tail -5 "$r/build-$c.txt"; continue; }
  mkdir -p "$w/b/$c"; cp "$w/t-lost/release/phitex" "$w/b/$c/phitex"
  for j in ${JS:-16}; do for t in $(seq ${TRIES:-6}); do
    rm -rf "$w/wd-l" "$w/cache-l"; cp -rL bench/amsldoc "$w/wd-l"
    PHITEX_CACHE_DIR=$w/cache-l python3 bench/hindsight/edits.py "$w/b/$c/phitex" "$w/wd-l" amsldoc.tex $j ${REPS:-5} > "$r/$c-$j-$t.txt" 2>&1
    again=$(cd "$w/wd-l" && PHITEX_CACHE_DIR=$w/cache-l timeout 100 "$w/b/$c/phitex" amsldoc.tex > "$r/$c-$j-$t-again.txt" 2>&1; echo $?)
    say "${c:0:9} -j$j try $t: builds $(grep -c ' ms ' "$r/$c-$j-$t.txt"), failed $(grep -c 'ok False' "$r/$c-$j-$t.txt"), wrong PDF after taking back $(grep -c DIFFERS "$r/$c-$j-$t.txt"), first failure: $(grep -m1 'ok False' "$r/$c-$j-$t.txt" | cut -d' ' -f2); a build after it exits $again"
  done; done
done
exit 0
