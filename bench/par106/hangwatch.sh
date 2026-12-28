#!/bin/bash
# hangwatch.sh DIR SECS: on the node, beside startloop.sh: of a build in this
# user's workspace DIR older than 40 s, what its threads wait in and the stacks
# of those at work (perf: the nodes let no debugger attach).
d=$1; end=$((SECONDS + $2)); o=$d/results/hang; mkdir -p "$o" "$d/symfs"; ln -sfn "$d" "$d/symfs/gw"
while [ $SECONDS -lt $end ] && [ -d "$d/b" ]; do
  for p in $(pgrep -u "$USER" -x phitex); do
    [ "$(ps -o etimes= -p "$p" | tr -d ' ')" -gt 40 ] 2>/dev/null || continue
    [ -e "$o/$p-2.txt" ] && continue
    for k in 1 2; do
      { ps -L -o tid,stat,time,wchan:32,comm -p "$p"; ls -la "/proc/$p/cwd"; } > "$o/$p-$k.threads" 2>&1
      perf record -q -F 199 --call-graph dwarf,32768 -o "$o/$p.data" -p "$p" -- sleep 2 > "$o/$p-$k.txt" 2>&1
      timeout 120 perf script -i "$o/$p.data" --symfs "$d/symfs" 2>&1 | head -4000 > "$o/$p-$k.txt"
    done
    echo "hang: $p $(date +%T)"
  done
  sleep 5
done
