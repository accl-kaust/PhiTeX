#!/usr/bin/env python3
"""The loads' kept runs (crates/engines/tex/src/pkgmemo.rs) over the research
corpus: is a load applied what its run would have left, and is the PDF the
one a build without them gives?

    memosweep.py BIN LIST DOC OUT PAR

BIN is an observe build (PHITEX_PKG_TRACE, PHITEX_MEMO_CHECK). Each
document, in a cache of its own: with no record (the reference), with its
own at -j1 and -j8, then both again with PHITEX_MEMO_CHECK (every load whose
record holds is run all the same, and what it left compared). Then, an
engine's documents one after another in one cache (`shared`): each meets the
runs the documents before it left; in the list's order and in the other, so
that each meets those of every other document, and each order again with
PHITEX_MEMO_CHECK, a document's own records never there.
"""
import collections
import concurrent.futures as cf
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/ci"))
import common  # noqa: E402
import manuals  # noqa: E402

BIN, LIST, DOC, OUT, PAR = sys.argv[1:6]
OUT = Path(OUT)
W = Path(os.environ["w"]) / "ms"
OUT.mkdir(parents=True, exist_ok=True)


def build(c, cache, j, tag, check=False):
    d = W / "run" / f"{c['id']}-{tag}"
    common.fresh_copy(Path(DOC) / c["dir"], d)
    job = Path(c["main"]).stem
    (d / f"{job}.pdf").unlink(missing_ok=True)
    shutil.rmtree(cache / "docs", ignore_errors=True)
    env = dict(os.environ, **manuals.side_env(c["engine"], {"PHITEX_CACHE_DIR": str(cache), "NO_COLOR": "1", "PHITEX_PKG_TRACE": "1", "PHITEX_PKG_STATS": "1", "PHITEX_GRAPH": "sync"}, phitex=True))
    if check:
        env["PHITEX_MEMO_CHECK"] = "1"
    flags = ["--exact-pdf", "--engine", c["engine"]]
    try:
        p = subprocess.run([BIN, "build", *flags, "--no-synctex", "-j", str(j), c["main"]], cwd=d, env=env, capture_output=True, timeout=900)
        err = p.stderr.decode("utf-8", "replace")
        code = p.returncode
    except subprocess.TimeoutExpired:
        err, code = "", "timeout"
    pdf = d / f"{job}.pdf"
    m = hashlib.md5(pdf.read_bytes()).hexdigest()[:10] if pdf.exists() else None
    a = re.findall(r"^pkgmemo: (\d+) loads applied, (\d+) not", err, re.M)
    shutil.rmtree(d, ignore_errors=True)
    return {
        "md5": m,
        "exit": code,
        "applied": int(a[-1][0]) if a else 0,
        "not": int(a[-1][1]) if a else 0,
        "loads": int((re.findall(r"^PKG loads (\d+)", err, re.M) or [0])[-1]),
        "kept_not": re.findall(r"^pkgmemo: load \d+ (.*?): not kept: (.*)$", err, re.M | re.S)[:20] if "not kept" in err else [],
        "miss": re.findall(r"none of \d+ records holds: (.*)$", err, re.M)[:20],
        "differs": re.findall(r"^memo-check: load (\d+) DIFFERS: (.*)$", err, re.M),
        "same": len(re.findall(r"^memo-check: load \d+ same", err, re.M)),
        "tail": err[-300:] if code else "",
    }


def norecords(cache):
    for p in (cache / "formats").glob("*.pkg*"):
        shutil.rmtree(p, ignore_errors=True)


def one(c):
    cache = W / "c" / c["id"]
    shutil.rmtree(cache, ignore_errors=True)
    shutil.copytree(W / f"f-{c['engine']}", cache)
    r = {"id": c["id"], "ref": build(c, cache, 8, "ref")}
    r["j1"] = build(c, cache, 1, "j1")
    r["j8"] = build(c, cache, 8, "j8")
    r["check1"] = build(c, cache, 1, "check1", True)
    r["check8"] = build(c, cache, 8, "check8", True)
    shutil.rmtree(cache, ignore_errors=True)
    return r


def shared(engine, docs, tag, check):
    cache = W / f"shared-{engine}-{tag}"
    shutil.copytree(W / f"f-{engine}", cache)
    out = []
    for c in docs:
        a = build(c, cache, 8, tag, check)
        out.append((tag, c["id"], a))
    return out


def main():
    docs = json.load(open(LIST))["documents"]
    only = os.environ.get("ONLY")
    if only:
        docs = [c for c in docs if re.search(only, c["id"])]
    engines = sorted({c["engine"] for c in docs})
    for e in engines:  # (the format alone)
        c = next(c for c in docs if c["engine"] == e)
        (W / f"f-{e}").mkdir(parents=True)
        build(c, W / f"f-{e}", 8, "fmt")
        shutil.rmtree(W / f"f-{e}" / "docs", ignore_errors=True)
        norecords(W / f"f-{e}")
    bad = 0
    refs, all_ = {}, {}
    why = collections.Counter()
    with cf.ThreadPoolExecutor(int(PAR)) as ex:
        orders = [("shared", 1, False), ("reversed", -1, False), ("shared-check", 1, True), ("reversed-check", -1, True)]
        sh = [ex.submit(shared, e, [c for c in docs if c["engine"] == e][::k], tag, check) for tag, k, check in orders for e in engines]
        for r in cf.as_completed([ex.submit(one, c) for c in docs]):
            r = r.result()
            all_[r["id"]] = r
            ref = r["ref"]
            refs[r["id"]] = ref["md5"]
            wrong = [k for k in ("j1", "j8", "check1", "check8") if r[k]["md5"] != ref["md5"] or r[k]["exit"] != ref["exit"]]
            diff = r["check1"]["differs"] + r["check8"]["differs"]
            bad += bool(wrong or diff)
            for k, x in r["ref"]["kept_not"]:
                why[f"{re.sub(r'[0-9]+', 'N', x)}"] += 1
            print(f"{r['id']:24s} loads {ref['loads']:3d} applied j1 {r['j1']['applied']:3d} (missed {r['j1']['not']}) j8 {r['j8']['applied']:3d} (missed {r['j8']['not']}), checked same {r['check1']['same']}+{r['check8']['same']}, "
                  f"{'PDF ' + str(ref['md5']) if not wrong else 'WRONG PDF ' + str([(k, r[k]['md5'], r[k]['exit'], r[k]['tail'][-120:]) for k in wrong])}"
                  f"{'  DIFFERS ' + str(diff[:3]) if diff else ''}{'  not kept: ' + '; '.join(k[:50] + ': ' + x[:80] for k, x in ref['kept_not'][:6]) if ref['kept_not'] else ''}", flush=True)
        sums = collections.defaultdict(collections.Counter)
        for f in sh:
            for tag, i, a in f.result():
                ok = a["md5"] == refs[i] and a["exit"] == all_[i]["ref"]["exit"]
                bad += not ok or bool(a["differs"])
                sums[tag].update({"documents": 1, "wrong PDFs": int(not ok), "loads": a["loads"], "applied": a["applied"], "missed": a["not"], "compared the same": a["same"], "differ": len(a["differs"])})
                print(f"{tag} {i:24s} loads {a['loads']} applied {a['applied']} missed {a['not']} same {a['same']} {'ok' if ok else 'WRONG PDF ' + str(a['md5'])} {'DIFFERS ' + str(a['differs'][:3]) if a['differs'] else ''} {a['miss'][:4]}", flush=True)
        for tag, n in sums.items():
            print(f"{tag}: " + ", ".join(f"{k} {x}" for k, x in n.items()))
    json.dump(all_, open(OUT / "memosweep.json", "w"), indent=1)
    print("not kept, by reason:")
    for k, n in why.most_common(30):
        print(f"  {n:4d} {k[:160]}")
    print(f"memosweep: {len(docs)} documents, {bad} wrong")


main()
