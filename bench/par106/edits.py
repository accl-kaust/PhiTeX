#!/usr/bin/env python3
"""How an edit's time scales with threads: one `phitex watch` session per
-j, each kind of edit saved, timed from the save to the build event, then
taken back (also a build, waited for, not timed).

    edits.py REL PROF DOCDIR MAIN OUTDIR CORES JS REPS [FLAG ...]

REL times; PROF (features phitex-tex/profile,observe) gives, once per kind
and -j, the evaluation's runs, busy time, critical path and longest runs.
The sites are found by shape, never by the document's words. After every
edit the PDF's md5 is kept: one kind must give one md5 at every -j, and
taking the edit back must give the first build's. EDITS_CLEAN=1: the
edited document is built clean as well, and its PDF and the files it reads
back must be the edit's.
"""
import atexit
import collections
import hashlib
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import time

WORD = re.compile(r" ([a-z]{5,9})[ .,]")


def md5(p):
    try:
        return hashlib.md5(open(p, "rb").read()).hexdigest()[:10]
    except OSError:
        return None


def back_files(d, name):
    """The files the job writes and reads back, by their extension."""
    r = {}
    for e in ("aux", "toc", "out", "lof", "lot", "bbl", "idx", "ind", "bcf"):
        x = md5(os.path.join(d, f"{name}.{e}"))
        if x:
            r[e] = x
    return r


def plain(l):
    return bool(l.strip()) and not l.lstrip().startswith(("\\", "%")) and not any(c in l for c in ("\\verb", "{", "$", "%", "&"))


def body(ls, f, pred):
    b = next(i for i, l in enumerate(ls) if l.startswith("\\begin{document}"))
    n = len(ls)
    at = b + int((n - b) * f)
    for i in list(range(at, n - 3)) + list(range(b + 1, at)):
        if pred(i):
            return i
    return None


def letter(ls):
    i = body(ls, 0.5, lambda i: plain(ls[i]) and WORD.search(ls[i]))
    m = WORD.search(ls[i])
    c = ls[i][m.start(1) + 2]
    ls[i] = ls[i][: m.start(1) + 2] + ("e" if c != "e" else "a") + ls[i][m.start(1) + 3 :]


def word(ls):
    i = body(ls, 0.5, lambda i: plain(ls[i]) and WORD.search(ls[i]))
    m = WORD.search(ls[i])
    ls[i] = ls[i][: m.start(1)] + m.group(1)[::-1] + ls[i][m.end(1) :]


def sentence(ls):
    i = body(ls, 0.4, lambda i: plain(ls[i]) and plain(ls[i + 1]))
    ls[i] += " This sentence was added to make the paragraph longer, so that its lines and perhaps the page break after it move."


def paragraph(ls):
    i = body(ls, 0.4, lambda i: ls[i].strip() == "" and plain(ls[i + 1]))
    ls[i + 1 : i + 1] = ["A paragraph was added here with a few sentences of its own. " * 4, ""]


def heading(ls):
    i = body(ls, 0.3, lambda i: re.match(r"\\(sub)?section\{", ls[i]))
    ls[i] = re.sub(r"^(\\(?:sub)?section\{)", r"\1Revised ", ls[i])


def label(ls):
    # (one renamed: its references find none, its line of the .aux another)
    i = body(ls, 0.3, lambda i: not ls[i].lstrip().startswith("%") and re.search(r"\\label\{[^}]*\}", ls[i]))
    ls[i] = re.sub(r"(\\label\{[^}]*)\}", r"\1z}", ls[i], count=1)


def cite(ls):
    i = body(ls, 0.4, lambda i: not ls[i].lstrip().startswith("%") and re.search(r"~?\\cite\{[^}]*\}", ls[i]))
    ls[i] = re.sub(r"~?\\cite\{[^}]*\}", "", ls[i], count=1)


def definition(ls):
    # (a macro of a font command, used across the body)
    pats = [(r"(\\newcommand\{\\nfn\}\[1\]\{)\\texttt", r"\1\\textsf"), (r"(\\newcommand\{\\\w+\}\{)\\textsc", r"\1\\textbf")]
    for p, r in pats:
        for i, l in enumerate(ls):
            if re.match(p, l):
                ls[i] = re.sub(p, r, l)
                return
    raise SystemExit("no definition")


def option(ls):
    for p, r in ((r"\\usepackage\{amsmath\}", r"\\usepackage[intlimits]{amsmath}"), (r"\\usepackage\{algpseudocode\}", r"\\usepackage[noend]{algpseudocode}")):
        for i, l in enumerate(ls):
            if re.match(p, l):
                ls[i] = re.sub(p, r, l)
                return
    raise SystemExit("no option")


KINDS = [("letter", letter), ("word", word), ("sentence", sentence), ("paragraph", paragraph), ("heading", heading), ("label", label), ("cite", cite), ("definition", definition), ("option", option)]
if os.environ.get("KINDS"):
    KINDS = [k for k in KINDS if k[0] in os.environ["KINDS"].split()]


class Watch:
    def __init__(self, binary, src, main, d, j, cores, flags, env, err):
        shutil.rmtree(d, ignore_errors=True)
        shutil.copytree(src, d, symlinks=True)
        self.path, self.d = os.path.join(d, main), d
        self.pdf = os.path.join(d, os.path.splitext(main)[0] + ".pdf")
        self.err = err
        self.text = open(self.path, encoding="latin-1").read()
        t = time.monotonic()
        self.p = subprocess.Popen(["taskset", "-c", cores, binary, "watch", "--no-view", "--json", *flags, "-j", str(j), main], cwd=d,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(err, "w"), env=dict(os.environ, **env))
        atexit.register(self.p.kill)  # (a script that fails leaves no watch behind)
        self.build()
        self.cold = time.monotonic() - t

    def build(self):
        for line in self.p.stdout:
            try:
                x = json.loads(line)
            except ValueError:
                continue
            if x.get("event") == "build":
                return x
        raise SystemExit(f"watch ended: {open(self.err, errors='replace').read()[-600:]}")

    def save(self, text):
        t = time.monotonic()
        open(self.path + ".tmp", "w", encoding="latin-1").write(text)
        os.replace(self.path + ".tmp", self.path)
        x = self.build()
        return time.monotonic() - t, x

    def close(self):
        self.p.stdin.write(b"q\n")
        self.p.stdin.close()
        try:
            self.p.wait(60)
        except subprocess.TimeoutExpired:
            self.p.kill()


def edited(text, fn):
    ls = text.split("\n")
    fn(ls)
    return "\n".join(ls)


def clean(binary, src, main, d, text, cores, flags, name):
    """The document with this text built from nothing: its PDF's md5 and
    the files it reads back."""
    shutil.rmtree(d, ignore_errors=True)
    shutil.copytree(src, d, symlinks=True)
    open(os.path.join(d, main), "w", encoding="latin-1").write(text)
    subprocess.run(["taskset", "-c", cores, binary, "build", *flags, "-j", "1", main], cwd=d, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                   env=dict(os.environ, PHITEX_CACHE_DIR=d + "-cc", PHITEX_GRAPH="0"))
    return [str(md5(os.path.join(d, name + ".pdf")))], back_files(d, name)


def sites(text):
    """The kinds this document has a place for (the others are named)."""
    ks = []
    for kind, fn in KINDS:
        try:
            edited(text, fn)
            ks.append((kind, fn))
        except (SystemExit, TypeError) as e:
            print(f"  {kind}: no place in this document ({e})", flush=True)
    return ks


def acct(text):
    """The edit's evaluations summed (PHITEX_ROUND_ACCT, PHITEX_TEX_TIME)."""
    r = collections.Counter()
    for m in re.finditer(r"^acct-edit: wall ([\d.]+) ms, (\d+) runs, (\d+) nodes run, .*?; op ([\d.]+) ms commit ([\d.]+) ms re-ask ([\d.]+) ms idle ([\d.]+)", text, re.M):
        for k, v in zip(("wall", "runs", "nodes", "op", "commit", "reask", "idle"), m.groups()):
            r[k] += float(v)
    cp = [(int(a), float(b)) for a, b in re.findall(r"^acct: critical path (\d+) nodes, ([\d.]+) ms", text, re.M)]
    r["cp"] = sum(b for _, b in cp)
    r["cpn"] = sum(a for a, _ in cp)
    return dict(r), re.findall(r"^acct: longest runs: (.*)$", text, re.M)


def main():
    rel, prof, src, main_, out, cores, js, reps = sys.argv[1:9]
    flags = sys.argv[9:]
    reps = int(reps)
    js = [int(x) for x in js.split()]
    os.makedirs(out, exist_ok=True)
    name = os.path.splitext(main_)[0]
    base = os.path.dirname(src.rstrip("/"))
    res = {}
    kinds = sites(open(os.path.join(src, main_), encoding="latin-1").read())
    # (EDITS_SHARED=1: one cache for every -j, each session loading the
    # graph the one before saved)
    # (EDITS_WATCH_ENV="A=1 B=2": the watches' alone, not the clean builds')
    more = dict(x.split("=", 1) for x in os.environ.get("EDITS_WATCH_ENV", "").split())
    own = (lambda j: "") if os.environ.get("EDITS_SHARED") else (lambda j: f"-{j}")
    for j in js:
        w = Watch(rel, src, main_, f"{base}/we-{name}", j, cores, flags, {"PHITEX_CACHE_DIR": f"{base}/ec-{name}{own(j)}", **more}, f"{out}/{name}-j{j}-{len(res)}.err")
        time.sleep(1.5)
        first = md5(w.pdf)
        print(f"{name} -j{j}: first build {w.cold * 1e3:.0f} ms md5 {first}", flush=True)
        for kind, fn in kinds:
            t2 = edited(w.text, fn)
            ts, ms, back, fs = [], set(), set(), {}
            for k in range(reps):
                t, _ = w.save(t2)
                ts.append(t)
                time.sleep(0.4)
                ms.add(md5(w.pdf))
                kept = f"{base}/kept.pdf"
                shutil.copy(w.pdf, kept)
                fs = back_files(w.d, name)
                w.save(w.text)
                time.sleep(0.4)
                back.add(md5(w.pdf))
                if sum(ts) > 60 and k >= 2:
                    break
            res[(kind, j)] = dict(ms=statistics.median(ts) * 1e3, lo=min(ts) * 1e3, hi=max(ts) * 1e3, n=len(ts), md5=sorted(map(str, ms)), back=back == {first}, first=first)
            print(f"  {kind:10s} j{j:<2d} {res[(kind, j)]}", flush=True)
            if os.environ.get("EDITS_CLEAN"):
                was = (sorted(map(str, ms)), fs)
                now = clean(rel, src, main_, f"{base}/cl-{name}", t2, cores, flags, name)
                if was != now and os.environ.get("EDITS_KEEP"):
                    # (both PDFs kept, to look at)
                    k = os.environ["EDITS_KEEP"]
                    shutil.copy(kept, f"{k}/{name}-{kind}-j{j}-edit.pdf")
                    shutil.copy(os.path.join(f"{base}/cl-{name}", name + ".pdf"), f"{k}/{name}-{kind}-j{j}-clean.pdf")
                print(f"  {kind:10s} j{j:<2d} clean build: {'same' if was == now else f'DIFFERENT {was} {now}'}", flush=True)
        w.close()
    for j in [] if os.environ.get("EDITS_NOPROF") else js:
        w = Watch(prof, src, main_, f"{base}/wp-{name}", j, cores, flags,
                  {"PHITEX_CACHE_DIR": f"{base}/pc-{name}{own(j)}", "PHITEX_ROUND_ACCT": "1", "PHITEX_TEX_TIME": "1", "PHITEX_CHAIN_ALL": "1"}, f"{out}/{name}-prof-j{j}.err")
        time.sleep(1.5)
        for kind, fn in kinds:
            # (EDITS_PROF_WARM=N: the edit made and taken back N times first)
            for _ in range(int(os.environ.get("EDITS_PROF_WARM", 0))):
                w.save(edited(w.text, fn))
                time.sleep(0.4)
                w.save(w.text)
                time.sleep(0.4)
            n0 = os.path.getsize(w.err)
            w.save(edited(w.text, fn))
            time.sleep(1.0)
            with open(w.err, errors="replace") as f:
                f.seek(n0)
                log = f.read()
            open(f"{out}/{name}-{kind}-j{j}.log", "w").write(log)
            a, lg = acct(log)
            res[(kind, j)]["acct"] = a
            print(f"  acct {kind:10s} j{j:<2d} {json.dumps({k: round(v, 1) for k, v in a.items()})}", flush=True)
            w.save(w.text)
            time.sleep(1.0)
        w.close()
    print(f"\n{name}: median ms from the save to the build event (runs/busy ms/critical path ms, profiled build)")
    print("kind       " + " ".join(f"{'-j' + str(j):>26s}" for j in js) + "  one md5 at every -j, back to the first")
    for kind, _ in kinds:
        c = []
        for j in js:
            r = res[(kind, j)]
            a = r.get("acct", {})
            c.append(f"{r['ms']:.1f} ({a.get('runs', 0):.0f}/{a.get('op', 0):.0f}/{a.get('cp', 0):.0f})".rjust(26))
        m = {x for j in js for x in res[(kind, j)]["md5"]}
        print(f"{kind:10s} " + " ".join(c) + f"  {'yes' if len(m) == 1 else 'NO ' + str(m)}, {all(res[(kind, j)]['back'] for j in js)}")
    print("first builds: " + " ".join(sorted({str(r["first"]) for r in res.values()})))
    json.dump({f"{k}/{j}": v for (k, j), v in res.items()}, open(f"{out}/{name}.json", "w"), indent=1)


if __name__ == "__main__":
    main()
