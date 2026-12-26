#!/bin/bash
# feed.sh: clean builds alternating on one node's local disk: BASE's binary,
# this tree's (new), this tree's with the skeleton's predictions (feed:
# PHITEX_GUIDE=1). KINDS, DOCS, JS, REPS; ENVS="A=1,B=2" adds feed variants;
# LOGS=1 one run log a document at -j8 (an observe build, not timed).
set -u
R=$PWD; O=$r/log; mkdir -p "$O"; S=$r/summary.txt; BASE=${BASE:-0226d23e8}
REPS=${REPS:-5} JS=${JS:-"1 8 16"} DOCS=${DOCS:-"amsldoc acm para4000 grail"} KINDS=${KINDS:-"base feed"} ENVS=${ENVS:-}
JS=${JS//,/ } DOCS=${DOCS//,/ } KINDS=${KINDS//,/ }
say() { echo "$*" | tee -a "$S"; }
mkdir -p "$w/b"; pids=()
case " $KINDS " in *" base "*)
  rm -rf "$w/base-src"; mkdir -p "$w/base-src"; git archive "$BASE" | tar x -C "$w/base-src"; ln -sfn "$R/upstream" "$w/base-src/upstream"
  (cd "$w/base-src" && CARGO_TARGET_DIR=$w/t-base cargo build -q --release -p phitex-cli) > "$r/build-base.txt" 2>&1 & pids+=($!) ;; esac
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli > "$r/build-new.txt" 2>&1 & pids+=($!)
[ -z "${LOGS:-}" ] || { CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build-po.txt" 2>&1 & pids+=($!); }
for p in "${pids[@]}"; do wait $p || { say "build failed"; grep -hA12 '^error' "$r"/build-*.txt | head -60; exit 1; }; done
for b in base new po; do [ -f "$w/t-$b/release/phitex" ] && mkdir -p "$w/b/$b" && cp "$w/t-$b/release/phitex" "$w/b/$b/phitex"; done
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
say "node ${SLURMD_NODENAME:-?} cores $cores load $(cut -d' ' -f1 /proc/loadavg)"
D=$w/docs; rm -rf "$D" "$w"/c-*; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
one() {  # DOC J BIN KIND LOG [env...]
  local d=$1 j=$2 b=$3 k=$4 log=$5 m e; shift 5; m=$(main_of $d)
  rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$w/c-$d-$b" ] && cp -a "$w/c-$d-$b" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && TIMEFORMAT='%R %U' && time env PHITEX_STARTS_REPORT=1 PHITEX_CACHE_DIR=$w/cc "$@" timeout ${LIMIT:-300} taskset -c $cores "$w/b/$b/phitex" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo $? > e.txt) 2> "$w/time.txt"
  e=$(cat "$w/wd/e.txt")
  [ $k = warm ] && { cp -a "$w/cc" "$w/c-$d-$b"; rm -rf "$w/c-$d-$b/docs"; }
  say "$k $d j$j wall $(tail -1 "$w/time.txt") exit $e md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10) | $(grep -ahE '^(starts|guided|guide):' "$w/wd/err.txt" | cut -c1-260 | tr '\n' ';')"
  [ $e = 0 ] || tail -4 "$w/wd/err.txt" | cut -c1-400 | tee -a "$S"
  [ "$log" = - ] || gzip -c "$w/wd/err.txt" > "$O/$log.gz"
}
bins=new; case " $KINDS " in *" base "*) bins="base new" ;; esac; [ -z "${LOGS:-}" ] || bins="$bins po"
for d in $DOCS; do for b in $bins; do one $d 8 $b warm -; done; done
IFS=';,' read -ra vs <<< "$ENVS"
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do
  ks=$KINDS; [ $((i % 2)) = 0 ] && ks=$(echo $KINDS | tr ' ' '\n' | tac | tr '\n' ' ')
  for k in $ks; do case $k in base) one $d $j base base - ;; new) one $d $j new new - ;; feed) one $d $j new feed - PHITEX_GUIDE=1 ;; esac; done
  for k in "${!vs[@]}"; do one $d $j new "v$k" - PHITEX_GUIDE=1 ${vs[$k]}; done
done; done; done
[ -z "${LOGS:-}" ] || for d in $DOCS; do one $d ${LOGJ:-8} po log $d PHITEX_GUIDE=1 PHITEX_STANDS_TRACE=1 PHITEX_RUN_LOG=1 PHITEX_INTERMED_LOG=1; done
say; say "medians, s"
awk '/ wall /&&$1!="warm"&&$1!="log"{k=$2" "$3" "$1; if($8!=0){f[k]++; v[k]=v[k]""; next} v[k]=v[k]" "$5; m[$2]=m[$2]" "$10} END{for(k in v){n=split(v[k],x," "); for(i=2;i<=n;i++){t=x[i]+0;for(j=i-1;j>0&&x[j]+0>t;j--)x[j+1]=x[j];x[j+1]=t} print k, x[int((n+1)/2)], "min", x[1], "max", x[n], "n", n, "failed", f[k]+0} for(d in m){n=split(m[d],x," "); delete u; for(i=1;i<=n;i++)u[x[i]]++; l=""; for(y in u)l=l" "y"x"u[y]; print "md5", d, l}}' "$S" | sort | tee -a "$S"
