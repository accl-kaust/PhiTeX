#!/bin/bash
# base.sh: clean builds of the cluster job's documents at each -j, interleaved,
# on the node's local disk ($w), and one profile build of each at -j1 and -j8 with
# the run logs, read by bench/intermed. REPS, JS, DOCS set what is run.
# Binaries: this tree's; BASE=<dir> under $w/bin adds another store's "rel" beside it.
set -u
R=$PWD; T=$w/t; O=$r/log; mkdir -p "$O"; S=$r/summary.txt
REPS=${REPS:-5} JS=${JS:-"1 8 16"} DOCS=${DOCS:-"amsldoc acm para4000 grail"}
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$T-rel cargo build -q --release -p phitex-cli > "$r/build-rel.txt" 2>&1 & a=$!
CARGO_TARGET_DIR=$T-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build-po.txt" 2>&1 & b=$!
wait $a || { say "release build failed"; tail -30 "$r/build-rel.txt"; exit 1; }
wait $b || { say "profile build failed"; tail -30 "$r/build-po.txt"; exit 1; }
# (the program must be named phitex: under another name it is a TeX engine, compat.rs)
mkdir -p "$w"/b/{rel,po}
cp $T-rel/release/phitex "$w/b/rel/"; cp $T-po/release/phitex "$w/b/po/"
# one thread of each core of the allocation
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
say "node ${SLURMD_NODENAME:-$(cat /proc/sys/kernel/hostname)} $(lscpu | sed -n 's/^Model name: *//p'), cores $cores, governor $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null), load $(cut -d' ' -f1 /proc/loadavg)"
D=$w/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null
sig=$(find "$(kpsewhich -var-value TEXMFDIST)" -name sample-sigconf.tex | head -1); say "acm: ${sig:-none}"
[ -n "$sig" ] && cp -rL "$(dirname "$sig")/." "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; cover) echo course.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
warm() {  # the format in the cache, no record of the document
  local m; m=$(main_of $1); rm -rf "$w/wd"; cp -a "$D/$1" "$w/wd"
  (cd "$w/wd" && PHITEX_CACHE_DIR=$w/c-$1-$2 "$w/b/$2/phitex" build --exact-pdf --no-synctex -j 8 "$m" > "$O/warm-$1-$2.txt" 2>&1); local e=$?; say "warm $1 $2: exit $e"
  [ $e = 0 ] && [ -s "$w/wd/${m%.tex}.pdf" ] || { say "FAILED: the warm build of $1"; tail -30 "$O/warm-$1-$2.txt" | tee -a "$S"; return 1; }
  rm -rf "$w/c-$1-$2/docs" "$w/wd"
}
one() {  # DOC J BIN LOG [env...]
  local d=$1 j=$2 b=$3 log=$4 m e; shift 4; m=$(main_of $d)
  rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; cp -a "$w/c-$d-$b" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc "$@" bash -c 'TIMEFORMAT="%R %U %S"; time taskset -c '"$cores"' timeout 650 '"$w/b/$b/phitex"' build --exact-pdf --no-synctex -j '"$j $m"' > out.txt 2> err.txt' 2> t.txt; echo $? > e.txt)
  say "$b $d j$j wall/user/sys $(tail -1 "$w/wd/t.txt") exit $(cat "$w/wd/e.txt") md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
  [ "$log" = - ] || gzip -c "$w/wd/err.txt" > "$O/$log.gz"
}
bad=0 good=""
for d in $DOCS; do if warm $d rel && warm $d po; then good="$good $d"; else bad=1; fi; done
DOCS=$good; [ -n "$DOCS" ] || exit 1
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do one $d $j rel -; done; done; done
for d in $DOCS; do for j in 1 8; do one $d $j po $d-j$j PHITEX_RUN_LOG=1 PHITEX_INTERMED_LOG=1; done; done
for d in $DOCS; do
  python3 $R/bench/intermed/parse.py "$O/$d-j8.gz" "$w/$d.pkl" > "$O/parse-$d.txt" 2>&1 && python3 $R/bench/intermed/classify.py "$w/$d.pkl" > "$O/classify-$d.txt" 2>&1; echo "classify $d exit $?" >> "$S"
  cp "$w/$d.pkl" "$O/" 2>/dev/null
done
echo; echo "medians"; awk '$1=="rel" && $9==0{k=$2" "$3; a[k]=a[k]" "$5} END{for(k in a){n=split(a[k],v," "); asort(v); print k, v[int((n+1)/2)], "min", v[1], "max", v[n], "n", n}}' "$S" 2>/dev/null | sort | tee -a "$S"
grep -E "^(rel|po) " "$S" | grep -qv " exit 0 " && bad=1
[ $bad = 0 ] || say "FAILED: some builds failed, see above"
exit $bad
