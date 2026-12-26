#!/usr/bin/env python3
"""shape.py J8.gz...: the shape of a clean build's run log (split.sh): its
stretches between the guide's begin and end and the quiet points, the runs on
starts and whether they stood, how many run at once, and what runs alone."""
import collections, gzip, os, re, sys
src = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'split.py')).read().replace('\nmain()\n', '\n'); exec(src)

def shape(path):
    L = Log(path); st = {}; idx = collections.Counter(); g = None
    for l in gzip.open(path, 'rt', errors='replace'):
        if l.startswith('runr:'):
            p = l.split(); n = int(p[2]); k = idx[n]; idx[n] += 1
            st[(n, k)] = p[-2] == 'start' and p[-1] == '1'
        elif l.startswith('guided:'):
            m = re.search(r', ([\d.]+) ms from ([\d.]+)', l); g = (float(m[2]), float(m[2]) + float(m[1])); print('  ' + l.strip())
        elif l.startswith(('starts:', 'guide:')): print('  ' + l.strip()[:300])
    # (a node's runs in the log's order are in time's)
    for n, rs in L.runs.items():
        for k, r in enumerate(rs): r['st'] = st.get((n, k), False)
    cuts = [0.0] + ([*g] if g and g[1] > g[0] else []) + L.quiet[:]; cuts = sorted(c for c in cuts if c < L.end) + [L.end]
    R = L.order; ev = sorted([(r['a'], 1, i) for i, r in enumerate(R)] + [(r['b'], -1, i) for i, r in enumerate(R)])
    at = collections.defaultdict(lambda: collections.Counter()); alone = collections.defaultdict(collections.Counter); live = set(); t = 0.0
    def add(a, b):
        for x, y in zip(cuts, cuts[1:]):
            d = min(b, y) - max(a, x)
            if d > 0:
                at[x][min(len(live), 8)] += d
                if len(live) == 1:
                    r = R[next(iter(live))]; alone[x][(r['op'], r['n'], r['c'])] += d
                elif not live: alone[x][('nothing', 0, '')] += d
    for x, d, i in ev:
        add(t, x); t = x
        live.add(i) if d > 0 else live.discard(i)
    names = {}
    if g: names = {g[0]: 'guide begins', g[1]: 'guide ends'}
    print('  %-22s %6s %6s | %7s %7s %7s | %7s %7s %7s | workers at once: 0 1 2 3-4 5-7 8, ms' % ('from', 'at', 'for', 'busy', 'stands', 'thrown', 'st.right', 'st.wrong', 'no st.'))
    for x, y in zip(cuts, cuts[1:]):
        if y - x < 5: continue
        q = [r for r in R if x <= r['a'] < y]; s = lambda f: sum(r['ms'] for r in q if f(r)); c = at[x]
        print('  %-22s %6.0f %6.0f | %7.0f %7.0f %7.0f | %7.0f %7.0f %7.0f | %5.0f %5.0f %5.0f %5.0f %5.0f %5.0f' % (names.get(x, 'start' if x == 0 else 'quiet'), x, y - x, s(lambda r: 1), s(lambda r: r['c'] == 'standing'), s(lambda r: r['c'] == 'thrown'), s(lambda r: r['st'] and r['c'] == 'standing'), s(lambda r: r['st'] and r['c'] != 'standing'), s(lambda r: not r['st']), c[0], c[1], c[2], c[3] + c[4], c[5] + c[6] + c[7], c[8]))
        print('      alone: ' + ', '.join('%s %d %s %.0f' % (*k, v) for k, v in alone[x].most_common(7) if v > 4))
    # (the nodes whose start was wrong, by what refuted them)
    c = collections.Counter(); k = collections.Counter()
    for r in R:
        if r['st'] and r['c'] == 'thrown':
            f = re.sub(r'\d+', 'N', r['by'][0]) if r['by'] else '(%s)' % r['fate']
            c[(r['op'], f)] += r['ms']; k[(r['op'], f)] += 1
    print('  runs on starts thrown away, by the field that moved:'); print('   ', '; '.join('%s %s %.0f ms (%d)' % (a[0], a[1][:40], m, k[a]) for a, m in c.most_common(16)))
    # (after the guide began: the thrown without a start)
    c = collections.Counter(); k = collections.Counter()
    for r in R:
        if not r['st'] and r['c'] == 'thrown' and g and r['a'] > g[0]:
            f = re.sub(r'\d+', 'N', r['by'][0]) if r['by'] else '(%s)' % r['fate']
            c[(r['op'], f)] += r['ms']; k[(r['op'], f)] += 1
    print('  runs without one, after it began, thrown away:'); print('   ', '; '.join('%s %s %.0f ms (%d)' % (a[0], a[1][:40], m, k[a]) for a, m in c.most_common(16)))

for p in sys.argv[1:]:
    print('== ' + os.path.basename(p)); shape(p)
