#!/bin/bash
# tests2.sh: the gate's red tests on the base and on this tree, REPS times.
set -u
S=$r/summary.txt; REPS=${REPS:-3} BASE_REV=${BASE_REV:-f4865a5eb}
git worktree add -q --detach "$w/baset" $BASE_REV 2>/dev/null || { git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q $BASE_REV; }
rm -rf "$w/baset/upstream"; ln -s "$PWD/upstream" "$w/baset/upstream"
run() { # NAME DIR
  cd "$2"; export CARGO_TARGET_DIR=$w/tt-$1
  cargo test --profile fastdev -p phitex-tex --test latex --no-run > "$r/b-$1.txt" 2>&1; cargo test --profile fastdev -p phitex-cli --test tests --no-run >> "$r/b-$1.txt" 2>&1
  for i in $(seq $REPS); do
    for t in latex_write_file_ended latex_pictures_pending_while at_one_thread_no_run_is_refuted; do
      timeout 300 cargo test --profile fastdev -p phitex-tex --test latex -- $t > "$r/$1-$t-$i.txt" 2>&1; echo "$1 $t #$i: $(grep "^test result" "$r/$1-$t-$i.txt" | cut -c1-60)" >> "$S"
    done
    timeout 400 cargo test --profile fastdev -p phitex-cli --test tests -- page_counter_after_own_page > "$r/$1-pc-$i.txt" 2>&1; echo "$1 page_counter #$i: $(grep "^test result" "$r/$1-pc-$i.txt" | cut -c1-60) $(grep -o "the PDF differs.*first errors.\{0,150\}" "$r/$1-pc-$i.txt")" >> "$S"
  done; }
[ -n "${NOBASE:-}" ] || run base "$w/baset" & run new "$PWD" & wait
sort "$S" -o "$S"; exit 0
