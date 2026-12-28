#!/bin/bash
# pairsrep.sh: pairs.sh's count of CLASSES in LAYOUT, REPS times, observe
# builds of REVS: how often a load's record is told to leave what its run does
# not (DIFFERS), and of each such load the last decision its runs made: `holds`
# (the record stood for the run that stands: the record is wrong) or `none`
# (the run compared is a later one, on another state). The line that tells a
# record that holds in a checked build is put in where a revision has none.
set -u
S=$r/summary.txt; export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC LC_ALL=C.UTF-8
for v in $REVS; do
  git clone -q --shared . "$w/t-$v" && git -C "$w/t-$v" checkout -q $v || exit 1
  python3 - "$w/t-$v/crates/engines/tex/src/pkgmemo.rs" <<'PY' || exit 1
import sys
p=sys.argv[1]; s=open(p).read(); a="        Applied::Check(ref m) => {\n"
if "holds, run to be checked" not in s:
    assert s.count(a)==1
    open(p,"w").write(s.replace(a,a+'            eprintln!("pkgmemo: load {n} {key}: holds, run to be checked");\n'))
PY
done
for v in $REVS; do (cd "$w/t-$v" && CARGO_TARGET_DIR=$w/o-$v cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/b-$v.txt" 2>&1 && mkdir -p "$w/pb/$v" && cp "$w/o-$v/release/phitex" "$w/pb/$v/phitex") || { echo "build $v failed" >> "$S"; tail "$r/b-$v.txt" >> "$S"; exit 1; }; done
for i in $(seq ${REPS:-20}); do for v in $REVS; do
  python3 bench/par106/pairs.py count "$w/pb/$v/phitex" "$r/log/$v-$i" > "$w/o.txt" 2>> "$r/err.txt" || { echo "$v $i: no count" >> "$S"; continue; }
  python3 - "$v" "$i" "$r/log/$v-$i" "$w/o.txt" >> "$S" <<'PY'
import glob, re, sys
v, i, d, o = sys.argv[1:]
pdf = [l for l in open(o) if re.match(r"\S+ +loads", l)]
print(v, i, "checked same", sum(int(re.search(r"checked same (\d+)", l)[1]) for l in pdf), "PDFs wrong", sum("WRONG" in l and "DIFFERS" not in l for l in pdf), end="")
for f in sorted(glob.glob(d + "/*-check.err")):
    e = open(f, errors="replace").read()
    for n, what in re.findall(r"^memo-check: load (\d+) DIFFERS: (.{0,60})", e, re.M):
        ds = [("holds" if "holds, run to be checked" in l else "none") for l in re.findall(rf"^pkgmemo: load {n} .*$", e, re.M)]
        print(f"; {f.split('/')[-1][:-10]} load {n} DIFFERS {what!r}, decisions {' '.join(ds)} -> last {ds[-1] if ds else '?'}", end="")
print()
PY
  grep -q DIFFERS "$w/o.txt" || rm -rf "$r/log/$v-$i"
done; done
for v in $REVS; do echo "$v: $(grep -c "^$v .*DIFFERS" "$S") of $(grep -c "^$v [0-9]* checked" "$S") rounds with one; last decision holds $(grep "^$v " "$S" | grep -o "last holds" | wc -l), none $(grep "^$v " "$S" | grep -o "last none" | wc -l)"; done >> "$S"
exit 0
