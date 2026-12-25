#!/bin/bash
# pre.sh: clean builds with the base and the new binary, interleaved, on the
# node's local disk: the new with no load records (norec), with them (new),
# the base with its own (base). Each document also with an empty body
# (NAME-pre: its preamble alone; para4000,
# plain TeX, has none). REPS, JS, DOCS.
#
# The binaries: BASE_REV's and this tree's, built here.
set -u
R=$PWD; O=$r/log; mkdir -p "$O" "$w/b"/{base,new,newpo,basepo}; S=$r/summary.txt
REPS=${REPS:-5} JS=${JS:-"1 8 16"} DOCS=${DOCS:-"acm grail amsldoc"} BASE_REV=${BASE_REV:-f4865a5eb}
git worktree add -q --detach "$w/baset" $BASE_REV 2>/dev/null || git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q $BASE_REV
cp -an upstream "$w/baset/" 2>/dev/null
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli ${3:+--features $3} > "$r/build-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/b/$2/phitex") || { echo "build $2 failed" >> "$S"; tail -30 "$r/build-$2.txt" >> "$S"; }; }
F=phitex-tex/profile,phitex-tex/observe
b . new & b . newpo $F & b "$w/baset" base & b "$w/baset" basepo $F & wait
[ -x "$w/b/new/phitex" ] && [ -x "$w/b/base/phitex" ] || exit 1
. bench/par106/common.sh
empty() {  # the document with its body gone: its preamble alone
  local d=$1 m; m=$(main_of $1); cp -a "$D/$d" "$D/$d-pre"
  python3 - "$D/$d-pre/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
}
mof() { main_of ${1%-pre}; }
warm() {  # (PHITEX_GRAPH=sync: the kept runs written before the command returns)
  # DOC BIN: a cache with the format and the loads' records
  local m; m=$(mof $1); rm -rf "$w/wd" "$w/c-$1-$2"
  for i in 1 2; do rm -rf "$w/wd" "$w/c-$1-$2/docs"; cp -a "$D/$1" "$w/wd"; rm -f "$w/wd/${m%.tex}.pdf"
    (cd "$w/wd" && PHITEX_GRAPH=sync PHITEX_CACHE_DIR=$w/c-$1-$2 "$w/b/$2/phitex" build --exact-pdf --no-synctex -j 8 "$m" > "$O/warm-$1-$2.txt" 2>&1) || { say "FAILED warm $1 $2"; tail -5 "$O/warm-$1-$2.txt" >> "$S"; }
  done; rm -rf "$w/c-$1-$2/docs"
}
# (a build's worker saves its graph after the command has returned: waited
# for, or it writes into the next build's cache and runs on its cores)
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
one() {  # DOC J BIN CASE LOG
  local d=$1 j=$2 b=$3 m; gone; m=$(mof $d); rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; rm -f "$w/wd/${m%.tex}.pdf"; cp -a "$w/c-$d-$b" "$w/cc"
  [ $4 = norec ] || [ $4 = bnorec ] && find "$w/cc" -type d \( -name '*.pkgrecs' -o -name '*.pkgmemo' \) -prune -exec rm -rf {} +
  (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc ${ENVS:-} bash -c 'TIMEFORMAT="%R %U %S"; time taskset -c '"$cores"' timeout 650 '"$w/b/$b/phitex"' build --exact-pdf --no-synctex -j '"$j $m"' > out.txt 2> err.txt' 2> t.txt; echo $? > e.txt)
  say "$4 $d j$j $(tail -1 "$w/wd/t.txt" | cut -d' ' -f1) exit $(cat "$w/wd/e.txt") md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
  [ "${5:--}" = - ] || cp "$w/wd/err.txt" "$O/$5"
}
ALL=""; for d in $DOCS; do doc $d; ALL="$ALL $d"; [ $d = para4000 ] && continue; empty $d; ALL="$ALL $d-pre"; done
for d in $ALL; do for b in base new; do warm $d $b; done; done
find "$w/c-acm-new" -name "*" -type f -path '*.pkgmemo*' -printf "%s %f\n" 2>/dev/null | sort -rn | head -4 >> "$S"
for i in $(seq $REPS); do for d in $ALL; do for j in $JS; do one $d $j base base; one $d $j base bnorec; one $d $j new norec; one $d $j new new; done; done; done
for d in $ALL; do for b in basepo newpo; do warm $d $b; for j in $JS; do ENVS="PHITEX_GRAPH=0 PHITEX_ROUND_ACCT=1 PHITEX_PKG_STATS=1 PHITEX_PKG_TRACE=1 PHITEX_TEX_TIME=1" one $d $j $b $b $d-$b-j$j.err; grep -ha "^pkgmemo: [0-9]* loads\|^acct: [0-9]* runs" "$O/$d-$b-j$j.err" | cut -c1-260 >> "$S"; done; done; done
echo >> "$S"; echo "medians, s (min-max); md5s" >> "$S"
awk '($1=="base"||$1=="bnorec"||$1=="norec"||$1=="new")&&$6==0{k=$2" "$3; a[k" "$1]=a[k" "$1]" "$4; ks[k]=1; m[k" "$8]=1} END{for(k in ks){l=k; for(c in z)delete z[c]; split("bnorec norec base new",cs," "); for(i=1;i<=4;i++){n=split(a[k" "cs[i]],v," "); asort(v); l=l"  "cs[i]" "v[int((n+1)/2)]" ("v[1]"-"v[n]")"} s=""; for(x in m){split(x,q," "); if(q[1]" "q[2]==k)s=s" "q[3]} print l"  md5"s}}' "$S" | sort >> "$S"
exit 0
