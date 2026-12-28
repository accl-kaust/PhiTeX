#!/bin/bash
# secondbuild.sh: a document's second build after one build alone (pre.sh and
# the others warm a cache with two): the loads its records serve, what refuses
# the others, and, with PHITEX_MEMO_CHECK, whether each leaves what its run
# does (not under PHITEX_MEMO_WHY, which reads on past the first mismatch and
# refused amsldoc's second load by that: mc 105769); with the date pinned and not, the first build at -j1 and -j8, a format
# there before and not. REVS: the revisions (this tree's: HEAD).
set -u
S=$r/summary.txt; . bench/par106/common.sh
for v in ${REVS:-HEAD}; do git clone -q --shared . "$w/s-$v" && git -C "$w/s-$v" checkout -q $v 2>/dev/null
  (cd "$w/s-$v" && CARGO_TARGET_DIR=$w/o-$v cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/b-$v.txt" 2>&1 && mkdir -p "$w/b/$v" && cp "$w/o-$v/release/phitex" "$w/b/$v/phitex") || { tail "$r/b-$v.txt" >> "$S"; exit 1; }; done
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
d=${DOC:-amsldoc}; doc $d; m=$(main_of $d); python3 - "$D/$d/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
one() {  # BIN CACHE J LOG ENV...
  local b=$1 c=$2 j=$3 l=$4; shift 4; rm -rf "$w/wd" "$c/docs"; cp -a "$D/$d" "$w/wd"
  (cd "$w/wd" && env "$@" PHITEX_CACHE_DIR=$c PHITEX_GRAPH=sync PHITEX_PKG_TRACE=1 "$b" build --exact-pdf --no-synctex -j $j $m > /dev/null 2> "$l"); gone; }
for i in $(seq ${REPS:-5}); do for v in ${REVS:-HEAD}; do b=$w/b/$v/phitex; for clock in pinned real; do for fmt in made there; do for j in 1 8; do
  E="A=1"; [ $clock = real ] && E="-u SOURCE_DATE_EPOCH -u FORCE_SOURCE_DATE"
  c=$w/c; rm -rf "$c"; n=$v-$clock-$fmt-j$j-$i
  if [ $fmt = there ]; then mkdir -p "$w/e"; printf '\\documentclass{article}\\begin{document}x\\end{document}\n' > "$w/e/e.tex"; (cd "$w/e" && PHITEX_CACHE_DIR=$c PHITEX_GRAPH=sync "$b" build e.tex > /dev/null 2>&1); gone; find "$c" -type d \( -name '*.pkgrecs' -o -name '*.pkgmemo' \) -prune -exec rm -rf {} +; fi
  one "$b" "$c" $j "$r/$n-1.err" $E; cp -a "$c" "$w/c2"
  one "$b" "$c" 8 "$r/$n-2.err" $E; rm -rf "$c"; mv "$w/c2" "$c"
  one "$b" "$c" 8 "$r/$n-check.err" $E PHITEX_MEMO_CHECK=1
  say "$n: $(grep -a "^pkgmemo: [0-9]* loads" "$r/$n-2.err" | cut -c10-); refused $(grep -a "none of" "$r/$n-2.err" | sed 's/.*load \([0-9]*\).*holds: /\1 /' | tr '\n' ';'); check: same $(grep -ac "memo-check.*same" "$r/$n-check.err") differ $(grep -ac "memo-check.*DIFFERS" "$r/$n-check.err")"
done; done; done; done; done
exit 0
