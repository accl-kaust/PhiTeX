#!/bin/bash
# starts.sh: clean builds, plain and on the start states a finished build of
# the document left (PHITEX_STARTS_OUT, _IN, docs/spec-settled-checks.md §1),
# each a new process with no record of the document, interleaved. The
# "starts:" lines are the evaluations' own counts and times.
# DOCS, JS, REPS: what is run; LOGS=1 adds a profile build's run logs at each of
# LOGJS (8);
# ENVS="A=1;B=2 C=3" adds variants of the build on starts.
set -u
R=$PWD; T=$w/t; O=$r/log; mkdir -p "$O"; S=$r/summary.txt
REPS=${REPS:-3} JS=${JS:-"1 8 16"} DOCS=${DOCS:-"amsldoc acm para4000 grail"} N=${N:-3} ENVS=${ENVS:-}
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$T-rel cargo build -q --release -p phitex-cli > "$r/build-rel.txt" 2>&1 & a=$!
[ -z "${LOGS:-}" ] || CARGO_TARGET_DIR=$T-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build-po.txt" 2>&1
po=$?
wait $a || { say "release build failed"; tail -30 "$r/build-rel.txt"; exit 1; }
[ $po = 0 ] || { say "profile build failed"; tail -30 "$r/build-po.txt"; exit 1; }
rm -rf "$w/b" "$w"/c-* "$w/docs"
mkdir -p "$w"/b/{rel,po}; cp $T-rel/release/phitex "$w/b/rel/"; [ -z "${LOGS:-}" ] || cp $T-po/release/phitex "$w/b/po/"
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
say "node ${SLURMD_NODENAME:-$(cat /proc/sys/kernel/hostname)}, cores $cores, load $(cut -d' ' -f1 /proc/loadavg)"
D=$w/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null
cp -r ci/research/acmart/. "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
bad=0
# (a build's worker keeps its loads' records and its graph after the command has
# returned: waited for before the next, which it would slow)
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
one() {  # DOC J BIN TAG LOG [env...]
  local d=$1 j=$2 b=$3 tag=$4 log=$5 m; shift 5; m=$(main_of $d)
  rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$w/c-$d-$b" ] && cp -a "$w/c-$d-$b" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && TIMEFORMAT='%R %U' && time env PHITEX_CACHE_DIR=$w/cc "$@" timeout 650 taskset -c $cores "$w/b/$b/phitex" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo $? > e.txt) 2> "$w/time.txt"
  local e; e=$(cat "$w/wd/e.txt"); gone
  if [ "$tag" = warm ]; then rm -rf "$w/c-$d-$b"; cp -a "$w/cc" "$w/c-$d-$b"; rm -rf "$w/c-$d-$b/docs"; fi
  say "$b $tag $d j$j wall $(tail -1 "$w/time.txt") exit $e md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
  grep -aE '^(starts|perfect [0-9])' "$w/wd/err.txt" | sed "s/^/$tag $d j$j /" | tee -a "$S"
  [ "$e" = 0 ] || { bad=1; tail -5 "$w/wd/err.txt" | cut -c1-400 | tee -a "$S"; }
  [ "$log" = - ] || gzip -c "$w/wd/err.txt" > "$O/$log.gz"
}
bins=rel; [ -z "${LOGS:-}" ] || bins="rel po"
for d in $DOCS; do for b in $bins; do one $d 8 $b warm -; done; one $d 1 rel out - PHITEX_STARTS_OUT=$w/starts-$d; ls -la "$w/starts-$d" | awk '{print $5, "bytes of starts"}' | tee -a "$S"; done
IFS=';' read -ra vs <<< "$ENVS"
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do
  one $d $j rel plain - PHITEX_STARTS_REPORT=1
  one $d $j rel starts - PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w/starts-$d
  for k in "${!vs[@]}"; do one $d $j rel "v$k" - PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w/starts-$d ${vs[$k]}; done
done; done; done
[ -z "${LOGS:-}" ] || for d in $DOCS; do for j in ${LOGJS:-8}; do one $d $j po log $d-j$j PHITEX_END_CHECK=1 PHITEX_STANDS_TRACE=1 PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w/starts-$d PHITEX_RUN_LOG=1 PHITEX_INTERMED_LOG=1; done; done
say; say "medians of the builds' walls, s"
awk '$1=="rel" && $5=="wall"{k=$3" "$4" "$2; v[k]=v[k]""; if($9!=0){f[k]++; next} v[k]=v[k]" "$6} END{for(k in v){n=split(v[k],x," "); asort(x); print k, x[int((n+1)/2)], "min", x[1], "max", x[n], "n", n, "failed", f[k]+0}}' "$S" | sort | tee -a "$S"
exit $bad
