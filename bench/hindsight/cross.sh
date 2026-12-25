#!/bin/bash
# cross.sh: November's hindsight.py on trace.sh's kept dumps, to hold oracle.rs's schedules against. DOCS.
for d in $DOCS; do mkdir -p "$r/log"; python3 bench/hindsight/hindsight.py /gw/dumps/$d/dag > "$r/log/$d-py.txt" 2>&1; echo "$d exit $?"; done
exit 0
