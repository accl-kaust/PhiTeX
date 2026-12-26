#!/bin/bash
# gab.sh: clean builds, alternating on one node: BASE's binary (base), this tree's
# (STARTS=1: a finished build's starts and loop-backs kept, @ in ENVS.)
# (new), it with the guide (feed) and it with each of ENVS="A=1,B=2" (v0, v1, ...). KINDS, DOCS, JS, REPS.
set -u
R=$PWD; O=$r/log; mkdir -p "$O"; S=$r/summary.txt; BASE=${BASE:-ce81c2aaf}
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
# (a build's worker saves its graph after the command has returned: waited
# for, or it writes into the next build's cache and runs on its cores)
gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() {  # DOC J BIN KIND LOG [env...]
  local d=$1 j=$2 b=$3 k=$4 log=$5 m e; shift 5; m=$(main_of $d)
  gone; rm -rf "$w"/run-*; no=$((${no:-0}+1)); local u=$w/run-$no; mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; [ -d "$w/c-$d-$b" ] && cp -a "$w/c-$d-$b" "$u/cc"; rm -f "$u/wd/${m%.tex}.pdf"
  (cd "$u/wd" && TIMEFORMAT='%R %U' && time env PHITEX_STARTS_REPORT=1 PHITEX_CACHE_DIR=$u/cc "$@" timeout ${LIMIT:-300} taskset -c $cores "$w/b/$b/phitex" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo $? > e.txt) 2> "$w/time.txt"
  e=$(cat "$u/wd/e.txt")
  [ $k = warm ] && { gone; cp -a "$u/cc" "$w/c-$d-$b"; rm -rf "$w/c-$d-$b/docs"; }
  say "$k $d j$j wall $(tail -1 "$w/time.txt") exit $e md5 $(md5sum < "$u/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10) | $(grep -ahE '^(ahead|guide|guided|starts):' "$u/wd/err.txt" | cut -c1-260 | tr '\n' ';')"
  [ $e = 0 ] || tail -4 "$u/wd/err.txt" | cut -c1-400 | tee -a "$S"
  [ "$log" = - ] || gzip -c "$u/wd/err.txt" > "$O/$log.gz"
}
bins=new; case " $KINDS " in *" base "*) bins="base new" ;; esac; [ -z "${LOGS:-}" ] || bins="$bins po"
for d in $DOCS; do for b in $bins; do one $d 8 $b warm - PHITEX_GRAPH=sync; done; [ -z "${STARTS:-}" ] || one $d 8 new starts - PHITEX_STARTS_OUT=$w/st-$d; done
IFS=';,' read -ra vs <<< "$ENVS"
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do
  ks=$KINDS; [ $((i % 2)) = 0 ] && ks=$(echo $KINDS | tr ' ' '\n' | tac | tr '\n' ' ')
  for k in $ks; do case $k in base) one $d $j base base - ;; new) one $d $j new new - ;; feed) one $d $j new feed - PHITEX_GUIDE=1 ;; esac; done
  for k in "${!vs[@]}"; do e=${vs[$k]//+/ }; one $d $j new "v$k" - ${e//@/$w/st-$d}; done
done; done; done
[ -z "${LOGS:-}" ] || for d in $DOCS; do one $d ${LOGJ:-8} po log $d PHITEX_GUIDE=1 PHITEX_STANDS_TRACE=1 PHITEX_RUN_LOG=1 PHITEX_INTERMED_LOG=1; done
say; say "medians, s"
awk '/ wall /&&$1!="warm"&&$1!="log"&&$1!="starts"{k=$2" "$3" "$1; if($8!=0){f[k]++; v[k]=v[k]""; next} v[k]=v[k]" "$5; m[$2]=m[$2]" "$10} END{for(k in v){n=split(v[k],x," "); for(i=2;i<=n;i++){t=x[i]+0;for(j=i-1;j>0&&x[j]+0>t;j--)x[j+1]=x[j];x[j+1]=t} print k, x[int((n+1)/2)], "min", x[1], "max", x[n], "n", n, "failed", f[k]+0} for(d in m){n=split(m[d],x," "); delete u; for(i=1;i<=n;i++)u[x[i]]++; l=""; for(y in u)l=l" "y"x"u[y]; print "md5", d, l}}' "$S" | sort | tee -a "$S"
echo "builds over 1.8x their kind's median: $(awk '/ wall /&&$1!="warm"{print $2" "$3" "$1, $5}' "$S" | sort -k1,3 -k4n | awk '{k=$1" "$2" "$3; if(k!=p){n=0;p=k} n++; v[k" "n]=$4; c[k]=n} END{for(k in c){m=v[k" "int((c[k]+1)/2)]; for(i=1;i<=c[k];i++) if(v[k" "i]>1.8*m) x++} print x+0}')" | tee -a "$S"
