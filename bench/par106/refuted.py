#!/usr/bin/env python3
"""refuted.py LOG.gz...: the starts a profile build refuted (PHITEX_STANDS_TRACE=1,
starts.sh LOGS=1), by the field of the read that failed: how many, whether what the
start said was the line's in the end, and whether the node's last run made anything else."""
import collections, gzip, re, sys
for path in sys.argv[1:]:
    rows, ex = collections.Counter(), {}
    txt = gzip.open(path, 'rt', errors='replace').read()
    n = len(re.findall(r'^start: node', txt, re.M))
    for m in re.finditer(r'^start-end: node (\d+) \((\w+)\) (.*?) at (\d+): the start (.*?); (.*)$', txt, re.M):
        node, op, f, at, verdict, made = m.groups()
        f = re.sub(r'\d{2,}', 'N', f.strip('"'))
        same = made.startswith('output same contribs same defs 0')
        k = (op, f, verdict, 'products same' if same else ('gone' if made == 'gone' else 'products moved'))
        rows[k] += 1
        ex.setdefault(k, f'{node}: {made[:90]}')
    print(f'== {path}: {n} refuted')
    for k, c in rows.most_common(45):
        print(f'{c:5} {k[0]:7} {k[1]:44} start {k[2]:26} {k[3]:15} e.g. {ex[k]}')
