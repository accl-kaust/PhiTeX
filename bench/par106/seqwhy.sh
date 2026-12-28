#!/bin/bash
# seqwhy.sh: the loads of corpus document LAST that records of the documents
# FIRST serve, built one after another in one cache; REVS revisions, REPS
# times, with the reason of each refusal.
set -u
S=$r/summary.txt; . bench/par106/common.sh; unset PHITEX_TIME_LIMIT_SECS
for v in $REVS; do git clone -q --shared . "$w/s-$v" && git -C "$w/s-$v" checkout -q $v 2>/dev/null
  (cd "$w/s-$v" && CARGO_TARGET_DIR=$w/o-$v cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/b-$v.txt" 2>&1 && mkdir -p "$w/b/$v" && cp "$w/o-$v/release/phitex" "$w/b/$v/phitex") || { tail "$r/b-$v.txt" >> "$S"; exit 1; }; done
gone() { while pgrep -x phitex > /dev/null; do sleep 0.05; done; }
one() {  # BIN CACHE J LOG DOC ENV...
  local b=$1 c=$2 j=$3 l=$4 d=$5; shift 5; rm -rf "$w/wd" "$c/docs"; cp -a "ci/research/$(dir_of $d)" "$w/wd"
  (cd "$w/wd" && env "$@" PHITEX_CACHE_DIR=$c PHITEX_GRAPH=sync PHITEX_PKG_TRACE=1 PHITEX_PKG_STATS=1 "$b" build --exact-pdf --engine xelatex --no-synctex -j $j $(file_of $d) > /dev/null 2> "$l"); gone; }
dir_of() { python3 -c "import json,sys;print(next(c['dir'] for c in json.load(open('ci/research.json'))['documents'] if c['id']==sys.argv[1]))" $1; }
file_of() { (cd "$OLDPWD" 2>/dev/null; python3 -c "import json,sys;print(next(c['main'] for c in json.load(open('$PWD0/ci/research.json'))['documents'] if c['id']==sys.argv[1]))" $1); }
PWD0=$PWD
for i in $(seq ${REPS:-5}); do for v in $REVS; do c=$w/c; rm -rf "$c"
  for d in $FIRST; do one "$w/b/$v/phitex" "$c" 8 "$r/$v-$i-$d.err" $d A=1; done
  for j in 1 8; do cp -a "$c" "$w/c2"; one "$w/b/$v/phitex" "$w/c2" $j "$r/$v-$i-last-$j.err" $LAST A=1; rm -rf "$w/c2"
    say "$v round $i -j$j: $(grep -a "^pkgmemo: [0-9]* loads" "$r/$v-$i-last-$j.err"); kept of the class: $(for f in "$w"/c2/formats/*.pkgmemo/*; do grep -qa "documentclass" "$f" 2>/dev/null; stat -c %s "$f"; done | sort -n | tail -3 | tr "\n" " "); $(grep -a "applied:\|none of" "$r/$v-$i-last-$j.err" | cut -c1-140 | tr '\n' ';')"; done
  cp -a "$c" "$w/c2"; one "$w/b/$v/phitex" "$w/c2" 1 "$r/$v-$i-why.err" $LAST PHITEX_MEMO_WHY=1; rm -rf "$w/c2"
  [ $i = 1 ] && grep -a "^memo-why" "$r/$v-$i-why.err" | cut -c1-170 | sort | uniq -c | sort -rn | head -14 >> "$S"
done; done
exit 0
