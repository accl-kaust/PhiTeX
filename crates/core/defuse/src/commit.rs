//! A run's commit: into the node's own segment, then the walk forward.
//!
//! 0. Before the lock: the record, the placements' nodes and predictions,
//!    the scratch lists. Under it, room the filing would grow (a map, a run
//!    of definitions, a list of readers) is found; it is made outside and
//!    the lock taken again (`segment::Grow`): nothing is allocated under it.
//! 1. Under the node's segment's write lock: diff the product's definitions
//!    and contributions against the node's last record, file the changes,
//!    match placements by (op, args) to keep unchanged children, place new
//!    ones in the gap (relabel or split if closed), record the reads
//!    anchored here, walk forward as far as the segment goes (`walk_here`),
//!    answer the run's own reads that the segment answers, bump the serial,
//!    swap the record. Release.
//! 2. Reads anchored in other segments: each under that segment's lock, one
//!    at a time, never nested.
//! 3. The readers step 1 found changed are marked; each walk goes on past
//!    the segment (`reask`). For each changed contribution: its range
//!    readers. A first commit walks on the walks that stopped at it
//!    (`first_hole`).
//! 4. Removed placements: `unfile`, recursively, each under its own segment.
//! 5. Its relations from their input again (`settle_rel`); a relation
//!    defined for the first time by this operation: `learn_shape`.
//! 6. The node's own reads step 1 could not answer, answered: a walk that
//!    passed before they were filed is caught here, and the node runs again;
//!    one that passes after finds the node `committing` and marks it.
//!
//! No other segment is written in step 1. No lock is held in step 3 except
//! one segment's read lock at a time, and a short write lock to recompute a
//! relation met on the way.

use std::collections::VecDeque;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::api::{Brackets, Cause, Effect, Locality, NodeId, OpId, PathId, Rel, UnitId};
use crate::engine::Engine;
use crate::index::RangeKey;
use crate::lock::ns;
use crate::node::{
    Anchor, DefRec, Node, Placement, Product, ReadKind, RunRecord, State, Wake, pack_effect, unpack_effect,
};
use crate::order::{Pos, SegId};
use crate::read::{self, Reaching, next_contribution, reaching_at, reader_answer, through};
use crate::sched::{Worker, allow_final_rerun, enqueue, mark_dirty, mark_stale};
use crate::segment::{Def, GLOBAL, Inner, Made, PosMap, RangeReader, Reader, Segment, live, push_pruned};
use crate::values::{Field, FxHashMap, FxHashSet, ValueId, Values};

/// A range read's field, ends, and whether a `next` or with `to`'s own.
type RangeOf = (Field, Option<NodeId>, Option<NodeId>, bool, bool);

/// Counts for the report.
#[derive(Default, Clone, Copy)]
pub(crate) struct CommitStats {
    pub(crate) woken: u64,
    /// The reader records the definitions' walks looked at (`walk_here`,
    /// `reask_from`: each segment's readers of the field, those it passed
    /// by included).
    pub(crate) walked: u64,
    /// The readers a change of brackets asked again (`ScopeReach`).
    pub(crate) scope_asked: u64,
    pub(crate) relative_resolved: u64,
    pub(crate) predictions_confirmed: u64,
    pub(crate) shaped: u64,
    pub(crate) commit_ns: u64,
    /// (`profile`) `commit_ns` on the thread's CPU (`lock::thread_cpu_ns`).
    pub(crate) commit_cpu_ns: u64,
    /// (`profile`, `obs::CountingAlloc`) What the commit allocated and
    /// freed under its segment's lock.
    pub(crate) commit_allocs: u64,
    pub(crate) commit_frees: u64,
    pub(crate) reask_ns: u64,
    /// Nothing was committed: the run kept the record it began on
    /// (`Product::unchanged`), and that is the node's record no more
    /// (a claim took the node and withdrew it). The node runs again.
    pub(crate) void: bool,
}

impl CommitStats {
    pub(crate) fn add(&mut self, o: &CommitStats) {
        self.woken += o.woken;
        self.walked += o.walked;
        self.scope_asked += o.scope_asked;
        self.relative_resolved += o.relative_resolved;
        self.predictions_confirmed += o.predictions_confirmed;
        self.shaped += o.shaped;
        self.commit_ns += o.commit_ns;
        self.reask_ns += o.reask_ns;
    }
}

/// The node's segment, write-locked, with the node still in it; None when
/// the node is gone.
pub(crate) fn own_write<'a>(
    eng: &'a Engine,
    node: &Node,
) -> Option<(&'a Arc<Segment>, crate::lock::RWriteGuard<'a, Inner>)> {
    loop {
        if node.state() == State::Gone {
            return None;
        }
        // (`relocate`, Waiting)
        #[cfg(debug_assertions)]
        if node.pos_hint() == Pos(0) {
            let held = LIFTED.get();
            assert!(
                held.is_none(),
                "a move holds {held:?} off the line and waits for {:?}",
                node.id
            );
        }
        let seg = eng.seg(node.seg_hint());
        let inner = seg.inner.write();
        if node.seg_hint() == seg.id && inner.nodes.get(&node.pos_hint()) == Some(&node.id) {
            return Some((seg, inner));
        }
        if node.state() == State::Gone {
            return None;
        }
    }
}

/// The last node of `n`'s subtree: `n`, or the furthest of its placements'.
/// A list of the nodes still to visit, not a frame each: a continuation
/// chain is a subtree as deep as it is long.
pub(crate) fn subtree_end(eng: &Engine, n: NodeId) -> NodeId {
    subtree_end_skip(eng, n, None)
}

thread_local! {
    /// `subtree_end`'s list of nodes to visit, kept by the thread: walked
    /// under a commit's lock, where nothing is allocated (room for
    /// `TODO_ROOM` made before it, `todo_room`; grown past that only by a
    /// subtree wider than any the thread met).
    static TODO: std::cell::Cell<Vec<NodeId>> = const { std::cell::Cell::new(Vec::new()) };
}

const TODO_ROOM: usize = 256;

/// `TODO`'s room, before a commit's lock.
fn todo_room() {
    let mut v = TODO.take();
    v.reserve(TODO_ROOM.saturating_sub(v.len()));
    TODO.set(v);
}

/// `subtree_end` passing over the nodes of `skip` and theirs: a node
/// being relocated and its subtree (`relocate`).
fn subtree_end_skip(eng: &Engine, n: NodeId, skip: Option<&FxHashSet<NodeId>>) -> NodeId {
    let (mut best, mut best_pos) = (n, eng.node(n).pos_hint());
    let mut todo = TODO.take();
    todo.clear();
    todo.push(n);
    while let Some(x) = todo.pop() {
        let Some(r) = eng.node(x).run_record() else {
            continue;
        };
        for &c in &r.placed {
            // (one not on the line yet goes after this end)
            let Some(cn) = eng.placed_node(c) else {
                continue;
            };
            if cn.state() == State::Gone || skip.is_some_and(|k| k.contains(&c)) {
                continue;
            }
            if cn.pos_hint() > best_pos {
                (best, best_pos) = (c, cn.pos_hint());
            }
            todo.push(c);
        }
    }
    TODO.set(todo);
    best
}

/// Where a node placed after `n` and its children goes (`follow_after`):
/// after the last node of its children's subtrees (or `n`), and before
/// its first continuation (`Node::follows`), if it has one: the
/// position it must stand before.
/// The slot `y` stands in under `a`: the slot of the node of `y`'s
/// anchor chain whose anchor is `a` (`y` itself, or what it was placed
/// after, and so on); none where the chain ends before `a` (a pushed
/// node, or one anchored elsewhere).
fn slot_under(eng: &Engine, y: NodeId, a: NodeId) -> Option<u8> {
    sib_under(eng, y, a).map(|z| eng.node(z).slot())
}

/// The node of `y`'s anchor chain whose anchor is `a` (`slot_under`'s).
fn sib_under(eng: &Engine, y: NodeId, a: NodeId) -> Option<NodeId> {
    let mut z = y;
    for _ in 0..100_000 {
        let zn = eng.placed_node(z)?;
        let an = zn.anchor()?;
        if an == a {
            return Some(z);
        }
        z = an;
    }
    None
}

/// Where a node of rank `rank` placed after `a` and its children goes,
/// from `from` (the children's end) in this segment: past the nodes
/// placed after `a` (slot 1) by a lower rank, and what stands under
/// them (`Ctx::rank_placement`); `from` for an unranked one. The walk
/// stops at a node of `skip` (the node relocated and its subtree, which
/// it must stand before).
fn ranked_end(
    eng: &Engine,
    inner: &Inner,
    a: NodeId,
    from: NodeId,
    rank: u64,
    skip: Option<&FxHashSet<NodeId>>,
) -> NodeId {
    let mut last = from;
    if rank == 0 {
        return last;
    }
    for (_, &x) in inner.nodes.range((Excluded(eng.node(from).pos_hint()), Unbounded)) {
        if skip.is_some_and(|k| k.contains(&x)) {
            break;
        }
        let Some(xn) = eng.placed_node(x) else {
            continue;
        };
        if xn.state() == State::Gone {
            continue;
        }
        let Some(d) = sib_under(eng, x, a) else {
            break;
        };
        let dn = eng.node(d);
        if dn.slot() != 1 || dn.rank() == 0 || dn.rank() >= rank {
            break;
        }
        last = x;
    }
    last
}

/// Whether `x` is a placement of `by`'s, or of one of its placements.
fn own_of(eng: &Engine, x: NodeId, by: NodeId) -> bool {
    let mut q = Some(x);
    while let Some(y) = q {
        if y == by {
            return true;
        }
        q = eng.placed_node(y).and_then(|n| n.parent);
    }
    false
}

/// Whether `x` standing between a placement's floor and it strands it:
/// a node of a later slot under `a` than `s`, or of none (pushed, or
/// anchored elsewhere), not `by`'s own.
fn strands(eng: &Engine, x: NodeId, by: NodeId, a: NodeId, s: u8, rank: u64) -> bool {
    // (one not in the table yet: made by this commit, its own)
    let Some(xn) = eng.placed_node(x) else {
        return false;
    };
    if xn.state() == State::Gone || x == a {
        return false;
    }
    // (a placement of `by`'s own, kept or replaced: where the replaced
    // one stands, the one made anew goes)
    if own_of(eng, x, by) {
        return false;
    }
    let t = slot_under(eng, x, a);
    // (and, of a ranked one after `a`, one placed after `a` by a higher
    // rank: `Ctx::rank_placement`)
    let bad = !matches!(t, Some(t) if t <= s)
        || (s == 1 && rank > 0 && t == Some(1) && sib_under(eng, x, a).is_some_and(|d| eng.node(d).rank() > rank));
    if bad && crate::obs::enabled() && crate::sched::wake_log() {
        elog!(
            "stranded: anchor {} slot {s}: node {} (op {:?}, anchor {:?} slot {}, under {t:?}) between",
            a.raw(),
            x.raw(),
            xn.op(),
            xn.anchor().map(NodeId::raw),
            xn.slot()
        );
    }
    bad
}

/// The nodes not `by`'s own standing between `lo` and `hi`, in every
/// segment the range crosses, each read-locked in turn before the
/// commit's lock: what the check of a kept placement (`stranded`) cannot
/// see under its lock, where the placement or its floor stands in
/// another segment than its placer.
fn foreign_between(eng: &Engine, by: NodeId, lo: Pos, hi: Pos) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = eng.seg_for_pos(lo).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        let inner = seg.inner.read();
        if seg.lo >= hi {
            break;
        }
        for (_, &x) in inner.nodes.range((Excluded(lo), Excluded(hi))) {
            if !own_of(eng, x, by) {
                out.push(x);
            }
        }
        let end = inner.hi;
        drop(inner);
        if end >= hi {
            break;
        }
        cur = eng.order.next(sid, seg.lo);
    }
    out
}

/// Whether a placement of `by`'s kept at `kpos` in slot `s` of anchor
/// `a` is stranded: a node of a later slot under `a`, or of none
/// (pushed, or anchored elsewhere), stands between `floor` (the slot's
/// start) and it: in this segment, under its lock, or among `others`
/// (`foreign_between`, found before the lock), wherever they stand now.
/// A kept placement stands where its slot is; when its anchor's earlier
/// slots moved back and nodes of later slots came between, it is made
/// anew where it belongs.
#[allow(clippy::too_many_arguments)]
fn stranded(
    eng: &Engine,
    inner: &Inner,
    others: &[NodeId],
    by: NodeId,
    a: NodeId,
    s: u8,
    floor: Pos,
    kpos: Pos,
    rank: u64,
) -> bool {
    if kpos <= floor {
        return false;
    }
    inner
        .nodes
        .range((Excluded(floor), Excluded(kpos)))
        .any(|(_, &x)| strands(eng, x, by, a, s, rank))
        || others.iter().any(|&x| {
            let p = eng.node(x).pos_hint();
            p > floor && p < kpos && strands(eng, x, by, a, s, rank)
        })
}

/// The last node in this segment after `from` that stands under `a`
/// (its anchor chain reaches `a`): a continuation of `a`'s goes after
/// them all, as what others placed after `a` and its children, and what
/// follows those, comes before it. `from` where none does.
fn attached_end(eng: &Engine, inner: &Inner, a: NodeId, from: NodeId) -> NodeId {
    attached_end_skip(eng, inner, a, from, None)
}

/// `attached_end` passing over the nodes of `skip` (`relocate`).
fn attached_end_skip(eng: &Engine, inner: &Inner, a: NodeId, from: NodeId, skip: Option<&FxHashSet<NodeId>>) -> NodeId {
    let mut last = from;
    for (_, &x) in inner.nodes.range((Excluded(eng.node(from).pos_hint()), Unbounded)) {
        let Some(xn) = eng.placed_node(x) else {
            continue;
        };
        if xn.state() == State::Gone || skip.is_some_and(|k| k.contains(&x)) {
            continue;
        }
        if slot_under(eng, x, a).is_none() {
            break;
        }
        last = x;
    }
    last
}

/// `xs` in the order of their labels as each was read once: another
/// segment's rebalance (`Order::rebalance`) may move a label while the
/// sort runs, and a key read again under it, changed, broke the total
/// order the sort relies on (a panic at the page loop's commit in Grail
/// at sixteen threads, its rests relocated). A snapshot is what every
/// caller wants: an order to place or run nodes in, each of which
/// re-reads its own place under its segment's lock.
pub(crate) fn sort_by_label(eng: &Engine, xs: &mut [NodeId]) {
    xs.sort_by_cached_key(|&n| eng.node(n).pos_hint());
}

pub(crate) fn children_end(eng: &Engine, n: NodeId) -> (NodeId, Option<Pos>) {
    children_end_skip(eng, n, None)
}

/// `children_end` passing over the nodes of `skip` (`relocate`).
fn children_end_skip(eng: &Engine, n: NodeId, skip: Option<&FxHashSet<NodeId>>) -> (NodeId, Option<Pos>) {
    let (mut best, mut best_pos) = (n, eng.node(n).pos_hint());
    let mut first_follow: Option<Pos> = None;
    let Some(r) = eng.node(n).run_record() else {
        return (best, None);
    };
    for &c in &r.placed {
        let Some(cn) = eng.placed_node(c) else {
            continue;
        };
        if cn.state() == State::Gone || skip.is_some_and(|k| k.contains(&c)) {
            continue;
        }
        if cn.follows.load(Ordering::Acquire) {
            first_follow = Some(first_follow.map_or(cn.pos_hint(), |p| p.min(cn.pos_hint())));
            continue;
        }
        let e = subtree_end_skip(eng, c, skip);
        let ep = eng.node(e).pos_hint();
        if ep > best_pos {
            (best, best_pos) = (e, ep);
        }
    }
    (best, first_follow)
}

/// One contribution per field: several to the same field combined.
pub(crate) fn combine_dups(eng: &Engine, xs: Vec<(Field, ValueId)>) -> Vec<(Field, ValueId)> {
    let mut out: Vec<(Field, Vec<ValueId>)> = Vec::new();
    for (f, x) in xs {
        match out.iter_mut().find(|(g, _)| *g == f) {
            Some((_, xs)) => xs.push(x),
            None => out.push((f, vec![x])),
        }
    }
    out.into_iter()
        .map(|(f, xs)| match xs[..] {
            [x] => (f, x),
            _ => (f, eng.monoid(f).combine_all(eng.values(), &xs)),
        })
        .collect()
}

/// The last definition of each field at each locality wins.
pub(crate) fn dedup_defs(defs: Vec<DefRec>) -> Vec<DefRec> {
    let mut seen = FxHashSet::default();
    let mut out: Vec<DefRec> = Vec::with_capacity(defs.len());
    for d in defs.into_iter().rev() {
        if seen.insert((d.f, d.loc)) {
            out.push(d);
        }
    }
    out.reverse();
    out
}

/// A run's definition as filed: its depth (`def_depth`), and for a field
/// it defines at several depths, the one multi definition (`Def::multi`).
struct Filed {
    f: Field,
    depth: u16,
    value: ValueId,
    rel: Option<Rel>,
    multi: bool,
}

/// The order of the depths definitions are filed at, the widest first.
fn outer(d: u16) -> u32 {
    if d == GLOBAL { 0 } else { u32::from(d) + 1 }
}

/// `defs` (deduplicated) at their depths under `b`, one per field: the
/// last at each depth, outermost first in a multi value (a global one
/// outermost of all); a relation is never one of several.
fn filed_defs(v: &Values, defs: &[DefRec], b: &Brackets) -> Vec<Filed> {
    let mut at: FxHashMap<Field, usize> = FxHashMap::default();
    type Parts = (Field, Option<Rel>, Vec<(u16, ValueId)>);
    let mut ps: Vec<Parts> = Vec::with_capacity(defs.len());
    for d in defs {
        let depth = def_depth(d.loc, b);
        let i = *at.entry(d.f).or_insert_with(|| {
            ps.push((d.f, None, Vec::new()));
            ps.len() - 1
        });
        let e = &mut ps[i];
        if e.1.is_some() || d.rel.is_some() {
            e.2.clear();
        }
        e.1 = d.rel;
        e.2.retain(|x| x.0 != depth);
        e.2.push((depth, d.value));
    }
    ps.into_iter()
        .map(|(f, rel, mut xs)| {
            if let [(depth, value)] = xs[..] {
                return Filed {
                    f,
                    depth,
                    value,
                    rel,
                    multi: false,
                };
            }
            xs.sort_by_key(|x| outer(x.0));
            Filed {
                f,
                depth: xs[0].0,
                value: v.list(xs.iter().flat_map(|&(d, x)| [v.int(i64::from(d)), x]).collect()),
                rel,
                multi: true,
            }
        })
        .collect()
}

/// The most reads at one anchor a commit files under one hold of that
/// anchor's segment's lock (`commit`'s step 2).
const ANCHOR_BATCH: usize = 4096;

/// A reader as a commit files it once (`commit`'s `filed_once`): field,
/// serial, anchor, inclusive, path and answer.
type FiledKey = (Field, u32, NodeId, bool, PathId, Option<ValueId>);

/// Files a read of `f` at its anchor, in the segment the anchor stands
/// in (`inner`, under its lock): no record of it, which is its node's
/// record's (`guard::readers_at`), but the field in the segment's set,
/// the reader among the anchor's foreign readers where it reads at
/// another node, or, for a derived read's `witness`, the reader itself
/// in the anchor's witnesses. True for the segment's first read of `f`
/// (the caller adds it to the readers' index).
fn file_reader(eng: &Engine, inner: &mut Inner, f: Field, r: Reader, witness: bool) -> bool {
    if witness {
        let a = eng.node(r.anchor());
        push_pruned(&mut a.foreign.lock().witness, (f, r), |x| {
            live(eng, x.1.node(), x.1.serial)
        });
        a.has_foreign.store(true, Ordering::Release);
    } else if r.anchor() != r.node() {
        let a = eng.node(r.anchor());
        let mut fo = a.foreign.lock();
        fo.readers.insert(r.node());
        fo.fields.insert(f);
        drop(fo);
        a.has_foreign.store(true, Ordering::Release);
    }
    if read::finds_fields(eng, r.path()) {
        crate::segment::guard_insert(&mut inner.derived, f, r.anchor());
    }
    crate::segment::guard_insert(&mut inner.guarded, f, r.anchor())
}

/// (debug) The readers a change of brackets' walk found mid-commit, their
/// reads at its region installed and not filed (`readers_of_fields`), by
/// node and serial, with the scope count then: each owes a check of its
/// unfiled reads in its commit's step 6 with the scope count moved past
/// its run's start, asserted there, and none left at a quiet point.
#[cfg(debug_assertions)]
pub(crate) static OWED: crate::lock::Mx<Option<FxHashMap<(NodeId, u32), u64>>> = crate::lock::Mx::new(None);

/// (debug) At a quiet point: every clean node's reads of its siblings
/// (`ReadKind::Following`) hold, none left stale by a change of structure
/// its commit and its wakers both passed (`Engine::struct_gen`).
#[cfg(debug_assertions)]
pub(crate) fn assert_siblings_hold(eng: &Engine) {
    for i in 0..eng.nodes.len() {
        let Some(n) = eng.nodes.get(i) else { continue };
        if n.state() != State::Clean || n.pos_hint() == Pos(0) {
            continue;
        }
        let Some(r) = n.run_record() else { continue };
        // (each read going on from the one before, as the run read them
        // and its commit checks them: one pass over the siblings)
        let mut at = None;
        for rd in r.reads.iter() {
            if let ReadKind::Following { i } = *rd.kind() {
                let now = read::following_on(eng, n, i, &mut at);
                assert!(
                    read::apply_path(eng, now.map(|x| read::text_value(eng, &x)), rd.path()) == rd.seen(),
                    "a quiet point with node {:?}'s read of its siblings {:?} stale",
                    n.id,
                    rd.kind()
                );
            }
        }
    }
}

/// (debug, observe; `PHITEX_END_CHECK`) The claims at a settled evaluation's end: each
/// taken node held by a live claimer whose walk reaches it, each claimer's
/// walk from itself to its last taken sibling holding every sibling it
/// takes there, and no taken node's definitions or contributions filed at
/// its place. A line per breach: a unit held twice, or by none, is a
/// claim race (the `TikZ` manual at -j16 typeset a table's first row
/// twice, its unit in a rest's claim and on the line on its own).
pub(crate) fn claims_breaches(eng: &Engine) -> Vec<String> {
    let mut out = Vec::new();
    let mut walked: FxHashSet<(NodeId, NodeId)> = FxHashSet::default();
    let mut taken: Vec<(NodeId, Option<NodeId>)> = Vec::new();
    for i in 0..eng.nodes.len() {
        let Some(n) = eng.nodes.get(i) else { continue };
        if n.state() == State::Gone || n.pos_hint() == Pos(0) {
            continue;
        }
        if n.taken() {
            taken.push((n.id, n.claimer()));
            match n.claimer().and_then(|c| eng.placed_node(c)) {
                None => out.push(format!(
                    "node {:?} taken with no live claimer ({:?})",
                    n.id,
                    n.claimer()
                )),
                Some(c) if c.state() == State::Gone => {
                    out.push(format!("node {:?} taken by {:?}, gone", n.id, c.id));
                }
                Some(_) => {}
            }
            if let Some(seg) = eng.seg_for_pos(n.pos_hint()) {
                let inner = seg.inner.read();
                let p = n.pos_hint();
                if inner.defs.values().any(|m| m.get(&p).is_some_and(|d| d.by == n.id))
                    || (inner.nodes.get(&p) == Some(&n.id) && inner.contribs.values().any(|m| m.get(&p).is_some()))
                {
                    out.push(format!(
                        "node {:?} taken by {:?} with definitions or contributions filed at its place",
                        n.id,
                        n.claimer()
                    ));
                }
            }
        }
        // (its walk: every sibling it takes from itself to its claim's end)
        let Some(end) = n.claim_end.load(Ordering::Acquire).checked_sub(1).map(NodeId::from_raw) else {
            continue;
        };
        // (what it holds, a run of it that committed claimed)
        if n.run_record().is_some_and(|r| r.claim == 0) {
            out.push(format!(
                "claimer {:?} holds siblings to {end:?}, its record claims none",
                n.id
            ));
        }
        let all = n.claim_all.load(Ordering::Acquire);
        let mut ps = read::SiblingParents::of(n);
        let mut cur = Some(n.seg_hint());
        let mut lower = Some(n.pos_hint());
        let mut reached = false;
        'segs: while let Some(sid) = cur {
            let seg = eng.seg(sid);
            if seg.unit != n.unit {
                break;
            }
            let inner = seg.inner.read();
            let lo = lower.map_or(Unbounded, Excluded);
            for (_, id) in inner.nodes.range((lo, Unbounded)) {
                let x = eng.node(*id);
                let takes = if all {
                    let op = eng.op(x.op());
                    x.state() != State::Gone && op.sibling() && op.text() && !x.held_before(eng, n.id, n.pos_hint())
                } else {
                    ps.takes(eng, x)
                };
                if takes {
                    walked.insert((n.id, x.id));
                }
                if takes && (x.claimer() != Some(n.id) || !x.taken()) {
                    out.push(format!(
                        "claimer {:?} (claim to {:?}) passes over {:?}, held by {:?}, taken {}",
                        n.id,
                        end,
                        x.id,
                        x.claimer(),
                        x.taken()
                    ));
                }
                if x.id == end {
                    reached = true;
                    break 'segs;
                }
            }
            let lo = seg.lo;
            drop(inner);
            lower = None;
            cur = eng.order.next(sid, lo);
        }
        if !reached {
            out.push(format!(
                "claimer {:?}'s claim end {:?} not after it on the line",
                n.id, end
            ));
        }
    }
    for (x, c) in taken {
        if let Some(c) = c
            && !walked.contains(&(c, x))
        {
            out.push(format!("node {x:?} taken by {c:?}, outside that claim's walk"));
        }
    }
    out
}

/// Index changes made under a segment's lock, applied before it is let go
/// (a field-index shard under it, as a split takes one): applied after
/// it, one commit's removal of a segment's last definition of a field
/// could land after another's addition of a first one, and the index lose
/// a segment that holds the field, every read passing over it for good
/// (amsldoc at -j8: a section's counter read past the section before it).
#[derive(Default)]
struct IndexOps {
    defs_add: Vec<Field>,
    defs_remove: Vec<Field>,
    contribs_add: Vec<Field>,
    contribs_remove: Vec<Field>,
    readers_add: Vec<Field>,
}

impl IndexOps {
    fn with_capacity(defs: usize, contribs: usize, reads: usize) -> IndexOps {
        IndexOps {
            defs_add: Vec::with_capacity(defs),
            defs_remove: Vec::with_capacity(defs),
            contribs_add: Vec::with_capacity(contribs),
            contribs_remove: Vec::with_capacity(contribs),
            readers_add: Vec::with_capacity(reads),
        }
    }

    /// Applied under the segment's lock, its removals checked against
    /// what the segment holds now (a placement this commit made may have
    /// filed a prediction of a field the commit's own run stopped
    /// defining).
    /// Its lists are emptied, not freed: that is after the lock.
    fn apply(&mut self, eng: &Engine, seg: &Segment, inner: &Inner) {
        for f in self.defs_add.drain(..) {
            eng.defs.add(f, seg.lo, seg.id);
            eng.bump(f);
        }
        for f in self.contribs_add.drain(..) {
            eng.contribs.add(f, seg.lo, seg.id);
            eng.bump(f);
        }
        for f in self.readers_add.drain(..) {
            eng.readers.add(f, seg.lo, seg.id);
        }
        for f in self.defs_remove.drain(..) {
            if inner.defs.get(&f).is_none_or(PosMap::is_empty) {
                eng.defs.remove(f, seg.lo, seg.id);
            }
            eng.bump(f);
        }
        for f in self.contribs_remove.drain(..) {
            if inner.contribs.get(&f).is_none_or(PosMap::is_empty) {
                eng.contribs.remove(f, seg.lo, seg.id);
            }
            eng.bump(f);
        }
    }
}

/// The labels a node's label stays within for its life: its segment's
/// range now (a relabel stays in it, a split narrows it); None when gone.
fn node_span(eng: &Engine, n: NodeId) -> Option<(Pos, Pos)> {
    let node = eng.node(n);
    loop {
        if node.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(node.seg_hint());
        let inner = seg.inner.read();
        if inner.nodes.get(&node.pos_hint()) == Some(&n) {
            return Some((seg.lo, inner.hi));
        }
        if node.state() == State::Gone {
            return None;
        }
    }
}

/// The labels a range reader's range stays within (`index::RangeIndex`).
fn range_span(eng: &Engine, r: &RangeReader) -> (Pos, Pos) {
    let me = eng.node(r.node);
    let lo = match r.from {
        Some(n) => node_span(eng, n).map_or(Pos(0), |s| s.0),
        None => read::unit_start(eng, me),
    };
    let hi = match r.to {
        Some(n) => node_span(eng, n).map_or(Pos(u64::MAX), |s| s.1),
        None if r.next => Pos(u64::MAX),
        None => node_span(eng, r.node).map_or(Pos(u64::MAX), |s| s.1),
    };
    (lo, hi)
}

/// Files range readers in their fields' interval lists (one lock a field),
/// and each `next` stopped at a node not yet committed at that node; one
/// whose stop has committed meanwhile is re-asked at once.
fn file_ranges(eng: &Engine, w: Option<&Worker>, mut rs: Vec<(Field, RangeReader)>, by: NodeId, st: &mut CommitStats) {
    rs.sort_by_key(|x| x.0);
    let mut layout = eng.layout_gen.load(Ordering::Acquire);
    let mut again: Vec<(Field, RangeKey, RangeReader)> = Vec::new();
    let mut i = 0;
    while i < rs.len() {
        let f = rs[i].0;
        let j = i + rs[i..].iter().take_while(|x| x.0 == f).count();
        let items: Vec<(Pos, Pos, RangeReader)> = rs[i..j]
            .iter()
            .map(|(_, r)| {
                let (lo, hi) = range_span(eng, r);
                (lo, hi, r.clone())
            })
            .collect();
        let keys = eng.ranges.insert(f, items, |r| live(eng, r.node, r.serial));
        // (a rebalance since the spans were found may have moved a node
        // out of them: filed again over their spans now)
        while eng.layout_gen.load(Ordering::Acquire) != layout {
            layout = eng.layout_gen.load(Ordering::Acquire);
            for (k, (_, r)) in keys.iter().zip(&rs[i..j]) {
                let (lo, hi) = range_span(eng, r);
                eng.ranges.refile(f, *k, lo, hi);
            }
        }
        for (k, (_, r)) in keys.into_iter().zip(&rs[i..j]) {
            if !file_stop(eng, f, k, r) || !file_bounds(eng, f, k, r) {
                again.push((f, k, r.clone()));
            }
        }
        i = j;
    }
    let mut memo = read::FoldMemo::new();
    for (f, k, r) in again {
        reask_range(eng, w, f, k, &r, by, false, st, &mut memo);
    }
}

/// Files a `next` reader whose search stopped at a node not yet committed
/// at that node (`reask_holes`); false when the node has committed or gone
/// since: the stop is stale.
fn file_stop(eng: &Engine, f: Field, k: RangeKey, r: &RangeReader) -> bool {
    let (true, Some(stop)) = (r.hole, r.to) else {
        return true;
    };
    let n = eng.node(stop);
    // (a running node may be past its commit's take of its stops and still
    // open, a hole while it commits (`Node::is_open`): marked before it is
    // looked at, so either the end of its run (`reask_late_stops`) sees the
    // mark or this sees the node no longer open)
    if matches!(n.state(), State::Running | State::RunningDirty | State::RunningInert) {
        n.late_stops.store(true, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    let Some((_, mut inner)) = own_write(eng, n) else {
        return false;
    };
    if !n.is_open() {
        return false;
    }
    push_pruned(&mut inner.stops, (f, k, r.clone()), |x| live(eng, x.2.node, x.2.serial));
    true
}

/// Files a run that met `holes` before it (`Ctx::hole_before`) with each,
/// to be run again when it commits, is taken, is removed or moves
/// ([`wake_waiters`]); one that is no hole any more by then runs it again
/// at once. Filed before it is looked at, as `stop_at`: a node that stops
/// being a hole meanwhile has its waiters taken after.
fn file_waits(
    eng: &Engine,
    w: Option<&Worker>,
    node: &Arc<Node>,
    serial: u32,
    holes: Vec<NodeId>,
    st: &mut CommitStats,
) {
    for h in holes {
        let hn = eng.node(h);
        push_pruned(&mut hn.waiters.lock(), (node.id, serial), |x| live(eng, x.0, x.1));
        if !hn.is_hole()
            && crate::sched::mark_stale_now(
                eng,
                w,
                node,
                Wake {
                    by: Some(h),
                    cause: Cause::Structure,
                    at_ns: eng.now_ns(),
                },
            )
        {
            st.woken += 1;
        }
    }
}

/// Runs the runs filed with `node` as the hole before them
/// (`file_waits`) again: it has committed, been taken, removed or moved.
/// One with another node before it not in yet is filed with that one
/// instead, not run: its read-on waits for the whole prefix, and run at
/// each hole that fills it did its work up to the read-on again for each
/// (floats2col -j8: 85 nodes woken up to 46 times each, 793 ms of runs
/// thrown away).
fn wake_waiters(eng: &Engine, w: Option<&Worker>, node: &Node, st: &mut CommitStats) {
    let ws = std::mem::take(&mut *node.waiters.lock());
    for (id, serial) in ws {
        if !live(eng, id, serial) {
            continue;
        }
        if let Some(h) = read::on_one_layout(eng, || read::hole_before(eng, eng.node(id))).filter(|&h| h != node.id) {
            let hn = eng.node(h);
            push_pruned(&mut hn.waiters.lock(), (id, serial), |x| live(eng, x.0, x.1));
            // (filed before it is looked at: one in since takes its
            // waiters after, or is seen here)
            if hn.is_hole() {
                continue;
            }
        }
        if crate::sched::mark_stale_now(
            eng,
            w,
            eng.node(id),
            Wake {
                by: Some(node.id),
                cause: Cause::Structure,
                at_ns: eng.now_ns(),
            },
        ) {
            st.woken += 1;
        }
    }
}

/// Files a range reader with the nodes its range starts after and ends
/// at (`Node::bounded`), to be asked again when one is removed; false when
/// one is gone already.
fn file_bounds(eng: &Engine, f: Field, k: RangeKey, r: &RangeReader) -> bool {
    let mut ok = true;
    for b in [r.from, if r.next { None } else { r.to }].into_iter().flatten() {
        if b == r.node {
            continue;
        }
        let n = eng.node(b);
        push_pruned(&mut n.bounded.lock(), (f, k, r.clone()), |x| {
            live(eng, x.2.node, x.2.serial)
        });
        if n.state() == State::Gone {
            ok = false;
        }
    }
    ok
}

/// Whether a range reader's range covers `by`'s label (`at` where `by`
/// is off the line; with `left`, its old place, `relocate`), on one
/// layout (`read::on_one_layout`): the labels of
/// `by` and of the range's ends taken under their segments' locks, and
/// taken again if one of those segments moved meanwhile. (Labels taken
/// one by one without a lock, a relabel between them compared an old
/// label with a new one: a contribution before a reader's end taken for
/// one after it, the reader never re-asked; linkif's \pdflastlink read
/// with no page's objects before it, issue #5.)
fn covers(eng: &Engine, r: &RangeReader, by: NodeId, at: Pos, left: Option<&Left>) -> bool {
    let label = |n: NodeId| read::pos_of(eng, n).unwrap_or_else(|| eng.node(n).pos_hint());
    read::on_one_layout(eng, || {
        let at = left.map_or_else(|| read::pos_of(eng, by).unwrap_or(at), |l| old_place(eng, l).0);
        let me = eng.node(r.node);
        let from = match r.from {
            Some(n) => label(n),
            None => read::unit_start(eng, me),
        };
        // (an old place is told by the node before it where its segment was
        // relabelled since: a range from just after that node holds it. Taken
        // for one before the range, the reader was never asked: amsldoc's
        // index at -j8, a page's finisher moved from between two rests, the
        // second kept what it had contributed there, 7 builds in 3000)
        if at < from || (at == from && left.is_none()) {
            return false;
        }
        match r.to {
            Some(n) => {
                let t = label(n);
                if r.next || r.incl { at <= t } else { at < t }
            }
            None => r.next || at < label(r.node),
        }
    })
}

/// Whether two records are the same one (or both none).
pub(crate) fn same_record(a: Option<&Arc<RunRecord>>, b: Option<&Arc<RunRecord>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// The node's label under `inner` if it is there, else its last known.
fn pos_in(inner: &Inner, node: &Node) -> Pos {
    let p = node.pos_hint();
    let _ = inner.nodes.get(&p);
    p
}

/// Commits `p` as `node`'s run. Woken readers go to `w`'s deque.
#[allow(clippy::too_many_lines)]
pub(crate) fn commit(eng: &Engine, w: &Worker, node: &Arc<Node>, mut p: Product) -> CommitStats {
    let _filing = Filing::begin();
    let mut st = CommitStats::default();
    let t0 = Instant::now();
    // (a run that publishes nothing new keeps the record it began on, and
    // only that one: taken by a claim meanwhile, the node's products were
    // withdrawn (`retract`, its record none), and given back, its run
    // ended here with nothing of its own. Committed, the record took the
    // run's reads and no definitions, contributions or output, and the
    // node's next run stood on it (`Ctx::last_run_stands`: every read
    // holds), so the node made nothing for good: SerbianDateLat at -j4,
    // the paragraph after a verbatim block left out, 2 builds in 3000 on
    // 4 loaded cores, a stood run of it ending after the verbatim's
    // `\begin` claimed it and its next run gave it back. Void: it runs
    // again on what is there now)
    let base = p.base.take();
    if p.unchanged && !same_record(node.record().as_ref(), base.as_ref()) {
        st.void = true;
        return st;
    }
    // (a run whose last run stood that `commit_stood` left to a full
    // commit: that run's reads are this one's)
    if let Some(r) = p.stood.take() {
        p.reads.extend(r.reads.iter());
    }
    let ww = Some(w);
    // (a run that published nothing new: the last record's products, its
    // placements kept as they are)
    // (one relocated since its last commit checks its placements where
    // it stands now: they are the last run's again, matched and kept or
    // moved as a run's are, `relocate`)
    let moved = node.moved.swap(false, Ordering::AcqRel);
    let keep_placed = p.unchanged && node.record().is_some() && !moved;
    // (a removed node's front has run: what it defines is known now)
    crate::sched::clear_front(eng, node);
    // (whether its definitions reach readers outside its settling layer
    // at once: before any walk of this commit asks, `sched::settles_edge`)
    if !p.unchanged {
        node.settle_now.store(p.settle_now, Ordering::Release);
        crate::sched::clear_move(eng, node);
    }
    if let Some(r) = node.record().filter(|_| p.unchanged) {
        p.defs.clone_from(&r.defs);
        p.contribs.clone_from(&r.contribs);
        p.output = r.output;
        p.effect = Some(r.effect);
        // (but a run's own claim where it says so, `Ctx::unchanged_unclaimed`)
        if !p.own_claim {
            p.claim = r.claim;
            p.claim_all = r.claim_all;
        }
        p.placements.clear();
        if moved {
            p.ranks.clear();
            p.placements = replay_placements(eng, node.id, &r.placed, &mut p.ranks);
        }
        if p.state.is_none() && !p.at_hole {
            p.state = r.state;
        }
    }
    // (the fields a settling node defines: a reader of one past the
    // layer's frontier waits for it, `Ctx::set_frontier`)
    let settling = eng.op(node.op()).settles_at_quiet();
    if settling {
        for d in &p.defs {
            eng.mark_settled(d.f);
        }
    }
    let frontier = p.frontier;
    // (a run that went on from its last run's state rests on that run's
    // reads: kept, but those it read again)
    let mut own_reads = p.reads.len();
    let mut gone_kept: Vec<(Field, NodeId)> = Vec::new();
    // (the kept reads this run read again with another answer: the state
    // it resumed from rested on the old one, `replaced_moved` below)
    let mut replaced_moved: Vec<ReadKind> = Vec::new();
    // (a run that went on from the whole of its last run's reads, and a
    // filed one of those it no longer rests on, `ReadRec::filed`)
    let mut went_on = false;
    let mut lost_filed = false;
    if p.resumed.get()
        && let Some(r) = node.run_record()
    {
        went_on = true;
        let rreads: &[crate::node::ReadRec] = &r.reads.iter().collect::<Vec<_>>();
        let again: FxHashMap<(ReadKind, PathId), Option<ValueId>> =
            p.reads.iter().map(|x| (x.key(), x.seen())).collect();
        // (a kept read of the line this run read again and found moved: a
        // range or a read at a node, which is what a state folded along
        // the line rests on; the state it resumed from was built on the
        // old answer, and the new read, which replaces the kept one in
        // the record, holds, so no check would see it. Not a `next` that
        // met a hole: nothing of the state rests on an answer there. A
        // plain read of a field at the node, a placement's output, are
        // the run's own to act on as it reads them each run)
        for x in rreads {
            if let Some(&seen) = again.get(&x.key())
                && seen != x.seen()
                && matches!(
                    x.kind(),
                    ReadKind::Fold { .. }
                        | ReadKind::Next { .. }
                        | ReadKind::Field {
                            at: Anchor::Before(_) | Anchor::AfterOwn(_),
                            ..
                        }
                )
                && !(matches!(x.kind(), ReadKind::Next { .. }) && x.seen().is_none())
            {
                replaced_moved.push(*x.kind());
            }
        }
        // (not the next contribution after a node gone: no run reads from
        // it again, and its going moved the read from the node before it,
        // which carries the change; kept, it would move at every commit)
        // (nor a read at a node gone: it asks the run again where that
        // node stood, once, below, and is not kept)
        let is_gone = |n: NodeId| eng.placed_node(n).is_none_or(|n| n.state() == State::Gone);
        let gone = |x: &crate::node::ReadRec| match *x.kind() {
            ReadKind::Next { after: Some(n), .. } => is_gone(n),
            ReadKind::Field {
                at: Anchor::Before(n) | Anchor::AfterOwn(n),
                ..
            } => is_gone(n),
            _ => false,
        };
        for x in rreads {
            if let ReadKind::Field {
                f,
                at: Anchor::Before(n) | Anchor::AfterOwn(n),
            } = *x.kind()
                && x.seen().is_some()
                && is_gone(n)
                && !again.contains_key(&x.key())
            {
                gone_kept.push((f, n));
            }
        }
        // (nor a placement's output: a run that parks reads the outputs
        // its state rests on again each run, as it places them; one it
        // did not reach this run, past where it stopped, its state does
        // not rest on, and kept it would refute the state when that
        // placement runs)
        // (what that run filed itself stands as what it kept filed does (`plan_reads`,
        // `FILED`), though it is not marked so: taken for a reader of that commit
        // alone, one read again was neither kept nor retired, and stood beside the
        // new one. A page loop of 14 900 runs had 12 300 readers for one read; each
        // paragraph taken back asked it for every one, each asking made another run
        // and another reader, and the build went on for ever: acm at -j16 with
        // waits, a claim that took 80 paragraphs, 1 build in some 4000)
        let filed = |x: &crate::node::ReadRec| x.filed() || (r.state.is_some() && stays_filed(x.kind(), x));
        // (a filed read this run read again with the same answer stays
        // filed, and this run's own read of it is dropped: filed again it
        // would be one more live reader of the same read, one a commit,
        // and every walk would ask the node once per commit since the
        // floor (xassoccnt's manual 8% slower at -j1))
        let filed_again: FxHashSet<(ReadKind, PathId)> = rreads
            .iter()
            .filter(|x| filed(x) && again.get(&x.key()) == Some(&x.seen()))
            .map(crate::node::ReadRec::key)
            .collect();
        if !filed_again.is_empty() {
            p.reads.retain(|r| !filed_again.contains(&r.key()));
            own_reads = p.reads.len();
        }
        p.reads.extend(
            rreads
                .iter()
                .filter(|x| {
                    let read_again = again.get(&x.key());
                    if filed(x) {
                        let keep = read_again.is_none_or(|&seen| seen == x.seen()) && !gone(x);
                        lost_filed |= !keep;
                        return keep;
                    }
                    read_again.is_none() && !gone(x) && !matches!(x.kind(), ReadKind::Placed { .. })
                })
                .map(|x| {
                    let mut y = *x;
                    y.set_filed(filed(x));
                    y
                }),
        );
    }
    for d in &mut p.defs {
        if let Some(c) = d.rel {
            d.value = rel_value_at(eng, d.f, node.id, c);
            if ftrace(eng, d.f) {
                let i = reaching_at(eng, d.f, node.id, false);
                elog!(
                    "ftrace: rel-file {} by {} pos {} input-by {:?} input {} value {} t {}",
                    eng.values().as_str(d.f.0).unwrap_or_default(),
                    node.id.raw(),
                    node.pos_hint().0,
                    i.as_ref().and_then(|r| r.by).map(NodeId::raw),
                    i.and_then(|r| r.value)
                        .map_or("none".to_owned(), |x| eng.values().render(x)),
                    eng.values().render(d.value),
                    eng.now_ns()
                );
            }
        }
    }
    let defs = dedup_defs(std::mem::take(&mut p.defs));
    let brackets = effective_brackets(node, p.effect);
    let filed = filed_defs(&eng.values, &defs, &brackets);
    // (a global definition by a node standing outside every scope is seen
    // as a local one at its depth is: one confirms a prediction, filed
    // at depth 0, of its value)
    let at_top = filed.iter().any(|d| d.depth == GLOBAL) && read::depth_of(eng, node.id) == Some(0);
    let bracket_change: Option<Brackets>;
    let contribs = combine_dups(eng, std::mem::take(&mut p.contribs));
    let mut last = node.record();
    let serial = node.serial.load(Ordering::Acquire) + 1;
    let old_placed: Vec<NodeId> = last.as_ref().map(|r| r.placed.clone()).unwrap_or_default();
    let kept = match_placements(eng, &old_placed, &p.placements);
    // (the nodes of other segments between a kept placement and the
    // lowest floor its check can have, the placer or a node it places
    // after: its check under the lock sees its own segment only)
    // (a kept placement's floor is the placer's, or one of the nodes it
    // or a placement before it places after: each its own span, from the
    // lowest of those to it. One span from the lowest anchor of all to
    // the farthest kept placement took in the whole text between a page
    // loop at the line's end, whose kept rest is next to it, and the
    // text node its new finisher goes after: every loop commit read
    // every node after that page's text, para4000 -j8's page chain 0.5 s
    // of its 1.1 s)
    let others: Vec<NodeId> = {
        let mut lo = node.pos_hint();
        let mut spans: Vec<(Pos, Pos)> = Vec::new();
        for (what, k) in p.placements.iter().zip(&kept) {
            if let Placement::FollowAfter(at, ..) = what
                && let Some(an) = eng.placed_node(*at)
            {
                lo = lo.min(an.pos_hint());
            }
            if let Some(k) = k {
                let kp = eng.node(*k).pos_hint();
                if kp > lo {
                    spans.push((lo, kp));
                }
            }
        }
        spans.sort_unstable();
        let mut merged: Vec<(Pos, Pos)> = Vec::with_capacity(spans.len());
        for (a, b) in spans {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        merged
            .into_iter()
            .flat_map(|(a, b)| foreign_between(eng, node.id, a, b))
            .collect()
    };
    // (the definitions its last run made that this run does not, for the
    // first text node it places anew: a run that now ends earlier, its
    // rest made after it (a recut), left those to the rest, whose first
    // run makes them again; filed as the rest's prediction, a reader after
    // it whose answer stays is not run again while the rest has not run,
    // and the rest's commit asks again those whose answer moved,
    // `settle_predictions`)
    let dropped: Vec<DefRec> = last
        .as_ref()
        .filter(|r| !r.provisional)
        .map(|r| {
            r.defs
                .iter()
                .filter(|d| d.rel.is_none() && !defs.iter().any(|x| x.f == d.f))
                .copied()
                .collect()
        })
        .unwrap_or_default();
    let mut rest_taken = dropped.is_empty();
    // everything a placement needs but its label, made before the lock
    let mut fresh: Vec<Option<(Arc<Node>, Predicted)>> = p
        .placements
        .iter()
        .zip(&kept)
        .enumerate()
        .map(|(i, (what, k))| {
            if k.is_some() && !matches!(what, Placement::FollowAfter(..) | Placement::FollowAfterPlaced(..)) {
                return None;
            }
            let (op, args) = what.key();
            let id = NodeId::from_raw(eng.nodes.reserve() as u64);
            let (n, mut pred) = built(eng, node.unit, Some(node.id), op, args.to_vec(), id);
            placed_effect(&p.place_effects, i, &n, &mut pred);
            // (made anew in place of the one at its index, of its
            // operation, which goes: that one's definitions are its
            // prediction, so that a reader after it whose answer stays
            // the same is not run again)
            if k.is_none()
                && let Some(&o) = old_placed.get(i)
                && !kept.contains(&Some(o))
                && let Some(on) = eng.placed_node(o)
                && on.op() == op
                && let Some(r) = on.record()
            {
                pred.inherit(&r.defs);
            }
            if !rest_taken && k.is_none() && eng.op(op).text() {
                rest_taken = true;
                let more: Vec<DefRec> = dropped
                    .iter()
                    .filter(|d| !pred.fields().any(|f| f == d.f))
                    .copied()
                    .collect();
                pred.inherit(&more);
            }
            Some((n, pred))
        })
        .collect();
    // (which reads this commit files. A run that goes on from its last
    // run keeps that run's reads, filed by the commits before: their
    // readers stand (`FILED`, from the node's `filed_floor` on), and this
    // commit files only the reads since, so that a loop parking at every
    // contributor of a long stretch does work for what it read now, not
    // for all it has read. All are filed anew when one of the kept ones
    // drops out, whose reader only a floor raised past it retires, and
    // after a run that did not go on. A read a next run makes again in
    // any case, a search that met a hole, stands for this commit alone)
    let file_all = !went_on || lost_filed;
    if file_all {
        for r in &mut p.reads {
            r.set_filed(false);
        }
    }
    // the record, made before the lock: no allocation under it
    // (its reads coded, `reads::Reads`; the run's, in its order, kept here
    // for this commit's checks)
    let reads = std::mem::take(&mut p.reads);
    let mut rec = Arc::new(RunRecord {
        serial,
        output: p.output,
        defs,
        contribs,
        reads: crate::reads::Reads::new(&reads),
        sources: {
            let mut s = std::mem::take(&mut p.sources);
            if (p.unchanged || p.resumed.get())
                && let Some(r) = node.record()
            {
                s.extend_from_slice(&r.sources);
            }
            s.sort_unstable();
            s.dedup();
            s.retain(|&x| x != node.id);
            s.into_boxed_slice()
        },
        // (`placed`, swapped in under the lock)
        placed: Vec::new(),
        claim: p.claim,
        claim_all: p.claim_all,
        effect: if brackets == Brackets::default() {
            Effect::None
        } else {
            Effect::Scope(brackets)
        },
        provisional: false,
        state: p.state,
        waits: std::mem::take(&mut p.waits).into_boxed_slice(),
        // (its reads kept from the run before were made under that run's)
        scope_gen: match node.record() {
            Some(r) if p.unchanged || p.resumed.get() => p.scope_gen.min(r.scope_gen),
            _ => p.scope_gen,
        },
        moves_gen: match node.record() {
            Some(r) if p.unchanged || p.resumed.get() => p.moves_gen.min(r.moves_gen),
            _ => p.moves_gen,
        },
        text: Some(p.text.clone()),
        told: p.told,
    });
    let fields_of = |r: &Option<Arc<RunRecord>>| -> (Vec<Field>, Vec<Field>) {
        r.as_ref().map_or_else(Default::default, |r| {
            (
                r.defs.iter().map(|d| d.f).collect(),
                r.contribs.iter().map(|c| c.0).collect(),
            )
        })
    };
    let (mut old_fields, mut old_contribs) = fields_of(&last);
    // (a definition its last run made and this one does not: `withdraws`)
    let mut withdrew = false;
    let nd = rec.defs.len() + old_fields.len();
    let nc = rec.contribs.len() + old_contribs.len();
    let mut changed_defs: Vec<Field> = Vec::with_capacity(nd);
    let mut changed_contribs: Vec<Field> = Vec::with_capacity(nc);
    let mut rels: Vec<(Field, Rel)> = Vec::with_capacity(rec.defs.len());
    let mut placed: Vec<NodeId> = Vec::with_capacity(p.placements.len().max(old_placed.len()));
    let mut made: Vec<Arc<Node>> = Vec::with_capacity(p.placements.len());
    // (the scratch of the filing under the lock, each as long as it can
    // grow there: nothing is allocated under it)
    let np = p.placements.len();
    let mut deferred: Vec<Deferred> = Vec::with_capacity(np);
    let mut replaced: Vec<(NodeId, Field, ValueId, u16)> = Vec::with_capacity(filed.len());
    let mut widened: Vec<(Field, u16)> = Vec::new();
    let mut removed_kept: Vec<NodeId> = Vec::with_capacity(np);
    // (with their labels as each was read once, and their order before:
    // `sort_by_label`'s, sorted in place)
    let mut old_follows: Vec<(Pos, usize, NodeId)> = Vec::with_capacity(old_placed.len());
    let mut waiting: Vec<usize> = Vec::with_capacity(np);
    let mut made_now: Vec<bool> = Vec::with_capacity(np);
    let mut moving: Vec<NodeId> = Vec::with_capacity(np);
    let mut removed: Vec<NodeId> = Vec::with_capacity(old_placed.len() + np);
    // (the runs of the fields the filing empties, freed after the lock)
    let mut gone_runs: (
        Vec<crate::segment::PosMap<crate::segment::Def>>,
        Vec<crate::segment::PosMap<ValueId>>,
    ) = (
        Vec::with_capacity(old_fields.len()),
        Vec::with_capacity(old_contribs.len() + rec.contribs.len()),
    );
    // what the lock decides of the walks and of the run's own reads
    let mut walks: Vec<(Field, Here)> = Vec::with_capacity(nd);
    let mut wake: Vec<(NodeId, NodeId, Field)> = Vec::with_capacity(8);
    let mut later: Vec<(Field, Reader, NodeId)> = Vec::new();
    let mut holes: Vec<(Field, RangeKey, RangeReader)> = Vec::new();
    let mut unchecked: Vec<usize> = Vec::with_capacity(reads.len());
    let mut ix = IndexOps::with_capacity(nd, nc, reads.len());
    let mut room: Option<Made> = None;
    let mut plan = plan_reads(eng, node, &reads, serial, file_all, rec.state.is_some());
    let next_ends = std::mem::take(&mut plan.next_ends);
    let mut refuted = plan.refuted.take();
    let mut read_fields: Vec<Field> = plan.here.iter().map(|x| x.0).collect();
    read_fields.sort_unstable();
    read_fields.dedup();
    // (what the run defines and contributes, by field: the last run's
    // others are taken back under the lock, each looked up here, not
    // searched for)
    let new_fields: FxHashSet<Field> = rec.defs.iter().map(|d| d.f).collect();
    let new_contribs: FxHashSet<Field> = rec.contribs.iter().map(|c| c.0).collect();
    // (the fields its walks after the lock go from its label for, noted
    // with the node until they are done: `Node::walking`)
    let walking = Walking::new(node);
    let mut tries = 0;
    todo_room();
    // (what the lock finds the filing would grow: its lists' room made here)
    let mut g = crate::segment::Grow::with_capacity(
        rec.defs.len(),
        rec.contribs.len(),
        read_fields.len(),
        fresh.iter().flatten().map(|(_, p)| p.fields().count()).sum(),
        fresh.len(),
    );
    let layout;
    let (seg_id, seg_lo, old_output, rec, seg_pos, removed) = loop {
        let Some((seg, mut inner)) = own_write(eng, node) else {
            return st;
        };
        if node.taken() {
            return st;
        }
        // (a node that has not committed may be given a relation ahead of
        // its run meanwhile, `learn_shape`: what this run does not define of
        // it is withdrawn, so the diff is against that record)
        {
            let now = node.last.lock();
            // (what an unchanged run keeps, read before the lock from the
            // record it began on: that record withdrawn or replaced since,
            // the commit is void, as above)
            if p.unchanged && !same_record(now.as_ref(), base.as_ref()) {
                drop(now);
                drop(inner);
                st.void = true;
                return st;
            }
            let same = same_record(now.as_ref(), last.as_ref());
            if !same {
                last = now.clone();
                drop(now);
                drop(inner);
                (old_fields, old_contribs) = fields_of(&last);
                gone_runs.0.reserve(old_fields.len());
                gone_runs.1.reserve(old_contribs.len() + rec.contribs.len());
                continue;
            }
        }
        if Segment::needs_split(&inner) {
            let id = SegId(u32::try_from(eng.segs.reserve()).expect("segment ids"));
            seg.split(&mut inner, eng, id);
            continue;
        }
        // (labels for its new placements: a segment used up takes room
        // from a neighbour first, once)
        if tries < crate::order::ROOM_TRIES && !seg.has_room(&inner, fresh.iter().filter(|x| x.is_some()).count()) {
            drop(inner);
            tries += 1;
            eng.order
                .rebalance(eng, seg.id, fresh.iter().filter(|x| x.is_some()).count());
            continue;
        }
        let t_lock = Instant::now();
        let cpu_lock = crate::lock::thread_cpu_ns();
        let section = crate::obs::Section::enter();
        let pos = pos_in(&inner, node);
        // room for what is filed, made outside the lock
        if let Some(m) = room.as_mut() {
            m.install(eng, &mut inner);
        }
        inner.grow_for(
            &mut g,
            eng,
            pos,
            rec.defs.iter().map(|d| d.f),
            rec.contribs.iter().map(|c| c.0),
            &read_fields,
            fresh.iter().flatten().flat_map(|(_, p)| p.fields()),
            usize::from(brackets.closes > 0 || brackets.opens > 0)
                + fresh.iter().flatten().filter(|(_, p)| p.brackets()).count(),
            old_fields.iter().copied(),
            [holes.capacity(), wake.capacity().min(later.capacity())],
            fresh.iter().flatten().map(|(n, _)| n.op()),
        );
        if !g.is_empty() {
            drop(section);
            drop(inner);
            room = Some(g.make());
            let [h, w] = g.scratch();
            holes.reserve(h.saturating_sub(holes.len()));
            wake.reserve(w.saturating_sub(wake.len()));
            later.reserve(w.saturating_sub(later.len()));
            continue;
        }
        let mut lap = crate::obs::Laps::new(t_lock);
        // brackets, then definitions at their depths
        bracket_change = file_brackets(eng, &mut inner, node, pos, brackets);
        // (predictions this commit replaced, handed on once the segment's
        // lock is let go)
        file_defs(
            &mut inner,
            node.id,
            pos,
            &filed,
            at_top,
            &mut st,
            &mut replaced,
            &mut changed_defs,
            &mut widened,
            &mut rels,
            &mut ix,
        );
        for &f in &old_fields {
            if new_fields.contains(&f) {
                continue;
            }
            if let Some(m) = inner.defs.get_mut(&f)
                && m.get(&pos).is_some_and(|e| e.by == node.id)
            {
                widened.extend(m.remove(&pos).map(|e| (f, e.depth)));
                withdrew = true;
                changed_defs.push(f);
                if m.is_empty() {
                    // (its run freed after the lock)
                    gone_runs.0.extend(inner.defs.remove(&f));
                    ix.defs_remove.push(f);
                }
            }
        }
        if !widened.is_empty() {
            node.widened.lock().append(&mut widened);
        }
        lap.lap("defs");
        // contributions
        file_contribs(&mut inner, pos, &rec.contribs, &mut changed_contribs, &mut ix);
        for &f in &old_contribs {
            if new_contribs.contains(&f) {
                continue;
            }
            if let Some(m) = inner.contribs.get_mut(&f)
                && m.remove(&pos).is_some()
            {
                changed_contribs.push(f);
                if m.is_empty() {
                    ix.contribs_remove.push(f);
                }
            }
        }
        changed_contribs.sort_unstable();
        changed_contribs.dedup();
        for &f in &changed_contribs {
            gone_runs.1.extend(inner.resum_keep(eng, f));
            eng.bump(f);
        }
        for &f in &changed_defs {
            eng.bump(f);
        }
        lap.lap("contribs");
        // placements
        let mut after = node.id;
        let mut in_seg = true;
        // (a continuation made anew takes the place of the one it
        // replaces: what others placed after this node's children since,
        // before that one, stays before it, as a page fired in this node
        // does; in the order of their labels, taken from the front)
        old_follows.extend(
            old_placed
                .iter()
                .copied()
                .filter(|n| !kept.contains(&Some(*n)))
                .filter(|&n| {
                    eng.placed_node(n)
                        .is_some_and(|x| x.state() != State::Gone && x.slot() == 2)
                })
                .enumerate()
                .map(|(i, n)| (eng.node(n).pos_hint(), i, n)),
        );
        old_follows.sort_unstable();
        let mut follows_at = 0;
        // (a kept placement's subtree end found only where a placement
        // follows it: the last one's subtree may be a whole chain)
        let mut kept_end: Option<NodeId> = None;
        // (the last placement with a label: one made in this commit and put
        // off to after the lock has none yet, and goes before the next
        // placement kept, `waiting`, so that one still stands after it)
        let mut labelled = node.id;
        // (whether the last placement went after another node than this
        // one: one following it goes after it there, not before a
        // continuation of this node's that it replaces)
        let mut elsewhere = false;
        // (the placement before, where it stands: a kept one follows it)
        let mut prev: Option<NodeId> = None;
        // (`made_now`: whether each placement is a node made by this
        // commit; `moving`: the placements relocated by this commit, put
        // off to after the lock as one made anew is, standing nowhere yet
        // for the checks of those after them)
        for (i, what) in p.placements.iter().enumerate() {
            // (a placement after another node goes after that one's
            // children, not after this subtree's end: not walked for it,
            // a loop rest's whole chain of rests after it at each rest's
            // commit)
            if let Some(k) = kept_end.take() {
                after = if matches!(what, Placement::FollowAfter(..) | Placement::FollowAfterPlaced(..)) {
                    k
                } else {
                    subtree_end(eng, k)
                };
                labelled = after;
            }
            let after_pos = if moving.contains(&labelled) {
                Pos(0)
            } else {
                eng.node(labelled).pos_hint()
            };
            // (after a placement of this run: after the node it stands
            // for; one made by this commit is placed after it, not kept
            // where it stood before that node was)
            let resolved;
            let mut kept_i = kept[i];
            // (a matched placement not standing where it is placed now:
            // relocated, `relocate`)
            let mut move_k: Option<NodeId> = None;
            let what = match what {
                Placement::FollowAfterPlaced(j, op, a) => {
                    if made_now[*j]
                        && let Some(k) = kept_i.take()
                    {
                        move_k = Some(k);
                    }
                    resolved = Placement::FollowAfter(placed[*j], *op, a.clone());
                    &resolved
                }
                w => w,
            };
            made_now.push(true);
            let rank_i = match what {
                Placement::FollowAfter(..) => p.ranks.get(i).copied().unwrap_or(0),
                _ => 0,
            };
            if let Some(k) = kept_i {
                let kn = eng.node(k);
                // (one placed after another node stands while it is still
                // after that node and its children, wherever the placer is:
                // a node may place after a node before itself)
                let (floor, ceiling) = match what {
                    Placement::FollowAfter(at, ..) => {
                        let (e, before) = children_end(eng, *at);
                        (eng.node(e).pos_hint(), before)
                    }
                    Placement::Child(..) | Placement::Follow(..) => (after_pos, None),
                    Placement::FollowAfterPlaced(..) => unreachable!("resolved above"),
                };
                // (and nothing of a later slot under its anchor stands
                // between: one left where it was when the slots before
                // it moved back is made anew where it belongs)
                let (anchor, slot, sfloor) = match what {
                    Placement::FollowAfter(at, ..) => (*at, 1, floor),
                    Placement::Child(..) => (node.id, 0, floor),
                    Placement::Follow(..) if elsewhere => {
                        // (the placement before not in the table yet, made
                        // by this commit and put off: the floor stands)
                        let q = prev.expect("a placement before, placed elsewhere");
                        let f = eng
                            .placed_node(q)
                            .filter(|qn| {
                                qn.state() != State::Gone && qn.pos_hint() != Pos(0) && !moving.contains(&qn.id)
                            })
                            .map_or(floor, |qn| eng.node(subtree_end(eng, qn.id)).pos_hint());
                        (q, 1, f)
                    }
                    Placement::Follow(..) => (node.id, 2, floor),
                    Placement::FollowAfterPlaced(..) => unreachable!("resolved above"),
                };
                let kpos = kn.pos_hint();
                // (a ranked one after another node: of its rank still, no
                // node of a higher rank before it, `Ctx::rank_placement`)
                let rank = if slot == 1 { rank_i } else { 0 };
                if kn.state() != State::Gone
                    && kpos > floor
                    && ceiling.is_none_or(|c| kpos < c)
                    && kn.rank() == rank
                    && !stranded(eng, &inner, &others, node.id, anchor, slot, sfloor, kpos, rank)
                {
                    // (kept, it is placed after the node it is placed after
                    // now: what moves that node moves it, `relocate`, and
                    // the checks of slots under a node, `slot_under`, find
                    // it under the node it stands under; with its last
                    // anchor it stayed behind when that one moved, and was
                    // foreign between its new anchor and its continuation,
                    // which was made anew, #45)
                    // (every field of where it stands as a placement made
                    // here sets them: anchor, slot, rank, continuation or
                    // child)
                    kn.anchor.store(anchor.raw() + 1, Ordering::Release);
                    kn.slot.store(slot, Ordering::Release);
                    kn.rank.store(rank, Ordering::Release);
                    kn.follows
                        .store(!matches!(what, Placement::Child(..)), Ordering::Release);
                    placed.push(k);
                    kept_end = Some(k);
                    prev = Some(k);
                    elsewhere = matches!(what, Placement::FollowAfter(..));
                    for d in waiting.drain(..) {
                        if deferred[d].2.is_none() {
                            deferred[d].2 = Some(k);
                        }
                    }
                    made_now[i] = false;
                    if place_log() && slot == 1 {
                        eprintln!(
                            "place-log: kept {} by {} anchor {} floor {} at {} before {:?}",
                            k.raw(),
                            node.id.raw(),
                            anchor.raw(),
                            floor.0,
                            kpos.0,
                            ceiling.map(|c| c.0)
                        );
                    }
                    continue;
                }
                if place_log() && slot == 1 {
                    eprintln!(
                        "place-log: not kept {} by {} anchor {} floor {} at {} before {:?} rank {} of {rank}",
                        k.raw(),
                        node.id.raw(),
                        anchor.raw(),
                        floor.0,
                        kpos.0,
                        ceiling.map(|c| c.0),
                        kn.rank()
                    );
                }
                move_k = Some(k);
            }
            // (a relocation keeps the node, its record and its own
            // placements (docs/spec-continuations.md §2.3); one across
            // units, or of a node a claim holds or takes, is a remake: its
            // place is its claimer's, among the claimer's siblings, and a
            // node's unit is fixed at its making)
            let movable = move_k.filter(|&k| {
                let kn = eng.node(k);
                let unit = match what {
                    // (one made by this commit, not on the line yet: of the placer's unit)
                    Placement::FollowAfter(at, ..) => Some(eng.placed_node(*at).map_or(node.unit, |a| a.unit)),
                    _ => Some(node.unit),
                };
                !matches!(kn.state(), State::Gone | State::Inert | State::RunningInert)
                    && kn.claimer().is_none()
                    && unit == Some(kn.unit)
                    && kn.pos_hint() != Pos(0)
            });
            if let Some(k) = move_k
                && movable.is_none()
            {
                removed_kept.push(k);
            }
            let (n, pred) = match (movable, fresh[i].take()) {
                (Some(k), _) => {
                    moving.push(k);
                    (eng.node(k).clone(), None)
                }
                (None, Some((n, pred))) => (n, Some(pred)),
                (None, None) => {
                    let (op, args) = what.key();
                    let id = NodeId::from_raw(eng.nodes.reserve() as u64);
                    let (n, mut pred) = built(eng, node.unit, Some(node.id), op, args.to_vec(), id);
                    placed_effect(&p.place_effects, i, &n, &mut pred);
                    (n, Some(pred))
                }
            };
            let id = n.id;
            n.follows
                .store(!matches!(what, Placement::Child(..)), Ordering::Release);
            placed.push(id);
            let at = match what {
                Placement::FollowAfter(at, _, _) => Some(*at),
                Placement::Child(..) | Placement::Follow(..) => None,
                Placement::FollowAfterPlaced(..) => unreachable!("resolved above"),
            };
            let (anchor, slot) = match what {
                Placement::FollowAfter(at, ..) => (*at, 1),
                Placement::Child(..) => (node.id, 0),
                Placement::Follow(..) if elsewhere => (prev.expect("a placement before, placed elsewhere"), 1),
                Placement::Follow(..) => (node.id, 2),
                Placement::FollowAfterPlaced(..) => unreachable!("resolved above"),
            };
            n.anchor.store(anchor.raw() + 1, Ordering::Release);
            n.slot.store(slot, Ordering::Release);
            n.rank.store(if slot == 1 { rank_i } else { 0 }, Ordering::Release);
            prev = Some(id);
            let before = if matches!(what, Placement::Follow(..)) && !elsewhere {
                while old_follows
                    .get(follows_at)
                    .is_some_and(|&(_, _, b)| eng.node(b).pos_hint() <= after_pos)
                {
                    follows_at += 1;
                }
                follows_at += 1;
                old_follows.get(follows_at - 1).map(|x| x.2)
            } else {
                None
            };
            // (one replacing a continuation left behind, with nodes of a
            // later slot between, or standing in another segment: not
            // there, where the continuation belongs)
            let before = before.filter(|&b| {
                let bn = eng.node(b);
                let bp = bn.pos_hint();
                bn.seg_hint() == seg.id
                    && inner.nodes.get(&bp) == Some(&b)
                    && !stranded(eng, &inner, &others, node.id, node.id, 2, after_pos, bp, 0)
            });
            let in_here = at.is_none()
                && pred.is_some()
                && in_seg
                && seg.can_place(&inner)
                && !Segment::needs_split(&inner)
                && eng.node(after).seg_hint() == seg.id
                && inner.nodes.get(&eng.node(after).pos_hint()) == Some(&after)
                && before.is_none_or(|b| {
                    eng.node(b).seg_hint() == seg.id && inner.nodes.get(&eng.node(b).pos_hint()) == Some(&b)
                });
            if in_here {
                // (a continuation goes after what others placed after this
                // node and its children, and what follows those)
                let after = if slot == 2 && before.is_none() {
                    attached_end(eng, &inner, node.id, after)
                } else {
                    after
                };
                let pred = pred.expect("a node made anew");
                made.push(match before {
                    Some(b) => place_before(eng, seg, &mut inner, b, n, pred),
                    None => place(eng, seg, &mut inner, after, n, pred),
                });
                labelled = id;
            } else {
                in_seg = false;
                if at.is_none() {
                    waiting.push(deferred.len());
                }
                deferred.push((i, at.unwrap_or(after), before, n, pred));
            }
            // (one after another node goes after its children there: what
            // follows it is checked against that)
            // (a node this commit made after another not on the line yet
            // goes after it later, in order: nothing is placed after it here)
            if let Some(a) = at
                && eng.placed_node(a).is_some()
            {
                labelled = children_end(eng, a).0;
            }
            elsewhere = at.is_some();
            after = id;
        }
        if keep_placed {
            placed.clone_from(&old_placed);
        }
        removed.extend(old_placed.iter().copied().filter(|n| !placed.contains(n)));
        removed.append(&mut removed_kept);
        // (a placement that relabelled the segment moved this node's label)
        let pos = pos_in(&inner, node);
        lap.lap("placements");
        // reads anchored here
        node.commits.fetch_add(1, Ordering::AcqRel);
        // (the run has looked at it, `RunProduct::on_park`. Before it says that it
        // commits: one that asks it before then sets `asked`, and its check below
        // sees that; one after has it run again, and says this again after,
        // `wake_reader`. Cleared at that check, what was said between went: a page
        // loop that had parked at a piece running again went on past it with the
        // lines the piece had taken back, acm at -j16 on starts, 1 build in 24 000,
        // a wrong page)
        node.kept_moved.store(false, Ordering::SeqCst);
        node.committing.store(true, Ordering::SeqCst);
        file_here_reads(eng, seg, &mut inner, node.id, &mut plan.here, &mut plan.other, &mut ix);
        lap.lap("readers");
        // the walks, as far as this segment goes
        changed_defs.sort_unstable();
        changed_defs.dedup();
        // (a run re-asked while it ran commits what it defines but walks
        // none of it: it runs again at once, and its next commit walks
        // these with its own, against what each reader read; walked now,
        // the readers after it ran on a value its next run took back:
        // floats2col at -j16, a piece re-asked by a routine's give-back
        // while it ran published a stale float list, and every page's
        // routine after it ran on it and again, 4 000 finisher runs for
        // 194 fires, accl 27112. Those of its last such commit too,
        // `Node::unwalked`)
        let stale_run = node.state() == State::RunningDirty;
        let mut to_walk: Vec<Field> = if stale_run { Vec::new() } else { changed_defs.clone() };
        {
            let mut u = node.unwalked.lock();
            if stale_run {
                if u.is_empty() && !changed_defs.is_empty() {
                    eng.unwalked.lock().push(node.id);
                }
                u.extend(changed_defs.iter().copied());
                u.sort_unstable();
                u.dedup();
                if !u.is_empty() {
                    node.transient.store(true, Ordering::Release);
                }
            } else if !u.is_empty() {
                node.transient.store(false, Ordering::Release);
                to_walk.append(&mut u);
                to_walk.sort_unstable();
                to_walk.dedup();
            }
            // (walked after the lock from where the node then stands: a
            // relocation lifting it first walks them from here, `lift`)
            walking.add(to_walk.iter().copied());
            // (its range readers are asked last, and by where it stands then:
            // a page's finisher that took back what it wrote to the .out file
            // and was moved past the end of the text before that asked none of
            // those between, and they kept it; acm at -j16 on starts, 1 build
            // in 2000)
            walking.add_ranges(changed_contribs.iter().copied());
        }
        // (what stands in this segment as its walks see it, `reask_later`)
        layout = eng.layout_gen.load(Ordering::Acquire);
        for &f in &to_walk {
            walks.push((
                f,
                walk_here(eng, &mut inner, f, pos, node.id, &mut wake, &mut later, &mut st),
            ));
        }
        // (a `next` reader stops at a node to run again as at a hole,
        // `Node::is_open`: taken at every commit)
        // (into room made before the lock, `Grow::scratch`)
        holes.extend(inner.stops.extract_if(.., |s| s.2.to == Some(node.id)));
        lap.lap("walks");
        // the run's own reads at its position, answered again (under
        // scopes after the lock: an answer may lie past a close)
        let plain = !read::scoped(eng);
        for (i, r) in reads.iter().enumerate() {
            if r.filed() && !file_all {
                continue;
            }
            let (kind, path) = r.kind_path();
            if let ReadKind::Field { f, at: Anchor::Me } = *kind
                && plain
                && !read::client_path(eng, path)
                && let Some((_, d)) = Segment::reaching(&inner, f, pos, false)
            {
                if refuted.is_none() && through(eng, Reaching::of(&d.plain(&eng.values)), path) != r.seen() {
                    note_refute(
                        eng,
                        f,
                        node.id,
                        Some(d.by),
                        r.seen(),
                        through(eng, Reaching::of(&d.plain(&eng.values)), path),
                    );
                    refuted = Some(i);
                }
            } else {
                unchecked.push(i);
            }
        }
        if serial == 1 {
            inner.holes = inner.holes.saturating_sub(1);
        }
        std::mem::swap(
            &mut Arc::get_mut(&mut rec).expect("the record is not shared yet").placed,
            &mut placed,
        );
        let old = node.last.lock().replace(rec.clone());
        // (the record replaced, kept where it may stand again, `Node::prior`)
        *node.prior.lock() = old.clone().filter(|o| !Arc::ptr_eq(o, &rec) && o.may_stand_again(eng));
        // (its record published: a placer that looked at it before this
        // sees the sequence moved, or this commit's read of the placer's
        // record below comes after the placer's, `waited_holds`)
        seq_begin(node);
        if old.as_ref().is_some_and(|o| o.reads.len() > 0) {
            inner.replaced = inner.replaced.saturating_add(1);
        }
        for r in reads.iter().filter(|_| crate::obs::enabled()) {
            if let Some(f) = r.kind().field()
                && ftrace(eng, f)
            {
                elog!(
                    "ftrace: read {} by {} ({}) serial {serial} seen {} filed {} {:?} t {}",
                    eng.values().as_str(f.0).unwrap_or_default(),
                    node.id.raw(),
                    eng.op(node.op()).name(),
                    r.seen().map_or(0, ValueId::raw),
                    r.filed(),
                    *r.kind(),
                    eng.now_ns()
                );
            }
        }
        for d in rec.defs.iter().filter(|_| crate::obs::enabled()) {
            if ftrace(eng, d.f) {
                elog!(
                    "ftrace: def {} by {} ({}) serial {serial} pos {} rel {:?} value {} changed {} t {}",
                    eng.values().as_str(d.f.0).unwrap_or_default(),
                    node.id.raw(),
                    eng.op(node.op()).name(),
                    node.pos_hint().0,
                    d.rel.is_some(),
                    eng.values().render(d.value),
                    changed_defs.contains(&d.f),
                    eng.now_ns()
                );
            }
        }
        if file_all {
            node.filed_floor.store(serial, Ordering::Release);
        }
        node.serial.store(serial, Ordering::Release);
        // (`PHITEX_INTERMED_LOG`: the commit, its fields whose
        // definitions and contributions moved, each changed definition's
        // value)
        if crate::obs::im_on() {
            use std::fmt::Write as _;
            for f in changed_defs.iter().chain(&changed_contribs) {
                crate::obs::im_changed(f.0.raw());
            }
            let mut d = String::new();
            // (a commit of thousands of definitions, the preamble's: their
            // count alone)
            if changed_defs.len() > 512 {
                let _ = write!(d, " many={}", changed_defs.len());
            } else {
                let ch: std::collections::HashSet<Field> = changed_defs.iter().copied().collect();
                let mut put = std::collections::HashSet::new();
                for x in rec.defs.iter().filter(|x| ch.contains(&x.f)) {
                    put.insert(x.f);
                    let _ = write!(d, " {}={}", crate::obs::im_field(eng, x.f), x.value.raw());
                }
                for &f in changed_defs.iter().filter(|f| !put.contains(*f)) {
                    let _ = write!(d, " {}=-", crate::obs::im_field(eng, f));
                }
            }
            let mut c = String::new();
            for &f in &changed_contribs {
                let _ = write!(c, " {}", crate::obs::im_field(eng, f));
            }
            elog!(
                "imc\t{}\t{serial}\t{}\t{}\t{}\t{}\t{d}\t{c}",
                node.id.raw(),
                crate::sched::log_clock(std::time::Instant::now()),
                u8::from(old.as_ref().is_some_and(|o| o.output != rec.output)),
                u8::from(old.as_ref().is_none_or(|o| o.provisional)),
                eng.quiets.load(Ordering::Relaxed)
            );
        }
        // (`PHITEX_REFUTE_LOG`: a run again whose products are its last
        // run's, defined, contributed and output alike: a cutoff's)
        if refute_log()
            && let Some(o) = old.as_ref().filter(|o| !o.provisional)
        {
            let same = o.output == rec.output
                && o.contribs == rec.contribs
                && o.defs.len() == rec.defs.len()
                && o.defs
                    .iter()
                    .zip(&rec.defs)
                    .all(|(a, b)| a.f == b.f && a.value == b.value && a.rel == b.rel);
            elog!(
                "redo:\t{}\t{}\t{}",
                node.id.raw(),
                eng.op(node.op()).name(),
                u8::from(same)
            );
        }
        // (`PHITEX_KREAD_KEYS=a|b|…` or `*`, with `PHITEX_REFUTE_LOG`: each
        // committed text run's reads of those fields, the value's id, for
        // the scaling report's predictor test: what a paragraph start would
        // have had to guess)
        if refute_log() && eng.op(node.op()).text() {
            let keys = kread_keys();
            for r in &reads {
                if let ReadKind::Field { f, at: Anchor::Me } = *r.kind()
                    && let Some(name) = eng.values().as_str(f.0)
                    && (keys.is_empty() || keys.contains(&name))
                {
                    elog!(
                        "kread:\t{}\t{}\t{name}\t{}",
                        node.id.raw(),
                        pos.0,
                        r.seen().map_or(0, ValueId::raw)
                    );
                }
            }
        }
        if let Some(o) = &old {
            eng.stale_reads.fetch_add(o.reads.len() as u64, Ordering::Relaxed);
        }
        let old_output = last.as_ref().filter(|r| !r.provisional).map(|r| r.output);
        lap.lap("checks");
        ix.apply(eng, seg, &inner);
        // (the room reserved in the field indexes and not added into)
        eng.defs.release();
        eng.contribs.release();
        eng.readers.release();
        lap.lap("index");
        st.commit_ns = ns(t_lock);
        st.commit_cpu_ns = crate::lock::thread_cpu_ns().saturating_sub(cpu_lock);
        drop(section);
        drop(inner);
        (st.commit_allocs, st.commit_frees) = crate::obs::section_take();
        lap.report(node.id.0, st.commit_ns, rec.defs.len(), reads.len());
        if !replaced.is_empty() {
            eng.pred_pending.lock().append(&mut replaced);
        }
        drop(old);
        break (seg.id, seg.lo, old_output, rec, pos, removed);
    };
    #[cfg(test)]
    if let Some(h) = eng.move_hook.get() {
        h("filing", node.id, node.id);
    }
    // 2. reads anchored elsewhere
    // (a node read at that is gone by now: a read that found a value there
    // finds none, and no removal will ask it again)
    let mut anchor_gone: Vec<(Field, NodeId)> = gone_kept;
    file_elsewhere(eng, ww, node, serial, plan, &changed_defs, &mut anchor_gone, &mut st);
    // deferred placements: after a node elsewhere (one placed after this
    // node was removed or taken, which withdrew this record, goes with it)
    let mut moves = 0u64;
    // (those still to move: the place of one is not after another that
    // stands where it stood, about to come after it)
    let mut to_move: FxHashSet<NodeId> = deferred.iter().filter(|d| d.4.is_none()).map(|d| d.3.id).collect();
    for (i, at, before, n, pred) in deferred {
        // (a relocation: after what it is placed after now, if this run
        // still stands)
        let Some(pred) = pred else {
            if node.state() == State::Gone || !node.record().is_some_and(|r| Arc::ptr_eq(&r, &rec)) {
                continue;
            }
            let to = if matches!(
                p.placements[i],
                Placement::FollowAfter(..) | Placement::FollowAfterPlaced(..)
            ) {
                Target::AfterChildren(at)
            } else if let Some(b) = before {
                Target::Before(b, at)
            } else {
                Target::After(at)
            };
            to_move.remove(&n.id);
            if relocate(eng, ww, node.id, &n, to, &to_move, &mut st) {
                moves += 1;
                *w.log.lock().moved_by_op.entry(n.op()).or_default() += 1;
            }
            continue;
        };
        let n = if matches!(
            p.placements[i],
            Placement::FollowAfter(..) | Placement::FollowAfterPlaced(..)
        ) {
            place_after_children(eng, at, n, pred)
        } else if let Some(b) = before {
            place_before_node(eng, b, at, n, pred)
        } else {
            place_after(eng, at, n, pred)
        };
        if node.state() == State::Gone || !node.record().is_some_and(|r| Arc::ptr_eq(&r, &rec)) {
            unfile(eng, ww, &n);
            continue;
        }
        made.push(n);
    }
    if moves > 0 {
        w.log.lock().placements_moved += moves;
    }
    // (the ledger: a run after a run of the same node that left every
    // output as it was, its definitions and relations, its contributions,
    // its output, its brackets and its placements, is a wasted run:
    // nothing after it is asked again for it, `Report::runs_wasted`)
    if last.as_ref().is_some_and(|r| !r.provisional)
        && changed_defs.is_empty()
        && changed_contribs.is_empty()
        && old_output == Some(rec.output)
        && bracket_change.is_none()
        && made.is_empty()
        && removed.is_empty()
        && moves == 0
    {
        *w.log.lock().wasted_by_op.entry(node.op()).or_default() += 1;
    }
    // what this run no longer places goes once what replaces it stands: a
    // node made anew in place of a removed one has filed its definitions
    // as predicted, and the readers after it whose answer stays are not
    // asked again
    for id in removed {
        // (one a commit cut short never placed is not on the line)
        if let Some(n) = eng.placed_node(id) {
            // (one a sibling's claim took: that claimer read its text,
            // `Ctx::following`, and now reads another's there, as for a
            // client's removal, `Engine::remove`. A paragraph whose line
            // a rerun of its placer remade kept the old line, and the new
            // one ran as a paragraph of its own after it)
            let claimer = n.claimer().filter(|&c| n.taken() && c != node.id);
            unfile(eng, ww, n);
            if let Some(c) = claimer.and_then(|c| eng.placed_node(c)) {
                mark_dirty(
                    eng,
                    ww,
                    c,
                    Wake {
                        by: Some(id),
                        cause: Cause::Structure,
                        at_ns: eng.now_ns(),
                    },
                );
            }
        }
    }
    // (or what no record says: a run takes its siblings as it claims
    // (`Ctx::claim`), and one stopped after that leaves them held with
    // nothing committed. The run after it takes a record that stands, and
    // the claim is that record's again)
    if p.claim > 0 || last.as_ref().is_some_and(|r| r.claim > 0) || node.claim_end.load(Ordering::Acquire) != 0 {
        // (the claim the record keeps, of the rest or of siblings, as its
        // count says: a run that published nothing new (`Ctx::unchanged`)
        // keeps its last run's claim, and the flag its own run's walk
        // left (a claim of none: siblings) read that last run's claim of
        // the rest, usize::MAX, as one of every sibling. A page's
        // finisher whose routine ended in a fatal error on values not
        // settled, run again with its page stale, took 43 finishers of
        // the next loop that way, inert ever after: thumbs at -j8, a
        // timeout in 48, accl 25360)
        node.claim_all.store(p.claim_all, Ordering::Release);
        apply_claim(eng, ww, node, p.claim);
    }
    // (a definition withdrawn: the readers it re-asks wait for this node
    // until its walks are done and the first node after it they woke is
    // known, then for that one, `withdraws`)
    let withdraws = withdrew && withdraws(eng, node);
    // (the frontier this run moved, before any reader is asked again: one
    // woken by this commit past it reads what the layer defines and waits
    // there (`Ctx::hold_at_frontier`). Set after the re-asks, the woken
    // reader began on the old frontier and read on past the new one, and
    // ran again on what a run held before it then defined)
    if let Some(at) = frontier {
        eng.frontier_gen.fetch_add(1, Ordering::AcqRel);
        eng.frontier_by.store(node.id.raw() + 1, Ordering::Release);
        let new = at.map_or(0, |n| n.raw() + 1);
        let old = eng.frontier.swap(new, Ordering::AcqRel);
        crate::sched::log_frontier(eng, old, new, Some(node.id), "set");
        // (moved on: the speculation window widens where nothing ahead
        // was refuted since, docs/spec-window.md)
        let pos = |x: u64| {
            x.checked_sub(1)
                .and_then(|x| eng.placed_node(NodeId::from_raw(x)))
                .map(|n| n.pos_hint())
        };
        if new != old && (new == 0 || (old != 0 && pos(new) > pos(old))) {
            let by = match (pos(old), pos(new)) {
                (Some(a), Some(b)) => (b.0.saturating_sub(a.0)) / crate::order::GAP,
                _ => crate::sched::WINDOW_STEP,
            };
            crate::sched::window_moved_on(eng, by);
        }
    }
    // a changed bracket: the readers after it whose answer moved
    if let Some(old) = bracket_change {
        reask_after_own_effect(eng, ww, node, seg_pos, old, brackets, &old_fields, &mut st);
    }
    // 3. the walks: readers the lock found changed, then on past the segment
    for (n, by, f) in wake {
        let rn = eng.node(n);
        if mark_stale(
            eng,
            ww,
            rn,
            Wake {
                by: Some(by),
                cause: Cause::Changed {
                    field: f,
                    site: Some(by),
                },
                at_ns: eng.now_ns(),
            },
        ) {
            st.woken += 1;
        }
    }
    {
        let _memo = read::WalkMemo::new();
        for (f, r, by) in later {
            reask_reader(eng, ww, f, &r, Some(by), &mut st);
        }
    }
    for (f, h) in walks {
        match h {
            Here::Done => {}
            Here::On(by) => reask_later(eng, ww, f, (seg_id, seg_lo, layout), by, &mut st),
            Here::From(by) => reask(eng, ww, f, eng.node(by).pos_hint(), seg_id, by, &mut st),
            Here::Stopped(h, at, by) => {
                if !stop_at(eng, ww, (at, h), f, 0, &mut st) {
                    reask(eng, ww, f, eng.node(by).pos_hint(), seg_id, by, &mut st);
                }
            }
        }
    }
    if serial == 1 {
        let defined: Vec<(Field, u16)> = rec.defs.iter().map(|d| (d.f, def_level(eng, d.f, node.id))).collect();
        walk_stopped(eng, ww, node, node.pos_hint(), seg_id, &defined, &mut st);
    }
    for &f in &changed_contribs {
        reask_ranges(eng, ww, f, seg_pos, node.id, &holes, &mut st);
    }
    // (its walks done)
    drop(walking);
    let mut memo = read::FoldMemo::new();
    for (f, k, r) in holes {
        reask_range(eng, ww, f, k, &r, node.id, false, &mut st, &mut memo);
    }
    if !made.is_empty() {
        let mut log = w.log.lock();
        for n in &made {
            *log.placed_by_op.entry(n.op()).or_default() += 1;
        }
    }
    // (queued in their order: the ready heap takes the first queued first
    // among equal keys (`sched::Ready`), so its placements run in their
    // order, a child before the node after it, where `sched::Ready`
    // ties them (the settling layer's, keyed at the frontier, which this
    // run moved above))
    for n in &made {
        enqueue(
            eng,
            ww,
            n,
            Wake {
                by: Some(node.id),
                cause: Cause::Created { by: Some(node.id) },
                at_ns: eng.now_ns(),
            },
        );
        settle_predictions(eng, ww, n, &mut st);
    }
    // (the frontier moved: its placements stand, so a reader let go meets
    // them)
    if frontier.is_some() {
        crate::sched::release_frontier(eng, ww);
        crate::sched::release_withdrawn(eng, ww);
    }
    // (a run ahead of the frontier in: the speculation window grows by a
    // place, and the runs it held within the width now are let go)
    if node.ahead.load(Ordering::Acquire) > 0 && crate::sched::window_acked(eng) {
        crate::sched::release_frontier(eng, ww);
    }
    if let Some(parent) = node.parent {
        let parent = eng.node(parent);
        if old_output != Some(p.output) {
            reask_parent(eng, ww, parent, node.id, &mut st);
        }
        wake_waiting(eng, ww, parent, node.id, &mut st);
        settle_owed(eng, ww, parent, node.id, &mut st);
    }
    if withdraws {
        let end = subtree_end(eng, node.id);
        crate::sched::mark_front(eng, eng.node(end).pos_hint(), node.unit);
        crate::sched::clear_front(eng, node);
    }
    // (the runs that stopped for this node's commit, `Ctx::read`)
    crate::sched::release_waiting(eng, ww, node.id);
    // its relations from their input now: one that changed before they were
    // filed was computed from the older
    for &(f, c) in &rels {
        if settle_rel(eng, f, node.id, c) {
            st.relative_resolved += 1;
            reask(eng, ww, f, node.pos_hint(), node.seg_hint(), node.id, &mut st);
        }
    }
    // 5. a first relation by this operation
    for (f, c) in rels
        .into_iter()
        .filter_map(|(f, c)| match c {
            Rel::Add(c) => Some((f, c)),
            Rel::Append(_) => None,
        })
        .filter(|_| eng.op(node.op()).alike())
    {
        learn_shape(eng, ww, node.op(), f, c, &mut st);
    }
    // 6. the node's own reads the lock could not answer
    // (one whose field no change has counted since it read stands)
    // (a bracket filed since the run began may have moved any read)
    let scope_moved = read::scoped(eng) && eng.scope_gen.load(Ordering::Acquire) != p.scope_gen;
    // (a filed read's reader stood through the run: one that moved re-asked
    // the run, `Node::asked`, and they are checked with the rest; so too
    // for a run not woken by the answer it parked on, which a change
    // before it ran may have merged into its wake)
    let asked = node.asked.swap(false, Ordering::SeqCst);
    // (its reads of its siblings filed with the nodes they passed, then
    // the line's structure count read, `Engine::struct_gen`: moved since
    // the run began, those reads are checked again. A change counted after
    // this read finds them filed, `check_pullers`, and one counted before
    // is seen here)
    file_pullers(eng, node, serial, &reads[..]);
    let struct_moved = eng.struct_gen.load(Ordering::SeqCst) != p.struct_gen;
    if !file_all && (asked || scope_moved || !p.on_park) {
        unchecked.extend(reads.iter().enumerate().filter(|(_, r)| r.filed()).map(|(i, _)| i));
    } else if !file_all && struct_moved {
        unchecked.extend(
            reads
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r.filed()
                        && matches!(
                            r.kind(),
                            ReadKind::Following { .. } | ReadKind::Next { .. } | ReadKind::Hole
                        )
                })
                .map(|(i, _)| i),
        );
    }
    // (a guess of a placement this run waits for, `Ctx::placed_output_wait`:
    // its child runs again on what this run gave it, and its commit asks
    // this run again, `wake_waiting`; checked here against the output the
    // child had made before, the run was asked again at once and took that
    // stale output, then again once the child had run: lie-hasse's piece
    // of diagrams, 30 s a run, twice per picture moved. Not checked only
    // where that commit is still to come, `waited_holds`: one that came
    // during the run read this node's record before this one's, and its
    // re-ask, if any, asked a running node only to check its reads, so
    // skipped here the run stood on its guess (pgf-umlcd-manual, a
    // picture empty under its \resizebox, about 1 build in 75 at -j4 on 4
    // CPUs))
    let waited: Vec<(usize, NodeId)> = node
        .run_record()
        .map(|r| r.waits.iter().filter_map(|&j| Some((j, *r.placed.get(j)?))).collect())
        .unwrap_or_default();
    let refuted = refuted.or_else(|| {
        let mut memo = read::FoldMemo::new();
        let mut reach = read::ReachMemo::new(unchecked.len());
        // (siblings read in turn, checked in one pass)
        let mut follow_at = None;
        unchecked.into_iter().find(|&i| {
            let r = &reads[i];
            if let ReadKind::Placed { i: j, guess: true } = *r.kind()
                && waited
                    .iter()
                    .any(|&(k, c)| k == j && waited_holds(eng, c, p.looked.get(&c).copied()))
            {
                return false;
            }
            // (a `next`'s answer moves when a node it stopped at commits
            // with nothing, which counts no change of its field)
            if !scope_moved
                && !matches!(r.kind(), ReadKind::Next { .. })
                && r.kind().field().is_some_and(|f| eng.field_epoch(f) == r.epoch)
            {
                return false;
            }
            if let ReadKind::Following { i } = *r.kind() {
                let n = read::following_on(eng, node, i, &mut follow_at);
                return read::apply_path(eng, n.map(|n| read::text_value(eng, &n)), r.path()) != r.seen();
            }
            // (a `next` filed here: checked as filed, `read::as_filed`)
            if let ReadKind::Next { f, after } = *r.kind()
                && let Some(&(to, item)) = next_ends.get(&(f, after))
            {
                return !read::as_filed(to, item, || read::holds(eng, node, r, &mut memo));
            }
            !read::holds_filed(eng, node, r, &mut memo, &mut reach)
        })
    });
    // (debug) a change of brackets' walk that found this commit's reads
    // installed and not filed (`OWED`): checked here against the answer
    // now, the scope count moved past what this run began on
    #[cfg(debug_assertions)]
    if let Some(g) = OWED.lock().as_mut().and_then(|m| m.remove(&(node.id, serial))) {
        assert!(
            refuted.is_some() || (scope_moved && eng.scope_gen.load(Ordering::Acquire) >= g),
            "node {:?} serial {serial}: a change of brackets passed its unfiled reads, and its commit did not check them with the scope count moved",
            node.id
        );
    }
    // (where a read that moved sends the next run: a field's change, the
    // environment's, a range's at the range's start (where the change
    // lies the check does not know: a loop resuming from its state goes
    // back before it), a placement's output)
    // (a read at a node, by a run that parks a state: the change reaches
    // that node, which the next run goes back before; else no site)
    let parks = p.state.is_some();
    let cause_of = |kind: &ReadKind| match kind {
        ReadKind::Field {
            f,
            at: Anchor::Before(n) | Anchor::AfterOwn(n),
        } if parks => Cause::Changed {
            field: *f,
            site: Some(*n),
        },
        ReadKind::Field { f, .. } => Cause::Changed { field: *f, site: None },
        ReadKind::Env { f } => Cause::Environment { field: *f },
        ReadKind::Fold { f, from: start, .. } | ReadKind::Next { f, after: start } => Cause::Range {
            field: *f,
            by: start.or_else(|| first_of_unit(eng, node)).unwrap_or(node.id),
        },
        ReadKind::Placed { .. } => Cause::Output { of: node.id },
        ReadKind::Following { .. } | ReadKind::Hole => Cause::Structure,
    };
    // (a `next` after `n` that answered none, stopped at a node not
    // committed then: no node between `n` and that stop contributed, so
    // the change lies at the contribution or stop it answers now, which
    // is where the next run goes back before, not `n`: a loop parked at
    // a hole the node after `n` filled goes on from where it parked, as
    // when that node's own commit wakes it)
    let cause_of_read = |r: &crate::node::ReadRec| match *r.kind() {
        ReadKind::Next { f, after: Some(n) } if r.seen().is_none() => {
            let now = read::on_one_layout(eng, || {
                read::pos_of(eng, n).map(|at| read::next_contribution(eng, f, Some(at), node.id))
            });
            let by = now.and_then(|x| x.item.map(|(id, _)| id).or(x.stop)).unwrap_or(n);
            Cause::Range { field: f, by }
        }
        _ => cause_of(r.kind()),
    };
    // (a read kept from the run its state came from no longer holds: the
    // run that resumed from that state rests on it. A range read names
    // where the change may lie, and the next run, offered the state, goes
    // back before it as for any range that moved; any other kept read
    // that moved makes the state stale, and the next run starts from
    // nothing. So every kept read is checked once a kept one moved: a
    // kept field read behind a range read's start would otherwise stand
    // unseen. One that took none clears that.)
    let mut causes: Vec<Cause> = Vec::new();
    let mut stale = false;
    let mut kept_moved = false;
    if let Some(i) = refuted
        && refute_log()
        && let Some(f) = reads[i].kind().field()
    {
        // (the commit's own check: the read's old answer and its new one)
        let r = &reads[i];
        let now = read::answer_in(eng, node, r.kind(), r.path(), &mut read::FoldMemo::new());
        note_refute(eng, f, node.id, None, r.seen(), now);
    }
    node.refuted
        .store(refuted.is_some() || !replaced_moved.is_empty(), Ordering::Release);
    if let Some(i) = refuted {
        // (a range from a node, or a read at a node: the change lies
        // there; one from the unit's start names no node a run could go
        // back before, nor one from the site the run was told to go back
        // before, which it did not read again. That site is the one the
        // read's cause names (`cause_of_read`: for a `next` that answered
        // none, the contribution or stop it answers now, not its start):
        // a run woken there that rests on the kept read again would be
        // sent back there at every commit, never from nothing)
        let range = |k: &ReadKind, c: &Cause| match (k, c) {
            (ReadKind::Next { after: Some(_), .. }, Cause::Range { by, .. }) => p.woken_at != Some(*by),
            (
                ReadKind::Fold { from: Some(n), .. }
                | ReadKind::Next { after: Some(n), .. }
                | ReadKind::Field {
                    at: Anchor::Before(n) | Anchor::AfterOwn(n),
                    ..
                },
                _,
            ) => p.woken_at != Some(*n),
            _ => false,
        };
        let c = cause_of_read(&reads[i]);
        let kept = |j: usize| j >= own_reads;
        // (a run that parks a state: the state rests on its own reads as
        // on those it kept, and its next run, offered it, is told only
        // the causes found here; each read that moved is one of them. Told
        // the first alone, a loop rest whose fold moved and whose start
        // page's give-back moved too went on from that state, its read of
        // the give-back kept, unchecked as one woken by the answer it
        // parked on, and stood on the routine's earlier run: a float and
        // its links on argumentation-doc's page 9, 2 to 7 builds in 60 at
        // -j4, accl 24790, 25034)
        let rests = |j: usize| kept(j) || parks;
        if kept(i) {
            stale = !range(reads[i].kind(), &c);
            kept_moved = true;
        }
        causes.push(c);
        if rests(i) {
            let mut memo = read::FoldMemo::new();
            for (j, r) in reads.iter().enumerate() {
                if !rests(j) || j == i || stale {
                    continue;
                }
                // (as the check above: a field no change has counted
                // since it was read stands; a sibling's read, answered
                // only in turn with the ones before it, is taken as
                // moved)
                let moved = match r.kind() {
                    ReadKind::Following { .. } => kept(j),
                    _ if !scope_moved
                        && !matches!(r.kind(), ReadKind::Next { .. })
                        && r.kind().field().is_some_and(|f| eng.field_epoch(f) == r.epoch) =>
                    {
                        false
                    }
                    _ => !read::holds(eng, node, r, &mut memo),
                };
                if !moved {
                    continue;
                }
                let c = cause_of_read(r);
                kept_moved |= kept(j);
                if !kept(j) || range(r.kind(), &c) {
                    causes.push(c);
                } else {
                    stale = true;
                }
            }
        }
    }
    // (a kept read the run read again with another answer, `replaced_moved`:
    // the state it resumed from rested on the old answer, as for a kept
    // read that moved: a range from a node or a read at a node names
    // where, and the next run, offered the state, goes back before it,
    // unless the run was told to go back before that node, or (a `next`)
    // before the contribution it answers, from where it read it afresh;
    // from the unit's start, the state is stale)
    for k in &replaced_moved {
        match k {
            ReadKind::Next { f, after: Some(n) } => {
                let answer = read::on_one_layout(eng, || {
                    read::pos_of(eng, *n).and_then(|at| read::next_contribution(eng, *f, Some(at), node.id).stop)
                });
                if p.woken_at != Some(*n) && (answer.is_none() || p.woken_at != answer) {
                    causes.push(cause_of(k));
                }
            }
            ReadKind::Fold { from: Some(n), .. }
            | ReadKind::Field {
                at: Anchor::Before(n) | Anchor::AfterOwn(n),
                ..
            } => {
                if p.woken_at != Some(*n) {
                    causes.push(cause_of(k));
                }
            }
            ReadKind::Fold { from: None, .. } | ReadKind::Next { after: None, .. } => {
                stale = true;
                causes.push(cause_of(k));
            }
            _ => {}
        }
    }
    node.state_stale.store(stale, Ordering::Release);
    if kept_moved {
        node.kept_moved.store(true, Ordering::SeqCst);
    }
    // (a read at a node gone: for a run that parks a state, the change
    // lies where that node stood, so the next run, resuming from it, goes
    // back before it; the read, which nothing asks again, is not kept by
    // a run after. For any other, the structure moved)
    if p.state.is_some() {
        for (f, n) in anchor_gone {
            causes.push(Cause::Changed {
                field: f,
                site: Some(n),
            });
        }
    } else if causes.is_empty() && !anchor_gone.is_empty() {
        causes.push(Cause::Structure);
    }
    // (a read of a field whose definition reaching here is a settling
    // operation's, by a node of another: held to the quiet point as a
    // walk's wake of it is, `sched::hold_wake`; the rest re-ask the run
    // now)
    for cause in causes {
        let by = match &cause {
            Cause::Changed { field, .. } => read::reaching_at(eng, *field, node.id, false).and_then(|r| r.by),
            _ => None,
        };
        // (`PHITEX_INTERMED_LOG`: the wake below has no node; the log
        // names the one whose commit moved the read, the definer reaching
        // it, else the last to move its field or the line's structure)
        let _hint = crate::obs::im_on().then(|| {
            let key = match &cause {
                Cause::Changed { field, .. } | Cause::Range { field, .. } | Cause::Environment { field } => {
                    field.0.raw()
                }
                _ => crate::obs::IM_STRUCTURE,
            };
            let h = by.map_or_else(|| crate::obs::im_changer(key), |b| b.raw() + 1);
            ImHint(crate::obs::im_hint(if h == node.id.raw() + 1 { 0 } else { h }))
        });
        // (its definer's walk came before this run filed the read: it
        // moved the read all the same)
        crate::sched::note_move(eng, by, node, &cause);
        let at_once = |by: NodeId| match &cause {
            Cause::Changed { field, .. } => eng
                .placed_node(by)
                .is_some_and(|b| eng.op(b.op()).settles_now(*field, eng.values())),
            _ => false,
        };
        if let Some(by) = by
            && !at_once(by)
            && crate::sched::settles_edge(eng, by, node)
        {
            let cause = match cause {
                Cause::Changed { field, .. } => Cause::Changed { field, site: Some(by) },
                c => c,
            };
            crate::sched::hold_wake(
                eng,
                ww,
                node.id,
                Wake {
                    by: Some(by),
                    cause,
                    at_ns: eng.now_ns(),
                },
            );
            continue;
        }
        mark_dirty(
            eng,
            ww,
            node,
            Wake {
                by: None,
                cause,
                at_ns: eng.now_ns(),
            },
        );
    }
    st.reask_ns = ns(t0).saturating_sub(st.commit_ns);
    st
}

/// Files `node`'s definitions (`filed`, at their depths) at `pos` in its
/// segment, under that segment's lock: a definition there already of the
/// same value and depth confirmed in place (a prediction's), another
/// replaced, a new one inserted. The fields whose definition there moved
/// go to `changed`, each first of its segment to `ix`; the relations to
/// `rels`; the predictions replaced to `replaced`. The commit's filing and
/// a load's.
fn file_defs(
    inner: &mut Inner,
    by: NodeId,
    pos: Pos,
    filed: &[Filed],
    at_top: bool,
    st: &mut CommitStats,
    replaced: &mut Vec<(NodeId, Field, ValueId, u16)>,
    changed: &mut Vec<Field>,
    widened: &mut Vec<(Field, u16)>,
    rels: &mut Vec<(Field, Rel)>,
    ix: &mut IndexOps,
) {
    for d in filed {
        let depth = d.depth;
        let m = inner.defs.entry(d.f).or_default();
        let first = m.is_empty();
        match m.get_mut(&pos) {
            Some(e)
                if e.value == d.value
                    && (e.depth == depth || (e.provisional && at_top && e.depth == 0 && depth == GLOBAL)) =>
            {
                if e.provisional {
                    st.predictions_confirmed += 1;
                }
                e.depth = depth;
                e.provisional = false;
                e.rel = d.rel;
                e.by = by;
                e.multi = d.multi;
            }
            Some(e) => {
                // (judged when the evaluation ends, against what the
                // node then defines here: a run on stale inputs run
                // again is a rerun, its prediction right if its last
                // run agrees, `Engine::judge_predictions`)
                if e.provisional {
                    replaced.push((by, d.f, e.value, e.depth));
                }
                if outer(e.depth) < outer(depth) {
                    widened.push((d.f, e.depth));
                }
                *e = Def {
                    depth,
                    value: d.value,
                    by,
                    rel: d.rel,
                    provisional: false,
                    multi: d.multi,
                };
                changed.push(d.f);
            }
            None => {
                m.insert(
                    pos,
                    Def {
                        depth,
                        value: d.value,
                        by,
                        rel: d.rel,
                        provisional: false,
                        multi: d.multi,
                    },
                );
                changed.push(d.f);
                if first {
                    ix.defs_add.push(d.f);
                }
            }
        }
        if let Some(c) = d.rel {
            rels.push((d.f, c));
        }
    }
}

/// Files a node's contributions at `pos` in its segment, under that
/// segment's lock: the fields whose contribution there moved go to
/// `changed`, each first of its segment to `ix` (the caller drops their
/// sums). The commit's filing and a load's.
fn file_contribs(
    inner: &mut Inner,
    pos: Pos,
    contribs: &[(Field, ValueId)],
    changed: &mut Vec<Field>,
    ix: &mut IndexOps,
) {
    for &(f, x) in contribs {
        let m = inner.contribs.entry(f).or_default();
        let first = m.is_empty();
        match m.insert(pos, x) {
            Some(old) if old == x => {}
            _ => {
                changed.push(f);
                if first {
                    ix.contribs_add.push(f);
                }
            }
        }
    }
}

/// Files the reads at a position (`here`, [`ReadPlan::here`]) whose
/// anchor stands in `seg` (under its lock, `inner`): the reader's own
/// node, or another there now; those whose anchor stands elsewhere go to
/// `other`, to be filed in the anchor's segment after the lock
/// ([`file_elsewhere`]). The commit's filing and a load's.
fn file_here_reads(
    eng: &Engine,
    seg: &Segment,
    inner: &mut Inner,
    node: NodeId,
    here: &mut Vec<(Field, Reader, bool)>,
    other: &mut Vec<(Field, Reader, Anchor, bool)>,
    ix: &mut IndexOps,
) {
    for (f, r, witness) in here.drain(..) {
        let a = eng.node(r.anchor());
        if walk_trace(eng, f) {
            elog!(
                "walk-trace: commit of node {} serial {} files a read anchored at {} (pos {} seg {}) in seg {} lo {} hi {}: {}",
                node.raw(),
                r.serial,
                r.anchor().raw(),
                a.pos_hint().0,
                a.seg_hint().0,
                seg.id.0,
                seg.lo.0,
                inner.hi.0,
                if r.anchor() == node || (a.seg_hint() == seg.id && inner.nodes.get(&a.pos_hint()) == Some(&r.anchor()))
                {
                    "here"
                } else {
                    "elsewhere"
                }
            );
        }
        if r.anchor() == node || (a.seg_hint() == seg.id && inner.nodes.get(&a.pos_hint()) == Some(&r.anchor())) {
            if file_reader(eng, inner, f, r, witness) {
                ix.readers_add.push(f);
            }
        } else {
            let at = Anchor::Before(r.anchor());
            other.push((f, r, at, witness));
        }
    }
}

/// The filing after the segment's lock of what [`plan_reads`] planned:
/// the reads anchored at nodes of other segments (in the anchor's, a
/// batch of one anchor's under one hold of its lock) or at a unit's end,
/// the range readers, the holes the run met, the loop-back and
/// environment readers, and the fields a read-back node defined anew
/// (`changed`) marked to be published. A read at a node gone by now
/// that found a value there goes to `anchor_gone`. The commit's filing
/// and a load's ([`file_record_reads`]); a reader whose answer moved
/// meanwhile is asked again (`w`'s deque, or pending with none).
fn file_elsewhere(
    eng: &Engine,
    w: Option<&Worker>,
    node: &Arc<Node>,
    serial: u32,
    plan: ReadPlan,
    changed: &[Field],
    anchor_gone: &mut Vec<(Field, NodeId)>,
    st: &mut CommitStats,
) {
    let ReadPlan {
        other: other_reads,
        ranges: range_reads,
        waits,
        finals: final_reads,
        envs: env_reads,
        ..
    } = plan;
    // (the reads at one anchor, in a row, filed under one hold of its
    // segment's lock, at most `ANCHOR_BATCH` a hold: a picture's run reads
    // everything before its parent, 144 000 reads at one node, a lock
    // taken each)
    let mut other_reads = other_reads.into_iter().peekable();
    let mut firsts: Vec<Field> = Vec::new();
    while let Some((f, r, at, witness)) = other_reads.next() {
        // (a read at a unit's end: filed with the field, not at the node
        // that was last when it committed. A node placed after that one,
        // or a split of the last segment under way while the last node
        // was looked up (the lookup's order of segments taken before the
        // split's new one is in it), left the reader before a definition
        // reaching the end, whose walk never came back to it: finishers
        // at -j8 kept a page their loop had moved on from, marginpars28
        // wrong in 10 of 120 builds. The walks that pass the unit's end
        // re-ask it, `reask_ends`)
        if let Anchor::End(u) = at {
            eng.ranges.add_end(f, u, r, |x| live(eng, x.node(), x.serial));
            continue;
        }
        let anchor = r.anchor();
        let a = eng.node(anchor);
        if let Some((seg, mut inner)) = own_write(eng, a) {
            firsts.clear();
            if file_reader(eng, &mut inner, f, r, witness) {
                firsts.push(f);
            }
            let mut n = 1;
            while n < ANCHOR_BATCH
                && let Some((g, r2, _, w2)) =
                    other_reads.next_if(|(_, x, at, _)| x.anchor() == anchor && !matches!(at, Anchor::End(_)))
            {
                if file_reader(eng, &mut inner, g, r2, w2) {
                    firsts.push(g);
                }
                n += 1;
            }
            drop(inner);
            for &g in &firsts {
                eng.readers.add(g, seg.lo, seg.id);
            }
        } else {
            if r.seen().is_some() {
                anchor_gone.push((f, anchor));
            }
            while let Some((g, r2, _, _)) =
                other_reads.next_if(|(_, x, at, _)| x.anchor() == anchor && !matches!(at, Anchor::End(_)))
            {
                if r2.seen().is_some() {
                    anchor_gone.push((g, anchor));
                }
            }
        }
    }
    file_ranges(eng, w, range_reads, node.id, st);
    file_waits(eng, w, node, serial, waits, st);
    if eng.op(node.op()).read_back() && !changed.is_empty() {
        eng.has_finals.store(true, Ordering::Release);
        for &f in changed {
            eng.ranges.mark_read_back(f);
        }
    }
    for (f, r) in final_reads {
        if !eng.has_finals.load(Ordering::Acquire) {
            eng.has_finals.store(true, Ordering::Release);
        }
        eng.ranges.add_final(f, r, |x| live(eng, x.node(), x.serial));
    }
    for (f, r) in env_reads {
        eng.ranges.add_envs(f, vec![r], |x| live(eng, x.node, x.serial));
    }
}

/// A load's filing of a node's record (`Engine::import`, the products
/// half): its brackets, its definitions at their depths and its
/// contributions filed at its label in its segment (`inner`, under its
/// lock), with the field indexes, as its commit filed them
/// ([`file_defs`], [`file_contribs`]). `defs` are the record's, a
/// relation's value as the line holds it now (put right in place since
/// the commit, `settle_rel`). The fields whose definitions it filed: a
/// read-back node's are published at the next quiet point
/// ([`file_record_reads`]).
pub(crate) fn file_record_products(
    eng: &Engine,
    seg: &Segment,
    inner: &mut Inner,
    node: &Node,
    defs: &[DefRec],
    contribs: &[(Field, ValueId)],
    effect: Effect,
) -> Vec<Field> {
    let pos = node.pos_hint();
    let brackets = effect.brackets();
    file_brackets(eng, inner, node, pos, brackets);
    if eng.op(node.op()).settles_at_quiet() {
        for d in defs {
            eng.mark_settled(d.f);
        }
    }
    let filed = filed_defs(&eng.values, defs, &brackets);
    let mut st = CommitStats::default();
    let (mut replaced, mut changed, mut rels, mut changed_contribs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut ix = IndexOps::default();
    file_defs(
        inner,
        node.id,
        pos,
        &filed,
        false,
        &mut st,
        &mut replaced,
        &mut changed,
        &mut Vec::new(),
        &mut rels,
        &mut ix,
    );
    file_contribs(inner, pos, contribs, &mut changed_contribs, &mut ix);
    changed_contribs.sort_unstable();
    changed_contribs.dedup();
    for &f in &changed_contribs {
        inner.resum(eng, f);
        eng.bump(f);
    }
    changed.sort_unstable();
    changed.dedup();
    for &f in &changed {
        eng.bump(f);
    }
    ix.apply(eng, seg, inner);
    changed
}

/// A load's filing of a node's record (`Engine::import`, the reads
/// half, once every record's products are filed): every read filed as
/// its commit files a run's that did not go on from another
/// ([`plan_reads`], [`file_here_reads`], [`file_elsewhere`], the sibling
/// reads with the nodes they passed), at the record's serial. `changed`:
/// the fields its products half filed. False where a read was found not
/// holding as filed (a `next` whose search answers otherwise, a read at
/// a node gone): a line that was not quiet and consistent when saved.
pub(crate) fn file_record_reads(eng: &Engine, node: &Arc<Node>, rec: &RunRecord, changed: &[Field]) -> bool {
    let reads: Vec<crate::node::ReadRec> = rec.reads.iter().collect();
    let serial = rec.serial;
    let mut plan = plan_reads(eng, node, &reads, serial, true, rec.state.is_some());
    let refuted = plan.refuted.take();
    if let Some((seg, mut inner)) = own_write(eng, node) {
        let mut ix = IndexOps::default();
        file_here_reads(eng, seg, &mut inner, node.id, &mut plan.here, &mut plan.other, &mut ix);
        ix.apply(eng, seg, &inner);
    }
    let mut gone = Vec::new();
    let mut st = CommitStats::default();
    file_elsewhere(eng, None, node, serial, plan, changed, &mut gone, &mut st);
    file_pullers(eng, node, serial, &reads);
    eng.note_stats(None, &st);
    refuted.is_none() && gone.is_empty()
}

/// A record's reads as their filing takes them ([`plan_reads`]): those at
/// a position (field, reader, whether a witness), those at another node
/// or a unit's end, the loop-back, range and environment readers, the
/// holes the run met, where each `next` filed ended, and the first read
/// the plan found refuted (a `next` whose search answers otherwise now).
pub(crate) struct ReadPlan {
    pub(crate) here: Vec<(Field, Reader, bool)>,
    pub(crate) other: Vec<(Field, Reader, Anchor, bool)>,
    pub(crate) finals: Vec<(Field, Reader)>,
    pub(crate) ranges: Vec<(Field, RangeReader)>,
    pub(crate) envs: Vec<(Field, crate::engine::EnvReader)>,
    pub(crate) waits: Vec<NodeId>,
    /// (where each `next` filed here ended: the node, and whether it is
    /// the contribution answered; its check after the re-asks is made as
    /// filed, `read::as_filed`)
    pub(crate) next_ends: FxHashMap<(Field, Option<NodeId>), (Option<NodeId>, bool)>,
    pub(crate) refuted: Option<usize>,
}

/// Which of `reads` a filing of `node`'s record at `serial` files, and
/// where (all where `file_all`, else those not kept filed from the run
/// before, [`ReadRec::filed`]): the commit's and a load's alike. A `next`'s search is made here, on the
/// line as it stands, and filed as found.
pub(crate) fn plan_reads(
    eng: &Engine,
    node: &Node,
    reads: &[crate::node::ReadRec],
    serial: u32,
    file_all: bool,
    parks: bool,
) -> ReadPlan {
    let mut here_reads: Vec<(Field, Reader, bool)> = Vec::with_capacity(reads.len());
    let mut other_reads: Vec<(Field, Reader, Anchor, bool)> = Vec::with_capacity(reads.len());
    let mut final_reads: Vec<(Field, Reader)> = Vec::new();
    let mut range_reads: Vec<(Field, RangeReader)> = Vec::new();
    let mut range_seen: Vec<Vec<(PathId, Option<ValueId>)>> = Vec::new();
    let mut range_at: FxHashMap<RangeOf, usize> = FxHashMap::default();
    let mut env_reads: Vec<(Field, crate::engine::EnvReader)> = Vec::new();
    let mut waits: Vec<NodeId> = Vec::new();
    let mut refuted: Option<usize> = None;
    let mut next_answers: FxHashMap<usize, Option<ValueId>> = FxHashMap::default();
    let mut next_ends: FxHashMap<(Field, Option<NodeId>), (Option<NodeId>, bool)> = FxHashMap::default();
    // (the readers filed, each once: a run asks one thing many times, a
    // `TikZ` picture whether microtype's font list holds a font at each
    // node's text, 20 592 reads of the list by 76 paths; filed each, every
    // change of the list walked them all, 0.4 s of Grail's paragraph
    // delete in its walks. Two records of one node, serial, place, path
    // and answer are one reader: a walk asks them alike)
    // (room for all it files: grown read by read, the set was a third of
    // this function's time)
    let mut filed_once: FxHashSet<FiledKey> = FxHashSet::default();
    filed_once.reserve(if file_all {
        reads.len()
    } else {
        reads.iter().filter(|r| !r.filed()).count()
    });
    for (ri, r) in reads.iter().enumerate() {
        if r.filed() && !file_all {
            continue;
        }
        // (only a run that parks: a next run going on from it keeps its
        // reads; any other's stand for its commit, and a walk asks no more
        // of them than their serial)
        let (kind, path) = r.kind_path();
        let serial = if parks && stays_filed(kind, r) {
            serial | FILED
        } else {
            serial
        };
        match kind {
            ReadKind::Field { f, at } => {
                let (anchor, inclusive) = match *at {
                    Anchor::Me => (node.id, false),
                    Anchor::Before(n) => (n, false),
                    Anchor::AfterOwn(n) => (n, true),
                    Anchor::End(_) | Anchor::Final => (node.id, true),
                };
                let rec = Reader::new(node.id, serial, anchor, inclusive, path, r.seen());
                if !filed_once.insert((*f, serial, anchor, inclusive, path, r.seen())) {
                    continue;
                }
                // (a derived read's witness, kept from an earlier run (one
                // that stood, a state resumed from): filed on the field its
                // name gives now as well, before the lock, so a change of
                // that field asks it again)
                if matches!(at, Anchor::Me | Anchor::Before(_) | Anchor::AfterOwn(_))
                    && read::finds_fields(eng, path)
                    && read::derived_spec(eng, path).is_none_or(|s| read::derived_base(eng.values(), s) != Some(*f))
                {
                    for g in read::found_fields(eng, node.id, *f, path, anchor, inclusive) {
                        here_reads.push((g, rec, true));
                    }
                }
                match at {
                    // (a loop-back read: filed under the field, re-asked when
                    // the last definition of it lands, changes or goes)
                    Anchor::Final => final_reads.push((*f, rec)),
                    Anchor::End(_) => other_reads.push((*f, rec, *at, false)),
                    Anchor::Me | Anchor::Before(_) | Anchor::AfterOwn(_) => here_reads.push((*f, rec, false)),
                }
            }
            ReadKind::Env { f } => env_reads.push((
                *f,
                crate::engine::EnvReader {
                    node: node.id,
                    serial,
                    path,
                    seen: r.seen(),
                },
            )),
            ReadKind::Fold { f, from, to, incl } => {
                let i = *range_at.entry((*f, *from, *to, false, *incl)).or_insert_with(|| {
                    range_reads.push((
                        *f,
                        RangeReader {
                            node: node.id,
                            serial,
                            from: *from,
                            to: *to,
                            next: false,
                            incl: *incl,
                            hole: false,
                            seen: Arc::from([]),
                        },
                    ));
                    range_seen.push(Vec::new());
                    range_reads.len() - 1
                });
                range_seen[i].push((path, r.seen()));
            }
            ReadKind::Next { f, after } => {
                let i = *range_at.entry((*f, *after, None, true, false)).or_insert_with(|| {
                    // (the bound's label and the search from it on one
                    // layout, `read::on_one_layout`)
                    let n = read::on_one_layout(eng, || {
                        // (the bound's label taken under its segment's
                        // lock, the segment met; a bound gone: its last)
                        let from = match after {
                            Some(n) => Some(read::pos_of(eng, *n).unwrap_or_else(|| eng.node(*n).pos_hint())),
                            None => Some(read::unit_start(eng, node)),
                        };
                        next_contribution(eng, *f, from, node.id)
                    });
                    next_answers.insert(range_reads.len(), read::next_value(eng, &n));
                    next_ends.insert((*f, *after), (n.stop, n.item.is_some()));
                    range_reads.push((
                        *f,
                        RangeReader {
                            node: node.id,
                            serial,
                            from: *after,
                            to: n.stop,
                            next: true,
                            incl: false,
                            hole: n.item.is_none() && n.stop.is_some(),
                            seen: Arc::from([]),
                        },
                    ));
                    range_seen.push(Vec::new());
                    range_reads.len() - 1
                });
                range_seen[i].push((path, r.seen()));
                // (the range is filed as this search found it, its stop or
                // the contribution it answers: a run that saw another
                // answer is refuted here, not later by a search of its
                // own, which may find what this one did not (a node that
                // had contributed, re-asked meanwhile: its contribution
                // passed over, `Node::is_open`) and let the run stand on a
                // range filed past what it read; amsldoc -j16 ended with 0
                // pages, the loop's rest on "none after 72" with node 75's
                // contribution filed, 10 builds in 600 on one loaded node)
                if refuted.is_none() && read::apply_path(eng, next_answers.get(&i).copied().flatten(), path) != r.seen()
                {
                    refuted = Some(ri);
                }
            }
            ReadKind::Placed { .. } | ReadKind::Following { .. } => {}
            ReadKind::Hole => {
                if let Some(h) = r.seen().and_then(|x| eng.values().as_int(x)) {
                    waits.push(NodeId::from_raw(u64::from_ne_bytes(h.to_ne_bytes())));
                }
            }
        }
    }
    for ((_, r), seen) in range_reads.iter_mut().zip(range_seen) {
        r.seen = Arc::from(seen);
    }
    ReadPlan {
        here: here_reads,
        other: other_reads,
        finals: final_reads,
        ranges: range_reads,
        envs: env_reads,
        waits,
        next_ends,
        refuted,
    }
}

/// (`PHITEX_INTERMED_LOG`) Restores the wake hint set before it.
struct ImHint(u64);

impl Drop for ImHint {
    fn drop(&mut self) {
        crate::obs::im_hint(self.0);
    }
}

/// The commit of a run that did not run: every read of its last run still
/// gave what it gave (`Ctx::last_run_stands`), so its last record stands,
/// its definitions, contributions, output, placements and reads alike.
/// Those reads' readers are filed at the record's serial and stood
/// through the check, each with the answer it saw, so nothing is filed
/// again and the serial stays: a change after the check re-asks the node
/// as it would any reader of the record. What a commit does besides the
/// filing: a derived read filed on the field its name gives now
/// (`file_witness`); the `next` readers stopped at the node while it was
/// open, asked again; the parent waiting for it and the runs parked on it,
/// let go; the front of a removal, ended. A full commit refiled every read,
/// a second's picture's 144 000 (300 ms of defs, readers and re-asks
/// each time it stood, Grail's deleted paragraph 224 such commits, 1.2 s
/// of its 5.8 s). None, to commit in full: a re-ask came while it was
/// checked (`Node::asked`), a bracket moved meanwhile, a `next` read in
/// the record (filed where its search stops now), a record that parks a
/// state (`Ctx::park`: its reads are filed for the runs that go on from
/// that state, kept or stood by the serial the commit moves (`FILED`),
/// and the state's staleness is the commit's to say; kept as they were,
/// cursolatex's pages' writers ran at -j1 before every page had finished
/// and the build made no PDF), or it moved or went.
pub(crate) fn commit_stood(
    eng: &Engine,
    w: &Worker,
    node: &Arc<Node>,
    r: &Arc<RunRecord>,
    scope_gen: u64,
    struct_gen: u64,
) -> Option<CommitStats> {
    let t0 = Instant::now();
    let ww = Some(w);
    #[cfg(test)]
    if let Some(h) = eng.move_hook.get() {
        h("stood", node.id, node.id);
    }
    // (a `next` read is filed at the node its search stops at now, which
    // the record does not hold: a commit files it again, `file_ranges`)
    if node.moved.load(Ordering::Acquire)
        || !node.record().is_some_and(|x| Arc::ptr_eq(&x, r))
        || r.state.is_some()
        || r.reads
            .iter()
            .any(|x| matches!(x.kind(), ReadKind::Next { .. } | ReadKind::Hole))
        // (its sibling reads, kept, checked by a full commit where the
        // structure moved since the run began, `Engine::struct_gen`)
        || (eng.struct_gen.load(Ordering::SeqCst) != struct_gen
            && r.reads.iter().any(|x| matches!(x.kind(), ReadKind::Following { .. })))
    {
        return None;
    }
    {
        let (_, inner) = own_write(eng, node)?;
        // (set before `asked` is read, as a commit sets it: a re-ask from
        // here on marks the node to run again, `sched::mark_stale_now`)
        node.commits.fetch_add(1, Ordering::AcqRel);
        node.committing.store(true, Ordering::SeqCst);
        if node.asked.load(Ordering::SeqCst)
            || (read::scoped(eng) && eng.scope_gen.load(Ordering::Acquire) != scope_gen)
        {
            return None;
        }
        drop(inner);
    }
    // (a derived read's witness: filed on the field its name gives now,
    // as a commit files it, so a change of that field asks the node again
    // (there already where the name did not move, `file_witness`); then
    // the read checked again, for a change of that field whose walk
    // passed before the witness was there)
    let mut memo = read::FoldMemo::new();
    for rd in r.reads.iter() {
        if let ReadKind::Field { f, at } = *rd.kind()
            && let Some((anchor, inclusive)) = match at {
                Anchor::Me => Some((node.id, false)),
                Anchor::Before(n) => Some((n, false)),
                Anchor::AfterOwn(n) => Some((n, true)),
                Anchor::End(_) | Anchor::Final => None,
            }
            && read::finds_fields(eng, rd.path())
            && read::derived_spec(eng, rd.path()).is_none_or(|s| read::derived_base(eng.values(), s) != Some(f))
        {
            let gs = read::found_fields(eng, node.id, f, rd.path(), anchor, inclusive);
            if gs.is_empty() {
                continue;
            }
            file_witnesses(
                eng,
                gs,
                &Reader::new(node.id, r.serial, anchor, inclusive, rd.path(), rd.seen()),
            );
            if !read::holds(eng, node, &rd, &mut memo) {
                return None;
            }
        }
    }
    let stops = {
        let (_, mut inner) = own_write(eng, node)?;
        take_stops(&mut inner, node.id)
    };
    let mut st = CommitStats::default();
    // (it stands, its record the last: a placer's look before this sees
    // the sequence moved, or this commit's read of its record below
    // comes after the placer's, `waited_holds`)
    seq_begin(node);
    crate::sched::clear_front(eng, node);
    reask_stops(eng, ww, stops, node.id, &mut st);
    // (the fields a commit before it left unwalked: this run stands on
    // what that one filed, and they are walked now)
    flush_unwalked(eng, ww, node, &mut st);
    // (its claim is the record's again, whatever a run stopped since then
    // took or gave back: a run claims before it commits, `Ctx::claim`.
    // amsldoc's `\hypersetup`, run on a predicted definition, took the
    // text up to the next blank line, `\begin{document}` in it, and was
    // stopped; its record before that stood, of no claim, and the text was
    // never run: no PDF, 1 clean build in 25 at -j8)
    if r.claim > 0 || r.claim_all || node.claim_end.load(Ordering::Acquire) != 0 {
        node.claim_all.store(r.claim_all, Ordering::Release);
        apply_claim(eng, ww, node, r.claim);
    }
    if let Some(parent) = node.parent {
        wake_waiting(eng, ww, eng.node(parent), node.id, &mut st);
        settle_owed(eng, ww, eng.node(parent), node.id, &mut st);
    }
    crate::sched::release_waiting(eng, ww, node.id);
    *w.log.lock().wasted_by_op.entry(node.op()).or_default() += 1;
    st.commit_ns = ns(t0);
    Some(st)
}

/// What a stale run's commit filed and did not walk (`Node::unwalked`),
/// walked now: at its node's next commit of any kind (one that stood, a
/// resumption, one kept at a hole, through `commit` or `commit_stood`), at
/// its removal, or at the quiet point if its node did not commit again.
/// A reader that ran between the two commits recorded the filed value, so
/// the walk wakes it if the value has moved since. A node gone was walked
/// by its removal, which flushed this list first.
pub(crate) fn flush_unwalked(eng: &Engine, w: Option<&Worker>, node: &Node, st: &mut CommitStats) {
    // (noted as they are taken: a relocation lifting the node before the
    // walks go walks them from its old label, `Walking`)
    let walking = Walking::new(node);
    let fs = {
        let mut u = node.unwalked.lock();
        node.transient.store(false, Ordering::Release);
        walking.add(u.iter().copied());
        std::mem::take(&mut *u)
    };
    if fs.is_empty() {
        return;
    }
    if node.state() == State::Gone {
        return;
    }
    let (pos, seg) = (node.pos_hint(), node.seg_hint());
    for f in fs {
        reask(eng, w, f, pos, seg, node.id, st);
    }
}

/// A filed reader's serial: it stands from its node's `filed_floor` to
/// the node's serial ([`crate::segment::live`]), not at its own alone.
pub(crate) const FILED: u32 = 1 << 31;

/// A commit of `node` in an edit that withdraws a definition its last run
/// made (the first use of a font edited away): the readers after it fall
/// back to a definition before it, or to none, and the first node after it
/// that the commit asks again may define it anew (the next paragraph that
/// uses the font loads it), as after a removal (`sched::mark_front`). The
/// readers its walks wake wait for `node`, still at work, while the walks
/// go on (`sched::hold_for`), then for that first node, the front, which
/// the commit marks once its walks are done. Woken with it, they ran on
/// the definition withdrawn and none in its place, and again once the
/// front had committed
/// (`a_font_list_append_does_not_run_again_when_a_first_use_is_edited_away`,
/// about 1 edit in 4 at -j8). Whether `node` was made such a mover.
fn withdraws(eng: &Engine, node: &Node) -> bool {
    if !eng.holds_on.load(Ordering::Acquire) {
        return false;
    }
    let op = eng.op(node.op());
    if op.chains() || op.works_at_frontier() || op.final_only() {
        return false;
    }
    if !node.front.swap(true, Ordering::AcqRel) && eng.movers.lock().insert(node.id) {
        eng.movers_n.fetch_add(1, Ordering::Release);
    }
    true
}

/// Whether a read's reader stays filed across the commits of runs going
/// on from it ([`crate::node::ReadRec::filed`]): not a search that met a
/// hole or the end, which the next run makes again, nor the reads that
/// are not filed as readers.
fn stays_filed(kind: &ReadKind, r: &crate::node::ReadRec) -> bool {
    match kind {
        ReadKind::Field { .. } | ReadKind::Env { .. } | ReadKind::Fold { .. } => true,
        ReadKind::Next { .. } => r.seen().is_some(),
        ReadKind::Placed { .. } | ReadKind::Following { .. } | ReadKind::Hole => false,
    }
}

/// The first node of `n`'s unit.
fn first_of_unit(eng: &Engine, n: &Node) -> Option<NodeId> {
    let mut cur = eng.seg_for_pos(read::unit_start(eng, n)).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit != n.unit && seg.lo > read::unit_start(eng, n) {
            return None;
        }
        if seg.unit == n.unit
            && let Some((_, &x)) = seg.inner.read().nodes.iter().next()
        {
            return Some(x);
        }
        cur = eng.order.next(sid, seg.lo);
    }
    None
}

/// What the lock decided of a walk from a changed definition.
enum Here {
    /// It stopped in the segment.
    Done,
    /// The segment has no definition of the field after `by`'s: on in later
    /// segments.
    On(NodeId),
    /// The next relation's input is in an earlier segment: the walk goes on
    /// from `by`'s definition after the lock.
    From(NodeId),
    /// It stopped at a node that has not committed (`first_hole`).
    Stopped(NodeId, Pos, NodeId),
}

/// The walk forward (`reask_from`) within the committing node's segment,
/// under its write lock: readers whose answer changed go to `wake` (as
/// (reader, definer, field)), those whose answer is in an earlier segment
/// to `later`, and a relation met is recomputed in place.
#[allow(clippy::too_many_arguments)]
fn walk_here(
    eng: &Engine,
    inner: &mut Inner,
    f: Field,
    from: Pos,
    by: NodeId,
    wake: &mut Vec<(NodeId, NodeId, Field)>,
    later: &mut Vec<(Field, Reader, NodeId)>,
    st: &mut CommitStats,
) -> Here {
    // (under scopes the next definition may not hide this one, and an
    // answer may lie past a close: walked after the lock)
    if read::scoped(eng) {
        return Here::From(by);
    }
    let op = eng.node(by).op();
    let (mut from, mut by) = (from, by);
    loop {
        let mut next = Segment::next_def(inner, f, from).map(|(p, d)| (p, *d));
        let hole = first_hole(eng, inner, op, from, next.map(|x| x.0));
        if hole.is_some() {
            next = None;
        }
        let stop = hole.map(|h| h.0).or(next.map(|x| x.0));
        // (the readers at the nodes from `from` to the stop, found in their
        // records, `guard::readers_at`; none where the segment reads no `f`)
        if let Some(&bits) = inner.guarded.get(&f) {
            let inner = &*inner;
            let hi = stop.map_or(Unbounded, Included);
            for (&ap, &x) in inner.nodes.range((Included(from), hi)) {
                // (a node none of whose bit's nodes reads `f`: its record
                // not asked)
                if bits & crate::segment::guard_bit(x) == 0 {
                    continue;
                }
                crate::guard::readers_at(eng, x, Some(f), &mut |_, r| {
                    st.walked += 1;
                    let inside = (ap > from || (ap == from && r.inclusive()))
                        && stop.is_none_or(|s| ap < s || (ap == s && !r.inclusive()));
                    if !inside || !live(eng, r.node(), r.serial) {
                        return;
                    }
                    let here = Segment::reaching(inner, f, ap, r.inclusive());
                    // (one read through the client's projection: asked again
                    // after the lock, `read::client_path`)
                    match here {
                        Some((_, d)) if !read::client_path(eng, r.path()) => {
                            let now = through(eng, Reaching::of(&d.plain(&eng.values)), r.path());
                            if now != r.seen() {
                                note_refute(eng, f, r.node(), Some(by), r.seen(), now);
                                wake.push((r.node(), by, f));
                            }
                        }
                        _ => later.push((f, r, by)),
                    }
                });
            }
        }
        if let Some((at, h)) = hole {
            return Here::Stopped(h, at, by);
        }
        let Some((p, d)) = next else {
            return Here::On(by);
        };
        let Some(c) = d.rel else {
            // (an alias of the field itself: the relations after it add to
            // the value it names, which may be the one that moved; walked
            // after the lock, `reask_from`)
            if read::alias_of_self(&eng.values, f, d.value) {
                return Here::From(d.by);
            }
            return Here::Done;
        };
        let Some((_, i)) = Segment::reaching(inner, f, p, false) else {
            return Here::From(by);
        };
        let nv = match c {
            // (an alias's input is followed after the lock, `read::rel_value`)
            Rel::Add(_) if read::alias_of_self(&eng.values, f, i.value) => return Here::From(by),
            // (an append's input, `read::through_aliases`, is not followed
            // under the lock: the relation's own settle puts it right,
            // `settle_rel`)
            _ => read::rel_plain(eng, c, Some(i.value)),
        };
        if ftrace(eng, f) {
            elog!(
                "ftrace: walk-here {} by {} rel {} pos {} input-by {} old {} new {} t {}",
                eng.values().as_str(f.0).unwrap_or_default(),
                by.raw(),
                d.by.raw(),
                p.0,
                i.by.raw(),
                eng.values().render(d.value),
                eng.values().render(nv),
                eng.now_ns()
            );
        }
        if nv == d.value {
            return Here::Done;
        }
        if let Some(e) = inner.defs.get_mut(&f).and_then(|m| m.get_mut(&p)) {
            e.value = nv;
        }
        eng.node(d.by).restated.fetch_add(1, Ordering::AcqRel);
        eng.bump(f);
        st.relative_resolved += 1;
        by = d.by;
        from = p;
    }
}

/// A new node's provisional relations put right from their true input
/// (the one earlier segment `file_predicted` could not look at), and their
/// readers re-asked.
pub(crate) fn settle_predictions(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, st: &mut CommitStats) {
    // (the runs whose reads of their siblings passed where it went)
    check_inserted(eng, w, n);
    if n.has_brackets.load(Ordering::Acquire) {
        let (b, _) = unpack_effect(n.effect.load(Ordering::Acquire));
        reask_after_effect(eng, w, n, n.pos_hint(), Brackets::default(), b, st);
    }
    // (the fields its predictions were filed for, walked whether its run
    // has committed since or not: one that confirmed them walked nothing,
    // `Node::owed`)
    let owed = std::mem::take(&mut *n.owed.lock());
    for (f, rel) in owed {
        if let Some(c) = rel {
            settle_rel(eng, f, n.id, c);
        }
        reask(eng, w, f, n.pos_hint(), n.seg_hint(), n.id, st);
    }
}

/// Recomputes `by`'s relation `f := input + c` until a read of the input
/// after the write still gives the value written: a walk that read an
/// older input and wrote after one that read a newer is put right by its
/// own read after. Whether the filed value changed.
pub(crate) fn settle_rel(eng: &Engine, f: Field, by: NodeId, c: Rel) -> bool {
    let n = eng.node(by);
    let mut changed = false;
    loop {
        let nv = rel_value_at(eng, f, by, c);
        let Some((_, mut inner)) = own_write(eng, n) else {
            return changed;
        };
        let p = n.pos_hint();
        match inner.defs.get_mut(&f).and_then(|m| m.get_mut(&p)) {
            Some(e) if e.by == by && e.rel == Some(c) => {
                if ftrace(eng, f) {
                    elog!(
                        "ftrace: settle {} by {} pos {} old {} new {} t {}",
                        eng.values().as_str(f.0).unwrap_or_default(),
                        by.raw(),
                        p.0,
                        eng.values().render(e.value),
                        eng.values().render(nv),
                        eng.now_ns()
                    );
                }
                if e.value != nv {
                    e.value = nv;
                    changed = true;
                    n.restated.fetch_add(1, Ordering::AcqRel);
                    eng.bump(f);
                }
            }
            _ => return changed,
        }
        drop(inner);
        if rel_value_at(eng, f, by, c) == nv {
            return changed;
        }
    }
}

/// Re-asks a parent that waits for this placement's commit
/// (`Ctx::placed_output_wait`), whatever its output.
fn wake_waiting(eng: &Engine, w: Option<&Worker>, parent: &Arc<Node>, child: NodeId, st: &mut CommitStats) {
    let Some(r) = parent.run_record() else {
        return;
    };
    if r.waits.iter().any(|&j| r.placed.get(j) == Some(&child)) {
        ask_placer(eng, w, parent, child, st);
    }
}

/// Marks the start of `node`'s commit for its placer's check: odd from
/// here (its record published, before its parent's record is read) to the
/// end of the run (`seq_end`). Once a run: a stand that falls back to a
/// full commit marks it once.
pub(crate) fn seq_begin(node: &Node) {
    if node.commit_seq.load(Ordering::SeqCst) & 1 == 0 {
        node.commit_seq.fetch_add(1, Ordering::SeqCst);
    }
}

/// Marks the end of a committed run of `node`, its state left `Running`
/// (`sched`'s `end_run`): even again.
pub(crate) fn seq_end(node: &Node) {
    if node.commit_seq.load(Ordering::SeqCst) & 1 == 1 {
        node.commit_seq.fetch_add(1, Ordering::SeqCst);
    }
}

/// Whether a commit's guess of placement `child`, a node its run waits
/// for (`Ctx::placed_output_wait`), may stand unchecked: the child's next
/// commit is sure to re-ask the placer, `wake_waiting` reading the record
/// this commit has published (`looked`: the child's
/// [`Node::commit_seq`] at the run's first look at it, `Ctx`'s
/// `placed_keys_built`). Called after that record's publication under
/// the placer's `last` lock.
///
/// The child's commit, C, publishes its record (`last` lock), then
/// `seq_begin` (SeqCst), then reads the placer's record under the
/// placer's `last` lock (`reask_parent`, `wake_waiting`), then its state
/// leaves `Running`, then `seq_end` (SeqCst). The placer, P, loads the
/// sequence at its look (SeqCst), then reads the child's state and
/// output, runs on, publishes its record under its `last` lock, then
/// loads the sequence again here (SeqCst). Each order of the two:
/// - C's `seq_begin` before P's look: P's look is in C's tail (odd: not
///   held, the guess checked against C's output now, C's record, so P runs
///   again if it differs), or after C's `seq_end` (P read C's state and
///   output as C left them: a C asked again since commits again, below).
/// - C's `seq_begin` after P's look, seen here: the sequence moved, the
///   guess checked against the output now, at least C's: P runs again if
///   it differs.
/// - C's `seq_begin` after P's look, not seen here: C's read of P's
///   record comes after P's publication. Were C's lock section first,
///   `seq_begin` (before it in C) would happen before P's publication
///   (after it in the lock's order), so before this load, which would see
///   it. So C reads this record, which waits for C: `wake_waiting` asks P
///   (`ask_placer`), P then committing or done, never left on the guess.
///
/// A child placed new by this commit (no look): its first commit is
/// after this commit made it, so after the record: held.
fn waited_holds(eng: &Engine, child: NodeId, looked: Option<u32>) -> bool {
    let Some(seen) = looked else {
        return eng.node(child).run_record().is_none();
    };
    seen & 1 == 0 && eng.node(child).commit_seq.load(Ordering::SeqCst) == seen
}

/// Whether a placement of `parent` other than `child` that its last run
/// read or waits for is to run again (asked, not run since), or is in a
/// run that has not begun its commit (`Node::committing`, set at the
/// commit's start and cleared only once the run has ended): that commit
/// is still to come, and it pays the debt ([`settle_owed`]). Taken as run,
/// a picture's child in its run let a sibling's commit ask the paragraph,
/// and its own commit asked again: one paragraph run per picture
/// (`latex_pictures_pending_while_their_paragraph_runs_ask_it_once`,
/// `latex_pictures_that_all_change_take_one_run` at -j8).
fn placements_pending(eng: &Engine, parent: &Node, child: NodeId) -> bool {
    let Some(r) = parent.run_record() else {
        return false;
    };
    let pending = |j: usize| {
        r.placed.get(j).is_some_and(|&c| {
            let cn = eng.node(c);
            c != child
                && match cn.state() {
                    State::Dirty | State::RunningDirty => true,
                    State::Running => !cn.committing.load(Ordering::SeqCst),
                    _ => false,
                }
        })
    };
    r.waits.iter().any(|&j| pending(j))
        || r.reads.of_no_field().any(|rd| match *rd.kind() {
            ReadKind::Placed { i, .. } => pending(i),
            _ => false,
        })
}

/// Re-asks `parent` for its placement `child`'s commit: at once where
/// no other placement it reads is to run again, else once the last of
/// them commits (`Node::owed_ask`, [`settle_owed`]). Asked at each, a
/// paragraph whose pictures all changed ran once per picture, each run
/// taking one new output and the others' old ones (lie-hasse's piece of
/// diagrams, 30 s a run).
fn ask_placer(eng: &Engine, w: Option<&Worker>, parent: &Arc<Node>, child: NodeId, st: &mut CommitStats) {
    if placements_pending(eng, parent, child) {
        #[cfg(test)]
        owed_window(eng, parent, child);
        // (the debt stored, then the others looked at again: a placement
        // found pending above may have left its pending state and run its
        // `settle_owed` between that look and this store, finding no debt,
        // and nothing would pay it. A Dekker handshake, its accesses SeqCst
        // or behind SeqCst fences. Here: S, the debt's store; a fence; L,
        // the second look at the others' states. There: X, the other
        // placement's state leaving Dirty or RunningDirty (its run's start,
        // `cas_state`), before its commit; then in `settle_owed` a fence
        // and D, the load of the debt. In the order of the two fences:
        // - this fence first: D, after the other's fence, sees S, and that
        //   commit pays the debt (`ask_placer` again, from there), or, a
        //   third placement still pending at its own look, leaves it to
        //   that one's commit, which meets the same handshake;
        // - the other's fence first: X comes before L, which sees that
        //   placement not pending (or pending again, asked meanwhile: its
        //   next run's X and D come after L, and D sees S). Not pending,
        //   this commit takes the debt back (`swap`) and asks now.
        // Both: one `swap` or `store(false)` takes the debt, and an ask
        // made twice merges (`mark_stale`). A placement in its run is
        // pending until its commit begins: X is then the SeqCst store of
        // its `committing` at that start, before its own `settle_owed`.)
        parent.owed_ask.store(true, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        if placements_pending(eng, parent, child) || !parent.owed_ask.swap(false, Ordering::SeqCst) {
            return;
        }
    } else {
        parent.owed_ask.store(false, Ordering::SeqCst);
    }
    if mark_stale(
        eng,
        w,
        parent,
        Wake {
            by: Some(child),
            cause: Cause::Output { of: child },
            at_ns: eng.now_ns(),
        },
    ) {
        st.woken += 1;
    }
}

/// (test) Called in [`ask_placer`] between its first look at the
/// placements pending and its store of the debt.
#[cfg(test)]
pub(crate) static OWED_HOOK: std::sync::Mutex<Option<OwedHook>> = std::sync::Mutex::new(None);

/// (test) [`OWED_HOOK`]'s function: the engine, the placer, the placement
/// whose commit asks it.
#[cfg(test)]
pub(crate) type OwedHook = fn(&Engine, &Arc<Node>, NodeId);

#[cfg(test)]
fn owed_window(eng: &Engine, parent: &Arc<Node>, child: NodeId) {
    let h = *OWED_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(h) = h {
        h(eng, parent, child);
    }
}

/// A re-ask `parent` is owed ([`ask_placer`]), made once this commit of
/// its placement `child` leaves none of the others it reads to run.
fn settle_owed(eng: &Engine, w: Option<&Worker>, parent: &Arc<Node>, child: NodeId, st: &mut CommitStats) {
    // (after this run left its pending state at its start: ordered with
    // `ask_placer`'s store of the debt and its second look)
    std::sync::atomic::fence(Ordering::SeqCst);
    if parent.owed_ask.load(Ordering::SeqCst) && !placements_pending(eng, parent, child) {
        ask_placer(eng, w, parent, child, st);
    }
}

/// Re-asks the parent's read of a placement's output.
fn reask_parent(eng: &Engine, w: Option<&Worker>, parent: &Arc<Node>, child: NodeId, st: &mut CommitStats) {
    let Some(r) = parent.run_record() else {
        return;
    };
    // (its reads of placements, not its placements: a placer of thousands
    // reads few of them)
    let mut out = None;
    for rd in r.reads.of_no_field() {
        if let ReadKind::Placed { i: j, guess } = *rd.kind()
            && r.placed.get(j) == Some(&child)
            && let o = *out.get_or_insert_with(|| eng.node(child).run_record().map(|x| x.output))
            && !(guess && o.is_none())
            && read::apply_path(eng, o, rd.path()) != rd.seen()
        {
            ask_placer(eng, w, parent, child, st);
            return;
        }
    }
}

/// The walk forward from a changed definition of `f` at `from` in `seg`:
/// readers of `f` anchored after `from`, in `seg` and then in each later
/// segment the field index does not let it skip, up to the next definition
/// of `f` that hides it. Each reader whose answer through its path differs
/// from what it saw is marked dirty (`sched::mark_dirty`). A relation met
/// as the next definition is recomputed in place (one short write lock)
/// and, if its value changed, the walk goes on past it: the cascade of a
/// counter chain.
pub(crate) fn reask(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    from: Pos,
    seg: SegId,
    by: NodeId,
    st: &mut CommitStats,
) {
    // (what `by` had filed there before, seen past the end of the scope it is
    // filed in now: the walk goes as far as that was seen. A definition
    // predicted at the top level and made by the run in the scope its text
    // opens was walked within that scope alone, and the readers after it
    // kept the predicted one: amsldoc's scope kinds, 1 build in 300 at -j8)
    let level = walk_level(eng, f, by);
    reask_from(eng, w, f, from, seg, Some(by), Some(eng.node(by).op()), level, st);
}

/// The depth `by`'s definition of `f` is walked at (`reask`).
fn walk_level(eng: &Engine, f: Field, by: NodeId) -> u16 {
    let wide: Vec<u16> = {
        let mut x = eng.node(by).widened.lock();
        let wide = x.iter().filter(|x| x.0 == f).map(|x| x.1).collect();
        x.retain(|x| x.0 != f);
        wide
    };
    wide.into_iter()
        .map(|d| level_filed_at(eng, by, d))
        .fold(def_level(eng, f, by), u16::min)
}

/// The scope depth of `by`'s definition of `f` where it stands now (0
/// where it has none, or nothing on the line has brackets).
pub(crate) fn def_level(eng: &Engine, f: Field, by: NodeId) -> u16 {
    if !read::scoped(eng) {
        return 0;
    }
    let Some(n) = eng.placed_node(by) else {
        return 0;
    };
    loop {
        if n.state() == State::Gone {
            return 0;
        }
        let seg = eng.seg(n.seg_hint());
        let start = read::chain_start(eng, seg);
        let inner = seg.inner.read();
        let p = n.pos_hint();
        if inner.nodes.get(&p) != Some(&by) {
            continue;
        }
        // (a multi definition's widest part: the walk goes as far as it)
        return read::levels(&eng.values, &inner, f, &start, Some(p), true)
            .iter()
            .filter(|x| x.0 == p && x.1.by == by)
            .map(|x| u16::try_from(x.2.0).unwrap_or(u16::MAX))
            .min()
            .unwrap_or(0);
    }
}

/// The scope depth a definition of `by`'s filed at `depth` has where it
/// stands now ([`def_level`]).
fn level_filed_at(eng: &Engine, by: NodeId, depth: u16) -> u16 {
    if depth == GLOBAL || !read::scoped(eng) {
        return 0;
    }
    let Some(n) = eng.placed_node(by) else {
        return 0;
    };
    loop {
        if n.state() == State::Gone {
            return 0;
        }
        let seg = eng.seg(n.seg_hint());
        let start = read::chain_start(eng, seg);
        let inner = seg.inner.read();
        let p = n.pos_hint();
        if inner.nodes.get(&p) != Some(&by) {
            continue;
        }
        let b = inner.brackets.get(&p).map(|x| x.1).unwrap_or_default();
        let closed = read::chain_at(&inner, &start, p, b.before || (depth > 0 && b.opens > 0), false).len();
        return u16::try_from(closed)
            .unwrap_or(u16::MAX)
            .saturating_add(depth.min(u16::from(b.opens)));
    }
}

/// The first definition of `f` in the segment after `from` that hides one
/// at scope depth `level` from every later reader (one at that depth or
/// shallower: whatever sees the walked one sees it), with its depth, and
/// the deeper ones before it, which the walk passes: a reader past their
/// scope's close sees the walked one again.
#[allow(clippy::type_complexity)]
fn next_hiding(
    v: &Values,
    inner: &Inner,
    f: Field,
    start: &[u64],
    from: Pos,
    level: u16,
) -> (Option<(Pos, Def, u16)>, Vec<(Pos, Def)>) {
    let mut deeper = Vec::new();
    for (q, d, lv) in read::levels(v, inner, f, start, None, false) {
        if q <= from {
            continue;
        }
        let k = u16::try_from(lv.0).unwrap_or(u16::MAX);
        if k <= level {
            return (Some((q, d, k)), deeper);
        }
        deeper.push((q, d));
    }
    (None, deeper)
}

/// `reask` from a label with no defining node (the environment: `by`
/// None), or from a node's definition at scope depth `level`. With
/// `stop_op`, the walk also stops at a node of that operation that has
/// not committed (`first_hole`). A walk that reaches the end of the line
/// without passing a definition of `f` was from the last one: the
/// loop-back readers of `f` are asked again (`reask_final`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn reask_from(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    from: Pos,
    seg: SegId,
    by: Option<NodeId>,
    stop_op: Option<OpId>,
    level: u16,
    st: &mut CommitStats,
) {
    reask_on(eng, w, f, from, seg, by, stop_op, level, None, Beside::default(), st);
}

/// Where a node stands on the line, its label and segment as one; None when
/// gone or between two places.
fn stands_at(eng: &Engine, n: NodeId) -> Option<(Pos, SegId)> {
    let node = eng.placed_node(n)?;
    loop {
        if node.state() == State::Gone {
            return None;
        }
        let seg = eng.seg(node.seg_hint());
        let inner = seg.inner.read();
        let p = node.pos_hint();
        if p == Pos(0) {
            return None;
        }
        if inner.nodes.get(&p) == Some(&n) {
            return Some((p, seg.id));
        }
    }
}

/// `reask_from`, on from segments looked at already while the rebalances
/// counted `seen` (`Engine::layout_gen`; none: from its first segment).
///
/// A rebalance is what moves nodes to a segment before theirs, one the walk
/// may have left: a relation moved so while the walk went from the one
/// segment to the next kept its older input for good, and nothing asked it
/// again (Grail and acm at -j16 on starts, a counter one step behind, 1 build
/// in 600). It counts itself under the locks of all it moves, so where the
/// count is the same with the next segment's lock held, or once no later one
/// is left, nothing has moved back past the walk; else the walk goes again
/// from the definition it is at, whose readers are asked twice.
#[allow(clippy::too_many_arguments)]
fn reask_on(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    from: Pos,
    seg: SegId,
    by: Option<NodeId>,
    stop_op: Option<OpId>,
    level: u16,
    mut seen: Option<u64>,
    mut beside: Beside,
    st: &mut CommitStats,
) {
    let scoped = read::scoped(eng);
    let (mut cur, mut from, mut by, mut level) = (seg, from, by, level);
    let mut passed = false;
    let began = (from, seg);
    // (the node it is at: its definition's while that is on the line, else
    // what it began beside, and whether that is the one after its place)
    let at = |by: Option<NodeId>, beside: &Beside| {
        by.filter(|&b| {
            eng.placed_node(b)
                .is_some_and(|n| n.state() != State::Gone && n.pos_hint() != Pos(0))
        })
        .map(|b| (b, false))
        .or_else(|| beside.stays(eng))
    };
    let again = |by: Option<NodeId>, beside: &Beside| {
        at(by, beside)
            .and_then(|(n, after)| {
                let (p, s) = stands_at(eng, n)?;
                Some((Pos(p.0.saturating_sub(u64::from(after))), s))
            })
            .unwrap_or(began)
    };
    let trace = walk_trace(eng, f);
    if trace {
        elog!(
            "walk-trace: from {} seg {} by {:?} stop_op {:?} level {level}",
            from.0,
            seg.0,
            by.map(NodeId::raw),
            stop_op
        );
    }
    loop {
        let s = eng.seg(cur);
        let start = scoped.then(|| read::chain_start(eng, s));
        let (readers, next, hole, deeper) = {
            let inner = s.inner.read();
            // (where it is, or what it began beside, stands in a later segment
            // now: its own split. Gone on with from here, the walk met a
            // definition before the one it is from and stopped at that: a
            // counter stepped after both kept the older value, acm at -j16 on
            // starts, 1 build in 500)
            let here = at(by, &beside);
            if let Some((n, _)) = here
                && let at = eng.node(n).seg_hint()
                && (eng.seg(at).lo > s.lo || (seen.is_none() && at != cur))
            {
                drop(inner);
                (from, cur) = again(by, &beside);
                continue;
            }
            let layout = eng.layout_gen.load(Ordering::Acquire);
            match seen {
                Some(x) if x != layout => {
                    drop(inner);
                    (from, cur) = again(by, &beside);
                    passed = false;
                    seen = None;
                    continue;
                }
                Some(_) => {}
                None => {
                    if here.is_none() {
                        if from >= inner.hi
                            && let Some(x) = eng.order.at_or_after(from).filter(|&x| x != cur)
                        {
                            drop(inner);
                            cur = x;
                            continue;
                        }
                        beside = Beside::of(eng, &inner, from, false);
                    }
                    seen = Some(layout);
                }
            }
            // (from where that stands, whose label may have moved)
            if let Some((n, after)) = here {
                let m = eng.node(n);
                let p = m.pos_hint();
                if m.seg_hint() == cur && inner.nodes.get(&p) == Some(&n) {
                    from = Pos(p.0.saturating_sub(u64::from(after)));
                }
            }
            let (next, mut deeper) = match &start {
                None => (Segment::next_def(&inner, f, from).map(|(p, d)| (p, *d, 0)), Vec::new()),
                Some(c) => next_hiding(&eng.values, &inner, f, c, from, level),
            };
            let hole = stop_op.and_then(|op| first_hole(eng, &inner, op, from, next.map(|x| x.0)));
            let stop = hole.map(|h| h.0).or(next.map(|x| x.0));
            deeper.retain(|x| stop.is_none_or(|s| x.0 < s));
            // (the readers at its nodes from `from` to the stop, found in
            // their records, `guard::readers_at`; none where the segment
            // reads no `f`)
            let mut readers: Vec<Reader> = Vec::new();
            if let Some(&bits) = inner.guarded.get(&f) {
                let hi = stop.map_or(Unbounded, Included);
                for (&ap, &x) in inner.nodes.range((Included(from), hi)) {
                    if bits & crate::segment::guard_bit(x) == 0 {
                        continue;
                    }
                    crate::guard::readers_at(eng, x, Some(f), &mut |_, r| {
                        st.walked += 1;
                        if (ap > from || (ap == from && r.inclusive()))
                            && stop.is_none_or(|s| ap < s || (ap == s && !r.inclusive()))
                        {
                            readers.push(r);
                        }
                    });
                }
            }
            if trace {
                elog!(
                    "walk-trace:   seg {cur:?} holds readers of the field: [{}]",
                    readers
                        .iter()
                        .map(|r| format!(
                            "{}@{}{}",
                            r.node().raw(),
                            eng.node(r.anchor()).pos_hint().0,
                            if live(eng, r.node(), r.serial) { "" } else { "x" }
                        ))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            (readers, next, hole, deeper)
        };
        if trace {
            elog!(
                "walk-trace:   seg {cur:?} lo {} from {} readers [{}] next {:?} hole {:?} deeper {}",
                s.lo.0,
                from.0,
                readers
                    .iter()
                    .map(|r| r.node().raw().to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
                next.map(|x| (x.0.0, x.1.by.raw(), x.2)),
                hole.map(|h| (h.0.0, h.1.raw())),
                deeper.len()
            );
        }
        {
            // (the segment's readers asked on one reading of the line: their
            // searches back share their answers, `read::WalkMemo`)
            let _memo = read::WalkMemo::new();
            for r in &readers {
                reask_reader(eng, w, f, r, by, st);
            }
        }
        if !deeper.is_empty() {
            passed = true;
            // (a deeper relation counts on from this one: its input moved)
            for (_, d) in &deeper {
                if let Some(c) = d.rel
                    && settle_rel(eng, f, d.by, c)
                {
                    st.relative_resolved += 1;
                    let dn = eng.node(d.by);
                    reask(eng, w, f, dn.pos_hint(), dn.seg_hint(), d.by, st);
                }
            }
        }
        if let Some(h) = hole {
            if stop_at(eng, w, h, f, level, st) {
                return;
            }
            // (moved: looked for again from the same definition)
            continue;
        }
        match next {
            Some((_, d, k)) => {
                let Some(c) = d.rel else {
                    // (an alias of the field itself names a value before it,
                    // which this walk may have moved: the relations after it
                    // add to that, `read::rel_value`; walked on, each
                    // stopping it where it stays)
                    if read::alias_of_self(&eng.values, f, d.value) {
                        by = Some(d.by);
                        level = k;
                        passed = false;
                        continue;
                    }
                    return;
                };
                if !settle_rel(eng, f, d.by, c) {
                    return;
                }
                st.relative_resolved += 1;
                by = Some(d.by);
                level = k;
                passed = false;
            }
            None => {
                let next = next_with(eng, f, s.lo);
                if seen != Some(eng.layout_gen.load(Ordering::Acquire)) {
                    (from, cur) = again(by, &beside);
                    passed = false;
                    seen = None;
                    continue;
                }
                // (the walk passes the end of this segment's unit: its
                // readers at that end)
                if next.is_none_or(|x| eng.seg(x).unit != s.unit) {
                    reask_ends(eng, w, f, s.unit, by, st);
                }
                let Some(next) = next else {
                    if !passed {
                        reask_final(eng, f);
                    }
                    return;
                };
                cur = next;
                from = Pos(eng.seg(cur).lo.0.saturating_sub(1));
            }
        }
    }
}

/// (`PHITEX_WALK_TRACE=<field>`, profile) Whether walks of `f` are
/// printed: where each starts and, segment by segment, the readers it
/// asks and where it stops.
fn walk_trace(eng: &Engine, f: Field) -> bool {
    static W: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    crate::obs::enabled()
        && W.get_or_init(|| std::env::var("PHITEX_WALK_TRACE").ok())
            .as_deref()
            .is_some_and(|x| eng.values().render(f.0) == format!("{x:?}") || eng.values().render(f.0) == x)
}

/// The first segment after the one starting at `lo` with a definition or
/// a reader of `f`.
fn next_with(eng: &Engine, f: Field, lo: Pos) -> Option<SegId> {
    let after = Pos(lo.0 + 1);
    let nd = eng.defs.first_at_or_after(f, after);
    let nr = eng.readers.first_at_or_after(f, after);
    match (nd, nr) {
        (None, None) => None,
        (Some(a), None) => Some(a.1),
        (None, Some(b)) => Some(b.1),
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a.1 } else { b.1 }),
    }
}

/// The walk forward of a definition of `f` by `by`, the last of its
/// segment (starting at `lo`), on from the next segment; at the end of
/// the line, the loop-back readers. `layout`: the rebalances counted
/// (`Engine::layout_gen`) as that segment was looked at; one since may have
/// moved nodes back into it, and the walk goes from the definition again
/// (`reask_from`).
fn reask_later(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    (seg, lo, layout): (SegId, Pos, u64),
    by: NodeId,
    st: &mut CommitStats,
) {
    let next = next_with(eng, f, lo);
    if eng.layout_gen.load(Ordering::Acquire) != layout {
        let n = eng.node(by);
        reask(eng, w, f, n.pos_hint(), n.seg_hint(), by, st);
        return;
    }
    let unit = eng.seg(seg).unit;
    if next.is_none_or(|x| eng.seg(x).unit != unit) {
        reask_ends(eng, w, f, unit, Some(by), st);
    }
    if let Some(cur) = next {
        let op = eng.node(by).op();
        reask_on(
            eng,
            w,
            f,
            Pos(eng.seg(cur).lo.0.saturating_sub(1)),
            cur,
            Some(by),
            Some(op),
            0,
            Some(layout),
            Beside::default(),
            st,
        );
    } else {
        reask_final(eng, f);
    }
}

/// The last definition of `f` landed, changed or went: its published
/// value is checked at the next quiet point (`publish_finals`).
pub(crate) fn reask_final(eng: &Engine, f: Field) {
    if eng.has_finals.load(Ordering::Acquire) {
        eng.ranges.mark_dirty(f);
    }
}

/// [`reask_final`] for every field published (a walk of every reader).
pub(crate) fn reask_final_all(eng: &Engine) {
    if eng.has_finals.load(Ordering::Acquire) {
        eng.ranges.mark_all_dirty();
    }
}

/// At a quiet point (nothing queued or running), on one thread: each
/// loop-back value marked since the last (`reask_final`) published again
/// as the field's last definition now, then the readers whose answer
/// moved re-asked (past the limit, `Shared::passes_spent`, all are left
/// as they are). The readers of their own definition first, alone: a file's
/// node keeping what it wrote and running the tools on it, as latexmk runs
/// makeindex between two runs, its new definitions published at the next
/// quiet point; then, with none of those left, the readers of others'
/// definitions, the next pass of the loop. The readers re-asked, and
/// whether they were a pass.
pub(crate) fn publish_finals(eng: &Engine, w: &Worker) -> (usize, bool) {
    if !eng.has_finals.load(Ordering::Acquire) {
        return (0, false);
    }
    for f in eng.ranges.take_dirty() {
        eng.ranges.republish(f, read::last_definition(eng, f));
    }
    let mut asks: Vec<(Field, read::Reaching, Reader)> = Vec::new();
    for f in eng.ranges.pending(false) {
        let last = read::final_reaching(eng, f);
        for r in eng.ranges.finals(f, |r| live(eng, r.node(), r.serial)) {
            let now = through(eng, last, r.path());
            if now != r.seen() && eng.node(r.node()).state() == State::Clean {
                note_refute(eng, f, r.node(), last.by, r.seen(), now);
                asks.push((f, last, r));
            }
        }
    }
    let ask = |own: bool| {
        let mut k = 0;
        for (f, last, r) in &asks {
            if (last.by == Some(r.node())) != own {
                continue;
            }
            let n = eng.node(r.node());
            if n.state() != State::Clean {
                continue;
            }
            if own && !allow_final_rerun(eng, w, n) {
                continue;
            }
            // (no pass left: every reader stays on the last one's state)
            if !own && w.shared.passes_spent() {
                let mut log = w.log.lock();
                if !log.capped.contains(&n.id) {
                    log.capped.push(n.id);
                }
                continue;
            }
            let wake = Wake {
                by: last.by,
                cause: Cause::Changed {
                    field: *f,
                    site: last.by,
                },
                at_ns: eng.now_ns(),
            };
            // (a quiet point's own wake, never held: holding it would leave
            // the reader for a quiet point that never comes)
            if crate::sched::mark_stale_now(eng, Some(w), n, wake) {
                k += 1;
            }
        }
        k
    };
    let k = ask(true);
    if k > 0 {
        return (k, false);
    }
    eng.ranges.pending(true);
    let k = ask(false);
    (k, k > 0)
}

/// The first node in `(from, to)` of operation `op` that has not
/// committed: a walk of `f` from a definition by `op` stops there, as at a
/// definition, and `stop_at` files `f` with it to be walked on when it
/// commits, is taken or is removed. A node of the same operation likely
/// defines the same fields, and its readers would be re-asked once more by
/// its own commit: a reader far ahead of a chain of definers is re-asked
/// once, not once per definer. Under the segment's lock.
fn first_hole(eng: &Engine, inner: &Inner, op: OpId, from: Pos, to: Option<Pos>) -> Option<(Pos, NodeId)> {
    if inner.holes == 0 {
        return None;
    }
    let hi = to.map_or(Unbounded, Excluded);
    inner
        .nodes
        .range((Excluded(from), hi))
        .find(|(_, id)| {
            let n = eng.node(**id);
            n.op() == op && n.is_hole()
        })
        .map(|(p, id)| (*p, *id))
}

/// Files `f` with the node a walk stopped at, with the depth of the
/// definition walked from, after the walk's lock. A node that has
/// committed (or gone) meanwhile has taken its list already: the walk
/// goes on from it here. False where it no longer stands at the label the walk
/// found it at: moved past nodes the walk had yet to come to, or relabelled.
/// Its mover took its list from where it stood (`lift`), and may have done so
/// before this was in it: the walk goes on by itself.
fn stop_at(
    eng: &Engine,
    w: Option<&Worker>,
    (at, h): (Pos, NodeId),
    f: Field,
    level: u16,
    st: &mut CommitStats,
) -> bool {
    let n = eng.node(h);
    n.stopped.lock().add(f, level);
    if n.pos_hint() != at {
        return false;
    }
    if !n.is_hole() {
        walk_stopped(eng, w, n, at, n.seg_hint(), &[], st);
    }
    true
}

/// The walks that stopped at `node` (`first_hole`), on from it, but for
/// the fields it defines at the depth walked from or shallower (its own
/// walks hide those).
fn walk_stopped(
    eng: &Engine,
    w: Option<&Worker>,
    node: &Node,
    pos: Pos,
    seg: SegId,
    defined: &[(Field, u16)],
    st: &mut CommitStats,
) {
    wake_waiters(eng, w, node, st);
    // (noted with the node until they are done, as its own walks are, and
    // before its list is let go: a relocation finds each in one of the two,
    // `lift`)
    let walking = Walking::new(node);
    let fs = {
        let mut s = node.stopped.lock();
        walking.add(s.iter().map(|x| x.0));
        s.take()
    };
    // (each field's least depth of its own, where both lists are long:
    // looked for once a field, not once a pair)
    let own: Option<crate::FxHashMap<Field, u16>> = (fs.len() > crate::node::FEW && defined.len() > crate::node::FEW)
        .then(|| {
            let mut m = crate::FxHashMap::default();
            for &(f, k) in defined {
                m.entry(f).and_modify(|x: &mut u16| *x = k.min(*x)).or_insert(k);
            }
            m
        });
    let hides = |f: Field, level: u16| match &own {
        Some(m) => m.get(&f).is_some_and(|&k| k <= level),
        None => defined.iter().any(|&(g, k)| g == f && k <= level),
    };
    for (f, level) in fs {
        if walk_trace(eng, f) {
            elog!(
                "walk-trace: stopped walks at node {} go on from {} (level {level}; its own: {})",
                node.id.raw(),
                pos.0,
                hides(f, level)
            );
        }
        if !hides(f, level) {
            reask_from(eng, w, f, pos, seg, Some(node.id), None, level, st);
        }
    }
}

/// Re-asks the `At::End(u)` readers of `f` whose answer moved: a walk
/// of `f` passed unit `u`'s end (no definition hid the one walked from
/// before it, or one went).
fn reask_ends(eng: &Engine, w: Option<&Worker>, f: Field, u: UnitId, by: Option<NodeId>, st: &mut CommitStats) {
    let rs = eng.ranges.ends(f, u, |x| live(eng, x.node(), x.serial));
    if rs.is_empty() {
        if ftrace(eng, f) {
            elog!(
                "ftrace: end-walk {} by {} no reader t {}",
                eng.values().as_str(f.0).unwrap_or_default(),
                by.map_or(0, NodeId::raw),
                eng.now_ns()
            );
        }
        return;
    }
    let now = read::on_one_layout(eng, || read::reaching_visible(eng, f, Pos(eng.unit(u).end.0 - 1), true));
    let cause = match by {
        Some(b) => Cause::Changed {
            field: f,
            site: Some(b),
        },
        None => Cause::Environment { field: f },
    };
    let tr = ftrace(eng, f);
    for r in rs {
        if tr {
            let n = eng.node(r.node());
            elog!(
                "ftrace: end-walk {} by {} reader {} serial {} (now {}) state {:?} seen {} now {} t {}",
                eng.values().as_str(f.0).unwrap_or_default(),
                by.map_or(0, NodeId::raw),
                r.node().raw(),
                r.serial,
                n.serial.load(Ordering::Acquire),
                n.state(),
                r.seen().map_or(0, ValueId::raw),
                through(eng, now, r.path()).map_or(0, ValueId::raw),
                eng.now_ns()
            );
        }
        if through(eng, now, r.path()) != r.seen()
            && mark_stale(
                eng,
                w,
                eng.node(r.node()),
                Wake {
                    by,
                    cause: cause.clone(),
                    at_ns: eng.now_ns(),
                },
            )
        {
            st.woken += 1;
        }
    }
}

/// (`PHITEX_BRACKET_TRACE=1`, profile) Whether bracket filings and the
/// walks after them are printed (`bracket-trace:` lines).
fn bracket_trace() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::obs::enabled() && *P.get_or_init(|| std::env::var_os("PHITEX_BRACKET_TRACE").is_some())
}

/// (`PHITEX_FIELD_TRACE=<prefix>`, observe) Whether `f`'s name begins with
/// the prefix: its definitions, committed reads, end walks and removals
/// are printed (`ftrace:` lines).
pub(crate) fn ftrace(eng: &Engine, f: Field) -> bool {
    static P: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    crate::obs::enabled()
        && P.get_or_init(|| std::env::var("PHITEX_FIELD_TRACE").ok())
            .as_deref()
            .is_some_and(|p| eng.values().as_str(f.0).is_some_and(|s| s.starts_with(p)))
}

/// (`PHITEX_REFUTE_LOG`, observe) A read refuted: the field, the reader,
/// the definer whose value moved it, the value the reader saw and the one
/// it would see now; one tab-separated line, for the scaling report's
/// table of what speculation guessed and what came.
fn refute_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::obs::enabled() && std::env::var_os("PHITEX_REFUTE_LOG").is_some())
}

/// (`PHITEX_KREAD_KEYS`) The fields whose committed reads are printed;
/// empty for `*`.
fn kread_keys() -> &'static [String] {
    static K: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    K.get_or_init(|| {
        std::env::var("PHITEX_KREAD_KEYS").map_or_else(
            |_| vec!["\u{0}".to_owned()],
            |v| {
                if v == "*" {
                    Vec::new()
                } else {
                    v.split('|').map(str::to_owned).collect()
                }
            },
        )
    })
}

fn note_refute(
    eng: &Engine,
    f: Field,
    reader: NodeId,
    by: Option<NodeId>,
    seen: Option<ValueId>,
    now: Option<ValueId>,
) {
    if !refute_log() {
        return;
    }
    // (where in the reader's last run the field was first read: the share
    // of its reads before it, what a resumption from there would keep)
    let at = eng.node(reader).record().map_or(String::from("-"), |r| {
        let k = r
            .reads
            .iter()
            .position(|x| matches!(&x.kind(), ReadKind::Field { f: g, .. } if *g == f))
            .unwrap_or(r.reads.len());
        // (and through which path: the first of its reads of the field that
        // saw this)
        let v = eng.values();
        let p = r
            .reads
            .iter()
            .find(|x| x.seen() == seen && matches!(&x.kind(), ReadKind::Field { f: g, .. } if *g == f))
            .and_then(|x| eng.path_steps(x.path()))
            .unwrap_or_default()
            .iter()
            .map(|s| match *s {
                crate::api::Step::Has(x) => format!("Has {}", v.render(x)),
                crate::api::Step::Key(x) => format!("Key {}", v.render(x)),
                s => format!("{s:?}"),
            })
            .collect::<Vec<_>>()
            .join(".");
        let p: String = p.chars().take(200).collect::<String>().replace(['\t', '\n'], " ");
        format!("{k}/{} by {p}", r.reads.len())
    });
    let v = eng.values();
    let show = |x: Option<ValueId>| {
        x.map_or_else(
            || "-".to_owned(),
            |x| {
                v.render(x)
                    .chars()
                    .take(160)
                    .collect::<String>()
                    .replace(['\t', '\n'], " ")
            },
        )
    };
    let op = |n: NodeId| eng.op(eng.node(n).op()).name();
    elog!(
        "refute:\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{at}\t{}\t{}",
        v.as_str(f.0).unwrap_or_default(),
        reader.raw(),
        op(reader),
        by.map_or(0, NodeId::raw),
        by.map_or("-", op),
        by.map_or(0, |b| eng.node(b).runs.load(std::sync::atomic::Ordering::Relaxed)),
        u8::from(seen == now),
        show(seen),
        show(now),
        seen.map_or(0, ValueId::raw),
        now.map_or(0, ValueId::raw)
    );
}

fn reask_reader(eng: &Engine, w: Option<&Worker>, f: Field, r: &Reader, by: Option<NodeId>, st: &mut CommitStats) {
    if walk_trace(eng, f) {
        let alive = live(eng, r.node(), r.serial);
        let now = if alive { reader_answer(eng, f, r) } else { None };
        elog!(
            "walk-trace:     reader {} serial {} anchor {} live {alive} seen {} now {}",
            r.node().raw(),
            r.serial,
            r.anchor().raw(),
            r.seen().map_or("-".to_owned(), |x| eng.values().render(x)),
            now.map_or("-".to_owned(), |x| eng.values().render(x))
        );
    }
    if !live(eng, r.node(), r.serial) {
        return;
    }
    let cause = match by {
        Some(b) => Cause::Changed {
            field: f,
            site: Some(b),
        },
        None => Cause::Environment { field: f },
    };
    let now = reader_answer(eng, f, r);
    if now != r.seen() {
        note_refute(eng, f, r.node(), by, r.seen(), now);
        // (`PHITEX_INTERMED_LOG`: the value the reader is re-asked by)
        if crate::obs::im_on() {
            elog!(
                "imv\t{}\t{}\t{}\t{}\t{}\t{}",
                crate::sched::log_clock(std::time::Instant::now()),
                r.node().raw(),
                crate::obs::im_field(eng, f),
                r.seen().map_or(-1, |x| i128::from(x.raw())),
                now.map_or(-1, |x| i128::from(x.raw())),
                by.map_or(0, |b| b.raw() + 1)
            );
        }
        // (a run made ahead of the frontier refuted: the speculation window
        // narrows, docs/spec-window.md)
        // (by the page layer's own change, a routine's give-back or a page
        // it placed: running ahead of the fold was what was wasted; a
        // change in the text alone refutes a run behind the frontier as
        // well, and says nothing of the window)
        let ahead = eng.node(r.node()).ahead.swap(0, Ordering::AcqRel);
        let by_layer = by
            .and_then(|b| eng.placed_node(b))
            .is_some_and(|b| eng.op(b.op()).settles_at_quiet());
        if ahead > 0
            && by_layer
            && eng.window_on.load(Ordering::Acquire)
            && (eng.node(r.node()).layer_refuted.fetch_add(1, Ordering::AcqRel) > 0
                || !eng.window_wave.load(Ordering::Acquire))
        {
            crate::sched::window_refuted(eng, ahead - 1);
        }
    }
    // (a derived read that stands where its name moved: the field named
    // now gets a witness, so its own change re-asks the reader; then it is
    // asked again, for a definition of that field landing meanwhile, whose
    // walk passed before the witness was there)
    let now = if now == r.seen()
        && read::finds_fields(eng, r.path())
        && file_witnesses(
            eng,
            read::found_fields(eng, r.node(), f, r.path(), r.anchor(), r.inclusive()),
            r,
        ) {
        reader_answer(eng, f, r)
    } else {
        now
    };
    if now != r.seen()
        && mark_stale(
            eng,
            w,
            eng.node(r.node()),
            Wake {
                by,
                cause,
                at_ns: eng.now_ns(),
            },
        )
    {
        st.woken += 1;
    }
}

/// [`file_witness`] on each of `gs`: those filed already looked up at once,
/// a list's names asked again each time it grows. True where one was new.
fn file_witnesses(eng: &Engine, mut gs: Vec<Field>, r: &Reader) -> bool {
    if gs.len() > 1 {
        let had: FxHashSet<Field> = eng
            .node(r.anchor())
            .foreign
            .lock()
            .witness
            .iter()
            .filter(|(_, x)| x.node() == r.node() && x.serial == r.serial && x.path() == r.path())
            .map(|(h, _)| *h)
            .collect();
        gs.retain(|g| !had.contains(g));
    }
    gs.into_iter().fold(false, |new, g| file_witness(eng, g, r) | new)
}

/// Files reader `r` again on field `g` (a derived read's witness,
/// `Step::Derived`), among the witnesses of its anchor, unless the node's
/// record is filed there already; under the anchor's segment's lock, the
/// segment's set and the readers' index with it. False where the anchor is
/// gone or it was there.
fn file_witness(eng: &Engine, g: Field, r: &Reader) -> bool {
    let a = eng.node(r.anchor());
    loop {
        if a.state() == State::Gone {
            return false;
        }
        let seg = eng.seg(a.seg_hint());
        let mut inner = seg.inner.write();
        if inner.nodes.get(&a.pos_hint()) != Some(&r.anchor()) {
            continue;
        }
        if a.foreign
            .lock()
            .witness
            .iter()
            .any(|(h, x)| *h == g && x.node() == r.node() && x.serial == r.serial && x.path() == r.path())
        {
            return false;
        }
        if file_reader(eng, &mut inner, g, *r, true) {
            eng.readers.add(g, seg.lo, seg.id);
        }
        return true;
    }
}

/// Re-asks the readers of folds over `f` whose range covers `at`, `by`'s
/// label (its last where it is gone), but the `next` readers stopped at
/// `by` (`stops`, taken from it): the change re-asks those after, with
/// its stops.
pub(crate) fn reask_ranges(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    at: Pos,
    by: NodeId,
    stops: &[(Field, RangeKey, RangeReader)],
    st: &mut CommitStats,
) {
    let at = read::pos_of(eng, by).unwrap_or(at);
    reask_ranges_in(eng, w, f, (at, by), None, stops, st);
}

/// `reask_ranges` at the place `by` was lifted from (`left`), whatever its
/// label is now (`relocate`).
fn reask_ranges_at(eng: &Engine, w: Option<&Worker>, f: Field, left: &Left, by: NodeId, st: &mut CommitStats) {
    let at = old_place(eng, left).0;
    reask_ranges_in(eng, w, f, (at, by), Some(left), &left.stops, st);
}

/// The range readers holding `at` (the index's spans are segments',
/// which a relabel keeps) whose range covers `by` ([`covers`]),
/// re-asked; a `next` stopped at `by` (one of `stops`) is not: the
/// change re-asks it once, with the stops after. Re-asked here too, the
/// run the first re-ask woke could end and commit before the second,
/// which, asking the record that run replaces, ran it again for the same
/// change from before `by` (a page loop parked at a hole folded `by`,
/// then started its pages again from nothing: pages2's park test, a few
/// builds in a hundred with the CPUs loaded).
fn reask_ranges_in(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    (at, by): (Pos, NodeId),
    left: Option<&Left>,
    stops: &[(Field, RangeKey, RangeReader)],
    st: &mut CommitStats,
) {
    let mut readers = eng.ranges.holding(f, at);
    // (in order of their ends: the folds of readers from one start go on
    // from one another's, `read::fold_in`)
    readers.sort_by_cached_key(|(_, r)| read::pos_of(eng, r.to.unwrap_or(r.node)).map_or(u64::MAX, |p| p.0));
    let mut memo = read::FoldMemo::new();
    let t0 = std::time::Instant::now();
    let held = readers.len();
    let mut asked = 0usize;
    let mut starts: Vec<Option<NodeId>> = Vec::new();
    if walk_trace(eng, f) {
        elog!(
            "walk-trace: ranges at {} by {} fixed {}: [{}]",
            at.0,
            by.raw(),
            left.is_some(),
            readers
                .iter()
                .map(|(k, r)| format!(
                    "{}(from {:?} to {:?} next {} incl {} live {} stop {} covers {})",
                    r.node.raw(),
                    r.from.map(NodeId::raw),
                    r.to.map(NodeId::raw),
                    r.next,
                    r.incl,
                    live(eng, r.node, r.serial),
                    stops.iter().any(|s| s.0 == f && s.1 == *k),
                    covers(eng, r, by, at, left)
                ))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    for (k, r) in readers {
        if stops.iter().any(|s| s.0 == f && s.1 == k) {
            continue;
        }
        if covers(eng, &r, by, at, left) {
            asked += 1;
            if crate::obs::enabled() && !starts.contains(&r.from) {
                starts.push(r.from);
            }
            reask_range(eng, w, f, k, &r, by, true, st, &mut memo);
        }
    }
    // (`PHITEX_REASK_TRACE`, profile: a re-ask of 10 ms or more, its
    // field, the readers held, those asked and their starts)
    if crate::obs::enabled() && t0.elapsed().as_millis() >= 10 && std::env::var_os("PHITEX_REASK_TRACE").is_some() {
        elog!(
            "reask-trace: {} by {} at {}: {held} held, {asked} asked from {} starts, {:?}",
            eng.values().render(f.0),
            by.raw(),
            at.0,
            starts.len(),
            t0.elapsed()
        );
    }
}

/// Re-asks one range reader after `by`'s change. `filed`: a `next`'s
/// filing at the node it stopped at stands (a reader the range index
/// holds); not where that filing was taken (its stop committed, was
/// taken or went) or never made (`file_stop` found the stop not open).
#[allow(clippy::too_many_arguments)]
fn reask_range(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    k: RangeKey,
    r: &RangeReader,
    by: NodeId,
    filed: bool,
    st: &mut CommitStats,
    memo: &mut read::FoldMemo,
) {
    if !live(eng, r.node, r.serial) {
        return;
    }
    // (a reader queued to run, gone back before this change already: its
    // run reads it, and asking again changes nothing; the fold that would
    // say whether its answer moved is not made. openmoji: a run claiming
    // a sibling asked every `lines` reader after it, 4292 folds of every
    // file's counts at each of 7129 claims, accl 23273)
    if !r.next && crate::sched::wake_redundant(eng, eng.node(r.node), &Cause::Range { field: f, by }) {
        return;
    }
    // a `next` whose answer stands but whose search now stops further on
    // (the node it stopped at committed with nothing for it): filed again
    // up to its new stop, which re-asks it in turn
    if r.next {
        if !eng.ranges.has(f, k) {
            // (filed again since: that record answers)
            return;
        }
        let me = eng.node(r.node);
        // (the labels and the searches from them on one layout,
        // `read::on_one_layout`)
        let found = read::on_one_layout(eng, || {
            let from = match r.from {
                Some(n) => read::pos_of(eng, n),
                None => Some(read::unit_start(eng, me)),
            }?;
            // (asked because the node its search stopped at committed or
            // went: the search goes on from that node, not from its start;
            // a contribution made before it since asks again in full)
            let resume = (r.hole && r.to == Some(by))
                .then(|| read::pos_of(eng, by).map_or(eng.node(by).pos_hint(), |p| Pos(p.0 - 1)))
                .filter(|p| *p > from);
            let mut n = read::next_contribution(eng, f, Some(resume.unwrap_or(from)), r.node);
            let mut v = read::next_value(eng, &n);
            // (a node placed since before the one it stopped at, a
            // continuation made anew in place of a removed one, is found
            // only from the start: the answer asked again in full)
            if resume.is_some() && !r.seen.iter().all(|&(p, s)| read::apply_path(eng, v, p) == s) {
                n = read::next_contribution(eng, f, Some(from), r.node);
                v = read::next_value(eng, &n);
            }
            Some((n, v))
        });
        if let Some((n, v)) = found {
            if r.seen.iter().all(|&(p, s)| read::apply_path(eng, v, p) == s) {
                // (a search that stops at the same node again, its filing
                // there taken by that node's commit or never made because
                // the node was committing when it was filed, while the node
                // is open again: filed there again. Left unfiled, the
                // node's next commit re-asked nobody and the reader kept
                // its answer of none before a contribution: review's next
                // readers across splits, 52 of 4000 readers wrong at 16
                // threads, accl 22384)
                let refile = n.stop != r.to || (!filed && n.item.is_none() && n.stop.is_some());
                if refile && eng.ranges.remove(f, k) {
                    let mut again = r.clone();
                    again.to = n.stop;
                    again.hole = n.item.is_none() && n.stop.is_some();
                    file_ranges(eng, w, vec![(f, again)], by, st);
                    // (the frontier its reader set at that stop moves on with
                    // it: the reader is not re-asked, its answer stands, and
                    // a reader held at the frontier waited for a run of it
                    // that never came)
                    if let Some(to) = r.to
                        && n.stop != r.to
                        && eng.frontier_by.load(Ordering::Acquire) == r.node.raw() + 1
                        && eng
                            .frontier
                            .compare_exchange(
                                to.raw() + 1,
                                n.stop.map_or(0, |s| s.raw() + 1),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                    {
                        eng.frontier_gen.fetch_add(1, Ordering::AcqRel);
                        crate::sched::log_frontier(
                            eng,
                            to.raw() + 1,
                            n.stop.map_or(0, |s| s.raw() + 1),
                            Some(r.node),
                            "stop",
                        );
                        crate::sched::release_frontier(eng, w);
                    }
                }
                return;
            }
            // (the answer this search gave, not another search's: one made
            // after a node placed meanwhile may find the old answer again
            // with a stop the record does not hold)
            wake_reader(eng, w, f, r, by, st);
            return;
        }
    }
    if !read::range_stands(eng, f, r, memo) {
        wake_reader(eng, w, f, r, by, st);
    }
}

/// Range reader `r`, whose answer `by` moved, asked again. One that had an
/// answer, not a search stopped at a hole, is no wake by what its node's last
/// run parked on (`Node::kept_moved`): said before the node is asked, whose run
/// may end at once, and after, for a commit of it that clears the word between.
fn wake_reader(eng: &Engine, w: Option<&Worker>, f: Field, r: &RangeReader, by: NodeId, st: &mut CommitStats) {
    let n = eng.node(r.node);
    let said = || {
        if !r.hole {
            n.kept_moved.store(true, Ordering::SeqCst);
        }
    };
    said();
    let wake = Wake {
        by: Some(by),
        cause: Cause::Range { field: f, by },
        at_ns: eng.now_ns(),
    };
    if mark_stale(eng, w, n, wake) {
        st.woken += 1;
    }
    said();
}

/// The `next` readers whose search stopped at `node` (`file_stop`), taken
/// out of its segment's list, under that segment's lock.
fn take_stops(inner: &mut Inner, node: NodeId) -> Vec<(Field, RangeKey, RangeReader)> {
    if inner.stops.is_empty() {
        return Vec::new();
    }
    let (mine, rest) = std::mem::take(&mut inner.stops)
        .into_iter()
        .partition(|s| s.2.to == Some(node));
    inner.stops = rest;
    mine
}

/// The `next` readers filed at `node` while it ran (`Node::late_stops`),
/// taken and re-asked once its run has ended and it is no longer open.
/// A hole stays open while it commits (`Node::is_open`), so a reader
/// whose search stopped at it then was filed after the commit had taken
/// the node's stops, and no commit of the node took that filing: the
/// reader kept its answer of none before the field's contribution
/// (review's next_readers_follow_their_stops_across_splits).
pub(crate) fn reask_late_stops(eng: &Engine, w: Option<&Worker>, node: &Node) {
    std::sync::atomic::fence(Ordering::SeqCst);
    if !node.late_stops.swap(false, Ordering::SeqCst) {
        return;
    }
    let stops = match own_write(eng, node) {
        Some((_, mut inner)) => take_stops(&mut inner, node.id),
        None => return,
    };
    if !stops.is_empty() {
        let mut st = CommitStats::default();
        reask_stops(eng, w, stops, node.id, &mut st);
    }
}

/// Re-asks the `next` readers whose search stopped at `by`: it has
/// committed, been taken or removed, so the first contribution after their
/// start may now be known.
fn reask_stops(
    eng: &Engine,
    w: Option<&Worker>,
    stops: Vec<(Field, RangeKey, RangeReader)>,
    by: NodeId,
    st: &mut CommitStats,
) {
    let mut memo = read::FoldMemo::new();
    for (f, k, r) in stops {
        reask_range(eng, w, f, k, &r, by, false, st, &mut memo);
    }
}

/// The first relation `f := input + c` made by operation `op`: every live
/// node of `op` without a committed definition of `f` is given the same
/// relation as a provisional definition at its position, in order, each
/// computed from the one before. Readers of those positions are re-asked
/// and run on the predicted values; the nodes' own runs then confirm them
/// (same value: nobody re-asked) or replace them.
pub(crate) fn learn_shape(eng: &Engine, w: Option<&Worker>, op: OpId, f: Field, c: i64, st: &mut CommitStats) {
    {
        let mut sh = eng.shapes.write();
        if sh.contains_key(&(op, f)) {
            return;
        }
        sh.insert((op, f), c);
        eng.shapes_n.fetch_add(1, Ordering::Release);
    }
    let v = eng.values();
    let plus = |carried: Option<ValueId>, c: i64| read::rel_add(v, carried, c);
    let mut carried: Option<ValueId> = read::env_value(eng, f);
    let mut to_walk: Vec<(SegId, NodeId, Rel)> = Vec::new();
    for sid in eng.order.all() {
        let s = eng.seg(sid);
        let mut inner = s.inner.write();
        let mut pend: Vec<(Pos, NodeId)> = inner
            .by_op
            .get(&op)
            .map(|ns| {
                ns.iter()
                    .filter_map(|&n| {
                        let nd = eng.node(n);
                        nd.is_hole().then(|| (nd.pos_hint(), n))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if pend.is_empty() {
            if let Some((_, d)) = inner.defs.get(&f).and_then(|m| m.iter().next_back()) {
                carried = Some(d.value);
            }
            continue;
        }
        pend.sort_unstable();
        let existing: Vec<(Pos, Def)> = inner
            .defs
            .get(&f)
            .map(|m| m.iter().map(|(p, d)| (*p, *d)).collect())
            .unwrap_or_default();
        let first = existing.is_empty();
        let (mut i, mut j) = (0, 0);
        let mut filed: Vec<(NodeId, ValueId)> = Vec::new();
        let m = inner.defs.entry(f).or_default();
        loop {
            let take_pending = match (pend.get(i), existing.get(j)) {
                (None, None) => break,
                (Some(&(pp, _)), Some(&(dp, _))) => pp < dp,
                (Some(_), None) => true,
                (None, Some(_)) => false,
            };
            if take_pending {
                let (pp, n) = pend[i];
                let nv = plus(carried, c);
                m.insert(
                    pp,
                    Def {
                        depth: 0,
                        value: nv,
                        by: n,
                        rel: Some(Rel::Add(c)),
                        provisional: true,
                        multi: false,
                    },
                );
                filed.push((n, nv));
                carried = Some(nv);
                eng.bump(f);
                i += 1;
            } else {
                let (dp, d) = existing[j];
                if pend.get(i).is_some_and(|&(pp, _)| pp == dp) {
                    i += 1;
                }
                if let Some(cc) = d.rel {
                    // (an alias of the field itself is followed after the
                    // lock, as in `walk_here`)
                    let on_self = carried.is_some_and(|x| read::alias_of_self(v, f, x));
                    let nv = if on_self {
                        to_walk.push((sid, d.by, cc));
                        d.value
                    } else {
                        read::rel_plain(eng, cc, carried)
                    };
                    if nv != d.value {
                        if let Some(e) = m.get_mut(&dp) {
                            e.value = nv;
                        }
                        eng.node(d.by).restated.fetch_add(1, Ordering::AcqRel);
                        eng.bump(f);
                        st.relative_resolved += 1;
                        to_walk.push((sid, d.by, cc));
                    }
                    carried = Some(nv);
                } else {
                    carried = Some(d.value);
                }
                j += 1;
            }
        }
        if first && !m.is_empty() {
            eng.defs.add(f, s.lo, sid);
        }
        for (n, nv) in filed {
            let nd = eng.node(n);
            let mut last = nd.last.lock();
            let mut defs = last.as_ref().map(|r| r.defs.clone()).unwrap_or_default();
            defs.retain(|d| d.f != f);
            defs.push(DefRec {
                f,
                loc: Locality::Local,
                value: nv,
                rel: Some(Rel::Add(c)),
            });
            *last = Some(Arc::new(RunRecord::provisional(defs)));
            st.shaped += 1;
            to_walk.push((sid, n, Rel::Add(c)));
        }
    }
    // (in the line's order, each from the value its input gives now: one after
    // an alias of the field itself was filed as that alias plus its constant)
    for (sid, n, c) in to_walk {
        settle_rel(eng, f, n, c);
        reask(eng, w, f, eng.node(n).pos_hint(), sid, n, st);
    }
}

/// A new node's predictions, made before its segment's lock: its
/// operation's `predicted_defs`, and the relations its operation is known
/// to make (valued under the lock, `file_predicted`).
pub(crate) struct Predicted {
    /// The node's provisional record, made with its prediction (none
    /// without one): its definitions, those predicted a value first, then
    /// from `shaped` on the shapes, whose values are found when it is filed
    /// (`file_predicted`): nothing is made under the segment's lock.
    rec: Option<Arc<RunRecord>>,
    shaped: usize,
    /// Its operation's static effect, filed with the node.
    effect: Effect,
}

impl Predicted {
    fn defs(&self) -> &[DefRec] {
        self.rec.as_ref().map_or(&[], |r| &r.defs)
    }

    /// The fields it is predicted to define.
    pub(crate) fn fields(&self) -> impl Iterator<Item = Field> + '_ {
        self.defs().iter().map(|d| d.f)
    }

    /// Whether filing it files brackets.
    pub(crate) fn brackets(&self) -> bool {
        let b = self.effect.brackets();
        self.effect != Effect::Pending && (b.closes > 0 || b.opens > 0)
    }

    /// `defs`, those of a node this one replaces, for the fields its
    /// operation predicts no value for: a relation with the value it gave
    /// there (a shape's value is computed from the input in the node's
    /// segment only, and the commit that places it settles it from the
    /// true input, `settle_predictions`).
    fn inherit(&mut self, defs: &[DefRec]) {
        for d in defs {
            if self.defs()[..self.shaped].iter().any(|x| x.f == d.f) {
                continue;
            }
            let rec = Arc::get_mut(
                self.rec
                    .get_or_insert_with(|| Arc::new(RunRecord::provisional(Vec::new()))),
            )
            .expect("a prediction not filed yet");
            let shaped = self.shaped;
            let mut i = 0;
            rec.defs.retain(|x| {
                i += 1;
                i <= shaped || x.f != d.f
            });
            rec.defs.insert(shaped, *d);
            self.shaped += 1;
        }
    }
}

pub(crate) fn predict(eng: &Engine, op: OpId, args: &[ValueId]) -> Predicted {
    let mut defs: Vec<DefRec> = Vec::new();
    if let Some(pd) = eng.op(op).predicted_defs(args, eng.values()) {
        let settling = eng.op(op).settles_at_quiet();
        for (f, x) in pd {
            if settling {
                eng.mark_settled(f);
            }
            defs.push(DefRec {
                f,
                loc: Locality::Local,
                value: x,
                rel: None,
            });
        }
    }
    let mut shapes: Vec<(Field, i64)> = eng.op(op).predicted_rels(args, eng.values()).unwrap_or_default();
    shapes.retain(|s| !defs.iter().any(|d| d.f == s.0));
    let learned = if eng.shapes_n.load(Ordering::Acquire) == 0 {
        Vec::new()
    } else {
        eng.shapes
            .read()
            .iter()
            .filter(|((o, f), _)| *o == op && !defs.iter().any(|d| d.f == *f) && !shapes.iter().any(|s| s.0 == *f))
            .map(|((_, f), c)| (*f, *c))
            .collect::<Vec<_>>()
    };
    shapes.extend(learned);
    let effect = eng.op(op).effect(args, eng.values());
    let shaped = defs.len();
    defs.extend(shapes.into_iter().map(|(f, c)| DefRec {
        f,
        loc: Locality::Local,
        value: ValueId::UNIT,
        rel: Some(Rel::Add(c)),
    }));
    Predicted {
        rec: (!defs.is_empty()).then(|| Arc::new(RunRecord::provisional(defs))),
        shaped,
        effect,
    }
}

/// A node not yet on the line, and its predictions: all a placement needs
/// but a label.
pub(crate) fn built(
    eng: &Engine,
    unit: UnitId,
    parent: Option<NodeId>,
    op: OpId,
    args: Vec<ValueId>,
    id: NodeId,
) -> (Arc<Node>, Predicted) {
    let pred = predict(eng, op, &args);
    let depth = parent.map_or(0, |p| eng.node(p).depth + 1);
    let n = Node::new(id, unit, op, args, parent, depth, SegId(0), Pos(0));
    n.effect.store(pack_effect(pred.effect), Ordering::Release);
    (Arc::new(n), pred)
}

/// A new placement's brackets from its placer's run where its operation
/// leaves them to its own (`Ctx::predict_placed_effect`).
fn placed_effect(effects: &[(usize, Effect)], i: usize, n: &Node, pred: &mut Predicted) {
    if pred.effect != Effect::Pending {
        return;
    }
    if let Some(&(_, e)) = effects.iter().find(|x| x.0 == i) {
        pred.effect = e;
        n.effect.store(pack_effect(e), Ordering::Release);
    }
}

/// Files a new node's predictions at its label: the relations from the
/// input in this segment or the environment (the commit that places it
/// puts the value right from the true input, `settle_predictions`).
pub(crate) fn file_predicted(eng: &Engine, seg: &Segment, inner: &mut Inner, node: &Arc<Node>, pred: Predicted) {
    let pos = node.pos_hint();
    let Predicted { rec, shaped, effect } = pred;
    // (its brackets before it runs: readers after it see the depth it
    // makes; `settle_predictions` re-asks them)
    if effect != Effect::Pending {
        file_brackets(eng, inner, node, pos, effect.brackets());
    }
    let Some(mut rec) = rec else {
        return;
    };
    let r = Arc::get_mut(&mut rec).expect("a prediction not filed yet");
    for d in &mut r.defs[shaped..] {
        let c = d.rel.unwrap_or(Rel::Add(0));
        let input = Segment::reaching(inner, d.f, pos, false)
            .map(|(_, d)| d.value)
            .or_else(|| read::env_value(eng, d.f));
        d.value = read::rel_plain(eng, c, input);
    }
    for d in &rec.defs {
        let m = inner.defs.entry(d.f).or_default();
        let first = m.is_empty();
        m.insert(
            pos,
            Def {
                depth: 0,
                value: d.value,
                by: node.id,
                rel: d.rel,
                provisional: true,
                multi: false,
            },
        );
        if first {
            eng.defs.add(d.f, seg.lo, seg.id);
        }
        eng.bump(d.f);
    }
    // (the walk owed for them, `settle_predictions`)
    node.owed.lock().extend(rec.defs.iter().map(|d| (d.f, d.rel)));
    *node.last.lock() = Some(rec);
}

/// Takes a node's definitions and contributions out of its segment (under
/// its write lock) and re-asks their readers, and, when it is removed, the
/// reads made at its label. Its placements, for the caller to unfile.
fn retract_products(eng: &Engine, w: Option<&Worker>, node: &Arc<Node>, remove: bool) -> Vec<NodeId> {
    // (a node removed gives back what it holds while it is still on the
    // line: its walk starts where it stands, and a node off the line keeps
    // the label it had, which a rebalance since may have given a sibling
    // it holds, so the walk would start past it; a run of it still going
    // claims nothing after this: `release_leaving`)
    if remove {
        release_leaving(eng, w, node);
        // (what its last commit left unwalked, walked from where it
        // stands while it is on the line: a field that commit withdrew
        // its removal does not walk)
        flush_unwalked(eng, w, node, &mut CommitStats::default());
    }
    let Some((seg, mut inner)) = own_write(eng, node) else {
        return Vec::new();
    };
    // (a sibling a claim took and gave back before its products were
    // withdrawn may have run and committed since: its products stand)
    if !remove && !node.taken() {
        return Vec::new();
    }
    // (under the lock its commit installs a record under: a record read
    // before it misses the placements a commit made meanwhile, left on
    // the line with no placer)
    let rec = node.record();
    let pos = node.pos_hint();
    let seg_id = seg.id;
    let was_hole = node.is_hole();
    let t_held = std::time::Instant::now();
    let mut lap = crate::obs::Laps::new(t_held);
    // (others' reads at its label, `At`: gone with it)
    let mut anchored: Vec<(Field, Reader)> = Vec::new();
    if remove {
        // (its foreign readers' reads at it, and its witnesses: not every
        // field the segment's nodes read)
        let fo = std::mem::take(&mut *node.foreign.lock());
        for r in fo.readers {
            if r != node.id {
                crate::guard::record_reads_at(eng, node.id, r, &mut |f, x| anchored.push((f, x)));
            }
        }
        anchored.extend(
            fo.witness
                .into_iter()
                .filter(|(_, x)| x.node() != node.id && live(eng, x.node(), x.serial)),
        );
        node.set_state(State::Gone);
        // (gone, it commits no more: none waits for it)
        crate::sched::clear_front(eng, node);
        crate::sched::clear_move(eng, node);
        crate::sched::clear_edited(eng, node);
        if let Some(o) = node.last.lock().as_ref() {
            eng.stale_reads.fetch_add(o.reads.len() as u64, Ordering::Relaxed);
        }
        inner.nodes.remove(&pos);
        eng.structure_changed();
        if was_hole {
            inner.holes = inner.holes.saturating_sub(1);
        }
        if let Some(v) = inner.by_op.get_mut(&node.op()) {
            v.retain(|&n| n != node.id);
        }
    }
    lap.lap("scan");
    // (its brackets go with its products; the `next`s stopped at it are
    // taken here, where it is known to be in this segment)
    let bracket_gone = if node.has_brackets.load(Ordering::Acquire) {
        file_brackets(eng, &mut inner, node, pos, Brackets::default())
    } else {
        None
    };
    lap.lap("brackets");
    let mut stops = take_stops(&mut inner, node.id);
    lap.lap("stops");
    if remove {
        stops.append(&mut std::mem::take(&mut *node.bounded.lock()));
    }
    let mut changed_defs = Vec::new();
    let mut changed_contribs = Vec::new();
    // (gone, its label is no node's: a relabel after this gives it to another
    // place, so where it stood is told by its neighbours, `old_place`)
    let left = remove.then(|| Left {
        pos,
        seg: seg_id,
        beside: Beside::of(eng, &inner, pos, true),
        moves: seg.moved.load(Ordering::Acquire),
        defs: Vec::new(),
        unwalked: Vec::new(),
        stopped: Vec::new(),
        contribs: Vec::new(),
        brackets: None,
        readers: Vec::new(),
        stops: Vec::new(),
        hole: was_hole,
    });
    let mut ix = IndexOps::default();
    if let Some(r) = &rec {
        for d in &r.defs {
            if let Some(m) = inner.defs.get_mut(&d.f)
                && m.get(&pos).is_some_and(|e| e.by == node.id)
            {
                m.remove(&pos);
                changed_defs.push(d.f);
                if m.is_empty() {
                    inner.defs.remove(&d.f);
                    ix.defs_remove.push(d.f);
                }
            }
        }
        for (f, _) in &r.contribs {
            if let Some(m) = inner.contribs.get_mut(f)
                && m.remove(&pos).is_some()
            {
                changed_contribs.push(*f);
                if m.is_empty() {
                    ix.contribs_remove.push(*f);
                }
                inner.resum(eng, *f);
            }
        }
    }
    if remove {
        // (and what a commit of it still under way was to walk; its own walked
        // in the order its run made them, as they always were)
        let (walks, ranges) = take_walking(node);
        add_missing(&mut changed_defs, walks);
        add_missing(&mut changed_contribs, ranges);
    }
    lap.lap("defs");
    lap.report(
        node.id.0,
        u64::try_from(t_held.elapsed().as_nanos()).unwrap_or(0),
        inner.stops.len(),
        inner.guarded.len(),
    );
    *node.last.lock() = None;
    *node.prior.lock() = None;
    inner.replaced = inner.replaced.saturating_add(1);
    for &f in changed_defs.iter().chain(&changed_contribs) {
        eng.bump(f);
    }
    // (what it filed taken back, while a commit of it may still walk: the
    // re-asks for this are others than that commit's, `sched::asked_before`)
    if !changed_defs.is_empty() || !changed_contribs.is_empty() {
        node.restated.fetch_add(1, Ordering::AcqRel);
    }
    ix.apply(eng, seg, &inner);
    drop(inner);
    crate::obs::long_hold("retract", changed_defs.len(), t_held);
    if eng.op(node.op()).read_back() {
        for &f in &changed_defs {
            eng.ranges.mark_read_back(f);
        }
    }
    let mut st = CommitStats::default();
    if let Some(old) = bracket_gone {
        reask_after_effect(eng, w, node, pos, old, Brackets::default(), &mut st);
    }
    for f in changed_defs {
        if ftrace(eng, f) {
            elog!(
                "ftrace: retract {} by {} ({}) t {}",
                eng.values().as_str(f.0).unwrap_or_default(),
                node.id.raw(),
                eng.op(node.op()).name(),
                eng.now_ns()
            );
        }
        match &left {
            Some(l) => {
                let level = walk_level(eng, f, node.id);
                reask_left(eng, w, f, l, Some(node.id), node.op(), level, &mut st);
            }
            None => reask(eng, w, f, pos, seg_id, node.id, &mut st),
        }
    }
    for f in changed_contribs {
        match &left {
            Some(l) => reask_ranges_in(eng, w, f, (old_place(eng, l).0, node.id), Some(l), &stops, &mut st),
            None => reask_ranges(eng, w, f, pos, node.id, &stops, &mut st),
        }
    }
    {
        let _memo = read::WalkMemo::new();
        for (f, r) in &anchored {
            reask_reader(eng, w, *f, r, Some(node.id), &mut st);
        }
    }
    reask_stops(eng, w, stops, node.id, &mut st);
    if was_hole && let Some(l) = &left {
        let (pos, seg_id) = old_place(eng, l);
        walk_stopped(eng, w, node, pos, seg_id, &[], &mut st);
    }
    // (whatever it holds, committed or claimed by a run that never
    // committed: a node removed or taken claims nothing)
    release_claimed(eng, w, node);
    // (removed: the runs that read their siblings over it)
    if remove {
        check_pullers(eng, w, node, None);
    }
    eng.note_stats(w, &st);
    rec.map(|r| r.placed.clone()).unwrap_or_default()
}

/// Removes a node: its definitions, contributions, reads, by-op entry and
/// its placements', all the way down; readers of what they defined are
/// re-asked. Their state becomes `Gone`. A list of the placements still to
/// remove, not a frame each: a continuation chain is as deep as it is long.
pub(crate) fn unfile(eng: &Engine, w: Option<&Worker>, node: &Arc<Node>) {
    let mut todo = retract_products(eng, w, node, true);
    // (gone, it commits no more: the runs waiting for its commit go on,
    // `sched::release_waiting`)
    crate::sched::release_waiting(eng, w, node.id);
    todo.reverse();
    while let Some(c) = todo.pop() {
        // (one not on the line yet: its placer's commit removes it once
        // placed, finding its placer's record gone)
        let Some(cn) = eng.placed_node(c) else {
            continue;
        };
        let mut more = retract_products(eng, w, cn, true);
        crate::sched::release_waiting(eng, w, c);
        more.reverse();
        todo.append(&mut more);
    }
}

/// A sibling taken by a claim after it ran, or before with predictions
/// filed: its products are withdrawn, its placements removed, the node
/// stays, inert.
fn retract(eng: &Engine, w: Option<&Worker>, node: &Arc<Node>) {
    for c in retract_products(eng, w, node, false) {
        if let Some(cn) = eng.placed_node(c) {
            unfile(eng, w, cn);
        }
    }
}

/// The claimer's inert siblings made dirty again (its claim is gone): a
/// node taken by a claim or removed, while it still is. One a claim took
/// as a hole, then gave back (another claim took it over and let it go),
/// may have run and committed before the walk that took it comes here
/// (that walk withdraws every sibling it took first, each re-asking its
/// readers): its claim is its new run's, and stands. Released then, the
/// siblings its run reads on into ran as text of their own while its rest
/// read them too, and nothing ran it again (pmdraw at -j4: exec 1176's
/// two siblings let go after its last commit, 1178 run inside 1176's open
/// groups at nest 11, its rests on to the job's end, "Too many unprocessed
/// floats", 5 builds in 96, accl 25494).
fn release_claimed(eng: &Engine, w: Option<&Worker>, me: &Node) {
    claim_walk(eng, w, me, 0, false, true);
}

/// Makes the next `want` pushed siblings of `me` inert, and dirty again
/// those beyond that an earlier claim took. With `Node::claim_all` set
/// (`Ctx::claim_rest`), every text node (`Operation::text`) after `me` in
/// its unit, whatever placed it.
pub(crate) fn apply_claim(eng: &Engine, w: Option<&Worker>, me: &Node, want: usize) {
    claim_walk(eng, w, me, want, false, false);
}

/// A node about to leave the line gives back what it holds, from where it
/// still stands, and claims nothing after: a run of it still going claims
/// nothing more, so nothing is left for a walk from the label it keeps
/// off the line, which a rebalance may since have given a sibling it
/// would hold (the walk would begin past it).
fn release_leaving(eng: &Engine, w: Option<&Worker>, me: &Node) {
    claim_walk(eng, w, me, 0, true, false);
}

fn claim_walk(eng: &Engine, w: Option<&Worker>, me: &Node, want: usize, leave: bool, held: bool) {
    // (one walk of this claimer's at a time, from its `claim_end` to the
    // one it stores: `Node::claim_mx`)
    let mut walk = me.claim_mx.lock();
    // (`held`, `release_claimed`: only while it is taken or removed, read
    // under the lock every claim of its own runs takes: given back since,
    // a run of it claims after this walk, or claimed before it and holds
    // that)
    if held && !matches!(me.state(), State::Gone | State::Inert | State::RunningInert) {
        return;
    }
    *walk |= leave;
    // (a node removed or taken claims nothing: a run of it still going
    // when it was gives back what it held instead of taking siblings)
    let want = if *walk || matches!(me.state(), State::Gone | State::Inert | State::RunningInert) {
        0
    } else {
        want
    };
    let all = me.claim_all.load(Ordering::Acquire) && want > 0;
    let mut cur = Some(me.seg_hint());
    let mut lower = Some(me.pos_hint());
    let mut k = 0usize;
    let mut retracts: Vec<Arc<Node>> = Vec::new();
    let mut releases: Vec<Arc<Node>> = Vec::new();
    // (those of `releases` made `Dirty`, for the queue)
    let mut freed: Vec<Arc<Node>> = Vec::new();
    let mut taken_holes: Vec<Arc<Node>> = Vec::new();
    let mut taken_now: Vec<NodeId> = Vec::new();
    let mut handed: Vec<NodeId> = Vec::new();
    let mut stops: Vec<(Field, RangeKey, RangeReader)> = Vec::new();
    // (what it held before, up to there; what it holds now, to here)
    let old_end = me
        .claim_end
        .load(Ordering::Acquire)
        .checked_sub(1)
        .map(NodeId::from_raw);
    #[cfg(test)]
    tests::paused(me.id, want);
    if want == 0 && old_end.is_none() {
        return;
    }
    let mut ps = read::SiblingParents::of(me);
    let mut new_end: Option<NodeId> = None;
    let mut first = true;
    'segs: while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit != me.unit {
            break;
        }
        {
            let mut inner = seg.inner.write();
            // (where the claimer is, read under its segment's lock: a
            // label read before a relabel would start the walk before
            // it, and take siblings it does not follow)
            if first {
                first = false;
                let p = me.pos_hint();
                if me.state() != State::Gone && (me.seg_hint() != sid || inner.nodes.get(&p) != Some(&me.id)) {
                    drop(inner);
                    first = true;
                    cur = Some(me.seg_hint());
                    lower = Some(me.pos_hint());
                    continue 'segs;
                }
                lower = Some(p);
                ps = read::SiblingParents::of(me);
            }
            let before = taken_holes.len();
            let lo = lower.map_or(Unbounded, Excluded);
            let mut done = k >= want && old_end.is_none();
            for (_, id) in inner.nodes.range((lo, Unbounded)) {
                if done {
                    break;
                }
                let s = eng.node(*id);
                let takes = if all {
                    let op = eng.op(s.op());
                    s.state() != State::Gone && op.sibling() && op.text() && !s.held_before(eng, me.id, me.pos_hint())
                } else {
                    ps.takes(eng, s)
                };
                if !takes {
                    // (one it holds that this walk's rule passes over: a
                    // placed text node a claim of the rest took,
                    // `Ctx::claim_rest`, which a claim of siblings never
                    // takes: given back, whatever it claims now)
                    if s.claimer() == Some(me.id) {
                        s.claimer.store(0, Ordering::Release);
                        eng.structure_changed();
                        // (free at once, under the segment's lock: a node
                        // taken with no holder is neither held nor free,
                        // and another claim's walk meeting it counted it
                        // as its own without taking it)
                        if s.release() {
                            freed.push(s.clone());
                        }
                        releases.push(s.clone());
                    }
                    if k >= want && Some(s.id) == old_end {
                        done = true;
                    }
                    continue;
                }
                if k < want {
                    let hole = s.is_hole();
                    new_end = Some(s.id);
                    if Some(s.id) == old_end && k + 1 >= want {
                        done = true;
                    }
                    // (one a later sibling's claim holds is taken with
                    // that sibling: its holder is me now)
                    if s.claimer().is_some_and(|c| c != me.id) && s.taken() {
                        s.claimer.store(me.id.raw() + 1, Ordering::Release);
                        eng.structure_changed();
                        // (held now from before the nodes between: those
                        // read it as a free sibling, see below)
                        handed.push(s.id);
                    } else if s.take() {
                        s.claimer.store(me.id.raw() + 1, Ordering::Release);
                        eng.structure_changed();
                        taken_now.push(s.id);
                        // (one that has not run yet: what it was predicted
                        // to define is withdrawn as a run's would be)
                        if s.committed() || s.record().is_some() {
                            retracts.push(s.clone());
                        }
                        if !s.committed() && hole {
                            taken_holes.push(s.clone());
                        }
                    }
                } else {
                    if s.claimer() == Some(me.id) {
                        s.claimer.store(0, Ordering::Release);
                        eng.structure_changed();
                        // (free at once, under the segment's lock: a node
                        // taken with no holder is neither held nor free,
                        // and another claim's walk meeting it counted it
                        // as its own without taking it)
                        if s.release() {
                            freed.push(s.clone());
                        }
                        releases.push(s.clone());
                    }
                    if Some(s.id) == old_end || old_end.is_none() {
                        done = true;
                    }
                }
                k += 1;
                if k >= want && old_end.is_none() {
                    done = true;
                }
            }
            inner.holes = inner.holes.saturating_sub(taken_holes.len() - before);
            for h in &taken_holes[before..] {
                stops.append(&mut take_stops(&mut inner, h.id));
            }
            if done {
                break 'segs;
            }
        }
        lower = None;
        cur = eng.order.next(sid, seg.lo);
    }
    me.claim_end
        .store(new_end.map_or(0, |n| n.raw() + 1), Ordering::Release);
    drop(walk);
    #[cfg(test)]
    tests::paused_after(me.id);
    for s in retracts {
        retract(eng, w, &s);
    }
    // (taken, a node commits nothing until it is given back: the runs
    // parked waiting for its commit (`sched::park_waiting`) go on, as for
    // a commit. Left parked, they were dirty between the frontier and the
    // runs held there, the frontier never moved past them, and the runs
    // past it went on for ever on what the held ones were to change:
    // csquotes at -j8 3 builds in 320, mhchem at -j4 5 in 60, a run on
    // without end, 340 parked on 337 taken, accl 25662, mc 80815)
    for &n in &taken_now {
        crate::sched::release_waiting(eng, w, n);
    }
    // (a claimer removed or taken while its run went on claims nothing:
    // what it took after its removal gave back what it held goes back
    // here; either way the siblings end released)
    if want > 0 && matches!(me.state(), State::Gone | State::Inert | State::RunningInert) {
        apply_claim(eng, w, me, 0);
    }
    let mut st = CommitStats::default();
    // (a taken node never contributes: the `next`s that stopped at it
    // search on past it)
    for s in &taken_holes {
        // (one taken while its first run goes on may have claimed already,
        // in that run: a node taken claims nothing, and no commit of its
        // will give back what it took)
        release_claimed(eng, w, s);
        walk_stopped(eng, w, s, s.pos_hint(), s.seg_hint(), &[], &mut st);
        // (one that never ran keeps its operation's brackets: taken, it
        // has none)
        file_effect(eng, w, s, Some(Brackets::default()), &mut st);
    }
    reask_stops(eng, w, stops, me.id, &mut st);
    for s in &releases {
        file_effect(eng, w, s, None, &mut st);
    }
    eng.note_stats(w, &st);
    // (each it gave back, took or took over: the runs that read their
    // siblings over it answer otherwise now, a claim of theirs or of
    // another before them)
    for s in &releases {
        check_pullers(eng, w, s, Some(me.id));
    }
    for &id in taken_now.iter().chain(&handed) {
        check_pullers(eng, w, eng.node(id), Some(me.id));
    }
    for s in freed {
        enqueue(
            eng,
            w,
            &s,
            Wake {
                by: Some(me.id),
                cause: Cause::Structure,
                at_ns: eng.now_ns(),
            },
        );
    }
}

/// The runs that read their siblings over `s` (`Node::pullers`), but
/// `except`, each asked again whose answer moved: `s` was taken, given
/// back, held by another claim, removed or its text replaced. Each such
/// read is filed with every node it passed (`file_pullers`), so a change
/// of any finds it, whatever lies between it and the reader. (Woken, the
/// nearest node before `s` that would take it alone missed a reader
/// behind a closer one, its own placements between: a rest that read the
/// unit a claim before it then took kept it as its next unit, typeset
/// twice, the `TikZ` manual at -j16, an arrow tips table's first row.)
/// After the change and its count (`Engine::structure_changed`): a read
/// filed after this looks finds the count moved at its commit.
pub(crate) fn check_pullers(eng: &Engine, w: Option<&Worker>, s: &Node, except: Option<NodeId>) {
    let ps: Vec<(NodeId, u32)> = s.pullers.lock().clone();
    for (id, serial) in ps {
        if Some(id) == except || !live(eng, id, serial) {
            continue;
        }
        let x = eng.node(id);
        // (one passed over as no sibling of it stays passed over)
        if !read::SiblingParents::of(x).may_take(eng, s) {
            note_skipped(eng, x, serial, s.id);
            continue;
        }
        // (its reads answer as they did, but its claim holds it no more: another
        // took it over and gave it back before the run was asked for either. Left
        // so, the text was the claimer's and ran as its own too; amsldoc at -j16,
        // 1 build in 800, one the end check said it of. It runs, and claims, again)
        if x.state() == State::Clean && claim_lost(eng, x, s) {
            mark_stale(
                eng,
                w,
                x,
                Wake {
                    by: Some(s.id),
                    cause: Cause::Structure,
                    at_ns: eng.now_ns(),
                },
            );
            continue;
        }
        check_puller(eng, w, x, s.id);
    }
}

/// Whether sibling `s` stands within what `x` claims, and is not held by it.
fn claim_lost(eng: &Engine, x: &Node, s: &Node) -> bool {
    let Some(end) = x.claim_end.load(Ordering::Acquire).checked_sub(1).map(NodeId::from_raw) else {
        return false;
    };
    s.claimer() != Some(x.id)
        && read::on_one_layout(eng, || {
            let at = |n: NodeId| read::pos_of(eng, n);
            matches!((at(x.id), at(s.id), at(end)), (Some(x), Some(s), Some(end)) if x < s && s <= end)
        })
}

/// `x`, a run that read its siblings, asked again if it is not clean (its
/// commit or its next run checks, `sched::mark_stale`) or one of those
/// reads moved.
fn check_puller(eng: &Engine, w: Option<&Worker>, x: &Arc<Node>, by: NodeId) {
    if x.state() != State::Clean || !following_holds(eng, x) {
        mark_stale(
            eng,
            w,
            x,
            Wake {
                by: Some(by),
                cause: Cause::Structure,
                at_ns: eng.now_ns(),
            },
        );
    }
}

/// Whether `x`'s recorded reads of its siblings answer now as they did.
pub(crate) fn following_holds(eng: &Engine, x: &Node) -> bool {
    x.record().is_some_and(|r| {
        let mut at = None;
        r.reads.iter().all(|rd| match *rd.kind() {
            ReadKind::Following { i } => {
                let n = read::following_on(eng, x, i, &mut at);
                read::apply_path(eng, n.map(|n| read::text_value(eng, &n)), rd.path()) == rd.seen()
            }
            _ => true,
        })
    })
}

/// (debug) The runs a change passed over as no sibling of theirs
/// (`SiblingParents::may_take`) whose sibling reads answered otherwise
/// then, by engine, node and serial, with the node changed: another
/// change, a sibling's, asks each again, or a quiet point finds it so
/// still and fails (`assert_skipped_hold`).
#[cfg(debug_assertions)]
pub(crate) static SKIPPED: crate::lock::Mx<Option<Skipped>> = crate::lock::Mx::new(None);

/// (debug) `SKIPPED`'s map: (engine, node, serial) to the node changed.
#[cfg(debug_assertions)]
pub(crate) type Skipped = FxHashMap<(usize, NodeId, u32), NodeId>;

/// (debug) `x` passed over by a change of `s`, as no sibling of it: noted
/// if its sibling reads answer otherwise now (`SKIPPED`).
#[cfg_attr(not(debug_assertions), allow(unused_variables))]
fn note_skipped(eng: &Engine, x: &Node, serial: u32, s: NodeId) {
    #[cfg(debug_assertions)]
    if x.state() == State::Clean && !following_holds(eng, x) {
        SKIPPED
            .lock()
            .get_or_insert_with(FxHashMap::default)
            .insert((std::ptr::from_ref(eng) as usize, x.id, serial), s);
    }
}

/// (debug) At a quiet point: each run a change passed over as no sibling
/// of its own, its sibling reads answering otherwise then, answers as it
/// read now, or is no longer that run.
#[cfg(debug_assertions)]
pub(crate) fn assert_skipped_hold(eng: &Engine) {
    let me = std::ptr::from_ref(eng) as usize;
    let mine: Vec<((usize, NodeId, u32), NodeId)> = {
        let mut g = SKIPPED.lock();
        let Some(m) = g.as_mut() else {
            return;
        };
        let keys: Vec<_> = m.keys().filter(|k| k.0 == me).copied().collect();
        keys.into_iter().filter_map(|k| m.remove(&k).map(|s| (k, s))).collect()
    };
    for ((_, id, serial), s) in mine {
        let x = eng.node(id);
        assert!(
            !live(eng, id, serial) || x.state() != State::Clean || following_holds(eng, x),
            "node {} serial {serial}: a change of node {}, passed over as no sibling of it, moved its reads of its siblings",
            id.raw(),
            s.raw()
        );
    }
}

/// A node put on the line: the runs whose reads of their siblings passed
/// where it went checked (`check_pullers`), those filed with the node
/// before it, and that node if it is one. A read passes every node from
/// its reader on, so one that passed the new node's place passed the node
/// before it, or began there.
pub(crate) fn check_inserted(eng: &Engine, w: Option<&Worker>, n: &Node) {
    if n.state() == State::Gone || !eng.op(n.op()).sibling() {
        return;
    }
    let mut cur = Some(n.seg_hint());
    let mut upper = Some(n.pos_hint());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit != n.unit {
            return;
        }
        let prev = {
            let inner = seg.inner.read();
            let hi = upper.map_or(Unbounded, Excluded);
            inner.nodes.range((Unbounded, hi)).next_back().map(|(_, &id)| id)
        };
        if let Some(p) = prev {
            let pn = eng.node(p);
            for (id, serial) in pn.pullers.lock().clone() {
                let x = eng.node(id);
                if !live(eng, id, serial) {
                    continue;
                }
                if read::SiblingParents::of(x).may_take(eng, n) {
                    check_puller(eng, w, x, n.id);
                } else {
                    note_skipped(eng, x, serial, n.id);
                }
            }
            if read::SiblingParents::of(pn).may_take(eng, n)
                && pn
                    .record()
                    .is_some_and(|r| r.reads.iter().any(|rd| matches!(rd.kind(), ReadKind::Following { .. })))
            {
                check_puller(eng, w, pn, n.id);
            }
            return;
        }
        upper = None;
        cur = eng.order.prev(sid, seg.lo);
    }
}

/// `s`, or what holds it, has been moved: where it does not stand after its
/// claimer, up to that claim's end, no walk of the claimer's comes to it again, and
/// it is given back here. Where `s` was moved, the claimer runs again: what follows
/// it is other nodes now, which its reads do not say where they have the same text
/// (two blank lines). Moved itself, it does so in any case.
fn give_back_unreached(eng: &Engine, w: Option<&Worker>, moved: NodeId, s: &Arc<Node>, st: &mut CommitStats) {
    let Some(c) = s.claimer() else {
        return;
    };
    let cn = eng.node(c);
    let freed = {
        // (no walk of the claimer's meanwhile)
        let _walk = cn.claim_mx.lock();
        if s.claimer() != Some(c) {
            return;
        }
        let end = cn
            .claim_end
            .load(Ordering::Acquire)
            .checked_sub(1)
            .map(NodeId::from_raw);
        let reached = read::on_one_layout(eng, || {
            let at = |n: NodeId| read::pos_of(eng, n);
            matches!((at(c), at(s.id), end.and_then(at)), (Some(c), Some(s), Some(end)) if c < s && s <= end)
        });
        if reached {
            None
        } else {
            // (under the segment's lock, as `claim_walk` frees one)
            let freed = own_write(eng, s).map(|_lock| {
                s.claimer.store(0, Ordering::Release);
                eng.structure_changed();
                s.release()
            });
            // (its claim ends with the last it holds yet: its next walk frees to
            // there what that run claims no more)
            if end == Some(s.id) {
                let last = held_to(eng, cn, None).last().map_or(0, |x| x.id.raw() + 1);
                cn.claim_end.store(last, Ordering::Release);
            }
            freed
        }
    };
    if let Some(queue) = freed {
        file_effect(eng, w, s, None, st);
        check_pullers(eng, w, s, None);
        if queue {
            let wake = Wake {
                by: Some(c),
                cause: Cause::Structure,
                at_ns: eng.now_ns(),
            };
            enqueue(eng, w, s, wake);
        }
    }
    if c != moved && cn.state() != State::Gone {
        let wake = Wake {
            by: Some(s.id),
            cause: Cause::Structure,
            at_ns: eng.now_ns(),
        };
        mark_stale(eng, w, cn, wake);
    }
}

/// The nodes `m`'s claim holds: from it up to its claim's end
/// (`Node::claim_end`), those whose claimer it is.
fn held_by(eng: &Engine, m: &Node) -> Vec<Arc<Node>> {
    match m.claim_end.load(Ordering::Acquire).checked_sub(1).map(NodeId::from_raw) {
        Some(end) => held_to(eng, m, Some(end)),
        None => Vec::new(),
    }
}

/// The nodes `m` holds from where it stands to `end`, or to its unit's end.
fn held_to(eng: &Engine, m: &Node, end: Option<NodeId>) -> Vec<Arc<Node>> {
    let mut out = Vec::new();
    let mut cur = Some(m.seg_hint());
    let mut lower = Some(m.pos_hint());
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        if seg.unit != m.unit {
            break;
        }
        {
            let inner = seg.inner.read();
            for (_, id) in inner.nodes.range((lower.map_or(Unbounded, Excluded), Unbounded)) {
                let x = eng.node(*id);
                if x.claimer() == Some(m.id) {
                    out.push(x.clone());
                }
                if Some(*id) == end {
                    return out;
                }
            }
        }
        lower = None;
        cur = eng.order.next(sid, seg.lo);
    }
    out
}

/// Files a run's reads of its siblings (`Ctx::following`) with every node
/// they passed (`read::following_passed`), with its serial: a change of
/// one of those asks it again where its answer moved (`check_pullers`).
/// Filed before its commit reads the structure's count
/// (`Engine::struct_gen`): a change counted after that finds it filed.
fn file_pullers(eng: &Engine, node: &Node, serial: u32, reads: &[crate::node::ReadRec]) {
    let Some(i) = reads
        .iter()
        .filter_map(|r| match *r.kind() {
            ReadKind::Following { i } => Some(i),
            _ => None,
        })
        .max()
    else {
        return;
    };
    read::following_passed(eng, node, i, |n| {
        push_pruned(&mut n.pullers.lock(), (node.id, serial), |x| live(eng, x.0, x.1));
    });
}

/// Puts a built node on the line after `after` (a label in the gap, the
/// segment relabelled if the gap is closed), registers it in the segment
/// and files its predictions. Under the segment's write lock, which the
/// caller holds; `after` is in the segment.
pub(crate) fn place(
    eng: &Engine,
    seg: &Segment,
    inner: &mut Inner,
    after: NodeId,
    node: Arc<Node>,
    pred: Predicted,
) -> Arc<Node> {
    let p = match Segment::gap_after(inner, eng.node(after).pos_hint()) {
        Some(p) => p,
        None => {
            seg.relabel(inner, eng);
            Segment::gap_after(inner, eng.node(after).pos_hint()).expect("a gap after a relabel")
        }
    };
    node.seg.store(seg.id.0, Ordering::Release);
    node.pos.store(p.0, Ordering::Release);
    eng.nodes
        .set(usize::try_from(node.id.raw()).unwrap_or(usize::MAX), node.clone());
    inner.nodes.insert(p, node.id);
    eng.structure_changed();
    inner.holes += 1;
    inner.by_op.entry(node.op()).or_default().push(node.id);
    file_predicted(eng, seg, inner, &node, pred);
    log_placed(eng, &node, "after", after);
    node
}

/// (`PHITEX_WAKE_LOG`, profile) A placement: the node, its placer, anchor
/// and slot, its label, and the node it went after or before.
fn log_placed(eng: &Engine, node: &Node, how: &str, rel: NodeId) {
    if place_log() {
        eprintln!(
            "place-log: placed {} op {:?} parent {:?} anchor {:?} slot {} rank {} at {} {how} {} (at {:?})",
            node.id.raw(),
            node.op(),
            node.parent.map(NodeId::raw),
            node.anchor().map(NodeId::raw),
            node.slot(),
            node.rank(),
            node.pos_hint().0,
            rel.raw(),
            eng.placed_node(rel).map(|r| r.pos_hint().0)
        );
    }
    if crate::obs::enabled() && crate::sched::wake_log() {
        elog!(
            "placed: node {} op {:?} parent {:?} anchor {:?} slot {} at {:?} {how} {} (at {:?})",
            node.id.raw(),
            node.op(),
            node.parent.map(NodeId::raw),
            node.anchor().map(NodeId::raw),
            node.slot(),
            node.pos_hint().0,
            rel.raw(),
            eng.placed_node(rel).map(|r| r.pos_hint().0)
        );
    }
}

/// `DEFUSE_PLACE_LOG=1`: every placement, every check of a kept placement
/// after another node, and every relocation printed to stderr, in any
/// build (`place-log:` lines): where a node stands and who put it there,
/// for a wrong order that shows only at many threads, where the observe
/// build's timing hides it.
pub(crate) fn place_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DEFUSE_PLACE_LOG").is_some())
}

/// A placement made outside its placer's segment, after the lock: its
/// index, the node it goes after, the node it goes before if any (a
/// continuation replacing another), the node.
/// (No prediction: a relocation of a node kept, `relocate`.)
type Deferred = (usize, NodeId, Option<NodeId>, Arc<Node>, Option<Predicted>);

/// `Engine::insert_placed`'s placement: right after node `beside`, its
/// placements and what stands under it (`attached_end`: the nodes others
/// placed after it), before the next of its placer's; or (`after`
/// false) right before it. None when `beside` is gone.
pub(crate) fn place_beside(
    eng: &Engine,
    beside: NodeId,
    after: bool,
    node: Arc<Node>,
    pred: Predicted,
) -> Option<Arc<Node>> {
    let start = if after { subtree_end(eng, beside) } else { beside };
    let sn = eng.node(start);
    let mut tries = 0;
    loop {
        let (seg, mut inner) = own_write(eng, sn)?;
        if Segment::needs_split(&inner) {
            let sid = SegId(u32::try_from(eng.segs.reserve()).expect("segment ids"));
            seg.split(&mut inner, eng, sid);
            continue;
        }
        if !seg.has_room(&inner, 1) && (tries < crate::order::ROOM_TRIES || !seg.can_place(&inner)) {
            drop(inner);
            tries += 1;
            assert!(tries <= 2 * crate::order::ROOM_TRIES, "no room after rebalances");
            eng.order.rebalance(eng, seg.id, 1);
            continue;
        }
        if after {
            let end = attached_end(eng, &inner, beside, start);
            return Some(place(eng, seg, &mut inner, end, node, pred));
        }
        return Some(place_before(eng, seg, &mut inner, beside, node, pred));
    }
}

/// Edits the placements its placer's last run made (`Engine::insert_placed`,
/// `remove_placed`): the record is the same run's with `f` applied to its
/// list, so the placer's next run matches what a client placed beside its
/// placements as its own (`match_placements`).
pub(crate) fn edit_placed(eng: &Engine, placer: NodeId, f: impl FnOnce(&mut Vec<NodeId>)) {
    let p = eng.node(placer);
    let mut last = p.last.lock();
    let Some(r) = last.as_ref() else {
        return;
    };
    let mut placed = r.placed.clone();
    f(&mut placed);
    *last = Some(Arc::new(RunRecord {
        serial: r.serial,
        output: r.output,
        defs: r.defs.clone(),
        contribs: r.contribs.clone(),
        reads: r.reads.clone(),
        sources: r.sources.clone(),
        placed,
        claim: r.claim,
        claim_all: r.claim_all,
        effect: r.effect,
        provisional: r.provisional,
        state: r.state,
        waits: r.waits.clone(),
        scope_gen: r.scope_gen,
        moves_gen: r.moves_gen,
        text: r.text.clone(),
        told: r.told,
    }));
}

/// `place`, before `before` (a node of the segment) instead of after one.
fn place_before(
    eng: &Engine,
    seg: &Segment,
    inner: &mut Inner,
    before: NodeId,
    node: Arc<Node>,
    pred: Predicted,
) -> Arc<Node> {
    let p = match seg.gap_before(inner, eng.node(before).pos_hint()) {
        Some(p) => p,
        None => {
            seg.relabel(inner, eng);
            seg.gap_before(inner, eng.node(before).pos_hint())
                .expect("a gap after a relabel")
        }
    };
    node.seg.store(seg.id.0, Ordering::Release);
    node.pos.store(p.0, Ordering::Release);
    eng.nodes
        .set(usize::try_from(node.id.raw()).unwrap_or(usize::MAX), node.clone());
    inner.nodes.insert(p, node.id);
    eng.structure_changed();
    inner.holes += 1;
    inner.by_op.entry(node.op()).or_default().push(node.id);
    file_predicted(eng, seg, inner, &node, pred);
    log_placed(eng, &node, "before", before);
    node
}

/// `place_before` under `before`'s segment's lock; after `at` and its
/// placements where `before` is gone.
fn place_before_node(eng: &Engine, before: NodeId, at: NodeId, node: Arc<Node>, pred: Predicted) -> Arc<Node> {
    let bn = eng.node(before);
    let mut tries = 0;
    loop {
        let Some((seg, mut inner)) = own_write(eng, bn) else {
            return place_after(eng, at, node, pred);
        };
        if Segment::needs_split(&inner) {
            let sid = SegId(u32::try_from(eng.segs.reserve()).expect("segment ids"));
            seg.split(&mut inner, eng, sid);
            continue;
        }
        if !seg.has_room(&inner, 1) && (tries < crate::order::ROOM_TRIES || !seg.can_place(&inner)) {
            drop(inner);
            tries += 1;
            assert!(tries <= 2 * crate::order::ROOM_TRIES, "no room after rebalances");
            eng.order.rebalance(eng, seg.id, 1);
            continue;
        }
        return place_before(eng, seg, &mut inner, before, node, pred);
    }
}

/// `place` after node `at` and its placements, under their segment's lock.
pub(crate) fn place_after(eng: &Engine, at: NodeId, node: Arc<Node>, pred: Predicted) -> Arc<Node> {
    place_at_end(eng, at, subtree_end(eng, at), node, pred)
}

/// `place` after node `at` and its children, before its continuation.
fn place_after_children(eng: &Engine, at: NodeId, node: Arc<Node>, pred: Predicted) -> Arc<Node> {
    place_at_end(eng, at, children_end(eng, at).0, node, pred)
}

fn place_at_end(eng: &Engine, at: NodeId, end: NodeId, node: Arc<Node>, pred: Predicted) -> Arc<Node> {
    let endn = eng.node(end);
    let mut tries = 0;
    loop {
        if let Some((seg, mut inner)) = own_write(eng, endn) {
            if Segment::needs_split(&inner) {
                let sid = SegId(u32::try_from(eng.segs.reserve()).expect("segment ids"));
                seg.split(&mut inner, eng, sid);
                continue;
            }
            if !seg.has_room(&inner, 1) && (tries < crate::order::ROOM_TRIES || !seg.can_place(&inner)) {
                drop(inner);
                tries += 1;
                assert!(tries <= 2 * crate::order::ROOM_TRIES, "no room after rebalances");
                eng.order.rebalance(eng, seg.id, 1);
                continue;
            }
            let end = match node.parent {
                Some(p) if node.slot() == 2 => attached_end(eng, &inner, p, end),
                _ if node.slot() == 1 => ranked_end(eng, &inner, at, end, node.rank(), None),
                _ => end,
            };
            return place(eng, seg, &mut inner, end, node, pred);
        }
        // the node is gone: after its parent, or at the unit's end
        return match endn.parent.or(node.parent) {
            Some(p) if p != at => place_after(eng, p, node, pred),
            _ => eng.push_node(node, pred),
        };
    }
}

/// A run's placements as its last run made them (`placed`, by `me`):
/// what a run of a relocated node that published nothing new
/// (`Ctx::unchanged`) places, so its commit checks them where it stands
/// now. Those gone or never placed are left out, as they were.
fn replay_placements(eng: &Engine, me: NodeId, placed: &[NodeId], ranks: &mut Vec<u64>) -> Vec<Placement> {
    let mut out: Vec<Placement> = Vec::with_capacity(placed.len());
    let mut at: Vec<(NodeId, usize)> = Vec::with_capacity(placed.len());
    for &c in placed {
        let Some(cn) = eng.placed_node(c) else {
            continue;
        };
        if cn.state() == State::Gone {
            continue;
        }
        let (op, args) = (cn.op(), cn.args().to_vec());
        let x = match (cn.slot(), cn.anchor()) {
            (0, _) => Placement::Child(op, args),
            (2, _) => Placement::Follow(op, args),
            (_, Some(a)) => match at.iter().find(|x| x.0 == a) {
                Some(&(_, j)) => Placement::FollowAfterPlaced(j, op, args),
                None => Placement::FollowAfter(a, op, args),
            },
            (_, None) => Placement::FollowAfter(me, op, args),
        };
        at.push((c, out.len()));
        ranks.push(cn.rank());
        out.push(x);
    }
    out
}

/// Where a relocated node goes (`relocate`), as a node made anew there
/// would: after a node and its children (`Ctx::follow_after`), after a
/// node and its placements, or before a node (a continuation's place it
/// takes; after the second where that one is gone).
#[derive(Clone, Copy)]
pub(crate) enum Target {
    AfterChildren(NodeId),
    After(NodeId),
    Before(NodeId, NodeId),
}

/// A walk's note of the fields it goes from its node's label for
/// (`Node::walking`): made under the lock that files them (a commit's), or
/// as they are taken (`flush_unwalked`), and taken off when its walks are
/// done or it ends early. Such a walk starts where the node stands when it
/// goes; a relocation lifting the node before then walks the note's fields
/// from the label it leaves, where they changed (`lift`): else the readers
/// between the two labels kept what the node no longer defined there
/// (layout_d at -j4: a page's finisher landed before a paragraph, its run
/// there took its \@currlist back and it was lifted again before that
/// walk went, which then started past the paragraph; the paragraph's
/// append stood on the value taken back, its floats listed twice,
/// "Float(s) lost").
struct Walking<'a> {
    node: &'a Node,
    token: u64,
}

/// In a token of `Node::walking`: the field's range readers are to be asked,
/// not those of its definition.
const OF_RANGES: u64 = 1 << 63;

/// What the walks under way of `n` go for, taken: the fields of its
/// definitions, and those of its contributions.
fn take_walking(n: &Node) -> (Vec<Field>, Vec<Field>) {
    let all = std::mem::take(&mut *n.walking.lock());
    let of = |ranges: bool| {
        all.iter()
            .filter(|x| (x.1 & OF_RANGES != 0) == ranges)
            .map(|x| x.0)
            .collect()
    };
    (of(false), of(true))
}

/// `more`, those not in `fs` yet, after them.
fn add_missing(fs: &mut Vec<Field>, more: Vec<Field>) {
    if more.is_empty() {
        return;
    }
    let mut had: FxHashSet<Field> = fs.iter().copied().collect();
    fs.extend(more.into_iter().filter(|&f| had.insert(f)));
}

impl<'a> Walking<'a> {
    fn new(node: &'a Node) -> Walking<'a> {
        static TOKENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Walking {
            node,
            token: TOKENS.fetch_add(1, Ordering::Relaxed),
        }
    }

    fn add(&self, fs: impl Iterator<Item = Field>) {
        let mut fs = fs.peekable();
        if fs.peek().is_some() {
            self.node.walking.lock().extend(fs.map(|f| (f, self.token)));
        }
    }

    /// The fields whose range readers it is to ask (`reask_ranges`).
    fn add_ranges(&self, fs: impl Iterator<Item = Field>) {
        let mut fs = fs.peekable();
        if fs.peek().is_some() {
            self.node.walking.lock().extend(fs.map(|f| (f, self.token | OF_RANGES)));
        }
    }
}

impl Drop for Walking<'_> {
    fn drop(&mut self) {
        let mut v = self.node.walking.lock();
        if !v.is_empty() {
            v.retain(|x| x.1 & !OF_RANGES != self.token);
        }
    }
}

/// A place on the line by the nodes just before and just after it, each with
/// its count of moves then (`Node::lifts`): labels change and segments split,
/// but a node stands where it stood beside a neighbour that has not moved.
#[derive(Clone, Copy, Default)]
struct Beside {
    before: Option<(NodeId, u64)>,
    after: Option<(NodeId, u64)>,
}

impl Beside {
    /// The place of label `at` in a segment (`inner`, its lock held), beside
    /// the node standing there (`own`), or just after it.
    fn of(eng: &Engine, inner: &Inner, at: Pos, own: bool) -> Beside {
        let to = if own { Excluded(at) } else { Included(at) };
        let with = |n: &NodeId| (*n, eng.node(*n).lifts.load(Ordering::Acquire));
        Beside {
            before: inner.nodes.range((Unbounded, to)).next_back().map(|x| with(x.1)),
            after: inner.nodes.range((Excluded(at), Unbounded)).next().map(|x| with(x.1)),
        }
    }

    /// Its neighbour still there, and whether that is the one after it.
    fn stays(&self, eng: &Engine) -> Option<(NodeId, bool)> {
        let there = |x: Option<(NodeId, u64)>| {
            x.filter(|&(n, k)| {
                eng.placed_node(n)
                    .is_some_and(|m| m.state() != State::Gone && m.lifts.load(Ordering::Acquire) == k)
            })
        };
        there(self.before)
            .map(|x| (x.0, false))
            .or_else(|| there(self.after).map(|x| (x.0, true)))
    }
}

/// What a relocated node left at its old label (`lift`): the label and
/// segment, the fields it defined and contributed to there, its brackets,
/// others' reads anchored at it (filed again where it lands), the `next`
/// and range readers bounded by it, and whether it had not committed.
struct Left {
    pos: Pos,
    seg: SegId,
    /// The nodes it stood right after and right before in its segment
    /// (none: it was the segment's first, or last), and the segment's
    /// count of label moves then (`Segment::moved`): its old label names
    /// its place only while the segment's labels have not moved
    /// (`old_place`).
    beside: Beside,
    moves: u64,
    defs: Vec<Field>,
    /// The fields its last commit changed there and left unwalked
    /// (`Node::unwalked`): walked from the old label, where they changed.
    unwalked: Vec<Field>,
    /// The walks that had stopped at it there (`Node::stopped`).
    stopped: Vec<(Field, u16)>,
    contribs: Vec<Field>,
    brackets: Option<Brackets>,
    readers: Vec<(Field, Reader)>,
    stops: Vec<(Field, RangeKey, RangeReader)>,
    hole: bool,
}

/// Relocates `k`, a placement of `placer`'s kept by its (op, args) whose
/// place moved (docs/spec-continuations.md §2.3): its id, record and own
/// placements are kept. The nodes that go: `k` and every node that stands
/// under it (placed by it or by its placements, or placed after it or
/// after one of those by another node: `follow_after`), after it in their
/// order, wherever the move goes: a subtree left behind where `k` moved
/// back stood after the nodes between its old and its new place, and a
/// node placed after `k` meanwhile went after `k`'s children there
/// (`children_end`), past those nodes (numerica at -j4: a page's
/// finisher after its piece's next pages). Each is lifted from its old
/// label (`lift`: its definitions, contributions, brackets taken out
/// there), put at the new one with its record's definitions filed as
/// predictions and its brackets (`land`), then the readers at the new
/// place whose answer moved are re-asked, then those at the old place
/// (whose walk stops at the new definitions where it reaches them: a
/// reader past the new place sees the same), and it is marked to run
/// again, its reads checked where it stands. A node whose claim holds a
/// sibling that would stand before it gives its claim back first: its run
/// takes it again from the new place. False when it stayed (its place
/// gone with its placer, or the place inside its own subtree).
///
/// A node others placed under `k` goes only while it still stands under
/// `k` when it is lifted, read under its segment's lock: its own placer
/// may have placed it under another node since the subtree was listed,
/// storing its new anchor before it moved it, and its place is that
/// placer's. Taken along, it stood under `k` again with an anchor
/// elsewhere, and nothing asked its placer again: deck2 at -j8, 1 build
/// in 4, a frame's continuation moved by its placer took a page's
/// finisher the page loop had just moved back to the piece its page
/// ends at, and the finisher stood past that frame's later pieces, its
/// slides out of order in the PDF
/// (`relocate::a_node_its_placer_moved_while_another_move_listed_it_stays_where_its_placer_put_it`).
///
/// **Waiting.** A move has one node off the line at a time, and while it has it waits
/// for no other that is off the line, but the one this node is placed by: those waits
/// go up the tree of anchors, and never round. (Two moves of one tree each held what
/// the other's was to go after, for ever: acm at -j16 with waits, two workers at one
/// tree of finishers, 1 build in some hundreds.) A node whose neighbour is off the
/// line goes where it would without it (`land`); after the move, with none lifted,
/// one that stands before the node it is placed by goes after that. This ends: only a
/// node below the one a move is of is put down so, by that move alone, so each such
/// round is one lower in the tree; and the lower waits for the higher.
pub(crate) fn relocate(
    eng: &Engine,
    w: Option<&Worker>,
    placer: NodeId,
    k: &Arc<Node>,
    to: Target,
    moving: &FxHashSet<NodeId>,
    st: &mut CommitStats,
) -> bool {
    relocate_under(eng, w, placer, k, to, moving, None, st)
}

/// `relocate`; `under`: while `k` stands under that node, looked at as it is lifted.
#[allow(clippy::too_many_arguments)]
fn relocate_under(
    eng: &Engine,
    w: Option<&Worker>,
    placer: NodeId,
    k: &Arc<Node>,
    to: Target,
    moving: &FxHashSet<NodeId>,
    under: Option<NodeId>,
    st: &mut CommitStats,
) -> bool {
    let mut astray = Vec::new();
    let moved = relocate_once(eng, w, placer, k, to, moving, under, &mut astray, st);
    // (those put down without the node they were to follow, `land`: where one stands
    // before the node it is placed by now, it goes after it. That node is waited
    // for with none lifted)
    for m in astray {
        let Some(an) = m.anchor() else { continue };
        drop(own_write(eng, eng.node(an)));
        let astray = read::on_one_layout(eng, || {
            let at = |n: &Node| (n.state() != State::Gone).then(|| n.pos_hint());
            matches!((at(&m), at(eng.node(an))), (Some(m), Some(a)) if m < a)
        });
        if astray && m.anchor() == Some(an) {
            let to = if m.slot() == 1 {
                Target::AfterChildren(an)
            } else {
                Target::After(an)
            };
            let by = m.parent.unwrap_or(placer);
            relocate_under(eng, w, by, &m, to, &FxHashSet::default(), Some(an), st);
        }
    }
    moved
}

#[allow(clippy::too_many_arguments)]
fn relocate_once(
    eng: &Engine,
    w: Option<&Worker>,
    placer: NodeId,
    k: &Arc<Node>,
    to: Target,
    moving: &FxHashSet<NodeId>,
    under: Option<NodeId>,
    astray: &mut Vec<Arc<Node>>,
    st: &mut CommitStats,
) -> bool {
    // its subtree, as it stands
    let mut sub: Vec<NodeId> = Vec::new();
    let mut skip: FxHashSet<NodeId> = FxHashSet::default();
    skip.insert(k.id);
    let mut todo = vec![k.id];
    while let Some(x) = todo.pop() {
        let Some(r) = eng.node(x).run_record() else {
            continue;
        };
        for &c in &r.placed {
            let Some(cn) = eng.placed_node(c) else {
                continue;
            };
            if cn.state() == State::Gone || cn.pos_hint() == Pos(0) || !skip.insert(c) {
                continue;
            }
            sub.push(c);
            todo.push(c);
        }
    }
    // (and its placer's other placements about to move: they are no part
    // of what it goes after)
    skip.extend(moving.iter().copied());
    // (and what others placed after it or under it: the nodes after it
    // whose anchor chain reaches it, as they stand in its segment, but
    // for those about to move)
    // (each goes only while it still stands under it when lifted: its
    // placer may place it elsewhere meanwhile, `lift`)
    let mut under_k: FxHashSet<NodeId> = FxHashSet::default();
    if let Some(seg) = eng.seg_for_pos(k.pos_hint()) {
        let inner = seg.inner.read();
        for (_, &x) in inner.nodes.range((Excluded(k.pos_hint()), Unbounded)) {
            let Some(xn) = eng.placed_node(x) else {
                continue;
            };
            if xn.state() == State::Gone || xn.pos_hint() == Pos(0) {
                continue;
            }
            if slot_under(eng, x, k.id).is_none() {
                break;
            }
            if skip.insert(x) {
                sub.push(x);
                under_k.insert(x);
            }
        }
    }
    // where it goes: after `end`, or before `before`
    let end_of = || {
        read::on_one_layout(eng, || match to {
            Target::AfterChildren(at) => children_end_skip(eng, at, Some(&skip)).0,
            Target::After(at) | Target::Before(_, at) => subtree_end_skip(eng, at, Some(&skip)),
        })
    };
    // (the end, and how often it had been lifted as it was that)
    let end_now = || loop {
        let end = end_of();
        let lifts = eng.node(end).lifts.load(Ordering::SeqCst);
        if end_of() == end {
            return (end, Some(lifts));
        }
    };
    let ((end, lifts), before) = match to {
        Target::Before(b, at)
            if !skip.contains(&b)
                && eng
                    .placed_node(b)
                    .is_some_and(|bn| bn.state() != State::Gone && bn.pos_hint() != Pos(0)) =>
        {
            ((at, None), Some(b))
        }
        _ => (end_now(), None),
    };
    if skip.contains(&end) || eng.placed_node(end).is_none() {
        return false;
    }
    let lim = before.map_or_else(|| eng.node(end).pos_hint(), |b| eng.node(b).pos_hint());
    let mut movers: Vec<Arc<Node>> = vec![k.clone()];
    let mut rest: Vec<Arc<Node>> = sub.iter().map(|&c| eng.node(c).clone()).collect();
    // (each label read once, as above: a rebalance elsewhere may move one
    // during the sort)
    rest.sort_by_cached_key(|c| c.pos_hint());
    movers.extend(rest);
    let (lo, mut hi) = (k.pos_hint().min(lim), k.pos_hint().max(lim));
    let mut prev = (end, lifts);
    let mut first = true;
    let mut landed: Vec<Arc<Node>> = Vec::with_capacity(movers.len());
    for m in movers {
        if let Some(h) = eng.move_hook.get() {
            h("held", placer, m.id);
        }
        if m.id != k.id
            && let Some(h) = eng.move_hook.get()
        {
            h("lift", placer, m.id);
        }
        // (moved on, it gives back what it holds first: each walk of its claims
        // begins where it stands, and would never come to a sibling left before
        // it. Whatever its record says, for a run claims before it commits; and no
        // run of it claims between this look and the lift, `Node::claim_mx`. A
        // page's finisher, whose routine on a page still to change ended in a fatal
        // error and claimed the rest of the text, was moved into that: what stood
        // before it was held to the end, and after, by a node gone since. acm at
        // -j16 on starts, 1 build in 16000, its text after a heading missing)
        let claims = loop {
            let walk = m.claim_mx.lock();
            let on = || {
                read::on_one_layout(eng, || {
                    let to = before.filter(|_| first).unwrap_or(end);
                    m.pos_hint() < eng.node(to).pos_hint()
                })
            };
            if m.claim_end.load(Ordering::Acquire) == 0 || !on() {
                break walk;
            }
            drop(walk);
            apply_claim(eng, w, &m, 0);
        };
        // (what it holds, where it stands now: moved past a reader, each
        // is held before that reader or no more, `Node::held_before`)
        let held = held_by(eng, &m);
        let stands_under = if m.id == k.id {
            under
        } else {
            under_k.contains(&m.id).then_some(k.id)
        };
        let left = lift(eng, &m, stands_under);
        drop(claims);
        let Some(left) = left else {
            if m.id == k.id && under.is_some() {
                return false;
            }
            continue;
        };
        if let Some(h) = eng.move_hook.get() {
            h("land", placer, m.id);
        }
        hi = hi.max(left.pos);
        let parent = if first && m.slot() == 2 && before.is_none() {
            m.parent
        } else {
            None
        };
        // (a ranked one after a node: past the lower ranks there)
        let ranked = match to {
            Target::AfterChildren(at) if first && m.slot() == 1 && m.rank() > 0 => Some((at, m.rank())),
            _ => None,
        };
        let instead = || {
            let on = |n: &&Arc<Node>| n.state() != State::Gone && n.pos_hint() != Pos(0);
            landed.iter().rev().find(on).map_or_else(end_now, |n| (n.id, None))
        };
        let place = land(
            eng,
            &m,
            prev,
            if first { before } else { None },
            &instead,
            (parent, ranked),
            &skip,
            left.hole,
        );
        #[cfg(debug_assertions)]
        LIFTED.set(None);
        let Some(((npos, nseg, defs, b), elsewhere)) = place else {
            // (its place gone with its placer: it goes with it, its old
            // place's readers asked again, and its placements with it,
            // from the record it had: one cleared first left them on the
            // line with no placer, a finisher's page writers at -j16,
            // note-intermittents §2; what its last commit left unwalked
            // walked first, from where it stood)
            flush_unwalked(eng, w, &m, st);
            m.set_state(State::Gone);
            let rec = m.last.lock().take();
            *m.prior.lock() = None;
            lifted_walks(eng, w, &m, left, st);
            unfile_placed(eng, w, rec.as_deref());
            // (a node removed claims nothing: what it holds goes back)
            release_leaving(eng, w, &m);
            check_pullers(eng, w, &m, None);
            continue;
        };
        if elsewhere && !first {
            astray.push(m.clone());
        }
        first = false;
        prev = (m.id, None);
        // (the fields read at it are in the set of the segment it stands
        // in now: filed by `land`)
        // the new place first: a walk from the old label stops at it
        for d in &defs {
            if let Some(c) = d.rel {
                settle_rel(eng, d.f, m.id, c);
            }
        }
        for d in &defs {
            reask(eng, w, d.f, npos, nseg, m.id, st);
        }
        if b.closes > 0 || b.opens > 0 {
            reask_after_effect(eng, w, &m, npos, Brackets::default(), b, st);
        }
        // then the old place
        lifted_walks(eng, w, &m, left, st);
        // (what a claim holds stands after it, up to its end: this one, where a
        // claim holds it, and what its own did, looked at where it has landed.
        // Where it was to land is where the node it goes after stands, and that
        // one may be on the move itself as the look above is made)
        for h in held.iter().chain([&m]) {
            give_back_unreached(eng, w, m.id, h, st);
        }
        // (the runs that read their siblings over it where it stood, and
        // over where it stands now)
        check_pullers(eng, w, &m, None);
        check_inserted(eng, w, &m);
        for h in &held {
            check_pullers(eng, w, h, None);
        }
        hi = hi.max(npos);
        landed.push(m);
    }
    if let Some(h) = eng.move_hook.get() {
        h("done", placer, k.id);
    }
    if landed.is_empty() {
        return false;
    }
    // (range readers bounded by a node that moved now reach anywhere
    // between its two labels)
    eng.ranges
        .widen_over(Pos(lo.0.saturating_sub(1)), Pos(hi.0.saturating_add(1)));
    // each runs again where it stands, in their order (the ready heap
    // takes the first queued first among equal keys, `sched::Ready`)
    eng.moves_gen.fetch_add(1, Ordering::AcqRel);
    for m in &landed {
        m.moved.store(true, Ordering::Release);
        // (a parked state rests on reads at the old place)
        if m.record().is_some_and(|r| r.state.is_some()) {
            m.state_stale.store(true, Ordering::Release);
        }
        let wake = Wake {
            by: Some(placer),
            cause: Cause::Created { by: Some(placer) },
            at_ns: eng.now_ns(),
        };
        if m.state() == State::Clean && m.cas_state(State::Clean, State::Dirty) {
            enqueue(eng, w, m, wake);
        } else {
            // (one queued already is queued again at its new label: its
            // entry keyed by the old label ran it after the nodes between
            // the two, each reading its definitions before it ran there;
            // the stale entry finds it run, `sched::work`. Grail's cold
            // build at -j1: a page's routine moved to the piece it now
            // fires in ran ~170 ms after the pieces past that one, which
            // held at the frontier on its definitions, 331 holds in a
            // pass, mc 79156)
            let queued = m.state() == State::Dirty;
            mark_dirty(eng, w, m, wake);
            if queued {
                crate::sched::requeue(eng, w, m);
            }
        }
    }
    if place_log() {
        eprintln!(
            "place-log: relocated {} op {:?} by {} with {} of its subtree, after {} (at {})",
            k.id.raw(),
            k.op(),
            placer.raw(),
            landed.len() - 1,
            end.raw(),
            k.pos_hint().0
        );
    }
    if crate::obs::enabled() && crate::sched::wake_log() {
        elog!(
            "relocated: node {} op {:?} by {} with {} of its subtree, after {} (at {:?})",
            k.id.raw(),
            k.op(),
            placer.raw(),
            landed.len() - 1,
            end.raw(),
            k.pos_hint().0
        );
    }
    true
}

/// The walks from a relocated node's old label (`relocate`): the readers
/// anchored at it there (filed again where it landed), those after its
/// brackets, definitions and contributions there, the `next`s and ranges
/// it bounded, the walks that stopped at it while it had not committed.
fn lifted_walks(eng: &Engine, w: Option<&Worker>, m: &Arc<Node>, left: Left, st: &mut CommitStats) {
    let (pos, seg) = old_place(eng, &left);
    for &f in &left.defs {
        if walk_trace(eng, f) {
            elog!(
                "walk-trace: lifted node {} from {} seg {} (lifted at {} seg {}) hole {}",
                m.id.raw(),
                pos.0,
                seg.0,
                left.pos.0,
                left.seg.0,
                left.hole
            );
        }
    }
    {
        let _memo = read::WalkMemo::new();
        for (f, r) in &left.readers {
            reask_reader(eng, w, *f, r, Some(m.id), st);
        }
    }
    if let Some(old) = left.brackets {
        reask_after_effect_at(eng, w, m, pos, old, Brackets::default(), st);
    }
    // (each from where the place is as it goes: these walks take long, tens of
    // ms after a page's finisher, and the segment splits meanwhile)
    for &f in &left.defs {
        reask_left(eng, w, f, &left, None, m.op(), 0, st);
    }
    for &f in left.unwalked.iter().filter(|f| !left.defs.contains(f)) {
        reask_left(eng, w, f, &left, None, m.op(), 0, st);
    }
    for &f in &left.contribs {
        reask_ranges_at(eng, w, f, &left, m.id, st);
    }
    for &(f, level) in &left.stopped {
        reask_left(eng, w, f, &left, None, m.op(), level, st);
    }
    reask_stops(eng, w, left.stops, m.id, st);
    if left.hole {
        wake_waiters(eng, w, m, st);
    }
}

/// `reask_from` from the place a node left, `by` told as the cause where it
/// went for good.
#[allow(clippy::too_many_arguments)]
fn reask_left(
    eng: &Engine,
    w: Option<&Worker>,
    f: Field,
    left: &Left,
    by: Option<NodeId>,
    op: OpId,
    level: u16,
    st: &mut CommitStats,
) {
    let (pos, seg) = old_place(eng, left);
    reask_on(eng, w, f, pos, seg, by, Some(op), level, None, left.beside, st);
}

/// Where a lifted node's place is now, as the walks from it start: its
/// old label while its segment's labels have not moved since the lift;
/// else just after the node it stood after there, at that node's label
/// now (a relabel renumbers every node but leaves a free label as it
/// was: the moved node's landing in its own segment relabelled it, its
/// old label fell after nodes that had stood after it, and the walk from
/// there passed over their readers: cleanthesis at -j4, a page's
/// finisher kept the page number a later page's finisher, landed ahead
/// of it before, had given it); else just before the node it stood
/// before; else (both gone, or it stood alone) the segment's start.
fn old_place(eng: &Engine, left: &Left) -> (Pos, SegId) {
    let seg = eng.seg(left.seg);
    if seg.moved.load(Ordering::Acquire) == left.moves {
        return (left.pos, left.seg);
    }
    // (by the node before it while that has not moved, else just before the
    // one after it)
    if let Some((n, after)) = left.beside.stays(eng)
        && let Some((p, s)) = stands_at(eng, n)
    {
        return (Pos(p.0.saturating_sub(u64::from(after))), s);
    }
    (Pos(seg.lo.0.saturating_sub(1)), left.seg)
}

#[cfg(debug_assertions)]
thread_local! {
    /// The node this thread's move has off the line (`relocate`, Waiting).
    static LIFTED: std::cell::Cell<Option<NodeId>> = const { std::cell::Cell::new(None) };
}

/// Where a node that others move stands ([`own_look`]).
enum Own<'a> {
    On(&'a Arc<Segment>, crate::lock::RWriteGuard<'a, Inner>),
    /// Lifted, to land elsewhere.
    Off,
    Gone,
}

/// [`own_write`], but for a node off the line now, which it does not wait for.
fn own_look<'a>(eng: &'a Engine, node: &Node) -> Own<'a> {
    loop {
        if node.state() == State::Gone {
            return Own::Gone;
        }
        if node.pos_hint() == Pos(0) {
            return Own::Off;
        }
        let seg = eng.seg(node.seg_hint());
        let inner = seg.inner.write();
        if node.seg_hint() == seg.id && inner.nodes.get(&node.pos_hint()) == Some(&node.id) {
            return Own::On(seg, inner);
        }
    }
}

/// Takes a node off its label for `relocate`, under its segment's lock:
/// out of the segment's nodes and its operation's list, its definitions,
/// contributions and brackets taken out, others' readers anchored at it
/// taken (its own go: it runs again), the `next` readers stopped at it
/// and the range readers bounded by it taken. Its label is 0 until it
/// lands (`land`): no other placement goes after it meanwhile. Its record
/// stays. With `under`, none when its anchor chain no longer reaches that
/// node, read under the lock: it is not lifted.
fn lift(eng: &Engine, m: &Arc<Node>, under: Option<NodeId>) -> Option<Left> {
    let (seg, mut inner) = own_write(eng, m)?;
    // (one that goes with a node another placed it under: not when its
    // placer placed it under another since, `relocate`)
    if under.is_some_and(|k| sib_under(eng, m.id, k).is_none()) {
        return None;
    }
    let pos = m.pos_hint();
    let hole = m.is_hole();
    let rec = m.record();
    // (others' readers at it, asked again at its old place once it lands:
    // they stay with it, found through its foreign readers and witnesses
    // where it lands, `guard::readers_at`)
    let mut readers: Vec<(Field, Reader)> = Vec::new();
    crate::guard::readers_at(eng, m.id, None, &mut |f, r| {
        if r.node() != m.id && live(eng, r.node(), r.serial) {
            readers.push((f, r));
        }
    });
    let beside = Beside::of(eng, &inner, pos, true);
    #[cfg(debug_assertions)]
    LIFTED.set(Some(m.id));
    m.lifts.fetch_add(1, Ordering::AcqRel);
    // (it may be committing now: a reader that commit asked, and that has run
    // since, is asked again by this move for what it gave there,
    // `sched::asked_before`. Taken for the commit's own second re-ask, the
    // text before which a page's finisher stood for a moment kept the
    // definitions of its routine: acm at -j16 on starts, 1 build in 22000)
    m.restated.fetch_add(1, Ordering::AcqRel);
    let moves = seg.moved.load(Ordering::Acquire);
    inner.nodes.remove(&pos);
    eng.structure_changed();
    if hole {
        inner.holes = inner.holes.saturating_sub(1);
    }
    if let Some(v) = inner.by_op.get_mut(&m.op()) {
        v.retain(|&n| n != m.id);
    }
    let brackets = if m.has_brackets.load(Ordering::Acquire) {
        file_brackets(eng, &mut inner, m, pos, Brackets::default())
    } else {
        None
    };
    let mut stops = take_stops(&mut inner, m.id);
    stops.append(&mut std::mem::take(&mut *m.bounded.lock()));
    let mut defs = Vec::new();
    let mut contribs = Vec::new();
    let mut ix = IndexOps::default();
    if let Some(r) = &rec {
        for d in &r.defs {
            if let Some(mp) = inner.defs.get_mut(&d.f)
                && mp.get(&pos).is_some_and(|e| e.by == m.id)
            {
                mp.remove(&pos);
                defs.push(d.f);
                if mp.is_empty() {
                    inner.defs.remove(&d.f);
                    ix.defs_remove.push(d.f);
                }
            }
        }
        for (f, _) in &r.contribs {
            if let Some(mp) = inner.contribs.get_mut(f)
                && mp.remove(&pos).is_some()
            {
                contribs.push(*f);
                if mp.is_empty() {
                    ix.contribs_remove.push(*f);
                }
                inner.resum(eng, *f);
            }
        }
    }
    // (what its last commit, a stale run's, changed here and left
    // unwalked (`Node::unwalked`): taken under the lock that commit filed
    // them under, and walked from this label, where they changed. Left
    // with the node, they were walked from where it lands, and the
    // readers between its two labels kept what it no longer gives them:
    // layout_d at -j4, a page's finisher moved before a paragraph, its
    // run there withdrew its \@currlist unwalked, then moved after the
    // paragraph again; the paragraph's append stood on the withdrawn
    // value, its floats listed twice, "Float(s) lost")
    let mut unwalked = {
        let mut u = m.unwalked.lock();
        m.transient.store(false, Ordering::Release);
        std::mem::take(&mut *u)
    };
    // (and what a walk under way goes from here for, not gone yet:
    // `Walking`)
    let (walks, ranges) = take_walking(m);
    unwalked.extend(walks);
    unwalked.sort_unstable();
    unwalked.dedup();
    add_missing(&mut contribs, ranges);
    m.pos.store(0, Ordering::Release);
    // (the walks of others that stopped here, `stop_at`, go on from here:
    // taken now, its label gone first, so that one that stops at it from
    // now on is told, or stops where it lands and stays with it there. Taken
    // once it had landed, a walk that had just stopped at its new place went
    // on from the old one: a page's finisher moved back before a paragraph
    // while the finisher before both emptied \@currlist, and the paragraph's
    // append stood on the list from before that, its floats listed twice,
    // "Float(s) lost"; Grail at -j8 on starts, 1 build in 300. Those of a
    // node that has committed since and has yet to go on with them, the same.)
    let stopped = m.stopped.lock().take();
    for &f in defs.iter().chain(&contribs) {
        eng.bump(f);
    }
    ix.apply(eng, seg, &inner);
    let seg_id = seg.id;
    drop(inner);
    if eng.op(m.op()).read_back() {
        for &f in &defs {
            eng.ranges.mark_read_back(f);
        }
    }
    Some(Left {
        pos,
        seg: seg_id,
        beside,
        moves,
        defs,
        unwalked,
        stopped,
        contribs,
        brackets,
        readers,
        stops,
        hole,
    })
}

/// Where a node landed: its label and segment, the definitions filed, its brackets.
type Landed = (Pos, SegId, Vec<DefRec>, Brackets);

/// Puts a lifted node back on the line for `relocate`: before `before`,
/// or after `after` (a continuation of `attach`'s after what stands under
/// it there, `attached_end`, passing over `skip`), under that node's
/// segment's lock; its record's definitions filed as predictions there
/// (its record stays: its run diffs against it) and its brackets, its
/// last run's (none while a claim holds it). Its label and segment, the definitions filed, the
/// brackets; None when the node it goes by is gone.
///
/// Where the node it goes by is off the line itself, `m` goes after `instead`, `true`
/// with its place (`relocate`, Waiting). That is the same node only where it is the one
/// `m` is placed by. So too where that node has been lifted since its `lifts` were
/// counted: landed elsewhere, it took `m` with it, before the node `m` is placed by.
#[allow(clippy::too_many_arguments)]
fn land(
    eng: &Engine,
    m: &Arc<Node>,
    (mut after, mut lifts): (NodeId, Option<u64>),
    mut before: Option<NodeId>,
    instead: &dyn Fn() -> (NodeId, Option<u64>),
    (attach, ranked): (Option<NodeId>, Option<(NodeId, u64)>),
    skip: &FxHashSet<NodeId>,
    hole: bool,
) -> Option<(Landed, bool)> {
    let mut elsewhere = false;
    let rec = m.record();
    let defs: Vec<DefRec> = rec.as_ref().map(|r| r.defs.clone()).unwrap_or_default();
    let b = match rec.as_ref().filter(|r| !r.provisional) {
        Some(r) => r.effect.brackets(),
        None => {
            let (b, pending) = unpack_effect(m.effect.load(Ordering::Acquire));
            if pending { Brackets::default() } else { b }
        }
    };
    let mut tries = 0;
    loop {
        let (seg, mut inner) = match own_look(eng, eng.node(before.unwrap_or(after))) {
            Own::On(seg, inner) => (seg, inner),
            Own::Gone => return None,
            Own::Off => {
                let had = (before.take(), after);
                (after, lifts) = instead();
                if had == (None, after) {
                    std::thread::yield_now();
                }
                elsewhere |= had.1 != after;
                continue;
            }
        };
        // (it has moved since the place was looked for: it is no end of anything here)
        if before.is_none() && lifts.is_some_and(|l| eng.node(after).lifts.load(Ordering::SeqCst) != l) {
            drop(inner);
            (after, lifts) = instead();
            continue;
        }
        if Segment::needs_split(&inner) {
            let sid = SegId(u32::try_from(eng.segs.reserve()).expect("segment ids"));
            seg.split(&mut inner, eng, sid);
            continue;
        }
        if !seg.has_room(&inner, 1) && (tries < crate::order::ROOM_TRIES || !seg.can_place(&inner)) {
            drop(inner);
            tries += 1;
            assert!(tries <= 2 * crate::order::ROOM_TRIES, "no room after rebalances");
            eng.order.rebalance(eng, seg.id, 1);
            continue;
        }
        let p = match before {
            Some(bf) => match seg.gap_before(&inner, eng.node(bf).pos_hint()) {
                Some(p) => p,
                None => {
                    seg.relabel(&mut inner, eng);
                    seg.gap_before(&inner, eng.node(bf).pos_hint())
                        .expect("a gap after a relabel")
                }
            },
            None => {
                let end = attach.map_or(after, |a| attached_end_skip(eng, &inner, a, after, Some(skip)));
                let end = ranked.map_or(end, |(a, r)| ranked_end(eng, &inner, a, end, r, Some(skip)));
                match Segment::gap_after(&inner, eng.node(end).pos_hint()) {
                    Some(p) => p,
                    None => {
                        seg.relabel(&mut inner, eng);
                        Segment::gap_after(&inner, eng.node(end).pos_hint()).expect("a gap after a relabel")
                    }
                }
            }
        };
        m.seg.store(seg.id.0, Ordering::Release);
        m.pos.store(p.0, Ordering::Release);
        inner.nodes.insert(p, m.id);
        eng.structure_changed();
        // (the fields read at it (its record's, its foreign readers', its
        // witnesses': they go with it) in this segment's set, with its
        // bit, under the lock that places it: set after, a walk between
        // passed over it, its bit not set where its field stood already)
        let first_of = {
            let inner = &mut *inner;
            crate::guard::file_at(eng, m.id, &mut inner.guarded, &mut inner.derived)
        };
        for f in first_of {
            eng.readers.add(f, seg.lo, seg.id);
        }
        if hole {
            inner.holes += 1;
        }
        inner.by_op.entry(m.op()).or_default().push(m.id);
        // (one a claim holds has none, as `file_effect` files for it: read
        // under the lock a claim takes and gives back under. Its record's
        // or its operation's, filed for a taken one, closed what the piece
        // that read it left open, and stood: a taken node does not run,
        // and `lift` had found none to take out. gerdoc at -j4, about 1
        // build in 7 on acclnode11: a paragraph's pieces moved back, the
        // taken `\end{tabular}` piece closed the quote it stood in, and
        // `\end{quote}` read the document's `\@currenvir`)
        let b = if m.taken() { Brackets::default() } else { b };
        if b.closes > 0 || b.opens > 0 {
            file_brackets(eng, &mut inner, m, p, b);
        }
        // (at the depths its commit filed them at, `filed_defs`: filed at
        // depth 0, a global definition by a node inside a scope was seen
        // inside that scope alone, and a reader past the scope's close met
        // the definition before it, ran, and ran again once the moved node
        // had: Grail's float box `\bx@M`, voided by the routine that
        // placed the float, read again by every later routine as the
        // float's box when that routine moved, mc 79156)
        for d in filed_defs(&eng.values, &defs, &b) {
            let mp = inner.defs.entry(d.f).or_default();
            let first = mp.is_empty();
            mp.insert(
                p,
                Def {
                    depth: d.depth,
                    value: d.value,
                    by: m.id,
                    rel: d.rel,
                    provisional: true,
                    multi: d.multi,
                },
            );
            if first {
                eng.defs.add(d.f, seg.lo, seg.id);
            }
            eng.bump(d.f);
        }
        // (as where it was lifted: what it gives, it gives here now)
        m.restated.fetch_add(1, Ordering::AcqRel);
        log_placed(eng, m, "moved after", after);
        return Some(((p, seg.id, defs, b), elsewhere));
    }
}

/// The placements of a node that goes (`relocate` with nowhere to go),
/// removed: those of record `r`, its last, taken off it first.
fn unfile_placed(eng: &Engine, w: Option<&Worker>, r: Option<&RunRecord>) {
    if let Some(r) = r {
        for &c in &r.placed {
            if let Some(cn) = eng.placed_node(c) {
                unfile(eng, w, cn);
            }
        }
    }
}

/// Matches a run's placements to the last run's by (op, args): kept nodes
/// in order, each `Some(id)`, and `None` where a new one is to be made.
pub(crate) fn match_placements(eng: &Engine, last: &[NodeId], new: &[Placement]) -> Vec<Option<NodeId>> {
    if last.is_empty() {
        return vec![None; new.len()];
    }
    let mut pool: FxHashMap<(OpId, Vec<ValueId>), VecDeque<NodeId>> = FxHashMap::default();
    for &n in last {
        // (one a commit cut short never placed: not there to keep)
        let Some(nd) = eng.placed_node(n) else {
            continue;
        };
        if nd.state() == State::Gone {
            continue;
        }
        pool.entry((nd.op(), nd.args().to_vec())).or_default().push_back(n);
    }
    new.iter()
        .map(|p| {
            let (op, a) = p.key();
            pool.get_mut(&(op, a.to_vec())).and_then(VecDeque::pop_front)
        })
        .collect()
}

/// `rel_value` at a node's label, read on one layout: nothing checks a
/// relation's input again later, as a read's record is checked. Searched back
/// with no such check, the segment the index named split before it was looked
/// into: the definition had gone to the new one after it, and the search went
/// on before both. While pages were placed there the segment split again and
/// again, `settle_rel`'s second look missed it too, and a counter was stepped
/// from the section before: appendix A.3 numbered A.2 (Grail at -j16, 1 build
/// in 200).
pub(crate) fn rel_value_at(eng: &Engine, f: Field, at: NodeId, c: Rel) -> ValueId {
    read::on_one_layout(eng, || {
        read::rel_value(eng, f, reaching_at(eng, f, at, false).and_then(|r| r.value), c)
    })
}

/// The brackets a commit files for its node: what its run set, else its
/// operation's static effect (none while that is pending).
fn effective_brackets(node: &Node, e: Option<Effect>) -> Brackets {
    match e {
        Some(e) => e.brackets(),
        None => {
            let (b, pending) = unpack_effect(node.effect.load(Ordering::Acquire));
            if pending { Brackets::default() } else { b }
        }
    }
}

/// Files `b` as the brackets of `node` at `pos` (none: takes them out),
/// under its segment's lock; the brackets it had when they changed. A
/// change counts a new scope epoch (`Engine::scope_gen`: every chain
/// cached is stale) and a change of the depth field.
pub(crate) fn file_brackets(eng: &Engine, inner: &mut Inner, node: &Node, pos: Pos, b: Brackets) -> Option<Brackets> {
    let some = b.closes > 0 || b.opens > 0;
    let old = inner.brackets.get(&pos).filter(|x| x.0 == node.id).map(|x| x.1);
    let same = match old {
        Some(o) => some && (o.closes, o.opens, o.before) == (b.closes, b.opens, b.before),
        None => !some,
    };
    if same {
        if some {
            inner.brackets.insert(pos, (node.id, b));
        }
        return None;
    }
    if some {
        if old.is_none() {
            eng.bracket_nodes.fetch_add(1, Ordering::AcqRel);
            node.has_brackets.store(true, Ordering::Release);
        }
        inner.brackets.insert(pos, (node.id, b));
    } else {
        inner.brackets.remove(&pos);
        eng.bracket_nodes.fetch_sub(1, Ordering::AcqRel);
        node.has_brackets.store(false, Ordering::Release);
    }
    inner.sum_depth();
    let g = eng.scope_changed();
    // (a change of what it filed: a re-ask for it is another than one for
    // a change before, `sched::asked_before`)
    node.restated.fetch_add(1, Ordering::AcqRel);
    if bracket_trace() {
        let o = old.unwrap_or_default();
        elog!(
            "bracket-trace: file node {} ({}) pos {} old ({},{}) new ({},{}) gen {g} t {}",
            node.id.raw(),
            eng.op(node.op()).name(),
            pos.0,
            o.closes,
            o.opens,
            b.closes,
            b.opens,
            eng.now_ns()
        );
    }
    inner.note_brackets(g, Filing::current());
    Filing::note(node.id, g);
    node.bracket_gen.store(g, Ordering::Release);
    eng.bump(eng.depth_field);
    Some(old.unwrap_or_default())
}

/// Files a node's brackets at its position from its operation's static
/// effect (a node made, its text replaced, a sibling given back by a
/// claim; a pending one keeps what it has until it runs) or none (taken
/// by a claim) and, when they changed, re-asks every reader after it
/// whose answer moved: a bracket decides which definitions reach
/// everything after it.
pub(crate) fn file_effect(
    eng: &Engine,
    w: Option<&Worker>,
    node: &Arc<Node>,
    b: Option<Brackets>,
    st: &mut CommitStats,
) {
    // (`Some`: a node taken, its brackets none; `None`: its own, free)
    let taken = b.is_some();
    let b = match b {
        Some(b) => b,
        None => {
            let (b, pending) = unpack_effect(node.effect.load(Ordering::Acquire));
            if pending {
                return;
            }
            b
        }
    };
    if !node.has_brackets.load(Ordering::Acquire) && b.closes == 0 && b.opens == 0 {
        return;
    }
    let Some((_, mut inner)) = own_write(eng, node) else {
        return;
    };
    // (under the lock a claim takes and gives back under: brackets of a
    // node given back, of one taken none, whichever walk came last)
    if node.taken() != taken {
        return;
    }
    let pos = node.pos_hint();
    let old = file_brackets(eng, &mut inner, node, pos, b);
    drop(inner);
    if let Some(old) = old {
        reask_after_effect(eng, w, node, pos, old, b, st);
    }
}

/// The clamped walk of a depth through a segment of summary `(net, min)`:
/// the lowest depth reached, and the depth at its end.
/// A bracket walk through one segment from depths `a` (the old side), `b`
/// (the new one) and `p` (the fewest both have shared), from `at` in the
/// first segment, else whole by the segment's summary: the depths after
/// it (or at the stop), and where the two sides agree again, if they do.
fn scopes_through(inner: &Inner, first: bool, at: Pos, a: i64, b: i64, p: i64) -> (i64, i64, i64, Option<Pos>) {
    let (mut a, mut b, mut p) = (a, b, p);
    if a == b && b == p {
        return (a, b, p, Some(at));
    }
    if first {
        for (q, (_, x)) in inner.brackets.range((Excluded(at), Unbounded)) {
            a = (a - i64::from(x.closes)).max(0);
            b = (b - i64::from(x.closes)).max(0);
            p = p.min(a).min(b);
            a += i64::from(x.opens);
            b += i64::from(x.opens);
            if a == b && b == p {
                return (a, b, p, Some(*q));
            }
        }
        return (a, b, p, None);
    }
    let (net, min) = (i64::from(inner.depth_net), i64::from(inner.depth_min));
    let (la, ea) = through_segment(a, net, min);
    let (lb, eb) = through_segment(b, net, min);
    p = p.min(la).min(lb);
    (a, b) = (ea, eb);
    let stop = (a == b && b == p).then(|| Pos(inner.hi.0.saturating_sub(1)));
    (a, b, p, stop)
}

fn through_segment(d: i64, net: i64, min: i64) -> (i64, i64) {
    ((d + min).max(0), (d + net).max(net - min))
}

/// The commit under way on this thread, by a number of its own: the
/// brackets it files are marked with it (`Inner::brk_commit`), so its
/// own walks do not take them for another's change
/// ([`first_bracket_change_since`]). 0 outside a commit.
pub(crate) struct Filing {
    prev: u64,
}

thread_local! {
    static FILING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The changes of brackets the commits under way on this thread
    /// filed: (filing, node, scope count), [`Filing::note`].
    static OWN_BRACKETS: std::cell::RefCell<Vec<(u64, NodeId, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

static FILINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Filing {
    fn begin() -> Filing {
        let id = FILINGS.fetch_add(1, Ordering::Relaxed);
        Filing {
            prev: FILING.with(|f| f.replace(id)),
        }
    }

    pub(crate) fn current() -> u64 {
        FILING.with(std::cell::Cell::get)
    }

    /// Notes a change of `node`'s brackets at scope count `g` by the
    /// commit under way, if any.
    fn note(node: NodeId, g: u64) {
        let me = Filing::current();
        if me != 0 {
            OWN_BRACKETS.with(|v| v.borrow_mut().push((me, node, g)));
        }
    }

    /// Whether commit `me` filed a change of brackets other than the one at
    /// scope count `g` at a node standing from `at` to `stop` (None: the
    /// line's end): two of one commit's changes are each walked on the
    /// brackets with the other filed, and the region of the first may hold
    /// the second ([`first_bracket_change_since`]).
    fn own_other_in(eng: &Engine, me: u64, g: u64, at: Pos, stop: Option<Pos>) -> bool {
        me != 0
            && OWN_BRACKETS.with(|v| {
                v.borrow().iter().any(|&(c, n, h)| {
                    c == me
                        && h != g
                        && eng.placed_node(n).is_some_and(|x| {
                            let p = x.pos_hint();
                            x.state() != State::Gone && p >= at && stop.is_none_or(|s| p <= s)
                        })
                })
            })
    }
}

impl Drop for Filing {
    fn drop(&mut self) {
        let me = FILING.with(|f| f.replace(self.prev));
        OWN_BRACKETS.with(|v| {
            let mut v = v.borrow_mut();
            if !v.is_empty() {
                v.retain(|x| x.0 != me);
            }
        });
    }
}

/// The first segment from the one at `at` (to `last` where given, else
/// to the line's end) in which a bracket changed, or moved in, after
/// scope count `g`: the region of a walk that one filed later may share.
/// A change before `at` has its own walk, which passes `at` and finds
/// this one in its own region. (Any change anywhere since counted as
/// such a race: at -j4 nearly every walk, whose region was a node wide,
/// asked every reader to the line's end, 4 to 5 M, biblatex, mc 80647.)
/// Not a change made by the commit walking (`commit`, `Filing`): every
/// bracket a commit files (its node's, its placements' predictions, its
/// removed nodes' taken out) is filed before any of its walks reads the
/// brackets, so its walks see them all; only another's change made
/// meanwhile is a race. Counted as one, a cut piece's rest whose commit
/// placed the next piece with predicted brackets, or took out the rest it
/// had, asked every reader of a movable field from there to the line's
/// end, each found to see what it saw (windycity's clean build at -j1:
/// ~14 000 scope-kind readers, up to 3.4 s a commit, 61 s of the
/// build's 110 s in re-asks).
fn first_bracket_change_since(
    eng: &Engine,
    by: NodeId,
    at: Pos,
    last: Option<(SegId, Pos)>,
    g: u64,
    me: u64,
) -> Option<SegId> {
    let moved = eng.scope_gen.load(Ordering::Acquire) != g;
    let stop = last.map(|x| x.1);
    if !moved && stop.is_none() {
        return None;
    }
    let first = eng.seg_for_pos(at).map(|s| s.id);
    // (another change its own commit filed in the region: each walk of the
    // two reckons on the other filed, and the readers in both regions read
    // before either. Two closes a commit filed, its node's and a new
    // placement's, after a scope its readers read inside, each stopped where
    // the other's close agreed with it, and the readers past both kept the
    // scope kind the scope's opener defined: msc at -j4, a reader's
    // `[14, 1, 0, 1, 1, ()]` but now none, a paragraph set at the full width)
    if moved && Filing::own_other_in(eng, me, g, at, stop) {
        return first;
    }
    let last = last.map(|x| x.0);
    let mut cur = first;
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        let inner = seg.inner.read();
        if moved && inner.brk_since_other_than(me) > g {
            return Some(sid);
        }
        // (a bracket in the region filed before this change whose own walk
        // reckoned on it, begun since or still to go: that walk found this
        // change where it stops, and this one stops at it; the readers
        // past both read before either. A close filed, then another before
        // it whose walk stopped at the first, where the depths agree again,
        // while the first's walk, begun after, found the depth the second
        // made and its region empty: amsldoc at -j16, readers after both
        // kept `[14, 1, 0, 1, 1, ()]`)
        if stop.is_some()
            && inner
                .brackets
                .range((Excluded(at), stop.map_or(Unbounded, Included)))
                .any(|(_, &(n, _))| {
                    n != by && {
                        let x = eng.node(n);
                        let h = x.bracket_gen.load(Ordering::Acquire);
                        let walked = x.bracket_walked.load(Ordering::Acquire);
                        h < g && (walked >= g || walked < h)
                    }
                })
        {
            return Some(sid);
        }
        let lo = seg.lo;
        drop(inner);
        if last == Some(sid) {
            return None;
        }
        cur = eng.order.next(sid, lo);
    }
    // (the stop's segment no longer after `at`: moved meanwhile)
    if last.is_some() { first } else { None }
}

/// Whether a definition's reach can move with the brackets around it: a
/// local one (its scope may close earlier or later), one in several
/// scopes, or a relation (its input's may).
fn scoped_def(d: &Def) -> bool {
    d.depth != GLOBAL || d.multi || d.rel.is_some()
}

/// The fields whose readers a change of brackets at `at` can give another
/// answer, as a walk from `at` goes on. A reader whose answer moved reads
/// a field one of whose definitions its scopes now hide and did not, or
/// the reverse: a definition reaching every later position (`GLOBAL`)
/// is seen alike on both sides; a local one is seen alike where the two
/// sides share the scope it lives in. The sides share every scope open
/// at `at` up to the `p`-th, `p` the fewest scopes both sides have had
/// open between `at` and the reader. So: the fields with a local
/// definition between `at` and the reader (`fields`, added as the walk
/// meets them), and those with one before `at` in a scope open at `at`
/// above the `p`-th (`below`: since that scope's opener). Besides, a
/// reader of the depth itself and one by a derived path (whose field is
/// found from other fields at its place) are always asked.
struct ScopeReach {
    /// The scopes open at `at`, its own closes not applied: each one's
    /// opener and which of its opens (`read::opener`).
    open: Vec<u64>,
    /// The scopes open at `at` from the `covered`-th up have had their
    /// definitions before `at` taken into `fields`.
    covered: usize,
    /// Where those definitions start (the `covered`-th scope's opener),
    /// `at` while none is covered.
    from: Pos,
    fields: FxHashSet<Field>,
    /// An opener not found on the line: every reader is asked.
    all: bool,
}

impl ScopeReach {
    fn new(eng: &Engine, at: Pos) -> ScopeReach {
        let open = loop {
            let Some(seg) = eng.seg_for_pos(at) else {
                break Vec::new();
            };
            let start = read::chain_start(eng, seg);
            let inner = seg.inner.read();
            if at < seg.lo || (at >= inner.hi && eng.order.at_or_after(at) != Some(seg.id)) {
                continue;
            }
            break read::chain_at(&inner, &start, at, false, false);
        };
        ScopeReach {
            covered: open.len(),
            open,
            from: at,
            fields: FxHashSet::default(),
            all: false,
        }
    }

    /// The definitions before `at` in the scopes open there from the
    /// `p`-th up (0: the outermost), taken into `fields`.
    fn below(&mut self, eng: &Engine, p: i64) {
        let p = usize::try_from(p.max(0)).unwrap_or(0);
        if self.all || p >= self.covered {
            return;
        }
        let opener = NodeId::from_raw(self.open[p] >> 8);
        let Some(lo) = read::pos_of(eng, opener) else {
            self.all = true;
            return;
        };
        let hi = self.from;
        let mut cur = eng.seg_for_pos(lo).map(|s| s.id);
        while let Some(sid) = cur {
            let seg = eng.seg(sid);
            if seg.lo > hi {
                break;
            }
            let inner = seg.inner.read();
            for (f, m) in &inner.defs {
                if !self.fields.contains(f) && m.range(lo..hi).any(|(_, d)| scoped_def(d)) {
                    self.fields.insert(*f);
                }
            }
            let next_lo = seg.lo;
            drop(inner);
            cur = eng.order.next(sid, next_lo);
        }
        self.covered = p;
        self.from = lo;
    }
}

/// A definition's scope as `read::level` gives it.
type Level = (usize, u64);

/// Which definitions of a bracket walk's region a reader past its stop
/// can see otherwise: the scopes open on both sides are the same again at
/// the stop, so a definition there reaches the same readers past it on
/// both sides where its scope is the same scope on both and still open at
/// the stop, or closed by then on both; a global one is seen alike. Each
/// definition's scope on each side is found as a read finds it
/// (`read::levels`), the two sides' scopes carried through the region's
/// brackets, `by`'s own old and new. The fields of the others are walked
/// past the stop. (Every field defined in the region was walked past it,
/// each to its next definition, mostly the line's end: 890 of the 990
/// thread-s of biblatex's non-raced bracket walks in 400 s at -j4, walks
/// with a region of 3 to 11 segments, mc 80711.)
struct PastStop {
    old: Vec<u64>,
    new: Vec<u64>,
    by: NodeId,
    by_old: Brackets,
    by_new: Brackets,
    /// Fields walked whatever the scopes: `by`'s own definitions, several
    /// scopes' and relations.
    always: Vec<Field>,
    /// The others: a field, its definition's scope on the old side and on
    /// the new.
    defs: Vec<(Field, Level, Level)>,
}

impl PastStop {
    fn new(open: &[u64], by: NodeId, by_old: Brackets, by_new: Brackets) -> PastStop {
        PastStop {
            old: open.to_vec(),
            new: open.to_vec(),
            by,
            by_old,
            by_new,
            always: Vec::new(),
            defs: Vec::new(),
        }
    }

    /// The region's part in this segment: its brackets and definitions
    /// after `at` (in the first segment) to `stop` (inclusive, where it
    /// stops here). `by`'s own definitions, at `at`, kept where `own` says.
    fn segment(
        &mut self,
        inner: &Inner,
        first: bool,
        at: Pos,
        stop: Option<Pos>,
        by: NodeId,
        own: impl Fn(&Field, &Def) -> bool,
    ) {
        let lo = if first { Excluded(at) } else { Unbounded };
        let hi = stop.map_or(Unbounded, Included);
        if first {
            for (f, m) in &inner.defs {
                if let Some(d) = m.get(&at)
                    && d.by == by
                    && own(f, d)
                {
                    self.always.push(*f);
                }
            }
            read::close(&mut self.old, &self.by_old);
            read::open(&mut self.old, self.by, &self.by_old);
            read::close(&mut self.new, &self.by_new);
            read::open(&mut self.new, self.by, &self.by_new);
        }
        let mut defs: Vec<(Pos, Field, Def)> = Vec::new();
        for (f, m) in &inner.defs {
            for (q, d) in m.range((lo, hi)) {
                if d.multi || d.rel.is_some() {
                    self.always.push(*f);
                } else {
                    defs.push((*q, *f, *d));
                }
            }
        }
        defs.sort_unstable_by_key(|x| x.0);
        let mut brs = inner.brackets.range((lo, hi)).peekable();
        for (q, f, d) in defs {
            while let Some((bp, (n, b))) = brs.peek() {
                if **bp >= q {
                    break;
                }
                for c in [&mut self.old, &mut self.new] {
                    read::close(c, b);
                    read::open(c, *n, b);
                }
                brs.next();
            }
            let own = brs.peek().filter(|(bp, _)| **bp == q).map(|(_, x)| *x);
            let lv = |chain: &[u64]| {
                let after = own.is_some_and(|x| x.1.before || (d.depth > 0 && x.1.opens > 0));
                let closed = match own {
                    Some(x) if after && x.1.closes > 0 => {
                        let mut c = chain.to_vec();
                        read::close(&mut c, &x.1);
                        c
                    }
                    _ => chain.to_vec(),
                };
                read::level(&d, &closed, own)
            };
            let (lo_, ln) = (lv(&self.old), lv(&self.new));
            if (lo_, ln) != ((0, 0), (0, 0)) {
                self.defs.push((f, lo_, ln));
            }
        }
        for (_, (n, b)) in brs {
            for c in [&mut self.old, &mut self.new] {
                read::close(c, b);
                read::open(c, *n, b);
            }
        }
    }

    /// The fields to walk past the stop.
    fn fields(&self) -> Vec<Field> {
        let mut out = self.always.clone();
        // (the sides' scopes not the same at the stop, as when a bracket
        // filed meanwhile was met on one reading and not another: every
        // field)
        let same = self.old == self.new;
        for &(f, a, b) in &self.defs {
            let (va, vb) = (read::visible(&self.old, a), read::visible(&self.new, b));
            if !same || va != vb || (va && a != b) {
                out.push(f);
            }
        }
        out
    }
}

/// Re-asks the readers anchored at and after `at` (all fields) whose
/// answer moved, after `by`'s brackets changed from `old` to `new`: up to
/// where the scopes open on both sides are the same again (whole segments
/// by their summaries), and past it the readers of what is defined in
/// between. A reader whose answer still stands is left as it is.
pub(crate) fn reask_after_effect(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    at: Pos,
    old: Brackets,
    new: Brackets,
    st: &mut CommitStats,
) {
    let at = read::pos_of(eng, by.id).unwrap_or(at);
    reask_after_effect_at(eng, w, by, at, old, new, st);
}

/// [`reask_after_effect`] for a commit's own change of `by`'s brackets,
/// `own_old` the fields its record before defined
/// ([`reask_after_effect_with`]).
#[allow(clippy::too_many_arguments)]
fn reask_after_own_effect(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    at: Pos,
    old: Brackets,
    new: Brackets,
    own_old: &[Field],
    st: &mut CommitStats,
) {
    let at = read::pos_of(eng, by.id).unwrap_or(at);
    reask_after_effect_with(eng, w, by, at, old, new, Some(own_old), st);
}

/// `reask_after_effect` from label `at` whatever `by`'s label is now
/// (its old one, `relocate`).
fn reask_after_effect_at(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    at: Pos,
    old: Brackets,
    new: Brackets,
    st: &mut CommitStats,
) {
    reask_after_effect_with(eng, w, by, at, old, new, None, st);
}

/// `reask_after_effect_at`; with `own_old`, the fields `by`'s record
/// before this change defined: a definition of `by`'s in one of the
/// scopes it opens now and did not before is in a scope closed where the
/// walk stops, seen by no reader after the stop, and where `by` did not
/// define its field before, a reader there sees what it saw. Its field
/// is not walked past the stop for it (an opener's scope kind, defined
/// inside the scope it opens: every reader of the scope kind to the end
/// of the line was asked again at each opener's first commit, ~1.5 s
/// each, 1 040 s of biblatex's -j4 build, mc 80580).
#[allow(clippy::too_many_arguments)]
fn reask_after_effect_with(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    at: Pos,
    old: Brackets,
    new: Brackets,
    own_old: Option<&[Field]>,
    st: &mut CommitStats,
) {
    // (a definition of `by`'s, of a field it did not define before, in a
    // scope it opens now and did not before)
    let inside_new_open = |f: &Field, d: &Def| {
        own_old.is_some_and(|o| {
            d.by == by.id
                && d.depth != GLOBAL
                && d.depth > u16::from(old.opens)
                && d.depth <= u16::from(new.opens)
                && !o.contains(f)
        })
    };
    let d0 = i64::from(read::depth_at(eng, at));
    // (the brackets this walk reckons on: every change counted by now,
    // read after the depth at `at`, `first_bracket_change_since`)
    by.bracket_walked
        .fetch_max(eng.scope_gen.load(Ordering::Acquire), Ordering::AcqRel);
    let (co, cn) = ((d0 - i64::from(old.closes)).max(0), (d0 - i64::from(new.closes)).max(0));
    let (mut a, mut b) = (co + i64::from(old.opens), cn + i64::from(new.opens));
    // (the scopes both sides share: the common ones under the node's
    // closes, and its opens as well where those agree)
    let mut p = if co == cn {
        co + i64::from(old.opens.min(new.opens))
    } else {
        co.min(cn)
    };
    let mut readers: Vec<(Field, Reader)> = Vec::new();
    let mut end: Option<(SegId, Pos)> = None;
    let mut cur = eng.seg_for_pos(at).map(|s| s.id);
    let mut first = true;
    // (which readers in the region can see another answer: those of a
    // field with a definition whose scope the change can end or extend,
    // `ScopeReach`; the others' answers are those of definitions both
    // sides see. Every reader there was asked, 3 to 4 M per walk to the
    // line's end in biblatex's -j4 build, ~15 s each, of which 2 to 5 %
    // read such a field, accl 25435)
    let mut reach = ScopeReach::new(eng, at);
    let mut past = PastStop::new(&reach.open, by.id, old, new);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        let mut inner = seg.inner.read();
        // (where the walk stops in this segment, if it does, and the
        // fewest scopes both sides share up to there)
        let (na, nb, np, stop) = scopes_through(&inner, first, at, a, b, p);
        // (the definitions before `at` in the scopes open there above
        // those, looked up under no segment's lock: then this segment is
        // read again, and any bracket filed in it meanwhile counted)
        let (na, nb, np, stop) = if usize::try_from(np.max(0)).unwrap_or(0) < reach.covered && !reach.all {
            drop(inner);
            let mut q = np;
            loop {
                reach.below(eng, q);
                inner = seg.inner.read();
                let x = scopes_through(&inner, first, at, a, b, p);
                if reach.all || usize::try_from(x.2.max(0)).unwrap_or(0) >= reach.covered {
                    break x;
                }
                q = x.2;
                drop(inner);
            }
        } else {
            (na, nb, np, stop)
        };
        (a, b, p) = (na, nb, np);
        let inside = |q: Pos| (!first || q >= at) && stop.is_none_or(|s| q <= s);
        // (the definitions here first: a reader after one in this segment
        // is asked whatever its place in it, as is one before, needlessly)
        for (f, m) in &inner.defs {
            if !reach.fields.contains(f) && m.iter().any(|(q, d)| inside(*q) && scoped_def(d)) {
                reach.fields.insert(*f);
            }
        }
        let moves = |f: &Field| reach.all || *f == eng.depth_field || reach.fields.contains(f);
        readers_of_fields(eng, &inner, &moves, &|ap| inside(ap), &mut readers);
        past.segment(&inner, first, at, stop, by.id, |f, d| !inside_new_open(f, d));
        let lo = seg.lo;
        drop(inner);
        if let Some(q) = stop {
            end = Some((sid, q));
            break;
        }
        first = false;
        cur = eng.order.next(sid, lo);
    }
    // (where the depths agree again holds for the brackets as they are
    // now; a reader's answer rests on them as they were when it read. A
    // change filed since this one (any node's) may be one of those the
    // walk passed or stopped at, and its own walk, from where the depths
    // already reflect this change, may find nothing moved: a close filed
    // just after another close's walk began made each walk stop at the
    // other, and the readers after both kept a definition both closes
    // hide (note-intermittents §1: \begin's scope kind at -j16). Then
    // every reader past the stop is re-asked too, each by its answer)
    // (what is not filed at positions: the end readers, the relations and,
    // to the end of the line, the finals: in the region, or from the
    // change on after a race)
    let mut rest = (at, end.map(|(_, q)| q));
    // (none where the region is empty, the two sides alike from `at` on:
    // a close at the bottom level, which closes nothing, whatever filed
    // around it. A change that moves the depth at `at` walks on past it
    // itself, and found here the depth it made)
    let g = by.bracket_gen.load(Ordering::Acquire);
    let raced = if end.is_some_and(|(_, q)| q == at) {
        None
    } else {
        first_bracket_change_since(eng, by.id, at, end, g, Filing::current())
    };
    if let Some(from) = raced {
        // (the readers of the region from the first segment where one
        // changed: what this walk passed over as no field of a scope it
        // moves was found on one reading of the brackets, the other's
        // walk on another, and together they may move what neither
        // walk's fields name: asked whatever the scopes this walk found,
        // as before the fields were looked at; but only those of a field
        // with a definition whose reach scopes can move anywhere on the
        // line (`scoped_def`): no change of brackets, this one or any
        // other, moves a read of a field defined only at the global
        // level, or not on the line at all. Every reader of the region
        // was asked: 195 such walks in the first 300 s of biblatex's
        // manual at -j4, 4.2 M readers each, 361 of its 473 thread-s of
        // bracket walks, mc 80695)
        let mut movable = Movable::default();
        if !reach.all {
            let mut cur = Some(from);
            while let Some(sid) = cur {
                let seg = eng.seg(sid);
                movable.learn(eng, seg);
                let inner = seg.inner.read();
                readers_of_fields(
                    eng,
                    &inner,
                    &|f| movable.of(eng, *f),
                    &|ap| ap >= at && end.is_none_or(|(_, q)| ap <= q),
                    &mut readers,
                );
                let lo = seg.lo;
                drop(inner);
                if end.is_some_and(|(last, _)| last == sid) {
                    break;
                }
                cur = eng.order.next(sid, lo);
            }
        }
        // (and every reader past the stop, each by its answer)
        if let Some((sid, q)) = end {
            end = None;
            rest = (at, None);
            let mut cur = Some(sid);
            let mut first = true;
            while let Some(sid) = cur {
                let seg = eng.seg(sid);
                movable.learn(eng, seg);
                let inner = seg.inner.read();
                readers_of_fields(
                    eng,
                    &inner,
                    &|f| movable.of(eng, *f),
                    &|ap| !first || ap > q,
                    &mut readers,
                );
                let lo = seg.lo;
                drop(inner);
                first = false;
                cur = eng.order.next(sid, lo);
            }
        }
    }
    st.scope_asked += readers.len() as u64;
    if bracket_trace() {
        elog!(
            "bracket-trace: walk by {} at {} old ({},{}) new ({},{}) end {:?} raced {:?} all {} readers {} t {}",
            by.id.raw(),
            at.0,
            old.closes,
            old.opens,
            new.closes,
            new.opens,
            end.map(|(_, q)| q.0),
            raced.map(|x| x.0),
            reach.all,
            readers.len(),
            eng.now_ns()
        );
    }
    {
        let _memo = read::WalkMemo::new();
        for (f, r) in &readers {
            reask_reader(eng, w, *f, r, Some(by.id), st);
        }
    }
    // (the relations, end readers and finals likewise: of those fields;
    // all of them were put right or asked to the line's end at each walk
    // that found no stop, every definition on the way looked at)
    let only = (!reach.all && raced.is_none()).then(|| {
        let mut o = reach.fields.clone();
        o.insert(eng.depth_field);
        o
    });
    reask_rest(eng, w, by, rest.0, rest.1, only.as_ref(), st);
    // (past the region only the readers of what is defined in it can see
    // another answer)
    if let Some((sid, q)) = end {
        let mut fields = past.fields();
        fields.sort_unstable();
        fields.dedup();
        for f in fields {
            reask_from(eng, w, f, q, sid, None, None, 0, st);
        }
    }
}

/// The live readers at the nodes of segment `inner` at positions `here`
/// of each field `moves` names, and of every field through a derived
/// path (`read::derived_spec`): from the segment's sets, each field's
/// nodes by their bits, so a change of brackets looks at the reads it can
/// move, not at every read of the region (windycity's clean build at -j1:
/// 375 s of its 435 in these walks, every record of the region read whole
/// at each, against 100 s for the whole build before the guard reads).
///
/// The readers are those the walk asked before, every read of the region
/// filtered by the same test: `moves` is the walk's own (`ScopeReach`:
/// the fields with a local definition between the change and the reader,
/// those with one before it in a scope open there above the scopes both
/// sides share, and the depth; or, after a race, `Movable`: every field
/// with a definition whose reach scopes can move), and a read of a field
/// outside it answers from definitions both sides of the change see
/// alike (`ScopeReach`'s reasoning), but for a derived read, whose field
/// is found from others at its place. The sets hold every field read at
/// a segment's nodes (`guarded`) and every one read through a derived
/// path (`derived`), filed with the read, recounted from the records, and
/// filed with a node where it lands; debug builds ask every read of the
/// region again and assert none of those the test keeps is missed, but
/// those of a reader whose commit is under way (its reads anchored here
/// installed with its record, filed after, under this segment's lock,
/// and checked by that commit once filed).
fn readers_of_fields(
    eng: &Engine,
    inner: &Inner,
    moves: &dyn Fn(&Field) -> bool,
    here: &dyn Fn(Pos) -> bool,
    readers: &mut Vec<(Field, Reader)>,
) {
    #[cfg(debug_assertions)]
    let start = readers.len();
    let mut each = |f: Field, bits: u64, derived_only: bool| {
        for (&ap, &x) in inner.nodes.iter() {
            if bits & crate::segment::guard_bit(x) == 0 || !here(ap) {
                continue;
            }
            crate::guard::readers_at(eng, x, Some(f), &mut |g, r| {
                if (!derived_only || read::finds_fields(eng, r.path())) && live(eng, r.node(), r.serial) {
                    readers.push((g, r));
                }
            });
        }
    };
    for (&f, &bits) in &inner.guarded {
        if moves(&f) {
            each(f, bits, false);
        }
    }
    for (&f, &bits) in &inner.derived {
        if !moves(&f) {
            each(f, bits, true);
        }
    }
    #[cfg(debug_assertions)]
    {
        let key = |f: Field, r: &Reader| (f, r.node(), r.serial, r.anchor(), r.path());
        let found: FxHashSet<_> = readers[start..].iter().map(|(f, r)| key(*f, r)).collect();
        for (&ap, &x) in inner.nodes.iter() {
            if !here(ap) {
                continue;
            }
            crate::guard::readers_at(eng, x, None, &mut |f, r| {
                // (but a reader whose commit installed its record and has not
                // filed its reads anchored here yet: none is missed. Its
                // commit files them in its step 2, under this segment's write
                // lock, so after this walk's read hold; this change filed its
                // brackets and moved the scope count (`Engine::scope_changed`)
                // before walking, so the commit's step 6 sees the count moved
                // since its run began (`scope_moved`) and checks every read it
                // has not filed yet against the answer now (`read::holds`),
                // which is this change's. Owed here, and asserted there and at
                // the quiet point, `OWED`)
                if (moves(&f) || read::finds_fields(eng, r.path())) && live(eng, r.node(), r.serial) {
                    if !found.contains(&key(f, &r)) && eng.node(r.node()).committing.load(Ordering::SeqCst) {
                        OWED.lock()
                            .get_or_insert_with(FxHashMap::default)
                            .insert((r.node(), r.serial), eng.scope_changes());
                        return;
                    }
                    assert!(
                        found.contains(&key(f, &r)),
                        "a change of brackets missed reader {:?} of {:?} at {:?}: its field not in the segment's sets with its bit",
                        r.node(),
                        f,
                        x
                    );
                }
            });
        }
    }
}

/// Per field, whether a change of brackets can move a read of it: it has
/// a definition on the line whose reach scopes can end or extend
/// (`scoped_def`), or it is the depth itself. Found once per field for a
/// walk, under no segment's lock but the defining segment's own.
#[derive(Default)]
struct Movable(FxHashMap<Field, bool>);

impl Movable {
    /// The fields `seg`'s readers read, looked up before its readers are
    /// (each defining segment read under its own lock alone).
    fn learn(&mut self, eng: &Engine, seg: &Segment) {
        let fs: Vec<Field> = {
            let inner = seg.inner.read();
            inner
                .guarded
                .keys()
                .filter(|f| !self.0.contains_key(f))
                .copied()
                .collect()
        };
        for f in fs {
            let m = f == eng.depth_field
                || eng.defs.between(f, Pos(0), Pos(u64::MAX)).into_iter().any(|s| {
                    let inner = eng.seg(s).inner.read();
                    inner.defs.get(&f).is_some_and(|m| m.iter().any(|(_, d)| scoped_def(d)))
                });
            self.0.insert(f, m);
        }
    }

    /// One `learn` gave (a field filed since: movable, as found nowhere).
    fn of(&self, eng: &Engine, f: Field) -> bool {
        f == eng.depth_field || self.0.get(&f).copied().unwrap_or(true)
    }
}

/// What a walk of every reader from `from` (to `to`, inclusive, where
/// given; of the fields `only` where given) asks besides the readers
/// filed at positions: each relation defined in that span put right from its input (and the readers of one
/// whose value moved, by its own walk), the end readers of each unit
/// that ends in it and, with no bound, every published final. (After the
/// research version, `xwalk::reask_rest` of the parallelism branch.)
fn reask_rest(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    from: Pos,
    to: Option<Pos>,
    only: Option<&FxHashSet<Field>>,
    st: &mut CommitStats,
) {
    let wanted = |f: &Field| only.is_none_or(|o| o.contains(f));
    let inside = |q: Pos| q >= from && to.is_none_or(|t| q <= t);
    // (relations in line order: one put right feeds the next one's input)
    let mut rels: Vec<(Field, NodeId, Rel)> = Vec::new();
    let mut cur = eng.seg_for_pos(from).map(|s| s.id);
    while let Some(sid) = cur {
        let seg = eng.seg(sid);
        let inner = seg.inner.read();
        let mut here: Vec<(Pos, Field, NodeId, Rel)> = Vec::new();
        for (f, m) in inner.defs.iter().filter(|(f, _)| wanted(f)) {
            for (q, d) in m.iter() {
                if let Some(c) = d.rel
                    && inside(*q)
                {
                    here.push((*q, *f, d.by, c));
                }
            }
        }
        let past = to.is_some_and(|t| inner.hi > t);
        let lo = seg.lo;
        drop(inner);
        here.sort_unstable_by_key(|x| x.0);
        rels.extend(here.into_iter().map(|(_, f, n, c)| (f, n, c)));
        if past {
            break;
        }
        cur = eng.order.next(sid, lo);
    }
    for (f, n, c) in rels {
        if settle_rel(eng, f, n, c) {
            st.relative_resolved += 1;
            let dn = eng.node(n);
            reask(eng, w, f, dn.pos_hint(), dn.seg_hint(), n, st);
        }
    }
    reask_ends_after(eng, w, by, from, to, only, st);
    if to.is_none() {
        match only {
            None => reask_final_all(eng),
            Some(o) => o.iter().for_each(|&f| reask_final(eng, f)),
        }
    }
}

/// The end readers of each unit ending from `from` (to `to`, inclusive,
/// where given), of the fields `only` where given.
fn reask_ends_after(
    eng: &Engine,
    w: Option<&Worker>,
    by: &Node,
    from: Pos,
    to: Option<Pos>,
    only: Option<&FxHashSet<Field>>,
    st: &mut CommitStats,
) {
    for (f, u) in eng.ranges.end_fields() {
        let q = Pos(eng.unit(u).end.0.saturating_sub(1));
        if only.is_none_or(|o| o.contains(&f)) && q >= from && to.is_none_or(|t| q <= t) {
            reask_ends(eng, w, f, u, Some(by.id), st);
        }
    }
}

/// The scope depth a definition is filed at (`segment::Def::depth`),
/// relative to its node's depth after its closes: `Local` 0, `Scope` its
/// opens, `ScopeAt(k)` `k + 1`, `Global` everywhere (`GLOBAL`).
pub(crate) fn def_depth(loc: Locality, b: &Brackets) -> u16 {
    match loc {
        Locality::Local => 0,
        Locality::Global => GLOBAL,
        Locality::Scope => u16::from(b.opens),
        Locality::ScopeAt(k) => u16::from(k) + 1,
    }
}

#[cfg(test)]
mod tests {
    //! A claimer's two walks forced to interleave (`apply_claim`): its
    //! give-back paused between reading `claim_end` and storing its own,
    //! while its commit's walk takes a sibling past it. Found on amsldoc
    //! at sixteen threads: the give-back's store left `claim_end` short of
    //! the sibling, the next give-back stopped there, and the sibling
    //! stayed taken by a node removed, its text never run.

    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::Duration;

    use crate::api::{NodeId, NodeState, Operation, Stop};
    use crate::ctx::Ctx;
    use crate::engine::Engine;
    use crate::values::ValueId;

    /// The node whose walk with `want` 0 pauses after reading
    /// `claim_end` (raw id + 1; 0: none), and the barrier it waits at
    /// twice: once to say it paused, once to go on.
    static PAUSE_AT: AtomicU64 = AtomicU64::new(0);
    static PAUSE: Mutex<Option<Arc<Barrier>>> = Mutex::new(None);
    /// Held by each test here for its length: node ids are per engine, so
    /// another test's node could stand for the one paused at.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// The node whose walk pauses after it stored its `claim_end` (raw
    /// id + 1), before what it gave back is filed and queued; the same
    /// barrier.
    static PAUSE_AFTER: AtomicU64 = AtomicU64::new(0);

    pub(super) fn paused_after(me: NodeId) {
        if PAUSE_AFTER.load(Ordering::Acquire) != me.raw() + 1 {
            return;
        }
        PAUSE_AFTER.store(0, Ordering::Release);
        let b = PAUSE.lock().unwrap().clone();
        if let Some(b) = b {
            b.wait();
            b.wait();
        }
    }

    pub(super) fn paused(me: NodeId, want: usize) {
        if want != 0 || PAUSE_AT.load(Ordering::Acquire) != me.raw() + 1 {
            return;
        }
        PAUSE_AT.store(0, Ordering::Release);
        let b = PAUSE.lock().unwrap().clone();
        if let Some(b) = b {
            b.wait();
            b.wait();
        }
    }

    /// `[n]`: claims its next n siblings.
    struct Claimer;

    impl Operation for Claimer {
        fn name(&self) -> &'static str {
            "claimer"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let n = usize::try_from(cx.values().as_int(cx.args()[0]).unwrap()).unwrap();
            for i in 0..n {
                let _ = cx.following(i);
            }
            cx.claim(n);
            Ok(ValueId::UNIT)
        }
    }

    /// `[x]`: outputs x.
    struct Text;

    impl Operation for Text {
        fn name(&self) -> &'static str {
            "text"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.args()[0])
        }
    }

    /// `[f]`: claims the rest of the text (`Ctx::claim_rest`) where f is
    /// 1, nothing otherwise.
    struct RestIf;

    impl Operation for RestIf {
        fn name(&self) -> &'static str {
            "rest_if"
        }

        fn text(&self) -> bool {
            true
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            if cx.read(crate::values::Field(cx.args()[0]))?.and_then(|x| v.as_int(x)) == Some(1) {
                cx.claim_rest();
            } else {
                cx.claim(0);
            }
            Ok(ValueId::UNIT)
        }
    }

    /// `[x]`: a text node.
    struct Piece;

    impl Operation for Piece {
        fn name(&self) -> &'static str {
            "piece"
        }

        fn text(&self) -> bool {
            true
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.args()[0])
        }
    }

    /// `[]`: not text; places a `Piece` after itself.
    struct Placer(crate::api::OpId);

    impl Operation for Placer {
        fn name(&self) -> &'static str {
            "placer"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.follow(self.0, vec![cx.values().int(9)]);
            Ok(ValueId::UNIT)
        }
    }

    /// A sort of nodes by label while another thread rebalances their
    /// segments, relabelling them again and again: each label is read
    /// once (`sort_by_label`), so the sort never meets a key that moved
    /// under it, and every sort gives an order (a key read again in the
    /// comparator broke the sort's total order: a panic at the page loop's
    /// commit in Grail at -j16).
    #[test]
    fn a_sort_by_label_holds_while_rebalances_move_the_labels() {
        let e = Arc::new(Engine::new());
        let piece = e.register(Arc::new(Piece));
        let u = e.new_unit();
        let ids: Vec<NodeId> = (0..4000).map(|i| e.push(u, piece, vec![e.values().int(i)])).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mover = {
            let (e, stop, ids) = (Arc::clone(&e), Arc::clone(&stop), ids.clone());
            std::thread::spawn(move || {
                let mut k = 0usize;
                while !stop.load(Ordering::Acquire) {
                    let seg = e.node(ids[k.wrapping_mul(7919) % ids.len()]).seg_hint();
                    e.order.rebalance(&e, seg, 1 + k % 97);
                    k += 1;
                }
                k
            })
        };
        let t0 = std::time::Instant::now();
        let mut sorts = 0;
        while t0.elapsed() < Duration::from_secs(2) {
            let mut xs = ids.clone();
            xs.reverse();
            super::sort_by_label(&e, &mut xs);
            sorts += 1;
        }
        stop.store(true, Ordering::Release);
        let moves = mover.join().expect("the rebalancing thread");
        assert!(moves > 0 && sorts > 0, "{moves} rebalances during {sorts} sorts");
    }

    #[test]
    fn a_claim_of_the_rest_made_smaller_gives_back_the_placed_text_it_took() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Built with f = 0, then f = 1: C claims the rest of the text, the
        // pushed piece T and the piece R that Q (not text) placed. f set to 0 again, C claims
        // nothing and both run again: R, which no claim of C's siblings
        // takes, is given back too (amsldoc at sixteen threads: an
        // `\item` run on a guess that ended the job took the rests of the
        // pieces after it, and eight stayed taken, their text lost).
        let e = Engine::new();
        let piece = e.register(Arc::new(Piece));
        let rest_if = e.register(Arc::new(RestIf));
        let placer = e.register(Arc::new(Placer(piece)));
        let def = e.register(Arc::new(Def));
        let v = e.values();
        let f = v.field("f");
        let u = e.new_unit();
        let d = e.push(u, def, vec![f.0, v.int(0)]);
        let c = e.push(u, rest_if, vec![f.0]);
        e.push(u, placer, vec![]);
        let t = e.push(u, piece, vec![v.int(1)]);
        e.evaluate(1).unwrap();
        let r = e
            .order(u)
            .into_iter()
            .find(|&n| e.node_info(n).is_some_and(|i| i.op == "piece" && i.parent.is_some()))
            .unwrap();
        e.replace(d, def, vec![f.0, v.int(1)]);
        e.evaluate(1).unwrap();
        for n in [t, r] {
            assert_eq!(
                e.node_info(n).unwrap().claimer,
                Some(c),
                "taken by the claim of the rest"
            );
        }
        e.replace(d, def, vec![f.0, v.int(0)]);
        e.evaluate(1).unwrap();
        for n in [t, r] {
            let i = e.node_info(n).unwrap();
            assert_eq!(
                (i.state, i.claimer.map(|x| x.raw())),
                (NodeState::Done, None),
                "node {}",
                n.raw()
            );
        }
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }

    /// `[f]`: claims the rest of the text where f is 1; where f is 2 claims
    /// nothing and keeps what it published last (`Ctx::unchanged`); where
    /// f is 3 keeps what it published last but its claim
    /// (`Ctx::unchanged_unclaimed`: a finisher whose page is stale);
    /// nothing otherwise. Not text.
    struct RestOrKeep;

    impl Operation for RestOrKeep {
        fn name(&self) -> &'static str {
            "rest_or_keep"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            let f = cx.read(crate::values::Field(cx.args()[0]))?.and_then(|x| v.as_int(x));
            if f == Some(1) {
                cx.claim_rest();
            } else {
                if f == Some(2) {
                    cx.unchanged();
                }
                if f == Some(3) {
                    cx.unchanged_unclaimed();
                }
                cx.claim(0);
            }
            Ok(ValueId::UNIT)
        }
    }

    /// `[x]`: not text, a sibling to a claim.
    struct Mark;

    impl Operation for Mark {
        fn name(&self) -> &'static str {
            "mark"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.args()[0])
        }
    }

    #[test]
    fn a_kept_claim_of_the_rest_stays_one_of_the_rest() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C claims the rest of the text (f = 1): the piece T, not the mark
        // M, which is no text. Run again with f = 2, C publishes nothing
        // new (`Ctx::unchanged`): its last claim stands, of the rest, so M
        // stays free. The claim kept was read as one of usize::MAX
        // siblings, and took M (a page's finisher, its routine ended by a
        // fatal error on values not settled, run again on a stale page:
        // it took the next loop's finishers, inert for good; thumbs at
        // -j8, accl 25360).
        let e = Engine::new();
        let piece = e.register(Arc::new(Piece));
        let keep = e.register(Arc::new(RestOrKeep));
        let mark = e.register(Arc::new(Mark));
        let def = e.register(Arc::new(Def));
        let v = e.values();
        let f = v.field("f");
        let u = e.new_unit();
        let d = e.push(u, def, vec![f.0, v.int(1)]);
        let c = e.push(u, keep, vec![f.0]);
        let m = e.push(u, mark, vec![v.int(0)]);
        let t = e.push(u, piece, vec![v.int(1)]);
        for threads in [1, 4] {
            e.evaluate(threads).unwrap();
            assert_eq!(e.node_info(t).unwrap().claimer, Some(c), "-j{threads}");
            assert_eq!(e.node_info(m).unwrap().claimer, None, "-j{threads}");
            e.replace(d, def, vec![f.0, v.int(2)]);
            e.evaluate(threads).unwrap();
            assert_eq!(e.node_info(t).unwrap().claimer, Some(c), "kept: -j{threads}");
            let i = e.node_info(m).unwrap();
            assert_eq!((i.state, i.claimer), (NodeState::Done, None), "-j{threads}");
            assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
            e.replace(d, def, vec![f.0, v.int(1)]);
        }
    }

    #[test]
    fn a_claim_of_the_rest_is_not_kept_by_a_run_that_keeps_all_but_its_claim() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C claims the rest of the text (f = 1): the piece T is inert. Run
        // again with f = 3, C keeps what it published last but claims
        // nothing (`Ctx::unchanged_unclaimed`: a page's finisher whose
        // routine ended in a fatal error on values not settled, run again
        // on a stale page): T is given back and runs. Kept, the claim held
        // the text after the finisher inert, the page builder never folded
        // it again and the page stayed stale: thumbs at -j8, the job ended
        // at an overview page with its hundred errors (accl 25548).
        let e = Engine::new();
        let piece = e.register(Arc::new(Piece));
        let keep = e.register(Arc::new(RestOrKeep));
        let def = e.register(Arc::new(Def));
        let v = e.values();
        let f = v.field("f");
        let u = e.new_unit();
        let d = e.push(u, def, vec![f.0, v.int(1)]);
        let c = e.push(u, keep, vec![f.0]);
        let t = e.push(u, piece, vec![v.int(1)]);
        for threads in [1, 4] {
            e.evaluate(threads).unwrap();
            assert_eq!(e.node_info(t).unwrap().claimer, Some(c), "-j{threads}");
            e.replace(d, def, vec![f.0, v.int(3)]);
            e.evaluate(threads).unwrap();
            let i = e.node_info(t).unwrap();
            assert_eq!((i.state, i.claimer), (NodeState::Done, None), "given back: -j{threads}");
            assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
            e.replace(d, def, vec![f.0, v.int(1)]);
        }
    }

    /// The claimer (raw id + 1; 0: none) whose claim takes a
    /// `KeepTaken` node while it runs and gives it back, once.
    static TAKE_BY: AtomicU64 = AtomicU64::new(0);

    /// `[f, h, x]`: reads f and defines h = x; where f is 2 and `TAKE_BY`
    /// names a claimer, that claimer takes it and gives it back while it
    /// runs, and it publishes nothing new (`Ctx::unchanged`), as a run
    /// whose reads stood does (`Ctx::last_run_stands`).
    struct KeepTaken;

    impl Operation for KeepTaken {
        fn name(&self) -> &'static str {
            "keep_taken"
        }

        fn text(&self) -> bool {
            true
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            let f = cx.read(crate::values::Field(cx.args()[0]))?.and_then(|x| v.as_int(x));
            let by = TAKE_BY.swap(0, Ordering::AcqRel);
            if f == Some(2) && by != 0 {
                let c = cx.eng.node(NodeId::from_raw(by - 1)).clone();
                super::apply_claim(cx.eng, None, &c, 1);
                assert!(cx.me.taken(), "taken by the claim");
                super::apply_claim(cx.eng, None, &c, 0);
                cx.unchanged();
                return Ok(ValueId::UNIT);
            }
            cx.define(crate::values::Field(cx.args()[1]), cx.args()[2]);
            Ok(ValueId::UNIT)
        }
    }

    #[test]
    fn a_run_that_keeps_its_record_commits_nothing_where_a_claim_took_that_record() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // T defines h. Run again (f = 2), it publishes nothing new
        // (`Ctx::unchanged`, as a run whose reads stood), and meanwhile
        // the claim of C takes it, withdrawing its record, and gives it
        // back. Its commit kept the node's record as it was then, none:
        // T's record had this run's reads and no definition, and its next
        // run, woken as this one was, stood on it, every read holding.
        // T defined nothing for good (SerbianDateLat at -j4: the
        // paragraph after a verbatim block left out of the PDF, its
        // stood run ending after the verbatim's `\begin` claimed it and
        // gave it back).
        let e = Engine::new();
        let keep = e.register(Arc::new(KeepTaken));
        let claimer = e.register(Arc::new(Claimer));
        let def = e.register(Arc::new(Def));
        let v = e.values();
        let (f, h) = (v.field("f"), v.field("h"));
        let u = e.new_unit();
        let d = e.push(u, def, vec![f.0, v.int(1)]);
        let c = e.push(u, claimer, vec![v.int(0)]);
        let t = e.push(u, keep, vec![f.0, h.0, v.int(7)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.defined_by_live(h), vec![(t, v.int(7))]);
        TAKE_BY.store(c.raw() + 1, Ordering::Release);
        e.replace(d, def, vec![f.0, v.int(2)]);
        e.evaluate(1).unwrap();
        assert_eq!(TAKE_BY.load(Ordering::Acquire), 0, "the claim took T in its run");
        let i = e.node_info(t).unwrap();
        assert_eq!((i.state, i.claimer), (NodeState::Done, None), "given back");
        assert_eq!(e.defined_by_live(h), vec![(t, v.int(7))], "T's definition, run again");
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }

    /// `[f, x]`: defines f = x.
    struct Def;

    impl Operation for Def {
        fn name(&self) -> &'static str {
            "def"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.define(crate::values::Field(cx.args()[0]), cx.args()[1]);
            Ok(cx.args()[1])
        }
    }

    #[test]
    fn a_node_removed_gives_back_what_it_held_whatever_the_labels_became() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C holds T0 and T1. C is removed; its give-back pauses after
        // reading claim_end while the segment is relabelled evenly (a
        // rebalance, as a placement that finds the labels used up makes
        // one). T0 and T1 go back however their labels moved.
        let e = Engine::new();
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let c = e.push(u, claimer, vec![v.int(2)]);
        let ts: Vec<NodeId> = (0..3).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        e.evaluate(1).unwrap();
        assert_eq!(e.claimed(c), vec![ts[0], ts[1]]);
        // (the four spread over the segment, then thirty after them in the
        // gap after T2: the relabel below spreads them all, and T0 and T1
        // land below the label C had)
        let seg = e.node(ts[0]).seg_hint();
        assert!(e.order.rebalance(&e, seg, 0));
        for k in 0..30 {
            e.push(u, text, vec![v.int(10 + k)]);
        }
        e.evaluate(1).unwrap();
        let c_at = e.node(c).pos_hint();
        let b = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(b.clone());
        PAUSE_AT.store(c.raw() + 1, Ordering::Release);
        let moved = std::thread::scope(|s| {
            let er = &e;
            let remover = s.spawn(move || er.remove(c));
            b.wait();
            let seg = e.node(ts[0]).seg_hint();
            e.order.rebalance(&e, seg, 0);
            let moved = e.node(ts[0]).pos_hint() < c_at;
            b.wait();
            remover.join().unwrap();
            moved
        });
        *PAUSE.lock().unwrap() = None;
        assert!(moved, "the relabel moved T0 below the label C had ({c_at:?})");
        for (k, &t) in ts.iter().enumerate() {
            let i = e.node_info(t).unwrap();
            assert!(
                i.state != NodeState::Inert && i.claimer.is_none(),
                "T{k} still held by {:?}",
                i.claimer.map(|n| n.raw())
            );
        }
    }

    /// `[]`: places a `Kid` after itself.
    struct PlaceKid(crate::api::OpId);

    impl Operation for PlaceKid {
        fn name(&self) -> &'static str {
            "place_kid"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.follow(self.0, vec![]);
            Ok(ValueId::UNIT)
        }
    }

    /// `[]`: places a `Text` as its child.
    struct Kid(crate::api::OpId);

    impl Operation for Kid {
        fn name(&self) -> &'static str {
            "kid"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.child(self.0, vec![cx.values().int(5)]);
            Ok(ValueId::UNIT)
        }
    }

    #[test]
    fn a_node_relocated_to_a_place_gone_takes_its_placements_with_it() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // K, placed by P, with its child L, is moved back to after A, which
        // is removed meanwhile: K has nowhere to go and is removed, and L,
        // past where K was going, is no mover. L goes with K. Its record
        // was cleared before its placements were looked up, which found
        // none: amsldoc at sixteen threads left a finisher's page writer
        // on the line, its placer gone (note-intermittents §2).
        let e = Engine::new();
        let text = e.register(Arc::new(Text));
        let kid = e.register(Arc::new(Kid(text)));
        let place_kid = e.register(Arc::new(PlaceKid(kid)));
        let v = e.values();
        let u = e.new_unit();
        let a = e.push(u, text, vec![v.int(1)]);
        e.push(u, text, vec![v.int(2)]);
        let p = e.push(u, place_kid, vec![]);
        e.evaluate(1).unwrap();
        let of = |name: &str| {
            e.order(u)
                .into_iter()
                .find(|&n| e.node_info(n).is_some_and(|i| i.op == name))
                .unwrap()
        };
        let k = of("kid");
        let l = e
            .order(u)
            .into_iter()
            .find(|&n| e.node_info(n).is_some_and(|i| i.parent == Some(k)))
            .unwrap();
        e.remove(a);
        let mut st = super::CommitStats::default();
        let moved = super::relocate(
            &e,
            None,
            p,
            e.node(k),
            super::Target::After(a),
            &Default::default(),
            &mut st,
        );
        assert!(!moved, "K had nowhere to go");
        assert_eq!(e.node(k).state(), crate::node::State::Gone);
        assert_eq!(e.node(l).state(), crate::node::State::Gone, "K's child L");
        let bad: Vec<String> = e
            .check_invariants()
            .into_iter()
            .filter(|m| m.contains("holding it no more"))
            .collect();
        assert!(bad.is_empty(), "{bad:?}");
    }

    /// `[f, k]`: opens a scope after itself and defines f = k inside it.
    struct Opens;

    impl Operation for Opens {
        fn name(&self) -> &'static str {
            "opens"
        }

        fn effect(&self, _: &[ValueId], _: &crate::values::Values) -> crate::api::Effect {
            crate::api::Effect::Scope(crate::api::Brackets {
                closes: 0,
                opens: 1,
                before: false,
            })
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let (f, k) = (crate::values::Field(cx.args()[0]), cx.args()[1]);
            cx.define_with(f, k, crate::api::Locality::Scope);
            Ok(k)
        }
    }

    /// `[f]`: outputs the definition of f reaching it.
    struct Reads;

    impl Operation for Reads {
        fn name(&self) -> &'static str {
            "reads"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.read(crate::values::Field(cx.args()[0]))?.unwrap_or(ValueId::UNIT))
        }
    }

    /// `[f, x]`: defines f = x, and predicts it.
    struct PredDef;

    impl Operation for PredDef {
        fn name(&self) -> &'static str {
            "pred_def"
        }

        fn predicted_defs(
            &self,
            args: &[ValueId],
            _values: &crate::values::Values,
        ) -> Option<Vec<(crate::values::Field, ValueId)>> {
            Some(vec![(crate::values::Field(args[0]), args[1])])
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.define(crate::values::Field(cx.args()[0]), cx.args()[1]);
            Ok(cx.args()[1])
        }
    }

    #[test]
    fn a_prediction_its_node_confirms_before_its_placer_walks_still_reasks_the_readers_after() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // D defines f = 5, R after it reads f. C is placed between them
        // with f = 7 predicted, and runs and commits before its placer's
        // walk for the prediction (the commit queues what it placed, then
        // walks: another worker may run it between): its run defines what
        // was predicted, so its commit changes nothing and walks nothing.
        // The placer's walk is still owed: R reads 7 (floats2col at -j16,
        // a finisher's `\@currlist`, "Float(s) lost", #40).
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let pred_def = e.register(Arc::new(PredDef));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        let d = e.push(u, def, vec![f, v.int(5)]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(5));
        let id = NodeId::from_raw(e.nodes.reserve() as u64);
        let (node, pred) = super::built(&e, u, None, pred_def, vec![f, v.int(7)], id);
        let c = super::place_after(&e, d, node, pred);
        crate::sched::enqueue(
            &e,
            None,
            &c,
            crate::node::Wake {
                by: None,
                cause: crate::api::Cause::Created { by: None },
                at_ns: e.now_ns(),
            },
        );
        e.evaluate(1).unwrap();
        assert_eq!(e.output(c.id).and_then(|o| v.as_int(o)), Some(7), "C ran");
        let mut st = super::CommitStats::default();
        super::settle_predictions(&e, None, &c, &mut st);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(7), "R reads C's f");
    }

    #[test]
    fn two_closes_filed_before_either_walk_reask_the_readers_after_both() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // B opens a scope and defines f in it; X, Y and R read f, R last.
        // X's and Y's runs each find a close, filed one after the other
        // before either walk: X's walk, from depths that already have Y's
        // close, stops at Y (past it the depths agree), and Y's, from a
        // depth X's close already brought to 0, stops at itself. R read f
        // inside the scope and now finds none: it has to run again
        // (amsldoc at sixteen threads: the readers after an environment's
        // \begin kept its scope kind, note-intermittents §1).
        let e = Engine::new();
        let opens = e.register(Arc::new(Opens));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        e.push(u, opens, vec![f, v.int(7)]);
        let x = e.push(u, reads, vec![f]);
        let y = e.push(u, reads, vec![f]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(7));
        let close = crate::api::Brackets {
            closes: 1,
            opens: 0,
            before: false,
        };
        let file = |n: NodeId| {
            let node = e.node(n);
            let (_, mut inner) = super::own_write(&e, node).expect("on the line");
            super::file_brackets(&e, &mut inner, node, node.pos_hint(), close).expect("a change")
        };
        let (ox, oy) = (file(x), file(y));
        let mut st = super::CommitStats::default();
        super::reask_after_effect(&e, None, e.node(x), e.node(x).pos_hint(), ox, close, &mut st);
        super::reask_after_effect(&e, None, e.node(y), e.node(y).pos_hint(), oy, close, &mut st);
        assert_ne!(
            e.node(r).state(),
            crate::node::State::Clean,
            "R kept f, which both closes hide from it"
        );
    }

    #[test]
    fn two_closes_one_commit_filed_reask_the_readers_after_both() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // As above, but one commit files both closes (a node's and its new
        // placement's) and walks them: its walks took the other close for
        // its own, no race, and each stopped where the other agreed with
        // it. R read f inside the scope and now finds none (msc at four
        // threads: a reader kept `[14, 1, 0, 1, 1, ()]` but now none, a
        // paragraph set at the full width).
        let e = Engine::new();
        let opens = e.register(Arc::new(Opens));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        e.push(u, opens, vec![f, v.int(7)]);
        let x = e.push(u, reads, vec![f]);
        let y = e.push(u, reads, vec![f]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(7));
        let close = crate::api::Brackets {
            closes: 1,
            opens: 0,
            before: false,
        };
        let _filing = super::Filing::begin();
        let file = |n: NodeId| {
            let node = e.node(n);
            let (_, mut inner) = super::own_write(&e, node).expect("on the line");
            super::file_brackets(&e, &mut inner, node, node.pos_hint(), close).expect("a change")
        };
        let (ox, oy) = (file(x), file(y));
        let mut st = super::CommitStats::default();
        super::reask_after_effect(&e, None, e.node(x), e.node(x).pos_hint(), ox, close, &mut st);
        super::reask_after_effect(&e, None, e.node(y), e.node(y).pos_hint(), oy, close, &mut st);
        assert_ne!(
            e.node(r).state(),
            crate::node::State::Clean,
            "R kept f, which both closes hide from it"
        );
    }

    #[test]
    fn a_walk_owed_from_a_label_goes_from_there_when_the_node_is_lifted() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // D defines f before R. A commit of D takes f back under its lock,
        // its walk to go after it; D is lifted and lands after R before
        // that walk goes, so the walk starts where D then stands, past R.
        // R read D's f and now finds none: it has to run again (layout_d
        // at four threads: a page's finisher took its \@currlist back and
        // was moved past a paragraph whose append stood on it, its floats
        // listed twice, "Float(s) lost").
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        let d = e.push(u, def, vec![f, v.int(5)]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(5));
        let dn = e.node(d);
        let walking = super::Walking::new(dn);
        {
            let (_, mut inner) = super::own_write(&e, dn).expect("on the line");
            let p = dn.pos_hint();
            let m = inner.defs.get_mut(&crate::values::Field(f)).expect("f filed");
            assert!(m.remove(&p).is_some(), "D's f at its label");
            walking.add(std::iter::once(crate::values::Field(f)));
        }
        let mut st = super::CommitStats::default();
        assert!(super::relocate(
            &e,
            None,
            d,
            dn,
            super::Target::After(r),
            &Default::default(),
            &mut st
        ));
        drop(walking);
        assert_ne!(
            e.node(r).state(),
            crate::node::State::Clean,
            "R kept the f D took back where it stood"
        );
    }

    #[test]
    fn a_walk_that_stopped_at_a_node_goes_from_where_the_node_stood() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // D defines f before H and R. D's f moves, and the walk for it stopped
        // at H, which had not committed; H commits, and is lifted and lands
        // after R before it goes on with that walk. R has to run again.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let (f, g) = (v.field("f").0, v.field("g").0);
        let u = e.new_unit();
        let d = e.push(u, def, vec![f, v.int(5)]);
        let h = e.push(u, def, vec![g, v.int(1)]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|o| v.as_int(o)), Some(5));
        let (dn, hn) = (e.node(d), e.node(h));
        {
            let (_, mut inner) = super::own_write(&e, dn).expect("on the line");
            let p = dn.pos_hint();
            let m = inner.defs.get_mut(&crate::values::Field(f)).expect("f filed");
            m.get_mut(&p).expect("D's f at its label").value = v.int(6);
        }
        hn.stopped.lock().add(crate::values::Field(f), 0);
        let mut st = super::CommitStats::default();
        assert!(super::relocate(
            &e,
            None,
            h,
            hn,
            super::Target::After(r),
            &Default::default(),
            &mut st
        ));
        super::walk_stopped(&e, None, hn, hn.pos_hint(), hn.seg_hint(), &[], &mut st);
        assert_ne!(e.node(r).state(), crate::node::State::Clean, "R kept D's older f");
    }

    #[test]
    fn a_walk_is_not_left_with_a_node_moved_since_it_was_found() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A walk of f finds H, not committed, before R, and before it is left
        // there H is moved past R, its list of walks taken with none in it.
        // Left with H all the same, the walk went on from past R.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let (f, g) = (v.field("f").0, v.field("g").0);
        let u = e.new_unit();
        let d = e.push(u, def, vec![f, v.int(5)]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        let h = e.insert_after(d, def, vec![g, v.int(1)]);
        let hn = e.node(h);
        let at = hn.pos_hint();
        let mut st = super::CommitStats::default();
        let f = crate::values::Field(f);
        assert!(hn.is_hole() && super::stop_at(&e, None, (at, h), f, 0, &mut st));
        hn.stopped.lock().take();
        assert!(super::relocate(
            &e,
            None,
            d,
            hn,
            super::Target::After(r),
            &Default::default(),
            &mut st
        ));
        assert!(hn.is_hole());
        assert!(
            !super::stop_at(&e, None, (at, h), f, 0, &mut st),
            "the walk is left past R"
        );
    }

    #[test]
    fn a_walk_that_stops_where_a_node_landed_stays_there() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // H, not committed, is moved from after R to before it; a walk stops
        // at it there before its mover has gone on with the walks from its
        // old place. That walk is H's to go on with, from before R.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let reads = e.register(Arc::new(Reads));
        let v = e.values();
        let (f, g) = (v.field("f").0, v.field("g").0);
        let u = e.new_unit();
        let d = e.push(u, def, vec![f, v.int(5)]);
        let r = e.push(u, reads, vec![f]);
        e.evaluate(1).unwrap();
        let h = e.insert_after(r, def, vec![g, v.int(1)]);
        let hn = e.node(h);
        let f = crate::values::Field(f);
        let mut st = super::CommitStats::default();
        let left = super::lift(&e, hn, None).expect("on the line");
        assert!(
            super::land(
                &e,
                hn,
                (d, None),
                None,
                &|| (d, None),
                (None, None),
                &Default::default(),
                left.hole
            )
            .is_some()
        );
        let at = hn.pos_hint();
        assert!(at < e.node(r).pos_hint());
        assert!(super::stop_at(&e, None, (at, h), f, 0, &mut st));
        super::lifted_walks(&e, None, hn, left, &mut st);
        assert_eq!(hn.stopped.lock().take(), vec![(f, 0)], "the mover took the walk along");
    }

    #[test]
    fn a_relations_input_is_found_while_its_segment_splits() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // F defines f, then D, nearer, defines it again before N. Nodes placed
        // between F and D split D's segment over and over. A relation at N
        // adds to D's value at every moment, never to F's.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        e.push(u, def, vec![f, v.int(5)]);
        for k in 0..600 {
            e.push(u, text, vec![v.int(k)]);
        }
        let at = e.push(u, text, vec![v.int(-1)]);
        e.push(u, def, vec![f, v.int(7)]);
        for k in 0..600 {
            e.push(u, text, vec![v.int(k)]);
        }
        let n = e.push(u, text, vec![v.int(-2)]);
        e.evaluate(1).unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        let f = crate::values::Field(f);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while !done.load(Ordering::Acquire) {
                        let x = super::rel_value_at(&e, f, n, crate::api::Rel::Add(1));
                        if v.as_int(x) != Some(8) {
                            done.store(true, Ordering::Release);
                            panic!("a step from {:?}, not from 7", v.as_int(x).map(|x| x - 1));
                        }
                    }
                });
            }
            for k in 0..20_000 {
                if done.load(Ordering::Acquire) {
                    break;
                }
                e.insert_after(at, text, vec![v.int(k)]);
            }
            done.store(true, Ordering::Release);
        });
    }

    /// `[f]`: f stepped by one.
    struct Step;

    impl Operation for Step {
        fn name(&self) -> &'static str {
            "step"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.define_rel(crate::values::Field(cx.args()[0]), 1);
            Ok(ValueId::UNIT)
        }
    }

    #[test]
    fn a_relation_moved_back_past_a_walk_is_put_right() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // D defines f at a segment's end and N steps it at the start of the
        // next. D's value moves; its walk has looked at D's segment and is
        // about to go on when a rebalance moves N back into it.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let step = e.register(Arc::new(Step));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        let ts: Vec<NodeId> = (0..400).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        let k = (100..399)
            .find(|&k| e.node(ts[k]).seg_hint() != e.node(ts[k + 1]).seg_hint())
            .expect("two segments");
        let d = e.insert_after(ts[k], def, vec![f, v.int(5)]);
        let n = e.insert_after(ts[k + 1], step, vec![f]);
        e.evaluate(1).unwrap();
        let f = crate::values::Field(f);
        let (dn, nn) = (e.node(d), e.node(n));
        assert_ne!(dn.seg_hint(), nn.seg_hint());
        let filed = || {
            let (_, inner) = super::own_write(&e, nn).expect("on the line");
            v.as_int(inner.defs[&f].get(&nn.pos_hint()).expect("N's f").value)
        };
        assert_eq!(filed(), Some(6));
        let looked = {
            let (seg, mut inner) = super::own_write(&e, dn).expect("on the line");
            let p = dn.pos_hint();
            inner.defs.get_mut(&f).and_then(|m| m.get_mut(&p)).expect("D's f").value = v.int(8);
            (seg.id, seg.lo, e.layout_gen.load(Ordering::Acquire))
        };
        let mut more = 1;
        while nn.seg_hint() != dn.seg_hint() {
            assert!(more < 1 << 40, "N never moved to D's segment");
            e.order.rebalance(&e, nn.seg_hint(), more);
            more *= 2;
        }
        let mut st = super::CommitStats::default();
        super::reask_later(&e, None, f, looked, d, &mut st);
        assert_eq!(filed(), Some(9), "N stands on D's older f");
    }

    #[test]
    fn a_walk_goes_from_where_its_definition_stands_after_a_split() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // E, D and N stand together: E and D define f, N steps it. D's value
        // moves, and before its walk begins their segment splits, twice, so
        // that E and D are in new segments, not the same. The walk is D's: it
        // does not stop at E, which it meets first from the old segment.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let step = e.register(Arc::new(Step));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        let a = e.push(u, text, vec![v.int(-1)]);
        let x = e.push(u, def, vec![f, v.int(1)]);
        let b = e.push(u, text, vec![v.int(-2)]);
        let d = e.push(u, def, vec![f, v.int(5)]);
        let n = e.push(u, step, vec![f]);
        e.evaluate(1).unwrap();
        let f = crate::values::Field(f);
        let (dn, nn) = (e.node(d), e.node(n));
        let (pos, seg) = {
            let (seg, mut inner) = super::own_write(&e, dn).expect("on the line");
            let p = dn.pos_hint();
            inner.defs.get_mut(&f).and_then(|m| m.get_mut(&p)).expect("D's f").value = v.int(8);
            (p, seg.id)
        };
        let mut k = 0;
        let mut until = |at: NodeId, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(k < 10_000, "no split");
                e.insert_after(at, text, vec![v.int(k)]);
                k += 1;
            }
        };
        let of = |n: NodeId| e.node(n).seg_hint();
        until(b, &|| of(d) != of(x));
        until(a, &|| of(x) != seg);
        assert!(of(d) != seg && of(d) != of(x));
        let mut st = super::CommitStats::default();
        super::reask(&e, None, f, pos, seg, d, &mut st);
        let (_, inner) = super::own_write(&e, nn).expect("on the line");
        let got = inner.defs[&f].get(&nn.pos_hint()).expect("N's f").value;
        assert_eq!(v.as_int(got), Some(9), "N stands on D's older f");
    }

    /// `[s, x]`: contributes x to s.
    struct Gives;

    impl Operation for Gives {
        fn name(&self) -> &'static str {
            "gives"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.contribute(crate::values::Field(cx.args()[0]), cx.args()[1]);
            Ok(cx.args()[1])
        }
    }

    /// `[s]`: outputs the fold of s before it.
    struct Folds;

    impl Operation for Folds {
        fn name(&self) -> &'static str {
            "folds"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.fold(crate::values::Field(cx.args()[0]), None, None)
        }
    }

    #[test]
    fn a_contribution_taken_back_is_walked_from_where_it_stood() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C gives s an item before R folds it. A commit of C takes it back
        // under its lock, its range readers to be asked after; C is moved past
        // R before they are. R has to run again.
        for removed in [false, true] {
            let e = Engine::new();
            let gives = e.register(Arc::new(Gives));
            let folds = e.register(Arc::new(Folds));
            let v = e.values();
            let s = v.field("s").0;
            let u = e.new_unit();
            let c = e.push(u, gives, vec![s, v.int(5)]);
            let r = e.push(u, folds, vec![s]);
            e.evaluate(1).unwrap();
            let had = e.output(r);
            let f = crate::values::Field(s);
            let cn = e.node(c);
            let walking = super::Walking::new(cn);
            {
                let (_, mut inner) = super::own_write(&e, cn).expect("on the line");
                let p = cn.pos_hint();
                assert!(inner.contribs.get_mut(&f).is_some_and(|m| m.remove(&p).is_some()));
                inner.resum(&e, f);
                walking.add_ranges(std::iter::once(f));
            }
            let mut st = super::CommitStats::default();
            if removed {
                super::unfile(&e, None, cn);
            } else {
                assert!(super::relocate(
                    &e,
                    None,
                    c,
                    cn,
                    super::Target::After(r),
                    &Default::default(),
                    &mut st
                ));
            }
            drop(walking);
            assert_ne!(
                e.node(r).state(),
                crate::node::State::Clean,
                "R kept what C took back (removed: {removed}): {had:?}"
            );
        }
    }

    #[test]
    fn a_node_moved_while_it_commits_asks_the_reader_its_commit_asked() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C commits what it gives s where it stands before R, and asks R, which
        // runs on it and is done while C's commit goes on. C's placer now moves C
        // past R: R reads s without it, and is asked again.
        let e = Engine::new();
        let gives = e.register(Arc::new(Gives));
        let folds = e.register(Arc::new(Folds));
        let v = e.values();
        let s = v.field("s").0;
        let u = e.new_unit();
        let c = e.push(u, gives, vec![s, v.int(5)]);
        let r = e.push(u, folds, vec![s]);
        e.evaluate(1).unwrap();
        let had = e.output(r);
        let (cn, rn) = (e.node(c), e.node(r));
        cn.committing.store(true, Ordering::SeqCst);
        let ask = || {
            crate::sched::mark_stale(
                &e,
                None,
                rn,
                crate::node::Wake {
                    by: Some(c),
                    cause: crate::Cause::Range {
                        field: crate::values::Field(s),
                        by: c,
                    },
                    at_ns: 0,
                },
            )
        };
        assert!(ask(), "C's commit asks R");
        e.evaluate(1).unwrap();
        assert_eq!(rn.state(), crate::node::State::Clean);
        assert!(!ask(), "once for all C's commit has published");
        let mut st = super::CommitStats::default();
        let to = super::Target::After(r);
        assert!(super::relocate(&e, None, c, cn, to, &Default::default(), &mut st));
        assert_ne!(rn.state(), crate::node::State::Clean, "R kept what C gave it before");
        cn.committing.store(false, Ordering::SeqCst);
        e.evaluate(1).unwrap();
        assert_ne!(e.output(r), had);
    }

    /// `[s, t]`: folds `t`, and going on from its last run's state has what that
    /// one folded; then reads the first contribution to `s`, which it parks on.
    struct Keeps;

    impl Operation for Keeps {
        fn name(&self) -> &'static str {
            "keeps"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let [s, t] = [0, 1].map(|i| crate::values::Field(cx.args()[i]));
            let sum = match cx.resumed() {
                Some(x) => x,
                None => cx.fold(t, None, None)?,
            };
            let first = cx.next_contribution(s, None)?;
            cx.park(sum);
            cx.parked_on(s);
            Ok(cx.values().list(vec![first.map_or(ValueId::UNIT, |x| x.1), sum]))
        }
    }

    /// `[f]`: the first contribution to `f`, which going on from its last run's state
    /// it has of that one; parks on the next.
    struct First;

    impl Operation for First {
        fn name(&self) -> &'static str {
            "first"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let f = crate::values::Field(cx.args()[0]);
            let first = match cx.resumed() {
                Some(x) => {
                    met(cx, 1)?;
                    x
                }
                None => cx.next_contribution(f, None)?.map_or(ValueId::UNIT, |x| x.1),
            };
            cx.park(first);
            cx.parked_on(f);
            Ok(first)
        }
    }

    /// How far the two are: 0 the node that takes back has not begun, 1 it has, 2 the
    /// reader's commit has said that it commits, 3 it has been asked.
    static ASKED: AtomicU64 = AtomicU64::new(u64::MAX);

    /// Waits for step `k`: the worker gives what it has queued away meanwhile.
    fn met(cx: &mut Ctx<'_>, k: u64) -> Result<(), Stop> {
        let t = std::time::Instant::now();
        while ASKED.load(Ordering::SeqCst) < k && t.elapsed() < Duration::from_secs(10) {
            cx.tick(1)?;
            std::thread::yield_now();
        }
        Ok(())
    }

    fn until(what: impl Fn() -> bool) {
        let t = std::time::Instant::now();
        while !what() && t.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
    }

    /// `[f, x]`: contributes x to f; where x is the unit nothing, once the reader's
    /// commit is under way.
    struct TakesBack;

    impl Operation for TakesBack {
        fn name(&self) -> &'static str {
            "takes_back"
        }

        fn contributes(&self, args: &[ValueId], _: &crate::values::Values, f: crate::values::Field) -> bool {
            args[0] == f.0
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let x = cx.args()[1];
            if x == ValueId::UNIT {
                ASKED.store(1, Ordering::SeqCst);
                met(cx, 2)?;
            } else {
                cx.contribute(crate::values::Field(cx.args()[0]), x);
            }
            Ok(x)
        }
    }

    /// R, woken by the answer it parked on, goes on from its state and commits. As it
    /// does, D takes back what R has of it: R is asked, to run again after its commit,
    /// and is told that what it kept has moved. Its commit is not to forget that it was.
    #[test]
    fn a_reader_asked_as_it_commits_is_told_that_what_it_kept_moved() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let first = e.register(Arc::new(First));
        let gives = e.register(Arc::new(Gives));
        let takes = e.register(Arc::new(TakesBack));
        let v = e.values();
        let f = v.field("f");
        let u = e.new_unit();
        let r = e.push(u, first, vec![f.0]);
        let d = e.push(u, takes, vec![f.0, v.int(1)]);
        let b = e.push(u, gives, vec![f.0, v.int(2)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r), Some(v.int(1)));
        ASKED.store(0, Ordering::SeqCst);
        let weak = Arc::downgrade(&e);
        e.set_move_hook(Box::new(move |at, _, n| {
            if at == "filing"
                && n == r
                && ASKED.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst).is_ok()
                && let Some(e) = weak.upgrade()
            {
                let asked = || e.node(r).state() == crate::node::State::RunningDirty;
                until(asked);
                // (D's walk done with it: it says so again after)
                std::thread::sleep(Duration::from_millis(20));
                if asked() {
                    ASKED.store(3, Ordering::SeqCst);
                }
            }
        }));
        let more = crate::node::Wake {
            by: Some(b),
            cause: crate::Cause::Range { field: f, by: b },
            at_ns: 0,
        };
        assert!(crate::sched::mark_dirty_now(&e, None, e.node(r), more));
        e.replace(d, takes, vec![f.0, ValueId::UNIT]);
        e.evaluate(2).unwrap();
        assert_eq!(ASKED.load(Ordering::SeqCst), 3, "asked as it committed");
        assert_eq!(e.output(r), Some(v.int(2)));
        assert_eq!(e.check_invariants(), Vec::<String>::new());
    }

    /// `[f, x]`: defines f as x.
    struct Defines;

    impl Operation for Defines {
        fn name(&self) -> &'static str {
            "defines"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.define(crate::values::Field(cx.args()[0]), cx.args()[1]);
            Ok(cx.args()[1])
        }
    }

    /// `[s, t]`: reads `t`, and going on from its last run's state has what that one
    /// read; then the first contribution to `s`, which it parks on. Calls what it
    /// holds as it begins.
    struct KeepsRead(Box<dyn Fn() + Send + Sync>);

    impl Operation for KeepsRead {
        fn name(&self) -> &'static str {
            "keeps_read"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            (self.0)();
            let [s, t] = [0, 1].map(|i| crate::values::Field(cx.args()[i]));
            let had = match cx.resumed() {
                Some(x) => x,
                None => cx.read(t)?.unwrap_or(ValueId::UNIT),
            };
            let first = cx.next_contribution(s, None)?;
            cx.park(had);
            cx.parked_on(s);
            Ok(cx.values().list(vec![first.map_or(ValueId::UNIT, |x| x.1), had]))
        }
    }

    /// R has read t, and is asked as that is another; it is asked for s as well, which
    /// it parked on, and its run ends undone for it: before it has looked why it was
    /// asked, after. The next one answers both.
    fn undone(way: &'static str) {
        let line = [0, 1, 2].map(NodeId::from_raw);
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let v = e.values();
        let (s, t) = (v.field("s"), v.field("t"));
        let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // (asks the third node of the text for s, once it is on)
        let asks = |at: &'static str| {
            let (weak, on) = (Arc::downgrade(&e), on.clone());
            move || {
                if at == way
                    && on.swap(false, Ordering::SeqCst)
                    && let Some(e) = weak.upgrade()
                {
                    let filled = crate::node::Wake {
                        by: Some(line[0]),
                        cause: crate::Cause::Range { field: s, by: line[0] },
                        at_ns: 0,
                    };
                    assert!(crate::sched::mark_dirty_now(&e, None, e.node(line[2]), filled));
                }
            }
        };
        let gives = e.register(Arc::new(Gives));
        let defines = e.register(Arc::new(Defines));
        let keeps = e.register(Arc::new(KeepsRead(Box::new(asks("looked")))));
        let u = e.new_unit();
        let b = e.push(u, gives, vec![s.0, v.int(1)]);
        let c = e.push(u, defines, vec![t.0, v.int(2)]);
        let r = e.push(u, keeps, vec![s.0, t.0]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r), Some(v.list(vec![v.int(1), v.int(2)])));
        let ask = asks("begins");
        e.set_move_hook(Box::new(move |at, _, n| {
            if at == "begins" && n == r {
                ask();
            }
        }));
        assert_eq!([b, c, r], line);
        on.store(true, Ordering::SeqCst);
        e.replace(c, defines, vec![t.0, v.int(20)]);
        e.evaluate(1).unwrap();
        assert!(!on.load(Ordering::SeqCst), "asked, {way}");
        assert_eq!(e.unheld(), Vec::<String>::new(), "{way}");
        assert_eq!(e.output(r), Some(v.list(vec![v.int(1), v.int(20)])), "{way}");
    }

    #[test]
    fn a_run_that_ends_undone_leaves_the_next_one_its_cause() {
        undone("begins");
        undone("looked");
    }

    /// `[f, g]`: the first contribution to `f`, read by each run, one that goes on from
    /// the last one's state too; parks on `g`.
    struct ReadsAgain;

    impl Operation for ReadsAgain {
        fn name(&self) -> &'static str {
            "reads_again"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let [f, g] = [0, 1].map(|i| crate::values::Field(cx.args()[i]));
            cx.resumed();
            let x = cx.next_contribution(f, None)?.map_or(ValueId::UNIT, |x| x.1);
            cx.park(x);
            cx.parked_on(g);
            Ok(x)
        }
    }

    /// A node that goes on from its state and makes a read again has one reader filed
    /// for it, not one for each of its commits.
    #[test]
    fn a_read_made_again_by_a_run_that_went_on_leaves_no_reader_behind() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Engine::new();
        let gives = e.register(Arc::new(Gives));
        let again = e.register(Arc::new(ReadsAgain));
        let v = e.values();
        let (f, g) = (v.field("f"), v.field("g"));
        let u = e.new_unit();
        let a = e.push(u, gives, vec![f.0, v.int(1)]);
        let r = e.push(u, again, vec![f.0, g.0]);
        e.evaluate(1).unwrap();
        for _ in 0..20 {
            let woke = crate::node::Wake {
                by: Some(a),
                cause: crate::Cause::Changed { field: g, site: None },
                at_ns: 0,
            };
            assert!(crate::sched::mark_dirty_now(&e, None, e.node(r), woke));
            e.evaluate(1).unwrap();
        }
        let filed = e.ranges.holding(f, e.node(a).pos_hint());
        let live = filed.iter().filter(|x| super::live(&e, x.1.node, x.1.serial)).count();
        assert_eq!(live, 1, "of {} on file", filed.len());
        e.replace(a, gives, vec![f.0, v.int(2)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r), Some(v.int(2)));
    }

    #[test]
    fn a_queued_reader_is_told_that_what_it_kept_moved_too() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // R, parked at the hole B was, is queued as that fills. Before it has run
        // C, further on, gives t another value: R goes back far enough for that
        // already and is not asked again, but goes on from its state with what it
        // had folded of t.
        let e = Engine::new();
        let gives = e.register(Arc::new(Gives));
        let keeps = e.register(Arc::new(Keeps));
        let v = e.values();
        let (s, t) = (v.field("s"), v.field("t"));
        let u = e.new_unit();
        let b = e.push(u, gives, vec![s.0, v.int(1)]);
        let c = e.push(u, gives, vec![t.0, v.int(2)]);
        let r = e.push(u, keeps, vec![s.0, t.0]);
        e.evaluate(1).unwrap();
        let had = e.output(r);
        let filled = crate::node::Wake {
            by: Some(b),
            cause: crate::Cause::Range { field: s, by: b },
            at_ns: 0,
        };
        assert!(crate::sched::mark_dirty_now(&e, None, e.node(r), filled));
        e.replace(c, gives, vec![t.0, v.int(20)]);
        e.evaluate(1).unwrap();
        assert_ne!(e.output(r), had);
    }

    #[test]
    fn a_nodes_old_place_is_told_by_a_neighbour_that_stayed() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // E and D define f, D nearer to N, which steps it; B stands between
        // them, right before D. D is lifted; before its old place is walked B is
        // moved to the end and their segment splits. The walk goes from where D
        // stood: N steps E's value now.
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let step = e.register(Arc::new(Step));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let f = v.field("f").0;
        let u = e.new_unit();
        let a = e.push(u, text, vec![v.int(-1)]);
        e.push(u, def, vec![f, v.int(1)]);
        let b = e.push(u, text, vec![v.int(-2)]);
        let d = e.push(u, def, vec![f, v.int(5)]);
        let n = e.push(u, step, vec![f]);
        let z = e.push(u, text, vec![v.int(-3)]);
        e.evaluate(1).unwrap();
        let f = crate::values::Field(f);
        let (bn, dn, nn) = (e.node(b), e.node(d), e.node(n));
        let mut st = super::CommitStats::default();
        let left = super::lift(&e, dn, None).expect("on the line");
        assert!(
            super::land(
                &e,
                dn,
                (z, None),
                None,
                &|| (z, None),
                (None, None),
                &Default::default(),
                left.hole
            )
            .is_some()
        );
        let to_end = super::Target::After(z);
        assert!(super::relocate(&e, None, b, bn, to_end, &Default::default(), &mut st));
        let seg = nn.seg_hint();
        let mut k = 0;
        while nn.seg_hint() == seg {
            assert!(k < 10_000, "no split");
            e.insert_after(a, text, vec![v.int(k)]);
            k += 1;
        }
        super::lifted_walks(&e, None, dn, left, &mut st);
        let (_, inner) = super::own_write(&e, nn).expect("on the line");
        let got = inner.defs[&f].get(&nn.pos_hint()).expect("N's f").value;
        assert_eq!(v.as_int(got), Some(2), "N stands on the f D took along");
    }

    /// C after T0, before T1 to T5; moved after T2. `held`: what it claims before,
    /// by its commit (`Some`) or by a run of it still going, which no record says;
    /// `late`: by one that claims as the move is about to lift it.
    fn a_claimer_moved(held: Option<i64>, going: usize, late: usize) {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let t0 = e.push(u, text, vec![v.int(0)]);
        let c = e.push(u, claimer, vec![v.int(held.unwrap_or(0))]);
        let ts: Vec<NodeId> = (1..6).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        e.evaluate(1).unwrap();
        let cn = e.node(c);
        if going > 0 {
            super::apply_claim(&e, None, cn, going);
        }
        if late > 0 {
            let (weak, once) = (Arc::downgrade(&e), AtomicBool::new(false));
            e.set_move_hook(Box::new(move |at, _, n| {
                if at == "held"
                    && n == c
                    && !once.swap(true, Ordering::SeqCst)
                    && let Some(e) = weak.upgrade()
                {
                    super::apply_claim(&e, None, e.node(c), late);
                }
            }));
        }
        let mut st = super::CommitStats::default();
        let to = super::Target::After(ts[1]);
        assert!(super::relocate(&e, None, t0, cn, to, &Default::default(), &mut st));
        let info = |t: NodeId| e.node_info(t).unwrap();
        for &t in &ts[..2] {
            assert!(info(t).claimer.is_none(), "{t:?} is before C, and held by it");
        }
        e.evaluate(1).unwrap();
        // (what it claims is what follows it where it stands)
        let n = usize::try_from(held.unwrap_or(0)).unwrap();
        assert_eq!(e.claimed(c), ts[2..2 + n.min(3)].to_vec());
        for &t in ts.iter().filter(|t| !e.claimed(c).contains(t)) {
            assert!(
                info(t).state == NodeState::Done && info(t).claimer.is_none(),
                "{t:?} taken"
            );
        }
        e.remove(c);
        e.evaluate(1).unwrap();
        assert!(ts.iter().all(|&t| info(t).state == NodeState::Done), "held by none");
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }

    /// `[op, n]`: no sibling; places a node of `op` that claims its next n.
    struct Within;

    impl Operation for Within {
        fn name(&self) -> &'static str {
            "within"
        }

        fn sibling(&self) -> bool {
            false
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let op = u32::try_from(cx.values().as_int(cx.args()[0]).unwrap()).unwrap();
            cx.follow(crate::api::OpId(op), vec![cx.args()[1]]);
            Ok(ValueId::UNIT)
        }
    }

    /// `[claimer, text]`: no sibling; places a claimer of one after it, a text after
    /// that and another.
    struct Three;

    impl Operation for Three {
        fn name(&self) -> &'static str {
            "three"
        }

        fn sibling(&self) -> bool {
            false
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            let op = |i: usize| crate::api::OpId(u32::try_from(v.as_int(cx.args()[i]).unwrap()).unwrap());
            let (claimer, text) = (op(0), op(1));
            cx.follow(claimer, vec![v.int(1)]);
            cx.follow(text, vec![v.int(7)]);
            cx.follow(text, vec![v.int(8)]);
            Ok(ValueId::UNIT)
        }
    }

    /// `[op, x]`: places one node of `op`, which outputs x.
    struct Parent;

    impl Operation for Parent {
        fn name(&self) -> &'static str {
            "parent"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let op = cx.values().as_int(cx.args()[0]).and_then(|x| u32::try_from(x).ok());
            cx.child(crate::OpId(op.expect("an operation")), vec![cx.args()[1]]);
            Ok(ValueId::UNIT)
        }
    }

    /// `[op, at, x]`: places one node of `op` after `at`, which outputs x.
    struct After;

    impl Operation for After {
        fn name(&self) -> &'static str {
            "after"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let int = |i: usize| u32::try_from(cx.values().as_int(cx.args()[i]).expect("a number")).expect("small");
            let (op, at) = (crate::OpId(int(0)), NodeId::from_raw(u64::from(int(1))));
            cx.follow_after(at, op, vec![cx.args()[2]]);
            Ok(ValueId::UNIT)
        }
    }

    /// Y is placed after X, and X after K. One moves all three, met with Y before X; one
    /// puts Y after X. The first has X in hand as the other has Y: X, the higher,
    /// does not wait for Y, and Y waits for X. They end in the order of their anchors.
    #[test]
    fn two_moves_at_one_tree_end_in_the_order_of_its_anchors() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let after = e.register(Arc::new(After));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let node = |k: i64| e.push(u, text, vec![v.int(k)]);
        let of = |at: NodeId, x: i64| {
            let int = |k: u64| v.int(i64::try_from(k).unwrap());
            let by = e.push(u, after, vec![int(u64::from(text.0)), int(at.raw()), v.int(x)]);
            e.evaluate(1).unwrap();
            (by, e.children(by)[0])
        };
        let (k, _, q) = (node(0), node(1), node(2));
        let (px, x) = of(k, 3);
        let (py, y) = of(x, 4);
        assert!(e.before(k, x) && e.before(x, y));
        let go = |by, n, to| {
            let mut st = super::CommitStats::default();
            super::relocate(&e, None, by, e.node(n), to, &Default::default(), &mut st)
        };
        assert!(go(py, y, super::Target::After(k)));
        assert!(e.before(y, x), "met with Y before X");
        // (1: X is about to be lifted; 2, 3: X, Y are off the line)
        let step = Arc::new(AtomicU64::new(0));
        let wait = |step: &AtomicU64, k: u64| {
            let t = std::time::Instant::now();
            while step.load(Ordering::SeqCst) < k && t.elapsed() < Duration::from_secs(10) {
                std::thread::yield_now();
            }
        };
        let step2 = Arc::clone(&step);
        e.set_move_hook(Box::new(move |w, by, n| {
            if w == "lift" && by == px && n == x {
                let _ = step2.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst);
            } else if w == "land" && ((by == px && n == x) || (by == py && n == y)) && step2.load(Ordering::SeqCst) < 3
            {
                step2.fetch_add(1, Ordering::SeqCst);
                wait(&step2, 3);
            }
        }));
        let (say, done) = std::sync::mpsc::channel();
        for (by, n, to) in [
            (px, k, super::Target::After(q)),
            (py, y, super::Target::AfterChildren(x)),
        ] {
            let (e, say, step) = (Arc::clone(&e), say.clone(), Arc::clone(&step));
            std::thread::spawn(move || {
                if by == py {
                    wait(&step, 1);
                }
                let mut st = super::CommitStats::default();
                let _ = say.send(super::relocate(
                    &e,
                    None,
                    by,
                    e.node(n),
                    to,
                    &Default::default(),
                    &mut st,
                ));
            });
        }
        for _ in 0..2 {
            assert_eq!(done.recv_timeout(Duration::from_secs(25)), Ok(true), "both end");
        }
        assert_eq!(step.load(Ordering::SeqCst), 3, "X and Y were off the line at once");
        assert!(e.before(q, k) && e.before(k, x) && e.before(x, y), "K, X, Y after Q");
    }

    /// Two nodes change places: each is to go after the other, and both are off the
    /// line at once, or one lands before the other does. Neither waits for the other,
    /// nor goes after it to where it went.
    fn change_places(way: &'static str) {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let parent = e.register(Arc::new(Parent));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let of = |x: i64| vec![v.int(i64::from(text.0)), v.int(x)];
        let (p, q) = (e.push(u, parent, of(1)), e.push(u, parent, of(2)));
        e.evaluate(1).unwrap();
        let (a, b) = (e.children(p)[0], e.children(q)[0]);
        // (both have looked where to go before either is lifted; then as `way` says)
        let steps = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let steps2 = Arc::clone(&steps);
        let meet = |k: &AtomicU64| {
            let t = std::time::Instant::now();
            while k.load(Ordering::SeqCst) < 2 && t.elapsed() < Duration::from_secs(10) {
                std::thread::yield_now();
            }
        };
        e.set_move_hook(Box::new(move |w, _, n| {
            if w == "held" {
                steps2[0].fetch_add(1, Ordering::SeqCst);
                meet(&steps2[0]);
            } else if w == "land" && way == "at once" {
                steps2[1].fetch_add(1, Ordering::SeqCst);
                meet(&steps2[1]);
            } else if w == "land" && n == a {
                meet(&steps2[1]);
            } else if w == "done" && n == b {
                steps2[1].store(2, Ordering::SeqCst);
            }
        }));
        let (say, done) = std::sync::mpsc::channel();
        for (n, to) in [(a, q), (b, p)] {
            let (e, say) = (Arc::clone(&e), say.clone());
            std::thread::spawn(move || {
                let mut st = super::CommitStats::default();
                let to = super::Target::AfterChildren(to);
                let moved = super::relocate(&e, None, p, e.node(n), to, &Default::default(), &mut st);
                let _ = say.send(moved);
            });
        }
        for _ in 0..2 {
            assert_eq!(done.recv_timeout(Duration::from_secs(20)), Ok(true), "both land");
        }
        assert!(
            steps.iter().all(|k| k.load(Ordering::SeqCst) == 2),
            "the two met, {way}"
        );
        assert!(
            e.before(p, b) && e.before(q, a),
            "each after the node it was to go after, {way}"
        );
    }

    #[test]
    fn two_nodes_moved_each_to_where_the_other_stands_both_land() {
        change_places("at once");
        change_places("in turn");
    }

    /// C, which holds T after it, is moved after E while E is on the move itself: off
    /// the line as C's move looks whether it goes past what it holds, which then lands
    /// further on. T is left before C: held no more, it runs.
    #[test]
    fn a_claimer_moved_after_a_node_on_the_move_leaves_none_of_it_behind() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let first = e.push(u, text, vec![v.int(0)]);
        let c = e.push(u, claimer, vec![v.int(1)]);
        let ts: Vec<NodeId> = (1..6).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        let (t, at) = (ts[0], ts[1]);
        e.evaluate(1).unwrap();
        assert_eq!(e.claimed(c), vec![t]);
        // (1: C's move is about to look, 2: E is lifted, 3: C is)
        let step = Arc::new(AtomicU64::new(0));
        let wait = |step: &AtomicU64, k: u64| {
            let t = std::time::Instant::now();
            while step.load(Ordering::SeqCst) < k && t.elapsed() < Duration::from_secs(10) {
                std::thread::yield_now();
            }
        };
        let step2 = Arc::clone(&step);
        e.set_move_hook(Box::new(move |w, _, n| {
            let to = |k| {
                step2
                    .compare_exchange(k, k + 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            };
            if w == "held" && n == c && to(0) {
                wait(&step2, 2);
            } else if w == "land" && n == at && to(1) {
                wait(&step2, 3);
            } else if w == "land" && n == c {
                to(2);
            }
        }));
        let other = {
            let (e, step, last) = (Arc::clone(&e), Arc::clone(&step), ts[3]);
            std::thread::spawn(move || {
                wait(&step, 1);
                let mut st = super::CommitStats::default();
                let to = super::Target::After(last);
                super::relocate(&e, None, first, e.node(at), to, &Default::default(), &mut st)
            })
        };
        let mut st = super::CommitStats::default();
        let to = super::Target::After(at);
        assert!(super::relocate(
            &e,
            None,
            first,
            e.node(c),
            to,
            &Default::default(),
            &mut st
        ));
        assert!(other.join().unwrap());
        assert_eq!(step.load(Ordering::SeqCst), 3, "the two moves met");
        assert!(e.before(t, c) && e.before(ts[3], c));
        e.evaluate(1).unwrap();
        assert_eq!(super::claims_breaches(&e), Vec::<String>::new());
        assert_eq!(e.node_info(t).unwrap().claimer, None, "T before C");
        assert_eq!(e.claimed(c), vec![ts[4]]);
        assert_eq!(e.check_invariants(), Vec::<String>::new());
    }

    /// T, one of those of one text that C before it holds (the first of `n`, or the
    /// last), is moved to before C: C holds it no more, T runs, and C holds the one
    /// that follows now, though its reads say the same.
    fn a_held_node_moved(n: usize, last: bool) {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let first = e.push(u, text, vec![v.int(0)]);
        let c = e.push(u, claimer, vec![v.int(i64::try_from(n).unwrap())]);
        let ts: Vec<NodeId> = (0..5).map(|_| e.push(u, text, vec![v.int(7)])).collect();
        e.evaluate(1).unwrap();
        assert_eq!(e.claimed(c), ts[..n].to_vec());
        let t = ts[if last { n - 1 } else { 0 }];
        let mut st = super::CommitStats::default();
        let to = super::Target::After(first);
        assert!(super::relocate(
            &e,
            None,
            first,
            e.node(t),
            to,
            &Default::default(),
            &mut st
        ));
        assert!(e.before(t, c));
        e.evaluate(1).unwrap();
        assert_eq!(super::claims_breaches(&e), Vec::<String>::new());
        assert_eq!(e.node_info(t).unwrap().claimer, None, "T before C");
        let left: Vec<NodeId> = ts.iter().copied().filter(|&x| x != t).take(n).collect();
        assert_eq!(e.claimed(c), left);
        assert!(left.iter().all(|&x| e.node_info(x).unwrap().claimer == Some(c)));
        assert_eq!(e.check_invariants(), Vec::<String>::new());
        // (and gives all back as it goes)
        e.remove(c);
        e.evaluate(1).unwrap();
        assert!(ts.iter().all(|&x| e.node_info(x).unwrap().state == NodeState::Done));
    }

    #[test]
    fn a_held_node_moved_before_its_claimer_is_held_no_more() {
        a_held_node_moved(1, true);
        a_held_node_moved(3, false);
        a_held_node_moved(3, true);
    }

    /// T, held by C before it, is moved to before C: C holds it no more, and T runs.
    #[test]
    fn a_node_moved_before_what_holds_it_is_held_no_more() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let three = e.register(Arc::new(Three));
        let v = e.values();
        let u = e.new_unit();
        let first = e.push(u, text, vec![v.int(0)]);
        let p = e.push(u, three, vec![v.int(i64::from(claimer.0)), v.int(i64::from(text.0))]);
        e.evaluate(1).unwrap();
        let [c, t, x] = e.placed_by(p)[..] else {
            panic!("three placed")
        };
        assert_eq!(e.claimed(c), vec![t]);
        let mut st = super::CommitStats::default();
        let to = super::Target::After(first);
        assert!(super::relocate(
            &e,
            None,
            first,
            e.node(t),
            to,
            &Default::default(),
            &mut st
        ));
        assert!(e.before(t, c));
        e.evaluate(1).unwrap();
        assert_eq!(super::claims_breaches(&e), Vec::<String>::new());
        assert_eq!(e.node_info(t).unwrap().claimer, None, "T before C");
        assert_eq!(e.claimed(c), vec![x]);
    }

    /// D, a claimer on the line before C, takes over T, which C holds, and gives it
    /// back (moved, say) before C is asked for either: C's reads of what follows it
    /// answer as they did, and T is held by none. C holds it again.
    #[test]
    fn a_claimer_whose_sibling_was_taken_over_and_given_back_holds_it_again() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let claimer = e.register(Arc::new(Claimer));
        let within = e.register(Arc::new(Within));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let d = e.push(u, claimer, vec![v.int(0)]);
        let p = e.push(u, within, vec![v.int(i64::from(claimer.0)), v.int(1)]);
        let t = e.push(u, text, vec![v.int(7)]);
        e.push(u, text, vec![v.int(8)]);
        e.evaluate(1).unwrap();
        let c = e.placed_by(p)[0];
        assert_eq!(e.claimed(c), vec![t]);
        let b = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(b.clone());
        PAUSE_AFTER.store(d.raw() + 1, Ordering::Release);
        let taker = {
            let e = Arc::clone(&e);
            std::thread::spawn(move || super::apply_claim(&e, None, e.node(d), 1))
        };
        b.wait();
        assert_eq!(e.node_info(t).unwrap().claimer, Some(d), "T taken over");
        super::apply_claim(&e, None, e.node(d), 0);
        b.wait();
        taker.join().unwrap();
        *PAUSE.lock().unwrap() = None;
        e.evaluate(1).unwrap();
        assert_eq!(super::claims_breaches(&e), Vec::<String>::new());
        assert_eq!(e.claimed(c), vec![t], "held by C again");
        assert_eq!(e.check_invariants(), Vec::<String>::new());
    }

    #[test]
    fn a_claimer_moved_into_what_it_holds_leaves_none_of_it_behind() {
        a_claimer_moved(Some(4), 0, 0);
    }

    #[test]
    fn a_claimer_moved_while_its_run_goes_on_leaves_none_of_what_that_claimed_behind() {
        a_claimer_moved(None, 2, 0);
        a_claimer_moved(None, 4, 0);
    }

    #[test]
    fn a_run_that_claims_as_its_node_is_lifted_leaves_nothing_behind() {
        a_claimer_moved(None, 0, 2);
        a_claimer_moved(None, 0, 4);
    }

    #[test]
    fn a_node_removed_claims_nothing_after() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C, claiming nothing, is removed; a run of it still going then
        // claims two (amsldoc at sixteen threads: an exec removed with its
        // placer claimed ten pieces after its removal gave back what it
        // held). The give-back of a claimer gone after its walk pauses
        // while the segment is relabelled evenly, T0 landing below the
        // label C kept. Nothing is held: a removed node claims nothing.
        let e = Engine::new();
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let c = e.push(u, claimer, vec![v.int(0)]);
        let ts: Vec<NodeId> = (0..3).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        e.evaluate(1).unwrap();
        let seg = e.node(ts[0]).seg_hint();
        assert!(e.order.rebalance(&e, seg, 0));
        for k in 0..30 {
            e.push(u, text, vec![v.int(10 + k)]);
        }
        e.evaluate(1).unwrap();
        e.remove(c);
        let c_at = e.node(c).pos_hint();
        let b = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(b.clone());
        PAUSE_AT.store(c.raw() + 1, Ordering::Release);
        let moved = std::thread::scope(|s| {
            let er = &e;
            let run = s.spawn(move || super::apply_claim(er, None, er.node(c), 2));
            b.wait();
            let seg = e.node(ts[0]).seg_hint();
            e.order.rebalance(&e, seg, 0);
            let moved = e.node(ts[0]).pos_hint() < c_at;
            b.wait();
            run.join().unwrap();
            moved
        });
        *PAUSE.lock().unwrap() = None;
        assert!(moved, "the relabel moved T0 below the label C had ({c_at:?})");
        for (k, &t) in ts.iter().enumerate() {
            let i = e.node_info(t).unwrap();
            assert!(
                i.state != NodeState::Inert && i.claimer.is_none(),
                "T{k} still held by {:?}",
                i.claimer.map(|n| n.raw())
            );
        }
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }

    #[test]
    fn a_sibling_given_back_while_another_claim_walks_is_held_by_that_claim() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // P claims nothing, Q holds T. Q's claim goes to none: its walk
        // gives T back and pauses before T is queued; P's claim of two
        // then takes Q and T. T is P's: held by it, not run on its own
        // (amsldoc at sixteen threads: a `\begin{minipage}` claiming 21
        // counted its `\end{center}` while a resume's give-back of it was
        // under way, and the `\end{center}` then ran as a node too: 'Extra
        // \endgroup', md5 f5ec0654).
        let e = Engine::new();
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let p = e.push(u, claimer, vec![v.int(0)]);
        let q = e.push(u, claimer, vec![v.int(1)]);
        let t = e.push(u, text, vec![v.int(7)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.node_info(t).unwrap().claimer, Some(q));
        let b = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(b.clone());
        PAUSE_AFTER.store(q.raw() + 1, Ordering::Release);
        std::thread::scope(|s| {
            let er = &e;
            let give_back = s.spawn(move || super::apply_claim(er, None, er.node(q), 0));
            b.wait();
            super::apply_claim(&e, None, e.node(p), 2);
            b.wait();
            give_back.join().unwrap();
        });
        *PAUSE.lock().unwrap() = None;
        let i = e.node_info(t).unwrap();
        assert_eq!((i.state, i.claimer), (NodeState::Inert, Some(p)), "T held by P");
    }

    /// The give-back of a node a claim took (`release_claimed`) comes after
    /// the walk that took it withdrew every sibling it took, each re-asking
    /// its readers. Meanwhile another claim may take it over and let it go,
    /// and it runs and commits its own claim: the late give-back finds it
    /// free and leaves that claim standing. Released, its siblings ran as
    /// text of their own while its rest read them too, and nothing ran it
    /// again (pmdraw at -j4, "Too many unprocessed floats", accl 25494).
    #[test]
    fn a_late_give_back_of_a_node_run_again_keeps_its_claim() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Engine::new();
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let c = e.push(u, claimer, vec![v.int(1)]);
        let t = e.push(u, text, vec![v.int(0)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.claimed(c), vec![t]);
        // (C free and committed: the give-back of an earlier take of it)
        super::release_claimed(&e, None, e.node(c));
        let i = e.node_info(t).unwrap();
        assert_eq!((i.state, i.claimer), (NodeState::Inert, Some(c)), "T still held by C");
        // (C taken: then what it holds goes back)
        assert!(e.node(c).take(), "C taken");
        super::release_claimed(&e, None, e.node(c));
        let i = e.node_info(t).unwrap();
        assert!(i.state != NodeState::Inert && i.claimer.is_none(), "T given back");
    }

    #[test]
    fn a_give_back_interleaved_with_a_claim_leaves_nothing_held() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // C holds T0. Its give-back (want 0) reads claim_end (T0) and
        // pauses; its commit's walk then takes T0 and T1; the give-back
        // goes on. Whatever order the lock lets them run in, a last
        // give-back leaves T0 and T1 held by no one.
        let e = Engine::new();
        let claimer = e.register(Arc::new(Claimer));
        let text = e.register(Arc::new(Text));
        let v = e.values();
        let u = e.new_unit();
        let c = e.push(u, claimer, vec![v.int(1)]);
        let ts: Vec<NodeId> = (0..3).map(|k| e.push(u, text, vec![v.int(k)])).collect();
        e.evaluate(1).unwrap();
        assert_eq!(e.claimed(c), vec![ts[0]]);
        let b = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(b.clone());
        PAUSE_AT.store(c.raw() + 1, Ordering::Release);
        let a_done = Arc::new(AtomicBool::new(false));
        std::thread::scope(|s| {
            let give_back = s.spawn(|| super::apply_claim(&e, None, e.node(c), 0));
            b.wait();
            let done = a_done.clone();
            let er = &e;
            let walk = s.spawn(move || {
                super::apply_claim(er, None, er.node(c), 2);
                done.store(true, Ordering::Release);
            });
            // (the walk runs while the give-back is paused, unless a lock
            // holds it back: then the give-back goes on first)
            let t = std::time::Instant::now();
            while !a_done.load(Ordering::Acquire) && t.elapsed() < Duration::from_millis(200) {
                std::thread::sleep(Duration::from_millis(1));
            }
            b.wait();
            give_back.join().unwrap();
            walk.join().unwrap();
        });
        *PAUSE.lock().unwrap() = None;
        // (C taken or removed: what it holds goes back)
        assert!(e.node(c).take(), "C taken");
        super::release_claimed(&e, None, e.node(c));
        for (k, &t) in ts.iter().enumerate() {
            let i = e.node_info(t).unwrap();
            assert!(
                i.state != NodeState::Inert && i.claimer.is_none(),
                "T{k} still held by {:?}",
                i.claimer.map(|n| n.raw())
            );
        }
    }

    /// A contribution's walk asks each range reader filed at its label
    /// whether the reader's range covers it (`covers`), comparing its
    /// label with the range's ends: while another thread fills a gap of
    /// their segment and relabels it again and again, a contribution
    /// before a reader's end is always found inside its range (labels
    /// compared across a relabel took one before a reader for one after
    /// it, and the reader was never re-asked: linkif's \pdflastlink read
    /// with no page's objects before it, linkobj, read_time_numbers in
    /// 1 of 10 suite runs on 8 CPUs, issue #5).
    #[test]
    fn a_contribution_before_a_readers_end_is_covered_while_labels_move() {
        use crate::node::ReadKind;
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Arc::new(Engine::new());
        let text = e.register(Arc::new(Piece));
        let u = e.new_unit();
        let ids: Vec<NodeId> = (0..200).map(|i| e.push(u, text, vec![e.values().int(i)])).collect();
        e.evaluate(1).expect("evaluated");
        // (readers of the whole range up to themselves, each just after a
        // contributor, as the pieces after a page's finisher)
        let readers: Vec<super::RangeReader> = (0..10)
            .map(|m| ids[141 + 2 * m])
            .map(|n| super::RangeReader {
                node: n,
                serial: e.node(n).serial.load(Ordering::Acquire),
                from: None,
                to: None,
                next: false,
                incl: false,
                hole: false,
                seen: Arc::from([]),
            })
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mover = {
            let (e, stop, ids) = (Arc::clone(&e), Arc::clone(&stop), ids.clone());
            std::thread::spawn(move || {
                let mut k = 0usize;
                while !stop.load(Ordering::Acquire) {
                    // (before the readers: their labels and the
                    // contributors' move with each relabel)
                    let at = ids[k.wrapping_mul(7919) % 150];
                    let put: Vec<NodeId> = (0..24)
                        .map(|_| e.insert_after(at, text, vec![e.values().int(-1)]))
                        .collect();
                    for n in put {
                        e.remove(n);
                    }
                    k += 1;
                }
                k
            })
        };
        let t0 = std::time::Instant::now();
        let (mut asks, mut missed) = (0u64, 0u64);
        let mut k = 0usize;
        while t0.elapsed() < Duration::from_secs(2) {
            // (as `reask_ranges_in` asks: the contributor's label, then for
            // each reader filed there whether its range covers it, a
            // re-ask's work between one and the next)
            let m = k % 10;
            k += 1;
            let by = ids[140 + 2 * m];
            let at = crate::read::pos_of(&e, by).expect("on the line");
            for r in &readers[m..] {
                asks += 1;
                if !super::covers(&e, r, by, at, None) {
                    missed += 1;
                }
                let _ = crate::read::answer(&e, e.node(r.node), &ReadKind::Hole, crate::api::PathId::WHOLE);
            }
        }
        stop.store(true, Ordering::Release);
        let moves = mover.join().expect("the moving thread");
        assert!(moves > 0, "no move during {asks} asks");
        assert_eq!(
            missed, 0,
            "{missed} of {asks} contributions before a reader missed during {moves} gap fills"
        );
    }

    /// `[name, x]`: defines `name` := x.
    struct SetField;

    impl Operation for SetField {
        fn name(&self) -> &'static str {
            "set"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            cx.define(crate::values::Field(cx.args()[0]), cx.args()[1]);
            Ok(cx.args()[1])
        }
    }

    /// `[name]`: reads `name` and outputs it.
    struct GetField;

    impl Operation for GetField {
        fn name(&self) -> &'static str {
            "get"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.read(crate::values::Field(cx.args()[0]))?.unwrap_or(ValueId::UNIT))
        }
    }

    /// A node lifted off its label (`relocate`) and its segment's labels
    /// moved before the walks from its old place: a relabel leaves the
    /// free label as it was and renumbers the nodes, so the reader that
    /// stood after the node now stands at or before that label. The walk
    /// from the old place still asks it (`old_place`: from the node the
    /// lifted one stood after). The walk from the old label passed over
    /// it: cleanthesis at -j4, a page's finisher kept the page number of
    /// a later page's finisher that had stood before it and moved past it.
    #[test]
    fn the_walk_from_a_lifted_nodes_place_reaches_its_readers_after_a_relabel() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = Engine::new();
        let set = e.register(Arc::new(SetField));
        let get = e.register(Arc::new(GetField));
        let v = e.values();
        let (m, o) = (v.field("m"), v.field("other"));
        let u = e.new_unit();
        let _d = e.push(u, set, vec![m.0, v.int(1)]);
        let x = e.push(u, set, vec![m.0, v.int(7)]);
        let r = e.push(u, get, vec![m.0]);
        for i in 0..8 {
            e.push(u, set, vec![o.0, v.int(i)]);
        }
        e.evaluate(1).unwrap();
        assert_eq!(e.output(r).and_then(|y| v.as_int(y)), Some(7));
        let xn = Arc::clone(e.node(x));
        let left = super::lift(&e, &xn, None).expect("x lifted");
        // (its segment's labels moved: relabelled as a landing's relabel
        // does, packed near the segment's start, as a narrow segment's are)
        {
            let seg = e.seg(left.seg);
            let mut inner = seg.inner.write();
            let hi = inner.hi;
            inner.hi = crate::order::Pos(seg.lo.0 + 64);
            seg.relabel(&mut inner, &e);
            inner.hi = hi;
        }
        assert!(
            e.node(r).pos_hint() <= left.pos,
            "the reader now at or before the free label: {} vs {}",
            e.node(r).pos_hint().0,
            left.pos.0
        );
        let pos = super::old_place(&e, &left).0;
        let how = format!(
            "moves {} -> {}, before {:?} at {:?}, after {:?}, lifted at {} seg {}",
            left.moves,
            e.seg(left.seg).moved.load(Ordering::Acquire),
            left.beside.before.map(|x| x.0.raw()),
            left.beside
                .before
                .and_then(|b| crate::read::pos_of(&e, b.0))
                .map(|p| p.0),
            left.beside.after.map(|x| x.0.raw()),
            left.pos.0,
            left.seg.0
        );
        super::lifted_walks(&e, None, &xn, left, &mut super::CommitStats::default());
        assert_eq!(
            e.node(r).state(),
            crate::node::State::Dirty,
            "the reader that read x's definition is asked again (reader at {}, the old place's walk from {}; {how})",
            e.node(r).pos_hint().0,
            pos.0
        );
    }
}

#[cfg(test)]
mod owed_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::api::{NodeId, Operation, Stop};
    use crate::ctx::Ctx;
    use crate::engine::Engine;
    use crate::node::{Node, State};
    use crate::values::ValueId;

    /// `[x]`: outputs x.
    struct Leaf;

    impl Operation for Leaf {
        fn name(&self) -> &'static str {
            "owed-leaf"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            Ok(cx.args()[0])
        }
    }

    /// `[a, b]`: places leaves `[a]` and `[b]` and sums their outputs,
    /// each read on the guess 0 while it has not run.
    struct Placer(std::sync::OnceLock<crate::api::OpId>);

    impl Operation for Placer {
        fn name(&self) -> &'static str {
            "owed-placer"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            let leaf = *self.0.get().expect("the leaf");
            let i = cx.child(leaf, vec![cx.args()[0]]);
            let j = cx.child(leaf, vec![cx.args()[1]]);
            let x = v.as_int(cx.placed_output_or(i, v.int(0))).unwrap_or(0);
            let y = v.as_int(cx.placed_output_or(j, v.int(0))).unwrap_or(0);
            Ok(v.int(x + y))
        }
    }

    /// The other placement played its run and commit inside the window.
    static IN_WINDOW: AtomicBool = AtomicBool::new(false);

    /// In [`super::ask_placer`]'s window: the other placement, found
    /// pending (Dirty) by the first look, runs and commits as a worker
    /// does: its state leaves Dirty at its run's start, its commit pays
    /// any debt it finds (`settle_owed`), its run ends Clean.
    fn other_commits(eng: &Engine, parent: &Arc<Node>, child: NodeId) {
        let Some(r) = parent.run_record() else { return };
        let Some(&other) = r.placed.iter().find(|&&c| c != child) else {
            return;
        };
        let o = eng.node(other);
        if o.state() != State::Dirty {
            return;
        }
        assert!(o.cas_state(State::Dirty, State::Running));
        super::settle_owed(eng, None, parent, other, &mut super::CommitStats::default());
        assert!(o.cas_state(State::Running, State::Clean));
        IN_WINDOW.store(true, Ordering::SeqCst);
    }

    /// A placer's re-ask owed for one placement while another was pending
    /// (`Node::owed_ask`): that other one ran and committed between the
    /// look and the store of the debt, found no debt, and asked nothing.
    /// The placer is asked all the same, by the commit that stored the
    /// debt; before the handshake (dcf9cfd6b) it was left on its guess.
    #[test]
    fn a_placement_committing_between_the_look_and_the_debt_leaves_the_placer_asked() {
        let e = Engine::new();
        let v = e.values();
        let leaf = e.register(Arc::new(Leaf));
        let p = Arc::new(Placer(std::sync::OnceLock::new()));
        p.0.set(leaf).unwrap();
        let op = e.register(p);
        let u = e.new_unit();
        let n = e.push(u, op, vec![v.int(10), v.int(5)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(n).and_then(|x| v.as_int(x)), Some(15));
        let kids = e.children(n);
        let (a, b) = (kids[0], kids[1]);
        let parent = e.node(n).clone();
        // (both placements asked again; the placer's commit made, clean)
        assert!(e.node(b).cas_state(State::Clean, State::Dirty));
        assert_eq!(parent.state(), State::Clean);
        *super::OWED_HOOK.lock().unwrap() = Some(other_commits);
        // `a`'s commit asks its placer, `b` pending at the first look
        super::ask_placer(&e, None, &parent, a, &mut super::CommitStats::default());
        *super::OWED_HOOK.lock().unwrap() = None;
        assert!(
            IN_WINDOW.load(Ordering::SeqCst),
            "the other placement committed in the window"
        );
        assert_eq!(
            parent.state(),
            State::Dirty,
            "the placer asked again (owed {})",
            parent.owed_ask.load(Ordering::SeqCst)
        );
        assert!(!parent.owed_ask.load(Ordering::SeqCst), "the debt paid");
    }
}
