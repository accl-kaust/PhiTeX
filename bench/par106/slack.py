#!/usr/bin/env python3
"""What an edit's evaluation could gain from threads: its work (every run
and its commit) over its span (the longest chain of runs each of which
needs the one before), of a watch at -j1 with the engine's logs
(PHITEX_RUN_LOG, PHITEX_INTERMED_LOG; a profile build).

    slack.py PHITEX SRCDIR MAIN OUTDIR CORES [flags]

The span from two sides: `woken`, each run after the one whose commit asked
for it (and after its node's own last run): the least it can be; `read`,
each run after the last commit before it in the text that changed any field
it reads, too: the most. A final node (the link, the written files, the
output) is after all before it. The rest of the wall is outside the runs.
"""
import collections
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time

spec = importlib.util.spec_from_file_location("edits", os.path.join(os.path.dirname(os.path.abspath(__file__)), "edits.py"))
E = importlib.util.module_from_spec(spec)
spec.loader.exec_module(E)
FINAL = {"link", "dvi", "files"}


def spans(log):
    runs, done, imc, wall = [], collections.defaultdict(list), collections.defaultdict(list), 0.0
    for l in log.split("\n"):
        if l.startswith("imr\t"):
            p = l.split("\t")
            fs = set()
            for t in p[16].split() if len(p) > 16 else []:
                k, _, _ = t.rpartition("=")
                if k and k[0] in "FEON":
                    fs.add(int(k[1:].partition(":")[0]))
            runs.append(dict(n=int(p[1]), op=p[2], pos=int(p[3]), t0=int(p[4]), t1=int(p[5]), by=int(p[10]) - 1, fs=fs))
        elif l.startswith("imc\t"):
            p = l.split("\t")
            c = {int(t.partition("=")[0]) for t in p[7].split() if not t.startswith("many")}
            c |= {int(x) for x in p[8].split()} if len(p) > 8 else set()
            imc[int(p[1])].append((int(p[3]), c))
        elif m := re.match(r"commit: node (\d+) done (\d+)", l):
            done[int(m[1])].append(int(m[2]))
        elif m := re.match(r"acct-edit: wall ([\d.]+)", l):
            wall += float(m[1])
    runs.sort(key=lambda r: r["t0"])
    for r in runs:
        r["end"] = min((d for d in done[r["n"]] if d >= r["t1"]), default=r["t1"])
        r["ch"] = next((c for t, c in sorted(imc[r["n"]]) if t >= r["t1"]), set())
    work = sum(r["end"] - r["t0"] for r in runs)
    out, chains = [], []
    for mode in ("woken", "read"):
        for i, r in enumerate(runs):
            best, at = 0, None
            for j in range(i - 1, -1, -1):
                s = runs[j]
                if s["f_" + mode] <= best:
                    continue
                if s["n"] == r["n"] or s["n"] == r["by"] or r["op"] in FINAL or (mode == "read" and s["pos"] < r["pos"] and s["ch"] & r["fs"]):
                    best, at = s["f_" + mode], j
            r["f_" + mode], r["p"] = best + r["end"] - r["t0"], at
        if not runs:
            return wall, 0, 0, [0, 0], ["", ""]
        k = max(range(len(runs)), key=lambda i: runs[i]["f_" + mode])
        out.append(runs[k]["f_" + mode])
        ops = collections.Counter()
        while k is not None:
            ops[runs[k]["op"]] += runs[k]["end"] - runs[k]["t0"]
            k = runs[k]["p"]
        chains.append(" ".join(f"{o} {t / 1e6:.0f}" for o, t in ops.most_common(5)))
    return wall, len(runs), work / 1e6, [x / 1e6 for x in out], chains


def main():
    phitex, src, main_, out, cores = sys.argv[1:6]
    flags = sys.argv[6:]
    os.makedirs(out, exist_ok=True)
    name = os.path.splitext(main_)[0]
    base = os.path.dirname(src.rstrip("/"))
    env = {"PHITEX_CACHE_DIR": f"{base}/sc-{name}"}
    # (the graph saved by a build: the logged watch loads it, no clean
    # build in its log)
    shutil.copytree(src, f"{base}/sp-{name}", symlinks=True)
    p = os.path.join(f"{base}/sp-{name}")
    E.shutil.rmtree(f"{base}/we-{name}", ignore_errors=True)
    os.rename(p, f"{base}/we-{name}")
    subprocess.run([phitex, "build", *flags, "-j", "8", main_], cwd=f"{base}/we-{name}", env=dict(os.environ, PHITEX_GRAPH="sync", **env), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    w = E.Watch(phitex, src, main_, f"{base}/we-{name}", 1, cores, flags, dict(env, PHITEX_ROUND_ACCT="1", PHITEX_RUN_LOG="1", PHITEX_INTERMED_LOG="1"), f"{out}/{name}.err")
    time.sleep(3)
    print(f"{name}: first {w.cold * 1e3:.0f} ms\nkind        runs  work ms | span woken (work/span) | span read (work/span) | chains, ms by op")
    for kind, fn in E.KINDS:
        for turn in range(2):  # (the first of a kind warms the caches; the second told)
            n0 = os.path.getsize(w.err)
            w.save(E.edited(w.text, fn))
            time.sleep(1.5)
            with open(w.err, errors="replace") as f:
                f.seek(n0)
                log = f.read()
            w.save(w.text)
            time.sleep(1.5)
        _, n, work, (a, b), ch = spans(log)
        print(f"{kind:10s} {n:5d} {work:8.1f} | {a:7.1f} ({work / max(a, 0.01):4.1f}x) | {b:7.1f} ({work / max(b, 0.01):4.1f}x) | woken: {ch[0]} | read: {ch[1]}", flush=True)
    w.close()


main()
