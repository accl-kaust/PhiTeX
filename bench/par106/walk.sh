#!/bin/bash
# walk.sh REV...: the page counter repro (gu's gudoc) built by each commit.
set -u
S=$r/summary.txt; t=page_counter_after_own_page; F=$PWD/oracle/fixtures/corpus-repros
export SOURCE_DATE_EPOCH=1758800000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LC_ALL=C.UTF-8
echo "want $(md5sum < $F/$t.pdf)" >> "$S"
for c in "$@"; do
  git checkout -q --detach $c || { echo "no $c" >> "$S"; continue; }
  cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/b-$c.txt" 2>&1 || { echo "$c no build" >> "$S"; continue; }
  b=$PWD/target/fastdev/phitex; case ${CARGO_TARGET_DIR:-} in /*) b=$CARGO_TARGET_DIR/fastdev/phitex ;; esac
  for j in 1 8; do for mode in fresh again; do
    [ $mode = fresh ] && rm -rf "$w/wk" "$w/wkc"; [ $mode = again ] && rm -rf "$w/wk" "$w/wkc/docs"
    mkdir -p "$w/wk"; cp $F/$t.tex "$w/wk/"; cp $F/$t/* "$w/wk/" 2>/dev/null
    (cd "$w/wk" && ${ENVS:-env} PHITEX_GRAPH=sync PHITEX_CACHE_DIR=$w/wkc timeout 300 "$b" build -v --exact-pdf -j $j $t.tex > "$r/$c-j$j-$mode.out" 2> "$r/$c-j$j-$mode.err")
    echo "$c j$j $mode $(md5sum < "$w/wk/$t.pdf")" >> "$S"
  done; done
done
exit 0
