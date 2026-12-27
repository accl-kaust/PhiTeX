#!/bin/bash
# logloop.sh TEST LOOPS: TEST of the defuse suite with the engine's run log, until it fails (KEEP times):
# the log of each failure from its last evaluation's begin (fail-I.gz).
set -u; T=$1 N=$2; mkdir -p "$r"; export K=${KEEP:-2} R0=$r W0=$w T
b=$(CARGO_TARGET_DIR=$w/t-log cargo test --release --features phitex-defuse/profile -p phitex-defuse --test tests --no-run 2>&1 | sed -n 's/^ *Executable .*(\(.*tests-.*\))$/\1/p'); export b
one() {
  [ "$(ls "$R0" | grep -c '^fail-')" -ge "$K" ] && return
  local f=$W0/log-$1.txt
  PHITEX_RUN_LOG=1 PHITEX_STANDS_TRACE=1 PHITEX_INTERMED_LOG=1 timeout 200 "$b" --exact "$T" --nocapture > "$f" 2>&1 || { gzip -c "$f" > "$R0/fail-$1.gz"; echo "FAIL $1 $(grep -am1 'runs, ' "$f")"; }
  : > "$f"
}
export -f one
seq "$N" | xargs -P "${PAR:-8}" -I{} bash -c 'one {}' | tee "$r/summary.txt"
