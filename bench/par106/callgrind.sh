#!/bin/bash
# callgrind.sh REV...: instructions of a clean -j1 build of DOCS (no graph
# loaded or saved) at each revision, and between each and the one before it
# the functions whose own counts differ most. CG_OPTS="--cache-sim=yes
# --branch-sim=yes": the misses too, in all.
set -u
R=$PWD; DOCS=${DOCS:-"amsldoc para4000"} TOP=${TOP:-14}
export CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_STRIP=none
rm -rf "$w/cgb"; for n in "$@"; do s=$w/src-$n; rm -rf "$s"; mkdir -p "$s"; git archive "$n" | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-cg cargo build -q --release -p phitex-cli) > "$r/build-$n.txt" 2>&1 || { tail -30 "$r/build-$n.txt"; exit 1; }
  mkdir -p "$w/cgb/$n"; cp "$w/t-cg/release/phitex" "$w/cgb/$n/phitex"; done  # (it goes by its own name)
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=3000 PHITEX_GRAPH=0
D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,para4000,acm}; cp -r ci/research/acmart/. "$D/acm/"; cp "$D/acm/sample-sigconf.tex" "$D/acm/acm.tex"; cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/"
for d in $DOCS; do for n in "$@"; do (
  x=$w/cg-$d-$n; rm -rf "$x"; cp -a "$D/$d" "$x"; cd "$x"; export PHITEX_CACHE_DIR=$x/cc; b=$w/cgb/$n/phitex
  $b build --exact-pdf --no-synctex -j 1 $d.tex > /dev/null 2>&1
  valgrind --tool=callgrind --trace-children=yes ${CG_OPTS:-} --callgrind-out-file="$x/cg.%p" $b build --exact-pdf --no-synctex -j 1 $d.tex > "$r/$d-$n.log" 2>&1; echo "$d $n exit $?"
  # (the engine is a child of the command: the largest count)
  f=$(grep -H "^totals:" "$x"/cg.* | sort -t' ' -k2 -n | tail -1 | cut -d: -f1)
  echo "$d $n $(grep -h "^events:\|^totals:" "$f" | tr "\n" " ")"
  callgrind_annotate --threshold=99.9 --tree=none --show=Ir --sort=Ir "$f" > "$r/$d-$n.txt" 2>/dev/null ) & done; done; wait
python3 - "$r" "$TOP" "$DOCS" "$@" <<'P'
import re,sys
r,top,docs,revs=sys.argv[1],int(sys.argv[2]),sys.argv[3].split(),sys.argv[4:]
def load(p):
    m={}
    for l in open(p,errors='replace'):
        x=re.match(r'\s*([\d,]+)\s*\(\s*[\d.]+%\)\s+(.*)',l)
        if not x or x[2].startswith('=>'): continue
        k=re.sub(r'\s*\[(/|\?\?\?).*','',x[2])
        if 'unidentified' in k or 'annotated' in k: continue
        k=re.sub(r"::h[0-9a-f]{16}|'\d+",'',re.sub(r'^(\* )?\S*?\.(rs|c|h|S):','',k))
        m[k]=m.get(k,0)+int(x[1].replace(',',''))
    return m
for d in docs:
    ms=[load(f'{r}/{d}-{n}.txt') for n in revs]; t='PROGRAM TOTALS'; b=ms[0].get(t,1)
    print('##',d,' '.join(f'{n}: {m.get(t,0)/1e6:.0f}M ({100*m.get(t,0)/b-100:+.2f}%)' for n,m in zip(revs,ms)))
    for (n0,a),(n1,c) in zip(list(zip(revs,ms)),list(zip(revs,ms))[1:]):
        print(f'-- {n0} -> {n1}')
        for k in sorted((set(a)|set(c))-{t},key=lambda k:-abs(c.get(k,0)-a.get(k,0)))[:top]: print(f'{(c.get(k,0)-a.get(k,0))/1e6:9.1f}M {a.get(k,0)/1e6:9.1f} {c.get(k,0)/1e6:9.1f} {k[:120]}')
P
