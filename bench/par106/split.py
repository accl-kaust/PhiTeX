#!/usr/bin/env python3
"""split.py J1.gz J8.gz: where a build's busy time goes at -j8 against -j1, from
their run logs (PHITEX_RUN_LOG): each node's standing run, the runs thrown
away, and how much slower a standing run is at -j8 than the same node's at -j1.

Standing: a node's last run that made something, with the runs it went on from,
where the node is on the line at the end. Checks: runs that found their reads
as they were. All other runs are thrown away. Times are wall ms unless "cpu"."""
import collections, gzip, re, sys

RUN = re.compile(r'run: node (\d+) \((\w+)\) at (\d+): (.*?); goes on (\w+), woken by (.*?), parked on .*\tt (\d+) (\d+) w (\d+) e (\d+)')

class Log:
    def __init__(self, path):
        self.runs = collections.defaultdict(list); self.name = {}; self.live = set(); self.order = []
        self.quiet = []; self.commit = 0.0
        ref = {}; last = {}
        for l in gzip.open(path, 'rt', errors='replace'):
            t = l.split(' ', 2)[0]
            if t == 'refuted:':
                p = l.split(); ref[int(p[2])] = (' '.join(p[4:p.index('writer')]), int(p[p.index('writer') + 1]), p[-3], p[-1])
            elif t == 'run:':
                m = RUN.match(l)
                if not m: continue
                n = int(m[1]); a, b = int(m[7]) / 1e6, int(m[8]) / 1e6
                r = dict(n=n, op=m[2], how=m[4], on=m[5] == 'true', why=m[6], a=a, b=b, ms=b - a, w=int(m[9]), ref=ref.pop(n, None), cpu=0, lock=0, reads=0, f=None)
                self.runs[n].append(r); self.order.append(r); last[n] = r
            elif t == 'runf:':
                m = re.match(r'runf: node (\d+) field (.*?) writer (\d+)', l)
                if m and int(m[1]) in last: last[int(m[1])]['f'] = (m[2], int(m[3]))
            elif t == 'runr:':
                p = l.split(); n = int(p[2])
                if n in last: last[n].update(reads=int(p[6]), cpu=int(p[8]) / 1e6, lock=int(p[10]) / 1e6)
            elif t == 'runk:':
                m = re.match(r'runk: node (\d+) (\w+) key (\w+) parent (\d+) ints (.*)', l)
                if m: self.name[int(m[1])] = (m[2], m[3], int(m[4]), m[5].strip())
            elif t == 'commit:':
                p = l.split(); self.commit += (int(p[6]) + int(p[8])) / 1e6
            elif t == 'quiet:': self.quiet.append(int(l.split()[1]) / 1e6)
            elif t == 'runlive:': self.live |= {int(x) for x in l.split()[1:]}
        for n in self.runs: self.runs[n].sort(key=lambda r: r['a'])
        self.end = max(r['b'] for r in self.order)
        self.classify()

    def classify(self):
        for n, rs in self.runs.items():
            keep = None
            for i, r in enumerate(rs):
                r['c'] = 'check' if r['how'] == 'stands' else 'thrown'
                if r['how'] == 'ok': keep = i
            if keep is None or n not in self.live: continue
            while True:
                rs[keep]['c'] = 'standing'
                if not rs[keep]['on'] or keep == 0: break
                keep -= 1
                while keep > 0 and rs[keep]['c'] == 'check': keep -= 1
        # why a run was thrown away: what the node's next run says
        for n, rs in self.runs.items():
            for i, r in enumerate(rs):
                nxt = next((x for x in rs[i + 1:] if x['how'] != 'stands'), None)
                x = nxt and (nxt['ref'] or (nxt['f'] and (nxt['f'][0], nxt['f'][1], '', '')))
                r['by'] = x
                r['fate'] = 'node gone' if nxt is None else ('again' if r['how'] == 'ok' else re.sub(r'\d+', 'N', r['how']))

    def key(self, n, depth=0):
        x = self.name.get(n)
        if not x: return None
        op, h, parent, ints = x
        if op in ('resume', 'pic', 'finish', 'exec') and parent and depth < 40:
            k = self.key(parent, depth + 1)
            return (op, h if op != 'resume' else '', k, ints.split(',')[-1] if op == 'resume' else '')
        return (op, h, None, '')

    def tot(self, c, f='ms'): return sum(r[f] for r in self.order if r['c'] == c)

def main():
    j1, j8 = Log(sys.argv[1]), Log(sys.argv[2])
    b1 = sum(r['ms'] for r in j1.order); b8 = sum(r['ms'] for r in j8.order)
    print('%-26s %9s %9s' % ('ms', '-j1', '-j8'))
    print('%-26s %9.0f %9.0f' % ('end', j1.end, j8.end)); print('%-26s %9.0f %9.0f' % ('busy, runs', b1, b8))
    for c in ('standing', 'thrown', 'check'):
        print('  %-24s %9.0f %9.0f   cpu %8.0f %8.0f   runs %6d %6d' % (c, j1.tot(c), j8.tot(c), j1.tot(c, 'cpu'), j8.tot(c, 'cpu'), sum(r['c'] == c for r in j1.order), sum(r['c'] == c for r in j8.order)))
    print('%-26s %9.0f %9.0f' % ('commits and re-asks', j1.commit, j8.commit))
    print('thrown at -j8 / busy at -j1: %.2f' % (j8.tot('thrown') / b1))
    # the same nodes' standing runs
    def standing(L):
        out = collections.defaultdict(list)
        for n, rs in L.runs.items():
            s = [r for r in rs if r['c'] == 'standing']
            if s: out[L.key(n)].append((sum(r['ms'] for r in s), sum(r['cpu'] for r in s), sum(r['lock'] for r in s), sum(r['reads'] for r in s), s[0]['op'], n))
        return out
    s1, s8 = standing(j1), standing(j8); both = [k for k in s1 if k and len(s1[k]) == 1 and len(s8.get(k, [])) == 1]
    A = [s1[k][0] for k in both]; B = [s8[k][0] for k in both]
    print('\nthe same node standing in both: %d (of %d, %d)' % (len(both), sum(map(len, s1.values())), sum(map(len, s8.values()))))
    print('  wall %.0f -> %.0f ms (%.2fx), cpu %.0f -> %.0f (%.2fx), waiting for locks %.0f -> %.0f' % (sum(x[0] for x in A), sum(x[0] for x in B), sum(x[0] for x in B) / max(1e-9, sum(x[0] for x in A)), sum(x[1] for x in A), sum(x[1] for x in B), sum(x[1] for x in B) / max(1e-9, sum(x[1] for x in A)), sum(x[2] for x in A), sum(x[2] for x in B)))
    for op in sorted({x[4] for x in A}):
        a = [(x, y) for x, y in zip(A, B) if x[4] == op]; q = sorted(y[1] / x[1] for x, y in a if x[1] > .05)
        if q: print('    %-8s n %5d cpu %6.0f -> %6.0f  median ratio %.2f' % (op, len(a), sum(x[1] for x, _ in a), sum(y[1] for _, y in a), q[len(q) // 2]))
    for L, name in ((j8, '-j8'), (j1, '-j1')):
        th = [r for r in L.order if r['c'] == 'thrown']; T = sum(r['ms'] for r in th)
        print('\nthrown at %s: %.0f ms' % (name, T))
        c = collections.Counter(); k = collections.Counter()
        for r in th: c[(r['op'], r['fate'])] += r['ms']; k[(r['op'], r['fate'])] += 1
        for x, m in c.most_common(14): print('  %7.0f %5d  %-8s %s' % (m, k[x], *x))
        c = collections.Counter(); k = collections.Counter(); w = collections.defaultdict(collections.Counter); ops = collections.defaultdict(collections.Counter)
        for r in th:
            f = re.sub(r'\d+', 'N', r['by'][0]) if r['by'] else '(%s)' % r['fate']
            c[f] += r['ms']; k[f] += 1
            if r['by']: w[f][(L.runs[r['by'][1]][0]['op'] if r['by'][1] in L.runs else '-', r['by'][1])] += r['ms']
            ops[f][r['op']] += r['ms']
        print('  by the field that moved:')
        for x, m in c.most_common(26 if name == '-j8' else 10):
            print('  %7.0f %5d  %-34s readers %s; writers %d, most %s' % (m, k[x], x[:34], ' '.join('%s %.0f' % y for y in ops[x].most_common(3)), len(w[x]), ', '.join('%s %d: %.0f' % (a[0], a[1], b) for a, b in w[x].most_common(3))))
        if name == '-j8':
            q = [0] + L.quiet + [1e18]; print('  by the stretch between quiet points:', ' '.join('%.0f-%.0f: %.0f' % (a, min(b, L.end), sum(r['ms'] for r in th if a <= r['a'] < b)) for a, b in zip(q, q[1:]) if sum(r['ms'] for r in th if a <= r['a'] < b) > 5))
main()
