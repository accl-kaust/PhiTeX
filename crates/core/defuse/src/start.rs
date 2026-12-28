//! Predicted start states, checked once (docs/spec-settled-checks.md).
//!
//! A node may be given the state it starts from before the nodes that make
//! it have run ([`Start`]: the client's, `Engine::set_starts`; a measure's,
//! `Engine::rerun_all`). Its first run then reads those fields from it, not
//! from the line: it waits for no definer of them, and no commit before it
//! asks it again for them, whatever it makes on the way. It is **on its
//! start** ([`Node::on_start`]) until it is **checked**: once every node
//! before it has committed and the settling layer has passed it
//! ([`advance`]), its reads are answered by the line like any others, all
//! of them, by its own next run (`Ctx::last_run_stands`): one that finds
//! them holding keeps what it made and runs nothing, one that does not runs
//! again on the line. From then on it is a node like any other: a start is
//! used once an evaluation, so nodes on wrong starts end as they would
//! have without them, and a wrong start costs its runs, never a result.
//!
//! Nothing is serial but a cursor ([`Front`]) that passes the committed
//! nodes in the line's order, moved by whichever worker ended a run that
//! let it move, a few loads a node: the checks it lets go run on every
//! worker. No worker waits for it.

use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use crate::api::{Cause, NodeId, OpId};
use crate::engine::Engine;
use crate::node::{Anchor, Node, ReadKind, ReadRec, State, Wake};
use crate::order::{Pos, SegId};
use crate::sched::Worker;
use crate::values::{Field, FxHashMap, FxHashSet, ValueId};

/// A value and the node that defined it, none for none.
pub type Defined = (Option<ValueId>, Option<NodeId>);

/// The state a node starts from: the value of each field it is given
/// (none: the field has none there), as it reaches the node. A field left
/// out is read from the line.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// Each field's value and the node that defined it, if it is known
    /// (`by`; none there: what is there from before the text).
    fields: FxHashMap<Field, Defined>,
    by: bool,
    /// What reaches other nodes than its own place, where it reads there
    /// (`At::Before`, `At::AfterOwn`, the last flag), and the node that
    /// defined it, which such a read gives too.
    at: FxHashMap<(Field, NodeId, bool), Defined>,
    /// The fields of `at`.
    at_fields: FxHashSet<Field>,
    /// The node is expected to be claimed by one before it: it does not
    /// run until the front reaches it unclaimed.
    claimed: bool,
    found: Found,
}

/// What a run asked for that its start has nothing of, and the starts say
/// ([`Starts::left`], [`foresee`]): the start's from there on.
struct Found {
    n: std::sync::atomic::AtomicUsize,
    of: crate::lock::Mx<FxHashMap<Field, Defined>>,
}

impl Default for Found {
    fn default() -> Found {
        Found {
            n: std::sync::atomic::AtomicUsize::new(0),
            of: crate::lock::Mx::new(FxHashMap::default()),
        }
    }
}

impl Found {
    fn get(&self, f: Field) -> Option<Defined> {
        if self.n.load(Ordering::Acquire) == 0 {
            return None;
        }
        self.of.lock().get(&f).copied()
    }
}

impl Clone for Found {
    fn clone(&self) -> Found {
        let of = self.of.lock().clone();
        Found {
            n: std::sync::atomic::AtomicUsize::new(of.len()),
            of: crate::lock::Mx::new(of),
        }
    }
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.of.lock().fmt(f)
    }
}

impl PartialEq for Found {
    fn eq(&self, o: &Found) -> bool {
        // (one after the other: the two may be one)
        let of = self.of.lock().clone();
        of == *o.of.lock()
    }
}

impl Eq for Found {}

impl Start {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (Field, Option<ValueId>)>) -> Start {
        Start {
            fields: fields.into_iter().map(|(f, x)| (f, (x, None))).collect(),
            ..Start::default()
        }
    }

    /// [`Start::new`], with who defined each: once that node has run, what it
    /// makes now is the better guess ([`current`]); once it is settled with
    /// another value, the start is wrong for certain ([`certain`]).
    #[must_use]
    pub fn defined(fields: impl IntoIterator<Item = (Field, Defined)>) -> Start {
        Start {
            by: true,
            fields: fields.into_iter().collect(),
            ..Start::default()
        }
    }

    /// With what reaches node `n`, before it or (the flag) after its own
    /// definitions, of each field given: what the node reads there.
    #[must_use]
    pub fn with_at(mut self, xs: impl IntoIterator<Item = (Field, NodeId, bool, Defined)>) -> Start {
        for (f, n, own, x) in xs {
            self.at.insert((f, n, own), x);
            self.at_fields.insert(f);
        }
        self
    }

    /// Of a node a node before it is expected to claim.
    #[must_use]
    pub fn claimed() -> Start {
        Start {
            claimed: true,
            ..Start::default()
        }
    }

    #[must_use]
    pub fn is_claimed(&self) -> bool {
        self.claimed
    }

    #[must_use]
    pub fn get(&self, f: Field) -> Option<Option<ValueId>> {
        self.fields.get(&f).map(|x| x.0)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Field, Defined)> + '_ {
        self.fields.iter().map(|(&f, &x)| (f, x))
    }

    /// What it says of other nodes' places ([`Start::with_at`]).
    pub fn iter_at(&self) -> impl Iterator<Item = (Field, NodeId, bool, Defined)> + '_ {
        self.at.iter().map(|(&(f, n, own), &x)| (f, n, own, x))
    }

    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        let at = self.iter_at().map(|(f, _, _, x)| (f, x.0));
        let found: Vec<(Field, Defined)> = self.found.of.lock().iter().map(|(&f, &x)| (f, x)).collect();
        let found = found.into_iter().map(|(f, x)| (f, x.0));
        for (f, x) in self.iter().map(|(f, x)| (f, x.0)).chain(found).chain(at) {
            keep(f.0);
            x.into_iter().for_each(&mut *keep);
        }
    }

    /// What the node reads of `f` where its reads are made (`at`: itself, or
    /// its placer), where the start says.
    pub(crate) fn look(&self, eng: &Engine, at: NodeId, f: Field) -> Option<Option<ValueId>> {
        if !self.has(eng, f) {
            return None;
        }
        self.says(f)
            .map(|x| if self.by { current(eng, eng.node(at), f, x) } else { x.0 })
    }

    /// What it says of `f` where the node stands, and who defined it.
    fn says(&self, f: Field) -> Option<Defined> {
        self.fields.get(&f).copied().or_else(|| self.found.get(f))
    }

    /// The same start with these put right.
    fn put_right(&self, to: FxHashMap<Field, Defined>) -> Start {
        let mut new = self.clone();
        let found = std::mem::take(&mut new.found);
        new.fields.extend(found.of.lock().drain());
        new.fields.extend(to);
        new
    }

    /// Whether what it gives of `f`, `now`, is the environment's: no node
    /// defined it in the earlier build, nor has one moved it since.
    pub(crate) fn is_environments(&self, f: Field, now: Option<ValueId>) -> bool {
        self.fields
            .get(&f)
            .is_some_and(|&(x, by)| x == now && (by.is_none() || !self.by))
    }

    /// Whether it answers a read of `f` where the node stands. Never the
    /// scope depth: what a run closes is filed at its commit, before its
    /// start is checked, and the walks of a change of brackets take the
    /// brackets on the line to fit one another; a node that closed, on a
    /// wrong start, a scope the line had not open left readers after it that
    /// no change asked again (a wrong PDF, found on the skeleton's starts).
    pub(crate) fn has(&self, eng: &Engine, f: Field) -> bool {
        f != eng.depth_field && (self.fields.contains_key(&f) || self.found.get(f).is_some())
    }

    /// What it says of `f` at another node ([`Start::with_at`]).
    pub(crate) fn look_at(&self, f: Field, n: NodeId, own: bool) -> Option<Defined> {
        if self.at.is_empty() {
            return None;
        }
        self.at.get(&(f, n, own)).copied()
    }

    /// Whether it may answer some read of `f`: such a read is asked of the
    /// line once, when the node is taken off it.
    pub(crate) fn touches(&self, eng: &Engine, f: Field) -> bool {
        self.has(eng, f) || self.at_fields.contains(&f)
    }

    /// Whether read `rd` of a node on this start is one the start answers:
    /// of a field it has, where the node's reads of what reaches it are
    /// made, or of one it has at the node the read names.
    pub(crate) fn answers(&self, eng: &Engine, me: &Node, rd: &ReadRec) -> bool {
        let ReadKind::Field { f, at } = *rd.kind() else {
            return false;
        };
        // (filed on the overlay too: the list says whose answer it is)
        let f = match at {
            Anchor::Me => crate::read::names_list(eng, rd.path()).unwrap_or(f),
            _ => f,
        };
        match at {
            // (who defines it the line alone says, `Ctx::def_site`)
            Anchor::Me => rd.path() != crate::read::SITE && self.has(eng, f),
            Anchor::Before(n) => (me.parent == Some(n) && self.has(eng, f)) || self.look_at(f, n, false).is_some(),
            Anchor::AfterOwn(n) => self.look_at(f, n, true).is_some(),
            Anchor::End(_) | Anchor::Final => false,
        }
    }
}

/// The definitions committed that are not what the starts say of them
/// ([`committed`]), by field: a node of the text the earlier build had made
/// another, or one it had not made it. None in a text unedited, and a read
/// finds that by one load.
pub(crate) struct Moved {
    shards: Box<[MovedShard]>,
    /// Whether there is any.
    some: AtomicBool,
}

/// How many fields of the shard's have such a definition, and which node's.
struct MovedShard {
    n: std::sync::atomic::AtomicUsize,
    by: crate::lock::Lock<Vec<(Field, NodeId)>>,
}

impl Moved {
    fn new() -> Moved {
        Moved {
            shards: (0..1024)
                .map(|_| MovedShard {
                    n: std::sync::atomic::AtomicUsize::new(0),
                    by: crate::lock::Lock::new(Vec::new()),
                })
                .collect(),
            some: AtomicBool::new(false),
        }
    }

    fn shard(&self, f: Field) -> &MovedShard {
        let h = f.0.raw().wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54;
        &self.shards[usize::try_from(h).unwrap_or(0) % self.shards.len()]
    }

    fn add(&self, f: Field, n: NodeId) {
        let s = self.shard(f);
        let mut by = s.by.write();
        if !by.contains(&(f, n)) {
            by.push((f, n));
            s.n.store(by.len(), Ordering::SeqCst);
            self.some.store(true, Ordering::SeqCst);
        }
    }

    fn clear(&self) {
        self.some.store(false, Ordering::SeqCst);
        for s in self.shards.iter().filter(|s| s.n.swap(0, Ordering::AcqRel) != 0) {
            s.by.write().clear();
        }
    }

    /// Whether a node before `me` made such a definition of `f`, and which of
    /// them a predicate holds for.
    fn any(&self, eng: &Engine, f: Field, me: &Node, is: &mut dyn FnMut(NodeId) -> bool) -> bool {
        let s = self.shard(f);
        if s.n.load(Ordering::Acquire) == 0 {
            return false;
        }
        let at = me.pos_hint();
        let by = s.by.read();
        by.iter().any(|x| x.0 == f && eng.node(x.1).pos_hint() < at && is(x.1))
    }
}

/// What a start says of `f`, `x` as `by` left it: what that node left there
/// now, where that is another value ([`Moved`]), or one after it whose
/// definition reaches `me`. (That the line says: what a node defined in a group
/// ends with it, and taken for the later text's a paragraph's own
/// `\finalhyphendemerits` was every later one's.) A relation's value rests on
/// its input, which may not be in: the start's stands.
fn current(eng: &Engine, me: &Node, f: Field, (x, by): Defined) -> Option<ValueId> {
    let moved = &eng.front.moved;
    let (x, by) = match taken_over(eng, me, f, by) {
        // (not run yet: what it left there then)
        Some((n, y)) if n.run_record().is_none() => return y,
        Some((n, y)) => (y, Some(n.id)),
        None if astray(eng, me, by) => {
            return crate::read::reaching_at(eng, f, me.id, false)
                .filter(|r| !r.provisional)
                .map_or(x, |r| r.value);
        }
        None => (x, by),
    };
    if !moved.any(eng, f, me, &mut |_| true) {
        return x;
    }
    let from = by.and_then(|b| eng.placed_node(b));
    let of = |d: &Node| {
        (d.state() == State::Clean)
            .then(|| own_def(eng, d, f))
            .flatten()
            .filter(|y| !y.rel && (y.base || by == Some(d.id)))
            .map(|y| y.value)
    };
    let line = crate::read::reaching_at(eng, f, me.id, false).and_then(|r| eng.placed_node(r.by?));
    if let Some(d) = line.filter(|d| from.is_none_or(|b| b.pos_hint() <= d.pos_hint()))
        && moved.any(eng, f, me, &mut |n| n == d.id)
    {
        return of(d).or(x);
    }
    from.filter(|b| moved.any(eng, f, me, &mut |n| n == b.id))
        .and_then(|b| of(b))
        .or(x)
}

/// `node`, at work on its start `s`, asks for `f` as it reaches node `at`, of
/// which that start says nothing: the last node before `at` that left a value of
/// `f` in the earlier build and has not run yet in this one is taken to leave it
/// again, and `s` says so from here on. Read off the line, it was what stood
/// there before that node had run: with a section moved, a picture that made an
/// arrow another had made before it took its number from the line, and was
/// stopped half a second later, when the picture before both had ended.
pub(crate) fn foresee(eng: &Engine, given: &dyn Starts, s: &Start, at: NodeId, f: Field) {
    if !s.by || f == eng.depth_field {
        return;
    }
    let left = given.left(eng, f);
    if left.is_empty() {
        return;
    }
    let me = eng.node(at).pos_hint();
    let last = left
        .iter()
        .filter_map(|&(x, by)| Some((eng.on_line(by?)?, x)))
        .filter(|(n, _)| n.pos_hint() < me && !matches!(n.state(), State::Gone | State::Inert | State::RunningInert))
        .max_by_key(|(n, _)| n.pos_hint());
    let Some((n, x)) = last.filter(|(n, _)| n.run_record().is_none()) else {
        return;
    };
    // (the line has one after it: that one's)
    let line = crate::read::reaching_at(eng, f, at, false).and_then(|r| eng.placed_node(r.by?));
    if line.is_some_and(|d| d.pos_hint() > n.pos_hint()) {
        return;
    }
    let mut found = s.found.of.lock();
    found.insert(f, (x, Some(n.id)));
    s.found.n.store(found.len(), Ordering::Release);
}

/// Whether `by`, which defined it in the earlier build, stands after `me` now,
/// the text between them moved: what it left cannot reach `me`. (Grail's
/// pictures, a section moved to before the text that sets `pgf`'s layers, each
/// ran on those layers, and again.)
fn astray(eng: &Engine, me: &Node, by: Option<NodeId>) -> bool {
    by.and_then(|b| eng.on_line(b))
        .is_some_and(|b| b.id != me.id && b.pos_hint() > me.pos_hint() && b.state() != State::Gone)
}

/// In a text moved about since the earlier build, the node whose definition of
/// `f` reaches `me` now in place of `by`'s, as far as the starts say
/// ([`Starts::left`]), and what it left there: the last before `me` that has come
/// between the two, or, with `by` after `me` now, the last at all. One that stood
/// between them then too is not: the start says that what it defined did not
/// reach `me`, a group having ended. (A section of Grail moved up: its first
/// picture took the font list as the node before the move had it, was put right
/// twice as the front came down the text between, and ran for 2 s, not 0.8.)
fn taken_over<'a>(
    eng: &'a Engine,
    me: &Node,
    f: Field,
    by: Option<NodeId>,
) -> Option<(&'a Arc<Node>, Option<ValueId>)> {
    let fr = &eng.front;
    let gone = astray(eng, me, by);
    if gone {
        fr.moved_about.store(true, Ordering::Release);
    } else if !fr.moved_about.load(Ordering::Acquire) {
        return None;
    }
    let from = by.filter(|_| !gone).and_then(|b| eng.placed_node(b));
    let given = fr.given.read();
    let left = given.as_ref()?.left(eng, f);
    if left.is_empty() {
        return None;
    }
    let ranks = fr.ranks.read();
    // (where the node of the text it comes from stood then)
    let rank = |n: &Node| {
        let mut n = n;
        while let Some(p) = n.parent.and_then(|p| eng.placed_node(p)) {
            n = p;
        }
        ranks.get(&n.id).copied()
    };
    let (mine, his) = (rank(me)?, from.and_then(|b| rank(b)));
    left.iter()
        .filter_map(|&(x, by)| Some((eng.on_line(by?)?, x)))
        .filter(|(n, _)| {
            n.pos_hint() < me.pos_hint()
                && from.is_none_or(|b| n.pos_hint() > b.pos_hint())
                && !matches!(n.state(), State::Gone | State::Inert | State::RunningInert)
                && (gone || rank(n).is_some_and(|r| r > mine || his.is_some_and(|h| r < h)))
        })
        .max_by_key(|(n, _)| n.pos_hint())
}

/// What `d` defines of `f`, committed, where it stands.
fn own_def(eng: &Engine, d: &Node, f: Field) -> Option<Own> {
    let seg = eng.seg(d.seg_hint());
    let (value, rel, global, local) = {
        let inner = seg.inner.read();
        let p = d.pos_hint();
        if inner.nodes.get(&p) != Some(&d.id) {
            return None;
        }
        let e = inner.defs.get(&f)?.get(&p).filter(|e| e.by == d.id)?;
        let r = crate::read::Reaching::of(&e.plain(&eng.values));
        let value = r.value.filter(|_| !r.provisional)?;
        (
            value,
            e.rel.is_some(),
            e.depth == crate::segment::GLOBAL,
            e.depth == 0 && !e.multi,
        )
    };
    let base = global || (local && crate::read::depth_of(eng, d.id) == Some(0));
    Some(Own { value, rel, base })
}

/// [`own_def`]: whether the value is a relation's; whether nothing after the
/// node ends the definition, as the close of a group it is in would, one not
/// run yet for all the line says.
struct Own {
    value: ValueId,
    rel: bool,
    base: bool,
}

/// How far down the line every node has committed, and the counts of the
/// starts used.
pub(crate) struct Front {
    /// Starts are given in this evaluation ([`Engine::set_starts`]).
    pub(crate) on: AtomicBool,
    /// The node the cursor stands at (raw id plus one; 0: the line's first).
    pub(crate) at: AtomicU64,
    /// The last node it went past (raw id plus one; 0: none), told as it goes.
    pub(crate) passed: AtomicU64,
    /// The places those stood at then (plus one; 0: none): a node may move on
    /// the line since, and what is before the front does not with it.
    at_pos: AtomicU64,
    passed_pos: AtomicU64,
    /// A worker moves it (one at a time, none waits), and it is to be
    /// looked at again.
    moving: AtomicBool,
    again: AtomicBool,
    /// The nodes that began on a start, let go at the latest at a quiet
    /// point ([`check_all`]).
    began: crate::lock::Mx<Vec<NodeId>>,
    pub(crate) failed: crate::lock::Mx<Vec<Failed>>,
    /// The nodes taken off their starts and not settled since: asked, put
    /// back (`early`), or run again.
    pub(crate) asking: crate::lock::Mx<Vec<NodeId>>,
    /// The nodes put back on their starts: the line did not say what the
    /// start does, and a node before them was not settled ([`verify`]).
    pub(crate) early: crate::lock::Mx<Vec<NodeId>>,
    early_n: std::sync::atomic::AtomicUsize,
    /// The front stands at a node that waits for one before it to settle.
    stands: AtomicBool,
    /// The node (raw id plus one) a quiet point asks for good.
    decide: AtomicU64,
    /// The runs committed (none that stood), and how many as the last quiet
    /// point came, plus one.
    pub(crate) commits: AtomicU64,
    quiet_at: AtomicU64,
    pub(crate) used: AtomicU64,
    pub(crate) stood: AtomicU64,
    pub(crate) refuted: AtomicU64,
    /// The record of the first run of each node that ran again, while they are
    /// kept ([`Engine::keep_first_runs`]).
    pub(crate) keep_first: AtomicBool,
    pub(crate) first: crate::lock::Mx<FxHashMap<NodeId, Arc<crate::node::RunRecord>>>,
    /// Who gives a node its start at its first run, if anyone.
    pub(crate) given: crate::lock::Lock<Option<Arc<dyn Starts>>>,
    /// What the loop-back reads (`At::Final`) begin from, by field.
    pub(crate) finals: crate::lock::Lock<FxHashMap<Field, Option<ValueId>>>,
    /// The ids an earlier build gave its nodes: a value that names a node
    /// names the same one here (`Engine::set_ids`).
    pub(crate) ids: crate::lock::Lock<Option<Arc<crate::names::Ids>>>,
    /// The ids an earlier build gave: a node of another is one it had not.
    pub(crate) had: AtomicU64,
    /// Where each node of the text stood in the earlier build, in its order.
    pub(crate) ranks: crate::lock::Lock<FxHashMap<NodeId, usize>>,
    /// Some node's definer then stands after it now ([`taken_over`]).
    moved_about: AtomicBool,
    pub(crate) moved: Moved,
    pub(crate) doubts: Doubts,
    /// The nodes lost on their starts, each with the node it met there that is
    /// not on the line yet ([`lost_until`]).
    lost: crate::lock::Mx<Vec<(NodeId, NodeId)>>,
    lost_n: std::sync::atomic::AtomicUsize,
    /// The nodes that wait to be claimed, let go as the front reaches one.
    pub(crate) kept: crate::lock::Mx<Vec<NodeId>>,
}

/// Who has the starts (`Engine::set_starts`).
pub trait Starts: Send + Sync {
    /// The start of the node of this id, with these arguments, if there is one.
    fn start(&self, eng: &Engine, n: NodeId, op: OpId, args: &[ValueId]) -> Option<Arc<Start>>;

    /// Of what node `n` defines now, what the starts say it defined otherwise.
    fn moved(&self, _eng: &Engine, _n: NodeId, _defs: Vec<(Field, ValueId)>) -> Vec<(Field, ValueId)> {
        Vec::new()
    }

    /// What the nodes of the earlier build left of `f` that some node read, and
    /// which node each: what one that did not read it then may find there.
    fn left(&self, _eng: &Engine, _f: Field) -> &[Defined] {
        &[]
    }

    /// The values it may give yet, for a collection to keep.
    fn roots(&self, _keep: &mut dyn FnMut(ValueId)) {}
}

impl Front {
    /// `rec`, node `n`'s last run, replaced by another: kept where it was the
    /// first and first runs are.
    pub(crate) fn replaced(&self, n: NodeId, rec: Option<&Arc<crate::node::RunRecord>>) {
        if let Some(r) = rec.filter(|r| r.serial == 1 && !r.provisional)
            && self.keep_first.load(Ordering::Relaxed)
        {
            self.first.lock().insert(n, r.clone());
        }
    }

    /// At a quiet point: whether nothing has committed since the last.
    pub(crate) fn still(&self) -> bool {
        let n = self.commits.load(Ordering::Acquire) + 1;
        self.quiet_at.swap(n, Ordering::AcqRel) == n
    }

    pub(crate) fn new() -> Front {
        Front {
            on: AtomicBool::new(false),
            at: AtomicU64::new(0),
            passed: AtomicU64::new(0),
            at_pos: AtomicU64::new(0),
            passed_pos: AtomicU64::new(0),
            moving: AtomicBool::new(false),
            again: AtomicBool::new(false),
            began: crate::lock::Mx::new(Vec::new()),
            asking: crate::lock::Mx::new(Vec::new()),
            early: crate::lock::Mx::new(Vec::new()),
            early_n: std::sync::atomic::AtomicUsize::new(0),
            stands: AtomicBool::new(false),
            decide: AtomicU64::new(0),
            keep_first: AtomicBool::new(false),
            first: crate::lock::Mx::new(FxHashMap::default()),
            failed: crate::lock::Mx::new(Vec::new()),
            commits: AtomicU64::new(0),
            quiet_at: AtomicU64::new(0),
            used: AtomicU64::new(0),
            stood: AtomicU64::new(0),
            refuted: AtomicU64::new(0),
            given: crate::lock::Lock::new(None),
            finals: crate::lock::Lock::new(FxHashMap::default()),
            kept: crate::lock::Mx::new(Vec::new()),
            lost: crate::lock::Mx::new(Vec::new()),
            lost_n: std::sync::atomic::AtomicUsize::new(0),
            ids: crate::lock::Lock::new(None),
            had: AtomicU64::new(u64::MAX),
            ranks: crate::lock::Lock::new(FxHashMap::default()),
            moved_about: AtomicBool::new(false),
            moved: Moved::new(),
            doubts: Doubts::new(),
        }
    }
}

/// `node`'s start asked for, at its first run of an evaluation; true where
/// it is to be claimed and so does not run now: it is kept, dirty and
/// uncounted, until the front reaches it (`walk`) or the line is quiet.
pub(crate) fn begin(eng: &Engine, threads: usize, node: &Arc<Node>) -> bool {
    if threads < 2 || !eng.front.on.load(Ordering::Acquire) || node.start_asked.swap(true, Ordering::AcqRel) {
        return false;
    }
    let at_front = || {
        eng.front.at.load(Ordering::SeqCst) == node.id.raw() + 1
            && !crate::sched::past_frontier(eng, node, eng.frontier.load(Ordering::SeqCst))
            // (the front goes past a node as soon as it asks: what one asked
            // left on the line may be wrong yet, and a run on it wasted)
            && final_before(eng, node)
    };
    if at_front() {
        return false;
    }
    if node.start.lock().is_none() {
        let given = eng.front.given.read().clone();
        let t0 = std::time::Instant::now();
        let got = given.and_then(|g| g.start(eng, node.id, node.op(), &node.args()));
        if crate::sched::run_log() && t0.elapsed() > std::time::Duration::from_millis(1) {
            elog!(
                "start-made: node {} {} fields in {:?} cpu so far {} t {}",
                node.id.raw(),
                got.as_ref().map_or(0, |s| s.len()),
                t0.elapsed(),
                crate::lock::thread_cpu_ns(),
                crate::sched::log_clock(std::time::Instant::now())
            );
        }
        let Some(s) = got else {
            if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
                let v = eng.values();
                let args: Vec<String> = node
                    .args()
                    .iter()
                    .map(|&x| format!("{:x}={}", v.digest(x), v.render(x).chars().take(60).collect::<String>()))
                    .collect();
                elog!(
                    "no-start: node {} ({}) {}",
                    node.id.raw(),
                    eng.op(node.op()).name(),
                    args.join(" | ")
                );
            }
            return false;
        };
        *node.start.lock() = Some(s);
    }
    if node.start.lock().as_ref().is_some_and(|s| s.claimed) {
        *node.start.lock() = None;
        return true;
    }
    node.on_start.store(true, Ordering::SeqCst);
    // (the front came to it since: it stands at a node not run yet and looks
    // no more until a run ends, `walk`, which there may be none of. The start
    // is set and then the front looked at, there the front and then the
    // start: one of the two sees the other. Unseen, a run that goes round on
    // its start was never told, 2 loops of `tests/start.rs` in 60)
    fence(Ordering::SeqCst);
    if at_front() {
        let _one = node.start.lock();
        node.on_start.store(false, Ordering::SeqCst);
        return false;
    }
    eng.front.used.fetch_add(1, Ordering::Relaxed);
    eng.front.began.lock().push(node.id);
    false
}

/// Lists `node`, whose run ends with nothing made, to be let go by the front
/// (`walk`) or a quiet point.
pub(crate) fn keep(eng: &Engine, node: &Node) {
    node.start_kept.store(true, Ordering::SeqCst);
    eng.front.kept.lock().push(node.id);
}

/// `node`'s start named node `to`, on the line nowhere: false where that is no
/// node the earlier build had, or it has been so too often. Else it stays on its
/// start, kept ([`keep`]), and goes again once that node is placed
/// ([`let_found`]). Kept for the front alone, the text of Grail that writes to
/// the `.aux` file, met before the preamble's end had placed the point it writes
/// from, ran one node after another behind the front; one of them held the pages
/// back, and the pages the front, until nothing else was left to run.
pub(crate) fn lost_until(eng: &Engine, node: &Node, to: NodeId) -> bool {
    if to.raw() >= eng.front.had.load(Ordering::Acquire)
        || !node.on_start.load(Ordering::SeqCst)
        || node.start_fixes.fetch_add(1, Ordering::Relaxed) >= CORRECTIONS
    {
        return false;
    }
    let mut lost = eng.front.lost.lock();
    lost.push((to, node.id));
    eng.front.lost_n.store(lost.len(), Ordering::SeqCst);
    true
}

/// Lets go the nodes lost on one that is on the line now. (After each commit,
/// [`advance`]: the one that placed it, or that of the node lost itself.)
fn let_found(eng: &Engine, w: &Worker) {
    if eng.front.lost_n.load(Ordering::SeqCst) == 0 {
        return;
    }
    let mut found = Vec::new();
    {
        let mut lost = eng.front.lost.lock();
        lost.retain(|&(to, id)| {
            let Some(n) = eng.placed_node(id) else { return false };
            match n.state() {
                // (its worker about to put it back: that one looks after)
                State::Running | State::RunningDirty => true,
                State::Dirty if n.start_kept.load(Ordering::SeqCst) => {
                    let there = eng.on_line(to).is_some();
                    if there {
                        found.push(id);
                    }
                    !there
                }
                _ => false,
            }
        });
        eng.front.lost_n.store(lost.len(), Ordering::SeqCst);
    }
    for n in found.into_iter().filter_map(|n| eng.placed_node(n)) {
        let_go(eng, Some(w), n, false);
    }
}

/// Lets go a node kept ([`keep`]). (One still `Running`, its
/// worker about to put it back, is left: that worker moves the front after.)
/// By the front once (`front`): the line before one kept again is not what the
/// front took it for. A node moved to where the front has been is asked at a
/// quiet point alone, and a run that met there a node named by that one's wrong
/// start, on the line nowhere, was let go and lost again for ever, no quiet
/// point coming (amsldoc at -j8, on the starts of its text a command shorter).
/// Once let go, not once come to: one still `Running` then was taken for gone
/// already when its worker moved the front, and stood `Dirty` for ever, every
/// worker on a guess past it (`a_run_lost_on_a_wrong_start_is_taken_off_it` at
/// -j2, 1 loop in 20).
fn let_go(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, front: bool) {
    if n.state() != State::Dirty || (front && n.start_went.load(Ordering::SeqCst)) {
        return;
    }
    if n.start_kept.swap(false, Ordering::SeqCst) {
        if front {
            n.start_went.store(true, Ordering::SeqCst);
        }
        crate::sched::requeue(eng, w, n);
    }
}

/// The start `node` is on, if any.
pub(crate) fn of(node: &Node) -> Option<Arc<Start>> {
    if !node.on_start.load(Ordering::SeqCst) {
        return None;
    }
    node.start.lock().clone()
}

/// Whether `wake` asks `n` for a field its start answers: not asked now, it
/// is checked once (`check`), and looked at as soon as who asked is settled
/// ([`Doubts`]).
pub(crate) fn defers(eng: &Engine, n: &Node, wake: &Wake) -> bool {
    let (Cause::Changed { field, .. } | Cause::Rebind { field, .. }) = wake.cause else {
        return false;
    };
    let given = n.on_start.load(Ordering::SeqCst) && n.start.lock().as_ref().is_some_and(|s| s.touches(eng, field));
    if given
        && n.state() == State::Clean
        && let Some(by) = wake.by
    {
        eng.front.doubts.add(by, n.id);
    }
    given
}

/// The nodes on their starts that a change of what those say would have asked,
/// by the node to be settled for the start to be wrong for certain
/// ([`correct`]). Left to the front, which stops at the first node running
/// again, each long picture after a package's new register ran again only when
/// the one before it had (Grail, 2.7 s of 6.7).
pub(crate) struct Doubts {
    n: std::sync::atomic::AtomicUsize,
    of: crate::lock::Mx<FxHashMap<NodeId, FxHashSet<NodeId>>>,
}

impl Doubts {
    fn new() -> Doubts {
        Doubts {
            n: std::sync::atomic::AtomicUsize::new(0),
            of: crate::lock::Mx::new(FxHashMap::default()),
        }
    }

    fn add(&self, by: NodeId, n: NodeId) {
        let mut of = self.of.lock();
        of.entry(by).or_default().insert(n);
        self.n.store(of.len(), Ordering::Release);
    }

    /// Whether `n`, or a node before it, waits to be told whether its start is
    /// right.
    fn any(&self, eng: &Engine, n: &Node) -> bool {
        self.n.load(Ordering::Acquire) != 0
            && self.of.lock().values().flatten().any(|&x| {
                eng.placed_node(x)
                    .is_some_and(|x| x.on_start.load(Ordering::SeqCst) && x.pos_hint() <= n.pos_hint())
            })
    }

    fn clear(&self) {
        self.of.lock().clear();
        self.n.store(0, Ordering::Release);
    }

    /// The nodes that waited for the first of those they wait for, if that is
    /// settled now; none where it is not, or none waits.
    fn due(&self, eng: &Engine) -> Vec<NodeId> {
        if self.n.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let first = {
            let of = self.of.lock();
            let at = |n: &NodeId| eng.placed_node(*n).map_or(Pos(0), |n| n.pos_hint());
            of.keys().copied().min_by_key(at)
        };
        if crate::sched::run_log()
            && let Some(d) = first.and_then(|d| eng.placed_node(d))
        {
            note(d, "first in doubt");
        }
        // (gone, or claimed since: it will never be settled, and the node that
        // has its text asks on. Waited for, it held every doubt after it to the
        // quiet point: Grail with a package more, 1.7 s)
        let Some(first) = first.filter(|&d| {
            eng.placed_node(d)
                .is_none_or(|d| ended(d) || is_final(eng, d) || is_likely(eng, d))
        }) else {
            return Vec::new();
        };
        let mut of = self.of.lock();
        let due = of.remove(&first);
        self.n.store(of.len(), Ordering::Release);
        due.into_iter().flatten().collect()
    }
}

/// Whether `n` is gone, or claimed: it defines nothing, and nothing is to settle.
fn ended(n: &Node) -> bool {
    matches!(n.state(), State::Gone | State::Inert | State::RunningInert)
}

/// `n` is as it will be: it has committed and rests on nothing of a start, the
/// front has been past it, so every node before it has committed and been
/// asked, and none of those runs again.
fn is_final(eng: &Engine, n: &Node) -> bool {
    n.state() == State::Clean
        && !unsettled(n)
        && n.pos_hint().0 < eng.front.passed_pos.load(Ordering::Acquire)
        && settled_before(eng, n)
        && n.run_record().is_some_and(|r| !takes_unsettled(eng, n, &r))
}

/// Whether `n` is as it will be as far as anything says ([`is_final`] once the
/// front has been past it): it has committed, neither it nor a node before it is
/// in doubt or to run again for one. The front stands at the first node at work,
/// though its start may be right and nothing doubt it: held to what it had
/// passed, Grail's pictures were put right for a new package 0.4 s after the
/// value was known, behind a picture that did not read it. Told too early costs
/// a run ([`CORRECTIONS`] at most), never a result.
fn is_likely(eng: &Engine, n: &Node) -> bool {
    let fr = &eng.front;
    let at = n.pos_hint();
    n.state() == State::Clean
        && !n.start_checked.load(Ordering::SeqCst)
        && settled_before(eng, n)
        && !fr.doubts.any(eng, n)
        && !fr.early.lock().iter().any(|&id| {
            eng.placed_node(id)
                .is_some_and(|x| x.state() != State::Clean && x.pos_hint() <= at)
        })
        && n.run_record().is_some_and(|r| !takes_unsettled(eng, n, &r))
}

/// Whether `n` takes the output of a node it placed that is yet to settle: it
/// has gone on as if a picture were empty, and runs again once that is made.
/// (The fonts Grail's first picture loads are its placer's to define; none
/// there before the picture had run, starts that were right were put right for
/// certain, and half of the builds at -j16 made the text after it twice.)
fn takes_unsettled(eng: &Engine, n: &Node, r: &crate::node::RunRecord) -> bool {
    let open = |c: &NodeId| {
        eng.placed_node(*c).is_some_and(|c| match c.state() {
            State::Gone | State::Inert | State::RunningInert => false,
            State::Clean => unsettled(c),
            _ => true,
        })
    };
    r.placed.iter().any(|c| *c != n.id && open(c))
        && r.reads
            .iter()
            .any(|rd| matches!(*rd.kind(), ReadKind::Placed { i, .. } if r.placed.get(i).is_some_and(open)))
}

/// Queues the nodes in doubt that can be told now ([`Doubts::due`]): any
/// worker asks each ([`verify`]).
fn ask_doubts(eng: &Engine, w: &Worker) {
    loop {
        let due = eng.front.doubts.due(eng);
        if due.is_empty() {
            return;
        }
        for n in due.into_iter().filter_map(|n| eng.placed_node(n)) {
            ask_doubt(eng, w, n);
        }
    }
}

/// `n`, committed on its start, queued for any worker to ask what of the start
/// is wrong for certain ([`verify`]).
fn ask_doubt(eng: &Engine, w: &Worker, n: &Arc<Node>) {
    // (queued for it already: one entry for one doubt. The second was taken for
    // that of a check made since, and two workers verified the node at once)
    if n.state() == State::Clean && n.on_start.load(Ordering::SeqCst) && !n.start_doubt.swap(true, Ordering::SeqCst) {
        w.shared.outstanding.fetch_add(1, Ordering::SeqCst);
        w.ready().push(eng, n);
        w.offer();
    }
}

/// Where read `rd` of `n` is answered by what reaches the node: the field, and
/// the node whose place it is asked at (a picture reads before its placer:
/// [`Start::answers`]).
fn asked_at(n: &Node, rd: &ReadRec) -> Option<(Field, NodeId)> {
    match *rd.kind() {
        ReadKind::Field { f, at: Anchor::Me } => Some((f, n.id)),
        ReadKind::Field {
            f,
            at: Anchor::Before(p),
        } if n.parent == Some(p) => Some((f, p)),
        _ => None,
    }
}

/// Whether the reads of a run before stand on the start its node has now.
/// Where the start answers one it is not the line's to say, and it stands as
/// long as the start says the same: put right since ([`correct`]), or a node
/// before the reader having defined it anew, it does not. (Taken to stand
/// whatever the start said, each run a correction asked for ended with the last
/// one's products, and the node was wrong until the front came to it.)
pub(crate) struct OnStart {
    start: Option<Arc<Start>>,
    /// Something of it may have moved.
    live: bool,
    held: FxHashSet<(Field, NodeId, crate::api::PathId, Option<ValueId>)>,
}

impl OnStart {
    pub(crate) fn new(eng: &Engine, me: &Node, start: Option<Arc<Start>>) -> OnStart {
        let live = start.as_ref().is_some_and(|s| s.by)
            && (eng.front.moved.some.load(Ordering::SeqCst) || me.start_fixes.load(Ordering::Relaxed) > 0);
        OnStart {
            start,
            live,
            held: FxHashSet::default(),
        }
    }

    /// Whether `rd` stands, if the start answers it.
    pub(crate) fn stands(&mut self, eng: &Engine, me: &Node, rd: &ReadRec) -> Option<bool> {
        let s = self.start.as_ref().filter(|s| s.answers(eng, me, rd))?;
        let Some((f, place)) = asked_at(me, rd).filter(|_| self.live) else {
            return Some(true);
        };
        let key = (f, place, rd.path(), rd.seen());
        if self.held.contains(&key) {
            return Some(true);
        }
        let now = if crate::read::names_list(eng, rd.path()).is_some() {
            crate::read::names_on(eng, me.id, rd.path(), place, s)
        } else {
            crate::read::apply_path(eng, s.look(eng, place, f).flatten(), rd.path())
        };
        let holds = now == rd.seen();
        if holds {
            self.held.insert(key);
        }
        Some(holds)
    }
}

/// Whether a run on its start read a field some node before it has defined
/// otherwise than the start says ([`Moved`]). Its reads were on file nowhere
/// while it was at work, so nobody woke it for them: Grail's picture 685, 0.8 s,
/// on a box number a package had moved 0.6 s before it ended, was found wrong
/// 1.3 s after, at a quiet point, and each picture after it later still.
fn read_moved(eng: &Engine, n: &Node, s: &Start, mut reads: impl Iterator<Item = ReadRec>) -> bool {
    s.by && eng.front.moved.some.load(Ordering::SeqCst)
        && reads
            .any(|rd| asked_at(n, &rd).is_some_and(|(f, place)| s.has(eng, f) && in_doubt(eng, s, f, eng.node(place))))
}

/// Whether something says that what the start gives of `f` at `place` is not so:
/// a node before it has defined it otherwise, or who defined it is not before it.
fn in_doubt(eng: &Engine, s: &Start, f: Field, place: &Node) -> bool {
    eng.front.moved.any(eng, f, place, &mut |_| true)
        || s.says(f)
            .is_some_and(|x| astray(eng, place, x.1) || taken_over(eng, place, f, x.1).is_some())
}

/// A run at work on its start asks, at a step of its own (`Ctx::tick`), whether
/// that is wrong for certain in what it has read: put right, and begun again
/// now, not once it has ended (true: it is to stop).
pub(crate) fn correct_at_work(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, reads: &[ReadRec]) -> bool {
    let Some(s) = of(n) else { return false };
    if n.start_fixes.load(Ordering::Relaxed) >= CORRECTIONS || !read_moved(eng, n, &s, reads.iter().cloned()) {
        return false;
    }
    let mut settled: FxHashMap<NodeId, bool> = FxHashMap::default();
    let mut to: FxHashMap<Field, Defined> = FxHashMap::default();
    let mut asked: FxHashSet<(Field, crate::api::PathId)> = FxHashSet::default();
    for rd in reads {
        let Some((f, place)) = asked_at(n, rd) else { continue };
        // (one that finds its fields rests on more than this one: its commit
        // asks)
        if rd.path() == crate::read::SITE
            || crate::read::finds_fields(eng, rd.path())
            || !asked.insert((f, rd.path()))
            || !in_doubt(eng, &s, f, eng.node(place))
        {
            continue;
        }
        let Some((_, by)) = s.says(f) else { continue };
        match certain(eng, place, f, by, &mut settled) {
            Ok(x) if crate::read::apply_path(eng, x.0, rd.path()) != rd.seen() => {
                to.insert(f, x);
            }
            Ok(_) => {}
            Err(open) => {
                if crate::sched::run_log() {
                    let f = eng.values().render(f.0);
                    elog!("at-work: node {} {f} open on {open:?} by {by:?}", n.id.raw());
                }
            }
        }
    }
    let Some(&f) = to.keys().next() else {
        return false;
    };
    note_right(eng, n, &s, &to);
    let new = s.put_right(to);
    {
        let mut start = n.start.lock();
        if !n.on_start.load(Ordering::SeqCst) {
            return false;
        }
        *start = Some(Arc::new(new));
        n.start_fixes.fetch_add(1, Ordering::Relaxed);
    }
    note(n, "put right at work");
    eng.front.refuted.fetch_add(1, Ordering::Relaxed);
    crate::sched::mark_dirty_now(eng, w, n, wake(eng, f));
    true
}

/// `n` goes off its start: what it read of it is the line's to answer from
/// now on. One committed stays so, its products standing, and is queued to
/// be asked ([`verify`]); one to run, or at work, is asked by its run: a
/// run at work is told (`sched::note_stale`), and its commit checks all it
/// read (the commit sets `committing` and then looks at `on_start`, this
/// the other way round).
pub(crate) fn check(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>) {
    if !n.on_start.load(Ordering::Relaxed) {
        return;
    }
    // (a run at work is not thrown away for the front having come to it: it
    // asks the line for what it has read, and goes on reading the line.
    // Right starts lost their runs so, Grail's pictures up to 0.9 s each)
    if w.is_some() && n.state() == State::Running {
        n.start_told.store(HAND_OVER, Ordering::SeqCst);
        if n.state() == State::Running {
            // (its commit looks, `committed`)
            return;
        }
        n.start_told.store(0, Ordering::SeqCst);
    }
    // (listed before: whoever holds the list may ask for the lock, `unsettled`)
    eng.front.asking.lock().push(n.id);
    {
        // (one takes it off, under the lock: a second that came between
        // the two stores took back the first's `start_checked`, and the
        // node stood unasked on a wrong start)
        let _one = n.start.lock();
        if !n.on_start.load(Ordering::SeqCst) {
            return;
        }
        // (before `on_start` is cleared: at no moment does it look settled)
        n.start_checked.store(true, Ordering::SeqCst);
        n.on_start.store(false, Ordering::SeqCst);
    }
    note(n, "taken off");
    // (looked at after `on_start` is cleared: a run of it begun since reads
    // the line)
    if let (Some(w), State::Clean) = (w, n.state()) {
        w.shared.outstanding.fetch_add(1, Ordering::SeqCst);
        w.ready().push(eng, n);
        w.offer();
        return;
    }
    n.start_checked.store(false, Ordering::SeqCst);
    crate::sched::mark_stale_now(eng, w, n, wake(eng, eng.depth_field));
}

fn wake(eng: &Engine, field: Field) -> Wake {
    Wake {
        by: None,
        cause: Cause::Changed { field, site: None },
        at_ns: eng.now_ns(),
    }
}

/// `n` is to commit `defs`: those the starts have otherwise are listed
/// ([`Moved`]). Before its commit asks the readers on file: one that commits on
/// its start meanwhile files its reads and then looks at the list
/// ([`read_moved`]), so one of the two sees the other. (Listed after, a reader
/// whose commit crossed its definer's was told by neither, and stood on a wrong
/// start until the front came to it.)
pub(crate) fn committing<'a>(eng: &Engine, w: &Worker, n: &Node, defs: impl Iterator<Item = &'a crate::node::DefRec>) {
    if !eng.front.on.load(Ordering::Acquire) || w.shared.n == 1 {
        return;
    }
    let mut defs: Vec<(Field, ValueId)> = defs.filter(|d| d.rel.is_none()).map(|d| (d.f, d.value)).collect();
    if n.id.raw() < eng.front.had.load(Ordering::Acquire) {
        let given = eng.front.given.read().clone();
        defs = given.map_or_else(Vec::new, |g| g.moved(eng, n.id, defs));
    } else if !eng.op(n.op()).text() {
        defs.clear();
    }
    for (f, _) in defs {
        eng.front.moved.add(f, n.id);
    }
}

/// [`Node::start_told`]: the run asks the line for what it has read, and
/// goes on, on its start still.
pub(crate) const ASK: u8 = 1;
/// The run asks the line for what it has read, and reads the line from there.
pub(crate) const HAND_OVER: u8 = 2;

/// `n`, on its start, has committed: checked now where it was told at work
/// and ended before it looked.
pub(crate) fn committed(eng: &Engine, w: &Worker, n: &Arc<Node>) {
    let told = n.start_told.swap(0, Ordering::SeqCst) == HAND_OVER;
    if n.on_start.load(Ordering::SeqCst) {
        note(
            n,
            if behind(eng, n) {
                "committed behind"
            } else {
                "committed"
            },
        );
    }
    if told {
        check(eng, Some(w), n);
    } else if n.on_start.load(Ordering::SeqCst) && behind(eng, n) {
        // (once the text and the settling layer before it are done, as the
        // front would: `ask_again`, which the walk after this commit calls)
        let _one = n.start.lock();
        if n.on_start.load(Ordering::SeqCst) {
            let mut early = eng.front.early.lock();
            if !early.contains(&n.id) {
                early.push(n.id);
                eng.front.early_n.store(early.len(), Ordering::SeqCst);
            }
        }
    } else if let (Some(s), Some(r)) = (of(n), n.run_record())
        && read_moved(eng, n, &s, r.reads.iter())
    {
        ask_doubt(eng, w, n);
    }
}

/// (`PHITEX_RUN_LOG`) What becomes of `n`'s start.
fn note(n: &Node, what: &str) {
    if crate::sched::run_log() {
        elog!(
            "start-of: {} {what} {:?} on {} checked {} doubt {} t {}",
            n.id.raw(),
            n.state(),
            n.on_start.load(Ordering::SeqCst),
            n.start_checked.load(Ordering::SeqCst),
            n.start_doubt.load(Ordering::SeqCst),
            crate::sched::log_clock(std::time::Instant::now())
        );
    }
}

/// Whether the front has been past where `n` stands: placed there since, it is
/// met by no walk, and is asked as it commits. Left to the quiet point that
/// finds nothing to do, amsldoc's first page's finisher, placed in the class 3 ms
/// after the front, stood unasked on a right start for 0.5 s, and with it all
/// that waits for a settled prefix: `makeindex`, the pages behind it, and the
/// index, judged on a line without its pages and run a second time.
fn behind(eng: &Engine, n: &Node) -> bool {
    // (where it stands, or the last it passed: it goes on after the one it
    // stands at, and does not look again between the two)
    let fr = &eng.front;
    let at = fr
        .at_pos
        .load(Ordering::SeqCst)
        .max(fr.passed_pos.load(Ordering::SeqCst));
    n.pos_hint().0 + 1 < at
}

/// A run at work on its start, told to (`told`), asks the line for what it
/// has read (`reads`): refuted, or handed over to the line, its reads those
/// of any run from there (true).
pub(crate) fn ask_at_work(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, reads: &mut [ReadRec], told: u8) -> bool {
    let Some(s) = of(n) else { return true };
    let mut memo = crate::read::FoldMemo::new();
    let mut bad = None;
    for rd in reads.iter_mut().filter(|rd| s.answers(eng, n, rd)) {
        let Some(f) = rd.kind().field() else { continue };
        // (the field's count before its value is compared: a change after is
        // the commit's to see, as for a read of the line)
        let e = eng.field_epoch(f);
        if !crate::read::holds(eng, n, rd, &mut memo) {
            bad = Some(f);
            break;
        }
        // (one that finds its fields rests on more than this one's count)
        if told == HAND_OVER {
            rd.epoch = if crate::read::finds_fields(eng, rd.path()) {
                u64::MAX
            } else {
                e
            };
        }
    }
    if bad.is_none() && told != HAND_OVER {
        return false;
    }
    eng.front.asking.lock().push(n.id);
    {
        let _one = n.start.lock();
        n.on_start.store(false, Ordering::SeqCst);
    }
    if let Some(f) = bad {
        eng.front.refuted.fetch_add(1, Ordering::Relaxed);
        crate::sched::mark_stale_now(eng, w, n, wake(eng, f));
    }
    true
}

/// Nothing but runs on their starts is at work (`at_work`, raw ids plus one)
/// and nothing else can begin, for `alone` now: the first of them on the line
/// is told. It stands past the settling layer's frontier, where the front
/// does not come, and the layer may be waiting for it: on a wrong start it
/// may go round for ever. Asked, a right one goes on and loses nothing; one
/// still alone after [`ENDLESS`] reads the line. (Only that a run ends rests
/// on this, no result: a start may be checked at any time.)
pub(crate) fn alone(eng: &Engine, at_work: impl Iterator<Item = u64>, alone: std::time::Duration) {
    if eng.front.on.load(Ordering::Acquire) && alone >= ALONE {
        tell_first(eng, at_work, if alone < ENDLESS { ASK } else { HAND_OVER });
    }
}

/// Where every worker is at work and a run has gone on for long, what an idle
/// worker would do for the starts, done by that run at a step of its own
/// (`Ctx::tick`): with every worker on a guess that goes round there is no idle
/// one, and what would tell those runs waits for a worker for ever. The checks
/// queued are made; a node kept for the front that stands before all at work is
/// let go; with none, the first of them, where all are on their starts, is
/// told as by [`alone`], to read the line where it has gone on `over`. No run is
/// given up for it, and it is done a logarithmic number of times a run.
pub(crate) fn beside(eng: &Engine, w: &Worker, over: bool) {
    let sh = &w.shared;
    if !eng.front.on.load(Ordering::Acquire) || sh.n == 1 || sh.idle.load(Ordering::SeqCst) > 0 {
        return;
    }
    for id in crate::sched::take_checks(eng, sh) {
        verify(eng, w, eng.node(id));
        sh.done_one();
    }
    let place = |id: NodeId| eng.placed_node(id).map(|n| (n.pos_hint(), n));
    // (as for an idle worker, only where nothing can begin before the first of
    // them: asked with the text before it still to run, a right start was
    // refuted by what the line did not say yet)
    let Some(at_work) = crate::sched::all_at_work(sh) else {
        return;
    };
    let first = at_work.iter().map(|&x| place(NodeId::from_raw(x)).map(|x| x.0));
    let Some(first) = first.collect::<Option<Vec<_>>>().and_then(|x| x.into_iter().min()) else {
        return;
    };
    if crate::sched::queued_before(eng, sh, first) {
        return;
    }
    let kept = {
        let kept = eng.front.kept.lock();
        let still = kept.iter().filter_map(|&id| place(id));
        still
            .filter(|(_, n)| n.start_kept.load(Ordering::SeqCst) && n.state() == State::Dirty)
            .min_by_key(|x| x.0)
    };
    // (let go, it is what the line lacks: nobody is told before it has run)
    if let Some((_, n)) = kept.filter(|x| x.0 < first) {
        let_go(eng, Some(w), n, false);
        return;
    }
    let raw = at_work.into_iter().map(|x| x + 1);
    tell_first(eng, raw, if over { HAND_OVER } else { ASK });
}

/// Tells the first on the line of the runs at work, if all are on their starts.
fn tell_first(eng: &Engine, at_work: impl Iterator<Item = u64>, told: u8) {
    let mut first: Option<&Arc<Node>> = None;
    for x in at_work.filter_map(|x| x.checked_sub(1)) {
        let Some(n) = eng.placed_node(NodeId::from_raw(x)) else {
            return;
        };
        if !n.on_start.load(Ordering::SeqCst) {
            return;
        }
        if first.is_none_or(|m| n.pos_hint() < m.pos_hint()) {
            first = Some(n);
        }
    }
    if let Some(n) = first {
        n.start_told.fetch_max(told, Ordering::SeqCst);
    }
}

/// How long a worker finds nothing to do before [`alone`] asks, and hands over.
const ALONE: std::time::Duration = std::time::Duration::from_millis(20);
pub(crate) const ENDLESS: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a run on its start has been at work before it keeps its worker
/// (`Ctx::yield_to_prefix`).
pub(crate) const YOUNG: std::time::Duration = std::time::Duration::from_millis(20);

/// Whether every node before `n` is settled, of those taken off their
/// starts: none of them is asked, on its start again or running again.
fn settled_before(eng: &Engine, n: &Node) -> bool {
    let mut asking = eng.front.asking.lock();
    asking.retain(|&id| {
        eng.placed_node(id).is_some_and(|x| match x.state() {
            State::Gone | State::Inert | State::RunningInert => false,
            State::Clean => unsettled(x),
            _ => true,
        })
    });
    let at = n.pos_hint();
    !asking.iter().any(|&id| id != n.id && eng.node(id).pos_hint() < at)
}

/// `n` is woken: where the front has been past it, nothing after it is settled
/// until it has run (`Front::asking`). The commit that wakes it is unsettled
/// itself until all it wakes are, so no reader finds the line settled between
/// the two. Not known, a reader further on whose start was right was refuted by
/// what the line held before this one had run again, ran on that, and those that
/// rest on it after it: 1 text in 90 000 of `a_wrong_start_runs_no_reader_
/// with_a_right_one_again`, once each of 300 nodes four times.
pub(crate) fn to_run(eng: &Engine, w: &Worker, n: &Node) {
    if w.shared.n == 1 || !eng.front.on.load(Ordering::Acquire) || !behind(eng, n) {
        return;
    }
    let op = eng.op(n.op());
    if op.works_at_frontier() || op.final_only() {
        return;
    }
    let mut asking = eng.front.asking.lock();
    if !asking.contains(&n.id) {
        asking.push(n.id);
    }
}

/// [`settled_before`], for a node the front stands at: where it is not, the
/// next node settled has the front look again.
fn final_before(eng: &Engine, n: &Node) -> bool {
    if settled_before(eng, n) {
        return true;
    }
    eng.front.stands.store(true, Ordering::SeqCst);
    // (settled between the two looks: none after would look)
    settled_before(eng, n)
}

/// `n` on its start again, to be asked once every node before it is settled
/// ([`ask_again`]). A start is confirmed as soon as the line says the same;
/// it is refuted only by the final text. Refuted by what the text above held
/// meanwhile, a page's finisher whose start was right ran on a mark the
/// finisher before it had yet to define, and those after it on what that run
/// left (sample-sigconf: finishers 389, 408, 435, 443 again up to six times).
fn put_back(eng: &Engine, n: &Arc<Node>) -> bool {
    let _one = n.start.lock();
    // (woken since: it runs, on the line)
    if n.state() != State::Clean {
        return false;
    }
    n.on_start.store(true, Ordering::SeqCst);
    // (here, under its lock and before it is listed. Cleared by `verify`
    // after, it took back the flag of the check another worker had made of it
    // since, the node was never asked, and a wrong start stood: 1 loop in 11
    // of `a_wrong_start_runs_no_reader_with_a_right_one_again`, mc 104079)
    n.start_checked.store(false, Ordering::SeqCst);
    let mut early = eng.front.early.lock();
    early.push(n.id);
    eng.front.early_n.store(early.len(), Ordering::SeqCst);
    true
}

/// Whether `n` stands past the settling layer's frontier: what the layer makes
/// before it may be still to come, and the front does not go there (`walk`).
fn past(eng: &Engine, n: &Node) -> bool {
    crate::sched::past_frontier(eng, n, eng.frontier.load(Ordering::SeqCst))
}

/// Asks the first of the nodes put back again, where every node before it is
/// settled, or for good at a quiet point (`quiet`), where nothing is on its
/// way. Looked at as a node settles, by the worker that did it.
fn ask_again(eng: &Engine, w: &Worker, quiet: bool) {
    let fr = &eng.front;
    if fr.early_n.load(Ordering::SeqCst) == 0 {
        return;
    }
    let first = {
        let mut early = fr.early.lock();
        early.retain(|&id| {
            eng.placed_node(id)
                .is_some_and(|x| x.on_start.load(Ordering::SeqCst) && !matches!(x.state(), State::Gone | State::Inert))
        });
        fr.early_n.store(early.len(), Ordering::SeqCst);
        early.iter().copied().min_by_key(|&id| eng.node(id).pos_hint())
    };
    // (one the front has yet to come to, put right on the way, is the front's:
    // taken off its start at once, Grail's pictures ran again on a line without
    // the arrows and the fonts of those before them. Asked with the list let
    // go: who puts a node back holds its lock and then takes the list)
    let first = first.filter(|&id| {
        let n = eng.node(id);
        quiet || (behind(eng, n) && !past(eng, n) && settled_before(eng, n))
    });
    if first.is_some() {
        let mut early = fr.early.lock();
        early.retain(|&id| Some(id) != first);
        fr.early_n.store(early.len(), Ordering::SeqCst);
    }
    if let Some(id) = first {
        if quiet {
            fr.decide.store(id.raw() + 1, Ordering::SeqCst);
        }
        check(eng, Some(w), eng.node(id));
    }
}

/// A committed node taken off its start ([`check`]), taken from a queue by
/// any worker: each read it made of a field its start has asked of the
/// line. Where all hold it is as any clean node, no run, no commit; at the
/// first that does not it is asked again. Its other reads were the line's
/// all along. A change after `on_start` was cleared asks it as it would any
/// reader, so nothing is missed between the two. One not clean any more has
/// a run due that reads the line.
pub(crate) fn verify(eng: &Engine, w: &Worker, n: &Arc<Node>) {
    note(n, "verify");
    let doubt = n.start_doubt.swap(false, Ordering::SeqCst);
    if n.on_start.load(Ordering::SeqCst) {
        // (left in doubt of a node: one that has settled since looked before that
        // doubt was there, and may be the last to commit for long)
        if doubt && !correct(eng, w, n, true) {
            ask_doubts(eng, w);
        }
        return;
    }
    // (off it: whichever of its entries comes first asks its reads, the others
    // find it done, or leave it to the one at it, which looks again after. Told
    // apart by the doubt's flag, a check was taken for a doubt whose entry a run
    // had used up, and never made: the node stayed unsettled, and one that waited
    // for it was queued for ever, 1 build of Grail in 400 at -j8)
    while n.start_checked.load(Ordering::SeqCst) && !n.start_asking.swap(true, Ordering::SeqCst) {
        if n.start_checked.load(Ordering::SeqCst) {
            verify_checked(eng, w, n);
        }
        n.start_asking.store(false, Ordering::SeqCst);
    }
}

/// [`verify`], of a node taken off its start and not asked yet.
fn verify_checked(eng: &Engine, w: &Worker, n: &Arc<Node>) {
    let stands = verify_reads(eng, w, n);
    if stands.is_none() && correct(eng, w, n, false) {
        ask_again(eng, w, false);
        return;
    }
    // (unsettled until here, `unsettled`. One put back is another's to take
    // off its start at once: its flag is not touched here after)
    if stands.is_some() || !put_back(eng, n) {
        n.start_checked.store(false, Ordering::SeqCst);
    }
    note(
        n,
        if stands == Some(true) {
            "stands"
        } else {
            "does not stand"
        },
    );
    if stands == Some(true) {
        eng.front.stood.fetch_add(1, Ordering::Relaxed);
    }
    // (a node the front stands at may wait for just this, `final_before`)
    if eng.front.stands.swap(false, Ordering::SeqCst) {
        advance(eng, Some(w));
    } else {
        ask_again(eng, w, false);
        ask_doubts(eng, w);
    }
    // (whatever the answer: a run that committed meanwhile let go who waited
    // then, and one may have come to wait since)
    crate::sched::release_waiting(eng, Some(w), n.id);
}

/// (`PHITEX_RUN_LOG`) What a start is put right in, and who defined it: in the
/// earlier build, and on the line.
fn note_right(eng: &Engine, n: &Node, s: &Start, to: &FxHashMap<Field, Defined>) {
    if !crate::sched::run_log() {
        return;
    }
    let who = |x: Option<NodeId>| {
        x.map_or_else(String::new, |i| {
            let at = eng.placed_node(i).map(|x| (x.state(), x.pos_hint().0, unsettled(x)));
            format!("{}{at:x?}", i.raw())
        })
    };
    let show = |x: Option<ValueId>| x.map(|x| eng.values().render(x).chars().take(80).collect::<String>());
    for (f, (x, by)) in to {
        let was = s.says(*f).unwrap_or_default();
        elog!(
            "put-right: {} at {:x} {} was {:?} of {} now {:?} of {} front {:x} passed {:x} t {}",
            n.id.raw(),
            n.pos_hint().0,
            eng.values().render(f.0),
            show(was.0),
            who(was.1),
            show(*x),
            who(*by),
            eng.front.at_pos.load(Ordering::SeqCst),
            eng.front.passed_pos.load(Ordering::SeqCst),
            crate::sched::log_clock(std::time::Instant::now())
        );
    }
}

/// How often a node's start is put right ([`correct`]): what the line says
/// for certain is no guess, but a node that moves past the front may take it
/// back.
const CORRECTIONS: u32 = 8;

/// `n`, whose start the line does not confirm while text before it is to
/// settle, runs again at once on its start put right, where the line says
/// otherwise for certain: a length set anew in the preamble is wrong in the
/// start of every paragraph as soon as the preamble is done. Waited for, each
/// ran only when all before it had, one after another. `whole`: only if
/// nothing else of it is open; else it is asked again once the node that
/// leaves it open is settled (a package's registers move what twenty of the
/// preamble's nodes define: one run for all, not one for each).
fn correct(eng: &Engine, w: &Worker, n: &Arc<Node>, whole: bool) -> bool {
    let (Some(s), Some(r)) = (n.start.lock().clone(), n.run_record()) else {
        return false;
    };
    if !s.by || n.start_fixes.load(Ordering::Relaxed) >= CORRECTIONS {
        return false;
    }
    let mut memo = crate::node::HoldMemo::default();
    let moved = r.scope_moved(eng);
    let mut settled: FxHashMap<NodeId, bool> = FxHashMap::default();
    let mut to: FxHashMap<Field, Defined> = FxHashMap::default();
    let mut open = None;
    let mut later: Vec<NodeId> = Vec::new();
    let mut on_start = OnStart::new(eng, n, Some(s.clone()));
    for rd in r.reads.iter() {
        let Some((f, place)) = asked_at(n, &rd) else {
            // (one of the line's to answer, of a field the start has too: who
            // changed it left it to this check, `defers`)
            if whole
                && let Some(f) = rd.kind().field()
                && open.is_none()
                && s.touches(eng, f)
                && !s.answers(eng, n, &rd)
                && !r.read_holds(eng, n, &rd, moved, &mut memo)
            {
                open = Some(f);
            }
            continue;
        };
        let names = crate::read::names_list(eng, rd.path()).is_some();
        if !(s.has(eng, f) && (names || !to.contains_key(&f))) || r.read_holds(eng, n, &rd, moved, &mut memo) {
            continue;
        }
        // (a names read rests on each field it names, the list's value aside)
        let mut of = vec![f];
        if names {
            of.extend(crate::read::found_fields(eng, n.id, f, rd.path(), place, false));
        }
        let root = f;
        for (i, f) in of.into_iter().enumerate() {
            if to.contains_key(&f) {
                continue;
            }
            let Some((_, by)) = s.says(f) else { continue };
            match certain(eng, place, f, by, &mut settled) {
                // (what the start says already is no correction: a list of
                // names made as before, looked at before the name that had
                // changed was, used up all the runs a start is put right in)
                // (but the run may have read it before the start said so)
                Ok(x) if s.look(eng, place, f) == Some(x.0) => {
                    if on_start.stands(eng, n, &rd) == Some(false) {
                        open = Some(root);
                    }
                }
                Ok(x) => {
                    to.insert(f, x);
                }
                // (what no node has defined otherwise is not in doubt: the
                // line has yet to come to it. Waited for, Grail's pictures
                // after a new package each ran again only once the one before
                // it had, for the fonts that one was to add to a list)
                Err(open) if whole && in_doubt(eng, &s, f, eng.node(place)) => {
                    // (one settled already leaves it open otherwise: the
                    // front asks. Waited for, it would be due at once)
                    let waits = |d: &NodeId| *d != n.id && !settled.get(d).copied().unwrap_or(false);
                    if let Some(d) = open.filter(waits) {
                        eng.front.doubts.add(d, n.id);
                    }
                    return false;
                }
                // (a field a names read finds: on file for the reader only
                // where the line had the list as it was read)
                Err(Some(d)) if i > 0 && !settled.get(&d).copied().unwrap_or(false) => later.push(d),
                Err(_) => {}
            }
        }
    }
    let Some(f) = to.keys().next().copied().or(open) else {
        for d in later {
            eng.front.doubts.add(d, n.id);
        }
        return false;
    };
    note_right(eng, n, &s, &to);
    let new = s.put_right(to);
    {
        let mut start = n.start.lock();
        if n.state() != State::Clean {
            return false;
        }
        *start = Some(Arc::new(new));
        n.start_fixes.fetch_add(1, Ordering::Relaxed);
        // (as `put_back`)
        n.on_start.store(true, Ordering::SeqCst);
        n.start_checked.store(false, Ordering::SeqCst);
        let mut early = eng.front.early.lock();
        early.push(n.id);
        eng.front.early_n.store(early.len(), Ordering::SeqCst);
    }
    eng.front.refuted.fetch_add(1, Ordering::Relaxed);
    crate::sched::mark_stale_now(eng, Some(w), n, wake(eng, f));
    true
}

/// What reaches node `n` of `f`, and from where, if no node before it can say
/// otherwise any more: it comes from a settled node standing no earlier than
/// `by`, which defined it in the earlier build; or that one is settled and
/// defines it no longer. Else the node to be settled first, if it is known.
fn certain(
    eng: &Engine,
    n: NodeId,
    f: Field,
    by: Option<NodeId>,
    settled: &mut FxHashMap<NodeId, bool>,
) -> Result<Defined, Option<NodeId>> {
    let Some(r) = crate::read::reaching_at(eng, f, n, false) else {
        return Err(None);
    };
    // (one that has come between since)
    let by = taken_over(eng, eng.node(n), f, by).map_or(by, |x| Some(x.0.id));
    // (one the earlier build had and no run has placed yet may still come)
    let was = match by {
        // (after the reader now, or its text another's: it defines nothing here)
        Some(b) if astray(eng, eng.node(n), Some(b)) => None,
        Some(b) => {
            // (nor one placed in this build and gone since. Taken for one to
            // settle, a doubt was left of it, due at once as it was gone, and the
            // reader asked again, and again: a build of Grail that never ended,
            // 1 in some thousands at -j16)
            let b = eng.placed_node(b).ok_or(None)?;
            (!ended(b)).then_some(b)
        }
        None => None,
    };
    let now = r.by.and_then(|b| eng.placed_node(b));
    let last = match (now, was) {
        (Some(d), Some(b)) if d.pos_hint() < b.pos_hint() => b,
        (Some(d), _) => d,
        (None, b) => b.ok_or(None)?,
    };
    let ok = *settled
        .entry(last.id)
        .or_insert_with(|| is_final(eng, last) || is_likely(eng, last));
    // (another's than the one it had: not one a group may end yet)
    let stays = r.by == by || now.is_none_or(|d| own_def(eng, d, f).is_some_and(|y| y.base));
    // (read again once that is known: as `verify_reads`)
    let same = || crate::read::reaching_at(eng, f, n, false).is_some_and(|x| (x.value, x.by) == (r.value, r.by));
    if ok && stays && !r.provisional && same() {
        Ok((r.value, r.by))
    } else {
        Err(Some(last.id))
    }
}

/// Whether `n` rests on answers of its start the line has not confirmed: to
/// one that waits for it, it has yet to settle.
pub(crate) fn unsettled(n: &Node) -> bool {
    let open = || n.on_start.load(Ordering::SeqCst) || n.start_checked.load(Ordering::SeqCst);
    // (a node put back, or taken off again, changes both, under its start's
    // lock: read one after the other they said of one put back between the two
    // that it was settled. It left the list of those asked for good, and what
    // stood after it was refuted by what it had yet to correct: 1 text in
    // 20 000 of `a_wrong_start_runs_no_reader_with_a_right_one_again`, up to
    // four runs of each node)
    open()
        || (n.start_asked.load(Ordering::SeqCst) && {
            let _one = n.start.lock();
            open()
        })
}

fn verify_reads(eng: &Engine, w: &Worker, n: &Arc<Node>) -> Option<bool> {
    let (Some(s), Some(r)) = (n.start.lock().clone(), n.run_record()) else {
        return Some(false);
    };
    if n.state() != State::Clean {
        return Some(false);
    }
    // (asked before the reads are: settled after, they had been read off a line
    // a node before was yet to correct)
    let settled = settled_before(eng, n) || eng.front.decide.load(Ordering::SeqCst) == n.id.raw() + 1;
    let mut memo = crate::node::HoldMemo::default();
    let moved = r.scope_moved(eng);
    let bad = r.reads.iter().find(|rd| {
        rd.kind().field().is_some_and(|f| s.touches(eng, f))
            && (!r.read_holds(eng, n, rd, moved, &mut memo) || !crate::commit::witnessed(eng, n, &r, rd))
    });
    if let Some(rd) = bad {
        if !settled {
            return None;
        }
        eng.front.refuted.fetch_add(1, Ordering::Relaxed);
        if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
            let v = eng.values();
            let show =
                |x: Option<ValueId>| x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(160).collect());
            let now = crate::read::answer(eng, n, rd.kind(), rd.path());
            elog!(
                "start: node {} ({}) refuted: {} {:?} seen {} now {}",
                n.id.raw(),
                eng.op(n.op()).name(),
                rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                *rd.kind(),
                show(rd.seen()),
                show(now)
            );
            elog!("start-diff: node {} {}", n.id.raw(), first_diff(eng, rd.seen(), now));
            eng.front.failed.lock().push(Failed {
                node: n.id,
                rd,
                at: eng.now_ns(),
                now,
                products: products(&r),
            });
        }
        let f = rd.kind().field().unwrap_or(eng.depth_field);
        crate::sched::mark_stale_now(eng, Some(w), n, wake(eng, f));
        return Some(false);
    }
    Some(true)
}

/// (profile, `PHITEX_STANDS_TRACE`) A read a start answered that its check
/// found otherwise.
pub(crate) struct Failed {
    node: NodeId,
    rd: ReadRec,
    at: u64,
    now: Option<ValueId>,
    products: Products,
}

/// What a run made: its output, definitions and contributions.
type Products = (ValueId, Vec<(Field, ValueId)>, Vec<(Field, ValueId)>);

fn products(r: &crate::node::RunRecord) -> Products {
    let mut defs: Vec<_> = r.defs.iter().map(|d| (d.f, d.value)).collect();
    defs.sort_unstable_by_key(|d| d.0.0);
    (r.output, defs, r.contribs.iter().map(|c| (c.0, c.1)).collect())
}

/// (profile) Where two values first differ, by the places of the lists.
fn first_diff(eng: &Engine, a: Option<ValueId>, b: Option<ValueId>) -> String {
    let v = eng.values();
    let show = |x: Option<ValueId>| x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(150).collect());
    let list = |x: Option<ValueId>| -> Option<Vec<ValueId>> {
        let x = x?;
        match &*v.get(x) {
            crate::values::Value::List(xs) => Some(xs.to_vec()),
            crate::values::Value::Seq(_) => Some(v.seq_to_vec(x)),
            _ => None,
        }
    };
    let (mut a, mut b, mut at) = (a, b, String::new());
    while let (Some(xs), Some(ys)) = (list(a), list(b)) {
        let n = xs.len().max(ys.len());
        let Some(i) = (0..n).find(|&i| xs.get(i) != ys.get(i)) else {
            break;
        };
        at = format!("{at}[{i}/{}/{}]", xs.len(), ys.len());
        (a, b) = (xs.get(i).copied(), ys.get(i).copied());
    }
    format!("at {at}: start {} line {}", show(a), show(b))
}

/// (profile) Each start refuted, as the evaluation ends: whether the line
/// came to what it had said after all, and whether the node's last run made
/// anything other than the one on its start.
fn report_failed(eng: &Engine) {
    let v = eng.values();
    for x in std::mem::take(&mut *eng.front.failed.lock()) {
        let Some(n) = eng.placed_node(x.node) else { continue };
        let end = crate::read::answer(eng, n, x.rd.kind(), x.rd.path());
        let what = match n.run_record() {
            _ if n.state() != State::Clean => "gone".to_owned(),
            Some(r) => {
                let p = products(&r);
                let mut ds: Vec<String> = Vec::new();
                for (f, y) in &p.1 {
                    if !x.products.1.contains(&(*f, *y)) {
                        ds.push(v.render(f.0));
                    }
                }
                let n = ds.len();
                ds.truncate(3);
                format!(
                    "output {} contribs {} defs {n} {}",
                    if p.0 == x.products.0 { "same" } else { "moved" },
                    if p.2 == x.products.2 { "same" } else { "moved" },
                    ds.join(" ")
                )
            }
            None => "no run".to_owned(),
        };
        elog!(
            "start-end: node {} ({}) {} at {}: the start {}; {what}",
            x.node.raw(),
            eng.op(n.op()).name(),
            x.rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
            x.at,
            if end == x.rd.seen() {
                "was right"
            } else if end == x.now {
                "was wrong"
            } else {
                "and the check were wrong"
            }
        );
    }
}

/// Moves the front past every node committed from where it stands, each
/// checked as it is passed, to the first that is not or that the settling
/// layer has not passed; called as a run ends, and as the layer's frontier
/// moves, by a worker that holds a count of the outstanding nodes: a quiet
/// point while it walks would write out a node it has taken off its start
/// and not queued yet. One worker at a time moves it; one that comes meanwhile leaves
/// word and goes on.
pub(crate) fn advance(eng: &Engine, w: Option<&Worker>) {
    let fr = &eng.front;
    if !fr.on.load(Ordering::Acquire) {
        return;
    }
    if let Some(w) = w {
        let_found(eng, w);
        ask_again(eng, w, false);
    }
    fr.again.store(true, Ordering::SeqCst);
    while fr.again.load(Ordering::SeqCst) {
        if fr.moving.swap(true, Ordering::SeqCst) {
            return;
        }
        while fr.again.swap(false, Ordering::SeqCst) {
            walk(eng, w);
        }
        fr.moving.store(false, Ordering::SeqCst);
    }
    if let Some(w) = w {
        ask_doubts(eng, w);
    }
}

fn walk(eng: &Engine, w: Option<&Worker>) {
    let fr = &eng.front;
    // (the last node looked at, looked at again: the rest of its segment
    // after it, then the segments after)
    let at = fr.at.load(Ordering::Acquire).checked_sub(1);
    let mut last = at
        .and_then(|i| eng.placed_node(NodeId::from_raw(i)))
        .map(|n| (n, n.pos_hint().0 + 1));
    let mut ids: Vec<NodeId> = last.iter().map(|x| x.0.id).collect();
    let mut seg = eng.order.first();
    // (moved since: on from where it stood, `rest_of_segment`)
    if let Some((n, _)) = last
        && let Some(at) = fr.at_pos.load(Ordering::Acquire).checked_sub(1).map(Pos)
        && n.pos_hint() != at
    {
        ids.clear();
        seg = rest_of_segment(eng, n, at, &mut ids);
        last = None;
    }
    loop {
        for &id in &ids {
            let n = eng.node(id);
            let place = n.pos_hint().0 + 1;
            last = Some((n, place));
            let op = eng.op(n.op());
            // (nor for one whose run panicked on what the line holds: it
            // waits for the quiet point's decision, `Node::held_panic`)
            if op.works_at_frontier() || op.final_only() || n.held_panic.load(Ordering::Acquire) {
                continue;
            }
            let state = n.state();
            if matches!(state, State::Gone | State::Inert | State::RunningInert) {
                continue;
            }
            let past = crate::sched::past_frontier(eng, n, eng.frontier.load(Ordering::Acquire));
            let stops = past || state != State::Clean;
            if stops {
                // (before the node is looked at, `begin`)
                fr.at_pos.store(place, Ordering::SeqCst);
                // (gone back, to where a node had moved from: what is after it
                // is to be passed again)
                fr.passed_pos.fetch_min(place, Ordering::SeqCst);
                fr.at.store(id.raw() + 1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
            }
            // (one at work on its start goes on until the text before it is
            // settled: `verify` looks here again then. So does one kept: let
            // go while a node before it was yet to be asked again, a run that
            // met there a node named by that one's wrong start, on the line
            // nowhere, was kept again and let go again for ever; amsldoc at
            // -j8 on the starts of its text a paragraph shorter, 4 in 10)
            let waits = n.on_start.load(Ordering::SeqCst) || n.start_kept.load(Ordering::SeqCst);
            if !past && stops && waits && !final_before(eng, n) {
                return;
            }
            if !past {
                check(eng, w, n);
                let_go(eng, w, n, true);
            }
            if stops {
                if crate::sched::run_log() {
                    note(
                        n,
                        if past {
                            "front stops at, past the layer"
                        } else {
                            "front stops at"
                        },
                    );
                }
                return;
            }
            if n.on_start.load(Ordering::SeqCst) {
                note(n, "front leaves on its start");
            }
            fr.passed_pos.store(place, Ordering::Release);
            fr.passed.store(id.raw() + 1, Ordering::Release);
        }
        ids.clear();
        if let Some((n, place)) = last {
            seg = rest_of_segment(eng, n, Pos(place - 1), &mut ids);
        } else if let Some(s) = seg {
            // (the line's first segment)
            ids.extend(eng.seg(s).inner.read().nodes.values().copied());
        }
        while ids.is_empty() {
            let Some(next) = seg.and_then(|s| eng.order.next(s, eng.seg(s).lo)) else {
                fr.at_pos.store(last.map_or(0, |x| x.1), Ordering::Release);
                fr.at.store(last.map_or(0, |x| x.0.id.raw() + 1), Ordering::Release);
                return;
            };
            ids.extend(eng.seg(next).inner.read().nodes.values().copied());
            seg = Some(next);
        }
    }
}

/// The nodes after `n`, which stood at `at` when it was looked at, in their
/// segment. Where it has moved since, the whole of the segment of the earlier
/// place: a page's finisher moves as its page takes another's place, and gone on
/// from there the front left what stood between unasked until a quiet point (a
/// node of Grail's text on a wrong start for 0.9 s, and the pictures that rest
/// on it after); a split or a rebalance moves the labels within a segment, and
/// from either label alone nodes moved below it would be passed unseen. One
/// looked at twice loses nothing.
fn rest_of_segment(eng: &Engine, n: &Node, at: Pos, ids: &mut Vec<NodeId>) -> Option<SegId> {
    let s = eng.seg_for_pos(at)?;
    {
        let inner = s.inner.read();
        if inner.nodes.get(&at) == Some(&n.id) {
            ids.extend(inner.nodes.range((Excluded(at), Unbounded)).map(|(_, &x)| x));
            return Some(s.id);
        }
    }
    let s = eng.seg_for_pos(at.min(n.pos_hint()))?;
    ids.extend(s.inner.read().nodes.values().copied());
    Some(s.id)
}

/// At a quiet point: every node still on its start is checked, wherever the
/// front stands; whether there was one.
pub(crate) fn check_all(eng: &Engine, w: &Worker) {
    if !eng.front.on.load(Ordering::Acquire) {
        return;
    }
    for id in std::mem::take(&mut *eng.front.began.lock()) {
        if let Some(n) = eng.placed_node(id) {
            check(eng, Some(w), n);
        }
    }
    if w.shared.outstanding.load(Ordering::SeqCst) == 0 {
        ask_again(eng, w, true);
    }
    if w.shared.outstanding.load(Ordering::SeqCst) == 0 {
        // (nothing to run, and so every check made)
        #[cfg(debug_assertions)]
        for i in 0..eng.nodes.len() {
            assert!(
                !eng.nodes
                    .get(i)
                    .is_some_and(|n| n.state() == State::Clean && unsettled(n)),
                "a quiet point with node {i} taken off its start and not asked"
            );
        }
        for id in std::mem::take(&mut *eng.front.kept.lock()) {
            if let Some(n) = eng.placed_node(id) {
                let_go(eng, Some(w), n, false);
            }
        }
    }
}

/// The evaluation's end: no start outlives it.
pub(crate) fn end(eng: &Engine) {
    line_out(eng);
    // (`PHITEX_END_CHECK=1`, a check: every read of every clean node asked
    // again, `Engine::unheld`, and where each node stands, `Engine::misplaced`,
    // of any build)
    if std::env::var_os("PHITEX_END_CHECK").is_some() {
        for l in eng.unheld().into_iter().chain(eng.misplaced()) {
            eprintln!("end-check: {l}");
        }
    }
    if !eng.front.on.swap(false, Ordering::AcqRel) {
        return;
    }
    report_failed(eng);
    #[cfg(debug_assertions)]
    for n in (0..eng.nodes.len()).filter_map(|i| eng.nodes.get(i)) {
        assert!(
            !n.on_start.load(Ordering::Acquire) || matches!(n.state(), State::Gone | State::Inert),
            "node {} never checked against the line",
            n.id.raw()
        );
    }
    clear(eng);
}

/// The evaluation fails: its starts end with it, those that no check has come to
/// too. What they answered is asked of the line as the next one begins, with all
/// a commit cut short may have left (`Engine::repair`). (A node queued to be
/// asked is clean, and only what was to run was left to the next evaluation: it
/// kept the start's answer, and an edit went on from it.)
pub(crate) fn given_up(eng: &Engine) {
    if eng.front.on.swap(false, Ordering::AcqRel) {
        eng.repair.store(true, Ordering::Release);
        clear(eng);
    }
}

fn clear(eng: &Engine) {
    eng.front.at.store(0, Ordering::Release);
    eng.front.passed.store(0, Ordering::Release);
    eng.front.at_pos.store(0, Ordering::Release);
    eng.front.passed_pos.store(0, Ordering::Release);
    eng.front.lost.lock().clear();
    eng.front.ranks.write().clear();
    eng.front.moved_about.store(false, Ordering::Release);
    eng.front.lost_n.store(0, Ordering::Release);
    eng.front.quiet_at.store(0, Ordering::Release);
    eng.front.commits.store(0, Ordering::Release);
    eng.front.began.lock().clear();
    eng.front.asking.lock().clear();
    eng.front.early.lock().clear();
    eng.front.early_n.store(0, Ordering::Release);
    eng.front.decide.store(0, Ordering::Release);
    eng.front.stands.store(false, Ordering::Release);
    *eng.front.given.write() = None;
    eng.front.finals.write().clear();
    *eng.front.ids.write() = None;
    eng.front.had.store(u64::MAX, Ordering::Release);
    eng.front.moved.clear();
    eng.front.doubts.clear();
    eng.front.kept.lock().clear();
    for i in 0..eng.nodes.len() {
        if let Some(n) = eng.nodes.get(i) {
            *n.start.lock() = None;
            n.on_start.store(false, Ordering::Release);
            n.start_checked.store(false, Ordering::Release);
            n.start_asked.store(false, Ordering::Release);
            n.start_kept.store(false, Ordering::Release);
            n.start_went.store(false, Ordering::Release);
            n.start_fixes.store(0, Ordering::Release);
            n.start_doubt.store(false, Ordering::Release);
            n.start_asking.store(false, Ordering::Release);
        }
    }
}

/// (`PHITEX_END_LINE=<file>`, a check) The line as the evaluation leaves it,
/// or as it fails: each node in its order, how it was placed, and what it
/// made, by content. Two builds of one document give the same; the first line
/// that differs names the node that is wrong where every read holds.
/// `PHITEX_END_VALUES=1`: with the values, cut short, and each node's reads
/// that do not hold.
pub(crate) fn line_out(eng: &Engine) {
    use std::fmt::Write as _;
    let Some(path) = std::env::var_os("PHITEX_END_LINE") else {
        return;
    };
    let v = eng.values();
    let raw = |n: Option<NodeId>| n.map_or(-1, |n| i64::try_from(n.raw()).unwrap_or(-1));
    let values = std::env::var_os("PHITEX_END_VALUES").is_some();
    let show = |x: Option<ValueId>| {
        x.filter(|_| values).map_or_else(String::new, |x| {
            format!(" {}", v.render(x).chars().take(1500).collect::<String>())
        })
    };
    let mut out = String::new();
    for sid in eng.order.all() {
        let ids: Vec<NodeId> = eng.seg(sid).inner.read().nodes.values().copied().collect();
        for id in ids {
            let n = eng.node(id);
            let _ = write!(
                out,
                "node {} ({}) key {:x} {:?} parent {} anchor {} slot {} rank {} claimer {}",
                id.raw(),
                eng.op(n.op()).name(),
                eng.node_name(n.op(), &n.args()),
                n.state(),
                raw(n.parent),
                raw(n.anchor()),
                n.slot(),
                n.rank(),
                raw(n.claimer())
            );
            if values {
                let _ = write!(
                    out,
                    " runs {} on start {} checked {} kept {} held {} parked on {:?}",
                    n.runs.load(Ordering::Relaxed),
                    n.on_start.load(Ordering::SeqCst),
                    n.start_checked.load(Ordering::SeqCst),
                    n.start_kept.load(Ordering::SeqCst),
                    n.held_panic.load(Ordering::SeqCst),
                    n.parked_on.lock().map(|f| v.render(f.0))
                );
                if let Some(r) = n.run_record() {
                    let mut memo = crate::read::FoldMemo::new();
                    for rd in r.reads.iter().filter(|rd| !crate::read::holds(eng, n, rd, &mut memo)) {
                        let _ = write!(
                            out,
                            "\n  MOVED {} {:?}{}",
                            rd.kind().field().map_or_else(String::new, |f| v.render(f.0)),
                            rd.kind(),
                            show(rd.seen())
                        );
                    }
                }
            }
            if let Some(r) = n.run_record() {
                let _ = write!(out, " claims {} out {:x} placed", r.claim, v.digest(r.output));
                for p in &r.placed {
                    let _ = write!(out, " {}", p.raw());
                }
                for d in &r.defs {
                    let _ = write!(
                        out,
                        "\n  {} = {:x}{}",
                        v.render(d.f.0),
                        v.digest(d.value),
                        if d.rel.is_some() { " rel" } else { "" }
                    );
                }
                for c in &r.contribs {
                    let _ = write!(out, "\n  {} += {:x}", v.render(c.0.0), v.digest(c.1));
                    out.push_str(&show(Some(c.1)));
                }
            }
            out.push('\n');
        }
    }
    if let Err(e) = std::fs::write(&path, out) {
        eprintln!("phitex: PHITEX_END_LINE: {e}");
    }
}

impl Engine {
    /// The reads of clean nodes that do not hold, a line each: none after an
    /// evaluation.
    #[must_use]
    pub fn unheld(&self) -> Vec<String> {
        let v = self.values();
        let show = |x: Option<ValueId>| x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(120).collect());
        let mut out = Vec::new();
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else { continue };
            let Some(r) = n.run_record().filter(|_| n.state() == State::Clean) else {
                continue;
            };
            let mut memo = crate::read::FoldMemo::new();
            for rd in r.reads.iter() {
                if crate::read::holds(self, n, &rd, &mut memo) {
                    continue;
                }
                out.push(format!(
                    "node {} ({}) start {} runs {}: {} {:?} seen {} now {}",
                    n.id.raw(),
                    self.op(n.op()).name(),
                    n.start.lock().is_some(),
                    n.runs.load(Ordering::Relaxed),
                    rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                    *rd.kind(),
                    show(rd.seen()),
                    show(crate::read::answer(self, n, rd.kind(), rd.path())),
                ));
            }
        }
        // (and the relations: each is filed as the value its input gives,
        // which the walk of a change before it puts right)
        for sid in self.order.all() {
            let rels: Vec<_> = {
                let inner = self.seg(sid).inner.read();
                (inner.defs.iter())
                    .flat_map(|(&f, m)| m.iter().filter_map(move |(_, d)| Some((f, d.by, d.rel?, d.value))))
                    .collect()
            };
            for (f, by, c, filed) in rels {
                let now = crate::commit::rel_value_at(self, f, by, c);
                if now != filed && self.node(by).state() == State::Clean {
                    out.push(format!(
                        "node {} ({}) start {} runs {}: relation on {} filed {} now {}",
                        by.raw(),
                        self.op(self.node(by).op()).name(),
                        self.node(by).start.lock().is_some(),
                        self.node(by).runs.load(Ordering::Relaxed),
                        v.render(f.0),
                        show(Some(filed)),
                        show(Some(now)),
                    ));
                }
            }
        }
        out
    }
}
