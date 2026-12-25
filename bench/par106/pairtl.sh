#!/bin/bash
# pairtl.sh CLASS [LAYOUT]: the timeline (PHITEX_TEX_TIME) of the first build
# of pairs.py's document B after A, -j1, the base (BASE_REV) and this tree in
# turn, REPS times
# (NOREC=1: with no document built before it): the median of each phase, ms, and the wall seen from
# outside with (wall) and without (nograph) the graph kept.
set -u
S=$r/summary.txt; . bench/par106/common.sh; export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 LC_ALL=C.UTF-8
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-d54b1d608}
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli --features phitex-tex/profile > "$r/b-$2.txt" 2>&1; mkdir -p "$w/pb/$2"; cp "$w/t-$2/release/phitex" "$w/pb/$2/phitex"); }
b . new & b "$w/baset" base & wait
LAYOUT=${2:-other} python3 - "$1" "$w/pb" "$r" "$cores" "${REPS:-9}" >> "$S" 2>&1 <<'PY'
import collections, os, re, statistics as st, sys
cls, bins, out, cores, reps = sys.argv[1:]
sys.argv = ["pairs.py", cls]
src = open("bench/par106/pairs.py").read().split("os.makedirs(W, exist_ok=True)")[0]
exec(src)
os.makedirs(W, exist_ok=True)
kept = {}
for v in ("base", "new"):
    b = f"{bins}/{v}/phitex"
    f = formats(b, v)[CLASSES[cls][1]]
    kept[v] = c = fresh(f, f"{W}/k-{v}")
    if not os.environ.get("NOREC"):
        build(b, c, cls, "a", env={"PHITEX_GRAPH": "sync"})
t, wall = collections.defaultdict(lambda: collections.defaultdict(list)), collections.defaultdict(list)
for i in range(int(reps)):
    for v in ("base", "new") if i % 2 else ("new", "base"):
        b = f"{bins}/{v}/phitex"
        s, m, e = build(b, fresh(kept[v], f"{W}/c"), cls, "b", j=1, cores=cores, env={"PHITEX_TEX_TIME": "1", "PHITEX_GRAPH": "0"})
        open(f"{out}/{v}-{i}.err", "w").write(e)
        wall[v, "traced"].append(s * 1e3)
        for x, k in re.findall(r"^ +([\d.]+) ms  (\S.*)$", e, re.M):
            t[re.sub(r"[\d.]+", "#", k)][v].append(float(x))
        for k, env in (("wall", {}), ("nograph", {"PHITEX_GRAPH": "0"})):
            wall[v, k].append(build(b, fresh(kept[v], f"{W}/c"), cls, "b", j=1, cores=cores, env=env)[0] * 1e3)
for k in ("wall", "nograph", "traced"):
    print(k, *(f"{v} {st.median(wall[v, k]):.1f} ({min(wall[v, k]):.1f}-{max(wall[v, k]):.1f})" for v in ("base", "new")))
rows = [(st.median(x["new"]) if x["new"] else 0, st.median(x["base"]) if x["base"] else 0, k) for k, x in t.items()]
for n, b, k in sorted(rows, key=lambda r: -abs(r[0] - r[1]))[:30]:
    print(f"{n - b:+8.2f}  base {b:7.2f} new {n:7.2f}  {k[:110]}")
PY
exit 0
