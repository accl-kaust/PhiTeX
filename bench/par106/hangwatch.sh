#!/bin/bash
# hangwatch.sh DIR SECS: on the node, beside startloop.sh: the stacks of every
# thread of a build of this user's workspace DIR older than 40 s, three times,
# with what each thread used of the CPU between.
d=$1; end=$((SECONDS + $2)); mkdir -p "$d/results/hang"
while [ $SECONDS -lt $end ] && [ -d "$d" ]; do
  for p in $(pgrep -u "$USER" -x phitex); do
    [ "$(ps -o etimes= -p $p | tr -d ' ')" -gt 40 ] 2>/dev/null || continue
    tr '\0' '\n' < /proc/$p/environ | grep -q "$(basename "$d")\|/gw/" || continue
    [ -e "$d/results/hang/$p-3.txt" ] && continue
    for k in 1 2 3; do top -H -b -n1 -p $p | head -30 > "$d/results/hang/$p-$k.top"; timeout 60 gdb -p $p -batch -ex "set pagination off" -ex "thread apply all bt 30" > "$d/results/hang/$p-$k.txt" 2>&1; sleep 2; done
    echo "hang: $p"
  done
  sleep 5
done
