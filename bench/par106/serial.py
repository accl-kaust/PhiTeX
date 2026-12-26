"""serial.py DIR: serial.sh's logs, DOC-jJ-I: a build's wall as a table, ms
(the median of the repetitions, of each row): its phases with no node at work,
and the evaluation's time by how many run at once."""
import collections, glob, os, re, statistics, sys

def cover(runs, a, b):
    """ms of [a, b] with 0, 1 and more runs at work; the gaps; the time alone by op"""
    ev = []
    for op, s, e in runs:
        s, e = max(s, a), min(e, b)
        if e > s: ev += [(s, 1, op), (e, -1, op)]
    ev.sort(key=lambda x: (x[0], x[1]))
    n, at, out, gaps, alone, live = 0, a, collections.Counter(), [], collections.Counter(), collections.Counter()
    for t, d, op in ev + [(b, 0, None)]:
        k = min(n, 2); out[k] += t - at
        if n == 0 and t > at: gaps.append((t - at, at))
        if n == 1: alone[next(o for o, c in live.items() if c)] += t - at
        at = t; n += d
        if op: live[op] += d
    return out, gaps, alone

rows = collections.defaultdict(lambda: collections.defaultdict(list)); big = {}
for f in sorted(glob.glob(sys.argv[1] + '/*')):
    d, j, _ = os.path.basename(f).rsplit('-', 2)
    runs, laps, notes, outer, epoch = [], [], [], None, None
    for l in open(f, errors='replace'):
        if l.startswith('runtime: '):
            _, op, node, a, b = l.split(); runs.append((op, float(a), float(b)))
        elif l.startswith('lap: '):
            _, a, b, name = l.split(' ', 3); laps.append((float(a), float(b), name.strip()))
        elif l.startswith('outer: '): outer = [float(x) for x in l.split()[1:]]
        elif l.lstrip().startswith('. '):
            m = re.match(r'\s*\. (.*) ([\d.]+) ms$', l)
            if m and 'load' in m[1]: notes.append((m[1], float(m[2])))
        elif 'clock: from' in l: epoch = float(re.search(r'from ([\d.]+)', l)[1])
    if f.endswith('-1'): print(d, j, 'notes', sorted(notes, key=lambda x: -x[1])[:8])
    if not laps or epoch is None: print('no timeline in', f); continue
    R = {}; wall = (outer[1] - outer[0]) * 1e3; R['0 WALL'] = wall
    R['1 process: start to main'] = (epoch - outer[0]) * 1e3
    end = (outer[1] - epoch) * 1e3
    told = [b for a, b, n in laps if n == 'cli: the exit status told']
    last = told[0] if told else laps[-1][1]
    for k, (a, b, n) in enumerate(laps):
        if a >= last: break
        if n == 'engine: the accounting printed (PHITEX_TEX_TIME only)': R['9 (the measure itself)'] = R.get('9 (the measure itself)', 0) + b - a; continue
        own = [r for r in runs if r[0][0] != '~']
        c, gaps, alone = cover(own, a, b)
        if c[1] + c[2] == 0: R['3 ' + n] = R.get('3 ' + n, 0) + b - a; continue
        R['5 eval: none at work'] = R.get('5 eval: none at work', 0) + c[0]
        R['5 eval: one'] = R.get('5 eval: one', 0) + c[1]
        R['5 eval: two and more'] = R.get('5 eval: two and more', 0) + c[2]
        first = min(s for _, s, _ in own if s >= a); lastr = max(e for _, _, e in own if e <= b + 1)
        R['6 of none: before the first run'] = first - a; R['6 of none: after the last'] = max(0, b - lastr)
        # (of the time with no node at work: the engine's own work alone, by
        # kind, and nobody at work at all)
        both = [(o if o[0] == '~' else 'run', s, e) for o, s, e in runs]
        cb, gaps, al = cover(both, a, b); R['6 of none: nobody at work'] = cb[0]
        ev = sorted([(s, 1, o) for o, s, e in both] + [(e, -1, o) for o, s, e in both]); n = collections.Counter(); at = 0; en = collections.Counter()
        for t, x, o in ev:
            if not n['run']:
                k = '+'.join(sorted(q for q, m in n.items() if m > 0)); en[k] += t - at if k else 0
            n[o] += x; at = t
        for k, x in en.items(): R['6 of none: ' + k] = x
        for op, x in alone.items(): R['7 alone: ' + op] = R.get('7 alone: ' + op, 0) + x
        big[d, j] = [(round(x, 1), round(t - a, 1), [o for o, s, e in runs if abs(e - t) < .05][:1], [o for o, s, e in runs if abs(s - t - x) < .05][:1]) for x, t in sorted(gaps, reverse=True)[:8]]
    R['8 process: told to ended'] = end - last
    R['2 OUTSIDE RUNS'] = wall - sum(R.get('5 eval: ' + k, 0) for k in ('one', 'two and more')) - R.get('9 (the measure itself)', 0)
    for k, x in R.items(): rows[d][j, k].append(x)
for d, t in rows.items():
    js = sorted({j for j, _ in t}, key=lambda x: int(x[1:])); ks = {k for _, k in t}
    med = lambda j, k: statistics.median(t[j, k]) if (j, k) in t else 0
    print(f'\n== {d}, ms: ' + ' '.join(f'{j:>8}' for j in js))
    small = [0] * len(js)
    for k in sorted(ks, key=lambda k: (k[0], -max(med(j, k) for j in js))):
        v = [med(j, k) for j in js]
        if max(map(abs, v)) < 1: small = [x + y for x, y in zip(small, v)]; continue
        print(' '.join(f'{x:8.1f}' for x in v), '', k[2:])
    print(' '.join(f'{x:8.1f}' for x in small), ' (rows under 1 ms)')
    for j in js: print(f'   {j} longest gaps (ms, at, after, before):', big.get((d, j)))
