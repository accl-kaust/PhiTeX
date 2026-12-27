#!/usr/bin/env python3
"""layout.py DOCDIR MAIN CORES REPS: layout.sh's builds and what they say."""
import collections, hashlib, os, shutil, statistics as st, subprocess, sys, time
src, mainf, cores, reps = sys.argv[1:5]
w, seeds = os.environ["w"], os.environ["SEEDS"].split()
base = f"{w}/layout"; shutil.rmtree(base, ignore_errors=True); os.makedirs(base)
bins = [(v, s) for s in seeds for v in "ab"]
user, wall, pdf = collections.defaultdict(list), collections.defaultdict(list), collections.Counter()


def one(v, s):
    wd, cc = f"{base}/wd", f"{base}/cc-{v}"
    shutil.rmtree(wd, ignore_errors=True); shutil.copytree(src, wd, symlinks=True)
    shutil.rmtree(f"{cc}/docs", ignore_errors=True)
    x = time.monotonic()
    p = subprocess.Popen(["taskset", "-c", cores, f"{w}/b/l{v}-{s}/phitex", "build", "--exact-pdf", "--no-synctex", "-j", "1", mainf], cwd=wd,
                         env=dict(os.environ, PHITEX_CACHE_DIR=cc, PHITEX_STARTS="0", PHITEX_GRAPH="0"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, code, ru = os.wait4(p.pid, 0)
    assert code == 0, (v, s, code)
    pdf[hashlib.md5(open(f"{wd}/{mainf[:-4]}.pdf", "rb").read()).hexdigest()[:10]] += 1
    return time.monotonic() - x, ru.ru_utime + ru.ru_stime


for v in "ab":
    one(v, seeds[0]); one(v, seeds[0])
for i in range(int(reps)):
    k = i * 5 % len(bins)
    for x in bins[k:] + bins[:k]:
        a, b = one(*x)
        wall[x].append(a); user[x].append(b)
print(f"{mainf}: medians of {reps}, s, one for each order of the functions; PDFs {dict(pdf)}")
for what, t in (("cpu", user), ("wall", wall)):
    m = {v: [st.median(t[v, s]) for s in seeds] for v in "ab"}
    for v in "ab":
        print(f"  {what:4s} {v}: " + " ".join(f"{x:.3f}" for x in m[v]) + f"  mean {st.mean(m[v]):.4f} sd {st.stdev(m[v]):.4f}")
    d = st.mean(m["b"]) - st.mean(m["a"])
    se = ((st.variance(m["a"]) + st.variance(m["b"])) / len(seeds)) ** 0.5
    print(f"  {what:4s} b - a: {d * 1e3:+.1f} ms ({100 * d / st.mean(m['a']):+.2f}%), standard error {se * 1e3:.1f} ms")
