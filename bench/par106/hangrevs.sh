#!/bin/bash
# hangrevs.sh TEST REV...: hang.sh at each revision, one after another.
set -u
t=$1; shift; R0=$r W0=$w S0=$PWD
for v in "$@"; do h=$(git rev-parse --short=9 $v); d=$W0/src-$h; rm -rf "$d"; mkdir -p "$d"; git archive $h | tar x -C "$d"; [ -e "$S0/upstream" ] && ln -sfn "$S0/upstream" "$d/upstream"
  echo "=== $h"; (cd "$d" && export r=$R0/$h w=$W0/w-$h && mkdir -p "$w" && bash "$S0/bench/par106/hang.sh" "$t"); done
