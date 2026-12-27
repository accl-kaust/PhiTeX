#!/bin/bash
# looprevs.sh TEST LOOPS REV...: how often TEST of the defuse suite fails at each revision.
set -u; R=$PWD; T=$1 N=$2; shift 2; mkdir -p "$r"
one() { local x; x=$(timeout 100 "$1" --exact "$2" 2>&1) || echo "FAIL $(grep -am1 'runs,\|left' <<< "$x")"; }
export -f one
for v in "$@"; do s=$w/src-$(git rev-parse --short "$v"); mkdir -p "$s"; git archive "$v" | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"
  b=$(cd "$s" && CARGO_TARGET_DIR=$w/t-revs cargo test --release -p phitex-defuse --test tests --no-run 2>&1 | sed -n 's/^ *Executable .*(\(.*tests-.*\))$/\1/p'); cp "$b" "$s/tests-bin"
  x=$(seq "$N" | xargs -P "${PAR:-8}" -I{} bash -c 'one "$0" "$1"' "$s/tests-bin" "$T")
  echo "$v: $(grep -c FAIL <<< "$x") of $N failed; $(sort <<< "$x" | uniq -c | sort -rn | head -4 | tr '\n' ';')"; done | tee "$r/summary.txt"
