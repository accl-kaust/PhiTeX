#!/bin/bash
# tests.sh [filter...]: the defuse suites (release-like, the kept workspace's), each binary beside the others.
set -u
export CARGO_TARGET_DIR=$w/t-test
cargo test -q --release -p phitex-defuse --no-run 2>&1 | tail -20
[ $# -gt 0 ] || set -- ""
P=$(cargo test --release -p phitex-defuse --no-run 2>&1 | sed -n 's/^ *Executable .*(\(.*\))$/\1/p')
echo "binaries: $(echo $P | wc -w)"; mkdir -p "$r"
for b in $P; do n=$(basename "$b" | sed 's/-[0-9a-f]*$//')
  case " ${ONLY:-$n} " in *" $n "*) ;; *) continue ;; esac
  ( for i in $(seq "${LOOPS:-1}"); do timeout "${LIMIT:-1500}" "$b" -q "$@" > "$r/$n.$i.txt" 2>&1 || { echo "FAIL $n loop $i"; grep -E "panicked|assert|failed|FAILED|running" -A3 "$r/$n.$i.txt" | head -30; }; done; echo "done $n: $(grep -h 'test result' "$r/$n".*.txt | sort | uniq -c | sort -rn | head -2 | tr '\n' ' ')" ) &
done
wait
