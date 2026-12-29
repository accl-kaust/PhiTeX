#!/bin/bash
# where.sh LIST(research|manuals) [where.py's options]: this tree's build; PROF=1: the profiling one, its logs kept.
set -u
S=$r/summary.txt; l=$1; shift; export CI_WORK=$w/cw; mkdir -p "$CI_WORK"/{home,texmf-var,tmp}
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli ${PROF:+--features phitex-tex/profile,phitex-tex/observe} > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
. bench/par106/common.sh
[ -z "${PROF:-}" ] || export PHITEX_ROUND_ACCT=1 PHITEX_TEX_TIME=1 PHITEX_RUN_LOG=1 PHITEX_RUN_TIMES=1
doc=ci/research; [ $l = manuals ] && doc=/usr/share/doc/texlive
python3 bench/par106/where.py --bin "$w/t/release/phitex" --list ci/$l.json --doc $doc --out "$r/log" --cores "$cores" "$@" 2>&1 | tee -a "$S"; e=${PIPESTATUS[0]}
column -t -s $'\t' "$r/log/where.tsv" >> "$S"; exit $e
