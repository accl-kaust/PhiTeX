#!/usr/bin/env python3
"""tail_eval.py LOG.gz OUT.gz: the log of the last evaluation alone (a perfect build's, bench/par106/perfect.sh):
an evaluation's lines are flushed as it ends, so it is the lines from the first of its epoch on.
Then its shape: how many workers run at each moment, the longest runs, what held nodes back."""
import gzip, sys, collections
MS = 1e6
lines = gzip.open(sys.argv[1], 'rt', errors='replace').read().split('\n')
cut = max((i for i, l in enumerate(lines) if l.startswith('perfect begins')), default=None)
if cut is None:
    ep = max(int(l.split('\t')[13]) for l in lines if l.startswith('imr\t'))
    cut = next(i for i, l in enumerate(lines) if l.startswith('imr\t') and int(l.split('\t')[13]) == ep)
lines = lines[cut:]
with gzip.open(sys.argv[2], 'wt', compresslevel=1) as o:
    o.write('\n'.join(lines))
runs = []
for l in lines:
    if l.startswith('imr\t'):
        p = l.split('\t')
        runs.append(dict(n=int(p[1]), op=p[2], pos=int(p[3]), a=int(p[4]), b=int(p[5]), cpu=int(p[6]), w=int(p[7]), how=p[8], cause=p[9]))
t0 = min(r['a'] for r in runs); t1 = max(r['b'] for r in runs)
print(f"runs {len(runs)}, {len({r['n'] for r in runs})} nodes, span {(t1 - t0) / MS:.0f} ms, run wall {sum(r['b'] - r['a'] for r in runs) / MS:.0f} ms, cpu {sum(r['cpu'] for r in runs) / MS:.0f} ms")
ev = sorted([(r['a'], 1) for r in runs] + [(r['b'], -1) for r in runs]); k = 0; last = t0; at = collections.Counter()
for t, d in ev:
    at[k] += t - last; last = t; k += d
print("ms with k runs at once:", {k: round(v / MS, 1) for k, v in sorted(at.items())})
B = max(1, (t1 - t0) // 40)
bk = [0] * 41; ops = [collections.Counter() for _ in range(41)]
for r in runs:
    a = r['a']
    while a < r['b']:
        i = (a - t0) // B; e = min(r['b'], t0 + (i + 1) * B); bk[i] += e - a; ops[i][r['op']] += e - a; a = e
for i in range(40):
    print(f"{i * B / MS:7.0f} ms  busy {bk[i] / B:4.1f}  " + ' '.join(f"{o} {v / B:.1f}" for o, v in ops[i].most_common(4)))
print("longest runs:")
for r in sorted(runs, key=lambda r: r['a'] - r['b'])[:25]:
    print(f"  {r['op']:8} node {r['n']} at {r['pos']}: {(r['a'] - t0) / MS:.1f} .. {(r['b'] - t0) / MS:.1f} = {(r['b'] - r['a']) / MS:.1f} ms cpu {r['cpu'] / MS:.1f} w{r['w']} {r['how']} {r['cause']}")
hows = collections.Counter((r['op'], r['how']) for r in runs); print("ends:", hows.most_common(20))
print("parks:", collections.Counter(l.split('\t')[3] if l.count('\t') > 3 else l for l in lines if l.startswith('imp\t')).most_common(8))
fh = collections.Counter(l.split(' field ')[1].split(' at ')[0] for l in lines if l.startswith('frontier: read held')); print("held at the frontier, by field:", fh.most_common(15))
