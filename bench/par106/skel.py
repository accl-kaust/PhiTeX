#!/usr/bin/env python3
"""Reads PHITEX_SKEL's file (crates/engines/tex/src/skeleton.rs `report`)."""
import re, sys, statistics as st, collections as C
TOP = int(sys.argv[2]) if len(sys.argv) > 2 else 16
pre = 0; N = {0: {}, 1: {}}; W = {0: C.defaultdict(list), 1: C.defaultdict(list)}
T = {0: [], 1: []}; K = {}; Cn = {0: [], 1: []}
for l in open(sys.argv[1], errors='replace'):
    f = l.rstrip('\n').split('\t')
    if l.startswith('# '): print('  ', l.rstrip()[:600])
    if f[0] == 'W' and (f[4].startswith(('wpoint:', 'pdf:lastlink')) or 'sym\\u{2}' in f[7]): f[5] = 'named'
    if f[0] == 'P': pre += int(f[2])
    elif f[0] == 'N': N[int(f[1])][int(f[2])] = f[3:]
    elif f[0] == 'W': W[int(f[1])][int(f[2])].append(f[4:])
    elif f[0] == 'T': T[int(f[1])].append([int(x) for x in f[3].split(',') if x])
    elif f[0] == 'K': K[int(f[1])] = f[2:]
    elif f[0] == 'C': Cn[int(f[1])].append(f[2:])
TEXT = ('exec', 'resume')
def med(ts): return [st.median(x) for x in zip(*ts)]
base = med(T[0]); n = len(base); tot = sum(base)
rec = sum(int(N[0][i][2]) for i in N[0])
print(f"preamble {pre/1e6:.1f} ms; body: {n} pieces, build's kept runs {rec/1e6:.1f} ms, faithful pass {tot/1e6:.1f} ms")
for at in (0, 1):
    t = med(T[at]); name = 'faithful' if at == 0 else 'skeleton'
    bad = [i for i in range(n) if N[at][i][3] != 'true']
    a = [i for i in range(n) if not W[at][i]]
    b = [i for i in range(n) if not any(w[1] in TEXT or w[1] == 'named' for w in W[at][i])]
    sh = lambda xs: 100 * sum(base[i] for i in xs) / tot
    print(f"{name}: {sum(t)/1e6:.1f} ms = {100*sum(t)/tot:.1f}% of faithful, {100*sum(t)/rec:.1f}% of the build's kept; not ended {len(bad)}")
    print(f"  all reads right: {len(a)}/{n} pieces, {sh(a):.1f}% of time; those text defines right: {len(b)}/{n}, {sh(b):.1f}% of time")
    cl = {'page': lambda w: w[1] not in TEXT and w[1] != 'named', 'named': lambda w: w[1] == 'named', 'pd': lambda w: w[0] in ('vlist:pd', 'pg:0'), 'font': lambda w: w[0].split(':')[0] in ('fd', 'fdn', 'hc', 'sc', 'fontinfo', 'fcodes', 'fam') or w[0].startswith(('pdf:elink', 'pdf:fontexpand', 'cs:MT@font@list', 'cs:MT@file@list')) or re.match(r'cs:[A-Z][A-Z0-9]*[/+]', w[0]) is not None, 'cont': lambda w: w[0].startswith('cont:')}
    for ex_ in (['page'], ['pd'], ['page', 'pd'], ['page', 'pd', 'font'], ['page', 'font', 'named'], ['page', 'pd', 'font', 'named']):
        g = [i for i in range(n) if all(any(cl[k](w) for k in ex_) for w in W[at][i])]
        print(f"    right but for {'+'.join(ex_)}: {len(g)} pieces, {sh(g):.1f}% of time")
    c = C.Counter(); tm = C.Counter(); ex = {}
    for i in range(n):
        for k in {(w[0], w[1]) for w in W[at][i]}: c[k] += 1; tm[k] += base[i]
        for w in W[at][i]: ex.setdefault((w[0], w[1]), (N[at][i][0], w[2], w[3], w[4]))
    for k, x in sorted(c.items(), key=lambda x: -tm[x[0]])[:TOP if at else 0]:
        e = ex[k]; print(f"    {x:5d} pieces {100*tm[k]/tot:5.1f}%  {k[0]} by {k[1]}  e.g. node {e[0]} by {e[1]}: [{e[2][:60]}] got [{e[3][:60]}]")
    for i in bad[:3]: print("    not ended:", i, N[at][i][:9])
    if at in K: print("  kinds [commands load chars break math end] ns:", K[at])
    if at == 1:
        slow = sorted(range(n), key=lambda i: -t[i])[:15]
        print("  slowest:", [(N[1][i][0], round(t[i]/1e6, 2), round(base[i]/1e6, 2), N[1][i][7][:50]) for i in slow])
    if at == 0: continue
    s = sum(int(x[3]) for x in Cn[at]) or 1
    pl = C.Counter()
    for x in Cn[at]: pl[x[1]] += int(x[3])
    print("  constructs' time by place (0 none, 1 group, 2 box, 3 math):", {k: f"{100*v/s:.0f}%" for k, v in sorted(pl.items())})
    print("  first occurrences:", f"{100*sum(int(x[4]) for x in Cn[at])/s:.0f}% of time, {len(Cn[at])} kinds")
    for x in sorted(Cn[at], key=lambda x: -int(x[3]))[:TOP]:
        print(f"    {100*int(x[3])/s:5.1f}%  {x[0]} place {x[1]}: {x[2]} times, {int(x[3])/1e3:.0f} us, first {int(x[4])/1e3:.0f} us, {x[5]} cmds")
