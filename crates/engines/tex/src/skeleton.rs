//! The skeleton (docs/spec-skeleton.md part A): the document's pieces run
//! in text order, one after another, each on the state the skeleton's runs
//! before it left, doing only the work that state needs. What it defines
//! predicts what the pieces after it read at their start; it may be
//! wrong, and nothing of it is output.
//!
//! [`report`] (`PHITEX_SKEL=<file>`) runs it over a finished evaluation
//! and compares: for each piece kept, whether the skeleton's state there
//! answers each read the kept run made as that run saw it.

use std::cell::RefCell;
use std::rc::Rc;

use phitex_defuse::skel::{Lookup, Out};
use phitex_defuse::{Engine, Field, FxHashMap, Locality, NodeId, ValueId};

use crate::run::Ops;
use crate::skelall::{Boundary, Expect, Feed, Source};

/// The state the skeleton's runs leave, past the piece it began at: each
/// field's bindings, innermost last, each at the scope it was made in.
#[derive(Default)]
struct Ground {
    /// The scopes open, outermost first, each its own number.
    scopes: Vec<u64>,
    next: u64,
    vals: FxHashMap<Field, Vec<(usize, u64, ValueId)>>,
}

impl Ground {
    /// The number of the scope at depth `k` (0: none open).
    fn scope(&self, k: usize) -> u64 {
        k.checked_sub(1).map_or(0, |i| self.scopes[i])
    }

    fn get(&self, f: Field) -> Option<ValueId> {
        self.vals
            .get(&f)?
            .iter()
            .rev()
            .find(|&&(k, s, _)| k <= self.scopes.len() && self.scope(k) == s)
            .map(|&(.., x)| x)
    }

    fn put(&mut self, f: Field, k: usize, x: ValueId) {
        let s = self.scope(k);
        let open = &self.scopes;
        let e = self.vals.entry(f).or_default();
        e.retain(|&(j, t, _)| j < k && (j == 0 || open.get(j - 1) == Some(&t)));
        e.push((k, s, x));
    }

    /// The products of a run made here.
    fn take(&mut self, out: &Out) {
        let b = out.brackets;
        let close = |g: &mut Ground| {
            for _ in 0..b.closes {
                g.scopes.pop();
            }
        };
        if b.before {
            close(self);
        }
        let inner = |l: Locality| matches!(l, Locality::Scope | Locality::ScopeAt(_));
        for d in &out.defs {
            match d.loc {
                Locality::Global => self.put(d.f, 0, d.value),
                Locality::Local => self.put(d.f, self.scopes.len(), d.value),
                _ => {}
            }
        }
        if !b.before {
            close(self);
        }
        let d0 = self.scopes.len();
        for _ in 0..b.opens {
            self.next += 1;
            self.scopes.push(self.next);
        }
        for d in out.defs.iter().filter(|d| inner(d.loc)) {
            let k = match d.loc {
                // (`Scope`: the innermost scope the run opens; `ScopeAt(j)`:
                // its `j + 1`-th, outermost first)
                Locality::ScopeAt(j) => (d0 + usize::from(j) + 1).min(self.scopes.len()),
                _ => self.scopes.len(),
            };
            self.put(d.f, k, d.value);
        }
    }
}

struct Shared(RefCell<Ground>);

thread_local! {
    /// A run is on: what it reads is live.
    static LIVE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Lookup for Shared {
    fn get(&self, f: Field) -> Option<Option<ValueId>> {
        let x = self.0.borrow().get(f);
        if x.is_some() && LIVE_ON.get() {
            crate::skelrun::note_live(f);
        }
        x.map(Some)
    }
    fn depth(&self) -> u32 {
        u32::try_from(self.0.borrow().scopes.len()).unwrap_or(0)
    }
}

/// The text's pieces of the finished evaluation, in order, and the index
/// of the first after `\begin{document}`'s.
fn pieces(eng: &Engine, ops: &Ops) -> (Vec<NodeId>, usize) {
    let mut out = Vec::new();
    let mut body = 0;
    let v = eng.values();
    for u in eng.skel_units() {
        for n in eng.order(u) {
            let Some(i) = eng.node_info(n) else { continue };
            if !eng.skel_live(n) {
                continue;
            }
            if i.op != "exec" && i.op != "resume" {
                continue;
            }
            out.push(n);
            if body == 0
                && out.len() > 1
                && i.op == "exec"
                && i.args
                    .first()
                    .is_some_and(|&a| v.render(a).contains("\\begin{document}"))
            {
                // (that piece's own run is the body's beginning)
                body = out.len() - 1;
            }
        }
    }
    let _ = ops;
    (out, body)
}

/// One pass over the pieces from `body` on: each run's products, and
/// `each` told of the state before it.
fn pass(
    eng: &Engine,
    ns: &[NodeId],
    seeds: &[(Field, ValueId)],
    mut each: impl FnMut(usize, NodeId),
) -> Vec<Out> {
    let Some(&base) = ns.first() else {
        return Vec::new();
    };
    let g = Rc::new(Shared(RefCell::default()));
    crate::skelrun::forget();
    let v = eng.values();
    let conts: Vec<Field> = ns
        .iter()
        .map(|n| crate::pages::cont_field_of(v, n.raw()))
        .collect();
    // (where each piece kept was cut)
    let cuts: Vec<_> = ns
        .iter()
        .zip(&conts)
        .map(|(&n, &f)| {
            let r = eng.skel_record(n)?;
            let d = r.defs.iter().find(|d| d.f == f)?;
            crate::skelrun::place_of(v, d.value)
        })
        .collect();
    // (what the job's files read back define: known, as in a last pass)
    for (f, x) in seeds {
        g.0.borrow_mut().put(*f, 0, *x);
    }
    eng.skel_with(base, g.clone(), || {
        ns.iter()
            .enumerate()
            .map(|(i, &n)| {
                each(i, n);
                crate::skelrun::set_target(cuts[i]);
                LIVE_ON.set(true);
                let out = eng.skel_run(n);
                LIVE_ON.set(false);
                g.0.borrow_mut().take(&out);
                out
            })
            .collect()
    })
}

/// `PHITEX_SKEL=<file>`: a line a piece and a line a read answered wrong
/// (`bench/par106/skel.py` reads them).
#[allow(clippy::too_many_lines)]
pub(crate) fn report(eng: &Engine, ops: &Ops, path: &str) {
    use std::fmt::Write as _;
    let v = eng.values();
    let (all, body) = pieces(eng, ops);
    // (the format's evaluation, or a job of another kind)
    if body == 0 {
        return;
    }
    let ns = &all[body..];
    let mut o = String::new();
    let _ = writeln!(o, "# pieces {} body {}", all.len(), ns.len());
    for &n in &all[..body] {
        let k = eng.skel_record(n).map_or(0, |r| r.ns);
        let _ = writeln!(o, "P\t{}\t{k}", n.raw());
    }
    let reps = crate::exec::env_str!("PHITEX_SKEL_REPS")
        .and_then(|x| x.parse::<usize>().ok())
        .unwrap_or(3);
    // (the build's own runs made again, faithful: their times on this
    // thread, and the check that the harness itself moves nothing)
    let truth: Vec<_> = ns.iter().map(|&n| eng.skel_reads(n)).collect();
    let mut seeds: Vec<(Field, ValueId)> = Vec::new();
    for r in truth.iter().flatten() {
        if r.path == phitex_defuse::PathId::WHOLE
            && let Some(x) = r.plain
            && r.by
                .and_then(|b| eng.node_info(b))
                .is_some_and(|i| i.op == "readback")
            && !seeds.iter().any(|s| s.0 == r.f)
        {
            seeds.push((r.f, x));
        }
    }
    let _ = writeln!(o, "# read back {}", seeds.len());
    let mut times: [Vec<Vec<u64>>; 2] = [Vec::new(), Vec::new()];
    let whole = Whole::new(eng, ns, &all);
    for on in [false, true] {
        if on {
            whole.report(eng, ops, &seeds, &truth, reps, &mut o, &mut times[1]);
            continue;
        }
        for rep in 0..reps {
            let mut w = String::new();
            let at = usize::from(on);
            let outs = pass_on(on, || {
                pass(eng, ns, &seeds, |i, n| {
                    if rep != 0 {
                        return;
                    }
                    let (mut good, mut bad) = (0, 0);
                    for r in &truth[i] {
                        if !r.here {
                            continue;
                        }
                        let x = eng.skel_answer(r.f, r.path);
                        if x == r.seen || eng.skel_plain(x) == r.plain {
                            good += 1;
                            continue;
                        }
                        bad += 1;
                        let by = r.by.and_then(|b| eng.node_info(b)).map_or("none", |i| i.op);
                        let _ = writeln!(
                            w,
                            "W\t{at}\t{i}\t{}\t{}\t{by}\t{}\t{}\t{}",
                            n.raw(),
                            crate::val::field_name(v, r.f),
                            r.by.map_or(-1, |b| i64::try_from(b.raw()).unwrap_or(-1)),
                            show(v, r.seen),
                            show(v, x)
                        );
                    }
                    let _ = writeln!(w, "R\t{at}\t{i}\t{}\t{good}\t{bad}", n.raw());
                })
            });
            if rep == 0 {
                o.push_str(&w);
                for (i, (&n, x)) in ns.iter().zip(&outs).enumerate() {
                    let rec = eng.skel_record(n).unwrap_or_default();
                    let info = eng.node_info(n);
                    let text = info
                        .as_ref()
                        .and_then(|i| i.args.first().copied())
                        .map_or_else(String::new, |a| show(v, Some(a)));
                    let _ = writeln!(
                        o,
                        "N\t{at}\t{i}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{text}",
                        n.raw(),
                        info.map_or("", |i| i.op),
                        rec.ns,
                        x.ok,
                        x.placed.len() == rec.placed.len(),
                        x.brackets == rec.brackets,
                        x.stop,
                    );
                }
            }
            times[at].push(outs.iter().map(|x| x.ns).collect());
        }
        for l in crate::skelrun::learned(v) {
            let _ = writeln!(o, "{l}");
        }
        pass_on(on, || profile(eng, ns, &seeds, usize::from(on), &mut o));
    }
    for (at, t) in times.iter().enumerate() {
        for (rep, xs) in t.iter().enumerate() {
            let xs: Vec<String> = xs.iter().map(u64::to_string).collect();
            let _ = writeln!(o, "T\t{at}\t{rep}\t{}", xs.join(","));
        }
    }
    let _ = std::fs::write(path, o);
}

thread_local! {
    static SKIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the run on this thread is the skeleton's: it may skip what the
/// state it leaves does not need.
#[inline]
pub(crate) fn on() -> bool {
    cfg!(any(feature = "observe", feature = "skel")) && SKIP.get()
}

/// The body as one run's input ([`crate::skelall`]).
struct Whole<'a> {
    ns: &'a [NodeId],
    texts: Vec<(u64, Vec<ValueId>, Option<usize>)>,
    expect: Rc<Vec<Expect>>,
}

impl<'a> Whole<'a> {
    fn new(eng: &Engine, ns: &'a [NodeId], all: &[NodeId]) -> Whole<'a> {
        let v = eng.values();
        let at: FxHashMap<u64, usize> = ns.iter().enumerate().map(|(i, n)| (n.raw(), i)).collect();
        let _ = all;
        let mut texts = Vec::new();
        let mut on = false;
        for u in eng.skel_units() {
            for n in eng.order(u) {
                on |= Some(&n) == ns.first();
                let Some(i) = eng.node_info(n) else { continue };
                // (the document's own cut: claimed ones too)
                if on && i.op == "exec" && i.parent.is_none() {
                    texts.push((n.raw(), i.args, at.get(&n.raw()).copied()));
                }
            }
        }
        let base = ns.first().and_then(|&n| eng.skel_depth(n)).unwrap_or(0);
        let scopes = |n: NodeId| {
            usize::try_from(eng.skel_depth(n).unwrap_or(0).saturating_sub(base)).unwrap_or(0)
        };
        let expect = ns
            .iter()
            .map(|&n| {
                let Some(i) = eng.node_info(n) else {
                    return Expect::Text;
                };
                if i.op == "exec" {
                    if i.parent.is_none() {
                        return Expect::Text;
                    }
                    return Expect::Rest(
                        i.args
                            .first()
                            .and_then(|&a| crate::skelrun::place_of_text(v, a)),
                        scopes(n),
                        0,
                    );
                }
                let place = || {
                    let f = crate::pages::cont_field(
                        v,
                        *i.args.get(1)?,
                        u32::try_from(crate::val::int_of(v, *i.args.get(2)?)).ok()?,
                    );
                    let r = eng.skel_record(i.parent?)?;
                    let d = r.defs.iter().find(|d| d.f == f)?;
                    let own = crate::val::list_of(v, *crate::val::list_of(v, d.value).first()?);
                    let own = crate::val::list_of(v, *own.get(1)?)
                        .iter()
                        .filter(|&&l| {
                            crate::val::list_of(v, l)
                                .get(1)
                                .is_some_and(|&g| crate::val::int_of(v, g) != 0)
                        })
                        .count();
                    Some((crate::skelrun::place_of(v, d.value)?.of_a_piece(), own))
                };
                let p = place();
                let own = p.map_or(0, |p| p.1);
                Expect::Rest(p.map(|p| p.0), scopes(n) + own, own)
            })
            .collect();
        Whole {
            ns,
            texts,
            expect: Rc::new(expect),
        }
    }

    /// The skeleton over it, once.
    fn run(
        &self,
        eng: &Engine,
        ops: &Ops,
        seeds: &[(Field, ValueId)],
        want: Option<Rc<Vec<Vec<Field>>>>,
    ) -> (Vec<Boundary>, u64, Option<String>) {
        let g = Rc::new(Shared(RefCell::default()));
        for (f, x) in seeds {
            g.0.borrow_mut().put(*f, 0, *x);
        }
        crate::skelrun::forget();
        let texts = self
            .texts
            .iter()
            .map(|(n, a, at)| Source {
                node: *n,
                args: a.clone(),
                at: *at,
            })
            .collect();
        let feed = Feed::new(
            texts,
            self.expect.clone(),
            want,
            self.ns.iter().map(|n| n.raw()).collect(),
        );
        eng.skel_with(self.ns[0], g, || {
            eng.skel_ctx(self.ns[0], |cx| crate::skelall::run(cx, ops, feed))
        })
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn report(
        &self,
        eng: &Engine,
        ops: &Ops,
        seeds: &[(Field, ValueId)],
        truth: &[Vec<phitex_defuse::skel::Read>],
        reps: usize,
        o: &mut String,
        times: &mut Vec<Vec<u64>>,
    ) {
        use std::fmt::Write as _;
        let v = eng.values();
        let want: Vec<Vec<Field>> = truth
            .iter()
            .map(|rs| rs.iter().map(|r| r.f).collect())
            .collect();
        let (bs, _, why) = self.run(eng, ops, seeds, Some(Rc::new(want)));
        if let Some(w) = why {
            let _ = writeln!(o, "# skeleton stopped: {w}");
            eprintln!("skeleton: stopped: {w}");
        }
        let by_at: FxHashMap<usize, &Boundary> = bs.iter().map(|b| (b.at, b)).collect();
        let kind = v.field(crate::run::SCOPE_KIND);
        for (i, &n) in self.ns.iter().enumerate() {
            let info = eng.node_info(n);
            let text = info
                .as_ref()
                .and_then(|i| i.args.first().copied())
                .map_or_else(String::new, |a| show(v, Some(a)));
            let b = by_at.get(&i);
            let _ = writeln!(
                o,
                "N\t1\t{i}\t{}\t{}\t{}\t{}\ttrue\ttrue\t{}\t{text}",
                n.raw(),
                info.map_or("", |i| i.op),
                eng.skel_record(n).map_or(0, |r| r.ns),
                b.is_some(),
                if b.is_some() {
                    String::new()
                } else {
                    format!("not met {:?}", self.expect[i])
                },
            );
            let Some(b) = b else {
                let _ = writeln!(o, "W\t1\t{i}\t{}\tnot:met\texec\t-1\t\t", n.raw());
                continue;
            };
            let mut bad = 0;
            for (j, (r, &x)) in truth[i].iter().zip(&b.values).enumerate() {
                if !r.here {
                    continue;
                }
                let x = eng.skel_plain(x);
                let name = || crate::val::field_name(v, r.f);
                let ok = x == r.whole
                    || eng.skel_through(x, r.path) == r.seen
                    || (r.f == kind && kinds(v, r.whole) == b.groups)
                    // (nothing defined and the value nothing reads as)
                    || (nil(v, x) && nil(v, r.whole))
                    // (a continuation: the rest of the same input, the
                    // state it carries the skeleton's own)
                    || name().starts_with("cont:");
                if ok {
                    continue;
                }
                bad += 1;
                // (the same but for counters' values the truth names as
                // symbols of the piece that set them)
                let by = if same_symbols(eng, ops, r.whole, x) {
                    "named"
                } else {
                    r.by.and_then(|b| eng.node_info(b)).map_or("none", |i| i.op)
                };
                let _ = writeln!(
                    o,
                    "W\t1\t{i}\t{}\t{}\t{by}\t{}\t{}\t{}\t{}",
                    n.raw(),
                    name(),
                    r.by.map_or(-1, |b| i64::try_from(b.raw()).unwrap_or(-1)),
                    show(v, r.whole),
                    show(v, x),
                    b.inner
                        .get(j)
                        .map_or("", |&y| if eng.skel_plain(y) == r.whole {
                            "inner"
                        } else {
                            "neither"
                        }),
                );
            }
            let _ = writeln!(o, "R\t1\t{i}\t{}\t{}\t{bad}", n.raw(), truth[i].len() - bad);
        }
        for l in crate::skelrun::learned(v) {
            let _ = writeln!(o, "{l}");
        }
        for _ in 0..reps {
            let (bs, all, _) = self.run(eng, ops, seeds, None);
            let mut ts = vec![0u64; self.ns.len()];
            for (k, b) in bs.iter().enumerate() {
                let end = bs.get(k + 1).map_or(all, |c| c.ns);
                ts[b.at] = end.saturating_sub(b.ns);
            }
            // (its beginning, the first piece's)
            if let (Some(t), Some(b)) = (ts.first_mut(), bs.first()) {
                *t += b.ns;
            }
            let _ = writeln!(
                o,
                "# whole {all} boundaries {} delta {}",
                bs.len(),
                bs.iter().map(|b| b.delta.len()).sum::<usize>()
            );
            times.push(ts);
        }
        PROF.set(Prof::default());
        PROF_ON.set(true);
        let (_, all, _) = self.run(eng, ops, seeds, None);
        PROF_ON.set(false);
        profile_out(1, all, o);
    }
}

/// Whether `a` is `b` once the symbols in it (`crate::defer`) are digits.
fn same_symbols(eng: &Engine, ops: &Ops, a: Option<ValueId>, b: Option<ValueId>) -> bool {
    fn flat(eng: &Engine, ops: &Ops, x: ValueId, out: &mut Vec<ValueId>, syms: &mut bool) {
        let v = eng.values();
        let xs = crate::val::list_of(v, x);
        if !xs.is_empty() {
            for y in xs {
                flat(eng, ops, y, out, syms);
            }
            return;
        }
        let named = v.with_str(x, |s| s.contains(crate::defer::SYM_PREFIX)) == Some(true);
        if named && let Some(s) = crate::defer::reg_sym(ops, crate::val::Tok::decode(v, x)) {
            *syms = true;
            let text = crate::defer::resolve_marked_eng(eng, &crate::defer::wsym_mark(s));
            out.extend(
                text.chars()
                    .map(|c| crate::val::Tok::ch(12, u32::from(c)).encode(v)),
            );
            return;
        }
        out.push(x);
    }
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    let (mut p, mut q, mut syms) = (Vec::new(), Vec::new(), false);
    flat(eng, ops, a, &mut p, &mut syms);
    flat(eng, ops, b, &mut q, &mut false);
    syms && p == q
}

/// Whether a read of `x` gives what a read of nothing defined gives: 0, no
/// glue, an empty list.
fn nil(v: &phitex_defuse::Values, x: Option<ValueId>) -> bool {
    x.is_none_or(|x| {
        x == ValueId::UNIT
            || v.as_int(x) == Some(0)
            || (v.as_int(x).is_none()
                && v.with_list(x, |xs| xs.iter().all(|&y| v.as_int(y) == Some(0))) == Some(true))
    })
}

/// The groups open where a scope's kind is `k`, outermost first.
fn kinds(v: &phitex_defuse::Values, k: Option<ValueId>) -> Vec<i64> {
    let mut out = Vec::new();
    let mut k = k;
    while let Some(x) = k {
        let xs = crate::val::list_of(v, x);
        let Some(&g) = xs.first() else { break };
        out.push(crate::val::int_of(v, g));
        k = xs.get(5).copied().filter(|&p| p != ValueId::UNIT);
    }
    out.reverse();
    out
}

fn show(v: &phitex_defuse::Values, x: Option<ValueId>) -> String {
    x.map_or_else(
        || "none".to_owned(),
        |x| {
            v.render(x)
                .chars()
                .take(400)
                .map(|c| if c == '\t' || c == '\n' { ' ' } else { c })
                .collect()
        },
    )
}

fn pass_on<T>(on: bool, f: impl FnOnce() -> T) -> T {
    SKIP.set(on);
    let x = f();
    SKIP.set(false);
    x
}

// ------------------------------------------------------------ the ceiling

/// What a stretch of a run's time is spent on ([`Span`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum K {
    /// Commands and expansion, everything not below.
    Commands,
    /// A field's first read in a run: the engine's answer, decoded.
    Load,
    /// Characters to boxes and kerns, spaces.
    Chars,
    /// Paragraphs broken into lines.
    Break,
    /// A formula's list to boxes.
    Math,
    /// The run's end: its publication, its units, its continuation.
    End,
}

#[derive(Default)]
struct Prof {
    at: Option<std::time::Instant>,
    kinds: [u64; 6],
    stack: Vec<K>,
    /// The construct of the source text being run: its name, whether in a
    /// group, a box or a formula, when it began, the commands then.
    now: Option<(String, u8, std::time::Instant, u64)>,
    /// By name and place: its number, time, first time, commands.
    by: FxHashMap<(String, u8), (u64, u64, u64, u64)>,
}

thread_local! {
    static PROF: RefCell<Prof> = RefCell::default();
    static PROF_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the pass on this thread measures where its time goes.
#[inline]
pub(crate) fn prof() -> bool {
    cfg!(any(feature = "observe", feature = "skel")) && PROF_ON.get()
}

/// Time spent on one kind of work, the kinds inside it apart.
pub(crate) struct Span(bool);

impl Span {
    #[inline]
    pub(crate) fn new(k: K) -> Span {
        if !prof() {
            return Span(false);
        }
        PROF.with_borrow_mut(|p| {
            p.switch();
            p.stack.push(k);
        });
        Span(true)
    }
}

impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        if self.0 {
            PROF.with_borrow_mut(|p| {
                p.switch();
                p.stack.pop();
            });
        }
    }
}

impl Prof {
    /// The time since the last switch given to the kind on top.
    fn switch(&mut self) {
        let now = std::time::Instant::now();
        if let Some(t) = self.at.replace(now) {
            let k = self.stack.last().copied().unwrap_or(K::Commands);
            self.kinds[k as usize] += ns(now - t);
        }
    }

    fn end_construct(&mut self, cmds: u64) {
        if let Some((name, place, t, c0)) = self.now.take() {
            let d = ns(t.elapsed());
            let e = self.by.entry((name, place)).or_insert((0, 0, d, 0));
            e.0 += 1;
            e.1 += d;
            e.3 += cmds.saturating_sub(c0);
        }
    }
}

fn ns(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl crate::run::Run<'_, '_> {
    /// Whether the next token is the source text's own, no macro's.
    pub(crate) fn skel_source_level(&self) -> bool {
        let mut put_back = 0;
        self.input.levels.iter().all(|l| {
            if l.kind != crate::input::kind::TOKS || l.a >= l.b {
                return true;
            }
            put_back += l.b - l.a;
            l.ty == crate::input::ty::BACKED_UP && put_back == 1
        })
    }

    /// A construct of the source text begins with the token just read.
    #[cold]
    pub(crate) fn skel_construct(&mut self) {
        let t = self.cur.tok;
        let mut name = match t.as_cs() {
            Some(n) => format!("\\{n}"),
            None => format!("char{}", t.cat().unwrap_or(0)),
        };
        if name == "\\begin" || name == "\\end" {
            if let Some(l) = self.input.top_line() {
                let rest = l.buf.get(l.loc..).unwrap_or_default();
                name.extend(
                    rest.iter()
                        .filter_map(|&c| char::from_u32(c))
                        .take_while(|&c| c != '}')
                        .take(24),
                );
            }
        }
        let owns = self.nest.iter().any(|l| l.owns && l.group != 0);
        let place = if self.nest.iter().any(|l| l.mode.abs() == 203) {
            3
        } else if owns {
            2
        } else {
            u8::from(self.nest.iter().any(|l| l.group != 0))
        };
        let c = self.cmds;
        PROF.with_borrow_mut(|p| {
            p.end_construct(c);
            p.now = Some((name, place, std::time::Instant::now(), c));
        });
    }
}

/// One pass measured: a line a kind of work and a line a construct.
fn profile(eng: &Engine, ns_: &[NodeId], seeds: &[(Field, ValueId)], at: usize, o: &mut String) {
    PROF.set(Prof::default());
    PROF_ON.set(true);
    let outs = pass(eng, ns_, seeds, |_, _| {
        PROF.with_borrow_mut(|p| {
            p.switch();
            p.stack.clear();
            p.end_construct(0);
        });
    });
    PROF_ON.set(false);
    profile_out(at, outs.iter().map(|x| x.ns).sum(), o);
}

fn profile_out(at: usize, all: u64, o: &mut String) {
    use std::fmt::Write as _;
    let p = PROF.take();
    let _ = writeln!(o, "K\t{at}\t{:?}\t{}", p.kinds, all);
    let mut by: Vec<_> = p.by.into_iter().collect();
    by.sort_by_key(|x| std::cmp::Reverse(x.1.1));
    for ((n, place), (k, t, first, cmds)) in by {
        let _ = writeln!(o, "C\t{at}\t{n}\t{place}\t{k}\t{t}\t{first}\t{cmds}");
    }
}
