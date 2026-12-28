#!/usr/bin/env python3
"""A corpus document's first build where others of its class were built before.

    classfirst.py BASE NEW LIST DOC REPS CORES

The research corpus's documents that share a class (whatever their options and
preambles): each built first in a cache that holds the format and the records
of the others of its class, never its own; BASE against NEW, interleaved, at
JS. The loads applied are said by the observe builds of the two, in
the folders beside theirs named with `po` (a build of its own, untimed).
"""
import collections
import hashlib
import json
import os
import re
import shutil
import statistics as st
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/ci"))
import common  # noqa: E402
import manuals  # noqa: E402

BASE, NEW, LIST, DOC, REPS, CORES = sys.argv[1:7]
BINS = {"base": BASE, "new": NEW}
W = Path(os.environ["w"]) / "cf"
JS = os.environ.get("JS", "1 8").split()


def klass(c):
    t = (Path(DOC) / c["dir"] / c["main"]).read_text(encoding="latin-1")
    t = re.sub(r"(?<!\\)%.*", "", t)
    m = re.search(r"\\documentclass\s*(\[[^\]]*\])?\s*\{([^}]*)\}", t)
    if not m:  # (a main file that reads another)
        for f in sorted((Path(DOC) / c["dir"]).glob("*.tex")):
            m = re.search(r"^\\documentclass\s*(\[[^\]]*\])?\s*\{([^}]*)\}", f.read_text(encoding="latin-1"), re.M)
            if m:
                break
    return (c["engine"], m[2].strip()) if m else None


def gone():
    while subprocess.run(["pgrep", "-x", "phitex"], stdout=subprocess.DEVNULL).returncode == 0:
        time.sleep(0.02)


def build(b, c, cache, j, sync=False, trace=False):
    gone()
    d = W / "run"
    common.fresh_copy(Path(DOC) / c["dir"], d)
    job = Path(c["main"]).stem
    (d / f"{job}.pdf").unlink(missing_ok=True)
    shutil.rmtree(cache / "docs", ignore_errors=True)
    e = {"PHITEX_CACHE_DIR": str(cache), "NO_COLOR": "1"}
    e.update({"PHITEX_GRAPH": "sync"} if sync else {})
    e.update({"PHITEX_PKG_TRACE": "1", "PHITEX_PKG_STATS": "1"} if trace else {})
    env = dict(os.environ, **manuals.side_env(c["engine"], e, phitex=True))
    with open(W / "err.txt", "wb") as f:
        t = time.perf_counter()
        p = subprocess.run(["taskset", "-c", CORES, b, "build", "--exact-pdf", "--engine", c["engine"], "--no-synctex", "-j", j, c["main"]], cwd=d, env=env, stdout=subprocess.DEVNULL, stderr=f)
        t = time.perf_counter() - t
    gone()
    pdf = d / f"{job}.pdf"
    a = re.findall(r"^pkgmemo: (\d+) loads applied", (W / "err.txt").read_text(errors="replace"), re.M)
    return t, hashlib.md5(pdf.read_bytes()).hexdigest()[:10] if pdf.exists() else None, p.returncode, int(a[-1]) if a else 0


W.mkdir(parents=True, exist_ok=True)
groups = collections.defaultdict(list)
for c in json.load(open(LIST))["documents"]:
    if klass(c):
        groups[klass(c)].append(c)
cases = [(k, c, [x for x in cs if x is not c]) for k, cs in sorted(groups.items()) if len(cs) > 1 for c in cs]
caches, applied = {}, {}
for v, b in BINS.items():
    for k, c, others in cases:
        cache = caches[v, c["id"]] = W / f"c-{v}-{c['id']}"
        for x in others:
            build(b, x, cache, "8", sync=True)
        shutil.rmtree(cache / "docs", ignore_errors=True)
        shutil.copytree(cache, W / "cc", symlinks=True)
        applied[v, c["id"]] = build(str(Path(b).parent) + "po/phitex", c, W / "cc", "8", trace=True)[3]
        shutil.rmtree(W / "cc")
t, md = collections.defaultdict(list), collections.defaultdict(set)
for i in range(int(REPS)):
    for k, c, _ in cases:
        for j in JS:
            for v in ("base", "new") if i % 2 else ("new", "base"):
                shutil.copytree(caches[v, c["id"]], W / "cc", symlinks=True)
                s, m, code, _ = build(BINS[v], c, W / "cc", j)
                shutil.rmtree(W / "cc")
                t[c["id"], j, v].append(s)
                md[c["id"]].add((m, code))
for j in JS:
    print(f"== -j{j}: the first build after the others of its class, s, medians of {REPS}")
    r = collections.defaultdict(list)
    for k, c, _ in cases:
        i = c["id"]
        a, b = st.median(t[i, j, "base"]), st.median(t[i, j, "new"])
        r[k].append(b / a)
        print(f"{'/'.join(k):22s} {i:24s} {a:.3f} -> {b:.3f} {b / a:.2f}x  loads applied {applied['base', i]} -> {applied['new', i]}  {'one PDF' if len(md[i]) == 1 and None not in next(iter(md[i])) else 'PDFS DIFFER ' + str(md[i])}")
    for k, xs in r.items():
        print(f"   {'/'.join(k)}: {st.geometric_mean(xs):.2f}x over {len(xs)}")
