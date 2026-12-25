#!/bin/bash
# cg.sh: acm's preamble alone at -j1 under callgrind, its class applied from
# its kept run: where the instructions of the application go.
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc acm
cargo build -q --profile fastdev -p phitex-cli > "$r/build.txt" 2>&1 || { tail "$r/build.txt" > "$S"; exit 1; }
b=${CARGO_TARGET_DIR:-target}/fastdev/phitex; m=sample-sigconf.tex
rm -rf "$w/cgd" "$w/cgc"; cp -a "$D/acm" "$w/cgd"; cd "$w/cgd"
python3 - $m <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
export PHITEX_CACHE_DIR=$w/cgc
for i in 1 2; do rm -rf "$w/cgc/docs"; PHITEX_GRAPH=sync "$OLDPWD/$b" build --exact-pdf --no-synctex -j 1 $m > /dev/null 2>&1; done
rm -rf "$w/cgc/docs"
PHITEX_GRAPH=0 valgrind --tool=callgrind --callgrind-out-file="$r/cg.out" "$OLDPWD/$b" build --exact-pdf --no-synctex -j 1 $m > "$r/cg.txt" 2>&1
callgrind_annotate --inclusive=yes "$r/cg.out" 2>/dev/null | grep -v "^--" | cut -c1-210 | head -130 >> "$S"
callgrind_annotate "$r/cg.out" 2>/dev/null | cut -c1-210 | sed -n '20,70p' >> "$S"
gzip "$r/cg.out"
exit 0
