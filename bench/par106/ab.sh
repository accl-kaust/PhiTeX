#!/bin/bash
# ab.sh BASE_REV: clean builds with no prediction, BASE_REV's release binary
# and this tree's alternating on one node, on local disk, every PDF's md5
# compared; then stress::a_read_of_an_unchanged_field_is_cheap of each,
# alternating, release and debug. DOCS, JS, REPS; READS=n repeats of the test.
set -u
R=$PWD; S=$r/summary.txt; mkdir -p "$r"; base=$1
REPS=${REPS:-7} JS=${JS:-"1 8 16"} DOCS=${DOCS:-"amsldoc acm para4000"} READS=${READS:-9}
say() { echo "$*" | tee -a "$S"; }
s=$w/src-base; rm -rf "$s"; mkdir -p "$s"; git archive "$base" | tar -x -C "$s"; ln -s "$R/upstream" "$s/upstream"
bins() { sed -n 's/^ *Executable .*(\(.*tests-.*\))$/\1/p' "$1"; }
for n in base new; do
  src=$R; [ $n = base ] && src=$s
  (cd "$src" && CARGO_TARGET_DIR=$w/t-ab-$n cargo build -q --release -p phitex-cli) > "$r/build-$n.txt" 2>&1 || { say "$n build failed"; tail -30 "$r/build-$n.txt"; exit 1; }
  mkdir -p "$w/b/$n"; cp "$w/t-ab-$n/release/phitex" "$w/b/$n/phitex"
  for p in release debug; do
    f=--release; [ $p = debug ] && f=
    (cd "$src" && CARGO_TARGET_DIR=$w/t-ab-$n cargo test $f -p phitex-defuse --no-run) > "$r/test-$n-$p.txt" 2>&1 || { say "$n $p tests failed to build"; exit 1; }
    t=$(bins "$r/test-$n-$p.txt" | head -1); case $t in /*) ;; *) t=$src/$t ;; esac; cp "$t" "$w/b/$n/tests-$p"
  done
done
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
say "node ${SLURMD_NODENAME:-$(cat /proc/sys/kernel/hostname)}, cores $cores, load $(cut -d' ' -f1 /proc/loadavg), base $base"
D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
# (a build's worker keeps its loads' records and its graph after the command has
# returned: waited for before the next, which it would slow)
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
one() {  # DOC J BIN TAG
  local d=$1 j=$2 b=$3 m e; m=$(main_of $d)
  rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$w/c-$d-$b" ] && [ $4 != warm ] && cp -a "$w/c-$d-$b" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && TIMEFORMAT='%R %U' && time env PHITEX_CACHE_DIR=$w/cc timeout 650 taskset -c $cores "$w/b/$b/phitex" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo $? > e.txt) 2> "$w/time.txt"
  e=$(cat "$w/wd/e.txt"); gone
  [ $4 = warm ] && { rm -rf "$w/c-$d-$b"; cp -a "$w/cc" "$w/c-$d-$b"; rm -rf "$w/c-$d-$b/docs"; }
  say "$4 $b $d j$j wall $(tail -1 "$w/time.txt") exit $e md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
}
for d in $DOCS; do for b in base new; do one $d 8 $b warm; done; done
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do
  o="base new"; [ $((i % 2)) = 0 ] && o="new base"; for b in $o; do one $d $j $b run; done
done; done; done
first=${cores%%,*}
for p in release debug; do for i in $(seq $READS); do for b in base new; do
  taskset -c $first "$w/b/$b/tests-$p" stress::a_read_of_an_unchanged_field_is_cheap --nocapture --test-threads=1 > "$w/rd.txt" 2>&1; e=$?
  say "read $p $b exit $e finished $(sed -n 's/.*finished in \(.*\)s$/\1/p' "$w/rd.txt") $(grep -ao 'costs [0-9.a-z]*' "$w/rd.txt")"
done; done; done
say; say "medians, s"
awk '$1=="run"{k=$3" "$4" "$2; v[k]=v[k]" "$6; if($9!=0)b[k]++; m[$3]=m[$3]" "$11} $1=="read"{k="read "$2" "$3; v[k]=v[k]" "$7; if($5!=0)b[k]++}
  END{for(k in v){n=split(v[k],x," "); asort(x); print k, x[int((n+1)/2)], "min", x[1], "max", x[n], "n", n, "failed", b[k]+0} for(d in m){n=split(m[d],x," "); delete u; for(i=1;i<=n;i++)u[x[i]]++; l=""; for(y in u)l=l" "y"x"u[y]; print "md5", d, l}}' "$S" | sort | tee -a "$S"
