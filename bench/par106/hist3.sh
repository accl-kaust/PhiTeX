#!/bin/bash
# hist3.sh: hist2.sh's one-round history on this tree (observe), the link's
# reasons for giving no file.
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc amsldoc
cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -20 "$r/build.txt" > "$S"; exit 1; }
rm -rf "$w/h3"; mkdir -p "$w/h3/b"; cp "${CARGO_TARGET_DIR:-target}/fastdev/phitex" "$w/h3/b/phitex"; cp -r "$D/amsldoc" "$w/h3/"
export EDITS_SHARED=1 EDITS_NOPROF=1 PHITEX_LINK_WHY=1 PHITEX_PKG_TRACE=1 PHITEX_ROUND_ACCT=1
[ -n "${CHECK:-}" ] && export PHITEX_LINK_CHECK=1 PHITEX_GRAPH_CHECK=1
python3 bench/par106/edits.py "$w/h3/b/phitex" x "$w/h3/amsldoc" amsldoc.tex "$r/log" 0-1023 "${JS:-1 1 1}" 1 --exact-pdf > "$r/edits.txt" 2>&1
grep "j[0-9]" "$r/edits.txt" | cut -c1-170 >> "$S"
for f in "$r"/log/*.err; do echo "$(basename $f)" >> "$S"; grep -a "^link why: rec\|^graph\|^acct-edit: wall\|link check\|panicked" "$f" | cut -c1-260 | head -${N:-50} >> "$S"; done
exit 0
