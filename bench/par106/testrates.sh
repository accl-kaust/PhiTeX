#!/bin/bash
# testrates.sh CRATE TEST_FILE TEST N REV...: how often one test fails at each
# revision, PAR at a time, the revisions side by side under the same load; what
# the failed runs said is kept.
set -u; R=$PWD; crate=$1 file=$2 t=$3 n=$4; shift 4; mkdir -p "$r"
for rev in "$@"; do s=$w/src-$rev; mkdir -p "$s"; git archive "$rev" | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-tl-$rev cargo test --release -p "$crate" --test "$file" --no-run) > "$r/build-$rev.txt" 2>&1 || { tail -20 "$r/build-$rev.txt"; exit 1; }
  b=$(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$r/build-$rev.txt" | tail -1); case $b in /*) ;; *) b=$s/$b ;; esac; cp "$b" "$w/bin-$rev"; done
one() { local rev=$1 i=$2 o; o=$r/$rev-$i.txt; cd "$w/src-$rev/crates/engines/tex" && if "$w/bin-$rev" --exact "$3" > "$o" 2>&1; then rm "$o"; else echo "$rev $(grep -am1 'asked their\|panicked at' "$o" | cut -c1-120)"; fi; }
export -f one; export r w
for i in $(seq "$n"); do for rev in "$@"; do echo "$rev $i"; done; done | xargs -P "${PAR:-4}" -L1 bash -c 'one "$0" "$1" "'"$t"'"' > "$w/fails.txt"
for rev in "$@"; do echo "$t at $rev: $(grep -c "^$rev" "$w/fails.txt") of $n failed"; done | tee "$r/summary.txt"; sort "$w/fails.txt" | uniq -c | tee -a "$r/summary.txt"
