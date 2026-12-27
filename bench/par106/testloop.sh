#!/bin/bash
# testloop.sh: one test (T of phitex-tex's target TGT) N times on each of REVS,
# (PKG=phitex-cli DIR=crates/cli: that one's, K=1: its tests have one scratch folder each; CPUS threads) in turn, K at a time on 10 threads (the gate's load): how often it fails. FEAT=a,b: built with these features (its traces). KEEP=1: every run's output kept (log/).
set -u
S=$r/summary.txt; N=${N:-300} K=${K:-5}; export NO_COLOR=1
for v in ${REVS//,/ }; do mkdir -p "$w/s-$v"; git archive "$v" | tar x -C "$w/s-$v"
  (cd "$w/s-$v"; CARGO_TARGET_DIR=$w/t-$v cargo test -q --profile ${PROF:-release} -p ${PKG:-phitex-tex} ${FEAT:+--features $FEAT} --test "$TGT" --no-run --message-format=json 2> "$r/build-$v.txt" | grep '"kind":\["test"\]' | grep -o '"executable":"[^"]*"' | tail -1 | cut -d'"' -f4 > "$w/exe-$v"); [ -s "$w/exe-$v" ] || { tail -20 "$r/build-$v.txt" | tee -a "$S"; exit 1; }; done
one() { mkdir -p "$w/r/$1-$2"; (cd "$w/s-$1/${DIR:-crates/engines/tex}"; timeout 120 taskset -c "$cpus" "$(cat "$w/exe-$1")" --exact "$T" --nocapture > "$w/r/$1-$2/out" 2>&1; echo $? > "$w/r/$1-$2/e"); }
cpus=$(taskset -pc $$ | sed 's/.*: //' | tr , '\n' | awk -F- '{for(i=$1;i<=($2==""?$1:$2);i++)print i}' | head -${CPUS:-10} | paste -sd,)
i=0; declare -A bad; while [ $i -lt $N ]; do for v in ${REVS//,/ }; do ps=(); for k in $(seq $K); do one $v $((i+k)) & ps+=($!); done; wait "${ps[@]}"
  [ -z "${KEEP:-}" ] || { mkdir -p "$r/log"; for k in $(seq $K); do gzip -c "$w/r/$v-$((i+k))/out" > "$r/log/$v-$((i+k)).gz"; done; }
  for k in $(seq $K); do f=$w/r/$v-$((i+k)); [ "$(cat "$f/e")" = 0 ] || { bad[$v]=$((${bad[$v]:-0}+1)); mkdir -p "$r/bad"; cp "$f/out" "$r/bad/$v-$((i+k))"; echo "$v $((i+k)): $(grep -a panicked -A1 "$f/out" | tr '\n' ' ' | cut -c1-200)" >> "$S"; }; done; done; i=$((i+K)); done
grep -aqh "^running 1 test" "$w"/r/*-1/out || echo "THE TEST DID NOT RUN" | tee -a "$S"
grep -ah "^running" "$w"/r/*-1/out | tee -a "$S"
for v in ${REVS//,/ }; do echo "$v $T: $i runs, ${bad[$v]:-0} failed" | tee -a "$S"; done
