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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::api::{Cause, NodeId, OpId};
use crate::engine::Engine;
use crate::node::{Anchor, Node, ReadKind, ReadRec, State, Wake};
use crate::order::Pos;
use crate::sched::Worker;
use crate::values::{Field, FxHashMap, ValueId};

/// The state a node starts from: the value of each field it is given
/// (none: the field has none there), as it reaches the node. A field left
/// out is read from the line.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Start {
    fields: FxHashMap<Field, Option<ValueId>>,
}

impl Start {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (Field, Option<ValueId>)>) -> Start {
        Start {
            fields: fields.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn get(&self, f: Field) -> Option<Option<ValueId>> {
        self.fields.get(&f).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Field, Option<ValueId>)> + '_ {
        self.fields.iter().map(|(&f, &x)| (f, x))
    }

    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        for (f, x) in self.iter() {
            keep(f.0);
            x.into_iter().for_each(&mut *keep);
        }
    }

    /// Whether read `rd` of a node on this start is one the start answers:
    /// of a field it has, where the node's reads of what reaches it are
    /// made.
    pub(crate) fn answers(&self, me: &Node, rd: &ReadRec) -> bool {
        match *rd.kind() {
            ReadKind::Field { f, at } => {
                (at == Anchor::Me || me.parent.is_some_and(|p| at == Anchor::Before(p))) && self.fields.contains_key(&f)
            }
            _ => false,
        }
    }
}

/// How far down the line every node has committed, and the counts of the
/// starts used.
pub(crate) struct Front {
    /// Starts are given in this evaluation ([`Engine::set_starts`]).
    pub(crate) on: AtomicBool,
    /// The node the cursor stands at (raw id plus one; 0: the line's first).
    at: AtomicU64,
    /// A worker moves it (one at a time, none waits), and it is to be
    /// looked at again.
    moving: AtomicBool,
    again: AtomicBool,
    /// The nodes that began on a start, let go at the latest at a quiet
    /// point ([`check_all`]).
    began: crate::lock::Mx<Vec<NodeId>>,
    pub(crate) used: AtomicU64,
    pub(crate) stood: AtomicU64,
    pub(crate) refuted: AtomicU64,
    /// Who gives a node its start at its first run, if anyone.
    pub(crate) given: crate::lock::Lock<Option<Arc<StartProvider>>>,
    /// The starts it may give, a collection's roots.
    pub(crate) held: crate::lock::Lock<Vec<Arc<Start>>>,
}

/// The start of the node with these operation and arguments, where the
/// client has one (`Engine::set_starts`).
pub type StartProvider = dyn Fn(&Engine, NodeId, OpId, &[ValueId]) -> Option<Arc<Start>> + Send + Sync;

impl Front {
    pub(crate) fn new() -> Front {
        Front {
            on: AtomicBool::new(false),
            at: AtomicU64::new(0),
            moving: AtomicBool::new(false),
            again: AtomicBool::new(false),
            began: crate::lock::Mx::new(Vec::new()),
            used: AtomicU64::new(0),
            stood: AtomicU64::new(0),
            refuted: AtomicU64::new(0),
            given: crate::lock::Lock::new(None),
            held: crate::lock::Lock::new(Vec::new()),
        }
    }
}

/// The start `node`'s run beginning now reads from, where it has one and is
/// not checked yet: taken at its first run of an evaluation, unless it
/// stands at the front, where the line itself says.
pub(crate) fn begin(eng: &Engine, threads: usize, node: &Arc<Node>, first: bool) {
    if !eng.front.on.load(Ordering::Acquire) || !first {
        return;
    }
    if threads < 2
        || (eng.front.at.load(Ordering::Acquire) == node.id.raw() + 1
            && !crate::sched::past_frontier(eng, node, eng.frontier.load(Ordering::Acquire)))
    {
        return;
    }
    if node.start.lock().is_none() {
        let given = eng.front.given.read().clone();
        let Some(s) = given.and_then(|g| g(eng, node.id, node.op(), &node.args())) else {
            return;
        };
        *node.start.lock() = Some(s);
    }
    eng.front.used.fetch_add(1, Ordering::Relaxed);
    eng.front.began.lock().push(node.id);
    node.on_start.store(true, Ordering::SeqCst);
}

/// The start `node` is on, if any.
pub(crate) fn of(node: &Node) -> Option<Arc<Start>> {
    if !node.on_start.load(Ordering::SeqCst) {
        return None;
    }
    node.start.lock().clone()
}

/// Whether `wake` asks `n` for a field its start answers: not asked now, it
/// is checked once (`check`).
pub(crate) fn defers(n: &Node, wake: &Wake) -> bool {
    let (Cause::Changed { field, .. } | Cause::Rebind { field, .. }) = wake.cause else {
        return false;
    };
    n.on_start.load(Ordering::SeqCst) && n.start.lock().as_ref().is_some_and(|s| s.fields.contains_key(&field))
}

/// `n` goes off its start: every read of it is the line's to answer from
/// now on, those it made with them (its next run asks them,
/// `Ctx::last_run_stands`; one at work is told, `sched::note_stale`, and its
/// commit checks all it read: the commit sets `committing` and then looks
/// at `on_start`, this the other way round).
pub(crate) fn check(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>) {
    if !n.on_start.load(Ordering::Relaxed) || !n.on_start.swap(false, Ordering::SeqCst) {
        return;
    }
    n.start_checked.store(true, Ordering::Release);
    crate::sched::mark_stale_now(
        eng,
        w,
        n,
        Wake {
            by: None,
            cause: Cause::Changed {
                field: eng.depth_field,
                site: None,
            },
            at_ns: eng.now_ns(),
        },
    );
}

/// Moves the front past every node committed from where it stands, each
/// checked as it is passed, to the first that is not or that the settling
/// layer has not passed; called as a run ends, and as the layer's frontier
/// moves. One worker at a time moves it; one that comes meanwhile leaves
/// word and goes on.
pub(crate) fn advance(eng: &Engine, w: Option<&Worker>) {
    let fr = &eng.front;
    if !fr.on.load(Ordering::Acquire) {
        return;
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
}

fn walk(eng: &Engine, w: Option<&Worker>) {
    let fr = &eng.front;
    let at = fr.at.load(Ordering::Acquire);
    let mut tail = at;
    let (mut seg, mut from, mut ids) = match at.checked_sub(1).and_then(|i| eng.placed_node(NodeId::from_raw(i))) {
        // (gone: from its last label on; a node passed over is checked at
        // the quiet point)
        Some(n) => {
            let p = n.pos_hint();
            let Some(s) = eng.seg_for_pos(p) else { return };
            (s.id, p, vec![n.id])
        }
        None => {
            let Some(s) = eng.order.first() else { return };
            (s, Pos(0), Vec::new())
        }
    };
    loop {
        for &id in &ids {
            let n = eng.node(id);
            let op = eng.op(n.op());
            tail = id.raw() + 1;
            if op.works_at_frontier() || op.final_only() {
                continue;
            }
            let state = n.state();
            if matches!(state, State::Gone | State::Inert | State::RunningInert) {
                continue;
            }
            let past = crate::sched::past_frontier(eng, n, eng.frontier.load(Ordering::Acquire));
            if !past {
                check(eng, w, n);
            }
            if past || state != State::Clean {
                fr.at.store(id.raw() + 1, Ordering::Release);
                return;
            }
        }
        let s = eng.seg(seg);
        let last = {
            let inner = s.inner.read();
            ids.clear();
            ids.extend(inner.nodes.range((Excluded(from), Unbounded)).map(|(_, &x)| x));
            inner
                .nodes
                .range((Excluded(from), Unbounded))
                .next_back()
                .map(|(&p, _)| p)
        };
        match last {
            Some(p) => {
                // (kept where a later look begins)
                from = p;
            }
            None => {
                let Some(next) = eng.order.next(seg, s.lo) else {
                    fr.at.store(tail, Ordering::Release);
                    return;
                };
                seg = next;
                from = Pos(eng.seg(seg).lo.0.saturating_sub(1));
            }
        }
    }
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
}

/// The evaluation's end: no start outlives it.
pub(crate) fn end(eng: &Engine) {
    if !eng.front.on.swap(false, Ordering::AcqRel) {
        return;
    }
    eng.front.at.store(0, Ordering::Release);
    eng.front.began.lock().clear();
    *eng.front.given.write() = None;
    eng.front.held.write().clear();
    for i in 0..eng.nodes.len() {
        if let Some(n) = eng.nodes.get(i) {
            *n.start.lock() = None;
            debug_assert!(
                !n.on_start.load(Ordering::Acquire) || matches!(n.state(), State::Gone | State::Inert),
                "node {} never checked against the line",
                n.id.raw()
            );
            n.on_start.store(false, Ordering::Release);
            n.start_checked.store(false, Ordering::Release);
        }
    }
}
