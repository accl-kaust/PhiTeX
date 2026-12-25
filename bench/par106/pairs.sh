#!/bin/bash
# pairs.sh count|time|fresh: pairs.py on this tree (time, fresh: and
# BASE_REV's).
set -u
S=$r/summary.txt; mkdir -p "$w/pb/new" "$w/pb/base"
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC LC_ALL=C.UTF-8
if [ "$1" = count ]; then
  cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$S"; exit 1; }
  b=$PWD/target/fastdev/phitex; case ${CARGO_TARGET_DIR:-} in /*) b=$CARGO_TARGET_DIR/fastdev/phitex ;; esac
  cp "$b" "$w/pb/new/phitex"; for l in ${LAYOUTS:-other same comments}; do echo "== $l"; LAYOUT=$l python3 bench/par106/pairs.py count "$w/pb/new/phitex" "$r/log/$l"; done > "$S" 2> "$r/err.txt"
else
  . bench/par106/common.sh
  git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-d54b1d608}
  b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli $F > "$r/b-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/pb/$2/phitex"); }
  F=; [ $1 = fresh ] && F='--features phitex-tex/profile'
  b . new & b "$w/baset" base & wait
  [ $1 = fresh ] && { for l in ${LAYOUTS:-same other defs comments}; do echo "== $l"; LAYOUT=$l python3 bench/par106/pairs.py fresh "$w/pb/base/phitex" "$w/pb/new/phitex" "$r/log/$l"; done >> "$S" 2> "$r/err.txt"; tail -5 "$r/err.txt" >> "$S"; exit 0; }
  python3 bench/par106/pairs.py time "$w/pb/base/phitex" "$w/pb/new/phitex" "$r/log" ${REPS:-5} "$cores" >> "$S" 2> "$r/err.txt"
fi
tail -5 "$r/err.txt" >> "$S"; exit 0
