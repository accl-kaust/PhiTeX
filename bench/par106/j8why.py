"""j8why.py REL PROF SRC MAIN OUT CORES KINDS REPS CFGS: watch sessions of one
document side by side, an edit made and taken back in each in turn, REPS
times (the first WARM left out). CFGS: NAME:J:CPUS[:A=1+B=2] by spaces, CPUS `all`
(CORES), `l3` (the most of them that share one last-level cache, at most 8)
or `one` (a single core: many threads, one core's caches and clock). The medians of the release binary's; and of the profile's, by its run
log (PHITEX_INTERMED_LOG), where an edit's time goes: its runs, their time,
CPU time, waits for locks, the time no run was at work, and h0-h3, the
thread's user ms, system ms, page faults and context switches where the
node refuses hardware counters, else cycles, instructions, cache references
and misses (`obs::hw`)."""
import collections, gzip, importlib.util, json, os, statistics as st, sys, time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("edits", os.path.join(here, "edits.py"))
E = importlib.util.module_from_spec(spec)
spec.loader.exec_module(E)
rel, prof, src, main_, out, cores, kinds, reps, cfgs = sys.argv[1:10]
reps, warm = int(reps), int(os.environ.get("WARM", 3))
fns = dict(E.KINDS)
kinds = kinds.split()
name = os.path.splitext(main_)[0]
base = os.path.dirname(src.rstrip("/"))


def l3():
    by = collections.defaultdict(list)
    for c in map(int, cores.split(",")):
        try:
            by[open(f"/sys/devices/system/cpu/cpu{c}/cache/index3/shared_cpu_list").read().strip()].append(c)
        except OSError:
            by["?"].append(c)
    print("cores by last-level cache:", dict(by), flush=True)
    return ",".join(map(str, max(by.values(), key=len)[:8]))


near = l3()
ss = []
for c in cfgs.split():
    f = c.split(":")
    env = dict(x.split("=", 1) for x in f[3].split("+")) if len(f) > 3 else {}
    for b, bin_ in (("rel", rel), ("po", prof)):
        if bin_ == "-":
            continue
        e = dict(env, PHITEX_CACHE_DIR=f"{base}/jw-c-{f[0]}-{b}")
        if b == "po":
            e.update(PHITEX_RUN_LOG="1", PHITEX_INTERMED_LOG="1")
        w = E.Watch(bin_, src, main_, f"{base}/jw-{f[0]}-{b}-{name}", int(f[1]), {"l3": near, "one": near.split(",")[0]}.get(f[2], cores), ["--exact-pdf"], e, f"{out}/{name}-{f[0]}-{b}.err")
        ss.append((f[0], b, w))
time.sleep(2)


def runs(text):
    rs = []
    for l in text.split("\n"):
        if not l.startswith("imr\t"):
            continue
        x = l.split("\t")
        hw = next((list(map(int, y[3:].split())) for y in x if y.startswith("hw ")), [0] * 6)
        rs.append(dict(node=x[1], op=x[2], t0=int(x[4]), t1=int(x[5]), cpu=int(x[6]), w=int(x[7]), how=x[8], cause=x[9], cyc=hw[0], ins=hw[1], ref=hw[2], miss=hw[3], lock=hw[4], on=hw[5], ck=next((list(map(int, y[3:].split())) for y in x if y.startswith("ck ")), [0, 0])))
    return rs


def sums(rs):
    if not rs:
        return {}
    rs.sort(key=lambda r: r["t0"])
    end, gap, moved, last = rs[0]["t0"], 0, 0, None
    for r in rs:
        gap += max(0, r["t0"] - end)
        if last is not None and r["on"] != last:
            moved += 1
        last = r["on"]
        end = max(end, r["t1"])
    f = lambda k: sum(r[k] for r in rs) / 1e6
    return dict(wall=(end - rs[0]["t0"]) / 1e6, runs=len(rs), busy=sum(r["t1"] - r["t0"] for r in rs) / 1e6, cpu=f("cpu"), gap=gap / 1e6, lock=f("lock"), h0=f("cyc") * 1e3, h1=f("ins") * 1e3, h2=f("ref") * 1e6, h3=f("miss") * 1e6, clock_us=st.median(c for r in rs for c in r["ck"]) / 1e3, workers=len({r["w"] for r in rs}), cpus=len({r["on"] for r in rs}), moved=moved)


res = collections.defaultdict(list)
acc = collections.defaultdict(list)
one = {}
for kind in kinds:
    for k in range(reps + warm):
        for c, b, w in ss:
            n0 = os.path.getsize(w.err)
            t, _ = w.save(E.edited(w.text, fns[kind]))
            time.sleep(0.25)
            if k >= warm:
                res[kind, c, b].append(t * 1e3)
                if b == "po":
                    with open(w.err, errors="replace") as f:
                        f.seek(n0)
                        rs = runs(f.read())
                    acc[kind, c].append(sums(rs))
                    one.setdefault(f"{kind} {c}", []).append(rs)
            w.save(w.text)
            time.sleep(0.25)
    print(f"\n{name} {kind}")
    for c in dict.fromkeys(c for c, _, _ in ss):
        r = res.get((kind, c, "rel"))
        a = [x for x in acc.get((kind, c), []) if x]
        m = {q: st.median(x[q] for x in a) for q in a[0]} if a else {}
        q = st.quantiles(r, n=4) if r and len(r) > 2 else [0, 0, 0]
        print(f"  {c:10s} release {st.median(r) if r else 0:7.1f} ms ({q[0]:.1f}-{q[2]:.1f}) | " + " ".join(f"{x} {y:.5g}" for x, y in m.items()), flush=True)
json.dump(one, gzip.open(f"{out}/{name}-runs.json.gz", "wt"))
for _, _, w in ss:
    w.close()
