#!/bin/bash
# included-clean.sh DOC...: clean builds of included.py's two forms, one file
# (one), the same again (one2: how far two of the same are apart) and files its
# main one inputs (split), in turn, N rounds at each of JS; each in a cache of
# its own made warm once (formats, package loads), the document's own graph out.
set -u
S=$r/summary.txt; mkdir -p "$w/inc" "$w/ic"
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
. bench/par106/common.sh; P=$w/t/release/phitex
b() {  # DOCDIR MAIN ENGINE J CACHE: seconds and the PDF's hash
  rm -rf "$w/ic/run"; mkdir -p "$w/ic/run"; cp -a "$1" "$w/ic/run/wd"; cp -a "$5" "$w/ic/run/cc"
  (cd "$w/ic/run/wd"; TIMEFORMAT=%R; time env PHITEX_CACHE_DIR=$w/ic/run/cc taskset -c "$cores" "$P" build --exact-pdf --no-synctex --engine $3 -j $4 "$2" > out.txt 2> err.txt) 2> "$w/ic/t"
  while pgrep -f "^$P" > /dev/null; do sleep 0.05; done
  echo "$(cat "$w/ic/t") $(md5sum < "$w/ic/run/wd/${2%.tex}.pdf" | cut -c1-10)"; }
for d in "$@"; do doc $d; m=$(main_of $d); es=pdflatex; [ $d = acm ] && es="pdflatex xelatex"; [ $d = grail ] && es=xelatex
  python3 bench/par106/included.py "$D/$d" "$m" "$w/inc" $d $es 2>&1 | tee -a "$S"
  for e in $es; do mkdir -p "$w/ic/none"; for f in one split; do b "$w/inc/$d-$f" "$m" $e 8 "$w/ic/none" > /dev/null; rm -rf "$w/ic/$d-$e-$f"; mv "$w/ic/run/cc" "$w/ic/$d-$e-$f"; rm -rf "$w/ic/$d-$e-$f/docs"; done
    for i in $(seq ${N:-10}); do for j in ${JS:-1 8}; do o="one split one2"; [ $((i % 3)) = 1 ] && o="split one2 one"; [ $((i % 3)) = 2 ] && o="one2 one split"
      for v in $o; do say "clean $d-$e j$j $v $(b "$w/inc/$d-${v%2}" "$m" $e $j "$w/ic/$d-$e-${v%2}")"; done; done; done; done; done
python3 - "$S" >> "$S" <<'PY'
import collections, statistics as st, sys
t = collections.defaultdict(lambda: collections.defaultdict(list)); h = collections.defaultdict(set)
for l in open(sys.argv[1]):
    if l.startswith("clean "):
        _, d, j, v, s, m = l.split(); t[d, j][v].append(float(s)); h[d].add(m)
for (d, j), x in sorted(t.items()):
    one = x["one"]
    for v in ("one2", "split"):
        q = sorted(a / b for a, b in zip(x[v], one)); print(f"{d:16s} {j:3s} {v:5s} {st.median(x[v]):7.2f} s against {st.median(one):7.2f}: {st.median(x[v]) / st.median(one):.3f}x, rounds {st.median(q):.3f} ({q[0]:.3f}-{q[-1]:.3f}, {len(q)})")
print("PDFs:", {k: sorted(v) for k, v in h.items()})
PY
