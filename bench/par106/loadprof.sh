#!/bin/bash
# loadprof.sh: where the preambles of DOCS (their bodies empty) go, in a
# profile build: each load's run, the files in it by themselves, the build's
# phases; at JS, with the loads' records (rec) and without (norec).
set -u
S=$r/summary.txt; . bench/par106/common.sh
F=${F:-phitex-tex/profile}
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli --features $F > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$S"; exit 1; }
b=$w/b/prof/phitex; mkdir -p "$w/b/prof"; cp "$w/t/release/phitex" "$b"
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
for d in ${DOCS:-acm amsldoc grail}; do doc $d; m=$(main_of $d)
  [ -n "${WHOLE:-}" ] || python3 - "$D/$d/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
  for i in 1 2; do rm -rf "$w/c-$d/docs"; (cd "$D/$d" && PHITEX_CACHE_DIR=$w/c-$d PHITEX_GRAPH=sync "$b" build --exact-pdf --no-synctex -j 8 $m > /dev/null 2>&1); gone; done
  rm -rf "$w/c-$d/docs"; du -a "$w/c-$d" | sort -rn | head -40 > "$r/$d-cache.txt"
  for i in 1 2 3; do for k in rec norec; do for j in ${JS:-1 8}; do
    rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; cp -a "$w/c-$d" "$w/cc"
    [ $k = rec ] || find "$w/cc" -type d \( -name '*.pkgrecs' -o -name '*.pkgmemo' \) -prune -exec rm -rf {} +
    (cd "$w/wd" && TIMEFORMAT='%R %U %S' && time env PHITEX_CACHE_DIR=$w/cc PHITEX_GRAPH=0 PHITEX_TEX_TIME=1 PHITEX_RUN_TIMES=1 PHITEX_FILE_PROF=1 ${ENVS:-} taskset -c $cores "$b" build --exact-pdf --no-synctex -j $j $m > /dev/null 2> "$r/$d-$k-j$j-$i.log") 2> "$w/t.txt"
    say "$d $k j$j $(tail -1 "$w/t.txt")"; gone
  done; done; done
done
gzip "$r"/*-[12].log
exit 0
