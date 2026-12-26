#!/bin/bash
# redo.sh DEV_REV: redo.py on each of DOCS (JS, REPS), dev's binary and this tree's.
set -u
R=$PWD; S=$r/summary.txt; O=$r/log; mkdir -p "$O" "$w/rb/dev" "$w/rb/new"; DOCS=${DOCS:-"amsldoc acm grail"} JS=${JS:-"1 8 16"} REPS=${REPS:-3}
s=$w/src-dev; rm -rf "$s"; mkdir -p "$s"; git archive "$1" | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"
(cd "$s" && CARGO_TARGET_DIR=$w/t-dev cargo build -q --release -p phitex-cli) > "$r/build-dev.txt" 2>&1 & a=$!
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli > "$r/build-new.txt" 2>&1 & b=$!
wait $a && wait $b || { tail -20 "$r"/build-*.txt; exit 1; }
cp "$w/t-dev/release/phitex" "$w/rb/dev/"; cp "$w/t-new/release/phitex" "$w/rb/new/"
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" 'BEGIN{n=split(al,p,",");for(i=1;i<=n;i++){m=split(p[i],q,"-");for(c=q[1];c<=(m>1?q[2]:q[1]);c++)ok[c]=1}} ok[$1]&&!seen[$2 "/" $3]++{printf "%s%s",s,$1;s=","}')
echo "node ${SLURMD_NODENAME:-?} cores $cores" | tee -a "$S"
D=$w/docs; rm -rf "$D"; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
for d in $DOCS; do case $d in acm) m=sample-sigconf.tex ;; *) m=$d.tex ;; esac
  python3 -I bench/par106/redo.py "$w/rb/dev/phitex" "$w/rb/new/phitex" "$D/$d" $m "$O" "$cores" "$JS" "$REPS" 2>&1 | tee -a "$S"; done
