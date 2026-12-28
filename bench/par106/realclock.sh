#!/bin/bash
# realclock.sh: whether the loads' records serve a build at another time (no
# SOURCE_DATE_EPOCH, as a user has none; every other script here pins the
# date): the preambles of DOCS built twice, over a minute apart, then what
# refused a record and what its reads of the date were.
set -u
S=$r/summary.txt; . bench/par106/common.sh; unset SOURCE_DATE_EPOCH FORCE_SOURCE_DATE
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$S"; exit 1; }
b=$w/b/rc/phitex; mkdir -p "$w/b/rc"; cp "$w/t/release/phitex" "$b"
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
for d in ${DOCS:-acm grail amsldoc}; do doc $d; m=$(main_of $d); python3 - "$D/$d/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
done
for i in 1 2; do for d in ${DOCS:-acm grail amsldoc}; do m=$(main_of $d); rm -rf "$w/wd" "$w/c-$d/docs"; cp -a "$D/$d" "$w/wd"
  (cd "$w/wd" && PHITEX_CACHE_DIR=$w/c-$d PHITEX_GRAPH=sync PHITEX_PKG_TRACE=1 PHITEX_MEMO_WHY=1 "$b" build --exact-pdf --no-synctex -j 8 $m > /dev/null 2> "$r/$d-$i.err"); gone
  say "$d build $i at $(date +%H:%M:%S): $(grep -a "^pkgmemo: [0-9]* loads" "$r/$d-$i.err")"
  [ $i = 2 ] && grep -a "^memo-why" "$r/$d-$i.err" | cut -c1-200 | sort | uniq -c | sort -rn | head -12 >> "$S"; done; [ $i = 1 ] && sleep 65; done
exit 0
