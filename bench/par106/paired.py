#!/usr/bin/env python3
"""pre.sh's builds, each round's against the base's of the same round.

    paired.py SUMMARY

For each document and -j: the medians, then the median of the rounds' ratios
to the base with its 95 % interval (a bootstrap of the rounds), of the new
build and of the base again (A/A), with the loads' records and without; the
documents' md5s, one for every arm.
"""
import collections
import random
import re
import statistics as st
import sys

t, md5 = collections.defaultdict(list), collections.defaultdict(set)
for l in open(sys.argv[1]):
    m = re.match(r"(base2?|bnorec2?|norec|new) (\S+) j(\d+) ([\d.]+) exit (\S+) md5 (\S*)", l)
    if m:
        t[m[2], int(m[3]), m[1]].append(float(m[4]))
        md5[m[2]].add((m[5], m[6]))
random.seed(1)


def ratio(a, b):
    r = [x / y for x, y in zip(a, b)]
    bs = sorted(st.median(random.choices(r, k=len(r))) for _ in range(2000))
    return f"{st.median(r):.3f} ({bs[49]:.3f}-{bs[1949]:.3f})"


for what, base, again, new in (("with the loads' records", "base", "base2", "new"), ("with none", "bnorec", "bnorec2", "norec")):
    print(f"== {what}: base -> new, s, medians; new/base, base/base, of the rounds' ratios")
    for d, j in sorted({k[:2] for k in t}):
        a, b, c = (t[d, j, x] for x in (base, again, new))
        print(f"{d:14s} j{j:<3d} {st.median(a):7.3f} -> {st.median(c):7.3f}   {ratio(c, a)}   A/A {ratio(b, a)}   n {len(a)}")
for d, x in sorted(md5.items()):
    print(d, "md5 and exit", "the same in every build" if len(x) == 1 else f"DIFFER {x}", *sorted(x))
