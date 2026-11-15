#!/usr/bin/env python3
"""hindsight.py DUMP [--prev PREV] [--refute REFUTE] [--pre ID] [--json OUT]

The hindsight oracle (docs/note-hindsight.md): a build's true def-use,
recorded at -j1 (PHITEX_HINDSIGHT, observe), and what could have run
earlier with that knowledge.

DUMP is the build's dump (one "# eval" block per pass). The last pass's
graph is the build's kept work: each node's last run, its reads with the
offset in the run at which each was first made and the node whose
definition it saw (the true definer), its definitions and contributions
with their values' digests.

1. The ideal schedule: every read waits only for its true definer's
   commit (the end of that definer's run), node times as measured.
     atomic  a run starts once everything it reads has committed;
     resume  a run starts at once and stops at each read whose definer
             has not committed, going on when it has.
   On P = 1, 8, 16 and unbounded workers (list scheduling, earliest
   unbounded start first; for unbounded workers the exact longest path).
2. Guessers scored with hindsight on the blocking reads (a read whose
   definer commits after the reader would have reached it in the resume
   schedule):
     pre     the value at the end of the preamble (the node holding
             \\begin{document}, or --pre);
     prev    the value the previous node of the same operation left;
     warm    the reader's own value in PREV (a build of the document with
             one word edited), matched by operation, arguments and
             occurrence;
     mode    the commonest value read of the field by the nodes before;
     today   the last definition already committed: right from the
             first commit of a definer with the answer seen (the
             definers back while the answer stays the same);
     done    first-use guards (fonts, \\MT@font@list, pgf caches): the
             block taken as already run, so the reader does not wait
             unless it defines the field itself.
   Each guess is known when its source is: pre at the preamble's commit,
   prev at that node's, warm and mode at 0, today at the chain's first
   commit, done at 0.
3. Speculation with cutoff (--refute, the -j8 refutation log): every
   blocking read takes its field's best guesser; a wrong guess reruns the
   reader from that read once the true value is known, and its readers
   wait for the rerun only if the rerun changed its products (the rate of
   equal reruns per field from the refutation log, drawn per read).
4. Rounds: per pass, the runs and run time by operation, and how many
   of the nodes run again in the next pass came out with equal products.
"""
import argparse
import bisect
import gzip
import heapq
import json
import random
import re
import sys
import threading
from collections import Counter, defaultdict

INF = float("inf")

# Fields whose first use runs a block once per document (spec-first-use).
FIRST_USE = re.compile(
    r"(MT@font@list|MT@.*@list|pgf@arrow|pgf@sys@id|pgfutil@abc|@freelist|"
    r"^cs:T[U1]/|^cs:OT1/|^cs:OML/|^cs:OMS/|^cs:OMX/|^cs:U/|font)"
)


def opener(p):
    # (a field's name may hold a carriage return: lines end at \n only)
    if p.endswith(".gz"):
        return gzip.open(p, "rt", errors="replace", newline="\n")
    return open(p, errors="replace", newline="\n")


class Eval:
    def __init__(self, tag):
        self.tag = tag
        self.nodes = {}
        self.order = []
        self.T = {}
        self.hist = []


def load(path):
    evals = []
    cur = None
    ev = None
    with opener(path) as f:
        for line in f:
            line = line.rstrip("\n")
            if not line:
                continue
            if line.startswith("# eval"):
                ev = Eval(line[7:])
                evals.append(ev)
                cur = None
                continue
            p = line.split("\t")
            k = p[0]
            if k == "N":
                cur = {
                    "id": int(p[1]),
                    "op": p[2],
                    "unit": int(p[3]),
                    "state": p[4],
                    "parent": int(p[5]),
                    "T": int(p[6]),
                    "claimer": int(p[7]),
                    "runs": int(p[8]),
                    "args": p[9],
                    "out": p[10],
                    "full": int(p[11]),
                    "ord": int(p[12]),
                    "text": p[13] if len(p) > 13 else "",
                    "reads": [],
                    "defs": {},
                    "contribs": [],
                    "kids": [],
                }
                ev.nodes[cur["id"]] = cur
                ev.order.append(cur["id"])
            elif k == "R":
                # t kind field by path seen chain
                cur["reads"].append(("R", int(p[1]), p[2], unq(p[3]), int(p[4]), int(p[5]), p[6], p[7] if len(p) > 7 else ""))
            elif k == "F":
                cur["reads"].append(("F", int(p[1]), unq(p[2]), int(p[3]), int(p[4]), p[5] == "1", p[6]))
            elif k == "X":
                cur["reads"].append(("X", int(p[1]), unq(p[2]), int(p[3]), p[4]))
            elif k == "P":
                cur["reads"].append(("P", int(p[1]), int(p[2]), p[3] == "1", p[4]))
            elif k == "D":
                paths = {}
                if len(p) > 6 and p[6]:
                    for x in p[6].split(","):
                        if x:
                            a, b = x.split("=")
                            paths[int(a)] = b
                cur["defs"][unq(p[2])] = (int(p[1]), p[5], paths)
            elif k == "C":
                cur["contribs"].append((unq(p[1]), p[2]))
            elif k == "K":
                cur["kids"].append(int(p[1]))
            elif k == "T":
                ev.T[int(p[1])] = int(p[2])
            elif k == "H":
                # node op serial run_ns kind field site same t out
                ev.hist.append((int(p[1]), p[2], int(p[3]), int(p[4]), p[5], unq(p[6]), int(p[7]), p[8], int(p[9]), p[10],
                                p[11] if len(p) > 11 else ""))
    return evals


def unq(f):
    return f[1:-1] if len(f) >= 2 and f[0] == '"' and f[-1] == '"' else f


def ms(x):
    return x / 1e6


class Graph:
    """The last pass's kept work as tasks with read dependencies."""

    def __init__(self, ev, pre=None, placed=False):
        self.ev = ev
        self.with_placed = placed
        self.nodes = {n: nd for n, nd in ev.nodes.items() if nd["state"] == "Clean"}
        self.order = [n for n in ev.order if n in self.nodes]
        self.ordix = {n: self.nodes[n]["ord"] for n in self.order}
        # definitions and contributions by (unit, field), in order
        self.defs = defaultdict(list)  # (unit, f) -> [(ord, node)]
        self.contrib = defaultdict(list)
        for n in self.order:
            nd = self.nodes[n]
            for f in nd["defs"]:
                self.defs[(nd["unit"], f)].append((nd["ord"], n))
            for f in {c[0] for c in nd["contribs"]}:
                self.contrib[(nd["unit"], f)].append((nd["ord"], n))
        self.pre = pre if pre is not None else self.find_pre()
        self.build_deps()

    def find_pre(self):
        for n in self.order:
            if "begin{document}" in self.nodes[n]["text"]:
                return n
        return None

    def last_def_before(self, unit, f, o, incl=False):
        lst = self.defs.get((unit, f))
        if not lst:
            return None
        i = (bisect.bisect_right if incl else bisect.bisect_left)(lst, (o, INF if incl else -1))
        return lst[i - 1][1] if i > 0 else None

    def def_digest(self, n, f, path):
        d = self.nodes[n]["defs"].get(f)
        if d is None:
            return None
        return d[1] if path == 0 else d[2].get(path)

    def build_deps(self):
        """deps[n]: [(offset, node, key, read)] with read the index of an R read
        in the node's reads (guessable) or -1."""
        self.deps = {}
        for n in self.order:
            nd = self.nodes[n]
            T = nd["T"]
            out = []
            reads_child = set()
            for i, r in enumerate(nd["reads"]):
                k = r[0]
                t = min(max(r[1], 0), T)
                if k == "R":
                    _, _, kind, f, by, path, seen, chain = r
                    if kind in ("final", "env"):
                        continue
                    if kind == "end":
                        u = int(chain[1:]) if chain.startswith("U") else nd["unit"]
                        lst = self.defs.get((u, f))
                        if not lst:
                            continue
                        by = lst[-1][1]
                    if by < 0 or by == n or by not in self.nodes:
                        continue
                    out.append((t, by, f, i))
                elif k == "F":
                    _, _, f, frm, to, incl, _ = r
                    lst = self.contrib.get((nd["unit"], f), [])
                    lo = self.ordix.get(frm, -1)
                    hi = self.ordix.get(to, nd["ord"]) + (1 if incl else 0)
                    a = bisect.bisect_right(lst, (lo, INF))
                    b = bisect.bisect_left(lst, (hi, -1))
                    for _, w in lst[a:b]:
                        if w != n:
                            out.append((t, w, "fold:" + f, -1))
                elif k == "X":
                    _, _, f, after, _ = r
                    lst = self.contrib.get((nd["unit"], f), [])
                    lo = self.ordix.get(after, -1)
                    a = bisect.bisect_right(lst, (lo, INF))
                    if a < len(lst) and lst[a][1] != n:
                        out.append((t, lst[a][1], "next:" + f, -1))
                elif k == "P":
                    c = r[2]
                    if c in self.nodes and c != n:
                        out.append((t, c, "<child>", -1))
                        reads_child.add(c)
            self.deps[n] = out
        # a placed node waits for its placer's commit, or for its start when
        # the placer reads its output (the figure reads its picture)
        # a child whose placer reads its output: it waits for the placer
        # to reach that read (the placement), not for the placer's commit
        self.progress = {}
        for p in self.order:
            for r in self.nodes[p]["reads"]:
                if r[0] == "P" and r[2] in self.nodes and self.nodes[r[2]]["parent"] == p:
                    t = min(max(r[1], 0), self.nodes[p]["T"])
                    if r[2] not in self.progress or self.progress[r[2]][1] > t:
                        self.progress[r[2]] = (p, t)
        self.placer = {}
        for n in self.order:
            p = self.nodes[n]["parent"]
            if self.with_placed and p in self.nodes:
                reads_me = any(r[0] == "P" and r[2] == n for r in self.nodes[p]["reads"])
                self.placer[n] = (p, reads_me)

    # -- the unbounded schedule -------------------------------------------
    def span(self, mode, avail=None, harm=None):
        """Longest path with unbounded workers. avail(n, i, by) -> None (wait
        for the definer) or (source, wrong): the guess is known at the
        source's commit ("@0": at 0; ("chain", nodes): the first of them);
        wrong: the reader reruns from the read once the definer commits.
        harm(n) -> whether n's readers wait for that rerun (else they take
        its speculative products: a cutoff). A placed node whose placer
        reads its output (a picture child) waits only for its placer to
        reach that read (its progress), not for its commit."""
        memo = {}
        spec_end = {}
        stalls = {}
        partial = {}  # a node being evaluated: (time, offset) reached so far
        cyc = [0]
        sys.setrecursionlimit(1 << 24)
        self.cyc_keys = Counter()

        def end_of(w, key="?"):
            r = ev(w)
            if r is None:
                cyc[0] += 1
                self.cyc_keys[key] += 1
                return None
            return r[1]

        def at_progress(w, need):
            """When w's run reaches offset need."""
            if w in partial:
                cur, off = partial[w]
                return cur + max(need - off, 0)
            r = ev(w)
            if r is None:
                cyc[0] += 1
                return None
            marks = r[2]
            j = bisect.bisect_right(marks, (need, INF)) - 1
            o, c = marks[j]
            return c + need - o

        def ev(n):
            if n in memo:
                return memo[n]
            memo[n] = None
            nd = self.nodes[n]
            T = nd["T"]
            prog = self.progress.get(n)
            raw = []
            pl = self.placer.get(n)
            if pl and not pl[1]:
                raw.append((0, pl[0], "<placed>", -1))
            raw.extend(self.deps[n])
            if mode == "atomic":
                raw = [(0,) + d[1:] for d in raw]
            raw.sort(key=lambda d: d[0])
            cur = 0
            off = 0
            st = []
            marks = [(0, 0)]
            redo = 0  # the rerun from a wrong guess's read, once its answer is known
            start = 0
            for (t, w, key, i) in raw:
                cur += t - off
                off = t
                partial[n] = (cur, off)
                true_a = None
                is_prog = prog is not None and w == prog[0]
                src = avail(n, i, w) if (avail and i >= 0) else None

                def truth(w=w, key=key, is_prog=is_prog):
                    if is_prog:
                        return at_progress(w, prog[1] if mode != "atomic" else 0)
                    return end_of(w, key)

                if src is not None:
                    g, wrong = src
                    if g == "@0":
                        a = 0
                    elif isinstance(g, tuple):
                        es = [end_of(m) for m in g[1]]
                        es = [e for e in es if e is not None]
                        a = min(es) if es else 0
                    else:
                        e = end_of(g)
                        a = e if e is not None else 0
                    e = truth()
                    if not wrong:
                        if e is not None:
                            a = min(a, e)
                    elif e is not None:
                        true_a = e
                else:
                    a = truth()
                    if a is None:
                        continue
                if t == 0:
                    start = max(start, a)
                if a > cur:
                    st.append((key, w, a - cur, a))
                    cur = a
                    marks.append((off, cur))
                if true_a is not None:
                    redo = max(redo, true_a + (T - t))
            partial.pop(n, None)
            spec = cur + T - off
            end = max(spec, redo)
            vis = end if (harm is None or harm(n)) else spec
            memo[n] = (start, vis, marks)
            spec_end[n] = end
            stalls[n] = st
            return memo[n]

        def go():
            for n in self.order:
                ev(n)

        threading.stack_size(1 << 30)
        th = threading.Thread(target=go)
        th.start()
        th.join()
        total = max([spec_end[n] for n in self.order] + [0])
        return total, memo, stalls, cyc[0]

    # -- bounded workers --------------------------------------------------
    def listsched(self, P, mode, prio, avail=None):
        """Event simulation on P workers. A node runs to its next read whose
        source has not committed (resume) or waits for all of them (atomic);
        a picture child waits for its placer to reach the read of its
        output. Returns (makespan, forced): forced counts waits dropped to
        break a cycle."""
        deps = {}
        for n in self.order:
            d = {}
            pl = self.placer.get(n)
            if pl and not pl[1]:
                d[(pl[0], None)] = 0
            prog = self.progress.get(n)
            for (t, w, key, i) in self.deps[n]:
                need = None
                src = avail(n, i, w) if (avail and i >= 0) else None
                if src is not None and not src[1]:
                    g = src[0]
                    if isinstance(g, tuple):
                        g = chain_src(self, g[1])
                    if g == "@0":
                        continue
                    if self.ordix.get(g, 0) < self.ordix.get(w, 0):
                        w = g
                if prog is not None and w == prog[0]:
                    need = prog[1] if mode != "atomic" else 0
                if w == n:
                    continue
                tt = 0 if mode == "atomic" else t
                k = (w, need)
                if k not in d or d[k] > tt:
                    d[k] = tt
            deps[n] = sorted((t, w, need) for (w, need), t in d.items())
        done_at = {}
        waiters = defaultdict(list)  # w -> [n]
        pos = {n: 0 for n in self.order}  # index in deps
        off = {n: 0 for n in self.order}
        ready = []
        for n in self.order:
            heapq.heappush(ready, (prio[n], n))
        free = P
        now = 0
        events = []  # (time, seq, n, stop)
        seq = 0
        finished = 0
        N = len(self.order)
        forced = 0
        running = set()

        def ok(w, need, t_now):
            if w in done_at and done_at[w] <= t_now:
                return True
            return need is not None and off[w] >= need and w not in running

        def next_block(n, t_now):
            dl = deps[n]
            i = pos[n]
            while i < len(dl):
                t, w, need = dl[i]
                if ok(w, need, t_now):
                    i += 1
                    continue
                return i, t
            return i, None

        def wake(w):
            for x in waiters.pop(w, []):
                heapq.heappush(ready, (prio[x], x))

        while finished < N:
            while free > 0 and ready:
                _, n = heapq.heappop(ready)
                if n in done_at or n in running:
                    continue
                i, t = next_block(n, now)
                pos[n] = i
                if t is not None and t <= off[n]:
                    waiters[deps[n][i][1]].append(n)
                    continue
                free -= 1
                running.add(n)
                T = self.nodes[n]["T"]
                stop = T if t is None else t
                seq += 1
                heapq.heappush(events, (now + stop - off[n], seq, n, stop))
            if not events:
                waiting = sorted({x for ws in waiters.values() for x in ws}, key=lambda x: self.ordix[x])
                if not waiting:
                    break
                n = waiting[0]
                for w, ws in list(waiters.items()):
                    if n in ws:
                        ws.remove(n)
                pos[n] += 1
                forced += 1
                heapq.heappush(ready, (prio[n], n))
                continue
            t_ev, _, n, stop = heapq.heappop(events)
            now = t_ev
            off[n] = stop
            running.discard(n)
            T = self.nodes[n]["T"]
            free += 1
            if stop >= T:
                done_at[n] = now
                finished += 1
                wake(n)
                continue
            # reached a read: its source may have committed meanwhile
            wake(n)
            heapq.heappush(ready, (prio[n], n))
        return now, forced


def guessers(g, prev, first_use_re=FIRST_USE):
    """For each (node, read index) of an R read with a definer: a dict
    guesser -> (source, right)."""
    nodes = g.nodes
    pre = g.pre
    pre_ord = nodes[pre]["ord"] if pre in nodes else None
    # previous node of the same operation
    last_of_op = {}
    prev_same = {}
    for n in g.order:
        op = nodes[n]["op"]
        prev_same[n] = last_of_op.get(op)
        last_of_op[op] = n
    # warm: match nodes of the previous build by (op, args, occurrence)
    warm = {}
    if prev is not None:
        # matched by operation and arguments (and occurrence), else by the
        # operation's k-th node in order (a one-word edit keeps the shape)
        pv = prev[-1]
        occ = Counter()
        kth = Counter()
        key_of = {}
        by_k = {}
        for n in pv.order:
            nd = pv.nodes[n]
            if nd["state"] != "Clean":
                continue
            k = (nd["op"], nd["args"])
            key_of[(k, occ[k])] = nd
            occ[k] += 1
            by_k[(nd["op"], kth[nd["op"]])] = nd
            kth[nd["op"]] += 1
        occ = Counter()
        kth = Counter()
        for n in g.order:
            nd = nodes[n]
            k = (nd["op"], nd["args"])
            m = key_of.get((k, occ[k])) or by_k.get((nd["op"], kth[nd["op"]]))
            occ[k] += 1
            kth[nd["op"]] += 1
            if m is not None:
                warm[n] = {(r[2], r[3], r[5]): r[6] for r in m["reads"] if r[0] == "R"}
    # mode: the commonest value of (field, path) read so far in order
    seen_count = defaultdict(Counter)
    out = {}
    for n in g.order:
        nd = nodes[n]
        u = nd["unit"]
        for (t, w, key, i) in g.deps[n]:
            if i < 0:
                continue
            r = nd["reads"][i]
            _, _, kind, f, by, path, seen, chain = r
            res = {}
            # pre
            if pre_ord is not None and nd["ord"] > pre_ord:
                d = g.last_def_before(u, f, pre_ord, incl=True)
                if d is None:
                    right = chain.endswith("E")
                else:
                    right = g.def_digest(d, f, path) == seen
                res["pre"] = (pre, right)
            # prev
            ps = prev_same.get(n)
            if ps is not None:
                d = g.last_def_before(u, f, nodes[ps]["ord"], incl=True)
                right = (chain.endswith("E")) if d is None else (g.def_digest(d, f, path) == seen)
                res["prev"] = (ps, right)
            # warm
            wv = warm.get(n)
            if wv is not None:
                pvs = wv.get((kind, f, path))
                if pvs is not None:
                    res["warm"] = ("@0", pvs == seen)
            # mode
            c = seen_count[(f, path)]
            if c:
                res["mode"] = ("@0", c.most_common(1)[0][0] == seen)
            # today: the first commit among the definers with this answer
            mem = [int(x) for x in chain.rstrip("E").split(",") if x and not x.startswith("U")]
            mem = [x for x in mem if x in nodes and x != n]
            if chain.endswith("E"):
                res["today"] = ("@0", True)
            elif mem:
                res["today"] = (("chain", tuple(mem)), True)
            # done: first-use guards
            if first_use_re.search(f):
                res["done"] = ("@0", f not in nd["defs"])
            out[(n, i)] = res
        for r in nd["reads"]:
            if r[0] == "R":
                seen_count[(r[3], r[5])][r[6]] += 1
    return out


LAYER = {"exec": 2, "resume": 2, "pic": 2, "load": 2, "break": 3, "pages": 4, "finish": 5, "pdfpage": 6,
         "link": 6, "dvi": 6, "files": 7, "readback": 7, "toolnode": 7}


def field_class(f):
    if f.startswith("cs:b@"):
        return "citation"
    if f.startswith("cs:r@"):
        return "ref/pageref"
    if f in ("count:0", "cs:@abspage@last", "deadcycles", "cs:thepage") or f.startswith("pages:"):
        return "page number/state"
    if f.startswith("wfile:") or f.startswith("wstreams"):
        return "written file"
    if FIRST_USE.search(f):
        return "first use"
    if f.startswith("cont:"):
        return "continuation"
    if f.startswith("pic:"):
        return "picture start state"
    if (f in ("cs:par", "skind", "cs:if@nobreak", "toks:everypar", "cs:everypar", "cs:if@newlist", "cs:if@endpe",
              "cs:if@inlabel", "cs:if@noskipsec", "cs:@ifstar", "parshape")
            or f.startswith("param:") or f.startswith("vlist:")):
        return "paragraph start state"
    return "other"


def cascades(ev):
    """The evaluation's reruns as cascades: each commit that is not a first
    run hangs under the commit of the node that asked for it (its cause's
    site), the roots under the field that moved. Per class of root field:
    the cascades' run time by operation, and where they stopped (a rerun
    with its last record's products: a cutoff)."""
    H = sorted(ev.hist, key=lambda h: h[8])
    by_node = defaultdict(list)  # node -> [(t, idx)]
    for i, h in enumerate(H):
        by_node[h[0]].append((h[8], i))
    parent = {}
    for i, h in enumerate(H):
        n, op, ser, run, kind, f, site, same, t, out = h[:10]
        if kind in ("-", "Other") or same == "-":
            continue
        cand = by_node.get(site, [])
        j = bisect.bisect_right(cand, (t, INF)) - 1
        if site >= 0 and j >= 0 and cand[j][1] != i and H[cand[j][1]][7] != "-":
            parent[i] = cand[j][1]
    root = {}

    def root_of(i):
        path = []
        while i in parent and i not in root and len(path) < 100000:
            path.append(i)
            i = parent[i]
        r = root.get(i, i)
        for x in path:
            root[x] = r
        return r

    out = defaultdict(lambda: {"roots": 0, "root_same": 0, "runs": 0, "ms": 0.0, "by_op": defaultdict(lambda: [0, 0.0, 0, 0, 0, Counter()]), "fields": Counter()})
    first_ms = 0.0
    for i, h in enumerate(H):
        if h[7] == "-":
            first_ms += ms(h[3])
            continue
        r = root_of(i)
        rf = H[r][5] if H[r][4] not in ("-", "Other") else "<" + H[r][4] + ">"
        c = out[field_class(rf) if not rf.startswith("<") else rf]
        if r == i:
            c["roots"] += 1
            c["root_same"] += int(h[7] == "1")
            c["fields"][rf] += 1
        c["runs"] += 1
        c["ms"] += ms(h[3])
        b = c["by_op"][h[1]]
        b[0] += 1
        b[1] += ms(h[3])
        b[2] += int(h[7] == "1")
        parts = h[10]
        if parts.startswith("d"):
            b[3] += int(parts[1] == "1")  # state outputs equal
            b[4] += int(parts[3] == "1")  # contributions (profile, items) equal
            for x in parts.split(":", 1)[1].split(","):
                if x:
                    b[5][x] += 1
    return first_ms, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dump")
    ap.add_argument("--prev")
    ap.add_argument("--refute")
    ap.add_argument("--pre", type=int)
    ap.add_argument("--json")
    ap.add_argument("--top", type=int, default=10)
    ap.add_argument("--keys", type=int, default=30, help="keys tried for their saving")
    ap.add_argument("--procs", default="1,8,16")
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    evals = load(a.dump)
    prev = load(a.prev) if a.prev else None
    ev = evals[-1]
    res = {"doc": a.dump, "tag": ev.tag}
    print(f"# {a.dump}: {ev.tag}")
    procs = [int(x) for x in a.procs.split(",")]

    # -- rounds: the evaluation's reruns as cascades --------------------------
    first_ms, cas = cascades(ev)
    tot = sum(c["ms"] for c in cas.values())
    print(f"commits: first runs {first_ms:.1f} ms; reruns {tot:.1f} ms "
          f"(and runs stopped before a commit: {ms(int(ev.tag.split()[5])):.1f} ms wasted)")
    res["rounds"] = {"first_ms": first_ms, "rerun_ms": tot, "classes": {}}
    for k, c in sorted(cas.items(), key=lambda x: -x[1]["ms"]):
        print(f"  {k:24s} roots {c['roots']:5d} (equal {c['root_same']:4d}) reruns {c['runs']:6d} {c['ms']:8.1f} ms; "
              f"top fields {', '.join(f'{f}x{n}' for f, n in c['fields'].most_common(3))}")
        for op, (cn, t, sm, ds, cs, mv) in sorted(c["by_op"].items(), key=lambda x: (LAYER.get(x[0], 9), -x[1][1])):
            print(f"      L{LAYER.get(op, '?')} {op:10s} {cn:6d} runs {t:8.1f} ms, products equal (cutoff) {sm}, "
                  f"state equal {ds}, contributions equal {cs}; moved: {', '.join(f'{k}x{v}' for k, v in mv.most_common(3))}")
        res["rounds"]["classes"][k] = {"roots": c["roots"], "root_same": c["root_same"], "runs": c["runs"], "ms": c["ms"],
                                       "fields": c["fields"].most_common(6),
                                       "by_op": {op: v[:5] + [dict(v[5].most_common(4))] for op, v in c["by_op"].items()}}

    # -- the ideal schedule ------------------------------------------------
    g = Graph(ev, a.pre)
    T1 = sum(g.nodes[n]["T"] for n in g.order)
    pre = g.pre
    print(f"kept work T1 {ms(T1):.1f} ms in {len(g.order)} nodes; preamble end: node {pre} "
          f"({g.nodes[pre]['op'] if pre in g.nodes else '-'}), its commit in the resume schedule below")
    res["T1_ms"] = ms(T1)
    res["pre"] = pre
    work = defaultdict(int)
    for n in g.order:
        work[g.nodes[n]["op"]] += g.nodes[n]["T"]
    res["work_by_op"] = {k: ms(v) for k, v in sorted(work.items(), key=lambda x: -x[1])}
    print("   work by op: " + ", ".join(f"{k} {ms(v):.0f}" for k, v in sorted(work.items(), key=lambda x: -x[1])[:8]))
    res["ideal"] = {}
    gp = Graph(ev, a.pre, placed=True)
    for label, gg, mode in (("atomic", g, "atomic"), ("resume", g, "resume"), ("atomic+placed", gp, "atomic")):
        tot_, memo, stalls, cyc = gg.span(mode)
        prio = {n: ((memo[n][0] if memo.get(n) else 0), gg.ordix[n]) for n in gg.order}
        if label == "resume":
            res_stalls, res_memo, res_prio = stalls, memo, prio
        row = {"inf": ms(tot_)}
        for P in procs:
            row[str(P)] = ms(gg.listsched(P, mode, prio)[0])
        res["ideal"][label] = row
        if label == "resume":
            print("   cycle edges by key: " + ", ".join(f"{k}x{c}" for k, c in gg.cyc_keys.most_common(12)))
        print(f"ideal {label:13s}: " + "  ".join(f"-j{k} {v:.1f}" for k, v in row.items()) + f" ms (cycle edges {cyc})")
    base_ns, _, _, _ = g.span("resume")
    base = ms(base_ns)
    # the critical path, walked back from the last commit: each link is the
    # read whose definer's commit the reader waited for last; the reader's
    # run after that wait is on the path, under that read's key
    endt = {n: (res_memo[n][1] if res_memo.get(n) else 0) for n in g.order}
    n = max(g.order, key=lambda x: endt[x])
    tau = endt[n]
    crit = Counter()
    crit_n = Counter()
    crit_op = Counter()
    links = 0
    for _ in range(1000000):
        st = [x for x in (res_stalls.get(n) or []) if x[3] <= tau + 1]
        if not st:
            crit["<start>"] += tau
            crit_op[g.nodes[n]["op"]] += tau
            break
        key, w, amt, at = st[-1]
        own = tau - at
        crit[key] += own
        crit_n[key] += 1
        crit_op[g.nodes[n]["op"]] += own
        links += 1
        if w not in g.nodes:
            break
        n, tau = w, at
    res["critical"] = {"links": links, "by_key": [(k, ms(v), crit_n[k]) for k, v in crit.most_common(25)],
                       "by_op": [(k, ms(v)) for k, v in crit_op.most_common()]}
    print(f"critical path (resume, -jinf): {links} links; by key (ms of the path after waiting on it, links): " +
          ", ".join(f"{k} {ms(v):.0f}/{crit_n[k]}" for k, v in crit.most_common(14)))
    print("   by op: " + ", ".join(f"{k} {ms(v):.0f}" for k, v in crit_op.most_common()))
    # each class of field known at the start
    cls_reads = defaultdict(set)
    for n2 in g.order:
        for (t, w, key, i) in g.deps[n2]:
            if i >= 0:
                cls_reads[field_class(key)].add((n2, i))
    res["class_free"] = {}
    for c, rs in sorted(cls_reads.items()):
        t_free = ms(g.span("resume", lambda n, i, w, rs=rs: ("@0", False) if (n, i) in rs else None)[0])
        res["class_free"][c] = base - t_free
    print("   each class of field known at the start saves: " +
          ", ".join(f"{c} {v:.1f} ms" for c, v in sorted(res["class_free"].items(), key=lambda x: -x[1])))
    if pre in res_memo and res_memo[pre]:
        res["pre_commit_ms"] = ms(res_memo[pre][1])
        print(f"   the preamble commits at {ms(res_memo[pre][1]):.1f} ms")

    # -- blocking keys: what each would save known at the start ------------
    G = guessers(g, prev)
    stall = defaultdict(lambda: [0, 0])
    for n in g.order:
        for key, w, amt, _ in res_stalls.get(n, []):
            stall[key][0] += 1
            stall[key][1] += amt
    blk_reads = defaultdict(list)
    for n in g.order:
        for (t, w, key, i) in g.deps[n]:
            blk_reads[key].append((n, i, w))
    cand = sorted(stall, key=lambda k: -stall[k][1])[: a.keys]
    rows = []
    for key in cand:
        free = {(n, i) for (n, i, w) in blk_reads[key] if i >= 0}
        if not free:
            # fold/next/child reads: the key's dependencies dropped
            gg = Graph.__new__(Graph)
            gg.__dict__.update(g.__dict__)
            gg.deps = {n: [d for d in g.deps[n] if d[2] != key] for n in g.order}
            t_free = ms(gg.span("resume")[0])
        else:
            t_free = ms(g.span("resume", lambda n, i, w, free=free: ("@0", False) if (n, i) in free else None)[0])
        rows.append((base - t_free, key, stall[key][0], len(blk_reads[key])))
    rows.sort(reverse=True)
    names = ["pre", "prev", "warm", "mode", "today", "done"]
    res["blocking"] = []
    print(f"blocking keys: the resume schedule's -jinf {base:.1f} ms; each key known at the start saves:")
    for saved, key, nst, nreads in rows[: a.top]:
        gr = {}
        for gname in names:
            reads = [(n, i) for (n, i, w) in blk_reads[key] if i >= 0 and gname in G.get((n, i), {})]
            if not reads:
                continue
            sel = {r for r in reads if G[r][gname][1]}

            def av(n, i, w, gname=gname, sel=sel):
                return (G[(n, i)][gname][0], False) if (n, i) in sel else None

            t2 = ms(g.span("resume", av)[0])
            gr[gname] = (len(sel), len(reads), base - t2)
        best = max(gr.items(), key=lambda x: (x[1][2], x[1][0] / max(x[1][1], 1))) if gr else None
        res["blocking"].append({"key": key, "stalls": nst, "reads": nreads, "saved_ms": saved, "guessers": gr,
                                "best": best[0] if best else None})
        print(f"  {key[:44]:44s} reads {nreads:6d} stalls {nst:5d} known: -{saved:7.1f} ms" +
              (f"  best {best[0]} {best[1][0]}/{best[1][1]} -{best[1][2]:.1f} ms" if best else ""))
        for gname, (h, nn, sv) in gr.items():
            print(f"      {gname:6s} hit {h}/{nn} ({100 * h / max(nn, 1):.0f}%) saves {sv:.1f} ms")

    # -- every right guess of one guesser at once ---------------------------
    res["all"] = {}
    for gname in names:
        def av(n, i, w, gname=gname):
            x = G.get((n, i), {}).get(gname)
            return (x[0], False) if (x is not None and x[1]) else None

        t2, memo2, _, _ = g.span("resume", av)
        row = {"inf": ms(t2)}
        prio = {n: ((memo2[n][0] if memo2.get(n) else 0), g.ordix[n]) for n in g.order}
        for P in procs:
            row[str(P)] = ms(g.listsched(P, "resume", prio, av)[0])
        res["all"][gname] = row
        print(f"every right {gname:5s} guess: " + "  ".join(f"-j{k} {v:.1f}" for k, v in row.items()) + " ms")

    # -- speculation with cutoff -------------------------------------------
    rates = refute_rates(a.refute) if a.refute else {}
    if rates:
        res["refute"] = sorted(((k, v) for k, v in rates.items()), key=lambda x: -x[1][0])[:40]
        print("refutations at -j8 (field: refuted committed readers, their reruns with equal products)")
        cls = defaultdict(lambda: [0, 0])
        for k, (c, s_) in rates.items():
            cls[field_class(k)][0] += c
            cls[field_class(k)][1] += s_
        res["refute_by_class"] = dict(cls)
        for k, (c, s_) in sorted(cls.items(), key=lambda x: -x[1][0]):
            print(f"  class {k:24s} {c:6d} {s_:6d} ({100 * s_ / max(c, 1):.0f}%)")
        for k, (c, s_) in sorted(rates.items(), key=lambda x: -x[1][0])[:15]:
            print(f"  {k[:50]:50s} {c:6d} {s_:6d} ({100 * s_ / max(c, 1):.0f}%)")
    # the best cold guesser per blocking key (by hit rate, then saving),
    # else today's; the warm variant puts the last build's value first
    best_cold = {}
    for b in res["blocking"]:
        gr = {k: v for k, v in b["guessers"].items() if k != "warm"}
        if gr:
            best_cold[b["key"]] = max(gr.items(), key=lambda x: (x[1][0] / max(x[1][1], 1), x[1][2]))[0]
    res["speculate"] = {}
    for variant in ("cold", "warm"):
        rng = random.Random(a.seed)
        harmless = {}

        def spec_av(n, i, w, variant=variant, harmless=harmless, rng=rng):
            key = g.nodes[n]["reads"][i][3]
            cand = G.get((n, i), {})
            gname = "warm" if (variant == "warm" and "warm" in cand) else best_cold.get(key)
            if gname not in cand:
                gname = next((x for x in ("prev", "pre", "today") if x in cand), None)
                if gname is None:
                    return None
            src, right = cand[gname]
            if not right and (n, i) not in harmless:
                c, s_ = rates.get(key, (0, 0))
                harmless[(n, i)] = rng.random() < (s_ / c if c else 0.0)
            return src, not right

        def harm(n, harmless=harmless):
            return not all(harmless.get((n, i), False) for i in range(len(g.nodes[n]["reads"])) if (n, i) in harmless)

        t3, memo3, _, _ = g.span("resume", spec_av, harm)
        t3n = g.span("resume", spec_av, lambda n: True)[0]
        t3a = g.span("resume", spec_av, lambda n: False)[0]
        def right_only(n, i, w, spec_av=spec_av):
            x = spec_av(n, i, w)
            return x if (x is not None and not x[1]) else None

        _, memo3, _, _ = g.span("resume", right_only)
        prio = {n: ((memo3[n][0] if memo3.get(n) else 0), g.ordix[n]) for n in g.order}

        row = {"inf": ms(t3), "inf_no_cutoff": ms(t3n), "inf_all_cutoff": ms(t3a),
               "wrong": len(harmless), "wrong_harmless": sum(harmless.values())}
        for P in procs:
            row[str(P)] = ms(g.listsched(P, "resume", prio, right_only)[0])
        res["speculate"][variant] = row
        print(f"speculate {variant} (each blocking read guessed, {'the last build first, then ' if variant == 'warm' else ''}its "
              f"field's best cold guesser, else prev/pre/today; a wrong guess reruns the reader from the read and holds its "
              f"readers unless harmless, drawn at the field's -j8 rate): -jinf {ms(t3):.1f} ms (no cutoff {ms(t3n):.1f}, "
              f"every wrong guess harmless {ms(t3a):.1f}); " +
              "  ".join(f"-j{P} {row[str(P)]:.1f}" for P in procs) +
              f" (wrong guesses held as waits); wrong {len(harmless)}, harmless {sum(harmless.values())}")
    res["speculate"]["best_cold"] = best_cold

    # -- candidate rules: a class of fields, one guesser ------------------------
    rules = [
        ("paragraph start state <- previous piece", lambda f: field_class(f) in ("paragraph start state", "continuation"), "prev"),
        ("paragraph start state <- commonest so far", lambda f: field_class(f) in ("paragraph start state", "continuation"), "mode"),
        ("first-use guards taken as run", lambda f: field_class(f) == "first use", "done"),
        ("page numbers <- previous piece", lambda f: field_class(f) == "page number/state", "prev"),
        ("everything <- preamble's end", lambda f: True, "pre"),
        ("everything <- previous piece", lambda f: True, "prev"),
        ("everything <- warm (own last build)", lambda f: True, "warm"),
        ("everything <- commonest so far", lambda f: True, "mode"),
    ]
    res["rules"] = []
    print("rules (right guesses taken at once; a wrong one reruns the reader, its readers held unless harmless at the field's -j8 rate):")
    for name, sel, gname in rules:
        harm_r = {}
        rng_r = random.Random(a.seed)

        def rav(n, i, w, sel=sel, gname=gname, harm_r=harm_r, rng_r=rng_r):
            r = g.nodes[n]["reads"][i]
            if not sel(r[3]):
                return None
            x = G.get((n, i), {}).get(gname)
            if x is None:
                return None
            if not x[1] and (n, i) not in harm_r:
                c, s_ = rates.get(r[3], (0, 0))
                harm_r[(n, i)] = rng_r.random() < (s_ / c if c else 0.0)
            return x[0], not x[1]

        def rharm(n, harm_r=harm_r):
            return not all(harm_r.get((n, i), False) for i in range(len(g.nodes[n]["reads"])) if (n, i) in harm_r)

        ti, _, _, _ = g.span("resume", rav, rharm)

        def rav_right(n, i, w, rav=rav):
            x = rav(n, i, w)
            return x if (x is not None and not x[1]) else None

        _, memo_r, _, _ = g.span("resume", rav_right)
        prio = {n: ((memo_r[n][0] if memo_r.get(n) else 0), g.ordix[n]) for n in g.order}

        row = {"inf": ms(ti)}
        for P in procs:
            row[str(P)] = ms(g.listsched(P, "resume", prio, rav_right)[0])
        nw = len(harm_r)
        row["wrong"] = nw
        row["harmless"] = sum(harm_r.values())
        res["rules"].append((name, gname, row))
        print(f"   {name:44s} " + "  ".join(f"-j{k} {v:.1f}" for k, v in row.items() if k not in ("wrong", "harmless")) +
              f" ms; wrong {nw} (harmless {row['harmless']})")

    # -- what could start after the preamble --------------------------------
    if pre in g.nodes:
        po = g.nodes[pre]["ord"]
        early = []
        for n in g.order:
            nd = g.nodes[n]
            if nd["ord"] <= po or nd["T"] < 1e6:
                continue
            blockers = Counter()
            for (t, w, key, i) in g.deps[n]:
                if w in g.nodes and g.nodes[w]["ord"] > po:
                    blockers[key] += 1
            nb = sum(blockers.values())
            if nb <= 8:
                early.append((nd["T"], n, nd["op"], nb, blockers.most_common(4), nd["text"][:60]))
        early.sort(reverse=True)
        res["early"] = [(ms(T), n, op, nb, bl, tx) for T, n, op, nb, bl, tx in early[:40]]
        print(f"nodes of 1 ms or more after the preamble that read at most 8 values defined after it: "
              f"{len(early)}, {ms(sum(e[0] for e in early)):.1f} ms")
        for T, n, op, nb, bl, tx in early[:15]:
            print(f"   {n:7d} {op:10s} {ms(T):8.1f} ms  {nb} reads: {', '.join(f'{k}x{c}' for k, c in bl)}  {tx}")
        by = defaultdict(lambda: [0, 0])
        for T, n, op, nb, bl, tx in early:
            by[op][0] += 1
            by[op][1] += T
        res["early_by_op"] = {k: (v[0], ms(v[1])) for k, v in by.items()}
        print("   by op: " + ", ".join(f"{k} {v[0]} ({ms(v[1]):.1f} ms)" for k, v in sorted(by.items(), key=lambda x: -x[1][1])))
    if a.json:
        with open(a.json, "w") as f:
            json.dump(res, f, indent=1, default=str)


def chain_src(g, mem):
    """The first of a chain's definers to commit, in the unbounded
    schedule's order: approximated by the earliest in text order."""
    return min(mem, key=lambda x: g.ordix.get(x, 1 << 60))


def refute_rates(path):
    """field -> (refuted reads, of which the reader's next rerun came out
    with equal products)."""
    pending = defaultdict(list)
    out = defaultdict(lambda: [0, 0])
    with opener(path) as f:
        for line in f:
            p = line.rstrip("\n").split("\t")
            if p[0] == "refute:":
                pending[p[2]].append(p[1])
            elif p[0] == "redo:":
                fs = pending.pop(p[1], [])
                for fld in set(fs):
                    out[fld][0] += 1
                    out[fld][1] += int(p[3] == "1")
    return {k: tuple(v) for k, v in out.items()}


if __name__ == "__main__":
    main()
