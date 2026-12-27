"""editcg.py BIN SRC MAIN OUT KINDS: one -j1 watch session under callgrind,
counting from each edit's save to its build event only (a dump each:
OUT/KIND.txt inclusive, OUT/KIND.self.txt own instructions)."""
import glob, importlib.util, json, os, shutil, subprocess, sys, time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("edits", os.path.join(here, "edits.py"))
E = importlib.util.module_from_spec(spec)
spec.loader.exec_module(E)
binary, src, main, out, kinds = sys.argv[1:6]
fns = dict(E.KINDS)
d = src.rstrip("/") + "-cg"
os.makedirs(out, exist_ok=True)
shutil.rmtree(d, ignore_errors=True)
shutil.copytree(src, d, symlinks=True)
cg = os.path.join(d, "cg.out")
p = subprocess.Popen(["valgrind", "--tool=callgrind", "--instr-atstart=no", f"--callgrind-out-file={cg}", binary, "watch", "--no-view", "--json", "--exact-pdf", "-j", "1", main],
                     cwd=d, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(f"{out}/err.txt", "w"), env=dict(os.environ, PHITEX_CACHE_DIR=d + "-cc"))


def build():
    for l in p.stdout:
        try:
            x = json.loads(l)
        except ValueError:
            continue
        if x.get("event") == "build":
            return
    raise SystemExit("ended")


def save(t):
    path = os.path.join(d, main)
    open(path + ".tmp", "w", encoding="latin-1").write(t)
    os.replace(path + ".tmp", path)
    build()


build()
time.sleep(5)
text = open(os.path.join(d, main), encoding="latin-1").read()
ctl = lambda *a: subprocess.run(["callgrind_control", *a, str(p.pid)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
for k in kinds.split():
    ctl("-i", "on")
    save(E.edited(text, fns[k]))
    ctl("-i", "off")
    before = set(glob.glob(cg + "*"))
    ctl("-d", k)
    time.sleep(1)
    new = sorted(set(glob.glob(cg + "*")) - before) or sorted(glob.glob(cg + "*"))
    for o, n in (("--inclusive=yes", ""), ("--inclusive=no", ".self")):
        with open(f"{out}/{k}{n}.txt", "w") as f:
            subprocess.run(["callgrind_annotate", o, "--tree=none", "--threshold=97", new[-1]], stdout=f)
    with open(f"{out}/{k}.tree.txt", "w") as f:
        subprocess.run(["sh", "-c", 'gzip -c "$1" > "$2"', "-", new[-1], f"{out}/{kind}.cg.gz"])
        subprocess.run(["callgrind_annotate", "--inclusive=yes", "--tree=caller", "--threshold=60", new[-1]], stdout=f)
    print(k, new[-1], flush=True)
    save(text)
    time.sleep(3)
p.kill()
