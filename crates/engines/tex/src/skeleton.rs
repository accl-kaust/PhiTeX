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
                && i.op == "exec"
                && i.args
                    .first()
                    .is_some_and(|&a| v.render(a).contains("\\begin{document}"))
            {
                body = out.len();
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
    let show = |x: Option<ValueId>| {
        x.map_or_else(
            || "none".to_owned(),
            |x| {
                v.render(x)
                    .chars()
                    .take(110)
                    .map(|c| if c == '\t' || c == '\n' { ' ' } else { c })
                    .collect()
            },
        )
    };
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
    for on in [false, true] {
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
                            show(r.seen),
                            show(x)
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
                        .map_or_else(String::new, |a| show(Some(a)));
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
    use std::fmt::Write as _;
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
    let p = PROF.take();
    let _ = writeln!(
        o,
        "K\t{at}\t{:?}\t{}",
        p.kinds,
        outs.iter().map(|x| x.ns).sum::<u64>()
    );
    let mut by: Vec<_> = p.by.into_iter().collect();
    by.sort_by_key(|x| std::cmp::Reverse(x.1.1));
    for ((n, place), (k, t, first, cmds)) in by {
        let _ = writeln!(o, "C\t{at}\t{n}\t{place}\t{k}\t{t}\t{first}\t{cmds}");
    }
}
