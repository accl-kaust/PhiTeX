#!/bin/bash
# crash.sh REV...: N sessions of where.py (its options in ARGS) by each
# revision's binary, how many the watch did not live through; then a crashing
# revision's under gdb till one stops (GDB tries), the frames of its thread kept.
set -u
S=$r/summary.txt; N=${N:-10}; R=$PWD; mkdir -p "$r/log"
for v in "$@"; do mkdir -p "$w/s-$v"; git archive "$v" | tar x -C "$w/s-$v"; ln -sfn "$R/upstream" "$w/s-$v/upstream"
  (cd "$w/s-$v" && CARGO_TARGET_DIR=$w/t-$v cargo build -q --release -p phitex-cli > "$r/build-$v.txt" 2>&1) & done; wait
. bench/par106/common.sh; export CI_WORK=$w/cw; mkdir -p "$CI_WORK"/{home,texmf-var,tmp}
run() { python3 bench/par106/where.py --bin "$1" --out "$2" --cores "$cores" $ARGS; }
first=
for i in $(seq $N); do for v in "$@"; do b=$w/t-$v/release/phitex; [ -x "$b" ] || { say "no build of $v"; continue; }
  run "$b" "$r/log/$v-$i" > "$r/log/$v-$i.txt" 2>&1; f=$(grep -c FAILED "$r/log/$v-$i.txt"); say "$v session $i: $f failed; $(cat "$r/log/$v-$i"/*.tail 2>/dev/null | grep -a overflow | head -1); $(grep -o "'kind': '[a-z]*'.*'runs': [0-9]*" "$r/log/$v-$i.txt" | sed "s/'at.*'ms': \([0-9.]*\).*'runs'/\1 ms, runs/; s/'kind'//" | tr '\n' ';')"
  [ $f = 0 ] || first=${first:-$v}; done; done
[ -n "$first" ] || exit 0
say "frames: $first"
cat > "$w/phitex-gdb" <<E2
#!/bin/bash
exec gdb -batch -nx -ex 'set pagination off' -ex 'set print frame-arguments none' -ex 'set print elements 60' -ex 'handle SIGPIPE nostop noprint pass' -ex 'handle SIGSEGV stop print' -ex run -ex 'set logging file $r/frames.txt' -ex 'set logging enabled on' -ex 'info threads' -ex 'bt 140' -ex 'echo ==== outermost\n' -ex 'bt -60' --args $w/t-$first/release/phitex "\$@"
E2
chmod +x "$w/phitex-gdb"
for i in $(seq ${GDB:-8}); do run "$w/phitex-gdb" "$r/log/gdb-$i" > "$r/log/gdb-$i.txt" 2>&1; [ -s "$r/frames.txt" ] && grep -q '^#' "$r/frames.txt" && break; done
say "gdb: $i sessions; $(grep -c '^#' "$r/frames.txt" 2>/dev/null) frames kept"; grep -a '^#' "$r/frames.txt" | sed -E 's/0x[0-9a-f]+ in //; s/<[^>]*>//g' | awk '{print $2}' | sort | uniq -c | sort -rn | head -20 | tee -a "$S"
exit 0
