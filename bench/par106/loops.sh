#!/bin/bash
# loops.sh "VAR=.. VAR=.." ...: startloop.sh with each set of settings, one after
# another, all their lines in the summary.
set -u
R0=$r; for a in "$@"; do export r=$R0/$(echo "$a" | tr -c 'A-Za-z0-9\n' _ | cut -c1-60); mkdir -p "$r"; echo "== $a"; env $a bash bench/par106/startloop.sh | grep -v "No such file"; done | tee "$R0/summary.txt"
