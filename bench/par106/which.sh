#!/bin/bash
# which.sh: the red tests with each of this branch's engine changes undone by
# a switch (compiled in here only).
set -u
S=$r/summary.txt
python3 - <<'PY'
import re
def sub(p, prs):
    s = open(p).read()
    for a, b in prs:
        assert a in s, (p, a); s = s.replace(a, b, 1)
    open(p, 'w').write(s)
T = 'crates/engines/tex/src/'
on = lambda k: f'std::env::var_os("OFF_{k}").is_none()'
sub(T+'cut.rs', [('            || self.load_alone()\n', f'            || (self.load_alone() && {on("G")})\n'), ('let alone = self.load_alone();', f'let alone = self.load_alone() && {on("G")};')])
sub(T+'pages/piece.rs', [('|| if self.rec_load {', f'|| if self.rec_load && {on("C")} {{')])
sub(T+'run.rs', [("|| t.trim_start().starts_with('%')", f"|| (t.trim_start().starts_with('%') && {on('P')})")])
PY
rm -rf target/*/tmp "${CARGO_TARGET_DIR:-target}"/tmp  # (the CLI tests' cache: kept runs of another tree)
C="cargo test --profile fastdev"
$C -p phitex-tex --test latex --no-run > "$r/b.txt" 2>&1; $C -p phitex-cli --test tests --no-run >> "$r/b.txt" 2>&1; tail -3 "$r/b.txt" >> "$S"
one() { # LABEL ENV
  for t in latex_write_file_ended at_one_thread_no_run_is_refuted; do env $2 timeout 300 $C -p phitex-tex --test latex -- $t > "$r/$1-$t.txt" 2>&1; echo "$1 $t $(grep -o "^test result: [a-zA-Z]*" "$r/$1-$t.txt") $(grep -a "^\[\"floats\|left:" "$r/$1-$t.txt" | cut -c1-150)" >> "$S"; done
  env $2 timeout 400 $C -p phitex-cli --test tests -- page_counter_after_own_page > "$r/$1-pc.txt" 2>&1; echo "$1 page_counter $(grep -o "^test result: [a-zA-Z]*" "$r/$1-pc.txt")" >> "$S"
}
one none "X=1"; one all "OFF_G=1 OFF_C=1 OFF_P=1"
rm -rf target/*/tmp "${CARGO_TARGET_DIR:-target}"/tmp; one off-C "OFF_C=1"
git checkout -q crates; exit 0
