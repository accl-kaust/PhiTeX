#!/bin/bash
# serial.sh: what a clean build does while no node runs (docs/note-serial.md).
# A profile build's laps and runs on one clock (PHITEX_TEX_TIME, RUN_TIMES,
# TIMELINE_ALL), from before the process starts till it has ended for its
# caller; serial.py adds them up. DOCS, JS, REPS; KEPT=0: without the kept
# package loads; STARTS=1: on the start states a finished build left
# (docs/spec-settled-checks.md §1); ENVS="A=1+B=2" for the builds.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O"; DOCS=${DOCS:-"acm amsldoc para4000 grail"} JS=${JS:-"1 8 16"} REPS=${REPS:-3} ENVS=${ENVS:-A=1}
CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features "${FEAT:-phitex-tex/profile}" > "$r/build.txt" 2>&1 || { grep -A12 '^error' "$r/build.txt" | head -40 | tee "$S"; exit 1; }
. bench/par106/common.sh; P=$w/t-po/release/phitex
gone() { while pgrep -f "^$P " > /dev/null; do sleep 0.05; done; }
one() { # DOC J LOG ENV...: a build of a fresh copy on the warm cache
  local d=$1 j=$2 u=$w/one m a b; m=$(main_of $d); local log=$3; shift 3
  rm -rf "$u"; mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; [ -d "$w/c-$d" ] && cp -a "$w/c-$d" "$u/cc"; rm -f "$u/wd/${m%.tex}.pdf"
  cd "$u/wd"; a=$(date +%s.%N)
  env PHITEX_CACHE_DIR=$u/cc "$@" taskset -c $cores "$P" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; e=$?
  b=$(date +%s.%N); cd - > /dev/null; gone
  [ $e = 0 ] || say "$d j$j exit $e"
  { echo "outer: $a $b"; cat "$u/wd/err.txt"; } > "$log"; md5sum < "$u/wd/${m%.tex}.pdf" | cut -c1-10 >> "$log"; }
for d in $DOCS; do doc $d; one $d 8 /dev/null A=1; cp -a "$w/one/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"
  [ "${KEPT:-1}" = 1 ] || find "$w/c-$d" \( -name '*.pkgmemo' -o -name '*.pkgrecs' \) -prune -exec rm -rf {} +
  one $d 8 /dev/null A=1; [ -z "${STARTS:-}" ] || one $d 1 /dev/null PHITEX_STARTS_OUT=$w/starts-$d; done
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do
  one $d $j "$O/$d-j$j-$i" PHITEX_TEX_TIME=1 PHITEX_RUN_TIMES=1 PHITEX_TIMELINE_ALL=1 ${STARTS:+PHITEX_STARTS_IN=$w/starts-$d} ${ENVS//+/ }; done; done; done
python3 -I bench/par106/serial.py "$O" | tee -a "$S"
gzip -f "$O"/*
