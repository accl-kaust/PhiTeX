#!/bin/bash
# callgrind.sh BASE_REV: instructions of a clean -j1 build of DOCS, BASE_REV's
# and this tree's, by function (own), the largest differences first.
set -u
R=$PWD; base=$1; DOCS=${DOCS:-"amsldoc para4000"}; s=$w/src-base; rm -rf "$s"; mkdir -p "$s"; git archive "$base" | tar -x -C "$s"; ln -s "$R/upstream" "$s/upstream"
export CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_STRIP=none
for n in base new; do src=$R; [ $n = base ] && src=$s
  (cd "$src" && CARGO_TARGET_DIR=$w/t-cg-$n cargo build -q --release -p phitex-cli) > "$r/build-$n.txt" 2>&1 || { tail -30 "$r/build-$n.txt"; exit 1; }; done
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=3000
D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,para4000}; cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/"
for d in $DOCS; do for n in base new; do (
  x=$w/cg-$d-$n; rm -rf "$x"; cp -a "$D/$d" "$x"; cd "$x"; export PHITEX_CACHE_DIR=$x/cc; b=$w/t-cg-$n/release/phitex
  $b build --exact-pdf --no-synctex -j 8 $d.tex > /dev/null 2>&1; rm -rf cc/docs; mv cc "$x.cc"; cd "$w"; rm -rf "$x"; cp -a "$D/$d" "$x"; mv "$x.cc" "$x/cc"; cd "$x"
  valgrind --tool=callgrind --trace-children=yes --callgrind-out-file="$x/cg.%p" $b build --exact-pdf --no-synctex -j 1 $d.tex > "$r/$d-$n.log" 2>&1; echo "$d $n exit $?"
  # (the engine is a child of the command: the largest)
  callgrind_annotate --threshold=99.9 --tree=none --inclusive=no "$(ls -S "$x"/cg.* | head -1)" > "$r/$d-$n.txt" ) & done; done; wait
python3 - "$r" $DOCS <<'P'
import re,sys
r=sys.argv[1]
def load(p):
    m={}
    for l in open(p,errors='replace'):
        x=re.match(r'\s*([\d,]+)\s*\(\s*[\d.]+%\)\s+(.*)',l)
        if x:
            k=x[2]
            if k.startswith('=>'): continue
            k=re.sub(r'^(\* )?\S*?\.(rs|c|h|S):','',k); k=re.sub(r'\s*\[.*','',k); k=re.sub(r"::h[0-9a-f]{16}|'\d+",'',k)
            m[k]=m.get(k,0)+int(x[1].replace(',',''))
    return m
for d in sys.argv[2:]:
    a,b=load(f'{r}/{d}-base.txt'),load(f'{r}/{d}-new.txt'); t='PROGRAM TOTALS'
    print(d,{k:f'{v/1e6:.0f}M' for k,v in (('base',a.get(t,0)),('new',b.get(t,0)))})
    for k in sorted(set(a)|set(b),key=lambda k:-abs(b.get(k,0)-a.get(k,0)))[:26]: print(f'{(b.get(k,0)-a.get(k,0))/1e6:9.1f}M {a.get(k,0)/1e6:9.1f} {b.get(k,0)/1e6:9.1f} {k[:130]}')
P
