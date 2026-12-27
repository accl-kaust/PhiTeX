#!/bin/bash
# tl.sh DOC...: the timeline (PHITEX_TEX_TIME, a profile build) of a build of each on the starts
# its last left, and with them off, -j J.
set -u
S=$r/summary.txt; mkdir -p "$r"; J=${J:-8}
CARGO_TARGET_DIR=$w/t-rel cargo build -q --release -p phitex-cli --features phitex-tex/profile > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt"; exit 1; }
b=$w/t-rel/release/phitex; D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" 'BEGIN{n=split(al,p,",");for(i=1;i<=n;i++){m=split(p[i],q,"-");for(c=q[1];c<=(m>1?q[2]:q[1]);c++)ok[c]=1}} ok[$1]&&!seen[$2 "/" $3]++{printf "%s%s",s,$1;s=","}')
for d in "$@"; do m=$d.tex; [ $d = acm ] && m=sample-sigconf.tex
  one() { rm -rf "$w/wd"; cp -a "$D/$d" "$w/wd"; (cd "$w/wd"; t=$(date +%s%N); env PHITEX_CACHE_DIR=$w/cc "$@" taskset -c $cores "$b" build -v --exact-pdf --no-synctex -j $J $m > out.txt 2> err.txt; echo "wall $((($(date +%s%N)-t)/1000000)) ms"); while pgrep -f "^$b " > /dev/null; do sleep .05; done; }
  rm -rf "$w/cc"; one PHITEX_STARTS=1
  for k in 1 2; do for v in PHITEX_STARTS=0 PHITEX_STARTS=1; do find "$w/cc" -name graph -delete; echo "== $d -j$J $v"; one PHITEX_TEX_TIME=1 PHITEX_MEMO_WHY=1 $v; cp "$w/wd/err.txt" "$r/$d-$v-$k.txt"; grep -aE "engine: |session: |cli: |push: |watch: |starts|^time|memo|kept" "$w/wd/err.txt" | cut -c1-150 | head -${LINES_:-120}; done; done
done > "$S" 2>&1
cat "$S"
