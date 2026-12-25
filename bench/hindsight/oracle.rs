//! oracle.rs DIR [--learn OUT] [--rules FILE] [--commit US] [--quick]: the
//! hindsight oracle's second part (docs/note-hindsight-slices.md), over the
//! dumps trace.sh leaves in DIR:
//!   dag        PHITEX_HINDSIGHT's: each kept run, its reads with the true
//!              definers, its run time (nothing traced);
//!   tr, tr.slice, tr.names: the same build again with the interpreter's
//!              steps (crates/engines/tex/src/slice.rs).
//! 1. the ideal schedules (hindsight.py's `resume` model) and the smallest
//!    set of predicted reads near them; 2. the backward slice of what the
//! pieces leave each other; 3. what can be skipped, by construct and by
//! macro, and rules tried; 4. the slice's own shape.
//! One file, no crate: `rustc -O oracle.rs`.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

type F = u32;
const EXT: u32 = 1 << 31;
const NONE: u32 = u32::MAX;

#[derive(Default)]
struct Names {
    ix: HashMap<String, F>,
    v: Vec<String>,
}
impl Names {
    fn id(&mut self, s: &str) -> F {
        if let Some(&i) = self.ix.get(s) {
            return i;
        }
        let i = self.v.len() as F;
        self.v.push(s.to_owned());
        self.ix.insert(s.to_owned(), i);
        i
    }
}
fn unq(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') { &s[1..s.len() - 1] } else { s }
}

struct Rd {
    t: i64,
    kind: u8, // R: b'm' me, b'b' before, b'a' afterown, b'e' end, b'f' final, b'v' env; F fold, X next, P placed
    f: F,
    by: i64,
    to: i64,
    incl: bool,
    seen: u64,
    step: u32,
}
struct Def {
    f: F,
    step: u32,
    rel: bool,
    dg: u64,
}
struct Node {
    /// The definers of its reads of each field, and the step that made
    /// each of its definitions ([`index`]).
    rby: HashMap<F, Vec<i64>>,
    dst: HashMap<F, u32>,
    id: i64,
    op: String,
    unit: u32,
    clean: bool,
    parent: i64,
    t: i64,
    ord: u32,
    text: String,
    reads: Vec<Rd>,
    defs: Vec<Def>,
    contribs: Vec<F>,
}
struct Hist {
    node: i64,
    op: String,
    run: i64,
    first: bool,
    same: bool,
    kind: String,
    field: String,
    site: i64,
    at: i64,
    pass: usize,
}
/// A read-back value that moved between two passes, and who read it.
struct Moved {
    pass: usize,
    own: bool,
    node: i64,
    field: String,
    seen: String,
    now: String,
}

fn load(path: &str, nm: &mut Names) -> (Vec<Node>, Vec<Hist>, Vec<Moved>) {
    let data = std::fs::read(path).unwrap_or_default();
    let mut nodes: Vec<Node> = Vec::new();
    let mut hist = Vec::new();
    let mut moved = Vec::new();
    for line in data.split(|&c| c == b'\n') {
        let line = String::from_utf8_lossy(line);
        if line.starts_with("# eval") {
            nodes.clear();
            hist.clear();
            moved.clear();
            continue;
        }
        let p: Vec<&str> = line.split('\t').collect();
        let i = |k: usize| p.get(k).and_then(|x| x.parse::<i64>().ok()).unwrap_or(-1);
        let hx = |k: usize| p.get(k).and_then(|x| u64::from_str_radix(x, 16).ok()).unwrap_or(0);
        match p[0] {
            "N" => nodes.push(Node {
                rby: HashMap::new(),
                dst: HashMap::new(),
                id: i(1),
                op: p[2].to_owned(),
                unit: i(3) as u32,
                clean: p[4] == "Clean",
                parent: i(5),
                t: i(6).max(0),
                ord: i(12) as u32,
                text: p.get(13).unwrap_or(&"").to_string(),
                reads: Vec::new(),
                defs: Vec::new(),
                contribs: Vec::new(),
            }),
            "R" => {
                let kind = match p[2] {
                    "me" => b'm',
                    "before" => b'b',
                    "afterown" => b'a',
                    "end" => b'e',
                    "final" => b'f',
                    _ => b'v',
                };
                let to = if kind == b'e' {
                    p.get(7).and_then(|x| x.strip_prefix('U')).and_then(|x| x.parse().ok()).unwrap_or(-1)
                } else {
                    -1
                };
                let n = nodes.last_mut().unwrap();
                n.reads.push(Rd { t: i(1), kind, f: nm.id(unq(p[3])), by: i(4), to, incl: false, seen: hx(6),
                    step: p.get(8).and_then(|x| x.parse().ok()).unwrap_or(NONE) });
            }
            "F" => nodes.last_mut().unwrap().reads.push(Rd { t: i(1), kind: b'F', f: nm.id(unq(p[2])), by: i(3), to: i(4), incl: i(5) == 1, seen: 0, step: NONE }),
            "X" => nodes.last_mut().unwrap().reads.push(Rd { t: i(1), kind: b'X', f: nm.id(unq(p[2])), by: i(3), to: -1, incl: false, seen: 0, step: NONE }),
            "P" => nodes.last_mut().unwrap().reads.push(Rd { t: i(1), kind: b'P', f: 0, by: i(2), to: -1, incl: false, seen: 0, step: NONE }),
            "D" => {
                let f = nm.id(unq(p[2]));
                nodes.last_mut().unwrap().defs.push(Def { f, step: p.get(7).and_then(|x| x.parse().ok()).unwrap_or(NONE), rel: i(4) == 1, dg: hx(5) });
            }
            "C" => {
                let f = nm.id(unq(p[1]));
                nodes.last_mut().unwrap().contribs.push(f);
            }
            "H" => hist.push(Hist { node: i(1), op: p[2].to_owned(), run: i(4), first: p[8] == "-", same: p[8] == "1", kind: p[5].to_owned(), field: unq(p[6]).to_owned(), site: i(7), at: i(9), pass: i(12).max(1) as usize }),
            "L" => moved.push(Moved { pass: i(1) as usize, own: i(2) == 1, node: i(3), field: unq(p[4]).to_owned(), seen: p.get(6).unwrap_or(&"").to_string(), now: p.get(7).unwrap_or(&"").to_string() }),
            _ => {}
        }
    }
    (nodes, hist, moved)
}

fn index(nodes: &mut [Node]) {
    for n in nodes {
        for r in &n.reads {
            if matches!(r.kind, b'm' | b'b' | b'a') {
                let e = n.rby.entry(r.f).or_default();
                if !e.contains(&r.by) {
                    e.push(r.by);
                }
            }
        }
        for d in &n.defs {
            n.dst.insert(d.f, d.step);
        }
    }
}

fn ms(x: i64) -> f64 {
    x as f64 / 1e6
}

// ------------------------------------------------------------- 1. schedules

#[derive(Clone, Copy)]
struct Dep {
    t: i64,
    w: u32,
    f: F,
    free: bool, // predicted
    can: bool,  // a field's read: may be predicted
}
struct Graph {
    n: usize,
    t: Vec<i64>,
    op: Vec<String>,
    id: Vec<i64>,
    unit: Vec<u32>,
    text: Vec<String>,
    deps: Vec<Vec<Dep>>,
    prog: Vec<Option<(u32, i64)>>,
    pre: usize,
}

fn graph(nodes: &[Node], cost: i64) -> Graph {
    let ns: Vec<&Node> = nodes.iter().filter(|n| n.clean).collect();
    let ix: HashMap<i64, u32> = ns.iter().enumerate().map(|(i, n)| (n.id, i as u32)).collect();
    let ord: HashMap<i64, u32> = ns.iter().map(|n| (n.id, n.ord)).collect();
    let mut defs: HashMap<(u32, F), Vec<(u32, u32)>> = HashMap::new();
    let mut con: HashMap<(u32, F), Vec<(u32, u32)>> = HashMap::new();
    for (i, n) in ns.iter().enumerate() {
        for d in &n.defs {
            defs.entry((n.unit, d.f)).or_default().push((n.ord, i as u32));
        }
        let c: HashSet<F> = n.contribs.iter().copied().collect();
        for f in c {
            con.entry((n.unit, f)).or_default().push((n.ord, i as u32));
        }
    }
    let mut g = Graph { n: ns.len(), t: Vec::new(), op: Vec::new(), id: Vec::new(), unit: Vec::new(), text: Vec::new(), deps: Vec::new(), prog: vec![None; ns.len()], pre: 0 };
    for (i, n) in ns.iter().enumerate() {
        g.t.push(n.t + cost);
        g.op.push(n.op.clone());
        g.id.push(n.id);
        g.unit.push(n.unit);
        g.text.push(n.text.clone());
        if g.pre == 0 && n.text.contains("begin{document}") {
            g.pre = i;
        }
        let me = i as u32;
        let mut out = Vec::new();
        for r in &n.reads {
            let t = r.t.clamp(0, n.t);
            match r.kind {
                b'f' | b'v' => {}
                b'F' => {
                    if let Some(l) = con.get(&(n.unit, r.f)) {
                        let lo = ord.get(&r.by).map_or(0, |&o| o + 1);
                        let hi = ord.get(&r.to).copied().unwrap_or(n.ord) + u32::from(r.incl);
                        let (a, b) = (l.partition_point(|x| x.0 < lo), l.partition_point(|x| x.0 < hi));
                        for x in l.iter().take(b).skip(a) {
                            if x.1 != me {
                                out.push(Dep { t, w: x.1, f: r.f, free: false, can: false });
                            }
                        }
                    }
                }
                b'X' => {
                    if let Some(l) = con.get(&(n.unit, r.f)) {
                        let lo = ord.get(&r.by).map_or(0, |&o| o + 1);
                        if let Some(x) = l.get(l.partition_point(|x| x.0 < lo))
                            && x.1 != me
                        {
                            out.push(Dep { t, w: x.1, f: r.f, free: false, can: false });
                        }
                    }
                }
                b'P' => {
                    if let Some(&w) = ix.get(&r.by)
                        && w != me
                    {
                        out.push(Dep { t, w, f: NONE, free: false, can: false });
                        if ns[w as usize].parent == n.id && g.prog[w as usize].is_none_or(|p| p.1 > t) {
                            g.prog[w as usize] = Some((me, t));
                        }
                    }
                }
                k => {
                    let by = if k == b'e' {
                        defs.get(&(r.to as u32, r.f)).and_then(|l| l.last()).map(|x| x.1)
                    } else {
                        ix.get(&r.by).copied()
                    };
                    if let Some(w) = by
                        && w != me
                    {
                        out.push(Dep { t, w, f: r.f, free: false, can: true });
                    }
                }
            }
        }
        out.sort_by_key(|d| (d.t, d.w, d.f));
        out.dedup_by_key(|d| (d.t, d.w, d.f));
        g.deps.push(out);
    }
    g
}

impl Graph {
    /// The longest path with unbounded workers, runs stopping at a read not
    /// there yet. End times and, per node, the read each stall was for.
    fn span(&self) -> (i64, Vec<i64>, Vec<Vec<(usize, i64)>>, usize) {
        struct S<'a> {
            g: &'a Graph,
            end: Vec<i64>, // -1 unknown, -2 being evaluated
            marks: Vec<Vec<(i64, i64)>>,
            at: Vec<(i64, i64)>,
            st: Vec<Vec<(usize, i64)>>,
            cyc: usize,
        }
        impl S<'_> {
            fn prog(&mut self, w: usize, need: i64) -> Option<i64> {
                if self.end[w] == -2 {
                    let (c, o) = self.at[w];
                    return Some(c + (need - o).max(0));
                }
                self.ev(w)?;
                let m = &self.marks[w];
                let (o, c) = m[m.partition_point(|x| x.0 <= need).max(1) - 1];
                Some(c + need - o)
            }
            fn ev(&mut self, n: usize) -> Option<i64> {
                match self.end[n] {
                    -1 => {}
                    -2 => {
                        self.cyc += 1;
                        return None;
                    }
                    e => return Some(e),
                }
                self.end[n] = -2;
                let (mut cur, mut off) = (0i64, 0i64);
                self.marks[n].push((0, 0));
                let g = self.g;
                for (i, d) in g.deps[n].iter().enumerate() {
                    if d.free {
                        continue;
                    }
                    cur += d.t - off;
                    off = d.t;
                    self.at[n] = (cur, off);
                    let w = d.w as usize;
                    let a = match g.prog[n] {
                        Some((p, need)) if p == d.w => self.prog(w, need),
                        _ => self.ev(w),
                    };
                    if let Some(a) = a
                        && a > cur
                    {
                        self.st[n].push((i, a));
                        cur = a;
                        self.marks[n].push((off, cur));
                    }
                }
                let e = cur + g.t[n] - off;
                self.end[n] = e;
                Some(e)
            }
        }
        let mut s = S { g: self, end: vec![-1; self.n], marks: vec![Vec::new(); self.n], at: vec![(0, 0); self.n], st: vec![Vec::new(); self.n], cyc: 0 };
        for n in 0..self.n {
            s.ev(n);
        }
        (s.end.iter().copied().max().unwrap_or(0), s.end, s.st, s.cyc)
    }

    /// A list schedule on `p` workers, the earliest in the unbounded one
    /// first.
    fn list(&self, p: usize, prio: &[i64]) -> i64 {
        let deps: Vec<Vec<(i64, u32, i64)>> = (0..self.n)
            .map(|n| {
                let mut m: HashMap<u32, i64> = HashMap::new();
                for d in &self.deps[n] {
                    if !d.free {
                        let e = m.entry(d.w).or_insert(d.t);
                        *e = (*e).min(d.t);
                    }
                }
                let mut v: Vec<_> = m.into_iter().map(|(w, t)| (t, w, match self.prog[n] { Some((q, need)) if q == w => need, _ => -1 })).collect();
                v.sort_unstable();
                v
            })
            .collect();
        let mut done = vec![-1i64; self.n];
        let mut wait: Vec<Vec<u32>> = vec![Vec::new(); self.n];
        let (mut pos, mut off, mut run) = (vec![0usize; self.n], vec![0i64; self.n], vec![false; self.n]);
        let mut ready: BinaryHeap<Reverse<(i64, u32)>> = (0..self.n).map(|n| Reverse((prio[n], n as u32))).collect();
        let mut ev: BinaryHeap<Reverse<(i64, u32, i64)>> = BinaryHeap::new();
        let (mut free, mut now, mut fin) = (p, 0i64, 0usize);
        while fin < self.n {
            while free > 0 {
                let Some(Reverse((_, n))) = ready.pop() else { break };
                let nu = n as usize;
                if done[nu] >= 0 || run[nu] {
                    continue;
                }
                let mut stop = None;
                while pos[nu] < deps[nu].len() {
                    let (t, w, need) = deps[nu][pos[nu]];
                    let wu = w as usize;
                    if done[wu] >= 0 || (need >= 0 && off[wu] >= need && !run[wu]) {
                        pos[nu] += 1;
                        continue;
                    }
                    stop = Some((t, wu));
                    break;
                }
                if let Some((t, w)) = stop
                    && t <= off[nu]
                {
                    wait[w].push(n);
                    continue;
                }
                let to = stop.map_or(self.t[nu], |x| x.0);
                free -= 1;
                run[nu] = true;
                ev.push(Reverse((now + to - off[nu], n, to)));
            }
            let Some(Reverse((t, n, to))) = ev.pop() else {
                // (a cycle: the first in the text goes on)
                let Some((w, k)) = (0..self.n).flat_map(|w| wait[w].iter().map(move |&k| (w, k))).min_by_key(|x| x.1) else { break };
                wait[w].retain(|&x| x != k);
                pos[k as usize] += 1;
                ready.push(Reverse((prio[k as usize], k)));
                continue;
            };
            now = t;
            let nu = n as usize;
            off[nu] = to;
            run[nu] = false;
            free += 1;
            if to >= self.t[nu] {
                done[nu] = now;
                fin += 1;
            } else {
                ready.push(Reverse((prio[nu], n)));
            }
            for x in std::mem::take(&mut wait[nu]) {
                ready.push(Reverse((prio[x as usize], x)));
            }
        }
        now
    }
    fn row(&self, ps: &[usize]) -> Vec<f64> {
        let (l, end, _, _) = self.span();
        let prio: Vec<i64> = (0..self.n).map(|n| end[n] - self.t[n]).collect();
        let mut v: Vec<f64> = ps.iter().map(|&p| ms(self.list(p, &prio))).collect();
        v.push(ms(l));
        v
    }
    fn set(&mut self, mut f: impl FnMut(usize, &Dep) -> bool) {
        for n in 0..self.n {
            for i in 0..self.deps[n].len() {
                let d = self.deps[n][i];
                self.deps[n][i].free = d.can && f(n, &d);
            }
        }
    }
    /// One dependence a reader and definer, at its first read; a field's
    /// only where all are.
    fn compact(&self) -> Graph {
        let text: Vec<bool> = self.op.iter().map(|o| is_text(o)).collect();
        let deps = self
            .deps
            .iter()
            .enumerate()
            .map(|(n, d)| {
                let mut at: HashMap<u32, usize> = HashMap::new();
                let mut v: Vec<Dep> = Vec::new();
                for x in d {
                    match at.get(&x.w) {
                        Some(&i) => v[i].can &= x.can,
                        None => {
                            at.insert(x.w, v.len());
                            v.push(Dep { can: x.can && text[n] && text[x.w as usize], free: false, ..*x });
                        }
                    }
                }
                v
            })
            .collect();
        Graph { n: self.n, t: self.t.clone(), op: self.op.clone(), id: self.id.clone(), unit: self.unit.clone(), text: Vec::new(), deps, prog: self.prog.clone(), pre: self.pre }
    }
    /// The reads of the original that a set of the compact one's stands for.
    fn whole(&self, c: &Graph, s: &[(usize, usize)]) -> Vec<(usize, usize)> {
        s.iter()
            .flat_map(|&(n, i)| {
                let w = c.deps[n][i].w;
                (0..self.deps[n].len()).filter(move |&j| self.deps[n][j].w == w).map(move |j| (n, j))
            })
            .collect()
    }
    /// The reads predicted, in text order, so that every text run ends by
    /// `x`: one that would end later has the values it waits for longest
    /// predicted, one definer's after another's.
    fn cut_to(&mut self, x: i64) -> Vec<(usize, usize)> {
        for d in self.deps.iter_mut().flatten() {
            d.free = false;
        }
        let mut out = Vec::new();
        for _ in 0..200_000 {
            let (_, end, st, _) = self.span();
            let Some(n) = (0..self.n).find(|&n| end[n] > x && st[n].iter().any(|s| self.deps[n][s.0].can)) else { break };
            let i = st[n].iter().filter(|s| self.deps[n][s.0].can).max_by_key(|s| s.1).unwrap().0;
            self.deps[n][i].free = true;
            out.push((n, i));
        }
        out
    }
}

fn is_text(o: &str) -> bool {
    matches!(o, "exec" | "resume" | "pic")
}

fn cls(f: &str) -> &'static str {
    let starts = |p: &[&str]| p.iter().any(|x| f.starts_with(x));
    if starts(&["cs:b@"]) { "citation" }
    else if starts(&["cs:r@"]) { "ref" }
    else if starts(&["pages:", "pdf:"]) { "page" }
    else if starts(&["wfile:", "wstreams", "wunit"]) { "written file" }
    else if starts(&["cs:T1/", "cs:OT1", "cs:TU", "cs:OML", "cs:OMS", "cs:OMX", "cs:U/", "font", "fd", "hc:", "fam:", "fcodes", "cs:MT@font", "cs:glb@", "cs:S@", "cs:size@", "cs:f@", "cs:curr"]) { "font" }
    else if starts(&["cont:"]) { "continuation" }
    else if starts(&["vlist:", "skind"]) { "list end / scope" }
    else if starts(&["cs:if@", "toks:12", "cs:par", "param:everypar", "parshape", "box:35", "cs:@itemlabel", "cs:@svsec", "cs:@currenvir"]) { "paragraph protocol" }
    else if starts(&["cs:reserved@", "cs:@let@token", "cs:@tempa", "cs:@tempb", "cs:next"]) { "scratch" }
    else if starts(&["count:", "cs:c@", "cs:the", "cs:@currentlabel"]) { "counter" }
    else if starts(&["param:", "dimen:", "skip:"]) { "parameter" }
    else { "other" }
}

fn part1(g: &mut Graph, nm: &Names, quick: bool) -> Vec<(i64, String)> {
    let ps = [1usize, 2, 4, 8, 16];
    let show = |v: &[f64]| ps.iter().map(|p| format!("-j{p}")).chain(["inf".into()]).zip(v).map(|(p, x)| format!("{p} {x:.0}")).collect::<Vec<_>>().join("  ");
    let total: i64 = g.t.iter().sum();
    let mut by: HashMap<&str, i64> = HashMap::new();
    for n in 0..g.n {
        *by.entry(&g.op[n]).or_default() += g.t[n];
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by_key(|x| -x.1);
    println!("kept work {:.0} ms in {} nodes: {}", ms(total), g.n, by.iter().take(7).map(|x| format!("{} {:.0}", x.0, ms(x.1))).collect::<Vec<_>>().join(", "));
    g.set(|_, _| false);
    let none = g.row(&ps);
    let (_, _, _, cyc) = g.span();
    println!("ideal, true definers waited for:  {} (cycle edges dropped {cyc})", show(&none));
    let text: Vec<bool> = g.op.iter().map(|o| matches!(o.as_str(), "exec" | "resume" | "pic")).collect();
    g.set(|n, d| text[n] && text[d.w as usize]);
    let known = g.row(&ps);
    println!("ideal, text start states known:   {}", show(&known));
    g.set(|n, _| text[n]);
    let tp = g.row(&ps);
    println!("ideal, and what the text reads of the page layer: {}", show(&tp));
    g.set(|_, _| true);
    let all = g.row(&ps);
    println!("ideal, every field known:         {}", show(&all));
    let (pre, unit) = (g.pre, g.unit[g.pre]);
    let prew: i64 = (0..=pre).filter(|&n| g.unit[n] == unit).map(|n| g.t[n]).sum();
    println!("preamble: {:.0} ms of runs up to \\begin{{document}}", ms(prew));
    // what limits the schedule with every field known
    let mut big: Vec<_> = (0..g.n).map(|n| (g.t[n], n)).collect();
    big.sort_by_key(|x| Reverse(x.0));
    println!("longest runs: {}", big.iter().take(6).map(|&(t, n)| format!("{} {:.0} ms", g.op[n], ms(t))).collect::<Vec<_>>().join(", "));

    // the fewest text start states for a schedule within 10% of the one with
    // all of them known: every text run cut to end by x, for many x
    let mut co = g.compact();
    let mut picked = Vec::new();
    let (lo, hi) = (known[5] * 0.25, none[5]);
    let steps = if quick { 14 } else { 40 };
    let mut pts: Vec<(usize, usize, Vec<f64>, Vec<(usize, usize)>)> = Vec::new();
    for q in 0..=steps {
        let x = hi * (lo / hi).powf(f64::from(q) / f64::from(steps));
        let c = co.cut_to((x * 1e6) as i64);
        let r = co.row(&ps);
        let w = g.whole(&co, &c);
        let rd: HashSet<usize> = c.iter().map(|y| y.0).collect();
        pts.push((rd.len(), w.len(), r, w));
    }
    for (k, &p) in ps.iter().enumerate().skip(1) {
        let best = pts.iter().filter(|x| x.2[k] <= 1.10 * known[k]).min_by_key(|x| x.0);
        let Some((np, nr, r, w)) = best else {
            println!("-j{p}: none within 10% of {:.0} ms", known[k]);
            continue;
        };
        let fs: HashSet<F> = w.iter().map(|&(n, i)| g.deps[n][i].f).collect();
        println!("-j{p}: all text start states known {:.0} ms; within 10% ({:.0} ms) with {np} pieces' predicted ({nr} reads of {} fields) of {}", known[k], r[k], fs.len(), text.iter().filter(|&&t| t).count());
        if p == 8 {
            picked.clone_from(w);
        }
    }
    println!("what more predicted pieces buy (pieces: -j2/-j4/-j8/-j16/inf ms): {}", pts.iter().map(|x| format!("{}: {}", x.0, x.2[1..].iter().map(|v| format!("{v:.0}")).collect::<Vec<_>>().join("/"))).collect::<Vec<_>>().join("; "));
    // the whole start state predicted at k places, equal in the text's work
    // between them: what a skeleton that stops there gives
    let tw: Vec<usize> = (0..g.n).filter(|&n| text[n]).collect();
    let whole: i64 = tw.iter().map(|&n| g.t[n]).sum();
    println!("the whole start state known at k places of the text, equal work between them (k: -j2/-j4/-j8/-j16/inf ms; fields a place needs, mean):");
    for k in [1usize, 3, 7, 15, 31, 63, 127] {
        let mut at = Vec::new();
        let mut sum = 0;
        for &n in &tw {
            if sum >= whole * (at.len() as i64 + 1) / (k as i64 + 1) && at.len() < k {
                at.push(n);
            }
            sum += g.t[n];
        }
        let cut = |n: usize, w: usize| {
            let i = at.partition_point(|&p| p <= w);
            i < at.len() && at[i] <= n
        };
        let mut fields: Vec<HashSet<F>> = vec![HashSet::new(); at.len()];
        for n in 0..g.n {
            for d in &g.deps[n] {
                if d.can && text[n] && text[d.w as usize] {
                    let i = at.partition_point(|&p| p <= d.w as usize);
                    let j = at.partition_point(|&p| p <= n);
                    for f in fields.iter_mut().take(j).skip(i) {
                        f.insert(d.f);
                    }
                }
            }
        }
        g.set(|n, d| text[n] && text[d.w as usize] && cut(n, d.w as usize));
        let r = g.row(&ps);
        g.set(|n, d| text[n] && cut(n, d.w as usize));
        let q = g.row(&ps);
        let show = |r: &[f64]| r[1..].iter().map(|v| format!("{v:.0}")).collect::<Vec<_>>().join("/");
        println!("  {}: {}; the page layer's values too: {} ({})", at.len(), show(&r), show(&q), fields.iter().map(HashSet::len).sum::<usize>() / at.len().max(1));
    }
    // the predictions near -j8's ideal, ranked by what leaving one piece's out
    // costs, and by field
    g.set(|_, _| false);
    for &(n, i) in &picked {
        g.deps[n][i].free = true;
    }
    let full = g.span().0;
    let mut rd: Vec<usize> = picked.iter().map(|x| x.0).collect();
    rd.dedup();
    rd.sort_unstable();
    rd.dedup();
    let mut rank = Vec::new();
    for &n in rd.iter().take(600) {
        let mine: Vec<usize> = picked.iter().filter(|x| x.0 == n).map(|x| x.1).collect();
        for &i in &mine {
            g.deps[n][i].free = false;
        }
        let l = g.span().0;
        for &i in &mine {
            g.deps[n][i].free = true;
        }
        rank.push((l - full, n, mine));
    }
    rank.sort_by_key(|x| Reverse(x.0));
    println!("ranked predictions for -j8 (ms lost if that piece's are left out | reader | field<-definer):");
    let mut listed = Vec::new();
    for (l, n, mine) in rank.iter().take(if quick { 12 } else { 25 }) {
        let mut fs: Vec<String> = mine.iter().map(|&i| format!("{}<-{}", nm.v[g.deps[*n][i].f as usize], g.id[g.deps[*n][i].w as usize])).collect();
        fs.dedup();
        let m = fs.len();
        fs.truncate(6);
        println!("  {:7.1} | {} {} | {}{}", ms(*l), g.op[*n], g.id[*n], fs.join(" "), if m > 6 { format!(" +{}", m - 6) } else { String::new() });
        listed.push((*l, fs.join(" ")));
    }
    let mut byf: HashMap<F, usize> = HashMap::new();
    for &(n, i) in &picked {
        *byf.entry(g.deps[n][i].f).or_default() += 1;
    }
    let mut byf: Vec<_> = byf.into_iter().collect();
    byf.sort_by_key(|x| Reverse(x.1));
    println!("  their fields: {}", byf.iter().take(30).map(|(f, c)| format!("{} x{c}", nm.v[*f as usize])).collect::<Vec<_>>().join(", "));

    // the fields the whole document needs: from all known, one field after
    // another left out while the longest path stays within 10%
    let mut cnt: HashMap<F, usize> = HashMap::new();
    for n in 0..g.n {
        for d in &g.deps[n] {
            if d.can && text[n] && text[d.w as usize] {
                *cnt.entry(d.f).or_default() += 1;
            }
        }
    }
    let mut fs: Vec<(usize, F)> = cnt.iter().map(|(&f, &c)| (c, f)).collect();
    fs.sort_unstable();
    let target = 1.10 * known[3];
    let ok = |g: &Graph| {
        let (l, end, _, _) = g.span();
        if ms(l) > target {
            return false;
        }
        let prio: Vec<i64> = (0..g.n).map(|n| end[n] - g.t[n]).collect();
        ms(g.list(8, &prio)) <= target
    };
    let mut need: HashSet<F> = fs.iter().map(|x| x.1).collect();
    let mut stack = vec![fs.iter().map(|x| x.1).collect::<Vec<F>>()];
    let mut tries = 0;
    while let Some(b) = stack.pop() {
        if b.is_empty() || tries > if quick { 150 } else { 1500 } {
            continue;
        }
        tries += 1;
        for f in &b {
            need.remove(f);
        }
        g.set(|n, d| text[n] && text[d.w as usize] && need.contains(&d.f));
        if ok(g) {
            continue;
        }
        need.extend(b.iter().copied());
        if b.len() > 1 {
            let (x, y) = b.split_at(b.len() / 2);
            stack.push(y.to_vec());
            stack.push(x.to_vec());
        }
    }
    let mut cost = Vec::new();
    g.set(|n, d| text[n] && text[d.w as usize] && need.contains(&d.f));
    let base = g.span().0;
    for &f in need.iter().take(400) {
        g.set(|n, d| text[n] && text[d.w as usize] && need.contains(&d.f) && d.f != f);
        cost.push((g.span().0 - base, f));
    }
    cost.sort_by_key(|x| Reverse(x.0));
    println!("the fields that must be known everywhere for -j8 within 10% ({} of {}): ms lost without each", need.len(), fs.len());
    println!("  {}", cost.iter().take(60).map(|(l, f)| format!("{} {:.0} ({} reads)", nm.v[*f as usize], ms(*l), cnt[f])).collect::<Vec<_>>().join(", "));
    // each class of field alone left out
    let mut cl: HashMap<&str, Vec<F>> = HashMap::new();
    for &(_, f) in &fs {
        cl.entry(cls(&nm.v[f as usize])).or_default().push(f);
    }
    let mut lost: Vec<(i64, &str, usize)> = Vec::new();
    g.set(|n, d| text[n] && text[d.w as usize]);
    let b0 = g.span().0;
    for (c, v) in &cl {
        let v: HashSet<F> = v.iter().copied().collect();
        g.set(|n, d| text[n] && text[d.w as usize] && !v.contains(&d.f));
        lost.push((g.span().0 - b0, c, v.len()));
    }
    lost.sort_by_key(|x| Reverse(x.0));
    println!("a class of fields not known, all others known, adds: {}", lost.iter().map(|x| format!("{} {:.0} ms", x.1, ms(x.0))).collect::<Vec<_>>().join(", "));
    g.set(|_, _| false);
    // (what is predicted for -j8, by field name and definer, for the slices)
    picked.iter().map(|&(n, i)| (g.id[g.deps[n][i].w as usize], nm.v[g.deps[n][i].f as usize].clone())).collect()
}

// ----------------------------------------------------- 1b. the loop-back

/// What a value read back is, by the field a text run was asked again for:
/// a page number, something the text alone decides, or both.
fn value_class(f: &str, text: &str, pass: usize) -> &'static str {
    let asks = ["pageref", "vref", "Vref"].iter().any(|x| text.contains(x));
    if f.starts_with("cs:b@") || f.contains(".bbl") || f.contains("cite") || f.contains("cs:abx@") || f.contains("blx") {
        "citation label / bibliography"
    } else if f.contains("lastpage") || f.contains("abspage") || f.contains("LastPage") || f.contains("otpages") || f.contains("NumPages") {
        "last page number"
    } else if f.starts_with("cs:r@") {
        if pass > 2 { "label's page moved" } else if asks { "label number and page" } else { "label number" }
    } else if [".toc", ".lof", ".lot"].iter().any(|x| f.contains(x)) {
        "contents lines (text and pages)"
    } else if f.contains(".out") || f.contains("bookmark") {
        "bookmarks (no page in them)"
    } else {
        "other"
    }
}
fn of_text(c: &str) -> bool {
    matches!(c, "citation label / bibliography" | "label number" | "bookmarks (no page in them)")
}

/// The schedule with the passes in: each pass's runs (a node's last in it)
/// after the pass before, a pass's readers known only at its end.
fn passes(nodes: &[Node], hist: &[Hist], moved: &[Moved], edit: bool) {
    let np = hist.iter().map(|h| h.pass).max().unwrap_or(1);
    let byid: HashMap<i64, &Node> = nodes.iter().filter(|n| n.clean).map(|n| (n.id, n)).collect();
    println!("-- 1b. the loop-back passes ({np}), after the -j1 build's commits");
    let backs = |o: &str| matches!(o, "files" | "readback" | "toolnode" | "kick" | "mark");
    let mut mv: HashMap<(usize, i64), Vec<&'static str>> = HashMap::new();
    for m in moved.iter().filter(|m| !m.own) {
        let t = byid.get(&m.node).map_or("", |n| n.text.as_str());
        let c = value_class(&m.field, t, m.pass);
        if c != "other" {
            mv.entry((m.pass, m.node)).or_default().push(c);
        }
        let _ = (&m.seen, &m.now);
    }
    // each commit's root in its pass: the read-back values behind it
    let mut order: Vec<usize> = (0..hist.len()).collect();
    order.sort_by_key(|&i| hist[i].at);
    let mut last: HashMap<i64, usize> = HashMap::new();
    let mut root: HashMap<usize, HashSet<&'static str>> = HashMap::new();
    let mut lost: HashMap<String, i64> = HashMap::new();
    let mut runs: Vec<HashMap<i64, (i64, HashSet<&'static str>)>> = vec![HashMap::new(); np + 1];
    let mut top: HashMap<(usize, String, String), (usize, i64)> = HashMap::new();
    for &i in &order {
        let h = &hist[i];
        let up = last.get(&h.site).copied().filter(|&j| hist[j].pass == h.pass && j != i);
        // (the edge from the files into the text: its field says what was
        // read back; past it, the run that made this one run says)
        let t = byid.get(&h.node).map_or("", |n| n.text.as_str());
        let mut cs: HashSet<&'static str> = mv.get(&(h.pass, h.node)).cloned().unwrap_or_default().into_iter().collect();
        if h.pass > 1 && !backs(&h.op) {
            let from = up.map(|j| hist[j].op.as_str());
            let c = value_class(&h.field, t, h.pass);
            if cs.is_empty() && c != "other" {
                cs.insert(c);
            } else if cs.is_empty() && from.is_some_and(|o| !backs(o)) {
                cs.clone_from(&root[&up.unwrap()]);
            }
            if cs.is_empty() {
                *lost.entry(format!("{} {} <- {}", h.kind, h.field, from.unwrap_or("-"))).or_default() += h.run;
                cs.insert("other");
            }
        }
        root.insert(i, cs.clone());
        last.insert(h.node, i);
        let e = runs[h.pass].entry(h.node).or_default();
        e.0 = h.run;
        if backs(&h.op) {
            e.1.insert("the files' own nodes");
        }
        e.1.extend(cs);
        let mine = mv.get(&(h.pass, h.node));
        if h.pass > 1 {
            let why = if mine.is_some() { "read-back".to_owned() } else { format!("{} {}", h.kind, h.field) };
            let tx = byid.get(&h.node).map_or("(gone)".to_owned(), |n| n.text.chars().take(48).collect());
            let e = top.entry((h.pass, format!("{} {} {tx}", h.op, h.node), why)).or_default();
            e.0 += 1;
            e.1 += h.run;
        }
    }
    for (p, r) in runs.iter().enumerate().skip(1) {
        let mut by: HashMap<String, (usize, i64)> = HashMap::new();
        for (n, (t, c)) in r {
            let mut c: Vec<_> = c.iter().copied().collect();
            c.sort_unstable();
            let e = by.entry(if p == 1 { byid.get(n).map_or("gone", |x| x.op.as_str()).to_owned() } else { c.join(" + ") }).or_default();
            e.0 += 1;
            e.1 += t;
        }
        let mut by: Vec<_> = by.into_iter().collect();
        by.sort_by_key(|x| Reverse(x.1.1));
        println!("  pass {p}: {} nodes run, {:.0} ms (their last runs): {}", r.len(), ms(r.values().map(|x| x.0).sum()), by.iter().take(9).map(|(k, v)| format!("{k}: {} runs {:.0} ms", v.0, ms(v.1))).collect::<Vec<_>>().join("; "));
    }
    let mut tv: Vec<_> = top.into_iter().collect();
    tv.sort_by_key(|x| Reverse(x.1.1));
    println!("  the runs of the passes after the first, by node and what woke them:");
    for ((p, n, w), (c, t)) in tv.iter().take(24) {
        println!("    pass {p} {:7.1} ms x{c} {n} | {}", ms(*t), w.chars().take(70).collect::<String>());
    }
    let mut fv: HashMap<String, (usize, i64)> = HashMap::new();
    for ((_, _, w), (c, t)) in &tv {
        let e = fv.entry(w.clone()).or_default();
        e.0 += c;
        e.1 += t;
    }
    let mut fv: Vec<_> = fv.into_iter().collect();
    fv.sort_by_key(|x| Reverse(x.1.1));
    println!("  by what woke them: {}", fv.iter().take(14).map(|(w, (c, t))| format!("{} {:.0} ms/{c}", w.chars().take(50).collect::<String>(), ms(*t))).collect::<Vec<_>>().join(", "));

    let mut lv: Vec<_> = lost.into_iter().collect();
    lv.sort_by_key(|x| Reverse(x.1));
    println!("  not put down to a value read back: {}", lv.iter().take(12).map(|(w, t)| format!("{w} {:.0} ms", ms(*t))).collect::<Vec<_>>().join(", "));
    // the schedules: pass after pass
    let ps = [1usize, 2, 4, 8, 16];
    let mut full = graph(nodes, 0);
    let text: Vec<bool> = full.op.iter().map(|o| matches!(o.as_str(), "exec" | "resume" | "pic")).collect();
    let tt = full.t.clone();
    let deps = full.deps.clone();
    let hop = |c: &str| matches!(c, "other" | "the files' own nodes");
    for (what, keep) in [
        ("no read-back value predicted", 0u8),
        ("those of the text predicted, the pages not", 1),
        ("all predicted", 2),
    ] {
        for known in [false, true] {
            let mut sum = vec![0f64; 6];
            let mut per = Vec::new();
            for p in 1..=np {
                // (a node's run in the pass; with a value predicted it does
                // not run again, its first run is its last, as long)
                let in_p = |n: usize| -> i64 {
                    let id = full.id[n];
                    let again = |q: usize| runs[q].get(&id).filter(|x| q == 1 || !(keep == 2 && !x.1.iter().all(|c| hop(c))) && !(keep == 1 && x.1.iter().all(|c| of_text(c))));
                    if p == 1 {
                        // (the length its predicted reads give it)
                        let l = (1..=np).rev().find_map(|q| runs[q].get(&id));
                        match (keep, runs[1].get(&id)) {
                            (0, x) => x.map_or(0, |x| x.0),
                            (_, _) => l.map_or(if edit { 0 } else { tt[n] }, |x| x.0),
                        }
                    } else {
                        again(p).map_or(0, |x| x.0)
                    }
                };
                let t: Vec<i64> = (0..full.n).map(in_p).collect();
                if t.iter().all(|&x| x == 0) {
                    continue;
                }
                let mut d = deps.clone();
                for n in 0..full.n {
                    let l = if tt[n] > 0 { t[n] as f64 / tt[n] as f64 } else { 0.0 };
                    d[n].retain(|x| t[n] > 0 && t[x.w as usize] > 0);
                    for x in &mut d[n] {
                        x.t = ((x.t as f64 * l) as i64).min(t[n]);
                    }
                }
                let mut g = Graph { n: full.n, t: t.clone(), op: full.op.clone(), id: full.id.clone(), unit: full.unit.clone(), text: Vec::new(), deps: d, prog: full.prog.clone(), pre: full.pre };
                for n in 0..g.n {
                    if t[n] == 0 || g.prog[n].is_some_and(|(q, _)| t[q as usize] == 0) {
                        g.prog[n] = None;
                    }
                }
                if known {
                    g.set(|n, d| text[n] && text[d.w as usize]);
                }
                let r = g.row(&ps);
                per.push(format!("{:.0}", r[3]));
                for (a, b) in sum.iter_mut().zip(&r) {
                    *a += b;
                }
            }
            println!("  {what}; text start states {}: {} (-j8 by pass: {})", if known { "known" } else { "waited for" }, ps.iter().map(|p| format!("-j{p}")).chain(["inf".into()]).zip(&sum).map(|(p, x)| format!("{p} {x:.0}")).collect::<Vec<_>>().join("  "), per.join(" + "));
        }
    }
    full.t = tt;
}

/// An edit's evaluation: the nodes it ran, each pass's, as a schedule, and
/// what of it moved nothing.
fn edit(path: &str) {
    let mut nm = Names::default();
    let (nodes, hist, moved) = load(path, &mut nm);
    let mut ran: HashMap<i64, (usize, i64, bool, String)> = HashMap::new();
    for h in &hist {
        let e = ran.entry(h.node).or_insert((0, 0, true, h.op.clone()));
        e.0 += 1;
        e.1 += h.run;
        e.2 &= h.same;
    }
    let mut by: HashMap<&str, [i64; 4]> = HashMap::new();
    for (n, t, same, op) in ran.values() {
        let e = by.entry(op).or_default();
        e[0] += 1;
        e[1] += *n as i64;
        e[2] += t;
        e[3] += if *same { *t } else { 0 };
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by_key(|x| Reverse(x.1[2]));
    println!("{} nodes ran, {} commits, {:.1} ms: {}", ran.len(), hist.len(), ms(hist.iter().map(|h| h.run).sum()), by.iter().map(|(o, e)| format!("{o} {} nodes {} runs {:.1} ms ({:.1} of nodes that came out the same)", e[0], e[1], ms(e[2]), ms(e[3]))).collect::<Vec<_>>().join("; "));
    passes(&nodes, &hist, &moved, true);
}

// ------------------------------------------------------------- 2. the steps

struct Tr {
    base: usize,
    n: usize,
    ext: Vec<(u32, u32)>,
    writers: HashMap<u32, u32>,
    nest: Vec<u32>,
    conds: Vec<u32>,
    lev: Vec<u32>,
    mode: u32,
    lists: HashMap<u32, (u32, u32, Vec<u32>)>,
}
struct Steps {
    kind: Vec<u8>,
    tok: Vec<u32>,
    src: Vec<u32>,  // global
    par: Vec<u32>,  // global, NONE at the command level
    own: Vec<u32>,
    dep_at: Vec<u64>,
    dep: Vec<u32>,
    close: HashMap<u32, Vec<u32>>,
    tr: HashMap<i64, Tr>,
    order: Vec<i64>,
    untraced: Vec<i64>, // pseudo steps after the last
    n: usize,
    toks: HashMap<u32, String>,
    over: u32,
    unresolved: [usize; 2],
    /// Steps of a first use (a font loaded, a size's families set up): what
    /// they define is the same whoever asks first, so a reader does not
    /// need the one that did ([`Steps::first_uses`]).
    fu: Vec<bool>,
}

const FIRST: [&str; 14] = ["define@newfont", "extract@font", "try@load@fontshape", "glb@settings", "check@mathfonts", "getanddefine@fonts", "install@mathalphabet",
    "MT@setupfont", "MT@split@name", "select@group", "use@mathgroup", "init@series@setup", "__um_switchto_literal:", "math@fonts"];

const PACK: u8 = 250;
const FIN: u8 = 252;
const CALLS: std::ops::RangeInclusive<u8> = 111..=114;
fn ahead(k: u8) -> bool {
    matches!(k, 10 | 11 | 12 | 16 | 39 | 64 | 65 | 68 | 250..=252)
}
fn chars(k: u8) -> bool {
    matches!(k, 10 | 11 | 12 | 16 | 64 | 65 | 68)
}

fn steps(dir: &str, nodes: &[Node], nm: &mut Names) -> Steps {
    let mut toks = HashMap::new();
    let mut fmap: HashMap<u32, F> = HashMap::new();
    let mut over = 0;
    for l in String::from_utf8_lossy(&std::fs::read(format!("{dir}/tr.names")).unwrap_or_default()).split('\n') {
        let p: Vec<&str> = l.splitn(3, '\t').collect();
        match p[0] {
            "T" if p.len() == 3 => {
                toks.insert(p[1].parse().unwrap_or(0), p[2].to_owned());
            }
            "F" if p.len() == 3 => {
                fmap.insert(p[1].parse().unwrap_or(0), nm.id(p[2]));
            }
            "O" => over = p[1].parse().unwrap_or(0),
            _ => {}
        }
    }
    let data = std::fs::read(format!("{dir}/tr.slice")).unwrap_or_default();
    let u = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let q = |at: usize| u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
    // where each node's trace is
    let mut at: HashMap<i64, usize> = HashMap::new();
    let mut i = 0;
    while i + 16 <= data.len() {
        at.insert(q(i) as i64, i + 16);
        i += 16 + q(i + 8) as usize;
    }
    let mut s = Steps { kind: Vec::new(), tok: Vec::new(), src: Vec::new(), par: Vec::new(), own: Vec::new(), dep_at: vec![0], dep: Vec::new(), close: HashMap::new(), tr: HashMap::new(), order: Vec::new(), untraced: Vec::new(), n: 0, toks, over, unresolved: [0; 2], fu: Vec::new() };
    let clean: Vec<&Node> = nodes.iter().filter(|n| n.clean).collect();
    let byid: HashMap<i64, &Node> = clean.iter().map(|n| (n.id, *n)).collect();
    s.n = clean.iter().filter_map(|n| at.get(&n.id)).map(|&a| u(a) as usize).sum();
    let mut pseudo: HashMap<i64, u32> = HashMap::new();
    let mut cutter: HashMap<i64, i64> = HashMap::new();
    let special = |nm: &Names, f: F| nm.v[f as usize].clone();
    for nd in &clean {
        let Some(&a) = at.get(&nd.id) else { continue };
        let n = u(a) as usize;
        let base = s.kind.len();
        let mut p = a + 4;
        s.kind.extend_from_slice(&data[p..p + n]);
        p += n;
        let mut col = |p: &mut usize| -> Vec<u32> {
            let v = (0..n).map(|k| u(*p + 4 * k)).collect();
            *p += 4 * n;
            v
        };
        let (tok, src, cond, par, own) = (col(&mut p), col(&mut p), col(&mut p), col(&mut p), col(&mut p));
        let list = |p: &mut usize| -> Vec<u32> {
            let m = u(*p) as usize;
            let v = (0..m).map(|k| u(*p + 4 + 4 * k)).collect();
            *p += 4 + 4 * m;
            v
        };
        let pairs = |v: Vec<u32>| v.chunks_exact(2).map(|c| (c[0], c[1])).collect::<Vec<_>>();
        let deps = pairs(list(&mut p));
        let close = pairs(list(&mut p));
        let ext: Vec<(u32, u32)> = pairs(list(&mut p)).into_iter().map(|(k, x)| (k, if k == 0 { fmap[&x] } else { x })).collect();
        let writers = pairs(list(&mut p)).into_iter().map(|(f, x)| (fmap[&f], x)).collect();
        let (nest, conds, lev) = (list(&mut p), list(&mut p), list(&mut p));
        let mode = u(p);
        let nl = u(p + 4) as usize;
        p += 8;
        let mut lists = HashMap::new();
        for _ in 0..nl {
            let (lid, last, kind) = (u(p), u(p + 4), u(p + 8));
            p += 12;
            lists.insert(lid, (last, kind, list(&mut p)));
        }
        let tr = Tr { base, n, ext, writers, nest, conds, lev, mode, lists };
        s.tr.insert(nd.id, tr);
        s.order.push(nd.id);
        if nd.op == "resume" {
            for (f, by) in &nd.rby {
                if nm.v[*f as usize].starts_with("cont:")
                    && let Some(&b) = by.iter().find(|&&b| b >= 0)
                {
                    cutter.insert(nd.id, b);
                }
            }
        }
        let ntot = s.n;
        // a step of node m, or what it stands for if that came from before it
        fn chase(s: &Steps, byid: &HashMap<i64, &Node>, cutter: &HashMap<i64, i64>, nm: &Names, pseudo: &mut HashMap<i64, u32>, un: &mut Vec<i64>, m: i64, d: u32, whole: bool, out: &mut Vec<u32>, depth: usize, ntot: usize) -> bool {
            if d == NONE || depth > 400 {
                return d == NONE;
            }
            let t = &s.tr[&m];
            if d < EXT {
                out.push(t.base as u32 + d);
                return true;
            }
            let (k, x) = t.ext[(d - EXT) as usize];
            if k == 0 {
                return field(s, byid, cutter, nm, pseudo, un, m, x, out, depth + 1, ntot);
            }
            let Some(&c) = cutter.get(&m) else { return false };
            let Some(ct) = s.tr.get(&c) else { return false };
            let ds: Vec<u32> = match k {
                1 => ct.nest.get(x as usize).copied().into_iter().collect(),
                2 => ct.conds.get(x as usize).copied().into_iter().collect(),
                3 => ct.lev.get(x as usize).copied().into_iter().collect(),
                4 => vec![ct.mode],
                _ => match ct.lists.get(&x) {
                    Some(l) if whole => l.2.clone(),
                    Some(l) => vec![l.0],
                    None => vec![],
                },
            };
            for d in ds {
                chase(s, byid, cutter, nm, pseudo, un, c, d, whole, out, depth + 1, ntot);
            }
            true
        }
        fn defstep(s: &Steps, byid: &HashMap<i64, &Node>, nm: &Names, m: i64, f: F) -> u32 {
            let t = &s.tr[&m];
            let st = byid[&m].dst.get(&f).copied().unwrap_or(NONE);
            if (st as usize) < t.n {
                return st;
            }
            let fin = (0..t.n).rev().take(64).find(|&i| s.kind[t.base + i] == FIN).unwrap_or(t.n - 1) as u32;
            let l0 = t.lists.get(&0);
            match nm.v[f as usize].as_str() {
                "vlist:last" => l0.map_or(fin, |l| l.1),
                "vlist:pd" | "vlist:sf" | "vlist:since" => l0.map_or(fin, |l| l.0),
                "skind" => t.nest.last().copied().unwrap_or(fin),
                "condstack" => t.conds.last().copied().unwrap_or(fin),
                _ => t.writers.get(&f).copied().unwrap_or(fin),
            }
        }
        #[allow(clippy::too_many_arguments)]
        fn field(s: &Steps, byid: &HashMap<i64, &Node>, cutter: &HashMap<i64, i64>, nm: &Names, pseudo: &mut HashMap<i64, u32>, un: &mut Vec<i64>, m: i64, f: F, out: &mut Vec<u32>, depth: usize, ntot: usize) -> bool {
            let nd = byid[&m];
            let mut hit = false;
            for &by in nd.rby.get(&f).map_or(&[][..], Vec::as_slice) {
                hit = true;
                if by < 0 || by == m {
                    continue;
                }
                if s.tr.contains_key(&by) {
                    let d = defstep(s, byid, nm, by, f);
                    chase(s, byid, cutter, nm, pseudo, un, by, d, false, out, depth + 1, ntot);
                } else {
                    let k = *pseudo.entry(by).or_insert_with(|| {
                        un.push(by);
                        (ntot + un.len() - 1) as u32
                    });
                    out.push(k);
                }
            }
            if hit {
                return true;
            }
            // (carried: the run that was cut wrote it, or carried it)
            let mut c = m;
            for _ in 0..400 {
                let Some(&k) = cutter.get(&c) else { return false };
                let Some(t) = s.tr.get(&k) else { return false };
                if let Some(&d) = t.writers.get(&f) {
                    return chase(s, byid, cutter, nm, pseudo, un, k, d, false, out, depth + 1, ntot);
                }
                if byid[&k].rby.contains_key(&f) {
                    return field(s, byid, cutter, nm, pseudo, un, k, f, out, depth + 1, ntot);
                }
                c = k;
            }
            false
        }
        let me = nd.id;
        let mut un = std::mem::take(&mut s.untraced);
        let nx = s.tr[&me].ext.len();
        let mut res: Vec<[Option<Vec<u32>>; 2]> = (0..nx).map(|_| [None, None]).collect();
        let (mut miss, mut allx) = (0, 0);
        let mut pr: Vec<(u32, u32)> = Vec::with_capacity(deps.len() + 2 * n);
        let g = |x: u32| if x == NONE { NONE } else { base as u32 + x };
        for i in 0..n {
            // (src is a step, or from the cut run's levels: a root here)
            let sr = src[i];
            s.src.push(if sr < EXT { g(sr) } else { NONE });
            s.par.push(if par[i] == NONE || par[i] == 0 { NONE } else { g(par[i]) });
            s.tok.push(tok[i]);
            s.own.push(own[i].saturating_sub(over));
        }
        let mut push = |s: &Steps, un: &mut Vec<i64>, a: u32, d: u32, pr: &mut Vec<(u32, u32)>| {
            if d == NONE {
                return;
            }
            if d < EXT {
                pr.push((base as u32 + a, base as u32 + d));
                return;
            }
            let w = usize::from(s.kind[base + a as usize] == PACK);
            let i = (d - EXT) as usize;
            if res[i][w].is_none() {
                let mut out = Vec::new();
                allx += 1;
                if !chase(s, &byid, &cutter, nm, &mut pseudo, un, me, d, w == 1, &mut out, 0, ntot) {
                    miss += 1;
                }
                out.sort_unstable();
                out.dedup();
                res[i][w] = Some(out);
            }
            pr.extend(res[i][w].as_ref().unwrap().iter().map(|&x| (base as u32 + a, x)));
        };
        for &(a, d) in &deps {
            push(&s, &mut un, a, d, &mut pr);
        }
        for i in 0..n {
            push(&s, &mut un, i as u32, cond[i], &mut pr);
        }
        // the engine reads made at a step
        let mut done: HashSet<(u32, F)> = HashSet::new();
        for r in &nd.reads {
            if matches!(r.kind, b'm' | b'b' | b'a') && (r.step as usize) < n && r.by >= 0 && !special(nm, r.f).starts_with("cont:") && done.insert((r.step, r.f)) {
                let mut out = Vec::new();
                field(&s, &byid, &cutter, nm, &mut pseudo, &mut un, me, r.f, &mut out, 0, ntot);
                pr.extend(out.into_iter().map(|x| (base as u32 + r.step, x)));
            }
        }
        s.untraced = un;
        s.unresolved[0] += miss;
        s.unresolved[1] += allx;
        pr.sort_unstable();
        pr.dedup();
        let mut k = 0;
        for i in 0..n {
            while k < pr.len() && pr[k].0 as usize == base + i {
                if pr[k].1 as usize != base + i {
                    s.dep.push(pr[k].1);
                }
                k += 1;
            }
            s.dep_at.push(s.dep.len() as u64);
        }
        for (o, c) in close {
            if o < EXT {
                s.close.entry(g(o)).or_default().push(g(c));
            }
        }
    }
    s
}

impl Steps {
    fn first_uses(&mut self) {
        let names: HashSet<u32> = self.toks.iter().filter(|(_, v)| FIRST.contains(&v.trim_end())).map(|(&k, _)| k).collect();
        let mut fu = vec![false; self.n + self.untraced.len()];
        for i in 0..self.n {
            let up = |x: u32| x != NONE && (x as usize) < i && fu[x as usize];
            fu[i] = matches!(self.kind[i], 77 | 78 | 86 | 88) || CALLS.contains(&self.kind[i]) && names.contains(&self.tok[i]) || up(self.src[i]) || up(self.par[i]);
        }
        self.fu = fu;
    }
    fn deps(&self, i: usize) -> &[u32] {
        if i >= self.n { &[] } else { &self.dep[self.dep_at[i] as usize..self.dep_at[i + 1] as usize] }
    }
    fn name(&self, i: usize) -> &str {
        self.toks.get(&self.tok[i]).map_or("?", String::as_str)
    }
    /// The steps nested in step `i`: `i + 1 .. inside(i)`.
    fn inside(&self, i: usize) -> usize {
        let mut j = i + 1;
        while j < self.n && self.par[j] != NONE && self.par[j] as usize >= i {
            j += 1;
        }
        j
    }
    /// The steps the seeds depend on. `calls`: every conditional a macro of
    /// the slice reads itself is in it too, whatever it decided.
    fn slice(&self, seeds: &[u32], ifs: Option<&HashMap<u32, Vec<u32>>>, rel: bool) -> Vec<bool> {
        let mut on = vec![false; self.n + self.untraced.len()];
        let mut st: Vec<u32> = seeds.iter().copied().filter(|&d| !(rel && self.fu[d as usize])).collect();
        while let Some(x) = st.pop() {
            let i = x as usize;
            if on[i] {
                continue;
            }
            on[i] = true;
            if i >= self.n {
                continue;
            }
            st.extend(self.deps(i).iter().copied().filter(|&d| !on[d as usize] && !(rel && self.fu[d as usize])));
            if !ahead(self.kind[i]) {
                for j in i + 1..self.inside(i) {
                    if self.par[j] == x && self.kind[j] != PACK {
                        st.push(j as u32);
                    }
                }
            }
            if let Some(c) = self.close.get(&x) {
                st.extend(c);
            }
            if let Some(f) = ifs
                && let Some(c) = f.get(&x)
            {
                st.extend(c);
            }
        }
        on
    }
    fn time(&self, on: &[bool], r: &std::ops::Range<usize>) -> i64 {
        r.clone().filter(|&i| on[i]).map(|i| i64::from(self.own[i])).sum()
    }
}

struct Rule {
    para: bool,
    inline: bool,
    publish: bool,
    lines: bool,
    chars: bool,
    math: bool,
    boxes: bool,
    pics: bool,
    groups: bool,
    macros: Option<HashSet<String>>,
    /// A value wrong this many pieces ago is right again (the skeleton
    /// goes on from settled values).
    near: usize,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = a[1].clone();
    let opt = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).cloned();
    let quick = a.iter().any(|x| x == "--quick");
    if a.iter().any(|x| x == "--edit") {
        std::thread::Builder::new().stack_size(16 << 30).spawn(move || edit(&dir)).unwrap().join().unwrap();
        return;
    }
    let only = a.iter().any(|x| x == "--slices");
    let (l, ru, c) = (opt("--learn"), opt("--rules"), opt("--commit"));
    std::thread::Builder::new().stack_size(16 << 30).spawn(move || run(&dir, l, ru, c, quick, only)).unwrap().join().unwrap();
}

fn run(dir: &str, learn: Option<String>, rules: Option<String>, commit: Option<String>, quick: bool, only: bool) {
    let mut nm = Names::default();
    let (nodes, hist, moved) = load(&format!("{dir}/dag"), &mut nm);
    println!("== {dir}: {} commits, {:.0} ms of them first runs, {:.0} ms reruns", hist.len(), ms(hist.iter().filter(|h| h.first).map(|h| h.run).sum()), ms(hist.iter().filter(|h| !h.first).map(|h| h.run).sum()));
    let mut want = Vec::new();
    if !only {
    println!("-- 1. schedules (MODEL, ms; node times measured in an observe build at -j1)");
    let mut g = graph(&nodes, 0);
    want.extend(part1(&mut g, &nm, quick));
    passes(&nodes, &hist, &moved, false);
    for us in commit.map_or(vec![10, 60], |x| vec![x.parse().unwrap_or(30)]) {
        let mut g = graph(&nodes, us * 1000);
        let text: Vec<bool> = g.op.iter().map(|o| matches!(o.as_str(), "exec" | "resume" | "pic")).collect();
        let ps = [1usize, 2, 4, 8, 16];
        g.set(|_, _| false);
        let r0 = g.row(&ps);
        g.set(|n, d| text[n] && text[d.w as usize]);
        let r1 = g.row(&ps);
        println!("with {us} us a node for commit and check: definers waited for {:?}; text start states known {:?}", r0.iter().map(|x| x.round()).collect::<Vec<_>>(), r1.iter().map(|x| x.round()).collect::<Vec<_>>());
    }
    drop(g);
    }
    eprintln!("part 1 done");
    let (mut tn, _, _) = load(&format!("{dir}/tr"), &mut nm);
    index(&mut tn);
    let same = nodes.iter().zip(&tn).filter(|(a, b)| a.id == b.id && a.op == b.op).count();
    println!("-- 2. slices (MODEL over a traced build: {} of {} nodes the same in both builds)", same, nodes.len());
    let mut s = steps(dir, &tn, &mut nm);
    s.first_uses();
    let s = s;
    let byid: HashMap<i64, &Node> = tn.iter().filter(|n| n.clean).map(|n| (n.id, n)).collect();
    let pre = tn.iter().find(|n| n.clean && n.text.contains("begin{document}")).map_or(0, |n| n.ord);
    // the text layer's steps, the preamble's and the body's
    let mut rng: Vec<(std::ops::Range<usize>, bool, i64)> = Vec::new();
    for id in &s.order {
        let t = &s.tr[id];
        let n = byid[id];
        if is_text(&n.op) {
            rng.push((t.base..t.base + t.n, n.ord > pre, *id));
        }
    }
    let sum = |on: &dyn Fn(usize) -> bool, body: bool| -> (i64, i64) {
        let (mut c, mut t) = (0, 0);
        for (r, b, _) in &rng {
            if *b == body {
                for i in r.clone() {
                    if on(i) {
                        c += 1;
                        t += i64::from(s.own[i]);
                    }
                }
            }
        }
        (c, t)
    };
    let (tp, tb) = (sum(&|_| true, false), sum(&|_| true, true));
    println!("(the untraced build's text runs: {:.0} ms)", ms(nodes.iter().filter(|n| n.clean && is_text(&n.op)).map(|n| n.t).sum()));
    println!("steps {} in {} runs; text: preamble {} steps {:.0} ms, body {} steps {:.0} ms (clock {} ns a step taken off); dependences not resolved {} of {}", s.n, s.order.len(), tp.0, ms(tp.1), tb.0, ms(tb.1), s.over, s.unresolved[0], s.unresolved[1]);
    // (the output routines' runs among the traced: not the text layer's)
    let fin: Vec<std::ops::Range<usize>> = s.order.iter().filter(|id| byid[id].op == "finish").map(|id| s.tr[id].base..s.tr[id].base + s.tr[id].n).collect();
    let fint: i64 = fin.iter().flat_map(|r| r.clone()).map(|i| i64::from(s.own[i])).sum();
    let share = |on: &[bool]| -> String {
        let fo: i64 = fin.iter().map(|r| s.time(on, r)).sum();
        let (p, b) = (sum(&|i| on[i], false), sum(&|i| on[i], true));
        let pc = |x: i64, y: i64| 100.0 * x as f64 / y.max(1) as f64;
        let un: Vec<String> = {
            let mut m: HashMap<&str, usize> = HashMap::new();
            for (k, id) in s.untraced.iter().enumerate() {
                if on[s.n + k] {
                    *m.entry(byid.get(id).map_or("?", |n| n.op.as_str())).or_default() += 1;
                }
            }
            m.into_iter().map(|(o, c)| format!("{o} {c}")).collect()
        };
        format!("body {:.1}% of steps {:.1}% of time ({:.0} ms); preamble {:.1}% / {:.1}% ({:.0} ms); output routines {:.0} of {:.0} ms; other nodes needed: {}", pc(b.0, tb.0), pc(b.1, tb.1), ms(b.1), pc(p.0, tp.0), pc(p.1, tp.1), ms(p.1), ms(fo), ms(fint), if un.is_empty() { "none".into() } else { un.join(", ") })
    };
    // what a text run after the preamble reads that another text run made
    let mut reads: Vec<(i64, F, i64)> = Vec::new(); // reader, field, definer
    let mut page = 0;
    let mut other: HashMap<String, usize> = HashMap::new();
    for (_, body, id) in &rng {
        if !*body {
            continue;
        }
        let mut seen = HashSet::new();
        for r in &byid[id].reads {
            if matches!(r.kind, b'm' | b'b' | b'a') && r.by >= 0 && r.by != *id && !nm.v[r.f as usize].starts_with("cont:") && seen.insert((r.f, r.by)) {
                if s.tr.contains_key(&r.by) && byid.get(&r.by).is_some_and(|n| is_text(&n.op)) {
                    reads.push((*id, r.f, r.by));
                } else {
                    page += 1;
                    *other.entry(format!("{}<-{}", nm.v[r.f as usize], byid.get(&r.by).map_or("?", |n| n.op.as_str()))).or_default() += 1;
                }
            }
        }
    }
    let seed = |rs: &[(i64, F, i64)]| -> Vec<u32> {
        let mut v = Vec::new();
        for &(_, f, by) in rs {
            let t = &s.tr[&by];
            let st = byid[&by].dst.get(&f).copied().unwrap_or(NONE);
            let l0 = t.lists.get(&0);
            let fin = (0..t.n).rev().take(64).find(|&i| s.kind[t.base + i] == FIN).unwrap_or(t.n - 1) as u32;
            let d = if (st as usize) < t.n { st } else {
                match nm.v[f as usize].as_str() {
                    "vlist:last" => l0.map_or(fin, |l| l.1),
                    "vlist:pd" | "vlist:sf" | "vlist:since" => l0.map_or(fin, |l| l.0),
                    "skind" => t.nest.last().copied().unwrap_or(fin),
                    _ => t.writers.get(&f).copied().unwrap_or(fin),
                }
            };
            if d < EXT {
                v.push(t.base as u32 + d);
            }
        }
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut other: Vec<_> = other.into_iter().collect();
    other.sort_by_key(|x| Reverse(x.1));
    println!("start-state reads of the body's text runs: {} of text runs' values, {} of other layers' ({})", reads.len(), page, other.iter().take(8).map(|x| format!("{} x{}", x.0, x.1)).collect::<Vec<_>>().join(", "));
    // (the body's own part of it: reads whose definer is in the body)
    let breads: Vec<_> = reads.iter().copied().filter(|r| byid[&r.2].ord > pre).collect();
    let sl = s.slice(&seed(&reads), None, false);
    println!("slice of every start-state read: {}", share(&sl));
    let mut ifs: HashMap<u32, Vec<u32>> = HashMap::new();
    for i in 0..s.n {
        if s.kind[i] == 105 && s.src[i] != NONE {
            ifs.entry(s.src[i]).or_default().push(i as u32);
        }
    }
    println!("  first uses (fonts, sizes) as relations: {}", share(&s.slice(&seed(&reads), None, true)));
    let wide = s.slice(&seed(&reads), Some(&ifs), true);
    println!("    and every conditional its macros decide: {}", share(&wide));
    let bsl = s.slice(&seed(&breads), None, true);
    println!("slice of the reads whose definer is in the body, first uses as relations (the slice used below): {}", share(&bsl));
    let want: HashSet<(i64, String)> = want.into_iter().collect();
    let iw: Vec<_> = reads.iter().copied().filter(|r| want.contains(&(r.2, nm.v[r.1 as usize].clone()))).collect();
    println!("slice of the -j8 predictions of part 1 ({} of them in the trace): {}", iw.len(), share(&s.slice(&seed(&iw), None, true)));
    // each class and the top fields alone
    let mut bycl: HashMap<&str, Vec<(i64, F, i64)>> = HashMap::new();
    let mut byf: HashMap<F, Vec<(i64, F, i64)>> = HashMap::new();
    for &r in &breads {
        bycl.entry(cls(&nm.v[r.1 as usize])).or_default().push(r);
        byf.entry(r.1).or_default().push(r);
    }
    let bt = |on: &[bool]| sum(&|i| on[i], true).1;
    let whole = bt(&bsl);
    let mut rows: Vec<(i64, String, usize)> = bycl.iter().map(|(c, v)| (bt(&s.slice(&seed(v), None, true)), (*c).to_owned(), v.len())).collect();
    rows.sort_by_key(|x| Reverse(x.0));
    println!("by class alone (ms of the body, reads; the union {:.0} ms, the sum {:.0}): {}", ms(whole), ms(rows.iter().map(|x| x.0).sum()), rows.iter().map(|x| format!("{} {:.1}/{}", x.1, ms(x.0), x.2)).collect::<Vec<_>>().join(", "));
    let mut fv: Vec<_> = byf.iter().collect();
    fv.sort_by_key(|x| Reverse(x.1.len()));
    let rows: Vec<String> = fv.iter().take(if quick { 16 } else { 40 }).map(|(f, v)| format!("{} {:.1}/{}", nm.v[**f as usize], ms(bt(&s.slice(&seed(v), None, true))), v.len())).collect();
    println!("by field alone (ms of the body, reads): {}", rows.join(", "));

    // ---------------------------------------------------------------- 3
    println!("-- 3. what is outside the slice, and rules (MODEL)");
    let mut math = vec![false; s.n];
    let mut boxes: Vec<(usize, usize)> = Vec::new();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut maths: Vec<(usize, usize)> = Vec::new();
    for (&o, cs) in &s.close {
        let o = o as usize;
        // (a command may open a paragraph and what it asked for: the close
        // of its own kind)
        let want = |c: &u32| match s.kind[o] {
            3 => s.kind[*c as usize] == 3,
            20 | 98 | 21 | 22 | 1 => s.kind[*c as usize] == 2,
            _ => true,
        };
        let Some(c) = cs.iter().copied().filter(|c| want(c)).max() else { continue };
        let c = c as usize;
        match s.kind[o] {
            3 => {
                maths.push((o, c));
                math[o..=c].iter_mut().for_each(|x| *x = true);
            }
            20 | 98 | 21 | 22 => boxes.push((o, c)),
            1 if s.src[o] == NONE => groups.push((o, c)),
            _ => {}
        }
    }
    // the characters set in a paragraph (not in a box, which may be
    // measured), its breaking, and formulas that are not displays
    let mut para = vec![false; s.n];
    for i in 0..s.n {
        if s.kind[i] == PACK && s.src[i] != NONE && s.kind[s.src[i] as usize] == 13 {
            para[i] = true;
            for &d in s.deps(i) {
                if (d as usize) < s.n && chars(s.kind[d as usize]) && !s.close.contains_key(&d) {
                    para[d as usize] = true;
                }
            }
        }
    }
    let within: HashSet<u32> = s.toks.iter().filter(|(_, v)| matches!(v.trim_end(), "begin" | "label" | "footnote" | "tag")).map(|(&k, _)| k).collect();
    let inline: Vec<(usize, usize)> = maths.iter().copied().filter(|&(o, c)| !(s.src[o] != NONE && s.name(s.src[o] as usize).contains("dollar")) && !(o..=c).any(|i| matches!(s.kind[i], 32 | 48) || CALLS.contains(&s.kind[i]) && within.contains(&s.tok[i]))).collect();
    let mut cat: HashMap<&str, [i64; 4]> = HashMap::new();
    for (r, body, _) in &rng {
        for i in r.clone().filter(|_| *body) {
            let k = s.kind[i];
            let c = match k {
                PACK => {
                    let p = s.src[i] as usize;
                    match s.kind.get(p) {
                        Some(13) => "paragraph -> lines",
                        Some(3) => "formula -> list",
                        Some(2) => "box packed",
                        _ => "other list work",
                    }
                }
                _ if math[i] => "inside formulas",
                k if chars(k) => "characters",
                251 | 252 => "run set-up and publication",
                105 | 106 => "conditionals",
                k if CALLS.contains(&k) => "macro calls",
                101..=110 => "other expansion",
                71..=100 => "assignments",
                _ => "other commands",
            };
            let e = cat.entry(c).or_default();
            e[0] += 1;
            e[1] += i64::from(s.own[i]);
            if bsl[i] {
                e[2] += 1;
                e[3] += i64::from(s.own[i]);
            }
        }
    }
    let mut cat: Vec<_> = cat.into_iter().collect();
    cat.sort_by_key(|x| Reverse(x.1[1]));
    for (c, e) in &cat {
        println!("  {c:28} {:8} steps {:8.1} ms; in the slice {:7} steps {:7.1} ms", e[0], ms(e[1]), e[2], ms(e[3]));
    }
    // each macro's calls: the steps read from its expansion and below
    let mut sub: Vec<i64> = s.own.iter().map(|&x| i64::from(x)).collect();
    let mut bad: Vec<bool> = (0..s.n).map(|i| bsl[i]).collect();
    for i in (0..s.n).rev() {
        let up = if s.src[i] != NONE { s.src[i] } else { s.par[i] };
        if up != NONE && (up as usize) < i {
            sub[up as usize] += sub[i];
            bad[up as usize] |= bad[i];
        }
    }
    let mut mac: HashMap<&str, [i64; 4]> = HashMap::new(); // calls, wrong, ms, slice-free ms
    for (r, body, _) in &rng {
        for i in r.clone().filter(|_| *body) {
            if CALLS.contains(&s.kind[i]) && !s.fu[i] {
                // (the time of a call inside another of the same macro is
                // that one's)
                let (mut j, mut k, mut again) = (i, 0, false);
                while s.src[j] != NONE && (s.src[j] as usize) < j && k < 40 {
                    j = s.src[j] as usize;
                    again |= s.tok[j] == s.tok[i];
                    k += 1;
                }
                let e = mac.entry(s.name(i)).or_default();
                e[0] += 1;
                e[1] += i64::from(bad[i]);
                if !again {
                    e[2] += sub[i];
                    e[3] += if bad[i] { 0 } else { sub[i] };
                }
            }
        }
    }
    let mut ml: Vec<_> = mac.iter().collect();
    ml.sort_by_key(|x| Reverse(x.1[3]));
    println!("  macros with the most time in calls outside the slice (calls, of them needed, ms outside):");
    println!("   {}", ml.iter().take(40).map(|(m, e)| format!("\\{m} {}/{} {:.1}", e[0], e[1], ms(e[3]))).collect::<Vec<_>>().join(", "));
    if let Some(p) = &learn {
        let mut o = String::new();
        for (m, e) in &mac {
            o.push_str(&format!("{m}\t{}\t{}\t{}\n", e[0], e[1], e[2]));
        }
        std::fs::write(p, o).unwrap();
    }
    let table: Option<HashSet<String>> = rules.map(|p| std::fs::read_to_string(p).unwrap_or_default().lines().map(|l| l.split('\t').next().unwrap().to_owned()).collect());
    let mut sets: Vec<(&str, Rule)> = Vec::new();
    let none = || Rule { para: false, inline: false, publish: true, lines: false, chars: false, math: false, boxes: false, pics: false, groups: false, macros: None, near: usize::MAX };
    sets.push(("0: nothing but the publication", none()));
    sets.push(("P: paragraphs' characters and breaking", Rule { para: true, ..none() }));
    sets.push(("I: inline formulas with no environment, label or note in them", Rule { inline: true, ..none() }));
    sets.push(("all formulas", Rule { math: true, ..none() }));
    sets.push(("all characters and list work", Rule { lines: true, chars: true, ..none() }));
    sets.push(("boxes", Rule { boxes: true, ..none() }));
    sets.push(("G: pictures", Rule { pics: true, ..none() }));
    sets.push(("brace groups of the source", Rule { groups: true, ..none() }));
    sets.push(("H: P + I + G", Rule { para: true, inline: true, pics: true, ..none() }));
    sets.push(("H, settled values 64 pieces on", Rule { para: true, inline: true, pics: true, near: 64, ..none() }));
    sets.push(("H, settled values 16 pieces on", Rule { para: true, inline: true, pics: true, near: 16, ..none() }));
    if let Some(t) = &table {
        sets.push(("H + macro table, settled values 64 pieces on", Rule { para: true, inline: true, pics: true, macros: Some(t.clone()), near: 64, ..none() }));
        sets.push(("H + macro table, settled values 16 pieces on", Rule { para: true, inline: true, pics: true, macros: Some(t.clone()), near: 16, ..none() }));
        sets.push(("macro table alone", Rule { macros: Some(t.clone()), ..none() }));
        sets.push(("H + macro table", Rule { para: true, inline: true, pics: true, macros: Some(t.clone()), ..none() }));
    }
    let mut piece = vec![0u32; s.n + s.untraced.len()];
    for (k, id) in s.order.iter().enumerate() {
        let t = &s.tr[id];
        piece[t.base..t.base + t.n].fill(k as u32);
    }
    let btot = tb.1;
    for (name, r) in &sets {
        let mut skip = vec![false; s.n];
        let mut spans = (0usize, 0usize);
        let mut mark = |v: &[(usize, usize)], skip: &mut Vec<bool>, spans: &mut (usize, usize)| {
            for &(o, c) in v {
                spans.0 += 1;
                spans.1 += usize::from((o..=c).any(|i| bsl[i]));
                skip[o..=c].iter_mut().for_each(|x| *x = true);
            }
        };
        if r.math {
            mark(&maths, &mut skip, &mut spans);
        }
        if r.inline {
            mark(&inline, &mut skip, &mut spans);
        }
        if r.boxes {
            mark(&boxes, &mut skip, &mut spans);
        }
        if r.groups {
            mark(&groups, &mut skip, &mut spans);
        }
        for (rg, body, id) in &rng {
            if !*body {
                rg.clone().for_each(|i| skip[i] = false);
                continue;
            }
            if r.pics && byid[id].op == "pic" {
                rg.clone().for_each(|i| skip[i] = true);
                spans.0 += 1;
                spans.1 += usize::from(rg.clone().any(|i| bsl[i]));
                continue;
            }
            for i in rg.clone() {
                if skip[i] {
                    continue;
                }
                let k = s.kind[i];
                let up = s.src[i] != NONE && skip[s.src[i] as usize] && CALLS.contains(&s.kind[s.src[i] as usize])
                    || s.par[i] != NONE && skip[s.par[i] as usize] && !ahead(s.kind[s.par[i] as usize]);
                let own = (r.para && para[i]) || (r.lines && k == PACK) || (r.chars && chars(k) && !s.close.contains_key(&(i as u32))) || (CALLS.contains(&k) && r.macros.as_ref().is_some_and(|m| m.contains(s.name(i))));
                if own && !up {
                    spans.0 += 1;
                    spans.1 += usize::from(if CALLS.contains(&k) { bad[i] } else { bsl[i] });
                }
                skip[i] = own || up;
            }
        }
        // what comes out wrong: a step skipped, or needing one that is
        // (each step's piece, in the text's order)
        let mut bad = vec![false; s.n + s.untraced.len()];
        let far = |i: usize, d: usize| piece[i].saturating_sub(piece[d]) as usize > r.near;
        for i in 0..s.n {
            // (its nested steps come after it in number and before it in
            // effect: looked at here by their own marks)
            // (a first use is made by whoever comes next; the publication is
            // the engine's, not a command's)
            if s.fu[i] || matches!(s.kind[i], 251 | 252) {
                continue;
            }
            let mut x = skip[i] || s.deps(i).iter().any(|&d| bad[d as usize] && (d as usize) < i && !far(i, d as usize));
            if !x && !ahead(s.kind[i]) {
                for j in i + 1..s.inside(i) {
                    if s.kind[j] != PACK && !s.fu[j] && s.par[j] as usize == i && (skip[j] || s.deps(j).iter().any(|&d| (d as usize) < i && bad[d as usize] && !far(i, d as usize))) {
                        x = true;
                        break;
                    }
                }
            }
            bad[i] = x;
        }
        let mut okp = 0i64;
        let mut allp = 0i64;
        let (mut okr, mut n_ok, mut n_all) = (0usize, 0usize, 0usize);
        let mut wrong: HashMap<F, usize> = HashMap::new();
        let mut blame: HashMap<String, (usize, String)> = HashMap::new();
        let mut at = 0;
        for (rg, body, id) in &rng {
            if !*body {
                continue;
            }
            let t: i64 = rg.clone().map(|i| i64::from(s.own[i])).sum();
            allp += t;
            n_all += 1;
            let mut ok = true;
            while at < breads.len() && breads[at].0 == *id {
                let sd = seed(&breads[at..=at]);
                if sd.iter().any(|&d| bad[d as usize] && !far(rg.start, d as usize)) {
                    ok = false;
                    *wrong.entry(breads[at].1).or_default() += 1;
                    // (one skipped step behind it)
                    let mut way: Vec<usize> = Vec::new();
                    let mut x = *sd.iter().find(|&&d| bad[d as usize]).unwrap() as usize;
                    for _ in 0..100_000 {
                        way.push(x);
                        if skip[x] {
                            break;
                        }
                        let kid = (x + 1..s.inside(x)).find(|&j| !ahead(s.kind[x]) && s.par[j] as usize == x && s.kind[j] != PACK && (skip[j] || s.deps(j).iter().any(|&d| (d as usize) < x && bad[d as usize])));
                        match s.deps(x).iter().copied().find(|&d| (d as usize) < x && bad[d as usize]) {
                            Some(d) => x = d as usize,
                            None => match kid {
                                Some(j) if skip[j] => x = j,
                                Some(j) => match s.deps(j).iter().copied().find(|&d| (d as usize) < x && bad[d as usize]) {
                                    Some(d) => x = d as usize,
                                    None => break,
                                },
                                None => break,
                            },
                        }
                    }
                    let up = if s.src[x] == NONE { "source".to_owned() } else { format!("\\{}", s.name(s.src[x] as usize)) };
                    let e = blame.entry(format!("{} \\{} in {up}", s.kind[x], s.name(x))).or_insert((0, String::new()));
                    e.0 += 1;
                    if e.1.is_empty() {
                        let w: Vec<String> = way.iter().take(14).map(|&y| format!("{}\\{}({})", s.kind[y], s.name(y), if s.src[y] == NONE { "-" } else { s.name(s.src[y] as usize) })).collect();
                        e.1 = format!("{}: {}{}", nm.v[breads[at].1 as usize], w.join(" <- "), if way.len() > 14 { format!(" ... {}", way.len()) } else { String::new() });
                    }
                } else {
                    okr += 1;
                }
                at += 1;
            }
            if ok {
                okp += t;
                n_ok += 1;
            }
        }
        let left = sum(&|i| !skip[i] && !(r.publish && matches!(s.kind[i], 251 | 252)), true).1;
        let mut wv: Vec<_> = wrong.into_iter().collect();
        wv.sort_by_key(|x| Reverse(x.1));
        println!("  rule {name}: time left (of the text runs') {:.1}% ({:.0} ms); spans skipped {} of them needed {}; reads right {:.2}% of {}; pieces all right {}/{} holding {:.1}% of the time; wrong: {}",
            100.0 * left as f64 / btot.max(1) as f64, ms(left), spans.0, spans.1, 100.0 * okr as f64 / breads.len().max(1) as f64, breads.len(), n_ok, n_all, 100.0 * okp as f64 / allp.max(1) as f64,
            wv.iter().take(8).map(|(f, c)| format!("{} x{c}", nm.v[*f as usize])).collect::<Vec<_>>().join(", "));
        let mut bv: Vec<_> = blame.into_iter().collect();
        bv.sort_by_key(|x| Reverse(x.1.0));
        println!("     behind the wrong reads: {}", bv.iter().take(10).map(|(f, c)| format!("{f} x{}", c.0)).collect::<Vec<_>>().join(", "));
        if r.near == usize::MAX && name.starts_with('H') || name.starts_with('P') || name.starts_with('I') || name.contains("table") {
            for (_, c) in bv.iter().take(5) {
                println!("       {}", c.1);
            }
        }
    }

    // ---------------------------------------------------------------- 4
    println!("-- 4. the slice's shape (MODEL)");
    let rel: HashSet<(i64, F)> = tn.iter().filter(|n| n.clean).flat_map(|n| n.defs.iter().filter(|d| d.rel).map(move |d| (n.id, d.f))).collect();
    let nrel: Vec<_> = breads.iter().filter(|r| rel.contains(&(r.2, r.1))).collect();
    println!("reads of a value kept as a sum or an append (closed form): {} of {}", nrel.len(), breads.len());
    let lp = |on: &[bool], cut: &dyn Fn(usize, usize) -> bool| -> i64 {
        let mut e = vec![0i64; s.n];
        let mut m = 0;
        for i in 0..s.n {
            if !on[i] {
                continue;
            }
            let mut x = 0;
            for &d in s.deps(i) {
                let d = d as usize;
                if d < i && on[d] && !cut(i, d) {
                    x = x.max(e[d]);
                }
            }
            e[i] = x + i64::from(s.own[i]);
            m = m.max(e[i]);
        }
        m
    };
    // (the preamble as known: its steps cost nothing)
    let mut bonly = bsl.clone();
    bonly.truncate(s.n);
    for (r, body, _) in &rng {
        if !*body {
            r.clone().for_each(|i| bonly[i] = false);
        }
    }
    let w = (0..s.n).filter(|&i| bonly[i]).map(|i| i64::from(s.own[i])).sum::<i64>();
    let l = lp(&bonly, &|_, _| false);
    println!("the body's slice: work {:.1} ms, its longest chain {:.1} ms: {:.1}x parallel at most", ms(w), ms(l), w as f64 / l.max(1) as f64);
    let mut tonly = bonly.clone();
    for r in &fin {
        r.clone().for_each(|i| tonly[i] = false);
    }
    let tw = (0..s.n).filter(|&i| tonly[i]).map(|i| i64::from(s.own[i])).sum::<i64>();
    println!("  the text's part of it: work {:.1} ms, longest chain {:.1} ms (the output routines' results as known)", ms(tw), ms(lp(&tonly, &|_, _| false)));
    // (a counter's steps as a sum: an \advance does not wait for the last)
    let l2 = lp(&bonly, &|i, d| s.kind[i] == 90 && s.kind[d] == 90);
    println!("  with \\advance chains as sums: longest chain {:.1} ms", ms(l2));
    let mut fr: Vec<(i64, i64, String)> = Vec::new();
    for (f, v) in fv.iter().take(if quick { 8 } else { 20 }) {
        let mut on = s.slice(&seed(v), None, true);
        on.truncate(s.n);
        for i in 0..s.n {
            on[i] &= bonly[i];
        }
        let w = (0..s.n).filter(|&i| on[i]).map(|i| i64::from(s.own[i])).sum::<i64>();
        fr.push((lp(&on, &|_, _| false), w, nm.v[**f as usize].clone()));
    }
    println!("  each field's own chain / work: {}", fr.iter().map(|x| format!("{} {:.1}/{:.1}", x.2, ms(x.0), ms(x.1))).collect::<Vec<_>>().join(", "));
    // which commands hold the slice's time
    let mut hold: HashMap<String, (usize, i64)> = HashMap::new();
    for i in (0..s.n).filter(|&i| bonly[i]) {
        let mut j = i;
        while s.src[j] != NONE && (s.src[j] as usize) < j {
            j = s.src[j] as usize;
        }
        let e = hold.entry(s.name(j).to_owned()).or_default();
        e.0 += 1;
        e.1 += i64::from(s.own[i]);
    }
    let mut hold: Vec<_> = hold.into_iter().collect();
    hold.sort_by_key(|x| Reverse(x.1.1));
    println!("  the slice's time by the source's command: {}", hold.iter().take(30).map(|(m, e)| format!("\\{m} {:.1} ms/{}", ms(e.1), e.0)).collect::<Vec<_>>().join(", "));
    let _ = (Def { f: 0, step: 0, rel: false, dg: 0 }).dg;
}
