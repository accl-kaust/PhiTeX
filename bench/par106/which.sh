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
sub(T+'cut.rs', [('            || self.rec_load\n', f'            || (self.rec_load && {on("G")})\n'), ('|| !self.doc || self.rec_load,', f'|| !self.doc || (self.rec_load && {on("G")}),')])
sub(T+'pages/pageloop.rs', [('usize::try_from(v.digest(f) >> 56)', f'usize::try_from(if {on("B")} {{ v.digest(f) >> 56 }} else {{ v.stable_raw(f).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56 }})')])
sub(T+'pages/piece.rs', [('(!self.rec_load && (can', f'(!(self.rec_load && {on("C")}) && (can'), ('if ys.len() > 3 {', f'if ys.len() > 3 && {on("B")} {{'), ('stretches.sort_by_cached_key(|x| (v.digest(x.0), x.3));', f'if {on("S")} {{ stretches.sort_by_cached_key(|x| (v.digest(x.0), x.3)); }} else {{ stretches.sort_unstable_by_key(|x| (x.0.raw(), x.3)); }}')])
sub(T+'run.rs', [("|| t.trim_start().starts_with('%')", f"|| (t.trim_start().starts_with('%') && {on('P')})")])
PY
C="cargo test --profile fastdev"
$C -p phitex-tex --test latex --no-run > "$r/b.txt" 2>&1; $C -p phitex-cli --test tests --no-run >> "$r/b.txt" 2>&1; tail -3 "$r/b.txt" >> "$S"
one() { # LABEL ENV
  for t in latex_write_file_ended at_one_thread_no_run_is_refuted; do env $2 timeout 300 $C -p phitex-tex --test latex -- $t > "$r/$1-$t.txt" 2>&1; echo "$1 $t $(grep -o "^test result: [a-zA-Z]*" "$r/$1-$t.txt") $(grep -a "^\[\"floats\|left:" "$r/$1-$t.txt" | cut -c1-150)" >> "$S"; done
  env $2 timeout 400 $C -p phitex-cli --test tests -- page_counter_after_own_page > "$r/$1-pc.txt" 2>&1; echo "$1 page_counter $(grep -o "^test result: [a-zA-Z]*" "$r/$1-pc.txt")" >> "$S"
}
one none "X=1"; one all "OFF_G=1 OFF_B=1 OFF_C=1 OFF_S=1 OFF_P=1"
for k in G B C S P; do one off-$k "OFF_$k=1" & done; wait
git checkout -q crates; exit 0
