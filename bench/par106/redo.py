#!/usr/bin/env python3
"""Builds that redo most of a document built before, by how they begin.

    redo.py DEV NEW DOCDIR MAIN OUTDIR CORES JS REPS
    redo.py edit DIR MAIN KIND

DEV: dev's release binary, NEW: this tree's. For each edit (three of the
preamble, two of the text; the sites found by shape), at each -j, median s:
  watch  DEV, one session: from the save to the build event
  graph  DEV, a new process on the graph the unedited build saved
  clean  DEV, a new process with no graph
  start  NEW, a new process on the starts the unedited build wrote
  kept, unkept  NEW with PHITEX_STARTS=1, after a build of the unedited text by
         the command line whose graph was then lost, its starts there or
         turned off (on by default with more than one thread)
  bare, cleanbare  start and clean without the document's own records (the
         names it writes and reads back), as in a cache that never saw it
and for `start` how many nodes began on a start and how many of those stood.
Every PDF of one edited text must be the same. HOWS: those of the four asked.
"""
import collections, glob, hashlib, importlib.util, json, os, re, shutil, statistics, subprocess, sys, time
here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("edits", os.path.join(here, "edits.py"))
E = importlib.util.module_from_spec(spec); spec.loader.exec_module(E)
BEGIN = "\\begin{document}"


def begin(ls):
    return next(i for i, l in enumerate(ls) if l.startswith(BEGIN))


def newcommand(ls):
    """A command nothing uses, by the preamble's middle."""
    b = begin(ls)
    top = [i for i in range(1, b) if re.match(r"\\(usepackage|newcommand|def|title|setlength|RequirePackage)\b", ls[i])]
    at = next((i for i in top if i >= b // 2), top[-1] if top else b)
    ls.insert(at, r"\newcommand{\addedbyanedit}[1]{(#1)}")


def length(ls):
    ls.insert(begin(ls), r"\addtolength{\parindent}{1pt}")


def package(ls):
    ls.insert(begin(ls), r"\usepackage{varwidth}")


def move(ls):
    """The second section goes after the third."""
    for h in (r"\\section\*?[\[{]", r"\\subsection\*?[\[{]"):
        at = [i for i, l in enumerate(ls) if re.match(h, l)]
        if len(at) >= 4:
            a, b, c = at[1:4]
            ls[a:c] = ls[b:c] + ls[a:b]
            return
    raise ValueError("no sections to move")


KIND = os.environ.get("KIND", "newcommand length package paragraph move").split()
KINDS = [("newcommand", newcommand), ("length", length), ("package", package), ("paragraph", E.paragraph), ("move", move)]


def edit(src, main, kind, fn):
    """The edited file's name and its text: the main one, else the longest it fits."""
    def files():
        yield main
        got = []
        for d, _, fs in os.walk(src):
            got += [os.path.relpath(os.path.join(d, f), src) for f in fs if f.endswith(".tex")]
        yield from sorted((f for f in got if f != main), key=lambda f: -os.path.getsize(os.path.join(src, f)))
    for f in files():
        t = open(os.path.join(src, f), encoding="latin-1").read()
        ls = t.split("\n")
        try:
            if kind == "paragraph" and BEGIN not in t:
                i = next(i for i in range(len(ls) // 2, len(ls) - 1) if ls[i].strip() == "" and E.plain(ls[i + 1]))
                ls[i + 1 : i + 1] = ["A paragraph was added here with a few sentences of its own. " * 4, ""]
            else:
                fn(ls)
        except (ValueError, StopIteration, TypeError, SystemExit):
            continue
        return f, "\n".join(ls)
    raise SystemExit(f"{main}: nowhere for {kind}")


def gone(*bins):
    """The builds' own workers have ended (not another job's on the node)."""
    while any(subprocess.run(["pgrep", "-f", f"^{b} "], stdout=subprocess.DEVNULL).returncode == 0 for b in bins):
        time.sleep(0.05)


def main():
    dev, new, src, mainf, out, cores, js, reps = sys.argv[1:9]
    js, reps = [int(j) for j in js.split()], int(reps)
    os.makedirs(out, exist_ok=True)
    name = os.path.splitext(mainf)[0]
    base = os.path.dirname(src.rstrip("/"))
    wd, cc = f"{base}/rw", f"{base}/rc"
    pdf = os.path.join(wd, name + ".pdf")
    texts = {k: edit(src, mainf, k, fn) for k, fn in KINDS}
    texts = {k: x for k, x in texts.items() if k in KIND}
    for k, (f, _) in texts.items():
        print(f"{name}: {k} is of {'the main file' if f == mainf else 'an input file'}", flush=True)
    t, md, err = collections.defaultdict(list), collections.defaultdict(collections.Counter), {}
    said, passes, kept = {}, {}, {}
    hows = os.environ.get("HOWS", "watch graph clean start").split()

    def one(b, j, cache, kind, env):
        shutil.rmtree(wd, ignore_errors=True); shutil.copytree(src, wd, symlinks=True)
        # (a cache used where it is, but for the graph's, put back as it was:
        # one copied anew each time was read from the disk, 0.3 s a build)
        here = cache if cache and cache != graph else cc
        if here == cc:
            shutil.rmtree(cc, ignore_errors=True)
            if cache:
                shutil.copytree(cache, cc, symlinks=True)
        else:
            for g in glob.glob(f"{here}/docs/*/graph") + glob.glob(f"{here}/docs/*/starts"):
                os.remove(g)
            # (written back for the builds that take them alone: 10 MB written
            # as another begins is time of its)
            for g, x in kept.get(here, {}).items() if env.get("PHITEX_STARTS") == "1" else ():
                open(g, "wb").write(x)
        if kind:
            f, x = texts[kind]
            open(os.path.join(wd, f), "w", encoding="latin-1").write(x)
        if os.path.exists(pdf):
            os.remove(pdf)
        a = time.monotonic()
        # (its report to a file: the worker that saves the graph after the
        # command has returned holds a pipe open, and the save was in the time)
        with open(f"{base}/err.txt", "wb") as e:
            r = subprocess.run(["taskset", "-c", cores, b, "build", "-v", "--exact-pdf", "--no-synctex", "-j", str(j), mainf], cwd=wd,
                               env=dict(os.environ, PHITEX_CACHE_DIR=here, PHITEX_STARTS_REPORT="1", **env), stdout=subprocess.DEVNULL, stderr=e)
            d = time.monotonic() - a
        m = E.md5(pdf)
        gone(b)
        return d, r.returncode, m, open(f"{base}/err.txt", errors="replace").read()

    warm, graph, starts = {}, f"{base}/graph-{name}", f"{base}/starts-{name}"
    for w, b in (("dev", dev), ("new", new)):
        one(b, 8, None, None, {"PHITEX_STARTS": "1"})  # (its worker keeps the package loads, with a graph alone)
        warm[w] = f"{base}/warm-{w}-{name}"; shutil.rmtree(warm[w], ignore_errors=True); shutil.copytree(cc, warm[w], symlinks=True, ignore=shutil.ignore_patterns("graph*"))
        shutil.rmtree(warm[w] + "-bare", ignore_errors=True); shutil.copytree(cc, warm[w] + "-bare", symlinks=True, ignore=shutil.ignore_patterns("docs"))
        kept[warm[w]] = {g: open(g, "rb").read() for g in glob.glob(f"{warm[w]}/docs/*/starts")}
    print(f"{name}: kept:", *(f"starts {len(x) / 1e6:.1f} MB" for k in kept.values() for x in k.values()), flush=True)
    one(dev, 8, None, None, {"PHITEX_GRAPH": "sync"})
    shutil.rmtree(graph, ignore_errors=True); shutil.copytree(cc, graph, symlinks=True)
    one(new, 1, warm["new"], None, {"PHITEX_STARTS_OUT": starts})
    for l in one(new, 8, warm["new"], None, {"PHITEX_GRAPH": "sync", "PHITEX_STARTS": "1"})[3].splitlines():
        if " saved " in l:
            print(f"{name}: {l}", flush=True)
    print(f"{name}: starts {os.path.getsize(starts) / 1e6:.1f} MB", flush=True)
    for rep in range(reps):
        for j in js:
            for kind in [None] + list(texts):
                # (in turn: what a build finds, a warm core, freed pages, is
                # left by the one before it)
                ways = [x for x in (("graph", dev, graph, {"PHITEX_GRAPH": "sync"}), ("clean", dev, warm["dev"], {"PHITEX_STARTS": "0"}), ("start", new, warm["new"], {"PHITEX_STARTS_IN": starts}), ("kept", new, warm["new"], {"PHITEX_STARTS": "1"}), ("unkept", new, warm["new"], {"PHITEX_STARTS": "0"}), ("bare", new, warm["new"] + "-bare", {"PHITEX_STARTS_IN": starts}), ("cleanbare", new, warm["new"] + "-bare", {"PHITEX_STARTS": "0"})) if x[0] in hows]
                k = rep % len(ways)
                for how, b, cache, env in ways[k:] + ways[:k]:
                    d, e, m, log = one(b, j, cache, kind, env)
                    t[kind, how, j].append(d); md[kind][m] += 1
                    if e:
                        open(f"{out}/{name}-{kind}-{how}-j{j}-{len(t[kind, how, j])}.err", "w").write(log)
                        err[kind, how, j] = err.get((kind, how, j), 0) + 1
                    passes[kind, how, j] = " ".join(re.findall(r"pass \d+: ([\d.]+) s", log))
                    if how in ("start", "bare", "kept"):
                        x = re.search(r"^starts: used (\d+), confirmed (\d+), refuted (\d+); (\d+) nodes, (\d+) runs", log, re.M)
                        if x:
                            said[kind, j] = [int(y) for y in x.groups()]
    for j in js if "watch" in hows else []:
        w = E.Watch(dev, src, mainf, f"{base}/rwatch", j, cores, ["--exact-pdf"], {"PHITEX_CACHE_DIR": f"{base}/rwc-{name}-{j}"}, f"{out}/{name}-watch-j{j}.err")
        time.sleep(1.5)
        for kind, (f, x) in texts.items():
            w.path = os.path.join(w.d, f)
            was = open(w.path, encoding="latin-1").read()
            for _ in range(reps):
                d, _ = w.save(x); time.sleep(0.6)
                t[kind, "watch", j].append(d); md[kind][E.md5(w.pdf)] += 1
                w.save(was); time.sleep(0.6)
        w.close(); gone(dev)
    print(f"\n{name}: median s (n={reps}); starts: used/stood/refuted of nodes, runs")
    print(f"{'edit':11s}" + "".join(f"{h + ' -j' + str(j):>12s}" for h in hows for j in js) + "   starts at the widest -j; PDFs")
    for kind in [None] + list(texts):
        cells = "".join((f"{statistics.median(t[kind, h, j]):12.3f}" if t[kind, h, j] else f"{'':>12s}") for h in hows for j in js)
        a = said.get((kind, js[-1]), [])
        print(f"{kind or 'none':11s}{cells}   {a} {dict(md[kind])}")
    print("passes of the last builds:", *(f"{k or 'none'}/{h}/j{j} [{x}]" for (k, h, j), x in passes.items() if k is None))
    if err:
        print("FAILED", {str(k): v for k, v in err.items()})


if __name__ == "__main__":
    if sys.argv[1] == "edit":  # DIR MAIN KIND: the edit made in place
        d, m, kind = sys.argv[2:5]
        f, x = edit(d, m, kind, dict(KINDS)[kind])
        open(os.path.join(d, f), "w", encoding="latin-1").write(x)
    else:
        main()
