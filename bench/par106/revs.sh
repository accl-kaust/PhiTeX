#!/bin/bash
# revs.sh REV...: clean builds on starts, each REV on the starts it wrote itself,
# interleaved on the same cores: medians. DOCS, JS, REPS.
set -u
R=$PWD; S=$r/summary.txt; mkdir -p "$r" "$w/rv"; REPS=${REPS:-5} JS=${JS:-"1 8"} DOCS=${DOCS:-"amsldoc acm"}
for n in "$@"; do s=$w/src-$n; rm -rf "$s"; mkdir -p "$s"; git archive "$n" | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-rv cargo build -q --release -p phitex-cli) > "$r/build-$n.txt" 2>&1 || { tail -30 "$r/build-$n.txt"; exit 1; }
  mkdir -p "$w/rv/$n"; cp "$w/t-rv/release/phitex" "$w/rv/$n/"; done
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" 'BEGIN{n=split(al,p,",");for(i=1;i<=n;i++){m=split(p[i],q,"-");for(c=q[1];c<=(m>1?q[2]:q[1]);c++)ok[c]=1}} ok[$1]&&!seen[$2 "/" $3]++{printf "%s%s",s,$1;s=","}')
echo "node ${SLURMD_NODENAME:-?} cores $cores" | tee -a "$S"
D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
one() {  # DOC J REV TAG [env...]
  local d=$1 j=$2 n=$3 tag=$4 m=$1.tex; shift 4; [ $d = acm ] && m=sample-sigconf.tex; local b=$w/rv/$n/phitex c=$w/rc-$d-$n
  rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ $tag != warm ] && cp -a "$c" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && TIMEFORMAT=%R && time env PHITEX_CACHE_DIR=$w/cc "$@" taskset -c $cores "$b" build -v --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt) 2> "$w/time.txt"
  while pgrep -f "^$b " > /dev/null; do sleep 0.05; done; [ $tag = warm ] && { rm -rf "$c"; cp -a "$w/cc" "$c"; }
  echo "$tag $d j$j $n $(tail -1 "$w/time.txt") $(md5sum < "$w/wd/${m%.tex}.pdf" | cut -c1-10) $(grep -a '^starts' "$w/wd/err.txt" | tr -d ,)" >> "$r/runs.txt"
}
for d in $DOCS; do for n in "$@"; do one $d 8 $n warm; find "$w/rc-$d-$n" -name "graph*" -delete; one $d 1 $n out PHITEX_STARTS_OUT=$w/rs-$d-$n; done; done
for i in $(seq $REPS); do for d in $DOCS; do for j in $JS; do for n in "$@"; do one $d $j $n plain; one $d $j $n starts PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w/rs-$d-$n; done; done; done; done
awk '$1=="plain"||$1=="starts"{k=$2" "$1" "$3" "$4; v[k]=v[k]" "$5; m[$2]=m[$2]" "$6; c[k]=$15} END{for(k in v){n=split(v[k],x," "); asort(x); print k, x[int((n+1)/2)], "min", x[1], "runs", c[k]}}' "$r/runs.txt" | sort | tee -a "$S"
awk '{print $2, $6}' "$r/runs.txt" | sort | uniq -c | tee -a "$S"
