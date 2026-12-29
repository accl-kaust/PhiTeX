//! Answering reads: the reaching definition, a fold, a path.

use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::api::{Brackets, NodeId, PathId, ProjId, Rel, Step};
use crate::engine::Engine;
use crate::node::{Anchor, Node, ReadKind, State};
use crate::order::{Pos, SegId};
use crate::segment::{Def, GLOBAL, Inner, RangeReader, Reader, Segment, reduce};
use crate::values::{Field, FxHashMap, Value, ValueId, Values};

/// A path that is no path: the defining node's id as an integer
/// (`Ctx::def_site`). The last of the ids every engine makes for the
/// projections (`PROJ_PATHS`), which no projection takes: a reader is filed
/// with it and a graph saved with it as with any path.
pub(crate) const SITE: PathId = PathId(crate::engine::PROJ_PATHS as u32 - 1);

/// What reaches a position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reaching {
    /// None: no definition and no environment value.
    pub(crate) value: Option<ValueId>,
    /// The defining node; None for the environment.
    pub(crate) by: Option<NodeId>,
    pub(crate) provisional: bool,
}

impl Reaching {
    pub(crate) fn of(d: &crate::segment::Def) -> Reaching {
        Reaching {
            value: Some(d.value),
            by: Some(d.by),
            provisional: d.provisional,
        }
    }
}

/// The first contribution after a position, or where the search stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Next {
    pub(crate) item: Option<(NodeId, ValueId)>,
    /// The contribution's node, or the uncommitted node the search stopped
    /// at; None at the end of the line.
    pub(crate) stop: Option<NodeId>,
}

fn env_reaching(eng: &Engine, f: Field) -> Reaching {
    Reaching {
        value: env_value(eng, f),
        by: None,
        provisional: false,
    }
}

/// The environment's value of `f`: the client's settings, then its
/// provider once, cached.
pub(crate) fn env_value(eng: &Engine, f: Field) -> Option<ValueId> {
    let inst = eng.values().instance();
    // (this thread's copy first, of the count now: no lock, no line
    // written that another thread reads. Every environment read of every
    // worker took the map's read lock, its count bouncing between cores)
    let g = eng.env.changes.load(Ordering::Acquire);
    if let Some(x) = ENV.with_borrow(|c| (c.0 == inst && c.1 == g).then(|| c.2.get(&f).copied()).flatten()) {
        return x;
    }
    let x = env_value_shared(eng, f);
    x.1
}

/// The provider's answers for some fields, made ahead by the client: held as
/// [`env_value`] holds the ones it asks for, where nothing is held yet. One
/// lock for all of them, where a miss takes six and a cell of its own (a
/// class's kept run asks some 140 000 fields of the format's in a row).
pub(crate) fn env_provided(eng: &Engine, answers: &[(Field, ValueId)]) {
    let mut vals = eng.env.values.write();
    let mut provided = eng.env.provided.write();
    vals.reserve(answers.len());
    for &(f, x) in answers {
        if let std::collections::hash_map::Entry::Vacant(e) = vals.entry(f) {
            e.insert(Some(x));
            provided.insert(f);
        }
    }
}

/// [`env_value`] from the shared map (and its provider on a miss), kept
/// in this thread's copy with the count it was read at: (count, value).
fn env_value_shared(eng: &Engine, f: Field) -> (u64, Option<ValueId>) {
    let inst = eng.values().instance();
    let keep = |g: u64, x: Option<ValueId>| {
        ENV.with_borrow_mut(|c| {
            if c.0 != inst || c.1 != g {
                *c = (inst, g, FxHashMap::default());
            }
            c.2.insert(f, x);
        });
        (g, x)
    };
    {
        let vals = eng.env.values.read();
        // (stable under the read lock: a replacement counts under the
        // write lock)
        let g = eng.env.changes.load(Ordering::Acquire);
        if let Some(x) = vals.get(&f) {
            return keep(g, *x);
        }
    }
    // (asked once: a miss being answered is waited for, not answered
    // again beside it. A clean build's first paragraphs, one a worker, all
    // asked the format's hyphenation patterns at once and each built the
    // whole value, its every list interned on the same shards: amsldoc at
    // -j8, 8 runs of 300 ms on the CPU for 45 ms of work at -j1)
    let cell = Arc::clone(eng.env.asking.lock().entry(f).or_default());
    let x = *cell.get_or_init(|| {
        if let Some(x) = eng.env.values.read().get(&f) {
            return *x;
        }
        let x = eng
            .env
            .provider
            .read()
            .as_ref()
            .and_then(|p| p(eng.values(), f))
            .flatten();
        // (the provider's answer: asked again on a load,
        // `Engine::reask_provided`)
        let mut vals = eng.env.values.write();
        if let std::collections::hash_map::Entry::Vacant(e) = vals.entry(f) {
            e.insert(x);
            eng.env.provided.write().insert(f);
        }
        x
    });
    eng.env.asking.lock().remove(&f);
    // (what the map holds now, with its count: the answer, or a value set
    // meanwhile)
    let vals = eng.env.values.read();
    let g = eng.env.changes.load(Ordering::Acquire);
    match vals.get(&f) {
        Some(&y) => keep(g, y),
        None => (g, x),
    }
}

/// The last definition of `f` in the last indexed segment before the one
/// starting at `lo`, else the environment.
fn before_segment(eng: &Engine, f: Field, lo: Pos) -> Reaching {
    let mut lo = lo;
    while let Some(s) = last_def_before(eng, f, lo) {
        let seg = eng.seg(s);
        {
            let inner = seg.inner.read();
            if let Some((_, d)) = inner.defs.get(&f).and_then(|m| m.iter().next_back()) {
                let d = d.plain(&eng.values);
                return Reaching {
                    value: Some(d.value),
                    by: Some(d.by),
                    provisional: d.provisional,
                };
            }
        }
        lo = seg.lo;
    }
    env_reaching(eng, f)
}

/// The definition of `f` reaching `at` (at `at` too when `inclusive`):
/// `at`'s segment first, then the last earlier segment the field index
/// names, then the environment. Two short read locks at most.
pub(crate) fn reaching(eng: &Engine, f: Field, at: Pos, inclusive: bool) -> Reaching {
    let Some(seg) = eng.seg_for_pos(at) else {
        return env_reaching(eng, f);
    };
    {
        let inner = seg.inner.read();
        if let Some((_, d)) = Segment::reaching(&inner, f, at, inclusive) {
            let d = d.plain(&eng.values);
            return Reaching {
                value: Some(d.value),
                by: Some(d.by),
                provisional: d.provisional,
            };
        }
    }
    before_segment(eng, f, seg.lo)
}

/// `reaching` at a node's label, read under its segment's lock, under
/// scopes ([`reaching_visible`]); None when the node is gone.
/// What a read on one layout met ([`on_one_layout`]): a segment, with its
/// count of moves then ([`Segment::moved`]); a field index's answer, which
/// segments before a label define a field or which between two labels
/// contribute to it (the answer's hash).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Met {
    Seg(SegId, u64),
    LastDef(Field, Pos, Option<SegId>),
    Contributors(Field, Pos, Pos, u64),
}

/// A thread's copy of the environment's values: (values instance, count,
/// values).
type EnvCopy = (u64, u64, FxHashMap<Field, Option<ValueId>>);
/// A thread's copies of scope chains: (values instance, scope count, by
/// segment).
type ChainsCopy = (u64, u64, FxHashMap<SegId, Arc<[u64]>>);

thread_local! {
    /// This thread's copy of the environment's values: (values instance,
    /// `Env::changes` when read, the values read) ([`env_value`]).
    static ENV: std::cell::RefCell<EnvCopy> =
        std::cell::RefCell::new((0, 0, FxHashMap::default()));
    /// This thread's copies of the segments' scope chains at their starts:
    /// (values instance, `Engine::scope_gen`, by segment) ([`chain_start`]).
    static CHAINS: std::cell::RefCell<ChainsCopy> =
        std::cell::RefCell::new((0, 0, FxHashMap::default()));
    /// What the reads on one layout running on this thread met, innermost
    /// last ([`on_one_layout`]).
    static MET: std::cell::RefCell<Vec<Met>> = const { std::cell::RefCell::new(Vec::new()) };
    /// How many reads on one layout are running on this thread.
    static WATCHING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// (tests) The reads on one layout computed again on this thread.
    static RETRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Segment `s` met (`Engine::seg`), noted while a read on one layout runs.
#[inline]
pub(crate) fn met(s: &Segment) {
    if WATCHING.get() != 0 {
        let e = s.moved.load(Ordering::Acquire);
        MET.with_borrow_mut(|m| m.push(Met::Seg(s.id, e)));
    }
}

/// The last segment before `lo` defining `f` (the field index), noted
/// while a read on one layout runs.
fn last_def_before(eng: &Engine, f: Field, lo: Pos) -> Option<SegId> {
    let s = eng.defs.last_before(f, lo);
    if WATCHING.get() != 0 {
        MET.with_borrow_mut(|m| m.push(Met::LastDef(f, lo, s)));
    }
    s
}

/// The segments in `[from, to)` contributing to `f` (the field index),
/// noted while a read on one layout runs.
fn contributors(eng: &Engine, f: Field, from: Pos, to: Pos) -> Vec<SegId> {
    let ss = eng.contribs.between(f, from, to);
    if WATCHING.get() != 0 {
        let h = segs_hash(&ss);
        MET.with_borrow_mut(|m| m.push(Met::Contributors(f, from, to, h)));
    }
    ss
}

fn segs_hash(ss: &[SegId]) -> u64 {
    ss.iter()
        .fold(crate::values::hash_words(0, &[ss.len() as u64]), |h, s| {
            crate::values::hash_words(h, &[u64::from(s.0)])
        })
}

/// Whether what a read met has not moved since: the segment's count is
/// the same, the index answers the same. (A move between segments the
/// index names alike moves a segment the read met, or meets one after
/// it, whose index answer the move had already changed when it was let
/// go.)
fn stands(eng: &Engine, m: &Met) -> bool {
    match *m {
        Met::Seg(id, e) => eng.seg_unmet(id).moved.load(Ordering::Acquire) == e,
        Met::LastDef(f, lo, s) => eng.defs.last_before(f, lo) == s,
        Met::Contributors(f, from, to, h) => segs_hash(&eng.contribs.between(f, from, to)) == h,
    }
}

/// The reads on one layout computed again on this thread so far (tests,
/// and `PHITEX_RUN_LOG`'s count per run).
pub(crate) fn retries() -> u64 {
    RETRIES.get()
}

/// Ends a read's watch however it ends.
struct Watch;

impl Drop for Watch {
    fn drop(&mut self) {
        WATCHING.set(WATCHING.get() - 1);
    }
}

/// `f` computed on one layout of the line's labels: what it met (each
/// segment it took labels from or looked into, each field index it asked
/// which segments hold a field) did not move while it ran, else it is
/// computed again. A read that takes labels (a fold's bounds, a search's
/// start) and then looks between them in segments locked one at a time
/// would otherwise answer for a range the line never had: the labels taken
/// before a relabel, the segments looked into after it (issue #5: a
/// finisher read its page's window across a relabel as empty, filed that,
/// and shipped no page). A move bumps only the counts of the segments it
/// moves (under their locks): a read meeting none of them, whose index
/// answers stand, is never computed again, and nothing waits.
pub(crate) fn on_one_layout<T>(eng: &Engine, mut f: impl FnMut() -> T) -> T {
    loop {
        let start = MET.with_borrow(Vec::len);
        WATCHING.set(WATCHING.get() + 1);
        let x = {
            let _w = Watch;
            f()
        };
        let ok = MET.with_borrow(|m| m[start..].iter().all(|x| stands(eng, x)));
        if ok {
            // (an outer read checks what this one met too)
            if WATCHING.get() == 0 {
                MET.with_borrow_mut(Vec::clear);
            }
            return x;
        }
        MET.with_borrow_mut(|m| m.truncate(start));
        RETRIES.set(RETRIES.get() + 1);
        std::hint::spin_loop();
    }
}

pub(crate) fn reaching_at(eng: &Engine, f: Field, anchor: NodeId, inclusive: bool) -> Option<Reaching> {
    if scoped(eng) {
        return reaching_at_visible(eng, f, anchor, inclusive);
    }
    let n = eng.node(anchor);
    loop {
        if n.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(n.seg_hint());
        let lo = {
            let inner = seg.inner.read();
            let p = n.pos_hint();
            if inner.nodes.get(&p) != Some(&anchor) {
                if n.state() == State::Gone {
                    return None;
                }
                continue;
            }
            if let Some((_, d)) = Segment::reaching(&inner, f, p, inclusive) {
                return Some(Reaching {
                    value: Some(d.value),
                    by: Some(d.by),
                    provisional: d.provisional,
                });
            }
            seg.lo
        };
        return Some(before_segment(eng, f, lo));
    }
}

/// The contributions of a segment in `(from, to)`, reduced; the cached
/// sum when the range covers the whole segment. The monoid runs under no
/// lock: the contributions are copied out under the read lock, and a whole
/// segment's sum is kept after (a short write lock) unless one of its sums
/// was dropped meanwhile.
fn segment_part(
    eng: &Engine,
    mono: &dyn crate::api::Monoid,
    seg: &Segment,
    f: Field,
    from: Option<Pos>,
    to: Option<Pos>,
) -> ValueId {
    let (xs, whole) = {
        let inner = seg.inner.read();
        let covers = from.is_none_or(|p| p < seg.lo) && to.is_none_or(|p| p >= inner.hi);
        if covers && let Some(&x) = inner.sums.get(&f) {
            return x;
        }
        let Some(m) = inner.contribs.get(&f) else {
            return mono.empty(eng.values());
        };
        let xs: Vec<ValueId> = if covers {
            m.values().copied().collect()
        } else {
            let lo = from.map_or(Unbounded, Excluded);
            let hi = to.map_or(Unbounded, Excluded);
            m.range((lo, hi)).map(|(_, &x)| x).collect()
        };
        (xs, covers.then_some(inner.sums_gen))
    };
    let x = reduce(eng, mono, xs);
    if let Some(seen) = whole {
        let mut inner = seg.inner.write();
        if inner.sums_gen == seen {
            inner.sums.insert(f, x);
        }
    }
    x
}

/// The declared monoid's fold over the contributions to `f` after `from`
/// (None: the start) and before `to` (None: the end): partial sums at the
/// two ends, the segment sums between, combined in order.
/// (`PHITEX_FOLD_TRACE=1`) A fold read whose `from` stands at or after its
/// end, the empty range: the reader, its bounds' nodes and labels.
pub(crate) fn trace_inverted(
    eng: &Engine,
    at: &str,
    me: &Node,
    f: Field,
    from: (Option<NodeId>, Pos),
    to: (Option<NodeId>, Pos),
) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if from.1 < to.1 || !*ON.get_or_init(|| std::env::var_os("PHITEX_FOLD_TRACE").is_some()) {
        return;
    }
    let name = |n: Option<NodeId>| n.map(|n| (n.raw(), eng.op(eng.node(n).op()).name()));
    elog!(
        "fold-trace: {at}: reader {} {} reads {} from {:?} at {:?} to {:?} at {:?}",
        me.id.raw(),
        eng.op(me.op()).name(),
        eng.values().render(f.0),
        name(from.0),
        from.1,
        name(to.0),
        to.1
    );
}

pub(crate) fn fold(eng: &Engine, f: Field, from: Option<Pos>, to: Option<Pos>) -> ValueId {
    let mono = eng.monoid(f);
    let v = eng.values();
    // (bounds the wrong way round, a reader's `from` placed after its `to`
    // as the line stands: nothing between them; a search of the range
    // from the one past the other panicked, the worker gone with its node
    // still counted outstanding, and the evaluation never ended)
    if let (Some(a), Some(b)) = (from, to)
        && a >= b
    {
        return mono.empty(v);
    }
    let fs = from.and_then(|p| eng.seg_for_pos(p));
    let ts = to.and_then(|p| eng.seg_for_pos(p));
    if let (Some(a), Some(b)) = (&fs, &ts)
        && a.id == b.id
    {
        return segment_part(eng, &*mono, a, f, from, to);
    }
    let mut acc = mono.empty(v);
    let start = match &fs {
        Some(s) => {
            acc = segment_part(eng, &*mono, s, f, from, None);
            Pos(s.lo.0 + 1)
        }
        None => Pos(0),
    };
    let end = ts.as_ref().map_or(Pos(u64::MAX), |s| s.lo);
    for sid in contributors(eng, f, start, end) {
        let s = eng.seg(sid);
        let x = segment_part(eng, &*mono, s, f, None, None);
        acc = mono.combine(v, acc, x);
    }
    if let Some(s) = &ts {
        let x = segment_part(eng, &*mono, s, f, None, to);
        acc = mono.combine(v, acc, x);
    }
    acc
}

thread_local! {
    /// A `next` read checked as it was filed ([`as_filed`]): the node its
    /// search ended at (None: the line's end), and whether that node is
    /// the contribution it answers.
    static AS_FILED: std::cell::Cell<Option<(Option<NodeId>, bool)>> = const { std::cell::Cell::new(None) };
}

/// `f` with the `next` searches on this thread checked as a commit filed
/// their reader (`commit`'s check of its own reads after its re-asks):
/// a node before `to` (the search's end then: the contribution it
/// answered, `item`, with it; None: the line's end) open now is taken as
/// committed with what it contributed. It was not open when the reader
/// was filed, so its commit, after the filing, asks the reader again if
/// what it contributes moves the answer. Taken as a stop, it refuted the
/// run on a change still to come: a node this commit had asked to run
/// again, which read this one as its stop, became this one's stop in
/// turn, each refuting the other's run for ever, one worker busy, the
/// rest idle (review's next_readers_follow_their_stops_across_splits,
/// hung at 16 threads on n11).
pub(crate) fn as_filed<T>(to: Option<NodeId>, item: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<(Option<NodeId>, bool)>);
    impl Drop for Reset {
        fn drop(&mut self) {
            AS_FILED.set(self.0);
        }
    }
    let _reset = Reset(AS_FILED.replace(Some((to, item))));
    f()
}

/// The first contribution to `f` after `after` (None: the start), or the
/// first node after it that has not committed yet and whose operation may
/// contribute `f` (`Operation::contributes`): a contribution that may still
/// come is not the first.
pub(crate) fn next_contribution(eng: &Engine, f: Field, after: Option<Pos>, me: NodeId) -> Next {
    // (checked as filed, `as_filed`: the nodes up to the filed end, where
    // it stands)
    let settled = match AS_FILED.get() {
        None => None,
        Some((None, incl)) => Some((None, incl)),
        Some((Some(n), incl)) => pos_of(eng, n).map(|p| (Some(p), incl)),
    };
    let mut cur: Option<SegId> = match after {
        Some(p) => eng.seg_for_pos(p).map(|s| s.id).or_else(|| eng.order.first()),
        None => eng.order.first(),
    };
    let mut lower = after;
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        let found = {
            let inner = seg.inner.read();
            let lo = lower.map_or(Unbounded, Excluded);
            let mut hit = None;
            let mut stepped = 0;
            for (p, id) in inner.nodes.range((lo, Unbounded)) {
                stepped += 1;
                // (the reader itself, running or committing, is neither
                // a stop of its own search nor its answer: it would wait
                // for itself, its commit re-asking it for ever)
                if *id == me {
                    continue;
                }
                // (a node to run, again or for the first time: its
                // contribution is not known, the one it made last may go)
                // (one before the search's filed end, open since, is
                // taken as committed, `as_filed`)
                let open = eng.node(*id).is_open()
                    && !settled.is_some_and(|(end, incl)| end.is_none_or(|e| if incl { *p <= e } else { *p < e }));
                if !open && let Some(&x) = inner.contribs.get(&f).and_then(|m| m.get(p)) {
                    hit = Some((
                        Next {
                            item: Some((*id, x)),
                            stop: Some(*id),
                        },
                        false,
                    ));
                    break;
                }
                if open {
                    hit = Some((
                        Next {
                            item: None,
                            stop: Some(*id),
                        },
                        true,
                    ));
                    break;
                }
            }
            eng.scanned.fetch_add(stepped, Ordering::Relaxed);
            hit
        };
        match found {
            Some((n, false)) => return n,
            Some((n, true)) => {
                // (asked outside the segment's lock: the node's text has
                // its own)
                let id = n.stop.expect("a hole");
                let h = eng.node(id);
                if eng.op(h.op()).contributes(&h.args(), eng.values(), f) {
                    return n;
                }
                let Some(p) = pos_of(eng, id) else {
                    // (gone meanwhile: searched again from where it was)
                    lower = Some(h.pos_hint());
                    cur = eng.seg_for_pos(h.pos_hint()).map(|s| s.id);
                    continue;
                };
                lower = Some(p);
                cur = eng.seg_for_pos(p).map(|s| s.id);
            }
            None => {
                lower = None;
                cur = eng.order.next(sid, seg.lo);
            }
        }
    }
    Next { item: None, stop: None }
}

/// A `next` as a value: `[node, value]`.
pub(crate) fn next_value(eng: &Engine, n: &Next) -> Option<ValueId> {
    let v = eng.values();
    n.item
        .map(|(id, x)| v.list(vec![v.int(i64::try_from(id.raw()).unwrap_or(0)), x]))
}

pub(crate) fn step(eng: &Engine, v: Option<ValueId>, s: Step) -> Option<ValueId> {
    let vals = eng.values();
    match s {
        Step::Present => Some(vals.bool(v.is_some())),
        Step::Index(i) => {
            let x = v?;
            vals.with_list(x, |xs| xs.get(i as usize).copied())
                .unwrap_or_else(|| vals.seq_nth(x, u64::from(i)))
        }
        Step::Last => {
            let x = v?;
            vals.with_list(x, |xs| xs.last().copied()).unwrap_or_else(|| {
                let n = vals.seq_len(x);
                (n > 0).then(|| vals.seq_nth(x, n - 1)).flatten()
            })
        }
        Step::Len => {
            let x = v?;
            vals.with(x, |val| match val {
                Value::List(xs) => Some(vals.int(xs.len() as i64)),
                Value::Str(s) => Some(vals.int(s.len() as i64)),
                Value::Nil => Some(vals.int(0)),
                Value::Seq(n) => Some(vals.int(i64::try_from(n.len).unwrap_or(i64::MAX))),
                _ => None,
            })
        }
        Step::Key(k) => {
            let x = v?;
            if let Some(ix) = assoc_index(vals, x) {
                return ix.get(&k).copied().flatten();
            }
            vals.with_list(x, |xs| {
                xs.iter()
                    .find_map(|&e| {
                        vals.with_list(e, |kv| (kv.first() == Some(&k)).then(|| kv.get(1).copied()))
                            .flatten()
                    })
                    .flatten()
            })
            .flatten()
        }
        // (nothing holds no key: false, as `Present` answers on nothing.
        // A client that looks at a list and notes what it used of it
        // (`Ctx::note_path`) says false for a key the list lacks, the list
        // undefined there too; answered none, the commit's check saw the
        // read move every time, and the run, asked again by it with no
        // site, ran for ever: pinlabdoc at -j1, a paragraph's ask of an
        // expanded font's ratio before any page had asked for one,
        // `Run::note_elink_asks`)
        Step::Has(k) => {
            let Some(x) = v else {
                return Some(vals.bool(false));
            };
            if let Some(ix) = assoc_index(vals, x) {
                return Some(vals.bool(ix.contains_key(&k)));
            }
            vals.with_list(x, |xs| {
                xs.iter()
                    .any(|&e| vals.with_list(e, |kv| kv.first() == Some(&k)).unwrap_or(false))
            })
            .map(|b| vals.bool(b))
        }
        Step::Proj(p) => {
            let Some(x) = v else {
                return eng.projection_of_none(p);
            };
            let proj = eng.projection(p)?;
            Some(proj(x, vals))
        }
        Step::Eq(k) => Some(vals.bool(v == Some(k))),
        Step::Within(k) => {
            let ks = vals.with_list(k, <[ValueId]>::to_vec)?;
            vals.with_list(v?, |xs| xs.iter().all(|x| ks.contains(x)))
                .map(|b| vals.bool(b))
        }
        Step::Holds(x) => vals.with_list(v?, |xs| xs.contains(&x)).map(|b| vals.bool(b)),
        Step::Covers(spec) => {
            let (k, n) = vals.with_list(spec, |s| Some((*s.first()?, vals.as_int(*s.get(1)?)?)))??;
            vals.with_list(v?, |xs| {
                xs.as_chunks::<3>().0.iter().any(|&[g, a, b]| {
                    g == k && vals.as_int(a).is_some_and(|a| a <= n) && vals.as_int(b).is_some_and(|b| n <= b)
                })
            })
            .map(|b| vals.bool(b))
        }
        Step::Cmp(k) => {
            let a = vals.as_int(v?)?;
            let b = vals.as_int(k)?;
            Some(vals.int(match a.cmp(&b) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }))
        }
        // (answered at a position only, `through_at`)
        Step::Derived(_) | Step::Names(_) => None,
        Step::Each(_) | Step::Indices(_) | Step::Keys(_) | Step::Rank(_) | Step::Ranks(_) | Step::Distinct => {
            unimplemented!("path step: next run")
        }
    }
}

/// An association list's keys at least this many: looked up through an
/// index ([`assoc_index`]), not passed over.
const ASSOC_INDEXED: usize = 32;

/// The index of association list `x` (a list of lists `[k, v, ..]`):
/// each key to the value of the first entry it heads (`None` for an entry
/// of the key alone), as [`Step::Key`] and [`Step::Has`] answer by
/// passing over it. Only for a list of [`ASSOC_INDEXED`] entries or more;
/// made once a list and values epoch (a value never changes, and an id
/// never names another value: a collected list's slot stays empty),
/// shared by the threads. A read-back child's output holds every key of
/// a document's `.aux` (tikz-cd: 397), and its parent looks up each name
/// it uses there, again when the child commits (`reask_parent`): passed
/// over, 6 000 reads of a 400-entry list cost 7 ms a commit (mc 80248).
fn assoc_index(vals: &Values, x: ValueId) -> Option<Arc<crate::values::FxHashMap<ValueId, Option<ValueId>>>> {
    type Ix = Arc<crate::values::FxHashMap<ValueId, Option<ValueId>>>;
    struct Shard {
        epoch: u64,
        map: crate::values::FxHashMap<ValueId, Ix>,
    }
    const SHARDS: usize = 16;
    // (entries kept per shard before it is emptied: a bound)
    const MAX: usize = 256;
    static S: std::sync::OnceLock<Box<[std::sync::Mutex<Shard>]>> = std::sync::OnceLock::new();
    if vals.with_list(x, <[ValueId]>::len)? < ASSOC_INDEXED {
        return None;
    }
    let s = S.get_or_init(|| {
        (0..SHARDS)
            .map(|_| {
                std::sync::Mutex::new(Shard {
                    epoch: u64::MAX,
                    map: crate::values::FxHashMap::default(),
                })
            })
            .collect()
    });
    let raw = x.raw();
    #[allow(clippy::cast_possible_truncation)]
    let sh = &s[(raw ^ (raw >> 29)) as usize % SHARDS];
    let e = vals.epoch();
    {
        let g = sh.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.epoch == e
            && let Some(ix) = g.map.get(&x)
        {
            return Some(ix.clone());
        }
    }
    let mut m = crate::values::FxHashMap::default();
    vals.with_list(x, |xs| {
        for &el in xs {
            vals.with_list(el, |kv| {
                if let Some(&k) = kv.first() {
                    m.entry(k).or_insert_with(|| kv.get(1).copied());
                }
            });
        }
    });
    let ix: Ix = Arc::new(m);
    let mut g = sh.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if g.epoch != e || g.map.len() >= MAX {
        g.epoch = e;
        g.map.clear();
    }
    g.map.insert(x, ix.clone());
    Some(ix)
}

/// `true` for an empty, zero, nil or unit value, `false` otherwise
/// (`ProjId::IS_EMPTY`).
pub(crate) fn is_empty_proj(x: ValueId, v: &crate::values::Values) -> ValueId {
    let e = v.with(x, |val| match val {
        Value::Unit | Value::Nil => true,
        Value::Bool(b) => !*b,
        Value::Int(i) => *i == 0,
        Value::Str(s) => s.is_empty(),
        Value::List(xs) => xs.is_empty(),
        Value::Seq(_) => false,
    });
    v.bool(e)
}

/// `p` applied to `v` (`PathId::WHOLE`: `v`).
pub(crate) fn apply_path(eng: &Engine, v: Option<ValueId>, p: PathId) -> Option<ValueId> {
    if p == PathId::WHOLE {
        return v;
    }
    if p == SITE {
        return v;
    }
    let steps = eng.path_steps(p)?;
    let mut cur = v;
    // (a step that does not apply gives none, and the steps after it
    // apply to none: `Present`, `Eq` and `Has` answer false there, as a view's
    // step that found nothing recorded it, `Ctx::at`)
    for s in steps {
        cur = step(eng, cur, *s);
    }
    cur
}

/// Whether path `p` runs the client's code (a projection's step): a
/// commit applies it after its segment's lock, never under it, where a
/// projection's allocations would take the allocator's lock while the
/// other threads wait for the segment.
/// A derived read's path (`Step::Derived`) too: its answer reads two
/// fields where its reader stands, which takes their segments' locks.
pub(crate) fn client_path(eng: &Engine, p: PathId) -> bool {
    p != PathId::WHOLE
        && p != SITE
        && eng.path_steps(p).is_some_and(|s| {
            s.iter()
                .any(|x| matches!(x, Step::Proj(_) | Step::Derived(_) | Step::Names(_)))
        })
}

/// The spec of a derived path's first step (`Step::Derived`), if it has one.
pub(crate) fn derived_spec(eng: &Engine, p: PathId) -> Option<ValueId> {
    if p == PathId::WHOLE || p == SITE {
        return None;
    }
    match eng.path_steps(p)?.first()? {
        Step::Derived(s) => Some(*s),
        _ => None,
    }
}

/// Whether path `p`'s answer rests on fields found from others where its
/// reader reads (`Step::Derived`, `Step::Names`): which they are may change
/// with no field the read recorded.
pub(crate) fn finds_fields(eng: &Engine, p: PathId) -> bool {
    p != PathId::WHOLE
        && p != SITE
        && eng
            .path_steps(p)
            .is_some_and(|s| matches!(s.first(), Some(Step::Derived(_) | Step::Names(_))))
}

/// The fields a read through `p` by `me`, recorded on `f`, rests on now
/// beside those it recorded ([`finds_fields`]): each gets a witness.
pub(crate) fn found_fields(
    eng: &Engine,
    me: NodeId,
    f: Field,
    p: PathId,
    anchor: NodeId,
    inclusive: bool,
) -> Vec<Field> {
    if let Some(spec) = derived_spec(eng, p) {
        return derived_field_at(eng, spec, anchor, inclusive)
            .filter(|&g| g != f)
            .into_iter()
            .collect();
    }
    names_spec(eng, p)
        .and_then(|s| s.fields_at(eng, me, anchor, inclusive))
        .map_or_else(Vec::new, |(gs, _)| gs.into_iter().filter(|&g| g != f).collect())
}

/// Whether `p` is a names read's path (`Step::Names`).
pub(crate) fn is_names(eng: &Engine, p: PathId) -> bool {
    names_spec(eng, p).is_some()
}

/// A names read's spec (`Step::Names`).
struct Names {
    list: Field,
    proj: ProjId,
    index: u32,
    known: ValueId,
    own: ValueId,
    class: ProjId,
    overlay: Option<Field>,
}

fn names_spec(eng: &Engine, p: PathId) -> Option<Names> {
    if p == PathId::WHOLE || p == SITE {
        return None;
    }
    let Step::Names(s) = *eng.path_steps(p)?.first()? else {
        return None;
    };
    let v = eng.values();
    let parts = v.with_list(s, <[ValueId]>::to_vec)?;
    let [list, proj, index, known, own, class, overlay] = parts[..] else {
        return None;
    };
    let proj_of = |x| v.as_int(x).and_then(|i| u16::try_from(i).ok()).map(ProjId);
    Some(Names {
        list: Field(list),
        proj: proj_of(proj)?,
        index: u32::try_from(v.as_int(index)?).ok()?,
        known,
        own,
        class: proj_of(class)?,
        overlay: (overlay != ValueId::UNIT).then_some(Field(overlay)),
    })
}

impl Names {
    /// The list's fields not known, and where they are read: at the read's
    /// anchor, or with an overlay before `me`'s placer. None where the list
    /// is none, or an alias.
    fn fields_at(
        &self,
        eng: &Engine,
        me: NodeId,
        anchor: NodeId,
        inclusive: bool,
    ) -> Option<(Vec<Field>, (NodeId, bool))> {
        let v = eng.values();
        let at = match self.overlay {
            Some(_) => (eng.node(me).parent?, false),
            None => (anchor, inclusive),
        };
        let x = reaching_at(eng, self.list, at.0, at.1)?.value?;
        if alias_of(v, x).is_some() {
            return None;
        }
        let names = step(eng, step(eng, Some(x), Step::Proj(self.proj)), Step::Index(self.index))?;
        let known = v.with_list(self.known, <[ValueId]>::to_vec)?;
        let gs = v.with_list(names, |xs| {
            xs.iter().filter(|x| !known.contains(x)).map(|&x| Field(x)).collect()
        })?;
        Some((gs, at))
    }

    /// The read's answer.
    fn answer(&self, eng: &Engine, me: NodeId, anchor: NodeId, inclusive: bool) -> bool {
        let v = eng.values();
        let Some((gs, at)) = self.fields_at(eng, me, anchor, inclusive) else {
            return false;
        };
        if gs.is_empty() {
            return true;
        }
        // (the reader's own are many, the names of a list few)
        let names: crate::values::FxHashSet<ValueId> = gs.iter().map(|g| g.0).collect();
        if v.with_list(self.own, |xs| xs.iter().any(|x| names.contains(x))) != Some(false) {
            return false;
        }
        let held = self
            .overlay
            .map(|o| reaching_at(eng, o, me, false).and_then(|r| r.value));
        gs.into_iter().all(|g| {
            let x = match held.filter(|&o| step(eng, o, Step::Has(g.0)) == Some(v.bool(true))) {
                Some(o) => step(eng, o, Step::Key(g.0)),
                None => reaching_at(eng, g, at.0, at.1).and_then(|r| r.value),
            };
            x.filter(|&x| alias_of(v, x).is_none())
                .and_then(|x| step(eng, Some(x), Step::Proj(self.class)))
                .and_then(|c| v.as_int(c))
                .is_some_and(|c| c >= 0)
        })
    }
}

/// The field a derived read's spec names where `base` has value `v`:
/// `prefix`, the digits of `v + j`, `suffix`.
pub(crate) fn derived_name(vals: &Values, spec: ValueId, v: Option<ValueId>) -> Option<Field> {
    let parts = vals.with_list(spec, <[ValueId]>::to_vec)?;
    let [_, prefix, j, suffix] = parts[..] else {
        return None;
    };
    let v = v.and_then(|x| vals.as_int(x)).unwrap_or(0);
    let n = v.checked_add(vals.as_int(j)?)?;
    let name = format!("{}{n}{}", vals.as_str(prefix)?, vals.as_str(suffix)?);
    Some(Field(vals.str(&name)))
}

/// The base field of a derived read's spec.
pub(crate) fn derived_base(vals: &Values, spec: ValueId) -> Option<Field> {
    vals.with_list(spec, |xs| xs.first().copied()).flatten().map(Field)
}

/// The field a derived read at `anchor` names now (None: the anchor gone).
pub(crate) fn derived_field_at(eng: &Engine, spec: ValueId, anchor: NodeId, inclusive: bool) -> Option<Field> {
    let base = derived_base(eng.values(), spec)?;
    let v = reaching_at(eng, base, anchor, inclusive)?;
    derived_name(eng.values(), spec, v.value)
}

/// A read through path `p` at `anchor` (`At::Before`/`AfterOwn`, the
/// reader's own position as `Before` itself) of the definition `r`: a
/// derived path answers its composed look-up there, a names path its own
/// for reader `me`, any other `through`.
pub(crate) fn through_at(
    eng: &Engine,
    me: NodeId,
    r: Reaching,
    p: PathId,
    anchor: NodeId,
    inclusive: bool,
) -> Option<ValueId> {
    if let Some(s) = names_spec(eng, p) {
        return Some(eng.values().bool(s.answer(eng, me, anchor, inclusive)));
    }
    let Some(spec) = derived_spec(eng, p) else {
        return through(eng, r, p);
    };
    let g = derived_field_at(eng, spec, anchor, inclusive)?;
    let x = reaching_at(eng, g, anchor, inclusive)?.value;
    let steps = eng.path_steps(p)?;
    let mut cur = x;
    for s in &steps[1..] {
        cur = step(eng, cur, *s);
    }
    cur
}

/// `Reaching` through a path, `SITE` giving the defining node.
pub(crate) fn through(eng: &Engine, r: Reaching, p: PathId) -> Option<ValueId> {
    if p == SITE {
        return r.by.map(|n| eng.values().int(i64::try_from(n.raw()).unwrap_or(0)));
    }
    apply_path(eng, r.value, p)
}

/// A node's label now, under its segment's read lock; None when gone.
pub(crate) fn pos_of(eng: &Engine, n: NodeId) -> Option<Pos> {
    let node = eng.node(n);
    loop {
        if node.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(node.seg_hint());
        let inner = seg.inner.read();
        let p = node.pos_hint();
        if inner.nodes.get(&p) == Some(&n) {
            return Some(p);
        }
        if node.state() == State::Gone {
            return None;
        }
    }
}

/// The unit's start as an exclusive lower bound.
pub(crate) fn unit_start(eng: &Engine, me: &Node) -> Pos {
    Pos(eng.unit(me.unit).start.0 - 1)
}

/// The `i`-th pushed sibling after `me` (placements skipped), as a value
/// naming its text: `[op, node, args]`; None past the unit's end.
pub(crate) fn following(eng: &Engine, me: &Node, i: usize) -> Option<Arc<Node>> {
    following_on(eng, me, i, &mut None)
}

/// Each node a read of `me`'s siblings up to the `i`-th passes over, the
/// `i`-th itself included, or every node to the unit's end when there is
/// none: what its answer rests on (`commit::file_pullers`).
pub(crate) fn following_passed(eng: &Engine, me: &Node, i: usize, mut each: impl FnMut(&Arc<Node>)) {
    let mut ps = SiblingParents::of(me);
    let mut cur = Some(me.seg_hint());
    let mut lower = Some(me.pos_hint());
    let mut first = true;
    let mut k = 0usize;
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit != me.unit {
            return;
        }
        {
            let inner = seg.inner.read();
            if first {
                let p = me.pos_hint();
                if me.state() != State::Gone && (me.seg_hint() != sid || inner.nodes.get(&p) != Some(&me.id)) {
                    drop(inner);
                    cur = Some(me.seg_hint());
                    lower = Some(me.pos_hint());
                    continue;
                }
                first = false;
                lower = Some(p);
                ps = SiblingParents::of(me);
            }
            let lo = lower.map_or(Unbounded, Excluded);
            for (_, id) in inner.nodes.range((lo, Unbounded)) {
                let n = eng.node(*id);
                each(n);
                if ps.takes(eng, n) {
                    if k == i {
                        return;
                    }
                    k += 1;
                }
            }
        }
        lower = None;
        cur = eng.order.next(sid, seg.lo);
    }
}

/// `following`, going on from `at`, the `j`-th sibling an earlier call
/// found, where `j < i` (siblings read one after another cost one pass,
/// not one from `me` each); `at` becomes this answer.
pub(crate) fn following_on(eng: &Engine, me: &Node, i: usize, at: &mut Option<(usize, NodeId)>) -> Option<Arc<Node>> {
    let (mut k, from): (usize, &Node) = match *at {
        Some((j, n)) if j < i => (j + 1, eng.node(n)),
        _ => (0, me),
    };
    let mut cur = Some(from.seg_hint());
    let mut lower = Some(from.pos_hint());
    let hit = following_from(eng, me, from, i, &mut k, &mut cur, &mut lower);
    *at = hit.as_ref().map(|n| (i, n.id));
    hit
}

fn following_from(
    eng: &Engine,
    me: &Node,
    from: &Node,
    i: usize,
    k: &mut usize,
    cur: &mut Option<SegId>,
    lower: &mut Option<Pos>,
) -> Option<Arc<Node>> {
    let mut ps = SiblingParents::of(me);
    let mut first = true;
    while let Some(sid) = *cur {
        let seg = eng.seg(sid);
        if seg.unit != me.unit {
            return None;
        }
        let hit = {
            let inner = seg.inner.read();
            // (where the walk starts, read under the lock: a label read
            // before a relabel would start it before `from`)
            if first {
                let p = from.pos_hint();
                if from.state() != State::Gone && (from.seg_hint() != sid || inner.nodes.get(&p) != Some(&from.id)) {
                    drop(inner);
                    *cur = Some(from.seg_hint());
                    *lower = Some(from.pos_hint());
                    continue;
                }
                first = false;
                *lower = Some(p);
                ps = SiblingParents::of(me);
            }
            let lo = lower.map_or(Unbounded, Excluded);
            let mut hit = None;
            let mut stepped = 0;
            for (_, id) in inner.nodes.range((lo, Unbounded)) {
                stepped += 1;
                let n = eng.node(*id);
                if !ps.takes(eng, n) {
                    continue;
                }
                if *k == i {
                    hit = Some(n.clone());
                    break;
                }
                *k += 1;
            }
            eng.scanned.fetch_add(stepped, Ordering::Relaxed);
            hit
        };
        if hit.is_some() {
            return hit;
        }
        *lower = None;
        *cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The parents a sibling of `me` may have: `me`'s, then its parent's,
/// up to the line's top (a placed node's siblings are the later
/// placements of its parent and, past them, its parent's siblings). A
/// candidate parent is one of those by its depth (`Node::depth`): one as
/// deep as `me`'s parent or deeper, `me`'s own placements among them, is
/// none, and one above is the ancestor that many steps up. The chain above
/// `me`'s parent is walked only as far as a candidate needs, once: a
/// node deep in a continuation chain (each step its predecessor's
/// placement) checked against its own placements walks none of it.
pub(crate) struct SiblingParents {
    me: NodeId,
    at: Pos,
    parent: Option<NodeId>,
    /// `parent`'s depth
    depth: u32,
    /// `parent`'s ancestors found so far, nearest first
    above: Vec<NodeId>,
}

impl SiblingParents {
    pub(crate) fn of(me: &Node) -> SiblingParents {
        SiblingParents {
            me: me.id,
            at: me.pos_hint(),
            parent: me.parent,
            depth: me.depth.saturating_sub(1),
            above: Vec::new(),
        }
    }

    fn has(&mut self, eng: &Engine, p: Option<NodeId>) -> bool {
        let Some(q) = p else {
            return true;
        };
        if p == self.parent {
            return true;
        }
        let Some(parent) = self.parent else {
            return false;
        };
        let dq = eng.node(q).depth;
        if dq >= self.depth {
            return false;
        }
        let up = (self.depth - dq) as usize;
        while self.above.len() < up {
            let from = self.above.last().copied().unwrap_or(parent);
            let Some(x) = eng.node(from).parent else {
                return false;
            };
            self.above.push(x);
        }
        self.above[up - 1] == q
    }

    /// Whether `n` is a sibling of `me` whatever its state and claimer: one
    /// whose change may move `me`'s reads of its siblings.
    pub(crate) fn may_take(&mut self, eng: &Engine, n: &Node) -> bool {
        eng.op(n.op()).sibling() && self.has(eng, n.parent)
    }

    /// Whether `n` is a sibling a claim of `me` may take.
    pub(crate) fn takes(&mut self, eng: &Engine, n: &Node) -> bool {
        n.state() != State::Gone
            && eng.op(n.op()).sibling()
            && !n.held_before(eng, self.me, self.at)
            && self.has(eng, n.parent)
    }
}

pub(crate) fn text_value(eng: &Engine, n: &Node) -> ValueId {
    let v = eng.values();
    let args = n.args();
    v.list(vec![
        v.int(i64::from(n.op().0)),
        v.int(i64::try_from(n.id.raw()).unwrap_or(0)),
        v.list_from(&args),
    ])
}

/// The current answer to a recorded read of `me`, through its path: what a
/// re-ask compares with `seen`. A re-ask that finds the same answer leaves
/// the reader standing; that is the whole of validation.
pub(crate) fn answer(eng: &Engine, me: &Node, kind: &ReadKind, path: PathId) -> Option<ValueId> {
    answer_in(eng, me, kind, path, &mut FoldMemo::new())
}

/// The folds one pass of answers computed, by range: a node's reads
/// through many paths of one range fold it once. Each with what it met
/// ([`on_one_layout`]): a range's labels name other nodes once one of
/// those moved.
pub(crate) type FoldMemo = Vec<((Field, Pos, Pos), ValueId, Box<[Met]>)>;

/// `fold`, from `memo` where this pass computed it and nothing it met
/// moved since; what that met is met again by the read asking.
pub(crate) fn fold_in(eng: &Engine, f: Field, from: Pos, to: Pos, memo: &mut FoldMemo) -> ValueId {
    if WATCHING.get() == 0 {
        // (readers of one field from one start, asked in order of their
        // ends (`reask_ranges_in`): each goes on from the last one's fold,
        // `fold(from, to)` = `fold(from, b)` + `fold(b - 1, to)` for
        // `from < b <= to`, so asking them all folds the field once, not
        // once a reader: openmoji's `lines` readers, one a piece, asked at
        // each sibling a run claimed, each folding every segment from the
        // document's start, accl 23214, 23227)
        let prev = memo.iter().position(|e| e.0.0 == f && e.0.1 == from && e.2.is_empty());
        if let Some(i) = prev {
            let ((_, _, b), x, _) = memo[i];
            if b == to {
                return x;
            }
            if b > from && b < to {
                let mono = eng.monoid(f);
                let y = mono.combine(eng.values(), x, fold(eng, f, Some(Pos(b.0 - 1)), Some(to)));
                memo[i] = ((f, from, to), y, Box::default());
                return y;
            }
        }
        let x = fold(eng, f, Some(from), Some(to));
        match prev {
            Some(i) => memo[i] = ((f, from, to), x, Box::default()),
            None => memo.push(((f, from, to), x, Box::default())),
        }
        return x;
    }
    let key = (f, from, to);
    if let Some(e) = memo.iter().find(|e| e.0 == key && e.2.iter().all(|m| stands(eng, m))) {
        MET.with_borrow_mut(|m| m.extend_from_slice(&e.2));
        return e.1;
    }
    let start = MET.with_borrow(Vec::len);
    let x = fold(eng, f, Some(from), Some(to));
    let seen: Box<[Met]> = MET.with_borrow(|m| m[start..].into());
    memo.retain(|e| e.0 != key);
    memo.push((key, x, seen));
    x
}

/// Whether recorded read `rd` of `me` still holds: its answer is what it
/// saw, or it read a guess of a placement's output that has not run yet
/// (`Ctx::placed_output_or`), or one of a node that has never committed
/// (no placement of a run before stands for it: a run again is answered
/// the guess again).
pub(crate) fn holds(eng: &Engine, me: &Node, rd: &crate::node::ReadRec, memo: &mut FoldMemo) -> bool {
    if let ReadKind::Placed { i, guess: true } = *rd.kind() {
        let Some(r) = me.run_record() else {
            return true;
        };
        if let Some(&c) = r.placed.get(i)
            && eng.node(c).state() != State::Gone
            && eng.node(c).run_record().is_none()
        {
            return true;
        }
    }
    answer_in(eng, me, rd.kind(), rd.path(), memo) == rd.seen()
}

/// What reached a field at a node when last looked for, over the checks of
/// one commit's reads ([`holds_filed`]): direct mapped, a read of another
/// field in the same place taking it over.
#[allow(clippy::type_complexity)]
pub(crate) struct ReachMemo(Box<[Option<(Field, Anchor, Option<Reaching>)>]>);

impl ReachMemo {
    const SLOTS: usize = 1024;

    /// Room for a check of `reads` reads; none for a few, looked for each.
    pub(crate) fn new(reads: usize) -> ReachMemo {
        let n = if reads < Self::SLOTS { 0 } else { Self::SLOTS };
        ReachMemo(vec![None; n].into_boxed_slice())
    }
}

/// [`holds`] of a read of `me` that is filed, one of many checked one after
/// another: what reaches a field at a node is looked for once and each read
/// of it takes its own path from there. A definition filed since then found
/// the reads filed and asked `me` again, as one filed after this check does.
/// (A picture reads some 5 300 fields of its parent in 93 000 reads: 167 ms
/// of its commit, each looked for anew.)
pub(crate) fn holds_filed(
    eng: &Engine,
    me: &Node,
    rd: &crate::node::ReadRec,
    memo: &mut FoldMemo,
    reach: &mut ReachMemo,
) -> bool {
    let path = rd.path();
    let ReadKind::Field { f, at } = *rd.kind() else {
        return holds(eng, me, rd, memo);
    };
    let (n, incl) = match at {
        Anchor::Me => (me.id, false),
        Anchor::Before(n) => (n, false),
        Anchor::AfterOwn(n) => (n, true),
        Anchor::End(_) | Anchor::Final => return holds(eng, me, rd, memo),
    };
    // (one that looks elsewhere on the line too: its own way)
    if reach.0.is_empty() || f == eng.depth_field || finds_fields(eng, path) {
        return holds(eng, me, rd, memo);
    }
    let h = crate::values::hash_words(n.raw(), &[f.0.raw(), u64::from(incl)]);
    let k = usize::try_from(h % ReachMemo::SLOTS as u64).unwrap_or(0);
    let r = match reach.0[k] {
        Some((g, a, r)) if g == f && a == at => r,
        _ => {
            let r = on_one_layout(eng, || reaching_at(eng, f, n, incl));
            reach.0[k] = Some((f, at, r));
            r
        }
    };
    r.and_then(|r| through(eng, r, path)) == rd.seen()
}

/// [`answer`], its folds from `memo`, on one layout ([`on_one_layout`]).
pub(crate) fn answer_in(
    eng: &Engine,
    me: &Node,
    kind: &ReadKind,
    path: PathId,
    memo: &mut FoldMemo,
) -> Option<ValueId> {
    on_one_layout(eng, || answer_on_layout(eng, me, kind, path, memo))
}

fn answer_on_layout(eng: &Engine, me: &Node, kind: &ReadKind, path: PathId, memo: &mut FoldMemo) -> Option<ValueId> {
    match kind {
        ReadKind::Field { f, at } => {
            if *f == eng.depth_field {
                let d = depth_of(eng, me.id)?;
                return apply_path(eng, Some(eng.values().int(i64::from(d))), path);
            }
            let (r, pos) = match *at {
                Anchor::Me => (reaching_at(eng, *f, me.id, false)?, Some((me.id, false))),
                Anchor::Before(n) => (reaching_at(eng, *f, n, false)?, Some((n, false))),
                Anchor::AfterOwn(n) => (reaching_at(eng, *f, n, true)?, Some((n, true))),
                Anchor::End(u) => (reaching_visible(eng, *f, Pos(eng.unit(u).end.0 - 1), true), None),
                Anchor::Final => (final_reaching(eng, *f), None),
            };
            match pos {
                Some((n, incl)) => through_at(eng, me.id, r, path, n, incl),
                None => through(eng, r, path),
            }
        }
        ReadKind::Env { f } => apply_path(eng, env_value(eng, *f), path),
        ReadKind::Fold { f, from, to, incl } => {
            let (from_n, to_n) = (from, to);
            // (a bound gone: no value, through the path as the run took
            // it, `Ctx::fold_value`; a view's step on none answers too)
            let from = match from {
                Some(n) => pos_of(eng, *n),
                None => Some(unit_start(eng, me)),
            };
            let to = match to {
                Some(n) => pos_of(eng, *n),
                None => pos_of(eng, me.id),
            };
            let (Some(from), Some(to)) = (from, to) else {
                return apply_path(eng, None, path);
            };
            trace_inverted(eng, "answer", me, *f, (*from_n, from), (*to_n, end_of(to, *incl)));
            apply_path(eng, Some(fold_in(eng, *f, from, end_of(to, *incl), memo)), path)
        }
        ReadKind::Next { f, after } => {
            let after = match after {
                Some(n) => Some(pos_of(eng, *n)?),
                None => Some(unit_start(eng, me)),
            };
            let n = next_contribution(eng, *f, after, me.id);
            apply_path(eng, next_value(eng, &n), path)
        }
        ReadKind::Placed { i, .. } => {
            let r = me.run_record()?;
            let c = *r.placed.get(*i)?;
            let child = eng.node(c);
            if child.state() == State::Gone {
                return None;
            }
            apply_path(eng, child.run_record().map(|r| r.output), path)
        }
        ReadKind::Following { i } => {
            let n = following(eng, me, *i)?;
            apply_path(eng, Some(text_value(eng, &n)), path)
        }
        ReadKind::Hole => apply_path(eng, hole_value(eng, hole_before(eng, me)), path),
    }
}

/// The first text node (`Operation::text`) of `me`'s unit before it that
/// has not committed and may still (`Node::awaitable`: not one whose run
/// panicked, held for the evaluation's decision); None when every one has. Each
/// segment's count of such nodes passes over the segments without one.
/// Not the unit's other nodes (what the client sets beside the text to
/// work on it: its pages, finishers, writers, which may wait on text
/// after `me`), nor another unit's (a file read back, made after a node
/// of this one, is read at the end of the text it follows).
pub(crate) fn hole_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    // (none before the line's first segment: from it)
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            return None;
        }
        // (a unit made after one of my unit's nodes lies inside its range)
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            if inner.holes > 0 {
                for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))) {
                    let n = eng.node(*id);
                    if *id != me.id && n.unit == me.unit && n.awaitable() && eng.op(n.op()).text() {
                        return Some(*id);
                    }
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The last node of a settling operation (`Operation::settles_at_quiet`,
/// a page's routine) between `lo` and `me` on the line that has not
/// committed (`Node::awaitable`): what it will define is not filed yet.
pub(crate) fn settling_hole_between(eng: &Engine, me: &Node, lo: Pos) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let mut found = None;
    let mut cur = eng.seg_for_pos(lo).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            break;
        }
        let inner = seg.inner.read();
        if inner.holes > 0 {
            for (_, id) in inner.nodes.range((Excluded(lo), Excluded(to))) {
                let n = eng.node(*id);
                if *id != me.id && n.awaitable() && eng.op(n.op()).settles_at_quiet() {
                    found = Some(*id);
                }
            }
        }
        drop(inner);
        cur = eng.order.next(sid, seg.lo);
    }
    found
}

/// The first node before `me` in its unit that has not committed (as
/// [`hole_before`]) whose operation says it may define one of `fields`
/// (`Operation::may_define`), with the first hole of all: a run that
/// waits for the text before it only where that text can change what it
/// read.
pub(crate) fn hole_before_defining(eng: &Engine, me: &Node, fields: &[Field]) -> (Option<NodeId>, Option<NodeId>) {
    let Some(to) = pos_of(eng, me.id) else {
        return (None, None);
    };
    let from = unit_start(eng, me);
    let v = eng.values();
    let names: Vec<String> = fields.iter().filter_map(|f| v.as_str(f.0)).collect();
    let mut first: Option<NodeId> = None;
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            break;
        }
        if seg.unit == me.unit {
            let holes: Vec<NodeId> = {
                let inner = seg.inner.read();
                if inner.holes == 0 {
                    Vec::new()
                } else {
                    inner
                        .nodes
                        .range((Excluded(from), Excluded(to)))
                        .map(|(_, id)| *id)
                        .filter(|id| {
                            let n = eng.node(*id);
                            *id != me.id && n.unit == me.unit && n.awaitable() && eng.op(n.op()).text()
                        })
                        .collect()
                }
            };
            for id in holes {
                first = first.or(Some(id));
                let n = eng.node(id);
                let may = match eng.op(n.op()).may_define(&n.args(), v) {
                    crate::api::MayDefine::Nothing => false,
                    crate::api::MayDefine::Any => true,
                    crate::api::MayDefine::Names(ns) => ns.iter().any(|f| fields.contains(f)),
                    crate::api::MayDefine::Prefixes(ps) => {
                        names.iter().any(|f| ps.iter().any(|p| f.starts_with(p.as_str())))
                    }
                };
                if may {
                    return (Some(id), first);
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    (None, first)
}

/// The nodes before `me` in its unit that have not committed (as
/// [`hole_before_defining`]) and whose operation names what they may
/// define (`MayDefine::Names`, `MayDefine::Prefixes`), each with that
/// set, in order: what a run's first reads wait for
/// (`Ctx::wait_for_first_definer`). Not a node that may define anything
/// (`MayDefine::Any`): every read after it would wait for it, the text
/// after it in order; nor one that runs only once the line is quiet or
/// whose run panicked on inputs that hold (as [`open_before`]).
pub(crate) fn holes_naming_definitions(eng: &Engine, me: &Node) -> Vec<(NodeId, crate::api::MayDefine)> {
    let Some(to) = pos_of(eng, me.id) else {
        return Vec::new();
    };
    let from = unit_start(eng, me);
    let v = eng.values();
    let mut out = Vec::new();
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            break;
        }
        if seg.unit == me.unit {
            let holes: Vec<NodeId> = {
                let inner = seg.inner.read();
                if inner.holes == 0 {
                    Vec::new()
                } else {
                    inner
                        .nodes
                        .range((Excluded(from), Excluded(to)))
                        .map(|(_, id)| *id)
                        .filter(|id| {
                            let n = eng.node(*id);
                            let op = eng.op(n.op());
                            *id != me.id && n.unit == me.unit && n.awaitable() && op.text() && !op.final_only()
                        })
                        .collect()
                }
            };
            for id in holes {
                let n = eng.node(id);
                match eng.op(n.op()).may_define(&n.args(), v) {
                    m @ (crate::api::MayDefine::Names(_) | crate::api::MayDefine::Prefixes(_)) => out.push((id, m)),
                    crate::api::MayDefine::Nothing | crate::api::MayDefine::Any => {}
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    out
}

/// The nearest node before `me` in its unit that has not committed (as
/// [`holes_naming_definitions`]) and whose scope brackets are known only
/// by running it (`Effect::Pending`): the scope `me` reads may be one it
/// opens or closes (`Ctx::wait_for_scope_opener`).
pub(crate) fn hole_with_pending_brackets(eng: &Engine, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    let v = eng.values();
    let mut last = None;
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            break;
        }
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            if inner.holes != 0 {
                for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))) {
                    let n = eng.node(*id);
                    let op = eng.op(n.op());
                    if *id != me.id
                        && n.unit == me.unit
                        && n.awaitable()
                        && op.text()
                        && !op.final_only()
                        && op.effect(&n.args(), v) == crate::api::Effect::Pending
                    {
                        last = Some(*id);
                    }
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    last
}

/// The first node before `me` in its unit that is to run, again or for
/// the first time (`Node::is_open`), and that a run of this pass can bring
/// a commit of: while one is, what `me` read before it may be a guess its
/// run will change. Not one of an operation that runs only once the line
/// is quiet (`Operation::final_only`) or one whose run panicked on inputs
/// that hold (`Node::held_panic`), as for [`unsettled_before`]: a stuck
/// run went on waiting for such a node, `park_waiting` found it settled
/// and queued the run again, and the build ran it for ever and never said
/// it was stuck (`latex_starray_starray` on a branch of relative registers).
pub(crate) fn open_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            return None;
        }
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))) {
                let n = eng.node(*id);
                if *id != me.id
                    && n.unit == me.unit
                    && n.is_open()
                    && !eng.op(n.op()).final_only()
                    && !n.held_panic.load(Ordering::Acquire)
                {
                    return Some(*id);
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The first node before `me` in its unit that has something left to
/// commit in this pass: to run, again or for the first time, or running,
/// its commit's walks still going (`Ctx::wait_settled`). A node taken by
/// a claim, its run ending (`RunningInert`), is not: its claimer holds its
/// text, and it commits nothing. Nor is a node of an operation that runs
/// only once the line is quiet (`Operation::final_only`: the output's
/// writers, a page's PDF side), which nothing an evaluation needs may
/// wait on, nor one whose run panicked on inputs that hold
/// (`Node::held_panic`), whose commit no run of this pool brings: waited
/// for, each was dirty until the line was quiet, the waiting run was let
/// go there, parked on it again and the quiet point let it go again, for
/// ever (a minted listing's `\write18` after a page shipped as PDF: its
/// page's PDF side stands before it; the gate's latexmk_minted at -j1
/// and -j8 past 300 s, lectures and handin-doc at -j1 "ran N times").
pub(crate) fn unsettled_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    unsettled_before_where(eng, me, |_| true)
}

/// [`unsettled_before`] but for nodes whose operation may define nothing
/// (`Operation::may_define`): their run moves no read of mine. One whose
/// output its placer takes (a picture's child) moves the placer, which is
/// to run again from that child's commit and is waited for then.
pub(crate) fn unsettled_definer_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let v = eng.values();
    unsettled_before_where(eng, me, |n| {
        !matches!(eng.op(n.op()).may_define(&n.args(), v), crate::api::MayDefine::Nothing)
    })
}

fn unsettled_before_where(eng: &Engine, me: &Node, counts: impl Fn(&Node) -> bool) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            return None;
        }
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))) {
                let n = eng.node(*id);
                if *id != me.id
                    && n.unit == me.unit
                    && matches!(n.state(), State::Dirty | State::Running | State::RunningDirty)
                    && !eng.op(n.op()).final_only()
                    && !n.held_panic.load(Ordering::Acquire)
                    && counts(n)
                {
                    return Some(*id);
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The last node before `me` in its unit, back to the one of its own
/// operation before it, that has something left to commit in this pass
/// ([`unsettled_before`]): the text of its own page, for a page's routine.
/// Not its placer nor that one's: any of them may be waiting, or come to
/// wait, for what `me` makes (`Ctx::wait_for_placed`), and each would wait
/// for the other.
pub(crate) fn unsettled_since_last_alike(eng: &Engine, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    let placers: Vec<NodeId> = std::iter::successors(me.parent, |&p| eng.placed_node(p)?.parent).collect();
    // (several of its operation side by side, two pages fired at one place:
    // the text before the first of them is all of theirs)
    let mut beside = true;
    let mut cur = eng.seg_for_pos(to).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))).rev() {
                let n = eng.node(*id);
                if n.unit != me.unit {
                    continue;
                }
                if n.op() == me.op() {
                    if beside {
                        continue;
                    }
                    return None;
                }
                beside = false;
                if matches!(n.state(), State::Dirty | State::Running | State::RunningDirty)
                    && !eng.op(n.op()).final_only()
                    && !n.held_panic.load(Ordering::Acquire)
                    && !placers.contains(id)
                {
                    return Some(*id);
                }
            }
        }
        if seg.lo <= from {
            return None;
        }
        cur = eng.order.prev(sid, seg.lo);
    }
    None
}

/// The first node after position `at` in unit `u` that is to run again
/// (dirty or at work) and that those after it may wait for
/// (`sched::hold_for`: not the page loop's nor a quiet point's, and not
/// one of a chain, which waits by its own moves): the front of a node an
/// edit removed at `at` (`sched::mark_front`).
pub(crate) fn to_run_after(eng: &Engine, at: Pos, u: crate::api::UnitId) -> Option<NodeId> {
    let end = eng.unit(u).end;
    let mut cur = eng.seg_for_pos(at).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= end {
            return None;
        }
        if seg.unit == u {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(at), Unbounded)) {
                let n = eng.node(*id);
                if n.unit != u || !matches!(n.state(), State::Dirty | State::Running | State::RunningDirty) {
                    continue;
                }
                let op = eng.op(n.op());
                if !op.chains() && !op.works_at_frontier() && !op.final_only() && !n.held_panic.load(Ordering::Acquire)
                {
                    return Some(*id);
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The nearest node before `me` in its unit that is a piece of the text
/// (`Operation::text`) asked again since it committed: dirty or running.
/// What a run that would end the job's text at `me` (a fatal error's
/// claim of every node after it, `Ctx::wait_text_before`) waits for:
/// made while such a piece is to run again, it rests on that piece's
/// last answer, which its run is about to replace. A piece not committed
/// yet (a hole) is not waited for: a read-on, the way a piece meets the
/// input's end, waits for those already (`Ctx::hole_before`), and a
/// fatal error met otherwise ends the job at once, no piece after it
/// begun (`fatal::a_fatal_error_ends_the_job_before_an_included_file`:
/// waiting for the first piece's first run, eight threads ran the
/// included file's). The page layer's nodes, which wait on text after
/// `me`, are not looked at.
pub(crate) fn text_to_run_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let from = unit_start(eng, me);
    let mut cur = eng.seg_for_pos(to).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))).rev() {
                let n = eng.node(*id);
                if *id != me.id
                    && n.unit == me.unit
                    && eng.op(n.op()).text()
                    && n.committed()
                    && matches!(n.state(), State::Dirty | State::Running | State::RunningDirty)
                    && !n.held_panic.load(Ordering::Acquire)
                {
                    return Some(*id);
                }
            }
        }
        if seg.lo <= from {
            return None;
        }
        cur = eng.order.prev(sid, seg.lo);
    }
    None
}

/// A node of `me`'s unit between position `from` (excluded) and `me` that
/// is to run again: dirty (queued, or parked), or running and asked again
/// meanwhile. For the frontier's release (`sched::Pool::release_past_only`): a
/// run let go past such a node read what that node had yet to define. One
/// running for the first time does not count: what it defines is guessed
/// at, as everywhere (counted, every held run waited for the runs between
/// the frontier and it, and the page loop, which waits for the held run's
/// text, with them: beamer cold -j8 5.4 s to 6.2 s, a label typed at -j8
/// 379 ms to 543 ms, accl 24653).
pub(crate) fn dirty_between(eng: &Engine, from: Pos, me: &Node) -> Option<NodeId> {
    let to = pos_of(eng, me.id)?;
    let mut cur = eng.seg_for_pos(from).map(|s| s.id).or_else(|| eng.order.first());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.lo >= to {
            return None;
        }
        if seg.unit == me.unit {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((Excluded(from), Excluded(to))) {
                let n = eng.node(*id);
                if *id != me.id
                    && n.unit == me.unit
                    && matches!(n.state(), State::Dirty | State::RunningDirty)
                    && !eng.op(n.op()).final_only()
                    && !n.held_panic.load(Ordering::Acquire)
                {
                    return Some(*id);
                }
            }
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// The last node before `me` in its unit whose last commit moved a read of
/// their chain (`sched::note_move`) and that is yet to commit again; none
/// where every such node has settled.
pub(crate) fn mover_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let open: Vec<NodeId> = eng
        .movers
        .lock()
        .iter()
        .copied()
        .filter(|&x| {
            x != me.id
                && eng.placed_node(x).is_some_and(|n| {
                    n.unit == me.unit
                        && matches!(n.state(), State::Dirty | State::Running | State::RunningDirty)
                        && !n.held_panic.load(Ordering::Acquire)
                })
        })
        .collect();
    if open.is_empty() {
        return None;
    }
    on_one_layout(eng, || {
        let to = pos_of(eng, me.id)?;
        open.iter()
            .filter_map(|&x| pos_of(eng, x).filter(|&p| p < to).map(|p| (p, x)))
            .max_by_key(|&(p, _)| p)
            .map(|(_, x)| x)
    })
}

/// The last node before `me` in its unit that an edit asked to run again
/// and that has not committed since (`Node::edited`); none where every such
/// node has.
pub(crate) fn edited_before(eng: &Engine, me: &Node) -> Option<NodeId> {
    let open: Vec<NodeId> = eng
        .edited
        .lock()
        .iter()
        .copied()
        .filter(|&x| {
            x != me.id
                && eng.placed_node(x).is_some_and(|n| {
                    // (clean: it committed, and has yet to say what goes on
                    // for it, `sched::edited_goes_on`; its mark goes then)
                    n.unit == me.unit
                        && !matches!(n.state(), State::Gone | State::Inert | State::RunningInert)
                        && !n.held_panic.load(Ordering::Acquire)
                })
        })
        .collect();
    if open.is_empty() {
        return None;
    }
    on_one_layout(eng, || {
        let to = pos_of(eng, me.id)?;
        open.iter()
            .filter_map(|&x| pos_of(eng, x).filter(|&p| p < to).map(|p| (p, x)))
            .max_by_key(|&(p, _)| p)
            .map(|(_, x)| x)
    })
}

/// An unsettled node among those whose definitions `r`, `me`'s last run,
/// read, that moved a reader at its last commit (`Node::moves`): it may
/// move them again; or that an edit asked to run again and that has not
/// committed since (`Node::edited`): what it defines is not known. The
/// page loop's rests do not count. Not the edited node's own `moves`,
/// which the last evaluation's commit order set: a reader of 64 edited
/// definers waited for those whose last commit came after it had read
/// and ran beside the rest, again at each of their commits
/// (`block_heads::a_blocks_definers_run_before_the_readers_they_re_ask`,
/// -j8).
pub(crate) fn open_definer_before(eng: &Engine, me: &Node, r: &crate::node::RunRecord) -> Option<NodeId> {
    r.sources.iter().copied().find(|&by| {
        eng.placed_node(by).is_some_and(|x| {
            (x.moves.load(Ordering::Acquire) || x.edited.load(Ordering::Acquire))
                && matches!(x.state(), State::Dirty | State::Running | State::RunningDirty)
                && x.unit == me.unit
                && !x.held_panic.load(Ordering::Acquire)
                && {
                    let op = eng.op(x.op());
                    !op.works_at_frontier() && !op.final_only()
                }
        })
    })
}

/// The definer of the field a derived read of `r`, `me`'s last run, names
/// now (`Step::Derived`), when it is to run (dirty or at work): an edit
/// in the same evaluation may have changed what it defines. It is no
/// source of the record where the name moved (the last run read the
/// field the old name gave), and it moved nothing before it committed,
/// so [`open_definer_before`] does not hold for it: re-asked by the move
/// of the name's base, the reader ran on that field's old value and again
/// once the edited definer committed (`derived.rs`,
/// `a_moved_name_holding_the_old_value_leaves_the_reader_standing` at four
/// threads, about 8 in 300).
pub(crate) fn derived_target_open(eng: &Engine, me: &Node, r: &crate::node::RunRecord) -> Option<NodeId> {
    on_one_layout(eng, || {
        r.reads.iter().find_map(|rd| {
            let ReadKind::Field { at, .. } = &rd.kind() else {
                return None;
            };
            let spec = derived_spec(eng, rd.path())?;
            let (anchor, incl) = match *at {
                Anchor::Me => (me.id, false),
                Anchor::Before(n) => (n, false),
                Anchor::AfterOwn(n) => (n, true),
                _ => return None,
            };
            let g = derived_field_at(eng, spec, anchor, incl)?;
            let by = reaching_at(eng, g, anchor, incl)?.by?;
            let x = eng.placed_node(by)?;
            (by != me.id
                && matches!(x.state(), State::Dirty | State::Running | State::RunningDirty)
                && x.unit == me.unit
                && !x.held_panic.load(Ordering::Acquire)
                && {
                    let op = eng.op(x.op());
                    !op.works_at_frontier() && !op.final_only()
                })
            .then_some(by)
        })
    })
}

/// [`hole_before`]'s answer as a read's value: the node's id.
pub(crate) fn hole_value(eng: &Engine, h: Option<NodeId>) -> Option<ValueId> {
    h.map(|h| eng.values().int(i64::from_ne_bytes(h.raw().to_ne_bytes())))
}

/// A segment-side reader record's current answer.
pub(crate) fn reader_answer(eng: &Engine, f: Field, r: &Reader) -> Option<ValueId> {
    on_one_layout(eng, || {
        if f == eng.depth_field {
            let d = depth_of(eng, r.anchor())?;
            return apply_path(eng, Some(eng.values().int(i64::from(d))), r.path());
        }
        let rc = reaching_at(eng, f, r.anchor(), r.inclusive())?;
        through_at(eng, r.node(), rc, r.path(), r.anchor(), r.inclusive())
    })
}

/// Whether a range reader record's every path still gives what it saw, its
/// folds from `memo`.
pub(crate) fn range_stands(eng: &Engine, f: Field, r: &RangeReader, memo: &mut FoldMemo) -> bool {
    let v = range_value_in(eng, f, r, memo);
    r.seen.iter().all(|&(p, s)| v.and_then(|v| apply_path(eng, v, p)) == s)
}

/// A range reader's value before its paths (None where an end is gone:
/// every path gives none).
fn range_value_in(eng: &Engine, f: Field, r: &RangeReader, memo: &mut FoldMemo) -> Option<Option<ValueId>> {
    on_one_layout(eng, || range_value_on_layout(eng, f, r, memo))
}

fn range_value_on_layout(eng: &Engine, f: Field, r: &RangeReader, memo: &mut FoldMemo) -> Option<Option<ValueId>> {
    let me = eng.node(r.node);
    // (a bound gone: no value, as the run had it (`Ctx::fold_value`,
    // `Ctx::next_contribution`): a reader filed over a removed bound
    // stands on that, not asked again for ever)
    let from = match r.from {
        Some(n) => match pos_of(eng, n) {
            Some(p) => p,
            None => return Some(None),
        },
        None => unit_start(eng, me),
    };
    if r.next {
        let n = next_contribution(eng, f, Some(from), r.node);
        return Some(next_value(eng, &n));
    }
    let to = match r.to {
        Some(n) => match pos_of(eng, n) {
            Some(p) => p,
            None => return Some(None),
        },
        None => pos_of(eng, me.id)?,
    };
    trace_inverted(eng, "re-ask", me, f, (r.from, from), (r.to, end_of(to, r.incl)));
    Some(Some(fold_in(eng, f, from, end_of(to, r.incl), memo)))
}

/// A fold's exclusive end at `to`, or just past it where `to`'s own is in
/// (labels are integers: nothing lies between `to` and the next).
pub(crate) fn end_of(to: Pos, incl: bool) -> Pos {
    if incl { Pos(to.0 + 1) } else { to }
}

/// The built-in projections.
pub(crate) fn builtin_projection(p: ProjId) -> Option<crate::api::Projection> {
    (p == ProjId::IS_EMPTY).then(|| Arc::new(is_empty_proj) as crate::api::Projection)
}

/// What an `At::Final` reader of `f` is answered: the value published
/// when the line was last quiet (`commit::publish_finals`), the same for
/// every reader between two quiet points, whatever lands meanwhile, so a
/// pass of the loop reads what the pass before it wrote, never a part of
/// what this one is writing; else the environment.
pub(crate) fn final_reaching(eng: &Engine, f: Field) -> Reaching {
    eng.ranges.published(f).unwrap_or_else(|| env_reaching(eng, f))
}

/// `final_reaching` for a run: a field none published yet is published
/// now, as its last definition if that is a prediction (a value from
/// before the evaluation, `Operation::predicted_defs`), else as the
/// environment, and checked at the next quiet point.
pub(crate) fn final_read(eng: &Engine, f: Field) -> Reaching {
    if let Some(r) = eng.ranges.published(f) {
        return r;
    }
    if !eng.has_finals.load(Ordering::Acquire) {
        eng.has_finals.store(true, Ordering::Release);
    }
    let live = last_definition(eng, f);
    eng.ranges
        .publish_first(f, if live.provisional { live } else { env_reaching(eng, f) })
}

/// The last definition of `f` on the whole line, else the
/// environment: the field index's last segment, its last entry. Globals
/// and locals alike: whatever is last, since a loop-back reader asks what
/// the back of the document left.
pub(crate) fn last_definition(eng: &Engine, f: Field) -> Reaching {
    let mut lo = Pos(u64::MAX);
    while let Some(s) = last_def_before(eng, f, lo) {
        let seg = eng.seg(s);
        if let Some((_, d)) = seg.inner.read().defs.get(&f).and_then(|m| m.iter().next_back()) {
            return Reaching::of(&d.plain(&eng.values));
        }
        lo = seg.lo;
    }
    env_reaching(eng, f)
}

/// A scope's identity: the node that opened it and which of its opens.
pub(crate) fn opener(n: NodeId, j: u8) -> u64 {
    (n.raw() << 8) | u64::from(j)
}

/// A node's closes applied to the scopes open: one at the root does
/// nothing (TeX's extra `}`, an error it ignores).
pub(crate) fn close(chain: &mut Vec<u64>, b: &Brackets) {
    chain.truncate(chain.len().saturating_sub(usize::from(b.closes)));
}

pub(crate) fn open(chain: &mut Vec<u64>, n: NodeId, b: &Brackets) {
    chain.extend((0..b.opens).map(|j| opener(n, j)));
}

/// Whether any node on the line has brackets: without, every definition
/// reaches every later position and no scope is walked.
pub(crate) fn scoped(eng: &Engine) -> bool {
    eng.bracket_nodes.load(Ordering::Acquire) > 0
}

/// The scopes open at the start of `s`, outermost first: its cached
/// chain if no bracket changed since, else the last segment before it
/// whose chain is known, and on from there through each segment's
/// brackets, each chain found kept. One segment's lock at a time.
pub(crate) fn chain_start(eng: &Engine, s: &Arc<Segment>) -> Arc<[u64]> {
    loop {
        if let Some(c) = try_chain_start(eng, s) {
            return c;
        }
        // (a segment absorbed by its neighbour since the caller found it
        // is no longer on the line: none, and the caller, which checks its
        // node is there under the lock, looks again)
        if eng.order.at_or_after(s.lo) != Some(s.id) {
            return Arc::from(Vec::new());
        }
    }
}

/// [`chain_start`], None where a segment walked through was split or
/// absorbed meanwhile (its end is no longer the next one's start: its
/// brackets read now are not all those before the next).
fn try_chain_start(eng: &Engine, s: &Arc<Segment>) -> Option<Arc<[u64]>> {
    let g = eng.scope_gen.load(Ordering::Acquire);
    let inst = eng.values().instance();
    // (this thread's copy of a segment's chain at `g` first: the same chain
    // the segment holds for `g`, copied from it or found by this thread and
    // kept on it, with no lock taken and no count shared with another
    // thread. Every scoped read of every worker took the segment's lock and
    // cloned its chain: amsldoc at -j8, 14x the cycles of -j1 there)
    let mine =
        |t: &Segment| CHAINS.with_borrow(|c| (c.0 == inst && c.1 == g).then(|| c.2.get(&t.id).cloned()).flatten());
    let keep = |t: &Segment, c: &[u64]| {
        CHAINS.with_borrow_mut(|m| {
            if m.0 != inst || m.1 != g {
                *m = (inst, g, FxHashMap::default());
            }
            m.2.insert(t.id, Arc::from(c));
        });
    };
    let cached = |t: &Segment| {
        mine(t).or_else(|| {
            let c = t.chain.lock().as_ref().filter(|c| c.0 == g).map(|c| c.1.clone())?;
            keep(t, &c);
            Some(c)
        })
    };
    if let Some(c) = cached(s) {
        return Some(c);
    }
    let mut todo: Vec<&Arc<Segment>> = vec![s];
    let mut known: Option<(&Arc<Segment>, Arc<[u64]>)> = None;
    loop {
        let t = *todo.last().expect("a segment");
        let Some(p) = eng.order.prev(t.id, t.lo) else {
            break;
        };
        let ps = eng.seg(p);
        if let Some(c) = cached(ps) {
            known = Some((ps, c));
            break;
        }
        todo.push(ps);
    }
    let store = |t: &Segment, c: &Arc<[u64]>| {
        if eng.scope_gen.load(Ordering::Acquire) == g {
            *t.chain.lock() = Some((g, c.clone()));
            keep(t, c);
        }
    };
    let (mut prev, mut c) = match known {
        Some(k) => k,
        None => {
            let first = todo.pop().expect("a segment");
            let c: Arc<[u64]> = Arc::from(Vec::new());
            store(first, &c);
            (first, c)
        }
    };
    while let Some(t) = todo.pop() {
        c = chain_end(eng, prev, &c, t.id)?;
        store(t, &c);
        prev = t;
    }
    Some(c)
}

/// The scopes open at the end of `s`, from those at its start; None
/// where `next` no longer follows `s` on the line (one of them split, or
/// absorbed, since it was found before it): read under `s`'s lock,
/// which a split or a rebalance of `s` takes.
fn chain_end(eng: &Engine, s: &Segment, start: &Arc<[u64]>, next: SegId) -> Option<Arc<[u64]>> {
    let inner = s.inner.read();
    if eng.order.next(s.id, s.lo) != Some(next) {
        return None;
    }
    if inner.brackets.is_empty() {
        return Some(start.clone());
    }
    let mut c = start.to_vec();
    for (_, (n, b)) in inner.brackets.iter() {
        close(&mut c, b);
        open(&mut c, *n, b);
    }
    Some(Arc::from(c))
}

/// The scopes open at `at` in a segment whose start's are `start`: those
/// before it, with its closes where `closes` says, and its opens too
/// where `opens` does.
pub(crate) fn chain_at(inner: &Inner, start: &[u64], at: Pos, closes: bool, opens: bool) -> Vec<u64> {
    let mut c = start.to_vec();
    for (_, (n, b)) in inner.brackets.range(..at) {
        close(&mut c, b);
        open(&mut c, *n, b);
    }
    if let Some((n, b)) = inner.brackets.get(&at) {
        if closes || opens {
            close(&mut c, b);
        }
        if opens {
            open(&mut c, *n, b);
        }
    }
    c
}

/// Where a reader at `at` looks from: after the closes its node makes
/// before its reads, or, `inclusive`, after the node altogether.
pub(crate) fn reader_chain(inner: &Inner, start: &[u64], at: Pos, inclusive: bool) -> Vec<u64> {
    let before = inner.brackets.get(&at).is_some_and(|(_, b)| b.before);
    chain_at(inner, start, at, inclusive || before, inclusive)
}

/// A definition's scope: its depth (0: it reaches every later position)
/// and the scope it lives in. `closed`: the scopes open where its node
/// makes it (after the node's closes where they come before its
/// definitions, [`Brackets::before`]); `own`: the node's brackets.
pub(crate) fn level(d: &Def, closed: &[u64], own: Option<&(NodeId, Brackets)>) -> (usize, u64) {
    if d.depth == GLOBAL {
        return (0, 0);
    }
    let k = closed.len();
    if d.depth > 0
        && let Some((n, b)) = own
        && b.opens > 0
    {
        let j = u8::try_from(d.depth - 1).unwrap_or(u8::MAX).min(b.opens - 1);
        return (k + usize::from(j) + 1, opener(*n, j));
    }
    (k, if k == 0 { 0 } else { closed[k - 1] })
}

/// Whether a definition in scope `lv` reaches a reader whose open scopes
/// are `target`: its scope is still open there.
pub(crate) fn visible(target: &[u64], lv: (usize, u64)) -> bool {
    lv.0 == 0 || (target.len() >= lv.0 && target[lv.0 - 1] == lv.1)
}

/// Each definition of `f` in the segment before `limit` (at it too when
/// `incl`; None: all of them), in order, with its scope; `start`: the
/// scopes open at the segment's start.
/// A multi definition gives each of its parts, outermost first.
pub(crate) fn levels(
    v: &Values,
    inner: &Inner,
    f: Field,
    start: &[u64],
    limit: Option<Pos>,
    incl: bool,
) -> Vec<(Pos, Def, (usize, u64))> {
    let Some(m) = inner.defs.get(&f) else {
        return Vec::new();
    };
    let defs = match limit {
        None => m.iter(),
        Some(p) if incl => m.range(..=p),
        Some(p) => m.range(..p),
    };
    let mut chain = start.to_vec();
    let mut brs = inner.brackets.iter().peekable();
    let mut out = Vec::new();
    for (q, d) in defs {
        while let Some((bp, (n, b))) = brs.peek() {
            if **bp >= *q {
                break;
            }
            close(&mut chain, b);
            open(&mut chain, *n, b);
            brs.next();
        }
        let own = brs.peek().filter(|(bp, _)| **bp == *q).map(|(_, x)| *x);
        let closed = match own {
            Some(x) if x.1.closes > 0 => {
                let mut c = chain.clone();
                close(&mut c, &x.1);
                Some(c)
            }
            _ => None,
        };
        // (the node's closes come before its definitions with `before`,
        // after them without: a local definition of a node that closes
        // after it lives in the scope it closes and dies with it; a
        // definition in a scope the node opens is in it, after the closes)
        let lv = |p: &Def| {
            let after = own.is_some_and(|x| x.1.before || (p.depth > 0 && x.1.opens > 0));
            let c = if after {
                closed.as_deref().unwrap_or(&chain)
            } else {
                &chain
            };
            level(p, c, own)
        };
        if d.multi {
            for p in d.parts(v) {
                out.push((*q, p, lv(&p)));
            }
        } else {
            out.push((*q, *d, lv(d)));
        }
    }
    out
}

/// The last definition in `levels` a reader with open scopes `target` sees.
fn last_visible(ls: &[(Pos, Def, (usize, u64))], target: &[u64]) -> Option<Def> {
    ls.iter().rev().find(|x| visible(target, x.2)).map(|x| x.1)
}

/// The definitions of `f` before the segment starting at `lo`, by the
/// field index, the last one visible to `target`; else the environment.
fn visible_before(eng: &Engine, f: Field, target: &[u64], lo: Pos) -> Reaching {
    let mut lo = lo;
    // (in a walk, `WalkMemo`: the answers found for this field and these
    // scopes from the segments passed over, each of which answers what
    // the search found further back)
    let t = WALK_MEMO.with_borrow_mut(|m| {
        m.as_mut().map(|m| {
            let k = u32::try_from(m.targets.len()).unwrap_or(u32::MAX);
            *m.targets.entry(target.to_vec()).or_insert(k)
        })
    });
    let mut passed: Vec<Pos> = Vec::new();
    let found = loop {
        if let Some(t) = t
            && let Some(r) = WALK_MEMO.with_borrow(|m| m.as_ref().and_then(|m| m.answers.get(&(f, lo, t)).copied()))
        {
            break r;
        }
        let Some(s) = last_def_before(eng, f, lo) else {
            break env_reaching(eng, f);
        };
        if t.is_some() {
            passed.push(lo);
        }
        let seg = eng.seg(s);
        let start = chain_start(eng, seg);
        {
            let inner = seg.inner.read();
            let ls = survivors(eng, seg, &inner, f, &start);
            if let Some(d) = ls.iter().rev().find(|x| visible(target, x.1)).map(|x| x.0) {
                break Reaching::of(&d);
            }
        }
        lo = seg.lo;
    };
    if let Some(t) = t
        && !passed.is_empty()
    {
        WALK_MEMO.with_borrow_mut(|m| {
            if let Some(m) = m.as_mut() {
                for p in passed {
                    m.answers.insert((f, p, t), found);
                }
            }
        });
    }
    found
}

/// A walk's searches back (`WalkMemo`): the scopes open at the readers,
/// numbered, and the answers by field, a segment's start and those
/// scopes.
#[derive(Default)]
struct Searches {
    targets: FxHashMap<Vec<u64>, u32>,
    answers: FxHashMap<(Field, Pos, u32), Reaching>,
}

thread_local! {
    static WALK_MEMO: std::cell::RefCell<Option<Searches>> = const { std::cell::RefCell::new(None) };
}

/// While it lives, the searches of this thread for the definition a
/// reader sees before a segment's start keep their answers, by field, the
/// segment's start and the scopes open at the reader, and a search that
/// comes to a start one has passed takes its answer: a walk asking many
/// readers of a field again, at the same nesting, searches back over the
/// same segments once, not once per reader (biblatex at -j4, a bracket
/// walk's 30 to 60 k readers each looked back ~100 segments, 3 M
/// segments a walk, ~3 s, mc 80645). For a walk under no other's: the
/// line is read as it stands when each answer is first found, as the
/// readers it answers would read it then.
pub(crate) struct WalkMemo(bool);

impl WalkMemo {
    pub(crate) fn new() -> WalkMemo {
        let outer = WALK_MEMO.with_borrow(Option::is_some);
        if !outer {
            WALK_MEMO.with_borrow_mut(|m| *m = Some(Searches::default()));
        }
        WalkMemo(!outer)
    }
}

impl Drop for WalkMemo {
    fn drop(&mut self) {
        if self.0 {
            WALK_MEMO.with_borrow_mut(|m| *m = None);
        }
    }
}

/// The definitions of `f` in segment `seg` (`inner` its guard, `start`
/// the scopes open at its start) that a reader after its end can see,
/// with their scopes, in order: those whose scope is still open at its
/// end (a scope open at a later reader was open all the way there). The
/// last of them a reader sees is the last of all it sees, so a reader
/// looking back past the segment looks at these alone; kept with the
/// segment while neither it nor the scopes at its start change. Looked
/// at whole each time, a segment's every definition of the field and its
/// every bracket were gone over by each reader passing it: biblatex at
/// -j4, readers going back 170 segments each, 10 M segments and 47 M
/// brackets for one walk's 59 k readers, 10 s (mc 80642).
fn survivors(eng: &Engine, seg: &Segment, inner: &Inner, f: Field, start: &Arc<[u64]>) -> Arc<[(Def, (usize, u64))]> {
    let w = seg.inner.writes();
    if let Some(e) = seg.surv.lock().get(&f)
        && e.0 == w
        && *e.1 == **start
    {
        return e.2.clone();
    }
    let mut end = start.to_vec();
    for (_, (n, b)) in inner.brackets.iter() {
        close(&mut end, b);
        open(&mut end, *n, b);
    }
    let ls: Arc<[(Def, (usize, u64))]> = levels(&eng.values, inner, f, start, None, false)
        .into_iter()
        .filter(|x| visible(&end, x.2))
        .map(|x| (x.1, x.2))
        .collect();
    seg.surv.lock().insert(f, (w, start.clone(), ls.clone()));
    ls
}

/// The scope depth at `p`: scopes open just before the node there, its
/// own closes not applied.
pub(crate) fn depth_at(eng: &Engine, p: Pos) -> u32 {
    if !scoped(eng) {
        return 0;
    }
    loop {
        let Some(seg) = eng.seg_for_pos(p) else {
            return 0;
        };
        let start = chain_start(eng, seg);
        let inner = seg.inner.read();
        if p < seg.lo || (p >= inner.hi && eng.order.at_or_after(p) != Some(seg.id)) {
            continue;
        }
        return u32::try_from(chain_at(&inner, &start, p, false, false).len()).unwrap_or(u32::MAX);
    }
}

/// The scope depth at a node (its closes not applied); None when gone.
pub(crate) fn depth_of(eng: &Engine, n: NodeId) -> Option<u32> {
    let node = eng.node(n);
    if !scoped(eng) {
        return (node.state() != State::Gone).then_some(0);
    }
    loop {
        if node.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(node.seg_hint());
        let start = chain_start(eng, seg);
        let inner = seg.inner.read();
        let p = node.pos_hint();
        if inner.nodes.get(&p) != Some(&n) {
            continue;
        }
        return Some(u32::try_from(chain_at(&inner, &start, p, false, false).len()).unwrap_or(u32::MAX));
    }
}

/// [`reaching`] under scopes: the last definition of `f` before `at` that
/// is visible there (`visible`); an invisible one is passed over and the
/// walk goes on to the one before it, across segments by the field index.
pub(crate) fn reaching_visible(eng: &Engine, f: Field, at: Pos, inclusive: bool) -> Reaching {
    if !scoped(eng) {
        return reaching(eng, f, at, inclusive);
    }
    loop {
        let Some(seg) = eng.seg_for_pos(at) else {
            return env_reaching(eng, f);
        };
        let start = chain_start(eng, seg);
        let target = {
            let inner = seg.inner.read();
            if at < seg.lo || (at >= inner.hi && eng.order.at_or_after(at) != Some(seg.id)) {
                continue;
            }
            let target = reader_chain(&inner, &start, at, inclusive);
            if let Some(d) = last_visible(&levels(&eng.values, &inner, f, &start, Some(at), inclusive), &target) {
                return Reaching::of(&d);
            }
            target
        };
        return visible_before(eng, f, &target, seg.lo);
    }
}

/// [`reaching_at`] under scopes.
fn reaching_at_visible(eng: &Engine, f: Field, anchor: NodeId, inclusive: bool) -> Option<Reaching> {
    let n = eng.node(anchor);
    loop {
        if n.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(n.seg_hint());
        let start = chain_start(eng, seg);
        let target = {
            let inner = seg.inner.read();
            let p = n.pos_hint();
            if inner.nodes.get(&p) != Some(&anchor) {
                continue;
            }
            let target = reader_chain(&inner, &start, p, inclusive);
            if let Some(d) = last_visible(&levels(&eng.values, &inner, f, &start, Some(p), inclusive), &target) {
                return Some(Reaching::of(&d));
            }
            target
        };
        return Some(visible_before(eng, f, &target, seg.lo));
    }
}

/// The tag of an alias definition's value (`Ctx::define_alias`): `[ALIAS,
/// g, at]`, "the value of `g` reaching node `at`".
pub(crate) const ALIAS: &str = "\u{10FFFF}alias";

/// The field and node an alias definition's value names, if `x` is one.
#[must_use]
pub fn alias_of(v: &Values, x: ValueId) -> Option<(Field, NodeId)> {
    alias_parts(v, x).map(|(g, at, _)| (g, at))
}

/// An alias definition's parts: the field, the node, and the integer
/// added to that field's value there (`[ALIAS, g, at]` or, with an
/// offset, `[ALIAS, g, at, c]`: a relation `f := input + c` whose input
/// is an alias, [`rel_add`]).
#[must_use]
pub fn alias_parts(v: &Values, x: ValueId) -> Option<(Field, NodeId, i64)> {
    v.with_list(x, |xs| {
        if !(xs.len() == 3 || xs.len() == 4) || !v.with_str(xs[0], |s| s == ALIAS).unwrap_or(false) {
            return None;
        }
        let n = v.as_int(xs[2])?;
        let c = match xs.get(3) {
            Some(&c) => v.as_int(c)?,
            None => 0,
        };
        Some((Field(xs[1]), NodeId::from_raw(u64::from_ne_bytes(n.to_ne_bytes())), c))
    })
    .flatten()
}

/// The value an alias definition files (`Ctx::define_alias`): `f`'s
/// definition is "the value of `g` reaching `at`". A client that keeps
/// such a definition in its own state publishes this value with
/// `Ctx::define_with` to the same effect, and knows it again by
/// [`alias_of`].
#[must_use]
pub fn alias_value(v: &Values, g: Field, at: NodeId) -> ValueId {
    alias_value_plus(v, g, at, 0)
}

/// [`alias_value`] plus `c`: "the value of `g` reaching `at`, plus `c`"
/// (an integer's), the plain alias where `c` is 0.
#[must_use]
pub fn alias_value_plus(v: &Values, g: Field, at: NodeId, c: i64) -> ValueId {
    let mut xs = vec![v.str(ALIAS), g.0, v.int(i64::from_ne_bytes(at.raw().to_ne_bytes()))];
    if c != 0 {
        xs.push(v.int(c));
    }
    v.list(xs)
}

/// An alias's target value `y` with its offset `c` added (`y` an integer,
/// absent: 0, as a read of an integer gives it).
#[must_use]
pub fn alias_target_plus(v: &Values, y: Option<ValueId>, c: i64) -> Option<ValueId> {
    if c == 0 {
        return y;
    }
    Some(v.int(y.and_then(|x| v.as_int(x)).unwrap_or(0).wrapping_add(c)))
}

/// The value of a relation `f := input + c` (`Ctx::define_rel`) where the
/// input's definition holds `input`, nothing followed (under a segment's
/// lock): an integer plus `c`; an alias plus `c` where the input is an
/// alias, which is exact (its readers follow it) and which
/// [`rel_value`] makes an integer again where the alias is one of `f`
/// itself.
pub(crate) fn rel_add(v: &Values, input: Option<ValueId>, c: i64) -> ValueId {
    if let Some((g, at, k)) = input.and_then(|x| alias_parts(v, x)) {
        return alias_value_plus(v, g, at, k.wrapping_add(c));
    }
    v.int(input.and_then(|x| v.as_int(x)).unwrap_or(0).wrapping_add(c))
}

/// The value of a relation `f := input + c` from `input`, an alias of
/// `f` itself followed to the value it names (a counter set back to its
/// own value as of an earlier node, then stepped: beamer's
/// `\beamer@restorecounter`): the integer, which the walk of a change of
/// `f` before that node puts right as it passes the alias's definition
/// (`commit::reask_from`). An alias of another field stays one plus `c`
/// ([`rel_add`]): no walk of `f` passes a change of that field, and its
/// readers follow it to the target, read where it moves. An append
/// (`Rel::Append`) is the client's append of the input with every alias
/// followed ([`through_aliases`]).
pub(crate) fn rel_value(eng: &Engine, f: Field, mut input: Option<ValueId>, c: Rel) -> ValueId {
    let v = &eng.values;
    let mut c = match c {
        Rel::Add(c) => c,
        Rel::Append(_) => return eng.rel_apply(c, through_aliases(eng, input)),
    };
    // (each step goes to a definition before the last: at most the
    // field's definitions before the relation)
    loop {
        match input.and_then(|x| alias_parts(v, x)) {
            Some((g, at, k)) if g == f => {
                input = reaching_at(eng, f, at, false).and_then(|r| r.value);
                c = c.wrapping_add(k);
            }
            _ => return rel_add(v, input, c),
        }
    }
}

/// The value of relation `c` where its input's definition holds `input`,
/// nothing followed (under a segment's lock): [`rel_add`] for
/// `Rel::Add`; for `Rel::Append` the client's append of `input` as it
/// is, which [`rel_value`] puts right through the aliases it holds.
pub(crate) fn rel_plain(eng: &Engine, c: Rel, input: Option<ValueId>) -> ValueId {
    match c {
        Rel::Add(k) => rel_add(&eng.values, input, k),
        Rel::Append(_) => eng.rel_apply(c, input),
    }
}

/// `x` with its alias definitions followed, as a read before each alias's
/// node gives them, unrecorded, an alias's offset carried: what an append
/// relation on an aliased field appends to ([`rel_value`]). An append's
/// value cannot be an alias plus something, as an integer's is
/// ([`rel_add`]), so it is computed through them.
pub(crate) fn through_aliases(eng: &Engine, mut x: Option<ValueId>) -> Option<ValueId> {
    let v = &eng.values;
    for _ in 0..32 {
        let Some((g, at, c)) = x.and_then(|y| alias_parts(v, y)) else {
            return x;
        };
        let y = reaching_at(eng, g, at, false).and_then(|r| r.value);
        x = match y.and_then(|z| alias_parts(v, z)) {
            Some((h, hat, k)) => Some(alias_value_plus(v, h, hat, k.wrapping_add(c))),
            None => alias_target_plus(v, y, c),
        };
    }
    x
}

/// Whether `x` is an alias of field `f` itself ([`rel_value`]).
pub(crate) fn alias_of_self(v: &Values, f: Field, x: ValueId) -> bool {
    alias_parts(v, x).is_some_and(|(g, _, _)| g == f)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use crate::api::{NodeId, Operation, PathId, Stop};
    use crate::ctx::Ctx;
    use crate::engine::Engine;
    use crate::node::ReadKind;
    use crate::values::{Field, ValueId};

    /// An environment miss is answered once: threads asking the same
    /// field while its provider runs wait for that answer, the provider not
    /// asked again beside it (a clean build's first paragraphs, one a
    /// worker, each built the format's hyphenation patterns at once), and
    /// a provider that panics leaves the field to the next asker.
    #[test]
    fn an_environment_miss_is_answered_once() {
        use std::sync::atomic::AtomicUsize;
        let eng = Engine::new();
        let f = eng.values().field("slow");
        let g = eng.values().field("fails");
        let asked = Arc::new(AtomicUsize::new(0));
        let k = Arc::clone(&asked);
        let failed = Arc::new(AtomicBool::new(false));
        let once = Arc::clone(&failed);
        eng.set_env_provider(Box::new(move |v, x| {
            if x == g {
                assert!(once.swap(true, Ordering::SeqCst), "the first answer fails");
                return Some(Some(v.int(3)));
            }
            k.fetch_add(1, Ordering::SeqCst);
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(50) {
                std::hint::spin_loop();
            }
            Some(Some(v.int(9)))
        }));
        let n = 8;
        let go = std::sync::Barrier::new(n);
        let got: Vec<Option<ValueId>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..n)
                .map(|_| {
                    s.spawn(|| {
                        go.wait();
                        super::env_value(&eng, f)
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().expect("an asker")).collect()
        });
        assert!(got.iter().all(|&x| x == Some(eng.values().int(9))));
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the provider asked once for one field");
        let first = std::thread::scope(|s| s.spawn(|| super::env_value(&eng, g)).join());
        assert!(first.is_err(), "the first answer panicked");
        assert_eq!(
            super::env_value(&eng, g),
            Some(eng.values().int(3)),
            "the next asker answers"
        );
    }

    /// Nothing holds no key: `Has` on no value is false, as `Present`, so
    /// a client that noted a key missing from a list it looked at (`Ctx::
    /// note_path`, false) and the commit's check of that read (the field
    /// undefined there) agree. Answered none, the read moved at every
    /// check and its run ran again for ever (pinlabdoc at -j1).
    #[test]
    fn nothing_has_no_key() {
        use crate::api::Step;
        let eng = Engine::new();
        let v = eng.values();
        let k = v.int(20);
        assert_eq!(super::step(&eng, None, Step::Has(k)), Some(v.bool(false)));
        assert_eq!(
            super::step(&eng, Some(v.list(vec![])), Step::Has(k)),
            Some(v.bool(false))
        );
        let p = eng.path(&[Step::Has(k)]);
        assert_eq!(super::apply_path(&eng, None, p), Some(v.bool(false)));
    }

    /// A long association list answers `Key` and `Has` through its index
    /// as passing over it answers: the first entry a key heads, an entry
    /// of the key alone (no value), entries that are no lists or empty.
    #[test]
    fn an_indexed_association_list_answers_as_passed_over() {
        use crate::api::Step;
        let eng = Engine::new();
        let v = eng.values();
        let mut xs = Vec::new();
        for i in 0..100 {
            let k = v.str(&format!("k{}", i % 70));
            xs.push(v.list(vec![k, v.int(i)]));
            if i % 13 == 0 {
                xs.push(v.int(i));
                xs.push(v.list(vec![]));
                xs.push(v.list(vec![v.str(&format!("alone{i}"))]));
            }
        }
        let x = v.list(xs.clone());
        for name in (0..80)
            .map(|i| format!("k{i}"))
            .chain((0..100).map(|i| format!("alone{i}")))
        {
            let k = v.str(&name);
            let scan_key = v
                .with_list(x, |es| {
                    es.iter()
                        .find_map(|&e| {
                            v.with_list(e, |kv| (kv.first() == Some(&k)).then(|| kv.get(1).copied()))
                                .flatten()
                        })
                        .flatten()
                })
                .flatten();
            let scan_has = v.with_list(x, |es| {
                es.iter()
                    .any(|&e| v.with_list(e, |kv| kv.first() == Some(&k)).unwrap_or(false))
            });
            assert_eq!(super::step(&eng, Some(x), Step::Key(k)), scan_key, "{name}");
            assert_eq!(
                super::step(&eng, Some(x), Step::Has(k)),
                scan_has.map(|b| v.bool(b)),
                "{name}"
            );
        }
    }

    /// `[x]`: contributes x to the field `acc`.
    struct Contrib(Field);

    impl Operation for Contrib {
        fn name(&self) -> &'static str {
            "contrib"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.contribute(self.0, cx.args()[0]);
            Ok(ValueId::UNIT)
        }
    }

    /// `[]`: nothing.
    struct Idle;

    impl Operation for Idle {
        fn name(&self) -> &'static str {
            "idle"
        }

        fn run(&self, _: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(ValueId::UNIT)
        }
    }

    /// The answers of fold reads over ranges of unit `reads` while another
    /// thread moves the labels of unit `moved` for 2 s (rebalancing its
    /// segments and filling gaps in them, relabelling and moving nodes
    /// between segments): how many reads, how many wrong, how many moves,
    /// and how many reads were computed again (`on_one_layout`).
    fn reads_while_moving(both_units: bool) -> (u64, u64, usize, u64) {
        let e = Arc::new(Engine::new());
        let f = e.values().field("acc");
        let op = e.register(Arc::new(Contrib(f)));
        let idle = e.register(Arc::new(Idle));
        let (u, w) = (e.new_unit(), e.new_unit());
        let ids: Vec<NodeId> = (0..3000).map(|i| e.push(u, op, vec![e.values().int(i)])).collect();
        let others: Vec<NodeId> = (0..3000).map(|i| e.push(w, op, vec![e.values().int(i)])).collect();
        e.evaluate(1).expect("the contributions filed");
        let ranges: Vec<(NodeId, NodeId)> = (0..64)
            .map(|k| {
                let a = (k * 61) % 2900;
                (ids[a], ids[a + 1 + (k * 13) % 90])
            })
            .collect();
        let kind = |(a, b): (NodeId, NodeId)| ReadKind::Fold {
            f,
            from: Some(a),
            to: Some(b),
            incl: true,
        };
        let me = Arc::clone(e.node(ids[0]));
        let truth: Vec<Option<ValueId>> = ranges
            .iter()
            .map(|&r| super::answer(&e, &me, &kind(r), PathId::WHOLE))
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mover = {
            let (e, stop) = (Arc::clone(&e), Arc::clone(&stop));
            let ids = if both_units { ids.clone() } else { others.clone() };
            std::thread::spawn(move || {
                let mut k = 0usize;
                while !stop.load(Ordering::Acquire) {
                    let s = e.seg(e.node(ids[k.wrapping_mul(7919) % ids.len()]).seg_hint());
                    if k.is_multiple_of(2) {
                        e.order.rebalance(&e, s.id, 1 + k % 97);
                    } else {
                        // (nodes put in one gap until it closes, the
                        // segment relabelled for the next, then taken out:
                        // the next relabel spreads the labels otherwise)
                        let at = ids[k.wrapping_mul(104_729) % ids.len()];
                        let put: Vec<NodeId> = (0..24).map(|_| e.insert_after(at, idle, Vec::new())).collect();
                        for n in put {
                            e.remove(n);
                        }
                    }
                    k += 1;
                }
                k
            })
        };
        let retries0 = super::retries();
        let t0 = Instant::now();
        let (mut reads, mut wrong) = (0u64, 0u64);
        while t0.elapsed() < Duration::from_secs(2) {
            for (r, want) in ranges.iter().zip(&truth) {
                reads += 1;
                if super::answer(&e, &me, &kind(*r), PathId::WHOLE) != *want {
                    wrong += 1;
                }
            }
        }
        stop.store(true, Ordering::Release);
        let moves = mover.join().expect("the moving thread");
        (reads, wrong, moves, super::retries() - retries0)
    }

    /// A fold read takes its bounds' labels and then folds the segments
    /// between them, each under its own lock, as a run's read does
    /// (`Ctx::fold_value`) and a commit's check of it (`answer`): while
    /// another thread rebalances the segments and fills gaps in them,
    /// relabelling and moving nodes, every answer is the fold of the range
    /// as the line has it, never one over labels a move took away (issue
    /// #5: a finisher read its page's window empty across a relabel, the
    /// read filed as it was, and the page never shipped: objstm a page
    /// short in 7 of 1800 runs at 64 threads).
    #[test]
    fn a_fold_read_while_labels_move_answers_the_range_the_line_has() {
        let (reads, wrong, moves, retries) = reads_while_moving(true);
        assert!(moves > 0, "no move during {reads} reads");
        assert_eq!(
            wrong, 0,
            "{wrong} of {reads} fold reads wrong during {moves} moves ({retries} computed again)"
        );
    }

    /// Moves in another unit's segments touch nothing a fold read in
    /// this unit met: no read is computed again (a move bumps only the
    /// segments it moves, `Segment::moving`; the field index's answer for
    /// the read's range stands though the other unit contributes to the
    /// same field).
    #[test]
    fn a_fold_read_is_not_computed_again_for_moves_outside_what_it_met() {
        let (reads, wrong, moves, retries) = reads_while_moving(false);
        assert!(moves > 0, "no move during {reads} reads");
        assert_eq!(wrong, 0, "{wrong} of {reads} fold reads wrong");
        assert_eq!(
            retries, 0,
            "{retries} of {reads} fold reads computed again for {moves} moves elsewhere"
        );
    }

    /// `[f]`: a text node that may define `f` only; defines it.
    struct MayDef;

    impl Operation for MayDef {
        fn name(&self) -> &'static str {
            "may_def"
        }

        fn text(&self) -> bool {
            true
        }

        fn may_define(&self, args: &[ValueId], _: &crate::values::Values) -> crate::api::MayDefine {
            crate::api::MayDefine::Names(vec![Field(args[0])])
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let f = Field(cx.args()[0]);
            cx.define(f, ValueId::UNIT);
            Ok(ValueId::UNIT)
        }
    }

    /// The holes before a node that may define what it read: the first
    /// whose operation says it may define one of the fields, past those
    /// that may not, with the first hole of all; none once all have run.
    #[test]
    fn a_hole_before_that_may_define_a_field_is_found_past_those_that_may_not() {
        let e = Engine::new();
        let op = e.register(Arc::new(MayDef));
        let v = e.values();
        let (x, y, z) = (v.field("x"), v.field("y"), v.field("z"));
        let u = e.new_unit();
        let h1 = e.push(u, op, vec![y.0]);
        let h2 = e.push(u, op, vec![x.0]);
        let w = e.push(u, op, vec![z.0]);
        let me = e.node(w).clone();
        assert_eq!(super::hole_before_defining(&e, &me, &[x]), (Some(h2), Some(h1)));
        assert_eq!(super::hole_before_defining(&e, &me, &[z, y]), (Some(h1), Some(h1)));
        assert_eq!(super::hole_before_defining(&e, &me, &[z]), (None, Some(h1)));
        e.evaluate(1).unwrap();
        assert_eq!(super::hole_before_defining(&e, &me, &[x]), (None, None));
    }
}
