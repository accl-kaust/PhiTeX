#!/bin/bash
# failtrace.sh: one test T of phitex-tex's target TGT, traced (profile,observe; ENVS), N times, K at a time on CPUS threads: the output of those that fail.
set -u
S=$r/summary.txt; N=${N:-400} K=${K:-6}; export NO_COLOR=1
exe=$(CARGO_TARGET_DIR=$w/t-ft cargo test -q --release -p phitex-tex --features profile,observe --test "$TGT" --no-run --message-format=json 2> "$r/b.txt" | grep '"kind":\["test"\]' | grep -o '"executable":"[^"]*"' | tail -1 | cut -d'"' -f4); [ -n "$exe" ] || { tail -20 "$r/b.txt" | tee -a "$S"; exit 1; }
cpus=$(taskset -pc $$ | sed 's/.*: //' | tr , '\n' | awk -F- '{for(i=$1;i<=($2==""?$1:$2);i++)print i}' | head -${CPUS:-10} | paste -sd,)
one() { mkdir -p "$w/ft/$1/tmp"; (cd crates/engines/tex; env ${ENVS:-A=1} timeout 200 taskset -c "$cpus" "$exe" --exact "$T" --nocapture > "$w/ft/$1/o" 2>&1; echo $? > "$w/ft/$1/e"); }
i=0; bad=0; while [ $i -lt $N ]; do ps=(); for k in $(seq $K); do one $((i+k)) & ps+=($!); done; wait "${ps[@]}"
  for k in $(seq $K); do d=$w/ft/$((i+k)); [ "$(cat "$d/e")" = 0 ] || { bad=$((bad+1)); gzip -c "$d/o" > "$r/bad-$((i+k)).gz"; }; [ $((i+k)) = 1 ] && gzip -c "$d/o" > "$r/first.gz"; rm -rf "$d"; done; i=$((i+K)); [ $bad -ge ${MAXBAD:-4} ] && break; done
echo "$T: $i runs, $bad failed" | tee -a "$S"
