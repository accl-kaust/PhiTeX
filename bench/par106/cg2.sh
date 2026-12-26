#!/bin/bash
# cg2.sh: acm's preamble with no load records, -j1, instructions of the base
# and of this tree by function (exclusive), the largest differences.
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc acm; m=sample-sigconf.tex
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-f4865a5eb}
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --profile fastdev -p phitex-cli > "$r/b-$2.txt" 2>&1; mkdir -p "$w/cb/$2"; cp "$w/t-$2/fastdev/phitex" "$w/cb/$2/phitex"); }
b . new & b "$w/baset" base & wait
python3 - "$D/acm/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
for v in base new; do ( rm -rf "$w/d-$v"; cp -a "$D/acm" "$w/d-$v"; cd "$w/d-$v"; export PHITEX_CACHE_DIR=$w/c-$v PHITEX_GRAPH=0
  "$w/cb/$v/phitex" build --exact-pdf --no-synctex -j 1 $m > /dev/null 2>&1; rm -rf $w/c-$v/docs $w/c-$v/formats/*.pkg*
  valgrind --tool=callgrind --callgrind-out-file="$r/$v.cg" "$w/cb/$v/phitex" build --exact-pdf --no-synctex -j 1 $m > "$r/$v.txt" 2>&1
  callgrind_annotate --threshold=100 "$r/$v.cg" > "$r/$v.ann" 2>/dev/null; gzip "$r/$v.cg" ) & done; wait
python3 - "$r" >> "$S" <<'PY'
import re,sys,collections
def load(f):
    c=collections.Counter()
    for l in open(f,errors='replace'):
        m=re.match(r'\s*([\d,]+) \(\s*[\d.]+%\)\s+(.*)',l)
        if m:
            n=re.sub(r'^.*?:(?=[<a-zA-Z_])','',m[2]); n=re.sub(r' \[.*','',n); n=re.sub(r"'2$",'',n)
            c[n]+=int(m[1].replace(',',''))
    return c
a,b=load(sys.argv[1]+'/base.ann'),load(sys.argv[1]+'/new.ann')
print('total M',a['PROGRAM TOTALS']/1e6,b['PROGRAM TOTALS']/1e6)
for k,d in sorted(((k,b[k]-a[k]) for k in set(a)|set(b)),key=lambda x:-abs(x[1]))[:45]: print(f"{d/1e6:9.1f} M  base {a[k]/1e6:8.1f} new {b[k]/1e6:8.1f}  {k[:150]}")
PY
exit 0
