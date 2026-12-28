#!/bin/bash
# memconf.sh: the kernel's part of a clean build: the page faults, the peak
# memory and the system time of the preambles of DOCS (their bodies empty) and
# of the whole documents, as built and under each of CONFS (jemalloc's
# options), interleaved. REPS, JS.
set -u
S=$r/summary.txt; . bench/par106/common.sh
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" > "$S"; exit 1; }
b=$w/b/mem/phitex; mkdir -p "$w/b/mem"; cp "$w/t/release/phitex" "$b"
ALL=
for d in ${DOCS:-acm amsldoc}; do doc $d; m=$(main_of $d); cp -a "$D/$d" "$D/$d-pre"; ALL="$ALL $d-pre $d"
  python3 - "$D/$d-pre/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
done
cat > "$w/m.py" <<'PY'
import collections, os, re, resource, shutil, statistics as st, subprocess, sys, time
w, b, docs, js, reps, confs, cores = sys.argv[1], sys.argv[2], sys.argv[3].split(), sys.argv[4].split(), int(sys.argv[5]), sys.argv[6].split(), sys.argv[7]
main = lambda d: {"acm": "sample-sigconf.tex"}.get(d.removesuffix("-pre"), d.removesuffix("-pre") + ".tex")
def gone():
    while subprocess.run(["pgrep", "-x", "phitex"], stdout=subprocess.DEVNULL).returncode == 0: time.sleep(0.05)
def one(d, j, env, cc, sync=False):
    gone(); shutil.rmtree(f"{w}/wd", ignore_errors=True); shutil.copytree(f"{w}/docs/{d}", f"{w}/wd", symlinks=True)
    e = dict(os.environ, PHITEX_CACHE_DIR=cc, PHITEX_GRAPH="sync" if sync else "0", **env)
    a, t = resource.getrusage(resource.RUSAGE_CHILDREN), time.perf_counter()
    p = subprocess.run(["taskset", "-c", cores, b, "build", "--exact-pdf", "--no-synctex", "-j", j, main(d)], cwd=f"{w}/wd", env=e, capture_output=True)
    t, z = time.perf_counter() - t, resource.getrusage(resource.RUSAGE_CHILDREN)
    if p.returncode: print(d, "exit", p.returncode, p.stderr[-300:])
    return t, z.ru_utime - a.ru_utime, z.ru_stime - a.ru_stime, z.ru_minflt - a.ru_minflt, z.ru_maxrss / 1024
t = collections.defaultdict(list)
for d in docs:
    for _ in range(2):
        one(d, "8", {}, f"{w}/c-{d}", True); shutil.rmtree(f"{w}/c-{d}/docs", ignore_errors=True)
for i in range(reps):
    for d in docs:
        for j in js:
            for c in (confs if i % 2 else confs[::-1]):
                gone(); shutil.rmtree(f"{w}/cc", ignore_errors=True); shutil.copytree(f"{w}/c-{d}", f"{w}/cc", symlinks=True)
                t[d, j, c].append(one(d, j, {} if c == "-" else {"_RJEM_MALLOC_CONF": c}, f"{w}/cc"))
for (d, j, c), v in sorted(t.items()):
    m = [st.median(x) for x in zip(*v)]
    print(f"{d:14s} -j{j} {c:44s} wall {m[0]:.3f} user {m[1]:.3f} sys {m[2]:.3f} faults {m[3]:8.0f} peak {m[4]:.0f} MB")
PY
python3 -I "$w/m.py" "$w" "$b" "$ALL" "${JS:-1 8}" "${REPS:-9}" "${CONFS:-- dirty_decay_ms:-1,muzzy_decay_ms:-1 thp:always thp:always,dirty_decay_ms:-1,muzzy_decay_ms:-1 metadata_thp:always narenas:8}" "$cores" 2>&1 | tee -a "$S"
exit 0
