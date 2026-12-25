#!/bin/bash
# run.sh: amsldoc edited and put back in sessions that go on from one
# another's saved cache; every build must write its file, and an edit put
# back the first one. A variant is "name|env|edits:j edits:j ...".
S=$r/summary.txt; mkdir -p "$w"
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8
CARGO_TARGET_DIR=$w/t-lost cargo build -q --release ${FEATURES:+--features $FEATURES} -p phitex-cli > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt"; exit 1; }
B=$w/t-lost/release/phitex
one() {
  IFS='|' read -r name envs sess <<< "$1"; k=0
  rm -rf "$w/c-$name"
  for s in $sess; do
    k=$((k+1)); d=$w/wd-$name; rm -rf "$d"; cp -rL bench/amsldoc "$d"
    env ERR="$r/$name-$k.err" $envs EDITS="${s%%:*}" PHITEX_CACHE_DIR=$w/c-$name python3 bench/lostpdf/edits.py "$B" "$d" amsldoc.tex ${s##*:} ${REPS:-1} > "$r/$name-$k.txt" 2>&1
    echo "$name session $k ($s; $envs): builds $(grep -c ' ms ' "$r/$name-$k.txt"), failed $(grep -c 'ok False' "$r/$name-$k.txt"), differs $(grep -c DIFFERS "$r/$name-$k.txt"); first $(grep -m1 'ok False' "$r/$name-$k.txt" | cut -d' ' -f1,2)" >> "$S"
  done
}
while read -r v; do [ -n "$v" ] && one "$v" & done < bench/lostpdf/variants.txt
wait; sort "$S"
