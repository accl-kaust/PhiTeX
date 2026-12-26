#!/bin/bash
# bound.sh: what clean builds take if no first use of a font or an arrow tip
# ever moved a picture: DOCS with all of a finished build's first uses made at
# \begin{document} (both), the fonts' alone, the tips' alone, against the
# document as it is (plain), alternating on one node. A run log of plain and both.
set -u
R=$PWD; S=$r/summary.txt; O=$r/log; mkdir -p "$O"; DOCS=${DOCS:-grail}; DOCS=${DOCS//,/ } JS=${JS:-1,8,16} REPS=${REPS:-7}
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 & a=$!
CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build-po.txt" 2>&1 & b=$!
wait $a && wait $b || { grep -hA12 '^error' "$r"/build*.txt | head -40 | tee "$S"; exit 1; }
. bench/par106/common.sh; for k in new po; do mkdir -p "$w/b/$k"; cp "$w/t-$k/release/phitex" "$w/b/$k/phitex"; done
F=$R/bench/par106/firstuse; V=${V:-"plain both fonts tips"}
gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() { # DOC VARIANT J BIN KIND [env]
  local d=$1 v=$2 j=$3 b=$4 k=$5 m e; shift 5; m=$(main_of $d); gone; rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d-$v" "$w/wd"; [ -d "$w/c-$d" ] && cp -a "$w/c-$d" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && TIMEFORMAT='%R %U' && time env PHITEX_CACHE_DIR=$w/cc "$@" timeout 300 taskset -c $cores "$w/b/$b/phitex" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt; echo $? > e.txt) 2> "$w/time.txt"
  e=$(cat "$w/wd/e.txt"); say "$k $d-$v j$j wall $(tail -1 "$w/time.txt") exit $e md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"; [ $e = 0 ] || tail -5 "$w/wd/err.txt" | cut -c1-300 | tee -a "$S"; }
for d in $DOCS; do
  case $d in deck2) mkdir -p "$D/$d"; cp bench/group-cuts/deck2.tex "$D/$d/" ;; *) doc $d ;; esac
  m=$(main_of $d); mk() { cp -a "$D/$d" "$D/$d-$1"; cp "$F"/*.tex "$D/$d-$1/"; [ -z "$2" ] || sed -i "0,/^\\\\begin{document}/s//\\\\begin{document}$2/" "$D/$d-$1/$m"; }
  mk plain ''; mk rec '\\input{rec}'; one $d plain 8 new warm PHITEX_GRAPH=sync; gone; cp -a "$w/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"
  one $d rec 1 new rec; cp "$w/wd/firstuse.rec" "$r/$d.rec" || { find "$w/wd" "$w/cc" -name 'firstuse*'; exit 1; }
  sed 's/{.*//' "$r/$d.rec" | sort | uniq -c | tee -a "$S"
  mk both '\\input{play}'; mk fonts '\\def\\funotips{}\\input{play}'; mk tips '\\def\\funofonts{}\\input{play}'
  for v in both fonts tips; do cp "$r/$d.rec" "$D/$d-$v/firstuse.rec"; done
done
for i in $(seq $REPS); do for d in $DOCS; do for j in ${JS//,/ }; do o=$V; [ $((i%2)) = 0 ] && o=$(echo $V | tr ' ' '\n' | tac); for v in $o; do one $d $v $j new t; done; done; done; done
for d in $DOCS; do for v in plain both; do for j in 1 8; do one $d $v $j po log PHITEX_RUN_LOG=1; gzip -c "$w/wd/err.txt" > "$O/$d-$v-$j.gz"; done; done; done
say; awk '$1=="t"{k=$2" "$3; v[k]=v[k]" "$5; m[k]=m[k]" "$10} END{for(k in v){n=split(v[k],x," "); for(i=2;i<=n;i++){t=x[i]+0;for(j=i-1;j>0&&x[j]+0>t;j--)x[j+1]=x[j];x[j+1]=t} split(m[k],q," "); u=1; for(i=2;i<=n;i++) if(q[i]!=q[1]) u=0; print k, x[int((n+1)/2)], "min", x[1], "max", x[n], "n", n, u?"one PDF":"PDFS DIFFER"}}' "$S" | sort -V | tee -a "$S"
