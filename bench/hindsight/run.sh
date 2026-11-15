#!/bin/bash
# bench/hindsight/run.sh DOC...: the hindsight oracle's data for each
# document, on acclnode11's local disk (docs/note-hindsight.md).
#   L=/tmp/hindsight-local holds src/ (this checkout), t-rel, t-obs, t-po
#   (release; release+observe; release+observe+profile) and docs/<doc>.
# Per document: today's times (release, -j1 and -j8, 3 each after a warm
# build), the def-use dump of a -j1 build of the document and of a copy
# with one word edited (PHITEX_HINDSIGHT, observe), and the refutations of
# a -j8 build (PHITEX_REFUTE_LOG, observe+profile). Out in $L/out/<doc>*.
# ONLY=dump: the dumps alone.
set -u
L=${L:-/tmp/hindsight-local}
O=$L/out; mkdir -p $O
envs=(SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=1200)
main_of() { case $1 in amsldoc) echo amsldoc.tex;; para4000) echo para4000.tex;; acm) echo sample-sigconf.tex;; cover) echo course.tex;; grail) echo grail.tex;; esac; }
# one BIN-TAG DOC J VARIANT [env...]: a build in a fresh copy; prints "WALL md5"
one() {
  local tag=$1 doc=$2 j=$3 var=$4; shift 4
  local m; m=$(main_of $doc)
  local w; w=$(mktemp -d $L/w-XXXX)
  cp -r $L/docs/$doc$var/. $w/
  ( cd $w && env "${envs[@]}" PHITEX_CACHE_DIR=$L/cache-$tag "$@" /usr/bin/time -f "WALL %e USER %U RSS %M" nice timeout 1300 $L/t-$tag/release/phitex build --shelf --exact-pdf --no-synctex -j $j $m > $w/out.txt 2> $w/err.txt )
  echo "$tag $doc$var j$j $(grep -ohE 'WALL.*' $w/err.txt | tail -1) md5 $(md5sum < $w/${m%.tex}.pdf 2>/dev/null | cut -c1-10)"
  cp $w/err.txt $O/last-err-$tag-$doc$var-j$j.txt
  rm -rf $w
}
for doc in "$@"; do
  [ -f $L/STOP ] && break
  if [ "${ONLY:-}" != dump ]; then
    one rel $doc 1 "" > /dev/null   # (warm: the format, Shelf's packs)
    for i in 1 2 3; do one rel $doc 1 ""; one rel $doc 8 ""; done >> $O/times.txt
  fi
  one obs $doc 1 "" > /dev/null
  rm -f $O/$doc.dag $O/$doc-prev.dag
  one obs $doc 1 "" PHITEX_HINDSIGHT=$O/$doc.dag >> $O/dumps.txt
  one obs $doc 1 "-edit" PHITEX_HINDSIGHT=$O/$doc-prev.dag >> $O/dumps.txt
  if [ "${ONLY:-}" != dump ]; then
    one po $doc 8 "" > /dev/null
    one po $doc 8 "" PHITEX_REFUTE_LOG=1 >> $O/dumps.txt
    grep -E '^(refute|redo):' $O/last-err-po-$doc-j8.txt > $O/$doc-refute-j8.txt
  fi
  echo "$doc done" >> $O/dumps.txt
done
