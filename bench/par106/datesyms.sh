#!/bin/bash
# datesyms.sh: what TeX makes of the job's date and name kept by a package
# (docs in datesyms/), in PhiTeX as in TeX Live, line by line, by each of REVS
# (this tree's where not given), with the load made and with it kept.
set -u
S=$r/summary.txt; export SOURCE_DATE_EPOCH=1798443000 FORCE_SOURCE_DATE=1; H=$PWD; : > "$S"
for e in pdflatex xelatex; do mkdir -p "$w/o-$e"; cp bench/par106/datesyms/* "$w/o-$e"; (cd "$w/o-$e"; $e -interaction=nonstopmode p.tex > out.txt 2>&1; tr -d '\r' < p.log | grep -E '^(T: |! )' > t.txt; echo "$e: $(wc -l < t.txt) lines, $(grep -c '^!' t.txt) errors" | tee -a "$S"); done
for v in ${REVS:-HEAD}; do
  if [ "$v" = HEAD ]; then d=$H; else d=$w/src-$v; mkdir -p "$d"; git archive "$v" | tar x -C "$d"; fi
  (cd "$d" && CARGO_TARGET_DIR=$w/t-$v cargo build -q --release -p phitex-cli > "$r/build-$v.txt" 2>&1) || { echo "$v: no build" | tee -a "$S"; continue; }
  for e in pdflatex xelatex; do u=$w/$e-$v; rm -rf "$u"; mkdir -p "$u"; cp bench/par106/datesyms/* "$u"
    for k in made kept; do (cd "$u"; rm -f p.log p.aux p.pdf; PHITEX_GRAPH=0 PHITEX_CACHE_DIR=$u/cc "$w/t-$v/release/phitex" build --engine $e --exact-pdf -j 4 p.tex > out-$k.txt 2>&1; echo "exit $?" >> out-$k.txt; tr -d '\r' < p.log | grep -E '^(T: |! )' > t-$k.txt
      cmp -s p.pdf "$w/o-$e/p.pdf" && p=same || p=differs; diff "$w/o-$e/t.txt" t-$k.txt > d.txt && t=same || t=differs; echo "$v $e load $k: text $t, PDF $p, $(tail -1 out-$k.txt)"; head -40 d.txt) | tee -a "$S"; done; done
done
