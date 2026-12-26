#!/bin/bash
# editprof.sh DOC...: where an edit's time goes: this tree's release and
# profile (phitex-tex/profile,observe) builds, edits.py's sessions of both,
# the profile's whole log of each kind and -j kept (log/DOC-KIND-jJ.log).
# KINDS, JS, REPS; ENVS="A=1+B=2" for the sessions.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O" "$w/b/rel" "$w/b/po"; JS=${JS:-"1 8"} REPS=${REPS:-3}
b() { CARGO_TARGET_DIR=$w/t-$1 cargo build -q --release -p phitex-cli ${2:+--features $2} > "$r/build-$1.txt" 2>&1 && cp "$w/t-$1/release/phitex" "$w/b/$1/phitex" || { grep -A12 '^error' "$r/build-$1.txt" | head -40 | tee -a "$S"; }; }
b rel & b po "${FEAT:-phitex-tex/profile,phitex-tex/observe}" & wait
[ -x "$w/b/rel/phitex" ] && [ -x "$w/b/po/phitex" ] || exit 1
. bench/par106/common.sh
[ -z "${ENVS:-}" ] || export ${ENVS//+/ }
for d in "$@"; do doc $d
  [ -z "${KEEP:-}" ] || export EDITS_KEEP=$O
  python3 -I bench/par106/edits.py "$w/b/rel/phitex" "$w/b/po/phitex" "$D/$d" "$(main_of $d)" "$O" "$cores" "$JS" "$REPS" --exact-pdf 2>&1 | tee -a "$S"
done
gzip -f "$O"/*.log "$O"/*.err
exit 0
