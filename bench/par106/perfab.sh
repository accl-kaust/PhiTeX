#!/bin/bash
# perfab.sh REV_A REV_B DOC...: clean -j1 builds (starts off, no graph) of two
# revisions in turn under perf (the node's, copied to $w/perf): what they count,
# and the functions whose share of the cycles moved most. REPS.
set -u
mkdir -p "$r"; S=$r/summary.txt; A=$1 B=$2; shift 2
export CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
mk() { local s=$w/src-p$2; rm -rf "$s"; mkdir -p "$s" "$w/b/p$2"; git archive "$1" | tar -xm -C "$s"; ln -s "$PWD/upstream" "$s/upstream"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-p$2 cargo build -q --release -p phitex-cli) > "$r/build-$2.txt" 2>&1 && cp "$w/t-p$2/release/phitex" "$w/b/p$2/phitex" || { tail -20 "$r/build-$2.txt"; return 1; }; }
mk "$A" a & x=$!; mk "$B" b & y=$!; wait $x || exit 1; wait $y || exit 1
. bench/par106/common.sh
export LD_LIBRARY_PATH=$w/perf/lib PHITEX_STARTS=0 PHITEX_GRAPH=0; perf=$w/perf/perf; c=${cores##*,}
one() { local v=$1; shift; rm -rf "$w/pd"; cp -a "$D/$d" "$w/pd"; rm -rf "$w/pc-$v/docs"; (cd "$w/pd" && PHITEX_CACHE_DIR=$w/pc-$v taskset -c "$c" "$@" "$w/b/p$v/phitex" build --exact-pdf --no-synctex -j 1 "$m" > /dev/null 2>> "$r/err.txt") || echo "exit $? $v" >> "$S"; }
for d in "$@"; do rm -rf "$D/$d"; doc $d; m=$(main_of $d); one a env; one a env; one b env; one b env
  rm -f "$w"/stat-*; for i in $(seq ${REPS:-15}); do o="a b"; [ $((i % 2)) = 0 ] && o="b a"; for v in $o; do for g in cycles:u,instructions:u,branch-misses:u L1-icache-load-misses:u,iTLB-load-misses:u,L1-dcache-load-misses:u dTLB-load-misses:u,cache-misses:u,cycles:k,page-faults; do one $v $perf stat -x, -o "$w/stat-$v-$i-$RANDOM" -e "$g" --; done; done; done
  python3 -I - "$w" "$d" <<'P' | tee -a "$S"
import collections, glob, statistics as st, sys
t = collections.defaultdict(list)
for v in "ab":
    for f in glob.glob(f"{sys.argv[1]}/stat-{v}-*"):
        for l in open(f):
            x = l.split(",")
            if len(x) > 2 and x[0].isdigit(): t[x[2], v].append(int(x[0]))
print(sys.argv[2])
for k in dict.fromkeys(k for k, _ in t):
    a, b = st.median(t[k, "a"]), st.median(t[k, "b"])
    print(f"  {k:26s} {a / 1e6:10.3f} {b / 1e6:10.3f} M {100 * (b - a) / a:+6.2f}% {(b - a) / 1e6:+9.3f} M")
P
  for v in a b; do rm -f "$w"/rec-$v-*; for i in 1 2 3 4 5 6; do one $v $perf record -q -F 4999 -e cycles:u -o "$w/rec-$v-$i" --; done
    for i in 1 2 3 4 5 6; do $perf report -i "$w/rec-$v-$i" --stdio --no-children -F period,symbol -t '|' 2>/dev/null | grep -v '^#' | grep '|'; done > "$r/$d-$v-sym.txt"; done
  python3 -I - "$r/$d" <<'P' | tee -a "$S"
import collections, re, sys
def load(v):
    m = collections.Counter()
    for l in open(f"{sys.argv[1]}-{v}-sym.txt"):
        n, s = l.split("|", 1)
        m[re.sub(r"::h[0-9a-f]{16}", "", s.strip())] += int(n.strip()) / 6e6
    return m
a, b = load("a"), load("b")
print(f"  cycles by function, M a build: {sum(a.values()):.0f} {sum(b.values()):.0f}")
for k in sorted(set(a) | set(b), key=lambda k: -abs(b[k] - a[k]))[:45]:
    print(f"  {b[k] - a[k]:+8.1f} {a[k]:8.1f} {b[k]:8.1f}  {k[:130]}")
P
done
