#!/usr/bin/env python3
"""A first build of a document after another of its class: how much of the
first's kept runs (crates/engines/tex/src/pkgmemo.rs) serves the second.

    pairs.py count BIN OUT         loads applied, what refuses the others
    pairs.py time BASE NEW OUT REPS CORES   B's first build, base against new
    pairs.py fresh BASE NEW OUT    the nodes B's first build ran at each -j,
                                   no graph loaded, and its PDF (profile builds)

For each class, A is built in a cache that holds the format alone, then B,
never built there, of another name in another folder: the class and its
options the same, the packages after it, the text and the title its own, two
packages the two share (LAYOUT=same: all packages the same; LAYOUT=comments:
that, with comment lines and blank ones before and between them;
LAYOUT=defs: that, with more definitions between two of them). `count` takes an observe build (PHITEX_MEMO_WHY) and
also compares B's PDF with one built in a cache without A, and what each load
applied left with what its run leaves (PHITEX_MEMO_CHECK).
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

W = os.environ["w"] + "/pairs"
BODY = "This is one of the paragraphs of the text, with words enough to fill some lines of it and a formula $a_{%d}+b^2=c$ in the middle, so that a page has something to show and the paragraph builder has work to do here."
# (class line, whether xelatex, the lines B's preamble has and A's has not)
CLASSES = {
    "article": (r"\documentclass{article}", 0),
    "article-opt": (r"\documentclass[11pt,a4paper]{article}", 0),
    "acmart": (r"\documentclass[sigconf]{acmart}", 0),
    "IEEEtran": (r"\documentclass[conference]{IEEEtran}", 0),
    "llncs": (r"\documentclass[runningheads]{llncs}", 0),
    "beamer": (r"\documentclass{beamer}", 0),
    "memoir": (r"\documentclass[11pt,a4paper]{memoir}", 0),
    "elsarticle": (r"\documentclass[preprint,12pt]{elsarticle}", 0),
    "revtex": (r"\documentclass[aps,prl,reprint]{revtex4-2}", 0),
    "article-xe": (r"\documentclass{article}", 1),
    "acmart-xe": (r"\documentclass[sigconf]{acmart}", 1),
}
if "amsldoc0" in sys.argv + os.environ.get("CLASSES", "").split():
    CLASSES["amsldoc0"] = ("@amsldoc", 0)
ALL = dict(CLASSES)  # (the formats are made with one of each engine)
if os.environ.get("CLASSES"):
    CLASSES = {k: v for k, v in CLASSES.items() if k in os.environ["CLASSES"].split()}


LAYOUT = os.environ.get("LAYOUT", "other")
JS = [int(x) for x in os.environ.get("JS", "1 8 16").split()]


def doc(cls, which):
    t = lines(cls, which)
    if LAYOUT == "defs":
        k = max(i for i, l in enumerate(t[:3]) if l[:5] in (r"\docu", r"\usep"))
        t[k + 1 : k + 1] = [r"\newcommand{\my%s}{%s}" % (c, c) for c in ("a" if which == "a" else "bcdefg")]
    if which == "a" or LAYOUT != "comments":
        return "\n".join(t)
    k = t.index(r"\begin{document}")
    return "\n".join(["% a second document", "%", *(x for l in t[:k] for x in ((l, "", "% " + "-" * 40, "% what comes next", "") if l[:5] in (r"\docu", r"\usep") else (l,))), *t[k:]])


def lines(cls, which):
    if cls == "@amsldoc":
        t = open("bench/amsldoc/amsldoc.tex", encoding="latin-1").read()
        return [t[: t.index("\n\\begin{document}")], r"\begin{document}", "x", r"\end{document}", ""]
    a = which == "a"
    pk = (["amsmath", "graphicx", "booktabs", "hyperref"] if a else ["xcolor", "amsmath", "graphicx", "enumitem", "hyperref"])
    if LAYOUT != "other":
        a = True
        pk = ["amsmath", "graphicx", "booktabs", "hyperref"]
    if "beamer" in cls:
        pk = [p for p in pk if p not in ("hyperref", "enumitem")]
    if "acmart" in cls:
        pk = ["subcaption"] if a else ["multirow", "subcaption"]
    a = which == "a"
    t = [cls, *(r"\usepackage{%s}" % p for p in pk), r"\title{%s}" % ("A First Report" if a else "Notes on Something Else"), r"\author{%s}" % ("One Author" if a else "Another Person")]
    if "acmart" in cls:
        t.append(r"\affiliation{\institution{An Institute}\country{Nowhere}}")
    t.append(r"\begin{document}")
    if "beamer" in cls:
        for i in range(3 if a else 5):
            t += [r"\begin{frame}{Frame %d}" % i, BODY % i, r"\end{frame}"]
    else:
        t.append(r"\maketitle")
        for i in range(2 if a else 3):
            t += [r"\section{%s %d}" % ("Part" if a else "Chapter", i), "", *(x for k in range(4) for x in (BODY % k, ""))]
    return [*t, r"\end{document}", ""]


def put(name, which):
    cls, _ = ALL[name]
    d = f"{W}/{'paper' if which == 'a' else 'other-notes'}"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    m = "paper.tex" if which == "a" else "notes.tex"
    open(f"{d}/{m}", "w").write(doc(cls, which))
    return d, m


def gone():
    while subprocess.run(["pgrep", "-x", "phitex"], stdout=subprocess.DEVNULL).returncode == 0:
        time.sleep(0.02)


def build(b, cache, name, which, j=8, env=None, cores=None):
    gone()
    d, m = put(name, which)
    e = dict(os.environ, PHITEX_CACHE_DIR=cache, NO_COLOR="1", **(env or {}))
    if ALL[name][1]:
        e["FONTCONFIG_FILE"] = os.path.abspath("scripts/xetex/fonts.conf")
    cmd = (["taskset", "-c", cores] if cores else []) + [b, "build", "--exact-pdf", "--no-synctex", "--engine", "xelatex" if ALL[name][1] else "pdflatex", "-j", str(j), m]
    # (its words to a file: a pipe stays open until the worker that keeps
    # the graph after the command has returned ends, and that was timed)
    err = f"{W}/err.txt"
    with open(err, "wb") as f:
        t = time.monotonic()
        subprocess.run(cmd, cwd=d, env=e, stdout=subprocess.DEVNULL, stderr=f)
        t = time.monotonic() - t
    if "PHITEX_GRAPH" in e:
        gone()
    pdf = f"{d}/{m[:-4]}.pdf"
    return t, hashlib.md5(open(pdf, "rb").read()).hexdigest()[:10] if os.path.exists(pdf) else None, open(err, errors="replace").read()


def fresh(fmt, to):
    gone()
    shutil.rmtree(to, ignore_errors=True)
    shutil.copytree(fmt, to)
    return to


def formats(b, tag):
    r = {}
    for xe, n in ((0, "article"), (1, "article-xe")):
        r[xe] = c = f"{W}/f-{tag}-{xe}"
        shutil.rmtree(c, ignore_errors=True)
        build(b, c, n, "a", env={"PHITEX_GRAPH": "sync"})
        shutil.rmtree(f"{c}/docs", ignore_errors=True)
        for x in os.listdir(f"{c}/formats"):
            if ".pkg" in x:
                shutil.rmtree(f"{c}/formats/{x}")
    return r


def count(b, out):
    os.makedirs(out, exist_ok=True)
    f = formats(b, "o")
    sync = {"PHITEX_GRAPH": "sync", "PHITEX_PKG_TRACE": "1", "PHITEX_PKG_STATS": "1", "PHITEX_MEMO_WHY": "1", "PHITEX_TEX_TIME": "1"}
    bad = 0
    for n, (_, xe) in CLASSES.items():
        c = fresh(f[xe], f"{W}/c")
        _, _, ea = build(b, c, n, "a", env=sync)
        kept = f"{W}/kept"
        fresh(c, kept)
        _, mb, e = build(b, c, n, "b", env=sync)
        _, mc, ec = build(b, fresh(kept, f"{W}/c"), n, "b", env=dict(sync, PHITEX_MEMO_CHECK="1"))
        _, m0, _ = build(b, fresh(f[xe], f"{W}/c"), n, "b", env=sync)
        for k, x in (("a", ea), ("b", e), ("check", ec)):
            open(f"{out}/{n}-{k}.err", "w").write(x)
        a = (re.findall(r"^pkgmemo: (\d+) loads applied, (\d+) not", e, re.M) or [("?", "?")])[-1]
        loads = (re.findall(r"^PKG loads (\d+)", e, re.M) or ["?"])[-1]
        diff = re.findall(r"^memo-check: (load \d+ DIFFERS.*)$", ec, re.M)
        same = len(re.findall(r"^memo-check: load \d+ same", ec, re.M))
        ok = m0 and mb == m0 == mc and not diff
        bad += not ok
        print(f"{n:12s} loads {loads}: applied {a[0]}, with records none of which holds {a[1]}; checked same {same}; PDF {m0} {'ok' if ok else 'WRONG ' + str((mb, mc, diff[:2]))}")
        for l in re.findall(r"^pkgmemo: load \d+ .*not kept.*$", ea, re.M):
            print("    A:", l[:170])
        why = collections.OrderedDict()
        for l, x in re.findall(r"^memo-why: load (\d+) (.*)$", e, re.M):
            why.setdefault(l, []).append(x)
        done = sorted(int(x) for x in re.findall(r"^pkgmemo: load (\d+) applied", e, re.M))
        print("    B applied:", done, "; none held:", [x[:150] for x in re.findall(r"^pkgmemo: (load \d+ .*none of .*)$", e, re.M)])
        for l, xs in why.items():
            if int(l) in done:
                continue
            xs = list(dict.fromkeys(xs))
            print(f"    B load {l}, {len(xs)}: " + "; ".join(x[:110] for x in xs[:9]))
    print(f"pairs: {len(CLASSES)} classes, {bad} wrong")


def timed(base, new, out, reps, cores):
    os.makedirs(out, exist_ok=True)
    fs = {"base": formats(base, "base"), "new": formats(new, "new")}
    bins = {"base": base, "new": new}
    t, md = collections.defaultdict(list), collections.defaultdict(set)
    kept = {}
    for n, (_, xe) in CLASSES.items():
        for v in fs:
            kept[v, n] = c = fresh(fs[v][xe], f"{W}/k-{v}-{n}")
            build(bins[v], c, n, "a", env={"PHITEX_GRAPH": "sync"})
    for i in range(reps):
        for n in CLASSES:
            for j in JS:
                for v in ("base", "new") if i % 2 == 0 else ("new", "base"):
                    s, m, _ = build(bins[v], fresh(kept[v, n], f"{W}/c"), n, "b", j=j, cores=cores)
                    t[n, j, v].append(s)
                    md[n].add(m)
    for n in CLASSES:
        c = []
        for j in JS:
            a, b = t[n, j, "base"], t[n, j, "new"]
            c.append(f"-j{j} base {st.median(a):.3f} ({min(a):.3f}-{max(a):.3f}) new {st.median(b):.3f} ({min(b):.3f}-{max(b):.3f}) {st.median(b) / st.median(a):.2f}x")
        print(f"{n:12s} {'   '.join(c)}   {'one PDF ' + str(md[n]) if len(md[n]) == 1 and None not in md[n] else 'PDFS DIFFER ' + str(md[n])}")
    json.dump({f"{n}/{j}/{v}": x for (n, j, v), x in t.items()}, open(f"{out}/pairs.json", "w"))


def fresh_builds(base, new, out):
    os.makedirs(out, exist_ok=True)
    bins = {"base": base, "new": new}
    fs = {v: formats(b, v) for v, b in bins.items()}
    bad = 0
    for n, (_, xe) in CLASSES.items():
        c, md = [], set()
        for v, b in bins.items():
            kept = fresh(fs[v][xe], f"{W}/k-{v}")
            build(b, kept, n, "a", env={"PHITEX_GRAPH": "sync"})
            for j in JS:
                _, m, e = build(b, fresh(kept, f"{W}/c"), n, "b", j=j, env={"PHITEX_GRAPH": "0", "PHITEX_TEX_TIME": "1", "PHITEX_ROUND_ACCT": "1"})
                open(f"{out}/{n}-{v}-j{j}.err", "w").write(e)
                k = [int(x) for x in re.findall(r"^acct: \d+ runs, (\d+) nodes run", e, re.M)]
                md.add(m)
                bad += not k or k[0] == 0
                c.append(f"{v} -j{j} {'+'.join(map(str, k)) or 'NONE'}")
        bad += len(md) != 1 or None in md
        print(f"{n:12s} nodes run: {', '.join(c)}; PDF {' '.join(map(str, md))}")
    print(f"fresh: {bad} bad")


os.makedirs(W, exist_ok=True)
if sys.argv[1] == "fresh":
    fresh_builds(sys.argv[2], sys.argv[3], sys.argv[4])
elif sys.argv[1] == "count":
    count(sys.argv[2], sys.argv[3])
else:
    timed(sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5]), sys.argv[6])
