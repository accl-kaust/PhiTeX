"""loo.py DUMPS MAX DOC...: for each document the macros whose calls may be
skipped, learnt from the others only: called at least 30 times in them and
in at least two, of those calls at most a share MAX in the slice (macros.tsv of oracle.rs
--learn: name, calls, calls needed, ns). To DUMPS/<doc>/rules.tsv."""
import collections, sys
d, m, docs = sys.argv[1], float(sys.argv[2]), sys.argv[3:]
t = {}
for x in docs:
    t[x] = {}
    for l in open(f"{d}/{x}/macros.tsv", errors="replace"):
        p = l.rstrip("\n").split("\t")
        if len(p) == 4:
            t[x][p[0]] = (int(p[1]), int(p[2]))
for x in docs:
    s = collections.defaultdict(lambda: [0, 0, 0])
    for y in docs:
        if y != x:
            for k, (c, w) in t[y].items():
                s[k][0] += c
                s[k][1] += w
                s[k][2] += 1
    with open(f"{d}/{x}/rules.tsv", "w") as f:
        n = 0
        for k, (c, w, n2) in s.items():
            if c >= 30 and n2 >= 2 and w <= m * c:
                f.write(f"{k}\t{c}\t{w}\n")
                n += 1
    print(x, "rules", n, "of them called here", sum(1 for k in t[x] if s[k][0] >= 30 and s[k][2] >= 2 and s[k][1] <= m * s[k][0]))
