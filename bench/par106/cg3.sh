#!/bin/bash
# cg3.sh CLASS: the first build of pairs.py's document B after A, -j1,
# instructions of the base (BASE_REV) and of this tree by function
# (exclusive), the largest differences.
set -u
S=$r/summary.txt; . bench/par106/common.sh; c=${1:-article}; export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 LC_ALL=C.UTF-8
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-f972e3420}
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --profile fastdev -p phitex-cli > "$r/b-$2.txt" 2>&1; mkdir -p "$w/cb/$2"; cp "$w/t-$2/fastdev/phitex" "$w/cb/$2/phitex"); }
b . new & b "$w/baset" base & wait
for v in base new; do ( for d in a b; do mkdir -p "$w/$v-$d"; python3 - $c $d > "$w/$v-$d/$d.tex" <<'PY'
import os, sys
os.environ["w"] = "/tmp"
exec(open("bench/par106/pairs.py").read().split("def put(")[0])
print(doc(CLASSES[sys.argv[1]][0], sys.argv[2]))
PY
  done
  export PHITEX_CACHE_DIR=$w/c-$v
  cd "$w/$v-a"; PHITEX_GRAPH=sync "$w/cb/$v/phitex" build --exact-pdf --no-synctex -j 1 a.tex > /dev/null 2>&1
  cd "$w/$v-b"; PHITEX_GRAPH=0 valgrind --tool=callgrind --callgrind-out-file="$r/$v.cg" "$w/cb/$v/phitex" build --exact-pdf --no-synctex -j 1 b.tex > "$r/$v.txt" 2>&1
  callgrind_annotate --threshold=100 "$r/$v.cg" > "$r/$v.ann" 2>/dev/null; callgrind_annotate --inclusive=yes --threshold=100 "$r/$v.cg" > "$r/$v.inc" 2>/dev/null; gzip "$r/$v.cg" ) & done; wait
for k in ann inc; do echo "== $k" >> "$S"; python3 - "$r" $k >> "$S" <<'PY'
import re,sys,collections
def load(f):
    c=collections.Counter()
    for l in open(f,errors='replace'):
        m=re.match(r'\s*([\d,]+) \(\s*[\d.]+%\)\s+(.*)',l)
        if m:
            n=re.sub(r'^.*?:(?=[<a-zA-Z_])','',m[2]); n=re.sub(r' \[.*','',n); n=re.sub(r"'2$",'',n)
            c[n]+=int(m[1].replace(',',''))
    return c
a,b=load(f'{sys.argv[1]}/base.{sys.argv[2]}'),load(f'{sys.argv[1]}/new.{sys.argv[2]}')
print('total M',a['PROGRAM TOTALS']/1e6,b['PROGRAM TOTALS']/1e6)
for k,d in sorted(((k,b[k]-a[k]) for k in set(a)|set(b)),key=lambda x:-abs(x[1]))[:40]: print(f"{d/1e6:9.1f} M  base {a[k]/1e6:8.1f} new {b[k]/1e6:8.1f}  {k[:150]}")
PY
done
exit 0
