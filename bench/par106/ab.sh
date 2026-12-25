#!/bin/bash
# ab.sh: clean builds by this tree and by commit BASE, interleaved on one node's
# local disk: what a change costs where its switches are off. REPS, JS, DOCS.
set -u
S=$r/summary.txt; BASE=${BASE:-0226d23e8}
REPS=${REPS:-7} JS=${JS:-1} DOCS=${DOCS:-"amsldoc acm grail"}
say() { echo "$*" | tee -a "$S"; }
mkdir -p "$w/base-src" && git archive "$BASE" | tar x -C "$w/base-src" || { say "no base source"; exit 1; }
[ -d upstream ] && [ ! -e "$w/base-src/upstream" ] && ln -s "$PWD/upstream" "$w/base-src/upstream"
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli > "$r/build-new.txt" 2>&1 & a=$!
(cd "$w/base-src" && CARGO_TARGET_DIR=$w/t-base cargo build -q --release -p phitex-cli) > "$r/build-base.txt" 2>&1 & b=$!
wait $a || { say "build failed: new"; exit 1; }; wait $b || { say "build failed: base"; exit 1; }
cpu=$(taskset -pc $$ | sed 's/.*: //; s/[,-].*//')
D=$w/abdocs; mkdir -p "$D"/{amsldoc,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp -r ci/research/acmart/. "$D/acm/"
for s in "$w"/bin/*/docs/*/; do [ -d "$s" ] && mkdir -p "$D/$(basename "$s")" && cp -a "$s." "$D/$(basename "$s")/"; done
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8
say "node ${SLURMD_NODENAME:-?} load $(cut -d' ' -f1 /proc/loadavg)"
one() {  # DOC J BIN REP: run 0 fills the format's cache
  local m x; m=$(main_of $1); x=$(mktemp -d "$w/ab-XXXXXX"); cp -a "$D/$1/." "$x/"
  mkdir -p "$w/ac-$1-$3"; rm -rf "$w/ac-$1-$3/docs"
  local pin=""; [ $2 = 1 ] && pin="taskset -c $cpu"
  (cd "$x" && PHITEX_CACHE_DIR=$w/ac-$1-$3 bash -c 'TIMEFORMAT="%R %U"; time '"$pin $w/t-$3/release/phitex"' build --exact-pdf --no-synctex -j '"$2 $m"' > /dev/null 2>&1' 2> t.txt)
  say "$3 $1 j$2 run $4 $(tail -1 "$x/t.txt") md5 $(md5sum < "$x/${m%.tex}.pdf" | cut -c1-10)"; rm -rf "$x"
}
for i in $(seq 0 $REPS); do for d in $DOCS; do for j in $JS; do for b in base new; do one $d $j $b $i; done; done; done; done
awk '($1=="base"||$1=="new") && $5>0{k=$2" "$3" "$1; a[k]=a[k]" "$6; m[k]=$9} END{for(k in a){n=split(a[k],v," "); for(i=2;i<=n;i++){t=v[i]+0;for(j=i-1;j>0&&v[j]+0>t;j--)v[j+1]=v[j];v[j+1]=t} print k, "median", v[int((n+1)/2)], "min", v[1], "max", v[n], "n", n, "md5", m[k]}}' "$S" | sort | tee -a "$S"
