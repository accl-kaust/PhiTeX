#!/bin/bash
# startloop.sh: N clean builds of each of DOCS on its starts at -j J, for each
# variant of ENVS ("A=1;B=2", "-" for none), every PDF's md5 against the build
# with no start; the log and the engine's reports of those that failed are kept.
# LOGS=1: a profile build (add PHITEX_RUN_LOG=1 PHITEX_RUNS_PER_NODE=n to ENVS).
set -u
R=$PWD; S=$r/summary.txt; mkdir -p "$r"; N=${N:-100} DOCS=${DOCS:-amsldoc} J=${J:-8} ENVS=${ENVS:--}
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$w/t-${LOGS:+po}rel cargo build -q --release -p phitex-cli ${LOGS:+--features phitex-tex/profile,phitex-tex/observe} > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt"; exit 1; }
rm -rf "$w/b" "$w"/c-* "$w/docs"; mkdir -p "$w/b"; cp "$w/t-${LOGS:+po}rel/release/phitex" "$w/b/phitex"
D=$w/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
bad=0
b() {  # DOC J [env...]: leaves $e, $m5
  local d=$1 j=$2 m; shift 2; m=$(main_of $d); rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$w/c-$d" ] && cp -a "$w/c-$d" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc "$@" timeout ${LIMIT:-60} "$w/b/phitex" build -v --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt); e=$?; m5=$(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)
}
for d in $DOCS; do
  b $d 8; cp -a "$w/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"; b $d 1 PHITEX_STARTS_OUT=$w/starts-$d; want=$m5; say "$d j1 md5 $want exit $e"
  IFS=';' read -ra vs <<< "$ENVS"
  for v in "${vs[@]}"; do x=$v; [ "$v" = - ] && x=A=1; f=0 q=0 runs=""
    for i in $(seq $N); do b $d $J PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w/starts-$d $x
      runs="$runs $(sed -n 's/^starts:.*nodes, \([0-9]*\) runs.*/\1/p' "$w/wd/err.txt" | head -1)"
      [ $e = 0 ] || { f=$((f+1)); k=$r/$d-${v//[^A-Za-z0-9]/_}-$i; mkdir -p "$k"; gzip -c "$w/wd/err.txt" > "$k/err.gz"; cp -r "$w/cc/reports" "$k/" 2>/dev/null; continue; }
      [ "$m5" = "$want" ] || { q=$((q+1)); say "WRONG $d $v build $i md5 $m5"; }
    done
    [ $f = 0 ] && [ $q = 0 ] || bad=1
    say "$d j$J [$v] $N builds: $f failed, $q wrong; runs min/median/max $(echo $runs | tr ' ' '\n' | sort -n | awk '{a[NR]=$1} END{print a[1], a[int((NR+1)/2)], a[NR]}')"
  done
done
exit $bad
