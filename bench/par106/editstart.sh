#!/bin/bash
# editstart.sh DOC...: watch sessions whose first build is on starts, no graph
# loaded, then edits.py's kinds, each made, checked against a clean build and
# taken back, the store collected at every 256 KB of new values in an edit
# (COLLECT_REV, a check not to merge, on this tree), and in the first build
# from each of CMB megabytes on. JS, SESSIONS, REPS.
set -u
mkdir -p "$r"; S=$r/summary.txt; c=${COLLECT_REV:-18876f57f6818f60fe7d8098e37b4bca33fb2c0f} base=${COLLECT_BASE:-402b819086503dfd442c8d2841939af24aa06277}
s=$w/src-es; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$PWD/upstream" "$s/upstream"
git diff "$base" "$c" > "$r/collect.patch"; (cd "$s" && git init -q . 2>/dev/null; patch -p1 < "$r/collect.patch") > "$r/patch.txt" 2>&1 || { cat "$r/patch.txt"; exit 1; }
(cd "$s" && CARGO_TARGET_DIR=$w/t-es cargo build -q --release -p phitex-cli) > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt"; exit 1; }
. bench/par106/common.sh
mkdir -p "$w/b/es"; cp "$w/t-es/release/phitex" "$w/b/es/phitex"; P=$w/b/es/phitex
export EDITS_NOPROF=1 EDITS_CLEAN=1 EDITS_KEEP=$r PHITEX_STARTS=0
for d in "$@"; do rm -rf "$D/$d"; doc $d; m=$(main_of $d)
  rm -rf "$w/es"; mkdir -p "$w/es"; cp -a "$D/$d" "$w/es/first"
  (cd "$w/es/first" && PHITEX_COLLECT_MB=0 PHITEX_GRAPH=0 PHITEX_CACHE_DIR=$w/es/cc PHITEX_STARTS_OUT=$w/es/starts timeout 300 "$P" build --exact-pdf --no-synctex -j 8 $m > /dev/null 2>&1); ls -la "$w/es/starts" | awk '{print "starts", $5}'
  for i in $(seq ${SESSIONS:-1}); do for mb in ${CMB:-1024}; do for j in ${JS:-8 16}; do
    n=$d-j$j-$mb-$i; rm -rf "$w/es/$n"; mkdir -p "$w/es/$n"; cp -a "$D/$d" "$w/es/$n/$d"
    EDITS_WATCH_ENV="PHITEX_STARTS_IN=$w/es/starts PHITEX_STARTS_REPORT=1 PHITEX_END_CHECK=1 PHITEX_COLLECT_MB=$mb" timeout ${LIMIT:-3000} python3 -I bench/par106/edits.py "$P" - "$w/es/$n/$d" $m "$r/log/$n" "$cores" $j ${REPS:-2} --exact-pdf > "$r/$n.txt" 2>&1; e=$?
    L=$(ls "$r/log/$n"/*.err | head -1)
    say "$n exit $e: $(grep -c ' ms md5\|{.ms.' "$r/$n.txt") kinds, clean build same $(grep -c 'clean build: same' "$r/$n.txt") different $(grep -c DIFFERENT "$r/$n.txt"), not back $(grep -c "'back': False" "$r/$n.txt"); $(grep -am1 '^starts: used' "$L" | cut -c1-80); collections $(grep -ac '^collected: epoch 1 ' "$L") in the first build, $(grep -a '^collected' "$L" | grep -vc 'epoch 1 ') in edits; trials taken $(grep -ac '^trial taken' "$L"); end-check $(grep -ac '^end-check' "$L"); stalls $(grep -ac '^stall:' "$L"); panics $(grep -ac 'panicked' "$L")"
    grep -a "DIFFERENT\|watch ended" "$r/$n.txt" | cut -c1-300 | tee -a "$S"
    grep -a "^end-check\|^stall\|panicked at" "$L" | head -5 | cut -c1-300 | tee -a "$S"
    gzip -f "$L"; rm -rf "$w/es/$n"
  done; done; done
done
