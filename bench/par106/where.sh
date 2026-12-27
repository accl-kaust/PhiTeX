#!/bin/bash
# where.sh REV_A REV_B DOC...: where.py on two revisions' release builds.
set -u
mkdir -p "$r"; S=$r/summary.txt; A=$1 B=$2; shift 2; mkdir -p "$w/b/wa" "$w/b/wb"
mk() { local s=$w/src-w$2; rm -rf "$s"; mkdir -p "$s"; git archive "$1" | tar -xm -C "$s"; ln -s "$PWD/upstream" "$s/upstream"
  [ -z "${3:-}" ] || (cd "$s" && patch -p1 < "$3") || return 1
  (cd "$s" && CARGO_TARGET_DIR=$w/t-w$2 cargo build -q --release -p phitex-cli) > "$r/build-$2.txt" 2>&1 && cp "$w/t-w$2/release/phitex" "$w/b/w$2/phitex" || { tail -20 "$r/build-$2.txt"; return 1; }; }
mk "$A" a & x=$!; mk "$B" b & y=$!; wait $x || exit 1; wait $y || exit 1
. bench/par106/common.sh
for d in "$@"; do rm -rf "$D/$d"; doc $d; python3 -I bench/par106/where.py "$w/b/wa/phitex" "$w/b/wb/phitex" "$D/$d" $(main_of $d) "$cores" ${REPS:-15} | tee -a "$S"; done
