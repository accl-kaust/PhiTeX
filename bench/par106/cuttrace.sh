#!/bin/bash
# cuttrace.sh ID...: where the research corpus's loads are still cut.
set -u
S=$r/summary.txt; . bench/par106/common.sh
cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail "$r/build.txt" > "$S"; exit 1; }
b=$PWD/${CARGO_TARGET_DIR:-target}/fastdev/phitex; case ${CARGO_TARGET_DIR:-} in /*) b=$CARGO_TARGET_DIR/fastdev/phitex ;; esac
for id in "$@"; do
  read -r d m e < <(python3 -c "
import json,sys
c=next(c for c in json.load(open('ci/research.json'))['documents'] if c['id']==sys.argv[1]); print(c['dir'],c['main'],c['engine'])" $id)
  rm -rf "$w/ct" "$w/ctc-$id"; cp -r ci/research/$d "$w/ct"
  (cd "$w/ct" && PHITEX_GRAPH=sync PHITEX_CACHE_DIR=$w/ctc-$id PHITEX_CUT_TRACE=1 PHITEX_CAND_TRACE=1 PHITEX_PAGE_TRACE=1 PHITEX_PKG_TRACE=1 PHITEX_FOLD_TRACE=1 "$b" build --engine $e --exact-pdf -j 1 "$m" > /dev/null 2> "$r/$id.err")
  echo "== $id" >> "$S"; grep -a "not kept" "$r/$id.err" | cut -c1-200 >> "$S"
  n=$(grep -a "not kept: its run placed" "$r/$id.err" | head -1 | grep -o "load [0-9]*" | cut -d' ' -f2)
  grep -a "^cut: node $n \|node $n .*cut\|node $n (" "$r/$id.err" | grep -av ": none" | cut -c1-420 | head -6 >> "$S"
done
exit 0
