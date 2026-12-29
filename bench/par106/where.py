#!/usr/bin/env python3
"""Where edits are slow: each document of a list (ci/research.json's, or
ci/manuals.json's by --ids) under one `phitex watch` session at -j J, a letter
changed and a sentence added at each of --places, saved, timed to the build
event and taken back; and the build's own counts.

    where.py --bin B --list L --doc DIR --out O [--ids a,b] [--places .1,.5,.9]
             [--kinds letter,sentence] [--reps N] [-j 8] [--cores 0,1] [--logs]

The slowest edit first, OUT/where.tsv; the watch's stderr in OUT/ID.err
(--logs: kept whole, gz, else its last lines where an edit failed).
"""
import argparse, gzip, json, os, shutil, statistics, subprocess, sys, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "scripts" / "ci"))
import common  # noqa: E402
import editsweep  # noqa: E402
import manuals  # noqa: E402

MORE = " This sentence was added to make the paragraph longer, so that its lines and perhaps the page break after it move."


def places(d, main, fs):
    """(file, offset, word) of the plain word at each fraction of the text."""
    path = d / main
    t = {path: path.read_text(encoding="latin-1")}
    cand = [(path, a, w) for a, w in editsweep.body(t[path])]
    for f, x in editsweep.inputs(d, t[path], {path}) if len(cand) < 40 else []:
        t[f] = x
        cand += [(f, a, w) for a, w in (editsweep.body(x) if "\\begin{document}" in x else editsweep.words(x))]
    if len(cand) < 3:
        cand += [(path, a, w) for a, w in editsweep.body(t[path], editsweep.loose)]
    return t, [cand[int(f * (len(cand) - 1))] if cand else None for f in fs]


def one(a, c):
    d, out = editsweep.WORK / "where" / c["id"], Path(a.out)
    common.fresh_copy(Path(a.doc) / c["dir"], d)
    cache = editsweep.WORK / "where-cache" / c["id"]
    shutil.rmtree(cache, ignore_errors=True)
    cache.mkdir(parents=True)
    env = manuals.side_env(c["engine"], {"PHITEX_CACHE_DIR": str(cache), "PHITEX_TIME_LIMIT_SECS": "1200"}, phitex=True)
    if os.environ.get("WHERE_ENV"):
        # (the caller's, common.sh's: a paper that needs the shell stops early under the corpus's)
        env = dict(os.environ, PHITEX_CACHE_DIR=str(cache))
    env.update({k: v for k, v in os.environ.items() if k.startswith("PHITEX_") and k not in env})
    r = dict(id=c["id"], engine=c["engine"], edits=[])
    texts, picks = places(d, c["main"], a.places)
    err = open(out / f"{c['id']}.err", "w+")
    t0 = time.monotonic()
    p = subprocess.Popen(["taskset", "-c", a.cores, a.bin, "watch", "--no-view", "--json", "--exact-pdf", "--no-synctex", "--engine", c["engine"], "-j", str(a.j), c["main"]],
                         cwd=d, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err)
    dog = threading.Timer(a.timeout, p.kill)
    dog.start()

    def build():
        for l in p.stdout:
            try:
                x = json.loads(l)
            except ValueError:
                continue
            if x.get("event") == "build":
                return x
        raise EOFError

    def save(f, text):
        tmp = f.with_name(f.name + ".tmp")
        tmp.write_text(text, encoding="latin-1")
        t = time.monotonic()
        os.replace(tmp, f)
        x = build()
        return (time.monotonic() - t) * 1e3, x

    try:
        x = build()
        r.update(cold_ms=(time.monotonic() - t0) * 1e3, ok=x.get("ok"), cold_nodes=x.get("nodes_run"), cold_runs=x.get("runs"), cold_rounds=x.get("rounds"))
        pdf = d / (Path(c["main"]).stem + ".pdf")
        r["md5"] = editsweep.md5(pdf)
        if not r["ok"]:
            log = d / (Path(c["main"]).stem + ".log")
            print(c["id"], "errors:", [l[:150] for l in (log.read_text(errors="replace").split("\n") if log.exists() else []) if l.startswith("!")][:4], str(x.get("errors") or x.get("diagnostics"))[:300], flush=True)
        print(c["id"], f"clean build {r['cold_ms']/1e3:.1f} s, ok {r['ok']}, PDF {str(r['md5'])[:10]} of {pdf.stat().st_size if pdf.exists() else 0} bytes", flush=True)
        time.sleep(1.5)
        todo = []
        for frac, pick in zip(a.places, picks):
            for kind in a.kinds if pick else []:
                f, at, w = pick
                todo.append((kind, frac, f, at, w, editsweep.other(w)[0] + w[1:] if kind == "letter" else w + MORE))
        if a.edits or c.get("edits"):
            todo = []
            for e in c.get("edits") or json.load(open(a.edits)):
                f = d / e.get("file", c["main"])
                texts.setdefault(f, f.read_text(encoding="latin-1"))
                ls = texts[f].split("\n")
                at = sum(len(l) + 1 for l in ls[: e["line"] - 1]) + ls[e["line"] - 1].index(e["old"])
                todo.append((e["name"], round(at / len(texts[f]), 2), f, at, e["old"], e["new"]))
        for kind, frac, f, at, w, to in todo:
            for _once in (1,):
                s = texts[f]
                new = s[:at] + to + s[at + len(w):]
                ts, back = [], []
                for _ in range(a.reps):
                    print(f"where: {kind} {frac}", file=err, flush=True)
                    ms, x = save(f, new)
                    ts.append(ms)
                    time.sleep(0.5)
                    print("where: back", file=err, flush=True)
                    ms, _ = save(f, s)
                    back.append(ms)
                    time.sleep(0.5)
                e = dict(kind=kind, at=frac, line=s.count("\n", 0, at) + 1, file=f.name, ms=statistics.median(ts), lo=min(ts), hi=max(ts), back=statistics.median(back), nodes=x.get("nodes_run"), runs=x.get("runs"), rounds=x.get("rounds"), ok=x.get("ok"))
                r["edits"].append(e)
                print(c["id"], f"clean {r['cold_ms']/1e3:.1f} s ({r['cold_runs']} runs)", {k: round(v, 1) if isinstance(v, float) else v for k, v in e.items()}, flush=True)
        if not todo:
            r["failed"] = "no plain word"
        p.stdin.write(b"q\n")
        p.stdin.close()
        p.wait(120)
    except (EOFError, OSError, subprocess.TimeoutExpired):
        r["failed"] = f"the watch ended after {time.monotonic() - t0:.0f} s"
    dog.cancel()
    p.kill()
    err.close()
    e = out / f"{c['id']}.err"
    if a.logs:
        with open(e, "rb") as i, gzip.open(str(e) + ".gz", "wb") as o:
            shutil.copyfileobj(i, o)
    elif "failed" in r:
        (out / f"{c['id']}.tail").write_text(e.read_text(errors="replace")[-3000:])
    e.unlink()
    for x in (d, cache):
        shutil.rmtree(x, ignore_errors=True)
    return r


def main():
    ap = argparse.ArgumentParser()
    for x in ("--bin", "--list", "--doc", "--out"):
        ap.add_argument(x, required=True)
    ap.add_argument("--ids", default="")
    ap.add_argument("--places", default="0.1,0.5,0.9")
    ap.add_argument("--kinds", default="letter,sentence")
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--timeout", type=int, default=3000)
    ap.add_argument("-j", type=int, default=8)
    ap.add_argument("--cores", required=True)
    ap.add_argument("--logs", action="store_true")
    # (in place of --places and --kinds: a list of {name, line, old, new} of
    # the main file, or of `file`, `old` of that line for `new`; a document
    # of the list may have its own, `edits`)
    ap.add_argument("--edits")
    a = ap.parse_args()
    a.places, a.kinds = [float(x) for x in a.places.split(",")], a.kinds.split(",")
    a.bin, a.out = os.path.abspath(a.bin), os.path.abspath(a.out)
    os.makedirs(a.out, exist_ok=True)
    m = json.load(open(a.list))
    ids = set(filter(None, a.ids.split(",")))
    cs = [c for c in m.get("documents") or m["manuals"] if not ids or c["id"] in ids]
    rs = []
    for c in cs:
        rs.append(one(a, c))
        if "failed" in rs[-1]:
            print(c["id"], "FAILED", rs[-1]["failed"], flush=True)
        json.dump(rs, open(f"{a.out}/where.json", "w"), indent=1)
    rows = sorted(((e, r) for r in rs for e in r["edits"]), key=lambda x: -x[0]["ms"])
    with open(f"{a.out}/where.tsv", "w") as f:
        print("ms\tclean_s\tof_clean\tid\tkind\tat\tfile:line\tnodes\truns\tclean_runs\trounds\tback_ms", file=f)
        for e, r in rows:
            print(f"{e['ms']:.0f}\t{r['cold_ms']/1e3:.1f}\t{e['ms']/r['cold_ms']:.2f}\t{r['id']}\t{e['kind']}\t{e['at']}\t{e['file']}:{e['line']}\t{e['nodes']}\t{e['runs']}\t{r['cold_runs']}\t{e['rounds']}\t{e['back']:.0f}", file=f)


if __name__ == "__main__":
    main()
