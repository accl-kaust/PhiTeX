#!/usr/bin/env python3
"""layout.py DOCDIR MAIN CORES REPS: layout.sh's builds and what they say."""
import collections, hashlib, os, shutil, statistics as st, subprocess, sys, time
src, mainf, cores, reps = sys.argv[1:5]
w, seeds, revs = os.environ["w"], os.environ["SEEDS"].split(), os.environ["REVS"].split()
base = f"{w}/layout"; shutil.rmtree(base, ignore_errors=True); os.makedirs(base)
bins = [(v, s) for s in seeds for v in revs]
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


for v in revs:
    one(v, seeds[0]); one(v, seeds[0])
for i in range(int(reps)):
    k = i * 7 % len(bins)
    for x in bins[k:] + bins[:k]:
        a, b = one(*x)
        wall[x].append(a); user[x].append(b)
print(f"{mainf}: medians of {reps}, s, one for each order of the functions; PDFs {dict(pdf)}")
for what, t in (("cpu", user), ("wall", wall)):
    m = {v: [st.median(t[v, s]) for s in seeds] for v in revs}
    a = m[revs[0]]
    for v in revs:
        d, se = st.mean(m[v]) - st.mean(a), ((st.variance(a) + st.variance(m[v])) / len(seeds)) ** 0.5
        print(f"  {what:4s} {v:10s} " + " ".join(f"{x:.3f}" for x in m[v]) + f"  mean {st.mean(m[v]):.4f}  {d * 1e3:+6.1f} ms ({100 * d / st.mean(a):+.2f}%), standard error {se * 1e3:.1f} ms")
