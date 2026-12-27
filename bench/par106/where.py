#!/usr/bin/env python3
"""where.py BIN_A BIN_B DOCDIR MAIN CORES REPS: a clean -j1 build of each in
turn, starts off, the graph kept and not: the wall time, the user's and the
system's, page faults, and where the laps of PHITEX_TEX_TIME differ most."""
import collections, os, re, shutil, statistics as st, subprocess, sys, tempfile, time
a, b, src, mainf, cores, reps = sys.argv[1:7]
base = os.path.join(os.environ["w"], "where"); shutil.rmtree(base, ignore_errors=True); os.makedirs(base)
bins = {"a": a, "b": b}
t = collections.defaultdict(list)


def one(v, env, keep=None):
    wd, cc = f"{base}/wd", f"{base}/cc-{v}"
    shutil.rmtree(wd, ignore_errors=True); shutil.copytree(src, wd, symlinks=True)
    shutil.rmtree(f"{cc}/docs", ignore_errors=True)
    with open(f"{base}/err", "wb") as e:
        x = time.monotonic()
        p = subprocess.Popen(["taskset", "-c", cores, bins[v], "build", "--exact-pdf", "--no-synctex", "-j", "1", mainf], cwd=wd, env=dict(os.environ, PHITEX_CACHE_DIR=cc, PHITEX_STARTS="0", **env), stdout=subprocess.DEVNULL, stderr=e)
        _, code, ru = os.wait4(p.pid, 0)
        d = time.monotonic() - x
    while subprocess.run(["pgrep", "-f", "^" + re.escape(bins[v])], stdout=subprocess.DEVNULL).returncode == 0:
        time.sleep(0.05)
    assert code == 0, code
    return d, ru, open(f"{base}/err", errors="replace").read()


for v in bins:
    one(v, {}); one(v, {})
for i in range(int(reps)):
    for how, env in (("graph", {}), ("none", {"PHITEX_GRAPH": "0"}), ("laps", {"PHITEX_TEX_TIME": "1"})):
        for v in ("ab" if i % 2 else "ba"):
            d, ru, log = one(v, env)
            for k, x in (("wall", d), ("user", ru.ru_utime), ("sys", ru.ru_stime), ("minflt/1000", ru.ru_minflt / 1000), ("maxrss MB", ru.ru_maxrss / 1024)):
                t[how, k, v].append(x)
            if how == "laps":
                if i == 0:
                    open(f"{os.environ['r']}/laps-{v}-{mainf}.txt", "w").write(log)
                for l in log.splitlines():
                    m = re.match(r"^(.*?)\s*[:=]?\s+([\d.]+) ms", l)
                    if m:
                        t["lap", re.sub(r"\d+", "#", m[1])[:70], v].append(float(m[2]))
print(f"{mainf}: medians, a then b (n={reps})")
for how, k in sorted({x[:2] for x in t if x[0] != "lap"}):
    x, y = st.median(t[how, k, "a"]), st.median(t[how, k, "b"])
    print(f"  {how:6s} {k:12s} {x:10.3f} {y:10.3f} {y - x:+8.3f}")
d = sorted(((st.median(t["lap", k, "b"]) - st.median(t["lap", k, "a"]), k) for k in {x[1] for x in t if x[0] == "lap"} if t["lap", k, "a"] and t["lap", k, "b"]), key=lambda x: -abs(x[0]))
for x, k in d[:25]:
    print(f"  lap {x:+8.2f} ms  {st.median(t['lap', k, 'a']):9.2f}  {k}")
