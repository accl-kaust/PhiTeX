#!/bin/bash
# optprof.sh DOC...: one kind of edit (KIND, default option) profiled, the
# base (BASE_REV) against this tree at each -j of JS, REPS times each way:
# $r/log/DOC-V-jJ.log holds what each printed.
set -u
S=$r/summary.txt; KIND=${KIND:-option} JS=${JS:-1} REPS=${REPS:-4}
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-d54b1d608} || exit 1
mkdir -p "$w/b/base" "$w/b/new" "$r/log"
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli --features phitex-tex/profile > "$r/build-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/b/$2/phitex") || { echo "build $2 failed" >> "$S"; tail -20 "$r/build-$2.txt" >> "$S"; }; }
b . new & b "$w/baset" base & wait
. bench/par106/common.sh
for d in "$@"; do
  doc $d
  for j in $JS; do for v in base new; do
    python3 -I - "$w/b/$v/phitex" "$D/$d" "$(main_of $d)" "$w/o/$v-$j" "$r/log/$d-$v-j$j" "$cores" "$j" "$KIND" "$REPS" >> "$S" 2>&1 <<'PY'
import os, sys, time
sys.path.insert(0, "bench/par106")
import edits
b, src, main, w, out, cores, j, kind, reps = sys.argv[1:]
os.makedirs(w, exist_ok=True)
fn = dict(edits.KINDS)[kind]
env = {"PHITEX_CACHE_DIR": w + "/cache", "PHITEX_TEX_TIME": "1", "PHITEX_ROUND_ACCT": "1"}
for ses in (1, 2):
    x = edits.Watch(b, src, main, w + "/d", j, cores, ["--exact-pdf"], env, f"{out}-s{ses}.err")
    time.sleep(1.5)
    t2, ts, bk = edits.edited(x.text, fn), [], []
    for k in range(int(reps)):
        for l, t in ((ts, t2), (bk, x.text)):
            n0 = os.path.getsize(x.err)
            l.append(x.save(t)[0] * 1e3)
            time.sleep(0.4)
            f = open(x.err, errors="replace"); f.seek(n0)
            open(f"{out}-s{ses}-{'there' if l is ts else 'back'}{k}.log", "w").write(f.read())
    x.close()
    print(os.path.basename(out), "session", ses, "there", [round(t) for t in ts], "back", [round(t) for t in bk], flush=True)
PY
  done; done
done
exit 0
