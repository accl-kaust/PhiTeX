#!/bin/bash
# feedloop.sh: N clean builds of DOC with the skeleton's predictions at -j J,
# K at a time, each PDF's md5 against a -j1 build without them, the clean nodes'
# reads asked again at the end (PHITEX_END_CHECK); the output of those that
# failed is kept. ENVS="A=1 B=2" for the builds; BIN=po an observe build.
set -u
ENVS=${ENVS:-A=1}; ENVS=${ENVS//+/ }
S=$r/summary.txt; N=${N:-100} J=${J:-8} K=${K:-4} DOCS=${DOCS:-amsldoc}; DOCS=${DOCS//,/ }
say() { echo "$*" | tee -a "$S"; }
T=$w/t-new; [ -z "${FEAT:-}" ] || T=$w/t-feat
CARGO_TARGET_DIR=$T cargo build -q --release -p phitex-cli ${FEAT:+--features $FEAT} > "$r/build.txt" 2>&1 || { say "build failed"; grep -A12 '^error' "$r/build.txt" | head -60; exit 1; }
P=$T/release/phitex; B=$(mktemp -d "$w/loop-XXXXXX"); D=$B/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600 PHITEX_STARTS_REPORT=1 PHITEX_END_CHECK=1
one() {  # DOC J TAG [env...]
  local d=$1 j=$2 t=$3 m x; shift 3; m=$(main_of $d); x=$B/$d-$t; cp -a "$D/$d" "$x"; mkdir -p "$x.c"; [ -d "$B/c-$d" ] && cp -a "$B/c-$d/." "$x.c/"
  (cd "$x" && env PHITEX_CACHE_DIR=$x.c "$@" timeout ${LIMIT:-60} $P build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo "$? $(md5sum < "${m%.tex}.pdf" 2>/dev/null | cut -c1-10)" > "$x.r")
}
for d in $DOCS; do
  one $d 1 warm; cp -a "$B/$d-warm.c" "$B/c-$d"; rm -rf "$B/c-$d/docs"; want=$(cat "$B/$d-warm.r"); say "$d want $want"
  bad=0; i=0
  while [ $i -lt $N ]; do ps=(); for k in $(seq $K); do i=$((i+1)); one $d $J $i PHITEX_GUIDE=1 ${ENVS:-A=1} & ps+=($!); done; wait "${ps[@]}"
    for k in $(seq $((i-K+1)) $i); do x=$B/$d-$k; c=$(grep -c '^end-check' "$x/err.txt")
      if [ "$(cat "$x.r")" != "$want" ] || [ "$c" != 0 ]; then bad=$((bad+1)); say "BAD $d build $k: $(cat "$x.r"), $c reads that do not hold"; mkdir -p "$r/bad"; gzip -c "$x/err.txt" > "$r/bad/$d-$k.gz"; grep '^end-check' "$x/err.txt" | head -5 | cut -c1-330 | tee -a "$S"; cp -r "$x.c/reports" "$r/bad/$d-$k-reports" 2>/dev/null; fi; rm -rf "$x" "$x.c"; done
    [ $bad -ge ${MAXBAD:-8} ] && break
  done
  say "$d j$J: $i builds, $bad bad"
done
rm -rf "$B"
