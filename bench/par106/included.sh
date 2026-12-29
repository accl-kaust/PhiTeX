#!/bin/bash
# included.sh DOC...: included.py's two forms of each document (acm: pdflatex
# and xelatex), the same edits in where.py. PROF=1: the logs kept.
set -u
S=$r/summary.txt; export CI_WORK=$w/cw WHERE_ENV=1; mkdir -p "$CI_WORK"/{home,texmf-var,tmp} "$w/inc"
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli ${PROF:+--features phitex-tex/profile,phitex-tex/observe} > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
. bench/par106/common.sh
[ -z "${PROF:-}" ] || export PHITEX_ROUND_ACCT=1 PHITEX_TEX_TIME=1 PHITEX_RUN_LOG=1 PHITEX_RUN_TIMES=1
for d in "$@"; do doc $d; e=pdflatex; [ $d = acm ] && e="pdflatex xelatex"; [ $d = grail ] && e=xelatex
  python3 bench/par106/included.py "$D/$d" "$(main_of $d)" "$w/inc" $d $e 2>&1 | tee -a "$S"; done
python3 -c "import json,sys; print(json.dumps({'documents': sum((json.load(open(f)) for f in sys.argv[1:]), [])}))" $(for d in "$@"; do echo "$w/inc/$d.json"; done) > "$w/inc/list.json"
python3 bench/par106/where.py --bin "$w/t/release/phitex" --list "$w/inc/list.json" --doc "$w/inc" --out "$r/log" --cores "$cores" ${ARGS:---reps 7} 2>&1 | grep 'FAILED\|clean build\|errors:' | tee -a "$S"
column -t -s $'\t' "$r/log/where.tsv" >> "$S"
