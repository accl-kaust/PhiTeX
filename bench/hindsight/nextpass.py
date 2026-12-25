"""nextpass.py PKL: on a build's critical path (bench/intermed's log and
walk), the runs a later loop-back pass redid ("d:next pass"): the node, its
time, and what asked it again: the first wake of its next pass, and back
along the wakes' definers in that pass to the first value read back."""
import collections, os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "intermed"))
import classify as C
D = C.load(sys.argv[1])
C.prepare(D)
cls, _ = C.classify(D)
cp, chain = C.critical_path(D, cls)
runs, byn = D["runs"], D["byn"]
names = next((D[k] for k in ("fields", "names", "fname") if k in D), {})
def nm(f):
    try:
        return str(names[f]).strip('"')
    except Exception:
        return f"#{f}"
print("keys", [k for k in D if isinstance(k, str)], "path", {k: v for k, v in cp.items() if k != "enablers"})
def first_in(node, p):
    return next((r for r in byn.get(node, []) if r["pass"] == p), None)
def root(node, p):
    way, seen = [], set()
    while node not in seen and len(way) < 60:
        seen.add(node)
        r = first_in(node, p)
        if r is None:
            break
        way.append((r["op"], node, r["ckind"], nm(r["cfield"])))
        if r["op"] in ("files", "readback", "toolnode") or r["cby"] is None or r["cby"] < 0:
            break
        node = r["cby"]
    return way
tot = collections.Counter(); edge = collections.defaultdict(lambda: [0, 0]); rows = []
for i in chain:
    r = runs[i]
    if cls[r["i"]] != "d:next pass":
        continue
    t = (r["t1"] - r["t0"]) / 1e6
    nxt = next((x for x in byn[r["node"]] if x["pass"] > r["pass"]), None)
    if nxt is None:
        continue
    way = root(r["node"], nxt["pass"])
    # the edge out of the files into the text, or the last there is
    e = next((w for w, u in zip(way, way[1:]) if u[0] in ("files", "readback", "toolnode")), way[-1])
    f = e[3]
    tot[r["op"]] += t
    edge[f"{e[2]} {f}"][0] += 1; edge[f"{e[2]} {f}"][1] += t
    rows.append((t, r["op"], r["node"], r["pass"], f"{way[0][2]} {way[0][3]}", len(way), f"{e[0]} {e[2]} {f}", way[-1][0]))
print("redone on the path:", round(sum(tot.values())), "ms in", len(rows), "runs, by operation:", {k: round(v) for k, v in tot.most_common()})
print("by the value behind it:")
for k, (n, t) in sorted(edge.items(), key=lambda x: -x[1][1])[:20]:
    print(f"  {t:8.0f} ms x{n} {k}")
print("the runs:")
for t, op, n, p, w, l, e, last in sorted(rows, reverse=True)[:26]:
    print(f"  {t:8.1f} ms {op} {n} (pass {p + 1}) woken by {w}; {l} wakes back: {e} [{last}]")
