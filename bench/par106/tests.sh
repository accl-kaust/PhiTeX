#!/bin/bash
# tests.sh [module...]: the defuse suite (release, the kept workspace's target), each test file's tests a
# process of its own beside the others; LOOPS each, PROFILE= for a debug build.
set -u
export CARGO_TARGET_DIR=$w/t-test; P=${PROFILE---release}
mkdir -p "$r"
cargo test $P -p phitex-defuse --no-run > "$r/build.txt" 2>&1 || { tail -40 "$r/build.txt"; exit 1; }
sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$r/build.txt" > "$r/bins.txt"
t=$(grep '/tests-' "$r/bins.txt"); u=$(grep -v '/tests-' "$r/bins.txt")
[ $# -gt 0 ] || set -- $("$t" --list 2>/dev/null | sed -n 's/^\([a-z0-9_]*\)::.*: test$/\1/p' | sort -u) UNIT
one() {
  local m=$1 b=$t f="$1::" i; [ "$m" = UNIT ] && b=$u f=
  for i in $(seq "${LOOPS:-1}"); do
    timeout "${LIMIT:-600}" "$b" $f ${NOCAP:+--nocapture} --test-threads=${TT:-4} > "$r/$m.$i.txt" 2>&1 || { echo "FAIL $m loop $i exit $?"; grep -E "panicked|FAILED|error" -A3 "$r/$m.$i.txt" | head -24; }
  done
  echo "done $m: $(grep -h 'test result' "$r/$m".*.txt | sed 's/finished.*//' | sort | uniq -c | sort -rn | head -2 | tr '\n' ' ')"
}
for m in "$@"; do one "$m" & while [ "$(jobs -rp | wc -l)" -ge "${PAR:-12}" ]; do wait -n; done; done
wait
