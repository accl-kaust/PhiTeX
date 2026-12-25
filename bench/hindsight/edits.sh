#!/bin/bash
# edits.sh: the edits of part 5, in an accl job on the kept workspace: each
# document's three edits on the release binary at each -j, alone on its
# cores, and once at -j1 on the observe binary with the dump, read by
# oracle.rs --edit. DOCS, REPS, JS.
set -u
S=$r/summary.txt; mkdir -p "$w/b/rel" "$w/edits" "$r/log"
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$w/t-rel cargo build -q --release -p phitex-cli > "$r/build-rel.txt" 2>&1 || { say "release build failed"; tail -30 "$r/build-rel.txt"; exit 1; }
CARGO_TARGET_DIR=$w/t-obs cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/observe > "$r/build.txt" 2>&1 || { say "observe build failed"; exit 1; }
mkdir -p "$w/b/obs"; cp "$w/t-rel/release/phitex" "$w/b/rel/phitex"; cp "$w/t-obs/fastdev/phitex" "$w/b/obs/phitex"
rustc -O -C target-cpu=native --edition 2024 -o "$w/b/oracle" bench/hindsight/oracle.rs > "$r/oracle-build.txt" 2>&1
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
say "node ${SLURMD_NODENAME:-?}, cores $cores, load $(cut -d' ' -f1 /proc/loadavg)"
for d in $DOCS; do
  case $d in amsldoc) src=bench/amsldoc m=amsldoc.tex ;; grail) src=$(ls -d "$w"/bin/*/docs/grail) m=grail.tex ;; esac
  for j in ${JS:-1 8 16}; do
    rm -rf "$w/wd-e"; cp -rL "$src" "$w/wd-e"
    say "== $d release"; PHITEX_CACHE_DIR=$w/cache-rel taskset -c "$cores" python3 bench/hindsight/edits.py "$w/b/rel/phitex" "$w/wd-e" $m $j ${REPS:-3} 2>&1 | tee -a "$S"
  done
  if [ $d = amsldoc ]; then
    for j in 1 8 16; do
      rm -rf "$w/wd-e"; cp -rL "$src" "$w/wd-e"
      say "== $d release, text after the end"; TAIL=1 PHITEX_CACHE_DIR=$w/cache-rel taskset -c "$cores" python3 bench/hindsight/edits.py "$w/b/rel/phitex" "$w/wd-e" $m $j 10 2>&1 | tee -a "$S"
    done
  fi
  rm -rf "$w/wd-e" "$w/edits/$d"; mkdir -p "$w/edits/$d"; cp -rL "$src" "$w/wd-e"
  say "== $d observe, dumped"
  PHITEX_HINDSIGHT=$w/edits/$d/dag PHITEX_CACHE_DIR=$w/cache-obs taskset -c "$cores" python3 bench/hindsight/edits.py "$w/b/obs/phitex" "$w/wd-e" $m 1 1 "$w/edits/$d/dag" 2>&1 | tee -a "$S"
  for e in paragraph heading definition; do "$w/b/oracle" "$w/edits/$d/dag.$e" --edit > "$r/log/$d-$e.txt" 2> "$r/log/$d-$e.err"; done
  rm -rf "$w/edits/$d"
done
exit 0
