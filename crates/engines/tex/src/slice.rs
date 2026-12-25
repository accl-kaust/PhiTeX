//! (observe) `PHITEX_SLICE=1`, with `PHITEX_HINDSIGHT=<file>`: a trace of
//! the interpreter for the dynamic backward slice of each value a piece
//! leaves (docs/note-hindsight-slices.md, `bench/hindsight/oracle.rs`).
//!
//! A run is a sequence of steps: a command, an expansion, and the work on
//! a whole list (a paragraph broken into lines, a box packed, a formula
//! converted: `PACK`, a step of its own under the command that asked for
//! it, so that what needs the command's effect on the mode does not need
//! the list's contents). A step has its command code, its token, its own
//! time (its nested steps' left out), the step whose token list it was
//! read from, the conditional it stands in, and what it needed: the
//! steps that last wrote what it read, the list its tokens came from, the
//! mode, the last item. What the run read of the engine is named by its
//! field, and resolved over the document by the oracle.
//!
//! Compiled out of a build without `observe` ([`on`] is false).

use crate::run::R;
use crate::state::Loc;
use crate::val::Tok;
use phitex_defuse::FxHashMap;
use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The work on a whole list.
pub(crate) const PACK: u8 = 250;
/// The run's first step (its set-up) and its last (its publication).
const START: u8 = 251;
const FIN: u8 = 252;

/// A dependence on something from before the run: an index in `ext`.
const EXT: u32 = 1 << 31;
const NONE: u32 = u32::MAX;

/// The kinds of [`Tr::ext`]: a field, or a part of the continuation a rest
/// goes on from (a level of the nest, a conditional, a segment of its
/// text, the mode, a list).
const X_FIELD: u8 = 0;
const X_NEST: u8 = 1;
const X_COND: u8 = 2;
const X_TEXT: u8 = 3;
const X_MODE: u8 = 4;
const X_LIST: u8 = 5;

#[derive(Default)]
struct Ls {
    all: Vec<u32>,
    last: u32,
    kind: u32,
}

#[derive(Default)]
struct Tr {
    id: u64,
    resume: bool,
    t: Option<Instant>,
    stack: Vec<u32>,
    kind: Vec<u8>,
    tok: Vec<u32>,
    src: Vec<u32>,
    cond: Vec<u32>,
    par: Vec<u32>,
    own: Vec<u32>,
    deps: Vec<(u32, u32)>,
    close: Vec<(u32, u32)>,
    ext: Vec<(u8, u32)>,
    exts: FxHashMap<(u8, u32), u32>,
    writer: FxHashMap<Loc, u32>,
    saves: Vec<u32>,
    lev: Vec<u32>,
    /// Each open level: the step that opened it, whether it is a group, and
    /// the mode's step before it.
    nest: Vec<(u32, bool, u32)>,
    conds: Vec<u32>,
    lists: FxHashMap<i64, Ls>,
    mode: u32,
    quiet: bool,
    /// The list the last token was read from, and the last tokens read.
    from: u32,
    ring: [(u32, u32); 4],
    ring_at: usize,
}

thread_local! {
    static T: RefCell<Vec<Tr>> = const { RefCell::new(Vec::new()) };
}

/// The tokens' and fields' names, by the numbers a trace gives them.
#[derive(Default)]
pub(crate) struct Names {
    toks: FxHashMap<u32, String>,
    fields: FxHashMap<String, u32>,
}

fn names() -> &'static Mutex<Names> {
    static N: OnceLock<Mutex<Names>> = OnceLock::new();
    N.get_or_init(Mutex::default)
}

/// Whether runs are traced.
#[inline]
pub(crate) fn on() -> bool {
    crate::exec::obs_flag!("PHITEX_SLICE")
}

#[inline]
fn with<X: Default>(f: impl FnOnce(&mut Tr) -> X) -> X {
    if !on() {
        return X::default();
    }
    T.with(|t| t.borrow_mut().last_mut().map(|t| f(t)).unwrap_or_default())
}

impl Tr {
    #[inline]
    fn cur(&self) -> u32 {
        self.stack.last().copied().unwrap_or(0)
    }

    /// The time since the last change of step, the current step's.
    #[inline]
    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(t) = self.t {
            let c = self.cur() as usize;
            let d = u32::try_from(now.duration_since(t).as_nanos()).unwrap_or(u32::MAX);
            self.own[c] = self.own[c].saturating_add(d);
        }
        self.t = Some(now);
    }

    fn push(&mut self, kind: u8, tok: u32, src: u32, conds: usize) -> usize {
        self.tick();
        let depth = self.stack.len();
        let id = u32::try_from(self.kind.len()).unwrap_or(EXT - 1);
        let par = self.stack.last().copied().unwrap_or(NONE);
        let cond = self.cond_at(conds);
        self.kind.push(kind);
        self.tok.push(tok);
        self.src.push(src);
        self.cond.push(cond);
        self.par.push(par);
        self.own.push(0);
        self.stack.push(id);
        phitex_defuse::obs::set_dag_step(id);
        depth
    }

    fn pop_to(&mut self, depth: usize) {
        if self.stack.len() > depth {
            self.tick();
            self.stack.truncate(depth.max(1));
            phitex_defuse::obs::set_dag_step(self.cur());
        }
    }

    fn ext(&mut self, k: u8, x: u32) -> u32 {
        if let Some(&i) = self.exts.get(&(k, x)) {
            return i;
        }
        let i = EXT | u32::try_from(self.ext.len()).unwrap_or(0);
        self.ext.push((k, x));
        self.exts.insert((k, x), i);
        i
    }

    fn cond_at(&mut self, conds: usize) -> u32 {
        self.conds.truncate(conds);
        self.conds.last().copied().unwrap_or(NONE)
    }

    #[inline]
    fn dep(&mut self, d: u32) {
        let c = self.cur();
        if d == c || d == NONE || self.deps.iter().rev().take(6).any(|&x| x == (c, d)) {
            return;
        }
        self.deps.push((c, d));
    }

    fn list(&mut self, lid: i64) -> &mut Ls {
        // (a list the run did not begin: the continuation's, or, the main
        // list's, the pieces' before, which the run reads as a field)
        if !self.lists.contains_key(&lid) {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "a run's list ids are small"
            )]
            let x = if self.resume {
                self.ext(X_LIST, u32::from_ne_bytes((lid as i32).to_ne_bytes()))
            } else {
                NONE
            };
            let l = Ls {
                all: if x == NONE { Vec::new() } else { vec![x] },
                last: x,
                kind: x,
            };
            self.lists.insert(lid, l);
        }
        self.lists.get_mut(&lid).expect("the list")
    }

    /// The step a change of the mode or of the paragraph's parameters is
    /// put down to: the command, not its work on the list.
    fn command(&self) -> u32 {
        self.stack
            .iter()
            .rev()
            .copied()
            .find(|&s| self.kind[s as usize] != PACK)
            .unwrap_or(0)
    }
}

/// The run's trace, dropped with the run.
#[derive(Default)]
pub(crate) struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = T.try_with(|t| {
                if let Ok(mut t) = t.try_borrow_mut() {
                    t.retain(|x| x.id != self.0);
                }
            });
        }
    }
}

/// A run begins.
pub(crate) fn begin_run(resume: bool) -> Guard {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if !on() {
        return Guard(0);
    }
    let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut t = Tr {
        id,
        resume,
        mode: NONE,
        from: NONE,
        ring: [(0, NONE); 4],
        ..Tr::default()
    };
    if resume {
        t.mode = t.ext(X_MODE, 0);
    }
    t.push(START, 0, NONE, 0);
    T.with(|v| v.borrow_mut().push(t));
    Guard(id)
}

/// The nest and the conditionals a rest goes on in.
pub(crate) fn carried(nest: &[bool], conds: usize) {
    with(|t| {
        t.nest.clear();
        for (i, &g) in nest.iter().enumerate() {
            let x = t.ext(X_NEST, u32::try_from(i).unwrap_or(0));
            let m = t.mode;
            t.nest.push((x, g, m));
        }
        t.conds.clear();
        for i in 0..conds {
            let x = t.ext(X_COND, u32::try_from(i).unwrap_or(0));
            t.conds.push(x);
        }
    });
}

/// The command loop's next command: named once its token is there
/// ([`named`]).
#[inline]
pub(crate) fn command(conds: usize) {
    with(|t| {
        t.pop_to(1);
        t.push(0, 0, NONE, conds);
    });
}

#[inline]
pub(crate) fn named(kind: u8, tok: Tok) {
    with(|t| {
        let c = t.cur() as usize;
        t.kind[c] = kind;
        t.tok[c] = tok.raw();
        t.src[c] = t.from;
    });
}

/// The command is done.
#[inline]
pub(crate) fn command_end() {
    with(|t| t.pop_to(1));
}

/// An expansion begins; its depth, for [`end`].
#[inline]
pub(crate) fn begin(kind: u8, tok: Tok, conds: usize) -> usize {
    with(|t| {
        let from = t.from;
        t.push(kind, tok.raw(), from, conds)
    })
}

#[inline]
pub(crate) fn end(depth: usize) {
    with(|t| t.pop_to(depth));
}

/// List `lid` is read whole from now on, to the step's end or
/// [`whole_done`]: the work on it a step of its own.
pub(crate) fn whole(lid: i64, conds: usize) {
    with(|t| {
        let mut all = std::mem::take(&mut t.list(lid).all);
        if t.kind[t.cur() as usize] != PACK {
            let c = t.cur();
            t.push(PACK, 0, c, conds);
            t.dep(c);
        }
        let c = t.cur();
        all.dedup();
        t.deps
            .extend(all.iter().filter(|&&d| d != c).map(|&d| (c, d)));
        t.list(lid).all = all;
    });
}

/// The work on the list is done, the command goes on.
pub(crate) fn whole_done() {
    with(|t| {
        if t.kind[t.cur() as usize] == PACK {
            let d = t.stack.len() - 1;
            t.pop_to(d);
        }
    });
}

/// `loc`'s value is read.
#[inline]
pub(crate) fn read(loc: Loc) {
    with(|t| {
        if t.quiet {
            return;
        }
        let d = match t.writer.get(&loc) {
            Some(&s) => s,
            None => t.ext(X_FIELD, loc),
        };
        t.dep(d);
    });
}

/// `loc` is written; `save`: its value before is saved there on the save
/// stack; `local`: a group's own.
#[inline]
pub(crate) fn write(loc: Loc, save: Option<usize>, local: bool) {
    with(|t| {
        let c = t.cur();
        let was = t.writer.insert(loc, c).unwrap_or(NONE);
        if let Some(i) = save {
            t.saves.resize(i, NONE);
            t.saves.push(was);
        }
        if local && let Some(&(g, ..)) = t.nest.iter().rev().find(|x| x.1) {
            t.dep(g);
        }
    });
}

/// `loc` holds nothing pending any more, as before the run: who reads it
/// needs nobody (`\\afterassignment`'s token, asked for by every
/// assignment).
pub(crate) fn forget(loc: Loc) {
    with(|t| {
        t.writer.remove(&loc);
    });
}

/// The value saved at `i` is back in `loc`.
#[inline]
pub(crate) fn restored(loc: Loc, i: usize) {
    with(|t| match t.saves.get(i).copied().unwrap_or(NONE) {
        NONE => {
            t.writer.remove(&loc);
        }
        s => {
            t.writer.insert(loc, s);
        }
    });
}

/// Whether the meanings read from now on are of tokens only stored,
/// matched or skipped; what was so before.
#[inline]
pub(crate) fn quiet(q: bool) -> bool {
    with(|t| std::mem::replace(&mut t.quiet, q))
}

/// A level is on top of the input, `depth` levels with it, `file` if the
/// one below it is a file (whose line it is).
#[inline]
pub(crate) fn pushed(depth: usize, file: bool) {
    with(|t| {
        let c = if file {
            t.lev.get(depth.wrapping_sub(2)).copied().unwrap_or(NONE)
        } else {
            t.cur()
        };
        t.lev.resize(depth, NONE);
        t.lev[depth - 1] = c;
    });
}

/// The level on top is segment `i` of the node's text.
pub(crate) fn based(depth: usize, i: usize) {
    with(|t| {
        let x = if t.resume {
            t.ext(X_TEXT, u32::try_from(i).unwrap_or(0))
        } else {
            NONE
        };
        t.lev.resize(depth, NONE);
        t.lev[depth - 1] = x;
    });
}

/// The level on top is a token put back: from where it was read, unless
/// the command changed the order (`\expandafter`) or made it.
pub(crate) fn backed(depth: usize, tok: Tok) {
    with(|t| {
        let c = t.cur();
        let k = t.kind[c as usize];
        let moved = matches!(
            k,
            crate::val::cmd::EXPAND_AFTER | crate::val::cmd::NO_EXPAND
        );
        let from = (!moved)
            .then(|| {
                // (the last one read first)
                let n = t.ring.len();
                (1..=n)
                    .map(|k| t.ring[(t.ring_at + n - k) % n])
                    .find(|x| x.0 == tok.raw())
                    .map(|x| x.1)
            })
            .flatten()
            .unwrap_or(c);
        t.lev.resize(depth, NONE);
        t.lev[depth - 1] = from;
    });
}

/// Token `tok` is read from the level on top.
#[inline]
pub(crate) fn fetched(depth: usize, tok: Tok) {
    with(|t| {
        let s = t.lev.get(depth.wrapping_sub(1)).copied().unwrap_or(NONE);
        t.from = s;
        let i = t.ring_at;
        t.ring[i] = (tok.raw(), s);
        t.ring_at = (i + 1) % t.ring.len();
        t.dep(s);
    });
}

/// A level of the nest opens at `at`; `mode`: a list of its own.
pub(crate) fn opened(at: usize, group: bool, mode: bool) {
    with(|t| {
        let c = t.command();
        let m = t.mode;
        t.nest.resize(at, (NONE, false, m));
        t.nest.push((c, group, m));
        if mode {
            t.mode = c;
        }
    });
}

/// The level at `at` closed: the mode is the one before it opened again, as
/// a value its group restores (what stood inside does not decide it).
pub(crate) fn closed(at: usize, mode: bool) {
    with(|t| {
        let c = t.command();
        if let Some(&(o, _, m)) = t.nest.get(at) {
            if o != c {
                t.close.push((o, c));
                t.deps.push((c, o));
            }
            t.nest.truncate(at);
            if mode {
                t.mode = m;
            }
        }
    });
}

pub(crate) fn mode_read() {
    with(|t| {
        let m = t.mode;
        t.dep(m);
    });
}

pub(crate) fn appended(lid: i64) {
    with(|t| {
        let c = t.cur();
        // (of a paragraph's or a box's end only that it ended decides the
        // last item's kind)
        let k = t.command();
        let l = t.list(lid);
        if l.all.last() != Some(&c) {
            l.all.push(c);
        }
        l.last = c;
        l.kind = k;
    });
}

/// The last item of list `lid` is looked at: its kind (and glue), or, with
/// `whole`, the item (a depth, a box).
pub(crate) fn last_read(lid: i64, whole: bool) {
    with(|t| {
        let l = t.list(lid);
        let d = if whole { l.last } else { l.kind };
        t.dep(d);
    });
}

/// Conditional number `at` (from 1) begins to be evaluated, and is
/// decided.
pub(crate) fn cond_begin(at: usize) {
    with(|t| t.conds.truncate(at.saturating_sub(1)));
}

pub(crate) fn cond_done(at: usize) {
    with(|t| {
        let c = t.cur();
        t.conds.truncate(at.saturating_sub(1));
        t.conds.resize(at.saturating_sub(1), NONE);
        t.conds.push(c);
    });
}

/// The innermost conditional, number `at`, ends at this step.
pub(crate) fn cond_closed(at: usize) {
    with(|t| {
        let c = t.cur();
        if let Some(&o) = t.conds.get(at.wrapping_sub(1))
            && o != c
            && o != NONE
        {
            t.close.push((o, c));
            t.deps.push((c, o));
        }
    });
}

/// The run's commands are done: what follows is its publication.
pub(crate) fn fin() {
    with(|t| {
        t.pop_to(1);
        t.push(FIN, 0, NONE, 0);
    });
}

/// The step that wrote `loc`.
pub(crate) fn writer(loc: Loc) -> Option<u32> {
    with(|t| t.writer.get(&loc).copied())
}

fn put(b: &mut Vec<u8>, x: u32) {
    b.extend_from_slice(&x.to_le_bytes());
}

fn put_all(b: &mut Vec<u8>, xs: impl ExactSizeIterator<Item = u32>) {
    put(b, u32::try_from(xs.len()).unwrap_or(0));
    for x in xs {
        put(b, x);
    }
}

/// The trace as bytes (`bench/hindsight/oracle.rs` reads them): the number
/// of steps, each column, the dependences, the closes, what came from
/// before the run, and what stands at its end. `field` names a location.
pub(crate) fn take(mut field: impl FnMut(Loc) -> R<String>) -> Option<Vec<u8>> {
    if !on() {
        return None;
    }
    let mut t = T.with(|v| v.borrow_mut().pop())?;
    t.tick();
    let mut nm = names()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut num = |l: Loc| -> u32 {
        let s = field(l).unwrap_or_default();
        let n = u32::try_from(nm.fields.len()).unwrap_or(0);
        *nm.fields.entry(s).or_insert(n)
    };
    let ext: Vec<(u8, u32)> = t
        .ext
        .iter()
        .map(|&(k, x)| if k == X_FIELD { (k, num(x)) } else { (k, x) })
        .collect();
    let writers: Vec<(u32, u32)> = t.writer.iter().map(|(&l, &s)| (num(l), s)).collect();
    let mut seen = phitex_defuse::FxHashSet::default();
    for &x in &t.tok {
        if seen.insert(x) && !nm.toks.contains_key(&x) {
            let tk = Tok::from_raw(x);
            let s = tk.as_cs().map_or_else(
                || format!("{:?}", char::from_u32(tk.chr()).unwrap_or(' ')),
                |c| c.name().to_owned(),
            );
            nm.toks.insert(x, s);
        }
    }
    drop(nm);
    let n = t.kind.len();
    let mut b = Vec::with_capacity(21 * n + 8 * t.deps.len() + 4096);
    put(&mut b, u32::try_from(n).unwrap_or(0));
    b.extend_from_slice(&t.kind);
    for c in [&t.tok, &t.src, &t.cond, &t.par, &t.own] {
        for &x in c {
            put(&mut b, x);
        }
    }
    let flat = |xs: &[(u32, u32)]| xs.iter().flat_map(|&(a, c)| [a, c]).collect::<Vec<u32>>();
    put_all(&mut b, flat(&t.deps).into_iter());
    put_all(&mut b, flat(&t.close).into_iter());
    put_all(
        &mut b,
        ext.iter()
            .flat_map(|&(k, x)| [u32::from(k), x])
            .collect::<Vec<_>>()
            .into_iter(),
    );
    put_all(&mut b, flat(&writers).into_iter());
    put_all(
        &mut b,
        t.nest.iter().map(|x| x.0).collect::<Vec<_>>().into_iter(),
    );
    put_all(&mut b, t.conds.clone().into_iter());
    // (the levels, the top first: the order the rest's text is in)
    put_all(
        &mut b,
        t.lev.iter().rev().copied().collect::<Vec<_>>().into_iter(),
    );
    put(&mut b, t.mode);
    put(&mut b, u32::try_from(t.lists.len()).unwrap_or(0));
    for (&lid, l) in &t.lists {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a run's list ids are small"
        )]
        put(&mut b, u32::from_ne_bytes((lid as i32).to_ne_bytes()));
        put(&mut b, l.last);
        put(&mut b, l.kind);
        put_all(&mut b, l.all.clone().into_iter());
    }
    Some(b)
}

/// The names the traces use, a line each: `T <token> <name>`, `F <number>
/// <field>`, and `O <ns>`, what a step's two clock reads cost here.
pub(crate) fn write_names(w: &mut dyn std::io::Write) -> std::io::Result<()> {
    let nm = names()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    for (x, s) in &nm.toks {
        writeln!(w, "T\t{x}\t{}", clean(s))?;
    }
    for (s, x) in &nm.fields {
        writeln!(w, "F\t{x}\t{}", clean(s))?;
    }
    let mut t = Tr::default();
    t.push(START, 0, NONE, 0);
    let t0 = Instant::now();
    for _ in 0..100_000 {
        let d = t.push(0, 0, NONE, 0);
        t.pop_to(d);
    }
    writeln!(w, "O\t{}", t0.elapsed().as_nanos() / 100_000)
}
