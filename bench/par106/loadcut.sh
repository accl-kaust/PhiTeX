#!/bin/bash
# loadcut.sh: a package load cut at its large files (Run::load_cut), by the
# size a file is large from (CUTS, bytes; -: no cut): the preambles of DOCS
# (their bodies empty) and the documents whole, no records, observe build,
# interleaved: medians of REPS, the PDF, the cuts taken and why others were not.
set -u
S=$r/summary.txt; . bench/par106/common.sh; mkdir -p "$r/log"
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$S"; exit 1; }
b=$w/b/cut/phitex; mkdir -p "$w/b/cut"; cp "$w/t/release/phitex" "$b"
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
ALL=""
for d in ${DOCS:-acm amsldoc grail}; do doc $d; m=$(main_of $d); cp -a "$D/$d" "$D/$d-pre"; ALL="$ALL $d-pre $d"
  python3 - "$D/$d-pre/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
done
one() {  # DOC J CUT ENV... -> $w/err.txt, $w/t.txt
  local d=$1 j=$2 c=$3 m; m=$(main_of ${1%-pre}); shift 3; gone; rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; rm -f "$w/wd/${m%.tex}.pdf"; cp -a "$w/c-$d" "$w/cc"
  [ $c = - ] && c=
  (cd "$w/wd" && TIMEFORMAT=%R && time env PHITEX_CACHE_DIR=$w/cc PHITEX_GRAPH=0 PHITEX_LOAD_CUT=$c "$@" taskset -c $cores "$b" build --exact-pdf --no-synctex -j $j $m > /dev/null 2> "$w/err.txt") 2> "$w/t.txt"
  md5=$(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)
}
for d in $ALL; do m=$(main_of ${d%-pre}); rm -rf "$w/wd"; cp -a "$D/$d" "$w/wd"
  (cd "$w/wd" && PHITEX_CACHE_DIR=$w/c-$d PHITEX_GRAPH=sync "$b" build --exact-pdf --no-synctex -j 8 $m > /dev/null 2>&1); gone
  find "$w/c-$d" -type d \( -name '*.pkgrecs' -o -name '*.pkgmemo' -o -name docs \) -prune -exec rm -rf {} +
done
C=${CUTS:-"- 150000 60000 20000"}
for i in $(seq ${REPS:-7}); do for d in $ALL; do for j in ${JS:-1 8}; do for c in $C; do one $d $j $c; echo "$d j$j $c $(tail -1 "$w/t.txt") $md5" >> "$r/times.txt"; done; done; done; done
for d in $ALL; do for c in $C; do [ $c = - ] && continue; one $d 1 $c PHITEX_CUT_TRACE=1; grep -a ", a load, " "$w/err.txt" > "$r/log/$d-$c.txt"
  say "$d $c: $(grep -c 'commands: cut,' "$r/log/$d-$c.txt") cut; not: $(sed -n 's/.*commands: \([^,]*\), conds.*/\1/p' "$r/log/$d-$c.txt" | grep -v '^cut$' | sort | uniq -c | sort -rn | head -4 | tr '\n' ';')"; done; done
python3 - "$r/times.txt" <<'PY' | tee -a "$S"
import sys, collections, statistics as st
t=collections.defaultdict(list); p=collections.defaultdict(set)
for l in open(sys.argv[1]):
    f=l.split(); t[f[0],f[1],f[2]].append(float(f[3])); p[f[0]].add(f[4] if len(f)>4 else 'none')
for (d,j,c),v in t.items():
    b=st.median(t[d,j,'-']); print(f"{d:12s} {j:3s} {c:>7s} {st.median(v):.3f} ({min(v):.3f}-{max(v):.3f}) {st.median(v)/b:.3f}x")
for d,s in p.items(): print(d,"PDFs",*sorted(s))
PY
exit 0
