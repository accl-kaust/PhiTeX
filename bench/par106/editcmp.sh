#!/bin/bash
# editcmp.sh DOC...: edits.py's kinds, the base (BASE_REV) against this tree:
# one watch session of each in turn at each -j, ROUNDS times, on the same
# cores. Each binary and -j keeps a cache of its own over the rounds (its
# first session builds clean, the later ones load the graph saved); CACHES=N:
# N of them in turn, where a time goes with the graph loaded.
set -u
S=$r/summary.txt; ROUNDS=${ROUNDS:-5} JS=${JS:-"1 8"} REPS=${REPS:-3}
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-d54b1d608} || exit 1
mkdir -p "$w/b/base" "$w/b/new"
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli > "$r/build-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/b/$2/phitex") || { echo "build $2 failed" >> "$S"; tail -20 "$r/build-$2.txt" >> "$S"; }; }
b . new & b "$w/baset" base & wait
[ -x "$w/b/new/phitex" ] && [ -x "$w/b/base/phitex" ] || exit 1
. bench/par106/common.sh
export EDITS_NOPROF=1
for d in "$@"; do
  doc $d
  for i in $(seq $ROUNDS); do for j in $JS; do
    o="base new"; [ $((i % 2)) = 0 ] && o="new base"
    for v in $o; do
      mkdir -p "$w/e/$v-$j-$((i % ${CACHES:-1}))"; [ -d "$w/e/$v-$j-$((i % ${CACHES:-1}))/$d" ] || cp -a "$D/$d" "$w/e/$v-$j-$((i % ${CACHES:-1}))/$d"
      while pgrep -f "^$w/b/" > /dev/null; do sleep 0.1; done
      python3 -I bench/par106/edits.py "$w/b/$v/phitex" - "$w/e/$v-$j-$((i % ${CACHES:-1}))/$d" "$(main_of $d)" "$r/log/$d-$v-j$j-$i" "$cores" "$j" "$REPS" --exact-pdf > "$r/$d-$v-j$j-$i.txt" 2>&1 || { echo "FAILED $d $v j$j $i" >> "$S"; tail -3 "$r/$d-$v-j$j-$i.txt" >> "$S"; }
    done
  done; done
done
python3 - "$r/log" >> "$S" <<'PY'
import collections, glob, json, os, statistics as st, sys
t, md, bad = collections.defaultdict(list), collections.defaultdict(set), []
for f in glob.glob(sys.argv[1] + "/*/*.json"):
    d, v, j, i = os.path.basename(os.path.dirname(f)).rsplit("-", 3)
    for k, x in json.load(open(f)).items():
        k = k.split("/")[0]
        t[d, k, j, v].append(x["ms"]); md[d, k].update(x["md5"]); md[d, "first"].add(x["first"])
        if not x["back"]: bad.append((d, v, j, i, k))
print("medians of the sessions' medians, ms (min-max, sessions)")
for d, k, j in sorted({x[:3] for x in t}):
    a, b = t[d, k, j, "base"], t[d, k, j, "new"]
    if a and b:
        f = lambda x: f"{st.median(x):7.1f} ({min(x):.1f}-{max(x):.1f}, {len(x)})"
        print(f"{d:8s} {k:10s} {j:3s} base {f(a):32s} new {f(b):32s} {st.median(b) / st.median(a):.2f}x")
print("PDFs:", {k: v for k, v in md.items() if len(v) > 1} or "one for each kind in every session", "; not back:", bad or "none")
PY
exit 0
