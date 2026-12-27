#!/bin/bash
# mutant-log.sh SED TEST: the run log of a test of defuse with SED applied to start.rs.
set -u; R=$PWD; mkdir -p "$r"; s=$w/src-log; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"; export CARGO_TARGET_DIR=$w/t-log
sed -i "$1" crates/core/defuse/src/start.rs
PHITEX_RUN_LOG=1 PHITEX_STANDS_TRACE=1 cargo test -q --release --features phitex-defuse/profile -p phitex-defuse --test tests -- --nocapture --test-threads=1 "$2" > "$r/log.txt" 2>&1; grep -a "${GREP:-.}" "$r/log.txt" | cut -c1-220 | head -${SHOW:-80}
