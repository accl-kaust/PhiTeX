#!/bin/bash
# skel.sh: the skeleton's report (PHITEX_SKEL) for each document at -j1, read by
# skel.py. MODES (what it leaves out: least,boxes,run,all), DOCS, FEAT (features of phitex-tex), PROF (the cargo profile: release).
set -u
R=$PWD; O=$r/log; mkdir -p "$O"; S=$r/summary.txt; T=$w/target-skel
DOCS=${DOCS:-"amsldoc acm grail"} FEAT=${FEAT:-phitex-tex/skel} PROF=${PROF:-release} SKTRACE=${SKTRACE:-} MODES=${MODES:-run}
MODES=${MODES//,/ }
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$T cargo build -q --profile $PROF -p phitex-cli --features $FEAT > "$r/build.txt" 2>&1 || { say "build failed"; grep -A12 '^error' "$r/build.txt" | head -80; exit 1; }
P=$T/$PROF/phitex
say "node ${SLURMD_NODENAME:-?} load $(cut -d' ' -f1 /proc/loadavg)"
# one thread of each core of the allocation
cores=($(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { print $1 }'))
# this job's own directory: fresh copies, a kept workspace's earlier ones left alone
J=$(mktemp -d "$w/skel-XXXXXX"); D=$J/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null
cp -r ci/research/acmart/. "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; cover) echo course.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=900
doc() {  # DOC CPU: a plain build, then one with the report, each in a fresh copy
  local d=$1 c=$2 m; m=$(main_of $d)
  local k=$3 t=$1.$3; cp -a "$D/$d" "$J/a-$t"; cp -a "$D/$d" "$J/b-$t"
  (cd "$J/a-$t" && PHITEX_CACHE_DIR=$J/ca-$t taskset -c $c timeout 800 $P build --exact-pdf --no-synctex -j 1 "$m" > "$O/$t.warm" 2>&1; echo "$t plain exit $? md5 $(md5sum < "${m%.tex}.pdf" | cut -c1-10)" >> "$S")
  (cd "$J/b-$t" && RUST_BACKTRACE=1 PHITEX_SKEL_TRACE=$SKTRACE PHITEX_SKEL_MODE=$k PHITEX_SKEL=$O/$t.tsv PHITEX_CACHE_DIR=$J/cb-$t taskset -c $c timeout ${SKEL_LIMIT:-200} $P build ${V:-} --exact-pdf --no-synctex -j 1 "$m" > "$O/$t.out" 2>&1; echo "$t skel exit $? md5 $(md5sum < "${m%.tex}.pdf" | cut -c1-10)" >> "$S")
}
# (each document on a core of its own, side by side: a run's shares are compared
# within that run only, these are no timings of a build)
i=0
for d in $DOCS; do for k in $MODES; do doc $d ${cores[$i]} $k & i=$((i + 1)); done; done; wait
grep -h "^skeleton:\|^error:\|panicked" "$O"/*.out | cut -c1-700 | head -20 | tee -a "$S"
for d in $DOCS; do for k in $MODES; do echo "=== $d.$k" | tee -a "$S"; python3 bench/par106/skel.py "$O/$d.$k.tsv" 2>&1 | tee -a "$S"; done; done
gzip -f "$O"/*.tsv
exit 0
